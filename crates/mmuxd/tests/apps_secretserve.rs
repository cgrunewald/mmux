//! f46 secret serve (harness/apps/CONTRACTS.md §8.3, §6.7, §13): the roster's
//! control node's daemon answers `mmux.secret.get` from the shared
//! `$XDG_CONFIG_HOME/mmux/fleet/secrets.json`, with the `[[secrets]]` the
//! controller registered in `$XDG_DATA_HOME/mmux/fleet/docs/apps.json`, using
//! the controller's own handler (`mmux_fleet::secretfile::serve_secret_get`,
//! which `Controller::serve_secret_get` delegates to).
//!
//! ```text
//!  e2e:    SDK ── app socket demo/server @ n1 ── mmuxd n1 ══ Relay(StaticNodes: mac local, n1) ══ mmuxd mac ── SecretServe
//!  matrix: tapped TestClient attached as mac's relay ── bus.deliver mmux.secret.get from <anyone> ──► mmuxd mac
//!          every outcome == secretfile::serve_secret_get on the same docs / decls / store
//! ```
//!
//! Every test runs on temp HOME/XDG dirs (Config.pane_env); a process-wide
//! tracing capture at `debug` (trace off) and every file under the test dirs
//! are searched for the values.
//!
//! cargo test -p mmuxd --test apps_secretserve

mod common;

use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};

use common::{start_with, Env, T};
use mmux_app_sdk::{client::Client, ErrorCode as SdkCode};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{
    seal::{self, EphemeralOpenKey, SecretDocs, SecretGetParams, SecretGetReply},
    secretfile::{self, FileSecrets},
    signed::sign_doc,
    AppManifest, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, MachineKey, Placement, RolePlacement, Roster, SecretDecl,
};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{m as fm, reason, reason_of, topics, FleetEnrollParams, FleetPushParams, MachineIdentity},
    methods::m,
    relay::{BusDeliverParams, BusKind, BusMsg, RelayAttachParams},
    value::Value,
};
use mmux_fleetctl::{Controller, DirectLink, FileKeyProvider}; // f41: Controller::serve_secret_get comparison (dev-dependency)
use mmux_relay::{FleetDocs, Nodes, Relay, RelayConfig, StaticNodes};
use mmuxd::{
    apps::{
        appsock::{AppIdent, AppSocket},
        secretserve,
    },
    testclient::TestClient,
};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

// ------------------------------------------------------------------ log capture

fn logs() -> &'static Mutex<Vec<u8>> {
    static LOGS: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        struct W;
        impl std::io::Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                logs().lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_ansi(false).with_writer(|| W).try_init();
        Mutex::new(Vec::new())
    })
}

fn contains(hay: &[u8], needle: &str) -> bool { hay.windows(needle.len()).any(|w| w == needle.as_bytes()) }

fn logged(s: &str) -> bool { contains(&logs().lock().unwrap(), s) }

fn assert_not_logged(value: &str) {
    assert!(!logs().lock().unwrap().is_empty(), "the log capture is live");
    assert!(!logged(value), "a secret value reached the logs");
}

/// Every regular file under `dir` containing `value`.
fn files_with(dir: &Path, value: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let ft = e.file_type().unwrap();
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() && std::fs::read(e.path()).is_ok_and(|b| contains(&b, value)) {
                out.push(e.path());
            }
        }
    }
    out
}

// ------------------------------------------------------------------ the wire tap

struct Tap<S> {
    inner: S,
    wire: Arc<Mutex<Vec<u8>>>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Tap<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        let new = buf.filled()[before..].to_vec();
        self.wire.lock().unwrap().extend_from_slice(&new);
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Tap<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, b);
        if let Poll::Ready(Ok(n)) = &r {
            self.wire.lock().unwrap().extend_from_slice(&b[..*n]);
        }
        r
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> { Pin::new(&mut self.inner).poll_flush(cx) }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> { Pin::new(&mut self.inner).poll_shutdown(cx) }
}

// ------------------------------------------------------------------ the fleet

/// A daemon whose `pane_env` gives it its own HOME / XDG_CONFIG_HOME / XDG_DATA_HOME.
async fn daemon(extra: &[(&str, &str)]) -> Env {
    logs();
    let extra: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    start_with(move |c| {
        let dir = c.state_dir.parent().unwrap().to_owned();
        for (k, sub) in [("XDG_CONFIG_HOME", "xdg/config"), ("XDG_DATA_HOME", "xdg/data")] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            c.pane_env.push((k.into(), dir.join(sub).to_string_lossy().into_owned()));
        }
        c.pane_env.extend(extra);
    })
    .await
}

/// `$XDG_CONFIG_HOME/mmux/fleet` of a [`daemon`].
fn keys_dir(e: &Env) -> PathBuf { e.dir.path().join("xdg/config/mmux/fleet") }

/// `$XDG_DATA_HOME/mmux/fleet` of a [`daemon`] (the controller's state dir).
fn ctl_dir(e: &Env) -> PathBuf { e.dir.path().join("xdg/data/mmux/fleet") }

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true } }

/// demo: server on n1, worker on n2; other: server on n1.
fn placement() -> Placement {
    let app = |roles: Vec<(&str, RolePlacement)>| AppPlacement { bundle: "t".into(), roles: roles.into_iter().map(|(r, p)| (r.to_owned(), p)).collect(), ..Default::default() };
    Placement { frozen_ms: 0, apps: [("demo".to_owned(), app(vec![("server", rp(&["n1"])), ("worker", rp(&["n2"]))])), ("other".to_owned(), app(vec![("server", rp(&["n1"]))]))].into() }
}

/// demo grants `secrets:DB` on n1 and n2 (n3: nothing); other grants `secrets:DB` on n1
/// (but declares only API).
fn policy() -> FleetPolicy {
    let db = || [Grant::Secrets("DB".into())].into();
    let demo = Consent { app: "demo".into(), version: "1".into(), grants: [("n1".to_owned(), db()), ("n2".to_owned(), db())].into(), ..Default::default() };
    let other = Consent { app: "other".into(), version: "1".into(), grants: [("n1".to_owned(), db())].into(), ..Default::default() };
    // the built-ins, as the controller signs them (`* -> control topic:mmux.secret.get`)
    FleetPolicy { rules: mmux_fleet::talk::builtin_rules(true), consent: [("demo".to_owned(), demo), ("other".to_owned(), other)].into() }
}

/// The controller's registered manifests (only `[[secrets]]` matter here).
fn manifests() -> BTreeMap<String, AppManifest> {
    let m = |name: &str, secrets: Vec<SecretDecl>| AppManifest { name: name.into(), version: "1".into(), secrets, ..Default::default() };
    [
        ("demo".to_owned(), m("demo", vec![SecretDecl { name: "DB".into(), roles: vec!["server".into()], persist: true }])),
        ("other".to_owned(), m("other", vec![SecretDecl { name: "API".into(), roles: vec!["server".into()], persist: false }])),
    ]
    .into()
}

/// The control node's files, as the controller writes them: `secrets.json`
/// (0600 in 0700) and `docs/apps.json`.
fn controller_files(mac: &Env, value: &str) {
    FileSecrets::new(keys_dir(mac)).set("demo", "DB", value).unwrap();
    FileSecrets::new(keys_dir(mac)).set("other", "API", &format!("{value}-other")).unwrap();
    registry(mac);
}

/// Only `docs/apps.json` (no values stored yet).
fn registry(mac: &Env) {
    let docs = ctl_dir(mac).join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("apps.json"), serde_json::to_vec_pretty(&manifests()).unwrap()).unwrap();
}

fn machine(k: &str, control: bool) -> Machine { Machine { sign_pub: k.to_owned(), control, ..Default::default() } }

/// Roster: `mac` (control when `mac_control`, else `ctl` is), n1, n2, n3.
fn roster(fk: &FleetKey, mac: &str, n1: &str, mac_control: bool) -> Roster {
    let k = || MachineKey::generate().unwrap().public().0;
    Roster {
        fleet: fk.public().0.clone(),
        machines: [
            ("mac".to_owned(), machine(mac, mac_control)),
            ("ctl".to_owned(), machine(&k(), !mac_control)),
            ("n1".to_owned(), machine(n1, false)),
            ("n2".to_owned(), machine(&k(), false)),
            ("n3".to_owned(), machine(&k(), false)),
        ]
        .into(),
    }
}

async fn enroll(e: &Env, node: &str, fk: &FleetKey) -> MachineIdentity { e.client().await.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: node.into(), fleet_pub: fk.public().0.clone() }).await }

async fn push(e: &Env, docs: Vec<mmux_proto::fleet::SignedDocWire>) {
    let r = e.client().await.ok::<fm::FleetPush>(&FleetPushParams { docs }).await;
    assert!(r.docs.iter().all(|d| d.changed && d.error.is_none()), "{r:?}");
}

fn signed<T: serde::Serialize>(kind: DocKind, v: u64, doc: &T, fk: &FleetKey) -> mmux_proto::fleet::SignedDocWire { sign_doc(kind, v, doc, fk, v).unwrap().into() }

/// A refusal case: (what, from, (app, role, name), code, reason).
type Case = (&'static str, &'static str, (&'static str, &'static str, &'static str), ErrorCode, Option<&'static str>);

/// What a caller sees.
type Outcome = Result<Value, (ErrorCode, Option<String>, String)>;

fn outcome(r: Result<Value, RpcError>) -> Outcome { r.map_err(|e| (e.code, reason_of(&e).map(str::to_owned), e.message.clone())) }

fn req(from: &str, data: &serde_json::Value) -> BusMsg {
    BusMsg { id: ulid::Ulid::new().to_string(), topic: topics::SECRET_GET.into(), kind: BusKind::Request, from: from.into(), to: Some("mac".into()), data: json_to_mp(data), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() }
}

/// A relay connection to the control daemon (as node `mac`), its bytes tapped.
async fn relay_conn(mac: &Env, wire: &Arc<Mutex<Vec<u8>>>) -> TestClient<Tap<tokio::net::UnixStream>> {
    let io = tokio::net::UnixStream::connect(&mac.sock).await.unwrap();
    let mut r = TestClient::new(Tap { inner: io, wire: wire.clone() });
    r.hello().await.unwrap();
    r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "mac".into(), ..Default::default() }).await;
    r
}

async fn deliver(r: &mut TestClient<Tap<tokio::net::UnixStream>>, m: BusMsg) -> Outcome { outcome(r.call::<m::BusDeliver>(&BusDeliverParams { msg: m }).await.unwrap().map(|r| r.reply.unwrap_or(Value::Nil))) }

/// The controller's handler on the same inputs (docs, the registered
/// `[[secrets]]`, the store): what `Controller::serve_secret_get` runs.
fn reference(mac: &Env, roster: &Roster, from: &str, data: &serde_json::Value) -> Outcome {
    let (placement, policy) = (placement(), policy());
    let app = data["app"].as_str().unwrap_or_default();
    let decls = manifests().get(app).map(|m| m.secrets.clone()).unwrap_or_default();
    let store = FileSecrets::new(keys_dir(mac));
    outcome(secretfile::serve_secret_get(&|a, n| store.get(a, n), &SecretDocs { roster, placement: &placement, policy: &policy }, &decls, from, data).map(|j| json_to_mp(&j)))
}

/// f41: a real `mmux_fleetctl::Controller` on the control node's controller
/// state dir (`$XDG_DATA_HOME/mmux/fleet`: the registered manifests the daemon
/// reads too), holding the same signed roster / placement / policy v1, with
/// the same file store. Call after `registry` / `controller_files`.
fn controller(mac: &Env, fk: &FleetKey, roster: &Roster) -> Controller {
    let dir = ctl_dir(mac);
    let store = mmux_fleet::DocStore::open(&dir.join("docs")).unwrap();
    store.pin(&fk.public()).unwrap();
    for d in [sign_doc(DocKind::Roster, 1, roster, fk, 1), sign_doc(DocKind::Placement, 1, &placement(), fk, 1), sign_doc(DocKind::Policy, 1, &policy(), fk, 1)] {
        store.accept(&d.unwrap(), &fk.public()).unwrap();
    }
    drop(store);
    let c = Controller::new(Arc::new(DirectLink::new()), Arc::new(FileKeyProvider::new(dir.join("keys"))), Arc::new(FileSecrets::new(keys_dir(mac))), &dir).unwrap();
    assert_eq!(c.apps().keys().collect::<Vec<_>>(), ["demo", "other"], "the controller sees the registered manifests");
    c
}

/// f41: `Controller::serve_secret_get` itself on the same request.
fn controller_says(c: &Controller, from: &str, data: &serde_json::Value) -> Outcome { outcome(c.serve_secret_get(from, data).map(|j| json_to_mp(&j))) }

/// Open a sealed reply for `from`.
fn open(o: &Outcome, key: EphemeralOpenKey, app: &str, from: &str, name: &str) -> (String, bool) {
    let r: SecretGetReply = serde_json::from_value(mp_to_json(o.as_ref().expect("sealed reply"))).unwrap();
    (String::from_utf8(seal::open(key, &r.sealed, seal::aad(app, from, name).as_bytes()).unwrap()).unwrap(), r.persist)
}

fn params(app: &str, role: &str, name: &str) -> (EphemeralOpenKey, serde_json::Value) {
    let (k, epk) = EphemeralOpenKey::new().unwrap();
    (k, serde_json::to_value(SecretGetParams { app: app.into(), role: role.into(), name: name.into(), epk }).unwrap())
}

fn assert_refused(o: &Outcome, code: ErrorCode, why: Option<&str>, what: &str) {
    let Err((c, r, _)) = o else { panic!("{what}: answered {o:?}") };
    assert_eq!((*c, r.as_deref()), (code, why), "{what}: {o:?}");
}

async fn wait(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn host_conn(name: &str, sock: &Path) -> HostConn {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_owned()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("secretserve-relay-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect(name, c, ui, opts).await.unwrap()
}

/// `secret.get{name}` through an app socket (the SDK client a service uses).
async fn sdk_get(s: &AppSocket, name: &str) -> Result<String, mmux_app_sdk::AppError> {
    let (p, name) = (s.path().to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || Client::connect(&p).unwrap().call_timeout("secret.get", json!({"name": name}), T).map(|v| v["value"].as_str().unwrap().to_owned())).await.unwrap()
}

// ------------------------------------------------------------------ tests

/// A granted role on another node gets the value through a real relay; the
/// app and the CLI are not involved, only the control daemon's files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn granted_role_on_another_node_gets_the_value_through_the_relay() {
    const V: &str = "pg-e2e-Qm71-served";
    let (mac, n1) = (daemon(&[]).await, daemon(&[]).await);
    let fk = FleetKey::generate().unwrap();
    let (mi, ni) = (enroll(&mac, "mac", &fk).await, enroll(&n1, "n1", &fk).await);
    let ro = roster(&fk, &mi.sign_pub, &ni.sign_pub, true);
    for e in [&mac, &n1] {
        push(e, vec![signed(DocKind::Roster, 1, &ro, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    }
    controller_files(&mac, V);

    // the Mac relay: mac is its local node, n1 a relay-mac node; signed fleet docs
    let set = StaticNodes::new();
    let conns = [host_conn("mac", &mac.sock).await, host_conn("n1", &n1.sock).await];
    set.insert("mac", conns[0].clone());
    set.insert("n1", conns[1].clone());
    set.set_local("mac");
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, RelayConfig::default(), "mac");
    relay.set_fleet(FleetDocs { fleet_pub: fk.public().0.clone(), roster: Some((1, ro.clone())), policy: Some((1, policy())), placement: Some((1, placement())), network: None });
    assert!(wait(|| mac.daemon.bus.relay_conn().is_some() && n1.daemon.bus.relay_conn().is_some()).await, "both attached");
    assert!(wait(|| secretserve::is_control_node(&mac.daemon)).await, "mac knows it is the control node");

    // the service on n1: secret.get through its app socket → n1 → relay → mac's daemon
    let ident = AppIdent { app: "demo".into(), role: "server".into(), node: "n1".into(), version: "abcd1234".into(), config: json!({}), ..Default::default() };
    let sock = AppSocket::bind(Arc::downgrade(&n1.daemon), ident, &n1.daemon.apps.socket_path("demo", "server")).unwrap();
    assert_eq!(sdk_get(&sock, "DB").await.expect("secret.get"), V, "the value, opened on n1");
    let before = n1.daemon.apps.secrets.requests();
    // the store is read per request: a new value is served at once
    FileSecrets::new(keys_dir(&mac)).set("demo", "DB", &format!("{V}-2")).unwrap();
    std::fs::remove_dir_all(n1.dir.path().join("state/apps/demo/secrets")).ok(); // persist = true: drop n1's copy so it asks again
    assert_eq!(sdk_get(&sock, "DB").await.unwrap(), format!("{V}-2"), "no cache on the control node");
    assert_eq!(n1.daemon.apps.secrets.requests(), before + 1);
    // a role n1 does not host for this secret: the control node refuses
    let ident = AppIdent { app: "other".into(), role: "server".into(), node: "n1".into(), version: "abcd1234".into(), config: json!({}), ..Default::default() };
    let other = AppSocket::bind(Arc::downgrade(&n1.daemon), ident, &n1.daemon.apps.socket_path("other", "server")).unwrap();
    let e = sdk_get(&other, "DB").await.expect_err("other declares no DB");
    assert_eq!(e.code, SdkCode::PermissionDenied, "{e:?}");

    relay.stop().await;
    for c in &conns {
        c.close();
    }
    drop((sock, other));
    assert_not_logged(V);
    for e in [&mac, &n1] {
        // the only file holding a value is the control node's store (n1 persisted DB under its state dir: 0600, by design)
        let hits: Vec<PathBuf> = files_with(e.dir.path(), V).into_iter().filter(|p| !p.starts_with(n1.dir.path().join("state/apps/demo/secrets"))).collect();
        let want: Vec<PathBuf> = if std::ptr::eq(e, &mac) { vec![keys_dir(&mac).join("secrets.json")] } else { vec![] };
        assert_eq!(hits, want, "files holding the value");
    }
}

/// Every refusal and the served reply equal the controller's handler on the
/// same inputs; the wire never carries the value; nothing is cached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_answers_as_the_controller_handler() {
    const V: &str = "tok-matrix-Hn40-served";
    let mac = daemon(&[]).await;
    let fk = FleetKey::generate().unwrap();
    let mi = enroll(&mac, "mac", &fk).await;
    let ro = roster(&fk, &mi.sign_pub, &MachineKey::generate().unwrap().public().0, true);
    push(&mac, vec![signed(DocKind::Roster, 1, &ro, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    let wire = Arc::new(Mutex::new(Vec::new()));
    let mut r = relay_conn(&mac, &wire).await;
    assert!(wait(|| secretserve::is_control_node(&mac.daemon)).await);

    // missing file → NotFound (authorized, no value), same as the controller
    registry(&mac);
    let ctl = controller(&mac, &fk, &ro); // f41
    let (_k, p) = params("demo", "server", "DB");
    let got = deliver(&mut r, req("n1", &p)).await;
    assert_refused(&got, ErrorCode::NotFound, None, "no secrets.json");
    assert_eq!(got, reference(&mac, &ro, "n1", &p));
    assert_eq!(got, controller_says(&ctl, "n1", &p), "Controller::serve_secret_get"); // f41

    controller_files(&mac, V);
    // granted: sealed for n1, opens to the value, persist from [[secrets]]
    let (k, p) = params("demo", "server", "DB");
    let got = deliver(&mut r, req("n1", &p)).await;
    assert_eq!(open(&got, k, "demo", "n1", "DB"), (V.to_owned(), true));
    let (k2, p2) = params("demo", "server", "DB");
    let refr = reference(&mac, &ro, "n1", &p2);
    assert_eq!(open(&refr, k2, "demo", "n1", "DB"), (V.to_owned(), true), "the controller's handler: the same value and persist");
    let (k3, p3) = params("demo", "server", "DB");
    assert_eq!(open(&controller_says(&ctl, "n1", &p3), k3, "demo", "n1", "DB"), (V.to_owned(), true), "Controller::serve_secret_get: the same value and persist"); // f41
    // empty role = any role n1 hosts for it
    let (k, p) = params("demo", "", "DB");
    assert_eq!(open(&deliver(&mut r, req("n1", &p)).await, k, "demo", "n1", "DB").0, V);

    // refusals: (from, params, msg.app, code, reason)
    let cases: Vec<Case> = vec![
        ("no grant", "n3", ("demo", "", "DB"), ErrorCode::PermissionDenied, Some(reason::GRANT_MISSING)),
        ("wrong role", "n1", ("demo", "worker", "DB"), ErrorCode::PermissionDenied, Some(reason::DENIED)),
        ("granted, not hosting server", "n2", ("demo", "worker", "DB"), ErrorCode::PermissionDenied, Some(reason::DENIED)),
        ("another app (no such declaration)", "n1", ("other", "server", "DB"), ErrorCode::PermissionDenied, Some(reason::DENIED)),
        ("another app (no consent)", "n1", ("nope", "server", "DB"), ErrorCode::PermissionDenied, Some(reason::GRANT_MISSING)),
        ("not in the roster", "stranger", ("demo", "server", "DB"), ErrorCode::PermissionDenied, Some(reason::DENIED)),
    ];
    for (what, from, (app, role, name), code, why) in &cases {
        let (_k, p) = params(app, role, name);
        let got = deliver(&mut r, req(from, &p)).await;
        assert_refused(&got, *code, *why, what);
        assert_eq!(got, reference(&mac, &ro, from, &p), "{what}: same as the controller");
        assert_eq!(got, controller_says(&ctl, from, &p), "{what}: same as Controller::serve_secret_get"); // f41
    }
    // an app message (a service publishing mmux.secret.get itself): refused, even for a granted node
    let (_k, p) = params("demo", "server", "DB");
    let mut m = req("n1", &p);
    m.app = "demo".into();
    assert_refused(&deliver(&mut r, m).await, ErrorCode::PermissionDenied, Some(reason::DENIED), "app message");
    // bad data: the handler's decode error
    let bad = json!({"app": 3});
    let got = deliver(&mut r, req("n1", &bad)).await;
    assert_refused(&got, ErrorCode::InvalidParams, None, "bad data");
    assert_eq!(got, reference(&mac, &ro, "n1", &bad));
    assert_eq!(got, controller_says(&ctl, "n1", &bad), "bad data: same as Controller::serve_secret_get"); // f41

    // no cache: a changed store and a removed value take effect on the next request
    FileSecrets::new(keys_dir(&mac)).set("demo", "DB", &format!("{V}-new")).unwrap();
    let (k, p) = params("demo", "server", "DB");
    assert_eq!(open(&deliver(&mut r, req("n1", &p)).await, k, "demo", "n1", "DB").0, format!("{V}-new"));
    std::fs::remove_file(keys_dir(&mac).join("secrets.json")).unwrap();
    let (_k, p) = params("demo", "server", "DB");
    assert_refused(&deliver(&mut r, req("n1", &p)).await, ErrorCode::NotFound, None, "store removed");

    assert!(!contains(&wire.lock().unwrap(), V), "the value never crosses the wire unsealed");
    assert_not_logged(V);
    assert!(files_with(mac.dir.path(), V).is_empty(), "no file holds the value once the store is gone");
}

/// A group/other-readable store is refused before it is read: NotFound, the
/// warning names the mode (never a parse error, never the value).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_world_readable_store_is_refused_unread() {
    const V: &str = "tok-0644-Pz2-never";
    let mac = daemon(&[]).await;
    let fk = FleetKey::generate().unwrap();
    let mi = enroll(&mac, "mac", &fk).await;
    let ro = roster(&fk, &mi.sign_pub, &MachineKey::generate().unwrap().public().0, true);
    push(&mac, vec![signed(DocKind::Roster, 1, &ro, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    let wire = Arc::new(Mutex::new(Vec::new()));
    let mut r = relay_conn(&mac, &wire).await;
    assert!(wait(|| secretserve::is_control_node(&mac.daemon)).await);
    controller_files(&mac, V);
    let ctl = controller(&mac, &fk, &ro); // f41
    let store = keys_dir(&mac).join("secrets.json");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (_k, p) = params("demo", "server", "DB");
    let got = deliver(&mut r, req("n1", &p)).await;
    assert_refused(&got, ErrorCode::NotFound, None, "0644 store");
    assert_eq!(got, reference(&mac, &ro, "n1", &p), "the controller refuses it the same way");
    assert_eq!(got, controller_says(&ctl, "n1", &p), "Controller::serve_secret_get refuses it the same way"); // f41
    assert!(logged("mode 644; secrets need 0600"), "the refusal is warned");
    // not read: garbage in a 0644 file is the same mode refusal, not a parse error
    std::fs::write(&store, "garbage-not-json").unwrap();
    let before = logs().lock().unwrap().len();
    let (_k, p) = params("demo", "server", "DB");
    assert_refused(&deliver(&mut r, req("n1", &p)).await, ErrorCode::NotFound, None, "0644 garbage");
    let after = String::from_utf8_lossy(&logs().lock().unwrap()[before..]).into_owned();
    assert!(after.contains("mode 644") && !after.contains("not a secrets file"), "{after}");
    assert_eq!(std::fs::metadata(&store).unwrap().permissions().mode() & 0o777, 0o644, "left alone");
    assert!(!contains(&wire.lock().unwrap(), V));
    assert_not_logged(V);
}

/// Only the roster's control node serves the topic, re-checked on every
/// roster change without a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_control_node_serves_and_follows_the_roster() {
    const V: &str = "tok-flip-Wy5-served";
    let mac = daemon(&[]).await;
    let fk = FleetKey::generate().unwrap();
    let mi = enroll(&mac, "mac", &fk).await;
    let n1k = MachineKey::generate().unwrap().public().0;
    controller_files(&mac, V);
    let wire = Arc::new(Mutex::new(Vec::new()));
    let mut r = relay_conn(&mac, &wire).await;
    let no_handler = |o: &Outcome, what: &str| {
        let Err((c, _, msg)) = o else { panic!("{what}: served {o:?}") };
        assert!(*c == ErrorCode::NotFound && msg.contains("no handler for mmux.secret.get"), "{what}: {o:?}");
    };
    // no roster: nothing served
    let (_k, p) = params("demo", "server", "DB");
    no_handler(&deliver(&mut r, req("n1", &p)).await, "no roster");

    // roster v1: ctl is the control node, not mac
    push(&mac, vec![signed(DocKind::Roster, 1, &roster(&fk, &mi.sign_pub, &n1k, false), &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    let (_k, p) = params("demo", "server", "DB");
    no_handler(&deliver(&mut r, req("n1", &p)).await, "not control");
    assert!(!secretserve::is_control_node(&mac.daemon));

    // v2: mac becomes control → served, same daemon
    push(&mac, vec![signed(DocKind::Roster, 2, &roster(&fk, &mi.sign_pub, &n1k, true), &fk)]).await;
    let (k, p) = params("demo", "server", "DB");
    assert_eq!(open(&deliver(&mut r, req("n1", &p)).await, k, "demo", "n1", "DB").0, V, "served once control");

    // v3: control moves away → stops
    push(&mac, vec![signed(DocKind::Roster, 3, &roster(&fk, &mi.sign_pub, &n1k, false), &fk)]).await;
    let (_k, p) = params("demo", "server", "DB");
    no_handler(&deliver(&mut r, req("n1", &p)).await, "control moved away");
    assert_not_logged(V);
    assert!(!contains(&wire.lock().unwrap(), V));
}

/// The store and registry paths follow the daemon's environment like the
/// app's: `MMUX_KEYS=file:<dir>`, `$XDG_*`, `keychain` (unreadable here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paths_follow_the_apps_overrides() {
    let alt = common::tmpdir();
    let alt_s = alt.path().to_string_lossy().into_owned();
    let e = daemon(&[("MMUX_KEYS", &format!("file:{alt_s}"))]).await;
    assert_eq!(secretserve::keys_dir(&e.daemon), Some(alt.path().to_owned()));
    assert_eq!(secretserve::ctl_state_dir(&e.daemon), ctl_dir(&e));
    let e = daemon(&[]).await;
    assert_eq!(secretserve::keys_dir(&e.daemon), Some(keys_dir(&e)), "$XDG_CONFIG_HOME/mmux/fleet");
    let e = daemon(&[("MMUX_KEYS", "keychain")]).await;
    assert_eq!(secretserve::keys_dir(&e.daemon), None);
    // keychain: authorized requests find no value (warned), never the real home
    let fk = FleetKey::generate().unwrap();
    let mi = enroll(&e, "mac", &fk).await;
    let ro = roster(&fk, &mi.sign_pub, &MachineKey::generate().unwrap().public().0, true);
    push(&e, vec![signed(DocKind::Roster, 1, &ro, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    controller_files(&e, "tok-keychain-unused");
    let wire = Arc::new(Mutex::new(Vec::new()));
    let mut r = relay_conn(&e, &wire).await;
    assert!(wait(|| secretserve::is_control_node(&e.daemon)).await);
    let (_k, p) = params("demo", "server", "DB");
    let got = deliver(&mut r, req("n1", &p)).await;
    assert_refused(&got, ErrorCode::NotFound, None, "keychain");
    assert!(logged("MMUX_KEYS=keychain"));
    // f41 decision: Keychain mode is unsupported for service secrets, and the service is told so
    let Err((_, _, msg)) = &got else { unreachable!() };
    assert_eq!(*msg, secretserve::keychain_unsupported("demo", "DB"), "{msg}");
    assert!(msg.contains("MMUX_KEYS=keychain") && msg.contains("services cannot get them"), "{msg}");
    // not authorized → the authorization refusal, never the keychain hint
    let (_k, p) = params("demo", "server", "DB");
    assert_refused(&deliver(&mut r, req("n3", &p)).await, ErrorCode::PermissionDenied, Some(reason::GRANT_MISSING), "keychain, no grant");
}

/// f41 (from f46): requesting daemons send `mmux.secret.get` to the roster's
/// control node, whatever it is called. Here it is `studio`, behind a relay
/// with no local node, so nothing named `mac` exists anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_control_node_need_not_be_called_mac() {
    const V: &str = "pg-studio-Kd52-served";
    let (studio, n1) = (daemon(&[]).await, daemon(&[]).await);
    let fk = FleetKey::generate().unwrap();
    let (si, ni) = (enroll(&studio, "studio", &fk).await, enroll(&n1, "n1", &fk).await);
    let ro = Roster { fleet: fk.public().0.clone(), machines: [("studio".to_owned(), machine(&si.sign_pub, true)), ("n1".to_owned(), machine(&ni.sign_pub, false))].into() };
    for e in [&studio, &n1] {
        push(e, vec![signed(DocKind::Roster, 1, &ro, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    }
    controller_files(&studio, V);
    assert_eq!(mmuxd::apps::secrets::control_node(&n1.daemon), "studio", "n1 resolves the control node from its roster");

    // a hub with no local node: `mac` names nothing here
    let set = StaticNodes::new();
    let conns = [host_conn("studio", &studio.sock).await, host_conn("n1", &n1.sock).await];
    set.insert("studio", conns[0].clone());
    set.insert("n1", conns[1].clone());
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, RelayConfig::default(), "hub");
    relay.set_fleet(FleetDocs { fleet_pub: fk.public().0.clone(), roster: Some((1, ro.clone())), policy: Some((1, policy())), placement: Some((1, placement())), network: None });
    assert!(wait(|| studio.daemon.bus.relay_conn().is_some() && n1.daemon.bus.relay_conn().is_some()).await, "both attached");
    assert!(wait(|| secretserve::is_control_node(&studio.daemon)).await, "studio knows it is the control node");

    let ident = AppIdent { app: "demo".into(), role: "server".into(), node: "n1".into(), version: "abcd1234".into(), config: json!({}), ..Default::default() };
    let sock = AppSocket::bind(Arc::downgrade(&n1.daemon), ident, &n1.daemon.apps.socket_path("demo", "server")).unwrap();
    assert_eq!(sdk_get(&sock, "DB").await.expect("secret.get from a control node named studio"), V);

    relay.stop().await;
    for c in &conns {
        c.close();
    }
    drop(sock);
    assert_not_logged(V);
}
