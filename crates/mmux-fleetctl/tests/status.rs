//! f29: fleet-wide status, logs and the live feed, against in-process
//! daemons (instances started with `Supervisor::ensure` directly; signed
//! roster / policy / placement pushed like the controller does).
//!
//! ```text
//!  atlas ─┐                          ┌─ Daemon (temp socket) ── supervisor: echo/server
//!  forge ─┼── TestLink (FleetLink) ──┼─ Daemon               ── supervisor: echo/worker
//!  omarchy┘   Down | Hang per node   └─ Daemon               ── supervisor: echo/worker
//!  devbox ──── a bare fast Supervisor (crash loops in ~0.1 s)
//!  atlas ◄── HostConn via a cuttable unix proxy ── StatusFeeder::follow (watch, reconnect)
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_core::{
    conn::{
        host::{ConnectOpts, HostConn},
        Backoff,
    },
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Machine, Placement, Restart, RolePlacement, Roster, Service};
use mmux_fleetctl::{
    api::Result,
    status::{format_status_at, StatusEvent, UNREACHABLE},
    AppHealth, AppStatus, Controller, CtlError, FleetLink, FleetStatus, KeyProvider, NodeStatus, SecretStore,
};
use mmux_proto::{
    fleet::{m as fm, AppLogsParams, AppStatusResult, FleetEnrollParams, FleetPushParams, InstanceState, InstanceStatus, LogStream},
    value::{to_value, Value},
    ErrorCode, RpcError,
};
use mmuxd::{
    apps::supervisor::{InstanceSpec, Supervisor, SupervisorOpts},
    server,
    testclient::TestClient,
    Config, Daemon,
};
use tokio::{net::UnixListener, sync::broadcast, task::JoinHandle};

const T: Duration = Duration::from_secs(15);
const TREE: &str = "3f2a91c0d1e2f3a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9a0b1c2";
const V8: &str = "3f2a91c0";

// ------------------------------------------------------------------ env

fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

/// `HOME` / `XDG_*` at one temp dir for this test process (services inherit it).
fn isolate_home() {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let d = tmpdir();
        for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
            let p = d.path().join(sub);
            std::fs::create_dir_all(&p).unwrap();
            std::env::set_var(k, p);
        }
        d
    });
}

async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

// ------------------------------------------------------------------ nodes

struct Node {
    dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
}

impl Node {
    async fn start() -> Node {
        let dir = tmpdir();
        let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
        cfg.state_dir = dir.path().join("state");
        cfg.shell_integration_dir = Some(dir.path().join("si"));
        cfg.plugins_dir = Some(dir.path().join("data/plugins"));
        let sock = cfg.socket.clone();
        let daemon = Daemon::new(cfg);
        let l = server::bind(&sock).unwrap();
        tokio::spawn(server::serve(daemon.clone(), l));
        Node { dir, sock, daemon }
    }

    fn sup(&self) -> &Arc<Supervisor> { &self.daemon.apps.supervisor }

    fn spec(&self, app: &str, role: &str, script: &str) -> InstanceSpec { spec_in(self.dir.path(), app, role, script) }
}

fn spec_in(dir: &Path, app: &str, role: &str, script: &str) -> InstanceSpec {
    InstanceSpec {
        app: app.into(),
        role: role.into(),
        version: V8.into(),
        dir: dir.to_owned(),
        service: Service { exec: vec!["/bin/sh".into(), "-c".into(), script.into()], restart: Restart::OnFailure, ..Default::default() },
        socket: dir.join(format!("{app}.{role}.sock")),
        state_dir: dir.join(format!("state-{app}-{role}")),
        ..Default::default()
    }
}

async fn client(sock: &Path) -> TestClient {
    let mut c = TestClient::connect(sock).await.unwrap();
    c.hello().await.unwrap();
    c
}

/// Enroll every node and push signed roster + policy + placement (like the controller).
async fn push_docs(nodes: &BTreeMap<String, Node>, placement: &Placement, policy: &FleetPolicy) {
    let key = FleetKey::generate().unwrap();
    let mut roster = Roster { fleet: key.public().as_b64().to_owned(), machines: BTreeMap::new() };
    for (name, n) in nodes {
        let mut c = client(&n.sock).await;
        let id = c.call::<fm::FleetEnroll>(&FleetEnrollParams { node: name.clone(), fleet_pub: key.public().as_b64().to_owned() }).await.unwrap().unwrap();
        roster.machines.insert(name.clone(), Machine { sign_pub: id.sign_pub, enrolled_ms: 1, ..Default::default() });
    }
    let now = 1_700_000_000_000;
    let docs = vec![
        sign_doc(DocKind::Roster, 1, &roster, &key, now).unwrap().into(),
        sign_doc(DocKind::Policy, 1, policy, &key, now).unwrap().into(),
        sign_doc(DocKind::Placement, 1, placement, &key, now).unwrap().into(),
    ];
    for (name, n) in nodes {
        let mut c = client(&n.sock).await;
        let r = c.call::<fm::FleetPush>(&FleetPushParams { docs: docs.clone() }).await.unwrap().unwrap();
        assert!(r.docs.iter().all(|o| o.error.is_none()), "{name} refused docs: {r:?}");
    }
}

fn role(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|n| n.to_string()).collect(), epoch: 1, committed: true } }

/// echo: server@atlas, worker@forge+omarchy; batch: cron@atlas (never started).
fn fleet_docs() -> (Placement, FleetPolicy) {
    let mut p = Placement::default();
    p.apps.insert("echo".into(), AppPlacement { bundle: TREE.into(), roles: [("server".into(), role(&["atlas"])), ("worker".into(), role(&["forge", "omarchy"]))].into(), ..Default::default() });
    p.apps.insert("batch".into(), AppPlacement { bundle: "b0b1b2b3c4d5".into(), roles: [("cron".into(), role(&["atlas"]))].into(), ..Default::default() });
    let mut pol = FleetPolicy::default();
    pol.consent.insert("echo".into(), Consent { app: "echo".into(), version: "1.2.0".into(), ..Default::default() });
    (p, pol)
}

async fn three_nodes() -> BTreeMap<String, Node> {
    isolate_home();
    let mut nodes = BTreeMap::new();
    for n in ["atlas", "forge", "omarchy"] {
        nodes.insert(n.to_owned(), Node::start().await);
    }
    let (p, pol) = fleet_docs();
    push_docs(&nodes, &p, &pol).await;
    nodes
}

async fn shutdown(nodes: &BTreeMap<String, Node>) {
    for n in nodes.values() {
        n.sup().shutdown_all().await;
    }
}

// ------------------------------------------------------------------ the link

#[derive(Clone)]
enum Backend {
    Daemon(PathBuf),
    /// A bare supervisor: `app.status` / `app.logs` only.
    Sup(Arc<Supervisor>),
}

/// A `FleetLink` over raw daemon sockets. `down` nodes are not reachable;
/// `hang` nodes are listed reachable but never answer.
#[derive(Default)]
struct TestLink {
    nodes: Mutex<BTreeMap<String, Backend>>,
    down: Mutex<BTreeSet<String>>,
    hang: Mutex<BTreeSet<String>>,
}

impl TestLink {
    fn of(nodes: &BTreeMap<String, Node>) -> Arc<TestLink> {
        let l = TestLink::default();
        for (n, node) in nodes {
            l.nodes.lock().unwrap().insert(n.clone(), Backend::Daemon(node.sock.clone()));
        }
        Arc::new(l)
    }
    fn set(&self, which: &Mutex<BTreeSet<String>>, node: &str, on: bool) {
        let mut s = which.lock().unwrap();
        if on {
            s.insert(node.into());
        } else {
            s.remove(node);
        }
    }
}

/// msgpack → JSON (bins as byte arrays, like a JSON edge would carry them).
fn to_json(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Nil => J::Null,
        Value::Boolean(b) => J::Bool(*b),
        Value::Integer(i) => i.as_u64().map(J::from).or_else(|| i.as_i64().map(J::from)).unwrap_or(J::Null),
        Value::F32(f) => J::from(*f as f64),
        Value::F64(f) => J::from(*f),
        Value::String(s) => J::String(s.as_str().unwrap_or_default().to_owned()),
        Value::Binary(b) => J::Array(b.iter().map(|x| J::from(*x)).collect()),
        Value::Array(a) => J::Array(a.iter().map(to_json).collect()),
        Value::Map(m) => J::Object(m.iter().map(|(k, v)| (k.as_str().map_or_else(|| k.to_string(), str::to_owned), to_json(v))).collect()),
        Value::Ext(..) => J::Null,
    }
}

#[async_trait]
impl FleetLink for TestLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        if self.down.lock().unwrap().contains(node) {
            return Err(CtlError::Unreachable(node.into()));
        }
        if self.hang.lock().unwrap().contains(node) {
            std::future::pending::<()>().await;
        }
        let b = self.nodes.lock().unwrap().get(node).cloned().ok_or_else(|| CtlError::Unreachable(node.into()))?;
        let rpc = |error: RpcError| CtlError::Rpc { node: node.into(), error };
        match b {
            Backend::Daemon(sock) => {
                let mut c = TestClient::connect(&sock).await.map_err(|_| CtlError::Unreachable(node.into()))?;
                c.hello().await.map_err(rpc)?;
                let r = c.call_raw(method, to_value(&params).unwrap()).await.map_err(|e| CtlError::Other(e.to_string()))?;
                r.map(|v| to_json(&v)).map_err(rpc)
            }
            Backend::Sup(sup) => match method {
                "app.status" => Ok(serde_json::json!(AppStatusResult { instances: sup.status() })),
                "app.logs" => {
                    let p: AppLogsParams = serde_json::from_value(params).unwrap();
                    sup.logs(&p.app, &p.role, p.since_seq, p.max_bytes).map(|r| serde_json::json!(r)).ok_or_else(|| rpc(RpcError::new(ErrorCode::NotFound, "no instance")))
                }
                _ => Err(rpc(RpcError::new(ErrorCode::UnknownMethod, method))),
            },
        }
    }

    fn reachable(&self) -> BTreeSet<String> {
        let down = self.down.lock().unwrap().clone();
        self.nodes.lock().unwrap().keys().filter(|n| !down.contains(*n)).cloned().collect()
    }
}

struct NoKey;
impl KeyProvider for NoKey {
    fn fleet_key(&self) -> Result<FleetKey> { Err(CtlError::Other("no key".into())) }
}
struct NoSecrets;
impl SecretStore for NoSecrets {
    fn get(&self, _: &str, _: &str) -> Option<String> { None }
    fn set(&self, _: &str, _: &str, _: &str) -> Result<()> { Ok(()) }
}

fn controller(link: Arc<dyn FleetLink>, dir: &Path) -> Controller { Controller::new(link, Arc::new(NoKey), Arc::new(NoSecrets), &dir.join("ctl")).unwrap() }

fn app<'a>(s: &'a FleetStatus, name: &str) -> &'a AppStatus { s.apps.iter().find(|a| a.name == name).unwrap_or_else(|| panic!("no app {name} in {s:#?}")) }
fn inst<'a>(a: &'a AppStatus, role: &str, node: &str) -> &'a InstanceStatus { a.instances.iter().find(|i| i.role == role && i.node == node).unwrap_or_else(|| panic!("no {role}@{node} in {a:#?}")) }
fn node<'a>(s: &'a FleetStatus, name: &str) -> &'a NodeStatus { s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no node {name}")) }

const SLEEPER: &str = "echo up; exec sleep 600";

async fn start_echo(nodes: &BTreeMap<String, Node>) {
    for (n, role) in [("atlas", "server"), ("forge", "worker"), ("omarchy", "worker")] {
        let node = &nodes[n];
        node.sup().ensure(node.spec("echo", role, SLEEPER)).await.unwrap();
    }
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_node_keeps_its_instances_as_unknown() {
    let nodes = three_nodes().await;
    start_echo(&nodes).await;
    let link = TestLink::of(&nodes);
    let tmp = tmpdir();
    let ctl = controller(link.clone(), tmp.path());

    // all up
    let s = ctl.status().await.unwrap();
    let echo = app(&s, "echo");
    assert_eq!((echo.version.as_str(), echo.tree.as_str(), echo.health), ("1.2.0", TREE, AppHealth::Running), "{echo:#?}");
    assert_eq!(echo.instances.len(), 3);
    for (role, n) in [("server", "atlas"), ("worker", "forge"), ("worker", "omarchy")] {
        let i = inst(echo, role, n);
        assert_eq!((i.state, i.version.as_str()), (InstanceState::Running, V8));
        assert!(i.pid.is_some());
    }
    assert!(echo.placed_but_missing.is_empty());
    let batch = app(&s, "batch");
    assert_eq!(batch.placed_but_missing, vec![("cron".to_owned(), "atlas".to_owned())]);
    assert_eq!(batch.health, AppHealth::Failed, "nothing of batch runs");
    assert_eq!(s.nodes.iter().map(|n| (n.name.as_str(), n.reachable, n.old_daemon)).collect::<Vec<_>>(), vec![("atlas", true, false), ("forge", true, false), ("omarchy", true, false)]);
    assert!(s.nodes.iter().all(|n| n.facts_age_ms.is_some()), "facts fetched: {:?}", s.nodes);

    // omarchy listed reachable but never answers: 3 s budget, in parallel
    link.set(&link.hang, "omarchy", true);
    let t0 = Instant::now();
    let s = ctl.status().await.unwrap();
    assert!(t0.elapsed() < Duration::from_millis(4500), "per-node timeouts run in parallel: {:?}", t0.elapsed());
    let echo = app(&s, "echo");
    assert_eq!(echo.instances.len(), 3, "unreachable instances are kept: {echo:#?}");
    let w = inst(echo, "worker", "omarchy");
    assert_eq!((w.state, w.reason.as_deref(), w.version.as_str(), w.pid), (InstanceState::Unknown, Some(UNREACHABLE), V8, None));
    assert_eq!(inst(echo, "worker", "forge").state, InstanceState::Running);
    assert_eq!(echo.health, AppHealth::Degraded);
    assert!(!node(&s, "omarchy").reachable && node(&s, "forge").reachable);

    // a fresh controller that never saw omarchy: the placement still names it
    link.set(&link.hang, "omarchy", false);
    link.set(&link.down, "omarchy", true);
    let tmp2 = tmpdir();
    let fresh = controller(link.clone(), tmp2.path());
    let s = fresh.status().await.unwrap();
    let echo = app(&s, "echo");
    let w = inst(echo, "worker", "omarchy");
    assert_eq!((w.state, w.reason.as_deref(), w.version.as_str()), (InstanceState::Unknown, Some(UNREACHABLE), V8));
    assert_eq!(echo.health, AppHealth::Degraded);
    assert!(!node(&s, "omarchy").reachable);
    assert!(echo.placed_but_missing.is_empty(), "unreachable placements are unknown instances, not missing");

    // back up
    link.set(&link.down, "omarchy", false);
    let s = ctl.status().await.unwrap();
    assert_eq!(app(&s, "echo").health, AppHealth::Running);
    shutdown(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_daemon_is_reachable_and_flagged() {
    isolate_home();
    let link = Arc::new(TestLink::default());
    // a bare supervisor answers app.status but not fleet.facts → not old
    let tmp = tmpdir();
    let sup = Supervisor::with_opts(tmp.path().join("mmuxd.sock"), Arc::new(|| "devbox".to_owned()), SupervisorOpts::default());
    link.nodes.lock().unwrap().insert("devbox".into(), Backend::Sup(sup));
    // a pre-fleet daemon: every fleet method is unknown
    struct Old;
    #[async_trait]
    impl FleetLink for Old {
        async fn call(&self, node: &str, method: &str, _: serde_json::Value) -> Result<serde_json::Value> { Err(CtlError::Rpc { node: node.into(), error: RpcError::new(ErrorCode::UnknownMethod, method) }) }
        fn reachable(&self) -> BTreeSet<String> { ["relic".to_owned()].into() }
    }
    let s = controller(Arc::new(Old), tmp.path()).status().await.unwrap();
    assert_eq!(s.nodes, vec![NodeStatus { name: "relic".into(), reachable: true, old_daemon: true, facts_age_ms: None, link: None }]);
    let s = controller(link, &tmp.path().join("b")).status().await.unwrap();
    assert_eq!(s.nodes.iter().map(|n| (n.name.as_str(), n.reachable, n.old_daemon)).collect::<Vec<_>>(), vec![("devbox", true, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_loop_fails_the_app_with_its_reason_and_the_feed_says_so() {
    isolate_home();
    let tmp = tmpdir();
    let opts = SupervisorOpts { backoff_base_ms: 20, backoff_max_ms: 40, crash_limit: 3, crash_window_ms: 60_000, ..Default::default() };
    let sup = Supervisor::with_opts(tmp.path().join("mmuxd.sock"), Arc::new(|| "devbox".to_owned()), opts);
    let link = Arc::new(TestLink::default());
    link.nodes.lock().unwrap().insert("devbox".into(), Backend::Sup(sup.clone()));
    let ctl = controller(link, tmp.path());
    let feeder = ctl.feeder();
    let mut rx = ctl.watch();
    sup.set_emit(Arc::new(move |st: &InstanceStatus| feeder.instance("devbox", st.clone())));

    sup.ensure(spec_in(tmp.path(), "crashy", "job", "echo boom >&2; exit 3")).await.unwrap();
    let ok = wait_for(T, || sup.status().iter().any(|i| i.state == InstanceState::Failed)).await;
    assert!(ok, "never failed: {:?}", sup.status());
    let failed_at = Instant::now();
    // the feed carries the failed state within 1 s of the transition
    let got = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match rx.recv().await {
                Ok(StatusEvent::Instance { node, status }) if status.state == InstanceState::Failed => return (node, status),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("feed closed: {e}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no failed event within 1 s (waited {:?})", failed_at.elapsed()));
    assert_eq!((got.0.as_str(), got.1.node.as_str(), got.1.reason.as_deref()), ("devbox", "devbox", Some("crash_loop")));

    let s = ctl.status().await.unwrap();
    let a = app(&s, "crashy");
    assert_eq!(a.health, AppHealth::Failed);
    let i = inst(a, "job", "devbox");
    assert_eq!((i.state, i.reason.as_deref(), i.last_exit), (InstanceState::Failed, Some("crash_loop"), Some(3)));
    assert!(format_status_at(&s, 0).contains("crashy/job@devbox  failed  -  restarts "), "{}", format_status_at(&s, 0));
    sup.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn feed_coalesces_to_four_flushes_a_second_per_app() {
    isolate_home();
    let tmp = tmpdir();
    let ctl = controller(Arc::new(TestLink::default()), tmp.path());
    let feeder = ctl.feeder();
    let mut rx = ctl.watch();
    let t0 = Instant::now();
    // receive concurrently: timestamps are arrival times
    let collector = tokio::spawn(async move {
        let (mut echo, mut other): (Vec<(Duration, u32)>, u32) = (Vec::new(), 0);
        while let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(600), rx.recv()).await {
            match ev {
                StatusEvent::Instance { node, status } if status.app == "echo" => {
                    assert_eq!((node.as_str(), status.node.as_str()), ("forge", "forge"));
                    echo.push((t0.elapsed(), status.restarts));
                }
                StatusEvent::Instance { status, .. } if status.app == "other" => other += 1,
                e => panic!("unexpected {e:?}"),
            }
        }
        (echo, other)
    });
    // 100 changes of one instance + 1 of another app over ~1 s
    for n in 0..100u32 {
        feeder.instance("forge", InstanceStatus { app: "echo".into(), role: "worker".into(), restarts: n, state: InstanceState::Backoff, ..Default::default() });
        if n == 50 {
            feeder.instance("atlas", InstanceStatus { app: "other".into(), role: "r".into(), state: InstanceState::Running, ..Default::default() });
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (echo, other) = collector.await.unwrap();
    assert_eq!(other, 1, "another app is not held back by echo's gate");
    assert_eq!(echo.last().map(|e| e.1), Some(99), "the newest status is always delivered: {echo:?}");
    for w in echo.windows(2) {
        assert!(w[1].0 - w[0].0 >= Duration::from_millis(240), "flushes ≥ 250 ms apart: {echo:?}");
        assert!(w[1].1 > w[0].1, "in order: {echo:?}");
    }
    let span = echo.last().unwrap().0 - echo[0].0;
    assert!(echo.len() as u128 <= 1 + span.as_millis() / 250 + 1, "{} flushes in {span:?}", echo.len());
}

/// A unix socket proxy that can drop every connection (and refuse new ones).
struct Proxy {
    path: PathBuf,
    cut: Arc<std::sync::atomic::AtomicBool>,
    pipes: Arc<Mutex<Vec<JoinHandle<()>>>>,
    _accept: JoinHandle<()>,
}

impl Proxy {
    fn start(dir: &Path, target: PathBuf) -> Proxy {
        let path = dir.join("proxy.sock");
        let l = UnixListener::bind(&path).unwrap();
        let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pipes: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let (c2, p2) = (cut.clone(), pipes.clone());
        let accept = tokio::spawn(async move {
            while let Ok((mut a, _)) = l.accept().await {
                if c2.load(std::sync::atomic::Ordering::SeqCst) {
                    continue; // dropped
                }
                let target = target.clone();
                let h = tokio::spawn(async move {
                    if let Ok(mut b) = tokio::net::UnixStream::connect(&target).await {
                        let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
                    }
                });
                p2.lock().unwrap().push(h);
            }
        });
        Proxy { path, cut, pipes, _accept: accept }
    }
    fn cut(&self) {
        self.cut.store(true, std::sync::atomic::Ordering::SeqCst);
        for h in self.pipes.lock().unwrap().drain(..) {
            h.abort();
        }
    }
    fn heal(&self) { self.cut.store(false, std::sync::atomic::Ordering::SeqCst); }
}

async fn next_matching(rx: &mut broadcast::Receiver<StatusEvent>, within: Duration, what: &str, f: impl Fn(&StatusEvent) -> bool) -> StatusEvent {
    let r = tokio::time::timeout(within, async {
        loop {
            match rx.recv().await {
                Ok(e) if f(&e) => return e,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("feed closed: {e}"),
            }
        }
    })
    .await;
    r.unwrap_or_else(|_| panic!("no {what} within {within:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_follows_a_node_and_resyncs_after_reconnect() {
    let nodes = three_nodes().await;
    let atlas = &nodes["atlas"];
    let link = TestLink::of(&nodes);
    let tmp = tmpdir();
    let ctl = controller(link.clone(), tmp.path());
    let mut rx = ctl.watch();

    let proxy = Proxy::start(tmp.path(), atlas.sock.clone());
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(proxy.path.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: "f29-watch".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(200)), ..Default::default() };
    let conn = HostConn::connect("atlas", c, ui, opts).await.unwrap();
    let follow = ctl.feeder().follow("atlas", conn.clone());
    // let the subscription land
    tokio::time::sleep(Duration::from_millis(200)).await;

    let is = |state: InstanceState| move |e: &StatusEvent| matches!(e, StatusEvent::Instance { node, status } if node == "atlas" && status.app == "echo" && status.role == "server" && status.state == state);
    atlas.sup().ensure(atlas.spec("echo", "server", SLEEPER)).await.unwrap();
    next_matching(&mut rx, Duration::from_secs(1), "running", is(InstanceState::Running)).await;
    let t0 = Instant::now();
    atlas.sup().stop("echo", "server").await.unwrap();
    next_matching(&mut rx, Duration::from_secs(1), "stopped", is(InstanceState::Stopped)).await;
    assert!(t0.elapsed() < Duration::from_secs(6), "stop took {:?}", t0.elapsed());

    // cut the link; the instance starts while we cannot hear it
    proxy.cut();
    next_matching(&mut rx, T, "node down", |e| matches!(e, StatusEvent::NodeReachable { node, reachable: false } if node == "atlas")).await;
    atlas.sup().ensure(atlas.spec("echo", "server", SLEEPER)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    proxy.heal();
    next_matching(&mut rx, T, "node up", |e| matches!(e, StatusEvent::NodeReachable { node, reachable: true } if node == "atlas")).await;
    let snap = next_matching(&mut rx, T, "snapshot", |e| matches!(e, StatusEvent::Snapshot(_))).await;
    let StatusEvent::Snapshot(s) = snap else { unreachable!() };
    assert_eq!(inst(app(&s, "echo"), "server", "atlas").state, InstanceState::Running, "re-sync shows the missed start");

    // still following after the reconnect
    atlas.sup().stop("echo", "server").await.unwrap();
    next_matching(&mut rx, Duration::from_secs(1), "stopped after reconnect", is(InstanceState::Stopped)).await;
    follow.abort();
    shutdown(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_page_every_line_once_and_follow_tails() {
    let nodes = three_nodes().await;
    let forge = &nodes["forge"];
    let script = "i=0; while [ $i -lt 300 ]; do echo line-$i; i=$((i+1)); done; exec sleep 600";
    forge.sup().ensure(forge.spec("echo", "worker", script)).await.unwrap();
    let link = TestLink::of(&nodes);
    let tmp = tmpdir();
    let ctl = controller(link.clone(), tmp.path());
    let end = Instant::now() + T;
    loop {
        let r = ctl.logs("echo", "worker", "forge", 0, 0).await.unwrap();
        if r.lines.iter().any(|l| l.text == "line-299") {
            break;
        }
        assert!(Instant::now() < end, "never logged line-299");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // small pages: every line once, in order
    let (mut since, mut seqs, mut out, mut pages) = (0, Vec::new(), Vec::new(), 0);
    loop {
        let r = ctl.logs("echo", "worker", "forge", since, 200).await.unwrap();
        if r.lines.is_empty() {
            break;
        }
        assert!(!r.truncated, "nothing dropped yet");
        pages += 1;
        for l in &r.lines {
            seqs.push(l.seq);
            if l.stream == LogStream::Out {
                out.push(l.text.clone());
            }
        }
        assert!(r.next_seq > since);
        since = r.next_seq;
    }
    assert!(pages > 5, "{pages} pages of ≤ 200 bytes");
    assert!(seqs.windows(2).all(|w| w[1] > w[0]), "seqs strictly increase: {seqs:?}");
    assert_eq!(out, (0..300).map(|i| format!("line-{i}")).collect::<Vec<_>>());

    // follow from the middle: the rest, then a later line
    let mid = seqs[seqs.len() / 2];
    let mut f = ctl.follow_logs("echo", "worker", "forge", mid).every(Duration::from_millis(100));
    let first = f.next().await.unwrap();
    assert_eq!(first.lines.first().map(|l| l.seq), Some(mid + 1));
    assert_eq!(first.lines.last().map(|l| l.text.as_str()), Some("line-299"));
    let t0 = Instant::now();
    let tail = tokio::spawn(async move { (f.next().await, f.next_seq()) });
    tokio::time::sleep(Duration::from_millis(300)).await;
    forge.sup().restart("echo", "worker").await.unwrap();
    let (next, _) = tokio::time::timeout(T, tail).await.unwrap().unwrap();
    let next = next.unwrap();
    assert!(next.lines.iter().all(|l| l.seq > first.lines.last().unwrap().seq), "no line twice");
    assert!(t0.elapsed() >= Duration::from_millis(300));

    // unreachable node
    link.set(&link.down, "forge", true);
    assert!(matches!(ctl.logs("echo", "worker", "forge", 0, 0).await, Err(CtlError::Unreachable(n)) if n == "forge"));
    shutdown(&nodes).await;
}

#[test]
fn format_status_snapshot() {
    let now = 1_800_000_000_000u64;
    let i = |app: &str, role: &str, node: &str, state, since_ago_s: u64, restarts, reason: Option<&str>| InstanceStatus {
        app: app.into(),
        role: role.into(),
        node: node.into(),
        version: V8.into(),
        state,
        pid: Some(1),
        since_ms: if since_ago_s == 0 { 0 } else { now - since_ago_s * 1000 },
        restarts,
        reason: reason.map(Into::into),
        ..Default::default()
    };
    let s = FleetStatus {
        apps: vec![
            AppStatus {
                name: "beads-fleet".into(),
                version: "1.2.0".into(),
                tree: TREE.into(),
                instances: vec![
                    i("beads-fleet", "server", "atlas", InstanceState::Running, 7300, 0, None),
                    i("beads-fleet", "worker", "devbox-7", InstanceState::Unknown, 0, 2, Some(UNREACHABLE)),
                    i("beads-fleet", "worker", "forge", InstanceState::Running, 45, 1, None),
                ],
                placed_but_missing: vec![("worker".into(), "omarchy".into())],
                health: AppHealth::Degraded,
                ..Default::default()
            },
            AppStatus { name: "crashy".into(), instances: vec![i("crashy", "job", "forge", InstanceState::Failed, 600, 3, Some("crash_loop"))], health: AppHealth::Failed, ..Default::default() },
            AppStatus {
                name: "factory".into(),
                instances: vec![i("factory", "boss", "atlas", InstanceState::Running, 60, 0, None)],
                empty_roles: vec![("worker".into(), "0 machines match label:factory-worker".into())],
                health: AppHealth::Running,
                ..Default::default()
            },
        ],
        nodes: vec![],
    };
    let want = "\
beads-fleet/server@atlas     running  2h   restarts 0  v 3f2a91c0
beads-fleet/worker@devbox-7  unknown  -    restarts 2  v 3f2a91c0  unreachable
beads-fleet/worker@forge     running  45s  restarts 1  v 3f2a91c0
beads-fleet/worker@omarchy   missing  -    placed, not reported
crashy/job@forge             failed   -    restarts 3  v 3f2a91c0  crash_loop
factory/boss@atlas           running  1m   restarts 0  v 3f2a91c0
factory/worker               none     -    0 machines match label:factory-worker
";
    assert_eq!(format_status_at(&s, now), want);
    // GH #12: an empty every role is nothing missing; an app of only one is running (nothing to run)
    let health = mmux_fleetctl::status::health;
    assert_eq!(health(&s.apps[2]), AppHealth::Running);
    let pool = AppStatus { name: "pool".into(), empty_roles: vec![("worker".into(), "0 machines".into())], ..Default::default() };
    assert_eq!(health(&pool), AppHealth::Running);
    assert_eq!(health(&AppStatus { placed_but_missing: vec![("s".into(), "atlas".into())], ..pool.clone() }), AppHealth::Failed, "a missing instance still counts");
    assert_eq!(health(&AppStatus { name: "nothing".into(), ..Default::default() }), AppHealth::Failed, "no instance and no empty role: unchanged");
    assert_eq!(format_status_at(&FleetStatus::default(), now), "");
    assert_eq!(mmux_fleetctl::status::ago(3 * 86_400_000), "3d");
    assert_eq!(mmux_fleetctl::status::ago(59_000), "59s");
    assert_eq!(mmux_fleetctl::status::ago(61_000), "1m");
    // JSON is the stable machine form
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j["apps"][0]["health"], "degraded");
    assert_eq!(j["apps"][0]["instances"][1]["state"], "unknown");
    assert_eq!(serde_json::from_value::<FleetStatus>(j).unwrap(), s);
}
