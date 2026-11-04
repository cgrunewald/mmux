//! Walking skeleton (bead 02): one signal from a process on node `alpha` to a
//! listener on node `beta`, through the relay.
//!
//! ```text
//!  mmux signal demo.ping '{"n":1}' --to beta      (MMUXD_SOCKET = alpha)
//!    └─ bus.publish ─► alpha mmuxd ─ bus.outbound ─► Relay (from := alpha, allow-all)
//!                                                     └─ bus.deliver ─► beta mmuxd
//!  mmux listen 'demo.*' --once --json ◄─ bus.inbound ──────────────────┘ (MMUXD_SOCKET = beta)
//! ```

mod common;

use std::{process::Stdio, sync::Arc, time::Duration};

use common::{mmux_bin, node, wait_for, Net, T};
use mmux_proto::{
    events::t,
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    Value,
};
use mmux_relay::{Nodes, Relay, RelayEvent};
use mmuxd::testclient::TestClient;

fn ping(to: Option<&str>) -> BusPublishParams {
    BusPublishParams {
        topic: "demo.ping".into(),
        kind: BusKind::Signal,
        to: to.map(str::to_owned),
        data: Value::Map(vec![(Value::from("n"), Value::from(1))]),
        ..Default::default()
    }
}

async fn listen(c: &mut TestClient, patterns: &[&str]) {
    c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|s| s.to_string()).collect() }).await;
}

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

async fn net_with_relay() -> (Net, Relay) {
    let net = Net::start(&["alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, mmux_relay::policy::parse("allow = [\"* -> * topic:demo.**\"]").expect("allow-all demo config"), "mac");
    net.wait_attached().await;
    (net, relay)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_process_signal_reaches_only_the_target_listener() {
    let (net, relay) = net_with_relay().await;
    let mut feed = relay.events();
    let mut on_beta = net.node("beta").client().await;
    let mut on_alpha = net.node("alpha").client().await;
    listen(&mut on_beta, &["demo.*"]).await;
    listen(&mut on_alpha, &["demo.*"]).await;

    let mut sender = net.node("alpha").client().await;
    let r = sender.ok::<m::BusPublish>(&ping(Some("beta"))).await;
    assert!(!r.queued);

    assert!(on_beta.wait_until(T, |c| !inbound(c).is_empty()).await, "beta never got bus.inbound");
    let got = inbound(&on_beta);
    assert_eq!(got.len(), 1);
    let msg = &got[0];
    assert_eq!((msg.id.as_str(), msg.topic.as_str(), msg.from.as_str(), msg.to.as_deref()), (r.id.as_str(), "demo.ping", "alpha", Some("beta")));
    assert_eq!(msg.hops, 1, "the relay counts one hop");
    assert_eq!(msg.data, Value::Map(vec![(Value::from("n"), Value::from(1))]));

    // alpha (the sender) must not see a message addressed to beta
    assert!(!on_alpha.wait_until(Duration::from_millis(300), |c| !inbound(c).is_empty()).await, "alpha got beta's message");

    // the relay reports the delivery
    let routed = tokio::time::timeout(T, async {
        loop {
            if let RelayEvent::Routed { id, from, to, ok, .. } = feed.recv().await.unwrap() {
                if id == r.id {
                    return (from, to, ok);
                }
            }
        }
    })
    .await
    .expect("no Routed event");
    assert_eq!(routed, ("alpha".into(), "beta".into(), true));
    let st = relay.state();
    assert!(st.nodes.iter().all(|n| n.attached), "{:?}", st.nodes);
    assert_eq!(st.nodes.len(), 2);
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broadcast_goes_to_every_other_node_not_the_origin() {
    let (net, relay) = net_with_relay().await;
    let mut on_beta = net.node("beta").client().await;
    let mut on_alpha = net.node("alpha").client().await;
    listen(&mut on_beta, &["demo.**"]).await;
    listen(&mut on_alpha, &["demo.**"]).await;
    let mut sender = net.node("alpha").client().await;
    sender.ok::<m::BusPublish>(&ping(None)).await;
    assert!(on_beta.wait_until(T, |c| !inbound(c).is_empty()).await, "beta never got the broadcast");
    assert_eq!(inbound(&on_beta)[0].from, "alpha");
    assert!(!on_alpha.wait_until(Duration::from_millis(300), |c| !inbound(c).is_empty()).await, "origin got its own broadcast");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reattaches_after_the_relay_connection_drops() {
    let (net, relay) = net_with_relay().await;
    let beta = net.node("beta");
    let first = beta.daemon.bus.relay_conn().unwrap();
    // Kill the relay's connection to beta: HostConn reconnects, the router attaches again.
    beta.conn.client().unwrap().shutdown("test: drop");
    assert!(wait_for(T, || beta.daemon.bus.relay_conn().is_some_and(|c| c != first)).await, "beta was never re-attached");
    let mut on_beta = beta.client().await;
    listen(&mut on_beta, &["demo.*"]).await;
    let mut sender = net.node("alpha").client().await;
    sender.ok::<m::BusPublish>(&ping(Some("beta"))).await;
    assert!(on_beta.wait_until(T, |c| !inbound(c).is_empty()).await, "no delivery after re-attach");
    relay.stop().await;
}

/// The real `mmux` binary on both ends, talking to each node via `$MMUXD_SOCKET`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mmux_signal_to_mmux_listen_through_the_relay() {
    let bin = tokio::task::spawn_blocking(mmux_bin).await.unwrap();
    let (net, relay) = net_with_relay().await;
    let alpha = net.node("alpha").sock.clone();
    let beta = net.node("beta").sock.clone();

    let listener = tokio::process::Command::new(&bin)
        .args(["listen", "demo.*", "--once", "--json"])
        .env("MMUXD_SOCKET", &beta)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let out = tokio::spawn(listener.wait_with_output());

    // The listener registers asynchronously: signal until it has printed one line and exited.
    let deadline = tokio::time::Instant::now() + T;
    while !out.is_finished() {
        assert!(tokio::time::Instant::now() < deadline, "mmux listen never received the signal");
        let s = tokio::process::Command::new(&bin)
            .args(["signal", "demo.ping", r#"{"n":1}"#, "--to", "beta"])
            .env("MMUXD_SOCKET", &alpha)
            .output()
            .await
            .unwrap();
        assert_eq!(s.status.code(), Some(0), "mmux signal: {}", String::from_utf8_lossy(&s.stderr));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let out = out.await.unwrap().unwrap();
    assert!(out.status.success(), "mmux listen: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1, "--once prints one line: {text}");
    assert!(text.contains(r#""from":"alpha""#), "{text}");
    assert!(text.contains(r#""data":{"n":1}"#), "{text}");
    assert!(text.contains(r#""topic":"demo.ping""#), "{text}");
    relay.stop().await;
}

/// A node with no relay attached: a plain signal fails with exit 4 (relay down).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mmux_signal_without_a_relay_exits_4() {
    let bin = tokio::task::spawn_blocking(mmux_bin).await.unwrap();
    let lone = node("lone").await;
    let s = tokio::process::Command::new(&bin).args(["signal", "demo.ping", "--to", "beta"]).env("MMUXD_SOCKET", &lone.sock).output().await.unwrap();
    assert_eq!(s.status.code(), Some(4), "stderr: {}", String::from_utf8_lossy(&s.stderr));
    let s = tokio::process::Command::new(&bin).args(["signal", "Bad..topic"]).env("MMUXD_SOCKET", &lone.sock).output().await.unwrap();
    assert_eq!(s.status.code(), Some(2), "invalid topic is a usage error");
}
