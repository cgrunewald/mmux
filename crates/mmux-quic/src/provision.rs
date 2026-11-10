//! The answer of `mmuxd quic-provision` (one JSON line), shared by the daemon
//! that prints it and the client (mmux-core `connector::transport`) that runs it
//! over ssh to set up QUIC automatically, and by `mmux quic authorize|revoke|clients`.

use serde::{Deserialize, Serialize};

/// One pinned client certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionClient {
    /// `sha256:<hex>`.
    pub fingerprint: String,
    pub label: String,
}

/// What `mmuxd quic-provision` reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvisionReport {
    /// The daemon's certificate fingerprint (`sha256:<hex>`): the client pins it.
    pub fingerprint: String,
    /// daemon.toml `[quic] listen` after this run (None = QUIC off on the host).
    pub listen: Option<String>,
    /// Its UDP port.
    pub port: Option<u16>,
    /// The running daemon serves QUIC now.
    pub listening: bool,
    /// `--authorize`: true = newly pinned, false = already was.
    pub authorized: Option<bool>,
    /// `--revoke`: true = removed, false = was not pinned.
    pub revoked: Option<bool>,
    /// `--list`.
    pub clients: Option<Vec<ProvisionClient>>,
    /// Why QUIC stays off or isn't listening yet (host opted out, daemon not running, …).
    pub note: Option<String>,
    /// mmuxd version.
    pub version: String,
}
