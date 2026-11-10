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
    /// When it was authorized (unix ms; unknown for pins added before this was recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at_ms: Option<u64>,
    /// Its last QUIC connection to this daemon (unix ms, minute resolution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<u64>,
    /// How it was paired: "provision" (ssh) or "pair-token" (QR).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// `--pair-token`: a fresh one-time token (shown once; only its hash is stored).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PairTokenReport {
    /// 32 random bytes, base64url without padding.
    pub token: String,
    pub label: String,
    pub expires_ms: u64,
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
    /// `--revoke` by label: the fingerprints removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub revoked_fps: Vec<String>,
    /// `--pair-token`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_token: Option<PairTokenReport>,
    /// The host's Tailscale addresses now (IPv4 first), as `ip` (no port).
    pub tailnet: Vec<String>,
    /// Its MagicDNS name (no trailing dot), from `tailscale status --json` if that CLI is there.
    pub dns_name: Option<String>,
    /// Addresses the running daemon's QUIC listener is bound to (`ip:port`).
    pub bound: Vec<String>,
    /// `--list`.
    pub clients: Option<Vec<ProvisionClient>>,
    /// Why QUIC stays off or isn't listening yet (host opted out, daemon not running, …).
    pub note: Option<String>,
    /// mmuxd version.
    pub version: String,
}
