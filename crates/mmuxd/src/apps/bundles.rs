//! Bundles v2: a content-addressed chunk store and installed app versions
//! (CONTRACTS §9.7; bead f10). No 768 KiB cap: a bundle is any number of
//! ≤ [`CHUNK`] chunks, sent once, resumable.
//!
//! ```text
//!  <data_dir>/bundles/chunks/<sha[0..2]>/<sha>    0600, sha256 verified before it is written
//!  <data_dir>/apps/<app>/bundles/<tree8>/         materialized files (modes kept) + .mmux-bundle.json
//!  <data_dir>/apps/<app>/bundles/.staging-*       a commit in progress (removed at recovery)
//!  <data_dir>/apps/<app>/current ─► bundles/<tree8>   the active version (atomic symlink swap)
//!
//!  have{chunks} ─► missing        put{sha, bytes} ─► sha256 check ─► tmp + fsync + rename
//!  commit{app, version, files, tree}
//!     ─► names, paths, caps (too_large) ─► every chunk stored (else bundle_missing + list)
//!     ─► tree sha recomputed (else bundle_sha) ─► per-app lock ─► already there? done
//!     ─► .staging-<tree8>-<ulid>/ (chunks re-hashed while copied) ─► rename to <tree8>/ ─► GC
//!  activate{app, tree} ─► current.tmp-<ulid> symlink ─► rename over current
//!  GC: per app keep the KEEP_BUNDLES newest + the active one; chunks of dropped
//!      versions that no kept version uses are deleted; orphan chunks (never
//!      committed) after `orphan_grace`; then unreferenced chunks oldest first
//!      while the chunk dir is over `max_chunk_bytes`.
//!  mmux.bundle.<op> bus requests ─► BundleSink ─► control node only (else PermissionDenied)
//! ```
//!
//! Path rules are hooks.rs `safe_rel_path` (relative, `seg(/seg)*`, no empty /
//! `.` / `..` segment, no NUL, not the record file) with §9.7's limits (≤ 256 B,
//! depth ≤ 16), and the hooks.rs staging rules: files are created new, every
//! parent must resolve inside the staging dir, permission bits only.
//!
//! Recovery (stale staging dirs, tmp chunk / link files, a GC sweep) runs once
//! per store, on the first call, or when the daemon calls [`BundleStore::recover`]
//! at boot. [`BundleStore::open`] does no I/O. File contents are never logged.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::OpenOptions,
    io::{Read as _, Write as _},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use mmux_fleet::Roster;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{
        fleet_error, reason, topics, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundleHaveResult, BundleInfo, BundleListParams, BundleListResult, BundlePutParams,
        BundleRemoveParams, CHUNK, KEEP_BUNDLES,
    },
    methods::Empty,
    relay::BusMsg,
    value::{from_value, to_value, Value},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bus::BusSink;

/// Install record inside a materialized bundle dir.
pub const RECORD_FILE: &str = ".mmux-bundle.json";
/// The active-version symlink of an app: `<data_dir>/apps/<app>/current → bundles/<tree8>`.
pub const CURRENT_LINK: &str = "current";
/// Prefix of in-progress commit dirs under `<app>/bundles/`.
const STAGING_PREFIX: &str = ".staging-";
/// Infix of temporary files (chunks, the `current` link) before their rename.
const TMP_INFIX: &str = ".tmp-";

/// Max bundle path length in bytes (§9.7.2).
pub const MAX_PATH_LEN: usize = 256;
/// Max bundle path depth in segments (§9.7.2).
pub const MAX_PATH_DEPTH: usize = 16;
/// Max total bytes of one bundle (§9.7.2).
pub const MAX_BUNDLE_TOTAL: u64 = 512 * 1024 * 1024;
/// Max files in one bundle (§9.7.2).
pub const MAX_BUNDLE_FILES: usize = 10_000;
/// The chunk dir is trimmed to this many bytes (unreferenced chunks, oldest first).
pub const MAX_CHUNK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// An unreferenced chunk younger than this may belong to an install in
/// progress (a resumable push): GC keeps it unless the chunk dir is over its cap.
pub const ORPHAN_GRACE: Duration = Duration::from_secs(24 * 3600);

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn too_large(m: impl Into<String>) -> RpcError { fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, m) }

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// Lowercase hex sha256.
pub fn sha256_hex(bytes: &[u8]) -> String { hex(&Sha256::digest(bytes)) }

/// A chunk / tree sha: 64 lowercase hex chars.
pub fn sha_valid(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }

/// Tree sha (CONTRACTS §9.7.2): sha256 over the entries sorted by path, each
/// `path\0mode\0size\0chunk,chunk…\n` with `mode` and `size` in decimal.
/// f28 computes the same; keep the format byte for byte.
pub fn tree_sha(files: &[BundleEntry]) -> String {
    let mut sorted: Vec<&BundleEntry> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Sha256::new();
    for f in sorted {
        h.update(format!("{}\0{}\0{}\0{}\n", f.path, f.mode, f.size, f.chunks.join(",")).as_bytes());
    }
    hex(&h.finalize())
}

/// A bundle-relative path: `seg(/seg)*`, no empty / `.` / `..` segment, no
/// NUL, not the record file, ≤ [`MAX_PATH_LEN`] bytes, ≤ [`MAX_PATH_DEPTH`] segments.
pub fn path_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= MAX_PATH_LEN
        && !p.contains('\0')
        && p.split('/').count() <= MAX_PATH_DEPTH
        && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
        && p != RECORD_FILE
}

/// App name: `[a-z][a-z0-9-]{0,31}`.
fn app_ok(app: &str) -> bool { mmux_fleet::manifest::valid_name(app) }

fn tree8(tree: &str) -> &str { &tree[..tree.len().min(8)] }

fn unique() -> String { ulid::Ulid::new().to_string().to_lowercase() }

/// Write `bytes` to a fresh tmp file next to `path` (fsync), then rename it
/// over `path`. Two writers of the same content both succeed with one file.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}{TMP_INFIX}{}", unique()));
    let res = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// `.mmux-bundle.json`: the install record of a materialized version.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    app: String,
    version: String,
    tree: String,
    files: u32,
    bytes: u64,
    committed_ms: u64,
    /// The commit's entries: GC marks their chunks.
    entries: Vec<BundleEntry>,
}

impl Record {
    fn info(&self, active: Option<&str>) -> BundleInfo {
        BundleInfo { app: self.app.clone(), version: self.version.clone(), tree: self.tree.clone(), active: active == Some(self.tree.as_str()), files: self.files, bytes: self.bytes, committed_ms: self.committed_ms }
    }

    fn chunks(&self) -> impl Iterator<Item = &String> { self.entries.iter().flat_map(|e| e.chunks.iter()) }
}

/// Store limits (CONTRACTS §9.7); tests shrink them.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Max total bytes of one bundle.
    pub max_total: u64,
    /// Max files in one bundle.
    pub max_files: usize,
    /// The chunk dir is trimmed to this (unreferenced chunks only, oldest first).
    pub max_chunk_bytes: u64,
    /// Unreferenced, never-committed chunks younger than this are kept.
    pub orphan_grace: Duration,
    /// Versions kept per app besides the active one.
    pub keep: usize,
}

impl Default for Limits {
    fn default() -> Self { Limits { max_total: MAX_BUNDLE_TOTAL, max_files: MAX_BUNDLE_FILES, max_chunk_bytes: MAX_CHUNK_BYTES, orphan_grace: ORPHAN_GRACE, keep: KEEP_BUNDLES } }
}

struct Inner {
    data_dir: PathBuf,
    limits: Limits,
    recovered: AtomicBool,
    /// One commit / activate / remove per app at a time.
    app_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Commits (read) vs GC sweeps (write): a sweep never deletes a chunk a
    /// commit is reading.
    gc: RwLock<()>,
    /// Materializations done by this store (tests: one per tree).
    materialized: AtomicU64,
}

/// The bundle store under `<data_dir>`. Cheap to clone (shared state).
#[derive(Clone)]
pub struct BundleStore {
    inner: Arc<Inner>,
}

impl BundleStore {
    /// No I/O: directories appear on the first `put` / `commit`.
    pub fn open(data_dir: &Path) -> BundleStore { BundleStore::open_with(data_dir, Limits::default()) }

    /// [`BundleStore::open`] with other limits.
    pub fn open_with(data_dir: &Path, limits: Limits) -> BundleStore {
        BundleStore {
            inner: Arc::new(Inner {
                data_dir: data_dir.to_owned(),
                limits,
                recovered: AtomicBool::new(false),
                app_locks: Mutex::new(HashMap::new()),
                gc: RwLock::new(()),
                materialized: AtomicU64::new(0),
            }),
        }
    }

    fn data_dir(&self) -> &Path { &self.inner.data_dir }

    fn chunks_dir(&self) -> PathBuf { self.data_dir().join("bundles/chunks") }

    /// `<data_dir>/bundles/chunks/<sha[0..2]>/<sha>` (`sha` must be valid).
    pub fn chunk_path(&self, sha: &str) -> PathBuf { self.chunks_dir().join(&sha[..2]).join(sha) }

    fn app_dir(&self, app: &str) -> PathBuf { self.data_dir().join("apps").join(app) }

    fn versions_dir(&self, app: &str) -> PathBuf { self.app_dir(app).join("bundles") }

    /// `<data_dir>/apps/<app>/bundles/<tree8>`.
    pub fn bundle_dir(&self, app: &str, tree: &str) -> PathBuf { self.versions_dir(app).join(tree8(tree)) }

    /// Materializations this store has done (a re-commit of a present tree does none).
    pub fn materializations(&self) -> u64 { self.inner.materialized.load(Ordering::SeqCst) }

    fn app_lock(&self, app: &str) -> Arc<Mutex<()>> { self.inner.app_locks.lock().unwrap().entry(app.to_owned()).or_default().clone() }

    fn read_record(dir: &Path) -> Option<Record> { serde_json::from_slice(&std::fs::read(dir.join(RECORD_FILE)).ok()?).ok() }

    /// The active tree of `app` (`current` → `bundles/<tree8>` → its record).
    pub fn active(&self, app: &str) -> Option<String> {
        if !app_ok(app) {
            return None;
        }
        let target = std::fs::read_link(self.app_dir(app).join(CURRENT_LINK)).ok()?;
        let rec = Self::read_record(&self.app_dir(app).join(target))?;
        sha_valid(&rec.tree).then_some(rec.tree)
    }

    /// The active bundle dir of `app` (the resolved `<tree8>` dir, stable
    /// across a later activate).
    pub fn active_dir(&self, app: &str) -> Option<PathBuf> { self.active(app).map(|t| self.bundle_dir(app, &t)) }

    /// Committed versions of `app` (records), oldest first.
    fn versions(&self, app: &str) -> Vec<(PathBuf, Record)> {
        let Ok(dirs) = std::fs::read_dir(self.versions_dir(app)) else { return vec![] };
        let mut v: Vec<(PathBuf, Record)> = dirs
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| Self::read_record(&e.path()).filter(|r| r.app == app && sha_valid(&r.tree) && tree8(&r.tree) == e.file_name()).map(|r| (e.path(), r)))
            .collect();
        v.sort_by(|a, b| (a.1.committed_ms, &a.1.tree).cmp(&(b.1.committed_ms, &b.1.tree)));
        v
    }

    fn apps(&self) -> Vec<String> {
        std::fs::read_dir(self.data_dir().join("apps")).map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|a| app_ok(a)).collect()).unwrap_or_default()
    }

    // ------------------------------------------------------------------ methods

    /// `bundle.have{chunks}` → the ones not stored (in request order).
    pub fn have(&self, p: &BundleHaveParams) -> Result<BundleHaveResult, RpcError> {
        self.recover_once();
        if let Some(bad) = p.chunks.iter().find(|c| !sha_valid(c)) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad chunk sha {bad:?}")));
        }
        Ok(BundleHaveResult { missing: p.chunks.iter().filter(|c| !self.chunk_path(c).is_file()).cloned().collect() })
    }

    /// `bundle.put{sha, bytes}`: ≤ [`CHUNK`], sha256 verified before anything
    /// is written; tmp + fsync + rename; a stored chunk is a no-op.
    pub fn put(&self, p: &BundlePutParams) -> Result<(), RpcError> {
        let r = self.put_inner(p);
        match &r {
            Ok(()) => tracing::trace!(bytes = p.bytes.len(), "bundle chunk stored"),
            Err(e) => tracing::warn!(bytes = p.bytes.len(), err = %e, "bundle chunk put failed"),
        }
        r
    }

    fn put_inner(&self, p: &BundlePutParams) -> Result<(), RpcError> {
        self.recover_once();
        if !sha_valid(&p.sha) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad chunk sha {:?}", p.sha)));
        }
        if p.bytes.len() > CHUNK {
            return Err(too_large(format!("chunk is {} bytes (max {CHUNK})", p.bytes.len())));
        }
        if sha256_hex(&p.bytes) != p.sha {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, "chunk bytes do not match its sha256"));
        }
        let path = self.chunk_path(&p.sha);
        if path.is_file() {
            return Ok(());
        }
        let dir = path.parent().expect("chunk dir");
        crate::paths::ensure_private_dir(dir).map_err(|e| rpc(ErrorCode::Internal, format!("chunk dir: {e}")))?;
        write_atomic(&path, &p.bytes, 0o600).map_err(|e| rpc(ErrorCode::Internal, format!("chunk write: {e}")))
    }

    /// Checks that need no lock: names, caps, paths, every chunk stored, tree sha.
    fn check_commit(&self, p: &BundleCommitParams) -> Result<(), RpcError> {
        if !app_ok(&p.app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {:?}", p.app)));
        }
        if !sha_valid(&p.tree) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad tree sha {:?}", p.tree)));
        }
        let lim = &self.inner.limits;
        if p.files.len() > lim.max_files {
            return Err(too_large(format!("bundle has {} files (max {})", p.files.len(), lim.max_files)));
        }
        let total = p.files.iter().try_fold(0u64, |acc, f| acc.checked_add(f.size)).unwrap_or(u64::MAX);
        if total > lim.max_total {
            return Err(too_large(format!("bundle is {total} bytes (max {})", lim.max_total)));
        }
        let mut seen = BTreeSet::new();
        for f in &p.files {
            if !path_ok(&f.path) {
                return Err(rpc(ErrorCode::InvalidParams, format!("unsafe bundle path {:?}", f.path)));
            }
            if !seen.insert(f.path.as_str()) {
                return Err(rpc(ErrorCode::InvalidParams, format!("duplicate bundle path {:?}", f.path)));
            }
            if let Some(bad) = f.chunks.iter().find(|c| !sha_valid(c)) {
                return Err(rpc(ErrorCode::InvalidParams, format!("{}: bad chunk sha {bad:?}", f.path)));
            }
            if f.size > (f.chunks.len() as u64).saturating_mul(CHUNK as u64) {
                return Err(rpc(ErrorCode::InvalidParams, format!("{}: {} bytes do not fit {} chunk(s)", f.path, f.size, f.chunks.len())));
            }
        }
        let mut missing: Vec<&String> = Vec::new();
        let mut asked = BTreeSet::new();
        for c in p.files.iter().flat_map(|f| f.chunks.iter()) {
            if asked.insert(c) && !self.chunk_path(c).is_file() {
                missing.push(c);
            }
        }
        if !missing.is_empty() {
            let list: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
            let mut e = fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("{} chunk(s) missing: {}", list.len(), list.join(",")));
            if let Some(Value::Map(kv)) = e.data.as_mut() {
                kv.push((Value::from("missing"), Value::Array(list.iter().map(|s| Value::from(*s)).collect())));
            }
            return Err(e);
        }
        if tree_sha(&p.files) != p.tree {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, "tree sha does not match the files"));
        }
        Ok(())
    }

    /// `bundle.commit{app, version, files, tree}`: every chunk present, tree
    /// sha matches, then the files are materialized (staging dir + rename).
    /// A tree already committed is not materialized again.
    pub fn commit(&self, p: &BundleCommitParams) -> Result<BundleInfo, RpcError> {
        let t0 = std::time::Instant::now();
        let r = self.commit_inner(p);
        let dur_ms = t0.elapsed().as_millis() as u64;
        match &r {
            Ok(i) => tracing::info!(app = %p.app, version = %p.version, tree = tree8(&p.tree), files = i.files, bytes = i.bytes, dur_ms, "bundle committed"),
            Err(e) => tracing::warn!(app = %p.app, version = %p.version, tree = tree8(&p.tree), files = p.files.len(), err = %e, dur_ms, "bundle commit failed"),
        }
        r
    }

    fn commit_inner(&self, p: &BundleCommitParams) -> Result<BundleInfo, RpcError> {
        self.recover_once();
        self.check_commit(p)?;
        let info = {
            // lock order everywhere: gc, then the app
            let _gc = self.inner.gc.read().unwrap();
            let lock = self.app_lock(&p.app);
            let _app = lock.lock().unwrap();
            let dir = self.bundle_dir(&p.app, &p.tree);
            let active = self.active(&p.app);
            match Self::read_record(&dir) {
                Some(r) if r.tree == p.tree => return Ok(r.info(active.as_deref())),
                Some(r) => return Err(rpc(ErrorCode::Internal, format!("{}: version dir {} holds tree {}", p.app, tree8(&p.tree), r.tree))),
                None => {}
            }
            let newest = self.versions(&p.app).last().map_or(0, |(_, r)| r.committed_ms);
            let rec = Record {
                app: p.app.clone(),
                version: p.version.clone(),
                tree: p.tree.clone(),
                files: p.files.len() as u32,
                bytes: p.files.iter().map(|f| f.size).sum(),
                committed_ms: crate::now_ms().max(newest + 1),
                entries: p.files.clone(),
            };
            self.materialize(&dir, &rec)?;
            self.inner.materialized.fetch_add(1, Ordering::SeqCst);
            rec.info(active.as_deref())
        };
        self.gc(&BTreeSet::new());
        Ok(info)
    }

    /// Write `rec`'s files into a fresh staging dir, then rename it to `dir`.
    fn materialize(&self, dir: &Path, rec: &Record) -> Result<(), RpcError> {
        let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("materialize {}: {e}", rec.app));
        let versions = dir.parent().expect("versions dir");
        crate::paths::ensure_private_dir(versions).map_err(io)?;
        let staging = versions.join(format!("{STAGING_PREFIX}{}-{}", tree8(&rec.tree), unique()));
        std::fs::DirBuilder::new().mode(0o755).create(&staging).map_err(io)?;
        let res = (|| {
            let base = staging.canonicalize().map_err(io)?;
            for f in &rec.entries {
                self.write_file(&staging, &base, f)?;
            }
            let json = serde_json::to_vec_pretty(rec).map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?;
            write_atomic(&staging.join(RECORD_FILE), &json, 0o644).map_err(io)?;
            sync_dir(&staging);
            // a dir without a record (crash of a pre-staging install) is replaced
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(io)?;
            }
            std::fs::rename(&staging, dir).map_err(io)?;
            sync_dir(versions);
            Ok(())
        })();
        if res.is_err() {
            if let Err(e) = std::fs::remove_dir_all(&staging) {
                tracing::debug!(app = %rec.app, dir = %staging.display(), err = %e, "bundle: remove staging dir");
            }
        }
        res
    }

    /// One file: created new under `staging` (parents must resolve inside),
    /// chunks re-hashed while copied, permission bits kept.
    fn write_file(&self, staging: &Path, base: &Path, f: &BundleEntry) -> Result<(), RpcError> {
        let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("materialize: {e}"));
        let dst = staging.join(&f.path);
        let parent = dst.parent().unwrap_or(staging);
        std::fs::create_dir_all(parent).map_err(|e| rpc(ErrorCode::InvalidParams, format!("{:?}: {e}", f.path)))?;
        if !parent.canonicalize().map_err(io)?.starts_with(base) {
            return Err(rpc(ErrorCode::InvalidParams, format!("unsafe bundle path {:?}", f.path)));
        }
        let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&dst).map_err(|e| rpc(ErrorCode::InvalidParams, format!("{:?}: {e}", f.path)))?;
        let mut written = 0u64;
        let mut buf = Vec::with_capacity(CHUNK);
        for c in &f.chunks {
            buf.clear();
            let path = self.chunk_path(c);
            std::fs::File::open(&path)
                .and_then(|mut h| h.read_to_end(&mut buf))
                .map_err(|_| fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("1 chunk(s) missing: {c}")))?;
            if sha256_hex(&buf) != *c {
                // a damaged chunk: drop it so the next `have` asks for it again
                tracing::warn!(chunk = %c, "bundle: chunk damaged on disk; dropping it");
                let _ = std::fs::remove_file(&path);
                return Err(fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("1 chunk(s) missing: {c} (damaged on disk)")));
            }
            written += buf.len() as u64;
            out.write_all(&buf).map_err(io)?;
        }
        if written != f.size {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, format!("{}: {written} bytes, the manifest says {}", f.path, f.size)));
        }
        out.sync_all().map_err(io)?;
        let mode = match f.mode & 0o777 {
            0 => 0o644,
            m => m,
        };
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode)).map_err(io)
    }

    /// `bundle.activate{app, tree}`: atomic swap of `current → bundles/<tree8>`.
    /// Rollback = activate an older kept tree. The caller re-plans (`Apps::reconcile`).
    pub fn activate(&self, p: &BundleActivateParams) -> Result<BundleInfo, RpcError> {
        let before = self.active(&p.app);
        let r = self.activate_inner(p);
        match &r {
            Ok(i) => tracing::info!(app = %p.app, version = %i.version, tree = tree8(&p.tree), from = before.as_deref().map_or("", tree8), "bundle activated"),
            Err(e) => tracing::warn!(app = %p.app, tree = tree8(&p.tree), err = %e, "bundle activate failed"),
        }
        r
    }

    fn activate_inner(&self, p: &BundleActivateParams) -> Result<BundleInfo, RpcError> {
        self.recover_once();
        if !app_ok(&p.app) || !sha_valid(&p.tree) {
            return Err(rpc(ErrorCode::InvalidParams, "bad app name or tree sha"));
        }
        let lock = self.app_lock(&p.app);
        let _app = lock.lock().unwrap();
        let rec = Self::read_record(&self.bundle_dir(&p.app, &p.tree))
            .filter(|r| r.tree == p.tree)
            .ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("{} {} is not committed here", p.app, tree8(&p.tree))))?;
        let link = self.app_dir(&p.app).join(CURRENT_LINK);
        let tmp = self.app_dir(&p.app).join(format!("{CURRENT_LINK}{TMP_INFIX}{}", unique()));
        let target = Path::new("bundles").join(tree8(&p.tree));
        let res = std::os::unix::fs::symlink(&target, &tmp).and_then(|()| std::fs::rename(&tmp, &link));
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(rpc(ErrorCode::Internal, format!("activate {}: {e}", p.app)));
        }
        sync_dir(&self.app_dir(&p.app));
        Ok(rec.info(Some(&p.tree)))
    }

    /// `bundle.list{app?}`: committed versions, per app oldest first.
    pub fn list(&self, p: &BundleListParams) -> Result<BundleListResult, RpcError> {
        self.recover_once();
        let apps = match &p.app {
            Some(a) if !app_ok(a) => return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {a:?}"))),
            Some(a) => vec![a.clone()],
            None => self.apps(),
        };
        let mut bundles = Vec::new();
        for app in apps {
            let active = self.active(&app);
            bundles.extend(self.versions(&app).into_iter().map(|(_, r)| r.info(active.as_deref())));
        }
        bundles.sort_by(|a, b| (&a.app, a.committed_ms, &a.tree).cmp(&(&b.app, b.committed_ms, &b.tree)));
        Ok(BundleListResult { bundles })
    }

    /// `bundle.remove{app, tree?}`: one version (never the active one), or
    /// with `tree: None` the whole app (uninstall). Its chunks are swept.
    pub fn remove(&self, p: &BundleRemoveParams) -> Result<(), RpcError> {
        let r = self.remove_inner(p);
        let tree = p.tree.as_deref().map_or("", tree8);
        match &r {
            Ok(()) => tracing::info!(app = %p.app, tree, whole_app = p.tree.is_none(), "bundle removed"),
            Err(e) => tracing::warn!(app = %p.app, tree, err = %e, "bundle remove failed"),
        }
        r
    }

    fn remove_inner(&self, p: &BundleRemoveParams) -> Result<(), RpcError> {
        self.recover_once();
        if !app_ok(&p.app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {:?}", p.app)));
        }
        let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("remove {}: {e}", p.app));
        let gone = |r: std::io::Result<()>| match r {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
            _ => Ok(()),
        };
        let dropped: BTreeSet<String> = {
            let lock = self.app_lock(&p.app);
            let _app = lock.lock().unwrap();
            match &p.tree {
                None => {
                    let chunks = self.versions(&p.app).iter().flat_map(|(_, r)| r.chunks().cloned().collect::<Vec<_>>()).collect();
                    gone(std::fs::remove_dir_all(self.app_dir(&p.app)))?;
                    chunks
                }
                Some(t) if sha_valid(t) => {
                    if self.active(&p.app).as_deref() == Some(t.as_str()) {
                        return Err(rpc(ErrorCode::InvalidParams, format!("{} {} is the active version: activate another first", p.app, tree8(t))));
                    }
                    let dir = self.bundle_dir(&p.app, t);
                    let chunks = Self::read_record(&dir).filter(|r| r.tree == *t).map(|r| r.chunks().cloned().collect()).unwrap_or_default();
                    gone(std::fs::remove_dir_all(dir))?;
                    chunks
                }
                Some(t) => return Err(rpc(ErrorCode::InvalidParams, format!("bad tree sha {t:?}"))),
            }
        };
        self.gc(&dropped);
        Ok(())
    }

    // ------------------------------------------------------------------ GC and recovery

    /// Once per store: [`BundleStore::recover`].
    fn recover_once(&self) {
        if !self.inner.recovered.swap(true, Ordering::SeqCst) {
            self.recover();
        }
    }

    /// Boot recovery: remove stale staging dirs and tmp files (a crash
    /// mid-commit / mid-put / mid-activate), then a GC sweep. Idempotent.
    pub fn recover(&self) {
        self.inner.recovered.store(true, Ordering::SeqCst);
        {
            let _gc = self.inner.gc.write().unwrap();
            for app in self.apps() {
                let lock = self.app_lock(&app);
                let _app = lock.lock().unwrap();
                if let Ok(d) = std::fs::read_dir(self.versions_dir(&app)) {
                    for e in d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX)) {
                        tracing::info!(dir = %e.path().display(), "bundles: removing stale staging dir");
                        let _ = std::fs::remove_dir_all(e.path());
                    }
                }
                if let Ok(d) = std::fs::read_dir(self.app_dir(&app)) {
                    for e in d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{CURRENT_LINK}{TMP_INFIX}"))) {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            for (path, _, _) in self.chunk_files(true) {
                if path.file_name().is_some_and(|n| n.to_string_lossy().contains(TMP_INFIX)) {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        self.gc(&BTreeSet::new());
    }

    /// Every file in the chunk dir: `(path, size, mtime)`; tmp files only when `tmp`.
    fn chunk_files(&self, tmp: bool) -> Vec<(PathBuf, u64, SystemTime)> {
        let Ok(top) = std::fs::read_dir(self.chunks_dir()) else { return vec![] };
        top.flatten()
            .filter_map(|d| std::fs::read_dir(d.path()).ok())
            .flat_map(|d| d.flatten())
            .filter(|e| tmp || e.file_name().to_str().is_some_and(sha_valid))
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                m.is_file().then(|| (e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
            })
            .collect()
    }

    /// Mark and sweep. Per app: keep the `keep` newest versions + the active
    /// one, drop the rest. Chunks: delete every chunk no kept version uses that
    /// was used by a dropped version (`dropped` + this pass's) or is older than
    /// `orphan_grace`; then, while the chunk dir is over `max_chunk_bytes`,
    /// the oldest unreferenced chunks.
    fn gc(&self, dropped: &BTreeSet<String>) {
        let _gc = self.inner.gc.write().unwrap();
        let lim = &self.inner.limits;
        let mut dropped = dropped.clone();
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        for app in self.apps() {
            let lock = self.app_lock(&app);
            let _app = lock.lock().unwrap();
            let active = self.active(&app);
            let versions = self.versions(&app);
            let n = versions.len();
            for (i, (dir, rec)) in versions.into_iter().enumerate() {
                if i + lim.keep >= n || active.as_deref() == Some(rec.tree.as_str()) {
                    referenced.extend(rec.chunks().cloned());
                } else {
                    tracing::info!(app = %app, tree = tree8(&rec.tree), keep = lim.keep, "bundles: dropping old version (keep + active)");
                    if std::fs::remove_dir_all(&dir).is_ok() {
                        dropped.extend(rec.chunks().cloned());
                    }
                }
            }
        }
        let now = SystemTime::now();
        let mut unreferenced: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0u64;
        for (path, size, mtime) in self.chunk_files(false) {
            let sha = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if referenced.contains(&sha) {
                total += size;
                continue;
            }
            let old = now.duration_since(mtime).unwrap_or_default() >= lim.orphan_grace;
            if dropped.contains(&sha) || old {
                let _ = std::fs::remove_file(&path);
            } else {
                total += size;
                unreferenced.push((path, size, mtime));
            }
        }
        unreferenced.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, size, _) in unreferenced {
            if total <= lim.max_chunk_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= size;
            }
        }
    }
}

// ------------------------------------------------------------------ bus

/// Whether `node` may call `mmux.bundle.*`: with a roster, a machine marked
/// `control`; without one (not enrolled yet), only the Mac (`mac`).
pub fn is_control(roster: Option<&Roster>, node: &str) -> bool {
    match roster {
        Some(r) => r.machines.get(node).is_some_and(|m| m.control),
        None => node == "mac",
    }
}

/// `node → may it call mmux.bundle.*` (wire with [`is_control`] over the held roster).
pub type ControlFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Called after a successful `mmux.bundle.activate` (wire to `Apps::reconcile`).
pub type ActivatedFn = Arc<dyn Fn() + Send + Sync>;

/// The `mmux.bundle.<op>` request topics (CONTRACTS §9.7.3), served for the
/// control node only: anyone else, and any app message, gets `PermissionDenied`
/// reason `denied`.
pub struct BundleSink {
    store: BundleStore,
    is_control: ControlFn,
    on_activate: Option<ActivatedFn>,
}

/// The topics a [`BundleSink`] serves.
pub const SINK_TOPICS: [&str; 6] = [topics::BUNDLE_HAVE, topics::BUNDLE_PUT, topics::BUNDLE_COMMIT, topics::BUNDLE_ACTIVATE, topics::BUNDLE_LIST, topics::BUNDLE_REMOVE];

impl BundleSink {
    pub fn new(store: BundleStore, is_control: ControlFn, on_activate: Option<ActivatedFn>) -> Arc<BundleSink> { Arc::new(BundleSink { store, is_control, on_activate }) }

    fn call(store: &BundleStore, topic: &str, data: &Value) -> Result<(Value, bool), RpcError> {
        fn params<T: serde::de::DeserializeOwned>(topic: &str, data: &Value) -> Result<T, RpcError> {
            from_value(data).map_err(|e| rpc(ErrorCode::InvalidParams, format!("{topic}: {e}")))
        }
        let out = |v: Result<Value, _>| v.map_err(|e: mmux_proto::ProtoError| rpc(ErrorCode::Internal, e.to_string()));
        Ok(match topic {
            topics::BUNDLE_HAVE => (out(to_value(&store.have(&params(topic, data)?)?))?, false),
            topics::BUNDLE_PUT => {
                store.put(&params(topic, data)?)?;
                (out(to_value(&Empty {}))?, false)
            }
            topics::BUNDLE_COMMIT => (out(to_value(&store.commit(&params(topic, data)?)?))?, false),
            topics::BUNDLE_ACTIVATE => (out(to_value(&store.activate(&params(topic, data)?)?))?, true),
            topics::BUNDLE_LIST => (out(to_value(&store.list(&params(topic, data)?)?))?, false),
            topics::BUNDLE_REMOVE => {
                store.remove(&params(topic, data)?)?;
                (out(to_value(&Empty {}))?, false)
            }
            _ => return Err(rpc(ErrorCode::NotFound, format!("no bundle op {topic}"))),
        })
    }
}

#[async_trait]
impl BusSink for BundleSink {
    fn name(&self) -> String { "bundles".into() }
    fn on(&self) -> Vec<String> { vec![] }
    fn serve(&self) -> Vec<String> { SINK_TOPICS.iter().map(|t| (*t).to_owned()).collect() }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        if !msg.app.is_empty() || !(self.is_control)(&msg.from) {
            let who = if msg.app.is_empty() { msg.from.clone() } else { format!("app {} on {}", msg.app, msg.from) };
            tracing::warn!(topic = %msg.topic, peer = %who, "bundle op denied: not from the control node");
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{}: only the control node may install bundles (from {who})", msg.topic)));
        }
        let (store, topic, data) = (self.store.clone(), msg.topic.clone(), msg.data.clone());
        let (v, activated) = tokio::task::spawn_blocking(move || Self::call(&store, &topic, &data)).await.map_err(|e| rpc(ErrorCode::Internal, e.to_string()))??;
        if activated {
            if let Some(f) = &self.on_activate {
                f();
            }
        }
        Ok(v)
    }
}

/// Chunks of a whole bundle, for tests and pushers: `(files, chunks by sha)`.
pub fn split(files: &[(&str, u32, &[u8])]) -> (Vec<BundleEntry>, BTreeMap<String, Vec<u8>>) {
    let mut chunks = BTreeMap::new();
    let entries = files
        .iter()
        .map(|(path, mode, data)| {
            let shas = data
                .chunks(CHUNK)
                .map(|c| {
                    let s = sha256_hex(c);
                    chunks.insert(s.clone(), c.to_vec());
                    s
                })
                .collect();
            BundleEntry { path: (*path).to_owned(), mode: *mode, size: data.len() as u64, chunks: shas }
        })
        .collect();
    (entries, chunks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, data: &[u8]) -> BundleEntry { BundleEntry { path: path.into(), mode: 0o644, size: data.len() as u64, chunks: vec![sha256_hex(data)] } }

    #[test]
    fn put_commit_activate_list_remove() {
        let dir = tempfile::tempdir().unwrap();
        let s = BundleStore::open(dir.path());
        let (a, b) = (b"echo hi\n".as_slice(), b"name = \"x\"\n".as_slice());
        let files = vec![entry("run.sh", a), entry("app.toml", b)];
        let tree = tree_sha(&files);
        assert_eq!(s.have(&BundleHaveParams { chunks: files.iter().map(|f| f.chunks[0].clone()).collect() }).unwrap().missing.len(), 2);
        let bad = BundlePutParams { sha: sha256_hex(a), bytes: b.to_vec() };
        assert_eq!(mmux_proto::fleet::reason_of(&s.put(&bad).unwrap_err()), Some(reason::BUNDLE_SHA));
        s.put(&BundlePutParams { sha: sha256_hex(a), bytes: a.to_vec() }).unwrap();
        let commit = BundleCommitParams { app: "demo".into(), version: "1".into(), files: files.clone(), tree: tree.clone() };
        assert_eq!(mmux_proto::fleet::reason_of(&s.commit(&commit).unwrap_err()), Some(reason::BUNDLE_MISSING));
        s.put(&BundlePutParams { sha: sha256_hex(b), bytes: b.to_vec() }).unwrap();
        assert_eq!(mmux_proto::fleet::reason_of(&s.commit(&BundleCommitParams { tree: "0".repeat(64), ..commit.clone() }).unwrap_err()), Some(reason::BUNDLE_SHA));
        let info = s.commit(&commit).unwrap();
        assert!(!info.active);
        assert!(s.activate(&BundleActivateParams { app: "demo".into(), tree: tree.clone() }).unwrap().active);
        assert_eq!(std::fs::read(s.active_dir("demo").unwrap().join("run.sh")).unwrap(), a);
        let l = s.list(&BundleListParams::default()).unwrap().bundles;
        assert_eq!((l.len(), l[0].active, l[0].files), (1, true, 2));
        let unsafe_files = vec![entry("../x", a)];
        assert!(s.commit(&BundleCommitParams { files: unsafe_files.clone(), tree: tree_sha(&unsafe_files), ..commit }).is_err());
        // the active version cannot be removed; the whole app can
        assert!(s.remove(&BundleRemoveParams { app: "demo".into(), tree: Some(tree) }).is_err());
        s.remove(&BundleRemoveParams { app: "demo".into(), tree: None }).unwrap();
        assert!(s.active("demo").is_none() && s.list(&BundleListParams::default()).unwrap().bundles.is_empty());
    }

    #[test]
    fn path_rules() {
        for ok in ["a", "a/b", "web/index.html", &format!("{}f", "d/".repeat(15))] {
            assert!(path_ok(ok), "{ok}");
        }
        for bad in ["", "../x", "a/../../x", "/abs", "a//b", "./a", "a/", ".mmux-bundle.json", "a\0b"] {
            assert!(!path_ok(bad), "{bad:?}");
        }
        assert!(!path_ok(&"x".repeat(257)) && path_ok(&"x".repeat(256)));
        assert!(!path_ok(&format!("{}f", "d/".repeat(16))));
    }
}
