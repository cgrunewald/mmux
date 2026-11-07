//! Authenticated, resumable link sessions (CONTRACTS §5.2; bead f13).
//!
//! ```text
//!  dialer                              hub
//!  hello{node, fabric, session?, rx} ─►
//!                                   ◄─ welcome{session, resumed, rx, hub}
//!  proof{sig over transcript()}     ─►  Authenticator::verify
//!  data{seq, ack, b} ◄──────────────►  data   (replay seq > peer.rx on resume)
//! ```

use std::{sync::Arc, time::Duration};

use tokio::sync::{mpsc, watch};

pub use crate::stream::SessionStream;
use crate::driver::{DialTarget, LinkDriver, LinkError, LinkListener};

/// Replay buffer bytes per direction; writers block beyond it.
pub const MAX_UNACKED_BYTES: usize = 8 << 20;
/// Replay buffer frames per direction.
pub const MAX_UNACKED_FRAMES: usize = 8192;
/// How long the hub keeps a detached session.
pub const RESUME_WINDOW: Duration = Duration::from_secs(120);
/// Default heartbeat.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// Handshake deadline.
pub const HANDSHAKE: Duration = Duration::from_secs(10);
/// Standalone `ack` every this many frames …
pub const ACK_EVERY_FRAMES: u64 = 64;
/// … or after this long without outgoing data.
pub const ACK_IDLE: Duration = Duration::from_millis(200);

/// `"mmux-link-v1\0" + hub.nonce + dialer.nonce + node + "\0" + fabric + "\0" + session`. Real.
pub fn transcript(hub_nonce: &[u8; 32], dialer_nonce: &[u8; 32], node: &str, fabric: &str, session: &str) -> Vec<u8> {
    let mut t = Vec::with_capacity(13 + 64 + node.len() + fabric.len() + session.len() + 2);
    t.extend_from_slice(b"mmux-link-v1\0");
    t.extend_from_slice(hub_nonce);
    t.extend_from_slice(dialer_nonce);
    t.extend_from_slice(node.as_bytes());
    t.push(0);
    t.extend_from_slice(fabric.as_bytes());
    t.push(0);
    t.extend_from_slice(session.as_bytes());
    t
}

/// Signs the dialer's `proof` with its machine key.
pub trait Signer: Send + Sync {
    fn node(&self) -> String;
    /// `"ed25519:<b64>"`.
    fn sign(&self, transcript: &[u8]) -> String;
}

/// The hub's check of a dialer (roster key + optional bearer token).
pub trait Authenticator: Send + Sync {
    fn verify(&self, a: &AuthAttempt) -> Result<(), String>;
}

/// What the hub knows about a dialer at `proof` time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthAttempt {
    pub node: String,
    pub fabric: String,
    pub token: Option<String>,
    pub transcript: Vec<u8>,
    pub sig: String,
    pub remote: String,
}

/// The dialer's `hello` fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HelloSpec {
    pub node: String,
    pub fabric: String,
    pub token: Option<String>,
}

/// A new authenticated session on the hub.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accepted {
    pub node: String,
    pub fabric: String,
    pub session: String,
    pub remote: String,
}

/// Link state as seen by the dialer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinkState {
    #[default]
    Connecting,
    Up {
        since_ms: u64,
        rtt_ms: Option<u32>,
    },
    Down {
        reason: String,
        retry_in_ms: u64,
    },
    Closed,
}

/// Timers (test-shrinkable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOpts {
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub heartbeat: Duration,
    pub resume_window: Duration,
    pub handshake: Duration,
}

impl Default for SessionOpts {
    fn default() -> Self {
        Self { backoff_min: Duration::from_millis(250), backoff_max: Duration::from_secs(30), heartbeat: HEARTBEAT, resume_window: RESUME_WINDOW, handshake: HANDSHAKE }
    }
}

/// Control of a dialer session.
pub struct SessionHandle {
    state: watch::Receiver<LinkState>,
}

impl SessionHandle {
    pub fn state(&self) -> watch::Receiver<LinkState> { self.state.clone() }

    /// Close for good (`close{code:"bye"}`), no redial.
    pub fn close(&self) {
        // stub: f13
    }
}

/// The dialing side: redials and resumes; yields a new stream only when resume
/// is impossible (§5.2.4).
pub struct SessionClient;

impl SessionClient {
    pub fn start(driver: Arc<dyn LinkDriver>, target: DialTarget, hello: HelloSpec, signer: Arc<dyn Signer>) -> (mpsc::Receiver<SessionStream>, SessionHandle) {
        Self::start_with(driver, target, hello, signer, SessionOpts::default())
    }

    pub fn start_with(
        driver: Arc<dyn LinkDriver>,
        target: DialTarget,
        hello: HelloSpec,
        signer: Arc<dyn Signer>,
        opts: SessionOpts,
    ) -> (mpsc::Receiver<SessionStream>, SessionHandle) {
        // stub: f13 (no streams; state Closed)
        let _ = (driver, target, hello, signer, opts);
        let (_tx, rx) = mpsc::channel(1);
        let (_state_tx, state) = watch::channel(LinkState::Closed);
        (rx, SessionHandle { state })
    }
}

/// The hub side: authenticates dialers, keeps detached sessions for resume.
pub struct SessionServer {
    // stub: f13
    listener: Arc<dyn LinkListener>,
    auth: Arc<dyn Authenticator>,
    resume_window: Duration,
}

impl SessionServer {
    pub fn new(listener: Arc<dyn LinkListener>, auth: Arc<dyn Authenticator>, resume_window: Duration) -> Self { Self { listener, auth, resume_window } }

    /// The next **new** authenticated session (resumes re-bind inside).
    pub async fn accept(&self) -> Result<(Accepted, SessionStream), LinkError> {
        // stub: f13
        let _ = (&self.listener, &self.auth, self.resume_window);
        Err(LinkError::not_implemented("f13"))
    }

    pub fn local_url(&self) -> String { self.listener.local_url() }
}
