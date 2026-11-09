//! f19 app state glue (harness/apps/CONTRACTS.md §8.1, §8.2, §9.3.3.2, §7.2
//! `kv.*` / `queue.*`): KV and queue live on the hosting role's machine and
//! are reached over that role's app socket and, from other roles of the same
//! app, over `mmux.kv.<op>` / `mmux.queue.<q>.<op>` requests.
//!
//! ```text
//!  atlas: beads/server (queue = "work", kv = true)      forge: beads/worker, other/client
//!     server socket ── queue.put × 10, kv.watch, kv.put{scope: fleet}
//!     worker socket ── bus.request role:beads/server mmux.queue.work.claim ──► Mac relay ──► atlas StateSink
//!     client socket ── the same claim, app "other" ──► relay.toml lets it through ──► atlas: app_scope
//!  set.remove("forge") = the relay detaches forge: no heartbeats ─► 2 s lease expires on atlas
//!  restart: a real mmuxd process, killed and started again on the same state dir
//! ```
//!
//! Services are the Rust SDK client on the instance sockets that reconcile
//! binds (the supervised process itself is a placeholder `sleep`).

mod common;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{config, tmpdir, Home, T};
use mmux_app_sdk::{client::Client, AppError, ErrorCode as SdkCode};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, talk, AppManifest, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Machine, Placement, RolePlacement, Roster};
use mmux_proto::{
    fleet::{m as fm, AppStatusParams, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundlePutParams, FleetEnrollParams, FleetPushParams},
    methods::m,
    relay::RelayAttachParams,
};
use mmux_relay::{FleetDocs, Nodes, Relay, StaticNodes};
use mmuxd::{
    apps::bundles::{sha256_hex, tree_sha},
    server,
    testclient::TestClient,
    Daemon,
};
use serde_json::{json, Value as Json};

// ------------------------------------------------------------------ apps

const BEADS: &str = r#"
name = "beads"
version = "0.1.0"

[roles.server]
place = { count = 1, where = ["node:atlas"] }
service = { exec = ["/bin/sleep", "120"] }
queue = "work"
kv = true

[roles.worker]
place = { every = true, where = ["node:forge"] }
service = { exec = ["/bin/sleep", "120"] }
"#;

const OTHER: &str = r#"
name = "other"
version = "0.1.0"

[roles.client]
place = { every = true, where = ["node:forge"] }
service = { exec = ["/bin/sleep", "120"] }
"#;

/// A permissive node-level relay.toml rule (as a user could write): the hub
/// lets forge reach atlas on any queue topic, so the daemon's own app check
/// is the fence the cross-app case exercises.
const RELAY_ALLOW: &str = r#"allow = ["forge -> atlas topic:mmux.queue.**"]"#;

// ------------------------------------------------------------------ harness

/// One in-process daemon, connected like the Mac connects to a host.
struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    conn: HostConn,
}

async fn start_node(name: &str) -> Node {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let conn = host_conn(name, &sock).await;
    Node { _dir: dir, sock, daemon, conn }
}

async fn host_conn(name: &str, sock: &Path) -> HostConn {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_owned()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("state-test-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect(name, c, ui, opts).await.unwrap()
}

async fn client(sock: &Path) -> TestClient {
    let mut c = TestClient::connect(sock).await.unwrap();
    c.hello().await.unwrap();
    c
}

/// The app socket accepts connections. Not `path.exists()`: the path appears at
/// `bind(2)`, before `listen(2)`, and a connect in between is refused
/// (ECONNREFUSED); under load that gap was wide enough for `sdk()` to land in it
/// (f60). Production does not race it: the supervisor starts the service only
/// after the bind returns.
fn accepting(path: &Path) -> bool { std::os::unix::net::UnixStream::connect(path).is_ok() }

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// The fake controller's docs.
#[derive(Default)]
struct Docs {
    roster: (u64, Roster),
    policy: (u64, FleetPolicy),
    placement: (u64, Placement),
    manifests: BTreeMap<String, AppManifest>,
}

/// Docs signed with `key`, pushed to every daemon socket in `socks` (and the relay).
struct Controller {
    key: FleetKey,
    docs: Mutex<Docs>,
}

impl Controller {
    fn new() -> Controller { Controller { key: FleetKey::generate().unwrap(), docs: Mutex::default() } }

    /// `fleet.enroll` on `sock` as `node`; adds it to the roster.
    async fn enroll(&self, node: &str, sock: &Path) {
        let mut c = client(sock).await;
        let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: node.into(), fleet_pub: self.key.public().as_b64().to_owned() }).await;
        let mut d = self.docs.lock().unwrap();
        d.roster.1.fleet = self.key.public().as_b64().to_owned();
        d.roster.1.machines.insert(node.into(), Machine { sign_pub: id.sign_pub, enrolled_ms: mmuxd::now_ms(), ..Default::default() });
        d.roster.0 += 1;
    }

    fn signed(&self, kinds: &[DocKind]) -> Vec<mmux_proto::fleet::SignedDocWire> {
        let d = self.docs.lock().unwrap();
        let now = mmuxd::now_ms();
        kinds
            .iter()
            .map(|k| {
                match k {
                    DocKind::Roster => sign_doc(*k, d.roster.0, &d.roster.1, &self.key, now),
                    DocKind::Policy => sign_doc(*k, d.policy.0, &d.policy.1, &self.key, now),
                    DocKind::Placement => sign_doc(*k, d.placement.0, &d.placement.1, &self.key, now),
                    DocKind::Network => unreachable!(),
                }
                .unwrap()
                .into()
            })
            .collect()
    }

    async fn push(&self, socks: &[&Path], kinds: &[DocKind], relay: Option<&Relay>) {
        let docs = self.signed(kinds);
        for s in socks {
            let mut c = client(s).await;
            let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.clone() }).await;
            assert!(r.docs.iter().all(|o| o.error.is_none()), "{r:?}");
        }
        if let Some(r) = relay {
            let d = self.docs.lock().unwrap();
            let some = |v: u64| v > 0;
            r.set_fleet(FleetDocs {
                fleet_pub: self.key.public().as_b64().to_owned(),
                roster: some(d.roster.0).then(|| d.roster.clone()),
                policy: some(d.policy.0).then(|| d.policy.clone()),
                placement: some(d.placement.0).then(|| d.placement.clone()),
                network: None,
            });
        }
    }

    /// Bundle `app_toml` onto every node in `placed` (`role → nodes`), then
    /// sign Policy (built-in rules + every app's `[talk]`) and Placement.
    async fn install(&self, app_toml: &str, placed: &[(&str, &[(&str, &Path)])]) -> String {
        let dir = tmpdir();
        std::fs::write(dir.path().join("app.toml"), app_toml).unwrap();
        let manifest = mmux_fleet::manifest::load_any(dir.path()).unwrap();
        let bytes = app_toml.as_bytes().to_vec();
        let sha = sha256_hex(&bytes);
        let files = vec![BundleEntry { path: "app.toml".into(), mode: 0o644, size: bytes.len() as u64, chunks: vec![sha.clone()] }];
        let tree = tree_sha(&files);
        let mut socks: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (_, nodes) in placed {
            for (n, s) in *nodes {
                socks.insert((*n).to_owned(), s.to_path_buf());
            }
        }
        for s in socks.values() {
            let mut c = client(s).await;
            let have = c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: vec![sha.clone()] }).await;
            if !have.missing.is_empty() {
                c.ok::<fm::BundlePut>(&BundlePutParams { sha: sha.clone(), bytes: bytes.clone() }).await;
            }
            c.ok::<fm::BundleCommit>(&BundleCommitParams { app: manifest.name.clone(), version: manifest.version.clone(), files: files.clone(), tree: tree.clone() }).await;
            c.ok::<fm::BundleActivate>(&BundleActivateParams { app: manifest.name.clone(), tree: tree.clone() }).await;
        }
        let mut d = self.docs.lock().unwrap();
        let roles = placed.iter().map(|(r, nodes)| ((*r).to_owned(), RolePlacement { nodes: nodes.iter().map(|(n, _)| (*n).to_owned()).collect(), ..Default::default() })).collect();
        d.placement.1.apps.insert(manifest.name.clone(), AppPlacement { bundle: tree.clone(), roles, ..Default::default() });
        d.placement.0 += 1;
        d.manifests.insert(manifest.name.clone(), manifest.clone());
        let mut rules = talk::builtin_rules(true);
        for m in d.manifests.values() {
            rules.extend(talk::compile_talk(m));
        }
        let mut consent = d.policy.1.consent.clone();
        consent.insert(manifest.name.clone(), Consent { app: manifest.name.clone(), version: manifest.version.clone(), ..Default::default() });
        d.policy = (d.policy.0 + 1, FleetPolicy { rules, consent });
        tree
    }
}

/// atlas + forge on the Mac relay, enrolled, with `beads` and `other` installed.
struct Fleet {
    atlas: Node,
    forge: Node,
    set: StaticNodes,
    relay: Relay,
    _ctl: Controller,
}

impl Fleet {
    async fn start() -> Fleet {
        let (atlas, forge) = (start_node("atlas").await, start_node("forge").await);
        let set = StaticNodes::new();
        set.insert("atlas", atlas.conn.clone());
        set.insert("forge", forge.conn.clone());
        let ns: Arc<dyn Nodes> = Arc::new(set.clone());
        let relay = Relay::start(ns, mmux_relay::policy::parse(RELAY_ALLOW).unwrap(), "mac");
        for (n, node) in [("atlas", &atlas), ("forge", &forge)] {
            assert!(wait_for(|| node.daemon.bus.relay_conn().is_some() && node.daemon.bus.node() == n).await, "{n} never attached");
        }
        let ctl = Controller::new();
        ctl.enroll("atlas", &atlas.sock).await;
        ctl.enroll("forge", &forge.sock).await;
        let socks = [atlas.sock.as_path(), forge.sock.as_path()];
        ctl.push(&socks, &[DocKind::Roster], Some(&relay)).await;
        ctl.install(BEADS, &[("server", &[("atlas", &atlas.sock)]), ("worker", &[("forge", &forge.sock)])]).await;
        ctl.install(OTHER, &[("client", &[("forge", &forge.sock)])]).await;
        ctl.push(&socks, &[DocKind::Policy, DocKind::Placement], Some(&relay)).await;
        let f = Fleet { atlas, forge, set, relay, _ctl: ctl };
        for (d, app, role) in [(&f.atlas.daemon, "beads", "server"), (&f.forge.daemon, "beads", "worker"), (&f.forge.daemon, "other", "client")] {
            let p = d.apps.socket_path(app, role);
            assert!(wait_for(|| accepting(&p)).await, "{app}/{role} socket never accepting");
        }
        f
    }

    fn server(&self) -> Arc<Client> { sdk(&self.atlas.daemon.apps.socket_path("beads", "server")) }
    fn worker(&self) -> Arc<Client> { sdk(&self.forge.daemon.apps.socket_path("beads", "worker")) }
    fn intruder(&self) -> Arc<Client> { sdk(&self.forge.daemon.apps.socket_path("other", "client")) }

    async fn shutdown(&self) {
        for d in [&self.atlas.daemon, &self.forge.daemon] {
            d.apps.supervisor.shutdown_all().await;
        }
        self.relay.stop().await;
    }
}

fn sdk(path: &Path) -> Arc<Client> { Arc::new(Client::connect(path).unwrap()) }

/// Run blocking SDK code off the runtime.
async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

async fn call(c: &Arc<Client>, method: &str, params: Json) -> Result<Json, AppError> {
    let (c, method) = (c.clone(), method.to_owned());
    blocking(move || c.call_timeout(&method, params, Duration::from_secs(15))).await
}

/// `bus.request` from `c` to the beads server role.
async fn ask(c: &Arc<Client>, topic: &str, data: Json, timeout_ms: u64) -> Result<Json, AppError> {
    call(c, "bus.request", json!({"to": "role:beads/server", "topic": topic, "data": data, "timeout_ms": timeout_ms})).await.map(|r| r["reply"].clone())
}

fn code_reason(e: &AppError) -> (SdkCode, Option<&str>) { (e.code, e.reason.as_deref()) }

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_over_the_bus_leases_expire_and_stay_app_scoped() {
    let f = Fleet::start().await;
    let (server, worker, intruder) = (f.server(), f.worker(), f.intruder());

    // the server role puts 10 items over its socket
    let mut ids = Vec::new();
    for i in 0..10 {
        let r = call(&server, "queue.put", json!({"data": {"n": i}})).await.unwrap();
        ids.push(r["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(call(&server, "queue.stats", json!({})).await.unwrap(), json!({"ready": 10, "leased": 0, "done": 0, "dead": 0}));

    // a worker on forge claims over the bus: a 2 s lease (test-shrunk)
    let leases = ask(&worker, "mmux.queue.work.claim", json!({"max": 2, "lease_ms": 2000}), 10_000).await.unwrap();
    let leases = leases.as_array().unwrap().clone();
    assert_eq!(leases.len(), 2, "{leases:?}");
    assert_eq!((leases[0]["id"].as_str().unwrap(), leases[0]["attempt"].as_u64()), (ids[0].as_str(), Some(1)));
    assert_eq!(leases[0]["data"], json!({"n": 0}));
    let listed = call(&server, "queue.list", json!({"state": "leased"})).await.unwrap();
    assert_eq!(listed[0]["worker"], "forge", "the bus claim's worker is the sending node: {listed}");

    // heartbeat over the bus extends the lease; ack of the second one over the bus
    let (stale, done) = (leases[0]["lease"].as_str().unwrap().to_owned(), leases[1]["lease"].as_str().unwrap().to_owned());
    let hb = ask(&worker, "mmux.queue.work.heartbeat", json!({"lease": stale, "lease_ms": 2000}), 10_000).await.unwrap();
    assert!(hb["expires_ms"].as_u64().unwrap() >= leases[0]["expires_ms"].as_u64().unwrap(), "{hb} vs {leases:?}");
    ask(&worker, "mmux.queue.work.ack", json!({"lease": done, "result": {"ok": true}}), 10_000).await.unwrap();

    // another app's role asking for the same queue: the hub lets it through
    // (relay.toml), the hosting daemon refuses it
    let e = ask(&intruder, "mmux.queue.work.claim", json!({"max": 5, "lease_ms": 60_000}), 10_000).await.unwrap_err();
    assert_eq!(code_reason(&e), (SdkCode::PermissionDenied, Some("app_scope")), "{e:?}");
    let e = ask(&intruder, "mmux.queue.work.stats", json!({}), 10_000).await.unwrap_err();
    assert_eq!(code_reason(&e), (SdkCode::PermissionDenied, Some("app_scope")), "{e:?}");
    assert_eq!(call(&server, "queue.stats", json!({})).await.unwrap(), json!({"ready": 8, "leased": 1, "done": 1, "dead": 0}), "nothing was claimed for the intruder");

    // the queue lives only on the hosting role: the worker's own socket has none
    let e = call(&worker, "queue.claim", json!({})).await.unwrap_err();
    assert_eq!(code_reason(&e), (SdkCode::NotFound, Some("no_instance")), "{e:?}");

    // the inspector: app.status on atlas carries the queue's numbers
    {
        let mut c = client(&f.atlas.sock).await;
        let p = mmux_proto::value::to_value(&AppStatusParams { app: Some("beads".into()) }).unwrap();
        let v = mmux_plugin_host::convert::mp_to_json(&c.call_raw("app.status", p).await.unwrap().unwrap());
        let q = &v["queues"];
        assert_eq!(q, &json!([{"app": "beads", "name": "work", "stats": {"ready": 8, "leased": 1, "done": 1, "dead": 0}}]), "{v}");
    }

    // the relay detaches forge: no more heartbeats; the lease runs out on atlas
    f.set.remove("forge");
    assert!(wait_for(|| f.relay.state().nodes.iter().all(|n| n.name != "forge" || !n.attached)).await);
    let e = ask(&worker, "mmux.queue.work.heartbeat", json!({"lease": stale}), 1500).await.unwrap_err();
    assert!(matches!(e.code, SdkCode::RelayDown | SdkCode::Timeout | SdkCode::NotFound), "{e:?}");
    let first = ids[0].clone();
    let mut again = Json::Null;
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        let ready = call(&server, "queue.list", json!({"state": "ready", "limit": 20})).await.unwrap();
        if let Some(it) = ready.as_array().unwrap().iter().find(|i| i["id"] == first.as_str()) {
            again = it.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(again["attempt"], 2, "the expired item is ready again with attempt 2: {again}");

    // forge comes back: the stale lease's ack is lease_lost (never revived)
    f.set.insert("forge", f.forge.conn.clone());
    let end = tokio::time::Instant::now() + T;
    let e = loop {
        match ask(&worker, "mmux.queue.work.ack", json!({"lease": stale}), 2000).await {
            Err(e) if e.code == SdkCode::NotFound => break e,
            Err(e) if tokio::time::Instant::now() < end && e.is_retryable() => tokio::time::sleep(Duration::from_millis(100)).await,
            other => panic!("stale ack: {other:?}"),
        }
    };
    assert_eq!(code_reason(&e), (SdkCode::NotFound, Some("lease_lost")), "{e:?}");

    // a fresh claim gets the item again (attempt 2)
    let l = ask(&worker, "mmux.queue.work.claim", json!({"lease_ms": 60_000}), 10_000).await.unwrap();
    assert_eq!((l[0]["id"].as_str().unwrap(), l[0]["attempt"].as_u64()), (first.as_str(), Some(2)));
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fleet_kv_cas_and_watch_across_roles() {
    let f = Fleet::start().await;
    let (server, worker) = (f.server(), f.worker());

    // the server watches its fleet KV on its socket
    let notes = server.notifications().unwrap();
    call(&server, "kv.watch", json!({"prefix": "cfg/", "scope": "fleet"})).await.unwrap();

    // a change made over the bus by the worker reaches the server's watch
    let r = call(&worker, "bus.request", json!({"to": "role:beads/server", "topic": "mmux.kv.put", "data": {"key": "cfg/mode", "value": {"fast": true}}})).await.unwrap();
    assert_eq!(r["reply"], json!({"rev": 1}));
    let n = blocking(move || notes.recv_timeout(Duration::from_secs(10)).map(|n| (n.method, n.params))).await.expect("kv.changed");
    assert_eq!(n.0, "kv.changed");
    assert_eq!(n.1, json!({"key": "cfg/mode", "rev": 1, "value": {"fast": true}, "scope": "fleet"}));
    let got = call(&server, "kv.get", json!({"key": "cfg/mode", "scope": "fleet"})).await.unwrap();
    assert_eq!((got["value"].clone(), got["rev"].clone()), (json!({"fast": true}), json!(1)));

    // fleet KV CAS from two roles at once (server socket, worker bus): one wins
    for round in 0..5 {
        let key = format!("lock/{round}");
        let (s, w) = (server.clone(), worker.clone());
        let (k1, k2) = (key.clone(), key.clone());
        let a = tokio::spawn(async move { call(&s, "kv.put", json!({"key": k1, "value": "server", "if_rev": 0, "scope": "fleet"})).await });
        let b = tokio::spawn(async move { call(&w, "bus.request", json!({"to": "role:beads/server", "topic": "mmux.kv.put", "data": {"key": k2, "value": "worker", "if_rev": 0}})).await });
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        let wins = [a.is_ok(), b.is_ok()].iter().filter(|x| **x).count();
        assert_eq!(wins, 1, "round {round}: {a:?} / {b:?}");
        let server_won = a.is_ok();
        let loser = if server_won { b.unwrap_err() } else { a.unwrap_err() };
        assert_eq!(code_reason(&loser), (SdkCode::InvalidParams, Some("conflict")), "{loser:?}");
        let held = call(&server, "kv.get", json!({"key": key, "scope": "fleet"})).await.unwrap();
        assert_eq!(held["value"], if server_won { json!("server") } else { json!("worker") });
    }

    // scopes: the worker's local KV is its own machine's; it has no fleet KV
    call(&worker, "kv.put", json!({"key": "cfg/mode", "value": "local"})).await.unwrap();
    assert_eq!(call(&worker, "kv.get", json!({"key": "cfg/mode"})).await.unwrap()["value"], "local");
    assert_eq!(call(&server, "kv.get", json!({"key": "cfg/mode", "scope": "fleet"})).await.unwrap()["value"], json!({"fast": true}));
    let e = call(&worker, "kv.get", json!({"key": "cfg/mode", "scope": "fleet"})).await.unwrap_err();
    assert_eq!(code_reason(&e), (SdkCode::NotFound, Some("no_instance")), "{e:?}");
    let listed = call(&server, "kv.list", json!({"prefix": "lock/", "scope": "fleet"})).await.unwrap();
    assert_eq!(listed.as_array().unwrap().iter().map(|e| e["key"].as_str().unwrap().to_owned()).collect::<Vec<_>>(), (0..5).map(|i| format!("lock/{i}")).collect::<Vec<_>>());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_survives_a_daemon_restart() {
    let h = Home::new();
    let app_sock = h.sock().parent().unwrap().join("apps/beads.server.sock");
    let ctl = Controller::new();

    let mut d = h.cmd(&["serve"]).spawn().unwrap();
    h.wait_new_pid(None).await;
    // a fake relay names the node
    let mut relay = client(&h.sock()).await;
    relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() }).await;
    ctl.enroll("atlas", &h.sock()).await;
    ctl.push(&[&h.sock()], &[DocKind::Roster], None).await;
    let only_server = BEADS.replace("[roles.worker]\nplace = { every = true, where = [\"node:forge\"] }\nservice = { exec = [\"/bin/sleep\", \"120\"] }\n", "");
    ctl.install(&only_server, &[("server", &[("atlas", &h.sock())])]).await;
    ctl.push(&[&h.sock()], &[DocKind::Policy, DocKind::Placement], None).await;
    assert!(wait_for(|| accepting(&app_sock)).await, "socket never accepting");

    let server = sdk(&app_sock);
    for i in 0..3 {
        call(&server, "queue.put", json!({"data": i, "key": format!("k{i}")})).await.unwrap();
    }
    let l = call(&server, "queue.claim", json!({"lease_ms": 600_000})).await.unwrap();
    let lease = l[0]["lease"].as_str().unwrap().to_owned();
    call(&server, "kv.put", json!({"key": "a", "value": 1, "scope": "fleet"})).await.unwrap();
    drop(server);
    drop(relay);

    // stop (SIGTERM) and start again on the same state dir
    let pid = h.daemon_pid().unwrap();
    unsafe { libc::kill(pid, libc::SIGTERM) };
    tokio::time::timeout(T, d.wait()).await.expect("daemon exit").unwrap();
    let _ = std::fs::remove_file(&app_sock);
    let _d2 = h.cmd(&["serve"]).spawn().unwrap();
    h.wait_new_pid(Some(pid)).await;
    let mut relay = client(&h.sock()).await;
    relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() }).await;
    assert!(wait_for(|| accepting(&app_sock)).await, "socket never accepting after restart");

    let server = sdk(&app_sock);
    assert_eq!(call(&server, "queue.stats", json!({})).await.unwrap(), json!({"ready": 2, "leased": 1, "done": 0, "dead": 0}));
    // the lease survived; the idempotency key too (same key → same id, no new item)
    assert!(call(&server, "queue.heartbeat", json!({"lease": lease})).await.unwrap()["expires_ms"].as_u64().is_some());
    let again = call(&server, "queue.put", json!({"data": 0, "key": "k0"})).await.unwrap();
    assert_eq!(again["id"], l[0]["id"]);
    call(&server, "queue.ack", json!({"lease": lease})).await.unwrap();
    assert_eq!(call(&server, "queue.stats", json!({})).await.unwrap(), json!({"ready": 2, "leased": 0, "done": 1, "dead": 0}));
    assert_eq!(call(&server, "kv.get", json!({"key": "a", "scope": "fleet"})).await.unwrap()["value"], 1);
    let pid = h.daemon_pid().unwrap();
    unsafe { libc::kill(pid, libc::SIGTERM) };
}
