//! Bus v2 (harness/apps/CONTRACTS.md §6, §14; bead f17): one relay attachment
//! per fabric, routed emits, signatures in and out, idempotency keys,
//! `bus.forward` for gateways, the role fence.
//!
//! ```text
//!  publisher ─ bus.publish ─► mmuxd ── router ──► relay "home"      (TestClient)
//!                               │            └──► relay "devboxes"  (TestClient)
//!                               ▲
//!  relay ─ bus.deliver / bus.forward / bus.reply / bus.ack (raw frames)
//!  signer / verifier: mmux_fleet::msgsig with test machine keys and a roster
//! ```

mod common;

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use async_trait::async_trait;
use common::{start, Env, T};
use mmux_fleet::{msgsig, Machine, MachineKey, Roster};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::t,
    fleet::{self, reason, reason_of, BusForwardParams},
    methods::{m, Empty},
    relay::{BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusMsg, BusPublishParams, BusPublishResult, BusReplyParams, RelayAttachParams, RelayAttachResult, MAX_HOPS},
    value::Value,
    Envelope, Frame, FrameKind, Request,
};
use mmuxd::{
    bus::{AppOrigin, BusRouter, BusSink, GatewayCheck, LocalPolicy, MsgSigner, MsgVerifier, RolePlacement},
    buskeys::KEY_TTL,
    testclient::TestClient,
};

// ------------------------------------------------------------------ fakes

/// Counts runs; requests sleep `delay` then answer `"<name>#<run>"`.
struct Counting {
    name: String,
    on: Vec<String>,
    serve: Vec<String>,
    delay: Duration,
    runs: AtomicU32,
    signals: AtomicU32,
}

impl Counting {
    fn new(name: &str, on: &[&str], serve: &[&str], delay: Duration) -> Arc<Counting> {
        Arc::new(Counting {
            name: name.into(),
            on: on.iter().map(|s| s.to_string()).collect(),
            serve: serve.iter().map(|s| s.to_string()).collect(),
            delay,
            runs: AtomicU32::new(0),
            signals: AtomicU32::new(0),
        })
    }
    fn runs(&self) -> u32 { self.runs.load(Ordering::SeqCst) }
    fn signals(&self) -> u32 { self.signals.load(Ordering::SeqCst) }
}

#[async_trait]
impl BusSink for Counting {
    fn name(&self) -> String { self.name.clone() }
    fn on(&self) -> Vec<String> { self.on.clone() }
    fn serve(&self) -> Vec<String> { self.serve.clone() }
    async fn signal(&self, _msg: &BusMsg) { self.signals.fetch_add(1, Ordering::SeqCst); }
    async fn request(&self, _msg: &BusMsg) -> Result<Value, RpcError> {
        let n = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::time::sleep(self.delay).await;
        Ok(Value::from(format!("{}#{n}", self.name)))
    }
}

fn install(env: &Env, s: &Arc<Counting>) { env.daemon.bus.set_sinks("hooks", vec![s.clone() as Arc<dyn BusSink>]); }

/// Targets starting with `devbox` leave on `devboxes`; everything else on `home`.
struct ByTarget;

impl BusRouter for ByTarget {
    fn next(&self, msg: &BusMsg) -> Result<String, RpcError> {
        Ok(match msg.to.as_deref() {
            Some(t) if t.starts_with("devbox") => "devboxes".into(),
            Some("nowhere") => "ghost".into(),
            _ => "home".into(),
        })
    }
}

struct KeySigner(MachineKey);

impl MsgSigner for KeySigner {
    fn sign(&self, msg: &mut BusMsg) { msgsig::sign_msg(msg, &self.0) }
}

/// A roster verifier like f18's, built from f04's `verify_msg`: unsigned
/// passes only on a legacy fabric; a present signature must verify.
struct RosterVerifier(Roster);

impl MsgVerifier for RosterVerifier {
    fn verify(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError> {
        if msg.sig.is_empty() && self.legacy(fabric) {
            return Ok(());
        }
        msgsig::verify_msg(msg, &self.0).map_err(|r| fleet::fleet_error(ErrorCode::PermissionDenied, r, format!("{r}: {}", msg.from)))
    }
}

struct Gateway(&'static str, &'static str);

impl GatewayCheck for Gateway {
    fn is_gateway(&self, a: &str, b: &str) -> bool { (a, b) == (self.0, self.1) || (b, a) == (self.0, self.1) }
}

/// Placement v7: this node hosts `demo/web` only.
struct HostsWeb;

impl RolePlacement for HostsWeb {
    fn version(&self) -> u64 { 7 }
    fn hosts(&self, app: &str, role: &str) -> Option<bool> { Some(app == "demo" && role == "web") }
}

fn roster(keys: &[(&str, &MachineKey)]) -> Roster {
    let mut machines = BTreeMap::new();
    for (n, k) in keys {
        machines.insert(n.to_string(), Machine { sign_pub: k.public().0, ..Default::default() });
    }
    Roster { fleet: String::new(), machines }
}

// ------------------------------------------------------------------ helpers

async fn attach(env: &Env, fabric: &str) -> (TestClient, RelayAttachResult) {
    let mut r = env.client().await;
    let res = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: format!("hub-{fabric}"), node: "alpha".into(), fabric: fabric.into() }).await;
    (r, res)
}

fn outbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusOutbound>().ok()).collect() }

fn detached(c: &TestClient) -> usize { c.events.iter().filter(|e| e.decode::<t::RelayDetached>().is_ok()).count() }

async fn next_outbound(r: &mut TestClient) -> BusMsg {
    assert!(r.wait_until(T, |c| !outbound(c).is_empty()).await, "no bus.outbound");
    let m = outbound(r).remove(0);
    r.events.retain(|e| e.decode::<t::BusOutbound>().ok().as_ref() != Some(&m));
    m
}

async fn settle(c: &mut TestClient, d: Duration) { c.wait_until(d, |_| false).await; }

fn signal_to(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), to: Some(to.into()), data: Value::from(1), ..Default::default() } }

fn request_to(topic: &str, to: &str) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from("q"), timeout_ms: 10_000, ..Default::default() }
}

fn spawn_publish(env: &Env, p: BusPublishParams) -> tokio::task::JoinHandle<Result<BusPublishResult, RpcError>> {
    let sock = env.sock.clone();
    tokio::spawn(async move {
        let mut a = TestClient::connect(&sock).await.unwrap();
        a.hello().await.unwrap();
        a.call::<m::BusPublish>(&p).await.unwrap()
    })
}

/// An inbound message from node `from` (a request when `kind` says so).
fn inbound(id: &str, from: &str, topic: &str, kind: BusKind, key: &str) -> BusMsg {
    BusMsg {
        id: id.into(),
        topic: topic.into(),
        kind,
        from: from.into(),
        to: Some("alpha".into()),
        data: Value::from(7),
        ttl_ms: 10_000,
        sent_ms: 1_700_000_000_000,
        app: "demo".into(),
        key: key.into(),
        ..Default::default()
    }
}

fn deliver(msg: BusMsg) -> BusDeliverParams { BusDeliverParams { msg } }

fn denied(r: Result<BusDeliverResult, RpcError>) -> (ErrorCode, String) {
    let e = r.expect_err("expected an error");
    let why = reason_of(&e).unwrap_or("").to_owned();
    (e.code, why)
}

/// Send `reqs` as raw request frames at once (the daemon serves them
/// concurrently), then collect every response by request id.
async fn pipelined(c: &mut TestClient, method: &str, reqs: Vec<Value>) -> HashMap<u64, Result<Value, RpcError>> {
    let n = reqs.len();
    for (i, params) in reqs.into_iter().enumerate() {
        let f = Frame::ctrl(&Envelope::Request(Request { id: 10_000 + i as u64, method: method.into(), params })).unwrap();
        c.send(f).await.unwrap();
    }
    let mut got = HashMap::new();
    while got.len() < n {
        let f = tokio::time::timeout(T, c.recv()).await.expect("responses").unwrap();
        if f.kind != FrameKind::Ctrl {
            continue;
        }
        if let Ok(Envelope::Response(r)) = f.envelope() {
            if r.id >= 10_000 {
                got.insert(r.id, r.result);
            }
        }
    }
    got
}

// ------------------------------------------------------------------ attachments + emit

#[tokio::test]
async fn each_message_leaves_on_the_fabric_the_router_picks() {
    let env = start().await;
    env.daemon.bus.set_router(Arc::new(ByTarget));
    let (mut home, _) = attach(&env, "home").await;
    let (mut dev, _) = attach(&env, "devboxes").await;
    assert_eq!(env.daemon.bus.relay_conns().iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), ["devboxes", "home"]);

    let mut a = env.client().await;
    let _ = a.ok::<m::BusPublish>(&signal_to("build.done", "devbox1")).await;
    let _ = a.ok::<m::BusPublish>(&signal_to("note.saved", "omarchy")).await;
    assert_eq!(next_outbound(&mut dev).await.topic, "build.done");
    assert_eq!(next_outbound(&mut home).await.topic, "note.saved");
    settle(&mut dev, Duration::from_millis(200)).await;
    settle(&mut home, Duration::from_millis(200)).await;
    assert!(outbound(&dev).is_empty() && outbound(&home).is_empty(), "each left once, on its own fabric");

    // A request leaves on devboxes; the reply comes back from that relay.
    let task = spawn_publish(&env, request_to("db.migrate", "devbox2"));
    let out = next_outbound(&mut dev).await;
    let _: Empty = dev.ok::<m::BusReply>(&BusReplyParams { id: out.id.clone(), ok: Some(Value::from("done")), err: None }).await;
    assert_eq!(task.await.unwrap().unwrap().reply, Some(Value::from("done")));

    // The router picks a fabric with no attachment: RelayDown, reason no_route.
    let e = a.call::<m::BusPublish>(&signal_to("x.y", "nowhere")).await.unwrap().unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::RelayDown, Some(reason::NO_ROUTE)));

    // Last wins per fabric: only the replaced home conn hears relay.detached.
    let (_home2, _) = attach(&env, "home").await;
    assert!(home.wait_until(T, |c| detached(c) == 1).await, "old home relay told it was replaced");
    settle(&mut dev, Duration::from_millis(200)).await;
    assert_eq!(detached(&dev), 0, "the devboxes attachment is untouched");
    assert_eq!(env.daemon.bus.relay_conns().len(), 2);
    // The replaced conn is no longer a relay: its bus.ack is refused.
    let e = home.call::<m::BusAck>(&BusAckParams { ids: vec!["x".into()] }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn durable_waits_for_its_fabric_then_flushes_once_with_one_signature() {
    let key = MachineKey::generate().unwrap();
    let env = start().await;
    env.daemon.bus.set_router(Arc::new(ByTarget));
    env.daemon.bus.set_signer(Arc::new(KeySigner(key.clone())));
    env.daemon.bus.set_redeliver_every(Duration::from_millis(150));
    let (mut home, _) = attach(&env, "home").await;

    let mut a = env.client().await;
    let res = a.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..signal_to("deploy.done", "devbox1") }).await;
    assert!(res.queued, "devboxes is down: queued");
    assert_eq!(env.daemon.bus.queued(), 1);
    settle(&mut home, Duration::from_millis(400)).await;
    assert!(outbound(&home).is_empty(), "never sent the wrong way, not even on the redelivery tick");

    let (mut dev, att) = attach(&env, "devboxes").await;
    assert_eq!(att.queued, 1, "flushed on attach");
    let first = next_outbound(&mut dev).await;
    assert_eq!(first.id, res.id);
    assert!(first.sig.starts_with("ed25519:"), "signed: {:?}", first.sig);
    let again = next_outbound(&mut dev).await; // redelivery tick: same message, same signature
    assert_eq!((again.id.as_str(), again.sig.as_str()), (first.id.as_str(), first.sig.as_str()));
    assert!(msgsig::verify_msg(&first, &roster(&[("alpha", &key)])).is_ok());

    // The receiver delivers it once (dedupe by id).
    let recv = start().await;
    recv.daemon.bus.set_verifier(Arc::new(RosterVerifier(roster(&[("alpha", &key)]))));
    let sink = Counting::new("s", &["deploy.**"], &[], Duration::ZERO);
    install(&recv, &sink);
    let (mut rr, _) = attach(&recv, "devboxes").await;
    let d1: BusDeliverResult = rr.ok::<m::BusDeliver>(&deliver(first.clone())).await;
    let d2: BusDeliverResult = rr.ok::<m::BusDeliver>(&deliver(again)).await;
    assert_eq!((d1.duplicate, d2.duplicate), (false, true));
    let s = sink.clone();
    assert!(eventually(|| s.signals() == 1).await);

    // The ack from the relay removes it.
    let _: Empty = dev.ok::<m::BusAck>(&BusAckParams { ids: vec![first.id] }).await;
    assert_eq!(env.daemon.bus.queued(), 0);
}

async fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

// ------------------------------------------------------------------ keys

#[tokio::test]
async fn same_key_twice_runs_the_handler_once() {
    let env = start().await;
    let sink = Counting::new("job", &["evt.*"], &["job.run"], Duration::ZERO);
    install(&env, &sink);
    let (mut r, _) = attach(&env, "").await;

    let a: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r1", "beta", "job.run", BusKind::Request, "k1"))).await;
    let b: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r2", "beta", "job.run", BusKind::Request, "k1"))).await;
    assert_eq!(a.reply, Some(Value::from("job#1")));
    assert_eq!((b.reply, b.duplicate, b.handlers), (Some(Value::from("job#1")), false, 0), "stored reply, handler not run");
    assert_eq!(sink.runs(), 1);

    // Another sender, or another app, has its own key space.
    let c: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r3", "gamma", "job.run", BusKind::Request, "k1"))).await;
    assert_eq!(c.reply, Some(Value::from("job#2")));
    // No key: runs every time.
    let _: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r4", "beta", "job.run", BusKind::Request, ""))).await;
    assert_eq!(sink.runs(), 3);

    // Signals with a key: once.
    let s1: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("s1", "beta", "evt.a", BusKind::Signal, "sk"))).await;
    let s2: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("s2", "beta", "evt.a", BusKind::Signal, "sk"))).await;
    assert_eq!((s1.handlers, s2.handlers, s2.duplicate), (1, 0, true));
    let s = sink.clone();
    assert!(eventually(|| s.signals() == 1).await);
}

#[tokio::test]
async fn eight_concurrent_requests_with_one_key_run_once() {
    let env = start().await;
    let sink = Counting::new("job", &[], &["job.run"], Duration::from_millis(400));
    install(&env, &sink);
    let (mut r, _) = attach(&env, "").await;

    let reqs = (0..8).map(|i| mmux_proto::value::to_value(&deliver(inbound(&format!("c{i}"), "beta", "job.run", BusKind::Request, "same"))).unwrap()).collect();
    let got = pipelined(&mut r, "bus.deliver", reqs).await;
    assert_eq!(got.len(), 8);
    for (id, res) in &got {
        let d: BusDeliverResult = mmux_proto::value::from_params(res.as_ref().unwrap_or_else(|e| panic!("{id}: {e}"))).unwrap();
        assert_eq!(d.reply, Some(Value::from("job#1")), "request {id} got the first run's reply");
    }
    assert_eq!(sink.runs(), 1, "the handler ran once for 8 concurrent deliveries");
}

#[tokio::test]
async fn key_runs_again_after_the_ttl() {
    let env = start().await;
    let now = Arc::new(AtomicU64::new(1_800_000_000_000));
    let clock = now.clone();
    env.daemon.bus.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let sink = Counting::new("job", &["evt.*"], &["job.run"], Duration::ZERO);
    install(&env, &sink);
    let (mut r, _) = attach(&env, "").await;

    let _: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r1", "beta", "job.run", BusKind::Request, "k"))).await;
    now.fetch_add(KEY_TTL.as_millis() as u64 - 1, Ordering::SeqCst);
    let b: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r2", "beta", "job.run", BusKind::Request, "k"))).await;
    assert_eq!((b.reply, sink.runs()), (Some(Value::from("job#1")), 1), "inside the TTL: stored");
    now.fetch_add(2, Ordering::SeqCst);
    let c: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r3", "beta", "job.run", BusKind::Request, "k"))).await;
    assert_eq!((c.reply, sink.runs()), (Some(Value::from("job#2")), 2), "TTL passed: runs again");

    let _: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("s1", "beta", "evt.a", BusKind::Signal, "sk"))).await;
    now.fetch_add(KEY_TTL.as_millis() as u64 + 1, Ordering::SeqCst);
    let s: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("s2", "beta", "evt.a", BusKind::Signal, "sk"))).await;
    assert_eq!((s.handlers, s.duplicate), (1, false), "signal key expired: delivered again");
}

#[tokio::test]
async fn errors_are_not_stored_a_retry_runs_again() {
    struct Flaky(AtomicU32);
    #[async_trait]
    impl BusSink for Flaky {
        fn name(&self) -> String { "flaky".into() }
        fn on(&self) -> Vec<String> { vec![] }
        fn serve(&self) -> Vec<String> { vec!["job.*".into()] }
        async fn signal(&self, _m: &BusMsg) {}
        async fn request(&self, m: &BusMsg) -> Result<Value, RpcError> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            match (m.topic.as_str(), n) {
                ("job.deny", _) => Err(fleet::fleet_error(ErrorCode::PermissionDenied, reason::DENIED, "no")),
                (_, 0) => Err(RpcError::new(ErrorCode::Busy, "try later")),
                _ => Ok(Value::from(n)),
            }
        }
    }
    let env = start().await;
    let sink = Arc::new(Flaky(AtomicU32::new(0)));
    env.daemon.bus.set_sinks("hooks", vec![sink.clone() as Arc<dyn BusSink>]);
    let (mut r, _) = attach(&env, "").await;
    let e = r.call::<m::BusDeliver>(&deliver(inbound("r1", "beta", "job.run", BusKind::Request, "k"))).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);
    let ok: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(inbound("r2", "beta", "job.run", BusKind::Request, "k"))).await;
    assert_eq!(ok.reply, Some(Value::from(1)), "the error was not stored");
    // PermissionDenied is stored: the handler does not run again.
    let _ = r.call::<m::BusDeliver>(&deliver(inbound("r3", "beta", "job.deny", BusKind::Request, "d"))).await.unwrap().unwrap_err();
    let runs = sink.0.load(Ordering::SeqCst);
    let e = r.call::<m::BusDeliver>(&deliver(inbound("r4", "beta", "job.deny", BusKind::Request, "d"))).await.unwrap().unwrap_err();
    assert_eq!((e.code, sink.0.load(Ordering::SeqCst)), (ErrorCode::PermissionDenied, runs));
}

// ------------------------------------------------------------------ signatures

#[tokio::test]
async fn deliveries_are_verified_by_fabric() {
    let beta = MachineKey::generate().unwrap();
    let mallory = MachineKey::generate().unwrap();
    let env = start().await;
    env.daemon.bus.set_verifier(Arc::new(RosterVerifier(roster(&[("beta", &beta), ("gamma", &mallory)]))));
    let sink = Counting::new("job", &["evt.*"], &["job.run"], Duration::ZERO);
    install(&env, &sink);
    let (mut dev, _) = attach(&env, "devboxes").await;
    let (mut mac, _) = attach(&env, "").await;

    // Unsigned on devboxes: unsigned, nothing dispatched; on default: accepted (legacy).
    let unsigned = inbound("u1", "beta", "job.run", BusKind::Request, "");
    assert_eq!(denied(dev.call::<m::BusDeliver>(&deliver(unsigned.clone())).await.unwrap()), (ErrorCode::PermissionDenied, reason::UNSIGNED.into()));
    assert_eq!(sink.runs(), 0);
    let ok: BusDeliverResult = mac.ok::<m::BusDeliver>(&deliver(unsigned)).await;
    assert_eq!((ok.reply, sink.runs()), (Some(Value::from("job#1")), 1), "the refused copy did not poison the id dedupe");

    // Signed by beta: accepted on devboxes.
    let mut good = inbound("g1", "beta", "job.run", BusKind::Request, "");
    msgsig::sign_msg(&mut good, &beta);
    let ok: BusDeliverResult = dev.ok::<m::BusDeliver>(&deliver(good.clone())).await;
    assert_eq!(ok.reply, Some(Value::from("job#2")));

    // Tampered: bad_signature on devboxes and on default (a present sig must verify).
    let mut tampered = good.clone();
    tampered.id = "t1".into();
    msgsig::sign_msg(&mut tampered, &beta);
    tampered.data = Value::from("evil");
    assert_eq!(denied(dev.call::<m::BusDeliver>(&deliver(tampered.clone())).await.unwrap()), (ErrorCode::PermissionDenied, reason::BAD_SIGNATURE.into()));
    assert_eq!(denied(mac.call::<m::BusDeliver>(&deliver(tampered)).await.unwrap()), (ErrorCode::PermissionDenied, reason::BAD_SIGNATURE.into()));

    // Forged from (signed by gamma's key, claims beta) and an unknown sender.
    let mut forged = inbound("f1", "beta", "evt.a", BusKind::Signal, "");
    msgsig::sign_msg(&mut forged, &mallory);
    assert_eq!(denied(dev.call::<m::BusDeliver>(&deliver(forged)).await.unwrap()).1, reason::BAD_SIGNATURE);
    let mut stranger = inbound("n1", "zed", "evt.a", BusKind::Signal, "");
    msgsig::sign_msg(&mut stranger, &mallory);
    assert_eq!(denied(dev.call::<m::BusDeliver>(&deliver(stranger)).await.unwrap()).1, reason::NOT_IN_ROSTER);
    assert_eq!((sink.runs(), sink.signals()), (2, 0), "nothing dispatched for a refused message");
}

// ------------------------------------------------------------------ bus.forward

#[tokio::test]
async fn forward_reemits_on_the_far_fabric_and_returns_the_far_result() {
    let beta = MachineKey::generate().unwrap();
    let env = start().await;
    env.daemon.bus.set_verifier(Arc::new(RosterVerifier(roster(&[("beta", &beta)]))));
    let (home, _) = attach(&env, "home").await;
    let (mut dev, _) = attach(&env, "devboxes").await;

    let mut req = inbound("fw1", "beta", "db.migrate", BusKind::Request, "");
    req.to = Some("devbox1".into());
    req.route = vec!["hub-home".into()];
    req.hops = 1;
    msgsig::sign_msg(&mut req, &beta);
    let fwd = |msg: &BusMsg| BusForwardParams { msg: msg.clone(), fabric: "devboxes".into() };

    // Not from an attached relay: refused.
    let mut x = env.client().await;
    assert_eq!(x.call::<fleet::m::BusForward>(&fwd(&req)).await.unwrap().unwrap_err().code, ErrorCode::PermissionDenied);
    // Not a gateway (the default check): refused.
    let home = Arc::new(tokio::sync::Mutex::new(home));
    let e = home.lock().await.call::<fleet::m::BusForward>(&fwd(&req)).await.unwrap().unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)));
    env.daemon.bus.set_gateway(Arc::new(Gateway("home", "devboxes")));

    // Request: leaves on devboxes with hops + 1, route += alpha, from/sig unchanged; far reply returns.
    let h = home.clone();
    let p = fwd(&req);
    let task = tokio::spawn(async move { h.lock().await.call::<fleet::m::BusForward>(&p).await.unwrap() });
    let out = next_outbound(&mut dev).await;
    assert_eq!((out.hops, out.route.clone(), out.from.as_str(), out.sig.as_str()), (2, vec!["hub-home".to_string(), "alpha".into()], "beta", req.sig.as_str()));
    assert!(msgsig::verify_msg(&out, &roster(&[("beta", &beta)])).is_ok(), "the origin signature travels end to end");
    let _: Empty = dev.ok::<m::BusReply>(&BusReplyParams { id: out.id, ok: Some(Value::from("far")), err: None }).await;
    let r = task.await.unwrap().unwrap();
    assert_eq!(r.reply, Some(Value::from("far")));

    // Durable signal: returns once the far relay acks it.
    let mut sig = inbound("fw2", "beta", "deploy.done", BusKind::Signal, "");
    sig.durable = true;
    msgsig::sign_msg(&mut sig, &beta);
    let h = home.clone();
    let p = fwd(&sig);
    let task = tokio::spawn(async move { h.lock().await.call::<fleet::m::BusForward>(&p).await.unwrap() });
    let out = next_outbound(&mut dev).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!task.is_finished(), "waits for the far ack");
    let _: Empty = dev.ok::<m::BusAck>(&BusAckParams { ids: vec![out.id] }).await;
    assert!(task.await.unwrap().is_ok());

    // Plain signal: done once handed on.
    let mut plain = inbound("fw3", "beta", "note.x", BusKind::Signal, "");
    msgsig::sign_msg(&mut plain, &beta);
    let r: BusDeliverResult = home.lock().await.ok::<fleet::m::BusForward>(&fwd(&plain)).await;
    assert!(!r.duplicate);
    assert_eq!(next_outbound(&mut dev).await.id, "fw3");

    // Unsigned from a non-legacy fabric: refused before anything leaves.
    let e = home.lock().await.call::<fleet::m::BusForward>(&fwd(&inbound("fw4", "beta", "note.x", BusKind::Signal, ""))).await.unwrap().unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::UNSIGNED));
}

#[tokio::test]
async fn forward_drops_loops_and_hop_limits() {
    let env = start().await;
    env.daemon.bus.set_gateway(Arc::new(Gateway("default", "devboxes")));
    let (mut mac, _) = attach(&env, "").await;
    let (mut dev, _) = attach(&env, "devboxes").await;

    let mut looped = inbound("l1", "beta", "note.x", BusKind::Signal, "");
    looped.route = vec!["hub".into(), "alpha".into()];
    let e = mac.call::<fleet::m::BusForward>(&BusForwardParams { msg: looped, fabric: "devboxes".into() }).await.unwrap().unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::LOOP), "{e:?}");

    let mut far = inbound("l2", "beta", "note.x", BusKind::Signal, "");
    far.hops = MAX_HOPS;
    let e = mac.call::<fleet::m::BusForward>(&BusForwardParams { msg: far, fabric: "devboxes".into() }).await.unwrap().unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::LOOP), "{e:?}");

    let mut ok = inbound("l3", "beta", "note.x", BusKind::Signal, "");
    ok.hops = MAX_HOPS - 1;
    let _: BusDeliverResult = mac.ok::<fleet::m::BusForward>(&BusForwardParams { msg: ok, fabric: "devboxes".into() }).await;
    let out = next_outbound(&mut dev).await;
    assert_eq!((out.id.as_str(), out.hops), ("l3", MAX_HOPS));
    settle(&mut dev, Duration::from_millis(200)).await;
    assert!(outbound(&dev).is_empty(), "the dropped ones never left");
}

// ------------------------------------------------------------------ role fence + pv

#[tokio::test]
async fn role_messages_for_a_role_no_longer_hosted_are_fenced() {
    let env = start().await;
    let sink = Counting::new("role", &["evt.*"], &["job.run"], Duration::ZERO);
    install(&env, &sink);
    let (mut r, _) = attach(&env, "").await;
    let to_role = |id: &str, role: &str, kind| BusMsg { to: Some(fleet::role_target("demo", role)), ..inbound(id, "beta", if kind == BusKind::Request { "job.run" } else { "evt.a" }, kind, "") };

    // No placement held: accepted (today's behaviour).
    let ok: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(to_role("p0", "worker", BusKind::Request))).await;
    assert!(ok.reply.is_some());

    env.daemon.bus.set_placement(Arc::new(HostsWeb));
    assert_eq!(denied(r.call::<m::BusDeliver>(&deliver(to_role("p1", "worker", BusKind::Request))).await.unwrap()), (ErrorCode::NotFound, reason::STALE_PLACEMENT.into()));
    assert_eq!(denied(r.call::<m::BusDeliver>(&deliver(to_role("p2", "worker", BusKind::Signal))).await.unwrap()).1, reason::STALE_PLACEMENT);
    assert_eq!((sink.runs(), sink.signals()), (1, 0));
    let ok: BusDeliverResult = r.ok::<m::BusDeliver>(&deliver(to_role("p3", "web", BusKind::Request))).await;
    assert_eq!(ok.reply, Some(Value::from("role#2")));

    // Publishing to a role stamps the placement version it was resolved with.
    let mut a = env.client().await;
    let _ = a.ok::<m::BusPublish>(&signal_to("evt.b", &fleet::role_target("demo", "worker"))).await;
    let out = next_outbound(&mut r).await;
    assert_eq!(out.pv, 7);
    let _ = a.ok::<m::BusPublish>(&signal_to("evt.b", "beta")).await;
    assert_eq!(next_outbound(&mut r).await.pv, 0, "pv only for role targets");
}

#[tokio::test]
async fn old_relay_attach_without_fabric_still_works() {
    let env = start().await;
    let (mut mac, att) = attach(&env, "").await;
    assert_eq!(att.queued, 0);
    assert_eq!(env.daemon.bus.relay_conn(), env.daemon.bus.relay_of("default"));
    let mut a = env.client().await;
    let _ = a.ok::<m::BusPublish>(&signal_to("evt.c", "beta")).await;
    let out = next_outbound(&mut mac).await;
    assert!(out.sig.is_empty() && out.route.is_empty(), "unenrolled: unsigned, old wire shape");

    // The daemon's own verifier (no roster held): unsigned is legacy-only.
    let (mut dev, _) = attach(&env, "devboxes").await;
    let m = inbound("u1", "beta", "evt.a", BusKind::Signal, "");
    assert_eq!(denied(dev.call::<m::BusDeliver>(&deliver(m.clone())).await.unwrap()).1, reason::UNSIGNED);
    let ok: BusDeliverResult = mac.ok::<m::BusDeliver>(&deliver(m)).await;
    assert!(!ok.duplicate);
}

// ------------------------------------------------------------------ local paths (f16 / f18 notes)

/// Refuses every app message (stands in for the signed FleetPolicy check).
struct DenyApps;

impl LocalPolicy for DenyApps {
    fn check(&self, msg: &BusMsg) -> Result<(), RpcError> { Err(fleet::fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{} may not talk to {:?}", msg.app, msg.to))) }
}

#[tokio::test]
async fn local_paths_serve_held_roles_check_talk_and_skip_the_conn_limit() {
    let env = start().await;
    let bus = env.daemon.bus.clone();
    bus.set_node("alpha");
    assert_eq!(bus.node(), "alpha", "fleet.enroll can name the node before any relay");
    let sink = Counting::new("role", &[], &["job.run"], Duration::ZERO);
    install(&env, &sink);
    bus.set_placement(Arc::new(HostsWeb));
    bus.set_local_policy(Arc::new(mmuxd::bus::AllowLocal)); // f44: no signed Policy here (apps installs fail-closed); this test swaps in DenyApps below
    let (mut r, _) = attach(&env, "").await;
    let app = |conn| AppOrigin { app: "demo".into(), role: "web".into(), node: "alpha".into(), conn };

    // A request to a role this node holds is served here, not sent to the relay.
    let res = bus.publish_app(app(7), request_to("job.run", &fleet::role_target("demo", "web"))).await.unwrap();
    assert_eq!((res.reply, sink.runs()), (Some(Value::from("role#1")), 1));
    // A role it does not hold still goes out.
    let task = {
        let bus = bus.clone();
        tokio::spawn(async move { bus.publish_app(app(7), BusPublishParams { timeout_ms: 300, ..request_to("job.run", &fleet::role_target("demo", "worker")) }).await })
    };
    assert_eq!(next_outbound(&mut r).await.to.as_deref(), Some("role:demo/worker"));
    let _ = task.await;
    settle(&mut r, Duration::from_millis(100)).await;
    assert!(outbound(&r).is_empty(), "the held-role request never went out");

    // App instances are not held to the per-connection publish limit (the app socket has its own).
    for i in 0..300 {
        bus.publish_app(app(8), signal_to("evt.burst", "alpha")).await.unwrap_or_else(|e| panic!("publish {i}: {e}"));
    }

    // The talk check runs on local paths for app messages; plain publishes are untouched.
    bus.set_local_policy(Arc::new(DenyApps));
    let e = bus.publish_app(app(9), signal_to("evt.x", "alpha")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)));
    let e = bus.publish_app(app(9), request_to("job.run", &fleet::role_target("demo", "web"))).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::DENIED));
    assert_eq!(sink.runs(), 1, "denied before dispatch");
    let mut c = env.client().await;
    let _ = c.ok::<m::BusPublish>(&signal_to("evt.x", "alpha")).await;
}
