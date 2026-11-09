//! f27 ctl docs (harness/apps/CONTRACTS.md §9.1, §9.2, §9.6, §9.8, §9.9):
//! the controller enrolls in-process daemons over a `DirectLink`, signs and
//! pushes the docs, and runs the control failover loop against real hubs.
//!
//! ```text
//!  Controller ── DirectLink (HostConn per daemon socket) ──► alpha beta gamma hub1 hub2
//!  Mac relay (StaticNodes: alpha beta gamma) ── relay.attach (node names, reconcile)
//!  Hub "home" on hub1, Hub "lab" on hub2 (accept mode, ws://127.0.0.1:0) ── docs from their daemon
//!
//!  demo/server on alpha ── alpha drops off the link ── tick(t0) NodeDown
//!     tick(t0 + 2.5 s) ─► Fenced v+1 (committed: false) ─► hubs: placement_frozen
//!     tick ─► every hub acked ─► Committed v+2 ─► beta runs it ─► alpha back: stops it
//!  hub2 unreachable ─► WaitingForHubs{[hub2]} forever ─► restart controller + hub2 back ─► Committed
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{AppManifest, AppPlacement, Consent, Placement, RolePlacement};
use mmux_fleetctl::{
    docs::{CtlConfig, DocUpdate},
    BusLink, Controller, CtlError, CtlEvent, DirectLink, FileKeyProvider, FileSecrets, FleetLink, MultiLink,
};
use mmux_proto::{
    fleet::{m as fm, reason, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundlePutParams, InstanceState, CHUNK},
    relay::BusMsg,
};
use mmux_relay::{
    accept::{HubConfig, HubOpts, HubTls},
    FleetState, Hub, Nodes, Relay, StaticNodes,
};
use mmuxd::{server, testclient::TestClient, Config, Daemon};

const T: Duration = Duration::from_secs(15);
const T0: u64 = 10_000_000;

fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mfc").tempdir_in("/tmp").unwrap() }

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

struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    conn: Arc<HostConn>,
}

async fn start_node(name: &str) -> Node {
    let dir = tmpdir();
    let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("data/plugins"));
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("fleetctl-test-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { _dir: dir, sock, daemon, conn: Arc::new(conn) }
}

struct Fleet {
    nodes: BTreeMap<String, Node>,
    link: Arc<DirectLink>,
    state: tempfile::TempDir,
    relay: Option<Relay>,
    hubs: BTreeMap<String, Hub>,
    _hub_dirs: Vec<tempfile::TempDir>,
}

impl Fleet {
    async fn start(names: &[&str], mac: &[&str]) -> Fleet {
        isolate_home();
        let link = Arc::new(DirectLink::new());
        let set = StaticNodes::new();
        let mut nodes = BTreeMap::new();
        for n in names {
            let node = start_node(n).await;
            link.add(n, node.conn.clone());
            if mac.contains(n) {
                set.insert(n, (*node.conn).clone());
            }
            nodes.insert(n.to_string(), node);
        }
        // the Mac relay names the daemons (reconcile needs the bus node)
        let relay = (!mac.is_empty()).then(|| Relay::start(Arc::new(set) as Arc<dyn Nodes>, Default::default(), "mac"));
        for n in mac {
            let d = &nodes[*n].daemon;
            assert!(wait_for(T, || d.bus.node() == *n).await, "{n} never attached to the Mac relay");
        }
        Fleet { nodes, link, state: tmpdir(), relay, hubs: BTreeMap::new(), _hub_dirs: Vec::new() }
    }

    fn controller(&self, cfg: CtlConfig) -> Controller {
        self.controller_with(self.link.clone(), cfg)
    }

    fn controller_with(&self, link: Arc<dyn FleetLink>, cfg: CtlConfig) -> Controller {
        let keys = Arc::new(FileKeyProvider::new(self.state.path().join("keys")));
        let secrets = Arc::new(FileSecrets::new(self.state.path().join("secrets")));
        let c = Controller::new(link, keys, secrets, &self.state.path().join("ctl")).unwrap();
        c.set_config(cfg);
        c
    }

    fn daemon(&self, n: &str) -> &Arc<Daemon> { &self.nodes[n].daemon }

    /// Held versions on `n`'s daemon.
    fn held(&self, n: &str) -> BTreeMap<String, u64> { self.daemon(n).apps.fleetdocs.docs().docs.into_iter().map(|d| (d.kind, d.version)).collect() }

    fn cut(&self, n: &str) { self.link.remove(n); }

    fn heal(&self, n: &str) { self.link.add(n, self.nodes[n].conn.clone()); }

    async fn start_hub(&mut self, node: &str, fabric: &str) -> String {
        let dir = tmpdir();
        let cfg = HubConfig { fabric: fabric.into(), listen: "ws://127.0.0.1:0/bus".into(), tls: HubTls::Plain, local_socket: Some(self.nodes[node].sock.clone()), state_dir: dir.path().to_owned(), node: node.into(), tokens_file: None };
        let opts = HubOpts { docs_poll: Duration::from_millis(100), ..Default::default() };
        let hub = Hub::start_with(cfg, opts).await.unwrap();
        let url = hub.url.clone();
        self.hubs.insert(node.to_owned(), hub);
        self._hub_dirs.push(dir);
        url
    }

    /// Where the hub on `node` routes a request to `role:demo/server`.
    fn hub_resolve(&self, node: &str) -> (u64, Result<Vec<String>, &'static str>) {
        let docs = self.hubs[node].relay.fleet();
        let v = docs.placement.as_ref().map_or(0, |p| p.0);
        let msg = BusMsg { to: Some("role:demo/server".into()), app: "demo".into(), from: "gamma".into(), ..Default::default() };
        (v, mmux_relay::fleet::resolve_role(&FleetState::new(docs), &msg))
    }

    fn server_state(&self, n: &str) -> Option<InstanceState> { self.daemon(n).apps.supervisor.status().into_iter().find(|s| s.app == "demo" && s.role == "server").map(|s| s.state) }

    async fn shutdown(&self) {
        for n in self.nodes.values() {
            n.daemon.apps.supervisor.shutdown_all().await;
        }
        for h in self.hubs.values() {
            h.stop().await;
        }
        if let Some(r) = &self.relay {
            r.stop().await;
        }
    }
}

fn mode(p: &Path) -> u32 { std::fs::metadata(p).unwrap().permissions().mode() & 0o777 }

fn workers() -> CtlConfig {
    let mut cfg = CtlConfig::default();
    for n in ["alpha", "beta", "gamma"] {
        cfg.labels.insert(n.into(), BTreeSet::from(["worker".to_owned()]));
    }
    cfg
}

// ------------------------------------------------------------------ enroll + push

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enroll_signs_pushes_and_refuses_a_bad_network() {
    let f = Fleet::start(&["alpha", "beta", "gamma"], &[]).await;
    let ctl = f.controller(workers());

    for n in ["alpha", "beta", "gamma"] {
        let id = ctl.enroll(n).await.unwrap();
        assert_eq!(id.node, n);
        assert!(!id.sign_pub.is_empty());
    }
    let (rv, roster) = ctl.roster().unwrap();
    assert_eq!(rv, 3, "one roster version per enrollment");
    assert_eq!(roster.machines.len(), 3);
    assert_eq!(roster.machines["alpha"].labels, BTreeSet::from(["worker".to_owned()]), "labels from config");
    assert_eq!(roster.fleet, ctl.keys().fleet_key().unwrap().public().0);
    let (pv, policy) = ctl.policy().unwrap();
    assert_eq!(pv, 1);
    assert!(policy.rules.iter().any(|r| r.text.starts_with("(built-in) control -> *")), "built-ins are in the signed policy");
    for n in ["alpha", "beta", "gamma"] {
        let held = f.held(n);
        assert_eq!(held.get("roster"), Some(&3), "{n} holds roster v3: {held:?}");
        assert_eq!(held.get("policy"), Some(&1), "{n}: {held:?}");
        assert_eq!(f.daemon(n).apps.fleetdocs.roster().unwrap().1, roster, "{n} holds the controller's roster");
    }
    // the key: 0600, never in the state dir docs
    let key = f.state.path().join("keys/fleet.key");
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&f.state.path().join("ctl/docs")), 0o700);
    assert_eq!(mode(&f.state.path().join("ctl/docs/roster.signed")), 0o600);

    // push is idempotent: same versions, nothing changes on the daemons
    let changes: Vec<u64> = ["alpha", "beta", "gamma"].iter().map(|n| f.daemon(n).apps.fleetdocs.changes()).collect();
    let r1 = ctl.push_docs().await.unwrap();
    let r2 = ctl.push_docs().await.unwrap();
    assert_eq!(r1, r2);
    for (n, np) in &r1.nodes {
        assert_eq!(np.error, None, "{n}");
        assert_eq!(np.versions, BTreeMap::from([("roster".to_owned(), 3), ("policy".to_owned(), 1)]), "{n}");
    }
    let after: Vec<u64> = ["alpha", "beta", "gamma"].iter().map(|n| f.daemon(n).apps.fleetdocs.changes()).collect();
    assert_eq!(changes, after, "an idempotent push does not reconcile anything");
    // re-enrolling the same machine changes nothing
    ctl.enroll("beta").await.unwrap();
    assert_eq!(ctl.roster().unwrap().0, 3);

    // a network.toml with an error is refused, nothing signed or pushed
    let bad = "[[fabric]]\nname = \"home\"\nmachines = [\"alpha\"]\nlink = \"ws\"\n";
    let e = ctl.set_network(bad).await.unwrap_err();
    let CtlError::Invalid(diags) = &e else { panic!("want Invalid, got {e:?}") };
    assert!(!diags.is_empty());
    assert!(ctl.network().is_none());
    for n in ["alpha", "beta", "gamma"] {
        assert_eq!(f.held(n).get("network"), None, "{n} got a refused network doc");
    }
    let good = "[[fabric]]\nname = \"home\"\nmachines = [\"alpha\", \"beta\", \"gamma\"]\nlink = \"relay-mac\"\nhub = \"mac\"\n";
    ctl.set_network(good).await.unwrap();
    ctl.set_network(good).await.unwrap();
    assert_eq!(ctl.network().unwrap().0, 1, "same network twice = one version");
    for n in ["alpha", "beta", "gamma"] {
        assert_eq!(f.held(n).get("network"), Some(&1), "{n}");
    }

    // labels: bad text refused; a change is roster v4 everywhere
    assert!(matches!(ctl.set_labels("beta", BTreeSet::from(["no spaces".to_owned()])).await, Err(CtlError::Invalid(_))));
    ctl.set_labels("beta", BTreeSet::from(["gpu".to_owned()])).await.unwrap();
    assert_eq!(ctl.roster().unwrap().0, 4);
    assert_eq!(f.held("gamma").get("roster"), Some(&4));
    drop(ctl);

    // restart: the state dir has everything
    let ctl = f.controller(workers());
    assert_eq!(ctl.roster().unwrap().0, 4);
    assert_eq!(ctl.roster().unwrap().1.machines["beta"].labels, BTreeSet::from(["gpu".to_owned()]));
    assert_eq!(ctl.labels_for("beta"), BTreeSet::from(["gpu".to_owned()]), "labels.toml survives a restart");
    assert_eq!(ctl.network().unwrap().0, 1);

    // an unreachable node is skipped and gets the docs on a later tick
    f.cut("gamma");
    ctl.set_labels("alpha", BTreeSet::from(["worker".to_owned(), "big".to_owned()])).await.unwrap();
    assert_eq!(f.held("gamma").get("roster"), Some(&4));
    let ev = ctl.tick(T0).await.unwrap();
    assert!(ev.contains(&CtlEvent::NodeDown { node: "gamma".into(), since_ms: T0 }), "{ev:?}");
    f.heal("gamma");
    let ev = ctl.tick(T0 + 1000).await.unwrap();
    assert!(ev.contains(&CtlEvent::NodeUp { node: "gamma".into() }), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, CtlEvent::Pushed { node, versions } if node == "gamma" && versions.get("roster") == Some(&5))), "{ev:?}");
    assert_eq!(f.held("gamma").get("roster"), Some(&5));
    // nothing behind: the next tick pushes nothing
    let ev = ctl.tick(T0 + 2000).await.unwrap();
    assert!(ev.is_empty(), "{ev:?}");
    f.shutdown().await;
}

// ------------------------------------------------------------------ failover

const APP_TOML: &str = r#"name = "demo"
version = "0.1.0"

[roles.server]
place = { count = 1, where = ["label:worker"] }
service = { exec = ["/bin/sleep", "600"] }
failover_after = "2s"
"#;

fn network_toml(home: &str, lab: &str) -> String {
    format!(
        r#"[[fabric]]
name = "home"
machines = ["alpha", "beta", "gamma"]
link = "ws"
hub = "hub1"

[[hub]]
fabric = "home"
on = "hub1"
listen = "{home}"

[[fabric]]
name = "lab"
machines = ["alpha", "beta", "gamma"]
link = "ws"
hub = "hub2"

[[hub]]
fabric = "lab"
on = "hub2"
listen = "{lab}"
"#
    )
}

/// Commit + activate the demo bundle on `node`; returns the tree.
async fn install_bundle(sock: &Path) -> String {
    let bytes = APP_TOML.as_bytes();
    let sha = mmuxd::apps::bundles::sha256_hex(bytes);
    assert!(bytes.len() <= CHUNK);
    let files = vec![BundleEntry { path: "app.toml".into(), mode: 0o644, size: bytes.len() as u64, chunks: vec![sha.clone()] }];
    let tree = mmuxd::apps::bundles::tree_sha(&files);
    let mut c = TestClient::connect(sock).await.unwrap();
    c.hello().await.unwrap();
    let have = c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: vec![sha.clone()] }).await;
    for s in have.missing {
        c.ok::<fm::BundlePut>(&BundlePutParams { sha: s, bytes: bytes.to_vec() }).await;
    }
    c.ok::<fm::BundleCommit>(&BundleCommitParams { app: "demo".into(), version: "0.1.0".into(), files, tree: tree.clone() }).await;
    c.ok::<fm::BundleActivate>(&BundleActivateParams { app: "demo".into(), tree: tree.clone() }).await;
    tree
}

/// Five daemons, two hubs, demo/server running on alpha. Returns the
/// controller and the placement version that put it there.
async fn failover_fleet() -> (Fleet, Controller, u64) {
    let mut f = Fleet::start(&["alpha", "beta", "gamma", "hub1", "hub2"], &["alpha", "beta", "gamma"]).await;
    let ctl = f.controller(workers());
    for n in ["alpha", "beta", "gamma", "hub1", "hub2"] {
        ctl.enroll(n).await.unwrap();
    }
    let home = f.start_hub("hub1", "home").await;
    let lab = f.start_hub("hub2", "lab").await;
    ctl.set_network(&network_toml(&home, &lab)).await.unwrap();
    let (_, roster) = ctl.roster().unwrap();
    assert!(roster.machines["hub1"].hub && roster.machines["hub2"].hub && !roster.machines["alpha"].hub, "hub flags from the network doc");

    let mut tree = String::new();
    for n in ["alpha", "beta", "gamma"] {
        tree = install_bundle(&f.nodes[n].sock).await;
    }
    let manifest: AppManifest = AppManifest::parse(APP_TOML).unwrap();
    let mut p = Placement::default();
    p.apps.insert("demo".into(), AppPlacement { bundle: tree, roles: [("server".to_owned(), RolePlacement { nodes: vec!["alpha".into()], epoch: 1, committed: true })].into(), ..Default::default() });
    let report = ctl
        .update_docs(DocUpdate {
            apps: Some([("demo".to_owned(), manifest)].into()),
            consent: Some([("demo".to_owned(), Consent { app: "demo".into(), version: "0.1.0".into(), ..Default::default() })].into()),
            placement: Some(p),
        })
        .await
        .unwrap();
    assert!(report.nodes.values().all(|np| np.error.is_none()), "{report:?}");
    let (pv, _) = ctl.placement().unwrap();
    let policy = ctl.policy().unwrap().1;
    assert!(policy.rules.iter().any(|r| r.text.starts_with("(built-in)")), "built-ins stay with app rules");
    assert!(policy.consent.contains_key("demo"));
    assert!(wait_for(T, || f.server_state("alpha") == Some(InstanceState::Running)).await, "alpha never ran demo/server: {:?}", f.server_state("alpha"));
    for h in ["hub1", "hub2"] {
        assert!(wait_for(T, || f.hub_resolve(h) == (pv, Ok(vec!["alpha".to_owned()]))).await, "{h}: {:?}", f.hub_resolve(h));
    }
    (f, ctl, pv)
}

fn has<F: Fn(&CtlEvent) -> bool>(ev: &[CtlEvent], f: F) -> bool { ev.iter().any(f) }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failover_fences_waits_for_every_hub_then_commits() {
    let (f, ctl, pv) = failover_fleet().await;
    assert!(ctl.tick(T0).await.unwrap().is_empty());

    // the holder drops off the controller's link (its daemon keeps running: a partition)
    f.cut("alpha");
    let ev = ctl.tick(T0 + 100).await.unwrap();
    assert_eq!(ev, vec![CtlEvent::NodeDown { node: "alpha".into(), since_ms: T0 + 100 }]);
    let ev = ctl.tick(T0 + 1_900).await.unwrap();
    assert!(ev.is_empty(), "failover_after is 2 s: nothing yet: {ev:?}");
    assert_eq!(ctl.placement().unwrap().0, pv);

    // > failover_after: fence v+1 onto beta (the next label:worker machine by name)
    let ev = ctl.tick(T0 + 2_200).await.unwrap();
    assert_eq!(ev, vec![CtlEvent::Fenced { app: "demo".into(), role: "server".into(), version: pv + 1, new_holder: "beta".into() }], "both hubs acked at once: no WaitingForHubs");
    let (v, p) = ctl.placement().unwrap();
    let rp = &p.apps["demo"].roles["server"];
    assert_eq!((v, rp.nodes.clone(), rp.epoch, rp.committed), (pv + 1, vec!["beta".to_owned()], 2, false));
    assert_eq!(ctl.fences()[0].hubs, vec!["hub1".to_owned(), "hub2".to_owned()]);
    for h in ["hub1", "hub2"] {
        assert!(wait_for(T, || f.hub_resolve(h) == (pv + 1, Err(reason::PLACEMENT_FROZEN))).await, "{h} does not freeze the role: {:?}", f.hub_resolve(h));
    }
    // fenced: the new holder does not start yet
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(f.server_state("beta"), None, "beta started a fenced role");

    // every hub acked v+1 → v+2 committed → beta runs it
    let ev = ctl.tick(T0 + 2_400).await.unwrap();
    assert_eq!(ev, vec![CtlEvent::Committed { app: "demo".into(), role: "server".into(), version: pv + 2, holder: "beta".into() }]);
    assert!(ctl.fences().is_empty());
    assert!(wait_for(T, || f.server_state("beta") == Some(InstanceState::Running)).await, "beta: {:?}", f.server_state("beta"));
    for h in ["hub1", "hub2"] {
        assert!(wait_for(T, || f.hub_resolve(h) == (pv + 2, Ok(vec!["beta".to_owned()]))).await, "{h}: {:?}", f.hub_resolve(h));
    }
    // the partitioned old holder still runs it until it hears v+2
    assert_eq!(f.server_state("alpha"), Some(InstanceState::Running));

    // the old holder comes back: it gets v+2 and stops its instance
    f.heal("alpha");
    let ev = ctl.tick(T0 + 3_000).await.unwrap();
    assert!(ev.contains(&CtlEvent::NodeUp { node: "alpha".into() }), "{ev:?}");
    assert!(has(&ev, |e| matches!(e, CtlEvent::Pushed { node, versions } if node == "alpha" && versions.get("placement") == Some(&(pv + 2)))), "{ev:?}");
    assert!(wait_for(T, || !matches!(f.server_state("alpha"), Some(InstanceState::Running | InstanceState::Starting))).await, "alpha keeps running: {:?}", f.server_state("alpha"));
    // and it stays stopped
    let ev = ctl.tick(T0 + 10_000).await.unwrap();
    assert!(ev.is_empty(), "{ev:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!matches!(f.server_state("alpha"), Some(InstanceState::Running | InstanceState::Starting)));
    assert_eq!(f.server_state("beta"), Some(InstanceState::Running));
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_hub_unreachable_never_commits_and_a_restart_finishes() {
    let (f, ctl, pv) = failover_fleet().await;
    f.cut("alpha");
    f.cut("hub2");
    ctl.tick(T0).await.unwrap();
    let ev = ctl.tick(T0 + 2_500).await.unwrap();
    assert_eq!(
        ev,
        vec![
            CtlEvent::Fenced { app: "demo".into(), role: "server".into(), version: pv + 1, new_holder: "beta".into() },
            CtlEvent::WaitingForHubs { app: "demo".into(), role: "server".into(), version: pv + 1, missing: vec!["hub2".into()] },
        ]
    );
    assert!(wait_for(T, || f.hub_resolve("hub1") == (pv + 1, Err(reason::PLACEMENT_FROZEN))).await, "hub1: {:?}", f.hub_resolve("hub1"));
    // the unreachable hub still routes to alpha: committing now could route there → wait
    assert_eq!(f.hub_resolve("hub2"), (pv, Ok(vec!["alpha".to_owned()])));
    for i in 0..5 {
        let ev = ctl.tick(T0 + 3_000 + i * 1_000).await.unwrap();
        assert_eq!(ev, vec![CtlEvent::WaitingForHubs { app: "demo".into(), role: "server".into(), version: pv + 1, missing: vec!["hub2".into()] }], "tick {i}");
    }
    assert_eq!(ctl.placement().unwrap().0, pv + 1, "never committed early");
    assert!(!ctl.placement().unwrap().1.apps["demo"].roles["server"].committed);
    assert_eq!(f.server_state("beta"), None, "beta started a fenced role");

    // the controller restarts mid-fence; hub2 comes back; the commit finishes
    drop(ctl);
    let ctl = f.controller(workers());
    assert_eq!(ctl.fences().len(), 1, "the fence survives a restart");
    f.heal("hub2");
    let ev = ctl.tick(T0 + 20_000).await.unwrap();
    assert!(has(&ev, |e| *e == CtlEvent::Committed { app: "demo".into(), role: "server".into(), version: pv + 2, holder: "beta".into() }), "{ev:?}");
    assert!(!has(&ev, |e| matches!(e, CtlEvent::Fenced { .. })), "no second fence: {ev:?}");
    assert!(wait_for(T, || f.server_state("beta") == Some(InstanceState::Running)).await, "beta: {:?}", f.server_state("beta"));
    for h in ["hub1", "hub2"] {
        assert!(wait_for(T, || f.hub_resolve(h) == (pv + 2, Ok(vec!["beta".to_owned()]))).await, "{h}: {:?}", f.hub_resolve(h));
    }
    f.shutdown().await;
}

// ------------------------------------------------------------------ links

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bus_link_reaches_a_node_through_the_relay_and_multi_link_prefers_direct() {
    let f = Fleet::start(&["ctl", "alpha"], &["ctl", "alpha"]).await;
    let mut cfg = CtlConfig { control: Some("ctl".into()), ..Default::default() };
    cfg.labels.insert("alpha".into(), BTreeSet::from(["worker".to_owned()]));
    let ctl = f.controller(cfg);
    ctl.enroll("ctl").await.unwrap();
    ctl.enroll("alpha").await.unwrap();
    assert!(ctl.roster().unwrap().1.machines["ctl"].control);
    // the Mac relay checks signatures and the built-in `control -> * topic:mmux.**` rule
    let docs = mmux_relay::accept::load_docs(&f.nodes["ctl"].conn).await.unwrap();
    f.relay.as_ref().unwrap().set_fleet(docs);

    let bus = Arc::new(BusLink::new(f.nodes["ctl"].sock.clone()));
    assert!(bus.reachable().is_empty());
    let v = bus.call("alpha", "fleet.docs", serde_json::json!({})).await.unwrap();
    let held: mmux_proto::fleet::FleetDocsResult = serde_json::from_value(v).unwrap();
    assert_eq!(held.docs.iter().find(|d| d.kind == "roster").map(|d| d.version), Some(2), "{held:?}");
    assert_eq!(bus.reachable(), BTreeSet::from(["alpha".to_owned()]));

    // alpha off the direct link: MultiLink goes through the bus; a push lands
    let direct = Arc::new(DirectLink::new());
    direct.add("ctl", f.nodes["ctl"].conn.clone());
    let multi = MultiLink { direct: direct.clone(), bus: bus.clone() };
    assert_eq!(multi.reachable(), BTreeSet::from(["alpha".to_owned(), "ctl".to_owned()]));
    let ctl2 = f.controller_with(Arc::new(multi), CtlConfig { control: Some("ctl".into()), ..Default::default() });
    ctl2.set_labels("alpha", BTreeSet::from(["big".to_owned()])).await.unwrap();
    assert_eq!(ctl2.roster().unwrap().0, 3);
    assert!(wait_for(T, || f.held("alpha").get("roster") == Some(&3)).await, "alpha via the bus: {:?}", f.held("alpha"));
    assert_eq!(f.held("ctl").get("roster"), Some(&3), "the controller's own node via DirectLink (f18: no bus requests to itself)");

    // DirectLink errors: unknown node → unreachable; a daemon error keeps its RpcError
    let e = direct.call("nobody", "fleet.docs", serde_json::json!({})).await.unwrap_err();
    assert!(matches!(e, CtlError::Unreachable(ref n) if n == "nobody"), "{e:?}");
    let e = direct.call("ctl", "fleet.get", serde_json::json!({ "kind": 7 })).await.unwrap_err();
    assert!(matches!(e, CtlError::Rpc { ref node, .. } if node == "ctl"), "{e:?}");
    f.shutdown().await;
}

#[test]
fn file_key_provider_creates_0600_and_refuses_a_readable_key() {
    let d = tmpdir();
    let kp = FileKeyProvider::new(d.path().join("k"));
    use mmux_fleetctl::KeyProvider;
    let a = kp.fleet_key().unwrap();
    let b = kp.fleet_key().unwrap();
    assert_eq!(a.public(), b.public(), "created once, then loaded");
    let path = d.path().join("k/fleet.key");
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&d.path().join("k")), 0o700);
    assert!(!format!("{a:?}").contains(&format!("{:?}", a.pkcs8())), "Debug never prints the key");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = match kp.fleet_key() {
        Ok(_) => panic!("a group/world-readable key was used"),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("0644"), "{e}");
    let pk = std::fs::read(&path).unwrap();
    assert!(!e.contains(&String::from_utf8_lossy(&pk).to_string()), "the error never carries key bytes");
}
