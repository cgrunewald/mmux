//! 10-chanstream: mmux-core's `ChanStream` and `splice` (docs/relay.html "How
//! a bridge moves bytes") against real in-process mmuxds.
//!
//! ```text
//!  test ──Client──► proxy (cuttable) ──unix──► mmuxd A ──TCP──► 127.0.0.1:<echo>
//!  test ──Client──► proxy (cuttable) ──unix──► mmuxd B ──TCP──► 127.0.0.1:<driver>
//!                   splice(A ch, B ch) on the "Mac" (this test)
//! ```
//!
//! The proxy stands in for the ssh/QUIC transport so a test can drop a host.

mod common;

use std::{
    path::Path,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use common::*;
use mmux_core::conn::{splice, ChanStream, Client, ClientOpts, ConnError, SpliceCounters, DEFAULT_WINDOW};
use mmux_proto::{
    ids::ClientId,
    methods::{m, PortFwdOpenParams},
    Hello,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixStream},
    sync::oneshot,
    task::AbortHandle,
};

const BIG: usize = 3 << 20;

/// A handshaken client whose transport the test can cut (`AbortHandle::abort`).
async fn client(sock: &Path) -> (Client, AbortHandle) {
    let mut unix = UnixStream::connect(sock).await.unwrap();
    let (mine, mut theirs) = tokio::io::duplex(64 * 1024);
    let proxy = tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut unix, &mut theirs).await;
    });
    let (c, _) = Client::connect(mine, Hello::new("chanstream-test", ClientId::new(), &[]), ClientOpts::default()).await.unwrap();
    (c, proxy.abort_handle())
}

/// TCP echo server; returns its port.
async fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

/// One-connection server running `f` on the accepted socket.
async fn server<F, Fut>(f: F) -> u16
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((s, _)) = l.accept().await {
            f(s).await;
        }
    });
    port
}

fn pattern(seed: u32, n: usize) -> Vec<u8> { (0..n as u32).map(|i| (i.wrapping_mul(2654435761).wrapping_add(seed) >> 13) as u8).collect() }

/// Read until EOF (or error); returns what arrived.
async fn read_to_eof(s: &mut TcpStream) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = s.read_to_end(&mut v).await;
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_echo_3mib_each_way() {
    let env = start().await;
    let (c, _p) = client(&env.sock).await;
    let port = echo_server().await;
    let mut s = ChanStream::open_portfwd(&c, port).await.unwrap();

    // lockstep in 256 KiB chunks: 3 MiB total crosses both 512 KiB windows
    // many times, so it only completes if CREDIT flows both ways.
    let data = pattern(7, BIG);
    let mut got = Vec::with_capacity(BIG);
    tokio::time::timeout(T, async {
        for chunk in data.chunks(256 * 1024) {
            s.write(chunk).await.unwrap();
            let want = got.len() + chunk.len();
            while got.len() < want {
                got.extend_from_slice(&s.read().await.unwrap().expect("echo closed early"));
            }
        }
    })
    .await
    .expect("3 MiB echo timed out (credit not flowing?)");
    assert!(got == data, "3 MiB echoed intact");

    s.close().await;
    s.close().await; // idempotent
    assert!(s.write(b"x").await.is_err(), "write after close fails");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_portfwd_refused_port_is_an_error() {
    let env = start().await;
    let (c, _p) = client(&env.sock).await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let e = ChanStream::open_portfwd(&c, port).await.unwrap_err();
    assert!(matches!(e, ConnError::Rpc(_)), "{e}");
}

/// A daemon-allocated channel adopted late: the daemon's initial CREDIT and
/// the server's first bytes arrive before the channel is registered and must
/// come out of the client's orphan buffer. (The `relay.accepted` path uses the
/// same `adopt`; its end-to-end check belongs to bead 11, bridges.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adopt_keeps_frames_that_arrived_first() {
    let env = start().await;
    let (c, _p) = client(&env.sock).await;
    let port = server(|mut s| async move {
        s.write_all(b"hello from the host\n").await.unwrap();
        let (mut r, mut w) = s.split();
        let _ = tokio::io::copy(&mut r, &mut w).await;
    })
    .await;
    let ch = c.call::<m::ResourcePortfwdOpen>(&PortFwdOpenParams::port(port)).await.unwrap().channel;
    tokio::time::sleep(Duration::from_millis(300)).await; // CREDIT + greeting are orphans now
    let mut s = ChanStream::adopt(&c, ch).await.unwrap();
    assert_eq!(s.channel(), ch);
    let first = tokio::time::timeout(T, s.read()).await.expect("greeting lost").unwrap().unwrap();
    assert_eq!(&first[..], b"hello from the host\n");
    // the orphaned initial CREDIT lets us write at once
    let data = pattern(3, 300 * 1024);
    tokio::time::timeout(T, s.write(&data)).await.expect("initial CREDIT lost").unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(T, async {
        while got.len() < data.len() {
            got.extend_from_slice(&s.read().await.unwrap().unwrap());
        }
    })
    .await
    .expect("echo after adopt timed out");
    assert!(got == data);
}

/// daemon A echo ↔ daemon B driver: the driver writes 3 MiB and checks the
/// echo; it reads slowly at first so the splice must hold back (bounded).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn splice_moves_3mib_with_bounded_memory() {
    let (ea, eb) = (start().await, start().await);
    let (ca, _pa) = client(&ea.sock).await;
    let (cb, _pb) = client(&eb.sock).await;
    let echo = echo_server().await;
    let (done_tx, done_rx) = oneshot::channel::<bool>();
    let data = pattern(11, BIG);
    let want = data.clone();
    let driver = server(move |s| async move {
        let (mut r, mut w) = s.into_split();
        let wr = tokio::spawn(async move {
            w.write_all(&data).await.unwrap();
            w
        });
        tokio::time::sleep(Duration::from_millis(500)).await; // let backpressure build
        let mut got = vec![0u8; BIG];
        let ok = r.read_exact(&mut got).await.is_ok() && got == want;
        drop(wr.await);
        let _ = done_tx.send(ok);
        // dropping the socket: EOF → daemon B CLOSE → splice ends
    })
    .await;
    let a = ChanStream::open_portfwd(&ca, echo).await.unwrap();
    let b = ChanStream::open_portfwd(&cb, driver).await.unwrap();
    let counters = Arc::new(SpliceCounters::default());
    let sp = tokio::spawn(splice(a, b, counters.clone()));
    assert!(tokio::time::timeout(T, done_rx).await.expect("splice 3 MiB timed out").unwrap(), "3 MiB through the splice intact");
    let r = tokio::time::timeout(T, sp).await.expect("splice did not end after the driver closed").unwrap();
    assert_eq!(r, Ok(()));
    assert_eq!(counters.bytes_ab.load(Ordering::Relaxed), BIG as u64, "echo → driver");
    assert_eq!(counters.bytes_ba.load(Ordering::Relaxed), BIG as u64, "driver → echo");
    let peak = counters.max_pending.load(Ordering::Relaxed);
    assert!(peak > 0, "backpressure never built up");
    assert!(peak <= DEFAULT_WINDOW as u64, "held {peak} bytes on the Mac for one direction (> one window)");
}

/// B's server says bye and closes: A's server gets the bye, then EOF. Run
/// 20 times: the bye racing our CLOSE to daemon A is timing-dependent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_on_one_side_closes_the_other() {
    let (ea, eb) = (start().await, start().await);
    let (ca, _pa) = client(&ea.sock).await;
    let (cb, _pb) = client(&eb.sock).await;
    for _ in 0..20 {
        close_once(&ca, &cb).await;
    }
}

async fn close_once(ca: &Client, cb: &Client) {
    let (got_tx, got_rx) = oneshot::channel();
    let pa = server(move |mut s| async move {
        let _ = got_tx.send(read_to_eof(&mut s).await);
    })
    .await;
    let pb = server(|mut s| async move {
        s.write_all(b"bye").await.unwrap();
        let _ = s.shutdown().await;
    })
    .await;
    let a = ChanStream::open_portfwd(ca, pa).await.unwrap();
    let b = ChanStream::open_portfwd(cb, pb).await.unwrap();
    let counters = Arc::new(SpliceCounters::default());
    let r = tokio::time::timeout(T, splice(a, b, counters.clone())).await.expect("splice hung after a CLOSE");
    assert_eq!(r, Ok(()));
    let got = tokio::time::timeout(T, got_rx).await.expect("A's socket never saw EOF").unwrap();
    assert_eq!(got, b"bye", "B's last bytes flushed to A before the CLOSE");
    assert_eq!(counters.bytes_ba.load(Ordering::Relaxed), 3);
}

/// Cutting B's transport mid-splice ends it with an error; A's side is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_drop_ends_the_splice_with_an_error() {
    let (ea, eb) = (start().await, start().await);
    let (ca, _pa) = client(&ea.sock).await;
    let (cb, cut_b) = client(&eb.sock).await;
    let (eof_tx, eof_rx) = oneshot::channel();
    let pa = server(move |mut s| async move {
        let _ = eof_tx.send(read_to_eof(&mut s).await.len());
    })
    .await;
    let pb = server(|mut s| async move {
        // keep talking so the splice is busy when the host goes
        let chunk = vec![b'z'; 4096];
        while s.write_all(&chunk).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let a = ChanStream::open_portfwd(&ca, pa).await.unwrap();
    let b = ChanStream::open_portfwd(&cb, pb).await.unwrap();
    let counters = Arc::new(SpliceCounters::default());
    let sp = tokio::spawn(splice(a, b, counters.clone()));
    tokio::time::timeout(T, async {
        while counters.bytes_ba.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no bytes before the drop");
    cut_b.abort();
    let r = tokio::time::timeout(T, sp).await.expect("splice hung after the host dropped").unwrap();
    assert!(r.is_err(), "host drop is an error, got {r:?}");
    let n = tokio::time::timeout(T, eof_rx).await.expect("A's socket not closed after B dropped").unwrap();
    assert!(n > 0);
    assert!(cb.is_closed());
}

/// The client plays the relay: `relay.attach` + `relay.listen` on the node.
/// 300 sequential connections (more than `rport::MAX_CHANNELS`) each
/// half-close; the node CLOSEs at EOF, the adopted `ChanStream` reads to
/// `None` and `close()` answers. Each socket must close at once (well inside
/// `streams::EOF_GRACE`, the daemon's backstop) and no listener slot may leak.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_closed_bridge_connections_free_their_slots() {
    use mmux_proto::{
        events::t,
        relay::{RelayAttachParams, RelayListenParams},
    };
    let env = start().await;
    let (c, _p) = client(&env.sock).await;
    let mut events = c.events();
    c.call::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() }).await.unwrap();
    let port = c.call::<m::RelayListen>(&RelayListenParams { id: "leak".into(), port: 0 }).await.unwrap().port;
    let n = mmuxd::rport::MAX_CHANNELS + 44;
    let prompt = Duration::from_secs(2);
    assert!(prompt < mmuxd::streams::EOF_GRACE, "the backstop must not be what closes the sockets");
    for i in 0..n {
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(b"hi").await.unwrap();
        tcp.shutdown().await.unwrap(); // half-close; the client keeps reading
        let acc = tokio::time::timeout(T, async {
            loop {
                let e = events.recv().await.expect("event stream");
                if let Ok(a) = e.decode::<t::RelayAccepted>() {
                    return a;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("conn {i}: no relay.accepted (listener slots leaked?)"));
        let mut s = ChanStream::adopt(&c, acc.channel).await.unwrap();
        let mut got = Vec::new();
        while let Some(b) = tokio::time::timeout(T, s.read()).await.unwrap_or_else(|_| panic!("conn {i}: no CLOSE after EOF")).unwrap() {
            got.extend_from_slice(&b);
        }
        assert_eq!(got, b"hi", "conn {i}");
        s.close().await;
        let mut rest = Vec::new();
        tokio::time::timeout(prompt, tcp.read_to_end(&mut rest)).await.unwrap_or_else(|_| panic!("conn {i}: socket still open {prompt:?} after our CLOSE")).ok();
    }
}
