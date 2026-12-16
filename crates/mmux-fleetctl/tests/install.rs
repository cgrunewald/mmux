//! f28 ctl install (harness/apps/CONTRACTS.md §0.8, §9.4, §9.5, §9.7, §9.9):
//! stage (dir / sha-pinned git), plan (placement + consent), apply (bundles →
//! docs → activate → running), rollback, rollout, rm, on in-process daemons
//! reached through a counting `DirectLink`.
//!
//! ```text
//!  Controller ── Counting(DirectLink) ──► alpha beta gamma   (label worker, apps on)
//!                                     └─► old                 ([apps] enabled = false: an old daemon)
//!  Mac relay (StaticNodes: alpha beta gamma) names the daemons (reconcile needs the bus node)
//!  fixtures/demo-v1 (+ a generated 3 MiB asset) ─► server ×1, worker on every worker
//!  fixtures/demo-v2 = v1 + pane.read + a talk line ─► needs the consent prompt
//!  fixtures/plugin-only (plugin.toml) ─► one role `main` on every machine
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
use mmux_fleet::{
    seal::{self, EphemeralOpenKey, SecretGetReply},
    Grant, Runtime,
};
use mmux_fleetctl::{
    docs::CtlConfig,
    install::warn,
    Approval, Controller, CtlError, DirectLink, FileKeyProvider, FileSecrets, FleetLink, InstallReport, Staged,
};
use mmux_proto::fleet::{exit, InstanceState, InstanceStatus, CHUNK};
use mmux_relay::{Nodes, Relay, StaticNodes};
use mmuxd::{server, Config, Daemon};

/// Cap on condition waits: only a broken fleet reaches it (a loaded machine starts services slowly).
const T: Duration = mmux_testkit::CAP;
const BLOB: usize = 3 * 1024 * 1024;

fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mfi").tempdir_in("/tmp").unwrap() }

/// `HOME` and friends → one temp dir per test process (before any daemon or git).
fn isolate_home() {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let d = tmpdir();
        for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
            let p = d.path().join(sub);
            std::fs::create_dir_all(&p).unwrap();
            std::env::set_var(k, p);
        }
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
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

// ------------------------------------------------------------------ counting link

/// `DirectLink` + counters per (node, method) and a "cut this node after n
/// successful puts" switch (the link to it drops mid-push).
struct Counting {
    inner: Arc<DirectLink>,
    calls: Mutex<BTreeMap<(String, String), u64>>,
    cut_after: Mutex<Option<(String, u64)>>,
    /// GH #1: `(node, tree8)`: that node's `app.status` reports role `worker` `starting` at `tree8` with no
    /// pid, whatever it really is: the state of a spawn whose first exec the OS holds (seen on loaded CI).
    hold_starting: Mutex<Option<(String, String)>>,
}

impl Counting {
    fn count(&self, node: &str, method: &str) -> u64 { self.calls.lock().unwrap().get(&(node.to_owned(), method.to_owned())).copied().unwrap_or(0) }

    fn puts(&self) -> u64 { self.calls.lock().unwrap().iter().filter(|((_, m), _)| m == "bundle.put").map(|(_, n)| n).sum() }

    fn reset(&self) { self.calls.lock().unwrap().clear(); }
}

#[async_trait]
impl FleetLink for Counting {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        let mut r = self.inner.call(node, method, params).await;
        if let (Ok(v), Some((_, tree8))) = (&mut r, self.hold_starting.lock().unwrap().as_ref().filter(|(n, _)| method == "app.status" && n == node)) {
            for i in v["instances"].as_array_mut().into_iter().flatten().filter(|i| i["role"] == "worker") {
                i["state"] = "starting".into();
                i["version"] = tree8.as_str().into();
                i["pid"] = serde_json::Value::Null;
            }
        }
        if r.is_ok() {
            *self.calls.lock().unwrap().entry((node.to_owned(), method.to_owned())).or_default() += 1;
            if method == "bundle.put" {
                let mut cut = self.cut_after.lock().unwrap();
                if cut.as_ref().is_some_and(|(n, k)| n == node && self.count(node, method) >= *k) {
                    *cut = None;
                    self.inner.remove(node);
                }
            }
        }
        r
    }

    fn reachable(&self) -> BTreeSet<String> { self.inner.reachable() }
}

// ------------------------------------------------------------------ fleet

struct Node {
    _dir: tempfile::TempDir,
    daemon: Arc<Daemon>,
    conn: Arc<HostConn>,
}

async fn start_node(name: &str, apps: bool) -> Node {
    let dir = tmpdir();
    let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("data/plugins"));
    cfg.daemon.apps.enabled = apps;
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("fleetctl-install-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { _dir: dir, daemon, conn: Arc::new(conn) }
}

const WORKERS: [&str; 3] = ["alpha", "beta", "gamma"];

struct Fleet {
    nodes: BTreeMap<String, Node>,
    direct: Arc<DirectLink>,
    link: Arc<Counting>,
    ctl: Controller,
    relay: Relay,
    _state: tempfile::TempDir,
}

impl Fleet {
    /// alpha, beta, gamma (label worker, enrolled) + `old` (apps disabled, not enrollable).
    async fn start() -> Fleet {
        isolate_home();
        let direct = Arc::new(DirectLink::new());
        let set = StaticNodes::new();
        let mut nodes = BTreeMap::new();
        for n in WORKERS {
            let node = start_node(n, true).await;
            direct.add(n, node.conn.clone());
            set.insert(n, (*node.conn).clone());
            nodes.insert(n.to_owned(), node);
        }
        let old = start_node("old", false).await;
        direct.add("old", old.conn.clone());
        nodes.insert("old".into(), old);
        let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, Default::default(), "mac");
        for n in WORKERS {
            let d = &nodes[n].daemon;
            assert!(wait_for(T, || d.bus.node() == n).await, "{n} never attached to the Mac relay");
        }
        let link = Arc::new(Counting { inner: direct.clone(), calls: Mutex::default(), cut_after: Mutex::default(), hold_starting: Mutex::default() });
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
        assert!(ctl.enroll("old").await.is_err(), "an old daemon cannot enroll");
        ctl.set_wait_running(mmux_fleetctl::install::WAIT_RUNNING); // the shipped cap: a loaded machine needs it
        Fleet { nodes, direct, link, ctl, relay, _state: state }
    }

    fn daemon(&self, n: &str) -> &Arc<Daemon> { &self.nodes[n].daemon }

    fn cut_after(&self, n: &str, puts: u64) { *self.link.cut_after.lock().unwrap() = Some((n.to_owned(), puts)); }

    fn heal(&self, n: &str) { self.direct.add(n, self.nodes[n].conn.clone()); }

    fn active(&self, n: &str, app: &str) -> Option<String> { self.daemon(n).apps.bundles.active(app) }

    fn instance(&self, n: &str, app: &str, role: &str) -> Option<InstanceStatus> { self.daemon(n).apps.supervisor.status().into_iter().find(|s| s.app == app && s.role == role) }

    fn runs(&self, n: &str, app: &str, role: &str, tree: &str) -> bool { self.instance(n, app, role).is_some_and(|s| s.state == InstanceState::Running && s.version == tree[..8]) }

    fn log_text(&self, n: &str, app: &str, role: &str) -> String {
        self.daemon(n).apps.supervisor.logs(app, role, 0, 0).map(|l| l.lines.into_iter().map(|x| x.text).collect::<Vec<_>>().join("\n")).unwrap_or_default()
    }

    fn placement_version(&self) -> u64 { self.ctl.placement().map_or(0, |p| p.0) }

    async fn shutdown(&self) {
        for n in self.nodes.values() {
            n.daemon.apps.supervisor.shutdown_all().await;
        }
        self.relay.stop().await;
    }
}

// ------------------------------------------------------------------ sources

fn fixture(name: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name) }

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

/// Deterministic pseudo-random bytes (xorshift), so every chunk differs.
fn blob(seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..BLOB)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// A copy of fixture `name` + the 3 MiB asset (`seed`) + files that must never ship.
fn source(name: &str, seed: u64) -> (tempfile::TempDir, PathBuf) {
    let t = tmpdir();
    let dir = t.path().join(name);
    copy_dir(&fixture(name), &dir);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("assets/blob.bin"), blob(seed)).unwrap();
    for junk in ["debug.log", "scratch/notes.txt", "node_modules/.cache/x", ".git/HEAD", "web/node_modules/.cache/y"] {
        let p = dir.join(junk);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"junk").unwrap();
    }
    (t, dir)
}

fn chunk_set(s: &Staged) -> BTreeSet<String> { s.files.iter().flat_map(|f| f.chunks.iter().cloned()).collect() }

fn yes() -> Approval { Approval { approved: true, deselected: Vec::new() } }

fn all_ok(r: &InstallReport) -> bool { !r.nodes.is_empty() && r.nodes.values().all(|o| o.ok) }

async fn install(f: &Fleet, dir: &Path) -> (Staged, InstallReport) {
    let staged = f.ctl.stage(dir.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&staged).await.unwrap();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    (staged, r)
}

fn server_node(f: &Fleet) -> String { f.ctl.placement().unwrap().1.apps["demo"].roles["server"].nodes[0].clone() }

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_reinstall_upgrade_with_consent_rollback_and_rm() {
    let f = Fleet::start().await;
    let (_t1, v1) = source("demo-v1", 1);

    // stage: copied into the cache, junk skipped, tree = the daemon's tree sha
    let s1 = f.ctl.stage(v1.to_str().unwrap()).await.unwrap();
    let paths: Vec<&str> = s1.files.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec![".mmuxignore", "VERSION", "app.toml", "assets/blob.bin", "serve.sh"], "ignored: *.log, scratch/, .git, node_modules/.cache");
    assert!(s1.dir.starts_with(f.ctl.state_dir()), "staged into the controller cache: {}", s1.dir.display());
    assert_eq!(s1.tree, mmuxd::apps::bundles::tree_sha(&s1.files), "tree sha computed like the daemon (§9.7.2)");
    assert_eq!(s1.files.iter().find(|e| e.path == "assets/blob.bin").unwrap().chunks.len(), BLOB.div_ceil(CHUNK));
    let nchunks = chunk_set(&s1).len() as u64;

    // plan: placement, consent (first install prompts), warnings; mutates nothing
    let versions = f.ctl.doc_versions();
    let plan = f.ctl.plan(&s1).await.unwrap();
    assert_eq!(f.ctl.doc_versions(), versions, "plan signs nothing");
    assert_eq!(plan.nodes, WORKERS.map(String::from).to_vec());
    let ap = &plan.placement.apps["demo"];
    assert_eq!(ap.roles["worker"].nodes, WORKERS.map(String::from).to_vec());
    assert_eq!(ap.roles["server"].nodes.len(), 1);
    assert_eq!(ap.bundle, s1.tree);
    assert!(plan.consent.needs_prompt, "first install prompts");
    let old = plan.warnings.iter().find(|w| w.node.as_deref() == Some("old")).expect("old daemon warning");
    assert_eq!(old.reason, warn::OLD_DAEMON);
    assert!(old.text.contains("refused"), "{}", old.text);
    assert!(plan.warnings.iter().any(|w| w.reason == warn::SECRET_MISSING), "{:?}", plan.warnings);
    assert_eq!(plan.consent.warnings, plan.warnings, "the sheet shows the same warnings");

    // declined: nothing pushed, nothing signed
    let e = f.ctl.apply(&plan, Approval::default()).await.unwrap_err();
    assert!(matches!(e, CtlError::ConsentRequired), "{e}");
    assert_eq!((e.exit_code(), e.reason().as_deref()), (exit::CONSENT_DECLINED, Some("consent_required")));
    assert_eq!(f.link.puts(), 0);
    assert_eq!(f.ctl.doc_versions(), versions);

    // install: every chunk once per node, instances running on the planned nodes
    f.ctl.secrets().set("demo", "TOKEN", "tok-s3cret").unwrap();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert_eq!(r.chunks_sent, 3 * nchunks);
    assert_eq!(f.link.puts(), 3 * nchunks);
    assert_eq!(f.link.count("old", "bundle.have") + f.link.count("old", "bundle.put"), 0, "nothing goes to the old daemon");
    let srv = server_node(&f);
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s1.tree), "{n}: {:?}", f.instance(n, "demo", "worker"));
        assert_eq!(f.instance(n, "demo", "server").is_some(), n == srv, "{n}: server only on {srv}");
        let dir = f.daemon(n).apps.bundles.bundle_dir("demo", &s1.tree);
        assert!(std::fs::read(dir.join("assets/blob.bin")).unwrap() == blob(1), "{n}: 3 MiB asset byte for byte");
        assert!(!dir.join("debug.log").exists());
    }
    assert!(r.instances.iter().any(|i| i.node == srv && i.role == "server" && i.state == InstanceState::Running), "{:?}", r.instances);
    assert!(f.ctl.policy().unwrap().1.rules.iter().any(|r| r.app.as_deref() == Some("demo")), "talk rules signed");

    // the controller seals TOKEN for the server's node (f26 handler)
    let (key, epk) = EphemeralOpenKey::new().unwrap();
    let reply = f.ctl.serve_secret_get(&srv, &serde_json::json!({"app": "demo", "role": "server", "name": "TOKEN", "epk": epk})).unwrap();
    let reply: SecretGetReply = serde_json::from_value(reply).unwrap();
    assert_eq!(seal::open(key, &reply.sealed, seal::aad("demo", &srv, "TOKEN").as_bytes()).unwrap(), b"tok-s3cret");
    let other = WORKERS.into_iter().find(|n| *n != srv).unwrap();
    let (_, epk) = EphemeralOpenKey::new().unwrap();
    assert!(f.ctl.serve_secret_get(other, &serde_json::json!({"app": "demo", "role": "server", "name": "TOKEN", "epk": epk})).is_err(), "not the server's node");

    // reinstall of the same tree: no prompt, no chunk sent, nothing restarted
    let pid = f.instance("alpha", "demo", "worker").unwrap().pid;
    let s1b = f.ctl.stage(v1.to_str().unwrap()).await.unwrap();
    assert_eq!(s1b.tree, s1.tree);
    let plan = f.ctl.plan(&s1b).await.unwrap();
    assert!(!plan.consent.needs_prompt, "{:?}", plan.consent.added);
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert_eq!((r.chunks_sent, f.link.puts()), (0, 3 * nchunks), "same tree: no chunks");
    assert_eq!(f.instance("alpha", "demo", "worker").unwrap().pid, pid);

    // v2 adds a grant and a talk line: prompt; declined → old version untouched
    let (_t2, v2) = source("demo-v2", 2);
    let s2 = f.ctl.stage(v2.to_str().unwrap()).await.unwrap();
    let plan2 = f.ctl.plan(&s2).await.unwrap();
    assert!(plan2.consent.needs_prompt);
    for n in WORKERS {
        assert!(plan2.consent.added.contains(&format!("{n}: pane.read")), "{:?}", plan2.consent.added);
    }
    assert!(plan2.consent.added.contains(&"talk server -> worker topic:demo.ping".to_owned()), "{:?}", plan2.consent.added);
    let pv = f.placement_version();
    let e = f.ctl.apply(&plan2, Approval { approved: false, deselected: Vec::new() }).await.unwrap_err();
    assert!(matches!(e, CtlError::ConsentRequired));
    assert_eq!(f.placement_version(), pv);
    assert_eq!(f.link.puts(), 3 * nchunks, "declined: nothing pushed");
    for n in WORKERS {
        assert_eq!(f.active(n, "demo").as_deref(), Some(s1.tree.as_str()));
        assert!(f.runs(n, "demo", "worker", &s1.tree), "{n}: v1 keeps running");
        assert!(!f.daemon(n).apps.bundles.bundle_dir("demo", &s2.tree).exists());
    }

    // approved, with pane.read unticked on gamma
    let r = f.ctl.apply(&plan2, Approval { approved: true, deselected: vec![("gamma".into(), Grant::PaneRead)] }).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    let changed = chunk_set(&s2).difference(&chunk_set(&s1)).count() as u64;
    assert_eq!(changed, BLOB.div_ceil(CHUNK) as u64 + 2, "app.toml, VERSION and the asset changed");
    assert_eq!(r.chunks_sent, 3 * changed, "only the new chunks travel");
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s2.tree), "{n}: {:?}", f.instance(n, "demo", "worker"));
    }
    let consent = f.ctl.policy().unwrap().1.consent["demo"].clone();
    assert_eq!(consent.version, "2.0.0");
    assert!(consent.grants["alpha"].contains(&Grant::PaneRead) && !consent.grants["gamma"].contains(&Grant::PaneRead));

    // rollback to v1 by its tree8: files and processes are v1 again
    let r = f.ctl.rollback("demo", &s1.tree[..8]).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert_eq!(r.tree, s1.tree);
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s1.tree), "{n}: {:?}", f.instance(n, "demo", "worker"));
        let dir = f.daemon(n).apps.bundles.active_dir("demo").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("VERSION")).unwrap(), "v1\n");
        assert!(std::fs::read(dir.join("assets/blob.bin")).unwrap() == blob(1));
        assert!(wait_for(T, || f.log_text(n, "demo", "worker").contains(&format!("demo v1 worker {}", &s1.tree[..8]))).await, "{n}: {}", f.log_text(n, "demo", "worker"));
    }
    assert_eq!(f.ctl.placement().unwrap().1.apps["demo"].bundle, s1.tree);
    assert!(f.ctl.rollback("demo", "0123456789abcdef").await.is_err(), "not one of the last 3");

    // rm: instances stop, bundles go, rules and consent dropped
    f.ctl.remove("demo").await.unwrap();
    for n in WORKERS {
        assert!(f.instance(n, "demo", "worker").is_none_or(|s| s.state == InstanceState::Stopped), "{n}: {:?}", f.instance(n, "demo", "worker"));
        assert!(f.instance(n, "demo", "server").is_none_or(|s| s.state == InstanceState::Stopped));
        assert_eq!(f.active(n, "demo"), None);
        assert!(!f.daemon(n).apps.bundles.bundle_dir("demo", &s1.tree).exists(), "{n}: bundles removed");
    }
    let (_, policy) = f.ctl.policy().unwrap();
    assert!(!policy.consent.contains_key("demo") && policy.rules.iter().all(|r| r.app.as_deref() != Some("demo")));
    assert!(!f.ctl.placement().unwrap().1.apps.contains_key("demo"));
    assert!(f.ctl.remove("demo").await.is_err(), "already gone");
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_cut_mid_push_activates_nothing_and_the_retry_resumes() {
    let f = Fleet::start().await;
    let (_t1, v1) = source("demo-v1", 1);
    let (s1, _) = install(&f, &v1).await;
    // same manifest, another asset: a new tree with 16 new chunks, no prompt
    let (_t3, v3) = source("demo-v1", 3);
    let s3 = f.ctl.stage(v3.to_str().unwrap()).await.unwrap();
    let new: BTreeSet<String> = chunk_set(&s3).difference(&chunk_set(&s1)).cloned().collect();
    assert_eq!(new.len(), BLOB.div_ceil(CHUNK));
    let plan = f.ctl.plan(&s3).await.unwrap();
    assert!(!plan.consent.needs_prompt);
    let pv = f.placement_version();
    let pids: Vec<_> = WORKERS.iter().map(|n| f.instance(n, "demo", "worker").unwrap().pid).collect();

    // beta's link drops after 5 chunks
    f.link.reset();
    f.cut_after("beta", 5);
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(r.nodes.values().all(|o| !o.ok), "{r:#?}");
    assert!(r.nodes["beta"].error.as_deref().unwrap().contains("unreachable"), "{r:#?}");
    assert!(r.nodes["alpha"].error.as_deref().unwrap().contains("not activated"), "{r:#?}");
    let beta_sent = f.link.count("beta", "bundle.put");
    assert!((5..new.len() as u64).contains(&beta_sent), "{beta_sent}");
    // nothing activated anywhere, no doc signed, v1 keeps running
    assert_eq!(f.placement_version(), pv);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (n, pid) in WORKERS.iter().zip(&pids) {
        assert_eq!(f.active(n, "demo").as_deref(), Some(s1.tree.as_str()), "{n} activated before every node committed");
        assert!(f.runs(n, "demo", "worker", &s1.tree) && f.instance(n, "demo", "worker").unwrap().pid == *pid, "{n}: {:?}", f.instance(n, "demo", "worker"));
    }

    // heal + retry the same plan: only beta's missing chunks travel
    f.heal("beta");
    f.link.reset();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}\n{}\n--- children of the test process:\n{}", WORKERS.iter().map(|n| format!("--- {n} worker log:\n{}", f.log_text(n, "demo", "worker"))).collect::<Vec<_>>().join("\n"), children());
    assert_eq!(f.link.count("beta", "bundle.put"), new.len() as u64 - beta_sent);
    assert_eq!(f.link.count("alpha", "bundle.put") + f.link.count("gamma", "bundle.put"), 0, "alpha and gamma had committed");
    assert_eq!(r.chunks_sent, new.len() as u64 - beta_sent);
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s3.tree), "{n}: {:?}", f.instance(n, "demo", "worker"));
    }
    f.shutdown().await;
}

/// GH #1: an instance still `starting` when the running wait ends (macOS held the first exec of the binary the
/// node just received, on a loaded CI runner) is a slow start, not a failed install: `apply` keeps waiting while
/// every unmet instance is `starting`, and reports one that never leaves `starting` after
/// [`STARTING_WAITS`](mmux_fleetctl::install::STARTING_WAITS) running waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_still_starting_after_the_running_wait_is_waited_for() {
    use mmux_fleetctl::install::STARTING_WAITS;
    let f = Arc::new(Fleet::start().await);
    let (_t1, v1) = source("demo-v1", 1);
    install(&f, &v1).await;

    // beta's worker stays `starting` past the running wait (until it really runs the new tree and 1.5 waits
    // have passed); the extended wait is STARTING_WAITS × the running wait = T, the shipped 5 min / 60 s ratio
    let wait = T / STARTING_WAITS;
    f.ctl.set_wait_running(wait);
    let (_t3, v3) = source("demo-v1", 3);
    let s3 = f.ctl.stage(v3.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&s3).await.unwrap();
    *f.link.hold_starting.lock().unwrap() = Some(("beta".into(), s3.tree[..8].to_owned()));
    let t0 = tokio::time::Instant::now();
    let release = {
        let (f, tree) = (f.clone(), s3.tree.clone());
        tokio::spawn(async move {
            assert!(wait_for(T, || f.runs("beta", "demo", "worker", &tree)).await, "beta never ran the new tree");
            tokio::time::sleep_until(t0 + wait * 3 / 2).await;
            *f.link.hold_starting.lock().unwrap() = None;
        })
    };
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    let took = t0.elapsed();
    release.await.unwrap();
    assert!(all_ok(&r), "a start slower than the running wait is not a failure: {r:#?}");
    assert!(took >= wait * 3 / 2, "apply returned before beta left `starting` ({took:?})");
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s3.tree), "{n}: {:?}", f.instance(n, "demo", "worker"));
    }

    // a start that never ends is reported once the extended wait runs out, as `starting at <tree8>`
    let wait = Duration::from_millis(400);
    f.ctl.set_wait_running(wait);
    let (_t4, v4) = source("demo-v1", 4);
    let s4 = f.ctl.stage(v4.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&s4).await.unwrap();
    *f.link.hold_starting.lock().unwrap() = Some(("beta".into(), s4.tree[..8].to_owned()));
    let t0 = tokio::time::Instant::now();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    let took = t0.elapsed();
    *f.link.hold_starting.lock().unwrap() = None;
    let err = r.nodes["beta"].error.as_deref().unwrap_or_else(|| panic!("beta never left `starting`: {r:#?}"));
    assert!(err.contains(&format!("worker: starting at {}", &s4.tree[..8])), "{err}");
    assert!(took >= wait * STARTING_WAITS, "reported after {took:?}, before the extended wait ran out");
    f.ctl.set_wait_running(mmux_fleetctl::install::WAIT_RUNNING);
    f.shutdown().await;
}

/// `ps` lines of this process's children (a failure report: a spawn that never reached exec shows here).
fn children() -> String {
    let o = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid=,stat=,etime=,command="]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let me = std::process::id().to_string();
    o.lines().filter(|l| l.split_whitespace().nth(1) == Some(me.as_str())).collect::<Vec<_>>().join("\n")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"]).args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_sources_pin_a_sha_and_a_plugin_toml_app_installs() {
    let f = Fleet::start().await;
    let (_t, repo) = source("demo-v1", 5);
    std::fs::remove_dir_all(repo.join(".git")).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "v1"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let url = format!("git+file://{}", repo.display());

    // a branch, a short sha, a missing commit → refused before anything is staged
    for bad in [format!("{url}#main"), format!("{url}#{}", &sha[..12]), url.clone()] {
        let e = f.ctl.stage(&bad).await.unwrap_err();
        assert!(e.to_string().contains("pin a full commit sha"), "{bad}: {e}");
    }
    assert!(f.ctl.stage(&format!("{url}#{}", "f".repeat(40))).await.is_err(), "unknown commit");

    // pinned: the checkout at that sha, same tree as the dir itself (.git skipped)
    let from_git = f.ctl.stage(&format!("{url}#{sha}")).await.unwrap();
    let from_dir = f.ctl.stage(repo.to_str().unwrap()).await.unwrap();
    assert_eq!(from_git.tree, from_dir.tree);
    assert!(from_git.files.iter().all(|e| !e.path.starts_with(".git/")), "{:?}", from_git.files);
    assert_eq!(from_git.source, format!("{url}#{sha}"));
    let plan = f.ctl.plan(&from_git).await.unwrap();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &from_git.tree));
    }

    // symlinks are refused
    let (_t2, linked) = source("demo-v1", 6);
    std::os::unix::fs::symlink("/etc/hosts", linked.join("hosts")).unwrap();
    let e = f.ctl.stage(linked.to_str().unwrap()).await.unwrap_err();
    assert!(e.to_string().contains("symlinks are refused"), "{e}");

    // plugin.toml only: one role `main` on every apps machine; the old daemon is warned
    let s = f.ctl.stage(fixture("plugin-only").to_str().unwrap()).await.unwrap();
    assert_eq!(s.manifest.name, "plug");
    assert_eq!(s.manifest.roles.keys().collect::<Vec<_>>(), vec!["main"]);
    assert_eq!(s.manifest.roles["main"].service.runtime, Runtime::Plugin);
    let plan = f.ctl.plan(&s).await.unwrap();
    assert_eq!(plan.nodes, WORKERS.map(String::from).to_vec());
    assert!(plan.warnings.iter().any(|w| w.node.as_deref() == Some("old") && w.reason == warn::OLD_DAEMON && w.text.contains("plugin-only")), "{:?}", plan.warnings);
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    for n in WORKERS {
        assert_eq!(f.active(n, "plug").as_deref(), Some(s.tree.as_str()));
    }
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rollout_puts_the_staged_tree_on_the_canary_only() {
    let f = Fleet::start().await;
    let (_t1, v1) = source("demo-v1", 1);
    let (s1, _) = install(&f, &v1).await;
    let (_t4, v4) = source("demo-v1", 4);
    let s4 = f.ctl.stage(v4.to_str().unwrap()).await.unwrap();

    assert!(f.ctl.rollout("demo", &["old".into()]).await.is_err(), "old runs no role of demo");
    let r = f.ctl.rollout("demo", &["beta".into()]).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert_eq!(r.chunks_sent, BLOB.div_ceil(CHUNK) as u64, "only beta got the new asset");
    assert!(f.runs("beta", "demo", "worker", &s4.tree));
    for n in ["alpha", "gamma"] {
        assert!(f.runs(n, "demo", "worker", &s1.tree), "{n} keeps its tree");
        assert_eq!(f.active(n, "demo").as_deref(), Some(s1.tree.as_str()));
    }
    let ap = f.ctl.placement().unwrap().1.apps["demo"].clone();
    assert_eq!((ap.bundle.as_str(), ap.bundle_by_node.clone()), (s1.tree.as_str(), BTreeMap::from([("beta".to_owned(), s4.tree.clone())])));

    // a canary with new grants needs the answer to the sheet
    let (_t2, v2) = source("demo-v2", 2);
    let s2 = f.ctl.stage(v2.to_str().unwrap()).await.unwrap();
    assert!(matches!(f.ctl.rollout("demo", &["gamma".into()]).await.unwrap_err(), CtlError::ConsentRequired));
    assert!(f.runs("gamma", "demo", "worker", &s1.tree));
    let r = f.ctl.rollout_with("demo", &["gamma".into()], yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert!(f.runs("gamma", "demo", "worker", &s2.tree) && f.runs("beta", "demo", "worker", &s4.tree) && f.runs("alpha", "demo", "worker", &s1.tree));
    let consent = f.ctl.policy().unwrap().1.consent["demo"].clone();
    assert!(consent.grants["gamma"].contains(&Grant::PaneRead) && !consent.grants["alpha"].contains(&Grant::PaneRead), "{consent:?}");

    // the full install of v2 replaces every override
    let plan = f.ctl.plan(&s2).await.unwrap();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert!(f.ctl.placement().unwrap().1.apps["demo"].bundle_by_node.is_empty());
    for n in WORKERS {
        assert!(f.runs(n, "demo", "worker", &s2.tree), "{n}");
    }
    f.shutdown().await;
}

/// GH #12: an `every` role on a label nobody has is an empty pool, not an
/// install failure. The app's other role installs and runs, the plan warns
/// (`empty_role`), apply does not wait for the missing role, and status shows
/// `factory/worker  none  -  0 machines match label:factory-worker`. An app of
/// only such a role installs on no machine at all and is not waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_every_role_nobody_matches_installs_with_no_instances_and_status_says_so() {
    let f = Fleet::start().await;
    let (_t, dir) = source("demo-v1", 12);
    let toml = std::fs::read_to_string(dir.join("app.toml")).unwrap();
    let toml = toml.replace("name = \"demo\"", "name = \"factory\"").replace("place = { every = true, where = [\"label:worker\"] }", "place = { every = true, where = [\"label:factory-worker\"] }");
    assert!(toml.contains("label:factory-worker"), "{toml}");
    std::fs::write(dir.join("app.toml"), toml).unwrap();
    f.ctl.secrets().set("factory", "TOKEN", "tok").unwrap();

    let staged = f.ctl.stage(dir.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&staged).await.expect("an empty every role is no plan error");
    let ap = &plan.placement.apps["factory"];
    assert!(ap.roles["worker"].nodes.is_empty(), "{ap:?}");
    assert_eq!(ap.roles["server"].nodes.len(), 1);
    assert_eq!(plan.nodes, ap.roles["server"].nodes, "only the server's machine gets the bundle");
    let w = plan.warnings.iter().find(|w| w.reason == warn::EMPTY_ROLE).unwrap_or_else(|| panic!("{:?}", plan.warnings));
    assert!(w.text.contains("role worker: 0 machines match label:factory-worker"), "{}", w.text);

    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(all_ok(&r), "{r:#?}");
    assert_eq!(r.nodes.keys().cloned().collect::<Vec<_>>(), ap.roles["server"].nodes);
    let srv = f.ctl.placement().unwrap().1.apps["factory"].roles["server"].nodes[0].clone();
    assert!(f.runs(&srv, "factory", "server", &staged.tree), "the other role runs");
    for n in WORKERS {
        assert!(f.instance(n, "factory", "worker").is_none(), "no worker on {n}");
    }
    assert!(f.ctl.placement().unwrap().1.apps["factory"].roles["worker"].nodes.is_empty(), "the empty role is in the signed placement");

    let s = f.ctl.status().await.unwrap();
    let a = s.apps.iter().find(|a| a.name == "factory").unwrap_or_else(|| panic!("{s:#?}"));
    assert_eq!(a.empty_roles, vec![("worker".to_owned(), "0 machines match label:factory-worker".to_owned())], "{a:#?}");
    assert!(a.placed_but_missing.is_empty(), "{a:#?}");
    assert_eq!(a.health, mmux_fleetctl::AppHealth::Running, "{a:#?}");
    let text = mmux_fleetctl::status::format_status_at(&s, 0);
    assert!(text.lines().any(|l| l.starts_with("factory/worker ") && l.contains(" none ") && l.ends_with("0 machines match label:factory-worker")), "{text}");
    assert!(text.lines().any(|l| l.starts_with(&format!("factory/server@{srv} ")) && l.contains("running")), "{text}");

    // an app whose only role is an empty every role: installed on no machine, nothing waited for
    let t2 = tmpdir();
    let only = t2.path().join("pool");
    std::fs::create_dir_all(&only).unwrap();
    std::fs::write(only.join("app.toml"), "name = \"pool\"\nversion = \"0.1.0\"\n\n[roles.worker]\nplace = { every = true, where = [\"label:factory-worker\"] }\nservice = { exec = [\"/bin/sh\", \"-c\", \"sleep 600\"] }\n").unwrap();
    let staged = f.ctl.stage(only.to_str().unwrap()).await.unwrap();
    let plan = f.ctl.plan(&staged).await.unwrap();
    assert!(plan.nodes.is_empty(), "{:?}", plan.nodes);
    let t0 = std::time::Instant::now();
    let r = f.ctl.apply(&plan, yes()).await.unwrap();
    assert!(r.nodes.values().all(|o| o.ok) && r.instances.is_empty(), "{r:#?}");
    assert!(t0.elapsed() < mmux_fleetctl::install::WAIT_RUNNING, "apply never waited out the running wait for a role on no machine");
    let s = f.ctl.status().await.unwrap();
    let a = s.apps.iter().find(|a| a.name == "pool").unwrap_or_else(|| panic!("{s:#?}"));
    assert_eq!((a.empty_roles.clone(), a.health), (vec![("worker".to_owned(), "0 machines match label:factory-worker".to_owned())], mmux_fleetctl::AppHealth::Running));
    f.shutdown().await;
}
