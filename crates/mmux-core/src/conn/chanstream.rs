//! PORTFWD channels as byte streams on the Mac, and channel ↔ channel splice
//! (docs/relay.html "How a bridge moves bytes").
//!
//! ```text
//!  node A: relay.accepted ch ──► ChanStream::adopt(client_a, ch) ─┐
//!                                                                 ├─ splice(a, b, counters)
//!  node B: resource.portfwd.open{port} ─► ChanStream::open_portfwd(client_b, port) ─┘
//!           bytes_ab: A → B · bytes_ba: B → A · either CLOSE / EOF / Lost ends both
//! ```
//!
//! Flow control is `resource.portfwd.open`'s (see [`super::portfwd`]), both
//! directions per channel:
//!
//! - **us → daemon** (`write`, `send`): `credit` starts at 0; the daemon grants
//!   [`super::portfwd::DAEMON_WINDOW`] right after the open, then a CREDIT per batch it wrote
//!   to its TCP socket. We never send more than we hold (overrun = CLOSE).
//! - **daemon → us** (`read`, `next`): [`Client::open_channel`] grants the
//!   client window ([`DEFAULT_WINDOW`]); we give CREDIT back only for bytes the
//!   consumer took (`consumed`), every window/4. Bytes that arrive while a
//!   `write` waits for credit sit in `inbox`, bounded by that window.
//!
//! [`splice`] never grants A's daemon credit for bytes it has not yet handed
//! to B, so at most one window per direction is buffered on the Mac
//! ([`SpliceCounters::max_pending`] records the high-water mark).
//!
//! Close: either side's CLOSE ends the channel both ways (no half-close).
//! [`ChanStream::close`] (and `Drop`) always leaves the daemon a CLOSE, also
//! in answer to the daemon's own EOF-CLOSE: the daemon frees the channel's
//! socket and listener slot on it (mmuxd `streams::EOF_GRACE` is its backstop).
//!
//! Frames that reach the connection before the channel is registered (the
//! daemon's initial CREDIT, early PORTFWD bytes of a `relay.accepted`
//! channel) are held by the client's orphan buffer and replayed by
//! `open_channel`, so `adopt` after the event loses nothing.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use bytes::Bytes;
use mmux_proto::{
    frame::{Frame, FrameKind, MAX_PAYLOAD_LEN},
    methods::{m, PortFwdOpenParams},
    stream::CloseReason,
    ChannelId,
};

use super::client::{ChanMsg, Client, ConnError, PaneChannel, DEFAULT_WINDOW};

/// Bytes moved by [`splice`].
#[derive(Debug, Default)]
pub struct SpliceCounters {
    /// a → b
    pub bytes_ab: AtomicU64,
    /// b → a
    pub bytes_ba: AtomicU64,
    /// Most bytes held on the Mac for one direction at once (≤ one window).
    pub max_pending: AtomicU64,
}

/// What the channel delivered.
enum Ev {
    Data(Bytes),
    /// The daemon granted more send credit (already added to `credit`).
    Credit,
    /// The channel ended: `Ok` = CLOSE / EOF from the daemon, `Err` = connection lost.
    End(Result<(), String>),
}

/// One PORTFWD channel on a daemon connection, read and written as bytes.
pub struct ChanStream {
    client: Client,
    channel: ChannelId,
    /// `None` once closed (by us or the daemon).
    ch: Option<PaneChannel>,
    /// us → daemon budget (the daemon's CREDIT frames).
    credit: u64,
    /// Bytes sent that the daemon has not yet re-credited (not yet written to its socket).
    inflight: u64,
    /// daemon → us bytes consumed but not yet re-granted.
    unacked: u32,
    /// daemon → us bytes received while a `write` waited for credit.
    inbox: VecDeque<Bytes>,
    /// How the channel ended, once it did.
    ended: Option<Result<(), String>>,
    /// Our CLOSE went out (or is not owed: the connection is gone).
    closed: bool,
}

impl std::fmt::Debug for ChanStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChanStream(ch {}, credit {}, ended {:?})", self.channel.0, self.credit, self.ended)
    }
}

impl ChanStream {
    /// `resource.portfwd.open{port}` on `client` + open the channel.
    pub async fn open_portfwd(client: &Client, port: u16) -> Result<ChanStream, ConnError> {
        let r = client.call::<m::ResourcePortfwdOpen>(&PortFwdOpenParams::port(port)).await?;
        Self::adopt(client, r.channel).await
    }

    /// Take over a channel the daemon already opened (`relay.accepted`).
    pub async fn adopt(client: &Client, ch: ChannelId) -> Result<ChanStream, ConnError> {
        let pc = client.open_channel(ch).await?;
        Ok(ChanStream { client: client.clone(), channel: ch, ch: Some(pc), credit: 0, inflight: 0, unacked: 0, inbox: VecDeque::new(), ended: None, closed: false })
    }

    pub fn channel(&self) -> ChannelId { self.channel }

    /// Next bytes; `Ok(None)` = the peer closed (CLOSE / EOF).
    pub async fn read(&mut self) -> Result<Option<Bytes>, ConnError> {
        let b = loop {
            if let Some(b) = self.inbox.pop_front() {
                break b;
            }
            match self.next().await {
                Ev::Data(b) => break b,
                Ev::Credit => {}
                Ev::End(Ok(())) => return Ok(None),
                Ev::End(Err(e)) => return Err(ConnError::Closed(e)),
            }
        };
        self.consumed(b.len()).await;
        Ok(Some(b))
    }

    /// Send `bytes`, waiting for the daemon's CREDIT as needed.
    pub async fn write(&mut self, mut bytes: &[u8]) -> Result<(), ConnError> {
        while !bytes.is_empty() {
            if self.credit == 0 {
                match self.next().await {
                    // held (without granting credit) until `read` takes it
                    Ev::Data(b) => self.inbox.push_back(b),
                    Ev::Credit => {}
                    Ev::End(Ok(())) => return Err(ConnError::Closed("channel closed by the daemon".into())),
                    Ev::End(Err(e)) => return Err(ConnError::Closed(e)),
                }
                continue;
            }
            let n = (self.credit as usize).min(bytes.len()).min(MAX_PAYLOAD_LEN);
            self.send(Bytes::copy_from_slice(&bytes[..n])).await?;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// CLOSE the channel (idempotent). A daemon CLOSE is answered with CLOSE
    /// too: the daemon frees the channel's stream, socket and listener slot
    /// only on the client's CLOSE. Nothing goes out once the connection is lost.
    pub async fn close(&mut self) {
        if let Some(f) = self.owed_close() {
            let _ = self.client.send_frame(f).await;
        }
    }

    /// Mark closed; the CLOSE frame still owed to the daemon, if any.
    fn owed_close(&mut self) -> Option<Frame> {
        if std::mem::replace(&mut self.closed, true) {
            return None;
        }
        // Still open: PaneChannel's Drop sends the CLOSE.
        let was_open = self.ch.take().is_some();
        let daemon_closed = !was_open && matches!(self.ended, Some(Ok(())));
        if self.ended.is_none() {
            self.ended = Some(Ok(()));
        }
        daemon_closed.then(|| Frame::close(self.channel, &CloseReason { code: None, message: "closed".into() }).ok()).flatten()
    }

    /// Next channel event (CREDIT is added to `credit`, then reported). Cancel-safe.
    async fn next(&mut self) -> Ev {
        loop {
            if let Some(e) = &self.ended {
                return Ev::End(e.clone());
            }
            let Some(ch) = self.ch.as_mut() else { return Ev::End(Ok(())) };
            let end = match ch.recv().await {
                Some(ChanMsg::Frame(f)) if f.kind == FrameKind::PortFwd => return Ev::Data(f.payload),
                Some(ChanMsg::Frame(f)) if f.kind == FrameKind::Credit => {
                    let n = f.as_credit().unwrap_or(0) as u64;
                    self.credit += n;
                    // the open's initial grant arrives with nothing in flight
                    self.inflight = self.inflight.saturating_sub(n);
                    return Ev::Credit;
                }
                Some(ChanMsg::Close(_)) => Ok(()),
                Some(ChanMsg::Lost(why)) => Err(why),
                None => Err("connection gone".to_owned()),
                Some(_) => continue,
            };
            self.ended = Some(end.clone());
            self.ch = None;
            return Ev::End(end);
        }
    }

    /// Re-grant the daemon `n` consumed bytes (batched every window/4).
    async fn consumed(&mut self, n: usize) {
        self.unacked = self.unacked.saturating_add(n as u32);
        if self.unacked >= DEFAULT_WINDOW / 4 && self.ch.is_some() {
            let _ = self.client.send_frame(Frame::credit(self.channel, std::mem::take(&mut self.unacked))).await;
        }
    }

    /// One PORTFWD frame; the caller checked `b.len() <= credit`.
    async fn send(&mut self, b: Bytes) -> Result<(), ConnError> {
        if self.ch.is_none() {
            return Err(ConnError::Closed("channel closed".into()));
        }
        debug_assert!(b.len() as u64 <= self.credit && b.len() <= MAX_PAYLOAD_LEN);
        self.credit -= b.len() as u64;
        self.inflight += b.len() as u64;
        self.client.send_frame(Frame::portfwd(self.channel, b)).await
    }
}

impl Drop for ChanStream {
    /// A stream dropped without [`ChanStream::close`] still answers a daemon CLOSE.
    fn drop(&mut self) {
        if let (Some(f), Ok(rt)) = (self.owed_close(), tokio::runtime::Handle::try_current()) {
            let c = self.client.clone();
            rt.spawn(async move { c.send_frame(f).await });
        }
    }
}

/// How long a splice waits, after one side ended, for the other daemon to
/// write the last bytes to its socket before we CLOSE (its CLOSE drops unwritten bytes).
pub const LINGER: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait until `s`'s daemon re-credited everything we sent (written to its
/// socket), it ended, or [`LINGER`] passed. Bytes it sends meanwhile are dropped.
async fn linger(s: &mut ChanStream) {
    let _ = tokio::time::timeout(LINGER, async {
        while s.inflight > 0 && s.ended.is_none() {
            if let Ev::End(_) = s.next().await {
                return;
            }
        }
    })
    .await;
}

/// Bytes read from one side, waiting for the other side's credit.
#[derive(Default)]
struct Pending {
    q: VecDeque<Bytes>,
    len: u64,
}

impl Pending {
    fn push(&mut self, b: Bytes, max: &AtomicU64) {
        self.len += b.len() as u64;
        self.q.push_back(b);
        max.fetch_max(self.len, Ordering::Relaxed);
    }
}

/// Move as much of `p` into `to` as its credit allows; grant `from` for what moved.
async fn flush(p: &mut Pending, from: &mut ChanStream, to: &mut ChanStream, count: &AtomicU64) -> Result<(), ConnError> {
    while to.credit > 0 {
        let Some(mut b) = p.q.pop_front() else { break };
        let n = (to.credit as usize).min(b.len()).min(MAX_PAYLOAD_LEN);
        let rest = b.split_off(n);
        if !rest.is_empty() {
            p.q.push_front(rest);
        }
        p.len -= n as u64;
        to.send(b).await?;
        count.fetch_add(n as u64, Ordering::Relaxed);
        from.consumed(n).await;
    }
    Ok(())
}

/// Pump `a` ⇄ `b` until either side ends; counts bytes into `counters`.
///
/// A CLOSE/EOF on one side flushes what that side already sent to the other
/// (as its credit allows), waits until that daemon wrote them ([`LINGER`]),
/// then CLOSEs the other: `Ok`. A lost connection on
/// either side CLOSEs the other at once: `Err`.
pub async fn splice(mut a: ChanStream, mut b: ChanStream, counters: Arc<SpliceCounters>) -> Result<(), String> {
    let (mut ab, mut ba) = (Pending::default(), Pending::default());
    // bytes a `write` parked before the splice
    for x in std::mem::take(&mut a.inbox) {
        ab.push(x, &counters.max_pending);
    }
    for x in std::mem::take(&mut b.inbox) {
        ba.push(x, &counters.max_pending);
    }
    let res = loop {
        if let Err(e) = flush(&mut ab, &mut a, &mut b, &counters.bytes_ab).await {
            break Err(format!("b: {e}"));
        }
        if let Err(e) = flush(&mut ba, &mut b, &mut a, &counters.bytes_ba).await {
            break Err(format!("a: {e}"));
        }
        // A side that ended cleanly still gets its last bytes delivered; the
        // credit for them comes from the other side's next() below.
        let a_done = matches!(a.ended, Some(Ok(())));
        let b_done = matches!(b.ended, Some(Ok(())));
        if a_done && b_done {
            break Ok(());
        }
        if a_done && ab.len == 0 {
            linger(&mut b).await;
            break Ok(());
        }
        if b_done && ba.len == 0 {
            linger(&mut a).await;
            break Ok(());
        }
        tokio::select! {
            e = a.next(), if !a_done => match e {
                Ev::Data(x) => ab.push(x, &counters.max_pending),
                Ev::Credit | Ev::End(Ok(())) => {}
                Ev::End(Err(e)) => break Err(format!("a: {e}")),
            },
            e = b.next(), if !b_done => match e {
                Ev::Data(x) => ba.push(x, &counters.max_pending),
                Ev::Credit | Ev::End(Ok(())) => {}
                Ev::End(Err(e)) => break Err(format!("b: {e}")),
            },
        }
    };
    a.close().await;
    b.close().await;
    res
}
