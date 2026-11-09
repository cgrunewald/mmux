//! Bridges (bead 11): alpha listens on 127.0.0.1:P, each accepted connection
//! is spliced through the relay to an echo server on beta's 127.0.0.1:Q.
//!
//! ```text
//!  TCP client ─► alpha 127.0.0.1:P ══ relay.accepted ══► Relay("mac") ══ portfwd ══► beta ─► echo 127.0.0.1:Q
//! ```

mod common;

use std::{sync::Arc, time::Duration};

use common::{wait_for, Net, T};
use mmux_relay::{policy, BridgeState, Nodes, Relay, RelayConfig, RelayEvent};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::broadcast,
};

const MIB: usize = 1024 * 1024;

/// relay.toml text → config: `rules` + one bridge `pg` alpha:P → beta:Q.
fn cfg(rules: &[&str], p: u16, q: u16) -> RelayConfig {
    let list: Vec<String> = rules.iter().map(|r| format!("{r:?}")).collect();
    let text = format!("allow = [{}]\n\n[[bridge]]\nid = \"pg\"\nfrom = \"alpha:{p}\"\nto = \"beta:{q}\"\n", list.join(", "));
    policy::parse(&text).unwrap()
}

/// A free 127.0.0.1 port (bound, then released) for the bridge to listen on, below every OS's ephemeral
/// range (Linux 32768+, macOS 49152+). A port from `bind(:0)` is itself ephemeral: between its release and
/// the bridge's own bind, a parallel test's `connect` could take it as a source port and the bridge then
/// failed `listen on alpha:P` (seen on Linux CI as BridgeUp never coming).
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = (std::process::id() % 6_000) as u16 * 2; // spread concurrent test processes
    for _ in 0..12_000 {
        let port = 20_000 + (start + NEXT.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in 20000..32000");
}

/// Echo server on 127.0.0.1 (stands in for a service on beta); returns its port.
async fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let (mut r, mut w) = s.into_split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = w.shutdown().await;
            });
        }
    });
    port
}

struct Setup {
    net: Net,
    relay: Relay,
    p: u16,
    q: u16,
    ev: broadcast::Receiver<RelayEvent>,
}

async fn start(rules: &[&str]) -> Setup {
    let q = echo_server().await;
    let p = free_port();
    let net = Net::start(&["alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let rules: Vec<String> = rules.iter().map(|r| r.replace("{Q}", &q.to_string())).collect();
    let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
    let relay = Relay::start(nodes, cfg(&rules, p, q), "mac");
    let ev = relay.events();
    net.wait_attached().await;
    Setup { net, relay, p, q, ev }
}

fn bridge(relay: &Relay) -> BridgeState { relay.state().bridges.into_iter().find(|b| b.id == "pg").expect("bridge pg in state") }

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

/// pg is up: its `BridgeUp` event, or the relay's state (an event sent before `rx` subscribed is not
/// replayed). On timeout, the bridge and the relay's feed say why.
async fn bridge_up(rx: &mut broadcast::Receiver<RelayEvent>, relay: &Relay) {
    let got = tokio::time::timeout(T, async {
        loop {
            if bridge(relay).up {
                return;
            }
            match tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
                Ok(Ok(RelayEvent::BridgeUp { id })) if id == "pg" => return,
                Ok(Err(broadcast::error::RecvError::Closed)) => panic!("relay events closed"),
                _ => {}
            }
        }
    })
    .await;
    if got.is_err() {
        let st = relay.state();
        panic!("pg never came up: {:?}\nfeed: {:#?}", bridge(relay), st.feed);
    }
}

async fn bridge_down(rx: &mut broadcast::Receiver<RelayEvent>) -> String {
    next_event(rx, |e| match e {
        RelayEvent::BridgeDown { id, reason } if id == "pg" => Some(reason.clone()),
        _ => None,
    })
    .await
}

/// Connection `i`'s bytes (distinct per connection, so cross-talk shows).
fn pattern(i: usize, len: usize) -> Vec<u8> { (0..len).map(|j| ((j * 31 + i * 101 + j / 4093) % 251) as u8).collect() }

/// Send `len` bytes through the bridge on `p` and read the echo back,
/// concurrently. No half-close: a PORTFWD CLOSE ends both directions.
async fn round_trip(p: u16, i: usize, len: usize) {
    let s = TcpStream::connect(("127.0.0.1", p)).await.unwrap();
    let (mut r, mut w) = s.into_split();
    let out = pattern(i, len);
    let send = {
        let out = out.clone();
        tokio::spawn(async move {
            w.write_all(&out).await.unwrap();
            w
        })
    };
    let mut back = vec![0u8; len];
    tokio::time::timeout(Duration::from_secs(90), r.read_exact(&mut back)).await.unwrap_or_else(|_| panic!("conn {i}: echo stalled")).unwrap();
    drop(send.await.unwrap());
    assert!(back == out, "conn {i}: echoed bytes differ (cross-talk or corruption)");
}

/// A connection the bridge accepts and closes: EOF (or reset) within `limit`.
async fn closes_within(p: u16, limit: Duration) {
    let t0 = std::time::Instant::now();
    let mut s = TcpStream::connect(("127.0.0.1", p)).await.expect("alpha still listens");
    let _ = s.write_all(b"hello?").await;
    let mut buf = [0u8; 64];
    let r = tokio::time::timeout(limit, s.read(&mut buf)).await.expect("connection was not closed promptly");
    assert!(matches!(r, Ok(0) | Err(_)), "got bytes from a dead bridge: {r:?}");
    assert!(t0.elapsed() < limit);
}

async fn refused(p: u16) -> bool { TcpStream::connect(("127.0.0.1", p)).await.is_err() }

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sixteen_connections_move_3mib_each_way_without_cross_talk() {
    let mut s = start(&["alpha -> beta port:{Q}"]).await;
    bridge_up(&mut s.ev, &s.relay).await;
    let b = bridge(&s.relay);
    assert!(b.up && b.error.is_none(), "{b:?}");
    assert_eq!((b.from.clone(), b.to.clone()), (format!("alpha:{}", s.p), format!("beta:{}", s.q)));

    let runs: Vec<_> = (0..16).map(|i| tokio::spawn(round_trip(s.p, i, 3 * MIB))).collect();
    tokio::time::timeout(Duration::from_secs(120), async {
        for r in runs {
            r.await.unwrap();
        }
    })
    .await
    .expect("16 × 3 MiB did not finish");

    let total = (16 * 3 * MIB) as u64;
    assert!(wait_for(T, || bridge(&s.relay).active == 0).await, "{:?}", bridge(&s.relay));
    let b = bridge(&s.relay);
    assert_eq!((b.total, b.bytes_up, b.bytes_down), (16, total, total), "{b:?}");

    // the listener is on alpha's loopback only
    let lan = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect("192.0.2.1:9").map(|_| u)).and_then(|u| u.local_addr()).map(|a| a.ip());
    if let Ok(ip) = lan {
        if !ip.is_loopback() && !ip.is_unspecified() {
            assert!(TcpStream::connect((ip, s.p)).await.is_err(), "bridge listener reachable on {ip}");
        }
    }
    s.relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_port_rule_means_denied_and_nothing_listens_until_set_config_allows_it() {
    // a topic rule for the same edge does not grant ports
    let mut s = start(&["alpha -> beta topic:**"]).await;
    let (what, hint) = next_event(&mut s.ev, |e| match e {
        RelayEvent::Denied { id, from, to, what, allow_hint, .. } if id == "pg" => {
            assert_eq!((from.as_str(), to.as_str()), ("alpha", "beta"));
            Some((what.clone(), allow_hint.clone()))
        }
        RelayEvent::BridgeUp { id } if id == "pg" => panic!("denied bridge came up"),
        _ => None,
    })
    .await;
    assert_eq!(what, format!("port:{}", s.q));
    assert_eq!(hint, format!("mmux relay allow 'alpha -> beta port:{}'", s.q));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(refused(s.p).await, "nothing may listen on alpha:{}", s.p);
    let b = bridge(&s.relay);
    assert!(!b.up && b.error.as_deref().is_some_and(|e| e.contains("denied")), "{b:?}");

    // adding the rule brings it up without a restart
    s.relay.set_config(cfg(&["alpha -> beta topic:**", &format!("alpha -> beta port:{}", s.q)], s.p, s.q));
    bridge_up(&mut s.ev, &s.relay).await;
    round_trip(s.p, 1, 64 * 1024).await;

    // removing it again: down, listener gone
    s.relay.set_config(cfg(&["alpha -> beta topic:**"], s.p, s.q));
    assert!(bridge_down(&mut s.ev).await.contains("denied"));
    assert!(wait_for(T, || std::net::TcpStream::connect(("127.0.0.1", s.p)).is_err()).await, "listener survived the denial");
    s.relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn target_gone_closes_new_connections_then_recovers() {
    let mut s = start(&["alpha -> beta port:{Q}"]).await;
    bridge_up(&mut s.ev, &s.relay).await;

    s.net.set.remove("beta");
    assert!(bridge_down(&mut s.ev).await.contains("beta"));
    assert!(!bridge(&s.relay).up);
    closes_within(s.p, Duration::from_secs(3)).await;

    s.net.set.insert("beta", s.net.node("beta").conn.clone());
    bridge_up(&mut s.ev, &s.relay).await;
    round_trip(s.p, 2, 256 * 1024).await;
    s.relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn from_node_reconnect_listens_again() {
    let mut s = start(&["alpha -> beta port:{Q}"]).await;
    bridge_up(&mut s.ev, &s.relay).await;
    let old = s.net.node("alpha").daemon.bus.relay_conn();
    s.net.node("alpha").conn.client().unwrap().shutdown("test: reconnect");
    bridge_down(&mut s.ev).await;
    bridge_up(&mut s.ev, &s.relay).await;
    assert_ne!(s.net.node("alpha").daemon.bus.relay_conn(), old, "alpha re-attached on a new connection");
    round_trip(s.p, 3, 256 * 1024).await;
    s.relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_closes_live_connections_and_unlistens() {
    let mut s = start(&["alpha -> beta port:{Q}"]).await;
    bridge_up(&mut s.ev, &s.relay).await;

    let mut c = TcpStream::connect(("127.0.0.1", s.p)).await.unwrap();
    c.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    tokio::time::timeout(T, c.read_exact(&mut buf)).await.unwrap().unwrap();
    assert_eq!(&buf, b"ping");
    assert!(wait_for(T, || bridge(&s.relay).active == 1).await);

    s.relay.kill_bridge("pg");
    assert_eq!(bridge_down(&mut s.ev).await, "killed");
    let mut rest = [0u8; 16];
    let r = tokio::time::timeout(Duration::from_secs(3), c.read(&mut rest)).await.expect("live connection not closed by kill");
    assert!(matches!(r, Ok(0) | Err(_)), "{r:?}");
    assert!(wait_for(T, || std::net::TcpStream::connect(("127.0.0.1", s.p)).is_err()).await, "still listening after kill");
    let b = bridge(&s.relay);
    assert_eq!((b.up, b.active, b.total, b.bytes_up, b.bytes_down), (false, 0, 1, 4, 4), "{b:?}");

    // configure brings a killed bridge back
    s.relay.set_config(cfg(&[&format!("alpha -> beta port:{}", s.q)], s.p, s.q));
    bridge_up(&mut s.ev, &s.relay).await;
    round_trip(s.p, 4, 1024).await;
    s.relay.stop().await;
}

/// A client that half-closes (or a node that sends CLOSE at EOF) still gets
/// its socket closed: the relay's `ChanStream::close` answers the daemon's
/// CLOSE, so alpha's channel and listener slot are freed. 300 sequential
/// connections (> `rport::MAX_CHANNELS` = 256) prove no slot leaks, and each
/// socket closes well inside the daemon's own `EOF_GRACE` backstop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_eof_closes_the_connection_on_both_sides() {
    let mut s = start(&["alpha -> beta port:{Q}"]).await;
    bridge_up(&mut s.ev, &s.relay).await;
    let n = 300;
    assert!(n > mmuxd::rport::MAX_CHANNELS);
    let prompt = Duration::from_secs(2);
    assert!(prompt < mmuxd::streams::EOF_GRACE);
    for i in 0..n {
        let mut c = TcpStream::connect(("127.0.0.1", s.p)).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        tokio::time::timeout(T, c.read_exact(&mut buf)).await.unwrap_or_else(|_| panic!("conn {i}: no echo (listener slots leaked?)")).unwrap();
        c.shutdown().await.unwrap(); // EOF from the client: alpha CLOSEs its channel
        let mut rest = Vec::new();
        let r = tokio::time::timeout(prompt, c.read_to_end(&mut rest)).await;
        assert!(r.is_ok(), "conn {i}: alpha did not close the socket within {prompt:?} of the client's EOF");
    }
    assert!(wait_for(T, || bridge(&s.relay).active == 0).await, "{:?}", bridge(&s.relay));
    assert_eq!(bridge(&s.relay).total, n as u64);
    s.relay.stop().await;
}

/// `mac` rules follow the local node. Rule `mac -> beta port:Q`, bridge
/// alpha → beta: up while alpha is local. When gamma becomes the local node
/// (it re-attaches), the router rebuilds the policy and every bridge is
/// re-checked: pg is denied although it does not touch gamma. Making alpha
/// local again (gamma detaches) brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_node_change_rechecks_bridges_that_do_not_touch_it() {
    let q = echo_server().await;
    let p = free_port();
    let net = Net::start(&["alpha", "beta", "gamma"]).await;
    net.set.set_local("alpha");
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, cfg(&[&format!("mac -> beta port:{q}")], p, q), "mac");
    let mut ev = relay.events();
    net.wait_attached().await;
    bridge_up(&mut ev, &relay).await;
    round_trip(p, 1, 1024).await;

    let gamma = net.node("gamma").conn.clone();
    net.set.remove("gamma");
    next_event(&mut ev, |e| matches!(e, RelayEvent::NodeDetached { node } if node == "gamma").then_some(())).await;
    net.set.set_local("gamma");
    net.set.insert("gamma", gamma.clone());
    let what = next_event(&mut ev, |e| match e {
        RelayEvent::Denied { id, what, .. } if id == "pg" => Some(what.clone()),
        _ => None,
    })
    .await;
    assert_eq!(what, format!("port:{q}"));
    assert!(bridge(&relay).error.as_deref().is_some_and(|e| e.contains("denied")), "{:?}", bridge(&relay));
    assert!(wait_for(T, || std::net::TcpStream::connect(("127.0.0.1", p)).is_err()).await, "alpha still listens for a denied bridge");

    net.set.set_local("alpha");
    net.set.remove("gamma");
    bridge_up(&mut ev, &relay).await;
    round_trip(p, 2, 1024).await;
    relay.stop().await;
}

/// alpha → beta, alpha local and the rule names `mac`. The local node then
/// moves to gamma, which is already attached: no attach/detach follows, so
/// only the router's `rebuild_policy` → `Bridges::recheck` can notice that
/// `mac -> beta` no longer covers alpha. Moving it back brings pg up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_moves_to_an_attached_node_rechecks_bridges() {
    let q = echo_server().await;
    let p = free_port();
    let net = Net::start(&["alpha", "beta", "gamma"]).await;
    net.set.set_local("alpha");
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, cfg(&[&format!("mac -> beta port:{q}")], p, q), "mac");
    let mut ev = relay.events();
    net.wait_attached().await;
    bridge_up(&mut ev, &relay).await;
    assert!(wait_for(T, || relay.state().nodes.iter().filter(|n| n.attached).count() == 3).await);

    net.set.set_local("gamma"); // gamma is attached already
    let what = next_event(&mut ev, |e| match e {
        RelayEvent::Denied { id, what, .. } if id == "pg" => Some(what.clone()),
        _ => None,
    })
    .await;
    assert_eq!(what, format!("port:{q}"));
    assert!(wait_for(T, || std::net::TcpStream::connect(("127.0.0.1", p)).is_err()).await, "alpha still listens for a denied bridge");

    net.set.set_local("alpha");
    bridge_up(&mut ev, &relay).await;
    round_trip(p, 1, 1024).await;
    relay.stop().await;
}

/// A bridge endpoint written `mac` is the local node (as in policy): `to =
/// "mac:Q"` with beta local splices to beta's echo server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mac_endpoint_resolves_to_the_local_node() {
    let q = echo_server().await;
    let p = free_port();
    let net = Net::start(&["alpha", "beta"]).await;
    net.set.set_local("beta");
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let text = format!("allow = [\"alpha -> mac port:{q}\"]\n\n[[bridge]]\nid = \"pg\"\nfrom = \"alpha:{p}\"\nto = \"mac:{q}\"\n");
    let relay = Relay::start(nodes, policy::parse(&text).unwrap(), "mac");
    let mut ev = relay.events();
    net.wait_attached().await;
    bridge_up(&mut ev, &relay).await;
    assert_eq!(bridge(&relay).to, format!("beta:{q}"));
    round_trip(p, 1, 64 * 1024).await;
    relay.stop().await;
}

/// Both ends attach at start: the to-node's attach re-checks pg while the
/// from-node's `relay.listen` is still in flight. No second listen may race
/// it into `AddrInUse` and report the live bridge down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_reports_no_spurious_listen_failure() {
    for round in 0..10 {
        let s = start(&["alpha -> beta port:{Q}"]).await;
        let mut ev = s.ev;
        bridge_up(&mut ev, &s.relay).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(e) = ev.try_recv() {
            if let RelayEvent::BridgeDown { reason, .. } = e {
                panic!("round {round}: spurious BridgeDown after up: {reason}");
            }
        }
        let down: Vec<String> = s
            .relay
            .state()
            .feed
            .iter()
            .filter_map(|f| match &f.event {
                RelayEvent::BridgeDown { reason, .. } if reason.contains("listen on") => Some(reason.clone()),
                _ => None,
            })
            .collect();
        assert!(down.is_empty(), "round {round}: {down:?}");
        assert!(bridge(&s.relay).up, "round {round}: {:?}", bridge(&s.relay));
        round_trip(s.p, round, 1024).await;
        s.relay.stop().await;
        drop(s.net);
    }
}
