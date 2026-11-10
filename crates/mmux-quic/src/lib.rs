//! mmux QUIC transport (design.html task H2, §7 Transport, §16 Security).
//!
//! ```text
//! client (mmux-core connector kind="quic")          mmuxd serve --quic <addr>
//!   client.cert.der (self-signed, pinned on daemon)    server.cert.der (self-signed, pinned on client)
//!   pins sha256(server cert) ──── QUIC / TLS 1.3 mTLS, ALPN "mmux/1" ────► authorized_clients (sha256 list)
//!   one bidirectional stream = the same length-prefixed MessagePack frames as the ssh bridge
//! ```
//!
//! - No CA, no hostname checks: each side pins the other's certificate
//!   fingerprint (`sha256:<hex>` of the DER cert). `mmuxd quic-pair` prints the
//!   daemon's pairing blob; `mmuxd quic-pair --authorize <client fp>` pins a
//!   client.
//! - The daemon re-reads `authorized_clients` on every handshake: pairing and
//!   revoking need no restart.
//! - Connection migration (client address change, NAT rebinding) is QUIC's:
//!   the server follows a validated new path; the stream continues.
//! - Plaintext never reaches the protocol: QUIC has no unencrypted mode, an
//!   unauthenticated datagram is dropped by the endpoint, and nothing listens
//!   on TCP.

pub mod identity;
pub mod net;
pub mod pairing;
pub mod provision;
pub mod qr; // phone pairing QR payload (docs/mobile.md)
pub mod tailnet;
pub mod verify;

pub use identity::{default_dir, AuthorizedClients, Fingerprint, Identity, ParseFingerprintError, PAIR_PREFIX};
pub use qr::{HostEndpoint, PairHost, PairingError, PairingPayload};
pub use net::{connect, server_endpoint, Accepted, ClientOpts, Listener, QuicError, QuicStream};
pub use quinn;
pub use provision::{PairTokenReport, ProvisionClient, ProvisionReport};
pub use verify::ClientAuth;

/// ALPN protocol id. A peer offering anything else fails the handshake.
pub const ALPN: &[u8] = b"mmux/1";
/// Default UDP port for `serve --quic` / connectors without a port.
pub const DEFAULT_PORT: u16 = 7787;
/// TLS server name (SNI). Not checked: the server is identified by its pin.
pub const SERVER_NAME: &str = "mmuxd";

/// rustls crypto provider used on both sides (ring).
pub fn provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> { std::sync::Arc::new(rustls::crypto::ring::default_provider()) }
