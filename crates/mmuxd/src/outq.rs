//! Per-connection output (§5 fan-out & backpressure, §6 flow control).
//!
//! Every connection owns one [`ConnOut`]: a CTRL queue plus one bounded
//! queue per pane channel. Pane actors push DATA with [`ConnOut::push_data`],
//! which never blocks: if a channel's unsent bytes would exceed
//! [`QUEUE_CAP`] (1 MiB) — because the socket is slow or the client stopped
//! granting CREDIT — the channel is marked *lagging* and its queue dropped.
//! The connection's writer task sends DATA only within the channel's credit.
//! Once a lagging channel has credit again (the client drained), the writer
//! asks the pane for a resync: `pane.resync{pane, seq, channel, snapshot}`
//! on CTRL, then live DATA from `seq`.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

use bytes::Bytes;
use mmux_proto::{frame::Frame, ids::PaneId, ChannelId};
use tokio::sync::{mpsc, Notify};

/// Max unsent DATA bytes per (connection, channel) before it is marked lagging.
pub const QUEUE_CAP: usize = 1 << 20;
/// Event sent after events were dropped for a slow client: `{dropped}`.
pub const EVENTS_LAGGED: &str = "host.events_lagged";
/// Queued CTRL bytes past which events are dropped for this connection (§6).
pub const CTRL_EVENT_CAP: usize = 8 << 20;
/// Queued CTRL bytes past which the connection is closed (client not reading).
pub const CTRL_HARD_CAP: usize = 32 << 20;
/// Max DATA bytes the writer pulls from the queues per round (fairness).
const ROUND_BYTES: usize = 256 * 1024;

#[derive(Debug)]
enum Item {
    Data { seq: u64, bytes: Bytes },
    /// CTRL (resync event) or CLOSE frame: in-order with DATA, not credit-limited.
    Frame(Frame),
}

/// Request from the writer to a pane actor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResyncRequest {
    pub pane: PaneId,
    pub channel: ChannelId,
}

#[derive(Debug)]
struct ChanQ {
    pane: PaneId,
    items: VecDeque<Item>,
    data_bytes: usize,
    credit: u64,
    lagging: bool,
    resync_pending: bool,
    /// CLOSE queued; no more pushes.
    closing: bool,
    lag_count: u64,
    /// Emit PORTFWD frames (no seq) instead of DATA.
    portfwd: bool,
}

#[derive(Debug, Default)]
struct State {
    ctrl: VecDeque<Frame>,
    ctrl_bytes: usize,
    dropped_events: u64,
    rr: usize,
    /// Dropped since the last `host.events_lagged` marker.
    dropped_unreported: u64,
    chans: HashMap<ChannelId, ChanQ>,
}

/// Stats for one channel (tests / debugging).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChanStats {
    pub queued: usize,
    pub credit: u64,
    pub lagging: bool,
    pub lag_count: u64,
}

#[derive(Debug)]
pub struct ConnOut {
    pub id: u64,
    st: Mutex<State>,
    notify: Notify,
    closed: AtomicBool,
    resync_tx: mpsc::UnboundedSender<ResyncRequest>,
    /// Set when the connection must be torn down (control queue overflow).
    killed: tokio::sync::watch::Sender<bool>,
}

impl ConnOut {
    pub fn new(id: u64) -> (Self, mpsc::UnboundedReceiver<ResyncRequest>) {
        let (resync_tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                id,
                st: Mutex::new(State::default()),
                notify: Notify::new(),
                closed: AtomicBool::new(false),
                resync_tx,
                killed: tokio::sync::watch::channel(false).0,
            },
            rx,
        )
    }

    pub fn is_closed(&self) -> bool { self.closed.load(Ordering::Relaxed) }

    /// Stop accepting output; the writer exits after sending what is queued.
    pub fn finish(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.notify.notify_one();
    }

    /// Connection is going away: drop everything, wake the writer.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let mut st = self.st.lock().unwrap();
        st.ctrl.clear();
        st.ctrl_bytes = 0;
        st.chans.clear();
        drop(st);
        self.notify.notify_one();
    }

    /// Queue a CTRL response. Past [`CTRL_HARD_CAP`] queued bytes the client
    /// is not reading at all and the connection is closed.
    pub fn push_ctrl(&self, f: Frame) {
        if self.is_closed() {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if st.ctrl_bytes + f.payload.len() > CTRL_HARD_CAP {
            drop(st);
            tracing::warn!(conn = self.id, "control queue over {CTRL_HARD_CAP} bytes; closing connection");
            self.kill();
            return;
        }
        st.ctrl_bytes += f.payload.len();
        st.ctrl.push_back(f);
        drop(st);
        self.notify.notify_one();
    }

    /// Queue a response and its trailing frames (snapshot chunks) as one
    /// unit, so nothing can be written between them.
    pub fn push_ctrl_batch(&self, frames: Vec<Frame>) {
        if self.is_closed() {
            return;
        }
        let n: usize = frames.iter().map(|f| f.payload.len()).sum();
        let mut st = self.st.lock().unwrap();
        if st.ctrl_bytes + n > CTRL_HARD_CAP {
            drop(st);
            tracing::warn!(conn = self.id, "control queue over {CTRL_HARD_CAP} bytes; closing connection");
            self.kill();
            return;
        }
        st.ctrl_bytes += n;
        st.ctrl.extend(frames);
        drop(st);
        self.notify.notify_one();
    }

    /// Close and tear down the connection (writer failure, queue overflow):
    /// the reader stops and the socket is shut, so the client reconnects.
    pub fn kill(&self) {
        self.close();
        self.killed.send_replace(true);
    }

    /// Queue an event; dropped (and counted) past [`CTRL_EVENT_CAP`] queued bytes.
    pub fn push_event(&self, f: Frame) -> bool {
        if self.is_closed() {
            return false;
        }
        let mut st = self.st.lock().unwrap();
        if st.ctrl_bytes + f.payload.len() > CTRL_EVENT_CAP {
            st.dropped_events += 1;
            st.dropped_unreported += 1;
            return false;
        }
        if st.dropped_unreported > 0 {
            // Tell the client it missed events (it should re-list state).
            let data = mmux_proto::EventData::HostEventsLagged(mmux_proto::events::EventsLagged { dropped: st.dropped_unreported });
            if let Ok(m) = mmux_proto::Event::from_data(&data).and_then(|e| Frame::ctrl(&mmux_proto::Envelope::Event(e))) {
                st.ctrl_bytes += m.payload.len();
                st.ctrl.push_back(m);
            }
            st.dropped_unreported = 0;
        }
        st.ctrl_bytes += f.payload.len();
        st.ctrl.push_back(f);
        drop(st);
        self.notify.notify_one();
        true
    }

    /// Resolves once the connection was killed for overflowing its queue.
    pub async fn killed(&self) {
        let mut rx = self.killed.subscribe();
        let _ = rx.wait_for(|k| *k).await;
    }

    /// `(queued CTRL bytes, dropped events)`.
    pub fn ctrl_stats(&self) -> (usize, u64) {
        let st = self.st.lock().unwrap();
        (st.ctrl_bytes, st.dropped_events)
    }

    pub fn open_channel(&self, ch: ChannelId, pane: PaneId) {
        self.st.lock().unwrap().chans.insert(
            ch,
            ChanQ {
                pane,
                items: VecDeque::new(),
                data_bytes: 0,
                credit: 0,
                lagging: false,
                resync_pending: false,
                closing: false,
                lag_count: 0,
                portfwd: false,
            },
        );
    }

    /// Open a stream channel (resource DATA / PORTFWD) not tied to a pane.
    /// Producers check [`ConnOut::queued`] before pushing (backpressure
    /// instead of lagging).
    pub fn open_stream(&self, ch: ChannelId, portfwd: bool) {
        self.open_channel(ch, PaneId::default());
        if let Some(q) = self.st.lock().unwrap().chans.get_mut(&ch) {
            q.portfwd = portfwd;
        }
    }

    /// Bytes queued (not yet sent) on `ch`; `None` once it is gone or closing.
    pub fn queued(&self, ch: ChannelId) -> Option<usize> {
        if self.is_closed() {
            return None;
        }
        self.st.lock().unwrap().chans.get(&ch).filter(|q| !q.closing).map(|q| q.data_bytes)
    }

    pub fn has_channel(&self, ch: ChannelId) -> bool { self.st.lock().unwrap().chans.get(&ch).is_some_and(|q| !q.closing) }

    /// Queue pane output. Returns `false` if the channel is gone (the pane
    /// should drop this subscriber). Never blocks.
    pub fn push_data(&self, ch: ChannelId, seq: u64, bytes: Bytes) -> bool {
        if self.is_closed() {
            return false;
        }
        let mut st = self.st.lock().unwrap();
        let Some(q) = st.chans.get_mut(&ch) else { return false };
        if q.closing {
            return false;
        }
        if q.lagging || bytes.is_empty() {
            return true;
        }
        if q.data_bytes + bytes.len() > QUEUE_CAP {
            q.lagging = true;
            q.lag_count += 1;
            tracing::debug!(conn = self.id, channel = ch.0, lag_count = q.lag_count, bytes = q.data_bytes, "channel lagging; queue dropped, resync on credit");
            q.items.retain(|i| matches!(i, Item::Frame(_)));
            q.data_bytes = 0;
            drop(st);
            self.notify.notify_one();
            return true;
        }
        q.data_bytes += bytes.len();
        let was_empty = q.items.is_empty();
        q.items.push_back(Item::Data { seq, bytes });
        let wake = was_empty && q.credit > 0;
        drop(st);
        if wake {
            self.notify.notify_one();
        }
        true
    }

    /// The pane's answer to a [`ResyncRequest`]: drop any queued DATA, send
    /// `event` (the `pane.resync` CTRL frame) first, then resume DATA.
    pub fn apply_resync(&self, ch: ChannelId, frames: Vec<Frame>) {
        let mut st = self.st.lock().unwrap();
        if let Some(q) = st.chans.get_mut(&ch) {
            q.items.retain(|i| matches!(i, Item::Frame(_)));
            q.data_bytes = 0;
            q.items.extend(frames.into_iter().map(Item::Frame));
            q.lagging = false;
            q.resync_pending = false;
        }
        drop(st);
        self.notify.notify_one();
    }

    /// Queue a CLOSE for `ch` after its pending items; the channel is removed
    /// once it is written.
    pub fn close_channel(&self, ch: ChannelId, close: Frame) {
        let mut st = self.st.lock().unwrap();
        if let Some(q) = st.chans.get_mut(&ch) {
            if !q.closing {
                q.closing = true;
                q.items.push_back(Item::Frame(close));
            }
        }
        drop(st);
        self.notify.notify_one();
    }

    /// Remove `ch` immediately (client-initiated CLOSE / detach without echo).
    pub fn drop_channel(&self, ch: ChannelId) { self.st.lock().unwrap().chans.remove(&ch); }

    pub fn add_credit(&self, ch: ChannelId, n: u32) {
        let mut st = self.st.lock().unwrap();
        if let Some(q) = st.chans.get_mut(&ch) {
            q.credit = q.credit.saturating_add(u64::from(n));
        }
        drop(st);
        self.notify.notify_one();
    }

    pub fn stats(&self, ch: ChannelId) -> Option<ChanStats> {
        self.st.lock().unwrap().chans.get(&ch).map(|q| ChanStats {
            queued: q.data_bytes,
            credit: q.credit,
            lagging: q.lagging,
            lag_count: q.lag_count,
        })
    }

    /// Collect what can be sent now (CTRL first, then per-channel items
    /// within credit). Resync requests are forwarded to `resync_tx`.
    pub fn take_batch(&self) -> Vec<Frame> {
        let mut out = Vec::new();
        let mut resyncs = Vec::new();
        {
            let mut st = self.st.lock().unwrap();
            st.ctrl_bytes = 0;
            out.extend(st.ctrl.drain(..));
            let mut budget = ROUND_BYTES;
            let mut done = Vec::new();
            // Round-robin start so one busy channel can't take every
            // round's budget first (review F21).
            let mut order: Vec<ChannelId> = st.chans.keys().copied().collect();
            order.sort_unstable();
            if !order.is_empty() {
                let k = st.rr % order.len();
                order.rotate_left(k);
            }
            st.rr = st.rr.wrapping_add(1);
            let st = &mut *st;
            for ch in order {
                let Some(q) = st.chans.get_mut(&ch) else { continue };
                if q.lagging && !q.resync_pending && q.credit > 0 && !q.closing {
                    q.resync_pending = true;
                    resyncs.push(ResyncRequest { pane: q.pane, channel: ch });
                }
                while let Some(front) = q.items.front_mut() {
                    match front {
                        Item::Frame(_) => {
                            let Some(Item::Frame(f)) = q.items.pop_front() else { unreachable!() };
                            out.push(f);
                        }
                        Item::Data { seq, bytes } => {
                            if q.credit == 0 || budget == 0 {
                                break;
                            }
                            let n = bytes.len().min(q.credit.min(budget as u64) as usize);
                            let chunk = bytes.split_to(n);
                            out.push(if q.portfwd { Frame::portfwd(ch, chunk.clone()) } else { Frame::data(ch, *seq, &chunk) });
                            *seq += n as u64;
                            q.credit -= n as u64;
                            q.data_bytes -= n;
                            budget -= n;
                            if bytes.is_empty() {
                                q.items.pop_front();
                            }
                        }
                    }
                }
                if q.closing && q.items.is_empty() {
                    done.push(ch);
                }
            }
            for ch in done {
                st.chans.remove(&ch);
            }
            if budget == 0 {
                // more may be sendable; make sure the writer comes back
                self.notify.notify_one();
            }
        }
        for r in resyncs {
            let _ = self.resync_tx.send(r);
        }
        out
    }

    /// Wait until something may be sendable.
    pub async fn wait(&self) { self.notify.notified().await }
}
