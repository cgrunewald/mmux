//! A fake app socket server (the daemon side of CONTRACTS §7.2) in-process:
//! Content-Length JSON-RPC on a unix socket in a temp dir, a scripted
//! handler, a log of every call, notifications pushed to the newest
//! connection, and `restart()` (close everything, rebind the same path) to
//! play a daemon restart.

#![allow(dead_code)]

use std::{
    io::BufReader,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use mmux_plugin_sdk::{
    framing,
    jsonrpc::{JsonRpcError, Message},
};
use serde_json::{json, Value};

/// One call the fake received.
#[derive(Debug, Clone)]
pub struct Call {
    pub conn: u64,
    pub method: String,
    pub params: Value,
    pub at: Instant,
}

/// What the scripted handler answers.
pub enum Reply {
    Ok(Value),
    /// `error{code: N, message, data: {code, reason?}}` as appsock sends it.
    Err { n: i64, code: &'static str, reason: Option<&'static str>, message: String },
    /// The built-in answer (hello, `{}` for registrations / respond / log / watch).
    Default,
    /// Never answer (an in-flight call).
    Hold,
}

impl Reply {
    pub fn err(code: &'static str, reason: Option<&'static str>) -> Reply {
        let n = match code {
            "permission_denied" => -32001,
            "timeout" => -32002,
            "not_found" => -32003,
            "busy" => -32004,
            "relay_down" => -32005,
            "unknown_method" => -32601,
            "invalid_params" => -32602,
            _ => -32603,
        };
        Reply::Err { n, code, reason, message: format!("fake {code}") }
    }
}

pub type Handler = Arc<dyn Fn(&Call) -> Reply + Send + Sync>;

struct Shared {
    calls: Mutex<Vec<Call>>,
    cv: Condvar,
    handler: Mutex<Handler>,
    conns: Mutex<Vec<(u64, UnixStream)>>,
    next_conn: AtomicU64,
}

pub struct Fake {
    _dir: tempfile::TempDir,
    path: PathBuf,
    shared: Arc<Shared>,
    stop: Mutex<Arc<AtomicBool>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

impl Fake {
    pub fn start(h: impl Fn(&Call) -> Reply + Send + Sync + 'static) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.worker.sock");
        let shared = Arc::new(Shared { calls: Mutex::default(), cv: Condvar::new(), handler: Mutex::new(Arc::new(h)), conns: Mutex::default(), next_conn: AtomicU64::new(1) });
        let f = Fake { _dir: dir, path, shared, stop: Mutex::new(Arc::new(AtomicBool::new(false))) };
        f.bind();
        f
    }

    pub fn path(&self) -> &Path { &self.path }

    pub fn set_handler(&self, h: impl Fn(&Call) -> Reply + Send + Sync + 'static) { *lock(&self.shared.handler) = Arc::new(h); }

    fn bind(&self) {
        let listener = UnixListener::bind(&self.path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        *lock(&self.stop) = stop.clone();
        let shared = self.shared.clone();
        thread::spawn(move || {
            for s in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(s) = s else { continue };
                let id = shared.next_conn.fetch_add(1, Ordering::SeqCst);
                lock(&shared.conns).push((id, s.try_clone().unwrap()));
                let shared = shared.clone();
                thread::spawn(move || serve_conn(shared, id, s));
            }
        });
    }

    /// Close every connection and the listener; the socket file is gone.
    pub fn kill(&self) {
        lock(&self.stop).store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.path); // wake accept()
        for (_, s) in lock(&self.shared.conns).drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        let _ = std::fs::remove_file(&self.path);
    }

    /// A daemon restart: everything closed, then the same path bound again.
    pub fn restart(&self) {
        self.kill();
        self.bind();
    }

    pub fn calls(&self) -> Vec<Call> { lock(&self.shared.calls).clone() }

    pub fn calls_of(&self, method: &str) -> Vec<Call> { self.calls().into_iter().filter(|c| c.method == method).collect() }

    /// Wait (≤ 15 s) until `ok(calls)`; panics with the log otherwise.
    pub fn wait(&self, what: &str, ok: impl Fn(&[Call]) -> bool) -> Vec<Call> {
        let end = Instant::now() + Duration::from_secs(15);
        let mut g = lock(&self.shared.calls);
        loop {
            if ok(&g) {
                return g.clone();
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}; calls: {:#?}", g.iter().map(|c| (c.conn, &c.method, &c.params)).collect::<Vec<_>>());
            g = self.shared.cv.wait_timeout(g, left.min(Duration::from_millis(100))).unwrap().0;
        }
    }

    /// Push a notification to the newest live connection.
    pub fn notify(&self, method: &str, params: Value) {
        let conns = lock(&self.shared.conns);
        let (_, s) = conns.last().expect("a connection");
        let mut w = s.try_clone().unwrap();
        framing::write_message(&mut w, &Message::notification(method, params).to_bytes()).unwrap();
    }

    /// Push an inbound bus request `{id, msg}`.
    pub fn push_request(&self, id: &str, topic: &str, data: Value) {
        self.notify("bus.request", json!({"id": id, "msg": {"id": id, "topic": topic, "kind": "request", "from": "beta", "app": "demo", "key": "", "data": data}}));
    }

    /// The `bus.respond` for request `id` (waits for it).
    pub fn response(&self, id: &str) -> Value {
        let calls = self.wait(&format!("bus.respond {id}"), |c| c.iter().any(|c| c.method == "bus.respond" && c.params["id"] == id));
        calls.into_iter().find(|c| c.method == "bus.respond" && c.params["id"] == id).unwrap().params
    }
}

impl Drop for Fake {
    fn drop(&mut self) { self.kill() }
}

fn serve_conn(shared: Arc<Shared>, conn: u64, s: UnixStream) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    while let Ok(Some(body)) = framing::read_message(&mut r) {
        let Ok(Message::Request { id, method, params }) = Message::from_slice(&body) else { continue };
        let call = Call { conn, method, params, at: Instant::now() };
        {
            lock(&shared.calls).push(call.clone());
            shared.cv.notify_all();
        }
        let h = lock(&shared.handler).clone();
        let reply = match h(&call) {
            Reply::Hold => continue,
            Reply::Ok(v) => Message::ok(id, v),
            Reply::Err { n, code, reason, message } => {
                let mut e = JsonRpcError::new(n, message);
                e.data = Some(match reason {
                    Some(r) => json!({"code": code, "reason": r}),
                    None => json!({"code": code}),
                });
                Message::err(id, e)
            }
            Reply::Default => Message::ok(
                id,
                match call.method.as_str() {
                    "app.hello" => json!({"app": "demo", "role": "worker", "node": "atlas", "version": "3f2a91c0", "config": {"max_agents": 2}, "grants": ["pane.spawn"]}),
                    _ => json!({}),
                },
            ),
        };
        if framing::write_message(&mut w, &reply.to_bytes()).is_err() {
            return;
        }
    }
}
