//! Authenticated, resumable link sessions (CONTRACTS §5.2; bead f13).
//!
//! ```text
//!  dialer                              hub
//!  hello{node, fabric, session?, rx} ─►
//!                                   ◄─ welcome{session, resumed, rx, hub}
//!  proof{sig over transcript()}     ─►  Authenticator::verify
//!                                   ◄─ ack{rx}   (proof accepted; else close{auth})
//!  data{seq, ack, b} ◄──────────────►  data   (replay seq > peer.rx on resume)
//! ```
//!
//! Wire choices (beyond §5.2's table):
//! 1. The hub confirms an accepted proof with `ack{ack: welcome.rx}` before any
//!    other frame; the dialer yields a stream only after it. A rejected proof
//!    gets `close{code:"auth"}` and the session is never created or attached.
//! 2. `ack` (piggybacked on `data`, or standalone every 64 frames / 200 ms) is
//!    the highest seq the peer's **reader has consumed**, so the 8 MiB replay
//!    limit also bounds the receiver's unread buffer (end-to-end back-pressure).
//!    `hello.rx` / `welcome.rx` are the highest contiguous seq **received**:
//!    resume replays `seq > rx`, nothing received is sent twice.
//! 3. Close codes: `bye` (stream shut down: session over), `auth`, `protocol`
//!    (bad frame, unknown `t`, gap), `timeout` (handshake deadline),
//!    `replaced` (another transport resumed the session: last wins),
//!    `resume_lost` (the session expired between welcome and proof).
//! 4. Link down = driver closed, a `close` other than `bye`, or nothing heard
//!    for `2 × heartbeat + min(5 s, heartbeat)`.

use std::{
    collections::HashMap,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, OnceLock, RwLock}, // f57: AtomicU64, Ordering, RwLock
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
    time::{sleep, sleep_until, timeout_at, Instant},
};

use crate::{
    driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener},
    frame::{LinkMsg, LINK_PROTO},
    stream::{Shared, RESUME_LOST},
};
pub use crate::stream::{SessionStream, StreamMeter};

/// Replay buffer bytes per direction; writers block beyond it.
pub const MAX_UNACKED_BYTES: usize = 8 << 20;
/// Replay buffer frames per direction.
pub const MAX_UNACKED_FRAMES: usize = 8192;
/// How long the hub keeps a detached session.
pub const RESUME_WINDOW: Duration = Duration::from_secs(120);
/// Default heartbeat.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// Handshake deadline.
pub const HANDSHAKE: Duration = Duration::from_secs(10);
/// Standalone `ack` every this many frames …
pub const ACK_EVERY_FRAMES: u64 = 64;
/// … or after this long without outgoing data.
pub const ACK_IDLE: Duration = Duration::from_millis(200);
/// Backoff resets after a link stayed up this long.
pub const BACKOFF_RESET: Duration = Duration::from_secs(60);

/// `"mmux-link-v1\0" + hub.nonce + dialer.nonce + node + "\0" + fabric + "\0" + session`. Real.
pub fn transcript(hub_nonce: &[u8; 32], dialer_nonce: &[u8; 32], node: &str, fabric: &str, session: &str) -> Vec<u8> {
    let mut t = Vec::with_capacity(13 + 64 + node.len() + fabric.len() + session.len() + 2);
    t.extend_from_slice(b"mmux-link-v1\0");
    t.extend_from_slice(hub_nonce);
    t.extend_from_slice(dialer_nonce);
    t.extend_from_slice(node.as_bytes());
    t.push(0);
    t.extend_from_slice(fabric.as_bytes());
    t.push(0);
    t.extend_from_slice(session.as_bytes());
    t
}

/// Signs the dialer's `proof` with its machine key.
pub trait Signer: Send + Sync {
    fn node(&self) -> String;
    /// `"ed25519:<b64>"`.
    fn sign(&self, transcript: &[u8]) -> String;
}

/// The hub's check of a dialer (roster key + optional bearer token).
pub trait Authenticator: Send + Sync {
    fn verify(&self, a: &AuthAttempt) -> Result<(), String>;
}

/// What the hub knows about a dialer at `proof` time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthAttempt {
    pub node: String,
    pub fabric: String,
    pub token: Option<String>,
    pub transcript: Vec<u8>,
    pub sig: String,
    pub remote: String,
}

/// The dialer's `hello` fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HelloSpec {
    pub node: String,
    pub fabric: String,
    pub token: Option<String>,
}

/// A new authenticated session on the hub.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accepted {
    pub node: String,
    pub fabric: String,
    pub session: String,
    pub remote: String,
}

/// Link state as seen by the dialer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinkState {
    #[default]
    Connecting,
    Up {
        since_ms: u64,
        rtt_ms: Option<u32>,
    },
    Down {
        reason: String,
        retry_in_ms: u64,
    },
    Closed,
}

/// Timers (test-shrinkable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOpts {
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub heartbeat: Duration,
    pub resume_window: Duration,
    pub handshake: Duration,
}

impl Default for SessionOpts {
    fn default() -> Self {
        Self { backoff_min: Duration::from_millis(250), backoff_max: Duration::from_secs(30), heartbeat: HEARTBEAT, resume_window: RESUME_WINDOW, handshake: HANDSHAKE }
    }
}

impl SessionOpts {
    /// Silence after which a transport is dead: 2 missed heartbeats + min(5 s, heartbeat).
    pub fn dead_after(&self) -> Duration { self.heartbeat * 2 + self.heartbeat.min(Duration::from_secs(5)) }
}

// ---------------------------------------------------------------- helpers

/// 32 bytes from the OS CSPRNG (ring's `SystemRandom`). Nonces and session ids
/// must be unguessable; a failure to read the OS RNG is not recoverable.
pub(crate) fn random32() -> [u8; 32] {
    use ring::rand::SecureRandom;
    let mut out = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut out).expect("OS random number generator unavailable");
    out
}

fn new_session_id() -> String { random32()[..16].iter().map(|b| format!("{b:02x}")).collect() }

/// Monotonic ms since the first call (ping/pong clock).
fn mono_ms() -> u64 {
    static BASE: OnceLock<std::time::Instant> = OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn unix_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

async fn send(conn: &LinkConn, m: &LinkMsg) -> Result<(), LinkError> {
    let f = m.encode()?;
    conn.tx.send(f).await.map_err(|_| closed_err(conn))
}

fn closed_err(conn: &LinkConn) -> LinkError { LinkError::Closed(conn.closed.borrow().clone().unwrap_or_else(|| "link closed".into())) }

/// Best effort `close{code}` (never blocks).
fn send_close(conn: &LinkConn, code: &str, reason: &str) {
    if let Ok(f) = LinkMsg::close(code, reason).encode() {
        let _ = conn.tx.try_send(f);
    }
}

/// Next frame within the deadline (handshake phase).
async fn recv_until(conn: &mut LinkConn, deadline: Instant) -> Result<LinkMsg, LinkError> {
    match timeout_at(deadline, conn.rx.recv()).await {
        Err(_) => Err(LinkError::Closed("handshake timeout".into())),
        Ok(None) => Err(closed_err(conn)),
        Ok(Some(f)) => LinkMsg::decode(&f),
    }
}

fn close_to_err(code: &str, reason: String) -> LinkError {
    match code {
        "auth" => LinkError::Auth(reason),
        "protocol" => LinkError::Protocol(reason),
        "too_large" => LinkError::Protocol(format!("too large: {reason}")),
        _ => LinkError::Closed(if reason.is_empty() { code.to_owned() } else { format!("{code}: {reason}") }),
    }
}

// ---------------------------------------------------------------- pump

/// Why a transport stopped carrying a session.
#[derive(Debug)]
enum End {
    /// Transport died; the session may resume.
    Lost(String),
    /// Session over (`close{bye}` sent or received).
    Bye,
    /// Another transport took over, or the session failed.
    Detached,
}

enum Out {
    Frame(LinkMsg),
    Bye,
}

/// Move frames between `shared` and `conn` until the transport ends.
async fn pump(shared: Arc<Shared>, mut conn: LinkConn, opts: &SessionOpts, mut stop: oneshot::Receiver<()>, state: Option<&watch::Sender<LinkState>>, heard: Option<&AtomicU64>) -> End { // f57: heard
    let mut ctrl: std::collections::VecDeque<LinkMsg> = std::collections::VecDeque::new();
    let dead_after = opts.dead_after();
    let mut last_heard = Instant::now();
    let mut ping = tokio::time::interval(opts.heartbeat);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // what is owed, under one short lock
        let (has_out, ack_at) = {
            let c = shared.lock();
            let bye_due = c.local_shutdown && !c.ended && c.sent_upto == c.last_seq();
            let ack_now = c.ack_pending() && c.consumed - c.ack_sent >= ACK_EVERY_FRAMES;
            let has = !ctrl.is_empty() || c.sent_upto < c.last_seq() || bye_due || ack_now;
            let at = if c.ack_pending() { c.ack_due_since.map(|t| t + ACK_IDLE) } else { None };
            (has, at)
        };
        let notified = shared.wake.notified();
        tokio::select! {
            biased;
            _ = &mut stop => {
                send_close(&conn, "replaced", "session moved to another link or ended");
                return End::Detached;
            }
            f = conn.rx.recv() => {
                let Some(f) = f else { return End::Lost(closed_err(&conn).to_string()) };
                last_heard = Instant::now();
                match LinkMsg::decode(&f) {
                    Err(e) => {
                        send_close(&conn, e.code(), &e.to_string());
                        return End::Lost(e.to_string());
                    }
                    Ok(m) => {
                        if let (Some(h), LinkMsg::Pong { .. }) = (heard, &m) {
                            h.store(mono_ms(), Ordering::Relaxed); // f57: a pong = the hub read our ping and answered
                        }
                        if let Some(end) = on_frame(&shared, &conn, m, &mut ctrl, state) {
                            return end;
                        }
                    }
                }
            }
            permit = conn.tx.reserve(), if has_out => {
                let Ok(permit) = permit else { return End::Lost(closed_err(&conn).to_string()) };
                match next_out(&shared, &mut ctrl) {
                    Some(Out::Frame(m)) => match m.encode() {
                        Ok(f) => permit.send(f),
                        Err(e) => return End::Lost(e.to_string()),
                    },
                    Some(Out::Bye) => {
                        if let Ok(f) = LinkMsg::close("bye", "stream closed").encode() {
                            permit.send(f);
                        }
                        shared.lock().end(false);
                        return End::Bye;
                    }
                    None => {}
                }
            }
            _ = notified => {}
            _ = ping.tick() => {
                if conn.closed.borrow().is_some() {
                    return End::Lost(closed_err(&conn).to_string());
                }
                ctrl.push_back(LinkMsg::Ping { ms: mono_ms() });
            }
            _ = sleep_until(last_heard + dead_after) => {
                send_close(&conn, "timeout", "heartbeat");
                return End::Lost(format!("no frames for {} ms (heartbeat)", dead_after.as_millis()));
            }
            _ = sleep_until(ack_at.unwrap_or_else(Instant::now)), if ack_at.is_some() => {
                let mut c = shared.lock();
                if c.ack_pending() {
                    let ack = c.consumed;
                    c.ack_sent = ack;
                    c.ack_due_since = None;
                    ctrl.push_back(LinkMsg::Ack { ack });
                }
            }
        }
    }
}

/// The next frame to send: control first, then data (with the ack
/// piggybacked), a count-due ack, then `close{bye}` once everything is out.
fn next_out(shared: &Shared, ctrl: &mut std::collections::VecDeque<LinkMsg>) -> Option<Out> {
    if let Some(m) = ctrl.pop_front() {
        return Some(Out::Frame(m));
    }
    let mut c = shared.lock();
    if c.sent_upto < c.last_seq() {
        let seq = c.sent_upto + 1;
        let first = c.replay.front().map(|(s, _)| *s)?;
        let b = c.replay.get((seq - first) as usize).map(|(_, b)| b.clone())?;
        c.sent_upto = seq;
        let ack = c.consumed;
        c.ack_sent = ack;
        c.ack_due_since = None;
        return Some(Out::Frame(LinkMsg::Data { seq, ack, b }));
    }
    if c.ack_pending() && c.consumed - c.ack_sent >= ACK_EVERY_FRAMES {
        let ack = c.consumed;
        c.ack_sent = ack;
        c.ack_due_since = None;
        return Some(Out::Frame(LinkMsg::Ack { ack }));
    }
    if c.local_shutdown && !c.ended {
        return Some(Out::Bye);
    }
    None
}

/// Apply one inbound frame; `Some` ends the transport.
fn on_frame(shared: &Shared, conn: &LinkConn, m: LinkMsg, ctrl: &mut std::collections::VecDeque<LinkMsg>, state: Option<&watch::Sender<LinkState>>) -> Option<End> {
    let proto = |why: String| {
        send_close(conn, "protocol", &why);
        Some(End::Lost(format!("protocol: {why}")))
    };
    match m {
        LinkMsg::Data { seq, ack, b } => {
            let mut c = shared.lock();
            if let Err(e) = c.on_ack(ack) {
                drop(c);
                return proto(e);
            }
            if let Err(e) = c.on_data(seq, b) {
                drop(c);
                return proto(e);
            }
            None
        }
        LinkMsg::Ack { ack } => {
            let r = shared.lock().on_ack(ack);
            r.err().and_then(proto)
        }
        LinkMsg::Ping { ms } => {
            ctrl.push_back(LinkMsg::Pong { ms });
            None
        }
        LinkMsg::Pong { ms } => {
            let rtt = mono_ms().saturating_sub(ms).min(u32::MAX as u64) as u32;
            if let Some(s) = state {
                s.send_modify(|st| {
                    if let LinkState::Up { rtt_ms, .. } = st {
                        *rtt_ms = Some(rtt);
                    }
                });
            }
            None
        }
        LinkMsg::Close { code, reason } => {
            if code == "bye" {
                shared.lock().end(true);
                Some(End::Bye)
            } else {
                Some(End::Lost(close_to_err(&code, reason).to_string()))
            }
        }
        other @ (LinkMsg::Hello { .. } | LinkMsg::Welcome { .. } | LinkMsg::Proof { .. }) => proto(format!("unexpected {} after handshake", other.tag())),
    }
}

// ---------------------------------------------------------------- dialer

/// Control of a dialer session.
pub struct SessionHandle {
    state: watch::Receiver<LinkState>,
    closing: watch::Sender<bool>,
    current: Arc<Mutex<Option<Arc<Shared>>>>,
    heard: Arc<AtomicU64>, // f57: mono ms of the last pong (or of the handshake) on the current transport
}

impl SessionHandle {
    pub fn state(&self) -> watch::Receiver<LinkState> { self.state.clone() }

    /// f57: time since the hub last answered a ping on the current transport (or since the
    /// handshake); `None` unless the link is `Up`. A healthy link gets a pong every heartbeat, so
    /// a longer silence means the hub stopped reading or answering (half-open, frozen peer, a
    /// writer that cannot send). Data from the hub does not count: it proves only one direction.
    pub fn silent_for(&self) -> Option<Duration> {
        if !matches!(*self.state.borrow(), LinkState::Up { .. }) {
            return None;
        }
        Some(Duration::from_millis(mono_ms().saturating_sub(self.heard.load(Ordering::Relaxed))))
    }

    /// Close for good (`close{code:"bye"}` after the written bytes), no redial.
    pub fn close(&self) {
        self.closing.send_replace(true);
        if let Some(s) = self.current.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            s.lock().local_shutdown = true;
            s.wake.notify_one();
        }
    }
}

/// The dialing side: redials and resumes; yields a new stream only when resume
/// is impossible (§5.2.4).
pub struct SessionClient;

impl SessionClient {
    pub fn start(driver: Arc<dyn LinkDriver>, target: DialTarget, hello: HelloSpec, signer: Arc<dyn Signer>) -> (mpsc::Receiver<SessionStream>, SessionHandle) {
        Self::start_with(driver, target, hello, signer, SessionOpts::default())
    }

    /// Needs a tokio runtime (spawns the dial loop).
    pub fn start_with(
        driver: Arc<dyn LinkDriver>,
        target: DialTarget,
        hello: HelloSpec,
        signer: Arc<dyn Signer>,
        opts: SessionOpts,
    ) -> (mpsc::Receiver<SessionStream>, SessionHandle) {
        let (streams_tx, streams) = mpsc::channel(4);
        let (state_tx, state) = watch::channel(LinkState::Connecting);
        let (closing, closing_rx) = watch::channel(false);
        let current = Arc::new(Mutex::new(None));
        let heard = Arc::new(AtomicU64::new(0)); // f57
        let dialer = Dialer { driver, target, hello, signer, opts, state: state_tx, streams: streams_tx, closing: closing_rx, current: current.clone(), heard: heard.clone() }; // f57: heard
        let span = tracing::info_span!(target: "mmux_link", "link", peer = %dialer.target.peer, node = %dialer.hello.node, fabric = %dialer.hello.fabric);
        tokio::spawn(tracing::Instrument::instrument(dialer.run(), span));
        (streams, SessionHandle { state, closing, current, heard }) // f57: heard
    }
}

struct Dialer {
    driver: Arc<dyn LinkDriver>,
    target: DialTarget,
    hello: HelloSpec,
    signer: Arc<dyn Signer>,
    opts: SessionOpts,
    state: watch::Sender<LinkState>,
    streams: mpsc::Sender<SessionStream>,
    closing: watch::Receiver<bool>,
    current: Arc<Mutex<Option<Arc<Shared>>>>,
    heard: Arc<AtomicU64>, // f57
}

/// One authenticated transport, attached to `shared`.
struct Attached {
    conn: LinkConn,
    shared: Arc<Shared>,
    stop: oneshot::Receiver<()>,
}

impl Dialer {
    fn set_current(&self, s: Option<Arc<Shared>>) { *self.current.lock().unwrap_or_else(|e| e.into_inner()) = s; }

    fn closing(&self) -> bool { *self.closing.borrow() }

    async fn run(mut self) {
        let mut cur: Option<Arc<Shared>> = None;
        let mut backoff = self.opts.backoff_min;
        let mut fails: u32 = 0; // consecutive dial/handshake failures (the first one warns)
        loop {
            if self.closing() {
                break;
            }
            self.state.send_replace(LinkState::Connecting);
            let reason = match self.connect(&mut cur).await {
                Ok(Attached { conn, shared, stop }) => {
                    let up = Instant::now();
                    if fails > 0 {
                        tracing::info!(target: "mmux_link", session = %shared.id, after_failures = fails, "link up");
                    } else {
                        tracing::info!(target: "mmux_link", session = %shared.id, "link up");
                    }
                    fails = 0;
                    let sid = shared.id.clone();
                    self.heard.store(mono_ms(), Ordering::Relaxed); // f57: the ack after proof was just heard
                    self.state.send_replace(LinkState::Up { since_ms: unix_ms(), rtt_ms: None });
                    if self.closing() {
                        let mut c = shared.lock();
                        c.local_shutdown = true;
                    }
                    let end = pump(shared, conn, &self.opts, stop, Some(&self.state), Some(&self.heard)).await; // f57: heard
                    if up.elapsed() >= BACKOFF_RESET {
                        backoff = self.opts.backoff_min;
                    }
                    let up_ms = up.elapsed().as_millis() as u64;
                    match end {
                        End::Lost(r) => {
                            tracing::warn!(target: "mmux_link", session = %sid, err = %r, up_ms, "link lost; reconnecting");
                            r
                        }
                        End::Bye | End::Detached => {
                            // the session is over; start a fresh one unless closing
                            // or nobody takes streams any more
                            tracing::info!(target: "mmux_link", up_ms, "link session ended");
                            cur = None;
                            self.set_current(None);
                            if self.closing() || self.streams.is_closed() {
                                break;
                            }
                            "session closed".to_owned()
                        }
                    }
                }
                Err(e) => {
                    fails += 1;
                    if fails == 1 {
                        tracing::warn!(target: "mmux_link", err = %e, code = e.code(), "link connect failed; retrying with backoff");
                    }
                    e.to_string()
                }
            };
            if self.closing() {
                break;
            }
            let delay = jitter(backoff);
            backoff = (backoff * 2).min(self.opts.backoff_max);
            tracing::debug!(target: "mmux_link", peer = %self.target.peer, %reason, retry_in_ms = delay.as_millis() as u64, attempt = fails, "link down");
            self.state.send_replace(LinkState::Down { reason, retry_in_ms: delay.as_millis() as u64 });
            tokio::select! {
                _ = sleep(delay) => {}
                _ = self.closing.wait_for(|c| *c) => break,
            }
        }
        if let Some(s) = cur {
            s.lock().end(false);
        }
        self.set_current(None);
        self.state.send_replace(LinkState::Closed);
        tracing::info!(target: "mmux_link", "link closed");
    }

    /// Dial, handshake, and attach to the current session (or a new one).
    async fn connect(&self, cur: &mut Option<Arc<Shared>>) -> Result<Attached, LinkError> {
        let dial_deadline = Duration::from_millis(self.target.connect_timeout_ms.max(1));
        let mut conn = tokio::time::timeout(dial_deadline, self.driver.dial(&self.target)).await.map_err(|_| LinkError::Dial(format!("{}: connect timeout", self.target.url)))??;
        let deadline = Instant::now() + self.opts.handshake;
        let res = self.handshake(&mut conn, cur, deadline).await;
        if let Err(e) = &res {
            send_close(&conn, e.code(), &e.to_string());
        }
        let (shared, peer_rx) = res?;
        let (stop, _gen) = shared.lock().attach(peer_rx);
        Ok(Attached { conn, shared, stop })
    }

    async fn handshake(&self, conn: &mut LinkConn, cur: &mut Option<Arc<Shared>>, deadline: Instant) -> Result<(Arc<Shared>, u64), LinkError> {
        let nonce = random32();
        let (old_id, rx) = match cur {
            Some(s) => (Some(s.id.clone()), s.lock().rx),
            None => (None, 0),
        };
        let hello = LinkMsg::Hello { proto: LINK_PROTO, node: self.hello.node.clone(), fabric: self.hello.fabric.clone(), session: old_id.clone(), rx, nonce, token: self.hello.token.clone() };
        send(conn, &hello).await?;
        let (session, resumed, peer_rx, hub_nonce) = match recv_until(conn, deadline).await? {
            LinkMsg::Welcome { session, resumed, rx, nonce, .. } => (session, resumed, rx, nonce),
            LinkMsg::Close { code, reason } => return Err(close_to_err(&code, reason)),
            other => return Err(LinkError::Protocol(format!("expected welcome, got {}", other.tag()))),
        };
        let resumed = resumed && old_id.as_deref() == Some(session.as_str());
        let sig = self.signer.sign(&transcript(&hub_nonce, &nonce, &self.hello.node, &self.hello.fabric, &session));
        send(conn, &LinkMsg::Proof { sig }).await?;
        match recv_until(conn, deadline).await? {
            LinkMsg::Ack { .. } => {}
            LinkMsg::Close { code, reason } => return Err(close_to_err(&code, reason)),
            other => return Err(LinkError::Protocol(format!("expected ack after proof, got {}", other.tag()))),
        }
        if resumed {
            let s = cur.clone().expect("resumed implies a current session");
            if peer_rx > s.lock().last_seq() {
                return Err(LinkError::Protocol(format!("hub claims rx {peer_rx} beyond our last seq")));
            }
            return Ok((s, peer_rx));
        }
        // resume impossible: the old stream ends with resume_lost, a new one starts
        if let Some(old) = cur.take() {
            tracing::info!(target: "mmux_link", peer = %self.target.peer, old = %old.id, new = %session, "link session not resumable");
            old.fail(RESUME_LOST);
        }
        let s = Shared::new(session);
        *cur = Some(s.clone());
        self.set_current(Some(s.clone()));
        if *self.closing.borrow() {
            s.lock().local_shutdown = true;
        }
        if let Err(mpsc::error::TrySendError::Full(st)) = self.streams.try_send(SessionStream::new(s.clone())) {
            // the receiver is slow; hand it over without blocking the handshake
            let tx = self.streams.clone();
            tokio::spawn(async move {
                let _ = tx.send(st).await;
            });
        }
        Ok((s, 0))
    }
}

/// `d ± 20 %`.
fn jitter(d: Duration) -> Duration {
    let r = u64::from_le_bytes(random32()[..8].try_into().unwrap_or([0; 8]));
    let frac = (r % 4001) as f64 / 10_000.0 - 0.2; // -0.2 ..= 0.2
    d.mul_f64(1.0 + frac)
}

// ---------------------------------------------------------------- hub

struct Entry {
    shared: Arc<Shared>,
    node: String,
    fabric: String,
}

struct ServerInner {
    auth: Arc<dyn Authenticator>,
    opts: RwLock<SessionOpts>, // f57: heartbeat settable after start (SessionServer::set_heartbeat)
    hub: String,
    sessions: Mutex<HashMap<String, Entry>>,
    new_tx: mpsc::Sender<(Accepted, SessionStream)>,
}

/// The hub side: authenticates dialers, keeps detached sessions for resume.
pub struct SessionServer {
    listener: Arc<dyn LinkListener>,
    inner: Arc<ServerInner>,
    new_rx: tokio::sync::Mutex<mpsc::Receiver<(Accepted, SessionStream)>>,
    acceptor: Mutex<Option<AbortHandle>>,
}

impl SessionServer {
    pub fn new(listener: Arc<dyn LinkListener>, auth: Arc<dyn Authenticator>, resume_window: Duration) -> Self {
        Self::with_opts(listener, auth, SessionOpts { resume_window, ..SessionOpts::default() })
    }

    /// [`SessionServer::new`] with every timer (heartbeat, handshake, resume window).
    pub fn with_opts(listener: Arc<dyn LinkListener>, auth: Arc<dyn Authenticator>, opts: SessionOpts) -> Self {
        let (new_tx, new_rx) = mpsc::channel(64);
        let inner = Arc::new(ServerInner { auth, opts: RwLock::new(opts), hub: listener.local_url(), sessions: Mutex::new(HashMap::new()), new_tx }); // f57: RwLock
        Self { listener, inner, new_rx: tokio::sync::Mutex::new(new_rx), acceptor: Mutex::new(None) }
    }

    /// The next **new** authenticated session (resumes re-bind inside).
    /// The first call starts accepting links.
    pub async fn accept(&self) -> Result<(Accepted, SessionStream), LinkError> {
        {
            let mut a = self.acceptor.lock().unwrap_or_else(|e| e.into_inner());
            if a.is_none() {
                let (l, inner) = (self.listener.clone(), self.inner.clone());
                *a = Some(tokio::spawn(accept_loop(l, inner)).abort_handle());
            }
        }
        self.new_rx.lock().await.recv().await.ok_or_else(|| LinkError::Closed("listener closed".into()))
    }

    pub fn local_url(&self) -> String { self.listener.local_url() }

    /// f57: the heartbeat of transports accepted from now on (a hub takes it from the fabric's
    /// signed network doc, which may arrive after the listener is up). Silence beyond
    /// [`SessionOpts::dead_after`] detaches a transport (half-open peers).
    pub fn set_heartbeat(&self, heartbeat: Duration) { self.inner.opts.write().unwrap_or_else(|e| e.into_inner()).heartbeat = heartbeat.max(Duration::from_millis(50)); }

    /// f57: the current timers.
    pub fn opts(&self) -> SessionOpts { self.inner.opts() }

    /// Sessions the hub holds (attached or detached within the resume window).
    pub fn sessions(&self) -> usize { self.inner.sessions.lock().unwrap_or_else(|e| e.into_inner()).len() }
}

impl Drop for SessionServer {
    fn drop(&mut self) {
        if let Some(a) = self.acceptor.lock().unwrap_or_else(|e| e.into_inner()).take() {
            a.abort();
        }
    }
}

impl ServerInner {
    fn opts(&self) -> SessionOpts { self.opts.read().unwrap_or_else(|e| e.into_inner()).clone() } // f57
}

async fn accept_loop(listener: Arc<dyn LinkListener>, inner: Arc<ServerInner>) {
    loop {
        match listener.accept().await {
            Ok((conn, remote)) => {
                tokio::spawn(serve_conn(inner.clone(), conn, remote));
            }
            Err(e) => {
                tracing::debug!(target: "mmux_link", error = %e, "link listener stopped");
                return; // dropping new_tx ends accept()
            }
        }
    }
}

async fn serve_conn(inner: Arc<ServerInner>, mut conn: LinkConn, remote: String) {
    let opts = inner.opts(); // f57
    let deadline = Instant::now() + opts.handshake;
    let fail = |conn: &LinkConn, code: &str, why: String| {
        if code == "auth" {
            tracing::warn!(target: "mmux_link", %remote, code, err = %why, "link handshake refused: auth");
        } else {
            tracing::debug!(target: "mmux_link", %remote, code, %why, "link handshake refused");
        }
        send_close(conn, code, &why);
    };
    let (node, fabric, want, peer_rx, dialer_nonce, token) = match recv_until(&mut conn, deadline).await {
        Ok(LinkMsg::Hello { proto, node, fabric, session, rx, nonce, token }) => {
            if proto != LINK_PROTO {
                return fail(&conn, "protocol", format!("link proto {proto} unsupported (want {LINK_PROTO})"));
            }
            (node, fabric, session, rx, nonce, token)
        }
        Ok(other) => return fail(&conn, "protocol", format!("expected hello, got {}", other.tag())),
        Err(e) => return fail(&conn, if e.to_string().contains("handshake timeout") { "timeout" } else { e.code() }, e.to_string()),
    };
    let (session, resumed, our_rx) = {
        let s = inner.sessions.lock().unwrap_or_else(|e| e.into_inner());
        match want.as_ref().and_then(|id| s.get(id).map(|e| (id, e))) {
            Some((id, e)) if e.node == node && e.fabric == fabric => (id.clone(), true, e.shared.lock().rx),
            _ => (new_session_id(), false, 0),
        }
    };
    let hub_nonce = random32();
    if send(&conn, &LinkMsg::Welcome { session: session.clone(), resumed, rx: our_rx, hub: inner.hub.clone(), nonce: hub_nonce }).await.is_err() {
        return;
    }
    let sig = match recv_until(&mut conn, deadline).await {
        Ok(LinkMsg::Proof { sig }) => sig,
        Ok(LinkMsg::Data { .. }) => return fail(&conn, "auth", "data before proof".into()),
        Ok(other) => return fail(&conn, "auth", format!("expected proof, got {}", other.tag())),
        Err(e) => return fail(&conn, if e.to_string().contains("handshake timeout") { "timeout" } else { e.code() }, e.to_string()),
    };
    let attempt = AuthAttempt { node: node.clone(), fabric: fabric.clone(), token, transcript: transcript(&hub_nonce, &dialer_nonce, &node, &fabric, &session), sig, remote: remote.clone() };
    if let Err(why) = inner.auth.verify(&attempt) {
        tracing::debug!(target: "mmux_link", %node, %fabric, "link auth rejected");
        return fail(&conn, "auth", why);
    }
    if resumed {
        tracing::debug!(target: "mmux_link", %node, %fabric, %session, %remote, "link session resumed");
    }
    // authenticated: attach (resume) or create
    let (shared, stop, gen, is_new) = {
        let mut s = inner.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if resumed {
            let Some(e) = s.get(&session) else {
                drop(s);
                return fail(&conn, "resume_lost", "session expired during handshake".into());
            };
            let (stop, gen) = e.shared.lock().attach(peer_rx);
            (e.shared.clone(), stop, gen, false)
        } else {
            let shared = Shared::new(session.clone());
            let (stop, gen) = shared.lock().attach(0);
            s.insert(session.clone(), Entry { shared: shared.clone(), node: node.clone(), fabric: fabric.clone() });
            (shared, stop, gen, true)
        }
    };
    if send(&conn, &LinkMsg::Ack { ack: our_rx }).await.is_err() {
        detached(&inner, &shared, gen, "link closed after proof".into());
        return;
    }
    if is_new {
        let acc = Accepted { node, fabric, session: session.clone(), remote };
        if inner.new_tx.send((acc, SessionStream::new(shared.clone()))).await.is_err() {
            inner.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&session);
            send_close(&conn, "bye", "hub not accepting");
            return;
        }
    }
    match pump(shared.clone(), conn, &opts, stop, None, None).await { // f57: opts read at accept
        End::Lost(why) => detached(&inner, &shared, gen, why),
        End::Bye => {
            let mut s = inner.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if s.get(&session).is_some_and(|e| Arc::ptr_eq(&e.shared, &shared)) {
                s.remove(&session);
            }
        }
        End::Detached => {}
    }
}

/// A transport of `shared` died: keep the session `resume_window`, then
/// expire it (`resume_lost`) unless a newer transport attached.
fn detached(inner: &Arc<ServerInner>, shared: &Arc<Shared>, gen: u64, why: String) {
    tracing::debug!(target: "mmux_link", session = %shared.id, %why, "link session detached");
    let (inner, shared) = (inner.clone(), shared.clone());
    tokio::spawn(async move {
        sleep(inner.opts().resume_window).await; // f57
        let expired = {
            let mut s = inner.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let c = shared.lock();
            let still = c.gen == gen && !c.ended;
            drop(c);
            if still && s.get(&shared.id).is_some_and(|e| Arc::ptr_eq(&e.shared, &shared)) {
                s.remove(&shared.id);
                true
            } else {
                false
            }
        };
        if expired {
            tracing::info!(target: "mmux_link", session = %shared.id, "link session expired (resume window over)");
            shared.fail(RESUME_LOST);
        }
    });
}
