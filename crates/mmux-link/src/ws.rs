//! WebSocket client and server drivers (CONTRACTS §5.3; bead f14).
//!
//! ```text
//!  dial:   TCP ─┬─ direct                 ─┐
//!               └─ proxy CONNECT (proxy.rs)─┴─ TLS (wss, tls.rs) ─ upgrade (Bearer, User-Agent) ─ pump
//!  listen: TCP accept ─ slot (≤ 1024, else 503) ─ TLS ─ upgrade (path, else 404) ─ pump   all ≤ 15 s
//!  pump:   LinkConn.tx ─▶ binary msg ─▶ peer        peer ─▶ binary msg ─▶ LinkConn.rx
//!          text → close "protocol"; > MAX_LINK_FRAME → close "too_large"; closed = the reason
//! ```
//! No ws-level pings are sent (the session layer heartbeats). Tokens never
//! reach `describe` or logs.

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch, Mutex},
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::{ErrorResponse, Request, Response},
        http::{self, header, HeaderValue},
        protocol::{frame::coding::CloseCode, CloseFrame, WebSocketConfig},
        Error as WsError, Message,
    },
    WebSocketStream,
};

use crate::{
    driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener, DEFAULT_CONNECT_TIMEOUT_MS, LINK_CHANNEL, MAX_LINK_FRAME},
    proxy, tls,
};

/// Max concurrent connections per listener.
pub const MAX_CONNS: usize = 1024;
/// Upgrade handshake deadline.
pub const HANDSHAKE_MS: u64 = 15_000;
/// Default `User-Agent` when the config leaves it empty.
pub const DEFAULT_USER_AGENT: &str = concat!("mmux-link/", env!("CARGO_PKG_VERSION"));
/// How long a close frame may take to go out before the socket is dropped.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Which certificates a client trusts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Roots {
    /// The OS roots (`rustls-native-certs`).
    #[default]
    Native,
    /// A PEM bundle.
    Pem(PathBuf),
    /// Only `DialTarget::pin` (sha256 of the leaf DER); chain validation skipped.
    PinOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WsClientConfig {
    pub roots: Roots,
    pub user_agent: String,
}

fn ws_config() -> WebSocketConfig { WebSocketConfig::default().max_message_size(Some(MAX_LINK_FRAME)).max_frame_size(Some(MAX_LINK_FRAME)) }

/// Dials `ws://` / `wss://` (rustls, explicit ring provider), through an HTTP
/// CONNECT proxy when asked.
pub struct WsDriver {
    config: WsClientConfig,
}

impl WsDriver {
    pub fn new(config: WsClientConfig) -> Self { Self { config } }

    pub fn config(&self) -> &WsClientConfig { &self.config }

    async fn dial_inner(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let mut req = t.url.as_str().into_client_request().map_err(|e| LinkError::Dial(format!("bad url: {e}")))?;
        let uri = req.uri().clone();
        let secure = match uri.scheme_str() {
            Some("wss") => true,
            Some("ws") => false,
            s => return Err(LinkError::Dial(format!("unsupported scheme {s:?} (want ws:// or wss://)"))),
        };
        let host = uri.host().ok_or_else(|| LinkError::Dial("url has no host".into()))?.trim_start_matches('[').trim_end_matches(']').to_string();
        let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
        let shown = format!("{}://{}{}", if secure { "wss" } else { "ws" }, uri.authority().map(|a| a.as_str().rsplit('@').next().unwrap_or_default()).unwrap_or_default(), uri.path());

        let via = proxy::resolve(t.proxy.as_deref(), &host);
        let describe = match &via {
            Some(p) => format!("ws {shown} via {}", proxy::display(p)),
            None => format!("ws {shown}"),
        };
        let tcp = match &via {
            Some(p) => proxy::connect(p, &host, port, proxy::CONNECT_TIMEOUT).await?,
            None => TcpStream::connect((host.as_str(), port)).await.map_err(|e| LinkError::Dial(format!("connect {host}:{port}: {e}")))?,
        };
        let _ = tcp.set_nodelay(true);

        let h = req.headers_mut();
        let ua = if self.config.user_agent.is_empty() { DEFAULT_USER_AGENT } else { self.config.user_agent.as_str() };
        h.insert(header::USER_AGENT, HeaderValue::from_str(ua).map_err(|_| LinkError::Dial("bad user agent".into()))?);
        if let Some(tok) = &t.token {
            let mut v = HeaderValue::from_str(&format!("Bearer {tok}")).map_err(|_| LinkError::Auth("token is not a valid header value".into()))?;
            v.set_sensitive(true);
            h.insert(header::AUTHORIZATION, v);
        }

        let conn = if secure {
            let cfg = tls::client_config(&self.config.roots, t.pin.as_deref())?;
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| LinkError::Tls(format!("server name {host:?}: {e}")))?;
            let stream = TlsConnector::from(cfg).connect(name, tcp).await.map_err(|e| LinkError::Tls(e.to_string()))?;
            let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(ws_config())).await.map_err(upgrade_err)?;
            spawn_conn(ws, describe, None)
        } else {
            let (ws, _) = tokio_tungstenite::client_async_with_config(req, tcp, Some(ws_config())).await.map_err(upgrade_err)?;
            spawn_conn(ws, describe, None)
        };
        tracing::debug!(link = %conn.describe, "ws link up");
        Ok(conn)
    }
}

fn upgrade_err(e: WsError) -> LinkError {
    match e {
        WsError::Http(resp) => {
            let s = resp.status();
            match s.as_u16() {
                401 | 403 => LinkError::Auth(format!("http {s}")),
                _ => LinkError::Dial(format!("http {s}")),
            }
        }
        WsError::Io(e) => LinkError::Dial(format!("upgrade: {e}")),
        e => LinkError::Protocol(format!("upgrade: {e}")),
    }
}

#[async_trait]
impl LinkDriver for WsDriver {
    fn name(&self) -> &str { "ws" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let ms = if t.connect_timeout_ms == 0 { DEFAULT_CONNECT_TIMEOUT_MS } else { t.connect_timeout_ms };
        match tokio::time::timeout(Duration::from_millis(ms), self.dial_inner(t)).await {
            Ok(r) => r,
            Err(_) => Err(LinkError::Dial(format!("timed out after {ms} ms"))),
        }
    }
}

/// Server TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerTls {
    Files { cert: PathBuf, key: PathBuf },
    /// rcgen, persisted `hub.crt`/`hub.key` (`0600`) in `dir`, stable fingerprint.
    SelfSigned { dir: PathBuf },
    /// `ws://`, loopback tests only.
    Plain,
}

/// One inbound link with what the upgrade request carried.
pub struct WsAccepted {
    pub conn: LinkConn,
    pub remote: String,
    /// The `Authorization: Bearer` token, if any. Early evidence only:
    /// `hello.token` (session layer) is authoritative.
    pub token: Option<String>,
}

impl std::fmt::Debug for WsAccepted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsAccepted").field("conn", &self.conn.describe).field("remote", &self.remote).field("token", &self.token.as_ref().map(|_| "<redacted>")).finish()
    }
}

/// Accepts ws links on `listen` (`wss://0.0.0.0:8443/bus`); wrong path → 404.
pub struct WsListener {
    url: String,
    fingerprint: Option<String>,
    rx: Mutex<mpsc::Receiver<WsAccepted>>,
    active: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

/// Holds one of a listener's [`MAX_CONNS`] slots until dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

impl WsListener {
    pub async fn bind(listen: &str, tls: ServerTls) -> Result<WsListener, LinkError> {
        let uri: http::Uri = listen.parse().map_err(|e| LinkError::Dial(format!("bad listen url {listen:?}: {e}")))?;
        let secure = match (uri.scheme_str(), &tls) {
            (Some("ws"), ServerTls::Plain) => false,
            (Some("wss"), ServerTls::Files { .. } | ServerTls::SelfSigned { .. }) => true,
            (s, _) => return Err(LinkError::Protocol(format!("listen scheme {s:?} does not match the TLS setting (ws:// = Plain, wss:// = Files/SelfSigned)"))),
        };
        let host = uri.host().ok_or_else(|| LinkError::Dial("listen url has no host".into()))?.trim_start_matches('[').trim_end_matches(']').to_string();
        let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
        let path = uri.path().to_string();
        let ip: Option<IpAddr> = host.parse().ok();
        if !(secure || host == "localhost" || ip.is_some_and(|ip| ip.is_loopback())) {
            return Err(LinkError::Protocol(format!("plain ws:// listens on loopback only, not {host}")));
        }
        let (server_cfg, fingerprint) = tls::server_config_for(&tls, ip)?;
        let l = TcpListener::bind((host.as_str(), port)).await.map_err(|e| LinkError::Dial(format!("bind {host}:{port}: {e}")))?;
        let local = l.local_addr().map_err(|e| LinkError::Dial(format!("local addr: {e}")))?;
        let url = format!("{}://{local}{path}", if secure { "wss" } else { "ws" });
        let (tx, rx) = mpsc::channel(LINK_CHANNEL);
        let active = Arc::new(AtomicUsize::new(0));
        let ctx = Arc::new(AcceptCtx { acceptor: server_cfg.map(TlsAcceptor::from), path, url: url.clone(), tx });
        let task = tokio::spawn(accept_loop(l, ctx, active.clone()));
        tracing::debug!(%url, "ws listener up");
        Ok(WsListener { url, fingerprint, rx: Mutex::new(rx), active, task })
    }

    /// The next inbound link, with the bearer token from the upgrade request.
    pub async fn accept_ws(&self) -> Result<WsAccepted, LinkError> { self.rx.lock().await.recv().await.ok_or_else(|| LinkError::Closed("listener closed".into())) }

    /// Connections holding a slot now (open links + handshakes in flight).
    pub fn active(&self) -> usize { self.active.load(Ordering::SeqCst) }
}

impl Drop for WsListener {
    fn drop(&mut self) { self.task.abort(); }
}

#[async_trait]
impl LinkListener for WsListener {
    async fn accept(&self) -> Result<(LinkConn, String), LinkError> {
        let a = self.accept_ws().await?;
        Ok((a.conn, a.remote))
    }

    fn local_url(&self) -> String { self.url.clone() }

    fn fingerprint(&self) -> Option<String> { self.fingerprint.clone() }
}

struct AcceptCtx {
    acceptor: Option<TlsAcceptor>,
    path: String,
    url: String,
    tx: mpsc::Sender<WsAccepted>,
}

async fn accept_loop(l: TcpListener, ctx: Arc<AcceptCtx>, active: Arc<AtomicUsize>) {
    loop {
        let (s, peer) = match l.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!(url = %ctx.url, "ws accept: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let over = active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS;
        let slot = Slot(active.clone());
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let _ = s.set_nodelay(true);
            match tokio::time::timeout(Duration::from_millis(HANDSHAKE_MS), handshake(s, peer, &ctx, over, slot)).await {
                Ok(Ok((conn, token))) => {
                    let a = WsAccepted { conn, remote: peer.to_string(), token };
                    tracing::debug!(link = %a.conn.describe, "ws link accepted");
                    let _ = ctx.tx.send(a).await;
                }
                Ok(Err(e)) => tracing::debug!(url = %ctx.url, %peer, "ws handshake refused: {e}"),
                Err(_) => tracing::debug!(url = %ctx.url, %peer, "ws handshake timed out"),
            }
        });
    }
}

async fn handshake(s: TcpStream, peer: SocketAddr, ctx: &AcceptCtx, over: bool, slot: Slot) -> Result<(LinkConn, Option<String>), String> {
    let describe = format!("ws {} from {peer}", ctx.url);
    match &ctx.acceptor {
        Some(acc) => {
            let tls = acc.accept(s).await.map_err(|e| format!("tls: {e}"))?;
            let (ws, token) = upgrade(tls, &ctx.path, over).await?;
            Ok((spawn_conn(ws, describe, Some(slot)), token))
        }
        None => {
            let (ws, token) = upgrade(s, &ctx.path, over).await?;
            Ok((spawn_conn(ws, describe, Some(slot)), token))
        }
    }
}

fn refusal(code: u16, text: &str) -> ErrorResponse {
    let mut r = ErrorResponse::new(Some(text.to_string()));
    *r.status_mut() = http::StatusCode::from_u16(code).unwrap_or(http::StatusCode::BAD_REQUEST);
    r
}

async fn upgrade<S>(s: S, path: &str, over: bool) -> Result<(WebSocketStream<S>, Option<String>), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut token = None;
    let cb = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if over {
            return Err(refusal(503, "too many connections"));
        }
        if req.uri().path() != path {
            return Err(refusal(404, "not found"));
        }
        token = bearer(req.headers());
        Ok(resp)
    };
    let ws = tokio_tungstenite::accept_hdr_async_with_config(s, cb, Some(ws_config())).await.map_err(|e| format!("upgrade: {e}"))?;
    Ok((ws, token))
}

fn bearer(h: &http::HeaderMap) -> Option<String> {
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, tok) = v.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !tok.trim().is_empty()).then(|| tok.trim().to_string())
}

type Sink<S> = futures::stream::SplitSink<WebSocketStream<S>, Message>;

/// Set the close reason once; the first caller also sends the close frame.
async fn close_with<S>(sink: &Mutex<Sink<S>>, closed: &watch::Sender<Option<String>>, code: CloseCode, reason: &str)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let first = closed.send_if_modified(|c| {
        if c.is_none() {
            *c = Some(reason.to_string());
            true
        } else {
            false
        }
    });
    if first {
        let _ = tokio::time::timeout(CLOSE_GRACE, async {
            let mut s = sink.lock().await;
            let _ = s.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
            let _ = s.close().await;
        })
        .await;
    }
}

fn mark(closed: &watch::Sender<Option<String>>, reason: String) {
    closed.send_if_modified(|c| {
        if c.is_none() {
            *c = Some(reason);
            true
        } else {
            false
        }
    });
}

/// Pump a websocket into a [`LinkConn`]: two tasks (reader, writer) that stop
/// together once `closed` is set.
fn spawn_conn<S>(ws: WebSocketStream<S>, describe: String, slot: Option<Slot>) -> LinkConn
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    let (in_tx, in_rx) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    let (closed_tx, closed_rx) = watch::channel::<Option<String>>(None);
    let closed_tx = Arc::new(closed_tx);
    let (sink, mut stream) = ws.split();
    let sink = Arc::new(Mutex::new(sink));
    let slot = Arc::new(slot);

    // writer: LinkConn.tx → binary messages
    {
        let (sink, closed, mut done, slot, describe) = (sink.clone(), closed_tx.clone(), closed_rx.clone(), slot.clone(), describe.clone());
        tokio::spawn(async move {
            let _slot = slot;
            loop {
                let next = tokio::select! {
                    b = out_rx.recv() => b,
                    _ = done.wait_for(Option::is_some) => break,
                };
                match next {
                    None => {
                        close_with(&sink, &closed, CloseCode::Normal, "closed").await;
                        break;
                    }
                    Some(b) if b.len() > MAX_LINK_FRAME => {
                        tracing::debug!(link = %describe, len = b.len(), "ws frame over MAX_LINK_FRAME; closing");
                        close_with(&sink, &closed, CloseCode::Size, "too_large").await;
                        break;
                    }
                    Some(b) => {
                        let sent = tokio::select! {
                            r = async { sink.lock().await.send(Message::Binary(b)).await } => r,
                            _ = done.wait_for(Option::is_some) => break,
                        };
                        if let Err(e) = sent {
                            mark(&closed, format!("io: {e}"));
                            break;
                        }
                    }
                }
            }
        });
    }

    // reader: binary messages → LinkConn.rx
    {
        let (closed, mut done, describe) = (closed_tx, closed_rx.clone(), describe.clone());
        tokio::spawn(async move {
            let _slot = slot;
            loop {
                let m = tokio::select! {
                    m = stream.next() => m,
                    _ = done.wait_for(Option::is_some) => break,
                };
                match m {
                    Some(Ok(Message::Binary(b))) => {
                        let ok = tokio::select! {
                            r = in_tx.send(b) => r.is_ok(),
                            _ = done.wait_for(Option::is_some) => break,
                        };
                        if !ok {
                            close_with(&sink, &closed, CloseCode::Normal, "closed").await;
                            break;
                        }
                    }
                    Some(Ok(Message::Text(_))) => {
                        close_with(&sink, &closed, CloseCode::Unsupported, "protocol").await;
                        break;
                    }
                    Some(Ok(Message::Close(f))) => {
                        let reason = f.map(|f| f.reason.to_string()).filter(|r| !r.is_empty()).unwrap_or_else(|| "peer closed".into());
                        mark(&closed, reason);
                        // Flush tungstenite's close reply.
                        let _ = tokio::time::timeout(CLOSE_GRACE, async { sink.lock().await.close().await }).await;
                        break;
                    }
                    Some(Ok(_)) => {} // ping/pong (tungstenite answers pings), raw frames
                    Some(Err(WsError::Capacity(e))) => {
                        tracing::debug!(link = %describe, "ws message over the limit: {e}");
                        close_with(&sink, &closed, CloseCode::Size, "too_large").await;
                        break;
                    }
                    Some(Err(WsError::ConnectionClosed | WsError::AlreadyClosed)) | None => {
                        mark(&closed, "eof".into());
                        break;
                    }
                    Some(Err(e)) => {
                        mark(&closed, format!("io: {e}"));
                        break;
                    }
                }
            }
            tracing::debug!(link = %describe, reason = ?*done.borrow(), "ws link closed");
        });
    }

    LinkConn { tx: out_tx, rx: in_rx, closed: closed_rx, describe }
}
