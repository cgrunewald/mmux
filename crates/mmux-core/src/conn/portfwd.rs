//! R-PORTFWD: a remote host's loopback dev server (`http://localhost:5173` on
//! atlas) viewed on the Mac through the existing daemon connection
//! (design.html §11 "url resources", §6 PORTFWD).
//!
//! ```text
//! WKWebView ──TCP──► 127.0.0.1:<local> (PortForward listener, one per host+port)
//!                       │ accept → resource.portfwd.open{port} → PORTFWD channel
//!                       ▼
//!   HostConn (ssh / QUIC / local socket) ══ PORTFWD frames, CREDIT both ways ══►
//!   mmuxd ──TCP──► 127.0.0.1:<port> on the host
//! ```
//!
//! - One channel per accepted TCP connection; bytes are opaque, so HTTP
//!   keep-alive, streaming and websockets (HMR) work unchanged.
//! - Flow control: daemon→Mac uses our CREDIT (granted as we write to the local
//!   socket, every window/4); Mac→daemon reads only as much as the daemon has
//!   granted (initial [`DAEMON_WINDOW`] + a CREDIT per batch it wrote).
//! - Close: either side's EOF/error ends the channel (CLOSE) and the socket.
//! - Reconnect: the listener outlives connection drops; a connection accepted
//!   while the host is reconnecting waits (up to [`WAIT_CONNECTED`]) for the
//!   resumed connection. Channels open at the drop end (the browser retries).
//! - The listener stops when the [`PortForward`] is dropped/closed or the host
//!   connection fails for good (`Failed` / `Closed`).

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_proto::{
    frame::{Frame, FrameKind, MAX_PAYLOAD_LEN},
    methods::{m, PortFwdOpenParams},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

use super::{host::ConnState, ChanMsg, HostConn, DEFAULT_WINDOW};

/// How long an accepted connection waits for a (re)connected host.
pub const WAIT_CONNECTED: Duration = Duration::from_secs(30);
/// mmuxd's client→daemon window (`streams::PORTFWD_WINDOW`), granted with the open.
pub const DAEMON_WINDOW: u32 = 512 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FwdStats {
    pub accepted: u64,
    /// Connections currently spliced.
    pub active: u64,
    /// Accepted connections that could not be forwarded (host gone, port closed).
    pub failed: u64,
    /// Mac → host bytes.
    pub bytes_up: u64,
    /// Host → Mac bytes.
    pub bytes_down: u64,
}

struct Inner {
    host: String,
    remote_port: u16,
    local: SocketAddr,
    stop: watch::Sender<bool>,
    stats: Mutex<FwdStats>,
}

impl Drop for Inner {
    fn drop(&mut self) { let _ = self.stop.send(true); }
}

/// A loopback listener forwarding to `127.0.0.1:<remote_port>` on one host.
/// Cheap to clone; the listener stops when the last clone is dropped.
#[derive(Clone)]
pub struct PortForward {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for PortForward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PortForward({}:{} ← {})", self.inner.host, self.inner.remote_port, self.inner.local)
    }
}

impl PortForward {
    /// Bind `127.0.0.1:0` and start accepting.
    pub async fn start(conn: HostConn, remote_port: u16) -> std::io::Result<PortForward> {
        let l = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local = l.local_addr()?;
        let (stop, stop_rx) = watch::channel(false);
        let inner = Arc::new(Inner { host: conn.name().to_owned(), remote_port, local, stop, stats: Mutex::default() });
        let weak = Arc::downgrade(&inner);
        let mut st = conn.state();
        let mut stop1 = stop_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopped(&mut stop1) => return,
                    r = st.changed() => {
                        let gone = r.is_err() || matches!(&*st.borrow(), ConnState::Failed(_) | ConnState::Closed);
                        if gone {
                            if let Some(i) = weak.upgrade() { let _ = i.stop.send(true); }
                            return;
                        }
                    }
                    a = l.accept() => {
                        let Ok((sock, _)) = a else { continue };
                        let Some(i) = weak.upgrade() else { return };
                        i.stats.lock().unwrap().accepted += 1;
                        let _ = sock.set_nodelay(true);
                        tokio::spawn(splice(conn.clone(), Arc::downgrade(&i), remote_port, sock, stop1.clone()));
                    }
                }
            }
        });
        Ok(PortForward { inner })
    }

    pub fn local_addr(&self) -> SocketAddr { self.inner.local }
    pub fn local_port(&self) -> u16 { self.inner.local.port() }
    pub fn remote_port(&self) -> u16 { self.inner.remote_port }
    pub fn host(&self) -> &str { &self.inner.host }
    pub fn stats(&self) -> FwdStats { self.inner.stats.lock().unwrap().clone() }
    /// Still accepting (not closed, host not failed).
    pub fn is_open(&self) -> bool { !*self.inner.stop.borrow() }

    /// `http://127.0.0.1:<local><path_and_query>` (path defaults to `/`).
    pub fn url(&self, path_and_query: &str) -> String {
        let p = if path_and_query.starts_with('/') { path_and_query.to_owned() } else { format!("/{path_and_query}") };
        format!("http://127.0.0.1:{}{p}", self.inner.local.port())
    }

    /// Stop accepting and end every spliced connection.
    pub fn close(&self) { let _ = self.inner.stop.send(true); }
}

/// `http://localhost:5173/x` → (5173, "/x") when the URL's host is loopback
/// (`localhost`, `127.0.0.1`/`127.x`, `0.0.0.0`, `[::1]`); `None` for real
/// internet URLs. No port: 80 (http) / 443 (https).
pub fn loopback_target(url: &str) -> Option<(u16, String)> {
    let lower = url.to_ascii_lowercase();
    let (rest, default_port) = if let Some(r) = lower.strip_prefix("http://") {
        (r, 80)
    } else if let Some(r) = lower.strip_prefix("https://") {
        (r, 443)
    } else {
        return None;
    };
    let off = url.len() - rest.len();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let path = &url[off + end..];
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let (host, port) = if let Some(r) = authority.strip_prefix('[') {
        let (h, after) = r.split_once(']')?;
        (h, after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let loopback = host == "localhost" || host.ends_with(".localhost") || host == "0.0.0.0" || host == "::1" || host.starts_with("127.");
    if !loopback {
        return None;
    }
    let port = match port {
        Some(p) => p.parse().ok().filter(|p| *p != 0)?,
        None => default_port,
    };
    let path = if path.is_empty() { "/".to_owned() } else if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
    Some((port, path))
}

/// Resolves once `stop` is true (or its sender is gone); holds no guard across awaits.
async fn stopped(rx: &mut watch::Receiver<bool>) {
    loop {
        let v = *rx.borrow_and_update();
        if v || rx.changed().await.is_err() {
            return;
        }
    }
}

async fn splice(conn: HostConn, st: std::sync::Weak<Inner>, port: u16, sock: TcpStream, mut stop: watch::Receiver<bool>) {
    let bump = |f: &dyn Fn(&mut FwdStats)| {
        if let Some(i) = st.upgrade() {
            f(&mut i.stats.lock().unwrap());
        }
    };
    // Open the channel, waiting through a reconnect (one retry if the
    // connection drops between wait and open).
    let mut opened = None;
    let mut why = String::new();
    for _ in 0..3 {
        let client = match conn.wait_client(WAIT_CONNECTED).await {
            Ok(c) => c,
            Err(e) => {
                why = e.to_string();
                break;
            }
        };
        match client.call::<m::ResourcePortfwdOpen>(&PortFwdOpenParams::port(port)).await {
            Ok(r) => match client.open_channel(r.channel).await {
                Ok(ch) => {
                    opened = Some((client, ch));
                    break;
                }
                Err(e) => why = e.to_string(),
            },
            Err(e @ super::ConnError::Closed(_)) => why = e.to_string(),
            Err(e) => {
                why = e.to_string();
                break;
            }
        }
    }
    let Some((client, mut ch)) = opened else {
        bump(&|s| s.failed += 1);
        // Plain-text 502 so a browser tab says why instead of "connection reset".
        let body = format!("mmux: can't reach 127.0.0.1:{port} on {}: {why}\n", conn.name());
        let resp = format!(
            "HTTP/1.1 502 Bad Gateway\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut sock = sock;
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
        // drain the request briefly: closing with unread bytes would RST away the 502
        let mut sink = [0u8; 4096];
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while matches!(sock.read(&mut sink).await, Ok(n) if n > 0) {}
        })
        .await;
        return;
    };
    bump(&|s| s.active += 1);
    let chan = ch.channel;
    let (mut rd, mut wr) = sock.into_split();
    // Mac→host budget: the daemon's CREDIT frames (DAEMON_WINDOW right after the open, then per batch written)
    let mut credit: u64 = 0;
    let mut unacked: u32 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let want = (credit as usize).min(buf.len()).min(MAX_PAYLOAD_LEN);
        tokio::select! {
            _ = stopped(&mut stop) => break,
            m = ch.recv() => match m {
                Some(ChanMsg::Frame(f)) if f.kind == FrameKind::PortFwd => {
                    let n = f.payload.len();
                    if wr.write_all(&f.payload).await.is_err() {
                        break;
                    }
                    bump(&|s| s.bytes_down += n as u64);
                    unacked += n as u32;
                    if unacked >= DEFAULT_WINDOW / 4 {
                        let _ = client.send_frame(Frame::credit(chan, std::mem::take(&mut unacked))).await;
                    }
                }
                Some(ChanMsg::Frame(f)) if f.kind == FrameKind::Credit => {
                    credit += f.as_credit().unwrap_or(0) as u64;
                }
                Some(ChanMsg::Close(_)) | Some(ChanMsg::Lost(_)) | None => break,
                Some(_) => {}
            },
            r = rd.read(&mut buf[..want.max(1)]), if want > 0 => match r {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    credit -= n as u64;
                    if client.send_frame(Frame::portfwd(chan, bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        break;
                    }
                    bump(&|s| s.bytes_up += n as u64);
                }
            },
        }
    }
    let _ = wr.shutdown().await;
    drop(ch); // CLOSE to the daemon (unless it closed first): it drops its TCP side
    bump(&|s| s.active = s.active.saturating_sub(1));
}

#[cfg(test)]
mod tests {
    use super::loopback_target;

    #[test]
    fn loopback_urls() {
        assert_eq!(loopback_target("http://localhost:5173/"), Some((5173, "/".into())));
        assert_eq!(loopback_target("http://localhost:5173"), Some((5173, "/".into())));
        assert_eq!(loopback_target("http://127.0.0.1:8000/a/b?x=1#h"), Some((8000, "/a/b?x=1#h".into())));
        assert_eq!(loopback_target("http://0.0.0.0:3000/app"), Some((3000, "/app".into())));
        assert_eq!(loopback_target("http://[::1]:4000/"), Some((4000, "/".into())));
        assert_eq!(loopback_target("HTTP://LOCALHOST:9/Path"), Some((9, "/Path".into())));
        assert_eq!(loopback_target("http://app.localhost:5173/"), Some((5173, "/".into())));
        assert_eq!(loopback_target("http://localhost/"), Some((80, "/".into())));
        assert_eq!(loopback_target("http://localhost:5173?q"), Some((5173, "/?q".into())));
        assert_eq!(loopback_target("https://example.com/"), None);
        assert_eq!(loopback_target("http://192.168.1.4:5173/"), None);
        assert_eq!(loopback_target("http://localhost.evil.com:5173/"), None);
        assert_eq!(loopback_target("http://localhost:0/"), None);
        assert_eq!(loopback_target("file:///x.html"), None);
    }
}
