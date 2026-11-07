//! f01: the link layer's seams compile; the in-memory driver every link test
//! uses is real: frames both ways, `cut()` closes both ends with a reason,
//! dial by URL, refuse, redial after a cut.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use mmux_link::{
    frame::LinkMsg,
    mem::{self, MemDriver},
    session::{self, SessionClient, SessionServer},
    DialTarget, HelloSpec, LinkConn, LinkDriver, LinkError, LinkListener, LinkState, Roots, ServerTls, WsClientConfig, WsDriver, WsListener, MAX_LINK_FRAME,
};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

async fn closed_reason(c: &mut LinkConn) -> String {
    timeout(WAIT, c.closed.wait_for(Option::is_some)).await.expect("closed in time").expect("watch alive").clone().unwrap()
}

#[tokio::test]
async fn pair_carries_frames_both_ways_in_order() {
    let (mut a, mut b, cut) = mem::pair("mem a", "mem b");
    for i in 0..200u32 {
        a.tx.send(Bytes::from(i.to_be_bytes().to_vec())).await.unwrap();
        assert_eq!(timeout(WAIT, b.rx.recv()).await.unwrap().unwrap(), Bytes::from(i.to_be_bytes().to_vec()));
    }
    let big = Bytes::from(vec![7u8; MAX_LINK_FRAME]);
    b.tx.send(big.clone()).await.unwrap();
    assert_eq!(timeout(WAIT, a.rx.recv()).await.unwrap().unwrap(), big);
    assert_eq!((a.describe.as_str(), b.describe.as_str()), ("mem a", "mem b"));
    assert!(a.closed.borrow().is_none() && !cut.is_closed());
}

#[tokio::test]
async fn cut_closes_both_ends_with_the_reason() {
    let (mut a, mut b, cut) = mem::pair("a", "b");
    a.tx.send(Bytes::from_static(b"before")).await.unwrap();
    assert_eq!(timeout(WAIT, b.rx.recv()).await.unwrap().unwrap(), Bytes::from_static(b"before"));
    cut.cut("link cut by test");
    assert_eq!(closed_reason(&mut a).await, "link cut by test");
    assert_eq!(closed_reason(&mut b).await, "link cut by test");
    assert!(timeout(WAIT, a.rx.recv()).await.unwrap().is_none(), "a.rx ends");
    assert!(timeout(WAIT, b.rx.recv()).await.unwrap().is_none(), "b.rx ends");
    // a send after the cut fails (the pump is gone)
    let sent = timeout(WAIT, async {
        loop {
            if a.tx.send(Bytes::from_static(b"x")).await.is_err() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(sent.is_ok(), "sends fail after a cut");
    cut.cut("second cut keeps the first reason");
    assert_eq!(a.closed.borrow().as_deref(), Some("link cut by test"));
}

#[tokio::test]
async fn dropping_one_end_closes_the_other() {
    let (a, mut b, cut) = mem::pair("a", "b");
    drop(a);
    assert_eq!(closed_reason(&mut b).await, mem::PEER_CLOSED);
    assert!(timeout(WAIT, b.rx.recv()).await.unwrap().is_none());
    assert!(cut.is_closed());
}

#[tokio::test]
async fn driver_dials_listener_by_url_and_redials_after_cut() {
    let d = MemDriver::new();
    let l = d.listen("mem://hub/bus");
    assert_eq!(l.local_url(), "mem://hub/bus");
    assert_eq!(l.fingerprint(), None);
    let driver: Arc<dyn LinkDriver> = Arc::new(d.clone());
    assert_eq!(driver.name(), "mem");
    let t = DialTarget::new("mem://hub/bus", "hub");
    assert_eq!(t.connect_timeout_ms, 10_000);

    let mut c = driver.dial(&t).await.unwrap();
    let (mut s, remote) = timeout(WAIT, l.accept()).await.unwrap().unwrap();
    assert_eq!(remote, "mem:1");
    c.tx.send(Bytes::from_static(b"hello")).await.unwrap();
    assert_eq!(timeout(WAIT, s.rx.recv()).await.unwrap().unwrap(), Bytes::from_static(b"hello"));
    s.tx.send(Bytes::from_static(b"welcome")).await.unwrap();
    assert_eq!(timeout(WAIT, c.rx.recv()).await.unwrap().unwrap(), Bytes::from_static(b"welcome"));
    assert_eq!(d.live(), 1);

    assert_eq!(d.cut("wifi dropped"), 1);
    assert_eq!(closed_reason(&mut c).await, "wifi dropped");
    assert_eq!(closed_reason(&mut s).await, "wifi dropped");
    assert_eq!(d.live(), 0);

    // the hub is down for a while: dials fail
    d.set_refuse(true);
    assert!(matches!(driver.dial(&t).await, Err(LinkError::Dial(_))));
    d.set_refuse(false);
    let mut c2 = driver.dial(&t).await.unwrap();
    let (s2, remote) = timeout(WAIT, l.accept()).await.unwrap().unwrap();
    assert_eq!(remote, "mem:3");
    s2.tx.send(Bytes::from_static(b"again")).await.unwrap();
    assert_eq!(timeout(WAIT, c2.rx.recv()).await.unwrap().unwrap(), Bytes::from_static(b"again"));
    assert_eq!(d.dials(), 3);
    assert!(matches!(driver.dial(&DialTarget::new("mem://nowhere", "x")).await, Err(LinkError::Dial(_))));
}

struct NoSigner;
impl session::Signer for NoSigner {
    fn node(&self) -> String { "devbox-7".into() }
    fn sign(&self, _: &[u8]) -> String { String::new() }
}

struct AllowAll;
impl session::Authenticator for AllowAll {
    fn verify(&self, _: &session::AuthAttempt) -> Result<(), String> { Ok(()) }
}

#[tokio::test]
async fn stubs_construct_and_answer_not_implemented() {
    // session (f13)
    let d = MemDriver::new();
    let (mut streams, handle) = SessionClient::start(Arc::new(d.clone()), DialTarget::new("mem://hub", "hub"), HelloSpec { node: "devbox-7".into(), fabric: "devboxes".into(), token: None }, Arc::new(NoSigner));
    assert!(timeout(WAIT, streams.recv()).await.unwrap().is_none(), "stub yields no stream");
    assert_eq!(*handle.state().borrow(), LinkState::Closed);
    handle.close();
    let server = SessionServer::new(Arc::new(d.listen("mem://hub")), Arc::new(AllowAll), session::RESUME_WINDOW);
    assert_eq!(server.local_url(), "mem://hub");
    assert!(server.accept().await.is_err());
    let t = session::transcript(&[1; 32], &[2; 32], "devbox-7", "devboxes", "s1");
    assert!(t.starts_with(b"mmux-link-v1\0") && t.ends_with(b"devbox-7\0devboxes\0s1"));
    assert_eq!(t.len(), 13 + 64 + 8 + 1 + 8 + 1 + 2);
    assert!(LinkMsg::Ack { ack: 1 }.encode().is_err());
    assert!(LinkMsg::decode(b"x").is_err());
    // ws (f14)
    let ws = WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: "mmux".into() });
    assert_eq!(ws.name(), "ws");
    assert!(ws.dial(&DialTarget::new("wss://127.0.0.1:1/bus", "hub")).await.is_err());
    assert!(WsListener::bind("ws://127.0.0.1:0/bus", ServerTls::Plain).await.is_err());
    assert!(mmux_link::testproxy::CONNECTProxy::start().await.is_err());
    // stdio (f15)
    assert!(mmux_link::StdioDriver::spawn(mmux_link::DriverSpec::default()).await.is_err());
    assert_eq!(LinkError::not_implemented("f13").code(), "protocol");
}
