//! Endpoints: [`Listener`] (daemon) and [`connect`] (client), each yielding a
//! [`QuicStream`] = one bidirectional QUIC stream as a tokio byte stream.

use std::{
    io,
    net::{SocketAddr, UdpSocket},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use quinn::{
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
    Connection, Endpoint, IdleTimeout, RecvStream, SendStream, TransportConfig, VarInt,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{
    identity::{Fingerprint, Identity},
    verify::{ClientAuth, PinnedClients, PinnedServer},
    ALPN, DEFAULT_PORT, SERVER_NAME,
};

/// Keepalive PING interval: keeps NAT bindings open and notices a dead path.
pub const KEEPALIVE: Duration = Duration::from_secs(4);
/// No packets for this long = connection gone (then: reconnect + resume_seq).
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum QuicError {
    #[error("resolve {addr}: {err}")]
    Resolve { addr: String, err: io::Error },
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("{0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("server certificate fingerprint mismatch: pinned {pinned}, server presented {got} (re-pair: mmuxd quic-pair on the host)")]
    PinMismatch { pinned: Fingerprint, got: Fingerprint },
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    #[error("peer presented no certificate")]
    NoPeerCert,
}

impl QuicError {
    /// Authentication failures: reconnecting won't fix them (pairing will).
    pub fn is_auth(&self) -> bool {
        match self {
            QuicError::PinMismatch { .. } | QuicError::NoPeerCert => true,
            QuicError::Connection(e) => is_auth_message(&e.to_string()),
            _ => false,
        }
    }
}

/// Does an error text (e.g. a read error after the server refused our
/// certificate) describe a TLS authentication failure?
pub fn is_auth_message(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    s.contains("handshake failed") || s.contains("certificate") || s.contains("fingerprint mismatch") || s.contains("no application protocol")
}

fn transport(server: bool) -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(KEEPALIVE));
    t.max_idle_timeout(Some(IdleTimeout::try_from(IDLE_TIMEOUT).expect("idle timeout")));
    // Exactly one bidi stream per connection, opened by the client.
    t.max_concurrent_bidi_streams(VarInt::from_u32(if server { 1 } else { 0 }));
    t.max_concurrent_uni_streams(VarInt::from_u32(0));
    Arc::new(t)
}

fn no_suite<E: std::fmt::Display>(e: E) -> QuicError { QuicError::Tls(rustls::Error::General(e.to_string())) }

/// quinn server config: TLS 1.3, ALPN `mmux/1`, mandatory pinned client certs.
pub fn server_config(id: &Identity, auth: ClientAuth) -> Result<quinn::ServerConfig, QuicError> {
    let mut tls = rustls::ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(PinnedClients::new(auth))
        .with_single_cert(vec![id.cert.clone()], id.key_der())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.max_early_data_size = 0; // no 0-RTT: everything after the handshake is authenticated
    let mut c = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).map_err(no_suite)?));
    c.transport_config(transport(true));
    c.migration(true);
    Ok(c)
}

/// quinn client config pinning `pin`, presenting `id`.
pub fn client_config(id: &Identity, pin: Fingerprint) -> Result<(quinn::ClientConfig, Arc<PinnedServer>), QuicError> {
    let v = PinnedServer::new(pin);
    let mut tls = rustls::ClientConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(v.clone())
        .with_client_auth_cert(vec![id.cert.clone()], id.key_der())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut c = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).map_err(no_suite)?));
    c.transport_config(transport(false));
    Ok((c, v))
}

/// Bound server endpoint.
pub fn server_endpoint(addr: SocketAddr, id: &Identity, auth: ClientAuth) -> Result<Endpoint, QuicError> {
    Ok(Endpoint::server(server_config(id, auth)?, addr)?)
}

/// One mmux connection over QUIC: its single bidi stream.
pub struct QuicStream {
    send: SendStream,
    recv: RecvStream,
    conn: Connection,
    /// Client endpoint (owned so its socket lives as long as the stream).
    endpoint: Option<Endpoint>,
}

impl QuicStream {
    pub fn connection(&self) -> &Connection { &self.conn }

    pub fn remote_address(&self) -> SocketAddr { self.conn.remote_address() }

    /// Client only: move to a new UDP socket (new local address/port). The
    /// connection migrates; the stream continues.
    pub fn rebind(&self, socket: UdpSocket) -> io::Result<()> {
        match &self.endpoint {
            Some(e) => e.rebind(socket),
            None => Err(io::Error::new(io::ErrorKind::Unsupported, "rebind: server side")),
        }
    }

    /// Client endpoint (tests, diagnostics).
    pub fn endpoint(&self) -> Option<&Endpoint> { self.endpoint.as_ref() }
}

impl Drop for QuicStream {
    fn drop(&mut self) {
        // `close_reason` tells an idle timeout / peer close / migration failure apart.
        match self.conn.close_reason() {
            Some(r) => tracing::debug!(remote = %self.conn.remote_address(), reason = %r, client = self.endpoint.is_some(), "QUIC connection closed"),
            None => tracing::trace!(remote = %self.conn.remote_address(), client = self.endpoint.is_some(), "QUIC stream dropped"),
        }
        if self.endpoint.is_some() {
            // Client: tell the daemon right away instead of letting it idle out.
            self.conn.close(VarInt::from_u32(0), b"closed");
        }
    }
}

/// quinn's stream io errors say only "connection lost"; add why (e.g. the
/// daemon refused our certificate) so the connector can classify it.
fn explain<T>(conn: &Connection, p: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
    match p {
        Poll::Ready(Err(e)) => Poll::Ready(Err(match conn.close_reason() {
            Some(r) => io::Error::new(e.kind(), format!("{e}: {r}")),
            None => e,
        })),
        other => other,
    }
}

impl AsyncRead for QuicStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = &mut *self;
        explain(&me.conn, Pin::new(&mut me.recv).poll_read(cx, buf))
    }
}

impl AsyncWrite for QuicStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let me = &mut *self;
        explain(&me.conn, AsyncWrite::poll_write(Pin::new(&mut me.send), cx, buf))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = &mut *self;
        explain(&me.conn, Pin::new(&mut me.send).poll_flush(cx))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = &mut *self;
        explain(&me.conn, Pin::new(&mut me.send).poll_shutdown(cx))
    }
}

/// A handshaken, authenticated connection with its stream.
pub struct Accepted {
    pub stream: QuicStream,
    /// The client's (authorized) certificate fingerprint.
    pub peer: Fingerprint,
    pub remote: SocketAddr,
}

/// Daemon side.
pub struct Listener {
    pub endpoint: Endpoint,
}

impl Listener {
    pub fn bind(addr: SocketAddr, id: &Identity, auth: ClientAuth) -> Result<Self, QuicError> {
        Ok(Self { endpoint: server_endpoint(addr, id, auth)? })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> { self.endpoint.local_addr() }

    /// Next incoming connection attempt (`None` once the endpoint is closed).
    /// Finish it with [`Listener::handshake`], typically in its own task.
    pub async fn accept(&self) -> Option<quinn::Incoming> { self.endpoint.accept().await }

    /// TLS handshake (client cert checked against the pins), then wait for
    /// the client's bidi stream (it appears with the client's first bytes:
    /// the `hello` request).
    pub async fn handshake(incoming: quinn::Incoming, timeout: Duration) -> Result<Accepted, QuicError> {
        let remote = incoming.remote_address();
        let fut = async move {
            let conn = incoming.await?;
            let peer = peer_fingerprint(&conn).ok_or(QuicError::NoPeerCert)?;
            let (send, recv) = conn.accept_bi().await?;
            Ok::<_, QuicError>(Accepted { stream: QuicStream { send, recv, conn, endpoint: None }, peer, remote })
        };
        let r = tokio::time::timeout(timeout, fut).await.map_err(|_| QuicError::Timeout(timeout)).and_then(|r| r);
        match &r {
            Ok(a) => tracing::debug!(%remote, peer = %a.peer, "QUIC handshake ok"),
            Err(e) if e.is_auth() => tracing::warn!(%remote, err = %e, "QUIC handshake rejected (auth)"),
            Err(e) => tracing::debug!(%remote, err = %e, "QUIC handshake failed"),
        }
        r
    }

    pub fn close(&self) { self.endpoint.close(VarInt::from_u32(0), b"shutdown") }
}

/// The peer's end-entity certificate fingerprint.
pub fn peer_fingerprint(conn: &Connection) -> Option<Fingerprint> {
    let any = conn.peer_identity()?;
    let certs = any.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok()?;
    certs.first().map(|c| Fingerprint::of(c))
}

/// Client options.
#[derive(Debug, Clone)]
pub struct ClientOpts {
    pub identity: Identity,
    /// The daemon's certificate fingerprint (from `mmuxd quic-pair`).
    pub pin: Fingerprint,
    pub connect_timeout: Duration,
    /// Local address to bind (default: any, matching the target's family).
    pub bind: Option<SocketAddr>,
}

impl ClientOpts {
    pub fn new(identity: Identity, pin: Fingerprint) -> Self { Self { identity, pin, connect_timeout: Duration::from_secs(10), bind: None } }
}

/// `host:port`, `host` (default port), `[v6]:port`, `v6`.
pub fn with_default_port(addr: &str) -> String {
    let a = addr.trim();
    if a.starts_with('[') {
        return if a.contains("]:") { a.to_owned() } else { format!("{a}:{DEFAULT_PORT}") };
    }
    match a.matches(':').count() {
        0 => format!("{a}:{DEFAULT_PORT}"),
        1 => a.to_owned(),
        _ => format!("[{a}]:{DEFAULT_PORT}"), // bare IPv6
    }
}

/// Connect, authenticate both ways, open the stream.
pub async fn connect(addr: &str, opts: &ClientOpts) -> Result<QuicStream, QuicError> {
    let target = with_default_port(addr);
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host(&target)
        .await
        .map_err(|err| QuicError::Resolve { addr: target.clone(), err })?
        .collect();
    let remote = *resolved.first().ok_or_else(|| QuicError::Resolve {
        addr: target.clone(),
        err: io::Error::new(io::ErrorKind::NotFound, "no addresses"),
    })?;
    let bind = opts.bind.unwrap_or_else(|| if remote.is_ipv6() { "[::]:0".parse().unwrap() } else { "0.0.0.0:0".parse().unwrap() });
    let endpoint = Endpoint::client(bind)?;
    let (cfg, verifier) = client_config(&opts.identity, opts.pin)?;
    let t = opts.connect_timeout;
    let started = std::time::Instant::now();
    tracing::debug!(%remote, addr = %target, "QUIC connecting");
    let fut = async {
        let conn = endpoint.connect_with(cfg, remote, SERVER_NAME)?.await?;
        let (send, recv) = conn.open_bi().await?;
        Ok::<_, QuicError>((conn, send, recv))
    };
    let r = tokio::time::timeout(t, fut).await.map_err(|_| QuicError::Timeout(t)).and_then(|r| {
        r.map_err(|e| match verifier.mismatch.lock().unwrap().take() {
            Some(got) => QuicError::PinMismatch { pinned: opts.pin, got },
            None => e,
        })
    });
    let dur_ms = started.elapsed().as_millis() as u64;
    let (conn, send, recv) = match r {
        Ok(c) => c,
        Err(e) => {
            if e.is_auth() {
                tracing::warn!(%remote, err = %e, dur_ms, "QUIC connect rejected (auth / pin)");
            } else {
                tracing::debug!(%remote, err = %e, dur_ms, "QUIC connect failed");
            }
            return Err(e);
        }
    };
    tracing::debug!(%remote, dur_ms, "QUIC connected");
    Ok(QuicStream { send, recv, conn, endpoint: Some(endpoint) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port() {
        assert_eq!(with_default_port("atlas"), "atlas:7787");
        assert_eq!(with_default_port("atlas:9"), "atlas:9");
        assert_eq!(with_default_port("[::1]:9"), "[::1]:9");
        assert_eq!(with_default_port("[::1]"), "[::1]:7787");
        assert_eq!(with_default_port("fd7a::1"), "[fd7a::1]:7787");
        assert!(is_auth_message("aborted by peer: the cryptographic handshake failed: error 42"));
        assert!(!is_auth_message("timed out"));
    }
}
