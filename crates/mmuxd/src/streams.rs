//! Non-pane channels on a connection (§11): resource DATA streams (file /
//! log follow), FETCH servers (inspector pages) and PORTFWD (dev-server
//! URLs). Producers apply backpressure on the connection's queue
//! ([`ConnOut::queued`]) instead of lagging.
//!
//! PORTFWD flow control: daemon→client uses the client's CREDIT like DATA;
//! client→daemon is granted by the daemon: an initial CREDIT of
//! [`PORTFWD_WINDOW`] after `resource.portfwd.open`, then a CREDIT for every
//! batch written to the TCP socket. A client that overruns it is closed.
//!
//! PORTFWD has no half-close: socket EOF sends CLOSE and ends the channel both
//! ways. The client answers with CLOSE (`ChanStream::close` does), which drops
//! the [`Stream`]; [`EOF_GRACE`] frees the socket even if it never does.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use mmux_git::FetchServer;
use mmux_proto::{frame::Frame, ids::ResourceId, stream::CloseReason, ChannelId};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    task::AbortHandle,
};

use crate::outq::ConnOut;

/// Producers wait while this much is queued on their channel.
pub const HIGH_WATER: usize = 512 * 1024;
/// Max bytes pushed per DATA/PORTFWD item.
pub const CHUNK: usize = 128 * 1024;
/// Client→daemon PORTFWD window.
pub const PORTFWD_WINDOW: u32 = 512 * 1024;

pub enum StreamKind {
    Data,
    Fetch(FetchServer),
    PortFwd(mpsc::Sender<Bytes>),
}

pub struct Stream {
    pub resource: Option<ResourceId>,
    pub kind: StreamKind,
    pub tasks: Vec<AbortHandle>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

pub fn close_frame(ch: ChannelId, why: &str) -> Option<Frame> {
    Frame::close(ch, &CloseReason { code: None, message: why.to_owned() }).ok()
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

/// Pump a resource's DATA stream into `ch`, then CLOSE it.
pub fn pump_data(out: Arc<ConnOut>, ch: ChannelId, mut rx: mpsc::Receiver<Vec<u8>>) -> AbortHandle {
    tokio::spawn(async move {
        let mut seq = 0u64;
        while let Some(b) = rx.recv().await {
            for c in b.chunks(CHUNK) {
                if !room(&out, ch).await {
                    return;
                }
                out.push_data(ch, seq, Bytes::copy_from_slice(c));
                seq += c.len() as u64;
            }
        }
        if let Some(f) = close_frame(ch, "eof") {
            out.close_channel(ch, f);
        }
    })
    .abort_handle()
}

/// Connect to `127.0.0.1:port` and splice it with PORTFWD channel `ch`.
pub async fn portfwd(out: Arc<ConnOut>, ch: ChannelId, port: u16) -> std::io::Result<Stream> {
    let sock = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out"))??;
    Ok(splice_socket(out, ch, sock, ()))
}

/// After our own EOF-CLOSE, how long the writer keeps waiting for the peer's
/// last in-flight bytes before it ends on its own (the peer should CLOSE back
/// at once; this frees the socket and `guard` even when it does not).
pub const EOF_GRACE: Duration = Duration::from_secs(5);

/// Splice a connected TCP socket with PORTFWD channel `ch` on `out`:
///
/// ```text
///  socket ─► reader ══PORTFWD══► peer   (within the peer's CREDIT; queue backpressure)
///            EOF ─► CLOSE(ch) "eof" ─► writer: EOF_GRACE idle ─► shutdown, end
///  peer ══PORTFWD══► tx ─► writer ─► socket   (CREDIT back per batch written)
///  peer CLOSE ─► Stream dropped ─► both tasks aborted, socket closed
/// ```
///
/// `guard` (e.g. a listener slot) is dropped once both halves have ended, so
/// a channel the daemon closed itself never holds it past [`EOF_GRACE`].
pub fn splice_socket<G: Send + Sync + 'static>(out: Arc<ConnOut>, ch: ChannelId, sock: TcpStream, guard: G) -> Stream {
    let _ = sock.set_nodelay(true);
    let (mut r, mut w) = sock.into_split();
    out.open_stream(ch, true);
    let guard = Arc::new(guard);
    let (eof_tx, mut eof_rx) = tokio::sync::watch::channel(false);
    let o = out.clone();
    let g = guard.clone();
    let reader = tokio::spawn(async move {
        let _guard = g;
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
        let _ = eof_tx.send(true);
    });
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    let o = out;
    let writer = tokio::spawn(async move {
        let _guard = guard;
        let mut eof = false;
        loop {
            let next = if eof {
                tokio::time::timeout(EOF_GRACE, rx.recv()).await.ok().flatten()
            } else {
                tokio::select! {
                    b = rx.recv() => b,
                    _ = eof_rx.wait_for(|e| *e) => {
                        eof = true; // also when the reader ended without EOF
                        continue;
                    }
                }
            };
            let Some(b) = next else { break };
            if w.write_all(&b).await.is_err() {
                break;
            }
            o.push_ctrl(Frame::credit(ch, b.len() as u32));
        }
        let _ = w.shutdown().await;
    });
    Stream { resource: None, kind: StreamKind::PortFwd(tx), tasks: vec![reader.abort_handle(), writer.abort_handle()] }
}
