//! The service-facing API (CONTRACTS §7.4; bead f31): identity, requests with
//! keys and retries, signals, serve/on handlers, reconnect, graceful stop.
//!
//! ```text
//!  App (Clone, Arc<Inner>)
//!   ├─ request ── bus.request{to, topic, data, timeout_ms, key} ──► conn (current Client)
//!   │     RelayDown / Timeout / Busy → same key again after 200 ms, 400 ms … 5 s, until the deadline
//!   ├─ serve / on ── bus.serve / bus.on {all patterns so far} (re-sent after a reconnect)
//!   └─ pump thread ◄── notifications of the current Client
//!         bus.request ─► pool (≤ 8) ─► handler (panic → error reply) ─► bus.respond{id, ok | err}
//!         bus.signal ──► pool ─► every matching `on` handler
//!         kv.changed ──► watch callbacks          stream.incoming ─► streams_accept queue
//!         (socket closed) ─► reconnect: 200 ms → 5 s backoff ─► app.hello, bus.serve, bus.on, kv.watch ─► swap conn
//! ```
//!
//! While the socket is down every call fails `RelayDown`; `request` keeps
//! retrying with the same key, so a request in flight when the daemon
//! restarts runs once on the serving side (its key cache, CONTRACTS §6.4).

use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant},
};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::{
    client::{Client, Notification, ENV_SOCKET},
    error::{AppError, ErrorCode},
    pool::{pattern_specificity, topic_matches, Pool},
    state::{KvEvent, Watch},
    streams::Incoming,
};

/// SDK name sent in `app.hello`.
pub const SDK_NAME: &str = "rust";
/// `request` deadline when [`ReqOpts::timeout`] is `None`; also `signal`'s retry window.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// First retry / reconnect pause.
pub const BACKOFF_MIN: Duration = Duration::from_millis(200);
/// Longest retry / reconnect pause.
pub const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// `run` / `run_loop`: how long in-flight handlers (or the current loop
/// iteration) get after SIGTERM.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// Plain socket calls (KV, queue, panes, …).
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra wait on the socket beyond the daemon-side `timeout_ms`.
const SOCKET_SLACK: Duration = Duration::from_secs(2);

/// Where a request or signal goes: `{role}` (this app), `{node}`, or `"mac"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Role(String),
    Node(String),
    Mac,
}

impl Target {
    pub fn role(r: impl Into<String>) -> Self { Target::Role(r.into()) }
    pub fn node(n: impl Into<String>) -> Self { Target::Node(n.into()) }

    /// The bus `to`: `role:<app>/<role>`, the node name, or `mac`.
    pub fn to_wire(&self, app: &str) -> String {
        match self {
            Target::Role(r) => format!("role:{app}/{r}"),
            Target::Node(n) => n.clone(),
            Target::Mac => "mac".into(),
        }
    }
}

/// `request` options. `key: None` → one is minted and reused across retries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReqOpts {
    /// Overall deadline including retries; `None` = [`DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
    pub key: Option<String>,
    pub durable: bool,
}

impl ReqOpts {
    pub fn timeout(t: Duration) -> Self { Self { timeout: Some(t), ..Self::default() } }
    pub fn key(mut self, k: impl Into<String>) -> Self {
        self.key = Some(k.into());
        self
    }
    pub fn durable(mut self) -> Self {
        self.durable = true;
        self
    }
}

/// `signal` options. `key: None` → one is minted and reused across retries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignalOpts {
    pub durable: bool,
    pub ttl: Option<Duration>,
    pub key: Option<String>,
}

/// `signal`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sent {
    /// Bus message id.
    pub id: String,
    /// Durable and waiting for its target.
    pub queued: bool,
}

/// A request or signal delivered to this instance.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InboundMsg {
    /// Request id (the SDK answers with it); signal id.
    pub id: String,
    pub topic: String,
    /// The sending node.
    pub from: String,
    /// The sending app (always this app: the daemon delivers nothing else).
    pub app: String,
    pub data: Value,
    /// Idempotency key (`""` = none).
    pub key: String,
}

impl InboundMsg {
    fn from_json(m: &Value) -> Self {
        let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        InboundMsg { id: s("id"), topic: s("topic"), from: s("from"), app: s("app"), data: m.get("data").cloned().unwrap_or(Value::Null), key: s("key") }
    }

    /// `data` as a typed struct.
    pub fn data_as<T: DeserializeOwned>(&self) -> Result<T, AppError> {
        serde_json::from_value(self.data.clone()).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("{}: {e}", self.topic)))
    }
}

pub(crate) type ReqHandler = Arc<dyn Fn(InboundMsg) -> Result<Value, AppError> + Send + Sync>;
pub(crate) type SigHandler = Arc<dyn Fn(InboundMsg) + Send + Sync>;

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

pub(crate) struct Inner {
    pub(crate) app: String,
    role: String,
    node: String,
    version: String,
    config: Value,
    grants: Mutex<Vec<String>>,
    /// Where to reconnect; `None` for [`App::with_client`].
    path: Option<PathBuf>,
    /// The current connection. Each one is leaked (`Box::leak`) so [`App::client`] can
    /// hand out a plain `&Client`: a replaced one is closed and costs a few hundred
    /// bytes per daemon restart.
    conn: Mutex<&'static Client>,
    /// Held while (re-)registering so pattern lists go out in order.
    reg: Mutex<()>,
    serve: Mutex<Vec<(String, ReqHandler)>>,
    on: Mutex<Vec<(String, SigHandler)>>,
    pub(crate) watches: Mutex<Vec<Watch>>,
    pub(crate) incoming: (Mutex<VecDeque<Incoming>>, Condvar),
    pool: Pool,
    /// No new handler runs (graceful stop).
    stopping: AtomicBool,
    stopped: AtomicBool,
    reconnects: AtomicU64,
    /// Agent tool handlers by session (re-added after a reconnect). // f51
    pub(crate) agent_tools: Arc<crate::agents::Registry>, // f51
}

impl Drop for Inner {
    fn drop(&mut self) { lock(&self.conn).close() }
}

impl Inner {
    pub(crate) fn client(&self) -> &'static Client { *lock(&self.conn) }

    pub(crate) fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, AppError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(AppError::new(ErrorCode::RelayDown, "the app is stopped"));
        }
        self.client().call_timeout(method, params, timeout)
    }

    pub(crate) fn is_stopped(&self) -> bool { self.stopped.load(Ordering::SeqCst) }

    fn can_reconnect(&self) -> bool { self.path.is_some() && !self.is_stopped() }

    /// Send the whole pattern list for `method` (`bus.serve` / `bus.on`).
    fn register(&self, c: &Client, method: &str) -> Result<(), AppError> {
        let patterns: Vec<String> = match method {
            "bus.serve" => lock(&self.serve).iter().map(|(p, _)| p.clone()).collect(),
            _ => lock(&self.on).iter().map(|(p, _)| p.clone()).collect(),
        };
        c.call_timeout(method, json!({"patterns": patterns}), CALL_TIMEOUT).map(|_| ())
    }

    fn dispatch(self: &Arc<Self>, n: Notification) {
        match n.method.as_str() {
            "bus.request" => {
                let id = n.params.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                let msg = InboundMsg::from_json(n.params.get("msg").unwrap_or(&Value::Null));
                if id.is_empty() {
                    return;
                }
                if self.stopping.load(Ordering::SeqCst) {
                    let inner = self.clone();
                    // retryable: the requester tries again (another instance, or this one restarted)
                    thread::spawn(move || inner.respond(&id, Err(AppError::new(ErrorCode::Busy, "the service is stopping"))));
                    return;
                }
                let handler = lock(&self.serve).iter().filter(|(p, _)| topic_matches(p, &msg.topic)).max_by_key(|(p, _)| pattern_specificity(p)).map(|(_, h)| h.clone());
                let inner = self.clone();
                self.pool.submit(move || {
                    let r = match handler {
                        None => Err(AppError::new(ErrorCode::NotFound, format!("no handler for {}", msg.topic))),
                        Some(h) => catch_unwind(AssertUnwindSafe(|| h(msg))).unwrap_or_else(|p| Err(AppError::new(ErrorCode::Internal, format!("handler panicked: {}", panic_text(&*p))))),
                    };
                    inner.respond(&id, r);
                });
            }
            "bus.signal" => {
                if self.stopping.load(Ordering::SeqCst) {
                    return;
                }
                let msg = InboundMsg::from_json(n.params.get("msg").unwrap_or(&Value::Null));
                let hs: Vec<SigHandler> = lock(&self.on).iter().filter(|(p, _)| topic_matches(p, &msg.topic)).map(|(_, h)| h.clone()).collect();
                for h in hs {
                    let msg = msg.clone();
                    self.pool.submit(move || h(msg));
                }
            }
            "kv.changed" => {
                let ev = KvEvent::from_json(&n.params);
                let fleet = n.params.get("scope").and_then(Value::as_str) == Some("fleet");
                let cbs: Vec<_> = lock(&self.watches).iter().filter(|w| w.fleet == fleet && ev.matches(&w.prefix)).map(|w| w.cb.clone()).collect();
                for cb in cbs {
                    // inline, in order: callbacks must not block
                    let _ = catch_unwind(AssertUnwindSafe(|| cb(ev.clone())));
                }
            }
            "stream.incoming" => {
                if let Some(i) = Incoming::from_json(&n.params) {
                    lock(&self.incoming.0).push_back(i);
                    self.incoming.1.notify_all();
                }
            }
            _ => {}
        }
    }

    fn respond(&self, id: &str, r: Result<Value, AppError>) {
        let params = match &r {
            Ok(v) => json!({"id": id, "ok": v}),
            Err(e) => json!({"id": id, "err": e.to_wire()}),
        };
        if let Err(e) = self.call("bus.respond", params, CALL_TIMEOUT) {
            if r.is_ok() && e.code == ErrorCode::InvalidParams {
                // e.g. the reply is too large: the requester gets that, not a timeout
                let _ = self.call("bus.respond", json!({"id": id, "err": e.to_wire()}), CALL_TIMEOUT);
            }
        }
    }

    /// One reconnect attempt: connect, hello, re-register, swap.
    fn reattach(&self, path: &Path) -> Result<mpsc::Receiver<Notification>, AppError> {
        let c = Client::connect(path)?;
        let rx = c.notifications().ok_or_else(|| AppError::new(ErrorCode::Internal, "notifications already taken"))?;
        let hello = c.call_timeout("app.hello", hello_params(), CALL_TIMEOUT)?;
        *lock(&self.grants) = grants_of(&hello);
        let _reg = lock(&self.reg);
        if !self.stopping.load(Ordering::SeqCst) {
            let empty = [("bus.serve", lock(&self.serve).is_empty()), ("bus.on", lock(&self.on).is_empty())];
            for (method, empty) in empty {
                if empty {
                    continue;
                }
                match self.register(&c, method) {
                    Ok(()) => {}
                    Err(e) if e.code == ErrorCode::RelayDown || e.code == ErrorCode::Timeout => return Err(e),
                    // the manifest changed under us: keep going without it
                    Err(_) => {}
                }
            }
            let watches: Vec<(bool, String)> = lock(&self.watches).iter().map(|w| (w.fleet, w.prefix.clone())).collect();
            for (fleet, prefix) in watches {
                let scope = if fleet { "fleet" } else { "local" };
                if let Err(e) = c.call_timeout("kv.watch", json!({"prefix": prefix, "scope": scope}), CALL_TIMEOUT) {
                    if e.code == ErrorCode::RelayDown {
                        return Err(e);
                    }
                }
            }
        }
        let old = std::mem::replace(&mut *lock(&self.conn), Box::leak(Box::new(c)));
        old.close();
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        crate::agents::reconnected(&self.agent_tools, self.client()); // f51: the daemon's agent tool tables are empty after a restart
        Ok(rx)
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "non-string panic".into())
}

fn hello_params() -> Value { json!({"sdk": SDK_NAME, "version": env!("CARGO_PKG_VERSION")}) }

fn grants_of(hello: &Value) -> Vec<String> { hello.get("grants").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default() }

/// Sleep `d` in short slices; `false` as soon as `stop()` says so.
pub(crate) fn sleep_unless(d: Duration, stop: impl Fn() -> bool) -> bool {
    let end = Instant::now() + d;
    loop {
        if stop() {
            return false;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// Reads notifications of the current connection; reconnects when it closes.
fn pump(weak: Weak<Inner>, mut rx: mpsc::Receiver<Notification>) {
    loop {
        match rx.recv() {
            Ok(n) => match weak.upgrade() {
                Some(inner) => inner.dispatch(n),
                None => return,
            },
            Err(_) => match reconnect(&weak) {
                Some(next) => rx = next,
                None => return,
            },
        }
    }
}

/// Reconnect with backoff (200 ms → 5 s) until it works or the app stops.
fn reconnect(weak: &Weak<Inner>) -> Option<mpsc::Receiver<Notification>> {
    let mut backoff = BACKOFF_MIN;
    loop {
        {
            let inner = weak.upgrade()?;
            if !inner.can_reconnect() {
                return None;
            }
            if let Ok(rx) = inner.reattach(inner.path.as_deref()?) {
                return Some(rx);
            }
        }
        if !sleep_unless(backoff, || weak.upgrade().is_none_or(|i| i.is_stopped())) {
            return None;
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// A service's handle on its app instance. Cheap to clone (all clones share
/// one connection, one handler pool and one set of registrations).
#[derive(Clone)]
pub struct App {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("App").field("app", &self.inner.app).field("role", &self.inner.role).field("node", &self.inner.node).finish_non_exhaustive() }
}

impl App {
    /// Connect to `$MMUX_APP_SOCKET` and say `app.hello`; reconnects after a daemon restart.
    pub fn from_env() -> Result<App, AppError> {
        let path = std::env::var_os(ENV_SOCKET).ok_or_else(|| AppError::new(ErrorCode::InvalidParams, format!("${ENV_SOCKET} is not set")))?;
        Self::connect(Path::new(&path))
    }

    /// Connect to `path` and say `app.hello`; reconnects to `path` after a daemon restart.
    pub fn connect(path: &Path) -> Result<App, AppError> { Self::build(Client::connect(path)?, Some(path.to_owned())) }

    /// `app.hello` on an open client. No reconnect (the SDK does not know where it came from).
    pub fn with_client(client: Client) -> Result<App, AppError> { Self::build(client, None) }

    fn build(client: Client, path: Option<PathBuf>) -> Result<App, AppError> {
        let hello = client.call_timeout("app.hello", hello_params(), CALL_TIMEOUT)?;
        let s = |k: &str| hello.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let rx = client.notifications();
        let inner = Arc::new(Inner {
            app: s("app"),
            role: s("role"),
            node: s("node"),
            version: s("version"),
            config: hello.get("config").cloned().unwrap_or(Value::Null),
            grants: Mutex::new(grants_of(&hello)),
            path,
            conn: Mutex::new(Box::leak(Box::new(client))),
            reg: Mutex::new(()),
            serve: Mutex::default(),
            on: Mutex::default(),
            watches: Mutex::default(),
            incoming: (Mutex::default(), Condvar::new()),
            pool: Pool::new(),
            stopping: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            reconnects: AtomicU64::new(0),
            agent_tools: Arc::default(), // f51
        });
        if let Some(rx) = rx {
            let weak = Arc::downgrade(&inner);
            thread::Builder::new().name("mmux-app-sdk-pump".into()).spawn(move || pump(weak, rx)).map_err(|e| AppError::new(ErrorCode::Internal, e.to_string()))?;
        }
        Ok(App { inner })
    }

    pub fn app(&self) -> &str { &self.inner.app }
    pub fn role(&self) -> &str { &self.inner.role }
    pub fn node(&self) -> &str { &self.inner.node }
    /// Bundle sha8.
    pub fn version(&self) -> &str { &self.inner.version }
    /// The role's `[config]` values (from `app.hello`).
    pub fn config(&self) -> &Value { &self.inner.config }
    /// Grants in force at the last `app.hello` (the daemon checks every call anyway).
    pub fn grants(&self) -> Vec<String> { lock(&self.inner.grants).clone() }
    /// The current connection (replaced after a reconnect).
    pub fn client(&self) -> &Client { self.inner.client() }
    /// Reconnects so far.
    pub fn reconnects(&self) -> u64 { self.inner.reconnects.load(Ordering::SeqCst) }

    /// The config as a typed struct (CONTRACTS §7.4 `config::<T>()`; `config()` stays the raw JSON).
    pub fn config_as<T: DeserializeOwned>(&self) -> Result<T, AppError> {
        serde_json::from_value(self.inner.config.clone()).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("config: {e}")))
    }

    /// A raw socket call with the SDK's default deadline.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, AppError> { self.inner.call(method, params, CALL_TIMEOUT) }

    /// Request with retries: `RelayDown` / `Timeout` / `Busy` are retried with
    /// the **same key** after 200 ms, 400 ms, … 5 s until the deadline; any
    /// other error is returned at once. → the reply (`null` when the handler
    /// returned nothing).
    pub fn request(&self, target: &Target, topic: &str, data: Value, opts: ReqOpts) -> Result<Value, AppError> {
        let key = opts.key.clone().unwrap_or_else(new_key);
        let deadline = Instant::now() + opts.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let to = target.to_wire(&self.inner.app);
        let mut backoff = BACKOFF_MIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            let mut params = json!({"to": to, "topic": topic, "data": data, "timeout_ms": left.as_millis() as u64, "key": key});
            if opts.durable {
                params["durable"] = json!(true);
            }
            let err = match self.inner.call("bus.request", params, left + SOCKET_SLACK) {
                Ok(r) => return Ok(r.get("reply").cloned().unwrap_or(Value::Null)),
                Err(e) => e,
            };
            if !err.is_retryable() || self.inner.is_stopped() {
                return Err(err);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !sleep_unless(backoff.min(left), || self.inner.is_stopped()) || Instant::now() >= deadline {
                return Err(err);
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }

    /// Signal `target` (`None` = broadcast to every instance listening).
    /// `RelayDown` / `Busy` are retried with the same key for up to 30 s (or the ttl).
    pub fn signal(&self, target: Option<&Target>, topic: &str, data: Value, opts: SignalOpts) -> Result<Sent, AppError> {
        let key = opts.key.clone().unwrap_or_else(new_key);
        let deadline = Instant::now() + opts.ttl.unwrap_or(DEFAULT_TIMEOUT).min(DEFAULT_TIMEOUT);
        let mut params = json!({"topic": topic, "data": data, "durable": opts.durable, "key": key});
        if let Some(t) = target {
            params["to"] = json!(t.to_wire(&self.inner.app));
        }
        if let Some(ttl) = opts.ttl {
            params["ttl_ms"] = json!(ttl.as_millis() as u64);
        }
        let mut backoff = BACKOFF_MIN;
        loop {
            let err = match self.inner.call("bus.signal", params.clone(), CALL_TIMEOUT) {
                Ok(r) => return Ok(Sent { id: r.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(), queued: r.get("queued").and_then(Value::as_bool).unwrap_or(false) }),
                Err(e) => e,
            };
            if !matches!(err.code, ErrorCode::RelayDown | ErrorCode::Busy) || self.inner.is_stopped() {
                return Err(err);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !sleep_unless(backoff.min(left), || self.inner.is_stopped()) || Instant::now() >= deadline {
                return Err(err);
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }

    /// Serve requests matching `pattern` (must be within the role's `serve`;
    /// else `InvalidParams`). The handler runs on the pool (≤ 8 at once); its
    /// `Err` and its panics become error replies. Re-registered after a reconnect.
    pub fn serve<F>(&self, pattern: &str, handler: F) -> Result<(), AppError>
    where
        F: Fn(InboundMsg) -> Result<Value, AppError> + Send + Sync + 'static,
    {
        self.add(pattern, "bus.serve", |i| lock(&i.serve).push((pattern.to_owned(), Arc::new(handler))), |i| lock(&i.serve).retain(|(p, _)| p != pattern))
    }

    /// Run `handler` for signals matching `pattern` (within the role's `on`).
    pub fn on<F>(&self, pattern: &str, handler: F) -> Result<(), AppError>
    where
        F: Fn(InboundMsg) + Send + Sync + 'static,
    {
        self.add(pattern, "bus.on", |i| lock(&i.on).push((pattern.to_owned(), Arc::new(handler))), |i| lock(&i.on).retain(|(p, _)| p != pattern))
    }

    fn add(&self, pattern: &str, method: &str, push: impl FnOnce(&Inner), undo: impl FnOnce(&Inner)) -> Result<(), AppError> {
        if pattern.is_empty() {
            return Err(AppError::new(ErrorCode::InvalidParams, "empty pattern"));
        }
        let _reg = lock(&self.inner.reg);
        push(&self.inner);
        match self.inner.register(self.inner.client(), method) {
            Ok(()) => Ok(()),
            // the socket is down: the reconnect registers it
            Err(e) if e.code == ErrorCode::RelayDown && self.inner.can_reconnect() => Ok(()),
            Err(e) => {
                undo(&self.inner);
                Err(e)
            }
        }
    }

    /// A fresh idempotency key (ULID).
    pub fn new_key(&self) -> String { new_key() }

    /// Into the instance log ring (`level`: trace, debug, info, warn, error).
    pub fn log(&self, level: &str, msg: &str) -> Result<(), AppError> { self.inner.call("log", json!({"level": level, "msg": msg}), CALL_TIMEOUT).map(|_| ()) }

    /// Sleep `d`, or less when the app is stopping (SIGTERM or [`App::stop`]).
    /// → `false` when cut short.
    pub fn sleep(&self, d: Duration) -> bool { sleep_unless(d, || self.should_stop()) }

    /// SIGTERM/SIGINT arrived, or [`App::stop`] was called.
    pub fn should_stop(&self) -> bool { crate::term::term_requested() || self.inner.is_stopped() }

    /// Close the connection now; every call fails, no reconnect, `run` returns.
    pub fn stop(&self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.client().close();
        self.inner.incoming.1.notify_all();
    }

    pub fn is_stopped(&self) -> bool { self.inner.is_stopped() }

    /// Graceful stop: unregister serve/on (no new requests), wait ≤ `grace`
    /// for running handlers, then [`App::stop`]. → all handlers finished?
    pub fn shutdown(&self, grace: Duration) -> bool {
        self.inner.stopping.store(true, Ordering::SeqCst);
        {
            let _reg = lock(&self.inner.reg);
            let any = [("bus.serve", !lock(&self.inner.serve).is_empty()), ("bus.on", !lock(&self.inner.on).is_empty())];
            for (method, any) in any {
                if any {
                    let _ = self.inner.client().call_timeout(method, json!({"patterns": []}), Duration::from_secs(1));
                }
            }
        }
        let idle = self.inner.pool.wait_idle(grace);
        self.stop();
        idle
    }

    /// Serve until SIGTERM/SIGINT (or [`App::stop`]), then stop gracefully
    /// within [`STOP_GRACE`].
    pub fn run(&self) -> Result<(), AppError> {
        crate::term::install_term_handler();
        while !self.should_stop() {
            thread::sleep(Duration::from_millis(50));
        }
        self.shutdown(STOP_GRACE);
        Ok(())
    }

    /// `app.loop(fn)`: run `f` again and again until SIGTERM/SIGINT; an error
    /// or panic is logged and followed by a 1 s pause. On SIGTERM the current
    /// iteration gets up to [`STOP_GRACE`], then the app stops.
    pub fn run_loop<F>(&self, mut f: F) -> Result<(), AppError>
    where
        F: FnMut(&App) -> Result<(), AppError> + Send + 'static,
    {
        crate::term::install_term_handler();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let app = self.clone();
        thread::Builder::new()
            .name("mmux-app-sdk-loop".into())
            .spawn(move || {
                while !app.should_stop() {
                    let failed = match catch_unwind(AssertUnwindSafe(|| f(&app))) {
                        Ok(Ok(())) => None,
                        Ok(Err(e)) => Some(e.to_string()),
                        Err(p) => Some(format!("panicked: {}", panic_text(&*p))),
                    };
                    if let Some(why) = failed {
                        if !app.should_stop() {
                            let _ = app.log("warn", &format!("loop: {why}"));
                            app.sleep(Duration::from_secs(1));
                        }
                    }
                }
                let _ = done_tx.send(());
            })
            .map_err(|e| AppError::new(ErrorCode::Internal, e.to_string()))?;
        while !self.should_stop() {
            thread::sleep(Duration::from_millis(50));
        }
        let start = Instant::now();
        let _ = done_rx.recv_timeout(STOP_GRACE);
        self.shutdown(STOP_GRACE.saturating_sub(start.elapsed()));
        Ok(())
    }
}

/// A fresh idempotency key (ULID).
pub fn new_key() -> String { ulid::Ulid::new().to_string() }

/// `"250ms"`, `"30s"`, `"5m"`, `"1h"`, or a bare number of ms.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let ms = match unit.trim() {
        "" | "ms" => n,
        "s" => n.checked_mul(1_000)?,
        "m" => n.checked_mul(60_000)?,
        "h" => n.checked_mul(3_600_000)?,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}
