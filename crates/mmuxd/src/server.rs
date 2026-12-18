//! Socket server (§6, §16, task D3): bind with 0700/0600 modes, peer-uid
//! check, hello/welcome handshake, per-connection channel mux and CREDIT.

use std::{
    collections::HashMap,
    io,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::{SinkExt, StreamExt};
use mmux_proto::{
    envelope::{Envelope, Request, Response},
    error::{ErrorCode, RpcError},
    frame::{Frame, FrameCodec, FrameKind, MAX_FRAME_LEN},
    handshake::Hello,
    ids::PaneId,
    methods::HostSubscribeParams,
    value::{from_params, to_value},
    ChannelAllocator, ChannelId,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::UnixListener,
};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::{
    daemon::Daemon,
    outq::ConnOut,
    pane::{PaneCmd, PaneHandle},
};

/// Per-connection state.
pub struct ConnCtx {
    pub id: u64,
    pub out: Arc<ConnOut>,
    pub channels: Mutex<HashMap<ChannelId, Arc<PaneHandle>>>,
    pub alloc: Mutex<ChannelAllocator>,
    pub subs: Mutex<HostSubscribeParams>,
    pub hello: Mutex<Option<Hello>>,
    /// Serializes `pane.attach` on this connection (review F22).
    pub attach_lock: tokio::sync::Mutex<()>,
    /// Resource / FETCH / PORTFWD channels.
    pub streams: Mutex<HashMap<ChannelId, crate::streams::Stream>>,
    /// Resources opened by this connection (closed with it).
    pub resources: Mutex<Vec<mmux_proto::ids::ResourceId>>,
    /// Daemon-internal caller (plugin requests): spawned panes aren't attached.
    pub internal: bool,
    /// The process on the other end of a local unix socket, from the kernel at
    /// connect time (Linux `SO_PEERCRED`, macOS `LOCAL_PEEREPID`) with its start
    /// time (re-checked on use: pid reuse). `None`: QUIC, in-memory pipes,
    /// plugins. `clip.get` / `agent.report` check it ([`crate::peer`], §12.6, §14).
    pub peer: Option<crate::peer::Peer>,
}

impl ConnCtx {
    /// Live channels of `pane` on this connection. Prunes channels whose
    /// pane closed them (exited) so dead handles don't accumulate (F15).
    pub fn channels_for(&self, pane: PaneId) -> Vec<ChannelId> {
        self.prune();
        self.channels.lock().unwrap().iter().filter(|(_, h)| h.id == pane).map(|(c, _)| *c).collect()
    }

    pub fn prune(&self) { self.channels.lock().unwrap().retain(|ch, _| self.out.has_channel(*ch)); }

    pub fn new(id: u64, out: Arc<ConnOut>, internal: bool) -> Self {
        Self {
            id,
            out,
            channels: Mutex::new(HashMap::new()),
            alloc: Mutex::new(ChannelAllocator::new()),
            subs: Mutex::new(HostSubscribeParams::default()),
            hello: Mutex::new(None),
            attach_lock: tokio::sync::Mutex::new(()),
            streams: Mutex::new(HashMap::new()),
            resources: Mutex::new(Vec::new()),
            internal,
            peer: None,
        }
    }
}

/// §16: the peer must run as the daemon's uid.
pub fn peer_allowed(peer_uid: u32, allowed_uid: u32) -> bool { peer_uid == allowed_uid }

/// Bind the socket: parent dir 0700, stale socket removed, socket 0600.
/// Fails with `AddrInUse` if a live daemon already answers on `path`.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        crate::paths::ensure_private_dir(dir)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("mmuxd already running on {}", path.display())));
        }
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// Accept loop.
pub async fn serve(daemon: Arc<Daemon>, listener: UnixListener) -> io::Result<()> {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(err = %e, "accept failed; the socket listener stops");
                return Err(e);
            }
        };
        let (uid, pid) = match stream.peer_cred() {
            Ok(c) => (c.uid(), c.pid()),
            Err(e) => {
                tracing::warn!(err = %e, "peer credentials unavailable; rejecting the connection");
                continue;
            }
        };
        if !peer_allowed(uid, daemon.cfg.allowed_uid) {
            tracing::warn!(peer_uid = uid, "rejecting connection from foreign uid");
            drop(stream);
            continue;
        }
        let peer = crate::peer::Peer::of_socket(std::os::fd::AsFd::as_fd(&stream), pid);
        let d = daemon.clone();
        tokio::spawn(async move { handle_conn_from(d, stream, peer).await });
    }
}

/// Max concurrently dispatched requests per connection (review F7).
pub const MAX_INFLIGHT: usize = 64;
/// How long a full pane input queue may stall a connection's reader.
pub const INPUT_STALL: Duration = Duration::from_secs(2);
/// Event to the sender when INPUT was dropped: `{pane, channel, bytes}`.
pub const INPUT_DROPPED: &str = "pane.input_dropped";

fn respond(out: &ConnOut, resp: Response) { respond_with(out, resp, Vec::new()) }

/// Queue a response and its trailer (snapshot chunks) atomically. A
/// response that can't be encoded within a frame becomes an error response.
fn respond_with(out: &ConnOut, resp: Response, trailer: Vec<Frame>) {
    let id = resp.id;
    let f = match Frame::ctrl(&Envelope::Response(resp)) {
        Ok(f) if f.wire_len() <= MAX_FRAME_LEN => f,
        Ok(f) => {
            tracing::error!(conn = out.id, "response {id} is {} bytes, over the frame cap", f.wire_len());
            match Frame::ctrl(&Envelope::Response(Response::err(id, RpcError::new(ErrorCode::Internal, "response too large")))) {
                Ok(f) => f,
                Err(_) => return out.kill(),
            }
        }
        Err(e) => {
            tracing::warn!("encode response: {e}");
            return;
        }
    };
    let mut v = Vec::with_capacity(1 + trailer.len());
    v.push(f);
    v.extend(trailer);
    out.push_ctrl_batch(v);
}

/// Serve one connection (any byte stream; tests use in-memory pipes too).
pub async fn handle_conn<S>(daemon: Arc<Daemon>, io: S)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    handle_conn_from(daemon, io, None).await
}

/// [`handle_conn`] for a local socket whose peer process is `peer` ([`ConnCtx::peer`]).
pub async fn handle_conn_from<S>(daemon: Arc<Daemon>, io: S, peer: Option<crate::peer::Peer>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (rd, wr) = tokio::io::split(io);
    let mut reader = FramedRead::new(rd, FrameCodec);
    let mut writer = FramedWrite::new(wr, FrameCodec);
    let id = daemon.next_conn_id();
    let (out, mut resync_rx) = ConnOut::new(id);
    let out = Arc::new(out);
    daemon.register_conn(&out);
    let inflight = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT));
    let mut bucket = TokenBucket::new(daemon.cfg.ctrl_rate.0, daemon.cfg.ctrl_rate.1);
    let peer_pid = peer.as_ref().map(|p| p.pid);
    let ctx = Arc::new(ConnCtx { peer, ..ConnCtx::new(id, out.clone(), false) });
    let opened = std::time::Instant::now();
    tracing::debug!(conn = id, peer_pid = ?peer_pid, "connection opened");

    // Writer: CTRL first, then DATA within credit. Exits once closed and drained.
    let wout = out.clone();
    let wtask = tokio::spawn(async move {
        loop {
            let frames = wout.take_batch();
            if frames.is_empty() {
                if wout.is_closed() {
                    break;
                }
                wout.wait().await;
                continue;
            }
            // Any write/encode failure tears the connection down (review F1):
            // the reader stops, the socket closes, the client reconnects.
            for f in frames {
                if let Err(e) = writer.feed(f).await {
                    tracing::warn!(conn = wout.id, err = %e, "write failed; closing the connection");
                    wout.kill();
                    return;
                }
            }
            if let Err(e) = SinkExt::<Frame>::flush(&mut writer).await {
                tracing::debug!(conn = wout.id, err = %e, "flush failed; closing the connection");
                wout.kill();
                return;
            }
        }
        let _ = SinkExt::<Frame>::close(&mut writer).await;
    });

    // Lagging channel has credit again → ask its pane for a snapshot.
    let rctx = ctx.clone();
    let rtask = tokio::spawn(async move {
        while let Some(r) = resync_rx.recv().await {
            let h = rctx.channels.lock().unwrap().get(&r.channel).cloned();
            if let Some(h) = h {
                h.send(PaneCmd::Resync { conn: rctx.id, channel: r.channel });
            }
        }
    });

    // Events for subscribed topics.
    let mut bus = daemon.events.subscribe();
    let ectx = ctx.clone();
    let etask = tokio::spawn(async move {
        loop {
            match bus.recv().await {
                Ok(ev) => {
                    if ectx.subs.lock().unwrap().matches(&ev.topic) {
                        match Frame::ctrl(&Envelope::Event(ev)) {
                            Ok(f) => {
                                ectx.out.push_event(f);
                            }
                            Err(e) => tracing::warn!(conn = ectx.id, err = %e, "encode event"),
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(conn = ectx.id, "dropped {n} events (slow client)");
                }
                Err(_) => break,
            }
        }
    });

    let unknown_at_start = mmux_proto::frame::UNKNOWN_KINDS_SKIPPED.load(std::sync::atomic::Ordering::Relaxed);
    let mut seen_unknown = unknown_at_start;
    let mut greeted = false;
    let mut flush_then_close = false;
    loop {
        let fr = tokio::select! {
            fr = reader.next() => fr,
            _ = out.killed() => break,
        };
        let Some(fr) = fr else { break };
        let skipped = mmux_proto::frame::UNKNOWN_KINDS_SKIPPED.load(std::sync::atomic::Ordering::Relaxed);
        if skipped != seen_unknown {
            if seen_unknown == unknown_at_start {
                tracing::warn!(conn = id, "skipping frames of unknown kind (newer client?)");
            }
            seen_unknown = skipped;
        }
        let f = match fr {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!(conn = id, err = %e, "frame error; closing the connection");
                break;
            }
        };
        match f.kind {
            FrameKind::Ctrl => {
                let req = match f.envelope() {
                    Ok(Envelope::Request(r)) => r,
                    Ok(_) => continue, // responses/events from a client are ignored
                    Err(e) => {
                        tracing::debug!(conn = id, err = %e, "bad envelope");
                        continue;
                    }
                };
                if !greeted {
                    match handshake(&req) {
                        Ok(hello) => {
                            tracing::debug!(conn = id, client = %hello.client_name, proto = hello.proto, caps = hello.caps.len(), "hello");
                            *ctx.hello.lock().unwrap() = Some(hello);
                            greeted = true;
                            let resp = to_value(&daemon.welcome()).map(|v| Response::ok_raw(req.id, v));
                            respond(&out, resp.unwrap_or_else(|e| Response::err(req.id, e.to_rpc())));
                        }
                        Err(e) => {
                            tracing::warn!(conn = id, method = %req.method, code = ?e.code, err = %e.message, "handshake refused; closing");
                            respond(&out, Response::err(req.id, e));
                            flush_then_close = true;
                            break;
                        }
                    }
                    continue;
                }
                if !bucket.take() {
                    tracing::debug!(conn = id, req = req.id, method = %req.method, "rate limited");
                    respond(&out, Response::err(req.id, RpcError::new(ErrorCode::Busy, "rate limited: too many control requests")));
                    continue;
                }
                // Bounded in-flight requests per connection (review F7).
                let Ok(permit) = inflight.clone().try_acquire_owned() else {
                    tracing::debug!(conn = id, req = req.id, method = %req.method, max = MAX_INFLIGHT, "too many requests in flight");
                    respond(&out, Response::err(req.id, RpcError::new(ErrorCode::Busy, "too many requests in flight")));
                    continue;
                };
                let d = daemon.clone();
                let c = ctx.clone();
                tokio::spawn(async move {
                    let (result, trailer) = d.handle(&c, &req).await;
                    respond_with(&c.out, Response { id: req.id, result }, trailer);
                    drop(permit);
                });
            }
            FrameKind::Input => {
                let h = ctx.channels.lock().unwrap().get(&f.channel).cloned();
                if let Some(h) = h {
                    daemon.touch(id, &h);
                    // Backpressure (review F8): stop reading this connection
                    // while the pane's input queue is full; after 2 s drop the
                    // frame and tell the client.
                    let n = f.payload.len();
                    let deadline = tokio::time::Instant::now() + INPUT_STALL;
                    let mut accepted = h.try_input(f.payload.clone());
                    while !accepted && tokio::time::Instant::now() < deadline && !out.is_closed() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        accepted = h.try_input(f.payload.clone());
                    }
                    if accepted && !crate::agents::terminal_reports_only(&f.payload) {
                        // (focus in/out, cursor / attribute / colour replies: the terminal answering the
                        // program, not a person; Claude Code turns focus reporting on)
                        daemon.agents_on_input(h.id, &f.payload); // typed / pasted: done → idle
                        daemon.agent_sessions_human_input(h.id); // f49: a human typed: human_input + mode human (§17.6)
                    } else {
                        tracing::warn!(conn = id, pane = %h.id, "input queue full; dropped {n} bytes");
                        let data = mmux_proto::EventData::PaneInputDropped(mmux_proto::events::InputDropped { pane: h.id, channel: f.channel, bytes: n as u64 });
                        if let Ok(fr) = mmux_proto::Event::from_data(&data).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
                            out.push_ctrl(fr);
                        }
                    }
                }
            }
            FrameKind::Credit => {
                if let Some(n) = f.as_credit() {
                    out.add_credit(f.channel, n);
                }
            }
            FrameKind::Close => daemon.detach_channel(&ctx, f.channel, false),
            FrameKind::Fetch => {
                let server = match ctx.streams.lock().unwrap().get(&f.channel).map(|s| &s.kind) {
                    Some(crate::streams::StreamKind::Fetch(s)) => Some(s.clone()),
                    _ => None,
                };
                let (Some(server), Ok(msg)) = (server, f.fetch_msg()) else { continue };
                let o = out.clone();
                let ch = f.channel;
                tokio::spawn(async move {
                    let msgs = match tokio::task::spawn_blocking(move || server.handle(&msg)).await {
                        Ok(m) => m,
                        Err(e) => {
                            tracing::warn!(channel = ch.0, err = %e, "fetch handler panicked");
                            Vec::new()
                        }
                    };
                    let frames: Vec<Frame> = msgs.iter().filter_map(|m| Frame::fetch(ch, m).ok()).collect();
                    o.push_ctrl_batch(frames);
                });
            }
            FrameKind::PortFwd => {
                let tx = match ctx.streams.lock().unwrap().get(&f.channel).map(|s| &s.kind) {
                    Some(crate::streams::StreamKind::PortFwd(tx)) => Some(tx.clone()),
                    _ => None,
                };
                if let Some(tx) = tx {
                    if tx.try_send(f.payload).is_err() {
                        tracing::warn!(conn = id, "portfwd channel {} overran its window; closing", f.channel.0);
                        daemon.detach_channel(&ctx, f.channel, true);
                    }
                }
            }
            _ => {}
        }
    }
    drop(reader);

    let client = ctx.hello.lock().unwrap().as_ref().map(|h| h.client_name.clone()).unwrap_or_default();
    tracing::debug!(conn = id, client = %client, dur_ms = opened.elapsed().as_millis() as u64, "connection closed");
    daemon.conn_gone(&ctx);
    etask.abort();
    rtask.abort();
    if flush_then_close {
        // Deliver the error response, then close.
        out.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), wtask).await;
    } else {
        out.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), wtask).await;
    }
}

/// First request must be `hello` with a compatible major version.
fn handshake(req: &Request) -> Result<Hello, RpcError> {
    if req.method != "hello" {
        return Err(RpcError::new(ErrorCode::InvalidParams, format!("first request must be hello, got {}", req.method)));
    }
    let hello: Hello = from_params(&req.params).map_err(|e| e.to_rpc())?;
    hello.check_compatible()?;
    Ok(hello)
}

/// CTRL request rate limit per connection (§6): `rate`/s, bursts of `burst`.
pub struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    at: std::time::Instant,
}

impl TokenBucket {
    pub fn new(rate: u32, burst: u32) -> Self {
        Self { rate: rate as f64, burst: burst.max(1) as f64, tokens: burst.max(1) as f64, at: std::time::Instant::now() }
    }

    /// Fractional rates (e.g. 0.5/s for `pane.open`).
    pub fn with_rate(rate: f64, burst: u32) -> Self {
        Self { rate, burst: burst.max(1) as f64, tokens: burst.max(1) as f64, at: std::time::Instant::now() }
    }

    pub fn take(&mut self) -> bool {
        if self.rate <= 0.0 {
            return true;
        }
        let now = std::time::Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}
