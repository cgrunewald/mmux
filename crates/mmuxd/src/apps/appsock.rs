//! The app socket: the host API a service talks to (CONTRACTS §7.2, §0
//! planner 2; bead f16). JSON-RPC 2.0 with Content-Length framing (the
//! plugin framing); the socket *is* the identity (app, role).
//!
//! ```text
//!  service ── $MMUX_APP_SOCKET ──► AppSocket (one per instance, dir 0700, socket 0600)
//!     app.hello ─► {app, role, node, version, config, grants}
//!     bus.request{to, topic, data, timeout_ms?, key?} ─► Bus::publish_app (msg.app = app) ─► {reply}
//!     bus.serve{patterns} ─► AppSink.serve (the bus routes matching requests here)
//!  bus ─► AppSink::request ─► notification bus.request{id, msg} ─► service
//!     service ─► bus.respond{id, ok? | err?} ─► the waiting request returns
//! ```
//!
//! Errors: `{code, message, data: {code: "<ErrorCode snake_case>", reason?}}`
//! with `code` from `mmux_proto::fleet::appsock` (`-32601` unknown method,
//! `-32602` invalid params, `-32603` internal).
//!
//! f01b: **minimal real** `app.hello`, `bus.request`, `bus.serve`,
//! `bus.respond`, notification `bus.request`; everything else (grants,
//! limits, `bus.signal`/`bus.on`, kv, queue, panes, agents, streams, logs) is
//! `// stub: f16`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

use async_trait::async_trait;
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{appsock as code, reason_of},
    relay::{pattern_valid, BusKind, BusMsg, BusPublishParams},
    value::Value,
};
use serde_json::{json, Value as Json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    bus::{AppOrigin, BusSink},
    daemon::Daemon,
};

/// Largest accepted message body.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// Who an instance socket belongs to (CONTRACTS §7.1).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppIdent {
    pub app: String,
    pub role: String,
    /// This node (`app.hello` prefers the bus's node name once attached).
    pub node: String,
    /// Bundle tree sha8.
    pub version: String,
    /// `[config]` values.
    pub config: Json,
    /// Granted on this machine (`pane.spawn`, `secrets:X`, …).
    pub grants: Vec<String>,
    /// The role's manifest `serve` / `on` (f16 checks `bus.serve` / `bus.on` against them).
    pub serve: Vec<String>,
    pub on: Vec<String>,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

/// `RpcError` → JSON-RPC `error`.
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
    let mut data = json!({"code": serde_json::to_value(e.code).unwrap_or(Json::Null)});
    if let Some(r) = reason_of(e) {
        data["reason"] = json!(r);
    }
    json!({"code": n, "message": e.message, "data": data})
}

/// A service's `err` in `bus.respond` → `RpcError` (`{code: "<snake_case>", message}`).
fn from_service_error(err: &Json) -> RpcError {
    let code = err.get("code").and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok()).filter(|c| *c != ErrorCode::Unknown).unwrap_or(ErrorCode::Internal);
    let message = err.get("message").and_then(Json::as_str).map(str::to_owned).unwrap_or_else(|| err.to_string());
    rpc(code, message)
}

/// A bus message as the service sees it (data as JSON).
pub fn msg_json(m: &BusMsg) -> Json {
    json!({
        "id": m.id, "topic": m.topic, "kind": if m.kind == BusKind::Request { "request" } else { "signal" },
        "from": m.from, "to": m.to, "app": m.app, "key": m.key, "data": mp_to_json(&m.data),
        "hops": m.hops, "ttl_ms": m.ttl_ms, "sent_ms": m.sent_ms,
    })
}

// ------------------------------------------------------------------ framing

async fn read_frame<R: AsyncRead + Unpin>(r: &mut BufReader<R>) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = None;
    let mut first = true;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return if first { Ok(None) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
        }
        first = false;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = Some(v.trim().parse::<usize>().map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad Content-Length"))?);
            }
        }
    }
    let len = len.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "missing Content-Length"))?;
    if len > MAX_BODY {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"));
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

// ------------------------------------------------------------------ the app sink

type Out = mpsc::UnboundedSender<Vec<u8>>;

/// The instance on the daemon bus: requests matching its `bus.serve`
/// patterns become `bus.request` notifications on the serving connection.
pub struct AppSink {
    ident: AppIdent,
    serve: Mutex<Vec<String>>,
    on: Mutex<Vec<String>>,
    /// The connection that called `bus.serve` (conn id, writer).
    out: Mutex<Option<(u64, Out)>>,
    /// Requests sent to the service, by message id.
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>,
}

impl AppSink {
    fn new(ident: AppIdent) -> Arc<AppSink> { Arc::new(AppSink { ident, serve: Mutex::default(), on: Mutex::default(), out: Mutex::default(), pending: Mutex::default() }) }

    pub fn ident(&self) -> &AppIdent { &self.ident }

    fn notify(&self, method: &str, params: Json) -> bool {
        let out = self.out.lock().unwrap().as_ref().map(|(_, o)| o.clone());
        let body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "method": method, "params": params})).unwrap_or_default();
        out.is_some_and(|o| o.send(body).is_ok())
    }

    fn respond(&self, id: &str, r: Result<Value, RpcError>) -> bool {
        match self.pending.lock().unwrap().remove(id) {
            Some(tx) => tx.send(r).is_ok(),
            None => false, // late (already timed out) or unknown: dropped
        }
    }

    /// The serving connection closed.
    fn conn_gone(&self, conn: u64) {
        let mut out = self.out.lock().unwrap();
        if out.as_ref().is_some_and(|(c, _)| *c == conn) {
            *out = None;
            self.serve.lock().unwrap().clear();
            self.on.lock().unwrap().clear();
        }
    }
}

#[async_trait]
impl BusSink for AppSink {
    fn name(&self) -> String { format!("app:{}/{}", self.ident.app, self.ident.role) }
    fn on(&self) -> Vec<String> { self.on.lock().unwrap().clone() }
    fn serve(&self) -> Vec<String> { self.serve.lock().unwrap().clone() }

    /// Only this app's messages reach the instance (CONTRACTS §7.2.2).
    fn accepts(&self, msg: &BusMsg) -> bool { msg.app == self.ident.app }

    async fn signal(&self, msg: &BusMsg) {
        // stub: f16 (bus.on, keys, limits)
        self.notify("bus.signal", json!({"msg": msg_json(msg)}));
    }

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        /// Forgets the pending entry however the request ends (the bus drops
        /// this future when the message ttl passes).
        struct Pending<'a>(&'a AppSink, &'a str);
        impl Drop for Pending<'_> {
            fn drop(&mut self) { self.0.pending.lock().unwrap().remove(self.1); }
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(msg.id.clone(), tx);
        let _guard = Pending(self, &msg.id);
        if !self.notify("bus.request", json!({"id": msg.id, "msg": msg_json(msg)})) {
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
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        // stub: f16 (peer uid check, ≤ 4 connections)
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

async fn accept_loop(daemon: Weak<Daemon>, sink: Arc<AppSink>, listener: UnixListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { return };
        let Some(conn) = daemon.upgrade().map(|d| d.next_conn_id()) else { return };
        tokio::spawn(serve_conn(daemon.clone(), sink.clone(), stream, conn));
    }
}

async fn serve_conn(daemon: Weak<Daemon>, sink: Arc<AppSink>, stream: UnixStream, conn: u64) {
    let (r, mut w) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            if write_frame(&mut w, &body).await.is_err() {
                return;
            }
        }
    });
    let mut r = BufReader::new(r);
    while let Ok(Some(body)) = read_frame(&mut r).await {
        let Ok(msg) = serde_json::from_slice::<Json>(&body) else {
            let _ = tx.send(serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}})).unwrap_or_default());
            continue;
        };
        let (Some(method), id) = (msg.get("method").and_then(Json::as_str).map(str::to_owned), msg.get("id").cloned()) else { continue };
        let Some(id) = id.filter(|i| !i.is_null()) else { continue }; // notifications from the service: none in f01b
        let params = msg.get("params").cloned().unwrap_or(Json::Null);
        let (daemon, sink, tx) = (daemon.clone(), sink.clone(), tx.clone());
        tokio::spawn(async move {
            let reply = match handle(&daemon, &sink, conn, &tx, &method, params).await {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": to_jsonrpc_error(&e)}),
            };
            let _ = tx.send(serde_json::to_vec(&reply).unwrap_or_default());
        });
    }
    sink.conn_gone(conn);
    drop(tx);
    let _ = writer.await;
}

fn str_param(p: &Json, k: &str) -> Result<String, RpcError> { p.get(k).and_then(Json::as_str).map(str::to_owned).ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("missing `{k}`"))) }

async fn handle(daemon: &Weak<Daemon>, sink: &Arc<AppSink>, conn: u64, out: &Out, method: &str, p: Json) -> Result<Json, RpcError> {
    let d = daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
    let ident = &sink.ident;
    match method {
        "app.hello" => {
            let node = Some(d.bus.node()).filter(|n| !n.is_empty()).unwrap_or_else(|| ident.node.clone());
            Ok(json!({"app": ident.app, "role": ident.role, "node": node, "version": ident.version, "config": ident.config, "grants": ident.grants}))
        }
        "bus.request" => {
            // stub: f16 (talk-rule hint, rate limit, in-flight caps)
            let params = BusPublishParams {
                topic: str_param(&p, "topic")?,
                kind: BusKind::Request,
                to: Some(str_param(&p, "to")?),
                data: json_to_mp(p.get("data").unwrap_or(&Json::Null)),
                timeout_ms: p.get("timeout_ms").and_then(Json::as_u64).unwrap_or(0),
                key: p.get("key").and_then(Json::as_str).unwrap_or_default().to_owned(),
                ..Default::default()
            };
            let origin = AppOrigin { app: ident.app.clone(), role: ident.role.clone(), node: d.bus.node(), conn };
            let r = d.bus.publish_app(origin, params).await?;
            Ok(json!({"reply": r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null)}))
        }
        "bus.serve" => {
            let patterns: Vec<String> = serde_json::from_value(p.get("patterns").cloned().unwrap_or(Json::Null)).map_err(|e| rpc(ErrorCode::InvalidParams, format!("patterns: {e}")))?;
            if let Some(bad) = patterns.iter().find(|p| !pattern_valid(p)) {
                return Err(rpc(ErrorCode::InvalidParams, format!("invalid pattern {bad:?}")));
            }
            // stub: f16 (patterns ⊆ the role's manifest `serve`)
            *sink.out.lock().unwrap() = Some((conn, out.clone()));
            *sink.serve.lock().unwrap() = patterns;
            Ok(json!({}))
        }
        "bus.respond" => {
            let id = str_param(&p, "id")?;
            let r = match p.get("err").filter(|e| !e.is_null()) {
                Some(e) => Err(from_service_error(e)),
                None => Ok(json_to_mp(p.get("ok").unwrap_or(&Json::Null))),
            };
            sink.respond(&id, r);
            Ok(json!({}))
        }
        // stub: f16 (bus.signal, bus.on, health.ok, pane.*, agents.*, log), f19 (kv.*, queue.*), f26 (secret.get), f24 (stream.*)
        m => Err(rpc(ErrorCode::UnknownMethod, format!("{m} is not implemented by this mmuxd yet"))),
    }
}
