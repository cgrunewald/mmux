//! mmux-client: what a phone app needs to reach mmuxd and show a pane in a
//! Ghostty surface. Thin facade over mmux-core's [`HostConn`] (reconnect +
//! resume) and mmux-quic (pinned mTLS, migration). No renderer: the app's
//! Ghostty terminal consumes the bytes. Architecture and recipes: docs/mobile.md.
//!
//! ```text
//! QR ──► PairingPayload::parse ──► ClientIdentity (key on device) ──► pair_all: per host, QUIC + pair.claim
//!                                                     later: Connection::connect(HostEndpoint)
//!                                                                         │ sessions() / panes()
//!  Ghostty surface ◄── Snapshot{bytes,seq} · Data{bytes,seq} ◄── PaneStream = connection.attach(pane, cols, rows)
//!  Ghostty key encoder ──► stream.input(bytes)      surface grid ──► stream.resize(cols, rows)
//!  NWPathMonitor ──► connection.network_changed()   scenePhase ──► suspend() / resume()
//! ```
//!
//! Bindings for Swift/Kotlin: `crates/mmux-client-ffi` (UniFFI).
//!
//! [`HostConn`]: mmux_core::conn::HostConn

pub mod claim;
pub mod client;
pub mod identity;
pub mod pane;
pub mod transport;

pub use claim::Claimed;
pub use client::{pair_all, AgentSummary, ConnectOptions, Connection, ConnectionState, HostEvent, PaneInfo, PairResult, SessionInfo};
pub use identity::{ClientIdentity, FileKeyStore, KeyStore, MemoryKeyStore, StoredIdentity};
pub use mmux_proto::ids::{PaneId, SessionId};
pub use mmux_quic::{Fingerprint, HostEndpoint, PairHost, PairingError, PairingPayload};
pub use pane::{PaneEvent, PaneStream};

use mmux_core::{
    conn::ConnError,
    connector::{quic::AUTH, Failure},
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Pairing(#[from] PairingError),
    #[error("identity: {0}")]
    Identity(String),
    /// The host refused this phone (not authorized, or revoked) or presented
    /// another certificate than the pairing: pair again.
    #[error("not authorized: {0}")]
    Auth(String),
    /// Could not reach the host: no answer at any pairing address. For tailnet
    /// addresses the message asks "is Tailscale connected on this phone?".
    /// Distinct from [`Error::Auth`] (reached, but pin/authorization failed).
    #[error("unreachable: {0}")]
    Unreachable(String),
    /// The host refused the pairing token (invalid, expired, already used,
    /// or too many attempts): scan a fresh QR ("Regenerate" on the Mac).
    #[error("pairing refused: {0}")]
    Claim(String),
    /// The daemon answered with an error.
    #[error("{code}: {message}")]
    Rpc { code: String, message: String },
    #[error("connection closed: {0}")]
    Closed(String),
    #[error("timed out: {0}")]
    Timeout(String),
}

impl Error {
    pub(crate) fn from_failure(f: Failure) -> Self {
        let text = f.to_string();
        if f.stage == transport::STAGE_CLAIM {
            return Error::Claim(f.message);
        }
        if text.contains(AUTH) || mmux_quic::net::is_auth_message(&text) {
            Error::Auth(text)
        } else {
            Error::Unreachable(text)
        }
    }
}

impl From<ConnError> for Error {
    fn from(e: ConnError) -> Self {
        match e {
            ConnError::Rpc(r) | ConnError::Incompatible(r) => Error::Rpc { code: format!("{:?}", r.code), message: r.message },
            ConnError::Closed(s) if mmux_quic::net::is_auth_message(&s) => Error::Auth(s),
            ConnError::Closed(s) => Error::Closed(s),
            ConnError::Timeout(s) => Error::Timeout(s),
            ConnError::Proto(p) => Error::Closed(format!("protocol: {p}")),
        }
    }
}
