//! Content-addressed blobs on one machine (docs/apps.md §16, CONTRACTS §21): the bytes once
//! per machine, the refs per app. Time comes in as `now_ms` arguments (no clock reads).
//!
//! ```text
//!  <dir>/                         0700
//!    sha256/ab/<64 hex>           0600, the bytes; written only by Writer::finish (temp + rename)
//!    tmp/<ulid>                   0600, uploads and fetches in progress (gc drops stale ones)
//!    refs.redb                    "<app>/<hex>" → BlobRef JSON (size, type, labels, times)
//!
//!  Writer (put / fetch) ── write(chunk)* ── sha256 + size as the bytes go by (never all in memory)
//!     > max_bytes or > the app's quota ─► TooLarge / Quota (temp file removed)
//!     finish(meta, expect?) ─► expect ≠ hash ─► Corrupt (temp removed)
//!                           ─► usage(app) + size > quota (new ref only) ─► Quota
//!                           ─► rename temp → sha256/ab/<hex>; ref (app, hex) upserted
//!  open_blob(app, id) ─► the app holds a ref, else NotFound (another app's blob looks absent)
//!  gc(now, ttl_of) ─► unpinned refs not touched for ttl dropped; files no app refs deleted;
//!                     temp files older than TMP_STALE_MS deleted
//! ```
//!
//! One machine-wide lock (`BlobStore::lock`) orders the steps that create or delete files with
//! the ref table, so a gc never deletes a file a finishing put is about to ref. Every method
//! blocks (file IO, one fsync'd redb commit per write); async callers use `spawn_blocking`.
//! Blob bytes are never logged.

use std::{
    fs::File,
    io::{Read, Write},
    ops::Bound,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use redb::{ReadableDatabase, ReadableTable, TableDefinition, TableError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Blob ids: `sha256-<64 lowercase hex>`.
pub const ID_PREFIX: &str = "sha256-";
/// The ref table file.
pub const REFS_FILE: &str = "refs.redb";
/// Temp files older than this are leftovers of a crash (gc removes them).
pub const TMP_STALE_MS: u64 = 3_600_000;
/// Max `list` page.
pub const MAX_LIST: usize = 1000;
/// Max labels per ref, max label bytes.
pub const MAX_LABELS: usize = 32;
pub const MAX_LABEL: usize = 64;
/// Max `type` / `name` bytes.
pub const MAX_TYPE: usize = 128;
pub const MAX_NAME: usize = 256;

const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("blob_refs");

/// `sha256-<hex>` → `<hex>` when well formed (64 lowercase hex digits), else `None`.
pub fn parse_id(id: &str) -> Option<&str> {
    let hex = id.strip_prefix(ID_PREFIX)?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(hex)
}

/// `<hex>` → `sha256-<hex>`.
pub fn id_of(hex: &str) -> String { format!("{ID_PREFIX}{hex}") }

/// The id of `bytes` (tests, small puts).
pub fn id_for(bytes: &[u8]) -> String { id_of(&hex(&Sha256::digest(bytes))) }

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// A label: `[A-Za-z0-9._:-]{1,64}`.
pub fn valid_label(s: &str) -> bool { !s.is_empty() && s.len() <= MAX_LABEL && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':')) }

/// A MIME-ish type: printable ASCII, no spaces at the ends, ≤ [`MAX_TYPE`].
pub fn valid_type(s: &str) -> bool { !s.is_empty() && s.len() <= MAX_TYPE && s.bytes().all(|b| b.is_ascii_graphic() || b == b' ') && s.trim() == s }

/// One app's ref to one blob on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BlobRef {
    /// `sha256-<hex>`.
    pub id: String,
    pub size: u64,
    /// `image/png`, … (`application/octet-stream` when the writer gave none).
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Pin labels; any label = kept (never gc'd).
    pub labels: Vec<String>,
    pub created_ms: u64,
    /// Last put / fetch / unpin: the ttl counts from here.
    pub touched_ms: u64,
    /// The machine that wrote it first (as the writer said).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub origin: String,
    /// Fetched from another machine (a cached copy).
    pub cached: bool,
}

impl BlobRef {
    pub fn pinned(&self) -> bool { !self.labels.is_empty() }
}

/// What a writer says about the bytes it wrote.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PutMeta {
    pub type_: Option<String>,
    pub name: Option<String>,
    /// The machine that wrote the blob first (`""` = this one, the caller fills it).
    pub origin: String,
    /// A fetched copy (copy-on-read), not a put.
    pub cached: bool,
}

/// Per write: the largest blob and the app's quota on this machine (bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: u64,
    pub quota_bytes: u64,
}

/// A gc pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GcReport {
    /// Refs dropped (unpinned, past their ttl).
    pub refs: u64,
    /// Files deleted (no app refs them).
    pub files: u64,
    /// Bytes freed by those files.
    pub bytes: u64,
    /// Stale temp files deleted.
    pub tmp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BlobError {
    /// No such blob for this app (absent, or held only by another app).
    #[error("no blob {0}")]
    NotFound(String),
    /// More than `max_bytes` (reason `too_large`).
    #[error("blob is larger than {max} bytes")]
    TooLarge { max: u64 },
    /// The app's quota on this machine would be exceeded (reason `quota`).
    #[error("quota: {used} bytes used of {quota}; this blob needs {need} more")]
    Quota { used: u64, quota: u64, need: u64 },
    /// The bytes do not hash to the expected id (reason `verify_failed`).
    #[error("hash mismatch: expected {expected}, got {got}")]
    Corrupt { expected: String, got: String },
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("io: {0}")]
    Io(String),
    #[error("db: {0}")]
    Db(String),
}

fn io_err(e: impl std::fmt::Display) -> BlobError { BlobError::Io(e.to_string()) }
fn db_err(e: impl std::fmt::Display) -> BlobError { BlobError::Db(e.to_string()) }

fn private_dir(p: &Path) -> Result<(), BlobError> {
    std::fs::create_dir_all(p).map_err(io_err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    }
    Ok(())
}

fn private_file(p: &Path) -> Result<File, BlobError> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p).map_err(io_err)
}

fn key(app: &str, hex: &str) -> String { format!("{app}/{hex}") }

/// App names are path-free keys here (`[A-Za-z0-9._-]`, no leading dot).
pub fn valid_app(app: &str) -> bool { !app.is_empty() && app.len() <= 64 && !app.starts_with('.') && app.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) }

/// The blobs of one machine.
pub struct BlobStore {
    dir: PathBuf,
    db: redb::Database,
    /// Orders file creation / deletion with the ref table (module doc).
    lock: Mutex<()>,
}

impl BlobStore {
    /// Open (or create) the store in `dir` (`0700`).
    pub fn open(dir: &Path) -> Result<Arc<BlobStore>, BlobError> {
        private_dir(dir)?;
        private_dir(&dir.join("sha256"))?;
        private_dir(&dir.join("tmp"))?;
        let db = redb::Database::create(dir.join(REFS_FILE)).map_err(db_err)?;
        Ok(Arc::new(BlobStore { dir: dir.to_owned(), db, lock: Mutex::new(()) }))
    }

    pub fn dir(&self) -> &Path { &self.dir }

    /// Where the bytes of `<hex>` live (whether or not they do).
    pub fn path_of(&self, hex: &str) -> PathBuf { self.dir.join("sha256").join(&hex[..2]).join(hex) }

    fn read<T>(&self, empty: T, f: impl FnOnce(&redb::ReadOnlyTable<&str, &[u8]>) -> Result<T, BlobError>) -> Result<T, BlobError> {
        let r = self.db.begin_read().map_err(db_err)?;
        match r.open_table(REFS) {
            Ok(t) => f(&t),
            Err(TableError::TableDoesNotExist(_)) => Ok(empty),
            Err(e) => Err(db_err(e)),
        }
    }

    fn write<T>(&self, f: impl FnOnce(&mut redb::Table<&str, &[u8]>) -> Result<T, BlobError>) -> Result<T, BlobError> {
        let w = self.db.begin_write().map_err(db_err)?;
        let out = {
            let mut t = w.open_table(REFS).map_err(db_err)?;
            f(&mut t)
        };
        match out {
            Ok(v) => {
                w.commit().map_err(db_err)?;
                Ok(v)
            }
            Err(e) => {
                let _ = w.abort();
                Err(e)
            }
        }
    }

    fn decode(v: &[u8]) -> Result<BlobRef, BlobError> { serde_json::from_slice(v).map_err(db_err) }

    fn encode(r: &BlobRef) -> Vec<u8> { serde_json::to_vec(r).unwrap_or_default() }

    /// `app`'s ref to `id`, if it holds one (`None` for a malformed id too).
    pub fn stat(&self, app: &str, id: &str) -> Result<Option<BlobRef>, BlobError> {
        let Some(hex) = parse_id(id) else { return Ok(None) };
        let k = key(app, hex);
        self.read(None, |t| match t.get(k.as_str()).map_err(db_err)? {
            Some(v) => Ok(Some(Self::decode(v.value())?)),
            None => Ok(None),
        })
    }

    /// Bytes `app` refs on this machine (its quota use).
    pub fn usage(&self, app: &str) -> Result<u64, BlobError> { Ok(self.refs_of(app)?.iter().map(|r| r.size).sum()) }

    fn refs_of(&self, app: &str) -> Result<Vec<BlobRef>, BlobError> {
        let prefix = format!("{app}/");
        self.read(Vec::new(), |t| {
            let mut out = Vec::new();
            for item in t.range((Bound::Included(prefix.as_str()), Bound::<&str>::Unbounded)).map_err(db_err)? {
                let (k, v) = item.map_err(db_err)?;
                if !k.value().starts_with(&prefix) {
                    break;
                }
                out.push(Self::decode(v.value())?);
            }
            Ok(out)
        })
    }

    /// Every app that refs `<hex>` here.
    pub fn apps_holding(&self, hex: &str) -> Result<Vec<String>, BlobError> {
        let suffix = format!("/{hex}");
        self.read(Vec::new(), |t| {
            let mut out = Vec::new();
            for item in t.iter().map_err(db_err)? {
                let (k, _) = item.map_err(db_err)?;
                if let Some(app) = k.value().strip_suffix(&suffix) {
                    out.push(app.to_owned());
                }
            }
            Ok(out)
        })
    }

    /// `app`'s refs in id order, optionally only those pinned with `label`, after `after`.
    pub fn list(&self, app: &str, label: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<BlobRef>, BlobError> {
        let limit = limit.clamp(1, MAX_LIST);
        let mut all = self.refs_of(app)?;
        all.retain(|r| label.is_none_or(|l| r.labels.iter().any(|x| x == l)) && after.is_none_or(|a| r.id.as_str() > a));
        all.truncate(limit);
        Ok(all)
    }

    /// A writer for a new blob of `app` (temp file in `tmp/`).
    pub fn writer(self: &Arc<Self>, app: &str, limits: Limits) -> Result<Writer, BlobError> {
        if !valid_app(app) {
            return Err(BlobError::Invalid(format!("bad app name {app:?}")));
        }
        let tmp = self.dir.join("tmp").join(ulid::Ulid::new().to_string().to_lowercase());
        let file = private_file(&tmp)?;
        Ok(Writer { store: self.clone(), app: app.to_owned(), limits, tmp: Some(tmp), file: Some(file), hasher: Sha256::new(), size: 0 })
    }

    /// The bytes of `app`'s blob `id`, opened for reading, with its ref.
    pub fn open_blob(&self, app: &str, id: &str) -> Result<(File, BlobRef), BlobError> {
        let r = self.stat(app, id)?.ok_or_else(|| BlobError::NotFound(id.to_owned()))?;
        let hex = parse_id(id).ok_or_else(|| BlobError::NotFound(id.to_owned()))?;
        match File::open(self.path_of(hex)) {
            Ok(f) => Ok((f, r)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(BlobError::NotFound(id.to_owned())),
            Err(e) => Err(io_err(e)),
        }
    }

    /// Re-hash `<hex>`'s file: `Ok(true)` = intact, `Ok(false)` = corrupt or missing.
    pub fn verify(&self, hex: &str) -> Result<bool, BlobError> {
        let mut f = match File::open(self.path_of(hex)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io_err(e)),
        };
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f.read(&mut buf).map_err(io_err)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex_eq(&h.finalize(), hex))
    }

    /// A copy found corrupt: delete the file and every app's ref to it (the next get fetches again).
    pub fn evict(&self, hex: &str) -> Result<(), BlobError> {
        let _g = self.lock.lock().unwrap();
        let apps = self.apps_holding(hex)?;
        self.write(|t| {
            for a in &apps {
                t.remove(key(a, hex).as_str()).map_err(db_err)?;
            }
            Ok(())
        })?;
        let _ = std::fs::remove_file(self.path_of(hex));
        Ok(())
    }

    /// Pin `id` for `app` with `label` (kept until every label is unpinned).
    pub fn pin(&self, app: &str, id: &str, label: &str) -> Result<BlobRef, BlobError> {
        if !valid_label(label) {
            return Err(BlobError::Invalid(format!("bad label {label:?} (want [A-Za-z0-9._:-]{{1,{MAX_LABEL}}})")));
        }
        self.update(app, id, |r| {
            if !r.labels.iter().any(|l| l == label) {
                if r.labels.len() >= MAX_LABELS {
                    return Err(BlobError::Invalid(format!("{} labels already (max {MAX_LABELS})", r.labels.len())));
                }
                r.labels.push(label.to_owned());
                r.labels.sort();
            }
            Ok(())
        })
    }

    /// Drop `label` (`None`: every label); the ttl counts from now.
    pub fn unpin(&self, app: &str, id: &str, label: Option<&str>, now_ms: u64) -> Result<BlobRef, BlobError> {
        self.update(app, id, |r| {
            match label {
                Some(l) => r.labels.retain(|x| x != l),
                None => r.labels.clear(),
            }
            r.touched_ms = r.touched_ms.max(now_ms);
            Ok(())
        })
    }

    /// The ttl of `app`'s ref restarts now (a read on this machine).
    pub fn touch(&self, app: &str, id: &str, now_ms: u64) -> Result<BlobRef, BlobError> {
        self.update(app, id, |r| {
            r.touched_ms = r.touched_ms.max(now_ms);
            Ok(())
        })
    }

    fn update(&self, app: &str, id: &str, f: impl FnOnce(&mut BlobRef) -> Result<(), BlobError>) -> Result<BlobRef, BlobError> {
        let hex = parse_id(id).ok_or_else(|| BlobError::NotFound(id.to_owned()))?;
        let k = key(app, hex);
        self.write(|t| {
            let mut r = match t.get(k.as_str()).map_err(db_err)? {
                Some(v) => Self::decode(v.value())?,
                None => return Err(BlobError::NotFound(id.to_owned())),
            };
            f(&mut r)?;
            t.insert(k.as_str(), Self::encode(&r).as_slice()).map_err(db_err)?;
            Ok(r)
        })
    }

    /// Drop `app`'s ref (the file goes at the next gc when nobody else refs it).
    pub fn drop_ref(&self, app: &str, id: &str) -> Result<bool, BlobError> {
        let Some(hex) = parse_id(id) else { return Ok(false) };
        let k = key(app, hex);
        self.write(|t| Ok(t.remove(k.as_str()).map_err(db_err)?.is_some()))
    }

    /// Every ref of `app` (the app was removed); files go at the next gc.
    pub fn purge_app(&self, app: &str) -> Result<u64, BlobError> {
        let refs = self.refs_of(app)?;
        self.write(|t| {
            for r in &refs {
                if let Some(hex) = parse_id(&r.id) {
                    t.remove(key(app, hex).as_str()).map_err(db_err)?;
                }
            }
            Ok(refs.len() as u64)
        })
    }

    /// One gc pass: drop each unpinned ref untouched for its app's ttl (`ttl_of(app)`, ms), then
    /// delete files no app refs, then temp files older than [`TMP_STALE_MS`].
    pub fn gc(&self, now_ms: u64, mut ttl_of: impl FnMut(&str) -> u64) -> Result<GcReport, BlobError> {
        let _g = self.lock.lock().unwrap();
        let mut rep = GcReport::default();
        // 1. refs past their ttl
        let mut live: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut expired: Vec<String> = Vec::new();
        self.read((), |t| {
            for item in t.iter().map_err(db_err)? {
                let (k, v) = item.map_err(db_err)?;
                let k = k.value().to_owned();
                let r = Self::decode(v.value())?;
                let (app, hex) = k.split_once('/').unwrap_or(("", ""));
                if !r.pinned() && now_ms.saturating_sub(r.touched_ms) >= ttl_of(app) {
                    expired.push(k.clone());
                } else {
                    live.insert(hex.to_owned());
                }
            }
            Ok(())
        })?;
        if !expired.is_empty() {
            self.write(|t| {
                for k in &expired {
                    t.remove(k.as_str()).map_err(db_err)?;
                }
                Ok(())
            })?;
            rep.refs = expired.len() as u64;
        }
        // 2. files nobody refs
        let root = self.dir.join("sha256");
        for sub in std::fs::read_dir(&root).map_err(io_err)?.flatten() {
            let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                if live.contains(&name) {
                    continue;
                }
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(f.path()).is_ok() {
                    rep.files += 1;
                    rep.bytes += len;
                }
            }
            let _ = std::fs::remove_dir(sub.path()); // only when empty
        }
        // 3. stale temp files (a crash mid-put / mid-fetch)
        let now = std::time::SystemTime::now();
        for f in std::fs::read_dir(self.dir.join("tmp")).map_err(io_err)?.flatten() {
            let old = f.metadata().and_then(|m| m.modified()).ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age.as_millis() as u64 >= TMP_STALE_MS);
            if old && std::fs::remove_file(f.path()).is_ok() {
                rep.tmp += 1;
            }
        }
        Ok(rep)
    }
}

fn hex_eq(digest: &[u8], hex_s: &str) -> bool { hex(digest) == hex_s }

/// A blob being written: hashed and counted as it goes (module doc).
pub struct Writer {
    store: Arc<BlobStore>,
    app: String,
    limits: Limits,
    tmp: Option<PathBuf>,
    file: Option<File>,
    hasher: Sha256,
    size: u64,
}

impl Writer {
    /// Bytes so far.
    pub fn size(&self) -> u64 { self.size }

    /// Append `b`. Over `max_bytes` or the whole quota → an error (the writer is then useless).
    pub fn write(&mut self, b: &[u8]) -> Result<(), BlobError> {
        let size = self.size + b.len() as u64;
        if size > self.limits.max_bytes {
            self.discard();
            return Err(BlobError::TooLarge { max: self.limits.max_bytes });
        }
        if size > self.limits.quota_bytes {
            self.discard();
            return Err(BlobError::Quota { used: 0, quota: self.limits.quota_bytes, need: size });
        }
        let f = self.file.as_mut().ok_or_else(|| BlobError::Io("writer already failed".into()))?;
        if let Err(e) = f.write_all(b) {
            self.discard();
            return Err(io_err(e));
        }
        self.hasher.update(b);
        self.size = size;
        Ok(())
    }

    /// Verify (`expect`: the hex the bytes must hash to), check the quota, move the bytes into
    /// place and upsert the app's ref. `now_ms`: created / touched.
    pub fn finish(mut self, meta: PutMeta, expect: Option<&str>, now_ms: u64) -> Result<BlobRef, BlobError> {
        let mut file = self.file.take().ok_or_else(|| BlobError::Io("writer already failed".into()))?;
        file.flush().map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        drop(file);
        let got = hex(&std::mem::take(&mut self.hasher).finalize());
        if let Some(want) = expect {
            if want != got {
                self.discard();
                return Err(BlobError::Corrupt { expected: id_of(want), got: id_of(&got) });
            }
        }
        let id = id_of(&got);
        let type_ = meta.type_.filter(|t| valid_type(t)).unwrap_or_else(|| "application/octet-stream".to_owned());
        let name = meta.name.filter(|n| !n.is_empty()).map(|n| n.chars().take(MAX_NAME).collect::<String>());
        let store = self.store.clone();
        let _g = store.lock.lock().unwrap();
        let prev = store.stat(&self.app, &id)?;
        if prev.is_none() {
            let used = store.usage(&self.app)?;
            if used + self.size > self.limits.quota_bytes {
                self.discard();
                return Err(BlobError::Quota { used, quota: self.limits.quota_bytes, need: self.size });
            }
        }
        let dest = store.path_of(&got);
        if let Some(parent) = dest.parent() {
            private_dir(parent)?;
        }
        let tmp = self.tmp.take().ok_or_else(|| BlobError::Io("writer already failed".into()))?;
        // the bytes we just hashed replace whatever was there (a corrupt copy included)
        std::fs::rename(&tmp, &dest).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io_err(e)
        })?;
        let r = match prev {
            Some(mut p) => {
                p.touched_ms = p.touched_ms.max(now_ms);
                p.cached = p.cached && meta.cached; // a put of a cached blob makes it this app's own
                if p.type_ == "application/octet-stream" {
                    p.type_ = type_;
                }
                if p.name.is_none() {
                    p.name = name;
                }
                p
            }
            None => BlobRef { id: id.clone(), size: self.size, type_, name, labels: Vec::new(), created_ms: now_ms, touched_ms: now_ms, origin: meta.origin, cached: meta.cached },
        };
        let k = key(&self.app, &got);
        store.write(|t| {
            t.insert(k.as_str(), BlobStore::encode(&r).as_slice()).map_err(db_err)?;
            Ok(())
        })?;
        Ok(r)
    }

    fn discard(&mut self) {
        self.file = None;
        if let Some(t) = self.tmp.take() {
            let _ = std::fs::remove_file(t);
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) { self.discard(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: Limits = Limits { max_bytes: 1 << 30, quota_bytes: 1 << 30 };

    fn put(s: &Arc<BlobStore>, app: &str, bytes: &[u8], limits: Limits, now: u64) -> Result<BlobRef, BlobError> {
        let mut w = s.writer(app, limits)?;
        for c in bytes.chunks(7) {
            w.write(c)?;
        }
        w.finish(PutMeta { type_: Some("image/png".into()), name: Some("a.png".into()), origin: "atlas".into(), cached: false }, None, now)
    }

    fn read_all(s: &BlobStore, app: &str, id: &str) -> Vec<u8> {
        let (mut f, _) = s.open_blob(app, id).unwrap();
        let mut v = Vec::new();
        f.read_to_end(&mut v).unwrap();
        v
    }

    fn tmp_files(s: &BlobStore) -> usize { std::fs::read_dir(s.dir().join("tmp")).unwrap().count() }

    #[test]
    fn ids() {
        let id = id_for(b"hello");
        assert_eq!(id, "sha256-2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        assert_eq!(parse_id(&id), Some(&id[7..]));
        for bad in ["", "sha256-", "sha256-abc", "md5-2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", "sha256-2CF24DBA5FB0A30E26E83B2AC5B9E29E1B161E5C1FA7425E73043362938B9824", "sha256-../../../../etc/passwd0000000000000000000000000000000000000000000000"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn put_get_verify_modes_and_dedupe() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        let r = put(&s, "shots", b"png bytes", BIG, 10).unwrap();
        assert_eq!(r.id, id_for(b"png bytes"));
        assert_eq!((r.size, r.type_.as_str(), r.name.as_deref(), r.origin.as_str(), r.created_ms), (9, "image/png", Some("a.png"), "atlas", 10));
        assert_eq!(read_all(&s, "shots", &r.id), b"png bytes");
        let hex = parse_id(&r.id).unwrap();
        assert!(s.verify(hex).unwrap());
        assert_eq!(tmp_files(&s), 0, "temp file renamed into place");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&s.path_of(hex)), 0o600);
            assert_eq!(mode(s.path_of(hex).parent().unwrap()), 0o700);
            assert_eq!(mode(d.path()), 0o700);
        }
        // the same bytes from another app: one file, two refs
        let r2 = put(&s, "other", b"png bytes", BIG, 11).unwrap();
        assert_eq!(r2.id, r.id);
        assert_eq!(s.apps_holding(hex).unwrap(), vec!["other".to_owned(), "shots".to_owned()]);
        let files: usize = std::fs::read_dir(d.path().join("sha256")).unwrap().flatten().map(|e| std::fs::read_dir(e.path()).unwrap().count()).sum();
        assert_eq!(files, 1);
        // a re-put keeps created_ms, refreshes touched_ms
        let again = put(&s, "shots", b"png bytes", BIG, 50).unwrap();
        assert_eq!((again.created_ms, again.touched_ms), (10, 50));
        // an expected hash that does not match: Corrupt, nothing kept
        let mut w = s.writer("shots", BIG).unwrap();
        w.write(b"evil").unwrap();
        let e = w.finish(PutMeta::default(), Some(hex), 60).unwrap_err();
        assert!(matches!(e, BlobError::Corrupt { .. }), "{e:?}");
        assert_eq!(tmp_files(&s), 0);
        assert_eq!(read_all(&s, "shots", &r.id), b"png bytes");
    }

    #[test]
    fn scoping_an_app_sees_only_its_refs() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        let r = put(&s, "a", b"secret of a", BIG, 1).unwrap();
        assert!(s.stat("b", &r.id).unwrap().is_none());
        assert!(matches!(s.open_blob("b", &r.id), Err(BlobError::NotFound(_))));
        assert!(matches!(s.pin("b", &r.id, "keep"), Err(BlobError::NotFound(_))));
        assert!(s.list("b", None, None, 100).unwrap().is_empty());
        assert_eq!(s.list("a", None, None, 100).unwrap().len(), 1);
        // a prefix of another app's name is not that app
        put(&s, "ab", b"x", BIG, 1).unwrap();
        assert_eq!(s.list("a", None, None, 100).unwrap().len(), 1);
        // malformed ids never touch the disk
        assert!(s.stat("a", "sha256-../../x").unwrap().is_none());
        assert!(matches!(s.writer("../a", BIG), Err(BlobError::Invalid(_))));
    }

    #[test]
    fn quota_and_max_size() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        let lim = Limits { max_bytes: 100, quota_bytes: 150 };
        put(&s, "a", &[1u8; 100], lim, 1).unwrap();
        // over max_bytes: refused while streaming
        let mut w = s.writer("a", lim).unwrap();
        assert!(matches!(w.write(&[0u8; 101]), Err(BlobError::TooLarge { max: 100 })));
        assert_eq!(tmp_files(&s), 0);
        // fits max_bytes, not the quota (100 used + 60 > 150)
        let e = put(&s, "a", &[2u8; 60], lim, 2).unwrap_err();
        assert_eq!(e, BlobError::Quota { used: 100, quota: 150, need: 60 });
        assert_eq!(tmp_files(&s), 0);
        // re-putting what it already holds costs nothing
        put(&s, "a", &[1u8; 100], lim, 3).unwrap();
        // another app has its own quota
        put(&s, "b", &[2u8; 60], lim, 4).unwrap();
        assert_eq!(s.usage("a").unwrap(), 100);
        assert_eq!(s.usage("b").unwrap(), 60);
    }

    #[test]
    fn gc_ttl_pins_and_shared_files() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        let ttl = |_: &str| 1_000;
        let a = put(&s, "a", b"one", BIG, 0).unwrap();
        let b = put(&s, "a", b"two", BIG, 0).unwrap();
        put(&s, "b", b"two", BIG, 900).unwrap();
        s.pin("a", &a.id, "keep").unwrap();
        s.pin("a", &a.id, "feed").unwrap();
        assert_eq!(s.stat("a", &a.id).unwrap().unwrap().labels, vec!["feed".to_owned(), "keep".to_owned()]);
        assert_eq!(s.list("a", Some("keep"), None, 10).unwrap().len(), 1);
        // before the ttl: nothing goes
        assert_eq!(s.gc(999, ttl).unwrap(), GcReport::default());
        // a's "two" expires, b's "two" (touched at 900) does not: the file stays
        let rep = s.gc(1_000, ttl).unwrap();
        assert_eq!((rep.refs, rep.files), (1, 0));
        assert!(s.stat("a", &b.id).unwrap().is_none());
        assert!(s.verify(parse_id(&b.id).unwrap()).unwrap());
        let rep = s.gc(1_900, ttl).unwrap();
        assert_eq!((rep.refs, rep.files, rep.bytes), (1, 1, 3));
        assert!(!s.path_of(parse_id(&b.id).unwrap()).exists());
        // pinned "one" survives any time; unpin one label: still pinned
        s.unpin("a", &a.id, Some("keep"), 5_000).unwrap();
        assert_eq!(s.gc(100_000, ttl).unwrap().refs, 0);
        // the last label: the ttl counts from the unpin
        s.unpin("a", &a.id, None, 100_000).unwrap();
        assert_eq!(s.gc(100_999, ttl).unwrap().refs, 0);
        assert_eq!(s.gc(101_000, ttl).unwrap(), GcReport { refs: 1, files: 1, bytes: 3, tmp: 0 });
        assert!(s.list("a", None, None, 10).unwrap().is_empty());
    }

    #[test]
    fn corrupt_copy_is_detected_and_evicted() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        let r = put(&s, "a", b"good bytes", BIG, 0).unwrap();
        let hex = parse_id(&r.id).unwrap().to_owned();
        std::fs::write(s.path_of(&hex), b"bad bytes!").unwrap();
        assert!(!s.verify(&hex).unwrap());
        s.evict(&hex).unwrap();
        assert!(s.stat("a", &r.id).unwrap().is_none());
        assert!(!s.path_of(&hex).exists());
        // a fresh put repairs it
        put(&s, "a", b"good bytes", BIG, 1).unwrap();
        assert!(s.verify(&hex).unwrap());
    }

    #[test]
    fn crash_leftovers_and_purge() {
        let d = tempfile::tempdir().unwrap();
        let s = BlobStore::open(d.path()).unwrap();
        // a writer dropped mid-way leaves nothing
        let mut w = s.writer("a", BIG).unwrap();
        w.write(b"half").unwrap();
        drop(w);
        assert_eq!(tmp_files(&s), 0);
        put(&s, "a", b"x", BIG, 0).unwrap();
        s.pin("a", &id_for(b"x"), "k").unwrap();
        assert_eq!(s.purge_app("a").unwrap(), 1);
        assert_eq!(s.gc(0, |_| u64::MAX).unwrap().files, 1);
    }
}
