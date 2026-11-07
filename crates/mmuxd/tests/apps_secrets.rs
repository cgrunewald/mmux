//! f26 secrets (harness/apps/CONTRACTS.md §8.3, §7.2 `secret.get`): a service
//! asks its app socket for a secret; the daemon checks the signed consent,
//! sends a signed `mmux.secret.get{app, role, name, epk}` to `mac`, opens the
//! sealed reply in memory and returns the value. Values never cross the wire
//! in the clear, never land on disk (unless `persist`), never reach the logs.
//!
//! ```text
//!  SDK client ── app socket (demo/server @ n1) ── mmuxd n1 ── tapped conn ── fake relay + controller task
//!                                                    │  bus.outbound mmux.secret.get to mac (signed)
//!                                                    │      └─ verify sig vs roster ─► seal::authorize ─► seal
//!                                                    └── bus.reply {epk, nonce, ct, persist} ◄─┘
//! ```
//!
//! The controller task mirrors `mmux_fleetctl::secrets::handle_secret_get`
//! (mmuxd cannot depend on mmux-fleetctl): the same `seal::authorize` rule and
//! `seal::seal` with aad `<app>/<from>/<name>`. Every byte the daemon and the
//! relay exchange is recorded by [`Tap`] and searched for the value; every
//! file under the test's temp dir is too; a process-wide tracing capture at
//! `debug` (trace off) is searched at the end of every test.
//!
//! cargo test -p mmuxd --test apps_secrets

mod common;

use std::{
    collections::BTreeMap,
    io::Write as _,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use common::{start, Env, T};
use mmux_app_sdk::{client::Client, ErrorCode as SdkCode};
use mmux_fleet::{
    msgsig::verify_msg,
    seal::{self, SecretDocs, SecretGetParams, SecretGetReply},
    signed::sign_doc,
    AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, MachineKey, Placement, RolePlacement, Roster, SecretDecl,
};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::t,
    fleet::{m as fm, FleetEnrollParams, FleetPushParams},
    methods::m,
    relay::{BusMsg, BusReplyParams, RelayAttachParams},
};
use mmuxd::{
    apps::appsock::{AppIdent, AppSocket},
    testclient::TestClient,
};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

// ------------------------------------------------------------------ log capture

/// Every log line of this test process at `debug` (trace off).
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

fn assert_not_logged(value: &str) {
    let l = logs().lock().unwrap();
    assert!(!l.is_empty(), "the log capture is live");
    assert!(!contains(&l, value), "a secret value reached the logs");
}

/// Every regular file under `dir`, recursively (`find <dir> -type f`).
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let ft = e.file_type().unwrap();
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                out.push(e.path());
            }
        }
    }
    out
}

fn files_with(dir: &Path, value: &str) -> Vec<PathBuf> { files(dir).into_iter().filter(|p| std::fs::read(p).is_ok_and(|b| contains(&b, value))).collect() }

// ------------------------------------------------------------------ the wire tap

/// A stream that records every byte read and written.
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

/// The controller's view: signed-doc copies, `[[secrets]]`, stored values.
struct Ctl {
    roster: Roster,
    placement: Placement,
    policy: FleetPolicy,
    decls: BTreeMap<String, Vec<SecretDecl>>,
    values: BTreeMap<(String, String), String>,
    /// Answer nothing (timeout case).
    mute: bool,
    /// Corrupt the ciphertext (tamper case).
    tamper: bool,
}

struct Fleet {
    env: Env,
    fk: FleetKey,
    ctl: Arc<Mutex<Ctl>>,
    /// Every `mmux.secret.get` the relay saw.
    seen: Arc<Mutex<Vec<BusMsg>>>,
    wire: Arc<Mutex<Vec<u8>>>,
    relay: Option<tokio::task::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    policy_v: AtomicUsize,
}

const NODE: &str = "n1";

fn consent(app: &str, grants: &[(&str, Grant)]) -> Consent {
    let mut g: BTreeMap<String, std::collections::BTreeSet<Grant>> = BTreeMap::new();
    for (n, gr) in grants {
        g.entry(n.to_string()).or_default().insert(gr.clone());
    }
    Consent { app: app.into(), version: "1".into(), grants: g, ..Default::default() }
}

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true } }

/// demo: server on `server_on`, worker on n2; other: server on n1.
fn placement(server_on: &str) -> Placement {
    let app = |roles: Vec<(&str, RolePlacement)>| AppPlacement { bundle: "t".into(), roles: roles.into_iter().map(|(r, p)| (r.to_owned(), p)).collect(), ..Default::default() };
    Placement { frozen_ms: 0, apps: [("demo".to_owned(), app(vec![("server", rp(&[server_on])), ("worker", rp(&["n2", NODE]))])), ("other".to_owned(), app(vec![("server", rp(&[NODE]))]))].into() }
}

fn db(persist: bool) -> SecretDecl { SecretDecl { name: "DB".into(), roles: vec!["server".into()], persist } }

impl Fleet {
    /// Daemon n1 enrolled; roster (n1, n2, mac control), placement, a Policy
    /// whose consent is `policy`; the controller holds `value` for demo/DB.
    async fn start(policy: FleetPolicy, value: &str, persist: bool) -> Fleet {
        logs();
        let env = start().await;
        let fk = FleetKey::generate().unwrap();
        let mut c = env.client().await;
        let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() }).await;
        let other = MachineKey::generate().unwrap();
        let mach = |k: &str, control: bool| Machine { sign_pub: k.to_owned(), control, ..Default::default() };
        let roster = Roster { fleet: fk.public().0.clone(), machines: [(NODE.to_owned(), mach(&id.sign_pub, false)), ("n2".to_owned(), mach(&other.public().0, false)), ("mac".to_owned(), mach(&other.public().0, true))].into() };
        let placement = placement(NODE);
        let docs = vec![sign_doc(DocKind::Roster, 1, &roster, &fk, 1).unwrap().into(), sign_doc(DocKind::Placement, 1, &placement, &fk, 1).unwrap().into(), sign_doc(DocKind::Policy, 1, &policy, &fk, 1).unwrap().into()];
        let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs }).await;
        assert!(r.docs.iter().all(|d| d.changed && d.error.is_none()), "{r:?}");
        let ctl = Ctl {
            roster,
            placement,
            policy,
            decls: [("demo".to_owned(), vec![db(persist)]), ("other".to_owned(), vec![SecretDecl { name: "API".into(), roles: vec!["server".into()], persist: false }])].into(),
            values: [(("demo".to_owned(), "DB".to_owned()), value.to_owned()), (("other".to_owned(), "API".to_owned()), format!("{value}-other"))].into(),
            mute: false,
            tamper: false,
        };
        let mut f = Fleet { env, fk, ctl: Arc::new(Mutex::new(ctl)), seen: Default::default(), wire: Default::default(), relay: None, stop: Default::default(), policy_v: AtomicUsize::new(1) };
        f.attach().await;
        f
    }

    /// The fake relay (node n1 on fabric default) with the controller's
    /// `mmux.secret.get` handler, on a tapped connection.
    async fn attach(&mut self) {
        let io = tokio::net::UnixStream::connect(&self.env.sock).await.unwrap();
        let mut r = TestClient::new(Tap { inner: io, wire: self.wire.clone() });
        r.hello().await.unwrap();
        r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), ..Default::default() }).await;
        let (ctl, seen, stop) = (self.ctl.clone(), self.seen.clone(), self.stop.clone());
        self.relay = Some(tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                r.wait_until(Duration::from_millis(100), |c| !c.events.is_empty()).await;
                while let Some(e) = r.events.pop_front() {
                    let Ok(msg) = e.decode::<t::BusOutbound>() else { continue };
                    if msg.topic != "mmux.secret.get" {
                        continue;
                    }
                    seen.lock().unwrap().push(msg.clone());
                    let reply = answer(&ctl.lock().unwrap(), &msg);
                    let Some(reply) = reply else { continue };
                    let (ok, err) = match reply {
                        Ok(v) => (Some(v), None),
                        Err(e) => (None, Some(e)),
                    };
                    r.ok::<m::BusReply>(&BusReplyParams { id: msg.id.clone(), ok, err }).await;
                }
            }
        }));
    }

    /// Drop the relay: the control node is unreachable.
    async fn detach(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.relay.take() {
            let _ = h.await;
        }
        let d = self.env.daemon.clone();
        let end = Instant::now() + T;
        while d.bus.relay_conn().is_some() && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Push a new Policy (to the daemon and the controller's copy).
    async fn set_policy(&self, policy: FleetPolicy) {
        let v = self.policy_v.fetch_add(1, Ordering::SeqCst) as u64 + 1;
        let mut c = self.env.client().await;
        let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![sign_doc(DocKind::Policy, v, &policy, &self.fk, v).unwrap().into()] }).await;
        assert!(r.docs[0].changed, "{r:?}");
        self.ctl.lock().unwrap().policy = policy;
    }

    fn socket(&self, app: &str, role: &str) -> AppSocket {
        let ident = AppIdent { app: app.into(), role: role.into(), node: NODE.into(), version: "abcd1234".into(), config: json!({}), ..Default::default() };
        AppSocket::bind(Arc::downgrade(&self.env.daemon), ident, &self.env.daemon.apps.socket_path(app, role)).unwrap()
    }

    fn requests(&self) -> usize { self.seen.lock().unwrap().len() }

    fn wire_has(&self, v: &str) -> bool { contains(&self.wire.lock().unwrap(), v) }
}

/// The controller handler (= `mmux_fleetctl::secrets::handle_secret_get`):
/// the request must be signed by `from`'s roster key, then
/// roster → consent → role per placement → seal to the requester's epk.
fn answer(ctl: &Ctl, msg: &BusMsg) -> Option<Result<mmux_proto::Value, RpcError>> {
    if ctl.mute {
        return None;
    }
    assert_eq!(msg.to.as_deref(), Some("mac"));
    assert!(msg.app.is_empty(), "a daemon request, not an app message");
    assert_eq!(verify_msg(msg, &ctl.roster), Ok(()), "mmux.secret.get must be signed by the requesting machine");
    let p: SecretGetParams = serde_json::from_value(mp_to_json(&msg.data)).unwrap();
    let docs = SecretDocs { roster: &ctl.roster, placement: &ctl.placement, policy: &ctl.policy };
    let decls = ctl.decls.get(&p.app).cloned().unwrap_or_default();
    let decl = decls.iter().find(|d| d.name == p.name);
    if let Err(e) = seal::authorize(&docs, decl, &msg.from, &p) {
        return Some(Err(e));
    }
    let Some(v) = ctl.values.get(&(p.app.clone(), p.name.clone())) else { return Some(Err(RpcError::new(ErrorCode::NotFound, "no value"))) };
    let mut sealed = seal::seal(&p.epk, seal::aad(&p.app, &msg.from, &p.name).as_bytes(), v.as_bytes()).unwrap();
    if ctl.tamper {
        sealed.ct = format!("A{}", &sealed.ct[1..]);
    }
    let reply = SecretGetReply { sealed, persist: decl.is_some_and(|d| d.persist) };
    Some(Ok(json_to_mp(&serde_json::to_value(reply).unwrap())))
}

fn grants(app: &str, g: &[Grant]) -> FleetPolicy {
    let c = consent(app, &g.iter().map(|g| (NODE, g.clone())).collect::<Vec<_>>());
    FleetPolicy { rules: vec![], consent: [(app.to_owned(), c)].into() }
}

fn secret_db() -> Grant { Grant::Secrets("DB".into()) }

/// `secret.get{name}` (+ extra params) through the app socket.
async fn get(s: &AppSocket, name: &str, extra: serde_json::Value) -> Result<String, mmux_app_sdk::AppError> {
    let p = s.path().to_owned();
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        let c = Client::connect(&p).unwrap();
        let mut params = json!({"name": name});
        if let serde_json::Value::Object(x) = extra {
            params.as_object_mut().unwrap().extend(x);
        }
        c.call_timeout("secret.get", params, T).map(|v| v["value"].as_str().unwrap().to_owned())
    })
    .await
    .unwrap()
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn service_gets_the_value_sealed_on_the_wire_and_never_on_disk() {
    const V: &str = "pg-Xk3v9-wire-secret";
    let f = Fleet::start(grants("demo", &[secret_db()]), V, false).await;
    let server = f.socket("demo", "server");
    assert_eq!(get(&server, "DB", json!({})).await.unwrap(), V);
    assert_eq!(f.requests(), 1);
    let first = f.seen.lock().unwrap()[0].clone();
    let p: SecretGetParams = serde_json::from_value(mp_to_json(&first.data)).unwrap();
    assert_eq!((p.app.as_str(), p.role.as_str(), p.name.as_str(), first.from.as_str()), ("demo", "server", "DB", NODE));
    assert!(first.sig.starts_with("ed25519:"), "signed: {}", first.sig);

    // memory only: the next call asks again, with a fresh key
    assert_eq!(get(&server, "DB", json!({})).await.unwrap(), V);
    assert_eq!(f.requests(), 2, "no cache across calls");
    let second: SecretGetParams = serde_json::from_value(mp_to_json(&f.seen.lock().unwrap()[1].data)).unwrap();
    assert_ne!(p.epk, second.epk, "one ephemeral key per request");
    assert_eq!(f.env.daemon.apps.secrets.requests(), 2);

    // every byte between the daemon and the relay, both ways
    assert!(f.wire_has("mmux.secret.get") && f.wire_has(&p.epk), "the tap saw the request");
    assert!(!f.wire_has(V), "the plaintext crossed the wire");
    // find <tmp> -type f: state dir, sockets dir, home — no plaintext anywhere
    assert!(files(f.env.dir.path()).iter().any(|p| p.ends_with("policy.signed")), "the scan reaches the state dir");
    assert_eq!(files_with(f.env.dir.path(), V), Vec::<PathBuf>::new());
    assert!(!persisted(&f, "demo", "DB").exists());
    assert_not_logged(V);
}

fn persisted(f: &Fleet, app: &str, name: &str) -> PathBuf { f.env.daemon.apps.state_dir().join(app).join("secrets").join(name) }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_without_the_grant_gets_grant_missing_and_asks_nobody() {
    const V: &str = "pg-Nn42-nogrant-secret";
    // a grant for another secret does not cover DB; nor does a grant on another node
    let mut policy = grants("demo", &[Grant::Secrets("API".into())]);
    policy.consent.get_mut("demo").unwrap().grants.entry("n2".into()).or_default().insert(secret_db());
    let f = Fleet::start(policy, V, false).await;
    let server = f.socket("demo", "server");
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    // a granted-then-revoked secret
    let mut revoked = grants("demo", &[secret_db()]);
    revoked.consent.get_mut("demo").unwrap().revoked.insert((NODE.into(), secret_db()));
    f.set_policy(revoked).await;
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    // bad names are refused before anything is asked
    let e = get(&server, "../DB", json!({})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::PermissionDenied, "{e}");
    assert_eq!(f.requests(), 0, "nothing reached the control node");
    assert_eq!(files_with(f.env.dir.path(), V), Vec::<PathBuf>::new());
    assert_not_logged(V);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn granted_but_not_hosting_the_role_is_denied() {
    const V: &str = "pg-Rr77-role-secret";
    let f = Fleet::start(grants("demo", &[secret_db()]), V, false).await;
    // the consent grants DB on n1, but n1 hosts demo/worker only (server moved to n2)
    f.ctl.lock().unwrap().placement = placement("n2");
    let worker = f.socket("demo", "worker");
    let e = get(&worker, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("denied")), "{e}");
    assert!(!e.message.contains(V));
    assert_eq!(f.requests(), 1, "the controller decided");
    // with n1 hosting the server again, a worker instance there still is not the server
    f.ctl.lock().unwrap().placement = placement(NODE);
    let e = get(&worker, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("denied")), "{e}");
    let server = f.socket("demo", "server");
    assert_eq!(get(&server, "DB", json!({})).await.unwrap(), V);
    assert!(!f.wire_has(V));
    assert_not_logged(V);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_app_never_gets_this_apps_secret() {
    const V: &str = "pg-Cc19-crossapp-secret";
    // `other` is consented secrets:DB on n1 (its own name), demo's DB is not its secret
    let mut policy = grants("demo", &[secret_db()]);
    policy.consent.insert("other".into(), consent("other", &[(NODE, secret_db()), (NODE, Grant::Secrets("API".into()))]));
    let f = Fleet::start(policy, V, false).await;
    let other = f.socket("other", "server");
    // the app comes from the socket identity: params cannot name demo
    let e = get(&other, "DB", json!({"app": "demo", "role": "server"})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("denied")), "other declares no DB: {e}");
    let asked: SecretGetParams = serde_json::from_value(mp_to_json(&f.seen.lock().unwrap()[0].data)).unwrap();
    assert_eq!(asked.app, "other", "the daemon stamps the app");
    // other's own secret works and is its own value
    assert_eq!(get(&other, "API", json!({})).await.unwrap(), format!("{V}-other"));
    // demo's grant does not let other read demo's value through the wire either
    assert!(!f.wire_has(V));
    // a second app without any consent
    let third = f.socket("third", "server");
    let e = get(&third, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    assert_eq!(f.requests(), 2);
    assert_eq!(files_with(f.env.dir.path(), V), Vec::<PathBuf>::new());
    assert_not_logged(V);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persist_writes_a_0600_file_served_while_the_control_node_is_away() {
    const V: &str = "pg-Pp55-persist-secret";
    let mut f = Fleet::start(grants("demo", &[secret_db()]), V, true).await;
    let server = f.socket("demo", "server");
    assert_eq!(get(&server, "DB", json!({})).await.unwrap(), V);
    let p = persisted(&f, "demo", "DB");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&p), 0o600);
    assert_eq!(mode(p.parent().unwrap()), 0o700);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), V);
    assert_eq!(files_with(f.env.dir.path(), V), vec![p.clone()], "the persisted file is the only copy on disk");
    assert!(!f.wire_has(V), "persisted or not, the wire carries only the sealed value");

    // the control node goes away: served from the file
    f.detach().await;
    assert_eq!(get(&server, "DB", json!({})).await.unwrap(), V);
    assert_eq!(f.requests(), 1, "served locally");

    // a file someone made world-readable is not trusted
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::RelayDown, "not served from a 0644 file; the control node is away: {e}");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();

    // revoking the grant removes the persisted copy at the doc change and refuses at once
    let mut revoked = grants("demo", &[secret_db()]);
    revoked.consent.get_mut("demo").unwrap().revoked.insert((NODE.into(), secret_db()));
    f.set_policy(revoked).await;
    assert!(!p.exists(), "revocation removed the persisted secret");
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    assert_eq!(files_with(f.env.dir.path(), V), Vec::<PathBuf>::new());
    assert_not_logged(V);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_silent_or_tampering_control_node_yields_errors_not_values() {
    const V: &str = "pg-Uu03-failure-secret";
    let mut f = Fleet::start(grants("demo", &[secret_db()]), V, false).await;
    let server = f.socket("demo", "server");
    // tampered ciphertext: the daemon refuses to open it
    f.ctl.lock().unwrap().tamper = true;
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::Internal, "{e}");
    assert!(!e.message.contains(V));
    f.ctl.lock().unwrap().tamper = false;
    // no answer within 10 s: Timeout
    f.ctl.lock().unwrap().mute = true;
    let t0 = Instant::now();
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::Timeout, "{e}");
    let took = t0.elapsed();
    assert!(took >= Duration::from_millis(9_500) && took < Duration::from_secs(14), "10 s timeout, took {took:?}");
    // no relay at all: RelayDown
    f.detach().await;
    let e = get(&server, "DB", json!({})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::RelayDown, "{e}");
    assert_eq!(files_with(f.env.dir.path(), V), Vec::<PathBuf>::new());
    assert!(!f.wire_has(V));
    assert_not_logged(V);
    let _ = std::io::stderr().flush();
}
