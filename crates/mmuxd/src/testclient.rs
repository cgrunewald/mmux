//! Tiny protocol client for tests and `mmuxd --selftest`. Buffers events
//! and per-channel DATA, checks DATA `seq` continuity, records resyncs.

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    time::Duration,
};

use futures::{SinkExt, StreamExt};
use mmux_proto::{
    envelope::{Envelope, Event, Request},
    events::t,
    error::{ProtoError, RpcError},
    frame::{Frame, FrameCodec, FrameKind},
    handshake::{Hello, Welcome},
    ids::ClientId,
    methods::{m, Method, Snapshot},
    stream::CloseReason,
    value::Value,
    ChannelId,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::UnixStream,
};
use tokio_util::codec::Framed;

/// How long a call (and a chunked snapshot after it) may take, start to finish.
const CALL_DEADLINE: Duration = Duration::from_secs(60);

#[derive(Debug, Default, Clone)]
pub struct ChanBuf {
    pub data: Vec<u8>,
    /// seq of the next expected DATA byte.
    pub next_seq: Option<u64>,
    /// DATA frames whose seq didn't continue the previous one.
    pub gaps: u32,
    pub closed: Option<CloseReason>,
    /// `(seq, snapshot)` per `pane.resync` received for this channel.
    pub resyncs: Vec<(u64, Snapshot)>,
    /// FETCH / PORTFWD / CREDIT frames received on this channel.
    pub raw: Vec<Frame>,
}

pub struct TestClient<S = UnixStream> {
    pub io: Framed<S, FrameCodec>,
    next_id: u64,
    pub events: VecDeque<Event>,
    pub chans: HashMap<ChannelId, ChanBuf>,
    /// Skip CREDIT top-ups (simulates a client that never drains).
    pub auto_credit: bool,
    unacked: HashMap<ChannelId, u32>,
    pub window: u32,
    /// `snapshot.chunk` reassembly: chunk_id → (bytes, complete).
    chunks: HashMap<u64, (Vec<u8>, bool)>,
    /// Chunked `pane.resync` waiting for its chunks.
    pending_resync: HashMap<u64, (ChannelId, Snapshot)>,
    /// Number of `snapshot.chunk` events received (tests).
    pub chunk_events: u32,
}

fn map_get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    match v {
        Value::Map(m) => m.iter().find(|(kk, _)| kk.as_str() == Some(k)).map(|(_, v)| v),
        _ => None,
    }
}

fn map_get_mut<'a>(v: &'a mut Value, k: &str) -> Option<&'a mut Value> {
    match v {
        Value::Map(m) => m.iter_mut().find(|(kk, _)| kk.as_str() == Some(k)).map(|(_, v)| v),
        _ => None,
    }
}

pub const WINDOW: u32 = 512 * 1024;

impl TestClient<UnixStream> {
    pub async fn connect(path: &Path) -> std::io::Result<Self> { Ok(Self::new(UnixStream::connect(path).await?)) }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TestClient<S> {
    pub fn new(io: S) -> Self {
        Self {
            io: Framed::new(io, FrameCodec),
            next_id: 1,
            events: VecDeque::new(),
            chans: HashMap::new(),
            auto_credit: true,
            unacked: HashMap::new(),
            window: WINDOW,
            chunks: HashMap::new(),
            pending_resync: HashMap::new(),
            chunk_events: 0,
        }
    }

    pub async fn send(&mut self, f: Frame) -> Result<(), ProtoError> {
        self.io.send(f).await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Frame, ProtoError> {
        match self.io.next().await {
            Some(f) => Ok(f?),
            None => Err(ProtoError::Closed),
        }
    }

    async fn pump(&mut self, f: Frame) -> Result<Option<mmux_proto::Response>, ProtoError> {
        match f.kind {
            FrameKind::Ctrl => match f.envelope()? {
                Envelope::Response(r) => return Ok(Some(r)),
                Envelope::Event(e) => {
                    if let Ok(c) = e.decode::<t::SnapshotChunk>() {
                        self.chunk_events += 1;
                        let ent = self.chunks.entry(c.chunk_id).or_default();
                        ent.0.extend_from_slice(&c.bytes);
                        ent.1 = c.last;
                        if c.last {
                            if let Some((ch, mut snap)) = self.pending_resync.remove(&c.chunk_id) {
                                snap.bytes.extend_from_slice(&self.chunks.remove(&c.chunk_id).unwrap_or_default().0);
                                self.chans.entry(ch).or_default().resyncs.push((snap.seq, snap));
                            }
                        }
                        return Ok(None);
                    }
                    if let Ok(r) = e.decode::<t::PaneResync>() {
                        if let Some(snap) = r.snapshot {
                            let c = self.chans.entry(r.channel).or_default();
                            c.next_seq = Some(snap.seq);
                            match snap.chunk_id {
                                Some(id) => {
                                    self.pending_resync.insert(id, (r.channel, snap));
                                }
                                None => c.resyncs.push((snap.seq, snap)),
                            }
                        }
                    }
                    self.events.push_back(e);
                }
                Envelope::Request(_) => {}
            },
            FrameKind::Data => {
                let (seq, bytes) = f.as_data().ok_or(ProtoError::Unexpected("short DATA".into()))?;
                let c = self.chans.entry(f.channel).or_default();
                if let Some(n) = c.next_seq {
                    if n != seq {
                        c.gaps += 1;
                    }
                }
                c.next_seq = Some(seq + bytes.len() as u64);
                c.data.extend_from_slice(&bytes);
                if self.auto_credit {
                    let u = self.unacked.entry(f.channel).or_default();
                    *u += bytes.len() as u32;
                    if *u >= self.window / 4 {
                        let g = std::mem::take(u);
                        self.send(Frame::credit(f.channel, g)).await?;
                    }
                }
            }
            FrameKind::Close => {
                let r = f.close_reason().unwrap_or_default();
                self.chans.entry(f.channel).or_default().closed = Some(r);
            }
            FrameKind::Fetch | FrameKind::PortFwd | FrameKind::Credit => {
                if f.kind == FrameKind::PortFwd {
                    // PORTFWD bytes also land in `data` (no seq)
                    self.chans.entry(f.channel).or_default().data.extend_from_slice(&f.payload);
                    if self.auto_credit {
                        let n = f.payload.len() as u32;
                        self.send(Frame::credit(f.channel, n)).await?;
                    }
                }
                self.chans.entry(f.channel).or_default().raw.push(f);
            }
            _ => {}
        }
        Ok(None)
    }

    pub async fn call_raw(&mut self, method: &str, params: Value) -> Result<Result<Value, RpcError>, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(Frame::ctrl(&Envelope::Request(Request { id, method: method.into(), params }))?).await?;
        // one deadline for the whole call: events keep arriving while a handler hangs, so a
        // per-frame timeout would never fire (#30)
        let deadline = tokio::time::Instant::now() + CALL_DEADLINE;
        loop {
            let f = tokio::time::timeout_at(deadline, self.recv())
                .await
                .map_err(|_| ProtoError::Unexpected(format!("no reply to {method} in {}s", CALL_DEADLINE.as_secs())))??;
            if let Some(r) = self.pump(f).await? {
                if r.id == id {
                    return match r.result {
                        Ok(v) => Ok(Ok(self.complete_snapshot(v).await?)),
                        Err(e) => Ok(Err(e)),
                    };
                }
            }
        }
    }

    /// Reassemble a chunked snapshot in a result (`snapshot.chunk` events
    /// follow the response; see `mmuxd::snapwire`).
    async fn complete_snapshot(&mut self, mut v: Value) -> Result<Value, ProtoError> {
        let has = |v: &Value| map_get(v, "chunk_id").and_then(Value::as_u64);
        let path: &[&str] = if has(&v).is_some() {
            &[]
        } else if map_get(&v, "start").and_then(|s| map_get(s, "snapshot")).and_then(has).is_some() {
            &["start", "snapshot"]
        } else {
            return Ok(v);
        };
        let mut snap = &mut v;
        for k in path {
            snap = map_get_mut(snap, k).expect("path");
        }
        let id = has(snap).unwrap_or(0);
        let deadline = tokio::time::Instant::now() + CALL_DEADLINE;
        while !self.chunks.get(&id).is_some_and(|c| c.1) {
            let f = tokio::time::timeout_at(deadline, self.recv())
                .await
                .map_err(|_| ProtoError::Unexpected("timeout waiting for snapshot chunks".into()))??;
            self.pump(f).await?;
        }
        let rest = self.chunks.remove(&id).unwrap_or_default().0;
        if let Some(Value::Binary(b)) = map_get_mut(snap, "bytes") {
            b.extend_from_slice(&rest);
        }
        Ok(v)
    }

    pub async fn call<M: Method>(&mut self, p: &M::Params) -> Result<Result<M::Result, RpcError>, ProtoError> {
        let v = self.call_raw(M::NAME, mmux_proto::value::to_value(p)?).await?;
        match v {
            Ok(v) => Ok(Ok(mmux_proto::value::from_params(&v)?)),
            Err(e) => Ok(Err(e)),
        }
    }

    /// `call` that panics on RPC error (tests).
    pub async fn ok<M: Method>(&mut self, p: &M::Params) -> M::Result {
        match self.call::<M>(p).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => panic!("{} failed: {e}", M::NAME),
            Err(e) => panic!("{} transport: {e}", M::NAME),
        }
    }

    pub async fn hello(&mut self) -> Result<Welcome, RpcError> {
        self.call::<m::Hello>(&Hello::new("mmuxd-testclient", ClientId::new(), &["resume"])).await.map_err(|e| e.to_rpc())?
    }

    /// Grant `n` bytes on `ch`.
    pub async fn credit(&mut self, ch: ChannelId, n: u32) -> Result<(), ProtoError> { self.send(Frame::credit(ch, n)).await }

    pub async fn input(&mut self, ch: ChannelId, bytes: &[u8]) -> Result<(), ProtoError> {
        self.send(Frame::input(ch, bytes.to_vec())).await
    }

    /// Read frames until `pred` holds or `timeout` elapses.
    pub async fn wait_until(&mut self, timeout: Duration, mut pred: impl FnMut(&Self) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if pred(self) {
                return true;
            }
            let Ok(r) = tokio::time::timeout_at(deadline, self.recv()).await else { return pred(self) };
            match r {
                Ok(f) => {
                    if self.pump(f).await.is_err() {
                        return pred(self);
                    }
                }
                Err(_) => return pred(self),
            }
        }
    }

    pub fn chan(&self, ch: ChannelId) -> ChanBuf { self.chans.get(&ch).cloned().unwrap_or_default() }

    pub fn text(&self, ch: ChannelId) -> String { String::from_utf8_lossy(&self.chan(ch).data).into_owned() }

    /// `needle` in the last `tail` bytes of the channel, without copying it: a `wait_until` predicate over
    /// `text()` clones the whole buffer per frame, which is quadratic over a multi-MiB flood.
    pub fn tail_has(&self, ch: ChannelId, needle: &str, tail: usize) -> bool {
        self.chans.get(&ch).is_some_and(|c| {
            let d = &c.data[c.data.len().saturating_sub(tail)..];
            d.windows(needle.len()).any(|w| w == needle.as_bytes())
        })
    }

    pub fn has_event(&self, topic: &str, pred: impl Fn(&Event) -> bool) -> bool {
        self.events.iter().any(|e| e.topic == topic && pred(e))
    }
}

// ================================================================ a process of a pane (tests)

/// A pane program for tests: runs every script path it reads on its terminal
/// as a background child of the pane's shell, so in the pane's session with the
/// pane's controlling terminal. What a program running in the pane (an agent,
/// its `xclip`) is to the daemon; `clip.get` serves only such callers (§12.6).
/// A Ctrl+C typed into the pane doesn't end it.
pub const PANE_RUNNER: &str = "trap '' INT; echo RUNNER-READY; while IFS= read -r f; do sh \"$f\" & done";

/// The client side of [`InPane`]: the two FIFOs `mmuxd bridge` runs on.
pub type FifoIo = tokio::io::Join<tokio::net::unix::pipe::Receiver, tokio::net::unix::pipe::Sender>;

/// One connection to be made from inside a [`PANE_RUNNER`] pane: `mmuxd bridge`
/// on two FIFOs. Type [`InPane::line`] into the pane, then [`InPane::connect`].
#[derive(Debug)]
pub struct InPane {
    /// What to type into the pane (the script's path and a newline).
    pub line: Vec<u8>,
    to: std::path::PathBuf,
    from: std::path::PathBuf,
}

/// Shell single quotes.
pub fn shq(s: &str) -> String { format!("'{}'", s.replace('\'', r"'\''")) }

impl InPane {
    /// FIFOs and a script in `dir` that run `<mmuxd> bridge --socket $MMUXD_SOCKET` on them.
    pub fn bridge(mmuxd: &Path, dir: &Path) -> std::io::Result<Self> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::create_dir_all(dir)?;
        let (to, from) = (dir.join(format!("to.{n}")), dir.join(format!("from.{n}")));
        for f in [&to, &from] {
            let c = std::ffi::CString::new(f.as_os_str().as_encoded_bytes()).map_err(std::io::Error::other)?;
            // SAFETY: `c` is a valid NUL-terminated path.
            if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        let script = dir.join(format!("bridge.{n}.sh"));
        let body = format!(
            // `from` first: once `to` has a reader (connect's sender open), `from` has a writer
            "exec {} bridge --socket \"$MMUXD_SOCKET\" 1<>{} 0<>{} 2>>{}\n",
            shq(&mmuxd.to_string_lossy()),
            shq(&from.to_string_lossy()),
            shq(&to.to_string_lossy()),
            shq(&dir.join("bridge.err").to_string_lossy())
        );
        std::fs::write(&script, body)?;
        Ok(Self { line: format!("{}\n", script.display()).into_bytes(), to, from })
    }

    /// The client once the pane's bridge has the FIFOs open (≤ `within`).
    pub async fn connect(self, within: Duration) -> std::io::Result<TestClient<FifoIo>> {
        use tokio::net::unix::pipe::OpenOptions;
        let rx = OpenOptions::new().open_receiver(&self.from)?;
        let deadline = std::time::Instant::now() + within;
        let tx = loop {
            // ENXIO until a reader (the bridge) has it open
            match OpenOptions::new().open_sender(&self.to) {
                Ok(tx) => break tx,
                Err(e) if std::time::Instant::now() >= deadline => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        Ok(TestClient::new(tokio::io::join(rx, tx)))
    }
}
