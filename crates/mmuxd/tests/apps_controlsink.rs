//! f45 control sink (harness/apps/CONTRACTS.md §7.2 topics, §6.7, §13): the
//! daemon's management methods as `mmux.*` bus requests, answered by the same
//! handlers as the local methods, for the roster's control node only.
//!
//! ```text
//!  test client ── app.status (local) ─────────────────────────► Daemon::apps_call
//!  relay conn  ── bus.deliver mmux.app.status from ctl ─► ControlSink ─► Daemon::apps_call
//!                 from beta / an app message ─► PermissionDenied denied
//!                 mmux.fleet.enroll ─► no handler; the pin stays
//! ```

mod common;

use std::time::Duration;

use common::*;
use mmux_fleet::{signed::sign_doc, DocKind, FleetKey, Machine, MachineKey, Roster, Service};
use mmux_proto::{
    error::ErrorCode,
    fleet::{self, m as fm, reason, topics, AppLogsParams, AppRunParams, AppStatusParams, AppTargetParams, FleetEnrollParams, FleetPushParams, InstanceState, MachineIdentity, NetPathParams},
    methods::{m, Empty, Method},
    relay::{BusDeliverParams, BusKind, BusMsg, RelayAttachParams},
    value::{from_value, to_value, Value},
    RpcError,
};
use mmuxd::{
    apps::{controlsink::SINK_TOPICS, supervisor::InstanceSpec},
    testclient::TestClient,
};

const NODE: &str = "alpha";

/// A roster with this node, a control node `ctl` and a worker `beta`.
fn roster(fk: &FleetKey, me: &MachineIdentity) -> Roster {
    let m = |k: String, control: bool| Machine { sign_pub: k, control, ..Default::default() };
    let key = || MachineKey::generate().unwrap().public().0;
    Roster { fleet: fk.public().0.clone(), machines: [(NODE.to_owned(), m(me.sign_pub.clone(), false)), ("ctl".to_owned(), m(key(), true)), ("beta".to_owned(), m(key(), false))].into() }
}

fn msg(from: &str, topic: &str, data: Value) -> BusMsg {
    BusMsg { id: ulid::Ulid::new().to_string(), topic: topic.into(), kind: BusKind::Request, from: from.into(), to: Some(NODE.into()), data, sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() }
}

/// `Ok(raw reply)` or `Err((code, reason, message))`: what a caller sees.
type Outcome = Result<Value, (ErrorCode, Option<String>, String)>;

fn outcome(r: Result<Value, RpcError>) -> Outcome { r.map_err(|e| (e.code, fleet::reason_of(&e).map(str::to_owned), e.message.clone())) }

/// Deliver `msg` through the attached relay connection.
async fn over_bus(relay: &mut TestClient, m: BusMsg) -> Outcome {
    outcome(relay.call::<m::BusDeliver>(&BusDeliverParams { msg: m }).await.unwrap().map(|r| r.reply.unwrap_or(Value::Nil)))
}

/// Method `M` locally (test client) and as `mmux.<method>` from `from` over the bus.
async fn both<M: Method>(c: &mut TestClient, relay: &mut TestClient, from: &str, p: &M::Params) -> (Outcome, Outcome) {
    let data = to_value(p).unwrap();
    let local = outcome(c.call_raw(M::NAME, data.clone()).await.unwrap());
    let bus = over_bus(relay, msg(from, &topics::for_method(M::NAME), data)).await;
    (local, bus)
}

async fn wait(mut f: impl AsyncFnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

fn assert_denied(o: &Outcome, topic: &str, who: &str) {
    let Err((code, why, text)) = o else { panic!("{topic} from {who}: answered {o:?}") };
    assert_eq!((*code, why.as_deref()), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{topic} from {who}: {text}");
    assert!(text.contains(topic) && text.contains(who), "{topic} from {who}: names topic and caller: {text}");
}

async fn status(c: &mut TestClient) -> fleet::InstanceStatus { c.ok::<fm::AppStatus>(&AppStatusParams { app: Some("demo".into()) }).await.instances.remove(0) }

/// Each of the 8 topics from the control node answers what the local method
/// answers; restart/stop/start over the bus act like the local ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_node_gets_the_local_answers() {
    let env = start().await;
    let mut c = env.client().await;
    let d = env.daemon.clone();
    let fk = FleetKey::generate().unwrap();
    let me = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() }).await;
    let mut relay = env.client().await;
    let _ = relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), fabric: String::new() }).await;
    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me), &fk, 1).unwrap();
    c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![ro.into()] }).await;

    let spec = InstanceSpec {
        app: "demo".into(),
        role: "server".into(),
        version: "abcd1234".into(),
        dir: env.dir.path().to_owned(),
        service: Service { exec: sh("echo hello-from-demo; exec sleep 30"), ..Default::default() },
        socket: d.apps.socket_path("demo", "server"),
        state_dir: d.apps.instance_state_dir("demo"),
        ..Default::default()
    };
    d.apps.supervisor.ensure(spec).await.unwrap();
    let lp = AppLogsParams { app: "demo".into(), role: "server".into(), ..Default::default() };
    assert!(wait(async || c.ok::<fm::AppLogs>(&lp).await.lines.iter().any(|l| l.text.contains("hello-from-demo"))).await, "service logged");

    // read-only topics: same raw answer (or the same error) on identical state
    let target = AppTargetParams { app: "demo".into(), role: Some("server".into()) };
    let (l, b) = both::<fm::AppStatus>(&mut c, &mut relay, "ctl", &AppStatusParams { app: Some("demo".into()) }).await;
    assert!(l.is_ok() && l == b, "app.status {l:?} vs {b:?}");
    let (l, b) = both::<fm::AppStatus>(&mut c, &mut relay, "ctl", &AppStatusParams::default()).await;
    assert!(l.is_ok() && l == b, "app.status (all) {l:?} vs {b:?}");
    let (l, b) = both::<fm::AppLogs>(&mut c, &mut relay, "ctl", &lp).await;
    assert!(l.is_ok() && l == b, "app.logs {l:?} vs {b:?}");
    let logs: fleet::AppLogsResult = from_value(b.as_ref().unwrap()).unwrap();
    assert!(logs.lines.iter().any(|l| l.text.contains("hello-from-demo")), "logs over the bus carry the lines");
    let (l, b) = both::<fm::AppLogs>(&mut c, &mut relay, "ctl", &AppLogsParams { app: "nope".into(), role: "x".into(), ..Default::default() }).await;
    assert!(matches!(&l, Err((ErrorCode::NotFound, Some(r), _)) if r == reason::NO_INSTANCE) && l == b, "same error: {l:?} vs {b:?}");
    let (l, b) = both::<fm::NetStatus>(&mut c, &mut relay, "ctl", &Empty {}).await;
    assert!(l.is_ok() && l == b, "net.status {l:?} vs {b:?}");
    for to in ["beta", "role:demo/server"] {
        let (l, b) = both::<fm::NetPath>(&mut c, &mut relay, "ctl", &NetPathParams { from: None, to: to.into() }).await;
        // a measured round trip may differ between two calls; everything else may not
        let strip = |o: Outcome| o.map(|v| from_value::<fleet::NetPath>(&v).map(|p| (p.hops, p.ms.is_some())).unwrap());
        assert_eq!(strip(l), strip(b), "net.path {to}");
    }
    let (l, b) = both::<fm::FleetIdentity>(&mut c, &mut relay, "ctl", &Empty {}).await;
    assert!(l.is_ok() && l == b, "fleet.identity {l:?} vs {b:?}");
    // a bare request (data nil) is the same as `{}`
    assert_eq!(over_bus(&mut relay, msg("ctl", topics::FLEET_IDENTITY, Value::Nil)).await, l);

    // restart over the bus: restarts +1, same `{}` as the local method
    let before = status(&mut c).await;
    let (pid0, n0) = (before.pid, before.restarts);
    let b = over_bus(&mut relay, msg("ctl", topics::APP_RESTART, to_value(&target).unwrap())).await;
    let l = outcome(c.call_raw(fm::AppRestart::NAME, to_value(&target).unwrap()).await.unwrap());
    assert!(b.is_ok() && b == l, "app.restart {b:?} vs {l:?}");
    assert!(wait(async || { let s = status(&mut c).await; s.restarts == n0 + 2 && s.state == InstanceState::Running && s.pid != pid0 }).await, "two restarts (bus, local): {:?}", status(&mut c).await);

    // stop / start over the bus
    let b = over_bus(&mut relay, msg("ctl", topics::APP_STOP, to_value(&target).unwrap())).await;
    assert_eq!(b, outcome(Ok(to_value(&Empty {}).unwrap())), "app.stop");
    assert_eq!(status(&mut c).await.state, InstanceState::Stopped);
    let l = outcome(c.call_raw(fm::AppStop::NAME, to_value(&target).unwrap()).await.unwrap());
    assert_eq!(l, b, "local app.stop answers the same");
    let b = over_bus(&mut relay, msg("ctl", topics::APP_START, to_value(&target).unwrap())).await;
    let l = outcome(c.call_raw(fm::AppStart::NAME, to_value(&target).unwrap()).await.unwrap());
    assert!(b.is_ok() && b == l, "app.start {b:?} vs {l:?}");
    // bad params: the decoder's error, both ways
    let bad = Value::Map(vec![(Value::from("app"), Value::from(7))]);
    let l = outcome(c.call_raw(fm::AppRestart::NAME, bad.clone()).await.unwrap());
    let b = over_bus(&mut relay, msg("ctl", topics::APP_RESTART, bad)).await;
    assert!(matches!(l, Err((ErrorCode::InvalidParams, ..))) && l == b, "bad params {l:?} vs {b:?}");
    d.apps.supervisor.stop("demo", "server").await.unwrap();
}

/// A non-control roster node is refused every topic but identity; strangers
/// and app messages (even from the control node) are refused all of them.
/// `mmux.fleet.enroll` is never served: refused, pin unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_control_node_and_never_apps_or_enroll() {
    let env = start().await;
    let mut c = env.client().await;
    let fk = FleetKey::generate().unwrap();
    let me = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() }).await;
    let mut relay = env.client().await;
    let _ = relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), fabric: String::new() }).await;

    // no roster yet: only `mac` (as bundles), so ctl is refused
    assert_denied(&over_bus(&mut relay, msg("ctl", topics::APP_STATUS, Value::Nil)).await, topics::APP_STATUS, "ctl");

    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me), &fk, 1).unwrap();
    c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![ro.into()] }).await;
    let data = |t: &str| match t {
        topics::APP_LOGS => to_value(&AppLogsParams { app: "demo".into(), role: "server".into(), ..Default::default() }).unwrap(),
        topics::APP_RESTART | topics::APP_START | topics::APP_STOP => to_value(&AppTargetParams { app: "demo".into(), role: None }).unwrap(),
        topics::NET_PATH => to_value(&NetPathParams { from: None, to: "beta".into() }).unwrap(),
        topics::APP_RUN => to_value(&AppRunParams { app: "demo".into(), role: "nightly".into() }).unwrap(), // scheduled jobs: fire now
        _ => Value::Map(vec![]),
    };
    assert_eq!(SINK_TOPICS.len(), 13); // + mmux.logs.read|level|bundle (docs/logging.md §8)
    for t in SINK_TOPICS {
        let beta = over_bus(&mut relay, msg("beta", t, data(t))).await;
        if t == topics::FLEET_IDENTITY {
            let id: MachineIdentity = from_value(beta.as_ref().expect("identity answers any roster node")).unwrap();
            assert_eq!((id.node.as_str(), id.sign_pub.as_str()), (NODE, me.sign_pub.as_str()));
        } else {
            assert_denied(&beta, t, "beta");
        }
        assert_denied(&over_bus(&mut relay, msg("stranger", t, data(t))).await, t, "stranger");
        let mut app = msg("ctl", t, data(t));
        app.app = "demo".into();
        assert_denied(&over_bus(&mut relay, app).await, t, "demo");
        assert!(over_bus(&mut relay, msg("ctl", t, data(t))).await.is_ok_or_not_denied(), "{t} from ctl is not a permission error");
    }

    // fleet.enroll over the bus: refused (no handler), even from the control node, and the pin stays
    let pin = env.daemon.apps.fleetdocs.pinned();
    let other = FleetKey::generate().unwrap();
    let e = over_bus(&mut relay, msg("ctl", topics::FLEET_ENROLL, to_value(&FleetEnrollParams { node: "evil".into(), fleet_pub: other.public().0.clone() }).unwrap())).await;
    assert!(matches!(&e, Err((ErrorCode::NotFound, ..))), "enroll over the bus: no handler: {e:?}");
    assert_eq!(env.daemon.apps.fleetdocs.pinned(), pin, "pinned fleet key unchanged");
    assert_eq!(env.daemon.apps.fleetdocs.pinned().map(|k| k.0), Some(fk.public().0.clone()));
    let id = c.ok::<fm::FleetIdentity>(&Empty {}).await;
    assert_eq!((id.node, id.sign_pub), (NODE.to_owned(), me.sign_pub.clone()));
}

trait NotDenied {
    fn is_ok_or_not_denied(&self) -> bool;
}

impl NotDenied for Outcome {
    fn is_ok_or_not_denied(&self) -> bool { !matches!(self, Err((ErrorCode::PermissionDenied, ..))) }
}
