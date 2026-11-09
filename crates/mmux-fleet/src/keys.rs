//! Machine and fleet Ed25519 keys (CONTRACTS §9.1.3, §0 planner 7; bead f04).
//!
//! Signature strings are `"ed25519:<base64 std, no pad>"`; public keys are the
//! raw 32 bytes, base64 std no pad; fingerprints are
//! `"sha256:<first 16 bytes hex>"` of the raw key bytes, everywhere.
//!
//! Key files are pkcs8 (as ring generates them), created `0600` with an
//! exclusive create (never replacing an existing file), parent `0700`. An
//! existing key readable by group or others is refused, never silently used.

use std::path::Path;

use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine as _};
use ring::{
    rand::SystemRandom,
    signature::{self, Ed25519KeyPair, KeyPair},
};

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

/// An Ed25519 public key: the raw 32 bytes, base64 std no pad.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct PublicKey(pub String);

impl PublicKey {
    pub fn as_b64(&self) -> &str { &self.0 }

    /// The raw 32 key bytes, or `None` when the text is not base64 of 32 bytes.
    pub fn raw(&self) -> Option<[u8; 32]> { B64.decode(self.0.as_bytes()).ok()?.try_into().ok() }

    /// Verify `sig` (`ed25519:<b64>`) over `msg`. Any malformed key or
    /// signature (wrong prefix, bad base64, wrong length) → `BadSignature`;
    /// never panics.
    pub fn verify(&self, msg: &[u8], sig: &str) -> Result<()> {
        let raw = self.raw().ok_or(FleetError::BadSignature)?;
        let b64 = sig.strip_prefix(SIG_PREFIX).ok_or(FleetError::BadSignature)?;
        let sig = B64.decode(b64.as_bytes()).map_err(|_| FleetError::BadSignature)?;
        if sig.len() != 64 {
            return Err(FleetError::BadSignature);
        }
        signature::UnparsedPublicKey::new(&signature::ED25519, raw).verify(msg, &sig).map_err(|_| FleetError::BadSignature)
    }

    /// `sha256:<first 16 bytes hex>` of the raw key bytes. A key that does not
    /// decode is fingerprinted over its text (it can never verify anything).
    pub fn fingerprint(&self) -> String {
        match B64.decode(self.0.as_bytes()) {
            Ok(raw) => fingerprint(&raw),
            Err(_) => fingerprint(self.0.as_bytes()),
        }
    }
}

impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}

fn parse_pkcs8(pkcs8: &[u8]) -> Result<Ed25519KeyPair> {
    // v2 (ring's own, with the public key checked) first; v1 from other tools.
    Ed25519KeyPair::from_pkcs8(pkcs8)
        .or_else(|_| Ed25519KeyPair::from_pkcs8_maybe_unchecked(pkcs8))
        .map_err(|e| FleetError::Key(format!("not an Ed25519 pkcs8 key: {e}")))
}

fn generate_pkcs8() -> Result<Vec<u8>> {
    Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map(|d| d.as_ref().to_vec()).map_err(|e| FleetError::Key(format!("generate: {e}")))
}

/// Read an existing key file, refusing one that group or others can read.
fn read_key_file(path: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(FleetError::Key(format!("{} is not a regular file", path.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(FleetError::Key(format!("{} is accessible by group/others (mode {mode:04o}); expected 0600", path.display())));
        }
    }
    Ok(std::fs::read(path)?)
}

/// Create `path` holding `bytes`: `0600`, never replacing an existing file
/// (written to a private temp file, fsynced, then hard-linked into place,
/// which fails if `path` exists), parent created `0700`.
/// `Ok(false)` = `path` already existed (nothing written).
fn create_key_file(path: &Path, bytes: &[u8]) -> Result<bool> {
    use std::io::Write;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.exists() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(parent)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("key");
    // Unique per process and call: pid + a process-wide counter.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let written = (|| -> Result<bool> {
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.into()),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    let created = written?;
    if created {
        if let Ok(d) = std::fs::File::open(parent) {
            let _ = d.sync_all();
        }
    }
    Ok(created)
}

/// This machine's signing key (`<state_dir>/fleet/machine.key`, pkcs8, `0600`).
pub struct MachineKey {
    pkcs8: Vec<u8>,
    pair: Ed25519KeyPair,
}

/// The fleet key on the control node (via `KeyProvider`).
pub struct FleetKey {
    pkcs8: Vec<u8>,
    pair: Ed25519KeyPair,
}

macro_rules! key_api {
    ($t:ident) => {
        impl $t {
            /// Load the pkcs8 file, or create it (`0600`, exclusive create,
            /// parent `0700`). A group/world-readable existing key is an error.
            pub fn load_or_create(path: &Path) -> Result<Self> {
                match read_key_file(path) {
                    Ok(bytes) => return Self::from_pkcs8(&bytes),
                    Err(FleetError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                let pkcs8 = generate_pkcs8()?;
                if create_key_file(path, &pkcs8)? {
                    Self::from_pkcs8(&pkcs8)
                } else {
                    // Lost a race with another creator: use theirs (same checks).
                    Self::from_pkcs8(&read_key_file(path)?)
                }
            }

            /// A fresh key (not persisted).
            pub fn generate() -> Result<Self> { Self::from_pkcs8(&generate_pkcs8()?) }

            pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> { Ok(Self { pair: parse_pkcs8(pkcs8)?, pkcs8: pkcs8.to_vec() }) }

            pub fn pkcs8(&self) -> &[u8] { &self.pkcs8 }

            pub fn public(&self) -> PublicKey { PublicKey(B64.encode(self.pair.public_key().as_ref())) }

            /// `ed25519:<b64>` over `msg`. Deterministic (same key + msg = same sig).
            pub fn sign(&self, msg: &[u8]) -> String { format!("{SIG_PREFIX}{}", B64.encode(self.pair.sign(msg).as_ref())) }
        }

        impl Clone for $t {
            fn clone(&self) -> Self { Self::from_pkcs8(&self.pkcs8).expect("pkcs8 parsed once already") }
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
