//! `mmuxd::bus` over the wire (docs/relay.html "How a message moves";
//! harness/CONTRACTS.md "Methods"): a real in-process daemon, raw framed
//! clients as publishers, listeners and the relay, and hand-written sinks.
//!
//! ```text
//!  publisher ── bus.publish ─► mmuxd ── bus.outbound ─► fake relay (TestClient)
//!                                ▲                          │
//!                                └──── bus.reply / bus.ack / bus.deliver
//!  sinks (FakeSink via Bus::set_sinks) and bus.listen clients receive deliveries
//! ```
//!
//! CLI exit codes run the built binary through a `mmux` symlink (argv[0]
//! dispatch in `main.rs`), the same `buscli` the `mmux` binary runs.

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use common::{start, Env, T};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::t,
    methods::{m, Empty},
    relay::{
        BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusListenParams, BusMsg, BusPublishParams, BusPublishResult, BusReplyParams, RelayAttachParams,
        MAX_BUS_DATA, PUBLISH_BURST,
    },
    value::Value,
};
use mmuxd::{bus::BusSink, testclient::TestClient};

/// A sink that records signals and answers requests with its own name.
struct FakeSink {
    name: String,
    on: Vec<String>,
    serve: Vec<String>,
    delay: Duration,
    got: Mutex<Vec<String>>,
}

impl FakeSink {
    fn new(name: &str, on: &[&str], serve: &[&str]) -> Arc<FakeSink> { Self::slow(name, on, serve, Duration::ZERO) }
    fn slow(name: &str, on: &[&str], serve: &[&str], delay: Duration) -> Arc<FakeSink> {
        Arc::new(FakeSink {
            name: name.into(),
            on: on.iter().map(|s| s.to_string()).collect(),
            serve: serve.iter().map(|s| s.to_string()).collect(),
            delay,
            got: Mutex::new(Vec::new()),
        })
    }
    fn got(&self) -> Vec<String> { self.got.lock().unwrap().clone() }
}

#[async_trait]
impl BusSink for FakeSink {
    fn name(&self) -> String { self.name.clone() }
    fn on(&self) -> Vec<String> { self.on.clone() }
    fn serve(&self) -> Vec<String> { self.serve.clone() }
    async fn signal(&self, msg: &BusMsg) { self.got.lock().unwrap().push(msg.topic.clone()); }
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        tokio::time::sleep(self.delay).await;
        self.got.lock().unwrap().push(msg.topic.clone());
        Ok(Value::from(self.name.as_str()))
    }
}

fn sinks(v: &[&Arc<FakeSink>]) -> Vec<Arc<dyn BusSink>> { v.iter().map(|s| (*s).clone() as Arc<dyn BusSink>).collect() }

fn msg(id: &str, topic: &str, kind: BusKind) -> BusMsg {
    BusMsg { id: id.into(), topic: topic.into(), kind, from: "beta".into(), to: Some("alpha".into()), data: Value::from(7), ..Default::default() }
}

fn signal(topic: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), data: Value::from(1), ..Default::default() } }

fn request(topic: &str, to: &str, timeout_ms: u64) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from("q"), timeout_ms, ..Default::default() }
}

/// A raw client that attaches as the relay; this daemon becomes node `alpha`.
async fn relay(env: &Env) -> TestClient {
    let mut r = env.client().await;
    let res = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "alpha".into(), ..Default::default() }).await;
    assert_eq!(res.queued, 0);
    r
}

fn outbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusOutbound>().ok()).collect() }
fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

async fn next_outbound(r: &mut TestClient) -> BusMsg {
    assert!(r.wait_until(T, |c| !outbound(c).is_empty()).await, "no bus.outbound");
    let m = outbound(r).remove(0);
    r.events.retain(|e| e.decode::<t::BusOutbound>().ok().as_ref() != Some(&m));
    m
}

/// Read whatever arrives in `d` (no event expected).
async fn settle(c: &mut TestClient, d: Duration) { c.wait_until(d, |_| false).await; }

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

fn err_code<R>(r: Result<R, RpcError>) -> ErrorCode {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.code,
    }
}

#[tokio::test]
async fn request_reply_round_trip_through_the_relay() {
    let env = start().await;
    let mut r = relay(&env).await;
    let sock = env.sock.clone();
    let publish = |p: BusPublishParams| {
        let sock = sock.clone();
        tokio::spawn(async move {
            let mut a = TestClient::connect(&sock).await.unwrap();
            a.hello().await.unwrap();
            a.call::<m::BusPublish>(&p).await.unwrap()
        })
    };

    let task = publish(request("db.migrate", "beta", 0));
    let out = next_outbound(&mut r).await;
    assert_eq!((out.kind, out.to.as_deref(), out.from.as_str(), out.topic.as_str()), (BusKind::Request, Some("beta"), "alpha", "db.migrate"));
    assert_eq!(out.ttl_ms, 30_000, "a request carries its timeout as ttl");
    assert_eq!(env.daemon.bus.waiting(), 1);
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: out.id.clone(), ok: Some(Value::from("migrated")), err: None }).await;
    let res: BusPublishResult = task.await.unwrap().unwrap();
    assert_eq!((res.id.as_str(), res.reply), (out.id.as_str(), Some(Value::from("migrated"))));
    assert_eq!(env.daemon.bus.waiting(), 0);

    // An error reply (the relay's ACL) comes back as the publish error.
    let task = publish(request("db.migrate", "beta", 0));
    let out = next_outbound(&mut r).await;
    let denied = RpcError::new(ErrorCode::PermissionDenied, "alpha -> beta topic:db.migrate");
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: out.id, ok: None, err: Some(denied.clone()) }).await;
    assert_eq!(task.await.unwrap(), Err(denied));

    // Only the relay may reply; a late reply for an unknown id is fine.
    let mut x = env.client().await;
    let forged = x.call::<m::BusReply>(&BusReplyParams { id: "nope".into(), ok: Some(Value::Nil), err: None }).await.unwrap();
    assert_eq!(err_code(forged), ErrorCode::PermissionDenied);
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: "late".into(), ok: Some(Value::Nil), err: None }).await;
}

#[tokio::test]
async fn request_times_out_and_forgets_its_waiter() {
    let env = start().await;
    let mut r = relay(&env).await;
    let mut a = env.client().await;
    let t0 = std::time::Instant::now();
    let res = a.call::<m::BusPublish>(&request("db.migrate", "beta", 300)).await.unwrap();
    assert_eq!(err_code(res), ErrorCode::Timeout);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(next_outbound(&mut r).await.ttl_ms, 300);
    assert_eq!(env.daemon.bus.waiting(), 0);
}

#[tokio::test]
async fn publisher_disconnect_cancels_its_waiter() {
    let env = start().await;
    let mut r = relay(&env).await;
    let sock = env.sock.clone();
    let task = tokio::spawn(async move {
        let mut a = TestClient::connect(&sock).await.unwrap();
        a.hello().await.unwrap();
        a.call::<m::BusPublish>(&request("db.migrate", "beta", 20_000)).await
    });
    let out = next_outbound(&mut r).await;
    assert_eq!(env.daemon.bus.waiting(), 1);
    task.abort(); // drops the publisher's socket
    let bus = env.daemon.bus.clone();
    assert!(eventually(|| bus.waiting() == 0).await, "waiter outlived its publisher");
    // The reply that arrives afterwards is a harmless late reply.
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: out.id, ok: Some(Value::Nil), err: None }).await;
}

#[tokio::test]
async fn request_with_no_serving_sink_is_not_found() {
    let env = start().await;
    let mut r = relay(&env).await;
    let only_on = FakeSink::new("hook:on", &["db.**"], &[]);
    env.daemon.bus.set_sinks("hooks", sinks(&[&only_on]));
    let e = r.call::<m::BusDeliver>(&BusDeliverParams { msg: msg("r1", "db.migrate", BusKind::Request) }).await.unwrap().unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (ErrorCode::NotFound, "no handler for db.migrate"));
    assert!(only_on.got().is_empty(), "signal-only sinks do not serve requests");
}

#[tokio::test]
async fn most_specific_serving_sink_wins_and_requests_mirror_to_listeners() {
    let env = start().await;
    let mut r = relay(&env).await;
    let wide = FakeSink::new("wide", &[], &["db.*"]);
    let exact = FakeSink::new("exact", &[], &["db.migrate"]);
    let twin = FakeSink::new("twin", &[], &["db.*"]);
    env.daemon.bus.set_sinks("hooks", sinks(&[&wide, &exact]));
    env.daemon.bus.set_sinks("plugins", sinks(&[&twin]));
    let mut l = env.client().await;
    let _: Empty = l.ok::<m::BusListen>(&BusListenParams { patterns: vec!["db.**".into()] }).await;

    let d = |id: &str, topic: &str| BusDeliverParams { msg: msg(id, topic, BusKind::Request) };
    let res: BusDeliverResult = r.ok::<m::BusDeliver>(&d("r1", "db.migrate")).await;
    assert_eq!((res.reply, res.handlers, res.duplicate), (Some(Value::from("exact")), 1, false));
    // A tie goes to the first sink in order (hooks before plugins here).
    let res: BusDeliverResult = r.ok::<m::BusDeliver>(&d("r2", "db.vacuum")).await;
    assert_eq!(res.reply, Some(Value::from("wide")));
    assert!(twin.got().is_empty());
    assert!(l.wait_until(T, |c| inbound(c).len() == 2).await, "requests are mirrored to listeners");
    assert!(inbound(&l).iter().all(|m| m.kind == BusKind::Request));

    // A slow sink is cut off at the message's ttl.
    let slow = FakeSink::slow("slow", &[], &["slow.*"], Duration::from_secs(10));
    env.daemon.bus.set_sinks("hooks", sinks(&[&slow]));
    let mut m = msg("r3", "slow.op", BusKind::Request);
    m.ttl_ms = 200;
    let e = r.call::<m::BusDeliver>(&BusDeliverParams { msg: m }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
}

#[tokio::test]
async fn signals_fan_out_to_sinks_and_listeners_once_per_id() {
    let env = start().await;
    let mut r = relay(&env).await;
    let on = FakeSink::new("on", &["deploy.**"], &[]);
    let serve = FakeSink::new("serve", &[], &["deploy.*"]);
    let other = FakeSink::new("other", &["db.*"], &[]);
    env.daemon.bus.set_sinks("hooks", sinks(&[&on, &serve, &other]));
    let mut l = env.client().await;
    let _: Empty = l.ok::<m::BusListen>(&BusListenParams { patterns: vec!["deploy.*".into()] }).await;

    let d = BusDeliverParams { msg: msg("s1", "deploy.done", BusKind::Signal) };
    let res: BusDeliverResult = r.ok::<m::BusDeliver>(&d).await;
    assert_eq!((res.handlers, res.duplicate), (3, false), "two sinks (on ∪ serve) + one listener");
    let dup: BusDeliverResult = r.ok::<m::BusDeliver>(&d).await;
    assert_eq!((dup.handlers, dup.duplicate), (0, true));

    assert!(eventually(|| on.got().len() == 1 && serve.got().len() == 1).await);
    assert!(other.got().is_empty());
    settle(&mut l, Duration::from_millis(300)).await;
    assert_eq!(inbound(&l).len(), 1, "a duplicate id is not delivered twice");
    assert_eq!(on.got(), vec!["deploy.done".to_string()]);
}

#[tokio::test]
async fn listeners_only_get_matching_topics() {
    let env = start().await;
    let mut r = relay(&env).await;
    let mut l1 = env.client().await;
    let mut l2 = env.client().await;
    let _: Empty = l1.ok::<m::BusListen>(&BusListenParams { patterns: vec!["deploy.*".into()] }).await;
    let _: Empty = l2.ok::<m::BusListen>(&BusListenParams { patterns: vec!["db.**".into(), "x".into()] }).await;
    let bad = l1.call::<m::BusListen>(&BusListenParams { patterns: vec!["Deploy.*".into()] }).await.unwrap();
    assert_eq!(err_code(bad), ErrorCode::InvalidParams);

    let mut handlers = vec![];
    for (i, topic) in ["deploy.done", "db.a.b", "deploy.a.b", "x", "y"].iter().enumerate() {
        let res: BusDeliverResult = r.ok::<m::BusDeliver>(&BusDeliverParams { msg: msg(&format!("m{i}"), topic, BusKind::Signal) }).await;
        handlers.push(res.handlers);
    }
    assert_eq!(handlers, vec![1, 1, 0, 1, 0]);
    settle(&mut l1, Duration::from_millis(200)).await;
    settle(&mut l2, Duration::from_millis(200)).await;
    let topics = |c: &TestClient| inbound(c).into_iter().map(|m| m.topic).collect::<Vec<_>>();
    assert_eq!(topics(&l1), vec!["deploy.done"]);
    assert_eq!(topics(&l2), vec!["db.a.b", "x"]);

    // [] stops listening.
    let _: Empty = l1.ok::<m::BusListen>(&BusListenParams { patterns: vec![] }).await;
    let res: BusDeliverResult = r.ok::<m::BusDeliver>(&BusDeliverParams { msg: msg("m9", "deploy.done", BusKind::Signal) }).await;
    assert_eq!(res.handlers, 0);
}

#[tokio::test]
async fn without_a_relay_plain_messages_fail_relay_down() {
    let env = start().await;
    let mut a = env.client().await;
    assert_eq!(err_code(a.call::<m::BusPublish>(&signal("deploy.done")).await.unwrap()), ErrorCode::RelayDown);
    assert_eq!(err_code(a.call::<m::BusPublish>(&request("db.migrate", "beta", 0)).await.unwrap()), ErrorCode::RelayDown);
    assert_eq!(env.daemon.bus.queued(), 0);
}

#[tokio::test]
async fn durable_is_queued_until_acked_and_emitted_on_attach() {
    let env = start().await;
    env.daemon.bus.set_redeliver_every(Duration::from_millis(300));
    let mut a = env.client().await;
    let res: BusPublishResult = a.ok::<m::BusPublish>(&BusPublishParams { durable: true, to: Some("beta".into()), ..signal("deploy.done") }).await;
    assert!(res.queued);
    assert_eq!(env.daemon.bus.queued(), 1);

    let mut r = env.client().await;
    let att = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "alpha".into(), ..Default::default() }).await;
    assert_eq!(att.queued, 1);
    let out = next_outbound(&mut r).await;
    assert_eq!((out.id.as_str(), out.durable), (res.id.as_str(), true));

    // Unacked: the tick sends it again.
    let again = next_outbound(&mut r).await;
    assert_eq!(again.id, res.id, "redelivered while unacked");

    // Only the relay may ack; its ack empties the queue and stops redelivery.
    let forged = a.call::<m::BusAck>(&BusAckParams { ids: vec![res.id.clone()] }).await.unwrap();
    assert_eq!(err_code(forged), ErrorCode::PermissionDenied);
    let _: Empty = r.ok::<m::BusAck>(&BusAckParams { ids: vec![res.id.clone()] }).await;
    assert_eq!(env.daemon.bus.queued(), 0);
    r.events.clear();
    settle(&mut r, Duration::from_millis(800)).await;
    assert!(outbound(&r).is_empty(), "acked messages are not redelivered");

    // With a relay attached, durable goes out at once and still waits for its ack.
    let live: BusPublishResult = a.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..signal("deploy.live") }).await;
    assert!(!live.queued);
    assert_eq!(next_outbound(&mut r).await.id, live.id);
    assert_eq!(env.daemon.bus.queued(), 1);
}

#[tokio::test]
async fn a_new_relay_replaces_the_old_one() {
    let env = start().await;
    let mut r1 = relay(&env).await;
    let r1_id = env.daemon.bus.relay_conn().unwrap();
    let mut r2 = env.client().await;
    let _ = r2.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac2".into(), node: "alpha".into(), ..Default::default() }).await;
    assert!(r1.wait_until(T, |c| c.events.iter().any(|e| e.decode::<t::RelayDetached>().is_ok_and(|d| d.by == "mac2"))).await);
    let r2_id = env.daemon.bus.relay_conn().unwrap();
    assert_ne!(r1_id, r2_id);

    // Outbound goes to the new relay only.
    let mut a = env.client().await;
    let _: BusPublishResult = a.ok::<m::BusPublish>(&signal("deploy.done")).await;
    assert_eq!(next_outbound(&mut r2).await.topic, "deploy.done");
    settle(&mut r1, Duration::from_millis(200)).await;
    assert!(outbound(&r1).is_empty());
    // r1 is no longer the relay; its close does not detach r2.
    assert_eq!(err_code(r1.call::<m::BusAck>(&BusAckParams { ids: vec![] }).await.unwrap()), ErrorCode::PermissionDenied);
    drop(r1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(env.daemon.bus.relay_conn(), Some(r2_id));
    drop(r2);
    let bus = env.daemon.bus.clone();
    assert!(eventually(|| bus.relay_conn().is_none()).await);
    assert_eq!(err_code(a.call::<m::BusPublish>(&signal("deploy.done")).await.unwrap()), ErrorCode::RelayDown);
}

#[tokio::test]
async fn publish_rate_limit_trips_at_the_burst() {
    let env = start().await;
    let _r = relay(&env).await;
    let mut a = env.client().await;
    let mut codes = Vec::new();
    for _ in 0..PUBLISH_BURST + 60 {
        codes.push(a.call::<m::BusPublish>(&signal("tick")).await.unwrap().err().map(|e| e.code));
    }
    assert!(codes[..PUBLISH_BURST as usize].iter().all(Option::is_none), "the burst is allowed");
    assert!(codes[PUBLISH_BURST as usize..].contains(&Some(ErrorCode::Busy)), "past the burst → Busy");
    // Per connection: another publisher is unaffected.
    let mut b = env.client().await;
    let _: BusPublishResult = b.ok::<m::BusPublish>(&signal("tick")).await;
}

#[tokio::test]
async fn bad_topics_oversize_data_and_bad_shapes_are_rejected() {
    let env = start().await;
    let _r = relay(&env).await;
    let mut a = env.client().await;
    let long_seg = "a".repeat(33);
    for t in ["", "Deploy.done", "a..b", ".a", "a.", "a b", "a.*", long_seg.as_str(), "a.b.c.d.e.f.g.h.i"] {
        assert_eq!(err_code(a.call::<m::BusPublish>(&signal(t)).await.unwrap()), ErrorCode::InvalidParams, "topic {t:?}");
    }
    // The limit is on the msgpack encoding: 256 KiB of bytes plus a header is over.
    let big = BusPublishParams { data: Value::Binary(vec![0; MAX_BUS_DATA]), ..signal("big") };
    assert_eq!(err_code(a.call::<m::BusPublish>(&big).await.unwrap()), ErrorCode::InvalidParams);
    let fits = BusPublishParams { data: Value::Binary(vec![0; MAX_BUS_DATA - 8]), ..signal("big") };
    let _: BusPublishResult = a.ok::<m::BusPublish>(&fits).await;
    let no_to = BusPublishParams { kind: BusKind::Request, ..signal("db.migrate") };
    assert_eq!(err_code(a.call::<m::BusPublish>(&no_to).await.unwrap()), ErrorCode::InvalidParams);
    let durable_req = BusPublishParams { durable: true, ..request("db.migrate", "beta", 0) };
    assert_eq!(err_code(a.call::<m::BusPublish>(&durable_req).await.unwrap()), ErrorCode::InvalidParams);
}

#[tokio::test]
async fn to_own_node_is_delivered_locally() {
    let env = start().await;
    let mut r = relay(&env).await;
    let echo = FakeSink::new("echo", &[], &["echo.*"]);
    env.daemon.bus.set_sinks("hooks", sinks(&[&echo]));
    let mut l = env.client().await;
    let _: Empty = l.ok::<m::BusListen>(&BusListenParams { patterns: vec!["**".into()] }).await;
    let mut a = env.client().await;
    let _: BusPublishResult = a.ok::<m::BusPublish>(&BusPublishParams { to: Some("alpha".into()), ..signal("deploy.done") }).await;
    let res: BusPublishResult = a.ok::<m::BusPublish>(&request("echo.hi", "alpha", 0)).await;
    assert_eq!(res.reply, Some(Value::from("echo")));
    assert!(l.wait_until(T, |c| inbound(c).len() == 2).await);
    assert!(inbound(&l).iter().all(|m| m.from == "alpha"));
    settle(&mut r, Duration::from_millis(200)).await;
    assert!(outbound(&r).is_empty(), "self-addressed messages never reach the relay");
}

// ---- CLI ----

struct Cli {
    _dir: tempfile::TempDir,
    mmux: std::path::PathBuf,
}

/// The built binary behind a `mmux` symlink (argv[0] dispatch).
fn cli() -> Cli {
    let dir = common::tmpdir();
    let mmux = dir.path().join("mmux");
    std::os::unix::fs::symlink(common::bin(), &mmux).unwrap();
    Cli { _dir: dir, mmux }
}

impl Cli {
    fn run(&self, env: &Env, args: &[&str]) -> tokio::process::Child {
        tokio::process::Command::new(&self.mmux)
            .arg("signal")
            .args(args)
            .env("MMUXD_SOCKET", &env.sock)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }
    async fn code(&self, env: &Env, args: &[&str]) -> (i32, String) {
        let o = tokio::time::timeout(T, self.run(env, args).wait_with_output()).await.expect("mmux signal hung").unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).trim().to_owned())
    }
}

#[tokio::test]
async fn cli_exit_codes() {
    let env = start().await;
    let c = cli();
    // 4: no relay; 2: bad topic / usage.
    assert_eq!(c.code(&env, &["deploy.done", "{\"n\":1}"]).await.0, 4);
    assert_eq!(c.code(&env, &["Bad.Topic"]).await.0, 2);
    assert_eq!(c.code(&env, &["a", "b", "c"]).await.0, 2);
    // durable without a relay is queued: 0.
    assert_eq!(c.code(&env, &["deploy.done", "--durable", "--ttl", "10m"]).await.0, 0);
    assert_eq!(env.daemon.bus.queued(), 1);

    let mut r = env.client().await;
    let _ = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "alpha".into(), ..Default::default() }).await;
    r.events.clear();

    // 3: the fake relay denies the request.
    let child = c.run(&env, &["db.migrate", "{\"v\":2}", "--to", "beta", "--wait"]);
    let out = next_outbound(&mut r).await;
    assert_eq!(out.kind, BusKind::Request);
    let err = RpcError::new(ErrorCode::PermissionDenied, "alpha -> beta topic:db.migrate");
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: out.id, ok: None, err: Some(err) }).await;
    assert_eq!(tokio::time::timeout(T, child.wait_with_output()).await.unwrap().unwrap().status.code(), Some(3));

    // 0 with the reply printed as JSON.
    let mut child = c.run(&env, &["db.migrate", "-", "--to", "beta", "--wait"]);
    {
        use tokio::io::AsyncWriteExt;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"{\"from\": \"stdin\"}").await.unwrap();
    }
    let out = next_outbound(&mut r).await;
    assert_eq!(mmux_plugin_host::convert::mp_to_json(&out.data), serde_json::json!({"from": "stdin"}));
    let _: Empty = r.ok::<m::BusReply>(&BusReplyParams { id: out.id, ok: Some(Value::from("ok")), err: None }).await;
    let o = tokio::time::timeout(T, child.wait_with_output()).await.unwrap().unwrap();
    assert_eq!((o.status.code(), String::from_utf8_lossy(&o.stdout).trim()), (Some(0), "\"ok\""));

    // 5: nobody replies.
    let (code, _) = c.code(&env, &["db.migrate", "--to", "beta", "--wait", "--timeout", "500ms"]).await;
    assert_eq!(code, 5);
    // 6: a local request nobody serves.
    let (code, _) = c.code(&env, &["db.migrate", "--to", "alpha", "--wait"]).await;
    assert_eq!(code, 6);
}
