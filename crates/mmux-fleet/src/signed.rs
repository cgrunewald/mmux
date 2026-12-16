//! Signed docs with rollback protection, and the daemon's doc store
//! (CONTRACTS §9.1; bead f04).
//!
//! A doc body is `msgpack(named)` of a BTreeMap-only typed doc, so it is
//! canonical (encode → decode → encode is byte-identical). The fleet key signs
//! `msgpack([1, kind, version, issued_ms, sha256(body)])` (`kind` as its
//! string, the sha as 32 raw bytes, msgpack bin).
//!
//! [`DocStore`] holds the newest verified doc of each kind at
//! `<dir>/<kind>.signed` (`0600`, atomic: tmp + fsync + rename + fsync dir),
//! and the pinned fleet key at `<dir>/fleet.pub`. Docs are accepted only after
//! a fleet key is pinned ([`DocStore::pin`], at enrollment), only signed by
//! that key, and only when newer than the held version (or the same version
//! with the same body: idempotent). On open, stored docs are re-verified
//! against the stored pin; any that fail are ignored with a warning.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{de::DeserializeOwned, Serialize, Serializer};

use crate::{
    error::{FleetError, Result},
    keys::{FleetKey, PublicKey},
    types::{DocKind, SignedDoc},
};

/// File name of a stored doc: `<kind>.signed`.
pub fn doc_file(kind: DocKind) -> String { format!("{}.signed", kind.as_str()) }

/// File name of the pinned fleet public key (base64 text).
pub const PIN_FILE: &str = "fleet.pub";

/// msgpack(named) of a typed doc: the canonical body.
pub fn encode_body<T: Serialize>(doc: &T) -> Result<Vec<u8>> { rmp_serde::to_vec_named(doc).map_err(|e| FleetError::Encode(e.to_string())) }

/// Decode a body.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T> { rmp_serde::from_slice(body).map_err(|e| FleetError::Decode(e.to_string())) }

/// Lowercase hex sha256 of a body.
pub fn body_sha(body: &[u8]) -> String { sha256(body).iter().map(|b| format!("{b:02x}")).collect() }

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let d = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Serializes as msgpack `bin` (serde's bytes), not an array of ints.
pub(crate) struct Bin<'a>(pub &'a [u8]);

impl Serialize for Bin<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> { s.serialize_bytes(self.0) }
}

/// Bytes the fleet key signs: `msgpack([1, kind, version, issued_ms, sha256(body)])`.
pub fn signing_bytes(doc: &SignedDoc) -> Vec<u8> {
    let sha = sha256(&doc.body);
    // A tuple of a u8, a str, two u64s and bytes cannot fail to encode.
    rmp_serde::to_vec(&(1u8, doc.kind.as_str(), doc.version, doc.issued_ms, Bin(&sha))).unwrap_or_default()
}

/// Sign a typed doc with the fleet key.
pub fn sign_doc<T: Serialize>(kind: DocKind, version: u64, doc: &T, key: &FleetKey, now_ms: u64) -> Result<SignedDoc> {
    let mut d = SignedDoc { kind, version, issued_ms: now_ms, body: encode_body(doc)?, signer: key.public().fingerprint(), sig: String::new() };
    d.sig = key.sign(&signing_bytes(&d));
    Ok(d)
}

/// An unsigned stand-in doc (`sig = ""`). [`verify_doc`] and
/// [`DocStore::accept`] reject it (`Unsigned`); kept for tests of the
/// rejection and for tools that build a body before signing.
pub fn unsigned_doc<T: Serialize>(kind: DocKind, version: u64, doc: &T, now_ms: u64) -> Result<SignedDoc> {
    Ok(SignedDoc { kind, version, issued_ms: now_ms, body: encode_body(doc)?, signer: String::new(), sig: String::new() })
}

/// Check `doc.sig` against `key`: `Unsigned` when there is no signature,
/// `BadSignature` when it does not verify or `signer` names another key.
pub fn verify_sig(doc: &SignedDoc, key: &PublicKey) -> Result<()> {
    if doc.sig.is_empty() {
        return Err(FleetError::Unsigned);
    }
    if !doc.signer.is_empty() && doc.signer != key.fingerprint() {
        return Err(FleetError::BadSignature);
    }
    key.verify(&signing_bytes(doc), &doc.sig)
}

/// Verify with the pinned fleet key and decode the body.
pub fn verify_doc<T: DeserializeOwned>(doc: &SignedDoc, key: &PublicKey) -> Result<T> {
    verify_sig(doc, key)?;
    decode_body(&doc.body)
}

/// Outcome of [`DocStore::accept`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accepted {
    pub kind: DocKind,
    /// The version held after the call.
    pub version: u64,
    /// `false` = the same version and body were already held.
    pub changed: bool,
}

#[derive(Default)]
struct Held {
    docs: BTreeMap<DocKind, SignedDoc>,
    pinned: Option<PublicKey>,
}

/// The newest accepted doc of each kind, at `<dir>/<kind>.signed` (`0600`).
pub struct DocStore {
    dir: PathBuf,
    held: Mutex<Held>,
}

impl DocStore {
    /// Open `dir` (created `0700` if missing), load the pinned fleet key and
    /// the stored docs. Docs that are unreadable, of the wrong kind, or fail
    /// verification against the pin (or with no pin) are ignored with a warning.
    pub fn open(dir: &Path) -> Result<DocStore> {
        if !dir.exists() {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(dir)?;
        }
        let mut held = Held::default();
        let pin_path = dir.join(PIN_FILE);
        match std::fs::read_to_string(&pin_path) {
            Ok(text) => {
                let key = PublicKey(text.trim().to_owned());
                if key.raw().is_some() {
                    held.pinned = Some(key);
                } else {
                    tracing::warn!(path = %pin_path.display(), "ignoring unreadable fleet key pin");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(path = %pin_path.display(), error = %e, "ignoring unreadable fleet key pin"),
        }
        for kind in DocKind::ALL {
            let path = dir.join(doc_file(kind));
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let doc = match rmp_serde::from_slice::<SignedDoc>(&bytes) {
                Ok(doc) if doc.kind == kind => doc,
                _ => {
                    tracing::warn!(path = %path.display(), "ignoring unreadable fleet doc");
                    continue;
                }
            };
            let verified = match &held.pinned {
                Some(key) => verify_sig(&doc, key),
                None => Err(FleetError::Key("no fleet key pinned".into())),
            };
            match verified {
                Ok(()) => {
                    held.docs.insert(kind, doc);
                }
                Err(e) => tracing::warn!(path = %path.display(), error = %e, "ignoring fleet doc that fails verification"),
            }
        }
        Ok(DocStore { dir: dir.to_owned(), held: Mutex::new(held) })
    }

    pub fn dir(&self) -> &Path { &self.dir }

    /// Verify `doc` with `key` and store it if it is newer than the held one
    /// (equal version + same body = idempotent, `changed: false`; older or
    /// equal-but-different → [`FleetError::Stale`]). Written atomically.
    ///
    /// `key` must be the pinned fleet key ([`FleetError::FleetMismatch`]
    /// otherwise); with no pin yet → [`FleetError::Key`] (pin at enrollment
    /// first). Unsigned → [`FleetError::Unsigned`], a bad signature →
    /// [`FleetError::BadSignature`].
    pub fn accept(&self, doc: &SignedDoc, key: &PublicKey) -> Result<Accepted> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match &held.pinned {
            None => return Err(FleetError::Key("no fleet key pinned; enroll first".into())),
            Some(p) if p != key => return Err(FleetError::FleetMismatch),
            Some(_) => {}
        }
        verify_sig(doc, key)?;
        if let Some(cur) = held.docs.get(&doc.kind) {
            if doc.version < cur.version || (doc.version == cur.version && sha256(&doc.body) != sha256(&cur.body)) {
                return Err(FleetError::Stale { have: cur.version, got: doc.version });
            }
            if doc.version == cur.version {
                return Ok(Accepted { kind: doc.kind, version: cur.version, changed: false });
            }
        }
        let bytes = rmp_serde::to_vec_named(doc).map_err(|e| FleetError::Encode(e.to_string()))?;
        write_atomic(&self.dir, &doc_file(doc.kind), &bytes)?;
        held.docs.insert(doc.kind, doc.clone());
        Ok(Accepted { kind: doc.kind, version: doc.version, changed: true })
    }

    /// The held doc of `kind`, decoded.
    pub fn current<T: DeserializeOwned>(&self, kind: DocKind) -> Option<(u64, T)> {
        let doc = self.get(kind)?;
        decode_body(&doc.body).ok().map(|t| (doc.version, t))
    }

    /// The held doc of `kind`.
    pub fn get(&self, kind: DocKind) -> Option<SignedDoc> { self.held.lock().unwrap_or_else(|e| e.into_inner()).docs.get(&kind).cloned() }

    /// Held versions.
    pub fn versions(&self) -> BTreeMap<DocKind, u64> {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).docs.iter().map(|(k, d)| (*k, d.version)).collect()
    }

    /// Pin the fleet key (first time; persisted at `<dir>/fleet.pub`). The
    /// same key again is a no-op; a different key → [`FleetError::FleetMismatch`];
    /// a key that is not base64 of 32 bytes → [`FleetError::Key`].
    pub fn pin(&self, key: &PublicKey) -> Result<()> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match &held.pinned {
            Some(p) if p == key => Ok(()),
            Some(_) => Err(FleetError::FleetMismatch),
            None => {
                if key.raw().is_none() {
                    return Err(FleetError::Key("fleet key is not a base64 Ed25519 public key".into()));
                }
                write_atomic(&self.dir, PIN_FILE, key.as_b64().as_bytes())?;
                held.pinned = Some(key.clone());
                Ok(())
            }
        }
    }

    pub fn pinned(&self) -> Option<PublicKey> { self.held.lock().unwrap_or_else(|e| e.into_inner()).pinned.clone() }

    /// Trust `key` instead of the pinned fleet key (`mmux fleet enroll
    /// --replace-key`, GH #6): when another key is pinned, every held doc is
    /// dropped (on disk and in memory) and `key` is pinned. Returns whether
    /// anything was dropped: `false` = no pin yet or the same key (a plain
    /// [`pin`](Self::pin)). A key that is not base64 of 32 bytes →
    /// [`FleetError::Key`] and nothing changes.
    ///
    /// Crash-safe order: the docs go first, then the pin is rewritten; a doc
    /// file left behind never verifies against the new pin at the next open.
    pub fn replace_pin(&self, key: &PublicKey) -> Result<bool> {
        if key.raw().is_none() {
            return Err(FleetError::Key("fleet key is not a base64 Ed25519 public key".into()));
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match &held.pinned {
            Some(p) if p == key => return Ok(false),
            None => {
                write_atomic(&self.dir, PIN_FILE, key.as_b64().as_bytes())?;
                held.pinned = Some(key.clone());
                return Ok(false);
            }
            Some(_) => {}
        }
        for kind in DocKind::ALL {
            match std::fs::remove_file(self.dir.join(doc_file(kind))) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            held.docs.remove(&kind);
        }
        write_atomic(&self.dir, PIN_FILE, key.as_b64().as_bytes())?;
        held.pinned = Some(key.clone());
        Ok(true)
    }
}

/// `<dir>/<name>` = `bytes`, `0600`: tmp + fsync + rename + fsync dir.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let res = (|| -> Result<()> {
        let mut f = o.open(&tmp)?;
        // A leftover tmp from another umask/owner keeps its mode on reopen.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}
