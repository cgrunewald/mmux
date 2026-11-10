//! Bridge listeners (bead 06, harness/CONTRACTS.md "Bridge channels"): a raw
//! framed client plays the relay against a real in-process mmuxd.
//! `relay.listen` → TCP connect → `relay.accepted` → bytes both ways past the
//! 512 KiB windows → close from each side; authorization; idempotency;
//! listener dies with the relay connection; loopback-only bind; the
//! per-listener channel cap.

mod common;

use std::{collections::HashSet, time::Duration};

use common::*;
use mmux_proto::{
    error::ErrorCode,
    events::t,
    frame::{Frame, FrameKind},
    methods::m,
    relay::{RelayAttachParams, RelayListenParams, RelayUnlistenParams},
    ChannelId,
};
use mmuxd::testclient::{TestClient, WINDOW};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

/// Connect a client and make it the daemon's relay (`relay.attach`).
async fn relay_client(env: &Env) -> TestClient {
    let mut c = env.client().await;
    c.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() }).await;
    c
}

async fn listen(c: &mut TestClient, id: &str, port: u16) -> Result<u16, mmux_proto::error::RpcError> {
    c.call::<m::RelayListen>(&RelayListenParams { id: id.into(), port }).await.unwrap().map(|r| r.port)
}

/// Wait for the next `relay.accepted` with a channel not in `seen`.
async fn accepted(c: &mut TestClient, seen: &mut HashSet<ChannelId>) -> (String, ChannelId, u16) {
    let mut got = None;
    assert!(
        c.wait_until(T, |c| {
            got = c.events.iter().filter_map(|e| e.decode::<t::RelayAccepted>().ok()).find(|a| !seen.contains(&a.channel));
            got.is_some()
        })
        .await,
        "relay.accepted"
    );
    let a = got.unwrap();
    seen.insert(a.channel);
    (a.listener, a.channel, a.port)
}

/// CREDIT the daemon granted on `ch` so far (it starts the window itself).
fn granted(c: &TestClient, ch: ChannelId) -> u64 { c.chan(ch).raw.iter().filter(|f| f.kind == FrameKind::Credit).filter_map(|f| f.as_credit()).map(u64::from).sum() }

fn pattern(seed: u32, n: usize) -> Vec<u8> { (0..n as u32).map(|i| (i.wrapping_mul(2654435761).wrapping_add(seed) >> 13) as u8).collect() }

/// Send `data` on `ch` as PORTFWD, never past the daemon's CREDIT.
async fn send_within_credit(c: &mut TestClient, ch: ChannelId, data: &[u8]) {
    let mut sent = 0u64;
    for chunk in data.chunks(32 * 1024) {
        let need = sent + chunk.len() as u64;
        assert!(c.wait_until(Duration::from_secs(5), |c| granted(c, ch) >= need).await, "daemon CREDIT stalled at {} (sent {sent})", granted(c, ch));
        c.send(Frame::portfwd(ch, chunk.to_vec())).await.unwrap();
        sent = need;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_channel_bytes_both_ways_and_close() {
    let env = start().await;
    let mut r = relay_client(&env).await;
    let port = listen(&mut r, "pg", 0).await.unwrap();
    assert_ne!(port, 0);
    assert_eq!(env.daemon.rports.port("pg"), Some(port));

    // A TCP client on the node connects to the bridge port.
    let mut seen = HashSet::new();
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert_eq!(tcp.peer_addr().unwrap().ip(), std::net::Ipv4Addr::LOCALHOST, "bind is 127.0.0.1");
    let (listener, ch, p) = accepted(&mut r, &mut seen).await;
    assert_eq!((listener.as_str(), p), ("pg", port));
    assert!(r.wait_until(T, |c| granted(c, ch) >= u64::from(WINDOW)).await, "initial window granted");
    // We grant the daemon our window (as Client::open_channel does); the
    // test client tops it up per PORTFWD frame received.
    r.credit(ch, WINDOW).await.unwrap();

    // node → relay: 1.5 MiB, past our 512 KiB window.
    let (mut tr, mut tw) = tcp.into_split();
    let up = pattern(1, 3 << 19);
    let up2 = up.clone();
    let wr = tokio::spawn(async move {
        tw.write_all(&up2).await.unwrap();
        tw
    });
    assert!(r.wait_until(T, |c| c.chan(ch).data.len() >= up.len()).await, "got {} of {}", r.chan(ch).data.len(), up.len());
    assert!(r.chan(ch).data == up, "node → relay bytes intact");
    let mut tw = wr.await.unwrap();

    // relay → node: 1.5 MiB, only within the daemon's CREDIT (> PORTFWD_WINDOW).
    let down = pattern(2, 3 << 19);
    let n = down.len();
    let rd = tokio::spawn(async move {
        let mut got = vec![0u8; n];
        tr.read_exact(&mut got).await.unwrap();
        (tr, got)
    });
    send_within_credit(&mut r, ch, &down).await;
    let (mut tr, got) = tokio::time::timeout(T, rd).await.expect("relay → node timed out").unwrap();
    assert!(got == down, "relay → node bytes intact");
    assert!(granted(&r, ch) > u64::from(WINDOW), "CREDIT beyond the first window");

    // Close from the node side: EOF → CLOSE to the relay.
    tw.shutdown().await.unwrap();
    assert!(r.wait_until(T, |c| c.chan(ch).closed.is_some()).await, "node EOF closes the channel");
    r.send(Frame::close(ch, &Default::default()).unwrap()).await.unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(T, tr.read_to_end(&mut rest)).await.expect("socket ends after relay CLOSE").unwrap();

    // Close from the relay side: CLOSE → the TCP socket ends.
    let mut tcp2 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (_, ch2, _) = accepted(&mut r, &mut seen).await;
    assert_ne!(ch2, ch);
    r.send(Frame::close(ch2, &Default::default()).unwrap()).await.unwrap();
    let mut rest = Vec::new();
    let res = tokio::time::timeout(T, tcp2.read_to_end(&mut rest)).await.expect("relay CLOSE ends the TCP connection");
    assert!(res.is_err() || rest.is_empty(), "nothing after close: {res:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn listen_needs_the_relay_and_is_idempotent_per_id() {
    let env = start().await;
    let mut other = env.client().await;
    let e = listen(&mut other, "x", 0).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e}");
    let e = other.call::<m::RelayUnlisten>(&RelayUnlistenParams { id: "x".into() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e}");
    assert_eq!(env.daemon.rports.port("x"), None);

    let mut r = relay_client(&env).await;
    let p1 = listen(&mut r, "a", 0).await.unwrap();
    assert_eq!(listen(&mut r, "a", 0).await.unwrap(), p1, "same id → same port");
    assert_eq!(listen(&mut r, "a", p1).await.unwrap(), p1, "same id and port → same port");
    let p2 = listen(&mut r, "b", 0).await.unwrap();
    assert_ne!(p1, p2);
    // The non-relay is still refused while a relay is attached.
    assert_eq!(listen(&mut other, "a", 0).await.unwrap_err().code, ErrorCode::PermissionDenied);

    // unlisten closes it: connect refused.
    r.ok::<m::RelayUnlisten>(&RelayUnlistenParams { id: "a".into() }).await;
    assert!(refused(p1).await, "unlisten closes the listener");
    assert!(TcpStream::connect(("127.0.0.1", p2)).await.is_ok(), "other listener unaffected");
}

/// Poll until connecting to `port` is refused (the accept task aborts async).
async fn refused(port: u16) -> bool {
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn relay_disconnect_closes_listener_and_bind_is_loopback() {
    let env = start().await;
    let mut r = relay_client(&env).await;
    let port = listen(&mut r, "pg", 0).await.unwrap();
    // Loopback only: nothing answers on another local interface address.
    let lan = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").map(|_| s)).and_then(|s| s.local_addr()).map(|a| a.ip());
    if let Ok(ip) = lan {
        if !ip.is_loopback() && !ip.is_unspecified() {
            assert!(TcpStream::connect((ip, port)).await.is_err(), "{ip}:{port} must not accept");
        }
    }
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut seen = HashSet::new();
    let _ = accepted(&mut r, &mut seen).await;
    drop(r);
    assert!(refused(port).await, "relay gone → listener closed");
    // The open channel died with the connection too: the socket ends.
    let mut tcp = tcp;
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(T, tcp.read_to_end(&mut rest)).await.expect("bridged socket closed with the relay");
    assert_eq!(env.daemon.rports.port("pg"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listener_caps_live_channels() {
    let env = start().await;
    let mut r = relay_client(&env).await;
    let port = listen(&mut r, "cap", 0).await.unwrap();
    let mut socks = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..mmuxd::rport::MAX_CHANNELS {
        socks.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    assert!(r.wait_until(T, |c| c.events.iter().filter(|e| e.topic == "relay.accepted").count() >= mmuxd::rport::MAX_CHANNELS).await);
    // One more: accepted by the kernel, then closed by the daemon at once.
    let mut extra = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(T, extra.read_to_end(&mut buf)).await.expect("over-cap connection closed").ok();
    assert!(!r.wait_until(Duration::from_millis(300), |c| c.events.iter().filter(|e| e.topic == "relay.accepted").count() > mmuxd::rport::MAX_CHANNELS).await, "no channel past the cap");
    // Free one slot (relay CLOSE) and a new connection is bridged again.
    let (_, ch, _) = accepted(&mut r, &mut seen).await;
    r.send(Frame::close(ch, &Default::default()).unwrap()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(r.wait_until(T, |c| c.events.iter().filter(|e| e.topic == "relay.accepted").count() > mmuxd::rport::MAX_CHANNELS).await, "slot freed");
}

/// Socket EOF on the node: the daemon CLOSEs the channel. A relay that answers
/// with CLOSE frees the socket at once; one that never answers still gets the
/// socket closed (and the slot freed) after `streams::EOF_GRACE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eof_close_frees_the_socket_with_or_without_the_relays_close() {
    let env = start().await;
    let mut r = relay_client(&env).await;
    let port = listen(&mut r, "eof", 0).await.unwrap();
    let mut seen = HashSet::new();
    let grace = mmuxd::streams::EOF_GRACE;
    for answer in [true, false] {
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (_, ch, _) = accepted(&mut r, &mut seen).await;
        tcp.shutdown().await.unwrap(); // half-close: the client still reads
        assert!(r.wait_until(T, |c| c.chans.get(&ch).is_some_and(|b| b.closed.is_some())).await, "daemon CLOSE after EOF");
        let t0 = std::time::Instant::now();
        if answer {
            r.send(Frame::close(ch, &Default::default()).unwrap()).await.unwrap();
        }
        let mut rest = Vec::new();
        tokio::time::timeout(grace + Duration::from_secs(3), tcp.read_to_end(&mut rest)).await.expect("socket never closed after the daemon's EOF-CLOSE").ok();
        let took = t0.elapsed();
        if answer {
            assert!(took < Duration::from_secs(1), "relay CLOSE frees the socket at once ({took:?})");
        } else {
            assert!(took >= grace - Duration::from_millis(500), "closed before the grace ({took:?})");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replaced_relay_loses_its_listeners() {
    let env = start().await;
    let mut old = relay_client(&env).await;
    let port = listen(&mut old, "pg", 0).await.unwrap();
    let mut new = relay_client(&env).await;
    // The old relay may no longer listen.
    assert_eq!(listen(&mut old, "pg2", 0).await.unwrap_err().code, ErrorCode::PermissionDenied);
    // Its listener bridges nothing: the next connection is closed, then refused.
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(T, s.read_to_end(&mut buf)).await.expect("closed, not bridged").ok();
    assert!(refused(port).await, "old relay's listener closed");
    assert!(!old.wait_until(Duration::from_millis(200), |c| c.has_event("relay.accepted", |_| true)).await);
    assert!(!new.wait_until(Duration::from_millis(200), |c| c.has_event("relay.accepted", |_| true)).await);
    // The new relay can take the same id.
    assert_ne!(listen(&mut new, "pg", 0).await.unwrap(), 0);
}

/// Two `relay.listen` for the same id and port in flight at once (the relay
/// attaching both ends of a bridge used to send exactly this): both return
/// the bound port; neither reports `AddrInUse`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_listens_for_one_id_both_succeed() {
    use mmux_proto::{
        envelope::{Envelope, Request},
        methods::Method,
        value::to_value,
    };
    let env = start().await;
    let mut r = relay_client(&env).await;
    for round in 0..20u64 {
        let port = mmux_testkit::free_port(); // the daemon binds it: never a just-released ephemeral port
        let id = format!("pg{round}");
        let ids = [100_000 + round * 2, 100_001 + round * 2];
        for rid in ids {
            let params = to_value(&RelayListenParams { id: id.clone(), port }).unwrap();
            r.send(Frame::ctrl(&Envelope::Request(Request { id: rid, method: m::RelayListen::NAME.into(), params })).unwrap()).await.unwrap();
        }
        let mut got = std::collections::HashMap::new();
        while got.len() < 2 {
            let f = tokio::time::timeout(T, r.recv()).await.expect("listen replies").unwrap();
            if f.kind != FrameKind::Ctrl {
                continue;
            }
            if let Ok(Envelope::Response(resp)) = f.envelope() {
                if ids.contains(&resp.id) {
                    got.insert(resp.id, resp.result);
                }
            }
        }
        for (rid, res) in got {
            let v = res.unwrap_or_else(|e| panic!("round {round}: listen {rid} failed: {e}"));
            let p: mmux_proto::relay::RelayListenResult = mmux_proto::value::from_params(&v).unwrap();
            assert_eq!(p.port, port, "round {round}");
        }
        assert_eq!(env.daemon.rports.port(&id), Some(port));
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_ok(), "round {round}: listener live");
    }
}
