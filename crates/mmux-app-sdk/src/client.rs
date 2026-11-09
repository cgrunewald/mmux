//! The app socket client (real, f01): connect to `$MMUX_APP_SOCKET`, JSON-RPC
//! 2.0 with Content-Length framing (`mmux_plugin_sdk::framing`), `call`, and a
//! notifications pump. Blocking (std threads), no async runtime.
//!
//! ```text
//!  call() ──► writer ──────────────► mmuxd app socket
//!  pending[id] ◄── reader thread ◄── responses
//!  notifications() ◄──────────────── notifications (bus.request, bus.signal, kv.changed…)
//! ```

use std::{
    collections::HashMap,
    io::BufReader,
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

use mmux_plugin_sdk::{
    framing,
    jsonrpc::{JsonRpcError, Message},
};
use serde_json::Value;

use crate::error::AppError;

/// The env var naming the instance's app socket.
pub const ENV_SOCKET: &str = "MMUX_APP_SOCKET";

/// A notification from the daemon.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

type Reply = Result<Value, JsonRpcError>;
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Reply>>>>;

/// One connection to the app socket.
pub struct Client {
    writer: Arc<Mutex<UnixStream>>,
    pending: Pending,
    next_id: AtomicU64,
    notes: Mutex<Option<mpsc::Receiver<Notification>>>,
    closed: Arc<AtomicBool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

impl Client {
    /// Connect to `$MMUX_APP_SOCKET`.
    pub fn from_env() -> Result<Client, AppError> {
        let path = std::env::var_os(ENV_SOCKET).ok_or_else(|| AppError::new(crate::ErrorCode::InvalidParams, format!("${ENV_SOCKET} is not set")))?;
        Self::connect(Path::new(&path))
    }

    /// Connect and start the reader thread.
    pub fn connect(path: &Path) -> Result<Client, AppError> {
        let stream = UnixStream::connect(path).map_err(|e| AppError::new(crate::ErrorCode::RelayDown, format!("{}: {e}", path.display())))?;
        Self::from_stream(stream)
    }

    /// Wrap an already connected stream (tests use a socket pair).
    pub fn from_stream(stream: UnixStream) -> Result<Client, AppError> {
        let read = stream.try_clone().map_err(|e| AppError::new(crate::ErrorCode::Internal, e.to_string()))?;
        let writer = Arc::new(Mutex::new(stream));
        let pending: Pending = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let (notes_tx, notes_rx) = mpsc::channel();
        {
            let (writer, pending, closed) = (writer.clone(), pending.clone(), closed.clone());
            thread::Builder::new()
                .name("mmux-app-sdk-reader".into())
                .spawn(move || read_loop(read, writer, pending, closed, notes_tx))
                .map_err(|e| AppError::new(crate::ErrorCode::Internal, e.to_string()))?;
        }
        Ok(Client { writer, pending, next_id: AtomicU64::new(1), notes: Mutex::new(Some(notes_rx)), closed })
    }

    /// The socket closed (daemon gone); every call fails `RelayDown`.
    pub fn is_closed(&self) -> bool { self.closed.load(Ordering::SeqCst) }

    /// Call `method` and wait for its response (no deadline).
    pub fn call(&self, method: &str, params: Value) -> Result<Value, AppError> { self.call_inner(method, params, None) }

    /// Call with a deadline → `Timeout`.
    pub fn call_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, AppError> { self.call_inner(method, params, Some(timeout)) }

    fn call_inner(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, AppError> {
        if self.is_closed() {
            return Err(AppError::socket_closed());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        lock(&self.pending).insert(id, tx);
        if let Err(e) = self.send(&Message::request(id, method, params)) {
            lock(&self.pending).remove(&id);
            return Err(e);
        }
        // The reader may have closed between the check and the insert.
        if self.is_closed() {
            lock(&self.pending).remove(&id);
            return Err(AppError::socket_closed());
        }
        let reply = match timeout {
            Some(t) => rx.recv_timeout(t).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => AppError::new(crate::ErrorCode::Timeout, format!("{method}: no reply in {} ms", t.as_millis())),
                mpsc::RecvTimeoutError::Disconnected => AppError::socket_closed(),
            }),
            None => rx.recv().map_err(|_| AppError::socket_closed()),
        };
        if reply.is_err() {
            lock(&self.pending).remove(&id);
        }
        reply?.map_err(|e| AppError::from_rpc(&e))
    }

    /// Shut the socket down: the reader ends, waiting calls fail `RelayDown`.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = lock(&self.writer).shutdown(std::net::Shutdown::Both);
    }

    /// Send a notification (no response).
    pub fn notify(&self, method: &str, params: Value) -> Result<(), AppError> { self.send(&Message::notification(method, params)) }

    /// The notification stream; `Some` once (the first caller owns it). Ends
    /// when the socket closes.
    pub fn notifications(&self) -> Option<mpsc::Receiver<Notification>> { lock(&self.notes).take() }

    fn send(&self, m: &Message) -> Result<(), AppError> {
        let mut w = lock(&self.writer);
        framing::write_message(&mut *w, &m.to_bytes()).map_err(|e| {
            self.closed.store(true, Ordering::SeqCst);
            AppError::new(crate::ErrorCode::RelayDown, format!("app socket write: {e}"))
        })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Ends the reader thread.
        let _ = lock(&self.writer).shutdown(std::net::Shutdown::Both);
    }
}

fn read_loop(read: UnixStream, writer: Arc<Mutex<UnixStream>>, pending: Pending, closed: Arc<AtomicBool>, notes: mpsc::Sender<Notification>) {
    let mut r = BufReader::new(read);
    while let Ok(Some(body)) = framing::read_message(&mut r) {
        match Message::from_slice(&body) {
            Ok(Message::Response { id, result }) => {
                if let Some(tx) = id.as_u64().and_then(|id| lock(&pending).remove(&id)) {
                    let _ = tx.send(result);
                }
            }
            Ok(Message::Notification { method, params }) => {
                let _ = notes.send(Notification { method, params });
            }
            Ok(Message::Request { id, method, .. }) => {
                let reply = Message::err(id, JsonRpcError::method_not_found(&method));
                let _ = framing::write_message(&mut *lock(&writer), &reply.to_bytes());
            }
            // The SDK has no logging dependency: malformed daemon messages are dropped.
            Err(_) => {}
        }
    }
    closed.store(true, Ordering::SeqCst);
    // Waiting callers see the sender dropped → RelayDown.
    lock(&pending).clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A fake daemon on one end of a socket pair: answers `app.hello`, fails
    /// `boom` with a fleet reason, pushes one notification, then closes.
    fn fake_daemon(s: UnixStream) {
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut w = s;
        while let Ok(Some(body)) = framing::read_message(&mut r) {
            let Ok(Message::Request { id, method, .. }) = Message::from_slice(&body) else { continue };
            let reply = match method.as_str() {
                "app.hello" => Message::ok(id, json!({"app": "echo", "role": "server", "node": "atlas", "version": "3f2a91c0", "config": {"n": 2}, "grants": ["kv"]})),
                "boom" => {
                    let mut e = JsonRpcError::new(-32003, "no server");
                    e.data = Some(json!({"code": "not_found", "reason": "no_instance"}));
                    Message::err(id, e)
                }
                "bye" => {
                    framing::write_message(&mut w, &Message::notification("bus.signal", json!({"msg": {"topic": "x"}})).to_bytes()).unwrap();
                    return;
                }
                _ => Message::err(id, JsonRpcError::method_not_found(&method)),
            };
            framing::write_message(&mut w, &reply.to_bytes()).unwrap();
        }
    }

    #[test]
    fn hello_errors_notifications_and_close() {
        let (a, b) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || fake_daemon(b));
        let c = Client::from_stream(a).unwrap();
        let notes = c.notifications().expect("first take");
        assert!(c.notifications().is_none(), "notifications are taken once");
        let app = crate::App::with_client(c).unwrap();
        assert_eq!((app.app(), app.role(), app.node(), app.version()), ("echo", "server", "atlas", "3f2a91c0"));
        assert_eq!(app.config()["n"], 2);
        let e = app.client().call("boom", Value::Null).unwrap_err();
        assert_eq!((e.code, e.reason.as_deref()), (crate::ErrorCode::NotFound, Some("no_instance")));
        assert_eq!(app.client().call("nope", Value::Null).unwrap_err().code, crate::ErrorCode::UnknownMethod);
        // `bye`: the daemon sends a notification and closes without answering.
        let e = app.client().call_timeout("bye", Value::Null, Duration::from_secs(10)).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::RelayDown, "{e}");
        let n = notes.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n.method, "bus.signal");
        assert!(app.client().is_closed());
        assert_eq!(app.client().call("app.hello", Value::Null).unwrap_err().code, crate::ErrorCode::RelayDown);
        server.join().unwrap();
    }
}
