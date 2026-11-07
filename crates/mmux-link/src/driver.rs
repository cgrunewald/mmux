//! Link drivers (CONTRACTS §5.1). Frozen after f01.
//!
//! A driver moves opaque frames between two ends. It never sees resume,
//! signatures, rules or dedupe; the session layer (f13) does those above it.

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{mpsc, watch};

/// Max bytes per link frame, after session encoding.
pub const MAX_LINK_FRAME: usize = 1 << 20;
/// Capacity of [`LinkConn::tx`] / [`LinkConn::rx`].
pub const LINK_CHANNEL: usize = 64;
/// Default [`DialTarget::connect_timeout_ms`].
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;

/// One open link; frames are opaque bytes.
#[derive(Debug)]
pub struct LinkConn {
    /// Cap [`LINK_CHANNEL`]; send = queue a frame.
    pub tx: mpsc::Sender<Bytes>,
    /// `None` = closed.
    pub rx: mpsc::Receiver<Bytes>,
    /// `Some(reason)` once closed.
    pub closed: watch::Receiver<Option<String>>,
    /// `"ws wss://hub:8443/bus via proxy:3128"`; never tokens.
    pub describe: String,
}

/// Where to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialTarget {
    pub url: String,
    /// The peer's node name (hub).
    pub peer: String,
    /// Bearer token; never logged or put in `describe`.
    pub token: Option<String>,
    /// `"env"` = `$HTTPS_PROXY`, or `http://host:port`.
    pub proxy: Option<String>,
    /// `"sha256:<hex>"` of the hub's leaf cert.
    pub pin: Option<String>,
    pub connect_timeout_ms: u64,
}

impl Default for DialTarget {
    fn default() -> Self {
        Self { url: String::new(), peer: String::new(), token: None, proxy: None, pin: None, connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS }
    }
}

impl DialTarget {
    pub fn new(url: impl Into<String>, peer: impl Into<String>) -> Self { Self { url: url.into(), peer: peer.into(), ..Default::default() } }
}

/// Dials links (`ws`, a stdio driver, the in-memory test driver).
#[async_trait]
pub trait LinkDriver: Send + Sync + 'static {
    /// `"ws"`, `"corp-proxy"`.
    fn name(&self) -> &str;
    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError>;
}

/// Accepts links (a hub in accept mode).
#[async_trait]
pub trait LinkListener: Send + Sync + 'static {
    /// The next inbound link and its remote address.
    async fn accept(&self) -> Result<(LinkConn, String), LinkError>;
    /// `"wss://127.0.0.1:54321/bus"`.
    fn local_url(&self) -> String;
    /// Hub cert pin `"sha256:<hex>"`.
    fn fingerprint(&self) -> Option<String>;
}

/// Link failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("dial: {0}")]
    Dial(String),
    #[error("tls: {0}")]
    Tls(String),
    #[error("proxy: {0}")]
    Proxy(String),
    #[error("auth: {0}")]
    Auth(String),
    #[error("closed: {0}")]
    Closed(String),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("frame too large: {0} bytes")]
    TooLarge(usize),
}

impl LinkError {
    /// A stand-in for seams not filled yet (`// stub: fNN`).
    pub fn not_implemented(bead: &str) -> Self { LinkError::Protocol(format!("not implemented ({bead})")) }

    /// Short code for `close{code}` and status lines: `dial`, `tls`, `proxy`, `auth`, …
    pub fn code(&self) -> &'static str {
        match self {
            LinkError::Dial(_) => "dial",
            LinkError::Tls(_) => "tls",
            LinkError::Proxy(_) => "proxy",
            LinkError::Auth(_) => "auth",
            LinkError::Closed(_) => "closed",
            LinkError::Protocol(_) => "protocol",
            LinkError::TooLarge(_) => "too_large",
        }
    }
}
