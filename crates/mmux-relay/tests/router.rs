//! Router (bead 09): real policy, requests, durable acks, broadcast, `mac`
//! alias, config swap and the hop limit, across three in-process daemons.
//!
//! ```text
//!   alpha mmuxd ══╗
//!   beta  mmuxd ══╬══ Relay("mac", StaticNodes{local = mac-local}) ── events / state
//!   mac-local   ══╝
//! ```

mod common;

use std::{process::Stdio, sync::Arc, time::Duration};

use async_trait::async_trait;
use common::{config, mmux_bin, tmpdir, wait_for, Net, Node, T};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::t,
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams, MAX_HOPS},
    Value,
};
use mmux_relay::{policy, Nodes, Relay, RelayConfig, RelayEvent};
use mmuxd::{bus::BusSink, busqueue::BusQueue, server, testclient::TestClient, Daemon};
use tokio::sync::broadcast;

const NAMES: [&str; 3] = ["alpha", "beta", "mac-local"];

fn cfg(rules: &[&str]) -> RelayConfig {
    let list: Vec<String> = rules.iter().map(|r| format!("{r:?}")).collect();
    policy::parse(&format!("allow = [{}]\n", list.join(", "))).unwrap()
}

async fn start(rules: &[&str]) -> (Net, Relay) {
    let net = Net::start(&NAMES).await;
    net.set.set_local("mac-local");
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, cfg(rules), "mac");
    net.wait_attached().await;
    (net, relay)
}

fn signal(topic: &str, to: Option<&str>) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Signal, to: to.map(str::to_owned), data: Value::from(7), ..Default::default() }
}

fn request(topic: &str, to: &str) -> BusPublishParams {
    BusPublishParams { kind: BusKind::Request, timeout_ms: 5_000, ..signal(topic, Some(to)) }
}

async fn listener(n: &Node, patterns: &[&str]) -> TestClient {
    let mut c = n.client().await;
    c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|s| s.to_string()).collect() }).await;
    c
}

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

async fn got_one(c: &mut TestClient) -> BusMsg {
    assert!(c.wait_until(T, |c| !inbound(c).is_empty()).await, "no bus.inbound");
    inbound(c).remove(0)
}

async fn got_none(c: &mut TestClient) { assert!(!c.wait_until(Duration::from_millis(400), |c| !inbound(c).is_empty()).await, "unexpected bus.inbound: {:?}", inbound(c)); }

/// The first event matching `f`.
async fn next_event<R>(rx: &mut broadcast::Receiver<RelayEvent>, mut f: impl FnMut(&RelayEvent) -> Option<R>) -> R {
    tokio::time::timeout(T, async {
        loop {
            if let Some(r) = f(&rx.recv().await.unwrap()) {
                return r;
            }
        }
    })
    .await
    .expect("event never came")
}

/// Serves `db.*` requests with `{from, data}`; counts signals.
struct Db;

#[async_trait]
impl BusSink for Db {
    fn name(&self) -> String { "db".into() }
    fn on(&self) -> Vec<String> { vec![] }
    fn serve(&self) -> Vec<String> { vec!["db.*".into()] }
    async fn signal(&self, _msg: &BusMsg) {}
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        Ok(Value::Map(vec![(Value::from("from"), Value::from(msg.from.as_str())), (Value::from("data"), msg.data.clone())]))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allowed_signal_is_delivered_and_denied_one_is_not() {
    let (net, relay) = start(&["alpha -> beta topic:deploy.**"]).await;
    let mut ev = relay.events();
    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    let mut alpha = net.node("alpha").client().await;

    let sent = alpha.ok::<m::BusPublish>(&signal("deploy.done", Some("beta"))).await;
    let m = got_one(&mut on_beta).await;
    assert_eq!((m.id.as_str(), m.from.as_str(), m.hops), (sent.id.as_str(), "alpha", 1));
    let r = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id, to, ok, .. } if *id == sent.id => Some((to.clone(), *ok)),
        _ => None,
    })
    .await;
    assert_eq!(r, ("beta".into(), true));

    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    let bad = alpha.ok::<m::BusPublish>(&signal("secret.x", Some("beta"))).await;
    let (what, hint) = next_event(&mut ev, |e| match e {
        RelayEvent::Denied { id, from, to, what, allow_hint, .. } if *id == bad.id => {
            assert_eq!((from.as_str(), to.as_str()), ("alpha", "beta"));
            Some((what.clone(), allow_hint.clone()))
        }
        RelayEvent::Routed { id, .. } if *id == bad.id => panic!("denied message was routed"),
        _ => None,
    })
    .await;
    assert_eq!(what, "topic:secret.x");
    assert_eq!(hint, "mmux relay allow 'alpha -> beta topic:secret.x'");
    got_none(&mut on_beta).await;
    // the reverse edge is not implied
    let mut on_alpha = listener(net.node("alpha"), &["**"]).await;
    net.node("beta").client().await.ok::<m::BusPublish>(&signal("deploy.done", Some("alpha"))).await;
    got_none(&mut on_alpha).await;
    assert!(relay.state().feed.iter().any(|f| matches!(&f.event, RelayEvent::Denied { id, .. } if *id == bad.id)), "Denied is in the feed");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_get_replies_denials_and_relay_down() {
    let (net, relay) = start(&["alpha -> beta topic:db.query", "alpha -> mac topic:db.*"]).await;
    net.node("beta").daemon.bus.set_sinks("test", vec![Arc::new(Db)]);
    let mut alpha = net.node("alpha").client().await;

    let r = alpha.ok::<m::BusPublish>(&request("db.query", "beta")).await;
    let want = Value::Map(vec![(Value::from("from"), Value::from("alpha")), (Value::from("data"), Value::from(7))]);
    assert_eq!(r.reply, Some(want), "the serving node sees from = alpha and the reply comes back");

    // denied edge: PermissionDenied at the origin, with the hint
    let e = alpha.call::<m::BusPublish>(&request("db.drop", "beta")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    assert!(e.message.contains("mmux relay allow 'alpha -> beta topic:db.drop'"), "{}", e.message);

    // allowed, but nobody serves it on mac-local: NotFound comes back from the target
    let e = alpha.call::<m::BusPublish>(&request("db.query", "mac-local")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");

    // target gone: RelayDown fast (well before the 5 s timeout)
    net.set.remove("beta");
    assert!(wait_for(T, || relay.state().nodes.iter().all(|n| n.name != "beta")).await);
    let t0 = std::time::Instant::now();
    let e = alpha.call::<m::BusPublish>(&request("db.query", "beta")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::RelayDown, "{e:?}");
    assert!(t0.elapsed() < Duration::from_secs(3), "RelayDown took {:?}", t0.elapsed());
    relay.stop().await;
}

/// `mmux signal --wait` on alpha for a denied request exits 3; an allowed one prints the reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_request_denied_exits_3() {
    let bin = tokio::task::spawn_blocking(mmux_bin).await.unwrap();
    let (net, relay) = start(&["alpha -> beta topic:db.query"]).await;
    net.node("beta").daemon.bus.set_sinks("test", vec![Arc::new(Db)]);
    let alpha = net.node("alpha").sock.clone();
    let run = |topic: &'static str| {
        let (bin, alpha) = (bin.clone(), alpha.clone());
        async move {
            tokio::process::Command::new(&bin)
                .args(["signal", topic, "{\"q\":1}", "--to", "beta", "--wait", "--timeout", "5s"])
                .env("MMUXD_SOCKET", &alpha)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .unwrap()
        }
    };
    let out = run("db.drop").await;
    assert_eq!(out.status.code(), Some(3), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let out = run("db.query").await;
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(r#""from":"alpha""#) && text.contains(r#""q":1"#), "{text}");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broadcast_reaches_only_allowed_nodes_and_mac_alias_resolves() {
    let (net, relay) = start(&["alpha -> beta topic:news.*", "* -> mac topic:notify.*"]).await;
    let st = relay.state();
    assert_eq!(st.nodes.iter().filter(|n| n.local).map(|n| n.name.as_str()).collect::<Vec<_>>(), ["mac-local"]);
    assert!(st.nodes.iter().all(|n| n.attached));

    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    let mut on_mac = listener(net.node("mac-local"), &["**"]).await;
    let mut on_alpha = listener(net.node("alpha"), &["**"]).await;
    let mut alpha = net.node("alpha").client().await;
    alpha.ok::<m::BusPublish>(&signal("news.x", None)).await;
    assert_eq!(got_one(&mut on_beta).await.topic, "news.x");
    got_none(&mut on_mac).await;
    got_none(&mut on_alpha).await;

    // `mac` = the local node: anyone may notify it, it may not notify others
    net.node("beta").client().await.ok::<m::BusPublish>(&signal("notify.ping", Some("mac-local"))).await;
    let m = got_one(&mut on_mac).await;
    assert_eq!((m.from.as_str(), m.topic.as_str()), ("beta", "notify.ping"));
    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    let mut ev = relay.events();
    let id = net.node("mac-local").client().await.ok::<m::BusPublish>(&signal("notify.ping", Some("beta"))).await.id;
    let hint = next_event(&mut ev, |e| match e {
        RelayEvent::Denied { id: i, allow_hint, .. } if *i == id => Some(allow_hint.clone()),
        _ => None,
    })
    .await;
    assert_eq!(hint, "mmux relay allow 'mac-local -> beta topic:notify.ping'");
    got_none(&mut on_beta).await;
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_signal_waits_for_the_target_and_is_acked_once() {
    let (net, relay) = start(&["alpha -> beta topic:jobs.*"]).await;
    let (alpha, beta) = (net.node("alpha"), net.node("beta"));
    let mut on_beta = listener(beta, &["jobs.*"]).await;

    // beta drops out of the relay's node set
    net.set.remove("beta");
    assert!(wait_for(T, || relay.state().nodes.iter().all(|n| n.name != "beta")).await);
    let mut ev = relay.events();
    let mut c = alpha.client().await;
    let p = BusPublishParams { durable: true, ..signal("jobs.run", Some("beta")) };
    let r = c.ok::<m::BusPublish>(&p).await;
    assert!(!r.queued, "alpha has a relay, so it is sent (and kept until acked)");
    next_event(&mut ev, |e| matches!(e, RelayEvent::Routed { id, ok: false, .. } if *id == r.id).then_some(())).await;
    got_none(&mut on_beta).await;
    assert_eq!(alpha.daemon.bus.queued(), 1, "not acked while beta is away");

    // beta comes back: delivered once, acked, alpha's queue empties
    net.set.insert("beta", beta.conn.clone());
    let m = got_one(&mut on_beta).await;
    assert_eq!((m.id.as_str(), m.from.as_str(), m.durable), (r.id.as_str(), "alpha", true));
    assert!(wait_for(T, || alpha.daemon.bus.queued() == 0).await, "never acked");
    // a redelivery from alpha (re-attach re-emits pending) must not reach beta twice
    alpha.conn.client().unwrap().shutdown("test: reconnect");
    assert!(wait_for(T, || alpha.daemon.bus.relay_conn().is_some() && relay.state().nodes.iter().all(|n| n.attached)).await);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(inbound(&on_beta).len(), 1, "exactly one bus.inbound");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn config_swap_takes_effect_without_restart() {
    let (net, relay) = start(&[]).await;
    let mut ev = relay.events();
    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    let mut alpha = net.node("alpha").client().await;
    alpha.ok::<m::BusPublish>(&signal("deploy.done", Some("beta"))).await;
    got_none(&mut on_beta).await;

    while ev.try_recv().is_ok() {} // start's own ConfigLoaded (0 rules)
    relay.set_config(cfg(&["alpha -> beta topic:deploy.*"]));
    let n = next_event(&mut ev, |e| match e {
        RelayEvent::ConfigLoaded { rules, .. } => Some(*rules),
        _ => None,
    })
    .await;
    assert_eq!(n, 1);
    assert_eq!(relay.state().rules, ["alpha -> beta topic:deploy.*"]);
    alpha.ok::<m::BusPublish>(&signal("deploy.done", Some("beta"))).await;
    assert_eq!(got_one(&mut on_beta).await.topic, "deploy.done");

    // a broken file keeps the active policy and is reported until the next good one
    relay.config_error("relay.toml:3: bad node");
    assert_eq!(relay.state().config_error.as_deref(), Some("relay.toml:3: bad node"));
    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    alpha.ok::<m::BusPublish>(&signal("deploy.again", Some("beta"))).await;
    got_one(&mut on_beta).await;
    relay.set_config(cfg(&[]));
    assert_eq!(relay.state().config_error, None);
    let mut on_beta = listener(net.node("beta"), &["**"]).await;
    alpha.ok::<m::BusPublish>(&signal("deploy.done", Some("beta"))).await;
    got_none(&mut on_beta).await;
    relay.stop().await;
}

/// A node whose durable queue already holds `msgs` (as a looping hook chain
/// would leave them: hops carried along), connected like the app does.
async fn seeded_node(name: &str, msgs: &[BusMsg]) -> Node {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let mut q = BusQueue::open(&cfg.state_dir).unwrap();
    for m in msgs {
        q.push(m).unwrap();
    }
    drop(q);
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("relay-test-{name}"), backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { name: name.to_owned(), dir, sock, daemon, conn }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hop_limit_stops_a_publish_loop() {
    let looped = |id: &str, hops: u8| BusMsg {
        id: id.into(),
        topic: "loop.ping".into(),
        kind: BusKind::Signal,
        from: "forged".into(),
        to: Some("beta".into()),
        data: Value::from(1),
        durable: true,
        sent_ms: mmux_relay::now_ms(),
        hops,
        ..Default::default()
    };
    let alpha = seeded_node("alpha", &[looped("01LAST0000000000000000000A", MAX_HOPS - 1), looped("01OVER0000000000000000000A", MAX_HOPS)]).await;
    let beta = common::node("beta").await;
    let mut on_beta = listener(&beta, &["loop.*"]).await;
    let set = mmux_relay::StaticNodes::new();
    set.insert("beta", beta.conn.clone());
    let relay = Relay::start(Arc::new(set.clone()), cfg(&["alpha -> beta topic:loop.*"]), "mac");
    let mut ev = relay.events();
    assert!(wait_for(T, || beta.daemon.bus.relay_conn().is_some()).await);
    set.insert("alpha", alpha.conn.clone()); // attach → alpha emits its queue

    let dropped = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id, ok: false, error, .. } if id.starts_with("01OVER") => Some(error.clone()),
        _ => None,
    })
    .await;
    assert_eq!(dropped.as_deref(), Some(format!("dropped: more than {MAX_HOPS} hops").as_str()));
    let m = got_one(&mut on_beta).await;
    assert_eq!((m.id.as_str(), m.hops, m.from.as_str()), ("01LAST0000000000000000000A", MAX_HOPS, "alpha"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(inbound(&on_beta).len(), 1, "the over-limit message never reaches beta");
    assert!(wait_for(T, || alpha.daemon.bus.queued() == 0).await, "both are acked (the dropped one terminally)");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_removal_and_return_are_reported() {
    let (net, relay) = start(&[]).await;
    let mut ev = relay.events();
    net.set.remove("beta");
    next_event(&mut ev, |e| matches!(e, RelayEvent::NodeDetached { node } if node == "beta").then_some(())).await;
    assert!(relay.state().nodes.iter().all(|n| n.name != "beta"));
    net.set.insert("beta", net.node("beta").conn.clone());
    next_event(&mut ev, |e| matches!(e, RelayEvent::NodeAttached { node, .. } if node == "beta").then_some(())).await;
    assert!(wait_for(T, || relay.state().nodes.iter().any(|n| n.name == "beta" && n.attached)).await);
    relay.stop().await;
}

/// `to: "mac"` (what `mmux signal … --to mac` sends) names the local node, as
/// in policy: signals, durable signals and requests addressed to `mac` reach
/// mac-local, and the feed names the real node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn to_mac_reaches_the_local_node() {
    let (net, relay) = start(&["* -> mac topic:notify.*", "alpha -> mac topic:db.*"]).await;
    net.node("mac-local").daemon.bus.set_sinks("test", vec![Arc::new(Db)]);
    let mut ev = relay.events();
    let mut on_mac = listener(net.node("mac-local"), &["notify.*"]).await;
    let mut beta = net.node("beta").client().await;

    let sent = beta.ok::<m::BusPublish>(&signal("notify.ping", Some("mac"))).await;
    let m = got_one(&mut on_mac).await;
    assert_eq!((m.id.as_str(), m.from.as_str()), (sent.id.as_str(), "beta"));
    let r = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id, to, ok, .. } if *id == sent.id => Some((to.clone(), *ok)),
        _ => None,
    })
    .await;
    assert_eq!(r, ("mac-local".into(), true));

    // durable: acked once delivered (no "unknown node mac" parking)
    let d = beta.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..signal("notify.later", Some("mac")) }).await;
    assert!(on_mac.wait_until(T, |c| inbound(c).iter().any(|m| m.id == d.id)).await, "durable to mac not delivered");
    assert!(wait_for(T, || net.node("beta").daemon.bus.queued() == 0).await, "durable to mac never acked");

    // request: served on mac-local, reply comes back to alpha
    let mut alpha = net.node("alpha").client().await;
    let r = alpha.ok::<m::BusPublish>(&request("db.query", "mac")).await;
    let want = Value::Map(vec![(Value::from("from"), Value::from("alpha")), (Value::from("data"), Value::from(7))]);
    assert_eq!(r.reply, Some(want));
    // and the alias does not widen the policy: beta may not query mac
    let e = beta.call::<m::BusPublish>(&request("db.query", "mac")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    relay.stop().await;
}

/// CONTRACTS §13.2: agent signals reach the Mac with no rule in relay.toml (the
/// built-in), `builtin = { agents = false }` denies them, and `state().rules`
/// stays the user's `allow` list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn builtin_agent_rule_reaches_the_mac_until_turned_off() {
    let (net, relay) = start(&[]).await;
    assert!(relay.state().rules.is_empty(), "built-ins are not user rules");
    let mut on_mac = listener(net.node("mac-local"), &["agent.*", "notify.*"]).await;
    let mut alpha = net.node("alpha").client().await;
    alpha.ok::<m::BusPublish>(&signal("agent.state", Some("mac"))).await;
    assert_eq!(got_one(&mut on_mac).await.topic, "agent.state");
    alpha.ok::<m::BusPublish>(&signal("notify.agent", Some("mac"))).await;
    assert!(on_mac.wait_until(T, |c| inbound(c).iter().any(|m| m.topic == "notify.agent")).await, "notify.agent");

    relay.set_config(policy::parse("builtin = { agents = false }\n").unwrap());
    let mut on_mac = listener(net.node("mac-local"), &["agent.*"]).await;
    let mut ev = relay.events();
    let id = alpha.ok::<m::BusPublish>(&signal("agent.state", Some("mac"))).await.id;
    let hint = next_event(&mut ev, |e| match e {
        RelayEvent::Denied { id: i, allow_hint, .. } if *i == id => Some(allow_hint.clone()),
        _ => None,
    })
    .await;
    assert_eq!(hint, "mmux relay allow 'alpha -> mac-local topic:agent.state'");
    got_none(&mut on_mac).await;
    relay.stop().await;
}

/// A signal the origin already dispatched locally (`local_done`, the daemon's
/// `agent.state` copy toward `mac`) is never delivered back to it: no double copy
/// on the Mac's own daemon; durable copies are still acked. Every other signal to
/// the origin (`mmux signal X --to mac` on the Mac) is delivered back, exactly once.
/// Requests are not echoes and are served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_echo_back_to_the_sender() {
    let (net, relay) = start(&["* -> mac topic:notify.*", "* -> * topic:db.*"]).await;
    let mac = net.node("mac-local");
    mac.daemon.bus.set_sinks("test", vec![Arc::new(Db)]);
    let mut on_mac = listener(mac, &["agent.*", "notify.*"]).await;
    let mut c = mac.client().await;
    let mut ev = relay.events();

    let done = |p: BusPublishParams| BusPublishParams { local_done: true, ..p };
    let a = c.ok::<m::BusPublish>(&done(signal("agent.state", Some("mac")))).await;
    let n = c.ok::<m::BusPublish>(&done(signal("notify.x", Some("mac")))).await;
    let d = c.ok::<m::BusPublish>(&done(BusPublishParams { durable: true, ..signal("notify.later", Some("mac")) })).await;
    assert!(wait_for(T, || mac.daemon.bus.queued() == 0).await, "durable to self never acked");
    got_none(&mut on_mac).await;
    let ids = [a.id, n.id, d.id];
    let feed = relay.state().feed;
    assert!(!feed.iter().any(|f| matches!(&f.event, RelayEvent::Routed { id, ok: true, .. } if ids.contains(id))), "echo routed: {feed:?}");

    // without `local_done`: `mmux signal notify.y --to mac` on the Mac reaches its own listeners once
    let y = c.ok::<m::BusPublish>(&signal("notify.y", Some("mac"))).await;
    let got = got_one(&mut on_mac).await;
    assert_eq!((got.id.as_str(), got.topic.as_str(), got.from.as_str(), got.local_done), (y.id.as_str(), "notify.y", "mac-local", false));
    let z = c.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..signal("notify.z", Some("mac")) }).await;
    assert!(on_mac.wait_until(T, |c| inbound(c).len() == 2).await, "durable to self not delivered: {:?}", inbound(&on_mac));
    assert!(wait_for(T, || mac.daemon.bus.queued() == 0).await, "durable to self never acked");
    on_mac.wait_until(Duration::from_millis(300), |_| false).await;
    let got: Vec<String> = inbound(&on_mac).into_iter().map(|m| m.id).collect();
    assert_eq!(got, vec![y.id, z.id], "each exactly once");

    // a request to self still gets served (and its reply)
    let r = c.ok::<m::BusPublish>(&request("db.query", "mac")).await;
    assert_eq!(r.reply, Some(Value::Map(vec![(Value::from("from"), Value::from("mac-local")), (Value::from("data"), Value::from(7))])));
    // and other nodes still get the Mac's signals
    let mut on_beta = listener(net.node("beta"), &["db.*"]).await;
    c.ok::<m::BusPublish>(&signal("db.x", Some("beta"))).await;
    assert_eq!(got_one(&mut on_beta).await.from, "mac-local");
    let _ = next_event(&mut ev, |e| matches!(e, RelayEvent::Routed { to, ok: true, .. } if to == "beta").then_some(())).await;
    relay.stop().await;
}
