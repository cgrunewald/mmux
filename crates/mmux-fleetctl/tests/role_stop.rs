//! GH #13 (bead g12): placement follows label changes, a re-install of an
//! unchanged bundle places again, and `apps stop|start <app>/<role> [--node N]`
//! holds an instance in the signed placement, on in-process daemons.
//!
//! ```text
//!  Controller ── Counting(DirectLink) ──► alpha beta gamma   (label worker, apps on; restartable)
//!  Mac relay (StaticNodes) names the daemons (reconcile needs the bus node)
//!  fixtures/demo-v1 ─► server ×1 (count), worker on every `label:worker` machine
//!  (a) label off beta ─► beta's worker stops, alpha/gamma untouched ─► label back ─► it returns
//!  (b) hold worker on the server's machine ─► stops there only ─► daemon restart + re-install keep it held
//!      ─► start ─► it returns; whole-role stop of the count role pauses it (failover does not move it)
//!  (c) label on beta while beta is cut off (no bundle reaches it: not placed) ─► heal ─► re-install of the
//!      unchanged bundle (0 chunks) places it
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use async_trait::async_trait;
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleetctl::{docs::CtlConfig, install::Hold, Approval, Controller, CtlError, DirectLink, FileKeyProvider, FileSecrets, FleetLink, InstallReport, Staged};
use mmux_proto::fleet::{InstanceState, InstanceStatus};
use mmux_relay::{Nodes, Relay, StaticNodes};
use mmuxd::{server, Config, Daemon};

/// Cap on condition waits: only a broken fleet reaches it (a loaded machine starts services slowly).
const T: Duration = mmux_testkit::CAP;

fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mfg").tempdir_in("/tmp").unwrap() }

/// `HOME` and friends → one temp dir per test process (before any daemon).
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
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

// ------------------------------------------------------------------ link

/// `DirectLink` + chunk-put counter.
struct Counting {
    inner: Arc<DirectLink>,
    puts: Mutex<u64>,
}

#[async_trait]
impl FleetLink for Counting {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        let r = self.inner.call(node, method, params).await;
        if r.is_ok() && method == "bundle.put" {
            *self.puts.lock().unwrap() += 1;
        }
        r
    }

    fn reachable(&self) -> BTreeSet<String> { self.inner.reachable() }
}

// ------------------------------------------------------------------ fleet

struct Node {
    dir: tempfile::TempDir,
    daemon: Arc<Daemon>,
    conn: Arc<HostConn>,
    serve: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// A daemon on `dir` (a restart passes the same dir: same state, same socket).
async fn start_node(name: &str, dir: tempfile::TempDir) -> Node {
    let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("data/plugins"));
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    let serve = tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("fleetctl-g12-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { dir, daemon, conn: Arc::new(conn), serve }
}

const WORKERS: [&str; 3] = ["alpha", "beta", "gamma"];

struct Fleet {
    nodes: BTreeMap<String, Node>,
    direct: Arc<DirectLink>,
    set: StaticNodes,
    link: Arc<Counting>,
    ctl: Controller,
    relay: Relay,
    _state: tempfile::TempDir,
}

impl Fleet {
    /// alpha, beta, gamma: label worker, enrolled.
    async fn start() -> Fleet {
        isolate_home();
        let direct = Arc::new(DirectLink::new());
        let set = StaticNodes::new();
        let mut nodes = BTreeMap::new();
        for n in WORKERS {
            let node = start_node(n, tmpdir()).await;
            direct.add(n, node.conn.clone());
            set.insert(n, (*node.conn).clone());
            nodes.insert(n.to_owned(), node);
        }
        let relay = Relay::start(Arc::new(set.clone()) as Arc<dyn Nodes>, Default::default(), "mac");
        for n in WORKERS {
            let d = &nodes[n].daemon;
            assert!(wait_for(T, || d.bus.node() == n).await, "{n} never attached to the Mac relay");
        }
        let link = Arc::new(Counting { inner: direct.clone(), puts: Mutex::default() });
        let state = tmpdir();
        let keys = Arc::new(FileKeyProvider::new(state.path().join("keys")));
        let secrets = Arc::new(FileSecrets::new(state.path().join("secrets")));
        let ctl = Controller::new(link.clone(), keys, secrets, &state.path().join("ctl")).unwrap();
        let mut cfg = CtlConfig::default();
        for n in WORKERS {
            cfg.labels.insert(n.into(), BTreeSet::from(["worker".to_owned()]));
        }
        ctl.set_config(cfg);
        for n in WORKERS {
            ctl.enroll(n).await.unwrap();
        }
        ctl.secrets().set("demo", "TOKEN", "tok").unwrap();
        ctl.set_wait_running(mmux_fleetctl::install::WAIT_RUNNING);
        Fleet { nodes, direct, set, link, ctl, relay, _state: state }
    }

    fn daemon(&self, n: &str) -> &Arc<Daemon> { &self.nodes[n].daemon }

    fn instance(&self, n: &str, app: &str, role: &str) -> Option<InstanceStatus> { self.daemon(n).apps.supervisor.status().into_iter().find(|s| s.app == app && s.role == role) }

    /// `role` of demo is up on `n` (any version).
    fn up(&self, n: &str, role: &str) -> bool { self.instance(n, "demo", role).is_some_and(|s| matches!(s.state, InstanceState::Running | InstanceState::Starting)) }

    fn pid(&self, n: &str, role: &str) -> Option<u32> { self.instance(n, "demo", role).and_then(|s| s.pid) }

    fn nodes_of(&self, role: &str) -> Vec<String> { self.ctl.placement().map(|p| p.1.apps["demo"].roles[role].nodes.clone()).unwrap_or_default() }

    fn cut(&self, n: &str) { self.direct.remove(n); }

    fn heal(&self, n: &str) { self.direct.add(n, self.nodes[n].conn.clone()); }

    fn puts(&self) -> u64 { *self.link.puts.lock().unwrap() }

    /// Stop `n`'s daemon (instances stop, state stays on disk) and start a new one on the same dir.
    async fn restart(&mut self, n: &str) {
        let old = self.nodes.remove(n).unwrap();
        self.direct.remove(n);
        self.set.remove(n);
        old.serve.abort();
        old.daemon.shutdown().await;
        let Node { dir, daemon, conn, .. } = old;
        drop(conn);
        drop(daemon);
        let node = start_node(n, dir).await;
        self.direct.add(n, node.conn.clone());
        self.set.insert(n, (*node.conn).clone());
        let d = node.daemon.clone();
        self.nodes.insert(n.to_owned(), node);
        assert!(wait_for(T, || d.bus.node() == n).await, "{n} never attached again after the restart");
    }

    async fn shutdown(&self) {
        for n in self.nodes.values() {
            n.daemon.apps.supervisor.shutdown_all().await;
        }
        self.relay.stop().await;
    }
}

fn fixture(name: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name) }

fn source() -> (tempfile::TempDir, PathBuf) {
    let t = tmpdir();
    let dir = t.path().join("demo");
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(fixture("demo-v1")).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
    }
    (t, dir)
}

fn yes() -> Approval { Approval { approved: true, deselected: Vec::new() } }

fn all_ok(r: &InstallReport) -> bool { !r.nodes.is_empty() && r.nodes.values().all(|o| o.ok) }

async fn install(f: &Fleet, dir: &Path) -> (Staged, InstallReport) {
    let staged = f.ctl.stage(dir.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&staged).await.unwrap();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    (staged, r)
}

fn labels(l: &[&str]) -> BTreeSet<String> { l.iter().map(|s| s.to_string()).collect() }

// ------------------------------------------------------------------ tests

fn up_pids(f: &Fleet, role: &str, nodes: &[&str]) -> Vec<Option<u32>> { nodes.iter().map(|n| f.pid(n, role)).collect() }

/// (a) GH #13 issue step 1: `fleet label --rm` on one machine stops that machine's
/// `every` instance at once (no re-install); the others keep running (same pids).
/// The label back starts it again with no new chunks. A `count` role whose holder
/// loses the label moves, fenced and committed like a failover.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn label_removed_stops_that_machine_only_and_label_back_restarts_it() {
    let f = Fleet::start().await;
    let (_t, dir) = source();
    install(&f, &dir).await;
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "workers up");
    let srv = f.nodes_of("server")[0].clone();
    let x = WORKERS.into_iter().find(|n| **n != srv).unwrap();
    let others: Vec<&str> = WORKERS.into_iter().filter(|n| *n != x).collect();
    let before = up_pids(&f, "worker", &others);
    let srv_pid = f.pid(&srv, "server");
    let v0 = f.ctl.placement().unwrap().0;

    let r = f.ctl.set_labels(x, labels(&[])).await.unwrap();
    assert_eq!(r.changes.len(), 1, "{r:#?}");
    assert_eq!((r.changes[0].role.as_str(), r.changes[0].removed.clone(), r.changes[0].added.is_empty()), ("worker", vec![x.to_owned()], true), "{r:#?}");
    assert!(r.version > v0, "a new placement was signed");
    assert!(!f.nodes_of("worker").contains(&x.to_owned()), "{:?}", f.nodes_of("worker"));
    assert!(wait_for(T, || !f.up(x, "worker")).await, "{x}'s worker stops once the label is gone");
    assert_eq!(up_pids(&f, "worker", &others), before, "the other machines' workers are untouched");
    assert_eq!(f.pid(&srv, "server"), srv_pid, "the server is untouched");
    assert!(before.iter().all(Option::is_some) && others.iter().all(|n| f.up(n, "worker")));

    let puts = f.puts();
    let r = f.ctl.set_labels(x, labels(&["worker"])).await.unwrap();
    assert_eq!((r.changes.len(), r.changes[0].added.clone()), (1, vec![x.to_owned()]), "{r:#?}");
    assert!(r.warnings.is_empty(), "{r:#?}");
    assert!(wait_for(T, || f.up(x, "worker")).await, "the label back starts {x}'s worker again");
    assert_eq!(f.puts(), puts, "{x} still had the bundle: no chunk sent");
    assert_eq!(up_pids(&f, "worker", &others), before, "still untouched");

    // the count role's holder loses the label: the server moves, fenced (epoch + 1) then committed
    let epoch = f.ctl.placement().unwrap().1.apps["demo"].roles["server"].epoch;
    let r = f.ctl.set_labels(&srv, labels(&[])).await.unwrap();
    let c = r.changes.iter().find(|c| c.role == "server").unwrap_or_else(|| panic!("{r:#?}"));
    assert!(c.fenced && c.removed == vec![srv.clone()] && c.added.len() == 1, "{r:#?}");
    let to = c.added[0].clone();
    let rp = f.ctl.placement().unwrap().1.apps["demo"].roles["server"].clone();
    assert_eq!((rp.nodes.clone(), rp.epoch, rp.committed), (vec![to.clone()], epoch + 1, true), "fenced, then committed once every hub acked");
    assert!(f.ctl.fences().is_empty(), "{:?}", f.ctl.fences());
    assert!(wait_for(T, || f.up(&to, "server") && !f.up(&srv, "server") && !f.up(&srv, "worker")).await, "the server runs on {to} only");
    f.shutdown().await;
}

/// (b) `apps stop demo/worker --node <server's machine>`: stopped there only (the
/// server on that machine and the other workers keep running), `stopped (held)` in
/// status, held across a daemon restart and a re-install of the same bundle;
/// `apps start` brings it back. Then a whole-role stop of the `count` role pauses
/// it: nowhere, and a tick (failover) does not move it; start brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_on_one_node_survives_a_restart_and_a_reinstall_and_start_brings_it_back() {
    let mut f = Fleet::start().await;
    let (_t, dir) = source();
    let (staged, _) = install(&f, &dir).await;
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "workers up");
    let srv = f.nodes_of("server")[0].clone();
    let others: Vec<&str> = WORKERS.into_iter().filter(|n| **n != srv).collect();
    let before = up_pids(&f, "worker", &others);

    let r = f.ctl.hold("demo", "worker", Some(&srv), Hold::Stop).await.unwrap();
    assert_eq!(r.changes.iter().map(|c| (c.role.clone(), c.removed.clone())).collect::<Vec<_>>(), vec![("worker".to_owned(), vec![srv.clone()])], "{r:#?}");
    let ap = f.ctl.placement().unwrap().1.apps["demo"].clone();
    assert!(ap.held_on("worker", &srv) && !ap.roles["worker"].nodes.contains(&srv), "{ap:?}");
    assert!(wait_for(T, || !f.up(&srv, "worker")).await, "stopped on {srv}");
    assert!(f.up(&srv, "server"), "the server on {srv} keeps running");
    assert_eq!(up_pids(&f, "worker", &others), before, "the other workers are untouched");

    let s = f.ctl.status().await.unwrap();
    let a = s.apps.iter().find(|a| a.name == "demo").unwrap();
    assert!(a.placed_but_missing.is_empty(), "{a:#?}");
    let text = mmux_fleetctl::status::format_status_at(&s, 0);
    assert!(text.lines().any(|l| l.starts_with(&format!("demo/worker@{srv} ")) && l.contains(" stopped (held) ")), "{text}");
    assert_eq!(a.health, mmux_fleetctl::AppHealth::Running, "a held instance is not a fault: {text}");

    // a daemon restart: the hold is in the signed placement the daemon keeps
    f.restart(&srv).await;
    assert!(wait_for(T, || f.up(&srv, "server")).await, "the server comes back on {srv} after the restart");
    assert!(!f.up(&srv, "worker"), "the held worker does not");
    assert_eq!(up_pids(&f, "worker", &others), before);

    // a re-install of the same bundle keeps the hold (and says so)
    let plan = f.ctl.plan(&f.ctl.stage(dir.to_str().unwrap()).await.unwrap()).await.unwrap();
    let w = plan.warnings.iter().find(|w| w.reason == mmux_fleetctl::install::warn::HELD).unwrap_or_else(|| panic!("{:?}", plan.warnings));
    assert!(w.text.contains(&format!("role worker: stopped on {srv}")), "{}", w.text);
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r) && r.chunks_sent == 0, "{r:#?}");
    assert!(!f.ctl.placement().unwrap().1.apps["demo"].roles["worker"].nodes.contains(&srv));
    assert!(!f.up(&srv, "worker"), "still held after the re-install");

    let r = f.ctl.hold("demo", "worker", Some(&srv), Hold::Start).await.unwrap();
    assert_eq!(r.changes.iter().map(|c| c.added.clone()).collect::<Vec<_>>(), vec![vec![srv.clone()]], "{r:#?}");
    assert!(f.ctl.placement().unwrap().1.apps["demo"].held.is_empty());
    assert!(wait_for(T, || f.up(&srv, "worker")).await, "start brings it back on {srv}");
    assert!(f.instance(&srv, "demo", "worker").is_some_and(|i| i.version == staged.tree[..8]));

    // the count role stopped without --node: paused everywhere, failover moves nothing
    f.ctl.hold("demo", "server", None, Hold::Stop).await.unwrap();
    assert!(f.nodes_of("server").is_empty());
    assert!(wait_for(T, || WORKERS.iter().all(|n| !f.up(n, "server"))).await, "the server stops everywhere");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    f.ctl.tick(now).await.unwrap();
    f.ctl.tick(now + 10 * mmux_fleet::placement::DEFAULT_FAILOVER_AFTER_MS).await.unwrap();
    assert!(f.nodes_of("server").is_empty() && f.ctl.fences().is_empty(), "nothing moved it");
    let text = mmux_fleetctl::status::format_status_at(&f.ctl.status().await.unwrap(), 0);
    assert!(text.lines().any(|l| l.starts_with("demo/server@") && l.contains(" stopped (held) ")), "{text}");
    assert!(matches!(f.ctl.hold("demo", "server", Some("alpha"), Hold::Start).await, Err(CtlError::Invalid(_))), "a whole-role stop is lifted by a whole-role start");
    f.ctl.hold("demo", "server", None, Hold::Start).await.unwrap();
    assert!(wait_for(T, || WORKERS.iter().filter(|n| f.up(n, "server")).count() == 1).await, "start brings the server back");
    f.shutdown().await;
}

/// (c) GH #13 issue step 2: a re-install of an unchanged bundle places again.
/// beta gets its label back while it is cut off: the bundle cannot reach it, so
/// it is not placed (a warning). Healed, `apps install` of the same tree (0 chunks)
/// places it and its worker runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reinstall_of_an_unchanged_bundle_after_a_label_change_places_again() {
    let f = Fleet::start().await;
    let (_t, dir) = source();
    install(&f, &dir).await;
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "workers up");
    let srv = f.nodes_of("server")[0].clone();
    let x = WORKERS.into_iter().find(|n| **n != srv).unwrap();
    f.ctl.set_labels(x, labels(&[])).await.unwrap();
    assert!(wait_for(T, || !f.up(x, "worker")).await);

    f.cut(x);
    let r = f.ctl.set_labels(x, labels(&["worker"])).await.unwrap();
    assert!(r.changes.is_empty() && r.warnings.iter().any(|w| w.contains(&format!("not placed on {x}"))), "{r:#?}");
    assert!(!f.nodes_of("worker").contains(&x.to_owned()));
    f.heal(x);

    let (_, r) = install(&f, &dir).await;
    assert_eq!(r.chunks_sent, 0, "the same tree: nothing to send");
    assert!(f.nodes_of("worker").contains(&x.to_owned()), "{:?}", f.nodes_of("worker"));
    assert!(wait_for(T, || f.up(x, "worker")).await, "the re-install placed {x}'s worker");
    f.shutdown().await;
}

// ------------------------------------------------------------------ GH #21: a held role keeps its grants

/// demo-v1 with `grants` on the worker role (an `every` role on alpha, beta, gamma).
fn source_with_worker_grants(grants: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let (t, dir) = source();
    let toml = std::fs::read_to_string(dir.join("app.toml")).unwrap();
    let list = grants.iter().map(|g| format!("{g:?}")).collect::<Vec<_>>().join(", ");
    let worker = "[roles.worker]\nplace = { every = true, where = [\"label:worker\"] }\nservice = { exec = [\"/bin/sh\", \"serve.sh\"] }\n";
    assert!(toml.contains(worker), "fixture changed: {toml}");
    std::fs::write(dir.join("app.toml"), toml.replace(worker, &format!("{worker}grants = [{list}]\n"))).unwrap();
    (t, dir)
}

/// The grants the controller's signed policy gives demo on `n` …
fn ctl_grants(f: &Fleet, n: &str) -> BTreeSet<mmux_fleet::Grant> { f.ctl.policy().and_then(|p| p.1.consent.get("demo").map(|c| mmux_fleet::consent::grants_for(c, n))).unwrap_or_default() }

/// … and the policy `n`'s daemon holds (what an instance there is checked against).
fn node_grants(f: &Fleet, n: &str) -> BTreeSet<mmux_fleet::Grant> {
    f.daemon(n).apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get("demo").map(|c| mmux_fleet::consent::grants_for(c, n))).unwrap_or_default()
}

/// GH #21: `apps stop demo/worker` (every machine), `apps install` of the same bundle, then
/// `apps start demo/worker`: the stopped role kept its consented grant on all its machines
/// (the plan lists them, asks nothing new, signs them into the policy), and the workers start
/// with it; the next install with the role running finds nothing new either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_while_a_role_is_stopped_keeps_its_grants_for_start() {
    use mmux_fleet::Grant;
    let f = Fleet::start().await;
    let (_t, dir) = source_with_worker_grants(&["pane.read"]);
    install(&f, &dir).await;
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "workers up");
    for n in WORKERS {
        assert!(ctl_grants(&f, n).contains(&Grant::PaneRead), "{n}: {:?}", ctl_grants(&f, n));
    }

    f.ctl.hold("demo", "worker", None, Hold::Stop).await.unwrap();
    assert!(f.nodes_of("worker").is_empty());
    assert!(wait_for(T, || WORKERS.iter().all(|n| !f.up(n, "worker"))).await, "the workers stop everywhere");

    let plan = f.ctl.plan(&f.ctl.stage(dir.to_str().unwrap()).await.unwrap()).await.unwrap();
    for n in WORKERS {
        let mc = plan.consent.machines.get(n).unwrap_or_else(|| panic!("{n} missing from the consent plan: {:#?}", plan.consent.machines));
        assert!(mc.roles.contains(&"worker".to_owned()) && mc.grants.contains(&Grant::PaneRead), "{n}: {mc:?}");
    }
    assert!(!plan.consent.needs_prompt && plan.consent.added.is_empty(), "nothing new: {:?}", plan.consent.added);
    assert!(plan.consent.removed.is_empty(), "the held role's grants are not dropped: {:?}", plan.consent.removed);
    assert!(plan.placement.apps["demo"].roles["worker"].nodes.is_empty(), "still held: no worker instance is placed");
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    for n in WORKERS {
        assert!(ctl_grants(&f, n).contains(&Grant::PaneRead), "the signed policy kept {n}'s grant: {:?}", ctl_grants(&f, n));
        assert!(!f.up(n, "worker"), "still stopped on {n}");
    }

    // `apps start` needs no consent: the grants are already in the policy
    let pv = f.ctl.policy().unwrap().0;
    f.ctl.hold("demo", "worker", None, Hold::Start).await.unwrap();
    assert_eq!(f.ctl.policy().unwrap().0, pv, "start signs no new policy");
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "start brings every worker back");
    for n in WORKERS {
        assert!(wait_for(T, || node_grants(&f, n).contains(&Grant::PaneRead)).await, "{n}'s daemon grants the running worker pane.read: {:?}", node_grants(&f, n));
    }
    let again = f.ctl.plan(&f.ctl.stage(dir.to_str().unwrap()).await.unwrap()).await.unwrap();
    assert!(!again.consent.needs_prompt && again.consent.added.is_empty(), "no grant comes back as new: {:?}", again.consent.added);
    f.shutdown().await;
}

/// GH #21: a version that adds a grant to a role stopped on one machine asks for it on that
/// machine too (nothing is granted silently), and the approved grant is there when it starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_grant_on_a_held_role_is_asked_for_on_its_held_machines() {
    use mmux_fleet::Grant;
    let f = Fleet::start().await;
    let (_t, dir) = source_with_worker_grants(&["pane.read"]);
    install(&f, &dir).await;
    assert!(wait_for(T, || WORKERS.iter().all(|n| f.up(n, "worker"))).await, "workers up");
    let srv = f.nodes_of("server")[0].clone();
    let x = WORKERS.into_iter().find(|n| **n != srv).unwrap();
    f.ctl.hold("demo", "worker", Some(x), Hold::Stop).await.unwrap();
    assert!(wait_for(T, || !f.up(x, "worker")).await, "stopped on {x}");

    let (_t2, dir2) = source_with_worker_grants(&["pane.read", "pane.write"]);
    let plan = f.ctl.plan(&f.ctl.stage(dir2.to_str().unwrap()).await.unwrap()).await.unwrap();
    assert!(plan.consent.needs_prompt, "{:?}", plan.consent.added);
    for n in WORKERS {
        assert!(plan.consent.added.contains(&format!("{n}: pane.write")), "{n}'s new grant is on the sheet: {:?}", plan.consent.added);
    }
    assert!(plan.consent.machines[x].grants.contains(&Grant::PaneWrite), "{:?}", plan.consent.machines[x]);
    assert!(!plan.placement.apps["demo"].roles["worker"].nodes.contains(&x.to_owned()), "still held on {x}");
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert!(ctl_grants(&f, x).is_superset(&BTreeSet::from([Grant::PaneRead, Grant::PaneWrite])), "{:?}", ctl_grants(&f, x));

    f.ctl.hold("demo", "worker", Some(x), Hold::Start).await.unwrap();
    assert!(wait_for(T, || f.up(x, "worker")).await, "start brings {x}'s worker back");
    assert!(wait_for(T, || node_grants(&f, x).contains(&Grant::PaneWrite)).await, "{:?}", node_grants(&f, x));
    f.shutdown().await;
}
