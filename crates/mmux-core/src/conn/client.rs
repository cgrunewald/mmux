//! One framed connection to a daemon (§6, client side).
//!
//! A reader task demultiplexes incoming frames: CTRL responses complete the
//! matching request (by id), events go to a broadcast channel, DATA/CLOSE/
//! FETCH/PORTFWD frames go to the channel's [`PaneChannel`]. A writer task
//! serializes outgoing frames. Frames for a channel that isn't registered yet
//! (DATA can race the `pane.attach` response) are held until it is.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use mmux_proto::{
    methods::AttachStart,
    envelope::{Envelope, Event, Request, Response},
    error::{ErrorCode, ProtoError, RpcError},
    events::{t, Topic},
    frame::{Frame, FrameCodec, FrameKind, MAX_PAYLOAD_LEN},
    handshake::{Hello, Welcome},
    ids::PaneId,
    methods::{m, Empty, HostSubscribeParams, Method, PaneAttachParams, PaneAttachResult, PaneRef, PaneResizeParams, PaneSpawnParams, PaneSpawnResult, Snapshot},
    stream::CloseReason,
    value::{to_value, Value},
    ChannelId,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot, watch},
};
use tokio_util::codec::{FramedRead, FramedWrite};

/// Extra time a bus request's call gets beyond the request's own timeout, so
/// the daemon's `Timeout` (or the late reply) arrives before ours.
pub const BUS_REQUEST_GRACE: Duration = Duration::from_secs(5);

/// How long [`Client::call_raw`] waits for `method`'s response: `base`
/// (`ClientOpts::call_timeout`), or for a bus request (`bus.publish` /
/// `bus.deliver` of kind `request`) its own timeout + [`BUS_REQUEST_GRACE`]
/// when that is longer, so requests over 30 s are not cut off by the client.
pub fn call_deadline(method: &str, params: &Value, base: Duration) -> Duration {
    fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> { v.as_map()?.iter().find(|(f, _)| f.as_str() == Some(k)).map(|(_, v)| v) }
    let ms = |v: &Value, k: &str| field(v, k).and_then(Value::as_u64).unwrap_or(0);
    let is_request = |v: &Value| field(v, "kind").and_then(Value::as_str) == Some("request");
    let req_ms = match method {
        "bus.publish" if is_request(params) => Some(match ms(params, "timeout_ms") {
            0 => ms(params, "ttl_ms"),
            t => t,
        }),
        "bus.deliver" => match field(params, "msg") {
            Some(msg) if is_request(msg) => Some(ms(msg, "ttl_ms")),
            _ => None,
        },
        _ => None,
    };
    match req_ms {
        None => base,
        Some(t) => {
            let t = if t > 0 { t } else { mmux_proto::relay::DEFAULT_REQUEST_TIMEOUT_MS };
            base.max(Duration::from_millis(t) + BUS_REQUEST_GRACE)
        }
    }
}

/// Default per-channel credit window (§6: 512 KiB).
pub const DEFAULT_WINDOW: u32 = 512 * 1024;
/// Max bytes held for channels not registered yet.
const ORPHAN_LIMIT: usize = 8 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    #[error("protocol: {0}")]
    Proto(#[from] ProtoError),
    #[error("{0}")]
    Rpc(RpcError),
    #[error("daemon is incompatible: {0}")]
    Incompatible(RpcError),
    #[error("connection closed: {0}")]
    Closed(String),
    #[error("timed out waiting for {0}")]
    Timeout(String),
}

impl ConnError {
    pub fn rpc_code(&self) -> Option<ErrorCode> {
        match self {
            ConnError::Rpc(e) | ConnError::Incompatible(e) => Some(e.code),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientOpts {
    pub window: u32,
    pub call_timeout: Duration,
    pub event_buffer: usize,
}

impl Default for ClientOpts {
    fn default() -> Self { Self { window: DEFAULT_WINDOW, call_timeout: Duration::from_secs(30), event_buffer: 1024 } }
}

/// What a channel receives.
#[derive(Debug, Clone, PartialEq)]
pub enum ChanMsg {
    /// DATA: pane output starting at byte offset `seq`.
    Data { seq: u64, bytes: Bytes },
    /// CLOSE from the daemon (pane exited, detached, error).
    Close(CloseReason),
    /// `pane.resync` for this channel (§5): reset the surface with
    /// `snapshot`; DATA continues at `snapshot.seq`. Delivered in order with DATA.
    Resync(Snapshot),
    /// FETCH / PORTFWD / other frames, raw.
    Frame(Frame),
    /// The connection went away.
    Lost(String),
}

#[derive(Default)]
struct Chans {
    open: HashMap<ChannelId, mpsc::UnboundedSender<ChanMsg>>,
    orphans: HashMap<ChannelId, Vec<ChanMsg>>,
    orphan_bytes: usize,
    retired: HashSet<ChannelId>,
}

struct Inner {
    out: mpsc::Sender<Frame>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Response>>>,
    events: broadcast::Sender<Event>,
    chans: Mutex<Chans>,
    closed: watch::Sender<Option<String>>,
    welcome: Mutex<Option<Welcome>>,
    opts: ClientOpts,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    snaps: Mutex<super::snapshot::Assembler>,
}

impl Inner {
    fn close(&self, why: String) {
        self.closed.send_if_modified(|c| {
            if c.is_none() {
                *c = Some(why.clone());
                true
            } else {
                false
            }
        });
        self.pending.lock().unwrap().clear(); // drops senders -> callers see Closed
        let mut ch = self.chans.lock().unwrap();
        for (_, tx) in ch.open.drain() {
            let _ = tx.send(ChanMsg::Lost(why.clone()));
        }
        ch.orphans.clear();
    }

    fn route(&self, ch: ChannelId, msg: ChanMsg) {
        let mut c = self.chans.lock().unwrap();
        if let Some(tx) = c.open.get(&ch) {
            // A daemon CLOSE ends the channel: no CLOSE echo on drop.
            let last = matches!(msg, ChanMsg::Close(_));
            if tx.send(msg).is_err() || last {
                c.open.remove(&ch);
                c.retired.insert(ch);
            }
            return;
        }
        if c.retired.contains(&ch) {
            return;
        }
        let n = match &msg {
            ChanMsg::Data { bytes, .. } => bytes.len(),
            _ => 64,
        };
        if c.orphan_bytes + n <= ORPHAN_LIMIT {
            c.orphan_bytes += n;
            c.orphans.entry(ch).or_default().push(msg);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        for t in self.tasks.get_mut().unwrap().drain(..) {
            t.abort();
        }
    }
}

/// A connected, handshaken daemon connection. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// Wrap `io`, start the reader/writer tasks, and run the `hello` handshake.
    pub async fn connect<T>(io: T, hello: Hello, opts: ClientOpts) -> Result<(Client, Welcome), ConnError>
    where
        T: AsyncRead + AsyncWrite + Send + 'static,
    {
        let c = Self::start(io, opts);
        match c.call::<m::Hello>(&hello).await {
            Ok(w) if w.proto != hello.proto => {
                c.shutdown("incompatible");
                Err(ConnError::Incompatible(RpcError::new(
                    ErrorCode::Incompatible,
                    format!("daemon proto {} != client proto {}", w.proto, hello.proto),
                )))
            }
            Ok(w) => {
                *c.inner.welcome.lock().unwrap() = Some(w.clone());
                Ok((c, w))
            }
            Err(ConnError::Rpc(e)) if e.code == ErrorCode::Incompatible => {
                c.shutdown("incompatible");
                Err(ConnError::Incompatible(e))
            }
            Err(e) => {
                c.shutdown("handshake failed");
                Err(e)
            }
        }
    }

    /// Start the tasks without a handshake (tests).
    pub fn start<T>(io: T, opts: ClientOpts) -> Client
    where
        T: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (r, w) = tokio::io::split(io);
        let (out_tx, mut out_rx) = mpsc::channel::<Frame>(256);
        let (events, _) = broadcast::channel(opts.event_buffer);
        let inner = Arc::new(Inner {
            out: out_tx,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            events,
            chans: Mutex::new(Chans::default()),
            closed: watch::channel(None).0,
            welcome: Mutex::new(None),
            opts,
            tasks: Mutex::new(Vec::new()),
            snaps: Mutex::default(),
        });

        let wi = Arc::downgrade(&inner);
        let writer = tokio::spawn(async move {
            let mut sink = FramedWrite::new(w, FrameCodec);
            while let Some(f) = out_rx.recv().await {
                // Batch whatever is already queued before flushing.
                let mut res = sink.feed(f).await;
                while res.is_ok() {
                    match out_rx.try_recv() {
                        Ok(f) => res = sink.feed(f).await,
                        Err(_) => break,
                    }
                }
                if res.is_ok() {
                    res = SinkExt::<Frame>::flush(&mut sink).await;
                }
                if let Err(e) = res {
                    if let Some(i) = wi.upgrade() {
                        i.close(format!("write: {e}"));
                    }
                    return;
                }
            }
        });

        let ri = Arc::downgrade(&inner);
        let reader = tokio::spawn(async move {
            let mut src = FramedRead::new(r, FrameCodec);
            let why = loop {
                let f = match src.next().await {
                    Some(Ok(f)) => f,
                    Some(Err(e)) => break format!("read: {e}"),
                    None => break "EOF".to_owned(),
                };
                let Some(i) = ri.upgrade() else { return };
                if let Err(e) = Self::dispatch(&i, f) {
                    break format!("bad frame: {e}");
                }
            };
            if let Some(i) = ri.upgrade() {
                i.close(why);
            }
        });
        inner.tasks.lock().unwrap().extend([writer, reader]);
        Client { inner }
    }

    fn dispatch(i: &Arc<Inner>, f: Frame) -> Result<(), ProtoError> {
        match f.kind {
            FrameKind::Ctrl => match f.envelope()? {
                Envelope::Response(r) => {
                    if let Some(tx) = i.pending.lock().unwrap().remove(&r.id) {
                        let _ = tx.send(r);
                    }
                }
                Envelope::Event(e) if e.topic == t::SnapshotChunk::NAME => {
                    // Not broadcast (big, requester-only): assembled here, in order.
                    if let Ok(c) = e.decode::<t::SnapshotChunk>() {
                        i.snaps.lock().unwrap().feed(c);
                    }
                }
                Envelope::Event(e) => {
                    // mmuxd sends pane.resync with extra `channel` + `snapshot`
                    // keys; route those to the channel so ordering with DATA holds.
                    if e.topic == t::PaneResync::NAME {
                        if let Ok(r) = e.decode::<t::PaneResync>() {
                            if let (false, Some(snap)) = (r.channel.is_ctrl(), r.snapshot) {
                                i.route(r.channel, ChanMsg::Resync(snap));
                            }
                        }
                    }
                    let _ = i.events.send(e);
                }
                Envelope::Request(r) => {
                    // The daemon doesn't call the client; answer so it isn't left hanging.
                    let resp = Response::err(r.id, RpcError::new(ErrorCode::UnknownMethod, format!("client has no method {}", r.method)));
                    let _ = i.out.try_send(Frame::ctrl(&Envelope::Response(resp))?);
                }
            },
            FrameKind::Data => {
                let (seq, bytes) = f.as_data().ok_or_else(|| ProtoError::Unexpected("short DATA".into()))?;
                i.route(f.channel, ChanMsg::Data { seq, bytes });
            }
            FrameKind::Close => {
                let reason = f.close_reason().unwrap_or_default();
                i.route(f.channel, ChanMsg::Close(reason));
            }
            // CREDIT reaches PORTFWD channels (the daemon grants the Mac→host window, R-PORTFWD)
            FrameKind::Credit => i.route(f.channel, ChanMsg::Frame(f)),
            FrameKind::Input => {} // not expected client-side
            _ => i.route(f.channel, ChanMsg::Frame(f)),
        }
        Ok(())
    }

    pub fn welcome(&self) -> Option<Welcome> { self.inner.welcome.lock().unwrap().clone() }

    pub fn is_closed(&self) -> bool { self.inner.closed.borrow().is_some() }

    /// Resolves with the reason once the connection is gone.
    pub async fn closed(&self) -> String {
        let mut rx = self.inner.closed.subscribe();
        loop {
            if let Some(r) = rx.borrow_and_update().clone() {
                return r;
            }
            if rx.changed().await.is_err() {
                return "client dropped".into();
            }
        }
    }

    /// Close the connection and stop the tasks.
    pub fn shutdown(&self, why: &str) {
        self.inner.close(why.to_owned());
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }

    /// Raw frame out (tests / FETCH / PORTFWD).
    pub async fn send_frame(&self, f: Frame) -> Result<(), ConnError> {
        self.inner.out.send(f).await.map_err(|_| ConnError::Closed(self.close_reason()))
    }

    fn close_reason(&self) -> String { self.inner.closed.borrow().clone().unwrap_or_else(|| "closed".into()) }

    /// Untyped request.
    pub async fn call_raw(&self, method: &str, params: Value) -> Result<Value, ConnError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        // Insert first, then check: close() clears `pending`, so a close that
        // races us is seen either here or by the dropped sender (F17).
        self.inner.pending.lock().unwrap().insert(id, tx);
        if self.is_closed() {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err(ConnError::Closed(self.close_reason()));
        }
        let wait = call_deadline(method, &params, self.inner.opts.call_timeout);
        let req = Request { id, method: method.to_owned(), params };
        self.send_frame(Frame::ctrl(&Envelope::Request(req))?).await?;
        let resp = match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return Err(ConnError::Closed(self.close_reason())),
            Err(_) => {
                self.inner.pending.lock().unwrap().remove(&id);
                return Err(ConnError::Timeout(method.to_owned()));
            }
        };
        resp.result.map_err(ConnError::Rpc)
    }

    /// Typed request.
    pub async fn call<M: Method>(&self, params: &M::Params) -> Result<M::Result, ConnError> {
        let v = self.call_raw(M::NAME, to_value(params)?).await?;
        Ok(mmux_proto::value::from_params(&v)?)
    }

    /// Events for subscribed topics (see [`Client::subscribe`]).
    pub fn events(&self) -> broadcast::Receiver<Event> { self.inner.events.subscribe() }

    /// `host.subscribe{topics}` (replaces the previous set).
    pub async fn subscribe(&self, topics: &[String]) -> Result<(), ConnError> {
        self.call::<m::HostSubscribe>(&HostSubscribeParams { topics: topics.to_vec() }).await.map(|_: Empty| ())
    }

    /// Register a channel the daemon allocated and grant the initial window.
    pub async fn open_channel(&self, ch: ChannelId) -> Result<PaneChannel, ConnError> {
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut c = self.inner.chans.lock().unwrap();
            if let Some(held) = c.orphans.remove(&ch) {
                for m in held {
                    if let ChanMsg::Data { bytes, .. } = &m {
                        c.orphan_bytes -= bytes.len();
                    } else {
                        c.orphan_bytes -= 64;
                    }
                    let _ = tx.send(m);
                }
            }
            if let Some(why) = self.inner.closed.borrow().clone() {
                let _ = tx.send(ChanMsg::Lost(why));
            } else {
                c.open.insert(ch, tx);
            }
        }
        let window = self.inner.opts.window;
        self.send_frame(Frame::credit(ch, window)).await?;
        Ok(PaneChannel { channel: ch, rx, client: self.clone(), window, unacked: 0 })
    }

    /// Stop routing frames for `ch`.
    pub fn retire_channel(&self, ch: ChannelId) {
        let mut c = self.inner.chans.lock().unwrap();
        c.open.remove(&ch);
        c.orphans.remove(&ch);
        c.retired.insert(ch);
    }

    /// `pane.spawn` → the new pane and its (already attached) channel.
    pub async fn pane_spawn(&self, p: &PaneSpawnParams) -> Result<(PaneSpawnResult, PaneChannel), ConnError> {
        let r = self.call::<m::PaneSpawn>(p).await?;
        let ch = self.open_channel(r.channel).await?;
        Ok((r, ch))
    }

    /// `pane.attach{pane, resume_seq?}` → start (snapshot | resumed) + channel.
    /// A chunked snapshot is returned whole.
    pub async fn pane_attach(&self, pane: PaneId, resume_seq: Option<u64>) -> Result<(PaneAttachResult, PaneChannel), ConnError> {
        let mut r = self.call::<m::PaneAttach>(&PaneAttachParams { pane, resume_seq }).await?;
        // Register the channel first so DATA after the chunks is kept.
        let ch = self.open_channel(r.channel).await?;
        r.start = match r.start {
            AttachStart::Snapshot(s) => AttachStart::Snapshot(self.complete_snapshot(s).await?),
            other => other,
        };
        Ok((r, ch))
    }

    /// `pane.snapshot`, reassembled if chunked.
    pub async fn pane_snapshot(&self, pane: PaneId) -> Result<Snapshot, ConnError> {
        let s = self.call::<m::PaneSnapshot>(&PaneRef { pane }).await?;
        self.complete_snapshot(s).await
    }

    /// Wait for the `snapshot.chunk` remainder of `s` (no-op when complete).
    pub async fn complete_snapshot(&self, s: Snapshot) -> Result<Snapshot, ConnError> {
        let Some(id) = s.chunk_id else { return Ok(s) };
        let claimed = self.inner.snaps.lock().unwrap().claim(id);
        let rest = match claimed {
            Ok(r) => r,
            Err(rx) => match tokio::time::timeout(self.inner.opts.call_timeout, rx).await {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => return Err(ConnError::Closed(self.close_reason())),
                Err(_) => return Err(ConnError::Timeout(format!("snapshot chunks {id}"))),
            },
        };
        super::snapshot::join(s, rest).map_err(|e| ConnError::Proto(ProtoError::Unexpected(e.to_string())))
    }

    pub async fn pane_detach(&self, pane: PaneId) -> Result<(), ConnError> {
        self.call::<m::PaneDetach>(&PaneRef { pane }).await.map(|_| ())
    }

    pub async fn pane_resize(&self, pane: PaneId, cols: u16, rows: u16) -> Result<(), ConnError> {
        self.call::<m::PaneResize>(&PaneResizeParams { pane, cols, rows }).await.map(|_| ())
    }

    /// INPUT writer for `ch`.
    pub fn input(&self, ch: ChannelId) -> PaneInput { PaneInput { channel: ch, out: self.inner.out.clone() } }
}

/// Receiving half of a pane channel. Tops up CREDIT as bytes are consumed
/// (every window/4), so a slow consumer applies backpressure to the daemon.
pub struct PaneChannel {
    pub channel: ChannelId,
    rx: mpsc::UnboundedReceiver<ChanMsg>,
    client: Client,
    window: u32,
    unacked: u32,
}

impl PaneChannel {
    /// Next message; `None` once the connection's reader is gone and drained.
    pub async fn recv(&mut self) -> Option<ChanMsg> {
        let m = self.rx.recv().await?;
        if let ChanMsg::Data { bytes, .. } = &m {
            self.unacked = self.unacked.saturating_add(bytes.len() as u32);
            if self.unacked >= self.window / 4 {
                let grant = std::mem::take(&mut self.unacked);
                let _ = self.client.inner.out.try_send(Frame::credit(self.channel, grant)).or_else(|e| match e {
                    mpsc::error::TrySendError::Full(f) => {
                        let out = self.client.inner.out.clone();
                        tokio::spawn(async move { out.send(f).await });
                        Ok(())
                    }
                    other => Err(other),
                });
            }
        }
        Some(m)
    }

    pub fn input(&self) -> PaneInput { self.client.input(self.channel) }

    pub fn client(&self) -> &Client { &self.client }
}

impl Drop for PaneChannel {
    /// A dropped view detaches on the daemon too (CLOSE from the client is a
    /// detach), so it stops queueing output for us and leaves the size
    /// policy (F11). Skipped when the daemon already closed the channel.
    fn drop(&mut self) {
        let was_open = {
            let c = self.client.inner.chans.lock().unwrap();
            c.open.contains_key(&self.channel)
        };
        self.client.retire_channel(self.channel);
        if was_open && !self.client.is_closed() {
            if let Ok(f) = Frame::close(self.channel, &CloseReason { code: None, message: "detached".into() }) {
                if let Err(mpsc::error::TrySendError::Full(f)) = self.client.inner.out.try_send(f) {
                    let out = self.client.inner.out.clone();
                    if let Ok(rt) = tokio::runtime::Handle::try_current() {
                        rt.spawn(async move { out.send(f).await });
                    }
                }
            }
        }
    }
}

/// INPUT frames for one channel. Cloneable.
#[derive(Clone)]
pub struct PaneInput {
    pub channel: ChannelId,
    out: mpsc::Sender<Frame>,
}

impl PaneInput {
    pub async fn send(&self, bytes: &[u8]) -> Result<(), ConnError> {
        for chunk in bytes.chunks(MAX_PAYLOAD_LEN) {
            self.out
                .send(Frame::input(self.channel, Bytes::copy_from_slice(chunk)))
                .await
                .map_err(|_| ConnError::Closed("input".into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use mmux_proto::relay::{BusDeliverParams, BusKind, BusMsg, BusPublishParams};

    #[test]
    fn bus_requests_wait_their_own_timeout_plus_grace() {
        let base = Duration::from_secs(30);
        let publish = |kind, timeout_ms, ttl_ms| to_value(&BusPublishParams { kind, timeout_ms, ttl_ms, ..Default::default() }).unwrap();
        let deliver = |kind, ttl_ms| to_value(&BusDeliverParams { msg: BusMsg { kind, ttl_ms, ..Default::default() } }).unwrap();
        assert_eq!(call_deadline("bus.publish", &publish(BusKind::Request, 45_000, 0), base), Duration::from_secs(50));
        assert_eq!(call_deadline("bus.publish", &publish(BusKind::Request, 0, 60_000), base), Duration::from_secs(65));
        assert_eq!(call_deadline("bus.publish", &publish(BusKind::Request, 1_000, 0), base), base, "never shorter than call_timeout");
        assert_eq!(call_deadline("bus.publish", &publish(BusKind::Request, 0, 0), base), Duration::from_secs(35));
        assert_eq!(call_deadline("bus.publish", &publish(BusKind::Signal, 90_000, 90_000), base), base);
        assert_eq!(call_deadline("bus.deliver", &deliver(BusKind::Request, 45_000), base), Duration::from_secs(50));
        assert_eq!(call_deadline("bus.deliver", &deliver(BusKind::Signal, 3_600_000), base), base);
        assert_eq!(call_deadline("pane.resize", &publish(BusKind::Request, 45_000, 0), base), base);
    }
}
