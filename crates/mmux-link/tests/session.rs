//! f13: link sessions over the in-memory driver (CONTRACTS §5.2).
//!
//! ```text
//!  SessionClient ── MemDriver (cut / refuse) ── [Tap: freeze | dup] ── SessionServer
//!     stream ◄═══════ seq/ack, replay, heartbeat, auth ═══════► stream
//! ```
//!
//! Timers are shrunk through `SessionOpts`; waits are on conditions (≤ 15 s).

use std::{
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use mmux_link::{
    frame::{LinkMsg, LINK_PROTO, MAX_DATA},
    mem::{self, MemDriver},
    session::{self, AuthAttempt, Authenticator, SessionOpts, Signer, MAX_UNACKED_BYTES},
    DialTarget, HelloSpec, LinkConn, LinkDriver, LinkError, LinkState, SessionClient, SessionServer, SessionStream, MAX_LINK_FRAME,
};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(15);
const URL: &str = "mem://hub/bus";
const NODE: &str = "devbox-7";
const FABRIC: &str = "devboxes";

// ------------------------------------------------------------------ fakes

/// `"ed25519:" + hex(sha256(key ‖ transcript))`: a keyed stand-in for a
/// machine-key signature (f04 provides the real one).
fn fake_sig(key: &str, transcript: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    h.update(transcript);
    format!("ed25519:{}", h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>())
}

struct KeySigner(&'static str);
impl Signer for KeySigner {
    fn node(&self) -> String { NODE.into() }
    fn sign(&self, t: &[u8]) -> String { fake_sig(self.0, t) }
}

/// The roster: `devbox-7` has key `k-devbox-7`.
struct Roster {
    seen: Mutex<Vec<AuthAttempt>>,
}
impl Authenticator for Roster {
    fn verify(&self, a: &AuthAttempt) -> Result<(), String> {
        self.seen.lock().unwrap().push(a.clone());
        if a.node != NODE {
            return Err(format!("{} not in roster", a.node));
        }
        if a.sig != fake_sig("k-devbox-7", &a.transcript) {
            return Err("bad signature".into());
        }
        Ok(())
    }
}

fn roster() -> Arc<Roster> { Arc::new(Roster { seen: Mutex::new(Vec::new()) }) }

const PASS: u8 = 0;
const FREEZE: u8 = 1;
const DUP: u8 = 2;

/// Wraps [`MemDriver`]: every dialed link passes through a forwarder whose
/// mode the test flips: `FREEZE` drops frames silently both ways (a dead link
/// the driver does not notice), `DUP` delivers each frame twice.
#[derive(Clone)]
struct Tap {
    inner: MemDriver,
    modes: Arc<Mutex<Vec<Arc<AtomicU8>>>>,
}

impl Tap {
    fn new(inner: MemDriver) -> Self { Self { inner, modes: Arc::default() } }
    /// Set the mode of every link dialed so far (new links start `PASS`).
    fn set(&self, mode: u8) {
        for m in self.modes.lock().unwrap().iter() {
            m.store(mode, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl LinkDriver for Tap {
    fn name(&self) -> &str { "tap" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let inner = self.inner.dial(t).await?;
        let (app, mid, _cut) = mem::pair("tap", "tap mid");
        let mode = Arc::new(AtomicU8::new(PASS));
        self.modes.lock().unwrap().push(mode.clone());
        let LinkConn { tx: in_tx, rx: mut in_rx, .. } = inner;
        let LinkConn { tx: mid_tx, rx: mut mid_rx, .. } = mid;
        let m1 = mode.clone();
        tokio::spawn(async move {
            while let Some(f) = mid_rx.recv().await {
                if forward(&in_tx, f, m1.load(Ordering::SeqCst)).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Some(f) = in_rx.recv().await {
                if forward(&mid_tx, f, mode.load(Ordering::SeqCst)).await.is_err() {
                    break;
                }
            }
        });
        Ok(app)
    }
}

async fn forward(to: &mpsc::Sender<Bytes>, f: Bytes, mode: u8) -> Result<(), ()> {
    match mode {
        FREEZE => Ok(()),
        DUP => {
            to.send(f.clone()).await.map_err(|_| ())?;
            to.send(f).await.map_err(|_| ())
        }
        _ => to.send(f).await.map_err(|_| ()),
    }
}

// ------------------------------------------------------------------ helpers

fn fast() -> SessionOpts {
    SessionOpts {
        backoff_min: Duration::from_millis(2),
        backoff_max: Duration::from_millis(20),
        heartbeat: Duration::from_secs(2),
        resume_window: Duration::from_secs(30),
        handshake: Duration::from_secs(5),
    }
}

fn hello() -> HelloSpec { HelloSpec { node: NODE.into(), fabric: FABRIC.into(), token: None } }

struct Rig {
    mem: MemDriver,
    server: Arc<SessionServer>,
    auth: Arc<Roster>,
    streams: mpsc::Receiver<SessionStream>,
    handle: session::SessionHandle,
}

fn rig_with(driver: Arc<dyn LinkDriver>, mem: MemDriver, client: SessionOpts, server: SessionOpts, key: &'static str) -> Rig {
    let auth = roster();
    let server = Arc::new(SessionServer::with_opts(Arc::new(mem.listen(URL)), auth.clone(), server));
    let (streams, handle) = SessionClient::start_with(driver, DialTarget::new(URL, "hub"), hello(), Arc::new(KeySigner(key)), client);
    Rig { mem, server, auth, streams, handle }
}

fn rig(opts: SessionOpts) -> Rig {
    let mem = MemDriver::new();
    rig_with(Arc::new(mem.clone()), mem.clone(), opts.clone(), opts, "k-devbox-7")
}

/// Both ends of a fresh session: (dialer stream, hub stream).
async fn up(r: &mut Rig) -> (SessionStream, SessionStream) {
    let server = r.server.clone();
    let accept = tokio::spawn(async move { server.accept().await });
    let c = timeout(WAIT, r.streams.recv()).await.expect("client stream in time").expect("a stream");
    let (acc, s) = timeout(WAIT, accept).await.expect("accept in time").unwrap().expect("accepted");
    assert_eq!((acc.node.as_str(), acc.fabric.as_str()), (NODE, FABRIC));
    assert_eq!(acc.session, c.session());
    assert_eq!(s.session(), c.session());
    (c, s)
}

fn echo(s: SessionStream) {
    tokio::spawn(async move {
        let (mut rd, mut wr) = tokio::io::split(s);
        let _ = tokio::io::copy(&mut rd, &mut wr).await;
    });
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
    fn bytes(&mut self, n: usize) -> Vec<u8> { (0..n).map(|_| self.next() as u8).collect() }
}

async fn wait_until(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    f()
}

async fn wait_state(st: &mut watch::Receiver<LinkState>, what: &str, f: impl FnMut(&LinkState) -> bool) -> LinkState {
    timeout(WAIT, st.wait_for(f)).await.unwrap_or_else(|_| panic!("state {what} in time")).expect("state alive").clone()
}

/// Write `data` through `c` in random-size chunks while reading the echo; calls
/// `at(written, read)` as both advance. Returns what was read and the stream
/// (dropping it ends the session with `close{bye}`).
async fn echo_through(c: SessionStream, data: Arc<Vec<u8>>, seed: u64, at: impl Fn(usize, usize) + Send + Sync + 'static) -> (Vec<u8>, SessionStream) {
    let at = Arc::new(at);
    let (mut rd, mut wr) = tokio::io::split(c);
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (w2, d2, at2) = (written.clone(), data.clone(), at.clone());
    let writer = tokio::spawn(async move {
        let mut rng = Rng(seed | 1);
        let mut off = 0;
        while off < d2.len() {
            let n = (1 + rng.below(3 * MAX_DATA as u64) as usize).min(d2.len() - off);
            wr.write_all(&d2[off..off + n]).await.expect("write never fails across cuts");
            off += n;
            w2.store(off, Ordering::SeqCst);
            at2(off, 0);
        }
        wr
    });
    let mut out = Vec::with_capacity(data.len());
    let mut buf = vec![0u8; 50_000];
    while out.len() < data.len() {
        let n = timeout(WAIT, rd.read(&mut buf)).await.expect("echo progresses").expect("the reader never sees an error");
        assert!(n > 0, "unexpected EOF after {} bytes", out.len());
        out.extend_from_slice(&buf[..n]);
        at(written.load(Ordering::SeqCst), out.len());
    }
    let wr = timeout(WAIT, writer).await.unwrap().unwrap();
    (out, rd.unsplit(wr))
}

fn first_diff(a: &[u8], b: &[u8]) -> String {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(i) => format!("first difference at byte {i} (len {} vs {})", a.len(), b.len()),
        None => format!("lengths {} vs {}", a.len(), b.len()),
    }
}

// ------------------------------------------------------------------ frames

#[test]
fn frames_round_trip_and_reject_unknown_or_oversized() {
    let msgs = [
        LinkMsg::Hello { proto: LINK_PROTO, node: "n".into(), fabric: "f".into(), session: Some("s".into()), rx: 9, nonce: [3; 32], token: Some("tok".into()) },
        LinkMsg::Hello { proto: LINK_PROTO, node: "n".into(), fabric: "f".into(), session: None, rx: 0, nonce: [4; 32], token: None },
        LinkMsg::Welcome { session: "s".into(), resumed: true, rx: 7, hub: "hub".into(), nonce: [5; 32] },
        LinkMsg::Proof { sig: "ed25519:abc".into() },
        LinkMsg::Data { seq: 1, ack: 0, b: Bytes::from(vec![9u8; MAX_DATA]) },
        LinkMsg::Ack { ack: 64 },
        LinkMsg::Ping { ms: 123 },
        LinkMsg::Pong { ms: 456 },
        LinkMsg::close("auth", "bad signature"),
    ];
    for m in msgs {
        let f = m.encode().unwrap();
        assert!(f.len() <= MAX_LINK_FRAME);
        assert_eq!(LinkMsg::decode(&f).unwrap(), m);
    }
    // named msgpack with tag `t`
    let f = LinkMsg::Ack { ack: 5 }.encode().unwrap();
    assert!(f.windows(1).any(|w| w == b"t") && f.windows(3).any(|w| w == b"ack"));
    // unknown t → Protocol; garbage → Protocol; oversized → TooLarge
    #[derive(serde::Serialize)]
    struct Odd {
        t: &'static str,
        x: u8,
    }
    let odd = rmp_serde::to_vec_named(&Odd { t: "resume", x: 1 }).unwrap();
    assert!(matches!(LinkMsg::decode(&odd), Err(LinkError::Protocol(e)) if e.contains("unknown")));
    assert!(matches!(LinkMsg::decode(b"\xc1garbage"), Err(LinkError::Protocol(_))));
    assert!(matches!(LinkMsg::decode(&vec![0u8; MAX_LINK_FRAME + 1]), Err(LinkError::TooLarge(_))));
    assert!(matches!(LinkMsg::Data { seq: 1, ack: 0, b: Bytes::from(vec![0u8; MAX_DATA + 1]) }.encode(), Err(LinkError::TooLarge(_))));
}

// ------------------------------------------------------------------ data path

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_mib_echoes_byte_identical() {
    let mut r = rig(fast());
    let (c, s) = up(&mut r).await;
    let sid = c.session().to_owned();
    echo(s);
    let data = Arc::new(Rng(0x5eed).bytes(10 << 20));
    let t0 = Instant::now();
    let (out, _c) = echo_through(c, data.clone(), 7, |_, _| {}).await;
    assert!(out == *data, "10 MiB echo differs: {}", first_diff(&out, &data));
    eprintln!("10 MiB echo in {:?}", t0.elapsed());
    let LinkState::Up { rtt_ms, .. } = wait_state(&mut r.handle.state(), "rtt", |s| matches!(s, LinkState::Up { rtt_ms: Some(_), .. })).await else { unreachable!() };
    assert!(rtt_ms.unwrap() < 5_000);
    assert_eq!(r.mem.dials(), 1, "no redial without a cut");
    // the proof was checked against the transcript of this session
    let seen = r.auth.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].node.as_str(), seen[0].fabric.as_str(), seen[0].remote.as_str()), (NODE, FABRIC, "mem:1"));
    assert!(seen[0].transcript.starts_with(b"mmux-link-v1\0"));
    assert!(seen[0].transcript.ends_with(format!("{NODE}\0{FABRIC}\0{sid}").as_bytes()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_at_50_random_points_completes_byte_identical() {
    let mut worst = Duration::ZERO;
    for seed in 1..=50u64 {
        let mut r = rig(fast());
        let (c, s) = up(&mut r).await;
        echo(s);
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let total = 256 * 1024 + rng.below(512 * 1024) as usize;
        let data = Arc::new(rng.bytes(total));
        let point = rng.below(total as u64) as usize;
        let by_writer = seed % 2 == 0;
        let mem = r.mem.clone();
        let fired = Arc::new(Mutex::new(None::<Instant>));
        let f2 = fired.clone();
        let (out, _c) = echo_through(c, data.clone(), seed, move |written, read| {
            let hit = if by_writer { written >= point } else { read >= point };
            let mut f = f2.lock().unwrap();
            if hit && f.is_none() {
                *f = Some(Instant::now());
                mem.cut("cut by test");
            }
        })
        .await;
        assert!(out == *data, "seed {seed}: cut at {point}/{total} ({}): {}", if by_writer { "writer" } else { "reader" }, first_diff(&out, &data));
        let cut_at = fired.lock().unwrap().expect("the cut fired");
        // resume latency: cut → the link is up again
        let mut st = r.handle.state();
        wait_state(&mut st, "up after cut", |s| matches!(s, LinkState::Up { .. })).await;
        assert!(wait_until(|| r.mem.dials() >= 2).await, "seed {seed}: redialed");
        worst = worst.max(cut_at.elapsed());
        assert_eq!(r.server.sessions(), 1, "seed {seed}: resumed, not a new session");
    }
    eprintln!("50 cuts ok; worst cut→verified {worst:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_frames_are_ignored() {
    let mem = MemDriver::new();
    let tap = Tap::new(mem.clone());
    let mut r = rig_with(Arc::new(tap.clone()), mem, fast(), fast(), "k-devbox-7");
    let (c, s) = up(&mut r).await;
    echo(s);
    tap.set(DUP); // every frame (data, ack, ping, pong) now arrives twice
    let data = Arc::new(Rng(42).bytes(3 << 20));
    let (out, _c) = echo_through(c, data.clone(), 3, |_, _| {}).await;
    assert!(out == *data, "dup frames leaked: {}", first_diff(&out, &data));
    assert_eq!(r.mem.dials(), 1, "duplicates are not a protocol error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_replay_buffer_blocks_the_writer_and_bounds_memory() {
    let mut r = rig(fast());
    let (c, mut s) = up(&mut r).await;
    let (cm, sm) = (c.meter(), s.meter());
    let data = Arc::new(Rng(9).bytes(20 << 20));
    let d2 = data.clone();
    let writer = tokio::spawn(async move {
        let mut c = c;
        c.write_all(&d2).await.unwrap();
        c
    });
    // the hub does not read: the writer fills 8 MiB and blocks
    assert!(wait_until(|| cm.unacked_bytes() >= MAX_UNACKED_BYTES - MAX_DATA).await, "replay buffer fills");
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(cm.unacked_bytes() <= MAX_UNACKED_BYTES, "replay {} > 8 MiB", cm.unacked_bytes());
        assert!(sm.unread_bytes() <= MAX_UNACKED_BYTES, "hub inbound {} > 8 MiB", sm.unread_bytes());
        assert!(!writer.is_finished(), "writer blocked on a full replay buffer");
    }
    // reading on the hub acks, the writer proceeds
    let mut got = vec![0u8; data.len()];
    let mut max_unacked = 0;
    let mut off = 0;
    while off < got.len() {
        let n = timeout(WAIT, s.read(&mut got[off..])).await.unwrap().unwrap();
        assert!(n > 0);
        off += n;
        max_unacked = max_unacked.max(cm.unacked_bytes());
    }
    assert!(max_unacked <= MAX_UNACKED_BYTES);
    assert!(got == *data, "{}", first_diff(&got, &data));
    let _c = timeout(WAIT, writer).await.unwrap().unwrap();
    assert!(wait_until(|| cm.unacked_bytes() == 0).await, "everything acked");
}

// ------------------------------------------------------------------ resume

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_the_window_is_resume_lost_and_a_new_stream() {
    let opts = SessionOpts { resume_window: Duration::from_millis(300), ..fast() };
    let mut r = rig(opts);
    let (mut c, mut s) = up(&mut r).await;
    let old = c.session().to_owned();
    c.write_all(b"before").await.unwrap();
    let mut b = [0u8; 6];
    s.read_exact(&mut b).await.unwrap();
    // the hub becomes unreachable for longer than its resume window
    r.mem.set_refuse(true);
    assert_eq!(r.mem.cut("hub gone"), 1);
    let mut st = r.handle.state();
    wait_state(&mut st, "down", |s| matches!(s, LinkState::Down { .. })).await;
    assert!(wait_until(|| r.server.sessions() == 0).await, "hub expired the detached session");
    let e = timeout(WAIT, s.read(&mut b)).await.unwrap().expect_err("hub stream ends");
    assert_eq!(e.to_string(), "resume_lost");
    r.mem.set_refuse(false);
    // the dialer comes back: welcome{resumed:false}, old stream errors, new stream
    let server = r.server.clone();
    let accept = tokio::spawn(async move { server.accept().await });
    let mut c2 = timeout(WAIT, r.streams.recv()).await.unwrap().expect("a new stream");
    assert_ne!(c2.session(), old);
    let e = timeout(WAIT, c.read(&mut b)).await.unwrap().expect_err("old dialer stream ends");
    assert_eq!(e.to_string(), "resume_lost");
    assert!(c.write_all(b"x").await.is_err());
    let (acc, s2) = timeout(WAIT, accept).await.unwrap().unwrap().unwrap();
    assert_eq!(acc.session, c2.session());
    echo(s2);
    c2.write_all(b"after").await.unwrap();
    let mut a = [0u8; 5];
    timeout(WAIT, c2.read_exact(&mut a)).await.unwrap().unwrap();
    assert_eq!(&a, b"after");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_missed_heartbeats_go_down_then_up_after_redial() {
    let mem = MemDriver::new();
    let tap = Tap::new(mem.clone());
    let opts = SessionOpts { heartbeat: Duration::from_millis(100), backoff_min: Duration::from_millis(150), ..fast() };
    // GH #14: the hub's own silence timer is longer, so the dialer's heartbeat is what notices the frozen link.
    // With equal timers the hub could time out first and its close reached the dialer as `peer closed`.
    let hub = SessionOpts { heartbeat: Duration::from_secs(1), ..opts.clone() };
    let mut r = rig_with(Arc::new(tap.clone()), mem, opts, hub, "k-devbox-7");
    let (mut c, s) = up(&mut r).await;
    echo(s);
    let mut st = r.handle.state();
    wait_state(&mut st, "up with rtt", |s| matches!(s, LinkState::Up { rtt_ms: Some(_), .. })).await;
    tap.set(FREEZE); // the link silently stops carrying frames; the driver never closes it
    let t0 = Instant::now();
    let down = wait_state(&mut st, "down", |s| matches!(s, LinkState::Down { .. })).await;
    let LinkState::Down { reason, retry_in_ms } = down else { unreachable!() };
    assert!(reason.contains("heartbeat"), "{reason}");
    assert!(retry_in_ms > 0);
    assert!(t0.elapsed() >= Duration::from_millis(250), "not before 2 missed heartbeats: {:?}", t0.elapsed());
    wait_state(&mut st, "up again", |s| matches!(s, LinkState::Up { .. })).await;
    assert_eq!(r.mem.dials(), 2);
    // same stream, still works
    c.write_all(b"still here").await.unwrap();
    let mut b = [0u8; 10];
    timeout(WAIT, c.read_exact(&mut b)).await.unwrap().unwrap();
    assert_eq!(&b, b"still here");
}

/// Raw dialer: hello → welcome; returns (conn, welcome fields).
async fn raw_hello(mem: &MemDriver, session: Option<String>, rx: u64) -> (LinkConn, String, bool, [u8; 32], [u8; 32]) {
    let mut conn = mem.dial(&DialTarget::new(URL, "hub")).await.unwrap();
    let nonce = [7u8; 32];
    let h = LinkMsg::Hello { proto: LINK_PROTO, node: NODE.into(), fabric: FABRIC.into(), session, rx, nonce, token: None };
    conn.tx.send(h.encode().unwrap()).await.unwrap();
    match LinkMsg::decode(&timeout(WAIT, conn.rx.recv()).await.unwrap().unwrap()).unwrap() {
        LinkMsg::Welcome { session, resumed, nonce: hub, .. } => (conn, session, resumed, hub, nonce),
        other => panic!("expected welcome, got {other:?}"),
    }
}

async fn next_msg(conn: &mut LinkConn) -> Option<LinkMsg> { timeout(WAIT, conn.rx.recv()).await.expect("frame in time").map(|f| LinkMsg::decode(&f).unwrap()) }

async fn close_code(conn: &mut LinkConn) -> String {
    loop {
        match next_msg(conn).await {
            Some(LinkMsg::Close { code, .. }) => return code,
            Some(_) => continue,
            None => return "<closed without close frame>".into(),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_dialer_resuming_an_attached_session_wins_and_the_stream_continues() {
    let mut r = rig(fast());
    let (mut c, mut s) = up(&mut r).await;
    let sid = c.session().to_owned();
    s.write_all(b"one").await.unwrap();
    let mut b = [0u8; 3];
    c.read_exact(&mut b).await.unwrap();
    let mut st = r.handle.state();
    // a second dialer (same node, valid proof) resumes the attached session
    let (mut raw, session, resumed, hub_nonce, my_nonce) = raw_hello(&r.mem, Some(sid.clone()), 0).await;
    assert_eq!((session.as_str(), resumed), (sid.as_str(), true));
    let sig = fake_sig("k-devbox-7", &session::transcript(&hub_nonce, &my_nonce, NODE, FABRIC, &sid));
    raw.tx.send(LinkMsg::Proof { sig }.encode().unwrap()).await.unwrap();
    assert!(matches!(next_msg(&mut raw).await, Some(LinkMsg::Ack { .. })), "proof accepted");
    // last wins: the first dialer's transport is closed …
    wait_state(&mut st, "first dialer kicked", |s| matches!(s, LinkState::Down { reason, .. } if reason.contains("replaced"))).await;
    // … it redials and takes the session back (last wins again)
    assert_eq!(close_code(&mut raw).await, "replaced");
    wait_state(&mut st, "up again", |s| matches!(s, LinkState::Up { .. })).await;
    assert_eq!(r.server.sessions(), 1);
    s.write_all(b"two").await.unwrap();
    timeout(WAIT, c.read_exact(&mut b)).await.unwrap().unwrap();
    assert_eq!(&b, b"two");
    c.write_all(b"3").await.unwrap();
    timeout(WAIT, s.read_exact(&mut b[..1])).await.unwrap().unwrap();
    assert_eq!(b[0], b'3');
}

// ------------------------------------------------------------------ auth

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_proof_yields_no_stream_and_closes_auth() {
    let mem = MemDriver::new();
    let opts = fast();
    let mut r = rig_with(Arc::new(mem.clone()), mem.clone(), opts.clone(), opts, "wrong-key");
    let server = r.server.clone();
    let accept = tokio::spawn(async move { server.accept().await });
    let mut st = r.handle.state();
    let LinkState::Down { reason, .. } = wait_state(&mut st, "down: auth", |s| matches!(s, LinkState::Down { .. })).await else { unreachable!() };
    assert!(reason.starts_with("auth: ") && reason.contains("bad signature"), "{reason}");
    assert!(wait_until(|| mem.dials() >= 3).await, "keeps retrying with backoff");
    assert!(r.streams.try_recv().is_err(), "the dialer yields no stream");
    assert!(!accept.is_finished(), "the hub yields no stream");
    assert_eq!(r.server.sessions(), 0, "nothing kept for an unauthenticated dialer");
    accept.abort();

    // raw: a bad proof gets close{auth}
    let (mut raw, _, resumed, _, _) = raw_hello(&mem, None, 0).await;
    assert!(!resumed);
    raw.tx.send(LinkMsg::Proof { sig: "ed25519:forged".into() }.encode().unwrap()).await.unwrap();
    assert_eq!(close_code(&mut raw).await, "auth");
    // raw: data before proof gets close{auth}
    let (mut raw, ..) = raw_hello(&mem, None, 0).await;
    raw.tx.send(LinkMsg::Data { seq: 1, ack: 0, b: Bytes::from_static(b"sneaky") }.encode().unwrap()).await.unwrap();
    assert_eq!(close_code(&mut raw).await, "auth");
    // raw: resuming someone else's session id does not resume it
    let (_raw, _, resumed, _, _) = raw_hello(&mem, Some("not-a-session".into()), 5).await;
    assert!(!resumed);
    // raw: an unknown frame type first gets close{protocol}
    let mut raw = mem.dial(&DialTarget::new(URL, "hub")).await.unwrap();
    #[derive(serde::Serialize)]
    struct Odd {
        t: &'static str,
    }
    raw.tx.send(Bytes::from(rmp_serde::to_vec_named(&Odd { t: "resume" }).unwrap())).await.unwrap();
    assert_eq!(close_code(&mut raw).await, "protocol");
    assert_eq!(r.server.sessions(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handshake_deadline_closes_silent_dialers() {
    let mem = MemDriver::new();
    let opts = SessionOpts { handshake: Duration::from_millis(200), ..fast() };
    let server = Arc::new(SessionServer::with_opts(Arc::new(mem.listen(URL)), roster(), opts));
    let s2 = server.clone();
    let _accept = tokio::spawn(async move { s2.accept().await });
    let mut raw = mem.dial(&DialTarget::new(URL, "hub")).await.unwrap();
    let t0 = Instant::now();
    assert_eq!(close_code(&mut raw).await, "timeout");
    assert!(t0.elapsed() >= Duration::from_millis(150));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_sends_bye_and_the_peer_reads_eof() {
    let mut r = rig(fast());
    let (mut c, mut s) = up(&mut r).await;
    c.write_all(b"last words").await.unwrap();
    c.shutdown().await.unwrap();
    let mut got = Vec::new();
    timeout(WAIT, s.read_to_end(&mut got)).await.unwrap().unwrap();
    assert_eq!(got, b"last words");
    assert!(s.write_all(b"x").await.is_err(), "the session is over");
    // the dialer starts a fresh session for its next stream; close() ends it for good
    let next = timeout(WAIT, r.streams.recv()).await.unwrap().expect("a fresh session");
    assert_ne!(next.session(), c.session());
    r.handle.close();
    wait_state(&mut r.handle.state(), "closed", |s| *s == LinkState::Closed).await;
    assert!(wait_until(|| r.server.sessions() == 0).await, "bye removes sessions on the hub");
}

// ------------------------------------------------------------------ mmux on top

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mmux_protocol_runs_on_a_link_and_survives_a_cut_mid_call() {
    use mmux_core::conn::{Client, ClientOpts};
    use mmux_proto::{
        handshake::Hello,
        ids::ClientId,
        methods::{m, Empty},
    };

    let dir = tempfile::Builder::new().prefix("mlk").tempdir_in("/tmp").unwrap();
    let mut cfg = mmuxd::Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("plugins"));
    let daemon = mmuxd::Daemon::new(cfg);

    let mem = MemDriver::new();
    let tap = Tap::new(mem.clone());
    let mut r = rig_with(Arc::new(tap.clone()), mem, fast(), fast(), "k-devbox-7");
    let (dialer, hub) = up(&mut r).await;
    // the dialing daemon serves the mmux protocol on its link …
    tokio::spawn(mmuxd::server::handle_conn(daemon.clone(), dialer));
    // … and the hub drives it with a mmux_core client
    let (client, welcome) = timeout(WAIT, Client::connect(hub, Hello::new("link-hub", ClientId::new(), &[]), ClientOpts::default())).await.unwrap().expect("mmux hello over the link");
    assert!(!welcome.caps.is_empty());
    let info = timeout(WAIT, client.call::<m::HostInfo>(&Empty {})).await.unwrap().expect("host.info");
    assert!(!info.daemon_version.is_empty());

    // a call in flight while the link dies: the request goes into a black hole …
    tap.set(FREEZE);
    let c2 = client.clone();
    let call = tokio::spawn(async move { c2.call::<m::HostInfo>(&Empty {}).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!call.is_finished());
    // … then the link is cut; the dialer redials, both sides replay
    let t0 = Instant::now();
    assert_eq!(r.mem.cut("wifi dropped"), 1);
    let again = timeout(WAIT, call).await.expect("call completes after the cut").unwrap().expect("host.info after resume");
    eprintln!("resume latency: cut -> in-flight host.info answered in {:?}", t0.elapsed());
    assert_eq!(again.host_id, info.host_id);
    assert!(r.mem.dials() >= 2);
    assert!(!client.is_closed());
    let _ = welcome;
}
