//! Issue #19: signed bus messages addressed to `mac` reach the Mac's daemon
//! while it holds a roster. The relay verifies the message as received,
//! routes `mac` to its local node, and delivers `to` exactly as signed; the
//! Mac's daemon verifies again (relay-mac fabric, roster held) and takes
//! `to: "mac"` as itself.
//!
//! ```text
//!  n1 mmuxd (app demo/server) ══ Relay("mac", StaticNodes: local = studio, n1) ══ studio mmuxd (control)
//!     app.signal("mac", demo.changed) ──────────────────────────────────────────► bus.listen (a panel)
//!     bus.publish agent.state to mac ─────────────────────────────────────────────► bus.listen
//!     remote.call{node: "mac", app.status} ── mmux.call ──────────────────────────► RemoteSink ─► {node: studio}
//!     tampered after signing ──► refused bad_signature (relay, and studio's own check)
//! ```
//!
//! cargo +1.95.0 nextest run -p mmuxd --test bus_to_mac

mod common;

use std::{path::Path, sync::Arc, time::Duration};

use common::{start, Env, T};
use mmux_app_sdk::client::Client;
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, AppPlacement, DocKind, End, FleetKey, FleetPolicy, FleetRule, Machine, MachineKey, Placement, RolePlacement, Roster};
use mmux_plugin_host::convert::json_to_mp;
use mmux_proto::{
    error::RpcError,
    events::t,
    fleet::{m as fm, reason, reason_of, FleetEnrollParams, FleetPushParams, MachineIdentity},
    methods::m,
    relay::{BusDeliverParams, BusKind, BusListenParams, BusMsg, BusPublishParams, RelayAttachParams},
    value::Value,
};
use mmux_relay::{FleetDocs, Nodes, Relay, RelayConfig, RelayEvent, StaticNodes};
use mmuxd::{
    apps::appsock::{AppIdent, AppSocket},
    bus::MsgSigner,
    testclient::TestClient,
};
use serde_json::{json, Value as Json};

const APP: &str = "demo";

// ------------------------------------------------------------------ the fleet

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true } }

/// demo: server on n1, host on studio (so `app.status` on studio is the app's own).
fn placement() -> Placement {
    let app = AppPlacement { bundle: "t".into(), roles: [("server".to_owned(), rp(&["n1"])), ("host".to_owned(), rp(&["studio"]))].into(), ..Default::default() };
    Placement { frozen_ms: 0, apps: [(APP.to_owned(), app)].into() }
}

/// The built-ins plus demo's `[talk] "server -> mac" = ["topic:demo.*"]`.
fn policy() -> FleetPolicy {
    let mut rules = mmux_fleet::talk::builtin_rules(true);
    rules.push(FleetRule { app: Some(APP.into()), from: End::Role { app: APP.into(), role: "server".into() }, to: End::Mac, caps: vec!["demo.*".into()], text: "demo: server -> mac topic:demo.*".into() });
    FleetPolicy { rules, ..Default::default() }
}

fn machine(k: &str, control: bool) -> Machine { Machine { sign_pub: k.to_owned(), control, ..Default::default() } }

async fn enroll(e: &Env, node: &str, fk: &FleetKey) -> MachineIdentity { e.client().await.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: node.into(), fleet_pub: fk.public().0.clone() }).await }

fn signed<T: serde::Serialize>(kind: DocKind, v: u64, doc: &T, fk: &FleetKey) -> mmux_proto::fleet::SignedDocWire { sign_doc(kind, v, doc, fk, v).unwrap().into() }

async fn push(e: &Env, docs: Vec<mmux_proto::fleet::SignedDocWire>) {
    let r = e.client().await.ok::<fm::FleetPush>(&FleetPushParams { docs }).await;
    assert!(r.docs.iter().all(|d| d.changed && d.error.is_none()), "{r:?}");
}

/// A daemon's machine key (made at enrollment).
fn machine_key(e: &Env) -> MachineKey { MachineKey::load_or_create(&e.dir.path().join("state/fleet/machine.key")).unwrap() }

async fn host_conn(name: &str, sock: &Path) -> HostConn {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_owned()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("bus-to-mac-relay-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect(name, c, ui, opts).await.unwrap()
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

/// studio (the control node, the relay's local node: what `mac` names) and
/// n1, both enrolled and holding roster + placement + policy v1.
struct Fleet {
    studio: Env,
    n1: Env,
    fk: FleetKey,
    roster: Roster,
}

async fn fleet() -> Fleet {
    let (studio, n1) = (start().await, start().await);
    let fk = FleetKey::generate().unwrap();
    let (si, ni) = (enroll(&studio, "studio", &fk).await, enroll(&n1, "n1", &fk).await);
    let roster = Roster { fleet: fk.public().0.clone(), machines: [("studio".to_owned(), machine(&si.sign_pub, true)), ("n1".to_owned(), machine(&ni.sign_pub, false))].into() };
    for e in [&studio, &n1] {
        push(e, vec![signed(DocKind::Roster, 1, &roster, &fk), signed(DocKind::Placement, 1, &placement(), &fk), signed(DocKind::Policy, 1, &policy(), &fk)]).await;
    }
    Fleet { studio, n1, fk, roster }
}

/// The Mac relay: studio is its local node (`mac`), n1 a relay-mac node.
async fn relay(f: &Fleet) -> (Relay, [HostConn; 2]) {
    let set = StaticNodes::new();
    let conns = [host_conn("studio", &f.studio.sock).await, host_conn("n1", &f.n1.sock).await];
    set.insert("studio", conns[0].clone());
    set.insert("n1", conns[1].clone());
    set.set_local("studio");
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, RelayConfig::default(), "mac");
    relay.set_fleet(FleetDocs { fleet_pub: f.fk.public().0.clone(), roster: Some((1, f.roster.clone())), policy: Some((1, policy())), placement: Some((1, placement())), network: None });
    assert!(wait(|| f.studio.daemon.bus.relay_conn().is_some() && f.n1.daemon.bus.relay_conn().is_some()).await, "both attached");
    assert_eq!(f.studio.daemon.bus.node(), "studio");
    (relay, conns)
}

async fn stop(relay: Relay, conns: [HostConn; 2]) {
    relay.stop().await;
    for c in &conns {
        c.close();
    }
}

/// demo/server's app socket on n1.
fn n1_socket(f: &Fleet) -> AppSocket {
    let ident = AppIdent { app: APP.into(), role: "server".into(), node: "n1".into(), version: "abcd1234".into(), config: json!({}), ..Default::default() };
    AppSocket::bind(Arc::downgrade(&f.n1.daemon), ident, &f.n1.daemon.apps.socket_path(APP, "server")).unwrap()
}

/// One app socket call from a service (blocking SDK client).
async fn sdk(s: &AppSocket, method: &'static str, params: Json) -> Result<Json, mmux_app_sdk::AppError> {
    let p = s.path().to_owned();
    tokio::task::spawn_blocking(move || Client::connect(&p).unwrap().call_timeout(method, params, T)).await.unwrap()
}

/// A listener on `e`'s bus (what a panel's live subscription rides on).
async fn listener(e: &Env, patterns: &[&str]) -> TestClient {
    let mut c = e.client().await;
    c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|p| p.to_string()).collect() }).await;
    c
}

/// `bus.deliver` as the attached relay: the handler count, or the refusal's reason.
async fn deliver(r: &mut TestClient, msg: BusMsg) -> Result<u32, Option<String>> { r.call::<m::BusDeliver>(&BusDeliverParams { msg }).await.unwrap().map(|r| r.handlers).map_err(|e: RpcError| reason_of(&e).map(str::to_owned)) }

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

/// Signs with n1's own key, then applies `tamper` to the signed message.
struct Tamper {
    key: MachineKey,
    tamper: fn(&mut BusMsg),
}

impl MsgSigner for Tamper {
    fn sign(&self, msg: &mut BusMsg) {
        mmux_fleet::msgsig::sign_msg(msg, &self.key);
        (self.tamper)(msg);
    }
}

// ------------------------------------------------------------------ tests

/// `app.signal("mac", …)` from a service on n1 and a daemon's `agent.state`
/// to `mac` reach studio's bus listeners through the relay, `to` as signed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signals_to_mac_reach_the_control_node_with_a_roster_held() {
    let f = fleet().await;
    let (relay, conns) = relay(&f).await;
    let mut panel = listener(&f.studio, &["demo.*", "agent.*"]).await;
    let mut ev = relay.events();
    let sock = n1_socket(&f);

    let r = sdk(&sock, "bus.signal", json!({"to": "mac", "topic": "demo.changed", "data": {}})).await.expect("bus.signal");
    let id = r["id"].as_str().unwrap().to_owned();
    let got = |c: &TestClient| inbound(c).into_iter().find(|m| m.topic == "demo.changed");
    assert!(panel.wait_until(T, |c| got(c).is_some()).await, "studio's panel got nothing; refused by studio? (bad_signature)");
    let msg = got(&panel).unwrap();
    assert_eq!((msg.id.as_str(), msg.from.as_str(), msg.app.as_str(), msg.to.as_deref()), (id.as_str(), "n1", APP, Some("mac")), "delivered as signed: {msg:?}");
    let routed = tokio::time::timeout(T, async {
        loop {
            match ev.recv().await {
                Ok(RelayEvent::Routed { id: rid, to, ok, error, .. }) if rid == id => return (to, ok, error),
                Ok(_) => {}
                Err(e) => panic!("relay events: {e}"),
            }
        }
    })
    .await
    .expect("a routed event");
    assert_eq!(routed, ("studio".to_owned(), true, None), "the relay routed mac to its local node");

    // a daemon's own signal (agent.state, signed by n1's machine key) to mac
    let p = BusPublishParams { topic: "agent.state".into(), kind: BusKind::Signal, to: Some("mac".into()), data: Value::from(1), ..Default::default() };
    f.n1.client().await.ok::<m::BusPublish>(&p).await;
    assert!(panel.wait_until(T, |c| inbound(c).iter().any(|m| m.topic == "agent.state" && m.from == "n1")).await, "agent.state to mac: {:?}", inbound(&panel));

    drop(sock);
    stop(relay, conns).await;
}

/// `remote.call{node: "mac"}` (what `app.commands.run` from another machine
/// sends: `mmux.call` to mac) is served by studio's daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mmux_call_to_mac_is_served_by_the_control_node() {
    let f = fleet().await;
    let (relay, conns) = relay(&f).await;
    let sock = n1_socket(&f);

    let st = sdk(&sock, "remote.call", json!({"node": "mac", "method": "app.status", "params": {}})).await.expect("remote.call to mac");
    assert_eq!(st["node"], "studio", "served by the control node: {st}");
    // by its own name as well
    let st = sdk(&sock, "remote.call", json!({"node": "studio", "method": "app.status", "params": {}})).await.expect("remote.call to studio");
    assert_eq!(st["node"], "studio");

    drop(sock);
    stop(relay, conns).await;
}

/// A message changed after signing is still refused: by the relay on the way
/// in, and by studio's own check when handed to it directly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tampered_message_to_mac_is_still_refused() {
    let f = fleet().await;
    let key = machine_key(&f.n1);

    // through the relay: n1 signs, then its payload changes
    let (relay, conns) = relay(&f).await;
    let mut panel = listener(&f.studio, &["demo.*"]).await;
    let mut ev = relay.events();
    f.n1.daemon.bus.set_signer(Arc::new(Tamper { key: key.clone(), tamper: |m| m.data = Value::from("tampered") }));
    let p = BusPublishParams { topic: "demo.changed".into(), kind: BusKind::Request, to: Some("mac".into()), data: Value::from(1), timeout_ms: 10_000, ..Default::default() };
    let e = f.n1.client().await.call::<m::BusPublish>(&p).await.unwrap().expect_err("tampered request refused");
    assert_eq!(reason_of(&e), Some(reason::BAD_SIGNATURE), "{e:?}");
    let denied = tokio::time::timeout(T, async {
        loop {
            if let Ok(RelayEvent::Denied { reason: Some(r), .. }) = ev.recv().await {
                return r;
            }
        }
    })
    .await
    .expect("a denied event");
    assert_eq!(denied, reason::BAD_SIGNATURE);
    stop(relay, conns).await;
    assert!(inbound(&panel).is_empty(), "nothing reached studio: {:?}", inbound(&panel));

    // straight to studio's daemon on its relay-mac attachment (roster held): only the intact one passes
    let mut r = f.studio.client().await;
    r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "studio".into(), ..Default::default() }).await;
    let msg = |tamper: fn(&mut BusMsg)| {
        let mut m = BusMsg { id: ulid::Ulid::new().to_string(), topic: "demo.changed".into(), kind: BusKind::Signal, from: "n1".into(), to: Some("mac".into()), data: json_to_mp(&json!({})), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() };
        mmux_fleet::msgsig::sign_msg(&mut m, &key);
        tamper(&mut m);
        m
    };
    assert_eq!(deliver(&mut r, msg(|_| {})).await, Ok(1), "intact, to as signed");
    // what the relay did before #19: `to` resolved after signing
    assert_eq!(deliver(&mut r, msg(|m| m.to = Some("studio".into()))).await, Err(Some(reason::BAD_SIGNATURE.to_owned())));
    assert_eq!(deliver(&mut r, msg(|m| m.data = json_to_mp(&json!({"x": 1})))).await, Err(Some(reason::BAD_SIGNATURE.to_owned())));
    assert_eq!(deliver(&mut r, msg(|m| m.from = "studio".into())).await, Err(Some(reason::BAD_SIGNATURE.to_owned())));
    assert!(panel.wait_until(T, |c| !inbound(c).is_empty()).await);
    assert_eq!(inbound(&panel).len(), 1, "only the intact copy: {:?}", inbound(&panel));
}
