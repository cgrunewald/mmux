//! Every SDK command on any machine (CONTRACTS §18; bead f55).
//!
//! ```text
//!  app.machine("omarchy").panes_spawn(..)   ── this node? the method itself
//!                                           └─ else remote.call{node, method, params, timeout_ms}
//!                                              (the daemon sends mmux.call; omarchy authorizes)
//!  app.machines(Selector::All)?.agents_list(None) ── remote.nodes{selector} (verified roster /
//!     placement) ── one thread per node, per-node timeout ── [NodeResult{node, result}]
//! ```
//!
//! Errors from another node are typed ([`RemoteError`]): `GrantMissingOnTarget` (the app lacks the
//! grant ON that node), `Unreachable` (link / hub down, or no answer within the per-node timeout),
//! `OldDaemon` (that mmuxd has no remote calls), else the call's own [`AppError`]. A fan-out never
//! drops a node: every resolved node has a [`NodeResult`].

use std::{
    io::{BufRead, BufReader},
    os::unix::net::UnixStream,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    app::App,
    error::{AppError, ErrorCode},
    services::{Pane, SpawnOpts},
};

/// `data.reason`s of remote calls (CONTRACTS §18.3).
pub mod reasons {
    pub const GRANT_MISSING_ON_TARGET: &str = "grant_missing_on_target";
    pub const UNREACHABLE: &str = "unreachable";
    pub const OLD_DAEMON: &str = "old_daemon";
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    pub const LOCAL_ONLY: &str = "local_only";
}

/// Per-node timeout when none is set.
pub const DEFAULT_NODE_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra time the socket call gets over the remote call's own timeout.
const SLACK: Duration = Duration::from_secs(2);

/// Which nodes `machines` fans out to (resolved by the daemon from its verified docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// `"*"`: every machine in the roster.
    All,
    /// Roster machines with this label.
    Label(String),
    /// Exactly these nodes (unknown ones are reported unreachable, never dropped).
    Nodes(Vec<String>),
    /// The nodes the placement puts this app's role on.
    Role(String),
}

impl Selector {
    pub fn to_wire(&self) -> Value {
        match self {
            Selector::All => json!("*"),
            Selector::Label(l) => json!({"label": l}),
            Selector::Nodes(n) => json!({"nodes": n}),
            Selector::Role(r) => json!({"role": r}),
        }
    }
}

impl From<&str> for Selector {
    /// `"*"`, `"label:<l>"`, `"role:<r>"`, else one node name.
    fn from(s: &str) -> Self {
        match s {
            "*" => Selector::All,
            s if s.starts_with("label:") => Selector::Label(s["label:".len()..].to_owned()),
            s if s.starts_with("role:") => Selector::Role(s["role:".len()..].to_owned()),
            s => Selector::Nodes(vec![s.to_owned()]),
        }
    }
}

/// A failed call on another node, typed (CONTRACTS §18.3, §18.6).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoteError {
    #[error("{node}: grant missing on target: {message}")]
    GrantMissingOnTarget { node: String, message: String },
    #[error("{node} unreachable: {message}")]
    Unreachable { node: String, message: String },
    #[error("{node}: old daemon: {message}")]
    OldDaemon { node: String, message: String },
    #[error("{node}: {error}")]
    Call { node: String, error: AppError },
}

impl RemoteError {
    /// Type an [`AppError`] from a call on `node`.
    pub fn classify(node: &str, e: AppError) -> RemoteError {
        let node = node.to_owned();
        match e.reason.as_deref() {
            Some(reasons::GRANT_MISSING_ON_TARGET) => RemoteError::GrantMissingOnTarget { node, message: e.message },
            Some(reasons::UNREACHABLE) => RemoteError::Unreachable { node, message: e.message },
            Some(reasons::OLD_DAEMON) => RemoteError::OldDaemon { node, message: e.message },
            _ => RemoteError::Call { node, error: e },
        }
    }

    pub fn node(&self) -> &str {
        match self {
            RemoteError::GrantMissingOnTarget { node, .. } | RemoteError::Unreachable { node, .. } | RemoteError::OldDaemon { node, .. } | RemoteError::Call { node, .. } => node,
        }
    }

    /// `grant_missing_on_target` | `unreachable` | `old_daemon` | the error code (`not_found`, …).
    pub fn kind(&self) -> &str {
        match self {
            RemoteError::GrantMissingOnTarget { .. } => reasons::GRANT_MISSING_ON_TARGET,
            RemoteError::Unreachable { .. } => reasons::UNREACHABLE,
            RemoteError::OldDaemon { .. } => reasons::OLD_DAEMON,
            RemoteError::Call { error, .. } => error.code.as_str(),
        }
    }

    /// As the wire error: `{code, message, reason?}`.
    pub fn to_app_error(&self) -> AppError {
        match self {
            RemoteError::GrantMissingOnTarget { message, .. } => AppError::new(ErrorCode::PermissionDenied, message.clone()).with_reason(reasons::GRANT_MISSING_ON_TARGET),
            RemoteError::Unreachable { message, .. } => AppError::new(ErrorCode::RelayDown, message.clone()).with_reason(reasons::UNREACHABLE),
            RemoteError::OldDaemon { message, .. } => AppError::new(ErrorCode::UnknownMethod, message.clone()).with_reason(reasons::OLD_DAEMON),
            RemoteError::Call { error, .. } => error.clone(),
        }
    }
}

impl From<RemoteError> for AppError {
    fn from(e: RemoteError) -> AppError { e.to_app_error() }
}

/// The same service API, bound to one node ([`App::machine`]).
#[derive(Debug, Clone)]
pub struct Machine {
    app: App,
    node: String,
    timeout: Duration,
}

impl App {
    /// The service API on `node` (this node: the plain local calls).
    pub fn machine(&self, node: &str) -> Machine { Machine { app: self.clone(), node: node.to_owned(), timeout: DEFAULT_NODE_TIMEOUT } }

    /// A fan-out over the nodes `sel` resolves to (the daemon's verified roster / placement).
    pub fn machines(&self, sel: impl Into<Selector>) -> Result<Machines, AppError> {
        let v = self.call("remote.nodes", json!({"selector": sel.into().to_wire()}))?;
        let nodes = v.get("nodes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).ok_or_else(|| AppError::bad_reply("remote.nodes", &v))?;
        Ok(Machines { app: self.clone(), nodes, timeout: DEFAULT_NODE_TIMEOUT })
    }
}

impl Machine {
    pub fn node(&self) -> &str { &self.node }

    pub(crate) fn app_handle(&self) -> &App { &self.app } // f51: Machine::agents (agents.rs)

    /// This app's own node: calls go straight to the local method.
    pub fn is_local(&self) -> bool { self.node == self.app.node() }

    /// The longest one call on this node may take (default 30 s).
    pub fn with_timeout(mut self, t: Duration) -> Machine {
        self.timeout = t;
        self
    }

    /// Any app-socket method on this node.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, RemoteError> {
        let r = if self.is_local() {
            self.app.inner.call(method, params, self.timeout)
        } else {
            let p = json!({"node": self.node, "method": method, "params": params, "timeout_ms": self.timeout.as_millis() as u64});
            match self.app.inner.call("remote.call", p, self.timeout + SLACK) {
                // our own deadline passed with no word from the daemon: that node did not answer
                Err(e) if e.code == ErrorCode::Timeout && e.message.starts_with("remote.call: no reply in") => {
                    return Err(RemoteError::Unreachable { node: self.node.clone(), message: format!("no answer within {} ms", self.timeout.as_millis()) });
                }
                r => r,
            }
        };
        r.map_err(|e| RemoteError::classify(&self.node, e))
    }

    /// `pane.spawn` there (grant `pane.spawn` on that node).
    pub fn panes_spawn<S: AsRef<str>>(&self, argv: &[S], opts: SpawnOpts) -> Result<Pane, RemoteError> {
        let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
        let mut p = json!({"argv": argv});
        if let Some(c) = opts.cwd {
            p["cwd"] = json!(c);
        }
        if !opts.env.is_empty() {
            p["env"] = json!(opts.env);
        }
        if let Some(s) = opts.session {
            p["session"] = json!(s);
        }
        let v = self.call("pane.spawn", p)?;
        serde_json::from_value(v).map_err(|e| RemoteError::Call { node: self.node.clone(), error: AppError::bad_reply("pane.spawn", e) })
    }

    pub fn pane_write(&self, pane: &str, text: &str) -> Result<(), RemoteError> { self.call("pane.write", json!({"pane": pane, "text": text})).map(|_| ()) }

    pub fn pane_read(&self, pane: &str) -> Result<Value, RemoteError> { self.call("pane.read", json!({"pane": pane})) }

    pub fn agents_list(&self, pane: Option<&str>) -> Result<Vec<Value>, RemoteError> {
        let v = self.call("agents.list", json!({"pane": pane}))?;
        Ok(v.get("agents").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    /// One `agents.wait` there, bounded by `timeout` (and this machine's timeout).
    pub fn agents_wait(&self, pane: &str, states: &[&str], timeout: Duration) -> Result<Value, RemoteError> {
        let m = self.clone().with_timeout(self.timeout.max(timeout + SLACK));
        let v = m.call("agents.wait", json!({"pane": pane, "states": states, "timeout_ms": timeout.as_millis() as u64}))?;
        Ok(v.get("agent").cloned().unwrap_or(Value::Null))
    }

    pub fn agents_wait_done(&self, pane: &str, timeout: Duration) -> Result<Value, RemoteError> { self.agents_wait(pane, &["done"], timeout) }

    /// This app's instances there: `{node, instances}`.
    pub fn status(&self) -> Result<Value, RemoteError> { self.call("app.status", json!({})) }

    /// The log ring of this app's `role` there: `{lines, next_seq, truncated}`.
    pub fn logs(&self, role: &str, since_seq: u64) -> Result<Value, RemoteError> { self.call("app.logs", json!({"role": role, "since_seq": since_seq})) }

    /// Follow `role`'s log there: every line from `since_seq`, then new ones, in order, until the
    /// instance stops or the [`LogFollow`] is dropped.
    pub fn logs_follow(&self, role: &str, since_seq: u64) -> Result<LogFollow, RemoteError> {
        let v = self.call("app.logs", json!({"role": role, "since_seq": since_seq, "follow": true}))?;
        let path = v.get("path").and_then(Value::as_str).ok_or_else(|| RemoteError::Call { node: self.node.clone(), error: AppError::bad_reply("app.logs follow", &v) })?;
        let sock = UnixStream::connect(path).map_err(|e| RemoteError::Unreachable { node: self.node.clone(), message: format!("stream socket {path}: {e}") })?;
        let reader = BufReader::new(sock.try_clone().map_err(|e| RemoteError::Call { node: self.node.clone(), error: AppError::new(ErrorCode::Internal, e.to_string()) })?);
        Ok(LogFollow { reader, sock })
    }
}

/// A followed log: an iterator of `LogLine`s (`{seq, t_ms, stream, text}`); ends at EOF.
#[derive(Debug)]
pub struct LogFollow {
    reader: BufReader<UnixStream>,
    sock: UnixStream,
}

impl LogFollow {
    /// Give up waiting after `t` (`next` then returns `None`).
    pub fn set_read_timeout(&self, t: Option<Duration>) -> std::io::Result<()> { self.sock.set_read_timeout(t) }

    /// Stop following (the daemon closes the subscription on the other node).
    pub fn close(self) { let _ = self.sock.shutdown(std::net::Shutdown::Both); }
}

impl Iterator for LogFollow {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => serde_json::from_str(line.trim_end()).ok(),
        }
    }
}

/// One node's answer in a fan-out: `{node, ok, value | error}`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeResult {
    pub node: String,
    pub result: Result<Value, RemoteError>,
}

impl NodeResult {
    pub fn ok(&self) -> bool { self.result.is_ok() }

    pub fn value(&self) -> Option<&Value> { self.result.as_ref().ok() }

    pub fn error(&self) -> Option<&RemoteError> { self.result.as_ref().err() }

    /// `{node, ok: true, value}` | `{node, ok: false, error: {kind, message}}`.
    pub fn to_json(&self) -> Value {
        match &self.result {
            Ok(v) => json!({"node": self.node, "ok": true, "value": v}),
            Err(e) => json!({"node": self.node, "ok": false, "error": {"kind": e.kind(), "message": e.to_string()}}),
        }
    }
}

/// A fan-out ([`App::machines`]): every call runs on every node in parallel, each bounded by the
/// per-node timeout; results come back in node order, one per node.
#[derive(Debug, Clone)]
pub struct Machines {
    app: App,
    nodes: Vec<String>,
    timeout: Duration,
}

impl Machines {
    pub fn nodes(&self) -> &[String] { &self.nodes }

    /// Per-node timeout (default 30 s): a node silent that long is `Unreachable`.
    pub fn with_timeout(mut self, t: Duration) -> Machines {
        self.timeout = t;
        self
    }

    /// Run `f` against every node; returns within the per-node timeout (+ a little slack).
    pub fn each<F>(&self, f: F) -> Vec<NodeResult>
    where
        F: Fn(&Machine) -> Result<Value, RemoteError> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        let (tx, rx) = mpsc::channel::<(usize, Result<Value, RemoteError>)>();
        for (i, node) in self.nodes.iter().enumerate() {
            let m = self.app.machine(node).with_timeout(self.timeout);
            let (f, txi) = (f.clone(), tx.clone());
            let spawned = thread::Builder::new().name(format!("mmux-machines-{node}")).spawn(move || {
                let _ = txi.send((i, f(&m)));
            });
            if let Err(e) = spawned {
                let _ = tx.send((i, Err(RemoteError::Call { node: node.clone(), error: AppError::new(ErrorCode::Internal, e.to_string()) })));
            }
        }
        drop(tx);
        let mut out: Vec<Option<Result<Value, RemoteError>>> = vec![None; self.nodes.len()];
        let deadline = Instant::now() + self.timeout + SLACK;
        while out.iter().any(Option::is_none) {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok((i, r)) => out[i] = Some(r),
                Err(_) => break, // the rest did not answer in time
            }
        }
        self.nodes
            .iter()
            .zip(out)
            .map(|(node, r)| NodeResult {
                node: node.clone(),
                result: r.unwrap_or_else(|| Err(RemoteError::Unreachable { node: node.clone(), message: format!("no answer within {} ms", self.timeout.as_millis()) })),
            })
            .collect()
    }

    /// Any method on every node.
    pub fn call(&self, method: &str, params: Value) -> Vec<NodeResult> {
        let (method, params) = (method.to_owned(), params);
        self.each(move |m| m.call(&method, params.clone()))
    }

    pub fn agents_list(&self, pane: Option<&str>) -> Vec<NodeResult> { self.call("agents.list", json!({"pane": pane})) }

    pub fn panes_spawn<S: AsRef<str>>(&self, argv: &[S], opts: SpawnOpts) -> Vec<NodeResult> {
        let argv: Vec<String> = argv.iter().map(|s| s.as_ref().to_owned()).collect();
        self.each(move |m| m.panes_spawn(&argv, opts.clone()).map(|p| serde_json::to_value(p).unwrap_or(Value::Null)))
    }

    pub fn status(&self) -> Vec<NodeResult> { self.call("app.status", json!({})) }

    pub fn logs(&self, role: &str, since_seq: u64) -> Vec<NodeResult> { self.call("app.logs", json!({"role": role, "since_seq": since_seq})) }
}

#[cfg(test)]
mod tests {
    //! Against a fake app socket: routing (local vs remote.call), selector resolution, the typed
    //! errors, fan-out with a node that never answers.
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        sync::Mutex,
    };

    use super::*;
    use crate::client::Client;

    type Handler = Arc<dyn Fn(&str, &Value) -> Result<Value, (i64, &'static str, Option<&'static str>)> + Send + Sync>;

    /// A one-connection-at-a-time fake app socket answering `app.hello` + `handler`; records calls.
    struct Fake {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
    }

    fn read_frame(r: &mut impl Read) -> Option<Value> {
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if r.read(&mut b).ok()? == 0 {
                return None;
            }
            head.push(b[0]);
        }
        let h = String::from_utf8_lossy(&head);
        let len: usize = h.lines().find_map(|l| l.strip_prefix("Content-Length:")).map(|v| v.trim().parse().unwrap())?;
        let mut body = vec![0; len];
        r.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn write_frame(w: &mut impl Write, v: &Value) {
        let body = serde_json::to_vec(v).unwrap();
        let _ = w.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        let _ = w.write_all(&body);
    }

    fn fake(handler: Handler) -> Fake {
        let dir = tempfile::Builder::new().prefix("mrt").tempdir_in("/tmp").unwrap();
        let path = dir.path().join("app.sock");
        let l = UnixListener::bind(&path).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let rec = calls.clone();
        thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { return };
                let (h, rec) = (handler.clone(), rec.clone());
                thread::spawn(move || {
                    let mut r = s.try_clone().unwrap();
                    let w = Arc::new(Mutex::new(s));
                    while let Some(m) = read_frame(&mut r) {
                        let (method, params, id) = (m["method"].as_str().unwrap_or_default().to_owned(), m["params"].clone(), m["id"].clone());
                        rec.lock().unwrap().push((method.clone(), params.clone()));
                        let (h, w) = (h.clone(), w.clone());
                        // each call on its own thread: a slow answer must not hold the others
                        thread::spawn(move || {
                            let reply = if method == "app.hello" {
                                json!({"jsonrpc": "2.0", "id": id, "result": {"app": "demo", "role": "caller", "node": "atlas", "version": "v", "config": {}, "grants": []}})
                            } else {
                                match h(&method, &params) {
                                    Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                                    Err((n, code, reason)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": n, "message": format!("{code} {}", reason.unwrap_or("")), "data": {"code": code, "reason": reason}}}),
                                }
                            };
                            write_frame(&mut *w.lock().unwrap(), &reply);
                        });
                    }
                });
            }
        });
        Fake { _dir: dir, path, calls }
    }

    fn app(f: &Fake) -> App { App::with_client(Client::connect(&f.path).unwrap()).unwrap() }

    /// remote.call answers by node: omarchy ok, devbox-7 grant_missing_on_target, old-box old_daemon,
    /// gone unreachable, slow never answers in time.
    fn by_node() -> Handler {
        Arc::new(|method, p| match method {
            "remote.nodes" => Ok(json!({"nodes": match p["selector"].as_str() { Some("*") => json!(["atlas", "omarchy", "devbox-7", "old-box", "gone", "slow"]), _ => json!(["omarchy"]) }})),
            "remote.call" => match p["node"].as_str().unwrap_or_default() {
                "omarchy" => Ok(json!({"agents": [], "rev": 3, "method": p["method"], "params": p["params"]})),
                "devbox-7" => Err((-32001, "permission_denied", Some("grant_missing_on_target"))),
                "old-box" => Err((-32601, "unknown_method", Some("old_daemon"))),
                "gone" => Err((-32005, "relay_down", Some("unreachable"))),
                "slow" => {
                    thread::sleep(Duration::from_secs(3));
                    Ok(json!({}))
                }
                n => panic!("unexpected node {n}"),
            },
            "agents.list" => Ok(json!({"agents": [{"pane": "local"}], "rev": 1})),
            m => panic!("unexpected method {m}"),
        })
    }

    #[test]
    fn machine_routes_local_and_remote_calls() {
        let f = fake(by_node());
        let app = app(&f);
        // own node: the plain method
        let local = app.machine("atlas").agents_list(None).unwrap();
        assert_eq!(local, vec![json!({"pane": "local"})]);
        // another node: remote.call with the method, params and timeout
        assert!(app.machine("omarchy").agents_list(Some("p1")).unwrap().is_empty());
        let calls = f.calls.lock().unwrap().clone();
        let rc: Vec<&Value> = calls.iter().filter(|(m, _)| m == "remote.call").map(|(_, p)| p).collect();
        assert_eq!(rc.len(), 1);
        assert_eq!(rc[0]["node"], "omarchy");
        assert_eq!(rc[0]["method"], "agents.list");
        assert_eq!(rc[0]["params"], json!({"pane": "p1"}));
        assert_eq!(rc[0]["timeout_ms"], 30_000);
        assert!(calls.iter().any(|(m, p)| m == "agents.list" && p["pane"].is_null()), "the local call: {calls:?}");
    }

    #[test]
    fn remote_errors_are_typed() {
        let f = fake(by_node());
        let app = app(&f);
        let e = app.machine("devbox-7").agents_list(None).unwrap_err();
        assert!(matches!(&e, RemoteError::GrantMissingOnTarget { node, .. } if node == "devbox-7"), "{e:?}");
        assert_eq!(e.kind(), "grant_missing_on_target");
        assert!(matches!(app.machine("old-box").status().unwrap_err(), RemoteError::OldDaemon { .. }));
        assert!(matches!(app.machine("gone").pane_read("p").unwrap_err(), RemoteError::Unreachable { .. }));
        // back to the wire error with `?` in a run loop
        let a: AppError = e.into();
        assert_eq!((a.code, a.reason.as_deref()), (ErrorCode::PermissionDenied, Some("grant_missing_on_target")));
        // the SDK's own deadline: a node that does not answer in time is unreachable
        let e = app.machine("slow").with_timeout(Duration::from_millis(300)).status().unwrap_err();
        assert!(matches!(e, RemoteError::Unreachable { .. }), "{e:?}");
    }

    #[test]
    fn machines_fans_out_and_reports_every_node() {
        let f = fake(by_node());
        let app = app(&f);
        let ms = app.machines(Selector::All).unwrap().with_timeout(Duration::from_millis(500));
        assert_eq!(ms.nodes(), ["atlas", "omarchy", "devbox-7", "old-box", "gone", "slow"]);
        let t0 = Instant::now();
        let rs = ms.agents_list(None);
        let took = t0.elapsed();
        assert!(took < Duration::from_millis(500) + SLACK + Duration::from_millis(500), "returns within the per-node timeout: {took:?}");
        let kinds: Vec<(String, bool, String)> = rs.iter().map(|r| (r.node.clone(), r.ok(), r.error().map(|e| e.kind().to_owned()).unwrap_or_default())).collect();
        assert_eq!(
            kinds,
            vec![
                ("atlas".into(), true, String::new()),
                ("omarchy".into(), true, String::new()),
                ("devbox-7".into(), false, "grant_missing_on_target".into()),
                ("old-box".into(), false, "old_daemon".into()),
                ("gone".into(), false, "unreachable".into()),
                ("slow".into(), false, "unreachable".into()),
            ]
        );
        assert_eq!(rs[0].value().unwrap()["agents"][0]["pane"], "local");
        assert_eq!(rs[2].to_json()["ok"], false);
        assert_eq!(rs[2].to_json()["error"]["kind"], "grant_missing_on_target");
        // selectors on the wire
        let _ = app.machines(Selector::Label("gpu".into())).unwrap();
        let _ = app.machines("role:server").unwrap();
        let _ = app.machines(Selector::Nodes(vec!["a".into(), "b".into()])).unwrap();
        let sels: Vec<Value> = f.calls.lock().unwrap().iter().filter(|(m, _)| m == "remote.nodes").map(|(_, p)| p["selector"].clone()).collect();
        assert_eq!(sels, vec![json!("*"), json!({"label": "gpu"}), json!({"role": "server"}), json!({"nodes": ["a", "b"]})]);
    }
}
