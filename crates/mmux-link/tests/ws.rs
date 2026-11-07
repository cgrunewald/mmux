//! WebSocket link driver (CONTRACTS §5.3; bead f14).
//!
//! cargo test -p mmux-link --test ws
//!
//! Everything binds 127.0.0.1 only. The CONNECT proxy is `mmux_link::testproxy`.

use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use mmux_link::{
    proxy,
    testproxy::CONNECTProxy,
    tls,
    ws::{WsAccepted, MAX_CONNS},
    DialTarget, LinkConn, LinkDriver, LinkError, LinkListener, Roots, ServerTls, WsClientConfig, WsDriver, WsListener, MAX_LINK_FRAME,
};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const WAIT: Duration = Duration::from_secs(15);

fn driver(roots: Roots) -> WsDriver { WsDriver::new(WsClientConfig { roots, user_agent: "mmux-test/1".into() }) }

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

async fn plain() -> WsListener { WsListener::bind("ws://127.0.0.1:0/bus", ServerTls::Plain).await.unwrap() }

async fn accept(l: &WsListener) -> WsAccepted { tokio::time::timeout(WAIT, l.accept_ws()).await.expect("accept timed out").unwrap() }

async fn recv(c: &mut LinkConn) -> Bytes { tokio::time::timeout(WAIT, c.rx.recv()).await.expect("recv timed out").expect("link closed") }

/// Wait (≤ 15 s) for the close reason.
async fn closed(c: &mut LinkConn) -> String { tokio::time::timeout(WAIT, c.closed.wait_for(Option::is_some)).await.expect("not closed in time").unwrap().clone().unwrap() }

/// Drop the conn's sender (= close the link from this side), keep the rest.
fn hang_up(c: &mut LinkConn) { c.tx = tokio::sync::mpsc::channel(1).0; }

fn payload(n: usize, salt: u8) -> Bytes { (0..n).map(|i| (i % 251) as u8 ^ salt).collect::<Vec<_>>().into() }

/// Frames of 1 B .. 1 MiB both ways, in order.
async fn round_trips(a: &mut LinkConn, b: &mut LinkConn) {
    for n in [1usize, 2, 1000, 64 * 1024, 256 * 1024 + 7, MAX_LINK_FRAME] {
        let (x, y) = (payload(n, 1), payload(n, 2));
        a.tx.send(x.clone()).await.unwrap();
        b.tx.send(y.clone()).await.unwrap();
        assert_eq!(recv(b).await, x, "{n} bytes a→b");
        assert_eq!(recv(a).await, y, "{n} bytes b→a");
    }
    // pipelined burst keeps order
    for i in 0..200u32 {
        a.tx.send(Bytes::from(i.to_be_bytes().to_vec())).await.unwrap();
    }
    for i in 0..200u32 {
        assert_eq!(recv(b).await.as_ref(), i.to_be_bytes());
    }
}

#[tokio::test]
async fn ws_round_trip_1b_to_1mib() {
    let l = plain().await;
    assert!(l.local_url().starts_with("ws://127.0.0.1:") && l.local_url().ends_with("/bus"));
    assert_eq!(l.fingerprint(), None);
    let mut c = driver(Roots::PinOnly).dial(&DialTarget::new(l.local_url(), "hub")).await.unwrap();
    let mut s = accept(&l).await;
    assert_eq!(c.describe, format!("ws {}", l.local_url()));
    assert!(s.describe_ok(&l));
    round_trips(&mut c, &mut s.conn).await;
    // Dropping the dialer's sender closes both ends with a reason.
    hang_up(&mut c);
    assert_eq!(closed(&mut s.conn).await, "closed");
    assert!(tokio::time::timeout(WAIT, s.conn.rx.recv()).await.unwrap().is_none());
    assert_eq!(closed(&mut c).await, "closed");
}

trait DescribeOk {
    fn describe_ok(&self, l: &WsListener) -> bool;
}

impl DescribeOk for WsAccepted {
    fn describe_ok(&self, l: &WsListener) -> bool { self.conn.describe == format!("ws {} from {}", l.local_url(), self.remote) && self.remote.starts_with("127.0.0.1:") }
}

#[tokio::test]
async fn wss_pin_only_with_the_right_pin_works_without_roots() {
    let dir = tmp();
    let l = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: dir.path().join("hub") }).await.unwrap();
    let fp = l.fingerprint().expect("wss listener has a fingerprint");
    assert!(fp.starts_with("sha256:") && fp.len() == 7 + 32, "{fp}");
    let t = DialTarget { pin: Some(fp.to_uppercase().replace("SHA256:", "sha256:")), ..DialTarget::new(l.local_url(), "hub") };
    let mut c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let mut s = accept(&l).await;
    assert!(c.describe.starts_with("ws wss://127.0.0.1:"));
    round_trips(&mut c, &mut s.conn).await;
}

#[tokio::test]
async fn wss_with_pem_roots_validates_the_chain_and_names() {
    let dir = tmp();
    let hub = dir.path().join("hub");
    let l = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: hub.clone() }).await.unwrap();
    let port = l.local_url().split(':').nth(2).unwrap().split('/').next().unwrap().to_string();
    let d = driver(Roots::Pem(hub.join(tls::HUB_CRT)));
    // SANs carry localhost and the listen IP.
    for url in [format!("wss://localhost:{port}/bus"), l.local_url()] {
        let c = d.dial(&DialTarget::new(url.clone(), "hub")).await.unwrap_or_else(|e| panic!("{url}: {e}"));
        let mut s = accept(&l).await;
        c.tx.send(Bytes::from_static(b"frame-412")).await.unwrap();
        assert_eq!(recv(&mut s.conn).await.as_ref(), b"frame-412");
    }
    // Another hub's cert is not in the PEM roots: refused.
    let other = tmp();
    let l2 = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: other.path().to_path_buf() }).await.unwrap();
    let e = d.dial(&DialTarget::new(l2.local_url(), "hub")).await.unwrap_err();
    assert!(matches!(e, LinkError::Tls(_)), "unknown cert: {e:?}");
    // Native roots build (no network needed); PinOnly without a pin is refused.
    assert!(tls::client_config(&Roots::Native, None).is_ok());
    let e = driver(Roots::PinOnly).dial(&DialTarget::new(l.local_url(), "hub")).await.unwrap_err();
    assert!(matches!(e, LinkError::Tls(_)), "{e:?}");
}

#[tokio::test]
async fn pin_mismatch_is_a_tls_error() {
    let (a, b) = (tmp(), tmp());
    let l = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: a.path().to_path_buf() }).await.unwrap();
    let wrong = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: b.path().to_path_buf() }).await.unwrap().fingerprint().unwrap();
    assert_ne!(wrong, l.fingerprint().unwrap());
    for roots in [Roots::PinOnly, Roots::Native, Roots::Pem(a.path().join(tls::HUB_CRT))] {
        let t = DialTarget { pin: Some(wrong.clone()), ..DialTarget::new(l.local_url(), "hub") };
        match driver(roots.clone()).dial(&t).await {
            Err(LinkError::Tls(m)) => assert!(m.contains("pin mismatch"), "{roots:?}: {m}"),
            Err(e) => panic!("{roots:?}: want Tls, got {e:?}"),
            Ok(c) => panic!("{roots:?}: pin mismatch accepted: {}", c.describe),
        }
    }
    // A malformed pin is refused before dialing.
    let t = DialTarget { pin: Some("sha256:nope".into()), ..DialTarget::new(l.local_url(), "hub") };
    assert!(matches!(driver(Roots::PinOnly).dial(&t).await, Err(LinkError::Tls(_))));
}

#[tokio::test]
async fn self_signed_listener_restarts_with_the_same_fingerprint() {
    let dir = tmp();
    let hub = dir.path().join("state").join("hub");
    let tls = ServerTls::SelfSigned { dir: hub.clone() };
    let l = WsListener::bind("wss://127.0.0.1:0/bus", tls.clone()).await.unwrap();
    let fp = l.fingerprint().unwrap();
    drop(l);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [tls::HUB_CRT, tls::HUB_KEY] {
            let mode = std::fs::metadata(hub.join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f}");
        }
        assert_eq!(std::fs::metadata(&hub).unwrap().permissions().mode() & 0o777, 0o700);
    }
    let crt = std::fs::read(hub.join(tls::HUB_CRT)).unwrap();
    let l2 = WsListener::bind("wss://127.0.0.1:0/bus", tls).await.unwrap();
    assert_eq!(l2.fingerprint().unwrap(), fp);
    assert_eq!(std::fs::read(hub.join(tls::HUB_CRT)).unwrap(), crt, "cert rewritten");
    // and a client pinned to the old fingerprint still connects
    let t = DialTarget { pin: Some(fp), ..DialTarget::new(l2.local_url(), "hub") };
    let mut c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let s = accept(&l2).await;
    s.conn.tx.send(Bytes::from_static(b"ok")).await.unwrap();
    assert_eq!(recv(&mut c).await.as_ref(), b"ok");
    // Files{cert,key} serves the same cert with the same fingerprint.
    let l3 = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::Files { cert: hub.join(tls::HUB_CRT), key: hub.join(tls::HUB_KEY) }).await.unwrap();
    assert_eq!(l3.fingerprint(), l2.fingerprint());
}

#[tokio::test]
async fn through_the_connect_proxy_with_and_without_basic_auth() {
    let dir = tmp();
    let l = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: dir.path().to_path_buf() }).await.unwrap();
    let (paddr, counters) = CONNECTProxy::start().await.unwrap();
    let base = DialTarget { pin: l.fingerprint(), ..DialTarget::new(l.local_url(), "hub") };

    // no auth
    let t = DialTarget { proxy: Some(format!("http://{paddr}")), ..base.clone() };
    let c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let mut s = accept(&l).await;
    assert_eq!(c.describe, format!("ws {} via {paddr}", l.local_url()));
    let big = payload(300_000, 9);
    c.tx.send(big.clone()).await.unwrap();
    assert_eq!(recv(&mut s.conn).await, big);
    assert_eq!(counters.connects(), 1);
    assert!(counters.bytes() > 300_000, "tunnel carried {} bytes", counters.bytes());

    // Basic auth required: right creds pass, none / wrong → Proxy(407 status line)
    counters.set_auth(Some("ops:s3cr3t:x"));
    let t = DialTarget { proxy: Some(format!("http://ops:s3cr3t%3Ax@{paddr}")), ..base.clone() };
    let mut c2 = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let s2 = accept(&l).await;
    assert!(!c2.describe.contains("s3cr3t") && c2.describe.ends_with(&format!("via {paddr}")), "{}", c2.describe);
    s2.conn.tx.send(Bytes::from_static(b"authed")).await.unwrap();
    assert_eq!(recv(&mut c2).await.as_ref(), b"authed");
    assert_eq!(counters.connects(), 2);
    for p in [format!("http://{paddr}"), format!("http://ops:wrong@{paddr}")] {
        let t = DialTarget { proxy: Some(p), ..base.clone() };
        match driver(Roots::PinOnly).dial(&t).await {
            Err(LinkError::Proxy(m)) => assert_eq!(m, "HTTP/1.1 407 Proxy Authentication Required"),
            other => panic!("want Proxy 407, got {:?}", other.map(|c| c.describe)),
        }
    }
    assert_eq!(counters.connects(), 2);
    assert_eq!(counters.refused(), 2);
}

#[tokio::test]
async fn proxy_deny_is_a_proxy_error() {
    let l = plain().await;
    let (paddr, counters) = CONNECTProxy::start().await.unwrap();
    counters.set_deny(true);
    let t = DialTarget { proxy: Some(format!("http://{paddr}")), ..DialTarget::new(l.local_url(), "hub") };
    let e = driver(Roots::PinOnly).dial(&t).await.unwrap_err();
    assert_eq!(e, LinkError::Proxy("HTTP/1.1 403 Forbidden".into()));
    assert_eq!(e.code(), "proxy");
    assert_eq!(counters.connects(), 0);
    // a proxy that is not there
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let t = DialTarget { proxy: Some(format!("http://{dead}")), ..DialTarget::new(l.local_url(), "hub") };
    assert!(matches!(driver(Roots::PinOnly).dial(&t).await, Err(LinkError::Proxy(_))));
}

#[tokio::test]
async fn env_proxy_honours_no_proxy() {
    // Pure rules first (no process env involved).
    let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
    let p = Some("env");
    assert_eq!(proxy::resolve_with(p, "hub.corp", env(&[("HTTPS_PROXY", "http://p:3128")])), Some("http://p:3128".into()));
    assert_eq!(proxy::resolve_with(p, "hub.corp", env(&[("https_proxy", "http://q:3128")])), Some("http://q:3128".into()));
    assert_eq!(proxy::resolve_with(p, "hub.corp", env(&[])), None);
    assert_eq!(proxy::resolve_with(None, "hub.corp", env(&[("HTTPS_PROXY", "http://p:3128")])), None);
    assert_eq!(proxy::resolve_with(Some("http://x:1"), "hub.corp", env(&[("NO_PROXY", "*")])), Some("http://x:1".into()), "explicit proxy ignores NO_PROXY");
    for (no, host, bypass) in [
        ("*", "anything", true),
        ("corp", "hub.corp", true),
        (".corp", "hub.corp", true),
        ("corp", "corp", true),
        ("corp", "notcorp", false),
        ("hub.corp:8443", "hub.corp", true),
        ("10.0.0.0/8", "10.2.3.4", true),
        ("10.0.0.0/8", "11.2.3.4", false),
        ("127.0.0.1", "127.0.0.1", true),
        ("127.0.0.1", "127.0.0.2", false),
        ("::1", "[::1]", true),
        ("fd00::/8", "fd12::1", true),
        ("a.example, b.example", "x.b.example", true),
        ("", "hub.corp", false),
    ] {
        assert_eq!(proxy::no_proxy_matches(no, host), bypass, "NO_PROXY={no:?} host={host}");
    }

    // Then the real env through dial: HTTPS_PROXY points at the test proxy.
    // (The only test in this binary that touches or reads the proxy env.)
    let l = plain().await;
    let (paddr, counters) = CONNECTProxy::start().await.unwrap();
    std::env::set_var("HTTPS_PROXY", format!("http://{paddr}"));
    std::env::set_var("NO_PROXY", "localhost,127.0.0.1");
    let t = DialTarget { proxy: Some("env".into()), ..DialTarget::new(l.local_url(), "hub") };
    let c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let _s = accept(&l).await;
    assert_eq!(counters.connects(), 0, "NO_PROXY bypass still used the proxy");
    assert!(!c.describe.contains("via"));
    std::env::set_var("NO_PROXY", "example.com");
    let c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let _s = accept(&l).await;
    assert_eq!(counters.connects(), 1, "env proxy not used");
    assert!(c.describe.ends_with(&format!("via {paddr}")));
    std::env::remove_var("HTTPS_PROXY");
    std::env::remove_var("NO_PROXY");
}

#[tokio::test]
async fn wrong_path_is_404_and_listener_keeps_going() {
    let l = plain().await;
    let url = l.local_url().replace("/bus", "/nope");
    let e = driver(Roots::PinOnly).dial(&DialTarget::new(url, "hub")).await.unwrap_err();
    assert_eq!(e, LinkError::Dial("http 404 Not Found".into()));
    let _c = driver(Roots::PinOnly).dial(&DialTarget::new(l.local_url(), "hub")).await.unwrap();
    let _s = accept(&l).await;
    // scheme / TLS mismatch and plain on a non-loopback address are refused at bind
    assert!(WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::Plain).await.is_err());
    assert!(WsListener::bind("ws://0.0.0.0:0/bus", ServerTls::Plain).await.is_err());
}

/// Records every tracing event and span field (all levels).
struct Capture(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) { let _ = write!(self.0, "{}={v:?} ", f.name()); }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> { Some(tracing::level_filters::LevelFilter::TRACE) }

    fn new_span(&self, a: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        a.record(&mut Fields(&mut self.0.lock().unwrap()));
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, r: &tracing::span::Record<'_>) { r.record(&mut Fields(&mut self.0.lock().unwrap())); }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, e: &tracing::Event<'_>) {
        let mut s = self.0.lock().unwrap();
        let _ = write!(s, "\n{} ", e.metadata().target());
        e.record(&mut Fields(&mut s));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn token_reaches_the_listener_but_never_describe_or_logs() {
    const TOKEN: &str = "tok-Zq81-very-secret";
    // Global (not scoped): a scoped default can miss callsites whose interest
    // another test thread cached first. It sees every test's events, which is
    // fine: the token below is unique to this test.
    let log = Arc::new(Mutex::new(String::new()));
    tracing::subscriber::set_global_default(Capture(log.clone())).expect("only this test installs a subscriber");

    let dir = tmp();
    let l = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: dir.path().to_path_buf() }).await.unwrap();
    let (paddr, _counters) = CONNECTProxy::start().await.unwrap();
    let t = DialTarget { token: Some(TOKEN.into()), pin: l.fingerprint(), proxy: Some(format!("http://{paddr}")), ..DialTarget::new(l.local_url(), "hub") };
    assert!(!format!("{t:?}").is_empty());
    let mut c = driver(Roots::PinOnly).dial(&t).await.unwrap();
    let mut s = accept(&l).await;
    assert_eq!(s.token.as_deref(), Some(TOKEN), "listener sees the bearer token");
    assert!(!format!("{s:?}").contains(TOKEN), "WsAccepted Debug leaks the token");
    c.tx.send(Bytes::from_static(b"x")).await.unwrap();
    assert_eq!(recv(&mut s.conn).await.as_ref(), b"x");
    // no token → None
    let mut c2 = driver(Roots::PinOnly).dial(&DialTarget { token: None, ..t.clone() }).await.unwrap();
    let s2 = accept(&l).await;
    assert_eq!(s2.token, None);
    // a refused dial (404) logs too
    let bad = DialTarget { url: l.local_url().replace("/bus", "/x"), ..t.clone() };
    assert!(driver(Roots::PinOnly).dial(&bad).await.is_err());
    let describes = [c.describe.clone(), s.conn.describe.clone(), c2.describe.clone(), s2.conn.describe.clone()];
    hang_up(&mut c);
    closed(&mut s.conn).await;
    hang_up(&mut c2);
    closed(&mut c2).await;
    tokio::task::yield_now().await;

    for d in &describes {
        assert!(!d.contains(TOKEN), "describe leaks the token: {d}");
    }
    let log = log.lock().unwrap().clone();
    assert!(log.contains("ws link up") && log.contains("ws link accepted") && log.contains("ws link closed"), "capture saw nothing:\n{log}");
    assert!(!log.contains(TOKEN) && !log.contains("Bearer"), "token in logs:\n{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_1025th_connection_is_refused() {
    let l = Arc::new(plain().await);
    let url = l.local_url();
    let acc = {
        let l = l.clone();
        tokio::spawn(async move {
            let mut v = Vec::with_capacity(MAX_CONNS);
            for _ in 0..MAX_CONNS {
                v.push(accept(&l).await);
            }
            v
        })
    };
    let d = Arc::new(driver(Roots::PinOnly));
    let dials = (0..MAX_CONNS).map(|_| {
        let (d, url) = (d.clone(), url.clone());
        tokio::spawn(async move { d.dial(&DialTarget::new(url, "hub")).await })
    });
    let mut clients = Vec::with_capacity(MAX_CONNS);
    for h in futures::future::join_all(dials).await {
        clients.push(h.unwrap().unwrap());
    }
    let mut servers = acc.await.unwrap();
    assert_eq!(l.active(), MAX_CONNS);
    let e = d.dial(&DialTarget::new(url.clone(), "hub")).await.unwrap_err();
    assert_eq!(e, LinkError::Dial("http 503 Service Unavailable".into()));
    // The refused one gave its slot back; closing one link frees another.
    let one = servers.pop().unwrap();
    drop(one);
    tokio::time::timeout(WAIT, async {
        while l.active() >= MAX_CONNS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("slot never freed");
    let _c = d.dial(&DialTarget::new(url, "hub")).await.unwrap();
    let _s = accept(&l).await;
    // the other 1023 links still work: each client sends its index once (the
    // one whose server end was dropped is closed and may refuse)
    for (i, c) in clients.iter().enumerate() {
        let _ = c.tx.send(Bytes::from((i as u32).to_be_bytes().to_vec())).await;
    }
    let mut seen = std::collections::BTreeSet::new();
    for s in servers.iter_mut() {
        let b = recv(&mut s.conn).await;
        seen.insert(u32::from_be_bytes(b.as_ref().try_into().unwrap()));
    }
    assert_eq!(seen.len(), MAX_CONNS - 1);
}

#[tokio::test]
async fn a_text_message_closes_the_link() {
    // inbound: a raw ws client sends text to the listener
    let l = plain().await;
    let req = l.local_url().into_client_request().unwrap();
    let tcp = tokio::net::TcpStream::connect(l.local_url().trim_start_matches("ws://").trim_end_matches("/bus")).await.unwrap();
    let (mut raw, _) = tokio_tungstenite::client_async(req, tcp).await.unwrap();
    let mut s = accept(&l).await;
    raw.send(Message::Text("hello".into())).await.unwrap();
    assert_eq!(closed(&mut s.conn).await, "protocol");
    match tokio::time::timeout(WAIT, raw.next()).await.unwrap() {
        Some(Ok(Message::Close(Some(f)))) => assert_eq!(f.reason.as_str(), "protocol"),
        m => panic!("want close{{protocol}}, got {m:?}"),
    }
    assert!(tokio::time::timeout(WAIT, s.conn.rx.recv()).await.unwrap().is_none());

    // outbound: a raw ws server sends text to the dialer
    let tl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tl.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let (s, _) = tl.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::Binary(Bytes::from_static(b"bin"))).await.unwrap();
        ws.send(Message::Text("nope".into())).await.unwrap();
        while let Some(Ok(m)) = ws.next().await {
            if let Message::Close(f) = m {
                return f.map(|f| f.reason.to_string());
            }
        }
        None
    });
    let mut c = driver(Roots::PinOnly).dial(&DialTarget::new(format!("ws://{addr}/bus"), "hub")).await.unwrap();
    assert_eq!(recv(&mut c).await.as_ref(), b"bin");
    assert_eq!(closed(&mut c).await, "protocol");
    assert_eq!(tokio::time::timeout(WAIT, srv).await.unwrap().unwrap().as_deref(), Some("protocol"));
}

#[tokio::test]
async fn frames_over_max_link_frame_close_too_large() {
    // send side
    let l = plain().await;
    let mut c = driver(Roots::PinOnly).dial(&DialTarget::new(l.local_url(), "hub")).await.unwrap();
    let mut s = accept(&l).await;
    c.tx.send(payload(MAX_LINK_FRAME + 1, 0)).await.unwrap();
    assert_eq!(closed(&mut c).await, "too_large");
    assert_eq!(closed(&mut s.conn).await, "too_large", "peer learns the reason");

    // receive side: a raw client sends 1 MiB + 1
    let req = l.local_url().into_client_request().unwrap();
    let tcp = tokio::net::TcpStream::connect(l.local_url().trim_start_matches("ws://").trim_end_matches("/bus")).await.unwrap();
    let (mut raw, _) = tokio_tungstenite::client_async(req, tcp).await.unwrap();
    let mut s = accept(&l).await;
    let _ = raw.send(Message::Binary(payload(MAX_LINK_FRAME + 1, 0))).await;
    assert_eq!(closed(&mut s.conn).await, "too_large");
}

#[tokio::test]
async fn dial_errors_are_typed() {
    let d = driver(Roots::PinOnly);
    // nothing listening
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    assert!(matches!(d.dial(&DialTarget::new(format!("ws://{dead}/bus"), "hub")).await, Err(LinkError::Dial(_))));
    // bad scheme
    assert!(matches!(d.dial(&DialTarget::new("http://127.0.0.1:1/bus", "hub")).await, Err(LinkError::Dial(_))));
    // a silent server: the connect timeout bounds the dial
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let t = DialTarget { connect_timeout_ms: 300, ..DialTarget::new(format!("ws://{}/bus", silent.local_addr().unwrap()), "hub") };
    let t0 = std::time::Instant::now();
    assert!(matches!(d.dial(&t).await, Err(LinkError::Dial(m)) if m.contains("timed out")));
    assert!(t0.elapsed() < Duration::from_secs(5));
}
