//! Signed docs with rollback protection, and the daemon's doc store
//! (CONTRACTS §9.1; bead f04).
//!
//! f01 ships a real [`DocStore`] that stores **without verifying** (so the
//! skeleton can push unsigned stand-in docs) plus the body codec; signing and
//! verification are f04's.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{de::DeserializeOwned, Serialize};

use crate::{
    error::{FleetError, Result},
    keys::{FleetKey, PublicKey},
    types::{DocKind, SignedDoc},
};

/// File name of a stored doc: `<kind>.signed`.
pub fn doc_file(kind: DocKind) -> String { format!("{}.signed", kind.as_str()) }

/// msgpack(named) of a typed doc: the canonical body.
pub fn encode_body<T: Serialize>(doc: &T) -> Result<Vec<u8>> { rmp_serde::to_vec_named(doc).map_err(|e| FleetError::Encode(e.to_string())) }

/// Decode a body.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T> { rmp_serde::from_slice(body).map_err(|e| FleetError::Decode(e.to_string())) }

/// Lowercase hex sha256 of a body.
pub fn body_sha(body: &[u8]) -> String { ring::digest::digest(&ring::digest::SHA256, body).as_ref().iter().map(|b| format!("{b:02x}")).collect() }

/// Bytes the fleet key signs: `msgpack([1, kind, version, issued_ms, sha256(body)])`.
pub fn signing_bytes(doc: &SignedDoc) -> Vec<u8> {
    // stub: f04
    let _ = doc;
    Vec::new()
}

/// Sign a typed doc with the fleet key.
pub fn sign_doc<T: Serialize>(kind: DocKind, version: u64, doc: &T, key: &FleetKey, now_ms: u64) -> Result<SignedDoc> {
    // stub: f04
    let _ = (kind, version, doc, key, now_ms);
    Err(FleetError::NotImplemented("f04"))
}

/// An unsigned stand-in doc (`sig = ""`), for the skeleton and tests until f04
/// verification is on. Real.
pub fn unsigned_doc<T: Serialize>(kind: DocKind, version: u64, doc: &T, now_ms: u64) -> Result<SignedDoc> {
    Ok(SignedDoc { kind, version, issued_ms: now_ms, body: encode_body(doc)?, signer: String::new(), sig: String::new() })
}

/// Verify with the pinned fleet key and decode the body.
pub fn verify_doc<T: DeserializeOwned>(doc: &SignedDoc, key: &PublicKey) -> Result<T> {
    // stub: f04
    let _ = (doc, key);
    Err(FleetError::NotImplemented("f04"))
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
    /// Open `dir` (created if missing) and load the stored docs. Unreadable
    /// files are ignored with a warning.
    pub fn open(dir: &Path) -> Result<DocStore> {
        std::fs::create_dir_all(dir)?;
        let mut held = Held::default();
        for kind in DocKind::ALL {
            let path = dir.join(doc_file(kind));
            let Ok(bytes) = std::fs::read(&path) else { continue };
            // stub: f04 (re-verify against the pinned key; load the pin)
            match rmp_serde::from_slice::<SignedDoc>(&bytes) {
                Ok(doc) if doc.kind == kind => {
                    held.docs.insert(kind, doc);
                }
                _ => tracing::warn!(path = %path.display(), "ignoring unreadable fleet doc"),
            }
        }
        Ok(DocStore { dir: dir.to_owned(), held: Mutex::new(held) })
    }

    pub fn dir(&self) -> &Path { &self.dir }

    /// Store `doc` if it is newer than the held one (equal version + same
    /// body = idempotent, `changed: false`; older or equal-but-different →
    /// [`FleetError::Stale`]). Written atomically.
    pub fn accept(&self, doc: &SignedDoc, key: &PublicKey) -> Result<Accepted> {
        // stub: f04 verify (signature with `key`, fsync file + dir)
        let _ = key;
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = held.docs.get(&doc.kind) {
            if doc.version < cur.version || (doc.version == cur.version && body_sha(&doc.body) != body_sha(&cur.body)) {
                return Err(FleetError::Stale { have: cur.version, got: doc.version });
            }
            if doc.version == cur.version {
                return Ok(Accepted { kind: doc.kind, version: cur.version, changed: false });
            }
        }
        let bytes = rmp_serde::to_vec_named(doc).map_err(|e| FleetError::Encode(e.to_string()))?;
        let path = self.dir.join(doc_file(doc.kind));
        let tmp = self.dir.join(format!(".{}.tmp", doc_file(doc.kind)));
        write_private(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path)?;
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

    /// Pin the fleet key (first time); a different key → [`FleetError::FleetMismatch`].
    pub fn pin(&self, key: &PublicKey) -> Result<()> {
        // stub: f04 (persist the pin)
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match &held.pinned {
            Some(p) if p != key => Err(FleetError::FleetMismatch),
            _ => {
                held.pinned = Some(key.clone());
                Ok(())
            }
        }
    }

    pub fn pinned(&self) -> Option<PublicKey> { self.held.lock().unwrap_or_else(|e| e.into_inner()).pinned.clone() }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    Ok(())
}
