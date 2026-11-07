//! Sealed secrets: ephemeral X25519 on both sides + HKDF-SHA256 (salt
//! `mmux-seal-v1`, info = aad) + ChaCha20-Poly1305 (CONTRACTS §8.3, §0 planner
//! 5; bead f26). aad = `"<app>/<node>/<name>"`.

use serde::{Deserialize, Serialize};

use crate::error::{FleetError, Result};

/// HKDF salt.
pub const SALT: &[u8] = b"mmux-seal-v1";

/// A sealed value: sender's ephemeral public key, nonce, ciphertext (base64).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sealed {
    pub epk: String,
    pub nonce: String,
    pub ct: String,
}

/// The requester's single-use private key. Consumed by [`open`].
pub struct EphemeralOpenKey {
    // stub: f26 (wrap ring::agreement::EphemeralPrivateKey)
    _private: (),
}

impl EphemeralOpenKey {
    /// A new key and its public half (base64) to send with the request.
    pub fn new() -> Result<(EphemeralOpenKey, String)> {
        // stub: f26
        Err(FleetError::NotImplemented("f26"))
    }
}

/// Seal `plaintext` to the requester's `recipient_epk`.
pub fn seal(recipient_epk: &str, aad: &[u8], plaintext: &[u8]) -> Result<Sealed> {
    // stub: f26
    let _ = (recipient_epk, aad, plaintext);
    Err(FleetError::NotImplemented("f26"))
}

/// Open with the single-use key.
pub fn open(key: EphemeralOpenKey, sealed: &Sealed, aad: &[u8]) -> Result<Vec<u8>> {
    // stub: f26
    let _ = (key, sealed, aad);
    Err(FleetError::NotImplemented("f26"))
}
