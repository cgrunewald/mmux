//! The app socket: the host API a service talks to (CONTRACTS §7.1, §7.2, §0
//! planner 2; bead f16). JSON-RPC 2.0 (no batches) with Content-Length
//! framing (the plugin framing, `mmux_plugin_sdk::framing`). The socket *is*
//! the identity (app, role) and the grant boundary: nothing a service sends
//! can change who it is.
//!
//! ```text
//!  service ── $MMUX_APP_SOCKET ──► AppSocket (one per instance; dir 0700, socket 0600,
//!     │                              peer uid = daemon uid, ≤ 4 connections)
//!     │  every call: rate limit (200/s per instance, bus.respond exempt) ─► grant check
//!     │  (signed Policy doc → Consent → grants_for(this node), read per call)
//!     ├─ app.hello ─────────────► {app, role, node, version, config, grants}
//!     ├─ bus.request / bus.signal ─► Bus::publish_app(AppOrigin{app, role, node}) — app/from/key
//!     │                              stamped by the daemon, never taken from params
//!     ├─ bus.serve / bus.on ────► patterns ⊆ the role's manifest serve / on, else InvalidParams
//!     ├─ bus.respond ───────────► the waiting inbound request (late → dropped)
//!     ├─ health.ok / log ───────► the sink (supervisor reads health_ms / logs)
//!     ├─ kv.* / queue.* ────────► apps::state        secret.get ─► apps::secrets (grant secrets:<name>)
//!     ├─ stream.open/accept ────► apps::streams
//!     └─ pane.spawn/write/read, agents.list/wait ─► Daemon (internal conn; grants pane.* / agents.read)
//!  bus ─► AppSink (accepts only msg.app == app, role targets only for its role)
//!     request ─► ≤ 256 in flight ─► notification bus.request{id, msg} ─► service ─► bus.respond
//!     signal  ─► notification bus.signal{msg}
//! ```
//!
//! # Error mapping (SDKs depend on it)
//!
//! A failed call answers `{"jsonrpc":"2.0","id":<id>,"error":{"code":N,"message":M,"data":{"code":C,"reason":R}}}`
//! where `C` is the `RpcError` code in snake_case and `R` its §13 `data.reason`
//! (omitted when the error has none). SDKs read `data.code` first; `N` is the
//! fallback and follows `mmux_proto::fleet::appsock` (f01):
//!
//! | `RpcError.code` | `N` | `data.code` |
//! | --- | --- | --- |
//! | `PermissionDenied` | `-32001` | `permission_denied` |
//! | `Timeout` | `-32002` | `timeout` |
//! | `NotFound` | `-32003` | `not_found` |
//! | `Busy` | `-32004` | `busy` |
//! | `RelayDown` | `-32005` | `relay_down` |
//! | `UnknownMethod` | `-32601` | `unknown_method` |
//! | `InvalidParams` | `-32602` | `invalid_params` |
//! | anything else (`Internal`) | `-32603` | `internal` |
//!
//! Protocol errors: unparsable JSON → `-32700` (id `null`); a batch, or a
//! request without `method` → `-32600`. Notifications from the service (no
//! `id`) are ignored. A service's `bus.respond{err: {code, message, reason?}}`
//! reaches the requester as that `RpcError` (`code` snake_case, unknown →
//! `internal`).
//!
//! Limits (CONTRACTS §7.2.3): ≤ [`MAX_CONNS`] connections (the 5th is answered
//! with one `busy` error and closed), [`RATE`] calls/s per instance (`Busy`,
//! reason `rate`), ≤ [`MAX_INFLIGHT`] inbound requests waiting on the service
//! (`Busy`), bus `data` ≤ `MAX_BUS_DATA` (`InvalidParams`, reason
//! `too_large`), a frame ≤ [`MAX_BODY`] (larger: the connection is closed).

use std::{
    collections::{BTreeSet, HashMap}, // f43: no VecDeque (the log buffer moved to the instance ring)
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::Duration,
};

use async_trait::async_trait;
use mmux_fleet::{consent::grants_for, Grant};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agents::{t::AgentStateChanged, AgentListResult},
    error::{ErrorCode, RpcError},
    fleet::{appsock as code, fleet_error, parse_role_target, reason, reason_of},
    ids::{PaneId, SessionId},
    methods::{Call, PaneRef, PaneSpawnParams, PaneSpawnResult, PaneWriteParams, Snapshot},
    model::{PaneKind, Size},
    relay::{pattern_valid, BusKind, BusMsg, BusPublishParams, MAX_BUS_DATA},
    value::Value,
};
use serde_json::{json, Value as Json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{broadcast, mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    bus::{AppOrigin, BusSink},
    daemon::Daemon,
    outq::ConnOut,
    server::{ConnCtx, TokenBucket},
};

/// Largest accepted frame body (bus data is ≤ `MAX_BUS_DATA` msgpack; JSON
/// is larger, so 4×). Larger frames close the connection.
pub const MAX_BODY: usize = 4 * MAX_BUS_DATA;
/// Longest header line.
const MAX_HEADER_LINE: usize = 1024;
/// Connections per instance socket (CONTRACTS §7.2.3).
pub const MAX_CONNS: usize = 4;
/// Calls per second per instance (and the burst).
pub const RATE: u32 = 200;
/// Inbound requests waiting on the service per instance.
pub const MAX_INFLIGHT: usize = 256;
/// Longest `log` message: the instance log ring cuts lines at 4 KiB with `…` (f43: `log` goes to that ring).
pub const MAX_LOG_LEN: usize = 4096;
/// Longest `agents.wait`.
pub const MAX_WAIT_MS: u64 = 3_600_000;
/// `agents.wait` without `timeout_ms`.
pub const DEFAULT_WAIT_MS: u64 = 30_000;

/// Who an instance socket belongs to (CONTRACTS §7.1).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppIdent {
    pub app: String,
    pub role: String,
    /// This node (the bus's node name wins once a relay attached).
    pub node: String,
    /// Bundle tree sha8.
    pub version: String,
    /// `[config]` values.
    pub config: Json,
    /// Informational only: grants are read per call from the signed Policy
    /// doc (`Consent` for this node); this field is never trusted for a check.
    pub grants: Vec<String>,
    /// The role's manifest `serve` / `on`: `bus.serve` / `bus.on` patterns must be within them.
    pub serve: Vec<String>,
    pub on: Vec<String>,
    pub streams: Vec<String>, // f24: the role's manifest `streams` (stream.incoming only for these names)
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// `RpcError` → JSON-RPC `error` (the table at the top of this file).
pub fn to_jsonrpc_error(e: &RpcError) -> Json {
    let n = match e.code {
        ErrorCode::PermissionDenied => code::PERMISSION_DENIED,
        ErrorCode::Timeout => code::TIMEOUT,
        ErrorCode::NotFound => code::NOT_FOUND,
        ErrorCode::Busy => code::BUSY,
        ErrorCode::RelayDown => code::RELAY_DOWN,
        ErrorCode::UnknownMethod => -32601,
        ErrorCode::InvalidParams => -32602,
        _ => -32603,
    };
    let c = match e.code {
        ErrorCode::PermissionDenied | ErrorCode::Timeout | ErrorCode::NotFound | ErrorCode::Busy | ErrorCode::RelayDown | ErrorCode::UnknownMethod | ErrorCode::InvalidParams => e.code,
        _ => ErrorCode::Internal,
    };
    let mut data = json!({"code": serde_json::to_value(c).unwrap_or(Json::Null)});
    if let Some(r) = reason_of(e) {
        data["reason"] = json!(r);
    }
    json!({"code": n, "message": e.message, "data": data})
}

/// A service's `err` in `bus.respond` → `RpcError` (`{code: "<snake_case>", message, reason?}`).
fn from_service_error(err: &Json) -> RpcError {
    let code = err.get("code").and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok()).filter(|c| *c != ErrorCode::Unknown).unwrap_or(ErrorCode::Internal);
    let message = err.get("message").and_then(Json::as_str).map(str::to_owned).unwrap_or_else(|| err.to_string());
    mmux_proto::fleet::service_error(code, err.get("reason").and_then(Json::as_str), message)
}

/// A bus message as the service sees it (data as JSON).
pub fn msg_json(m: &BusMsg) -> Json {
    json!({
        "id": m.id, "topic": m.topic, "kind": if m.kind == BusKind::Request { "request" } else { "signal" },
        "from": m.from, "to": m.to, "app": m.app, "key": m.key, "data": mp_to_json(&m.data),
        "hops": m.hops, "ttl_ms": m.ttl_ms, "sent_ms": m.sent_ms,
    })
}

// ------------------------------------------------------------------ policy (pure)

/// Peer credential check: only the daemon's own uid may connect (as the
/// control socket, `server::peer_allowed`).
pub fn peer_uid_allowed(peer_uid: u32, daemon_uid: u32) -> bool { crate::server::peer_allowed(peer_uid, daemon_uid) }

/// Does every topic `requested` matches also match `allowed`? (`*` = one
/// segment, a final `**` = one or more.)
pub fn pattern_within(requested: &str, allowed: &str) -> bool {
    let (r, a): (Vec<&str>, Vec<&str>) = (requested.split('.').collect(), allowed.split('.').collect());
    for (i, seg) in a.iter().enumerate() {
        let last = i + 1 == a.len();
        let Some(rs) = r.get(i) else { return false };
        match *seg {
            // `**` covers whatever is left (at least one segment: `rs` exists)
            "**" if last => return true,
            "**" => return false,
            "*" if *rs != "**" => {}
            lit if lit == *rs => {}
            _ => return false,
        }
    }
    r.len() == a.len()
}

/// `Err(pattern)` = the first requested pattern no allowed pattern covers.
pub fn patterns_within<'a>(requested: &'a [String], allowed: &[String]) -> Result<(), &'a str> {
    match requested.iter().find(|p| !allowed.iter().any(|a| pattern_within(p, a))) {
        Some(p) => Err(p),
        None => Ok(()),
    }
}

/// f41: the supervisor's ready gate. A role that declares `serve` is ready once its service
/// registers any serve pattern (patterns are already checked to lie within the declaration; a
/// service may answer `demo.ping` under a declared `demo.*`). An empty registration is not ready.
pub fn serves_all(declared: &[String], registered: &[String]) -> bool { !declared.is_empty() && !registered.is_empty() }

/// What a call needs (the `access_for` style of `mmux_plugin_host::policy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Identity, bus (the hub / daemon policy decides talk), state, logs, streams (f24 checks the role's `streams`).
    Free,
    Grant(Grant),
    /// Not an app socket method.
    Unknown,
}

/// The grant `method` needs (CONTRACTS §7.2 table). `secret.get` needs `secrets:<name>`.
pub fn need_for(method: &str, params: &Json) -> Need {
    match method_meta(method, params) { // f55: derived from the method table
        None => Need::Unknown, // f55
        Some(MethodMeta { grant: Some(g), .. }) => Need::Grant(g), // f55
        Some(_) => Need::Free, // f55
    }
}

/// f55: one row per app-socket method (CONTRACTS §18.2). `grant`: what the app must hold on the
/// node that runs it; `local_only`: never over `mmux.call` (registrations, replies, the instance's
/// own bus/state/streams/secrets, and remote.* itself); `stream`: answers with a stream of events.
/// A new method registers here and is remotely callable unless it is marked local_only.
#[derive(Debug, Clone, PartialEq, Eq)] // f55
pub struct MethodMeta { pub grant: Option<Grant>, pub local_only: bool, pub stream: bool } // f55

/// f55: the method table (`None` = not an app socket method).
pub fn method_meta(method: &str, params: &Json) -> Option<MethodMeta> { // f55
    let row = |grant: Option<Grant>, local_only: bool| Some(MethodMeta { grant, local_only, stream: false }); // f55
    match method { // f55
        "app.hello" | "bus.request" | "bus.signal" | "bus.serve" | "bus.on" | "bus.respond" | "health.ok" | "log" => row(None, true), // f55
        m if m.starts_with("kv.") || m.starts_with("queue.") => row(None, true), // f55
        "stream.open" | "stream.accept" | "remote.call" | "remote.nodes" => row(None, true), // f55
        "blob.put" | "blob.get" | "blob.stat" | "blob.where" | "blob.pin" | "blob.unpin" | "blob.list" => row(Some(Grant::Blobs), true), // §16: location-free already (the daemon fetches)
        "secret.get" => row(Some(Grant::Secrets(params.get("name").and_then(Json::as_str).unwrap_or_default().to_owned())), true), // f55
        "pane.spawn" => row(Some(Grant::PaneSpawn), false), // f55
        "pane.write" => row(Some(Grant::PaneWrite), false), // f55
        "pane.read" => row(Some(Grant::PaneRead), false), // f55
        "agents.list" | "agents.wait" => row(Some(Grant::AgentsRead), false), // f55
        m if crate::agents::sessions::is_method(m) && !mmux_proto::agent_session::USER_METHODS.contains(&m) => Some(MethodMeta { grant: crate::agents::sessions::grant_for(m), local_only: false, stream: mmux_proto::agent_session::STREAM_METHODS.contains(&m) }), // f49: agents.* sessions (§17.5)
        "app.status" => row(None, false), // f55: this app's instances on that node
        "app.logs" => Some(MethodMeta { grant: None, local_only: false, stream: params.get("follow").and_then(Json::as_bool).unwrap_or(false) }), // f55
        mmux_fleet::commands::METHOD => row(Some(Grant::UiCommands), false), // f63: ui.commands.run on the UI node (§19.3; allowlist + forbidden checked in uicommands.rs)
        _ => None, // f55
    } // f55
} // f55

// ------------------------------------------------------------------ framing

/// `Content-Length` framing (the `mmux_plugin_sdk::framing` format, with a
/// bounded header line and body). Public for the `appsock_frames` fuzz target (docs/fuzzing.md).
#[doc(hidden)]
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut BufReader<R>) -> std::io::Result<Option<Vec<u8>>> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_owned());
    let mut len = None;
    let mut first = true;
    loop {
        let mut line = Vec::new();
        let n = (&mut *r).take(MAX_HEADER_LINE as u64).read_until(b'\n', &mut line).await?;
        if n == 0 {
            return if first { Ok(None) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
        }
        first = false;
        if !line.ends_with(b"\n") {
            return Err(bad("header line too long"));
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = Some(v.trim().parse::<usize>().map_err(|_| bad("bad Content-Length"))?);
            }
        }
    }
    let len = len.ok_or_else(|| bad("missing Content-Length"))?;
    if len > MAX_BODY {
        return Err(bad("message too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    Ok(Some(body))
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> std::io::Result<()> {
    w.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes()).await?;
    w.write_all(body).await?;
    w.flush().await
}

fn frame_of(v: &Json) -> Vec<u8> { serde_json::to_vec(v).unwrap_or_default() }

// ------------------------------------------------------------------ the app sink

type Out = mpsc::UnboundedSender<Vec<u8>>;

/// The instance on the daemon bus and its per-instance state: connections,
/// `bus.serve` / `bus.on` registrations, inbound requests in flight, the rate
/// bucket and `health.ok` (f43: `log` lines go to the supervisor's instance ring).
pub struct AppSink {
    ident: AppIdent,
    /// `app.hello`'s `config`: `ident.config` until live settings change it for a job role
    /// (a service restarts with a new socket instead).
    config: Mutex<Json>,
    /// Live connections' writers.
    conns: Mutex<HashMap<u64, Out>>,
    /// `bus.serve`: (connection, patterns).
    serve: Mutex<Option<(u64, Vec<String>)>>,
    /// `bus.on`: (connection, patterns).
    on: Mutex<Option<(u64, Vec<String>)>>,
    /// Inbound requests sent to the service, by message id.
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>,
    bucket: Mutex<TokenBucket>,
    /// Last `health.ok` (epoch ms, 0 = never).
    health_ms: AtomicU64,
    /// Caller context for pane / agent calls into the daemon (internal: no channel attach).
    internal: OnceLock<Arc<ConnCtx>>,
}

impl AppSink {
    fn new(ident: AppIdent) -> Arc<AppSink> {
        Arc::new(AppSink {
            config: Mutex::new(ident.config.clone()),
            ident,
            conns: Mutex::default(),
            serve: Mutex::default(),
            on: Mutex::default(),
            pending: Mutex::default(),
            bucket: Mutex::new(TokenBucket::new(RATE, RATE)),
            health_ms: AtomicU64::new(0),
            internal: OnceLock::new(),
        })
    }

    pub fn ident(&self) -> &AppIdent { &self.ident }

    /// The `[config]` values `app.hello` hands out now.
    pub fn config(&self) -> Json { self.config.lock().unwrap().clone() }

    /// Inbound requests waiting on the service.
    pub fn in_flight(&self) -> usize { self.pending.lock().unwrap().len() }

    /// Open connections.
    pub fn connections(&self) -> usize { self.conns.lock().unwrap().len() }

    /// Last `health.ok` (epoch ms; 0 = never), for `health = "push"`.
    pub fn health_ms(&self) -> u64 { self.health_ms.load(Ordering::SeqCst) }

    /// Send a notification to the service: on the `bus.serve` connection,
    /// else the `bus.on` one, else any open one (f19 `kv.changed`, f24
    /// `stream.incoming`). `false` = nobody to tell.
    pub fn notify(&self, method: &str, params: Json) -> bool {
        let pick = self.serve.lock().unwrap().as_ref().map(|(c, _)| *c).or_else(|| self.on.lock().unwrap().as_ref().map(|(c, _)| *c));
        let out = {
            let conns = self.conns.lock().unwrap();
            pick.and_then(|c| conns.get(&c).cloned()).or_else(|| conns.values().next().cloned())
        };
        self.send_to(out, method, params)
    }

    fn notify_on(&self, conn: Option<u64>, method: &str, params: Json) -> bool {
        let out = conn.and_then(|c| self.conns.lock().unwrap().get(&c).cloned());
        self.send_to(out, method, params)
    }

    fn send_to(&self, out: Option<Out>, method: &str, params: Json) -> bool {
        let body = frame_of(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
        out.is_some_and(|o| o.send(body).is_ok())
    }

    fn respond(&self, id: &str, r: Result<Value, RpcError>) -> bool {
        match self.pending.lock().unwrap().remove(id) {
            Some(tx) => tx.send(r).is_ok(),
            None => false, // late (the request already timed out) or unknown: dropped
        }
    }

    pub(crate) fn take_token(&self) -> bool { self.bucket.lock().unwrap().take() } // f55: pub(crate) (remote callers' bucket)

    /// f55: a sink for a remote caller `{app, role, node: from}` (no socket; its own rate bucket and internal conn).
    pub(crate) fn for_caller(ident: AppIdent) -> Arc<AppSink> { AppSink::new(ident) } // f55

    fn conn_open(&self, conn: u64, out: Out) { self.conns.lock().unwrap().insert(conn, out); }

    /// A connection closed: its registrations go with it.
    fn conn_gone(&self, conn: u64) {
        self.conns.lock().unwrap().remove(&conn);
        for reg in [&self.serve, &self.on] {
            let mut r = reg.lock().unwrap();
            if r.as_ref().is_some_and(|(c, _)| *c == conn) {
                *r = None;
            }
        }
    }

    fn internal_conn(&self, d: &Daemon) -> Arc<ConnCtx> {
        self.internal
            .get_or_init(|| {
                let id = d.next_conn_id();
                Arc::new(ConnCtx::new(id, Arc::new(ConnOut::new(id).0), true))
            })
            .clone()
    }
}

#[async_trait]
impl BusSink for AppSink {
    fn name(&self) -> String { format!("app:{}/{}", self.ident.app, self.ident.role) }
    fn on(&self) -> Vec<String> { self.on.lock().unwrap().as_ref().map(|(_, p)| p.clone()).unwrap_or_default() }
    fn serve(&self) -> Vec<String> { self.serve.lock().unwrap().as_ref().map(|(_, p)| p.clone()).unwrap_or_default() }

    /// Only this app's messages reach the instance (CONTRACTS §7.2.2), and a
    /// `role:<app>/<role>` target only the instances of that role.
    fn accepts(&self, msg: &BusMsg) -> bool {
        if msg.app != self.ident.app {
            return false;
        }
        match msg.to.as_deref().and_then(parse_role_target) {
            Some((app, role)) => app == self.ident.app && role == self.ident.role,
            None => true,
        }
    }

    async fn signal(&self, msg: &BusMsg) {
        let conn = self.on.lock().unwrap().as_ref().map(|(c, _)| *c).or_else(|| self.serve.lock().unwrap().as_ref().map(|(c, _)| *c));
        self.notify_on(conn, "bus.signal", json!({"msg": msg_json(msg)}));
    }

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        /// Forgets the pending entry however the request ends (the bus drops
        /// this future when the message ttl passes).
        struct Pending<'a>(&'a AppSink, &'a str);
        impl Drop for Pending<'_> {
            fn drop(&mut self) { self.0.pending.lock().unwrap().remove(self.1); }
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut p = self.pending.lock().unwrap();
            if p.len() >= MAX_INFLIGHT {
                return Err(rpc(ErrorCode::Busy, format!("{} has {MAX_INFLIGHT} requests in flight", self.name())));
            }
            if p.contains_key(&msg.id) {
                return Err(rpc(ErrorCode::Busy, format!("request {} is already in flight", msg.id)));
            }
            p.insert(msg.id.clone(), tx);
        }
        let _guard = Pending(self, &msg.id);
        let conn = self.serve.lock().unwrap().as_ref().map(|(c, _)| *c);
        if !self.notify_on(conn, "bus.request", json!({"id": msg.id, "msg": msg_json(msg)})) {
            return Err(rpc(ErrorCode::NotFound, format!("{} is not serving", self.name())));
        }
        // a dropped sender = the service went away
        rx.await.unwrap_or_else(|_| Err(rpc(ErrorCode::NotFound, format!("{} went away", self.name()))))
    }
}

// ------------------------------------------------------------------ the socket

/// One bound instance socket. Dropping it stops accepting, removes the file
/// and the bus sink.
pub struct AppSocket {
    path: PathBuf,
    sink: Arc<AppSink>,
    daemon: Weak<Daemon>,
    task: JoinHandle<()>,
}

impl AppSocket {
    /// Bind `path` (parent `0700`, socket `0600`, a stale file replaced) for
    /// `ident` and register its bus sink. Must be called inside a tokio runtime.
    pub fn bind(daemon: Weak<Daemon>, ident: AppIdent, path: &Path) -> std::io::Result<AppSocket> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = path.parent() {
            crate::paths::ensure_private_dir(dir)?;
        }
        match std::fs::remove_file(path) {
            Ok(()) => tracing::debug!(path = %path.display(), "app socket: removed a stale socket"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let sink = AppSink::new(ident);
        if let Some(d) = daemon.upgrade() {
            d.apps.add_sink(sink.clone());
        }
        let task = tokio::spawn(accept_loop(daemon.clone(), sink.clone(), listener));
        Ok(AppSocket { path: path.to_owned(), sink, daemon, task })
    }

    pub fn path(&self) -> &Path { &self.path }

    pub fn ident(&self) -> &AppIdent { &self.sink.ident }

    pub fn sink(&self) -> &Arc<AppSink> { &self.sink }

    /// Live settings changed for a job role: its next run's `app.hello` gets `config`.
    pub fn set_config(&self, config: Json) { *self.sink.config.lock().unwrap() = config; }
}

impl Drop for AppSocket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
        if let Some(d) = self.daemon.upgrade() {
            d.apps.remove_sink(&self.sink);
        }
    }
}

/// Frees a connection slot when the connection ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

async fn accept_loop(daemon: Weak<Daemon>, sink: Arc<AppSink>, listener: UnixListener) {
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((stream, _)) = listener.accept().await else { return };
        let Some(d) = daemon.upgrade() else { return };
        let uid = match stream.peer_cred() {
            Ok(c) => c.uid(),
            Err(e) => {
                tracing::warn!(app = %sink.ident.app, role = %sink.ident.role, err = %e, "app socket peer credentials; refused");
                continue;
            }
        };
        if !peer_uid_allowed(uid, d.cfg.allowed_uid) {
            tracing::warn!(app = %sink.ident.app, role = %sink.ident.role, peer_uid = uid, "app socket: connection from a foreign uid refused");
            continue;
        }
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            active.fetch_sub(1, Ordering::SeqCst);
            tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, "app socket: more than {MAX_CONNS} connections; refused");
            tokio::spawn(async move {
                let mut stream = stream;
                let e = fleet_error(ErrorCode::Busy, reason::RATE, format!("this instance socket already has {MAX_CONNS} connections"));
                let _ = write_frame(&mut stream, &frame_of(&json!({"jsonrpc": "2.0", "id": null, "error": to_jsonrpc_error(&e)}))).await;
                let _ = stream.shutdown().await;
            });
            continue;
        }
        let slot = Slot(active.clone());
        let conn = d.next_conn_id();
        drop(d);
        tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, "app socket: service connected");
        tokio::spawn(serve_conn(daemon.clone(), sink.clone(), stream, conn, slot));
    }
}

async fn serve_conn(daemon: Weak<Daemon>, sink: Arc<AppSink>, stream: UnixStream, conn: u64, slot: Slot) {
    let (r, mut w) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            if write_frame(&mut w, &body).await.is_err() {
                return;
            }
        }
    });
    sink.conn_open(conn, tx.clone());
    let reply = |id: Json, r: Result<Json, RpcError>| -> Vec<u8> {
        frame_of(&match r {
            Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": to_jsonrpc_error(&e)}),
        })
    };
    let mut r = BufReader::new(r);
    loop {
        let body = match read_frame(&mut r).await {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => {
                tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, err = %e, "app socket: read failed; closing the connection");
                break;
            }
        };
        let msg = match serde_json::from_slice::<Json>(&body) {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, err = %e, bytes = body.len(), "app socket: parse error");
                let _ = tx.send(frame_of(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}})));
                continue;
            }
        };
        if msg.is_array() {
            let _ = tx.send(frame_of(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "batches are not supported"}})));
            continue;
        }
        let id = msg.get("id").cloned().filter(|i| !i.is_null());
        let method = msg.get("method").and_then(Json::as_str).map(str::to_owned);
        let (Some(id), Some(method)) = (id, method) else {
            if let Some(id) = msg.get("id").cloned().filter(|i| !i.is_null()) {
                let _ = tx.send(frame_of(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32600, "message": "invalid request: no method"}})));
            }
            continue; // a notification from the service: nothing to answer
        };
        // bus.respond is exempt: it is bounded by the in-flight cap and throttling it would time requests out
        if method != code::BUS_RESPOND && !sink.take_token() {
            tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, %method, "app socket: call rate-limited");
            let e = fleet_error(ErrorCode::Busy, reason::RATE, format!("more than {RATE} calls/s on this instance"));
            let _ = tx.send(reply(id, Err(e)));
            continue;
        }
        let params = msg.get("params").cloned().unwrap_or(Json::Null);
        let (daemon, sink, tx) = (daemon.clone(), sink.clone(), tx.clone());
        tokio::spawn(async move {
            let r = handle(&daemon, &sink, conn, &method, params).await;
            if let Err(e) = &r {
                tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, %method, err = %e, "app socket: call failed");
            }
            let _ = tx.send(reply(id, r));
        });
    }
    tracing::debug!(app = %sink.ident.app, role = %sink.ident.role, conn, "app socket: service disconnected");
    sink.conn_gone(conn);
    if let Some(d) = daemon.upgrade() {
        d.bus.conn_gone(conn); // its publish bucket and parked requests
    }
    drop(tx);
    let _ = writer.await;
    drop(slot);
}

// ------------------------------------------------------------------ methods

fn str_param(p: &Json, k: &str) -> Result<String, RpcError> { p.get(k).and_then(Json::as_str).map(str::to_owned).ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("missing `{k}`"))) }

fn opt_str(p: &Json, k: &str) -> Option<String> { p.get(k).and_then(Json::as_str).filter(|s| !s.is_empty()).map(str::to_owned) }

fn param<T: serde::de::DeserializeOwned>(p: &Json, k: &str) -> Result<T, RpcError> {
    serde_json::from_value(p.get(k).cloned().unwrap_or(Json::Null)).map_err(|e| rpc(ErrorCode::InvalidParams, format!("`{k}`: {e}")))
}

/// The node grants are looked up for: the bus's node once attached, else the ident's.
fn node_of(d: &Daemon, ident: &AppIdent) -> String { Some(d.bus.node()).filter(|n| !n.is_empty()).unwrap_or_else(|| ident.node.clone()) }

/// Grants in force for this instance now: the signed Policy doc's consent for
/// this app on this node, minus revocations. No Policy doc → none.
pub fn current_grants(d: &Daemon, ident: &AppIdent) -> BTreeSet<Grant> {
    let node = node_of(d, ident);
    if node.is_empty() {
        return BTreeSet::new();
    }
    d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(&ident.app).map(|c| grants_for(c, &node))).unwrap_or_default()
}

fn check_grant(d: &Daemon, ident: &AppIdent, g: &Grant) -> Result<(), RpcError> {
    if current_grants(d, ident).contains(g) {
        return Ok(());
    }
    Err(fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, format!("{}/{} has no `{g}` grant on {}", ident.app, ident.role, node_of(d, ident))))
}

/// `data` as bus msgpack, ≤ `MAX_BUS_DATA`.
fn bus_data(p: &Json) -> Result<Value, RpcError> {
    let v = json_to_mp(p.get("data").unwrap_or(&Json::Null));
    let size = mmux_proto::value::to_msgpack(&v).map_err(|e| e.to_rpc())?.len();
    if size > MAX_BUS_DATA {
        return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("bus data is {size} bytes (max {MAX_BUS_DATA})")));
    }
    Ok(v)
}

/// Params → bus publish params. Only these fields are read: `app`, `from`,
/// `hops`, `sig`, `route`, `pv` in params are ignored (the daemon stamps them).
fn publish_params(p: &Json, kind: BusKind) -> Result<BusPublishParams, RpcError> {
    let to = match kind {
        BusKind::Request => Some(str_param(p, "to")?),
        BusKind::Signal => opt_str(p, "to"),
    };
    Ok(BusPublishParams {
        topic: str_param(p, "topic")?,
        kind,
        to,
        data: bus_data(p)?,
        timeout_ms: p.get("timeout_ms").and_then(Json::as_u64).unwrap_or(0),
        ttl_ms: p.get("ttl_ms").and_then(Json::as_u64).unwrap_or(0),
        durable: kind == BusKind::Signal && p.get("durable").and_then(Json::as_bool).unwrap_or(false),
        key: p.get("key").and_then(Json::as_str).unwrap_or_default().to_owned(),
        ..Default::default()
    })
}

fn patterns(p: &Json) -> Result<Vec<String>, RpcError> {
    let v: Vec<String> = param(p, "patterns")?;
    if let Some(bad) = v.iter().find(|p| !pattern_valid(p)) {
        return Err(rpc(ErrorCode::InvalidParams, format!("invalid pattern {bad:?}")));
    }
    Ok(v)
}

pub(crate) async fn handle(daemon: &Weak<Daemon>, sink: &Arc<AppSink>, conn: u64, method: &str, p: Json) -> Result<Json, RpcError> { // f55: pub(crate) (remotecall runs the same handler)
    let d = daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
    let ident = &sink.ident;
    match need_for(method, &p) {
        Need::Unknown => return Err(rpc(ErrorCode::UnknownMethod, format!("{method} is not an app socket method"))),
        Need::Grant(g) => check_grant(&d, ident, &g)?,
        Need::Free => {}
    }
    match method {
        "app.hello" => {
            d.apps.supervisor.hello(&ident.app, &ident.role); // f43: the ready_wait fallback counts from here
            let grants: Vec<String> = current_grants(&d, ident).iter().map(|g| g.to_string()).collect();
            Ok(json!({"app": ident.app, "role": ident.role, "node": node_of(&d, ident), "version": ident.version, "config": sink.config(), "grants": grants}))
        }
        "bus.request" | "bus.signal" => {
            let kind = if method == "bus.request" { BusKind::Request } else { BusKind::Signal };
            let params = publish_params(&p, kind)?;
            if params.topic == super::remotecall::TOPIC { return Err(rpc(ErrorCode::InvalidParams, "mmux.call is sent by the daemon: use remote.call")); } // f55
            if params.topic.starts_with(mmux_fleet::talk::BLOB_TOPIC_PREFIX) { return Err(rpc(ErrorCode::InvalidParams, "mmux.blob.* is sent by the daemon: use blob.get / blob.stat")); } // §16
            let origin = AppOrigin { app: ident.app.clone(), role: ident.role.clone(), node: node_of(&d, ident), conn };
            let r = d.bus.publish_app(origin, params).await?;
            Ok(match kind {
                BusKind::Request => json!({"reply": r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null)}),
                BusKind::Signal => json!({"id": r.id, "queued": r.queued}),
            })
        }
        "bus.serve" | "bus.on" => {
            let pats = patterns(&p)?;
            let (allowed, what) = if method == "bus.serve" { (&ident.serve, "serve") } else { (&ident.on, "on") };
            if let Err(bad) = patterns_within(&pats, allowed) {
                return Err(rpc(ErrorCode::InvalidParams, format!("{bad:?} is not in role {}'s `{what}` ({allowed:?})", ident.role)));
            }
            let reg = if method == "bus.serve" { &sink.serve } else { &sink.on };
            let ready = method == "bus.serve" && serves_all(&ident.serve, &pats); // f41
            *reg.lock().unwrap() = if pats.is_empty() { None } else { Some((conn, pats)) };
            if ready {
                d.apps.supervisor.ready(&ident.app, &ident.role); // f41: starting → running (supervisor ready gate)
            }
            Ok(json!({}))
        }
        "bus.respond" => {
            let id = str_param(&p, "id")?;
            let r = match p.get("err").filter(|e| !e.is_null()) {
                Some(e) => Err(from_service_error(e)),
                None => {
                    let v = json_to_mp(p.get("ok").unwrap_or(&Json::Null));
                    let size = mmux_proto::value::to_msgpack(&v).map_err(|e| e.to_rpc())?.len();
                    if size > MAX_BUS_DATA {
                        Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("reply is {size} bytes (max {MAX_BUS_DATA})")))
                    } else {
                        Ok(v)
                    }
                }
            };
            if !sink.respond(&id, r) {
                tracing::debug!(app = %ident.app, role = %ident.role, %id, "bus.respond for no waiting request (late or unknown); dropped");
            }
            Ok(json!({}))
        }
        "health.ok" => {
            sink.health_ms.store(now_ms(), Ordering::SeqCst);
            d.apps.health_ok(&ident.app, &ident.role); // f02 one-line exception (f09 push health)
            Ok(json!({}))
        }
        "log" => {
            let level = opt_str(&p, "level").unwrap_or_else(|| "info".into());
            let msg = str_param(&p, "msg")?;
            tracing::trace!(app = %ident.app, role = %ident.role, %level, "service log: {msg}");
            if !d.apps.supervisor.service_log(&ident.app, &ident.role, &level, &msg) { d.apps.jobs.service_log(&ident.app, &ident.role, &level, &msg); } // f43 (f40 note): into the ring app.logs reads (a job's run: the job's ring)
            Ok(json!({}))
        }
        m if m.starts_with("kv.") || m.starts_with("queue.") => d.apps.state.call(ident, m, p).await,
        "secret.get" => {
            let name = str_param(&p, "name")?;
            Ok(json!({"value": d.apps.secrets.get(&d, ident, &name).await?})) // f26: the daemon for bus + docs
        }
        "stream.open" => {
            let s = d.apps.streams.open(&d, ident, &str_param(&p, "to")?, &str_param(&p, "name")?).await?;
            Ok(json!({"stream": s.stream, "path": s.path}))
        }
        "stream.accept" => {
            let s = d.apps.streams.accept(ident, &str_param(&p, "stream")?).await?;
            Ok(json!({"stream": s.stream, "path": s.path}))
        }
        m if m.starts_with("blob.") => d.apps.blobs.app_call(&d, ident, m, p).await, // §16
        "pane.spawn" => pane_spawn(&d, sink, &p).await,
        "pane.write" => {
            let pane: PaneId = param(&p, "pane")?;
            let bytes = match (p.get("text").and_then(Json::as_str), p.get("bytes")) {
                (Some(t), _) => t.as_bytes().to_vec(),
                (None, Some(Json::String(s))) => s.as_bytes().to_vec(),
                (None, Some(b)) => serde_json::from_value::<Vec<u8>>(b.clone()).map_err(|e| rpc(ErrorCode::InvalidParams, format!("`bytes`: {e}")))?,
                (None, None) => return Err(rpc(ErrorCode::InvalidParams, "missing `text` or `bytes`")),
            };
            d.call(&sink.internal_conn(&d), Call::PaneWrite(PaneWriteParams { pane, bytes }), &mut Vec::new()).await?;
            Ok(json!({}))
        }
        "pane.read" => {
            let pane: PaneId = param(&p, "pane")?;
            let v = d.call(&sink.internal_conn(&d), Call::PaneSnapshot(PaneRef { pane }), &mut Vec::new()).await?;
            let s: Snapshot = mmux_proto::value::from_params(&v).map_err(|e| e.to_rpc())?;
            Ok(json!({"pane": pane, "seq": s.seq, "cols": s.size.cols, "rows": s.size.rows, "text": String::from_utf8_lossy(&s.bytes), "truncated": s.chunk_id.is_some()}))
        }
        "agents.list" => {
            let pane: Option<PaneId> = param(&p, "pane")?;
            let mut l = agent_list(&d, sink)?;
            l.agents.retain(|a| pane.is_none_or(|p| a.pane == p));
            Ok(json!({"agents": l.agents, "rev": l.rev}))
        }
        "agents.wait" => agents_wait(&d, sink, &p).await,
        "app.status" | "app.logs" | "remote.call" | "remote.nodes" => super::remotecall::handle(&d, sink, method, p).await, // f55
        mmux_fleet::commands::METHOD => super::uicommands::run(&d, ident, p).await, // f63
        m if crate::agents::sessions::is_method(m) => crate::agents::sessions::app_call(&d, sink, m, p).await, // f49
        m => Err(rpc(ErrorCode::UnknownMethod, format!("{m} is not an app socket method"))),
    }
}

/// `pane.spawn{argv, cwd?, env?, session?}` → `{pane, address, session}`: a
/// detached pane (nobody attached) whose env has `MMUX_APP=<app>`, in
/// `session` (an id) or the app's own session (`app:<app>`, created once).
async fn pane_spawn(d: &Arc<Daemon>, sink: &AppSink, p: &Json) -> Result<Json, RpcError> {
    let ident = &sink.ident;
    let argv: Vec<String> = param(p, "argv")?;
    if argv.is_empty() || argv[0].is_empty() {
        return Err(rpc(ErrorCode::InvalidParams, "`argv` is empty"));
    }
    let mut env: std::collections::BTreeMap<String, String> = param::<Option<_>>(p, "env")?.unwrap_or_default();
    env.insert("MMUX_APP".into(), ident.app.clone()); // after the service's env: it cannot pose as another app
    let cwd = opt_str(p, "cwd");
    let session = match opt_str(p, "session") {
        Some(s) => s.parse::<SessionId>().map_err(|_| rpc(ErrorCode::InvalidParams, format!("`session`: not a session id: {s:?}")))?,
        None => {
            let name = format!("app:{}", ident.app);
            match d.sessions().into_iter().find(|s| s.name == name && s.state == mmux_proto::model::SessionState::Live) {
                Some(s) => s.id,
                None => d.create_session(name, None, cwd.clone().unwrap_or_else(|| d.default_cwd())).id,
            }
        }
    };
    let call = Call::PaneSpawn(PaneSpawnParams { session, kind: PaneKind::Command, argv: Some(argv), cwd, env: Some(env), size: Size { cols: 120, rows: 40 }, private: false });
    let v = d.call(&sink.internal_conn(d), call, &mut Vec::new()).await?;
    let r: PaneSpawnResult = mmux_proto::value::from_params(&v).map_err(|e| e.to_rpc())?;
    let address = d.pane_address(r.pane.id, false);
    tracing::debug!(app = %ident.app, role = %ident.role, pane = %r.pane.id, "app spawned a pane");
    Ok(json!({"pane": r.pane.id, "address": address, "session": session}))
}

fn agent_list(d: &Arc<Daemon>, sink: &AppSink) -> Result<AgentListResult, RpcError> {
    let call = Call::decode("agent.list", &Value::Map(vec![])).map_err(|e| e.to_rpc())?;
    let v = d.agent_call(&sink.internal_conn(d), &call).unwrap_or_else(|| Err(rpc(ErrorCode::Internal, "agent.list is not served")))?;
    mmux_proto::value::from_params(&v).map_err(|e| e.to_rpc())
}

/// `agents.wait{pane, states, timeout_ms?}` → `{agent}` once the pane's agent
/// is in one of `states` (`Timeout` otherwise).
async fn agents_wait(d: &Arc<Daemon>, sink: &AppSink, p: &Json) -> Result<Json, RpcError> {
    let pane: PaneId = param(p, "pane")?;
    let states: Vec<String> = param(p, "states")?;
    if states.is_empty() {
        return Err(rpc(ErrorCode::InvalidParams, "`states` is empty"));
    }
    let timeout_ms = p.get("timeout_ms").and_then(Json::as_u64).unwrap_or(DEFAULT_WAIT_MS).min(MAX_WAIT_MS);
    let state_of = |a: &mmux_proto::agents::AgentInfo| serde_json::to_value(a.state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    // subscribe first, then look: no change slips between the two
    let mut events = d.events.subscribe();
    if let Some(a) = agent_list(d, sink)?.agents.into_iter().find(|a| a.pane == pane) {
        if states.contains(&state_of(&a)) {
            return Ok(json!({"agent": a}));
        }
    }
    let wait = async {
        loop {
            match events.recv().await {
                Ok(e) if e.topic == "agent.state" => {
                    let Ok(ev) = e.decode::<AgentStateChanged>() else { continue };
                    if ev.agent.pane == pane && !ev.gone && states.contains(&state_of(&ev.agent)) {
                        return Ok(json!({"agent": ev.agent}));
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // missed events: look again
                    if let Some(a) = agent_list(d, sink)?.agents.into_iter().find(|a| a.pane == pane && states.contains(&state_of(a))) {
                        return Ok(json!({"agent": a}));
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return Err(rpc(ErrorCode::RelayDown, "the daemon is shutting down")),
            }
        }
    };
    match tokio::time::timeout(Duration::from_millis(timeout_ms), wait).await {
        Ok(r) => r,
        Err(_) => Err(rpc(ErrorCode::Timeout, format!("pane {pane}: no agent in {states:?} within {timeout_ms} ms"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_within_covers_wildcards() {
        let yes = [("demo.hi", "demo.*"), ("demo.*", "demo.*"), ("demo.a.b", "demo.**"), ("demo.*", "demo.**"), ("demo.**", "demo.**"), ("demo.x.**", "demo.**"), ("a", "*"), ("demo.hi", "demo.hi")];
        for (r, a) in yes {
            assert!(pattern_within(r, a), "{r} ⊆ {a}");
        }
        let no = [("demo.**", "demo.*"), ("demo.a.b", "demo.*"), ("demo", "demo.**"), ("other.hi", "demo.*"), ("demo.*", "demo.hi"), ("*", "demo.*"), ("demo.hi.x", "demo.hi"), ("**", "demo.**")];
        for (r, a) in no {
            assert!(!pattern_within(r, a), "{r} ⊄ {a}");
        }
        let allowed = vec!["demo.*".to_owned(), "beads.**".to_owned()];
        assert_eq!(patterns_within(&["demo.hi".into(), "beads.x.y".into()], &allowed), Ok(()));
        assert_eq!(patterns_within(&["demo.hi".into(), "mmux.kv.get".into()], &allowed), Err("mmux.kv.get"));
        assert!(patterns_within(&["x".into()], &[]).is_err());
    }

    #[test]
    fn needs_follow_the_table() {
        assert_eq!(need_for("pane.spawn", &Json::Null), Need::Grant(Grant::PaneSpawn));
        assert_eq!(need_for("agents.wait", &Json::Null), Need::Grant(Grant::AgentsRead));
        assert_eq!(need_for("secret.get", &json!({"name": "DB"})), Need::Grant(Grant::Secrets("DB".into())));
        assert_eq!(need_for("kv.put", &Json::Null), Need::Free);
        assert_eq!(need_for("pane.kill", &Json::Null), Need::Unknown);
        assert_eq!(need_for("fleet.push", &Json::Null), Need::Unknown);
    }

    #[test]
    fn errors_map_to_jsonrpc() {
        let e = fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, "no");
        assert_eq!(to_jsonrpc_error(&e), json!({"code": -32001, "message": "no", "data": {"code": "permission_denied", "reason": "grant_missing"}}));
        assert_eq!(to_jsonrpc_error(&rpc(ErrorCode::UnknownMethod, "x"))["code"], -32601);
        assert_eq!(to_jsonrpc_error(&rpc(ErrorCode::Unknown, "x"))["data"], json!({"code": "internal"}));
        let back = from_service_error(&json!({"code": "not_found", "message": "gone", "reason": "no_instance"}));
        assert!(mmux_proto::fleet::is_service_error(&back));
        assert!(mmux_proto::fleet::is_service_error(&from_service_error(&json!({"code": "busy"}))));
        assert_eq!((back.code, reason_of(&back)), (ErrorCode::NotFound, Some("no_instance")));
    }

    #[test]
    fn peer_uid_must_match() {
        assert!(peer_uid_allowed(501, 501));
        assert!(!peer_uid_allowed(0, 501));
        assert!(!peer_uid_allowed(502, 501));
    }
}
