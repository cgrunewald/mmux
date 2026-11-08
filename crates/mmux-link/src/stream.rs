//! The byte stream a session yields (CONTRACTS §5.2.5; bead f13):
//! `AsyncRead + AsyncWrite + Unpin + Send`, so `mmuxd::server::handle_conn`
//! and `mmux_core` clients run on it unchanged. `poll_shutdown` sends `close`.
//!
//! ```text
//!  poll_write ─► replay (seq, bytes) ≤ 8 MiB / 8192 frames ─► pump ─► data{seq}
//!                     ▲ dropped on peer ack (= frames it has read)
//!  poll_read  ◄─ inbound (seq, bytes) ◄─ pump ◄─ data{seq == rx + 1}
//! ```
//!
//! The session state ([`Core`]) lives here behind one mutex; the per-transport
//! pump (`session.rs`) moves frames between it and a `LinkConn`. Outgoing bytes
//! stay in the replay buffer until the peer acks them, so a transport can die
//! at any point and the next one replays `seq > peer.rx`.

use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
};

use bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{oneshot, Notify},
    time::Instant,
};

use crate::{
    frame::MAX_DATA,
    session::{ACK_EVERY_FRAMES, MAX_UNACKED_BYTES, MAX_UNACKED_FRAMES},
};

/// `io::Error` message (and §13 reason) when a session could not be resumed.
pub const RESUME_LOST: &str = "resume_lost";

/// Session state shared by the stream and its pump.
pub(crate) struct Core {
    // --- outgoing
    /// Next seq to assign (starts at 1).
    pub next_seq: u64,
    /// Unacked frames, oldest first, seqs contiguous.
    pub replay: VecDeque<(u64, Bytes)>,
    pub replay_bytes: usize,
    /// Highest seq written to the current transport.
    pub sent_upto: u64,
    /// Highest seq the peer acked.
    pub peer_acked: u64,
    pub write_waker: Option<Waker>,
    // --- incoming
    /// Highest contiguous seq received.
    pub rx: u64,
    /// Received, not yet read.
    pub inbound: VecDeque<(u64, Bytes)>,
    pub inbound_off: usize,
    pub inbound_bytes: usize,
    /// Highest seq fully read by the stream's reader (what `ack` carries).
    pub consumed: u64,
    pub ack_sent: u64,
    pub ack_due_since: Option<Instant>,
    pub read_waker: Option<Waker>,
    // --- lifecycle
    /// The peer said `close{bye}`: reads end after the inbound buffer.
    pub peer_eof: bool,
    /// Local shutdown/drop: send `close{bye}` once everything is sent.
    pub local_shutdown: bool,
    /// Session over (bye either way).
    pub ended: bool,
    /// Terminal error (`resume_lost`): reads/writes fail after inbound drains.
    pub error: Option<String>,
    /// Stops the pump of the transport currently attached.
    pub detach: Option<oneshot::Sender<()>>,
    /// Bumped on every attach.
    pub gen: u64,
}

impl Core {
    fn new() -> Self {
        Core {
            next_seq: 1,
            replay: VecDeque::new(),
            replay_bytes: 0,
            sent_upto: 0,
            peer_acked: 0,
            write_waker: None,
            rx: 0,
            inbound: VecDeque::new(),
            inbound_off: 0,
            inbound_bytes: 0,
            consumed: 0,
            ack_sent: 0,
            ack_due_since: None,
            read_waker: None,
            peer_eof: false,
            local_shutdown: false,
            ended: false,
            error: None,
            detach: None,
            gen: 0,
        }
    }

    /// Highest seq assigned so far.
    pub fn last_seq(&self) -> u64 { self.next_seq - 1 }

    /// Drop replay frames `≤ ack`; wakes a blocked writer. `Err` if the peer
    /// acks a seq never sent.
    pub fn on_ack(&mut self, ack: u64) -> Result<(), String> {
        if ack > self.last_seq() {
            return Err(format!("ack {ack} beyond last seq {}", self.last_seq()));
        }
        if ack <= self.peer_acked {
            return Ok(());
        }
        while let Some((seq, b)) = self.replay.front() {
            if *seq > ack {
                break;
            }
            self.replay_bytes -= b.len();
            self.replay.pop_front();
        }
        self.peer_acked = ack;
        if self.sent_upto < ack {
            self.sent_upto = ack;
        }
        if let Some(w) = self.write_waker.take() {
            w.wake();
        }
        Ok(())
    }

    /// A new transport took over; the peer has everything `≤ peer_rx`.
    /// Replays `seq > peer_rx` from the buffer. Returns the pump's stop
    /// signal and its generation.
    pub fn attach(&mut self, peer_rx: u64) -> (oneshot::Receiver<()>, u64) {
        if let Some(old) = self.detach.take() {
            let _ = old.send(());
        }
        self.gen += 1;
        // A peer may claim less than it acked (a stale second dialer): replay
        // what is still buffered. More than we sent is clamped.
        let from = peer_rx.clamp(self.peer_acked, self.last_seq());
        let _ = self.on_ack(from);
        self.sent_upto = from; // replay seq > peer.rx
        if self.consumed > self.ack_sent {
            self.ack_due_since = Some(Instant::now());
        }
        let (tx, rx) = oneshot::channel();
        self.detach = Some(tx);
        (rx, self.gen)
    }

    /// Accept `data{seq, b}`: `Ok(true)` new, `Ok(false)` duplicate, `Err` gap.
    pub fn on_data(&mut self, seq: u64, b: Bytes) -> Result<bool, String> {
        if seq <= self.rx {
            return Ok(false); // duplicate: dropped silently
        }
        if seq != self.rx + 1 {
            return Err(format!("gap: got seq {seq}, expected {}", self.rx + 1));
        }
        self.rx = seq;
        if b.is_empty() {
            if self.inbound.is_empty() {
                self.consumed = seq;
            }
        } else {
            self.inbound_bytes += b.len();
            self.inbound.push_back((seq, b));
        }
        if let Some(w) = self.read_waker.take() {
            w.wake();
        }
        Ok(true)
    }

    /// Session failed for good (`resume_lost`).
    pub fn fail(&mut self, why: &str) {
        if self.error.is_none() && !self.ended {
            self.error = Some(why.to_owned());
        }
        if let Some(k) = self.detach.take() {
            let _ = k.send(());
        }
        self.wake_all();
    }

    /// Session ended normally (`close{bye}` either way).
    pub fn end(&mut self, peer_eof: bool) {
        self.ended = true;
        self.peer_eof |= peer_eof;
        self.wake_all();
    }

    pub fn wake_all(&mut self) {
        if let Some(w) = self.read_waker.take() {
            w.wake();
        }
        if let Some(w) = self.write_waker.take() {
            w.wake();
        }
    }

    /// An ack is owed and due now (count) or at `ack_due_since + ACK_IDLE`.
    pub fn ack_pending(&self) -> bool { self.consumed > self.ack_sent }
}

/// The session's shared state plus the pump wake-up.
pub(crate) struct Shared {
    pub id: String,
    pub core: Mutex<Core>,
    /// Wakes the attached pump (new data, ack owed, shutdown).
    pub wake: Notify,
}

impl Shared {
    pub fn new(id: String) -> Arc<Shared> { Arc::new(Shared { id, core: Mutex::new(Core::new()), wake: Notify::new() }) }

    pub fn lock(&self) -> MutexGuard<'_, Core> { self.core.lock().unwrap_or_else(|e| e.into_inner()) }

    pub fn fail(&self, why: &str) {
        self.lock().fail(why);
        self.wake.notify_one();
    }
}

/// Read-only counters of a stream's buffers (tests, `net.status`).
#[derive(Clone)]
pub struct StreamMeter(Arc<Shared>);

impl StreamMeter {
    /// Bytes written but not yet acked by the peer (replay buffer).
    pub fn unacked_bytes(&self) -> usize { self.0.lock().replay_bytes }
    /// Frames in the replay buffer.
    pub fn unacked_frames(&self) -> usize { self.0.lock().replay.len() }
    /// Bytes received but not yet read.
    pub fn unread_bytes(&self) -> usize { self.0.lock().inbound_bytes }
}

/// One resumable byte stream over a link session.
pub struct SessionStream {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for SessionStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("SessionStream").field("session", &self.shared.id).finish() }
}

impl SessionStream {
    pub(crate) fn new(shared: Arc<Shared>) -> Self { Self { shared } }

    /// The session id this stream belongs to.
    pub fn session(&self) -> &str { &self.shared.id }

    /// Buffer counters, usable while the stream is borrowed elsewhere.
    pub fn meter(&self) -> StreamMeter { StreamMeter(self.shared.clone()) }

    /// f57: ends this stream from outside its owner (a hub whose node dialed a newer session).
    pub fn closer(&self) -> StreamCloser { StreamCloser(self.shared.clone()) } // f57
}

/// f57: [`SessionStream::closer`]. `close()` = what dropping the stream does (the session ends with
/// `close{bye}` once the written bytes are out, or when a transport resumes it) and, at once,
/// reads see EOF and writes fail, so the stream's owner (a `Client` mid-call or mid-handshake)
/// lets go now instead of waiting on a peer that is gone.
#[derive(Clone)]
pub struct StreamCloser(Arc<Shared>); // f57

impl StreamCloser {
    // f57
    pub fn close(&self) {
        let mut c = self.0.lock();
        c.local_shutdown = true;
        c.peer_eof = true;
        c.wake_all();
        drop(c);
        self.0.wake.notify_one();
    }

    /// The session id of the stream.
    pub fn session(&self) -> &str { &self.0.id } // f57
}

fn lost(why: &str) -> io::Error { io::Error::new(io::ErrorKind::ConnectionAborted, why.to_owned()) }

impl AsyncRead for SessionStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let shared = &self.shared;
        let mut c = shared.lock();
        let mut copied = 0;
        let mut wake_pump = false;
        while buf.remaining() > 0 {
            let off = c.inbound_off;
            let Some((seq, b)) = c.inbound.front() else { break };
            let (seq, n) = (*seq, (b.len() - off).min(buf.remaining()));
            buf.put_slice(&b[off..off + n]);
            let done = off + n == b.len();
            copied += n;
            c.inbound_bytes -= n;
            if done {
                c.inbound.pop_front();
                c.inbound_off = 0;
                c.consumed = seq;
                if c.consumed - c.ack_sent >= ACK_EVERY_FRAMES {
                    wake_pump = true;
                } else if c.ack_due_since.is_none() {
                    c.ack_due_since = Some(Instant::now());
                    wake_pump = true;
                }
            } else {
                c.inbound_off = off + n;
            }
        }
        let res = if copied > 0 || buf.remaining() == 0 {
            Poll::Ready(Ok(()))
        } else if let Some(e) = &c.error {
            Poll::Ready(Err(lost(e)))
        } else if c.peer_eof || c.ended {
            Poll::Ready(Ok(())) // EOF
        } else {
            c.read_waker = Some(cx.waker().clone());
            Poll::Pending
        };
        drop(c);
        if wake_pump {
            shared.wake.notify_one();
        }
        res
    }
}

impl AsyncWrite for SessionStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let shared = &self.shared;
        let mut c = shared.lock();
        if let Some(e) = &c.error {
            return Poll::Ready(Err(lost(e)));
        }
        if c.ended || c.peer_eof || c.local_shutdown {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "link session closed")));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if c.replay_bytes >= MAX_UNACKED_BYTES || c.replay.len() >= MAX_UNACKED_FRAMES {
            c.write_waker = Some(cx.waker().clone()); // back-pressure until acks
            return Poll::Pending;
        }
        let n = buf.len().min(MAX_DATA).min(MAX_UNACKED_BYTES - c.replay_bytes);
        let seq = c.next_seq;
        c.next_seq += 1;
        c.replay.push_back((seq, Bytes::copy_from_slice(&buf[..n])));
        c.replay_bytes += n;
        drop(c);
        shared.wake.notify_one();
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Written bytes are in the replay buffer; the pump sends them (and
        // replays them after a reconnect) on its own.
        match &self.shared.lock().error {
            Some(e) => Poll::Ready(Err(lost(e))),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.shared.lock().local_shutdown = true;
        self.shared.wake.notify_one(); // pump: send the rest, then close{bye}
        Poll::Ready(Ok(()))
    }
}

impl Drop for SessionStream {
    fn drop(&mut self) {
        self.shared.lock().local_shutdown = true;
        self.shared.wake.notify_one();
    }
}
