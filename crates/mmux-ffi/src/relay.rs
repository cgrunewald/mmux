//! The relay inside the app (docs/relay.html "UI"; harness/CONTRACTS.md "App").
//!
//! ```text
//!  live:    Inner.hosts ─► AppNodes (Nodes) ─► mmux_relay::Relay::start(nodes, relay.toml, "mac")
//!           relay.toml (polled like config_watch) ─► Relay::set_config | Relay::config_error
//!           Relay::events() ─► Intent::RelayEvent{event}        (toasts, live feed fold)
//!                          └─► dirty ─► Relay::state() ─► Intent::Relay{snapshot}   (≤ 4/s)
//!  fixture: <fixture>.json "relay": "relay.json" | {..}
//!           snapshot ─► Intent::Relay · events[after_ms] ─► Intent::RelayEvent + Intent::Relay
//!  effects: RelayKillBridge ─► Relay::kill_bridge (fixture: scripted `bridge_down killed`)
//!           RelayOpenConfig ─► `inspector open file <local>:<relay.toml>` (created, commented, if missing)
//! ```
//!
//! Decision (bead 15): the live relay always starts and attaches to every node,
//! even without a relay.toml, so durable messages queue and ack correctly; with
//! no rules it routes nothing (deny by default) and the tab shows its empty
//! state. A relay.toml that fails to parse keeps the active config and reports
//! `ConfigError` (at launch: deny all + the error).
//!
//! Every snapshot carries [`RelaySnapshot::utc_offset_min`] (the Mac's zone, from
//! `localtime_r`) so feed times print local.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use mmux_core::conn::HostConn;
use mmux_model::command::{Command, InspectorCmd};
use mmux_model::relay::{RelayModel, RelaySnapshot};
use mmux_model::store::Intent;
use mmux_relay::{policy, Nodes, Relay, RelayConfig, RelayState};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{broadcast, watch, Notify};

use crate::core::Inner;
use crate::types::CoreMode;

/// relay.toml poll interval (same as config.toml's).
pub const POLL: Duration = crate::config_watch::POLL;
/// Minimum gap between two `Intent::Relay` snapshots (≤ 4/s).
pub const SNAPSHOT_GAP: Duration = Duration::from_millis(250);
/// The node name the app's relay announces in `relay.attach`.
pub const RELAY_NAME: &str = "mac";

/// What `relay config` writes when relay.toml does not exist yet.
pub const TEMPLATE: &str = "\
# mmux relay: who may send what to whom (docs/relay.html).
# Deny by default: nothing is delivered until a rule allows it.
# Rule: '<src> -> <dst> <cap>[, <cap>...]'; src/dst = node name, mac or *;
# cap = topic:<pattern> | port:<n> | port:*
#
# allow = [
#   \"forge -> atlas topic:deploy.**\",
#   \"atlas -> forge port:5432\",
#   \"* -> mac topic:notify.*\",
# ]
#
# [[bridge]]
# from = \"atlas:5432\"   # listen on atlas 127.0.0.1:5432
# to = \"forge:5432\"     # connect to forge 127.0.0.1:5432
#
# [push]
# atlas = [\"~/mmux-hooks/db\"]
";

// ---------------------------------------------------------------- registry

/// Per-core relay runtime (the core has no field for it: one registry entry per `Inner`).
struct AppRelay {
    core: Weak<Inner>,
    mode: Mode,
}

enum Mode {
    Live {
        relay: Relay,
        dirty: Arc<Notify>,
    },
    /// Scripted: the model is the "relay" (same fold the app does), so kill and
    /// events change it like a live relay would.
    Fixture { model: Mutex<RelayModel> },
}

static RELAYS: Mutex<Vec<Arc<AppRelay>>> = Mutex::new(Vec::new());

fn register(i: &Arc<Inner>, mode: Mode) -> Arc<AppRelay> {
    let r = Arc::new(AppRelay { core: Arc::downgrade(i), mode });
    let mut all = RELAYS.lock().unwrap();
    all.retain(|r| r.core.strong_count() > 0 && !std::ptr::eq(r.core.as_ptr(), Arc::as_ptr(i)));
    all.push(r.clone());
    r
}

fn find(i: &Arc<Inner>) -> Option<Arc<AppRelay>> {
    RELAYS.lock().unwrap().iter().find(|r| std::ptr::eq(r.core.as_ptr(), Arc::as_ptr(i))).cloned()
}

/// The running live relay of this core (tests, ctl).
pub fn live_relay(i: &Arc<Inner>) -> Option<Relay> {
    find(i).and_then(|r| match &r.mode {
        Mode::Live { relay, .. } => Some(relay.clone()),
        Mode::Fixture { .. } => None,
    })
}

// ---------------------------------------------------------------- snapshot

/// The Mac's UTC offset in minutes right now (MST → -420).
pub fn utc_offset_min() -> i32 {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return 0;
    }
    (tm.tm_gmtoff / 60) as i32
}

/// `RelayState` → the model's mirror (`serde_json`: field names are the contract).
pub fn snapshot(state: &RelayState, utc_offset_min: i32) -> RelaySnapshot {
    let mut s: RelaySnapshot = serde_json::to_value(state).and_then(serde_json::from_value).unwrap_or_default();
    s.utc_offset_min = utc_offset_min;
    s
}

// ------------------------------------------------------------------- nodes

/// [`Nodes`] over the app's live hosts (fixture fakes excluded): a host is a node
/// once it has connected (its `HostConn` reconnects by itself); `changed` bumps
/// when a host is added or its handle replaced (reconnect click / auto retry).
pub struct AppNodes {
    i: Weak<Inner>,
    gen: watch::Sender<u64>,
    seen: Mutex<Vec<(String, usize, bool)>>,
}

impl AppNodes {
    pub fn new(i: &Arc<Inner>) -> Arc<AppNodes> {
        let n = Arc::new(AppNodes { i: Arc::downgrade(i), gen: watch::channel(0).0, seen: Mutex::default() });
        n.refresh();
        n
    }

    fn handles(&self) -> Vec<Arc<crate::core::HostHandle>> {
        let Some(i) = self.i.upgrade() else { return Vec::new() };
        let mut v: Vec<_> = i.hosts.lock().unwrap().values().filter(|h| h.fake.is_none()).cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// Re-read the host map; bump `changed` if the set, a handle or the local host changed.
    pub fn refresh(&self) {
        let sig: Vec<(String, usize, bool)> = self.handles().iter().map(|h| (h.name.clone(), Arc::as_ptr(h) as usize, h.local)).collect();
        let mut seen = self.seen.lock().unwrap();
        if *seen != sig {
            *seen = sig;
            drop(seen);
            self.gen.send_modify(|g| *g += 1);
        }
    }
}

impl Nodes for AppNodes {
    fn get(&self, name: &str) -> Option<HostConn> {
        self.handles().into_iter().find(|h| h.name == name).map(|h| h.conn.clone())
    }
    fn names(&self) -> Vec<String> {
        self.handles().into_iter().map(|h| h.name.clone()).collect()
    }
    fn local(&self) -> Option<String> {
        self.handles().into_iter().find(|h| h.local).map(|h| h.name.clone())
    }
    fn changed(&self) -> watch::Receiver<u64> {
        self.gen.subscribe()
    }
}

// ------------------------------------------------------------------- start

/// Start the app's relay once at startup: live mode runs a real [`Relay`];
/// fixture mode plays the fixture's `"relay"` entry (nothing if it has none).
pub fn start(i: &Arc<Inner>) {
    match &i.mode {
        CoreMode::Live { .. } => start_live(i),
        CoreMode::Fixture { path, .. } => {
            if let Err(e) = start_fixture(i, Path::new(path)) {
                i.toast_pub(format!("relay fixture: {e}"), "error");
            }
        }
    }
}

/// relay.toml text: missing → `""` (deny all); other read errors → Err.
fn read_config(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn start_live(i: &Arc<Inner>) {
    use mmux_relay::lock::{LockError, RelayLock, APP, FILE}; // f58
    match RelayLock::acquire(&crate::apps::fleet_state_dir().join(FILE), APP) { // f58: one relay per user
        Ok(l) => i.spawn(async move { let _held = l; std::future::pending::<()>().await }), // f58: held while this core runs
        Err(LockError::Held(h)) => return { tracing::warn!(holder = %h, "relay: lock held elsewhere; the app's relay is off"); i.toast_pub(format!("relay: {h}; the app's relay is off (stop that relay, then reopen the app)"), "error") }, // f58
        Err(e) => tracing::warn!(err = %e, "relay lock failed; starting the app's relay anyway"), // f58
    } // f58
    let path = policy::default_path();
    let first = read_config(&path);
    let (cfg, err) = match first.as_deref().map_err(|e| e.clone()).and_then(|t| policy::parse(t).map_err(|e| e.to_string())) {
        Ok(c) => (c, None),
        Err(e) => (RelayConfig::default(), Some(e)),
    };
    let nodes = AppNodes::new(i);
    let relay = {
        let _g = i.rt.enter();
        Relay::start(nodes.clone(), cfg, RELAY_NAME)
    };
    match &err {
        Some(e) => {
            tracing::warn!(path = %path.display(), err = %e, "relay: config has errors; using defaults");
            relay.config_error(e);
        }
        None => tracing::info!(path = %path.display(), "relay: started"),
    }
    let dirty = Arc::new(Notify::new());
    register(i, Mode::Live { relay: relay.clone(), dirty: dirty.clone() });
    // subscribe before anything else can emit
    let events = relay.events();
    dirty.notify_one();
    watch_nodes(i, nodes);
    forward_events(i, events, dirty.clone());
    push_snapshots(i, relay.clone(), dirty);
    watch_config(i, relay, path, first.ok());
}

/// Hosts are inserted / replaced by hosts.rs right before it publishes their state:
/// re-read the map on every published state (and once a second as a fallback).
fn watch_nodes(i: &Arc<Inner>, nodes: Arc<AppNodes>) {
    let mut seq = i.state_seq.subscribe();
    i.spawn(async move {
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(1), seq.changed()).await;
            if nodes.i.strong_count() == 0 {
                return;
            }
            nodes.refresh();
        }
    });
}

fn forward_events(i: &Arc<Inner>, mut rx: broadcast::Receiver<mmux_relay::RelayEvent>, dirty: Arc<Notify>) {
    let w = Arc::downgrade(i);
    i.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let Some(i) = w.upgrade() else { return };
                    if let Ok(event) = serde_json::to_value(&ev) {
                        i.apply(Intent::RelayEvent { event });
                    }
                    dirty.notify_one();
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!(dropped = n, "relay: event feed lagged");
                    dirty.notify_one()
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// `Notify` keeps one permit: any number of events between two snapshots → one snapshot.
fn push_snapshots(i: &Arc<Inner>, relay: Relay, dirty: Arc<Notify>) {
    let w = Arc::downgrade(i);
    i.spawn(async move {
        loop {
            dirty.notified().await;
            let Some(i) = w.upgrade() else { return };
            i.apply(Intent::Relay { snapshot: RelaySnapshot { clock_offset_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64) - i.now_ms() as i64, ..snapshot(&relay.state(), utc_offset_min()) } });
            drop(i);
            tokio::time::sleep(SNAPSHOT_GAP).await;
        }
    });
}

/// Poll relay.toml like config.toml (mtime/size, then content): parsed → `set_config`,
/// broken → `config_error` (the active config stays), removed → empty config.
fn watch_config(i: &Arc<Inner>, relay: Relay, path: PathBuf, mut last_text: Option<String>) {
    let w = Arc::downgrade(i);
    let meta = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()));
    let mut last = meta(&path);
    i.spawn(async move {
        loop {
            tokio::time::sleep(POLL).await;
            if w.strong_count() == 0 {
                return;
            }
            let m = meta(&path);
            if m == last {
                continue;
            }
            last = m;
            match read_config(&path) {
                Ok(text) => {
                    if last_text.as_deref() == Some(text.as_str()) {
                        continue;
                    }
                    last_text = Some(text.clone());
                    match policy::parse(&text) {
                        Ok(cfg) => {
                            tracing::info!(path = %path.display(), "relay: config reloaded");
                            relay.set_config(cfg)
                        }
                        Err(e) => {
                            tracing::warn!(path = %path.display(), err = %e, "relay: config reload has errors; keeping the active config");
                            relay.config_error(&e.to_string())
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(path = %path.display(), err = %e, "relay: config unreadable");
                    last_text = None;
                    relay.config_error(&e);
                }
            }
        }
    });
}

// ----------------------------------------------------------------- fixture

/// `fixtures/relay.json`: a snapshot and scripted events.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RelayFixture {
    /// `RelayState` as JSON (+ `utc_offset_min`; default 0 = UTC).
    pub snapshot: RelaySnapshot,
    pub events: Vec<RelayFixtureEvent>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RelayFixtureEvent {
    /// Delay from startup; 0 = applied before the first frame.
    pub after_ms: u64,
    /// Feed time (unix ms); default = the newest feed time + 1 s.
    pub t_ms: Option<u64>,
    /// A `RelayEvent` as JSON (`{"type": "routed", ..}`).
    pub event: Value,
}

/// The fixture's `"relay"` entry: a path (relative to the fixture file) or inline.
pub fn load_fixture(fixture: &Path) -> Result<Option<RelayFixture>, String> {
    let text = std::fs::read_to_string(fixture).map_err(|e| format!("{}: {e}", fixture.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", fixture.display()))?;
    let (v, from) = match v.get("relay") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(p)) => {
            let p = fixture.parent().unwrap_or(Path::new(".")).join(p);
            let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            (serde_json::from_str::<Value>(&t).map_err(|e| format!("{}: {e}", p.display()))?, p.display().to_string())
        }
        Some(v) => (v.clone(), format!("{} \"relay\"", fixture.display())),
    };
    serde_json::from_value(v).map(Some).map_err(|e| format!("{from}: {e}"))
}

fn start_fixture(i: &Arc<Inner>, path: &Path) -> Result<(), String> {
    let Some(fx) = load_fixture(path)? else { return Ok(()) };
    let mut model = RelayModel::default();
    model.apply_snapshot(fx.snapshot);
    i.apply(Intent::Relay { snapshot: model.snapshot.clone() });
    let r = register(i, Mode::Fixture { model: Mutex::new(model) });
    let (now, later): (Vec<_>, Vec<_>) = fx.events.into_iter().partition(|e| e.after_ms == 0);
    for e in now {
        play(i, &r, e);
    }
    if later.is_empty() {
        return Ok(());
    }
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let t0 = tokio::time::Instant::now();
        for e in later {
            tokio::time::sleep_until(t0 + Duration::from_millis(e.after_ms)).await;
            let Some(i) = w.upgrade() else { return };
            play(&i, &r, e);
        }
    });
    Ok(())
}

/// One scripted event, the way a live one reaches the store: `RelayEvent`, then the
/// relay's state (here: the event folded at its scripted time).
fn play(i: &Arc<Inner>, r: &AppRelay, e: RelayFixtureEvent) {
    let Mode::Fixture { model } = &r.mode else { return };
    let snap = {
        let mut m = model.lock().unwrap();
        let t = e.t_ms.unwrap_or_else(|| m.snapshot.feed.last().map_or(0, |f| f.t_ms + 1000));
        m.apply_event(&e.event, t);
        m.snapshot.clone()
    };
    i.apply(Intent::RelayEvent { event: e.event });
    i.apply(Intent::Relay { snapshot: snap });
}

// ----------------------------------------------------------------- effects

/// `Effect::RelayKillBridge`.
pub fn kill_bridge(i: &Arc<Inner>, id: &str) {
    let Some(r) = find(i) else {
        i.toast_pub(format!("relay: no bridge {id} (relay not running)"), "warn");
        return;
    };
    match &r.mode {
        Mode::Live { relay, dirty } => {
            let _g = i.rt.enter();
            relay.kill_bridge(id);
            dirty.notify_one();
        }
        Mode::Fixture { model } => {
            let up = model.lock().unwrap().snapshot.bridges.iter().any(|b| b.id == id && b.up);
            if up {
                let event = serde_json::json!({"type": "bridge_down", "id": id, "reason": "killed"});
                play(i, &r, RelayFixtureEvent { event, ..Default::default() });
            }
        }
    }
}

/// `Effect::RelayOpenConfig`: open `relay.toml` in the inspector as a file tab on the
/// local host, creating a commented one if missing (live mode only: a fixture never
/// writes to disk).
pub fn open_config(i: &Arc<Inner>) {
    let live = matches!(i.mode, CoreMode::Live { .. });
    let path = if live { policy::default_path() } else { PathBuf::from("~/.config/mmux/relay.toml") };
    if live && !path.exists() {
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| {
            use std::io::Write;
            // create_new: never clobber a file that appeared meanwhile
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?.write_all(TEMPLATE.as_bytes())
        });
        if let Err(e) = made {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                i.toast_pub(format!("relay.toml {}: {e}", path.display()), "error");
                return;
            }
        }
    }
    let local = i.st.lock().unwrap().app.hosts.values().find(|h| h.local).map(|h| h.name.clone());
    let p = path.display().to_string();
    let target = match local {
        Some(h) => format!("{h}:{p}"),
        None => p,
    };
    let cmd = Command::Inspector(InspectorCmd::Open { kind: "file".into(), target });
    i.apply(Intent::Command { text: cmd.to_string() });
}
