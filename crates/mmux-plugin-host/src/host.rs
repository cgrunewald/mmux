//! The plugin host: registry state, lazy process activation, request routing.
//!
//! Bus (docs/relay.html "Plugin bus", used by `mmuxd::busplugins`):
//!
//! ```text
//!  Bus sink ─ bus_signal(plugin, msg) ─► activate (lazy) ─► event{topic:"bus.message", data: BusMsg}  (bounded queue)
//!           ─ bus_request(plugin, msg) ► activate (lazy) ─► request bus.request{msg} ─► reply | RpcError
//!                                                           (rpc_timeout, or the msg ttl if shorter)
//!  plugin ─ bus.publish ─► access_for → `bus.publish` permission ─► PluginRequest → daemon (Bus::call)
//!  install / enable / disable / crash-disable / load_dir ─► changed() bumps → sinks rebuilt
//! ```
//!
//! Plugin → host (requests and notifications, `bus.publish` included) pass [`crate::limits`] first: over the
//! in-flight cap or the token bucket → `Busy` (a notification is dropped), one warning per window; over the
//! limit for `abuse_after` → the plugin is stopped and disabled ("plugin X stopped: too many requests").

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use mmux_plugin_sdk::framing::nonblocking::{read_message, write_message};
use mmux_plugin_sdk::jsonrpc::{self, JsonRpcError, Message};
use mmux_plugin_sdk::protocol::{self as proto, method, FsReadResult, HostInfo, InitializeParams, InitializeResult};
use mmux_plugin_sdk::view::{ValidateCtx, View};
use mmux_plugin_sdk::{NotifyLevel, Permission};
use mmux_proto::events::{PluginNotify, PluginViewUpdated};
use mmux_proto::methods::{Empty, PluginCommandResult, PluginListResult};
use mmux_proto::model::{PluginInfo, PluginViewContent};
use mmux_proto::relay::BusMsg;
use mmux_proto::value::to_value;
use mmux_proto::{Call, ErrorCode, EventData, RpcError, Value};
use serde_json::{json, Value as Json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot};

use crate::convert::{json_to_mp, mp_to_json};
use crate::limits::{Admit, Limiter, Over, RequestLimits, RequestStats};
use crate::manifest::{Manifest, Runtime};
use crate::policy::{access_for, activation_matches, event_allowed, implied_subscriptions, Access, Trigger};
use crate::process::{self, ProcLimits};
use crate::registry::{self, PluginState, StateFile};

#[cfg(feature = "wasm")]
mod wasm;

/// Max bytes `fs.read` returns.
const FS_READ_CAP: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// `~/.local/share/mmux/plugins` in the daemon.
    pub plugins_dir: PathBuf,
    /// Enabled flags + grants. Default `<plugins_dir>/.state.json`.
    pub state_file: PathBuf,
    /// Host→plugin request timeout (spec: 5 s).
    pub rpc_timeout: Duration,
    /// Max time one write to a plugin's stdin may take. A plugin that stops
    /// reading for this long is wedged and gets killed (review-2 F1).
    pub write_timeout: Duration,
    /// Per-plugin queue of undelivered events. When it is full the event is
    /// dropped for that plugin and the plugin is marked lagging; the event
    /// bus never waits on a plugin.
    pub event_queue: usize,
    /// Default RSS cap (plugin may lower/raise via `[limits] memory_mb`).
    pub memory_limit_bytes: u64,
    /// Default RLIMIT_CPU seconds.
    pub cpu_limit_secs: u64,
    /// Optional RLIMIT_AS for every plugin (off by default; breaks V8).
    pub address_space_limit: Option<u64>,
    /// RSS watchdog poll interval.
    pub watchdog_interval: Duration,
    /// Crash-loop rule: `crash_limit` crashes within `crash_window` disables the plugin.
    pub crash_limit: usize,
    pub crash_window: Duration,
    /// Plugin→host requests: token bucket rate per second and size, in-flight cap per plugin (a plugin's
    /// `[limits]` may change them up to the `max_*` ceilings), and how long a plugin may stay over the limit
    /// before it is stopped and disabled (docs/fuzzing.md F12).
    pub request_rate: u32,
    pub request_burst: u32,
    pub max_in_flight: u32,
    pub max_request_rate: u32,
    pub max_request_burst: u32,
    pub max_in_flight_ceiling: u32,
    pub abuse_after: Duration,
    /// Extra environment for every plugin process.
    pub env: Vec<(String, String)>,
    pub host_name: String,
    pub host_version: String,
}

impl HostConfig {
    /// The request limits of a plugin with manifest `m`.
    pub fn request_limits(&self, m: &Manifest) -> RequestLimits {
        let pick = |own: Option<u32>, default: u32, ceiling: u32| own.unwrap_or(default).clamp(1, ceiling.max(1));
        RequestLimits {
            rate: f64::from(pick(m.limits.requests_per_sec, self.request_rate, self.max_request_rate)),
            burst: f64::from(pick(m.limits.request_burst, self.request_burst, self.max_request_burst)),
            max_in_flight: pick(m.limits.max_in_flight, self.max_in_flight, self.max_in_flight_ceiling) as usize,
            abuse_after: self.abuse_after,
        }
    }

    pub fn new(plugins_dir: impl Into<PathBuf>) -> Self {
        let plugins_dir = plugins_dir.into();
        HostConfig {
            state_file: plugins_dir.join(".state.json"),
            plugins_dir,
            rpc_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            event_queue: 256,
            memory_limit_bytes: 512 * 1024 * 1024,
            cpu_limit_secs: 3600,
            address_space_limit: None,
            watchdog_interval: Duration::from_millis(250),
            crash_limit: 3,
            crash_window: Duration::from_secs(60),
            request_rate: 200,
            request_burst: 400,
            max_in_flight: 64,
            max_request_rate: 2000,
            max_request_burst: 4000,
            max_in_flight_ceiling: 512,
            abuse_after: Duration::from_secs(10),
            env: vec![],
            host_name: "mmuxd".into(),
            host_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// A plugin→daemon call that passed the permission check. The daemon executes
/// `method` (a §6 method name, or `pane.decorate`) and answers on `reply`.
#[derive(Debug)]
pub struct PluginRequest {
    pub plugin: String,
    pub method: String,
    pub params: Value,
    pub reply: oneshot::Sender<Result<Value, RpcError>>,
}

impl PluginRequest {
    /// Decode into a typed [`Call`] (`Call::Unknown` for `pane.decorate`).
    pub fn call(&self) -> Result<Call, mmux_proto::ProtoError> { Call::decode(&self.method, &self.params) }
}

/// An enabled plugin on the bus: its signal and request patterns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusPlugin {
    pub name: String,
    /// `signal:<pattern>` activation entries.
    pub on: Vec<String>,
    /// `[bus] serve`.
    pub serve: Vec<String>,
}

/// A bus message as the plugin sees it (`data` as JSON).
fn bus_msg_json(m: &BusMsg) -> Json {
    let sdk = proto::BusMsg {
        id: m.id.clone(),
        topic: m.topic.clone(),
        kind: m.kind,
        from: m.from.clone(),
        to: m.to.clone(),
        data: mp_to_json(&m.data),
        durable: m.durable,
        ttl_ms: m.ttl_ms,
        sent_ms: m.sent_ms,
        hops: m.hops,
    };
    serde_json::to_value(sdk).expect("bus msg serializes")
}

/// Receivers the daemon drains.
pub struct HostChannels {
    pub requests: mpsc::Receiver<PluginRequest>,
    /// `plugin.view_updated` and `plugin.notify` events for subscribed clients.
    pub events: mpsc::UnboundedReceiver<EventData>,
}

#[derive(Clone)]
pub struct PluginHost {
    inner: Arc<Inner>,
}

struct Inner {
    cfg: HostConfig,
    slots: Mutex<BTreeMap<String, Arc<Slot>>>,
    state: Mutex<StateFile>,
    requests: mpsc::Sender<PluginRequest>,
    events: mpsc::UnboundedSender<EventData>,
    roots: RwLock<Vec<PathBuf>>,
    /// Bumped whenever the set of enabled plugins or their manifests may have
    /// changed (bus sinks are rebuilt on it).
    changed: tokio::sync::watch::Sender<u64>,
}

struct Slot {
    name: String,
    meta: Mutex<SlotMeta>,
    current: Mutex<Option<Arc<Running>>>,
    /// Serializes activation so concurrent triggers start one process.
    activating: tokio::sync::Mutex<()>,
}

struct SlotMeta {
    manifest: Manifest,
    dir: PathBuf,
    crashes: VecDeque<Instant>,
}

type Pending = HashMap<i64, oneshot::Sender<Result<Json, JsonRpcError>>>;

struct Running {
    plugin: String,
    /// Process plugins: the process-group leader. 0 for WASM plugins.
    pid: u32,
    /// Process plugins: stdin. `None` for WASM plugins (their worker thread
    /// drains the out queue itself).
    writer: Option<tokio::sync::Mutex<ChildStdin>>,
    /// WASM plugins: set to interrupt the guest (checked on every epoch tick).
    wasm_kill: Option<Arc<AtomicBool>>,
    pending: Mutex<Pending>,
    next_id: AtomicI64,
    subscriptions: Mutex<Vec<String>>,
    grants: BTreeSet<Permission>,
    views: Vec<String>,
    exited: AtomicBool,
    stopping: AtomicBool,
    kill_reason: Mutex<Option<String>>,
    last_stderr: Mutex<Option<String>>,
    exit_rx: tokio::sync::watch::Receiver<bool>,
    /// Everything written to the plugin's stdin goes through this queue, in
    /// order, drained by the per-plugin writer task (events, requests,
    /// responses). Events are capped at `event_cap` queued at a time.
    out_tx: mpsc::UnboundedSender<Out>,
    queued_events: AtomicUsize,
    event_cap: usize,
    /// Events dropped because the queue was full.
    dropped: AtomicU64,
    /// Set while the plugin is dropping events (cleared once it catches up).
    lagging: AtomicBool,
    write_timeout: Duration,
    /// Plugin→host request limits.
    limiter: Limiter,
    /// Stopped for too many requests (once).
    abuse_stopped: AtomicBool,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

/// One queued write to a plugin's stdin.
enum Out {
    Msg(Vec<u8>),
    /// Counts against the event cap.
    Event(Vec<u8>),
    /// Wakes an idle WASM worker so it notices `wasm_kill`.
    Wake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enqueued {
    Queued,
    Dropped,
    StartedLagging,
}

/// Event-delivery health of a running plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventStats {
    /// Events dropped because the plugin's queue was full.
    pub dropped: u64,
    /// Currently dropping (queue full, not yet drained).
    pub lagging: bool,
    /// Events waiting in the queue.
    pub queued: usize,
}

fn from_jrpc(e: JsonRpcError) -> RpcError { RpcError::new(e.proto_code(), e.message) }

impl Running {
    fn live(&self) -> bool { !self.exited.load(Ordering::SeqCst) }

    /// Force-stop the plugin: SIGKILL the process group, or interrupt the
    /// WASM guest (epoch callback) and wake its worker.
    fn kill(&self) {
        if self.pid > 0 {
            process::kill_group(self.pid);
        }
        if let Some(k) = &self.wasm_kill {
            k.store(true, Ordering::SeqCst);
            let _ = self.out_tx.send(Out::Wake);
        }
    }

    /// Complete a pending host→plugin request.
    fn resolve(&self, id: &Json, result: Result<Json, JsonRpcError>) {
        if let Some(tx) = id.as_i64().and_then(|i| self.pending.lock().unwrap().remove(&i)) {
            let _ = tx.send(result);
        }
    }

    /// One queued event was handled (written or run); clears `lagging` once drained.
    fn event_done(&self) {
        if self.queued_events.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.lagging.store(false, Ordering::Relaxed);
        }
    }

    /// Queue a message (request/response) for the writer task. Never waits.
    fn send(&self, m: &Message) -> Result<(), JsonRpcError> {
        self.out_tx.send(Out::Msg(m.to_bytes())).map_err(|_| JsonRpcError::internal("plugin input closed"))
    }

    /// Write one frame to stdin, bounded by `write_timeout`: a plugin that
    /// stops reading is killed instead of wedging its queue forever.
    async fn write_now(&self, bytes: &[u8]) -> Result<(), ()> {
        let Some(writer) = &self.writer else { return Err(()) };
        let write = async {
            let mut w = writer.lock().await;
            write_message(&mut *w, bytes).await
        };
        match tokio::time::timeout(self.write_timeout, write).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                tracing::debug!("plugin {}: write: {e}", self.plugin);
                Err(())
            }
            Err(_) => {
                let why = format!("stopped reading its input for {:?} (wedged)", self.write_timeout);
                tracing::warn!("plugin {}: {why}; killing", self.plugin);
                self.kill_reason.lock().unwrap().get_or_insert(why);
                self.kill();
                Err(())
            }
        }
    }

    /// Queue an event without waiting. Past `event_cap` queued events the
    /// event is dropped for this plugin; the first drop marks it lagging.
    fn enqueue_event(&self, m: Message) -> Enqueued {
        if !self.live() {
            return Enqueued::Dropped;
        }
        if self.queued_events.fetch_add(1, Ordering::SeqCst) >= self.event_cap {
            self.queued_events.fetch_sub(1, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return if self.lagging.swap(true, Ordering::Relaxed) { Enqueued::Dropped } else { Enqueued::StartedLagging };
        }
        if self.out_tx.send(Out::Event(m.to_bytes())).is_err() {
            self.queued_events.fetch_sub(1, Ordering::SeqCst);
            return Enqueued::Dropped;
        }
        Enqueued::Queued
    }

    async fn request(&self, method: &str, params: Json, timeout: Duration) -> Result<Json, JsonRpcError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if !self.live() {
            self.pending.lock().unwrap().remove(&id);
            return Err(JsonRpcError::internal("plugin exited"));
        }
        if let Err(e) = self.send(&Message::request(id, method, params)) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(JsonRpcError::internal("plugin exited")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(JsonRpcError::new(
                    jsonrpc::TIMEOUT,
                    format!("plugin `{}` did not answer `{method}` within {timeout:?}", self.plugin),
                ))
            }
        }
    }

    fn fail_pending(&self) {
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(JsonRpcError::internal("plugin exited")));
        }
    }

    fn subscribed(&self, topic: &str) -> bool {
        self.subscriptions.lock().unwrap().iter().any(|p| mmux_proto::methods::topic_matches(p, topic))
    }
}

impl PluginHost {
    pub fn new(cfg: HostConfig) -> (PluginHost, HostChannels) {
        let (rtx, rrx) = mpsc::channel(256);
        let (etx, erx) = mpsc::unbounded_channel();
        let state = StateFile::load(&cfg.state_file).unwrap_or_else(|e| {
            tracing::warn!("plugin state {}: {e}; starting empty", cfg.state_file.display());
            StateFile::default()
        });
        let inner = Inner {
            cfg,
            slots: Mutex::new(BTreeMap::new()),
            state: Mutex::new(state),
            requests: rtx,
            events: etx,
            roots: RwLock::new(vec![]),
            changed: tokio::sync::watch::channel(0).0,
        };
        (PluginHost { inner: Arc::new(inner) }, HostChannels { requests: rrx, events: erx })
    }

    pub fn config(&self) -> &HostConfig { &self.inner.cfg }

    /// Bumps after `load_dir`, `install`, `enable*`, `disable` and a crash-loop
    /// disable: anything that can change [`PluginHost::bus_plugins`].
    pub fn changed(&self) -> tokio::sync::watch::Receiver<u64> { self.inner.changed.subscribe() }

    fn bump(&self) { self.inner.changed.send_modify(|n| *n += 1); }

    // ------------------------------------------------------------ registry

    /// Scan `plugins_dir`, (re)load manifests, then start enabled plugins whose
    /// activation includes `*`/`startup`. Bad manifests are logged and skipped.
    pub async fn load_dir(&self) -> Vec<PluginInfo> {
        let dir = self.inner.cfg.plugins_dir.clone();
        let (found, errs) = tokio::task::spawn_blocking(move || registry::scan(&dir)).await.unwrap_or_default();
        let bad = errs.len();
        for e in errs {
            tracing::warn!("plugin: {e}");
        }
        let names: BTreeSet<String> = found.iter().map(|(_, m)| m.name.clone()).collect();
        tracing::debug!(found = names.len(), bad, "plugin dir scanned");
        let gone: Vec<Arc<Slot>> = {
            let mut slots = self.inner.slots.lock().unwrap();
            let gone = slots.iter().filter(|(n, _)| !names.contains(*n)).map(|(_, s)| s.clone()).collect();
            slots.retain(|n, _| names.contains(n));
            for (dir, m) in found {
                self.upsert_slot(&mut slots, dir, m);
            }
            gone
        };
        for s in gone {
            tracing::info!(plugin = %s.name, "plugin removed from the plugins dir; stopping");
            self.stop_slot(&s).await;
        }
        self.start_startup_plugins().await;
        self.bump();
        self.list()
    }

    fn upsert_slot(&self, slots: &mut BTreeMap<String, Arc<Slot>>, dir: PathBuf, m: Manifest) {
        match slots.get(&m.name) {
            Some(s) => {
                let mut meta = s.meta.lock().unwrap();
                meta.manifest = m;
                meta.dir = dir;
            }
            None => {
                let name = m.name.clone();
                slots.insert(
                    name.clone(),
                    Arc::new(Slot {
                        name,
                        meta: Mutex::new(SlotMeta { manifest: m, dir, crashes: VecDeque::new() }),
                        current: Mutex::new(None),
                        activating: tokio::sync::Mutex::new(()),
                    }),
                );
            }
        }
    }

    async fn start_startup_plugins(&self) {
        for s in self.slots() {
            let eager = activation_matches(&s.meta.lock().unwrap().manifest.activation, Trigger::Startup);
            if eager && self.plugin_state(&s.name).enabled {
                if let Err(e) = self.activate(&s).await {
                    tracing::warn!("plugin {}: startup activation failed: {e}", s.name);
                }
            }
        }
    }

    fn slots(&self) -> Vec<Arc<Slot>> { self.inner.slots.lock().unwrap().values().cloned().collect() }

    fn slot(&self, name: &str) -> Result<Arc<Slot>, RpcError> {
        self.inner
            .slots
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| rpc(ErrorCode::NotFound, format!("no plugin `{name}`")))
    }

    fn plugin_state(&self, name: &str) -> PluginState {
        self.inner.state.lock().unwrap().plugins.get(name).cloned().unwrap_or_default()
    }

    fn update_state(&self, name: &str, f: impl FnOnce(&mut PluginState)) -> Result<(), RpcError> {
        let mut st = self.inner.state.lock().unwrap();
        f(st.plugins.entry(name.to_owned()).or_default());
        st.save(&self.inner.cfg.state_file).map_err(|e| rpc(ErrorCode::Internal, format!("save plugin state: {e}")))
    }

    fn info(&self, s: &Slot) -> PluginInfo {
        let meta = s.meta.lock().unwrap();
        let st = self.plugin_state(&s.name);
        let running = s.current.lock().unwrap().as_ref().is_some_and(|r| r.live());
        let m = &meta.manifest;
        PluginInfo {
            name: m.name.clone(),
            version: m.version.clone(),
            enabled: st.enabled,
            running,
            activation: m.activation.clone(),
            permissions: m.permissions.iter().map(|p| p.to_string()).collect(),
            commands: m.contributes.commands.clone(),
            views: m.contributes.views.clone(),
        }
    }

    /// `plugin.list`.
    pub fn list(&self) -> Vec<PluginInfo> { self.slots().iter().map(|s| self.info(s)).collect() }

    /// Granted permissions of a plugin.
    pub fn grants(&self, name: &str) -> BTreeSet<Permission> { self.plugin_state(name).grants }

    /// Whether the host disabled the plugin itself, and why.
    pub fn disabled_reason(&self, name: &str) -> Option<String> { self.plugin_state(name).disabled_reason }

    /// True while the plugin's process is alive.
    pub fn is_running(&self, name: &str) -> bool {
        self.slot(name).ok().and_then(|s| s.current.lock().unwrap().clone()).is_some_and(|r| r.live())
    }

    /// PID of the running process (tests, diagnostics).
    pub fn pid(&self, name: &str) -> Option<u32> {
        self.slot(name)
            .ok()
            .and_then(|s| s.current.lock().unwrap().clone())
            .filter(|r| r.live() && r.pid > 0)
            .map(|r| r.pid)
    }

    /// `plugin.install{source}`: copy a local dir or clone a git URL into
    /// `plugins_dir/<name>`. New plugins start disabled with no grants (the user
    /// approves permissions on enable). Reinstalling keeps grants that the new
    /// manifest still declares.
    pub async fn install(&self, source: &str) -> Result<PluginInfo, RpcError> {
        let dir = self.inner.cfg.plugins_dir.clone();
        let src = source.to_owned();
        let (staging, m) = tokio::task::spawn_blocking(move || registry::stage(&dir, &src))
            .await
            .map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| {
                tracing::warn!(err = %e, "plugin install: staging failed");
                e
            })
            .map_err(|e| match e {
                registry::InstallError::NotFound(_) => rpc(ErrorCode::NotFound, e.to_string()),
                registry::InstallError::Manifest(_) => rpc(ErrorCode::InvalidParams, e.to_string()),
                _ => rpc(ErrorCode::Internal, e.to_string()),
            })?;
        if let Ok(s) = self.slot(&m.name) {
            self.stop_slot(&s).await;
        }
        let dir = self.inner.cfg.plugins_dir.clone();
        let name = m.name.clone();
        let dst = tokio::task::spawn_blocking(move || registry::commit(&dir, &staging, &name))
            .await
            .map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| {
                tracing::warn!(plugin = %m.name, err = %e, "plugin install: commit failed");
                rpc(ErrorCode::Internal, format!("install: {e}"))
            })?;
        tracing::info!(plugin = %m.name, version = %m.version, "plugin installed");
        let declared: BTreeSet<Permission> = m.permissions.iter().copied().collect();
        self.update_state(&m.name, |st| st.grants.retain(|g| declared.contains(g)))?;
        let name = m.name.clone();
        {
            let mut slots = self.inner.slots.lock().unwrap();
            self.upsert_slot(&mut slots, dst, m);
        }
        let s = self.slot(&name)?;
        if self.plugin_state(&name).enabled {
            s.meta.lock().unwrap().crashes.clear();
        }
        self.bump();
        Ok(self.info(&s))
    }

    /// `plugin.enable`: enable and grant every permission the manifest declares.
    pub async fn enable(&self, name: &str) -> Result<(), RpcError> {
        let all = self.slot(name)?.meta.lock().unwrap().manifest.permissions.clone();
        self.enable_with_grants(name, &all).await
    }

    /// Enable with an explicit grant set (must be a subset of the manifest's).
    pub async fn enable_with_grants(&self, name: &str, grants: &[Permission]) -> Result<(), RpcError> {
        let s = self.slot(name)?;
        let declared = s.meta.lock().unwrap().manifest.permissions.clone();
        if let Some(g) = grants.iter().find(|g| !declared.contains(g)) {
            return Err(rpc(ErrorCode::InvalidParams, format!("`{name}` does not declare permission `{g}`")));
        }
        // Grant changes apply to a fresh process.
        if self.plugin_state(name).grants != grants.iter().copied().collect() {
            self.stop_slot(&s).await;
        }
        self.update_state(name, |st| {
            st.enabled = true;
            st.grants = grants.iter().copied().collect();
            st.disabled_reason = None;
        })?;
        s.meta.lock().unwrap().crashes.clear();
        tracing::info!(plugin = %name, grants = grants.len(), "plugin enabled");
        self.bump();
        let eager = activation_matches(&s.meta.lock().unwrap().manifest.activation, Trigger::Startup);
        if eager {
            self.activate(&s).await?;
        }
        Ok(())
    }

    /// `plugin.disable`: stop the process and persist `enabled = false`.
    pub async fn disable(&self, name: &str) -> Result<(), RpcError> {
        let s = self.slot(name)?;
        self.update_state(name, |st| st.enabled = false)?;
        tracing::info!(plugin = %name, "plugin disabled");
        self.bump();
        self.stop_slot(&s).await;
        Ok(())
    }

    /// Worktree roots `fs.read` is limited to (set by the daemon as worktrees change).
    pub fn set_worktree_roots(&self, roots: Vec<PathBuf>) {
        let canon = roots.into_iter().map(|r| r.canonicalize().unwrap_or(r)).collect();
        *self.inner.roots.write().unwrap() = canon;
    }

    /// Stop every running plugin (daemon shutdown).
    pub async fn shutdown_all(&self) {
        for s in self.slots() {
            self.stop_slot(&s).await;
        }
    }

    // ---------------------------------------------------------- dispatch

    /// Deliver a daemon event: lazily start enabled plugins whose activation
    /// matches, then queue `event{topic, data}` for every running plugin
    /// subscribed to `topic` that holds the permission the topic needs
    /// (default deny, see [`crate::policy::event_access`]).
    ///
    /// Never waits on a running plugin: delivery goes through the plugin's
    /// bounded queue, and a full queue drops the event for that plugin only
    /// (it is marked lagging). Only a lazy activation (bounded by
    /// `rpc_timeout`) is awaited.
    pub async fn dispatch_event(&self, topic: &str, data: &Value) {
        let jdata = mp_to_json(data);
        let mut set = tokio::task::JoinSet::new();
        for s in self.slots() {
            let st = self.plugin_state(&s.name);
            if !st.enabled || !event_allowed(topic, &st.grants) {
                continue;
            }
            let running = s.current.lock().unwrap().clone().filter(|r| r.live());
            if let Some(r) = running {
                self.deliver(&r, topic, &jdata);
                continue;
            }
            let matches = activation_matches(&s.meta.lock().unwrap().manifest.activation, Trigger::Event { topic, data: &jdata });
            if !matches {
                continue;
            }
            let this = self.clone();
            let topic = topic.to_owned();
            let jdata = jdata.clone();
            set.spawn(async move {
                match this.activate(&s).await {
                    Ok(r) => this.deliver(&r, &topic, &jdata),
                    Err(e) => tracing::warn!("plugin {}: activation on {topic} failed: {e}", s.name),
                }
            });
        }
        while set.join_next().await.is_some() {}
    }

    fn deliver(&self, r: &Running, topic: &str, data: &Json) {
        if !r.subscribed(topic) || !event_allowed(topic, &r.grants) {
            return;
        }
        self.push(r, topic, data);
    }

    fn push(&self, r: &Running, topic: &str, data: &Json) -> bool {
        match r.enqueue_event(Message::notification(method::EVENT, json!({"topic": topic, "data": data}))) {
            Enqueued::Queued => true,
            Enqueued::Dropped => false,
            Enqueued::StartedLagging => {
                tracing::warn!("plugin {} is lagging: event queue full, dropping events", r.plugin);
                self.emit_notify(
                    &r.plugin,
                    NotifyLevel::Warn,
                    format!("Plugin `{}` is not keeping up; some events were dropped", r.plugin),
                );
                false
            }
        }
    }

    /// Queue an event for one running plugin, regardless of its subscriptions
    /// (used for streams the plugin asked for, e.g. `pane.output` after
    /// `pane.attach`). `false` = not running or dropped (lagging).
    pub fn push_event(&self, plugin: &str, topic: &str, data: Json) -> bool {
        match self.slot(plugin).ok().and_then(|s| s.current.lock().unwrap().clone()).filter(|r| r.live()) {
            Some(r) => self.push(&r, topic, &data),
            None => false,
        }
    }

    /// Event-delivery stats of the running process (None if not running).
    pub fn event_stats(&self, name: &str) -> Option<EventStats> {
        let r = self.slot(name).ok().and_then(|s| s.current.lock().unwrap().clone()).filter(|r| r.live())?;
        Some(EventStats {
            dropped: r.dropped.load(Ordering::Relaxed),
            lagging: r.lagging.load(Ordering::Relaxed),
            queued: r.queued_events.load(Ordering::SeqCst),
        })
    }

    /// Plugin→host request counters of the running plugin (None if not running).
    pub fn request_stats(&self, name: &str) -> Option<RequestStats> {
        let r = self.slot(name).ok().and_then(|s| s.current.lock().unwrap().clone()).filter(|r| r.live())?;
        Some(r.limiter.stats())
    }

    // --------------------------------------------------------------- bus

    /// Enabled plugins with `signal:` activations or `[bus] serve` patterns.
    pub fn bus_plugins(&self) -> Vec<BusPlugin> {
        self.slots()
            .iter()
            .filter(|s| self.plugin_state(&s.name).enabled)
            .filter_map(|s| {
                let meta = s.meta.lock().unwrap();
                let (on, serve) = (meta.manifest.signal_patterns(), meta.manifest.serve_patterns());
                (!on.is_empty() || !serve.is_empty()).then(|| BusPlugin { name: s.name.clone(), on, serve })
            })
            .collect()
    }

    /// Deliver a bus signal to `plugin` as `event{topic:"bus.message", data: msg}`,
    /// starting it first if it is not running. Needs a matching `signal:`
    /// activation (else `NotFound`); a disabled plugin is `PermissionDenied`;
    /// a full event queue drops the signal (`Busy`).
    pub async fn bus_signal(&self, plugin: &str, msg: &BusMsg) -> Result<(), RpcError> {
        let s = self.slot(plugin)?;
        if !activation_matches(&s.meta.lock().unwrap().manifest.activation, Trigger::Signal(&msg.topic)) {
            return Err(rpc(ErrorCode::NotFound, format!("plugin `{plugin}` does not subscribe to {}", msg.topic)));
        }
        let r = self.activate(&s).await?;
        if self.push(&r, proto::BUS_MESSAGE_TOPIC, &bus_msg_json(msg)) {
            Ok(())
        } else {
            Err(rpc(ErrorCode::Busy, format!("plugin `{plugin}` dropped {} (event queue full)", msg.topic)))
        }
    }

    /// Ask `plugin` to answer a bus request (`bus.request{msg}`), starting it
    /// first if needed. The plugin's result is the reply; its error, a crash
    /// (`Internal`, "plugin exited") or no answer within `rpc_timeout` (or the
    /// message's `ttl_ms` if shorter; `Timeout`) is the error.
    pub async fn bus_request(&self, plugin: &str, msg: &BusMsg) -> Result<Value, RpcError> {
        let s = self.slot(plugin)?;
        let serves = s.meta.lock().unwrap().manifest.serve_patterns();
        if !serves.iter().any(|p| mmux_proto::relay::topic_matches(p, &msg.topic)) {
            return Err(rpc(ErrorCode::NotFound, format!("no handler for {}", msg.topic)));
        }
        let r = self.activate(&s).await?;
        let mut timeout = self.inner.cfg.rpc_timeout;
        if msg.ttl_ms > 0 {
            timeout = timeout.min(Duration::from_millis(msg.ttl_ms));
        }
        match r.request(method::BUS_REQUEST, json!({ "msg": bus_msg_json(msg) }), timeout).await {
            Ok(v) => Ok(json_to_mp(&v)),
            Err(e) if e.code == jsonrpc::TIMEOUT => Err(rpc(ErrorCode::Timeout, e.message)),
            Err(e) => Err(from_jrpc(e)),
        }
    }

    /// `plugin.command`: run a declared command (activating the plugin if needed).
    pub async fn command(&self, plugin: &str, id: &str, args: &Value, ctx: &Value) -> Result<PluginCommandResult, RpcError> {
        let s = self.slot(plugin)?;
        if !s.meta.lock().unwrap().manifest.has_command(id) {
            return Err(rpc(ErrorCode::NotFound, format!("plugin `{plugin}` has no command `{id}`")));
        }
        let r = self.activate(&s).await?;
        let params = json!({"id": id, "args": mp_to_json(args), "context": ctx_json(ctx)});
        let out = r.request(method::COMMAND, params, self.inner.cfg.rpc_timeout).await.map_err(from_jrpc)?;
        Ok(PluginCommandResult { result: json_to_mp(&out) })
    }

    /// `plugin.view`: render a declared view and validate it against the schema.
    pub async fn view(&self, plugin: &str, view: &str, ctx: &Value) -> Result<PluginViewContent, RpcError> {
        let s = self.slot(plugin)?;
        let (decl, commands) = {
            let meta = s.meta.lock().unwrap();
            let d = meta
                .manifest
                .view(view)
                .cloned()
                .ok_or_else(|| rpc(ErrorCode::NotFound, format!("plugin `{plugin}` has no view `{view}`")))?;
            (d, meta.manifest.command_ids())
        };
        let r = self.activate(&s).await?;
        let params = json!({"id": view, "context": ctx_json(ctx)});
        let out = r.request(method::VIEW_RENDER, params, self.inner.cfg.rpc_timeout).await.map_err(from_jrpc)?;
        let v = View::parse_and_validate(out, ValidateCtx { kind: decl.kind, commands: &commands })
            .map_err(|e| rpc(ErrorCode::InvalidParams, format!("plugin `{plugin}` returned an invalid view: {e}")))?;
        let content = json_to_mp(&serde_json::to_value(&v).expect("view serializes"));
        Ok(PluginViewContent { plugin: plugin.into(), view: view.into(), kind: decl.kind, content })
    }

    /// Serve a `plugin.*` daemon method (`plugin.list/install/enable/disable/command/view`).
    /// Returns `None` for any other call.
    pub async fn handle_call(&self, call: &Call) -> Option<Result<Value, RpcError>> {
        fn enc<T: serde::Serialize>(r: Result<T, RpcError>) -> Result<Value, RpcError> {
            r.and_then(|t| to_value(&t).map_err(|e| e.to_rpc()))
        }
        Some(match call {
            Call::PluginList(_) => enc(Ok(PluginListResult { plugins: self.list() })),
            Call::PluginInstall(p) => enc(self.install(&p.source).await),
            Call::PluginEnable(p) => enc(self.enable(&p.plugin).await.map(|_| Empty {})),
            Call::PluginDisable(p) => enc(self.disable(&p.plugin).await.map(|_| Empty {})),
            Call::PluginCommand(p) => enc(self.command(&p.plugin, &p.command, &p.args, &Value::Nil).await),
            Call::PluginView(p) => enc(self.view(&p.plugin, &p.view, &p.context).await),
            _ => return None,
        })
    }

    // -------------------------------------------------------- processes

    /// Return the live process, starting it (spawn + `initialize`) if needed.
    async fn activate(&self, s: &Arc<Slot>) -> Result<Arc<Running>, RpcError> {
        let _g = s.activating.lock().await;
        if let Some(r) = s.current.lock().unwrap().clone().filter(|r| r.live()) {
            return Ok(r);
        }
        let st = self.plugin_state(&s.name);
        if !st.enabled {
            let why = st.disabled_reason.map(|r| format!(" ({r})")).unwrap_or_default();
            return Err(rpc(ErrorCode::PermissionDenied, format!("plugin `{}` is disabled{why}", s.name)));
        }
        let (m, dir) = {
            let meta = s.meta.lock().unwrap();
            (meta.manifest.clone(), meta.dir.clone())
        };
        let started = Instant::now();
        let r = match m.runtime {
            Runtime::Process => self.start_process(s, &m, &dir, &st.grants)?,
            #[cfg(feature = "wasm")]
            Runtime::Wasm => wasm::start(self, s, &m, &dir, &st.grants).await?,
            #[cfg(not(feature = "wasm"))]
            Runtime::Wasm => {
                return Err(rpc(
                    ErrorCode::Internal,
                    format!("plugin `{}` needs the WASM runtime; this mmuxd was built without the `wasm` feature", m.name),
                ))
            }
        };
        let pid = r.pid;
        let res = self.initialize(s, r, &m, &st.grants).await;
        let dur_ms = started.elapsed().as_millis() as u64;
        match &res {
            Ok(_) => tracing::info!(plugin = %s.name, runtime = ?m.runtime, pid, dur_ms, "plugin started"),
            Err(e) => tracing::warn!(plugin = %s.name, runtime = ?m.runtime, dur_ms, err = %e, "plugin failed to start"),
        }
        res
    }

    /// Shared per-plugin state for a fresh process or WASM instance. Returns
    /// the out-queue receiver (drained by the transport) and the exit signal.
    fn new_running(
        &self,
        m: &Manifest,
        grants: &BTreeSet<Permission>,
        pid: u32,
        writer: Option<tokio::sync::Mutex<ChildStdin>>,
        wasm_kill: Option<Arc<AtomicBool>>,
    ) -> (Arc<Running>, mpsc::UnboundedReceiver<Out>, tokio::sync::watch::Sender<bool>) {
        let cfg = &self.inner.cfg;
        let (exit_tx, exit_rx) = tokio::sync::watch::channel(false);
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Out>();
        let r = Arc::new(Running {
            plugin: m.name.clone(),
            pid,
            writer,
            wasm_kill,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            subscriptions: Mutex::new(vec![]),
            grants: grants.clone(),
            views: m.contributes.views.iter().map(|v| v.id.clone()).collect(),
            exited: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            kill_reason: Mutex::new(None),
            last_stderr: Mutex::new(None),
            exit_rx,
            out_tx,
            queued_events: AtomicUsize::new(0),
            event_cap: cfg.event_queue.max(1),
            dropped: AtomicU64::new(0),
            lagging: AtomicBool::new(false),
            write_timeout: cfg.write_timeout,
            limiter: Limiter::new(cfg.request_limits(m), Instant::now()),
            abuse_stopped: AtomicBool::new(false),
        });
        (r, out_rx, exit_tx)
    }

    /// Spawn a process plugin and its stdin/stdout/stderr/exit/RSS tasks.
    fn start_process(
        &self,
        s: &Arc<Slot>,
        m: &Manifest,
        dir: &Path,
        grants: &BTreeSet<Permission>,
    ) -> Result<Arc<Running>, RpcError> {
        let cfg = &self.inner.cfg;
        let limits = ProcLimits {
            memory_bytes: m.limits.memory_mb.map(|mb| mb * 1024 * 1024).unwrap_or(cfg.memory_limit_bytes),
            cpu_secs: m.limits.cpu_secs.unwrap_or(cfg.cpu_limit_secs),
            address_space_bytes: cfg.address_space_limit,
        };
        let mut env = cfg.env.clone();
        env.push(("MMUX_PLUGIN_NAME".into(), m.name.clone()));
        env.push(("MMUX_PLUGIN_DIR".into(), dir.display().to_string()));
        let mut child = process::spawn(&m.program(dir), &m.exec[1..], dir, &env, limits)
            .map_err(|e| {
                tracing::warn!(plugin = %m.name, err = %e, "plugin spawn failed");
                rpc(ErrorCode::Internal, format!("spawn plugin `{}` ({}): {e}", m.name, m.exec[0]))
            })?;
        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let (r, mut out_rx, exit_tx) =
            self.new_running(m, grants, pid, Some(tokio::sync::Mutex::new(stdin)), None);

        // writer: the only task writing stdin. A write that times out kills
        // the plugin (see `Running::write_now`).
        let rr = r.clone();
        tokio::spawn(async move {
            let mut exit = rr.exit_rx.clone();
            loop {
                let o = tokio::select! {
                    o = out_rx.recv() => o,
                    _ = exit.wait_for(|x| *x) => None,
                };
                let ok = match o {
                    None => break,
                    Some(Out::Msg(b)) => rr.write_now(&b).await,
                    Some(Out::Event(b)) => {
                        let r = rr.write_now(&b).await;
                        rr.event_done();
                        r
                    }
                    Some(Out::Wake) => Ok(()),
                };
                if ok.is_err() {
                    break;
                }
            }
        });

        // stdout: responses + plugin→host calls.
        let (host, rr) = (self.clone(), r.clone());
        tokio::spawn(async move {
            let mut rd = BufReader::new(stdout);
            loop {
                match read_message(&mut rd).await {
                    Ok(Some(body)) => host.on_plugin_message(&rr, &body).await,
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!("plugin {}: bad frame: {e}; killing", rr.plugin);
                        *rr.kill_reason.lock().unwrap() = Some(format!("protocol error: {e}"));
                        rr.kill();
                        break;
                    }
                }
            }
        });
        // stderr: log, keep the last line for crash reports.
        let rr = r.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                tracing::debug!(plugin = %rr.plugin, "stderr: {l}");
                if !l.trim().is_empty() {
                    *rr.last_stderr.lock().unwrap() = Some(l);
                }
            }
        });
        // exit watcher.
        let (host, rr, slot) = (self.clone(), r.clone(), s.clone());
        tokio::spawn(async move {
            let status = child.wait().await;
            rr.exited.store(true, Ordering::SeqCst);
            rr.fail_pending();
            process::kill_group(rr.pid); // reap any stragglers in the group
            let _ = exit_tx.send(true);
            host.on_exit(&slot, &rr, status.ok()).await;
        });
        // memory watchdog.
        let (rr, every, cap) = (r.clone(), cfg.watchdog_interval, limits.memory_bytes);
        tokio::spawn(async move {
            let mut exit = rr.exit_rx.clone();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(every) => {}
                    _ = exit.changed() => break,
                }
                if !rr.live() {
                    break;
                }
                if let Some(rss) = process::rss_bytes(rr.pid) {
                    if rss > cap {
                        *rr.kill_reason.lock().unwrap() =
                            Some(format!("memory limit exceeded ({} MiB > {} MiB)", rss >> 20, cap >> 20));
                        process::kill_group(rr.pid);
                        break;
                    }
                }
            }
        });

        Ok(r)
    }

    /// `initialize` handshake (both runtimes); on success the instance becomes
    /// the slot's current one.
    async fn initialize(
        &self,
        s: &Arc<Slot>,
        r: Arc<Running>,
        m: &Manifest,
        grants: &BTreeSet<Permission>,
    ) -> Result<Arc<Running>, RpcError> {
        let cfg = &self.inner.cfg;
        let init = InitializeParams {
            host: HostInfo { name: cfg.host_name.clone(), version: cfg.host_version.clone() },
            api_version: proto::API_VERSION,
            plugin: m.name.clone(),
            permissions: grants.iter().copied().collect(),
        };
        let res = r.request(method::INITIALIZE, serde_json::to_value(&init).unwrap(), cfg.rpc_timeout).await;
        let res = match res {
            Ok(v) => serde_json::from_value::<InitializeResult>(if v.is_null() { json!({}) } else { v })
                .map_err(|e| JsonRpcError::invalid_params(format!("bad initialize result: {e}"))),
            Err(e) => Err(e),
        };
        match res {
            Ok(ir) => {
                let subs = if ir.subscriptions.is_empty() { implied_subscriptions(&m.activation) } else { ir.subscriptions };
                *r.subscriptions.lock().unwrap() = subs;
                *s.current.lock().unwrap() = Some(r.clone());
                Ok(r)
            }
            Err(e) => {
                // A plugin that can't finish the handshake counts as a crash.
                if r.live() {
                    r.kill_reason.lock().unwrap().get_or_insert_with(|| format!("initialize failed: {}", e.message));
                    r.kill();
                }
                let mut exit = r.exit_rx.clone();
                let _ = tokio::time::timeout(Duration::from_secs(2), exit.wait_for(|x| *x)).await;
                Err(rpc(e.proto_code(), format!("plugin `{}` failed to start: {}", m.name, e.message)))
            }
        }
    }

    async fn stop_slot(&self, s: &Arc<Slot>) {
        let _g = s.activating.lock().await;
        let Some(r) = s.current.lock().unwrap().take() else { return };
        if !r.live() {
            return;
        }
        r.stopping.store(true, Ordering::SeqCst);
        if let Err(e) = r.request(method::SHUTDOWN, Json::Null, Duration::from_secs(1)).await {
            tracing::debug!(plugin = %s.name, err = %e.message, "plugin shutdown request failed");
        }
        let mut exit = r.exit_rx.clone();
        if tokio::time::timeout(Duration::from_secs(1), exit.wait_for(|x| *x)).await.is_err() {
            tracing::warn!(plugin = %s.name, "plugin ignored shutdown; killing");
            r.kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), exit.wait_for(|x| *x)).await;
        }
    }

    async fn on_exit(&self, s: &Arc<Slot>, r: &Arc<Running>, status: Option<std::process::ExitStatus>) {
        if r.stopping.load(Ordering::SeqCst) {
            return;
        }
        let reason = r.kill_reason.lock().unwrap().clone().unwrap_or_else(|| describe_exit(status));
        let reason = match r.last_stderr.lock().unwrap().clone() {
            Some(l) => format!("{reason}; stderr: {l}"),
            None => reason,
        };
        let cfg = &self.inner.cfg;
        let crashes = {
            let mut meta = s.meta.lock().unwrap();
            let now = Instant::now();
            meta.crashes.push_back(now);
            while meta.crashes.front().is_some_and(|t| now.duration_since(*t) > cfg.crash_window) {
                meta.crashes.pop_front();
            }
            meta.crashes.len()
        };
        tracing::warn!("plugin {} exited: {reason} ({crashes} recent crashes)", s.name);
        if crashes >= cfg.crash_limit {
            let why = format!("crashed {crashes} times in {}s: {reason}", cfg.crash_window.as_secs());
            tracing::error!(plugin = %s.name, crashes, "plugin disabled after repeated crashes");
            if let Err(e) = self.update_state(&s.name, |st| {
                st.enabled = false;
                st.disabled_reason = Some(why.clone());
            }) {
                tracing::warn!(plugin = %s.name, err = %e, "plugin state: could not persist the crash disable");
            }
            self.bump();
            self.emit_notify(&s.name, NotifyLevel::Error, format!("Plugin `{}` disabled: {why}", s.name));
        } else {
            self.emit_notify(&s.name, NotifyLevel::Warn, format!("Plugin `{}` crashed: {reason}", s.name));
        }
    }

    fn emit_notify(&self, plugin: &str, level: NotifyLevel, text: String) {
        let _ = self.inner.events.send(EventData::PluginNotify(PluginNotify { plugin: plugin.into(), level, text }));
    }

    // ---------------------------------------------------- plugin → host

    async fn on_plugin_message(&self, r: &Arc<Running>, body: &[u8]) {
        match Message::from_slice(body) {
            Ok(Message::Response { id, result }) => r.resolve(&id, result),
            Ok(Message::Request { id, method, params }) => {
                let slot = match self.admit(r, &method) {
                    Ok(slot) => slot,
                    Err(e) => {
                        let _ = r.send(&Message::err(id, e));
                        return;
                    }
                };
                let (host, r) = (self.clone(), r.clone());
                tokio::spawn(async move {
                    let result = host.plugin_call(&r, &method, params).await;
                    let _ = r.send(&Message::Response { id, result });
                    drop(slot);
                });
            }
            Ok(Message::Notification { method, params }) => {
                let Ok(slot) = self.admit(r, &method) else { return };
                let (host, r) = (self.clone(), r.clone());
                tokio::spawn(async move {
                    if let Err(e) = host.plugin_call(&r, &method, params).await {
                        tracing::debug!("plugin {} notification {method}: {e}", r.plugin);
                    }
                    drop(slot);
                });
            }
            Err(e) => {
                let _ = r.send(&Message::err(Json::Null, e));
            }
        }
    }

    /// The request limits (crate::limits): an in-flight slot, or `Busy` for the plugin. Logs one warning per
    /// window; a plugin over the limit for `abuse_after` is stopped and disabled.
    fn admit(&self, r: &Arc<Running>, method: &str) -> Result<crate::limits::InFlight, JsonRpcError> {
        let (over, warn, abusive) = match r.limiter.admit(Instant::now()) {
            Admit::Ok(slot) => return Ok(slot),
            Admit::Busy { over, warn, abusive } => (over, warn, abusive),
        };
        let l = r.limiter.limits();
        let why = match over {
            Over::Rate => format!("over {} requests/s (burst {})", l.rate, l.burst),
            Over::InFlight => format!("{} requests already in flight", l.max_in_flight),
        };
        if let Some(w) = warn {
            tracing::warn!(plugin = %r.plugin, method, rejected = w.rejected, "plugin request refused: {why}");
        }
        if abusive && !r.abuse_stopped.swap(true, Ordering::SeqCst) {
            let (host, name) = (self.clone(), r.plugin.clone());
            let secs = l.abuse_after.as_secs();
            tokio::spawn(async move { host.stop_for_abuse(&name, secs).await });
        }
        Err(JsonRpcError::new(jsonrpc::BUSY, format!("plugin `{}` is sending too many requests: {why}", r.plugin)))
    }

    /// Over the request limit for `abuse_after`: stop the plugin, disable it (like a crash loop), tell the user.
    async fn stop_for_abuse(&self, name: &str, secs: u64) {
        let why = format!("too many requests (over the request limit for {secs} s)");
        tracing::error!(plugin = %name, "plugin stopped: {why}");
        if let Err(e) = self.update_state(name, |st| {
            st.enabled = false;
            st.disabled_reason = Some(why.clone());
        }) {
            tracing::warn!(plugin = %name, err = %e, "plugin state: could not persist the disable");
        }
        if let Ok(s) = self.slot(name) {
            self.stop_slot(&s).await;
        }
        self.bump();
        self.emit_notify(name, NotifyLevel::Error, format!("plugin {name} stopped: too many requests"));
    }

    /// Permission check, then serve host-local methods or forward to the daemon.
    async fn plugin_call(&self, r: &Running, m: &str, params: Json) -> Result<Json, JsonRpcError> {
        match access_for(m) {
            Access::Denied => {
                return Err(JsonRpcError::permission_denied(format!("method `{m}` is not available to plugins")))
            }
            Access::Needs(p) if !r.grants.contains(&p) => {
                return Err(JsonRpcError::permission_denied(format!("`{m}` requires permission `{p}`, which is not granted")))
            }
            _ => {}
        }
        fn parse<T: serde::de::DeserializeOwned>(p: Json) -> Result<T, JsonRpcError> {
            serde_json::from_value(p).map_err(|e| JsonRpcError::invalid_params(e.to_string()))
        }
        match m {
            method::VIEW_UPDATE => {
                let p: proto::ViewUpdateParams = parse(params)?;
                if !r.views.contains(&p.id) {
                    return Err(JsonRpcError::new(jsonrpc::NOT_FOUND, format!("undeclared view `{}`", p.id)));
                }
                let _ = self
                    .inner
                    .events
                    .send(EventData::PluginViewUpdated(PluginViewUpdated { plugin: r.plugin.clone(), view: p.id }));
                Ok(Json::Null)
            }
            method::NOTIFY => {
                let p: proto::NotifyParams = parse(params)?;
                self.emit_notify(&r.plugin, p.level, p.text);
                Ok(Json::Null)
            }
            method::SUBSCRIBE => {
                let p: proto::SubscribeParams = parse(params)?;
                *r.subscriptions.lock().unwrap() = p.topics;
                Ok(Json::Null)
            }
            method::PANE_DECORATE => {
                // The badge source is the plugin's own name: a plugin can't
                // overwrite or clear another source's badge (review-2 F12).
                let mut params = params;
                match params.as_object_mut() {
                    Some(o) => {
                        o.insert("source".into(), Json::String(r.plugin.clone()));
                    }
                    None => return Err(JsonRpcError::invalid_params("pane.decorate params must be an object")),
                }
                self.forward(r, m, params).await
            }
            method::FS_READ => {
                let p: proto::FsReadParams = parse(params)?;
                let roots = self.inner.roots.read().unwrap().clone();
                tokio::task::spawn_blocking(move || fs_read(&roots, &p.path))
                    .await
                    .map_err(|e| JsonRpcError::internal(e.to_string()))?
            }
            _ => self.forward(r, m, params).await,
        }
    }

    /// Hand a permission-checked call to the daemon.
    async fn forward(&self, r: &Running, m: &str, params: Json) -> Result<Json, JsonRpcError> {
        let (tx, rx) = oneshot::channel();
        let req = PluginRequest { plugin: r.plugin.clone(), method: m.to_owned(), params: json_to_mp(&params), reply: tx };
        self.inner.requests.send(req).await.map_err(|_| JsonRpcError::internal("daemon is not serving plugin requests"))?;
        match rx.await {
            Ok(Ok(v)) => Ok(mp_to_json(&v)),
            Ok(Err(e)) => Err(JsonRpcError::from_proto(e.code, e.message)),
            Err(_) => Err(JsonRpcError::internal("daemon dropped the request")),
        }
    }
}

fn ctx_json(ctx: &Value) -> Json {
    match mp_to_json(ctx) {
        Json::Null => json!({}),
        j => j,
    }
}

fn describe_exit(status: Option<std::process::ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        None => "exited (status unknown)".into(),
        Some(s) => match (s.code(), s.signal()) {
            (Some(c), _) => format!("exited with status {c}"),
            (_, Some(libc::SIGXCPU)) => "cpu limit exceeded (SIGXCPU)".into(),
            (_, Some(libc::SIGKILL)) => "killed (SIGKILL)".into(),
            (_, Some(sig)) => format!("killed by signal {sig}"),
            _ => "exited".into(),
        },
    }
}

/// `fs.read`: path must canonicalize inside one of `roots`.
fn fs_read(roots: &[PathBuf], path: &str) -> Result<Json, JsonRpcError> {
    let p = Path::new(path)
        .canonicalize()
        .map_err(|e| JsonRpcError::new(jsonrpc::NOT_FOUND, format!("{path}: {e}")))?;
    if !roots.iter().any(|r| p.starts_with(r)) {
        return Err(JsonRpcError::permission_denied(format!("{path} is outside every worktree")));
    }
    use std::io::Read;
    let f = std::fs::File::open(&p).map_err(|e| JsonRpcError::new(jsonrpc::NOT_FOUND, format!("{path}: {e}")))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::new();
    f.take(FS_READ_CAP).read_to_end(&mut buf).map_err(|e| JsonRpcError::internal(e.to_string()))?;
    let res = FsReadResult { content: String::from_utf8_lossy(&buf).into_owned(), size, truncated: size > FS_READ_CAP };
    Ok(serde_json::to_value(res).unwrap())
}
