//! f44 local policy (harness/apps/CONTRACTS.md §6.7, §9.3, §9.5, §13): the
//! signed talk rules on messages the bus delivers on this node, which never
//! reach a hub.
//!
//! ```text
//!  test ── fleet.enroll / fleet.push (signed roster, placement, policy) ──► mmuxd "atlas"
//!  Bus::publish_app (AppOrigin = what the app socket stamps) ─► local path
//!     ├─ role:<app>/<role> hosted here ─► resolve (fenced → Busy placement_frozen)
//!     └─ to = atlas                     ─► policy (signed FleetPolicy; none → denied)
//!                                          └─► Handler sink (counts runs)
//!  the same message through mmux_relay::fleet::{resolve_role, check} ─► same reason + hint
//! ```

mod common;

use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
};

use async_trait::async_trait;
use common::*;
use mmux_fleet::{
    signed::sign_doc,
    talk::{builtin_rules, compile_talk},
    AppManifest, AppPlacement, DocKind, End, FleetKey, FleetPolicy, FleetRule, Machine, MachineKey, Placement, Role, RolePlacement, Roster, SignedDoc,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{m as fm, reason, reason_of, FleetEnrollParams, FleetPushParams, FleetPushResult, MachineIdentity},
    methods::m,
    relay::{BusKind, BusMsg, BusPublishParams},
    value::Value,
};
use mmux_relay::fleet::{self as relay_fleet, FleetDocs, FleetState};
use mmuxd::{
    bus::{AppOrigin, BusSink},
    testclient::TestClient,
    Daemon,
};

const NODE: &str = "atlas";

// ------------------------------------------------------------------ fakes

/// One app's handler on this node: serves and listens on `notes.*`, takes
/// messages for `role:notes/server` or this node's name (as an app instance
/// would, minus the same-app filter: the policy must be what stops a stranger).
struct Handler {
    runs: AtomicU32,
    signals: AtomicU32,
}

impl Handler {
    fn new() -> Arc<Handler> { Arc::new(Handler { runs: AtomicU32::new(0), signals: AtomicU32::new(0) }) }
    fn runs(&self) -> u32 { self.runs.load(Ordering::SeqCst) }
    fn signals(&self) -> u32 { self.signals.load(Ordering::SeqCst) }
}

#[async_trait]
impl BusSink for Handler {
    fn name(&self) -> String { "notes-server".into() }
    fn on(&self) -> Vec<String> { vec!["notes.*".into(), "plain.*".into()] }
    fn serve(&self) -> Vec<String> { vec!["notes.*".into(), "plain.*".into()] }
    fn accepts(&self, msg: &BusMsg) -> bool { matches!(msg.to.as_deref(), Some("role:notes/server") | Some(NODE)) }
    async fn signal(&self, _msg: &BusMsg) { self.signals.fetch_add(1, Ordering::SeqCst); }
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let n = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Value::from(format!("{}#{n}", msg.topic)))
    }
}

fn install(d: &Arc<Daemon>) -> Arc<Handler> {
    let h = Handler::new();
    d.bus.set_node(NODE);
    d.bus.set_sinks("f44-test", vec![h.clone() as Arc<dyn BusSink>]);
    h
}

// ------------------------------------------------------------------ docs

fn role() -> Role { Role::default() }

/// notes: worker -> server notes.*; board: one client role, no talk with notes.
fn notes() -> AppManifest {
    AppManifest {
        name: "notes".into(),
        roles: [("server".to_owned(), role()), ("worker".to_owned(), role())].into(),
        talk: [("worker -> server".to_owned(), vec!["topic:notes.*".to_owned()])].into(),
        ..Default::default()
    }
}

fn board() -> AppManifest {
    AppManifest { name: "board".into(), roles: [("client".to_owned(), role())].into(), talk: [("client -> client".to_owned(), vec!["topic:board.*".to_owned()])].into(), ..Default::default() }
}

/// The fenced app: client -> server notes.* is allowed by its own [talk].
fn frozen() -> AppManifest {
    AppManifest {
        name: "frozen".into(),
        roles: [("server".to_owned(), role()), ("client".to_owned(), role())].into(),
        talk: [("client -> server".to_owned(), vec!["topic:notes.*".to_owned()])].into(),
        ..Default::default()
    }
}

/// Every role of every app on atlas; `frozen/server` committed only if `commit`.
fn placement(commit: bool) -> Placement {
    let rp = |committed| RolePlacement { nodes: vec![NODE.into()], committed, ..Default::default() };
    let app = |roles: &[(&str, bool)]| AppPlacement { roles: roles.iter().map(|(r, c)| ((*r).to_owned(), rp(*c))).collect(), ..Default::default() };
    Placement {
        apps: [
            ("notes".to_owned(), app(&[("server", true), ("worker", true)])),
            ("board".to_owned(), app(&[("client", true)])),
            ("frozen".to_owned(), app(&[("server", commit), ("client", true)])),
        ]
        .into(),
        ..Default::default()
    }
}

/// Built-ins + every app's [talk]; `cross` adds board client -> notes server.
fn policy(cross: bool) -> FleetPolicy {
    let mut rules = builtin_rules(true);
    for m in [notes(), board(), frozen()] {
        rules.extend(compile_talk(&m));
    }
    if cross {
        rules.push(FleetRule {
            app: Some("board".into()),
            from: End::Role { app: "board".into(), role: "client".into() },
            to: End::Role { app: "notes".into(), role: "server".into() },
            caps: vec!["notes.*".into()],
            text: "board: client -> notes/server topic:notes.*".into(),
        });
    }
    FleetPolicy { rules, ..Default::default() }
}

fn roster(fk: &FleetKey, me: &MachineIdentity) -> Roster {
    let m = |k: String, control: bool| Machine { sign_pub: k, control, ..Default::default() };
    Roster { fleet: fk.public().0.clone(), machines: [(NODE.to_owned(), m(me.sign_pub.clone(), false)), ("ctl".to_owned(), m(MachineKey::generate().unwrap().public().0, true))].into() }
}

struct Fleet {
    fk: FleetKey,
    roster: Roster,
}

async fn enroll(c: &mut TestClient, fk: FleetKey) -> Fleet {
    let me: MachineIdentity = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() }).await;
    let roster = roster(&fk, &me);
    Fleet { fk, roster }
}

impl Fleet {
    fn doc<T: serde::Serialize>(&self, kind: DocKind, v: u64, body: &T) -> SignedDoc { sign_doc(kind, v, body, &self.fk, v).unwrap() }

    /// The relay's view of the same docs (what a hub would hold).
    fn relay_state(&self, policy: Option<(u64, FleetPolicy)>, placement: Option<(u64, Placement)>) -> FleetState {
        FleetState::new(FleetDocs { fleet_pub: self.fk.public().0.clone(), roster: Some((1, self.roster.clone())), policy, placement, network: None })
    }
}

async fn push(c: &mut TestClient, docs: &[SignedDoc]) {
    let r: FleetPushResult = c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.iter().map(|d| d.clone().into()).collect() }).await;
    assert!(r.docs.iter().all(|o| o.changed && o.error.is_none()), "push: {r:?}");
}

// ------------------------------------------------------------------ messages

fn origin(app: &str, role: &str) -> AppOrigin { AppOrigin { app: app.into(), role: role.into(), node: NODE.into(), conn: 900 } }

fn request(topic: &str, to: &str) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from(1), timeout_ms: 3_000, ..Default::default() }
}

fn signal(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), to: Some(to.into()), data: Value::from(1), ..Default::default() } }

/// The message a relay would see for `p` from app `app` on atlas.
fn as_msg(app: &str, p: &BusPublishParams) -> BusMsg { BusMsg { id: "x".into(), app: app.into(), topic: p.topic.clone(), kind: p.kind, from: NODE.into(), to: p.to.clone(), ..Default::default() } }

fn data_str(e: &RpcError, key: &str) -> Option<String> {
    match e.data.as_ref()? {
        Value::Map(kv) => kv.iter().find(|(k, _)| k.as_str() == Some(key)).and_then(|(_, v)| v.as_str()).map(str::to_owned),
        _ => None,
    }
}

/// `e` is the relay's denial for the same message on the same docs: same
/// reason, same hint, same shape (PermissionDenied, data {reason, hint}).
fn same_as_relay(e: &RpcError, state: &FleetState, msg: &BusMsg) {
    if relay_fleet::is_role_target(msg) {
        assert_eq!(relay_fleet::resolve_role(state, msg), Ok(vec![NODE.to_owned()]), "the relay resolves it to atlas");
    }
    let d = relay_fleet::check(state, msg, NODE, NODE, false).expect_err("the relay denies it too");
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    assert_eq!(reason_of(e), Some(d.reason.as_str()), "reason as the relay: {e:?}");
    assert_eq!(data_str(e, "hint"), d.hint, "hint as the relay: {e:?}");
}

// ------------------------------------------------------------------ tests

/// Two apps on atlas, no rule between them: denied (app_scope, the relay's
/// reason and hint), the handler never runs; a new Policy version with the
/// rule allows it without a restart; a daemon booted on those docs allows it;
/// revoking denies it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_app_follows_the_signed_policy_versions() {
    let env = start().await;
    let h = install(&env.daemon);
    let mut c = env.client().await;
    let f = enroll(&mut c, FleetKey::generate().unwrap()).await;
    push(&mut c, &[f.doc(DocKind::Roster, 1, &f.roster), f.doc(DocKind::Placement, 1, &placement(true)), f.doc(DocKind::Policy, 1, &policy(false))]).await;
    let bus = env.daemon.bus.clone();
    let to_role = request("notes.add", "role:notes/server");
    let to_node = request("notes.add", NODE);
    let v1 = f.relay_state(Some((1, policy(false))), Some((1, placement(true))));

    let e = bus.publish_app(origin("board", "client"), to_role.clone()).await.expect_err("board -> notes without a rule");
    assert_eq!(reason_of(&e), Some(reason::APP_SCOPE), "{e:?}");
    same_as_relay(&e, &v1, &as_msg("board", &to_role));
    let e = bus.publish_app(origin("board", "client"), to_node.clone()).await.expect_err("board -> atlas (own node) without a rule");
    same_as_relay(&e, &v1, &as_msg("board", &to_node));
    let e = bus.publish_app(origin("board", "client"), signal("notes.ping", NODE)).await.expect_err("a signal to the own node is checked too");
    assert_eq!(e.code, ErrorCode::PermissionDenied);
    assert_eq!((h.runs(), h.signals()), (0, 0), "the handler never ran");

    // add the rule: a new Policy version, no restart
    push(&mut c, &[f.doc(DocKind::Policy, 2, &policy(true))]).await;
    let v2 = f.relay_state(Some((2, policy(true))), Some((1, placement(true))));
    assert_eq!(relay_fleet::check(&v2, &as_msg("board", &to_role), NODE, NODE, false), Ok(()), "the relay allows it at v2");
    let r = bus.publish_app(origin("board", "client"), to_role.clone()).await.expect("allowed at v2");
    assert_eq!((r.reply, h.runs()), (Some(Value::from("notes.add#1")), 1));
    bus.publish_app(origin("board", "client"), to_node.clone()).await.expect("own node allowed at v2");
    assert_eq!(h.runs(), 2);

    // a daemon booting on these docs installs them at bind (not the fail-closed default)
    {
        let mut cfg = config(env.dir.path());
        cfg.socket = env.dir.path().join("run/mmuxd2.sock");
        let d2 = Daemon::new(cfg);
        let h2 = install(&d2);
        let r = d2.bus.publish_app(origin("board", "client"), to_role.clone()).await.expect("v2 held at boot");
        assert_eq!((r.reply, h2.runs()), (Some(Value::from("notes.add#1")), 1));
    }

    // revoke
    push(&mut c, &[f.doc(DocKind::Policy, 3, &policy(false))]).await;
    let e = bus.publish_app(origin("board", "client"), to_role.clone()).await.expect_err("revoked at v3");
    same_as_relay(&e, &f.relay_state(Some((3, policy(false))), Some((1, placement(true)))), &as_msg("board", &to_role));
    assert_eq!(h.runs(), 2, "not run after the revoke");
}

/// Same app, same node: worker -> server is allowed by the app's own [talk]
/// rule; a topic outside it is denied with the relay's [talk] hint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_internal_rule_allows_worker_to_server() {
    let env = start().await;
    let h = install(&env.daemon);
    let mut c = env.client().await;
    let f = enroll(&mut c, FleetKey::generate().unwrap()).await;
    push(&mut c, &[f.doc(DocKind::Roster, 1, &f.roster), f.doc(DocKind::Placement, 1, &placement(true)), f.doc(DocKind::Policy, 1, &policy(false))]).await;
    let bus = env.daemon.bus.clone();

    let r = bus.publish_app(origin("notes", "worker"), request("notes.add", "role:notes/server")).await.expect("worker -> server notes.*");
    assert_eq!((r.reply, h.runs()), (Some(Value::from("notes.add#1")), 1));
    bus.publish_app(origin("notes", "worker"), signal("notes.changed", NODE)).await.expect("signal to own node, same app");

    let p = request("plain.x", "role:notes/server");
    let e = bus.publish_app(origin("notes", "worker"), p.clone()).await.expect_err("topic outside [talk]");
    assert_eq!(reason_of(&e), Some(reason::DENIED));
    assert!(data_str(&e, "hint").is_some_and(|h| h.starts_with("[talk] ")), "{e:?}");
    same_as_relay(&e, &f.relay_state(Some((1, policy(false))), Some((1, placement(true)))), &as_msg("notes", &p));
    assert_eq!(h.runs(), 1);
}

/// A role hosted here but fenced (committed = false): Busy placement_frozen,
/// before the policy (frozen's own [talk] would allow it); committing the
/// placement serves it, no restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fenced_role_hosted_here_is_placement_frozen() {
    let env = start().await;
    let h = install(&env.daemon);
    let mut c = env.client().await;
    let f = enroll(&mut c, FleetKey::generate().unwrap()).await;
    push(&mut c, &[f.doc(DocKind::Roster, 1, &f.roster), f.doc(DocKind::Placement, 1, &placement(false)), f.doc(DocKind::Policy, 1, &policy(false))]).await;
    let bus = env.daemon.bus.clone();
    let p = request("notes.add", "role:frozen/server");
    // the handler takes any role:frozen/server too
    let accepts_frozen = Handler::new();
    struct Frozen(Arc<Handler>);
    #[async_trait]
    impl BusSink for Frozen {
        fn name(&self) -> String { "frozen-server".into() }
        fn on(&self) -> Vec<String> { vec![] }
        fn serve(&self) -> Vec<String> { vec!["notes.*".into()] }
        fn accepts(&self, msg: &BusMsg) -> bool { msg.to.as_deref() == Some("role:frozen/server") }
        async fn signal(&self, _msg: &BusMsg) {}
        async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> { self.0.request(msg).await }
    }
    env.daemon.bus.set_sinks("f44-frozen", vec![Arc::new(Frozen(accepts_frozen.clone())) as Arc<dyn BusSink>]);

    let e = bus.publish_app(origin("frozen", "client"), p.clone()).await.expect_err("fenced");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::Busy, Some(reason::PLACEMENT_FROZEN)), "{e:?}");
    let relay = f.relay_state(Some((1, policy(false))), Some((1, placement(false))));
    assert_eq!(relay_fleet::resolve_role(&relay, &as_msg("frozen", &p)), Err(reason::PLACEMENT_FROZEN), "the relay fences it the same way");
    assert_eq!((accepts_frozen.runs(), h.runs()), (0, 0));

    push(&mut c, &[f.doc(DocKind::Placement, 2, &placement(true))]).await;
    let r = bus.publish_app(origin("frozen", "client"), p).await.expect("committed");
    assert_eq!((r.reply, accepts_frozen.runs()), (Some(Value::from("notes.add#1")), 1));
}

/// No Policy doc (fresh daemon, then enrolled with roster + placement only):
/// every app message on a local path is denied (`denied`, as the relay);
/// plain v1 publishes with no app identity behave as before, also once a
/// deny-everything policy is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_policy_doc_fails_closed_and_v1_is_unchanged() {
    let env = start().await;
    let h = install(&env.daemon);
    let bus = env.daemon.bus.clone();
    let mut c = env.client().await;

    // at boot, no docs at all
    let e = bus.publish_app(origin("notes", "worker"), signal("notes.x", NODE)).await.expect_err("no docs: fail closed");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{e:?}");
    let e = bus.publish_app(origin("notes", "worker"), request("notes.add", NODE)).await.expect_err("no docs: fail closed");
    assert_eq!(reason_of(&e), Some(reason::DENIED));
    assert_eq!((h.runs(), h.signals()), (0, 0));

    let r = plain(&mut c).await;
    assert_eq!(r.reply, Some(Value::from("plain.echo#1")), "v1 request to the own node served");
    assert!(wait(|| h.signals() == 1).await, "v1 signal dispatched");

    // enrolled, roster + placement, still no policy
    let f = enroll(&mut c, FleetKey::generate().unwrap()).await;
    push(&mut c, &[f.doc(DocKind::Roster, 1, &f.roster), f.doc(DocKind::Placement, 1, &placement(true))]).await;
    let p = request("notes.add", "role:notes/server");
    let e = bus.publish_app(origin("notes", "worker"), p.clone()).await.expect_err("no policy doc: a held role is still denied");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{e:?}");
    let d = relay_fleet::check(&f.relay_state(None, Some((1, placement(true)))), &as_msg("notes", &p), NODE, NODE, false).expect_err("relay without policy");
    assert_eq!(reason_of(&e), Some(d.reason.as_str()), "same reason as a relay without a policy doc");
    assert_eq!(h.runs(), 1, "only the v1 request ran");

    // an empty (deny-everything) policy: app denied, v1 untouched
    push(&mut c, &[f.doc(DocKind::Policy, 1, &FleetPolicy::default())]).await;
    assert!(bus.publish_app(origin("notes", "worker"), p).await.is_err());
    let r = plain(&mut c).await;
    assert_eq!(r.reply, Some(Value::from("plain.echo#2")), "v1 unchanged under a deny-all policy");
    assert!(wait(|| h.signals() == 2).await);
}

/// A v1 request + signal to the own node from a plain client (no app identity).
async fn plain(c: &mut TestClient) -> mmux_proto::relay::BusPublishResult {
    let r = c.ok::<m::BusPublish>(&request("plain.echo", NODE)).await;
    let _ = c.ok::<m::BusPublish>(&signal("plain.tick", NODE)).await;
    r
}

async fn wait(f: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + T;
    while std::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    false
}
