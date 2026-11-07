//! Machine and fleet Ed25519 keys (CONTRACTS §9.1.3, §0 planner 7; bead f04).
//!
//! Signature strings are `"ed25519:<base64 std, no pad>"`; fingerprints are
//! `"sha256:<first 16 bytes hex>"` everywhere.

use std::path::Path;

use crate::error::{FleetError, Result};

/// Signature prefix.
pub const SIG_PREFIX: &str = "ed25519:";
/// Fingerprint prefix.
pub const FP_PREFIX: &str = "sha256:";

/// `sha256:<first 16 bytes of sha256(bytes), hex>`.
pub fn fingerprint(bytes: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, bytes);
    let hex: String = d.as_ref()[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{FP_PREFIX}{hex}")
}

/// An Ed25519 public key, base64 std no pad.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct PublicKey(pub String);

impl PublicKey {
    pub fn as_b64(&self) -> &str { &self.0 }

    /// Verify `sig` (`ed25519:<b64>`) over `msg`. Any malformed input → `BadSignature`.
    pub fn verify(&self, msg: &[u8], sig: &str) -> Result<()> {
        // stub: f04
        let _ = (msg, sig);
        Err(FleetError::NotImplemented("f04"))
    }

    /// `sha256:<first 16 bytes hex>` of the raw key bytes.
    pub fn fingerprint(&self) -> String {
        // stub: f04 (decode b64 first; f01 hashes the b64 text)
        fingerprint(self.0.as_bytes())
    }
}

/// This machine's signing key (`<state_dir>/fleet/machine.key`, pkcs8, `0600`).
pub struct MachineKey {
    pkcs8: Vec<u8>,
}

/// The fleet key on the control node (via `KeyProvider`).
pub struct FleetKey {
    pkcs8: Vec<u8>,
}

macro_rules! key_api {
    ($t:ident) => {
        impl $t {
            /// Load the pkcs8 file, or create it (`0600`, `O_EXCL`, parent `0700`).
            /// A group/world-readable existing key is an error.
            pub fn load_or_create(path: &Path) -> Result<Self> {
                // stub: f04
                let _ = path;
                Err(FleetError::NotImplemented("f04"))
            }

            /// A fresh key (not persisted).
            pub fn generate() -> Result<Self> {
                // stub: f04
                Err(FleetError::NotImplemented("f04"))
            }

            pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
                // stub: f04 (parse with ring)
                Ok(Self { pkcs8: pkcs8.to_vec() })
            }

            pub fn pkcs8(&self) -> &[u8] { &self.pkcs8 }

            pub fn public(&self) -> PublicKey {
                // stub: f04
                PublicKey::default()
            }

            /// `ed25519:<b64>` over `msg`.
            pub fn sign(&self, msg: &[u8]) -> String {
                // stub: f04
                let _ = msg;
                String::new()
            }
        }

        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                // never print key material
                f.debug_struct(stringify!($t)).field("public", &self.public()).finish_non_exhaustive()
            }
        }
    };
}

key_api!(MachineKey);
key_api!(FleetKey);
