//! Link control for the fake fleet (CONTRACTS §10.1, §5.1 cut semantics):
//! every link a test may cut runs through an in-process forwarder.
//!
//! ```text
//!  daemon Net ── FwdDriver("ws") ── ws://127.0.0.1:<fwd>/bus ── TCP forwarder ── hub 127.0.0.1:<port>
//!  Mac relay / controller HostConn ── <root>/<node>/mac.sock ── unix forwarder ── <node>/run/mmuxd.sock
//!
//!  cut   = abort every pump of that forwarder: both sockets drop like a dead link
//!          (ws: the session redials and resumes; unix: the HostConn reconnects)
//!  block = refuse new connections (accepted, then closed) until heal
//! ```
//!
//! One forwarder per `(node, fabric)`: `cut_link("devbox-7", "devboxes")`
//! drops only devbox-7's link to that fabric's hub.

use std::{
    collections::BTreeMap,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use mmux_link::{
    ws::{Roots, WsClientConfig, WsDriver},
    DialTarget, LinkConn, LinkDriver, LinkError,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    task::AbortHandle,
};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

/// Open / cut / blocked state of one forwarder.
#[derive(Default, Debug)]
pub struct Gate {
    blocked: AtomicBool,
    conns: Mutex<Vec<AbortHandle>>,
    accepted: AtomicU64,
    refused: AtomicU64,
    cuts: AtomicU64,
}

impl Gate {
    /// Drop every open connection; returns how many were open.
    pub fn cut(&self) -> usize {
        let open: Vec<AbortHandle> = lock(&self.conns).drain(..).filter(|h| !h.is_finished()).collect();
        for h in &open {
            h.abort();
        }
        self.cuts.fetch_add(1, Ordering::SeqCst);
        open.len()
    }

    /// Refuse new connections until [`Gate::heal`].
    pub fn block(&self) { self.blocked.store(true, Ordering::SeqCst); }

    pub fn heal(&self) { self.blocked.store(false, Ordering::SeqCst); }

    pub fn is_blocked(&self) -> bool { self.blocked.load(Ordering::SeqCst) }

    /// Connections open now.
    pub fn open(&self) -> usize { lock(&self.conns).iter().filter(|h| !h.is_finished()).count() }

    /// Connections forwarded since start.
    pub fn accepted(&self) -> u64 { self.accepted.load(Ordering::SeqCst) }

    /// Connections refused while blocked.
    pub fn refused(&self) -> u64 { self.refused.load(Ordering::SeqCst) }

    fn track(&self, h: AbortHandle) {
        let mut c = lock(&self.conns);
        c.retain(|h| !h.is_finished());
        c.push(h);
    }
}

/// Copy both ways until either side ends (or the task is aborted by a cut).
async fn pump<A, B>(mut a: A, mut b: B)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
}

/// One forwarder: a listener whose connections the test can cut or refuse.
pub struct Forwarder {
    pub gate: Arc<Gate>,
    /// `127.0.0.1:<port>` or a unix socket path.
    pub listen: String,
    task: AbortHandle,
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.task.abort();
        self.gate.cut();
    }
}

impl Forwarder {
    /// TCP on `127.0.0.1:0` → `target`.
    pub async fn tcp(target: SocketAddr) -> io::Result<Forwarder> {
        let l = TcpListener::bind("127.0.0.1:0").await?;
        let listen = l.local_addr()?.to_string();
        let gate = Arc::new(Gate::default());
        let g = gate.clone();
        let task = tokio::spawn(async move {
            while let Ok((inb, _)) = l.accept().await {
                if g.is_blocked() {
                    g.refused.fetch_add(1, Ordering::SeqCst);
                    drop(inb);
                    continue;
                }
                g.accepted.fetch_add(1, Ordering::SeqCst);
                let h = tokio::spawn(async move {
                    if let Ok(out) = TcpStream::connect(target).await {
                        let _ = out.set_nodelay(true);
                        let _ = inb.set_nodelay(true);
                        pump(inb, out).await;
                    }
                });
                g.track(h.abort_handle());
            }
        });
        Ok(Forwarder { gate, listen, task: task.abort_handle() })
    }

    /// Unix socket at `listen` → `target`.
    pub fn unix(listen: &Path, target: &Path) -> io::Result<Forwarder> {
        let _ = std::fs::remove_file(listen);
        let l = UnixListener::bind(listen)?;
        let gate = Arc::new(Gate::default());
        let (g, target) = (gate.clone(), target.to_owned());
        let task = tokio::spawn(async move {
            while let Ok((inb, _)) = l.accept().await {
                if g.is_blocked() {
                    g.refused.fetch_add(1, Ordering::SeqCst);
                    drop(inb);
                    continue;
                }
                g.accepted.fetch_add(1, Ordering::SeqCst);
                let target = target.clone();
                let h = tokio::spawn(async move {
                    if let Ok(out) = UnixStream::connect(&target).await {
                        pump(inb, out).await;
                    }
                });
                g.track(h.abort_handle());
            }
        });
        Ok(Forwarder { gate, listen: listen.to_string_lossy().into_owned(), task: task.abort_handle() })
    }
}

/// `scheme://host:port/path` → (scheme, host:port, /path).
pub fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (auth, path) = rest.find('/').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    Some((scheme, auth, path))
}

/// Every link a test can cut: `(node, fabric)` → forwarder, plus which
/// fabric a hub URL belongs to (the ws driver only sees the URL).
#[derive(Default)]
pub struct Links {
    fwd: Mutex<BTreeMap<(String, String), Arc<Forwarder>>>,
    /// Hub URL → (fabric, hub address).
    hubs: Mutex<BTreeMap<String, (String, SocketAddr)>>,
    /// Forwarders being created (one per key).
    create: tokio::sync::Mutex<()>,
}

impl Links {
    /// `url` is the hub of `fabric` at `addr`.
    pub fn set_hub(&self, url: &str, fabric: &str, addr: SocketAddr) { lock(&self.hubs).insert(url.to_owned(), (fabric.to_owned(), addr)); }

    /// The fabric whose hub is `url`.
    pub fn hub(&self, url: &str) -> Option<(String, SocketAddr)> { lock(&self.hubs).get(url).cloned() }

    pub fn insert(&self, node: &str, fabric: &str, f: Forwarder) -> Arc<Forwarder> {
        let f = Arc::new(f);
        lock(&self.fwd).insert((node.to_owned(), fabric.to_owned()), f.clone());
        f
    }

    pub fn get(&self, node: &str, fabric: &str) -> Option<Arc<Forwarder>> { lock(&self.fwd).get(&(node.to_owned(), fabric.to_owned())).cloned() }

    /// Every `(node, fabric)` with a forwarder.
    pub fn keys(&self) -> Vec<(String, String)> { lock(&self.fwd).keys().cloned().collect() }

    /// `node`'s forwarder into `fabric`'s hub at `target` (made on first use).
    async fn tcp(&self, node: &str, fabric: &str, target: SocketAddr) -> io::Result<Arc<Forwarder>> {
        let _one = self.create.lock().await;
        if let Some(f) = self.get(node, fabric) {
            return Ok(f);
        }
        Ok(self.insert(node, fabric, Forwarder::tcp(target).await?))
    }

    /// Remove every forwarder (drops their connections).
    pub fn clear(&self) {
        let all: Vec<Arc<Forwarder>> = std::mem::take(&mut *lock(&self.fwd)).into_values().collect();
        drop(all);
    }
}

/// The `ws` driver of one daemon: dials the hub through that node's
/// forwarder for the hub's fabric (`Net::set_driver("ws", …)`).
pub struct FwdDriver {
    pub node: String,
    pub links: Arc<Links>,
}

impl FwdDriver {
    async fn dial_fwd(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let (fabric, addr) = self.links.hub(&t.url).ok_or_else(|| LinkError::Dial(format!("fakefleet: no hub at {}", t.url)))?;
        let (scheme, _, path) = split_url(&t.url).ok_or_else(|| LinkError::Dial(format!("fakefleet: bad url {}", t.url)))?;
        let fwd = self.links.tcp(&self.node, &fabric, addr).await.map_err(|e| LinkError::Dial(format!("fakefleet forwarder: {e}")))?;
        if fwd.gate.is_blocked() {
            // what a dead network looks like to the dialer (the forwarder refuses too)
            return Err(LinkError::Dial(format!("fakefleet: link {}→{fabric} blocked", self.node)));
        }
        let roots = if t.pin.is_some() { Roots::PinOnly } else { Roots::Native };
        let ws = WsDriver::new(WsClientConfig { roots, user_agent: "mmux-fakefleet".into() });
        let via = DialTarget { url: format!("{scheme}://{}{path}", fwd.listen), ..t.clone() };
        let mut conn = ws.dial(&via).await?;
        conn.describe = format!("ws {} via fakefleet {}", t.url, fwd.listen);
        Ok(conn)
    }
}

// `#[async_trait]` by hand: the crate has no async-trait dependency.
impl LinkDriver for FwdDriver {
    fn name(&self) -> &str { "ws" }

    fn dial<'a, 'b, 'r>(&'a self, t: &'b DialTarget) -> Pin<Box<dyn Future<Output = Result<LinkConn, LinkError>> + Send + 'r>>
    where
        'a: 'r,
        'b: 'r,
        Self: 'r,
    {
        Box::pin(self.dial_fwd(t))
    }
}

/// `<root>/<node>/mac.sock`: where the Mac dials `node` (unix forwarder).
pub fn mac_sock(node_dir: &Path) -> PathBuf { node_dir.join("mac.sock") }

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn urls_split() {
        assert_eq!(split_url("wss://127.0.0.1:443/bus"), Some(("wss", "127.0.0.1:443", "/bus")));
        assert_eq!(split_url("ws://h:1"), Some(("ws", "h:1", "")));
        assert_eq!(split_url("nope"), None);
    }

    #[tokio::test]
    async fn tcp_forwarder_cuts_blocks_and_heals() {
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = echo.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = echo.accept().await {
                tokio::spawn(async move {
                    let mut b = [0u8; 64];
                    while let Ok(n) = s.read(&mut b).await {
                        if n == 0 || s.write_all(&b[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let f = Forwarder::tcp(addr).await.unwrap();
        let mut c = TcpStream::connect(&f.listen).await.unwrap();
        c.write_all(b"hi").await.unwrap();
        let mut b = [0u8; 2];
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"hi");
        assert_eq!(f.gate.open(), 1);
        assert_eq!(f.gate.cut(), 1);
        let mut rest = Vec::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), c.read_to_end(&mut rest)).await.unwrap().unwrap_or(0);
        assert_eq!(n, 0, "a cut connection ends");
        f.gate.block();
        let mut c = TcpStream::connect(&f.listen).await.unwrap();
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), c.read(&mut b)).await.unwrap().unwrap_or(0);
        assert_eq!(n, 0, "blocked: closed at once");
        assert_eq!(f.gate.refused(), 1);
        f.gate.heal();
        let mut c = TcpStream::connect(&f.listen).await.unwrap();
        c.write_all(b"ok").await.unwrap();
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ok");
    }
}
