//! Bridge listeners (docs/relay.html "How a bridge moves bytes";
//! harness/CONTRACTS.md "Bridge channels"): `relay.listen` binds
//! `127.0.0.1:<port>` on this node for the relay; every accepted TCP
//! connection becomes a PORTFWD channel on the relay connection, announced
//! with a `relay.accepted` event. Listeners die with the relay connection or
//! `relay.unlisten`; channels already open keep running until either side
//! closes.
//!
//! ```text
//!  TCP client ─► 127.0.0.1:p (this node) ─accept─► alloc ch on the relay conn
//!                                                  ├─ conn.streams[ch] = PortFwd (splice_tcp)
//!                                                  ├─ CTRL event relay.accepted{listener, channel, port}
//!                                                  └─ CREDIT(ch, PORTFWD_WINDOW)   relay may send this much
//!  relay ══PORTFWD(ch)══► writer ─► TCP   (CREDIT back per batch written)
//!  TCP ─► reader ══PORTFWD(ch)══► relay   (only within the relay's CREDIT)
//! ```
//!
//! Flow control is exactly `resource.portfwd.open`'s ([`crate::streams`]).
//! At most [`MAX_CHANNELS`] channels per listener: past that a connection is
//! accepted and closed at once.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use bytes::Bytes;
use mmux_proto::{
    envelope::Envelope,
    error::{ErrorCode, RpcError},
    frame::Frame,
    relay::{RelayAccepted, RelayListenParams, RelayListenResult},
    ChannelId, Event, EventData,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::AbortHandle,
};

use crate::{
    daemon::Daemon,
    outq::ConnOut,
    server::ConnCtx,
    streams::{close_frame, Stream, StreamKind, CHUNK, HIGH_WATER, PORTFWD_WINDOW},
};

/// Max concurrent channels per listener.
pub const MAX_CHANNELS: usize = 256;

struct Listener {
    conn: u64,
    port: u16,
    accept: AbortHandle,
}

impl Drop for Listener {
    fn drop(&mut self) { self.accept.abort(); }
}

pub struct RPorts {
    /// listener id → listener.
    listeners: Mutex<HashMap<String, Listener>>,
}

impl RPorts {
    pub fn new() -> Arc<RPorts> { Arc::new(RPorts { listeners: Mutex::new(HashMap::new()) }) }

    fn is_relay(daemon: &Daemon, conn: u64) -> bool { daemon.bus.relay_conn() == Some(conn) }

    /// `relay.listen` (only from the relay connection, else `PermissionDenied`).
    /// Idempotent per id: the same id from the same connection with port 0
    /// or the bound port returns the bound port; anything else rebinds.
    pub async fn listen(&self, daemon: &Arc<Daemon>, conn: &Arc<ConnCtx>, p: RelayListenParams) -> Result<RelayListenResult, RpcError> {
        if conn.internal || !Self::is_relay(daemon, conn.id) {
            return Err(RpcError::new(ErrorCode::PermissionDenied, "relay.listen: only the attached relay may listen"));
        }
        if p.id.is_empty() {
            return Err(RpcError::new(ErrorCode::InvalidParams, "relay.listen: empty id"));
        }
        if let Some(l) = self.listeners.lock().unwrap().get(&p.id) {
            if l.conn == conn.id && (p.port == 0 || p.port == l.port) {
                return Ok(RelayListenResult { port: l.port });
            }
        }
        // Rebinding the same port: release the old listener first.
        let old = self.listeners.lock().unwrap().remove(&p.id);
        drop(old); // bind_loopback retries while the abort releases the port
        let sock = bind_loopback(p.port).await.map_err(|e| RpcError::new(ErrorCode::Busy, format!("relay.listen: 127.0.0.1:{}: {e}", p.port)))?;
        let port = sock.local_addr().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?.port();
        let task = tokio::spawn(accept_loop(sock, Arc::downgrade(daemon), Arc::downgrade(conn), p.id.clone(), port));
        let l = Listener { conn: conn.id, port, accept: task.abort_handle() };
        // A concurrent listen with the same id may have won: last one wins.
        self.listeners.lock().unwrap().insert(p.id.clone(), l);
        tracing::debug!(conn = conn.id, id = %p.id, port, "relay.listen");
        Ok(RelayListenResult { port })
    }

    /// `relay.unlisten`: close the listener (open channels keep running).
    pub fn unlisten(&self, id: &str) { self.listeners.lock().unwrap().remove(id); }

    /// A connection closed: its listeners close.
    pub fn conn_gone(&self, conn_id: u64) {
        let gone: Vec<Listener> = {
            let mut ls = self.listeners.lock().unwrap();
            let ids: Vec<String> = ls.iter().filter(|(_, l)| l.conn == conn_id).map(|(k, _)| k.clone()).collect();
            ids.iter().filter_map(|k| ls.remove(k)).collect()
        };
        drop(gone);
    }

    /// Bound port of listener `id` (tests, diagnostics).
    pub fn port(&self, id: &str) -> Option<u16> { self.listeners.lock().unwrap().get(id).map(|l| l.port) }
}

/// Bind `127.0.0.1:port` (never another interface). A just-released port
/// may take a moment to free up.
async fn bind_loopback(port: u16) -> std::io::Result<TcpListener> {
    let mut tries = 0;
    loop {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => return Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && port != 0 && tries < 10 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// One of a listener's live channels; frees the slot when dropped.
pub struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::Relaxed); }
}

async fn accept_loop(sock: TcpListener, daemon: Weak<Daemon>, conn: Weak<ConnCtx>, id: String, port: u16) {
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((tcp, _)) = sock.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let (Some(d), Some(c)) = (daemon.upgrade(), conn.upgrade()) else { return };
        // The relay moved to another connection: this listener is dead.
        if !RPorts::is_relay(&d, c.id) || c.out.is_closed() {
            d.rports.unlisten_if(&id, c.id);
            return;
        }
        if active.load(Ordering::Relaxed) >= MAX_CHANNELS {
            tracing::warn!(conn = c.id, id = %id, "relay listener at {MAX_CHANNELS} channels; refusing a connection");
            drop(tcp);
            continue;
        }
        let Some(ch) = c.alloc.lock().unwrap().allocate() else {
            tracing::warn!(conn = c.id, "channel ids exhausted; refusing a relay connection");
            continue;
        };
        active.fetch_add(1, Ordering::Relaxed);
        let s = splice_tcp(c.out.clone(), ch, tcp, Some(Slot(active.clone())));
        c.streams.lock().unwrap().insert(ch, s);
        // CTRL is written before any channel item, so the relay learns the
        // channel before its first PORTFWD byte.
        let ev = RelayAccepted { listener: id.clone(), channel: ch, port };
        match Event::from_data(&EventData::RelayAccepted(ev)).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
            Ok(f) => c.out.push_ctrl(f),
            Err(e) => tracing::warn!("encode relay.accepted: {e}"),
        }
        c.out.push_ctrl(Frame::credit(ch, PORTFWD_WINDOW));
    }
}

impl RPorts {
    fn unlisten_if(&self, id: &str, conn: u64) {
        let mut ls = self.listeners.lock().unwrap();
        if ls.get(id).is_some_and(|l| l.conn == conn) {
            // Aborts the calling accept task too, which returns right after.
            ls.remove(id);
        }
    }
}

/// Wait until `ch` has room; `false` if the channel is gone.
async fn room(out: &ConnOut, ch: ChannelId) -> bool {
    loop {
        match out.queued(ch) {
            None => return false,
            Some(n) if n < HIGH_WATER => return true,
            Some(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

/// Splice an already-connected TCP socket with PORTFWD channel `ch` on
/// `out` (the shape of [`crate::streams::portfwd`] after its connect):
/// TCP→channel within the peer's CREDIT (backpressure on the queue), then a
/// CLOSE at EOF; channel→TCP through the returned stream's sender, with a
/// CREDIT per batch written. `slot` is dropped once both halves end.
pub fn splice_tcp(out: Arc<ConnOut>, ch: ChannelId, sock: TcpStream, slot: Option<Slot>) -> Stream {
    let _ = sock.set_nodelay(true);
    let (mut r, mut w) = sock.into_split();
    out.open_stream(ch, true);
    let slot = Arc::new(slot);
    let o = out.clone();
    let s1 = slot.clone();
    let reader = tokio::spawn(async move {
        let _slot = s1;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if !room(&o, ch).await {
                return;
            }
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for c in buf[..n].chunks(CHUNK) {
                        o.push_data(ch, 0, Bytes::copy_from_slice(c));
                    }
                }
            }
        }
        if let Some(f) = close_frame(ch, "eof") {
            o.close_channel(ch, f);
        }
    });
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    let o = out;
    let writer = tokio::spawn(async move {
        let _slot = slot;
        while let Some(b) = rx.recv().await {
            if w.write_all(&b).await.is_err() {
                break;
            }
            o.push_ctrl(Frame::credit(ch, b.len() as u32));
        }
        let _ = w.shutdown().await;
    });
    Stream { resource: None, kind: StreamKind::PortFwd(tx), tasks: vec![reader.abort_handle(), writer.abort_handle()] }
}
