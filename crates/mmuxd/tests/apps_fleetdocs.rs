//! f18 fleetdocs (harness/apps/CONTRACTS.md §9.1, §9.2, §6.3, §13): the
//! daemon's trust anchor end to end through the socket.
//!
//! ```text
//!  test (outside every pane) ── fleet.enroll / fleet.push ──► mmuxd ─► pin, machine.key 0600, DocStore
//!  pane process (mmuxd bridge in a pane) ── fleet.enroll / fleet.push ──► PermissionDenied
//!  relay conn ── bus.outbound ◄── signed after enroll, unsigned before
//!             ── bus.deliver ──► RosterVerifier (relay-mac: unsigned ok · ws fabric: must verify)
//!             ── bus.deliver mmux.fleet.* ──► control node only
//! ```

mod common;

use std::{os::unix::fs::PermissionsExt, path::Path};

use common::*;
use mmux_fleet::{
    msgsig::{sign_msg, verify_msg},
    signed::sign_doc,
    AppPlacement, DocKind, FleetKey, FleetPolicy, Machine, MachineKey, Placement, Roster, RolePlacement, SignedDoc,
};
use mmux_proto::{
    error::ErrorCode,
    events::t as et,
    fleet::{self, m as fm, reason, t as ft, FleetDocsResult, FleetEnrollParams, FleetGetParams, FleetPushParams, FleetPushResult, MachineIdentity},
    ids::PaneId,
    methods::{m, Empty, PaneWriteParams},
    relay::{BusDeliverParams, BusKind, BusMsg, BusPublishParams, RelayAttachParams},
    value::{from_value, to_value, Value},
    RpcError,
};
use mmuxd::{
    server,
    testclient::{FifoIo, InPane, TestClient, PANE_RUNNER},
    Daemon,
};

const NODE: &str = "alpha";

fn enroll_p(fk: &FleetKey) -> FleetEnrollParams { FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() } }

async fn enroll<S: IO>(c: &mut TestClient<S>, fk: &FleetKey) -> Result<MachineIdentity, RpcError> { c.call::<fm::FleetEnroll>(&enroll_p(fk)).await.unwrap() }

async fn push<S: IO>(c: &mut TestClient<S>, docs: &[&SignedDoc]) -> Result<FleetPushResult, RpcError> {
    c.call::<fm::FleetPush>(&FleetPushParams { docs: docs.iter().map(|d| (*d).clone().into()).collect() }).await.unwrap()
}

fn mode(p: &Path) -> u32 { std::fs::metadata(p).unwrap().permissions().mode() & 0o777 }

fn denied<T: std::fmt::Debug>(r: Result<T, RpcError>, why: &str) -> RpcError {
    let e = r.expect_err(why);
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{why}: {e:?}");
    e
}

/// A roster with this node (its enrolled key), a control node `ctl` and a worker `beta`.
fn roster(fk: &FleetKey, me: &MachineIdentity, ctl: &MachineKey, beta: &MachineKey) -> Roster {
    let m = |k: String, control: bool| Machine { sign_pub: k, control, ..Default::default() };
    Roster {
        fleet: fk.public().0.clone(),
        machines: [(NODE.to_owned(), m(me.sign_pub.clone(), false)), ("ctl".to_owned(), m(ctl.public().0, true)), ("beta".to_owned(), m(beta.public().0, false))].into(),
    }
}

fn placement(node: &str) -> Placement {
    let mut p = Placement::default();
    p.apps.insert("demo".into(), AppPlacement { roles: [("server".to_owned(), RolePlacement { nodes: vec![node.into()], ..Default::default() })].into(), ..Default::default() });
    p
}

/// A raw client that attaches as the relay of `fabric` (`""` = relay-mac default); this daemon becomes `alpha`.
async fn relay(env: &Env, fabric: &str) -> TestClient {
    let mut r = env.client().await;
    let _ = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), fabric: fabric.into() }).await;
    r
}

fn outbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<et::BusOutbound>().ok()).collect() }

/// Publish a signal from `c` and return what the relay `r` got.
async fn emit(c: &mut TestClient, r: &mut TestClient, topic: &str) -> BusMsg {
    let _ = c.ok::<m::BusPublish>(&BusPublishParams { topic: topic.into(), data: Value::from(1), ..Default::default() }).await;
    assert!(r.wait_until(T, |r| outbound(r).iter().any(|m| m.topic == topic)).await, "no bus.outbound {topic}");
    outbound(r).into_iter().find(|m| m.topic == topic).unwrap()
}

fn msg(id: &str, from: &str, topic: &str, kind: BusKind, data: Value) -> BusMsg {
    BusMsg { id: id.into(), topic: topic.into(), kind, from: from.into(), to: Some(NODE.into()), data, sent_ms: mmuxd::now_ms(), ttl_ms: 5_000, ..Default::default() }
}

async fn deliver(r: &mut TestClient, m: BusMsg) -> Result<mmux_proto::relay::BusDeliverResult, RpcError> { r.call::<m::BusDeliver>(&BusDeliverParams { msg: m }).await.unwrap() }

/// enroll: pins, creates a 0600 machine key in a 0700 dir; the same key again
/// is idempotent; another fleet key → fleet_mismatch and the pin stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enroll_pins_and_creates_the_machine_key() {
    let env = start().await;
    let mut c = env.client().await;
    let dir = env.dir.path().join("state/fleet");
    let id = c.ok::<fm::FleetIdentity>(&Empty {}).await;
    assert!(id.sign_pub.is_empty() && id.fingerprint.is_empty() && id.fleet.is_none(), "not enrolled: {id:?}");
    assert!(!dir.exists(), "nothing on disk before enroll");

    let fk = FleetKey::generate().unwrap();
    let id = enroll(&mut c, &fk).await.expect("first enroll");
    assert_eq!(id.fleet, Some(fk.public().fingerprint()));
    assert!(!id.sign_pub.is_empty() && id.fingerprint.starts_with("sha256:"), "{id:?}");
    assert_eq!(mode(&dir.join("machine.key")), 0o600);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(std::fs::read_to_string(dir.join("fleet.pub")).unwrap().trim(), fk.public().0);
    assert_eq!(c.ok::<fm::FleetIdentity>(&Empty {}).await.sign_pub, id.sign_pub, "identity shows the key");

    let again = enroll(&mut c, &fk).await.expect("same key: idempotent");
    assert_eq!((again.sign_pub, again.fleet), (id.sign_pub.clone(), id.fleet.clone()), "same machine key, same pin");

    let other = FleetKey::generate().unwrap();
    let e = denied(enroll(&mut c, &other).await, "another fleet key");
    assert_eq!(fleet::reason_of(&e), Some(reason::FLEET_MISMATCH), "{e:?}");
    let after = c.ok::<fm::FleetIdentity>(&Empty {}).await;
    assert_eq!((after.sign_pub, after.fleet), (id.sign_pub, id.fleet), "pin and key unchanged");

    let e = c.call::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: "not-a-key".into() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "pinned already: any other key is a mismatch: {e:?}");
    let e = c.call::<fm::FleetEnroll>(&FleetEnrollParams { node: String::new(), fleet_pub: fk.public().0.clone() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "{e:?}");
}

/// A garbage fleet key is refused before anything is pinned; an existing
/// group-readable machine key is never used nor replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_keys_are_refused() {
    let env = start().await;
    let mut c = env.client().await;
    let e = c.call::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: "not-a-key".into() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "{e:?}");
    assert!(c.ok::<fm::FleetIdentity>(&Empty {}).await.fleet.is_none(), "nothing pinned");

    // a machine key left 0644 by someone: the daemon boots unenrolled and enroll fails
    let env = start_with(|cfg| {
        let dir = cfg.state_dir.join("fleet");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let k = dir.join("machine.key");
        std::fs::write(&k, MachineKey::generate().unwrap().pkcs8()).unwrap();
        std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o644)).unwrap();
    })
    .await;
    let mut c = env.client().await;
    let key = env.dir.path().join("state/fleet/machine.key");
    let before = std::fs::read(&key).unwrap();
    assert!(c.ok::<fm::FleetIdentity>(&Empty {}).await.sign_pub.is_empty(), "insecure key not loaded");
    let e = enroll(&mut c, &FleetKey::generate().unwrap()).await.unwrap_err();
    assert!(e.message.contains("machine key"), "{e:?}");
    assert_eq!((std::fs::read(&key).unwrap(), mode(&key)), (before, 0o644), "never replaced");
    assert!(c.ok::<fm::FleetIdentity>(&Empty {}).await.sign_pub.is_empty());
}

/// push roster/policy/placement v1 → accepted, listed, one reconcile, events;
/// v1 again → unchanged; v0 → stale; another signer → bad_signature;
/// a new daemon on the same state dir keeps docs, pin and key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_verifies_versions_and_survives_restart() {
    let env = start().await;
    let mut c = env.client().await;
    let mut ev = env.client().await;
    subscribe(&mut ev, &["fleet.docs"]).await;
    let fk = FleetKey::generate().unwrap();

    // before enroll: refused per doc, nothing reconciled
    let pl = sign_doc(DocKind::Placement, 1, &placement(NODE), &fk, 10).unwrap();
    let r = push(&mut c, &[&pl]).await.unwrap();
    assert!(r.docs[0].error.is_some() && !r.docs[0].changed, "{r:?}");
    assert_eq!(env.daemon.apps.fleetdocs.changes(), 0);

    let me = enroll(&mut c, &fk).await.unwrap();
    let (ctl, beta) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me, &ctl, &beta), &fk, 10).unwrap();
    let po = sign_doc(DocKind::Policy, 1, &FleetPolicy::default(), &fk, 10).unwrap();
    let r = push(&mut c, &[&ro, &po, &pl]).await.unwrap();
    assert_eq!(r.docs.iter().map(|o| (o.kind.as_str(), o.version, o.changed, o.error.clone())).collect::<Vec<_>>(), vec![("roster", 1, true, None), ("policy", 1, true, None), ("placement", 1, true, None)]);
    let docs = c.ok::<fm::FleetDocs>(&Empty {}).await;
    assert_eq!(docs.fleet, Some(fk.public().fingerprint()));
    let mut listed: Vec<_> = docs.docs.iter().map(|d| (d.kind.clone(), d.version)).collect();
    listed.sort();
    assert_eq!(listed, vec![("placement".into(), 1), ("policy".into(), 1), ("roster".into(), 1)]);
    assert_eq!(env.daemon.apps.fleetdocs.changes(), 1, "one push that changed docs → one on_docs_changed (reconcile)");
    assert!(ev.wait_until(T, |e| e.events.iter().filter(|x| x.decode::<ft::FleetDocs>().is_ok()).count() == 3).await, "a fleet.docs event per changed doc");
    for d in ["state/fleet/roster.signed", "state/fleet/policy.signed", "state/fleet/placement.signed"] {
        assert_eq!(mode(&env.dir.path().join(d)), 0o600, "{d}");
    }

    let r = push(&mut c, &[&pl]).await.unwrap();
    assert_eq!((r.docs[0].version, r.docs[0].changed, r.docs[0].error.clone()), (1, false, None), "v1 again: accepted unchanged");
    assert_eq!(env.daemon.apps.fleetdocs.changes(), 1, "no reconcile for an unchanged push");

    let v0 = sign_doc(DocKind::Placement, 0, &placement("beta"), &fk, 11).unwrap();
    let r = push(&mut c, &[&v0]).await.unwrap();
    assert_eq!((r.docs[0].version, r.docs[0].changed, r.docs[0].error.as_deref()), (1, false, Some(reason::STALE_PLACEMENT)), "v0: rollback refused");
    let forged = sign_doc(DocKind::Placement, 2, &placement("beta"), &FleetKey::generate().unwrap(), 11).unwrap();
    let r = push(&mut c, &[&forged]).await.unwrap();
    assert_eq!(r.docs[0].error.as_deref(), Some(reason::BAD_SIGNATURE), "{r:?}");
    assert_eq!(env.daemon.apps.fleetdocs.placement().unwrap().1.apps["demo"].roles["server"].nodes, vec![NODE.to_owned()], "still v1");
    let got = c.ok::<fm::FleetGet>(&FleetGetParams { kind: "roster".into() }).await.doc.expect("roster held");
    assert_eq!(got.body, ro.body);

    // restart: a new daemon on the same state dir
    let mut cfg = config(env.dir.path());
    cfg.socket = env.dir.path().join("run/mmuxd2.sock");
    let sock = cfg.socket.clone();
    let d2 = Daemon::new(cfg);
    tokio::spawn(server::serve(d2.clone(), server::bind(&sock).unwrap()));
    let mut c2 = TestClient::connect(&sock).await.unwrap();
    c2.hello().await.unwrap();
    let id2 = c2.ok::<fm::FleetIdentity>(&Empty {}).await;
    assert_eq!((id2.sign_pub, id2.fleet), (me.sign_pub.clone(), me.fleet.clone()), "key and pin survive");
    let docs2: FleetDocsResult = c2.ok::<fm::FleetDocs>(&Empty {}).await;
    assert_eq!(docs2, docs, "docs survive");
    let e = denied(enroll(&mut c2, &FleetKey::generate().unwrap()).await, "pin survives");
    assert_eq!(fleet::reason_of(&e), Some(reason::FLEET_MISMATCH));
    let r = push(&mut c2, &[&v0]).await.unwrap();
    assert_eq!(r.docs[0].error.as_deref(), Some(reason::STALE_PLACEMENT), "rollback protection survives");
    // the restarted daemon signs at boot (no enroll call)
    let mut r2 = TestClient::connect(&sock).await.unwrap();
    r2.hello().await.unwrap();
    let _ = r2.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), ..Default::default() }).await;
    let out = emit(&mut c2, &mut r2, "boot.signed").await;
    let ro_doc: Roster = d2.apps.fleetdocs.roster().unwrap().1;
    assert_eq!(verify_msg(&out, &ro_doc), Ok(()), "signed with the machine key after restart: {out:?}");
}

/// bus.outbound is unsigned before enrollment and signed by the machine key after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outbound_is_signed_after_enrollment() {
    let env = start().await;
    let mut c = env.client().await;
    let mut r = relay(&env, "").await;
    let before = emit(&mut c, &mut r, "x.before").await;
    assert!(before.sig.is_empty(), "unenrolled: unsigned {before:?}");
    let fk = FleetKey::generate().unwrap();
    let me = enroll(&mut c, &fk).await.unwrap();
    let after = emit(&mut c, &mut r, "x.after").await;
    assert!(after.sig.starts_with("ed25519:"), "{after:?}");
    let ro = roster(&fk, &me, &MachineKey::generate().unwrap(), &MachineKey::generate().unwrap());
    assert_eq!(verify_msg(&after, &ro), Ok(()), "verifies with the enrolled sign_pub");
    let mut tampered = after.clone();
    tampered.topic = "x.other".into();
    assert_eq!(verify_msg(&tampered, &ro), Err(reason::BAD_SIGNATURE));
}

/// Inbound: relay-mac accepts unsigned (legacy) but verifies signed ones; a
/// non-relay-mac fabric needs a valid signature from `from`'s roster key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_messages_are_verified_against_the_roster() {
    let env = start().await;
    let mut c = env.client().await;
    let fk = FleetKey::generate().unwrap();
    let me = enroll(&mut c, &fk).await.unwrap();
    let mut mac = relay(&env, "").await;
    let mut ws = relay(&env, "ws1").await;
    let sig = |m: BusMsg, k: &MachineKey| {
        let mut m = m;
        sign_msg(&mut m, k);
        m
    };
    let sg = |id: &str, from: &str| msg(id, from, "x.sig", BusKind::Signal, Value::from(1));

    // no roster yet: ws needs a signature it cannot check → refused; relay-mac legacy ok
    let (ctl, beta, stranger) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let e = denied(deliver(&mut ws, sg("w0", "beta")).await, "unsigned on ws, no roster");
    assert_eq!(fleet::reason_of(&e), Some(reason::UNSIGNED));
    let e = denied(deliver(&mut ws, sig(sg("w1", "beta"), &beta)).await, "signed on ws, no roster");
    assert_eq!(fleet::reason_of(&e), Some(reason::NOT_IN_ROSTER));
    deliver(&mut mac, sg("m0", "beta")).await.expect("unsigned on relay-mac: legacy");

    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me, &ctl, &beta), &fk, 1).unwrap();
    assert!(push(&mut c, &[&ro]).await.unwrap().docs[0].changed);

    deliver(&mut mac, sg("m1", "beta")).await.expect("unsigned on relay-mac still ok");
    deliver(&mut mac, sig(sg("m2", "beta"), &beta)).await.expect("signed by beta on relay-mac");
    let e = denied(deliver(&mut mac, sig(sg("m3", "beta"), &stranger)).await, "forged from on relay-mac");
    assert_eq!(fleet::reason_of(&e), Some(reason::BAD_SIGNATURE));

    deliver(&mut ws, sig(sg("w2", "beta"), &beta)).await.expect("signed by beta on ws");
    let e = denied(deliver(&mut ws, sg("w3", "beta")).await, "unsigned on ws");
    assert_eq!(fleet::reason_of(&e), Some(reason::UNSIGNED));
    let e = denied(deliver(&mut ws, sig(sg("w4", "beta"), &ctl)).await, "beta's name, ctl's key");
    assert_eq!(fleet::reason_of(&e), Some(reason::BAD_SIGNATURE));
    let e = denied(deliver(&mut ws, sig(sg("w5", "nobody"), &stranger)).await, "unknown signer");
    assert_eq!(fleet::reason_of(&e), Some(reason::NOT_IN_ROSTER));
    let mut flipped = sig(sg("w6", "beta"), &beta);
    flipped.data = Value::from(2);
    let e = denied(deliver(&mut ws, flipped).await, "data changed after signing");
    assert_eq!(fleet::reason_of(&e), Some(reason::BAD_SIGNATURE));
}

/// mmux.fleet.push|docs|get on the bus: the roster's control node only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fleet_topics_serve_the_control_node_only() {
    let env = start().await;
    let mut c = env.client().await;
    let fk = FleetKey::generate().unwrap();
    let me = enroll(&mut c, &fk).await.unwrap();
    let mut mac = relay(&env, "").await;
    let req = |id: &str, from: &str, topic: &str, data: Value| msg(id, from, topic, BusKind::Request, data);
    let docs_t = fleet::topics::FLEET_DOCS;

    // no roster: nobody is a control node
    let e = denied(deliver(&mut mac, req("q0", "ctl", docs_t, Value::Nil)).await, "no roster");
    assert_eq!(fleet::reason_of(&e), Some(reason::DENIED));

    let (ctl, beta) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me, &ctl, &beta), &fk, 1).unwrap();
    assert!(push(&mut c, &[&ro]).await.unwrap().docs[0].changed);

    let e = denied(deliver(&mut mac, req("q1", "beta", docs_t, Value::Nil)).await, "beta is not control");
    assert_eq!(fleet::reason_of(&e), Some(reason::DENIED));
    let e = denied(deliver(&mut mac, req("q2", NODE, docs_t, Value::Nil)).await, "this node itself");
    assert_eq!(fleet::reason_of(&e), Some(reason::DENIED));
    let mut app = req("q3", "ctl", docs_t, Value::Nil);
    app.app = "demo".into();
    denied(deliver(&mut mac, app).await, "an app message");

    let r = deliver(&mut mac, req("q4", "ctl", docs_t, Value::Nil)).await.expect("ctl reads docs");
    let docs: FleetDocsResult = from_value(&r.reply.unwrap()).unwrap();
    assert_eq!(docs.docs.iter().map(|d| (d.kind.as_str(), d.version)).collect::<Vec<_>>(), vec![("roster", 1)]);

    let before = env.daemon.apps.fleetdocs.changes();
    let pl = sign_doc(DocKind::Placement, 1, &placement(NODE), &fk, 1).unwrap();
    let data = to_value(&FleetPushParams { docs: vec![pl.clone().into()] }).unwrap();
    let e = denied(deliver(&mut mac, req("q5", "beta", fleet::topics::FLEET_PUSH, data.clone())).await, "beta pushing");
    assert_eq!(fleet::reason_of(&e), Some(reason::DENIED));
    let mut signed = req("q6", "ctl", fleet::topics::FLEET_PUSH, data);
    sign_msg(&mut signed, &ctl);
    let r = deliver(&mut mac, signed).await.expect("ctl pushes");
    let r: FleetPushResult = from_value(&r.reply.unwrap()).unwrap();
    assert_eq!((r.docs[0].changed, r.docs[0].error.clone()), (true, None));
    assert_eq!(env.daemon.apps.fleetdocs.changes(), before + 1, "a topic push reconciles too");
    let r = deliver(&mut mac, req("q7", "ctl", fleet::topics::FLEET_GET, to_value(&FleetGetParams { kind: "placement".into() }).unwrap())).await.unwrap();
    let got: fleet::FleetGetResult = from_value(&r.reply.unwrap()).unwrap();
    assert_eq!(got.doc.unwrap().body, pl.body);
}

/// A connection made by a process of `pane` (`mmuxd bridge` run by the pane's shell).
async fn in_pane(env: &Env, c: &mut TestClient, pane: PaneId) -> TestClient<FifoIo> {
    let inp = InPane::bridge(Path::new(env!("CARGO_BIN_EXE_mmuxd")), &env.dir.path().join("inpane")).unwrap();
    let _: Empty = c.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: inp.line.clone() }).await;
    let mut w = inp.connect(T).await.unwrap();
    w.hello().await.unwrap();
    w
}

/// fleet.enroll / fleet.push: refused from a process of a pane; served for
/// the app (a local process outside every pane) and a connection without a
/// local process (QUIC / in-process).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pane_processes_may_not_enroll_or_push() {
    let env = start().await;
    let mut app = env.client().await;
    let s = session(&mut app, None).await;
    let p = spawn(&mut app, s, sh(PANE_RUNNER), (120, 24)).await;
    assert!(app.wait_until(T, |c| c.text(p.channel).contains("RUNNER-READY")).await, "runner pane");
    let mut w = in_pane(&env, &mut app, p.pane.id).await;
    let fk = FleetKey::generate().unwrap();

    let e = denied(enroll(&mut w, &fk).await, "a pane process enrolling");
    assert!(e.message.contains("process of pane"), "{e:?}");
    assert!(!env.dir.path().join("state/fleet/fleet.pub").exists(), "nothing pinned by the refused call");

    // no local process (QUIC-like in-process connection): allowed
    let (mine, theirs) = tokio::io::duplex(1 << 20);
    tokio::spawn(server::handle_conn_from(env.daemon.clone(), theirs, None));
    let mut quic = TestClient::new(mine);
    quic.hello().await.unwrap();
    enroll(&mut quic, &fk).await.expect("no local process: the relay / QUIC");

    let pl = sign_doc(DocKind::Placement, 1, &placement(NODE), &fk, 1).unwrap();
    denied(push(&mut w, &[&pl]).await, "a pane process pushing");
    assert!(env.daemon.apps.fleetdocs.placement().is_none(), "nothing stored");
    assert!(push(&mut app, &[&pl]).await.unwrap().docs[0].changed, "the app pushes");
    // reads stay open to everyone
    assert_eq!(w.ok::<fm::FleetDocs>(&Empty {}).await.docs.len(), 1);
}

/// gh-47m (GH #6): `fleet.replace_key` through the socket. Another fleet key
/// pinned → the old pin, every doc it signed and the machine key are dropped in
/// the running daemon (no restart), the new key is pinned and the old fleet's
/// docs are refused; plain `fleet.enroll` still refuses, with the recovery named.
/// A pane process may not call it, and it is never served over the bus.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replace_key_drops_the_old_fleet_without_a_restart() {
    let env = start().await;
    let mut c = env.client().await;
    let dir = env.dir.path().join("state/fleet");
    let old = FleetKey::generate().unwrap();
    let me = enroll(&mut c, &old).await.unwrap();
    let (ctl, beta) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let ro = sign_doc(DocKind::Roster, 5, &roster(&old, &me, &ctl, &beta), &old, 10).unwrap();
    let pl = sign_doc(DocKind::Placement, 3, &placement(NODE), &old, 10).unwrap();
    assert!(push(&mut c, &[&ro, &pl]).await.unwrap().docs.iter().all(|o| o.changed));
    let changes = env.daemon.apps.fleetdocs.changes();

    let new = FleetKey::generate().unwrap();
    let e = denied(enroll(&mut c, &new).await, "plain enroll under another key");
    assert_eq!(fleet::reason_of(&e), Some(reason::FLEET_MISMATCH));
    assert!(e.message.contains(&format!("mmux fleet enroll {NODE} --replace-key")), "the recovery is named: {e:?}");

    // a pane process may not replace the key
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh(PANE_RUNNER), (120, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("RUNNER-READY")).await, "runner pane");
    let mut w = in_pane(&env, &mut c, p.pane.id).await;
    let e = denied(w.call::<fm::FleetReplaceKey>(&enroll_p(&new)).await.unwrap(), "a pane process replacing the key");
    assert!(e.message.contains("process of pane"), "{e:?}");
    // nor a bus message, even from the roster's control node (signed by its key)
    let mut mac = relay(&env, "").await;
    let mut m = msg("rk", "ctl", &fleet::topics::for_method("fleet.replace_key"), BusKind::Request, to_value(&enroll_p(&new)).unwrap());
    sign_msg(&mut m, &ctl);
    assert!(deliver(&mut mac, m).await.is_err(), "fleet.replace_key is not a bus topic");
    assert_eq!(env.daemon.apps.fleetdocs.pinned(), Some(old.public()), "still the old fleet");
    // a bad key changes nothing
    let e = c.call::<fm::FleetReplaceKey>(&FleetEnrollParams { node: NODE.into(), fleet_pub: "not-a-key".into() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "{e:?}");
    assert_eq!(env.daemon.apps.fleetdocs.pinned(), Some(old.public()));
    assert!(env.daemon.apps.fleetdocs.placement().is_some());

    // the app replaces it: the same daemon, a new pin, no old docs, a new machine key
    let id = c.ok::<fm::FleetReplaceKey>(&enroll_p(&new)).await;
    assert_eq!(id.fleet, Some(new.public().fingerprint()));
    assert!(!id.sign_pub.is_empty() && id.sign_pub != me.sign_pub, "a new machine key: {id:?}");
    assert_eq!(mode(&dir.join("machine.key")), 0o600);
    assert_eq!(std::fs::read_to_string(dir.join("fleet.pub")).unwrap().trim(), new.public().0);
    assert!(env.daemon.apps.fleetdocs.placement().is_none() && env.daemon.apps.fleetdocs.roster().is_none(), "old docs gone from memory");
    assert!(!dir.join("roster.signed").exists() && !dir.join("placement.signed").exists(), "and from disk");
    assert_eq!(c.ok::<fm::FleetDocs>(&Empty {}).await, FleetDocsResult { fleet: Some(new.public().fingerprint()), docs: vec![] });
    assert_eq!(env.daemon.apps.fleetdocs.changes(), changes + 1, "the drop reconciles (placed apps stop)");

    // the old fleet's docs are refused; the new fleet's v1 is taken (nothing stale held)
    let old_pl = sign_doc(DocKind::Placement, 4, &placement(NODE), &old, 11).unwrap();
    let r = push(&mut c, &[&old_pl]).await.unwrap();
    assert_eq!((r.docs[0].changed, r.docs[0].error.as_deref()), (false, Some(reason::BAD_SIGNATURE)), "checked against the new pin");
    assert!(env.daemon.apps.fleetdocs.placement().is_none());
    let ro1 = sign_doc(DocKind::Roster, 1, &roster(&new, &id, &ctl, &beta), &new, 12).unwrap();
    assert!(push(&mut c, &[&ro1]).await.unwrap().docs[0].changed);
    // outbound bus messages are signed by the new machine key
    let mut r = relay(&env, "").await;
    let out = emit(&mut c, &mut r, "after.replace").await;
    assert_eq!(verify_msg(&out, &env.daemon.apps.fleetdocs.roster().unwrap().1), Ok(()), "{out:?}");

    // the same key again: a plain enroll (nothing dropped, same machine key)
    let again = c.ok::<fm::FleetReplaceKey>(&enroll_p(&new)).await;
    assert_eq!(again.sign_pub, id.sign_pub);
    assert_eq!(env.daemon.apps.fleetdocs.roster().map(|r| r.0), Some(1), "the new roster stays");

    // a restart keeps the new fleet
    let mut cfg = config(env.dir.path());
    cfg.socket = env.dir.path().join("run/mmuxd2.sock");
    let d2 = Daemon::new(cfg);
    assert_eq!((d2.apps.fleetdocs.pinned(), d2.apps.fleetdocs.roster().map(|r| r.0)), (Some(new.public()), Some(1)));
}
