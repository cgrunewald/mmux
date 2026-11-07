//! Bundles v2: a content-addressed chunk store and installed app versions
//! (CONTRACTS §9.7; bead f10).
//!
//! ```text
//!  <data_dir>/bundles/chunks/<sha[0..2]>/<sha>   0600, verified on write
//!  <data_dir>/apps/<app>/bundles/<tree8>/        materialized files + .mmux-bundle.json
//!  <data_dir>/apps/<app>/active                  the active tree (f10: atomic symlink swap)
//!  have ─► missing chunks   put ─► verify + store   commit ─► tree check ─► materialize   activate
//! ```
//!
//! f01b: **minimal real** `have` / `put` / `commit` / `activate` / `list` /
//! `remove` with basic path checks; GC, size limits, concurrency and staging
//! recovery are `// stub: f10`. No directory is created until the first write.

use std::{
    io::Write as _,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundleHaveResult, BundleInfo, BundleListParams, BundleListResult, BundlePutParams, BundleRemoveParams, CHUNK},
};
use sha2::{Digest, Sha256};

/// Install record inside a materialized bundle dir.
pub const RECORD_FILE: &str = ".mmux-bundle.json";
/// The active-tree file of an app.
pub const ACTIVE_FILE: &str = "active";

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// Lowercase hex sha256.
pub fn sha256_hex(bytes: &[u8]) -> String { hex(&Sha256::digest(bytes)) }

/// A chunk / tree sha: 64 lowercase hex chars.
pub fn sha_valid(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }

/// Tree sha (CONTRACTS §9.7.2): sha256 over the entries sorted by path, each
/// `path\0mode\0size\0chunk,chunk…\n` with `mode` and `size` in decimal.
pub fn tree_sha(files: &[BundleEntry]) -> String {
    let mut sorted: Vec<&BundleEntry> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Sha256::new();
    for f in sorted {
        h.update(format!("{}\0{}\0{}\0{}\n", f.path, f.mode, f.size, f.chunks.join(",")).as_bytes());
    }
    hex(&h.finalize())
}

/// A bundle-relative path: relative, no `..`, ≤ 256 B, depth ≤ 16.
pub fn path_ok(p: &str) -> bool {
    let path = Path::new(p);
    !p.is_empty() && p.len() <= 256 && path.components().count() <= 16 && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// App name: `[a-z][a-z0-9-]{0,31}`.
fn app_ok(app: &str) -> bool { mmux_fleet::manifest::valid_name(app) }

fn write_private(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", ulid::Ulid::new()));
    {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// The bundle store under `<data_dir>`.
pub struct BundleStore {
    data_dir: PathBuf,
}

impl BundleStore {
    /// No I/O: directories appear on the first `put` / `commit`.
    pub fn open(data_dir: &Path) -> BundleStore { BundleStore { data_dir: data_dir.to_owned() } }

    fn chunk_path(&self, sha: &str) -> PathBuf { self.data_dir.join("bundles/chunks").join(&sha[..2]).join(sha) }

    fn app_dir(&self, app: &str) -> PathBuf { self.data_dir.join("apps").join(app) }

    /// `<data_dir>/apps/<app>/bundles/<tree8>`.
    pub fn bundle_dir(&self, app: &str, tree: &str) -> PathBuf { self.app_dir(app).join("bundles").join(&tree[..tree.len().min(8)]) }

    /// The active tree of `app`.
    pub fn active(&self, app: &str) -> Option<String> {
        let t = std::fs::read_to_string(self.app_dir(app).join(ACTIVE_FILE)).ok()?;
        let t = t.trim().to_owned();
        sha_valid(&t).then_some(t)
    }

    /// The active bundle dir of `app`.
    pub fn active_dir(&self, app: &str) -> Option<PathBuf> { self.active(app).map(|t| self.bundle_dir(app, &t)) }

    /// `bundle.have{chunks}` → the ones not stored.
    pub fn have(&self, p: &BundleHaveParams) -> Result<BundleHaveResult, RpcError> {
        if let Some(bad) = p.chunks.iter().find(|c| !sha_valid(c)) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad chunk sha {bad:?}")));
        }
        Ok(BundleHaveResult { missing: p.chunks.iter().filter(|c| !self.chunk_path(c).is_file()).cloned().collect() })
    }

    /// `bundle.put{sha, bytes}`: verified before it is stored.
    pub fn put(&self, p: &BundlePutParams) -> Result<(), RpcError> {
        if !sha_valid(&p.sha) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad chunk sha {:?}", p.sha)));
        }
        if p.bytes.len() > CHUNK {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("chunk is {} bytes (max {CHUNK})", p.bytes.len())));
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
        write_private(&path, &p.bytes, 0o600).map_err(|e| rpc(ErrorCode::Internal, format!("chunk write: {e}")))
    }

    /// `bundle.commit{app, version, files, tree}`: every chunk present, tree
    /// sha matches, then the files are materialized.
    pub fn commit(&self, p: &BundleCommitParams) -> Result<BundleInfo, RpcError> {
        if !app_ok(&p.app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {:?}", p.app)));
        }
        if !sha_valid(&p.tree) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad tree sha {:?}", p.tree)));
        }
        if let Some(bad) = p.files.iter().find(|f| !path_ok(&f.path)) {
            return Err(rpc(ErrorCode::InvalidParams, format!("unsafe bundle path {:?}", bad.path)));
        }
        let missing: Vec<String> = p.files.iter().flat_map(|f| f.chunks.iter()).filter(|c| !sha_valid(c) || !self.chunk_path(c).is_file()).cloned().collect();
        if !missing.is_empty() {
            return Err(fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("{} chunk(s) missing: {}", missing.len(), missing.join(","))));
        }
        if tree_sha(&p.files) != p.tree {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, "tree sha does not match the files"));
        }
        let dir = self.bundle_dir(&p.app, &p.tree);
        let bytes: u64 = p.files.iter().map(|f| f.size).sum();
        let info = BundleInfo { app: p.app.clone(), version: p.version.clone(), tree: p.tree.clone(), active: self.active(&p.app).as_deref() == Some(p.tree.as_str()), files: p.files.len() as u32, bytes, committed_ms: crate::now_ms() };
        if dir.join(RECORD_FILE).is_file() {
            return Ok(info); // already materialized
        }
        // stub: f10 (staging dir + rename, size/file caps, GC, concurrent commits)
        let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("materialize {}: {e}", p.app));
        crate::paths::ensure_private_dir(&dir).map_err(io)?;
        for f in &p.files {
            let mut data = Vec::with_capacity(f.size as usize);
            for c in &f.chunks {
                data.extend(std::fs::read(self.chunk_path(c)).map_err(io)?);
            }
            if data.len() as u64 != f.size {
                return Err(fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, format!("{}: {} bytes, manifest says {}", f.path, data.len(), f.size)));
            }
            let path = dir.join(&f.path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            std::fs::write(&path, &data).map_err(io)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(f.mode & 0o755)).map_err(io)?;
        }
        let record = serde_json::to_vec(&serde_json::json!({
            "app": info.app, "version": info.version, "tree": info.tree, "files": info.files, "bytes": info.bytes, "committed_ms": info.committed_ms,
        }))
        .map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?;
        write_private(&dir.join(RECORD_FILE), &record, 0o600).map_err(io)?;
        Ok(info)
    }

    fn info(&self, app: &str, dir: &Path, active: Option<&str>) -> Option<BundleInfo> {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(RECORD_FILE)).ok()?).ok()?;
        let tree = v["tree"].as_str()?.to_owned();
        Some(BundleInfo {
            app: app.to_owned(),
            version: v["version"].as_str().unwrap_or_default().to_owned(),
            active: active == Some(tree.as_str()),
            tree,
            files: v["files"].as_u64().unwrap_or(0) as u32,
            bytes: v["bytes"].as_u64().unwrap_or(0),
            committed_ms: v["committed_ms"].as_u64().unwrap_or(0),
        })
    }

    /// `bundle.activate{app, tree}`: the committed tree becomes the active version.
    pub fn activate(&self, p: &BundleActivateParams) -> Result<BundleInfo, RpcError> {
        if !app_ok(&p.app) || !sha_valid(&p.tree) {
            return Err(rpc(ErrorCode::InvalidParams, "bad app name or tree sha"));
        }
        let dir = self.bundle_dir(&p.app, &p.tree);
        let mut info = self.info(&p.app, &dir, None).filter(|i| i.tree == p.tree).ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::BUNDLE_MISSING, format!("{} {} is not committed here", p.app, &p.tree[..8])))?;
        // stub: f10 (atomic `current` symlink swap, reconcile notification)
        write_private(&self.app_dir(&p.app).join(ACTIVE_FILE), p.tree.as_bytes(), 0o600).map_err(|e| rpc(ErrorCode::Internal, format!("activate: {e}")))?;
        info.active = true;
        Ok(info)
    }

    /// `bundle.list{app?}`.
    pub fn list(&self, p: &BundleListParams) -> Result<BundleListResult, RpcError> {
        let mut bundles = Vec::new();
        let apps: Vec<String> = match &p.app {
            Some(a) => vec![a.clone()],
            None => std::fs::read_dir(self.data_dir.join("apps")).map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default(),
        };
        for app in apps.into_iter().filter(|a| app_ok(a)) {
            let active = self.active(&app);
            let Ok(dirs) = std::fs::read_dir(self.app_dir(&app).join("bundles")) else { continue };
            bundles.extend(dirs.flatten().filter_map(|e| self.info(&app, &e.path(), active.as_deref())));
        }
        bundles.sort_by(|a, b| (&a.app, a.committed_ms, &a.tree).cmp(&(&b.app, b.committed_ms, &b.tree)));
        Ok(BundleListResult { bundles })
    }

    /// `bundle.remove{app, tree?}`: `tree: None` removes every version.
    pub fn remove(&self, p: &BundleRemoveParams) -> Result<(), RpcError> {
        if !app_ok(&p.app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {:?}", p.app)));
        }
        let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("remove {}: {e}", p.app));
        match &p.tree {
            None => match std::fs::remove_dir_all(self.app_dir(&p.app)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
                _ => Ok(()),
            },
            Some(t) if sha_valid(t) => {
                // stub: f10 (refuse removing the active version)
                if self.active(&p.app).as_deref() == Some(t.as_str()) {
                    let _ = std::fs::remove_file(self.app_dir(&p.app).join(ACTIVE_FILE));
                }
                match std::fs::remove_dir_all(self.bundle_dir(&p.app, t)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
                    _ => Ok(()),
                }
            }
            Some(t) => Err(rpc(ErrorCode::InvalidParams, format!("bad tree sha {t:?}"))),
        }
    }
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
        s.remove(&BundleRemoveParams { app: "demo".into(), tree: Some(tree) }).unwrap();
        assert!(s.active("demo").is_none() && s.list(&BundleListParams::default()).unwrap().bundles.is_empty());
    }
}
