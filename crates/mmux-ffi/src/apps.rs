//! Fleet apps on the Mac, I/O side (harness/apps/CONTRACTS.md §9.9, §8.3, §12): the app is
//! the fleet's control plane. One `mmux_fleetctl::Controller` per core, the live feeds into
//! the model, Apps-tab actions, the consent sheet, `ctl apps`, the web panel bridge's host,
//! panel files and fixture apps.
//!
//! ```text
//!  live:  Controller(MultiLink{DirectLink over Inner.hosts, BusLink via the local daemon},
//!                    keys + secrets: $XDG_CONFIG_HOME/mmux/fleet/ (the CLI's FileKeyProvider + FileSecrets)
//!                                    | MMUX_KEYS=file:<dir> | MMUX_KEYS=keychain (C callbacks),
//!                    state: $XDG_DATA_HOME/mmux/fleet/ (the CLI's headless state dir))
//!    one fleet key for the app and `mmux apps|fleet --headless`: two keys = fleet_mismatch
//!    hosts.rs on_connect(host) ─► DirectLink.add ─► (fleet cap, in the roster / the Mac once a fleet exists)
//!             re-enroll ─► docs pushed ─► relay.set_fleet
//!                                                   + exposes::sync ─► StatusFeeder::node_up (resync)
//!             local host      ─► bus.listen [talk "-> mac" topics, [ui] badges/notifications]
//!    hosts.rs on_event: app.instance ─► StatusFeeder::instance ─► watch() ─► Intent::AppInstance
//!                       bus.inbound (app signal to the Mac) ─► Intent::AppSignal + panel subscriptions
//!    watch() Snapshot ─► AppsSnapshot (manifest panels + [ui], wall_ms) ─► Intent::AppsStatus
//!                     ─► [ui] status polls: app.ui.request every every_ms ─► Intent::AppStatus (`{text, attention}` or a string)
//!    Effect::AppAction restart|logs|rollback|rm|command|consent|open_panel|config ─► controller / daemon
//!        config: the Settings form's `apps set|unset` ─► Controller::set_app_config (= `mmux apps config`)
//!    ctl apps install <src> [--yes] ─► stage ─► plan ─► Intent::AppConsent (sheet) ─► pending plan
//!        sheet / `ctl apps consent approve|cancel` ─► AppAction consent ─► Controller::apply
//!    ctl apps.plan|install|status|logs|rollout|rollback|rm|revoke|secret.set|config|config.set|net.*|fleet.* ─► ctl_verb
//!        (f30's `mmux apps|net|fleet` while the app runs; apps.install applies only with approve:true)
//!  fixture: "apps" list ─► the same intents; per app `script` (after_ms instance changes),
//!           `replies` answer panel requests, `files` = the panel's bundle dir
//!  C ABI (bound with @_silgen_name, not in mmux_core.h yet):
//!    mmux_set_secret_provider(get, set) · mmux_app_panel_call(panel, json) · mmux_app_panel_file(app, path, &len)
//!    mmux_app_panel_blob(app, id, start, end, …): `mmux-app://<app>/_blob/<id>` (+ Range) ─► the Mac's
//!        daemon `blobs.read` as <app> (fetched from a holder, hash verified, cached there; §16)
//! ```
//!
//! Fixture schema (`"apps"` in a fixture; fixtures/apps.json is the reference, base three-hosts.json):
//! ```text
//! "apps": [{ name, version, tree8?, installed_ms?, needs_consent?, status_text?,
//!            panels?: [{name, title, entry}],                       // entry inside `files`
//!            files?: "apps/board",                                  // panel bundle dir, relative to the fixture
//!            blobs?: "apps/board/blobs",                            // `_blob/<id>` URLs: the file hashing to id
//!            ui?: {commands, status, badges, notifications},        // mmux_model::apps::AppUi
//!            instances: [{role, node, state: "starting|running|unhealthy|backoff|stopped|failed",
//!                         health_ms?, restarts?, since_ms?, reason?, last_exit?, old_daemon?}],
//!            logs?: {"<role>@<node>": ["<stream> <line>", ..]},     // `apps logs` / insp.apps.logs:*
//!            replies?: {"<role> <topic>": <json>},                  // panel bridge `request` answers
//!            script?: [{after_ms, role, node, state, restarts?, reason?, health_ms?}],
//!            consent?: <ConsentPlan JSON, CONTRACTS §9.4>,          // shown by apps-consent
//!            config?: {machines, fields: [{key, type, default?, min?, max?, enum?, per_machine?,
//!                      description?, app?, on?: {"<node>": value}}]} }]  // Settings (apps-settings.json)
//! ```
//! Nodes are fixture host names (`mbp` is the Mac). The fixture's wall clock is the newest
//! instance `since_ms` + 2 h, so ages are stable in screenshots.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use mmux_core::conn::{ConnError, ConnState};
use mmux_fleet::{AppManifest, FleetKey, Grant};
use mmux_fleetctl::docs::CtlConfig;
use mmux_fleetctl::link::{json_to_value, value_to_json};
use mmux_fleetctl::status::StatusFeeder;
use mmux_fleetctl::{Approval, BusLink, Controller, CtlError, DirectLink, FileKeyProvider, FileSecrets, FleetStatus, InstallPlan, KeyProvider, MultiLink, SecretStore, StatusEvent};
use mmux_model::apps::{AppRow, AppUi, AppsSnapshot, InstanceRow, PanelDecl, StatusPoll};
use mmux_model::store::{Effect, Intent};
use mmux_proto::error::{ErrorCode, RpcError};
use mmux_proto::fleet::{m as fm, panel_err, AppLogsResult, AppUiRequestParams, InstanceState, InstanceStatus, LogLine, LogStream};
use mmux_proto::relay::BusKind;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::core::{host_id_for, HostHandle, Inner, Out};
use crate::types::CoreMode;
use crate::webpanel::{AppDecl, Panel, PanelBridge, PanelErr, PanelHost};

/// Keychain service of the fleet key and app secrets.
pub const KEYCHAIN_SERVICE: &str = "mmux.fleet";
/// Keychain account of the fleet key (pkcs8, hex).
pub const KEYCHAIN_FLEET_KEY: &str = "fleet-key";
/// `MMUX_KEYS=file:<dir>` (key + secrets in `<dir>`) or `MMUX_KEYS=keychain`; unset = the
/// CLI's [`fleet_dir`], so the app and `mmux … --headless` sign with the same fleet key.
pub const ENV_KEYS: &str = "MMUX_KEYS";

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => mmux_core::connector::config::home().join(fallback),
    }
}

/// `$XDG_CONFIG_HOME/mmux/fleet/`: the fleet key and secret values (as mmux-cli `ctx::fleet_dir`).
pub fn fleet_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("mmux/fleet")
}

/// `$XDG_DATA_HOME/mmux/fleet/`: controller state (as mmux-cli `ctx::state_dir`).
pub fn fleet_state_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("mmux/fleet")
}
/// Controller tick (failover loop, re-push to nodes that were behind).
pub const TICK: Duration = Duration::from_secs(10);
/// How long `ctl apps consent approve` waits for the install to finish.
pub const CONSENT_WAIT: Duration = Duration::from_secs(150);
/// Log bytes fetched for an instance log view.
pub const LOG_BYTES: u64 = 64 * 1024;

// ---------------------------------------------------------------- fixture schema

/// One fixture app (module doc).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FxApp {
    pub name: String,
    pub version: String,
    pub tree8: String,
    pub installed_ms: u64,
    pub needs_consent: bool,
    pub status_text: Option<String>,
    pub panels: Vec<PanelDecl>,
    pub files: Option<String>,
    /// A dir of blob files (relative to the fixture): `_blob/<sha256-…>` URLs serve the file whose
    /// bytes hash to the id (docs/apps.md §16).
    pub blobs: Option<String>,
    pub ui: AppUi,
    pub instances: Vec<FxInstance>,
    pub logs: BTreeMap<String, Vec<String>>,
    pub replies: BTreeMap<String, Value>,
    pub script: Vec<FxStep>,
    pub consent: Option<Value>,
    /// f63: the app's grants on the Mac (`ui.commands`, `ui.commands:<verb>`) for panel command runs.
    pub grants: Vec<String>, // f63
    /// Live settings: `[config]` + values (`mmux apps config --json` shape); the Settings form edits them in memory.
    pub config: Option<mmux_model::apps::AppConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FxInstance {
    pub role: String,
    pub node: String,
    pub state: InstanceState,
    pub health_ms: Option<u32>,
    pub restarts: u32,
    pub since_ms: u64,
    pub reason: Option<String>,
    pub last_exit: Option<i32>,
    pub old_daemon: bool,
}

/// A scripted instance change `after_ms` after the fixture loads.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FxStep {
    pub after_ms: u64,
    pub role: String,
    pub node: String,
    pub state: InstanceState,
    pub restarts: u32,
    pub reason: Option<String>,
    pub health_ms: Option<u32>,
    pub last_exit: Option<i32>,
}

/// Parse a fixture's `apps` value.
pub fn parse_fixture(apps: &Value) -> Result<Vec<FxApp>, String> {
    serde_json::from_value(apps.clone()).map_err(|e| format!("fixture apps: {e}"))
}

/// The fixture's wall clock: newest instance `since_ms` + 2 h (0 without instances).
pub fn fixture_wall_ms(apps: &[FxApp]) -> u64 {
    apps.iter().flat_map(|a| a.instances.iter().map(|i| i.since_ms)).max().map_or(0, |t| t + 2 * 3_600_000)
}

/// Fixture apps → the model's snapshot.
pub fn fixture_snapshot(apps: &[FxApp]) -> AppsSnapshot {
    let mut old = BTreeSet::new();
    let rows = apps
        .iter()
        .map(|a| AppRow {
            name: a.name.clone(),
            version: a.version.clone(),
            tree: a.tree8.clone(),
            tree8: a.tree8.clone(),
            installed_ms: a.installed_ms,
            instances: a
                .instances
                .iter()
                .map(|x| {
                    if x.old_daemon {
                        old.insert(x.node.clone());
                    }
                    InstanceRow {
                        key: String::new(),
                        node: x.node.clone(),
                        role: x.role.clone(),
                        state: x.state.as_str().to_owned(),
                        health_ms: x.health_ms,
                        restarts: x.restarts,
                        version: a.tree8.clone(),
                        since_ms: x.since_ms,
                        reason: x.reason.clone(),
                        old_daemon: x.old_daemon,
                    }
                })
                .collect(),
            panels: a.panels.clone(),
            status_text: a.status_text.clone(),
            needs_consent: a.needs_consent,
            ui: a.ui.clone(),
            config: a.config.clone(),
        })
        .collect();
    AppsSnapshot { apps: rows, old_daemons: old.into_iter().collect(), wall_ms: fixture_wall_ms(apps) }
}

/// Fixture log lines (`"<sup|out|err> <text>"`) → an `app.logs` result.
pub fn fixture_logs(lines: &[String], t0: u64) -> AppLogsResult {
    let lines: Vec<LogLine> = lines
        .iter()
        .enumerate()
        .map(|(n, l)| {
            let (stream, text) = match l.split_once(' ') {
                Some(("sup", t)) => (LogStream::Sup, t),
                Some(("err", t)) => (LogStream::Err, t),
                Some(("out", t)) => (LogStream::Out, t),
                _ => (LogStream::Out, l.as_str()),
            };
            LogLine { seq: n as u64 + 1, t_ms: t0 + n as u64 * 1000, stream, text: text.to_owned() }
        })
        .collect();
    AppLogsResult { next_seq: lines.len() as u64, lines, truncated: false, run: None }
}

// ---------------------------------------------------------------- keys + secrets (Keychain via Swift)

/// Read `(service, account)`: a `malloc`ed buffer (the core `free`s it) + its length in
/// `*out_len`, or NULL when there is no item. Called off the main thread.
pub type MmuxSecretGetFn = extern "C" fn(service: *const c_char, account: *const c_char, out_len: *mut usize) -> *mut u8;
/// Write `(service, account) = value[..len]` (`kSecClassGenericPassword`); 0 = ok.
pub type MmuxSecretSetFn = extern "C" fn(service: *const c_char, account: *const c_char, value: *const u8, len: usize) -> i32;

#[derive(Clone, Copy)]
struct SecretProvider {
    get: MmuxSecretGetFn,
    set: MmuxSecretSetFn,
}

static SECRET_PROVIDER: Mutex<Option<SecretProvider>> = Mutex::new(None);

/// Register (or clear with NULLs) the Keychain callbacks (Swift: AppContrib.swift, f37).
#[no_mangle]
pub extern "C" fn mmux_set_secret_provider(get: Option<MmuxSecretGetFn>, set: Option<MmuxSecretSetFn>) {
    *SECRET_PROVIDER.lock().unwrap() = match (get, set) {
        (Some(get), Some(set)) => Some(SecretProvider { get, set }),
        _ => None,
    };
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn keychain_get(account: &str) -> Result<Option<Vec<u8>>, CtlError> {
    let p = (*SECRET_PROVIDER.lock().unwrap()).ok_or_else(|| CtlError::Other("the Keychain provider is not registered".into()))?;
    let (s, a) = (cstr(KEYCHAIN_SERVICE), cstr(account));
    let mut len = 0usize;
    let ptr = (p.get)(s.as_ptr(), a.as_ptr(), &mut len);
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: the provider returns a malloc'ed buffer of `len` bytes that we own
    let v = unsafe { std::slice::from_raw_parts(ptr, len).to_vec() };
    unsafe { libc::free(ptr as *mut libc::c_void) };
    Ok(Some(v))
}

fn keychain_set(account: &str, value: &[u8]) -> Result<(), CtlError> {
    let p = (*SECRET_PROVIDER.lock().unwrap()).ok_or_else(|| CtlError::Other("the Keychain provider is not registered".into()))?;
    let (s, a) = (cstr(KEYCHAIN_SERVICE), cstr(account));
    match (p.set)(s.as_ptr(), a.as_ptr(), value.as_ptr(), value.len()) {
        0 => Ok(()),
        rc => Err(CtlError::Other(format!("Keychain write failed ({rc})"))),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// The fleet key in the Keychain (`mmux.fleet` / `fleet-key`, pkcs8 hex), created on first use.
pub struct KeychainKeys;

impl KeyProvider for KeychainKeys {
    fn fleet_key(&self) -> Result<FleetKey, CtlError> {
        if let Some(b) = keychain_get(KEYCHAIN_FLEET_KEY)? {
            let pk = std::str::from_utf8(&b).ok().and_then(unhex).ok_or_else(|| CtlError::Other("the Keychain fleet key is not valid".into()))?;
            return Ok(FleetKey::from_pkcs8(&pk)?);
        }
        let k = FleetKey::generate()?;
        keychain_set(KEYCHAIN_FLEET_KEY, hex(k.pkcs8()).as_bytes())?;
        Ok(k)
    }
}

/// App secrets in the Keychain (`mmux.fleet` / `<app>/<name>`).
pub struct KeychainSecrets;

impl SecretStore for KeychainSecrets {
    fn get(&self, app: &str, name: &str) -> Option<String> {
        keychain_get(&format!("secret/{app}/{name}")).ok().flatten().and_then(|b| String::from_utf8(b).ok())
    }
    fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError> {
        keychain_set(&format!("secret/{app}/{name}"), value.as_bytes())
    }
}

/// The key + secret providers: files (`0600` in a `0700` dir) in [`fleet_dir`] (shared with the
/// CLI), `MMUX_KEYS=file:<dir>` → in `<dir>`, `MMUX_KEYS=keychain` → the Keychain callbacks
/// (the CLI cannot read that key). Returns the kind (`file` | `keychain`) too.
pub fn providers() -> (Arc<dyn KeyProvider>, Arc<dyn SecretStore>, &'static str) {
    let env = std::env::var(ENV_KEYS).unwrap_or_default();
    if env == "keychain" {
        return (Arc::new(KeychainKeys), Arc::new(KeychainSecrets), "keychain");
    }
    let dir = env.strip_prefix("file:").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(fleet_dir);
    (Arc::new(FileKeyProvider::new(dir.clone())), Arc::new(FileSecrets::new(dir)), "file")
}

// ---------------------------------------------------------------- registry

/// Per-core apps runtime (the core has no field for it: one registry entry per `Inner`).
pub struct Rt {
    core: Weak<Inner>,
    live: OnceLock<Option<Arc<Live>>>,
    fx: Mutex<Option<Arc<FxRt>>>,
    bridges: Mutex<BTreeMap<String, Arc<PanelBridge>>>,
    /// `ctl apps consent …` waiting for the consent action's outcome, by app.
    waiters: Mutex<BTreeMap<String, Vec<Waiter>>>,
    polls: Mutex<BTreeMap<String, (StatusPoll, tokio::task::JoinHandle<()>)>>,
    /// The context-push task runs (started by the first `context [{watch: true}]`).
    ctx_task: std::sync::atomic::AtomicBool,
}

/// Fixture apps (module doc).
pub struct FxRt {
    pub apps: Vec<FxApp>,
    /// The fixture file's dir (`files` are relative to it).
    pub dir: PathBuf,
    /// The last [`FX_REQUESTS`] panel bridge requests the fake fleet answered, oldest first (fixture mode
    /// only; read with `ctl apps requests`): how an on-screen test sees what a page sent, e.g. the text a
    /// real keyboard typed into a web pane's input.
    pub requests: Mutex<std::collections::VecDeque<Value>>,
}

/// Fixture panel requests kept for `ctl apps requests`.
pub const FX_REQUESTS: usize = 64;

type Waiter = oneshot::Sender<Result<Value, String>>;

static RTS: Mutex<Vec<Arc<Rt>>> = Mutex::new(Vec::new());

fn rt(i: &Arc<Inner>) -> Arc<Rt> {
    let mut all = RTS.lock().unwrap();
    all.retain(|r| r.core.strong_count() > 0);
    if let Some(r) = all.iter().find(|r| std::ptr::eq(r.core.as_ptr(), Arc::as_ptr(i))) {
        return r.clone();
    }
    let r = Arc::new(Rt { core: Arc::downgrade(i), live: OnceLock::new(), fx: Mutex::default(), bridges: Mutex::default(), waiters: Mutex::default(), polls: Mutex::default(), ctx_task: Default::default() });
    all.push(r.clone());
    r
}

/// The newest core that has an apps runtime (C entry points).
fn current() -> Option<(Arc<Inner>, Arc<Rt>)> {
    let all = RTS.lock().unwrap();
    all.iter().rev().find_map(|r| r.core.upgrade().map(|i| (i, r.clone())))
}

impl Rt {
    fn live(&self, i: &Arc<Inner>) -> Option<Arc<Live>> {
        self.live
            .get_or_init(|| {
                if !matches!(i.mode, CoreMode::Live { .. }) {
                    return None;
                }
                match Live::start(i) {
                    Ok(l) => Some(l),
                    Err(e) => {
                        tracing::error!(err = %e, "apps: fleet controller did not start");
                        None
                    }
                }
            })
            .clone()
    }

    fn fixture(&self) -> Option<Arc<FxRt>> {
        self.fx.lock().unwrap().clone()
    }

    fn bridge(&self, panel: &str) -> Arc<PanelBridge> {
        self.bridges.lock().unwrap().entry(panel.to_owned()).or_insert_with(|| Arc::new(PanelBridge::new())).clone()
    }

    fn answer(&self, app: &str, r: Result<Value, String>) {
        for tx in self.waiters.lock().unwrap().remove(app).unwrap_or_default() {
            let _ = tx.send(r.clone());
        }
    }
}

/// The running controller of this core (live mode; tests, ctl).
pub fn controller(i: &Arc<Inner>) -> Option<Arc<Controller>> {
    rt(i).live(i).map(|l| l.ctl.clone())
}

// ---------------------------------------------------------------- live

/// The live control plane of one core.
pub struct Live {
    pub ctl: Arc<Controller>,
    pub direct: Arc<DirectLink>,
    feeder: StatusFeeder,
    keys_kind: &'static str,
    /// The Mac's own daemon (the local host).
    mac: Mutex<Option<Arc<HostHandle>>>,
    /// Plans waiting for the consent sheet, by app.
    pending: Mutex<BTreeMap<String, InstallPlan>>,
    /// The bus.listen pattern set on the Mac's daemon.
    listening: Mutex<Vec<String>>,
    fleet_pub: Mutex<Option<String>>,
}

impl Live {
    fn start(i: &Arc<Inner>) -> Result<Arc<Live>, CtlError> {
        let (keys, secrets, keys_kind) = providers();
        let direct = Arc::new(DirectLink::new());
        let bus = mmux_core::connector::local::socket_candidates().into_iter().find(|p| p.exists()).or_else(|| std::env::var_os("MMUX_SOCKET").map(PathBuf::from));
        let link: Arc<dyn mmux_fleetctl::FleetLink> = match bus {
            Some(sock) => Arc::new(MultiLink { direct: direct.clone(), bus: Arc::new(BusLink::new(sock)) }),
            None => direct.clone(),
        };
        let ctl = Arc::new(Controller::new(link, keys, secrets, &fleet_state_dir())?);
        ctl.set_config(CtlConfig { control: Some(crate::hosts::local_name()), ..Default::default() });
        let feeder = ctl.feeder();
        let live = Arc::new(Live { ctl, direct, feeder, keys_kind, mac: Mutex::default(), pending: Mutex::default(), listening: Mutex::default(), fleet_pub: Mutex::default() });
        watch_status(i, &live);
        tick_loop(i, &live);
        Ok(live)
    }

    fn mac_conn(&self) -> Option<mmux_core::conn::HostConn> {
        self.mac.lock().unwrap().as_ref().map(|h| h.conn.clone())
    }

    /// `app.ui.request` on the Mac's daemon: a request to `role:<app>/<role>` as `app`, from the Mac.
    pub async fn ui_request(&self, app: &str, role: &str, topic: &str, data: &Value, timeout_ms: u64, key: &str) -> Result<Value, RpcError> {
        let conn = self.mac_conn().ok_or_else(|| RpcError::new(ErrorCode::RelayDown, "the Mac's daemon is not connected"))?;
        let data = json_to_value(data).map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?;
        let p = AppUiRequestParams { app: app.to_owned(), role: role.to_owned(), topic: topic.to_owned(), data, timeout_ms, key: key.to_owned() };
        match tokio::time::timeout(Duration::from_millis(timeout_ms) + Duration::from_secs(2), conn.call::<fm::AppUiRequest>(&p)).await {
            Ok(Ok(r)) => Ok(value_to_json(&r.reply)),
            Ok(Err(ConnError::Rpc(e) | ConnError::Incompatible(e))) => Err(e),
            Ok(Err(e)) => Err(RpcError::new(ErrorCode::RelayDown, e.to_string())),
            Err(_) => Err(RpcError::new(ErrorCode::Timeout, format!("{topic}: no reply in {timeout_ms} ms"))),
        }
    }

    /// The installed manifests.
    pub fn manifests(&self) -> BTreeMap<String, AppManifest> {
        self.ctl.apps()
    }

    /// Hand the controller's docs to the Mac relay (+ the exposes it bridges) and update the
    /// Mac daemon's listen set.
    async fn sync(&self, i: &Arc<Inner>) {
        if let Some(relay) = crate::relay::live_relay(i) {
            let fp = {
                let have = self.fleet_pub.lock().unwrap().clone();
                match have {
                    Some(f) => Some(f),
                    None => self.ctl.keys().fleet_key().ok().map(|k| k.public().as_b64().to_owned()),
                }
            };
            if let Some(fp) = fp {
                *self.fleet_pub.lock().unwrap() = Some(fp.clone());
                relay.set_fleet(mmux_relay::FleetDocs { fleet_pub: fp, roster: self.ctl.roster(), policy: self.ctl.policy(), placement: self.ctl.placement(), network: self.ctl.network() });
                if let Some((_, p)) = self.ctl.placement() {
                    let ms: Vec<AppManifest> = self.manifests().into_values().collect();
                    mmux_relay::exposes::sync(&relay, &p, &ms);
                }
            }
        }
        self.listen().await;
    }

    /// GH #6, after [`Controller::enroll_replacing_key`] succeeded: the relay drops every fleet
    /// doc it holds and takes the controller's, under the controller's own current key. Only
    /// `apps.fleet.enroll` with `replace_key` calls this; every other path is `set_fleet`,
    /// which still refuses another fleet's docs and older versions.
    fn reset_relay(&self, i: &Arc<Inner>) {
        let Some(relay) = crate::relay::live_relay(i) else { return };
        let Ok(key) = self.ctl.keys().fleet_key() else { return };
        let fp = key.public().as_b64().to_owned();
        *self.fleet_pub.lock().unwrap() = Some(fp.clone());
        relay.reset_fleet(mmux_relay::FleetDocs { fleet_pub: fp, roster: self.ctl.roster(), policy: self.ctl.policy(), placement: self.ctl.placement(), network: self.ctl.network() });
    }

    /// `bus.listen` on the Mac's daemon: every installed app's `x -> mac` talk topics and
    /// `[ui]` badges / notifications.
    async fn listen(&self) {
        let mut want: BTreeSet<String> = BTreeSet::new();
        for m in self.manifests().values() {
            for (rule, caps) in &m.talk {
                if rule.split_once("->").is_some_and(|(_, to)| to.trim() == "mac") {
                    want.extend(caps.iter().filter_map(|c| c.strip_prefix("topic:")).map(str::to_owned));
                }
            }
            want.extend(m.ui.badges.iter().cloned());
            want.extend(m.ui.notifications.iter().cloned());
        }
        want.insert(mmux_fleet::commands::RUN_TOPIC.to_owned()); // f63: this daemon's ui.commands.run (app_commands.rs)
        let want: Vec<String> = want.into_iter().filter(|p| mmux_proto::relay::pattern_valid(p)).collect();
        if *self.listening.lock().unwrap() == want {
            return;
        }
        let Some(conn) = self.mac_conn() else { return };
        let p = mmux_proto::relay::BusListenParams { patterns: want.clone() };
        match conn.call::<mmux_proto::methods::m::BusListen>(&p).await {
            Ok(_) => {
                tracing::debug!(patterns = want.len(), "apps: bus.listen set on the Mac's daemon");
                *self.listening.lock().unwrap() = want;
            }
            Err(e) => tracing::warn!(patterns = want.len(), err = %e, "apps: bus.listen on the Mac's daemon failed"),
        }
    }

    /// A full status re-sync (→ `StatusEvent::Snapshot` → `Intent::AppsStatus`).
    async fn refresh(&self) {
        self.feeder.resync().await;
    }
}

fn now_wall() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// `[ui]` of a manifest → the model's.
pub fn model_ui(m: &AppManifest) -> (Vec<PanelDecl>, AppUi) {
    let panels = m
        .ui
        .panel
        .iter()
        .filter(|p| p.entry.is_some() && (p.kind.is_empty() || p.kind == "web"))
        .map(|p| PanelDecl { name: p.id.clone(), title: p.title.clone().unwrap_or_else(|| p.id.clone()), entry: p.entry.clone().unwrap_or_default() })
        .collect();
    let ui = AppUi {
        commands: mmux_fleet::commands::declared(m).iter().map(crate::app_commands::model_command).collect(), // f63: [[commands]] + the [ui] commands alias, named <app>.<name>
        status: m.ui.status.as_ref().map(|s| mmux_model::apps::StatusDecl { command: s.command.clone(), role: s.role.clone(), every_ms: s.every.as_deref().and_then(mmux_fleet::manifest::parse_duration_ms).unwrap_or(0) }),
        badges: m.ui.badges.clone(),
        notifications: m.ui.notifications.clone(),
    };
    (panels, ui)
}

/// An app's live settings for the model (`None`: no `[config]`).
pub fn model_config(app: &str, m: &AppManifest, ap: &mmux_fleet::AppPlacement) -> Option<mmux_model::apps::AppConfig> {
    if m.config.is_empty() {
        return None;
    }
    serde_json::to_value(mmux_fleetctl::settings::view(app, m, ap)).ok().and_then(|v| serde_json::from_value(v).ok())
}

/// `Controller::status` + manifests + placement (live settings) (+ apps waiting for consent) → the model's snapshot.
pub fn live_snapshot(s: &FleetStatus, manifests: &BTreeMap<String, AppManifest>, placement: &mmux_fleet::Placement, pending: &BTreeSet<String>, wall_ms: u64) -> AppsSnapshot {
    let apps = s
        .apps
        .iter()
        .map(|a| {
            let mut instances: Vec<InstanceRow> = a
                .instances
                .iter()
                .map(|x| InstanceRow {
                    key: String::new(),
                    node: x.node.clone(),
                    role: x.role.clone(),
                    state: x.state.as_str().to_owned(),
                    health_ms: x.health_ms,
                    restarts: x.restarts,
                    version: x.version.clone(),
                    since_ms: x.since_ms,
                    reason: x.reason.clone(),
                    old_daemon: false,
                })
                .collect();
            for (role, node) in &a.placed_but_missing {
                instances.push(InstanceRow { node: node.clone(), role: role.clone(), state: "unknown".into(), reason: Some("placed, not reported".into()), ..Default::default() });
            }
            let (panels, ui) = manifests.get(&a.name).map(model_ui).unwrap_or_default();
            let config = manifests.get(&a.name).zip(placement.apps.get(&a.name)).and_then(|(m, ap)| model_config(&a.name, m, ap));
            AppRow { name: a.name.clone(), version: a.version.clone(), tree: a.tree.clone(), tree8: a.tree.chars().take(8).collect(), installed_ms: 0, instances, panels, status_text: None, needs_consent: pending.contains(&a.name), ui, config }
        })
        .collect();
    let old = s.nodes.iter().filter(|n| n.old_daemon).map(|n| n.name.clone()).collect();
    AppsSnapshot { apps, old_daemons: old, wall_ms }
}

fn apply_snapshot(i: &Arc<Inner>, live: &Live, s: &FleetStatus) {
    let pending: BTreeSet<String> = live.pending.lock().unwrap().keys().cloned().collect();
    let status = live_snapshot(s, &live.manifests(), &live.ctl.placement().map(|p| p.1).unwrap_or_default(), &pending, now_wall());
    i.apply(Intent::AppsStatus { status });
    sync_polls(i);
}

/// Controller feed → intents.
fn watch_status(i: &Arc<Inner>, live: &Arc<Live>) {
    let mut rx = live.ctl.watch();
    let (w, l) = (Arc::downgrade(i), Arc::downgrade(live));
    i.spawn(async move {
        loop {
            let ev = rx.recv().await;
            let (Some(i), Some(live)) = (w.upgrade(), l.upgrade()) else { return };
            match ev {
                Ok(StatusEvent::Instance { node, status }) => i.apply(Intent::AppInstance { node, ev: status }),
                Ok(StatusEvent::Snapshot(s)) => apply_snapshot(&i, &live, &s),
                Ok(StatusEvent::NodeReachable { .. }) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(dropped = n, "apps: status feed lagged; resyncing");
                    live.refresh().await
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// `Controller::tick` every [`TICK`]: failover, re-push to nodes that were behind.
fn tick_loop(i: &Arc<Inner>, live: &Arc<Live>) {
    let (w, l) = (Arc::downgrade(i), Arc::downgrade(live));
    i.spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            let (Some(i), Some(live)) = (w.upgrade(), l.upgrade()) else { return };
            if live.ctl.roster().is_none() {
                continue;
            }
            match live.ctl.tick(now_wall()).await {
                Ok(ev) if !ev.is_empty() => {
                    tracing::info!(changes = ev.len(), "apps: controller tick acted (failover / re-push)");
                    live.sync(&i).await;
                    live.refresh().await;
                }
                Ok(_) => {}
                Err(e) => tracing::debug!(err = %e, "apps: tick failed"),
            }
        }
    });
}

/// `[ui] status` polls: one task per app, restarted when the declaration changes.
fn sync_polls(i: &Arc<Inner>) {
    let r = rt(i);
    let Some(live) = r.live(i) else { return };
    let want = i.st.lock().unwrap().app.apps.status_polls();
    let mut polls = r.polls.lock().unwrap();
    polls.retain(|_, (p, h)| {
        let keep = want.iter().any(|w| w == p) && !h.is_finished();
        if !keep {
            h.abort();
        }
        keep
    });
    for p in want {
        if polls.contains_key(&p.app) {
            continue;
        }
        let (w, l, poll) = (Arc::downgrade(i), Arc::downgrade(&live), p.clone());
        let h = i.rt.spawn(async move {
            loop {
                let (Some(i), Some(live)) = (w.upgrade(), l.upgrade()) else { return };
                let role = poll.role.clone().or_else(|| serving_role(&live.manifests(), &poll.app, &poll.topic));
                if let Some(role) = role {
                    match live.ui_request(&poll.app, &role, &poll.topic, &Value::Null, 5_000, "").await {
                        Ok(v) => {
                            let (text, attention) = status_reply(&v);
                            i.apply(Intent::AppStatus { app: poll.app.clone(), text, attention })
                        }
                        Err(e) => tracing::debug!(app = %poll.app, role = %role, err = %e.message, "apps: [ui] status poll failed"),
                    }
                }
                drop((i, live));
                tokio::time::sleep(Duration::from_millis(poll.every_ms)).await;
            }
        });
        polls.insert(p.app.clone(), (p, h));
    }
}

/// The first role of `app` whose `serve` matches `topic`.
fn serving_role(ms: &BTreeMap<String, AppManifest>, app: &str, topic: &str) -> Option<String> {
    ms.get(app)?.roles.iter().find(|(_, r)| r.serve.iter().any(|p| mmux_proto::relay::topic_matches(p, topic))).map(|(n, _)| n.clone())
}

/// GH #3: a `[ui] status` reply: its text ([`reply_text`]) and whether it flags that something
/// needs the user (`{text, attention: true}`; a plain string, or any other shape, = no).
pub fn status_reply(v: &Value) -> (Option<String>, bool) {
    match v.get("attention").and_then(Value::as_bool) {
        // `{attention}` without text: no text, not the object as JSON
        Some(attention) => (v.get("text").and_then(Value::as_str).map(str::to_owned), attention),
        None => (reply_text(v), false),
    }
}

/// A request reply as one line of text: a string, `{text}`, or compact JSON.
fn reply_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Object(o) if o.get("text").is_some_and(Value::is_string) => o.get("text").and_then(Value::as_str).map(str::to_owned),
        other => Some(other.to_string()),
    }
}

// ---------------------------------------------------------------- feeds (hosts.rs)

/// A host connected: the controller gets its connection; a daemon with the `fleet` cap is
/// enrolled (idempotent) and gets the newest docs; the local host is the Mac's daemon.
pub fn on_connect(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    if h.fake.is_some() {
        return;
    }
    if h.local {
        crate::app_commands::sync_plugins(i, h); // f63: [[contributes.commands]] → <plugin>.<id>
    }
    let Some(live) = rt(i).live(i) else { return };
    let caps = match &*h.conn.state().borrow() {
        ConnState::Connected(w) => w.caps.clone(),
        _ => Vec::new(),
    };
    live.direct.add(&h.name, Arc::new(h.conn.clone()));
    if h.local {
        *live.mac.lock().unwrap() = Some(h.clone());
        live.listening.lock().unwrap().clear();
    }
    let fleet = caps.iter().any(|c| c == mmux_proto::handshake::caps::FLEET);
    let (w, name, local) = (Arc::downgrade(i), h.name.clone(), h.local);
    i.spawn(async move {
        // Enrollment is explicit (CONTRACTS §9.2: `mmux fleet enroll`, ctl `apps.fleet.enroll`):
        // a connect only refreshes a machine already in the roster, and the Mac joins as the
        // control node once a fleet exists. Merely opening the app pins no daemon's fleet key.
        let roster = live.ctl.roster().map(|r| r.1).unwrap_or_default();
        let refresh = roster.machines.contains_key(&name) || (local && !roster.machines.is_empty());
        if fleet && refresh {
            match live.ctl.enroll(&name).await {
                Ok(_) => tracing::debug!(node = %name, "apps: enrollment refreshed"),
                Err(e) => tracing::warn!(node = %name, err = %e, "apps: enrollment refresh failed"),
            }
        }
        let Some(i) = w.upgrade() else { return };
        live.sync(&i).await;
        live.feeder.node_up(&name).await;
    });
}

/// An event from a host: `app.instance` → the controller's feed; an app's signal to the
/// Mac (`bus.inbound`) → `Intent::AppSignal` + matching panel subscriptions.
pub fn on_event(i: &Arc<Inner>, h: &HostHandle, d: &mmux_proto::events::EventData) {
    use mmux_proto::events::EventData;
    match d {
        EventData::Unknown { topic, data } if topic == mmux_fleetctl::status::TOPIC => {
            let Some(live) = rt(i).live(i) else { return };
            if let Ok(st) = mmux_proto::value::from_value::<InstanceStatus>(data) {
                live.feeder.instance(&h.name, st);
            }
        }
        EventData::BusInbound(msg) if h.local && msg.topic == mmux_fleet::commands::RUN_TOPIC => crate::app_commands::on_run(i, h, msg), // f63
        EventData::BusInbound(msg) if h.local && msg.kind == BusKind::Signal && !msg.app.is_empty() => {
            signal(i, &msg.from, &msg.app, &msg.topic, value_to_json(&msg.data));
        }
        _ => {}
    }
}

/// An app's signal delivered to the Mac.
pub fn signal(i: &Arc<Inner>, from: &str, app: &str, topic: &str, data: Value) {
    let r = rt(i);
    let prefix = format!("{app}/");
    let bridges: Vec<(String, Arc<PanelBridge>)> = r.bridges.lock().unwrap().iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(k, b)| (k.clone(), b.clone())).collect();
    for (panel, b) in bridges {
        for sub in b.matching(topic) {
            i.send(Out::AppPanelReply(json!({"panel": panel, "event": {"sub": sub, "msg": {"topic": topic, "from": from, "data": data}}}).to_string()));
        }
    }
    i.apply(Intent::AppSignal { node: from.to_owned(), app: app.to_owned(), topic: topic.to_owned(), data });
}

// ---------------------------------------------------------------- fixture

/// Fixture mode: feed the fixture's apps through the same intents as live hosts, then play
/// each app's `script`.
pub fn load_fixture(i: &Arc<Inner>, apps: Option<&Value>) {
    let Some(apps) = apps else { return };
    let list = match parse_fixture(apps) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(err = %e, "apps: fixture apps did not parse");
            return;
        }
    };
    let dir = match &i.mode {
        CoreMode::Fixture { path, .. } => Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default(),
        CoreMode::Live { .. } => PathBuf::new(),
    };
    i.apply(Intent::AppsStatus { status: fixture_snapshot(&list) });
    let wall = fixture_wall_ms(&list);
    for a in &list {
        for (n, st) in a.script.iter().enumerate() {
            let (w, app, tree8, st) = (Arc::downgrade(i), a.name.clone(), a.tree8.clone(), st.clone());
            i.spawn(async move {
                tokio::time::sleep(Duration::from_millis(st.after_ms)).await;
                let Some(i) = w.upgrade() else { return };
                // a later wall clock than any fixture instance: the change wins
                let ev = InstanceStatus { app, role: st.role, node: st.node.clone(), version: tree8, state: st.state, pid: None, since_ms: wall + st.after_ms + n as u64, restarts: st.restarts, last_exit: st.last_exit, reason: st.reason, health_ms: st.health_ms, job: None };
                i.apply(Intent::AppInstance { node: st.node, ev });
            });
        }
    }
    *rt(i).fx.lock().unwrap() = Some(Arc::new(FxRt { apps: list, dir, requests: Mutex::default() }));
}

// ---------------------------------------------------------------- effects

/// The apps effects. Consent / notify / panel replies go to Swift; actions run here.
pub fn handle_effect(i: &Arc<Inner>, e: Effect) {
    let mut v = serde_json::to_value(&e).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("effect");
    }
    match e {
        Effect::AppConsentPrompt { .. } => i.send(Out::AppConsent(v.to_string())),
        Effect::AppNotify { .. } => i.send(Out::AppNotify(v.to_string())),
        Effect::AppPanelReply { .. } => i.send(Out::AppPanelReply(v.to_string())),
        Effect::AppAction { app, action, target } => {
            let i2 = i.clone();
            i.spawn(async move { action_run(&i2, &app, &action, target.as_deref()).await });
        }
        _ => {}
    }
}

/// Open the panel tab `app:<app>/<panel>` on the local host.
fn open_panel(i: &Arc<Inner>, app: &str, panel: &str) {
    let local = i.st.lock().unwrap().app.hosts.values().find(|h| h.local).map(|h| h.name.clone());
    let uri = mmux_model::apps::panel_uri(app, panel);
    let target = match local {
        Some(h) => format!("{h}:{uri}"),
        None => uri,
    };
    let cmd = mmux_model::command::Command::Inspector(mmux_model::command::InspectorCmd::Open { kind: mmux_model::apps::APP_PANEL_KIND.into(), target });
    i.apply(Intent::Command { text: cmd.to_string() });
}

fn split_at(target: Option<&str>) -> Option<(String, String)> {
    let (role, node) = target?.split_once('@')?;
    Some((role.to_owned(), node.to_owned()))
}

/// One `Effect::AppAction`.
async fn action_run(i: &Arc<Inner>, app: &str, action: &str, target: Option<&str>) {
    use tracing::Instrument;
    let span = tracing::info_span!("app_action", app = %app, action = %action);
    action_run_in(i, app, action, target).instrument(span).await
}

async fn action_run_in(i: &Arc<Inner>, app: &str, action: &str, target: Option<&str>) {
    let t0 = std::time::Instant::now();
    tracing::debug!(app = %app, action = %action, target = target.unwrap_or(""), "app action");
    let r = rt(i);
    let res: Result<String, String> = match action {
        "open_panel" => {
            if let Some(p) = target {
                open_panel(i, app, p);
            }
            return;
        }
        "command" => {
            let topic = target.unwrap_or_default();
            let role = i.st.lock().unwrap().app.apps.commands().into_iter().find(|c| c.app == app && c.topic == topic).and_then(|c| c.role);
            let host = HostImpl { i: Arc::downgrade(i), rt: r.clone() };
            let role = role.or_else(|| host.decl(app).and_then(|d| d.roles.iter().find(|(_, s)| s.iter().any(|p| mmux_proto::relay::topic_matches(p, topic))).map(|(n, _)| n.clone())));
            match role {
                Some(role) => host.request(app, &role, topic, Value::Null, 10_000, "").await.map(|v| reply_text(&v).unwrap_or_else(|| "done".into())).map_err(|e| e.message),
                None => Err(format!("{app}: no role serves {topic}")),
            }
        }
        "consent" => {
            let t: Value = target.and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null);
            let approved = t.get("approved").and_then(Value::as_bool).unwrap_or(false);
            let deselected: Vec<String> = t.get("deselected").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            let out = consent(i, &r, app, approved, &deselected).await;
            r.answer(app, out.clone());
            match out {
                Ok(v) if approved => Ok(format!("{app} installed{}", v.get("version").and_then(Value::as_str).map(|x| format!(" ({x})")).unwrap_or_default())),
                Ok(_) => Ok(format!("{app}: install cancelled")),
                Err(e) => Err(e),
            }
        }
        _ => match r.live(i) {
            Some(live) => live_action(i, &live, app, action, target).await,
            None => fixture_action(i, &r, app, action, target),
        },
    };
    let dur_ms = t0.elapsed().as_millis() as u64;
    match &res {
        Ok(_) if matches!(action, "restart" | "rollback" | "rm" | "consent") => tracing::info!(app = %app, action = %action, dur_ms, "app action done"),
        Ok(_) => tracing::debug!(app = %app, action = %action, dur_ms, "app action done"),
        Err(e) => tracing::error!(app = %app, action = %action, err = %e, dur_ms, "app action failed"),
    }
    match res {
        Ok(t) if !t.is_empty() => i.toast_pub(t, "info"),
        Ok(_) => {}
        Err(e) => i.toast_pub(format!("{app} {action}: {e}"), "error"),
    }
}

/// The consent sheet's answer: apply (or drop) the pending plan.
async fn consent(i: &Arc<Inner>, r: &Rt, app: &str, approved: bool, deselected: &[String]) -> Result<Value, String> {
    let Some(live) = r.live(i) else {
        // fixture: nothing to install; the sheet just closes
        // f37: the answer as the live path would apply it (ui-test reads this line)
        let d: Vec<(String, Grant)> = if approved { deselected.iter().filter_map(|ng| ng.split_once(':')).filter_map(|(n, g)| g.parse::<Grant>().ok().map(|g| (n.to_owned(), g))).collect() } else { Vec::new() };
        let out = json!({"app": app, "approved": approved, "fixture": true, "deselected": d});
        { use std::io::Write; let _ = std::io::stderr().write_all(format!("\nmmux: apps consent answer (fixture) {out}\n").as_bytes()); } // f37: one write (the drive log interleaves stdout)
        return Ok(out);
    };
    let plan = live.pending.lock().unwrap().remove(app).ok_or_else(|| {
        tracing::warn!(app = %app, "apps consent: no install is waiting for consent");
        format!("no install of {app} is waiting for consent")
    })?;
    tracing::info!(app = %app, approved, deselected = deselected.len(), "apps consent answered");
    let out = if approved {
        let deselected: Vec<(String, Grant)> = deselected.iter().filter_map(|ng| ng.split_once(':')).filter_map(|(n, g)| g.parse::<Grant>().ok().map(|g| (n.to_owned(), g))).collect();
        live.ctl.apply(&plan, Approval { approved: true, deselected }).await.map(|rep| serde_json::to_value(&rep).unwrap_or_default()).map_err(|e| e.to_string())
    } else {
        Ok(json!({"app": app, "approved": false}))
    };
    live.sync(i).await;
    live.refresh().await;
    out
}

async fn live_action(i: &Arc<Inner>, live: &Live, app: &str, action: &str, target: Option<&str>) -> Result<String, String> {
    let ctl = &live.ctl;
    let out = match action {
        "restart" => {
            let targets: Vec<(Option<String>, String)> = match split_at(target) {
                Some((role, node)) => vec![(Some(role), node)],
                None => {
                    let nodes: BTreeSet<String> = i.st.lock().unwrap().app.apps.app(app).map(|a| a.instances.iter().map(|x| x.node.clone()).collect()).unwrap_or_default();
                    nodes.into_iter().map(|n| (None, n)).collect()
                }
            };
            for (role, node) in &targets {
                ctl.link().call(node, "app.restart", json!({"app": app, "role": role})).await.map_err(|e| e.to_string())?;
            }
            Ok(format!("{app} restarted"))
        }
        "logs" => {
            let (role, node) = split_at(target).ok_or("logs: <role>@<node>")?;
            let result = ctl.logs(app, &role, &node, 0, LOG_BYTES).await.map_err(|e| e.to_string())?;
            i.apply(Intent::AppLogs { key: mmux_model::apps::instance_key(app, &role, &node), result });
            Ok(String::new())
        }
        "rollback" => {
            let rec: mmux_fleetctl::stage::InstallRecord = std::fs::read(ctl.state_dir().join(mmux_fleetctl::stage::INSTALL_DIR).join(format!("{app}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let tree = match target {
                Some(t) => t.to_owned(),
                None => rec.history.iter().rev().nth(1).cloned().ok_or_else(|| format!("{app} has no earlier version"))?,
            };
            let rep = ctl.rollback(app, &tree).await.map_err(|e| e.to_string())?;
            Ok(format!("{app} rolled back to {}", rep.tree.chars().take(8).collect::<String>()))
        }
        "rm" => {
            ctl.remove(app).await.map_err(|e| e.to_string())?;
            Ok(format!("{app} removed"))
        }
        // the Settings form (core's `apps set|unset`): the same change as `mmux apps config`
        "config" => {
            let edit = config_edit(target)?;
            let c = ctl.set_app_config(app, &edit).await.map_err(cerr)?;
            let on = c.on.as_deref().map_or_else(|| "all machines".to_owned(), |n| n.to_owned());
            let mut t = if c.changed { format!("{app} settings saved for {on}") } else { format!("{app}: nothing changed on {on}") };
            if let Some(w) = c.warnings.first() {
                t.push_str(&format!(" · {w}"));
            }
            Ok(t)
        }
        other => Err(format!("unknown action {other}")),
    };
    live.sync(i).await;
    live.refresh().await;
    out
}

fn fixture_action(i: &Arc<Inner>, r: &Rt, app: &str, action: &str, target: Option<&str>) -> Result<String, String> {
    let fx = r.fixture().ok_or("no fleet controller")?;
    let a = fx.apps.iter().find(|a| a.name == app).ok_or_else(|| format!("no app {app}"))?;
    match action {
        "logs" => {
            let (role, node) = split_at(target).ok_or("logs: <role>@<node>")?;
            let lines = a.logs.get(&format!("{role}@{node}")).cloned().unwrap_or_default();
            let t0 = a.instances.iter().find(|x| x.role == role && x.node == node).map_or(0, |x| x.since_ms);
            i.apply(Intent::AppLogs { key: mmux_model::apps::instance_key(app, &role, &node), result: fixture_logs(&lines, t0) });
            Ok(String::new())
        }
        "restart" | "rollback" | "rm" => Ok(format!("{app} {action} (fixture)")),
        // fixture: the change lands in the model's values at once (no controller to check it)
        "config" => {
            let edit = config_edit(target)?;
            i.mutate(|s| {
                let Some(c) = s.apps.apps.iter_mut().find(|a| a.name == app).and_then(|a| a.config.as_mut()) else { return };
                for f in c.fields.iter_mut() {
                    if edit.unset.contains(&f.key) {
                        match &edit.on {
                            Some(n) => _ = f.on.remove(n),
                            None => f.app = None,
                        }
                    }
                    if let Some((_, text)) = edit.set.iter().find(|(k, _)| *k == f.key) {
                        let v = match f.ty.as_str() {
                            "int" => text.trim().parse::<i64>().map(Value::from).unwrap_or_else(|_| json!(text)),
                            "float" => text.trim().parse::<f64>().ok().map(Value::from).unwrap_or_else(|| json!(text)),
                            "bool" => json!(text.trim() == "true"),
                            _ => json!(text),
                        };
                        match &edit.on {
                            Some(n) => _ = f.on.insert(n.clone(), v),
                            None => f.app = Some(v),
                        }
                    }
                }
            });
            Ok(format!("{app} settings saved (fixture)"))
        }
        other => Err(format!("unknown action {other}")),
    }
}

/// `Effect::AppAction{action: "config"}`'s target (`{"on", "set": {k: text}, "unset": [k]}`) → the edit.
fn config_edit(target: Option<&str>) -> Result<mmux_fleet::config::Edit, String> {
    let t: Value = target.and_then(|t| serde_json::from_str(t).ok()).ok_or("config: no change given")?;
    let set = t.get("set").and_then(Value::as_object).map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect()).unwrap_or_default();
    Ok(mmux_fleet::config::Edit { on: t.get("on").and_then(Value::as_str).map(str::to_owned), set, unset: arg_list(&t, "unset") })
}

/// A click on an apps element (`insp.apps.*`, `status.app:*`, `sheet.consent*`).
pub fn click(i: &Arc<Inner>, id: &str) {
    if let Some(app) = id.strip_prefix("status.app:") {
        // f37: the app's first panel, else the Apps tab
        let fx = i.mutate(|s| s.apps.click(&format!("insp.apps.action:panel:{app}")));
        if fx.is_empty() {
            i.apply(Intent::Command { text: "apps open".into() });
        }
        for e in fx {
            handle_effect(i, e);
        }
        return;
    }
    // ticks and log closes change the model without effects: mutate republishes
    let fx = i.mutate(|s| s.apps.click(id));
    for e in fx {
        handle_effect(i, e);
    }
}

// ---------------------------------------------------------------- panel host

struct HostImpl {
    i: Weak<Inner>,
    rt: Arc<Rt>,
}

impl HostImpl {
    fn inner(&self) -> Result<Arc<Inner>, PanelErr> {
        self.i.upgrade().ok_or_else(|| PanelErr::new(panel_err::INTERNAL, "shutting down"))
    }
}

#[async_trait::async_trait]
impl PanelHost for HostImpl {
    fn decl(&self, app: &str) -> Option<AppDecl> {
        let i = self.i.upgrade()?;
        if let Some(live) = self.rt.live(&i) {
            return live.manifests().get(app).map(AppDecl::of);
        }
        let fx = self.rt.fixture()?;
        let a = fx.apps.iter().find(|a| a.name == app)?;
        let mut d = AppDecl::default();
        for k in a.replies.keys() {
            if let Some((role, topic)) = k.split_once(' ') {
                d.roles.entry(role.to_owned()).or_default().push(topic.to_owned());
            }
        }
        Some(d)
    }

    async fn request(&self, app: &str, role: &str, topic: &str, data: Value, timeout_ms: u64, key: &str) -> Result<Value, PanelErr> {
        let i = self.inner()?;
        if let Some(live) = self.rt.live(&i) {
            return live.ui_request(app, role, topic, &data, timeout_ms, key).await.map_err(|e| crate::webpanel::rpc_err(&e));
        }
        let fx = self.rt.fixture().ok_or_else(|| PanelErr::new(panel_err::RELAY_DOWN, "no fleet"))?;
        {
            let mut log = fx.requests.lock().unwrap();
            if log.len() == FX_REQUESTS {
                log.pop_front();
            }
            log.push_back(json!({"app": app, "role": role, "topic": topic, "data": data}));
        }
        fx.apps.iter().find(|a| a.name == app).and_then(|a| a.replies.get(&format!("{role} {topic}"))).cloned().ok_or_else(|| PanelErr::new(panel_err::NOT_FOUND, format!("no instance of role:{app}/{role} serves {topic}")))
    }

    fn status(&self, app: &str) -> Value {
        let Some(i) = self.i.upgrade() else { return json!({"instances": []}) };
        let s = i.st.lock().unwrap();
        let inst: Vec<Value> = s.app.apps.app(app).map(|a| a.instances.iter().map(|x| json!({"role": x.role, "node": x.node, "state": x.state, "restarts": x.restarts, "version": x.version, "since_ms": x.since_ms, "health_ms": x.health_ms, "reason": x.reason})).collect()).unwrap_or_default();
        json!({"instances": inst})
    }

    fn focus_pane(&self, node: &str, pane: &str) -> Result<(), PanelErr> {
        let i = self.inner()?;
        let id: mmux_proto::ids::PaneId = pane.strip_prefix("pane:").unwrap_or(pane).parse().map_err(|_| PanelErr::new(panel_err::INVALID, format!("bad pane id {pane:?}")))?;
        let p = mmux_model::layout::PaneRef::new(host_id_for(node), id);
        if !i.st.lock().unwrap().app.panes.contains_key(&p) {
            return Err(PanelErr::new(panel_err::NOT_FOUND, format!("no pane {pane} on {node}")));
        }
        i.apply(Intent::Focus { pane: p });
        Ok(())
    }

    fn nodes(&self, app: &str) -> Vec<String> {
        let Some(i) = self.i.upgrade() else { return Vec::new() };
        let s = i.st.lock().unwrap();
        s.app.apps.app(app).map(|a| a.instances.iter().filter(|x| x.state == "running").map(|x| x.node.clone()).collect()).unwrap_or_default()
    }

    async fn open_expose(&self, app: &str, name: &str) -> Result<String, PanelErr> {
        let i = self.inner()?;
        let relay = crate::relay::live_relay(&i).ok_or_else(|| PanelErr::new(panel_err::RELAY_DOWN, "no relay"))?;
        let (_, port) = relay.expose_port(app, name).ok_or_else(|| PanelErr::new(panel_err::NOT_FOUND, format!("{app} exposes no {name}")))?;
        let url = format!("http://127.0.0.1:{port}/");
        i.send(Out::Url(url.clone()));
        Ok(url)
    }

    fn context(&self, panel: &Panel) -> Value {
        match self.i.upgrade() {
            Some(i) => mmux_model::apps::panel_context(&i.st.lock().unwrap().app, &panel.app, &panel.panel),
            None => json!({"workspace": null, "pane": null, "worktree": null, "panel": {"app": panel.app, "panel": panel.panel}}),
        }
    }

    fn notify(&self, app: &str, title: &str, body: &str) {
        if let Some(i) = self.i.upgrade() {
            handle_effect(&i, Effect::AppNotify { app: app.to_owned(), title: title.to_owned(), body: body.to_owned() });
        }
    }

    async fn run_commands(&self, app: &str, commands: Vec<String>, context: Value) -> Result<Value, PanelErr> {
        crate::app_commands::panel_run(&self.inner()?, app, commands, context).await // f63
    }
}

/// f63: `app.ui.request` as `app` to `role` (live: the Mac's daemon; fixture: the fixture's
/// `replies`). App commands' `Handler::Bus` (app_commands.rs).
pub async fn app_request(i: &Arc<Inner>, app: &str, role: &str, topic: &str, data: Value, timeout_ms: u64) -> Result<Value, PanelErr> {
    HostImpl { i: Arc::downgrade(i), rt: rt(i) }.request(app, role, topic, data, timeout_ms, "").await
}

/// f63: `app`'s grants on `node` (the controller's signed Policy, revocations applied; fixture:
/// the app's `grants`). `None`: no fleet.
pub fn grants_on(i: &Arc<Inner>, app: &str, node: &str) -> Option<BTreeSet<Grant>> {
    let r = rt(i);
    if let Some(live) = r.live(i) {
        let (_, p) = live.ctl.policy()?;
        return Some(p.consent.get(app).map(|c| c.grants.get(node).into_iter().flatten().filter(|g| !c.revoked.contains(&(node.to_owned(), (*g).clone()))).cloned().collect()).unwrap_or_default());
    }
    let fx = r.fixture()?;
    Some(fx.apps.iter().find(|a| a.name == app).map(|a| a.grants.iter().filter_map(|g| g.parse().ok()).collect()).unwrap_or_default())
}

/// f63: the Mac's node name in the fleet (the daemon's `from` on its own runs).
pub fn mac_node(i: &Arc<Inner>) -> Option<String> {
    let r = rt(i);
    let live = r.live(i)?;
    let h = live.mac.lock().unwrap().clone()?;
    Some(h.name.clone())
}

/// One bridge message from panel `"<app>/<panel>"` → the reply `{id, ok, value}`.
pub async fn panel_call(i: &Arc<Inner>, panel: &str, json: &str) -> Result<Value, String> {
    let p = Panel::parse(panel).ok_or_else(|| format!("panel `{panel}`: <app>/<panel>"))?;
    let r = rt(i);
    let host = HostImpl { i: Arc::downgrade(i), rt: r.clone() };
    let b = r.bridge(&p.id());
    let reply = b.call(&host, &p, json).await;
    if b.watching_context() {
        context_task(i, &r);
    }
    Ok(reply)
}

/// Context pushes are at least this far apart: changes inside the window are coalesced into one
/// (rapid focus moves don't flood the page; far under the bridge's 100 calls/s per panel).
pub const CONTEXT_DEBOUNCE: Duration = Duration::from_millis(150);

/// Start (once per core) the task that pushes context changes to watching panels: on each state
/// change, wait [`CONTEXT_DEBOUNCE`], then send each watching panel its context if it changed
/// (`{"panel", "event": {"context": {..}}}`, routed by Swift to `window.__mmuxAppContext`).
fn context_task(i: &Arc<Inner>, r: &Arc<Rt>) {
    if r.ctx_task.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let (w, rw) = (Arc::downgrade(i), Arc::downgrade(r));
    let mut seq = i.state_seq.subscribe();
    i.spawn(async move {
        // a change between the watch reply and this subscribe is caught here
        match (w.upgrade(), rw.upgrade()) {
            (Some(i), Some(r)) => push_contexts(&i, &r),
            _ => return,
        }
        while seq.changed().await.is_ok() {
            tokio::time::sleep(CONTEXT_DEBOUNCE).await;
            seq.borrow_and_update(); // everything up to now is in this push
            let (Some(i), Some(r)) = (w.upgrade(), rw.upgrade()) else { return };
            push_contexts(&i, &r);
        }
    });
}

/// Each watching panel's context, sent when it differs from what the page has.
fn push_contexts(i: &Arc<Inner>, r: &Rt) {
    let watching: Vec<(Panel, Arc<PanelBridge>)> = r.bridges.lock().unwrap().iter().filter(|(_, b)| b.watching_context()).filter_map(|(k, b)| Panel::parse(k).map(|p| (p, b.clone()))).collect();
    if watching.is_empty() {
        return;
    }
    let ctxs: Vec<(Panel, Arc<PanelBridge>, Value)> = {
        let s = i.st.lock().unwrap();
        watching.into_iter().map(|(p, b)| {
            let c = mmux_model::apps::panel_context(&s.app, &p.app, &p.panel);
            (p, b, c)
        }).collect()
    };
    for (p, b, c) in ctxs {
        if b.context_changed(&c) {
            i.send(Out::AppPanelReply(json!({"panel": p.id(), "event": {"context": c}}).to_string()));
        }
    }
}

/// The panel bundle dir of `app`: the controller's staged copy of the placed tree, or the
/// fixture app's `files`.
pub fn panel_root(i: &Arc<Inner>, app: &str) -> Result<PathBuf, String> {
    let r = rt(i);
    if let Some(live) = r.live(i) {
        let tree = live.ctl.placement().and_then(|(_, p)| p.apps.get(app).map(|a| a.bundle.clone())).ok_or_else(|| format!("{app} is not installed"))?;
        return Ok(live.ctl.state_dir().join(mmux_fleetctl::stage::STAGE_DIR).join(app).join(tree));
    }
    let fx = r.fixture().ok_or("no apps")?;
    let a = fx.apps.iter().find(|a| a.name == app).ok_or_else(|| format!("no app {app}"))?;
    let files = a.files.as_deref().ok_or_else(|| format!("{app} has no panel files"))?;
    Ok(fx.dir.join(files))
}

/// A panel file (`mmux-app://<app>/<path>`), path rules in [`crate::webpanel::safe_path`].
pub fn panel_file(i: &Arc<Inner>, app: &str, path: &str) -> Result<Vec<u8>, String> {
    crate::webpanel::read_panel_file(&panel_root(i, app)?, path)
}

/// A panel blob URL answers at most this much without a `Range` header (an `<img>`), and at most
/// [`PANEL_RANGE_MAX`] per ranged request (`<video>` asks in ranges).
pub const PANEL_BLOB_MAX: u64 = 64 << 20;
pub const PANEL_RANGE_MAX: u64 = 8 << 20;
/// Bytes per `blobs.read` (the daemon's chunk).
const BLOB_CHUNK: u64 = mmux_proto::fleet::CHUNK as u64;

/// The bytes of a `mmux-app://<app>/_blob/<id>` request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PanelBlob {
    pub bytes: Vec<u8>,
    /// Where `bytes` start in the blob.
    pub offset: u64,
    /// The blob's size.
    pub total: u64,
    pub type_: String,
}

/// `sha256-<64 lowercase hex>`.
pub fn blob_id_ok(id: &str) -> bool { id.strip_prefix("sha256-").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) }

/// `bytes=a-b` / `bytes=a-` / `bytes=-n` → `(start, end inclusive?)`, `n` = a suffix (`None`: not a
/// single range we serve).
pub fn parse_range(h: &str, total: Option<u64>) -> Option<(u64, Option<u64>)> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        let t = total?;
        return Some((t.saturating_sub(n), Some(t.saturating_sub(1))));
    }
    let start: u64 = a.parse().ok()?;
    let end = if b.is_empty() { None } else { Some(b.parse::<u64>().ok()?) };
    if end.is_some_and(|e| e < start) {
        return None;
    }
    Some((start, end))
}

/// `[start, end]` of `app`'s blob `id` (`range: None` = all of it, ≤ [`PANEL_BLOB_MAX`]): live, the
/// Mac's daemon (`blobs.read` as the app: it fetches from a holder and verifies first); fixture,
/// the file in the app's `blobs` dir whose sha256 is `id`. Only this panel's own app (the scheme
/// handler's host) is ever asked.
pub async fn panel_blob(i: &Arc<Inner>, app: &str, id: &str, range: Option<(u64, Option<u64>)>) -> Result<PanelBlob, String> {
    if !blob_id_ok(id) {
        return Err(format!("bad blob id {id:?}"));
    }
    let r = rt(i);
    if let Some(live) = r.live(i) {
        let conn = live.mac_conn().ok_or("the Mac's daemon is not connected")?;
        let read = |offset: u64, len: u64| {
            let conn = conn.clone();
            let p = json_to_value(&json!({"app": app, "id": id, "offset": offset, "len": len}));
            async move {
                let p = p.map_err(|e| e.to_string())?;
                let v = tokio::time::timeout(Duration::from_secs(600), conn.call_raw("blobs.read", p)).await.map_err(|_| "blobs.read: no reply in 600 s".to_owned())?.map_err(|e| e.to_string())?;
                let j = value_to_json(&v);
                let bytes = match &v {
                    mmux_proto::value::Value::Map(m) => m.iter().find(|(k, _)| k.as_str() == Some("bytes")).and_then(|(_, b)| if let mmux_proto::value::Value::Binary(b) = b { Some(b.clone()) } else { None }),
                    _ => None,
                }
                .unwrap_or_default();
                Ok::<_, String>((j["size"].as_u64().unwrap_or(0), j["type"].as_str().unwrap_or("application/octet-stream").to_owned(), bytes))
            }
        };
        let start = range.map_or(0, |r| r.0);
        let (total, type_, first) = read(start, BLOB_CHUNK).await?;
        let end = span(range, total)?;
        let mut bytes = first;
        bytes.truncate((end + 1).saturating_sub(start) as usize);
        while start + (bytes.len() as u64) <= end {
            let off = start + bytes.len() as u64;
            let (_, _, more) = read(off, BLOB_CHUNK.min(end + 1 - off)).await?;
            if more.is_empty() {
                break;
            }
            bytes.extend_from_slice(&more);
        }
        return Ok(PanelBlob { bytes, offset: start.min(total), total, type_ });
    }
    let fx = r.fixture().ok_or("no apps")?;
    let a = fx.apps.iter().find(|a| a.name == app).ok_or_else(|| format!("no app {app}"))?;
    let dir = fx.dir.join(a.blobs.as_deref().ok_or_else(|| format!("{app} has no blobs"))?);
    for e in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        let Ok(all) = std::fs::read(e.path()) else { continue };
        use sha2::Digest;
        let hex: String = sha2::Sha256::digest(&all).iter().map(|b| format!("{b:02x}")).collect();
        if id != format!("sha256-{hex}") {
            continue;
        }
        let total = all.len() as u64;
        let start = range.map_or(0, |r| r.0).min(total);
        let end = span(range, total)?;
        let name = e.file_name().to_string_lossy().into_owned();
        let type_ = mime_of(&name).to_owned();
        return Ok(PanelBlob { bytes: all[start as usize..(end + 1).min(total) as usize].to_vec(), offset: start, total, type_ });
    }
    Err(format!("no blob {id} for {app}"))
}

/// The last byte a request gets (inclusive) within `total`, capped per [`PANEL_BLOB_MAX`] / [`PANEL_RANGE_MAX`].
fn span(range: Option<(u64, Option<u64>)>, total: u64) -> Result<u64, String> {
    if total == 0 {
        return Ok(0);
    }
    match range {
        None if total > PANEL_BLOB_MAX => Err(format!("blob is {total} bytes: a panel reads more than {PANEL_BLOB_MAX} in ranges (<video>, or fetch with a Range header)")),
        None => Ok(total - 1),
        Some((s, _)) if s >= total => Err(format!("range starts at {s}, past the blob's {total} bytes")),
        Some((s, e)) => Ok(e.unwrap_or(u64::MAX).min(total - 1).min(s + PANEL_RANGE_MAX - 1)),
    }
}

/// The fixture's guess from a file name (live blobs carry their own type).
fn mime_of(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Swift's `WKURLSchemeHandler` for `mmux-app://<app>/_blob/<id>`: `[start, end]` (`start < 0`: no
/// Range header; `end < 0`: to the end) as a `malloc`ed buffer (the caller `free`s it), its
/// length in `*out_len`, where it starts in `*out_offset`, the blob's size in `*out_total` and its
/// type (NUL-terminated, truncated to `type_cap`) in `type_buf`. NULL when refused or missing
/// (an empty blob: a 1-byte buffer with `*out_len = 0`). Blocks: call it off the main thread.
///
/// # Safety
/// `app`, `id` are NUL-terminated C strings (or NULL); the out pointers are NULL or writable;
/// `type_buf` has room for `type_cap` bytes.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn mmux_app_panel_blob(app: *const c_char, id: *const c_char, start: i64, end: i64, out_len: *mut usize, out_offset: *mut u64, out_total: *mut u64, type_buf: *mut c_char, type_cap: usize) -> *mut u8 {
    if app.is_null() || id.is_null() || out_len.is_null() || out_offset.is_null() || out_total.is_null() {
        return std::ptr::null_mut();
    }
    let (Ok(app), Ok(id)) = (CStr::from_ptr(app).to_str(), CStr::from_ptr(id).to_str()) else { return std::ptr::null_mut() };
    let Some((i, _)) = current() else { return std::ptr::null_mut() };
    let range = (start >= 0).then(|| (start as u64, (end >= 0).then_some(end as u64)));
    let r = i.rt.block_on(panel_blob(&i, app, id, range));
    let b = match r {
        Ok(b) => b,
        Err(e) => {
            tracing::debug!(%app, blob = %id, err = %e, "apps: panel blob refused");
            return std::ptr::null_mut();
        }
    };
    let p = libc::malloc(b.bytes.len().max(1)) as *mut u8;
    if p.is_null() {
        return p;
    }
    std::ptr::copy_nonoverlapping(b.bytes.as_ptr(), p, b.bytes.len());
    *out_len = b.bytes.len();
    *out_offset = b.offset;
    *out_total = b.total;
    if !type_buf.is_null() && type_cap > 0 {
        let t = b.type_.as_bytes();
        let n = t.len().min(type_cap - 1);
        std::ptr::copy_nonoverlapping(t.as_ptr() as *const c_char, type_buf, n);
        *type_buf.add(n) = 0;
    }
    p
}

/// Swift's `WKScriptMessageHandler`: one bridge message from `panel` (`"<app>/<panel>"`);
/// the reply arrives as `mmux-event:app_panel_reply` `{"panel", "id", "json": {id, ok, value}}`.
/// `MMUX_ERR_INVALID_ARG` (-1) on bad arguments, `-2` with no core.
///
/// # Safety
/// `panel` and `json` are NUL-terminated C strings (or NULL), valid for the call.
#[no_mangle]
pub unsafe extern "C" fn mmux_app_panel_call(panel: *const c_char, json: *const c_char) -> i32 {
    if panel.is_null() || json.is_null() {
        return -1;
    }
    let (Ok(panel), Ok(json)) = (CStr::from_ptr(panel).to_str(), CStr::from_ptr(json).to_str()) else { return -1 };
    let (panel, json) = (panel.to_owned(), json.to_owned());
    let Some((i, _)) = current() else { return -2 };
    let i2 = i.clone();
    i.spawn(async move {
        let reply = panel_call(&i2, &panel, &json).await.unwrap_or_else(|e| json!({"id": null, "ok": false, "value": {"code": panel_err::INVALID, "message": e}}));
        let id = reply.get("id").cloned().unwrap_or(Value::Null);
        i2.send(Out::AppPanelReply(json!({"panel": panel, "id": id, "json": reply}).to_string()));
    });
    0
}

/// Swift's `WKURLSchemeHandler` (`mmux-app://<app>/<path>`): the file's bytes as a
/// `malloc`ed buffer (the caller `free`s it) with its length in `*out_len`; NULL when the
/// path is refused or missing.
///
/// # Safety
/// `app` and `path` are NUL-terminated C strings (or NULL); `out_len` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn mmux_app_panel_file(app: *const c_char, path: *const c_char, out_len: *mut usize) -> *mut u8 {
    if app.is_null() || path.is_null() || out_len.is_null() {
        return std::ptr::null_mut();
    }
    let (Ok(app), Ok(path)) = (CStr::from_ptr(app).to_str(), CStr::from_ptr(path).to_str()) else { return std::ptr::null_mut() };
    let Some((i, _)) = current() else { return std::ptr::null_mut() };
    let Ok(bytes) = panel_file(&i, app, path) else { return std::ptr::null_mut() };
    let p = libc::malloc(bytes.len().max(1)) as *mut u8;
    if p.is_null() {
        return p;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    *out_len = bytes.len();
    p
}

// ---------------------------------------------------------------- ctl

/// The words of a ctl call: `{"words": [..]}` (the CLI's positional args) or the keyed form.
pub(crate) fn words(a: &Value) -> Vec<String> {
    if let Some(w) = a.get("words").and_then(Value::as_array) {
        return w.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect();
    }
    for k in ["install", "restart", "logs", "rollback", "rm"] {
        if let Some(v) = a.get(k).and_then(Value::as_str) {
            let mut w = vec![k.to_owned(), v.to_owned()];
            w.extend(a.get("target").and_then(Value::as_str).map(str::to_owned));
            return w;
        }
    }
    if let Some(c) = a.get("consent").and_then(Value::as_str) {
        return vec!["consent".into(), c.into()];
    }
    if let Some(p) = a.get("panel").and_then(Value::as_str) {
        let call = match a.get("call") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        };
        return vec!["panel".into(), p.into(), "call".into(), call];
    }
    if let (Some(app), Some(path)) = (a.get("file").and_then(Value::as_str), a.get("path").and_then(Value::as_str)) {
        return vec!["file".into(), app.into(), path.into()];
    }
    Vec::new()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !matches!(s.as_str(), "" | "0" | "false" | "no"),
        Some(Value::Number(n)) => n.as_u64() != Some(0),
        _ => false,
    }
}

/// `ctl apps …` (CONTRACTS §12; module doc):
/// - `apps [--json]` → `{apps, consent, status_items, fleet}`
/// - `apps install <src> [--yes]` → the consent plan (sheet opened), or the install report
/// - `apps consent approve|cancel` (also `{"consent": …}`) → the install report / `{approved: false}`
/// - `apps restart|logs|rollback|rm <app> [<role>@<node> | <tree>]`
/// - `apps panel <app>/<panel> call <json>` → the bridge reply `{id, ok, value}`
/// - `apps file <app> <path>` → `{size, text}` (a panel file, path rules as the scheme handler)
/// - `apps file <app> _blob/<id> [bytes=a-b]` → `{size, offset, total, type, sha256, status}` (a blob URL)
pub async fn ctl_apps(i: &Arc<Inner>, a: &Value) -> Result<Value, String> {
    let r = rt(i);
    let w = words(a);
    let yes = truthy(a.get("yes")) || w.iter().any(|x| x == "--yes" || x == "-y");
    let w: Vec<String> = w.into_iter().filter(|x| x != "--yes" && x != "-y" && x != "--json").collect();
    let (w, sets) = split_sets(w)?; // fu-agents: `--set k=v` (install)
    let word = |n: usize| w.get(n).cloned().unwrap_or_default();
    if !sets.is_empty() && word(0) != "install" { // fu-agents
        return Err("--set applies to `apps install` only".into()); // fu-agents
    } // fu-agents
    match word(0).as_str() {
        "" | "list" | "status" => Ok(list(i, &r)),
        "install" => {
            let src = word(1);
            if src.is_empty() {
                return Err("apps install <dir | git+https://…#<sha>> [--yes] [--set k=v]…".into()); // fu-agents: --set
            }
            let live = r.live(i).ok_or("apps install needs the live fleet controller (not in fixture mode)")?;
            let src = match Path::new(&src).canonicalize() {
                Ok(p) if !src.starts_with("git+") => p.display().to_string(),
                _ => src,
            };
            let staged = live.ctl.stage_with(&src, &sets).await.map_err(|e| {
                tracing::error!(err = %e, sets = sets.len(), "apps install: staging failed");
                e.to_string()
            })?; // fu-agents: the sheet's plan carries the --set values
            let plan = live.ctl.plan(&staged).await.map_err(|e| {
                tracing::error!(err = %e, "apps install: planning failed");
                e.to_string()
            })?;
            let app = plan.consent.app.clone();
            if yes || !plan.consent.needs_prompt {
                let t0 = std::time::Instant::now();
                let out = live.ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.map_err(|e| e.to_string());
                match &out {
                    Ok(_) => tracing::info!(app = %app, dur_ms = t0.elapsed().as_millis() as u64, "apps install applied"),
                    Err(e) => tracing::error!(app = %app, err = %e, dur_ms = t0.elapsed().as_millis() as u64, "apps install failed"),
                }
                live.sync(i).await;
                live.refresh().await;
                return out.map(|rep| serde_json::to_value(rep).unwrap_or_default());
            }
            let consent = consent_json(&plan); // f37: + source, exposes
            tracing::info!(app = %app, "apps install: waiting for consent");
            live.pending.lock().unwrap().insert(app.clone(), plan);
            i.apply(Intent::AppConsent { plan: consent.clone() });
            Ok(json!({"app": app, "pending": true, "consent": consent}))
        }
        "consent" => {
            let approved = match word(1).as_str() {
                "approve" => true,
                "cancel" => false,
                other => return Err(format!("apps consent approve|cancel (got `{other}`)")),
            };
            let app = {
                let s = i.st.lock().unwrap();
                s.app.apps.consent.as_ref().and_then(|p| p.get("app")).and_then(Value::as_str).map(str::to_owned)
            };
            let app = app.ok_or("no consent sheet is open")?;
            let (tx, rx) = oneshot::channel();
            r.waiters.lock().unwrap().entry(app.clone()).or_default().push(tx);
            i.apply(Intent::AppConsentAnswer { app: app.clone(), approved, deselected: Vec::new() });
            match tokio::time::timeout(CONSENT_WAIT, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(format!("{app}: consent answer dropped")),
                Err(_) => Err(format!("{app}: install still running after {CONSENT_WAIT:?}")),
            }
        }
        act @ ("restart" | "logs" | "rollback" | "rm") => {
            let app = word(1);
            if app.is_empty() {
                return Err(format!("apps {act} <app> [<role>@<node>]"));
            }
            let target = w.get(2).cloned();
            let msg = match r.live(i) {
                Some(live) => live_action(i, &live, &app, act, target.as_deref()).await?,
                None => fixture_action(i, &r, &app, act, target.as_deref())?,
            };
            if act == "logs" {
                let key = target.map(|t| format!("{app}/{t}")).unwrap_or_default();
                let lines = i.st.lock().unwrap().app.apps.logs.get(&key).cloned().unwrap_or_default();
                return Ok(json!({"key": key, "lines": lines}));
            }
            Ok(json!({"ok": true, "message": msg}))
        }
        "panel" => {
            if word(2) != "call" {
                return Err("apps panel <app>/<panel> call <json>".into());
            }
            panel_call(i, &word(1), &word(3)).await
        }
        // fixture mode: the panel requests the fake fleet answered (`apps requests [<app>]`), oldest first
        "requests" => {
            let fx = rt(i).fixture().ok_or("apps requests: fixture mode only")?;
            let app = word(1);
            let log = fx.requests.lock().unwrap();
            Ok(Value::Array(log.iter().filter(|r| app.is_empty() || r["app"] == app.as_str()).cloned().collect()))
        }
        "file" if word(2).starts_with("_blob/") => {
            // `apps file <app> _blob/<id> [bytes=a-b]`: what the scheme handler serves (§16)
            let range = match word(3) {
                r if r.is_empty() => None,
                r => Some(parse_range(&r, None).ok_or_else(|| format!("bad range {r:?} (bytes=a-b)"))?),
            };
            let b = panel_blob(i, &word(1), &word(2)["_blob/".len()..], range).await?;
            use sha2::Digest;
            let sha: String = sha2::Sha256::digest(&b.bytes).iter().map(|x| format!("{x:02x}")).collect();
            Ok(json!({"size": b.bytes.len(), "offset": b.offset, "total": b.total, "type": b.type_, "sha256": sha, "status": if range.is_some() { 206 } else { 200 }}))
        }
        "file" => {
            let bytes = panel_file(i, &word(1), &word(2))?;
            Ok(json!({"size": bytes.len(), "text": String::from_utf8_lossy(&bytes)}))
        }
        other => Err(format!("apps: unknown `{other}` (list | install | consent | restart | logs | rollback | rm | panel | requests | file)")),
    }
}

/// A controller error as ctl text: the §13 reason is always in it, so the CLI maps it to
/// its exit code (`ctx::ctl_exit`).
fn cerr(e: CtlError) -> String {
    let text = e.to_string();
    match e.reason() {
        Some(r) if !text.contains(&r) => format!("{text} ({r})"),
        _ => text,
    }
}

/// fu-agents: `(key, value)` pairs of `--set`.
type Sets = Vec<(String, String)>;

/// fu-agents: `--set k=v` / `--set=k=v` pairs out of ctl words → (the other words, the sets).
fn split_sets(w: Vec<String>) -> Result<(Vec<String>, Sets), String> {
    let (mut rest, mut sets) = (Vec::new(), Vec::new());
    let mut it = w.into_iter();
    while let Some(x) = it.next() {
        let kv = match x.strip_prefix("--set=") {
            Some(kv) => kv.to_owned(),
            None if x == "--set" => it.next().ok_or("--set needs key=value")?,
            None => {
                rest.push(x);
                continue;
            }
        };
        sets.push(mmux_fleetctl::stage::parse_set(&kv)?);
    }
    Ok((rest, sets))
}

fn arg_str(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn arg_list(a: &Value, k: &str) -> Vec<String> {
    match a.get(k) {
        Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(str::to_owned)).filter(|s| !s.is_empty()).collect(),
        Some(Value::String(s)) => s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// f37: the plan the consent sheet shows: `ConsentPlan` + `source` (as staged: a folder or
/// `git+…#<sha>`) + per machine `exposes` (`<role> <name> :<port>` of the roles placed there).
fn consent_json(plan: &InstallPlan) -> Value {
    let mut v = serde_json::to_value(&plan.consent).unwrap_or_default();
    v["source"] = json!(plan.staged.source);
    v["tree"] = json!(plan.staged.tree); // fu-agents: the bundle this consent installs
    v["config"] = plan_config(plan); // fu-agents: its config values (after `--set`)
    v["commands"] = json!(mmux_fleet::commands::declared(&plan.staged.manifest).iter().map(|c| format!("{} — {}", c.name, c.title)).collect::<Vec<_>>()); // f63
    if let Some(ms) = v.get_mut("machines").and_then(Value::as_object_mut) {
        for (node, m) in ms.iter_mut() {
            let roles = plan.consent.machines.get(node).map(|mc| mc.roles.clone()).unwrap_or_default();
            let ex: Vec<String> = roles
                .iter()
                .filter_map(|r| plan.staged.manifest.roles.get(r).map(|d| (r, d)))
                .flat_map(|(r, d)| d.exposes.iter().map(move |(n, p)| format!("{r} {n} :{p}")))
                .collect();
            m["exposes"] = json!(ex);
        }
    }
    v
}

/// `source` staged with `sets` (fu-agents: `mmux apps install --set k=v` through the app, the same
/// `stage_with` as the headless controller: the values are the bundle's `[config]` defaults, so
/// they are in the tree the plan shows and the consent covers) and planned.
async fn stage_plan(live: &Live, source: &str, sets: &[(String, String)]) -> Result<InstallPlan, String> {
    let src = match Path::new(source).canonicalize() {
        Ok(p) if !source.starts_with("git+") => p.display().to_string(),
        _ => source.to_owned(),
    };
    let staged = live.ctl.stage_with(&src, sets).await.map_err(cerr)?; // fu-agents: sets
    live.ctl.plan(&staged).await.map_err(cerr)
}

/// fu-agents: `set` of a ctl verb: `["k=v", …]` (the CLI's `--set` words, in order) → `(k, v)`.
fn arg_sets(a: &Value) -> Result<Sets, String> {
    match a.get("set") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(v)) => v.iter().map(|x| x.as_str().ok_or_else(|| format!("`set`: want [\"key=value\", …], got {x}")).and_then(mmux_fleetctl::stage::parse_set)).collect(),
        Some(other) => Err(format!("`set`: want [\"key=value\", …], got {other}")),
    }
}

/// fu-agents: the config values the services get (`[config]` defaults after `--set`), as the
/// headless `apps install --json` plan shows them (mmux-cli `plan_json`).
fn plan_config(plan: &InstallPlan) -> Value {
    Value::Object(plan.staged.manifest.config.iter().filter_map(|(k, f)| Some((k.clone(), f.default.clone()?))).collect())
}

fn install_record(ctl: &Controller, app: &str) -> mmux_fleetctl::stage::InstallRecord {
    std::fs::read(ctl.state_dir().join(mmux_fleetctl::stage::INSTALL_DIR).join(format!("{app}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// `(role, node)` targets of `app[/role]` from the placement, limited to `on`.
fn log_targets(ctl: &Controller, spec: &str, on: &[String]) -> Result<(String, Vec<(String, String)>), String> {
    let (app, role) = match spec.split_once('/') {
        Some((a, r)) => (a, Some(r)),
        None => (spec, None),
    };
    let nf = mmux_proto::fleet::reason::NO_INSTANCE;
    let placement = ctl.placement().map(|p| p.1).unwrap_or_default();
    let ap = placement.apps.get(app).ok_or_else(|| format!("{app} is not installed ({nf})"))?;
    if let Some(r) = role.filter(|r| !ap.roles.contains_key(*r)) {
        return Err(format!("{app} has no role {r} ({nf})"));
    }
    let out: Vec<(String, String)> = ap
        .roles
        .iter()
        .filter(|(r, _)| role.is_none_or(|x| x == r.as_str()))
        .flat_map(|(r, rp)| rp.nodes.iter().filter(|n| on.is_empty() || on.contains(n)).map(move |n| (r.clone(), n.clone())))
        .collect();
    if out.is_empty() {
        return Err(format!("{spec} runs nowhere{} ({nf})", if on.is_empty() { String::new() } else { format!(" on {}", on.join(", ")) }));
    }
    Ok((app.to_owned(), out))
}

/// The `apps.*` ctl verbs the `mmux apps|net|fleet` CLI sends when this app's ctl socket
/// answers (f30, `{cmd, args}`). Errors carry a §13 reason when one applies.
/// `apps.install` installs only with `approve: true` (the CLI showed `apps.plan` and got
/// `--yes` or a tty `y`); the app never approves consent for it.
/// `apps.fleet.enroll`: the Mac (the control node) joins the fleet unless it is named in
/// `hosts` or already in the roster.
async fn join_mac(live: &Live, hosts: &[String], failed: &mut Vec<String>) {
    let mac = crate::hosts::local_name();
    if !hosts.contains(&mac) && !live.ctl.roster().is_some_and(|r| r.1.machines.contains_key(&mac)) && live.direct.conn(&mac).is_some() {
        if let Err(e) = live.ctl.enroll(&mac).await {
            failed.push(format!("{mac} (this Mac): {}", cerr(e)));
        }
    }
}

pub async fn ctl_verb(i: &Arc<Inner>, cmd: &str, a: &Value) -> Result<Value, String> {
    use mmux_proto::fleet::reason as rs;
    let live = rt(i).live(i).ok_or_else(|| format!("{cmd} needs the live fleet controller (this app runs in fixture mode)"))?;
    let ctl = &live.ctl;
    let need = |k: &str| arg_str(a, k).ok_or_else(|| format!("{cmd}: missing `{k}`"));
    let out = match cmd {
        "apps.plan" => {
            let plan = stage_plan(&live, &need("source")?, &arg_sets(a)?).await?; // fu-agents: `set`
            return Ok(json!({
                "app": plan.consent.app,
                "version": plan.staged.manifest.version,
                "tree": plan.staged.tree,
                "nodes": plan.nodes,
                "consent": serde_json::to_value(&plan.consent).unwrap_or_default(),
                "warnings": plan.warnings.iter().map(|w| format!("{w:?}")).collect::<Vec<_>>(),
                "config": plan_config(&plan), // fu-agents: the values the services get (after `set`)
            }));
        }
        "apps.install" => {
            let source = need("source")?;
            if !truthy(a.get("approve")) {
                return Err(format!("{source}: consent required ({}): nothing was installed; the CLI approves the plan with --yes or a y on a tty", rs::CONSENT_REQUIRED));
            }
            let plan = stage_plan(&live, &source, &arg_sets(a)?).await?; // fu-agents: `set`
            // fu-agents: the approval was for the plan the CLI showed (`tree`): another bundle (the
            // source changed, other `set` values) is not what was consented to
            if let Some(want) = arg_str(a, "tree").filter(|t| *t != plan.staged.tree) {
                return Err(format!("{source}: the bundle is now tree {} but the approved plan was tree {want} ({}): nothing was installed; plan again", plan.staged.tree, rs::CONSENT_REQUIRED));
            }
            let consent = serde_json::to_value(&plan.consent).unwrap_or_default();
            let rep = ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.map_err(cerr)?;
            json!({"plan": consent, "approved": true, "report": serde_json::to_value(rep).unwrap_or_default()})
        }
        "apps.status" => {
            let mut s = ctl.status().await.map_err(cerr)?;
            // a removed app's stopped instances linger in the supervisors: not an app any more
            let placed: BTreeSet<String> = ctl.placement().map(|p| p.1.apps.keys().cloned().collect()).unwrap_or_default();
            s.apps.retain(|x| placed.contains(&x.name) || x.instances.iter().any(|n| !matches!(n.state, InstanceState::Stopped | InstanceState::Unknown)));
            if let Some(app) = arg_str(a, "app") {
                s.apps.retain(|x| x.name == app);
                if s.apps.is_empty() {
                    return Err(format!("{app} is not installed ({})", rs::NO_INSTANCE));
                }
            }
            return Ok(serde_json::to_value(s).unwrap_or_default());
        }
        "apps.logs" => {
            let (app, targets) = log_targets(ctl, &need("target")?, &arg_list(a, "on"))?;
            let mut logs = Vec::new();
            for (role, node) in targets {
                let r = ctl.logs(&app, &role, &node, 0, LOG_BYTES).await.map_err(cerr)?;
                logs.push(json!({"role": role, "node": node, "lines": r.lines, "next_seq": r.next_seq}));
            }
            return Ok(json!({"app": app, "logs": logs}));
        }
        "apps.jobs.history" => {
            // stored run history of an app's jobs (`role` or `<app>.<role>`), per machine
            let target = need("target")?;
            let (app, role) = match target.split_once(['.', '/']) {
                Some((a, r)) => (a.to_owned(), Some(r.to_owned())),
                None => (target.clone(), arg_str(a, "role")),
            };
            let n = a.get("n").and_then(Value::as_u64).unwrap_or(20) as u32;
            let (app, targets) = log_targets(ctl, &match &role { Some(r) => format!("{app}/{r}"), None => app.clone() }, &arg_list(a, "on"))?;
            let manifest = ctl.apps().get(&app).cloned();
            let mut nodes: Vec<String> = targets.into_iter().filter(|(r, _)| manifest.as_ref().is_some_and(|m| m.roles.get(r).is_some_and(|d| d.is_job()))).map(|(_, n)| n).collect();
            nodes.sort();
            nodes.dedup();
            let mut runs = Vec::new();
            for node in nodes {
                runs.extend(ctl.job_history(&app, role.as_deref(), &node, n).await.map_err(cerr)?);
            }
            runs.sort_by(|x, y| (x.started_ms, &x.id).cmp(&(y.started_ms, &y.id)));
            return Ok(json!({"app": app, "runs": runs}));
        }
        "apps.jobs.log" => {
            // one run's stored output (`run` = id or `last`): the newest match over the job's machines
            let target = need("target")?;
            let run = arg_str(a, "run").unwrap_or_else(|| "last".into());
            let (app, role) = target.split_once(['.', '/']).filter(|(a, r)| !a.is_empty() && !r.is_empty()).ok_or_else(|| format!("{cmd}: want <app>.<role>, got `{target}`"))?;
            let (app, targets) = log_targets(ctl, &format!("{app}/{role}"), &arg_list(a, "on"))?;
            let mut best: Option<mmux_proto::fleet::AppLogsResult> = None;
            let mut err = None;
            for (role, node) in targets {
                match ctl.job_run_log(&app, &role, &node, &run).await {
                    Ok(r) if best.as_ref().is_none_or(|b| r.run.as_ref().map(|x| x.started_ms) > b.run.as_ref().map(|x| x.started_ms)) => best = Some(r),
                    Ok(_) => {}
                    Err(e) => err = Some(cerr(e)),
                }
            }
            let log = best.ok_or_else(|| err.unwrap_or_else(|| format!("{app}/{role}: no stored run {run} ({})", rs::NO_INSTANCE)))?;
            return Ok(json!({"app": app, "log": log}));
        }
        "apps.run" => {
            // a scheduled job now, on every machine it is placed on (or `on`)
            let target = need("target")?;
            let (app, role) = target.split_once(['.', '/']).filter(|(a, r)| !a.is_empty() && !r.is_empty()).ok_or_else(|| format!("{cmd}: want <app>.<role>, got `{target}`"))?;
            let (app, targets) = log_targets(ctl, &format!("{app}/{role}"), &arg_list(a, "on"))?;
            let mut out = Vec::new();
            for (role, node) in targets {
                out.push(serde_json::to_value(ctl.run_job(&app, &role, &node).await.map_err(cerr)?).unwrap_or_default());
            }
            return Ok(json!({"app": app, "runs": out}));
        }
        "apps.rollout" => {
            let app = need("app")?;
            let on = arg_list(a, "on");
            if on.is_empty() {
                return Err(format!("{cmd}: `on` names the canary machines"));
            }
            if let Some(src) = arg_str(a, "source") {
                let staged = ctl.stage(&src).await.map_err(cerr)?;
                if staged.manifest.name != app {
                    return Err(format!("{src} is app {}, not {app}", staged.manifest.name));
                }
            }
            let rep = ctl.rollout_with(&app, &on, Approval { approved: truthy(a.get("approve")), deselected: Vec::new() }).await.map_err(cerr)?;
            serde_json::to_value(rep).unwrap_or_default()
        }
        "apps.rollback" => {
            let app = need("app")?;
            let tree = match arg_str(a, "tree") {
                Some(t) => t,
                None => {
                    let current = ctl.placement().and_then(|p| p.1.apps.get(&app).map(|ap| ap.bundle.clone())).unwrap_or_default();
                    install_record(ctl, &app).history.iter().rev().find(|t| **t != current).cloned().ok_or_else(|| format!("{app} has no earlier version to roll back to"))?
                }
            };
            serde_json::to_value(ctl.rollback(&app, &tree).await.map_err(cerr)?).unwrap_or_default()
        }
        // GH #13: an operator hold on one role (every machine, or one with `node`); the reply is what moved
        "apps.stop" | "apps.start" => {
            let target = need("target")?;
            let (app, role) = target.split_once('/').filter(|(a, r)| !a.is_empty() && !r.is_empty()).ok_or_else(|| format!("{cmd}: want <app>/<role>, got `{target}`"))?;
            let node = arg_str(a, "node");
            let how = if cmd == "apps.stop" { mmux_fleetctl::install::Hold::Stop } else { mmux_fleetctl::install::Hold::Start };
            let rep = ctl.hold(app, role, node.as_deref(), how).await.map_err(cerr)?;
            json!({"app": app, "role": role, "node": node, "held": how == mmux_fleetctl::install::Hold::Stop, "replaced": serde_json::to_value(rep).unwrap_or_default()})
        }
        // live settings (`mmux apps config`): the table, and a change in the signed placement
        "apps.config" => return Ok(serde_json::to_value(ctl.app_config(&need("app")?).map_err(cerr)?).unwrap_or_default()),
        "apps.config.set" => {
            let app = need("app")?;
            let mut set = Vec::new();
            for kv in arg_list(a, "set") {
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("invalid: {kv:?}: want key=value"))?;
                set.push((k.trim().to_owned(), v.to_owned()));
            }
            let edit = mmux_fleet::config::Edit { on: arg_str(a, "on"), set, unset: arg_list(a, "unset") };
            let c = ctl.set_app_config(&app, &edit).await.map_err(cerr)?;
            live.refresh().await; // the Apps tab's settings show the new values
            serde_json::to_value(c).unwrap_or_default()
        }
        "apps.rm" => {
            let app = need("app")?;
            ctl.remove(&app).await.map_err(cerr)?;
            json!({"app": app, "removed": true})
        }
        "apps.revoke" => {
            let (app, node) = (need("app")?, need("on")?);
            let grant: Grant = need("grant")?.parse().map_err(|e| format!("{cmd}: {e}"))?;
            let missing = || format!("{app} is not installed ({})", rs::NO_INSTANCE);
            let (_, policy) = ctl.policy().ok_or_else(missing)?;
            let mut all = policy.consent.clone();
            let c = all.get_mut(&app).ok_or_else(missing)?;
            if !c.grants.get(&node).is_some_and(|gs| gs.contains(&grant)) {
                return Err(format!("{app} was not granted {grant} on {node}"));
            }
            if !c.revoked.insert((node.clone(), grant.clone())) {
                return Ok(json!({"app": app, "grant": grant.to_string(), "on": node, "already": true}));
            }
            let push = ctl.update_docs(mmux_fleetctl::docs::DocUpdate { consent: Some(all), ..Default::default() }).await.map_err(cerr)?;
            json!({"app": app, "grant": grant.to_string(), "on": node, "policy_version": ctl.policy().map_or(0, |p| p.0), "push": serde_json::to_value(push).unwrap_or_default()})
        }
        "apps.secret.set" => {
            let (app, name) = (need("app")?, need("name")?);
            let value = a.get("value").and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or_else(|| format!("{cmd}: empty secret value"))?;
            // never logged or echoed: only its length goes back
            ctl.secrets().set(&app, &name, value).map_err(cerr)?;
            return Ok(json!({"app": app, "name": name, "bytes": value.len()}));
        }
        "apps.net.status" => {
            let mut nodes = arg_list(a, "on");
            if nodes.is_empty() {
                nodes = ctl.roster().map(|r| r.1.machines.keys().cloned().collect()).unwrap_or_default();
            }
            let mut all = Vec::new();
            for n in nodes {
                match ctl.link().call(&n, "net.status", json!({})).await {
                    Ok(mut v) => {
                        if v.get("node").and_then(Value::as_str).is_none_or(str::is_empty) {
                            v["node"] = json!(n);
                        }
                        all.push(v);
                    }
                    Err(e) => all.push(json!({"node": n, "error": cerr(e)})),
                }
            }
            return Ok(json!(all));
        }
        "apps.net.path" => {
            let (from, to) = (need("from")?, need("to")?);
            if ctl.network().is_none() {
                return Err("no network doc yet: `mmux fleet network <network.toml>` signs and pushes one".into());
            }
            let hops = ctl.topology().path(&from, &to).map_err(|e| format!("{e} ({})", rs::NO_ROUTE))?;
            let text = mmux_fleet::network::format_path(&hops, None);
            return Ok(json!({"hops": hops.iter().map(|h| json!({"node": h.node, "via": h.via, "fabric": h.fabric})).collect::<Vec<_>>(), "text": text}));
        }
        "apps.fleet.enroll" => {
            let hosts = arg_list(a, "hosts");
            if hosts.is_empty() {
                return Err(format!("{cmd}: `hosts` is empty"));
            }
            let (mut ok, mut failed) = (Vec::new(), Vec::new());
            // GH #6: `mmux fleet enroll --replace-key` (the CLI confirmed on a tty or with --yes)
            let replace_key = truthy(a.get("replace_key"));
            // the Mac is the control node: it joins first (an enroll of a member is a refresh).
            // With --replace-key it joins after the replace, under the new key: before it, the
            // controller's docs may still be the lost key's (a plain enroll is refused). The
            // Mac's daemon itself is replaced only when it is named in `hosts`.
            if !replace_key {
                join_mac(&live, &hosts, &mut failed).await;
            }
            let mut replaced = false;
            for h in &hosts {
                let r = if replace_key { ctl.enroll_replacing_key(h).await } else { ctl.enroll(h).await };
                match r {
                    Ok(id) => {
                        replaced |= replace_key;
                        ok.push(json!({"host": h, "fingerprint": id.fingerprint, "version": id.version, "caps": id.caps}));
                    }
                    Err(e) => failed.push(format!("{h}: {}", cerr(e))),
                }
            }
            if replace_key {
                join_mac(&live, &hosts, &mut failed).await;
            }
            if replaced {
                // the relay's docs were signed by the lost key: only now may they go
                live.reset_relay(i);
            }
            live.sync(i).await;
            live.refresh().await;
            if !failed.is_empty() {
                return Err(format!("enrolled {}; failed {}", ok.len(), failed.join("; ")));
            }
            let roster = ctl.roster();
            return Ok(json!({"enrolled": ok, "roster_version": roster.as_ref().map_or(0, |r| r.0), "machines": roster.map(|r| r.1.machines.keys().cloned().collect::<Vec<_>>()).unwrap_or_default()}));
        }
        "apps.fleet.label" => {
            let host = need("host")?;
            let given: BTreeSet<String> = arg_list(a, "labels").into_iter().collect();
            let current = ctl.roster().and_then(|r| r.1.machines.get(&host).map(|m| m.labels.clone())).unwrap_or_else(|| ctl.labels_for(&host));
            let labels: BTreeSet<String> = if truthy(a.get("rm")) { current.difference(&given).cloned().collect() } else { current.union(&given).cloned().collect() };
            let moved = ctl.set_labels(&host, labels.clone()).await.map_err(cerr)?;
            json!({"host": host, "labels": labels, "roster_version": ctl.roster().map_or(0, |r| r.0), "replaced": serde_json::to_value(moved).unwrap_or_default()})
        }
        "apps.fleet.network" => {
            let text = a.get("text").and_then(Value::as_str).ok_or_else(|| format!("{cmd}: missing `text`"))?;
            let path = arg_str(a, "path").unwrap_or_else(|| "network.toml".into());
            ctl.set_network(text).await.map_err(|e| format!("{path}: {}", cerr(e)))?;
            json!({"path": path, "network_version": ctl.network().map_or(0, |n| n.0)})
        }
        "apps.fleet.docs" => {
            let policy = ctl.policy().map(|p| p.1).unwrap_or_default();
            return Ok(json!({
                "versions": ctl.doc_versions().iter().map(|(k, v)| (k.as_str().to_owned(), *v)).collect::<BTreeMap<_, _>>(),
                "roster": ctl.roster().map(|r| r.1).unwrap_or_default(),
                "policy": {"rules": policy.rules.iter().map(|r| r.text.clone()).collect::<Vec<_>>(), "consent": policy.consent},
                "placement": ctl.placement().map(|p| p.1).unwrap_or_default(),
                "network": ctl.network().map(|n| n.1),
                // what the Mac relay routes by (GH #6: after --replace-key it follows the new key)
                "relay": crate::relay::live_relay(i).map(|r| {
                    let d = r.fleet();
                    json!({"fleet_pub": d.fleet_pub, "versions": r.fleet_versions(), "roster": d.roster.map(|x| x.1)})
                }),
            }));
        }
        other => return Err(format!("unknown command `{other}` (apps.plan|install|status|logs|rollout|rollback|rm|revoke|secret.set|net.status|net.path|fleet.enroll|fleet.label|fleet.network|fleet.docs)")),
    };
    // a doc change: the relay and the model follow it now, not at the next tick
    live.sync(i).await;
    live.refresh().await;
    Ok(out)
}

fn list(i: &Arc<Inner>, r: &Rt) -> Value {
    let s = i.st.lock().unwrap();
    let mut v = json!({"apps": s.app.apps.apps, "consent": s.app.apps.consent, "status_items": s.app.apps.status_items(), "old_daemons": s.app.apps.old_daemons});
    drop(s);
    if let Some(live) = r.live(i) {
        let roster = live.ctl.roster();
        v["fleet"] = json!({
            "keys": live.keys_kind,
            "roster_version": roster.as_ref().map_or(0, |(v, _)| *v),
            "nodes": roster.map(|(_, r)| r.machines.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
            "control": live.ctl.config().control,
            "pending": live.pending.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
        });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> crate::fixture::Fixture {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
        let v = crate::fixture::read_fixture(&p).unwrap();
        serde_json::from_value(v).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// fixtures/apps.json parses (base three-hosts + two apps), and an old fixture without
    /// `apps` still loads.
    #[test]
    fn apps_fixture() {
        let fx = fixture("apps.json");
        let hosts: Vec<&str> = fx.hosts.iter().map(|h| h.name.as_str()).collect();
        assert!(hosts.contains(&"atlas") && hosts.contains(&"forge") && hosts.contains(&"mbp"), "{hosts:?}");
        let apps = parse_fixture(fx.apps.as_ref().expect("apps")).unwrap();
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["beads-fleet", "fleet-health"]);
        for a in &apps {
            for inst in &a.instances {
                assert!(hosts.contains(&inst.node.as_str()), "{}: node {} is not a fixture host", a.name, inst.node);
                assert_ne!(inst.state, InstanceState::Unknown, "{}/{}@{}", a.name, inst.role, inst.node);
            }
            for st in &a.script {
                assert!(hosts.contains(&st.node.as_str()) && a.instances.iter().any(|x| x.role == st.role && x.node == st.node), "{}: script step {st:?}", a.name);
            }
        }
        let bf = &apps[0];
        let on = |role: &str| -> Vec<&str> { bf.instances.iter().filter(|x| x.role == role).map(|x| x.node.as_str()).collect() };
        assert_eq!(on("server"), ["atlas"]);
        assert_eq!(on("worker"), ["forge", "mbp"]);
        let fh = &apps[1];
        let mut nodes: Vec<&str> = fh.instances.iter().map(|x| x.node.as_str()).collect();
        nodes.sort();
        let mut all = hosts.clone();
        all.sort();
        assert_eq!(nodes, all, "fleet-health runs on every machine");
        let failed = fh.instances.iter().filter(|x| x.state == InstanceState::Failed).count();
        assert_eq!(failed, 1);
        // the board panel's files exist and its entry is inside them
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(bf.files.as_deref().expect("files"));
        for p in &bf.panels {
            assert!(crate::webpanel::read_panel_file(&dir, &p.entry).is_ok(), "{}", p.entry);
        }
        let snap = fixture_snapshot(&apps);
        assert_eq!(snap.old_daemons, ["prod-box"]);
        assert!(snap.wall_ms > 0);

        let old = fixture("three-hosts.json");
        assert!(old.apps.is_none());
        let agents = fixture("agents.json");
        assert!(agents.apps.is_none() && agents.agents.is_some());
    }

    #[test]
    fn fixture_logs_split_streams() {
        let r = fixture_logs(&["sup start".into(), "err boom".into(), "plain".into()], 1000);
        let s: Vec<(LogStream, &str)> = r.lines.iter().map(|l| (l.stream, l.text.as_str())).collect();
        assert_eq!(s, [(LogStream::Sup, "start"), (LogStream::Err, "boom"), (LogStream::Out, "plain")]);
        assert_eq!(r.next_seq, 3);
    }

    // A fake Keychain behind the C callbacks (the real one is never touched by tests).
    static FAKE: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

    extern "C" fn fake_get(service: *const c_char, account: *const c_char, out_len: *mut usize) -> *mut u8 {
        let k = unsafe { format!("{}|{}", CStr::from_ptr(service).to_str().unwrap(), CStr::from_ptr(account).to_str().unwrap()) };
        let Some(v) = FAKE.lock().unwrap().get(&k).cloned() else { return std::ptr::null_mut() };
        unsafe {
            let p = libc::malloc(v.len().max(1)) as *mut u8;
            std::ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
            *out_len = v.len();
            p
        }
    }

    extern "C" fn fake_set(service: *const c_char, account: *const c_char, value: *const u8, len: usize) -> i32 {
        let k = unsafe { format!("{}|{}", CStr::from_ptr(service).to_str().unwrap(), CStr::from_ptr(account).to_str().unwrap()) };
        let v = unsafe { std::slice::from_raw_parts(value, len).to_vec() };
        FAKE.lock().unwrap().insert(k, v);
        0
    }

    #[test]
    fn keychain_providers_go_through_the_callbacks() {
        mmux_set_secret_provider(None, None);
        assert!(KeychainKeys.fleet_key().is_err(), "no provider registered → no key");
        mmux_set_secret_provider(Some(fake_get), Some(fake_set));
        let k1 = KeychainKeys.fleet_key().unwrap();
        let k2 = KeychainKeys.fleet_key().unwrap();
        assert_eq!(k1.public(), k2.public(), "created once, then read back");
        assert!(FAKE.lock().unwrap().contains_key("mmux.fleet|fleet-key"));
        assert_eq!(KeychainSecrets.get("beads", "TOKEN"), None);
        KeychainSecrets.set("beads", "TOKEN", "s3cret").unwrap();
        assert_eq!(KeychainSecrets.get("beads", "TOKEN").as_deref(), Some("s3cret"));
        mmux_set_secret_provider(None, None);
    }

    // f37: the sheet's plan carries where the bundle comes from and the ports placed roles expose
    #[test]
    fn consent_json_adds_source_and_exposes() {
        let mut plan = InstallPlan::default();
        plan.staged.source = "git+https://example.com/a/b#0123456789abcdef0123456789abcdef01234567".into();
        let mut role = mmux_fleet::types::Role::default();
        role.exposes.insert("ui".into(), 8080);
        plan.staged.manifest.roles.insert("server".into(), role);
        plan.staged.manifest.roles.insert("worker".into(), Default::default());
        for (node, r) in [("atlas", "server"), ("forge", "worker")] {
            plan.consent.machines.insert(node.into(), mmux_fleet::types::MachineConsent { roles: vec![r.into()], ..Default::default() });
        }
        let v = consent_json(&plan);
        assert_eq!(v["source"], plan.staged.source.as_str());
        assert_eq!(v["machines"]["atlas"]["exposes"], json!(["server ui :8080"]));
        assert_eq!(v["machines"]["forge"]["exposes"], json!([]));
    }

    #[test]
    fn fu_agents_set_words_and_args() {
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, sets) = split_sets(w(&["install", "/x", "--set", "workers=5", "--set=loud=true"])).unwrap();
        assert_eq!(rest, ["install", "/x"]);
        assert_eq!(sets, [("workers".to_owned(), "5".to_owned()), ("loud".to_owned(), "true".to_owned())]);
        assert!(split_sets(w(&["install", "/x", "--set"])).is_err());
        assert!(split_sets(w(&["install", "/x", "--set", "novalue"])).is_err());
        assert_eq!(arg_sets(&json!({"set": ["a=1", "b=x=y"]})).unwrap(), [("a".to_owned(), "1".to_owned()), ("b".to_owned(), "x=y".to_owned())]);
        assert!(arg_sets(&json!({})).unwrap().is_empty());
        assert!(arg_sets(&json!({"set": "a=1"})).is_err() && arg_sets(&json!({"set": [1]})).is_err());
    }

    #[test]
    fn words_forms() {
        assert_eq!(words(&json!({"words": ["install", "/x", "--yes"]})), ["install", "/x", "--yes"]);
        assert_eq!(words(&json!({"consent": "approve"})), ["consent", "approve"]);
        assert_eq!(words(&json!({"panel": "a/p", "call": {"id": 1}})), ["panel", "a/p", "call", r#"{"id":1}"#]);
        assert_eq!(words(&json!({"logs": "a", "target": "server@atlas"})), ["logs", "a", "server@atlas"]);
    }
}
