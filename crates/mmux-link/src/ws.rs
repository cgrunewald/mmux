//! WebSocket client and server drivers (CONTRACTS §5.3; bead f14).

use std::path::PathBuf;

use async_trait::async_trait;

use crate::driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener};

/// Max concurrent connections per listener.
pub const MAX_CONNS: usize = 1024;
/// Upgrade handshake deadline.
pub const HANDSHAKE_MS: u64 = 15_000;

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

/// Dials `ws://` / `wss://` (rustls, explicit ring provider), through an HTTP
/// CONNECT proxy when asked.
pub struct WsDriver {
    // stub: f14
    config: WsClientConfig,
}

impl WsDriver {
    pub fn new(config: WsClientConfig) -> Self { Self { config } }

    pub fn config(&self) -> &WsClientConfig { &self.config }
}

#[async_trait]
impl LinkDriver for WsDriver {
    fn name(&self) -> &str { "ws" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        // stub: f14
        let _ = t;
        Err(LinkError::not_implemented("f14"))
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

/// Accepts ws links on `listen` (`wss://0.0.0.0:8443/bus`); wrong path → 404.
pub struct WsListener {
    // stub: f14
    url: String,
    fingerprint: Option<String>,
}

impl WsListener {
    pub async fn bind(listen: &str, tls: ServerTls) -> Result<WsListener, LinkError> {
        // stub: f14
        let _ = (listen, tls);
        Err(LinkError::not_implemented("f14"))
    }
}

#[async_trait]
impl LinkListener for WsListener {
    async fn accept(&self) -> Result<(LinkConn, String), LinkError> {
        // stub: f14
        Err(LinkError::not_implemented("f14"))
    }

    fn local_url(&self) -> String { self.url.clone() }

    fn fingerprint(&self) -> Option<String> { self.fingerprint.clone() }
}
