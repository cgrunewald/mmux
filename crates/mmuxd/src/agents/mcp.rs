//! The MCP side of injected tools (harness/apps/CONTRACTS.md §17.7; bead f54): the
//! per-session MCP server in the daemon and `mmuxd mcp-bridge --session <id>`, the stdio
//! program a harness's MCP config runs.
//!
//! ```text
//!  harness (claude, codex, …) ── stdio, newline-delimited JSON-RPC 2.0 ──► mmuxd mcp-bridge --session as-…
//!                                                                             │ bytes only: no parsing,
//!                                                                             │ no logic, no credentials
//!                                       <daemon runtime dir>/agents/<id>/mcp.sock (0600, same uid only)
//!                                                                             ▼
//!  daemon: listen() ─ serve_conn ─ initialize · ping · tools/list · tools/call · notifications/cancelled
//!                         │  ▲ notifications/tools/list_changed (the session table's version moved)
//!                         ▼  │
//!                  tools.rs (scoping, rate, routing to the registering app, caps, events)
//! ```
//!
//! Protocol: MCP revision [`PROTOCOL_VERSION`] (<https://modelcontextprotocol.io/specification/2025-06-18>),
//! stdio transport (one JSON-RPC message per line, UTF-8, no embedded newlines). `initialize`
//! answers the client's requested revision when it is one of [`SUPPORTED_VERSIONS`] (the
//! tools surface used here is the same in each), else [`PROTOCOL_VERSION`]. Server
//! capabilities: `tools: {listChanged: true}` only. Batches (an array) are refused
//! (`-32600`; 2025-06-18 has none). Requests other than `ping` before `initialize` get
//! `-32600`. An unknown tool is `-32602`; every tool failure (handler error, timeout,
//! result over 256 KiB, rate limit) is a result with `isError: true`. A cancelled call
//! (`notifications/cancelled`) gets no response.
//!
//! The bridge connects (retrying ≤ 5 s while the socket is not there yet: the harness may
//! start before the daemon opened it) and splices; it exits when either side closes. The
//! socket's identity is the session: a bridge can only ever reach that session's tools.

use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use mmux_proto::agent_session::AgentSessionId;
use serde_json::{json, Value as Json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::mpsc,
    task::{AbortHandle, JoinHandle},
};

use super::tools::CallOutcome;
use crate::daemon::Daemon;

/// The MCP revision this server implements (pinned; see the module doc).
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Revisions a client may ask for in `initialize` (answered as asked).
pub const SUPPORTED_VERSIONS: &[&str] = &[PROTOCOL_VERSION, "2025-03-26", "2024-11-05"];
/// The session socket's file name.
pub const SOCKET_NAME: &str = "mcp.sock";
/// Longest JSON-RPC line accepted from a bridge.
pub const MAX_LINE: usize = 1 << 20;
/// Bridge connections per session.
pub const MAX_CONNS: usize = 4;
/// How long the bridge waits for the session socket to appear.
const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// `<daemon socket dir>/agents/<id>/mcp.sock` (the session's runtime dir, CONTRACTS §17.4).
pub fn socket_path(daemon_socket: &Path, id: &AgentSessionId) -> PathBuf {
    super::harness::session_dir(daemon_socket, id).join(SOCKET_NAME) // f50: the session dir, short enough for a socket (long HOME)
}

/// The argv a harness MCP config runs for `session` (for the adapters, f50).
pub fn bridge_argv(mmuxd: &Path, session: &AgentSessionId, daemon_socket: &Path) -> Vec<String> {
    vec![mmuxd.to_string_lossy().into_owned(), "mcp-bridge".into(), "--session".into(), session.to_string(), "--socket".into(), daemon_socket.to_string_lossy().into_owned()]
}

// ------------------------------------------------------------------ the bridge (stdio side)

/// `mmuxd mcp-bridge --session <id> [--socket <daemon socket>]`: splice stdin/stdout to the
/// session's MCP socket. Exits 0 when either side closes, 1 when it cannot connect, 2 on a
/// bad session id. stdout carries protocol bytes only; diagnostics go to stderr.
pub fn bridge(session: &str, daemon_socket: &Path) -> i32 {
    let id: AgentSessionId = match session.parse() {
        Ok(id) => id,
        Err(e) => {
            eprintln!("mmuxd mcp-bridge: {e}");
            return 2;
        }
    };
    let path = socket_path(daemon_socket, &id);
    let deadline = Instant::now() + CONNECT_WAIT;
    let sock = loop {
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(s) => break s,
            Err(e) if Instant::now() < deadline && matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                eprintln!("mmuxd mcp-bridge: {}: {e} (is agent session {id} running on this daemon?)", path.display());
                return 1;
            }
        }
    };
    let (mut up, mut down) = match (sock.try_clone(), sock.try_clone()) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("mmuxd mcp-bridge: {e}");
            return 1;
        }
    };
    // stdin → socket; EOF (the harness is done) half-closes, the daemon then closes its side
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if up.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    // socket → stdout, flushed per read (one message per line)
    let mut stdout = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match down.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
                    break;
                }
            }
        }
    }
    drop(sock);
    // the stdin thread may sit in a blocking read: leave without joining it
    std::process::exit(0)
}

// ------------------------------------------------------------------ the server (daemon side)

/// A session's bound MCP socket. Dropping it stops accepting, closes every connection
/// (their table version sender goes with the entry) and removes the file.
pub(crate) struct Listener {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir); // only when empty (a spawned session's files stay until it is pruned)
        }
    }
}

/// Bind `path` (dir `0700`, socket `0600`, a stale file replaced) for session `id`.
pub(crate) fn listen(d: &Arc<Daemon>, id: &AgentSessionId, path: &Path) -> std::io::Result<Listener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        crate::paths::ensure_private_dir(dir)?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let task = tokio::spawn(accept_loop(Arc::downgrade(d), id.clone(), l));
    Ok(Listener { path: path.to_owned(), task })
}

struct Slot(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) { self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst); }
}

async fn accept_loop(daemon: Weak<Daemon>, id: AgentSessionId, l: UnixListener) {
    use std::sync::atomic::Ordering;
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    loop {
        let Ok((stream, _)) = l.accept().await else { return };
        let Some(d) = daemon.upgrade() else { return };
        let uid = match stream.peer_cred() {
            Ok(c) => c.uid(),
            Err(e) => {
                tracing::warn!(session = %id, err = %e, "MCP socket peer credentials; refused");
                continue;
            }
        };
        if !crate::server::peer_allowed(uid, d.cfg.allowed_uid) {
            tracing::warn!(session = %id, peer_uid = uid, "MCP socket: connection from a foreign uid refused");
            continue;
        }
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            active.fetch_sub(1, Ordering::SeqCst);
            tracing::debug!(session = %id, "MCP socket: more than {MAX_CONNS} bridges; refused");
            continue;
        }
        let slot = Slot(active.clone());
        drop(d);
        tokio::spawn(serve_conn(daemon.clone(), id.clone(), stream, slot));
    }
}

fn response(id: &Json, result: Json) -> Json { json!({"jsonrpc": "2.0", "id": id, "result": result}) }

fn error(id: &Json, code: i64, message: impl Into<String>) -> Json { json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}}) }

/// A tool outcome as an MCP `tools/call` result.
fn call_result(out: CallOutcome) -> Option<Json> {
    Some(match out {
        CallOutcome::Unknown => return None,
        CallOutcome::ToolError(text) => json!({"content": [{"type": "text", "text": text}], "isError": true}),
        CallOutcome::Ok(v) => match v {
            // a handler that speaks MCP: its content (and structuredContent / isError) as given
            Json::Object(m) if m.get("content").is_some_and(Json::is_array) => {
                let mut r = serde_json::Map::new();
                r.insert("content".into(), m["content"].clone());
                r.insert("isError".into(), Json::Bool(m.get("isError").and_then(Json::as_bool).unwrap_or(false)));
                if let Some(s) = m.get("structuredContent").filter(|s| s.is_object()) {
                    r.insert("structuredContent".into(), s.clone());
                }
                Json::Object(r)
            }
            Json::String(s) => json!({"content": [{"type": "text", "text": s}], "isError": false}),
            Json::Object(_) => json!({"content": [{"type": "text", "text": v.to_string()}], "structuredContent": v, "isError": false}),
            other => json!({"content": [{"type": "text", "text": other.to_string()}], "isError": false}),
        },
    })
}

/// Read one line (without the newline) of at most [`MAX_LINE`] bytes; `Ok(None)` = EOF.
async fn read_line<R: tokio::io::AsyncRead + Unpin>(r: &mut BufReader<R>) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let n = (&mut *r).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    if !line.ends_with(b"\n") && line.len() > MAX_LINE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a message over {MAX_LINE} bytes")));
    }
    while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        line.pop();
    }
    Ok(Some(line))
}

type Inflight = Arc<Mutex<HashMap<String, AbortHandle>>>;

/// One bridge connection: MCP for session `id`.
async fn serve_conn(daemon: Weak<Daemon>, id: AgentSessionId, stream: UnixStream, _slot: Slot) {
    let (r, mut w) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Json>();
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let mut b = serde_json::to_vec(&msg).unwrap_or_default();
            b.push(b'\n');
            if w.write_all(&b).await.is_err() || w.flush().await.is_err() {
                return;
            }
        }
        let _ = w.shutdown().await;
    });
    let Some(mut version) = daemon.upgrade().and_then(|d| d.agents.tools.subscribe(&id)) else {
        drop(tx);
        let _ = writer.await;
        return;
    };
    version.mark_unchanged();
    tracing::debug!(session = %id, "MCP bridge connected");
    let inflight: Inflight = Arc::default();
    let mut lines = BufReader::new(r);
    let (mut initialize_seen, mut initialized) = (false, false);
    loop {
        let line = tokio::select! {
            l = read_line(&mut lines) => l,
            c = version.changed() => {
                if c.is_err() {
                    break; // the session ended
                }
                if initialized {
                    let _ = tx.send(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                }
                continue;
            }
        };
        let line = match line {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                let _ = tx.send(error(&Json::Null, INVALID_REQUEST, e.to_string()));
                break;
            }
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let msg: Json = match serde_json::from_slice(&line) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(error(&Json::Null, PARSE_ERROR, format!("parse error: {e}")));
                continue;
            }
        };
        let Some(obj) = msg.as_object() else {
            let _ = tx.send(error(&Json::Null, INVALID_REQUEST, "one JSON-RPC object per line (no batches)"));
            continue;
        };
        let Some(method) = obj.get("method").and_then(Json::as_str) else { continue }; // a response: we send no requests
        let params = obj.get("params").cloned().unwrap_or(Json::Null);
        let Some(rid) = obj.get("id").filter(|i| !i.is_null()).cloned() else {
            // notifications
            match method {
                "notifications/initialized" => initialized = initialize_seen,
                "notifications/cancelled" => {
                    let key = params.get("requestId").map(Json::to_string).unwrap_or_default();
                    if let Some(h) = inflight.lock().unwrap().remove(&key) {
                        h.abort();
                        tracing::debug!(session = %id, "MCP tools/call cancelled by the client");
                    }
                }
                _ => {}
            }
            continue;
        };
        if !initialize_seen && method != "initialize" && method != "ping" {
            let _ = tx.send(error(&rid, INVALID_REQUEST, "initialize first"));
            continue;
        }
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Json::as_str).unwrap_or_default();
                let v = if SUPPORTED_VERSIONS.contains(&asked) { asked } else { PROTOCOL_VERSION };
                initialize_seen = true;
                let _ = tx.send(response(
                    &rid,
                    json!({
                        "protocolVersion": v,
                        "capabilities": {"tools": {"listChanged": true}},
                        "serverInfo": {"name": "mmux", "title": "mmux app tools", "version": crate::VERSION},
                        "instructions": "Tools that mmux apps registered for this agent session, named mmux__<app>__<tool>.",
                    }),
                ));
            }
            "ping" => {
                let _ = tx.send(response(&rid, json!({})));
            }
            "tools/list" => {
                let Some(d) = daemon.upgrade() else { break };
                let tools = d.agents.tools.list(&d, &id).await;
                let _ = tx.send(response(&rid, json!({"tools": tools})));
            }
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Json::as_str).map(str::to_owned) else {
                    let _ = tx.send(error(&rid, INVALID_PARAMS, "tools/call needs `name`"));
                    continue;
                };
                let args = params.get("arguments").cloned().filter(|a| !a.is_null()).unwrap_or_else(|| json!({}));
                let (daemon, id, tx2, inf, key) = (daemon.clone(), id.clone(), tx.clone(), inflight.clone(), rid.to_string());
                let rid2 = rid.clone();
                // registered before the task can finish (it removes itself under the same lock)
                let mut g = inflight.lock().unwrap();
                let task = tokio::spawn(async move {
                    let Some(d) = daemon.upgrade() else { return };
                    let out = d.agents.tools.call_tool(&d, &id, &name, args).await;
                    inf.lock().unwrap().remove(&rid2.to_string());
                    let _ = tx2.send(match call_result(out) {
                        Some(r) => response(&rid2, r),
                        None => error(&rid2, INVALID_PARAMS, format!("unknown tool: {name}")),
                    });
                });
                g.insert(key, task.abort_handle());
            }
            m => {
                let _ = tx.send(error(&rid, METHOD_NOT_FOUND, format!("method not found: {m}")));
            }
        }
    }
    for (_, h) in inflight.lock().unwrap().drain() {
        h.abort();
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), writer).await;
    tracing::debug!(session = %id, "MCP bridge disconnected");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_map_to_mcp() {
        assert_eq!(call_result(CallOutcome::Unknown), None);
        let e = call_result(CallOutcome::ToolError("boom".into())).unwrap();
        assert_eq!((e["isError"].as_bool(), e["content"][0]["text"].as_str()), (Some(true), Some("boom")));
        let s = call_result(CallOutcome::Ok(json!("hi"))).unwrap();
        assert_eq!(s, json!({"content": [{"type": "text", "text": "hi"}], "isError": false}));
        let o = call_result(CallOutcome::Ok(json!({"n": 1}))).unwrap();
        assert_eq!((o["structuredContent"]["n"].as_i64(), o["isError"].as_bool()), (Some(1), Some(false)));
        let m = call_result(CallOutcome::Ok(json!({"content": [{"type": "text", "text": "x"}], "isError": true, "junk": 1}))).unwrap();
        assert_eq!(m, json!({"content": [{"type": "text", "text": "x"}], "isError": true}));
    }

    #[test]
    fn paths_and_argv() {
        let id = AgentSessionId::new();
        let p = socket_path(Path::new("/run/mmux/mmuxd.sock"), &id);
        assert_eq!(p, Path::new("/run/mmux/agents").join(id.as_str()).join("mcp.sock"));
        let a = bridge_argv(Path::new("/bin/mmuxd"), &id, Path::new("/run/mmux/mmuxd.sock"));
        assert_eq!(a[1..4], ["mcp-bridge".to_owned(), "--session".to_owned(), id.to_string()]);
        assert!(SUPPORTED_VERSIONS.contains(&PROTOCOL_VERSION));
    }
}
