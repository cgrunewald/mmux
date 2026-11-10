//! Raw byte streams between app instances (CONTRACTS §7.5; bead f24): the
//! daemon end. A service asks for a stream to a role; the relay that routes
//! the pair asks both daemons for a PORTFWD-style channel (`relay.stream`)
//! and splices them like a bridge; each daemon bridges its channel to a
//! one-shot unix socket the service connects to.
//!
//! ```text
//!  opener service ─ stream.open{to, name} ─► Streams::open
//!     entry{id, Open} ─► bus request mmux.stream.open{name, stream: id, role} to `to` (app-scoped)
//!                                   │ relay (mmux_relay::streams::intercept): policy, ≤ 64/instance
//!     target daemon ◄─ relay.stream{stream, side: accept, app, role, name, from}
//!        role lists `name` in `streams`? (else NotFound) ─► channel + one-shot socket
//!        ─► notification stream.incoming{stream, name, from, role, path} to the target instance
//!     opener daemon ◄─ relay.stream{stream, side: open, app, role} ─► channel + one-shot socket
//!     relay: splice(opener ch, target ch), 512 KiB window per direction ─► reply {stream, node}
//!  ◄─ {stream, path}
//!
//!  one-shot socket (0600, dir 0700): accept once within ACCEPT_WAIT (peer uid = daemon uid),
//!    then the path is removed and the listener closed (a second connect fails);
//!    nobody within ACCEPT_WAIT ─► path removed, channel CLOSEd (the other side ends too)
//!  socket ⇄ channel: crate::streams::splice_socket's shape (credit both ways, no half-close:
//!    EOF ─► CLOSE ─► the relay closes the other side)
//! ```
//!
//! Stream bytes are never logged (only sizes, at trace).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, topics},
    frame::Frame,
    methods::{Call, PortFwdOpenResult},
    relay::{BusKind, BusPublishParams},
    value::Value,
    ChannelId,
};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::mpsc,
};

use super::appsock::AppIdent;
use crate::{
    bus::AppOrigin,
    config::AppsSection, // f47
    daemon::{ok, Daemon},
    outq::ConnOut,
    server::ConnCtx,
    streams::{close_frame, Stream, StreamKind, CHUNK, HIGH_WATER, PORTFWD_WINDOW}, // f47: EOF_GRACE → [apps] stream_eof_grace_ms
};

/// The relay-only daemon method that opens a stream's channel on the relay connection.
pub const RELAY_STREAM: &str = "relay.stream";
/// How long a one-shot socket waits for its service.
pub const ACCEPT_WAIT: Duration = Duration::from_secs(10);
/// How long `stream.open` waits for the relay to set the stream up.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// PORTFWD frames from the relay held before the socket writer takes them
/// (bytes are bounded by [`PORTFWD_WINDOW`]; this bounds the frame count).
const FRAMES: usize = 1024;

/// `stream.open` / `stream.accept` result: the stream id and the one-shot socket path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenedStream {
    pub stream: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// This daemon's instance opened it.
    Open,
    /// Incoming to this daemon's instance.
    Accept,
}

#[derive(Debug)]
struct Entry {
    app: String,
    role: String,
    side: Side,
    path: PathBuf,
    /// `relay.stream` gave it a channel (its task owns the cleanup from then on).
    bridged: bool,
}

type Table = Arc<Mutex<HashMap<String, Entry>>>;

/// Streams of this daemon's instances, by stream id.
#[derive(Debug, Default)]
pub struct Streams {
    st: Table,
}

/// `relay.stream` params (sent by `mmux_relay::streams`).
#[derive(Debug, Deserialize)]
struct RelayStreamParams {
    stream: String,
    side: String,
    #[serde(default)]
    app: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    from: String,
    #[serde(default)]
    from_role: String,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

/// `[a-z0-9_-]{1,32}` (the manifest's stream name rule).
pub fn name_valid(name: &str) -> bool { !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') }

/// Stream ids are ours (`st` + lowercase ULID); anything else from the relay is refused.
fn id_valid(id: &str) -> bool { !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

impl Streams {
    pub fn new() -> Streams { Streams::default() }

    /// Live and pending streams of `app`/`role` here (tests, diagnostics).
    pub fn count(&self, app: &str, role: &str) -> usize { self.st.lock().unwrap().values().filter(|e| e.app == app && e.role == role).count() }

    /// `stream.open{to, name}` from an instance: `{stream, path}` once the
    /// relay spliced it to the target instance.
    pub async fn open(&self, d: &Arc<Daemon>, ident: &AppIdent, to: &str, name: &str) -> Result<OpenedStream, RpcError> {
        if !name_valid(name) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad stream name {name:?} (want [a-z0-9_-]{{1,32}})")));
        }
        if to.is_empty() {
            return Err(rpc(ErrorCode::InvalidParams, "stream.open needs `to` (role:<app>/<role>)"));
        }
        let id = format!("st{}", ulid::Ulid::new().to_string().to_lowercase());
        let path = d.apps.runtime_dir().join(format!("{id}.sock"));
        self.st.lock().unwrap().insert(id.clone(), Entry { app: ident.app.clone(), role: ident.role.clone(), side: Side::Open, path: path.clone(), bridged: false });
        let data = Value::Map(vec![(Value::from("name"), Value::from(name)), (Value::from("stream"), Value::from(id.as_str())), (Value::from("role"), Value::from(ident.role.as_str()))]);
        let params = BusPublishParams { topic: topics::STREAM_OPEN.into(), kind: BusKind::Request, to: Some(to.to_owned()), data, timeout_ms: OPEN_TIMEOUT.as_millis() as u64, ..Default::default() };
        let origin = AppOrigin { app: ident.app.clone(), role: ident.role.clone(), node: d.bus.node(), conn: 0 };
        let r = d.bus.publish_app(origin, params).await;
        let bridged = {
            let mut st = self.st.lock().unwrap();
            let bridged = st.get(&id).is_some_and(|e| e.bridged);
            if !bridged {
                st.remove(&id); // never bridged: nothing else owns it
            }
            bridged
        };
        // An error after bridging: the relay closes our channel, and the bridge task cleans up.
        r?;
        if !bridged {
            return Err(rpc(ErrorCode::Internal, "the relay answered mmux.stream.open without opening a channel"));
        }
        tracing::debug!(app = %ident.app, role = %ident.role, stream = %id, %to, %name, "stream opened");
        Ok(OpenedStream { stream: id, path: path.to_string_lossy().into_owned() })
    }

    /// `stream.accept{stream}` from an instance that got `stream.incoming`:
    /// the same `{stream, path}` the notification carried.
    pub async fn accept(&self, ident: &AppIdent, stream: &str) -> Result<OpenedStream, RpcError> {
        let st = self.st.lock().unwrap();
        match st.get(stream).filter(|e| e.side == Side::Accept && e.app == ident.app && e.role == ident.role) {
            Some(e) => Ok(OpenedStream { stream: stream.to_owned(), path: e.path.to_string_lossy().into_owned() }),
            None => Err(rpc(ErrorCode::NotFound, format!("no incoming stream {stream:?} for {}/{}", ident.app, ident.role))),
        }
    }

    /// `relay.stream` (only from an attached relay connection): `None` = not that method.
    pub fn relay_call(&self, d: &Arc<Daemon>, conn: &Arc<ConnCtx>, call: &Call) -> Option<Result<Value, RpcError>> {
        let Call::Unknown { method, params } = call else { return None };
        if method != RELAY_STREAM {
            return None;
        }
        Some(self.relay_stream(d, conn, params))
    }

    fn relay_stream(&self, d: &Arc<Daemon>, conn: &Arc<ConnCtx>, params: &Value) -> Result<Value, RpcError> {
        if !d.apps.enabled() {
            return Err(fleet_error(ErrorCode::UnknownMethod, reason::OLD_DAEMON, "relay.stream is not served: [apps] enabled = false on this mmuxd"));
        }
        if conn.internal || d.bus.fabric_of(conn.id).is_none() {
            return Err(rpc(ErrorCode::PermissionDenied, "relay.stream is for the attached relay"));
        }
        let p: RelayStreamParams = mmux_proto::value::from_value(params).map_err(|e| rpc(ErrorCode::InvalidParams, format!("relay.stream: {e}")))?;
        if !id_valid(&p.stream) {
            return Err(rpc(ErrorCode::InvalidParams, "relay.stream: bad stream id"));
        }
        let path = match p.side.as_str() {
            "open" => {
                let mut st = self.st.lock().unwrap();
                let e = st.get_mut(&p.stream).filter(|e| e.side == Side::Open && !e.bridged && e.app == p.app && e.role == p.role);
                let Some(e) = e else { return Err(rpc(ErrorCode::NotFound, format!("no pending stream {:?} of {}/{} here", p.stream, p.app, p.role))) };
                e.bridged = true;
                e.path.clone()
            }
            "accept" => {
                let sink = d.apps.sinks.lock().unwrap().iter().find(|s| s.ident().app == p.app && s.ident().role == p.role).cloned();
                let Some(sink) = sink else { return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance of {}/{} on this node", p.app, p.role))) };
                if !sink.ident().streams.contains(&p.name) {
                    return Err(rpc(ErrorCode::NotFound, format!("role {}/{} does not take stream {:?} (its `streams`: {:?})", p.app, p.role, p.name, sink.ident().streams)));
                }
                let path = d.apps.runtime_dir().join(format!("{}.sock", p.stream));
                let mut st = self.st.lock().unwrap();
                if st.contains_key(&p.stream) {
                    return Err(rpc(ErrorCode::InvalidParams, format!("stream {:?} already exists here", p.stream)));
                }
                st.insert(p.stream.clone(), Entry { app: p.app.clone(), role: p.role.clone(), side: Side::Accept, path: path.clone(), bridged: true });
                drop(st);
                let guard = Guard { st: self.st.clone(), id: p.stream.clone(), path: path.clone() };
                let ch = bridge(d, conn, guard, &path)?;
                let note = json!({"stream": p.stream, "name": p.name, "from": p.from, "role": p.from_role, "path": path.to_string_lossy()});
                if !sink.notify(mmux_proto::fleet::appsock::NOTE_STREAM_INCOMING, note) {
                    d.close_stream(conn, ch, true); // drops the bridge task: entry + path go
                    return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("{}/{} has no connected service", p.app, p.role)));
                }
                return ok(&PortFwdOpenResult { channel: ch });
            }
            other => return Err(rpc(ErrorCode::InvalidParams, format!("relay.stream: bad side {other:?}"))),
        };
        let guard = Guard { st: self.st.clone(), id: p.stream.clone(), path: path.clone() };
        let ch = bridge(d, conn, guard, &path)?;
        ok(&PortFwdOpenResult { channel: ch })
    }
}

/// Removes a stream's entry and socket path when its bridge ends (or never starts).
struct Guard {
    st: Table,
    id: String,
    path: PathBuf,
}

impl Guard {
    fn unlink(&self) { let _ = std::fs::remove_file(&self.path); }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.unlink();
        self.st.lock().unwrap().remove(&self.id);
    }
}

/// Bind the one-shot socket at `path` (`0600`, dir `0700`).
fn bind_once(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        crate::paths::ensure_private_dir(dir)?;
    }
    let _ = std::fs::remove_file(path); // a stale socket
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// A channel on the relay connection `conn` bridged to a one-shot socket at `path`.
fn bridge(d: &Arc<Daemon>, conn: &Arc<ConnCtx>, guard: Guard, path: &Path) -> Result<ChannelId, RpcError> {
    let listener = bind_once(path).map_err(|e| rpc(ErrorCode::Internal, format!("stream socket {}: {e}", path.display())))?;
    let ch = conn.alloc.lock().unwrap().allocate().ok_or_else(|| rpc(ErrorCode::Busy, "channel ids exhausted"))?;
    conn.out.open_stream(ch, true);
    let (tx, rx) = mpsc::channel::<Bytes>(FRAMES);
    let task = tokio::spawn(run(conn.out.clone(), ch, listener, rx, guard, d.cfg.allowed_uid, d.cfg.daemon.apps.clone())); // f47: [apps] timers
    conn.streams.lock().unwrap().insert(ch, Stream { resource: None, kind: StreamKind::PortFwd(tx), tasks: vec![task.abort_handle()] });
    // the relay may send this much before our next CREDIT
    conn.out.push_ctrl(Frame::credit(ch, PORTFWD_WINDOW));
    Ok(ch)
}

fn close(out: &ConnOut, ch: ChannelId, why: &str) {
    if let Some(f) = close_frame(ch, why) {
        out.close_channel(ch, f);
    }
}

/// Wait for the one connection (≤ [`ACCEPT_WAIT`], daemon uid only), remove
/// the path, then pump socket ⇄ channel until either side ends.
async fn run(out: Arc<ConnOut>, ch: ChannelId, listener: UnixListener, rx: mpsc::Receiver<Bytes>, guard: Guard, uid: u32, t: AppsSection) { // f47: t
    let (wait, grace) = (Duration::from_millis(t.stream_accept_ms), Duration::from_millis(t.stream_eof_grace_ms)); // f47
    let deadline = tokio::time::Instant::now() + wait; // f47
    let sock = loop {
        match tokio::time::timeout_at(deadline, listener.accept()).await {
            Ok(Ok((s, _))) => match s.peer_cred() {
                Ok(c) if crate::server::peer_allowed(c.uid(), uid) => break Some(s),
                _ => tracing::warn!(stream = %guard.id, "stream socket: connection from a foreign uid refused"),
            },
            Ok(Err(e)) => {
                tracing::debug!(stream = %guard.id, err = %e, "stream socket accept failed");
                break None;
            }
            Err(_) => break None,
        }
    };
    // one-shot: nobody else gets in
    drop(listener);
    guard.unlink();
    let Some(sock) = sock else {
        tracing::debug!(stream = %guard.id, "stream socket unused for {} ms; closed", wait.as_millis()); // f47
        return close(&out, ch, "stream socket not connected in time");
    };
    pump(out, ch, sock, rx, grace).await; // f47
    drop(guard);
}

/// Wait until `ch` has room; `false` if the channel is gone.
async fn room(out: &ConnOut, ch: ChannelId) -> bool {
    loop {
        match out.queued(ch) {
            None => return false,
            Some(n) if n < HIGH_WATER => return true,
            Some(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

/// Socket ⇄ channel (the shape of `crate::streams::splice_socket`, for a unix
/// socket, both halves in this task so the stream's abort ends them):
///
/// ```text
///  socket ─► reader ══PORTFWD══► relay   (within the relay's CREDIT; queue backpressure)
///            EOF ─► CLOSE(ch) "eof" ─► writer: grace ([apps] stream_eof_grace_ms) idle ─► shutdown, end // f47
///  relay ══PORTFWD══► rx ─► writer ─► socket   (CREDIT back per batch written)
///  relay CLOSE ─► Stream dropped ─► this task aborted, socket closed
/// ```
async fn pump(out: Arc<ConnOut>, ch: ChannelId, sock: UnixStream, mut rx: mpsc::Receiver<Bytes>, grace: Duration) { // f47: grace
    let (mut r, mut w) = sock.into_split();
    let (eof_tx, mut eof_rx) = tokio::sync::watch::channel(false);
    let o = out.clone();
    let reader = async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if !room(&o, ch).await {
                break;
            }
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tracing::trace!(channel = ch.0, bytes = n, "stream: socket → relay");
                    for c in buf[..n].chunks(CHUNK) {
                        o.push_data(ch, 0, Bytes::copy_from_slice(c));
                    }
                }
            }
        }
        close(&o, ch, "eof");
        let _ = eof_tx.send(true);
    };
    let writer = async move {
        let mut eof = false;
        loop {
            let next = if eof {
                tokio::time::timeout(grace, rx.recv()).await.ok().flatten() // f47
            } else {
                tokio::select! {
                    b = rx.recv() => b,
                    _ = eof_rx.wait_for(|e| *e) => {
                        eof = true;
                        continue;
                    }
                }
            };
            let Some(b) = next else { break };
            if w.write_all(&b).await.is_err() {
                break;
            }
            out.push_ctrl(Frame::credit(ch, b.len() as u32));
        }
        let _ = w.shutdown().await;
    };
    tokio::join!(reader, writer);
}
