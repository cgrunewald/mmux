//! Stage a source: a local dir or a sha-pinned git URL, copied into the
//! controller cache, manifest loaded, chunks + tree computed (CONTRACTS §0.8,
//! §9.7.2; bead f28).
//!
//! ```text
//!  ./dir ─────────────────────────────┐   walk: symlinks refused, .git + node_modules/.cache
//!  git+https|ssh|file://…#<40-hex> ─► clone (GIT_TERMINAL_PROMPT=0) ─► checkout --detach ─► HEAD == sha?
//!                                     └─► copy ─► <state>/stage/.tmp-<ulid>/ ─► load_any (app.toml | plugin.toml)
//!                                         ─► chunks (≤ CHUNK) + tree ─► rename ─► <state>/stage/<app>/<tree>/
//!  <state>/install/<app>.json            { staged: <newest staged tree>, history: [installed trees] }
//! ```
//!
//! `.mmuxignore` (bundle root): one pattern per line, `#` comments. A pattern
//! without `/` matches a file or dir name at any depth; one with `/` matches
//! the path from the root (`**/a/b` at any depth); a trailing `/` matches dirs
//! only; `*` and `?` glob inside one segment. Ignored dirs are not entered.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use mmux_fleet::{manifest, Diag};
use mmux_proto::fleet::{BundleEntry, CHUNK};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::{Controller, CtlError, Result, Staged};

/// Staging cache under the controller state dir.
pub const STAGE_DIR: &str = "stage";
/// Install records (`<app>.json`) under the controller state dir.
pub const INSTALL_DIR: &str = "install";
/// Ignore file at the bundle root.
pub const IGNORE_FILE: &str = ".mmuxignore";
/// Always skipped (before `.mmuxignore`).
pub const DEFAULT_IGNORES: &[&str] = &[".git", "**/node_modules/.cache"];
/// Bundle limits (CONTRACTS §9.7.2, the daemon refuses more).
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_FILES: usize = 10_000;
pub const MAX_PATH_LEN: usize = 256;
pub const MAX_PATH_DEPTH: usize = 16;
/// Versions kept per app (rollback = one of these).
pub const KEEP: usize = mmux_proto::fleet::KEEP_BUNDLES;
/// One git command may take this long.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(300);

/// Tree sha: sha256 over sorted `path\0mode\0size\0chunk,chunk…\n` (CONTRACTS
/// §9.7.2; `mode` and `size` decimal), lowercase hex. Identical to the daemon's.
pub fn tree_sha(files: &[BundleEntry]) -> String {
    let mut sorted: Vec<&BundleEntry> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Sha256::new();
    for f in sorted {
        h.update(format!("{}\0{}\0{}\0{}\n", f.path, f.mode, f.size, f.chunks.join(",")).as_bytes());
    }
    hex(&h.finalize())
}

pub(crate) fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

pub(crate) fn sha256_hex(b: &[u8]) -> String { hex(&Sha256::digest(b)) }

fn invalid(msg: impl Into<String>) -> CtlError { CtlError::Invalid(vec![Diag::whole(msg)]) }

fn unique() -> String { ulid::Ulid::new().to_string().to_lowercase() }

// ------------------------------------------------------------------ source

/// A parsed install source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Dir(PathBuf),
    /// Clone URL (without `git+`) and the pinned commit.
    Git { url: String, sha: String },
}

/// `git+https://…#<sha>`, `git+ssh://…#<sha>`, `git+file://…#<sha>` (local
/// repos, tests) or a directory. A git source must pin a full 40-hex commit.
pub fn parse_source(source: &str) -> Result<Source> {
    let Some(rest) = source.strip_prefix("git+") else {
        let dir = PathBuf::from(source.strip_prefix("file://").unwrap_or(source));
        return Ok(Source::Dir(dir));
    };
    if !["https://", "ssh://", "file://"].iter().any(|s| rest.starts_with(s)) {
        return Err(invalid(format!("{source}: git sources are git+https://, git+ssh:// or git+file://")));
    }
    let Some((url, rev)) = rest.rsplit_once('#') else {
        return Err(invalid(format!("{source}: pin a full commit sha (…#<40 hex>)")));
    };
    let sha = rev.to_ascii_lowercase();
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(format!("{source}: `{rev}` is not a commit: pin a full commit sha (40 hex), not a branch, tag or short sha")));
    }
    if url.is_empty() || url.starts_with('-') {
        return Err(invalid(format!("{source}: bad url")));
    }
    Ok(Source::Git { url: url.to_owned(), sha })
}

// ------------------------------------------------------------------ ignore rules

#[derive(Debug, Clone)]
struct Rule {
    segs: Vec<String>,
    anchored: bool,
    dir_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Ignore {
    rules: Vec<Rule>,
}

impl Ignore {
    /// Defaults plus the lines of `text`.
    pub fn new(text: &str) -> Ignore {
        let mut ig = Ignore::default();
        for l in DEFAULT_IGNORES.iter().copied().chain(text.lines()) {
            ig.add(l);
        }
        ig
    }

    fn add(&mut self, line: &str) {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            return;
        }
        let dir_only = l.ends_with('/');
        let l = l.trim_end_matches('/');
        let (anchored, body) = if let Some(b) = l.strip_prefix("**/") {
            (false, b)
        } else if let Some(b) = l.strip_prefix('/') {
            (true, b)
        } else {
            (l.contains('/'), l)
        };
        let segs: Vec<String> = body.split('/').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        if !segs.is_empty() {
            self.rules.push(Rule { segs, anchored, dir_only });
        }
    }

    /// `rel` = bundle-relative path components.
    pub fn ignored(&self, rel: &[&str], is_dir: bool) -> bool {
        self.rules.iter().any(|r| {
            if r.dir_only && !is_dir {
                return false;
            }
            let n = r.segs.len();
            if r.anchored {
                rel.len() == n && r.segs.iter().zip(rel).all(|(p, s)| glob(p, s))
            } else {
                rel.len() >= n && r.segs.iter().zip(&rel[rel.len() - n..]).all(|(p, s)| glob(p, s))
            }
        })
    }
}

/// `*` (any run) and `?` (one char) inside one segment. Linear (no exponential backtracking on `*a*a*a…`).
fn glob(p: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (p.chars().collect(), s.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < s.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

// ------------------------------------------------------------------ walk + copy

/// A bundle-relative path the daemon accepts (§9.7.2).
fn path_ok(p: &str) -> bool {
    !p.is_empty() && p.len() <= MAX_PATH_LEN && !p.contains('\0') && p.split('/').count() <= MAX_PATH_DEPTH && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

/// Every file under `root` (sorted, relative), honouring the ignore rules.
/// Symlinks and special files are refused; limits enforced.
fn walk(root: &Path) -> Result<Vec<(String, PathBuf, std::fs::Metadata)>> {
    let meta = std::fs::symlink_metadata(root).map_err(|e| invalid(format!("{}: {e}", root.display())))?;
    if !meta.is_dir() {
        return Err(invalid(format!("{} is not a directory", root.display())));
    }
    let ignore = Ignore::new(&std::fs::read_to_string(root.join(IGNORE_FILE)).unwrap_or_default());
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut stack: Vec<(PathBuf, Vec<String>)> = vec![(root.to_owned(), Vec::new())];
    while let Some((dir, rel)) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries.into_iter().rev() {
            let name = e.file_name().into_string().map_err(|n| invalid(format!("{}: file name is not UTF-8", dir.join(n).display())))?;
            let mut r = rel.clone();
            r.push(name);
            let refs: Vec<&str> = r.iter().map(String::as_str).collect();
            let path = e.path();
            let m = std::fs::symlink_metadata(&path)?;
            let ft = m.file_type();
            if ignore.ignored(&refs, ft.is_dir()) {
                continue;
            }
            let relpath = r.join("/");
            if ft.is_symlink() {
                return Err(invalid(format!("{relpath}: symlinks are refused in a bundle")));
            }
            if !path_ok(&relpath) {
                return Err(invalid(format!("{relpath}: path too long or too deep (≤ {MAX_PATH_LEN} bytes, ≤ {MAX_PATH_DEPTH} levels)")));
            }
            if ft.is_dir() {
                stack.push((path, r));
            } else if ft.is_file() {
                total += m.len();
                if total > MAX_BYTES {
                    return Err(invalid(format!("bundle is larger than {} MiB", MAX_BYTES >> 20)));
                }
                out.push((relpath, path, m));
                if out.len() > MAX_FILES {
                    return Err(invalid(format!("bundle has more than {MAX_FILES} files")));
                }
            } else {
                return Err(invalid(format!("{relpath}: not a regular file")));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn mkdir_private(p: &Path) -> Result<()> {
    std::fs::create_dir_all(p)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Copy the files of `src` into `dst` (a fresh dir), modes kept.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    for (rel, path, meta) in walk(src)? {
        let to = dst.join(&rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut from = std::fs::File::open(&path)?;
        let mode = meta.mode() & 0o777;
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&to)?;
        std::io::copy(&mut from, &mut out)?;
        out.set_permissions(std::fs::Permissions::from_mode(mode))?;
        out.sync_all()?;
    }
    Ok(())
}

/// Scan a staged dir (already in the cache): entries, chunks, tree, manifest.
pub fn scan(dir: &Path, source: &str) -> Result<Staged> {
    let manifest = manifest::load_any(dir).map_err(CtlError::Invalid)?;
    let mut files = Vec::new();
    let mut chunks = BTreeMap::new();
    let mut bytes = 0u64;
    let mut buf = vec![0u8; CHUNK];
    for (rel, path, meta) in walk(dir)? {
        let mut f = std::fs::File::open(&path)?;
        let mut shas = Vec::new();
        let mut size = 0u64;
        loop {
            let n = read_full(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            let sha = sha256_hex(&buf[..n]);
            chunks.entry(sha.clone()).or_insert_with(|| path.clone());
            shas.push(sha);
            if n < CHUNK {
                break;
            }
        }
        bytes += size;
        files.push(BundleEntry { path: rel, mode: meta.mode() & 0o777, size, chunks: shas });
    }
    let tree = tree_sha(&files);
    Ok(Staged { source: source.to_owned(), dir: dir.to_owned(), manifest, tree, files, chunks, bytes })
}

/// Read until `buf` is full or EOF.
pub(crate) fn read_full(f: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

// ------------------------------------------------------------------ config overrides (f43)

/// Parse `k=v` (`mmux apps install --set`). The key is checked against the
/// manifest later, by [`apply_config_sets`].
pub fn parse_set(s: &str) -> std::result::Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.to_owned())),
        _ => Err(format!("--set {s:?}: want key=value")),
    }
}

/// `--set` value text → the TOML value for a field of type `ty`.
fn config_value(name: &str, ty: mmux_fleet::ConfigType, v: &str) -> std::result::Result<toml::Value, String> {
    use mmux_fleet::ConfigType as T;
    let bad = |want: &str| format!("--set {name}={v}: `{name}` is {want}");
    match ty {
        T::String => Ok(toml::Value::String(v.to_owned())),
        T::Int => v.trim().parse::<i64>().map(toml::Value::Integer).map_err(|_| bad("an int")),
        T::Float => v.trim().parse::<f64>().ok().filter(|f| f.is_finite()).map(toml::Value::Float).ok_or_else(|| bad("a float")),
        T::Bool => match v.trim() {
            "true" => Ok(toml::Value::Boolean(true)),
            "false" => Ok(toml::Value::Boolean(false)),
            _ => Err(bad("a bool (true or false)")),
        },
    }
}

/// Write `sets` into `<dir>/app.toml` as `[config.<k>] default = v`, then
/// re-validate the manifest (types, min/max, enum). `dir` is a staging copy,
/// never the user's source. No-op without sets.
pub fn apply_config_sets(dir: &Path, sets: &[(String, String)]) -> Result<()> {
    if sets.is_empty() {
        return Ok(());
    }
    let path = dir.join(manifest::APP_TOML);
    if !path.is_file() {
        return Err(invalid(format!("--set: {} has no {} (plugin.toml apps have no [config])", dir.display(), manifest::APP_TOML)));
    }
    let m = manifest::load_any(dir).map_err(CtlError::Invalid)?;
    let text = std::fs::read_to_string(&path)?;
    let mut doc: toml::Table = toml::from_str(&text).map_err(|e| invalid(format!("app.toml: {e}")))?;
    let mut errs = Vec::new();
    for (k, v) in sets {
        let Some(field) = m.config.get(k) else {
            let known = m.config.keys().cloned().collect::<Vec<_>>().join(", ");
            errs.push(Diag::whole(format!("--set {k}: app {} has no config `{k}` ({})", m.name, if known.is_empty() { "it has no [config]".to_owned() } else { format!("config: {known}") })));
            continue;
        };
        match config_value(k, field.ty, v) {
            Ok(val) => {
                let entry = doc.get_mut("config").and_then(toml::Value::as_table_mut).and_then(|c| c.get_mut(k)).and_then(toml::Value::as_table_mut);
                match entry {
                    Some(t) => {
                        t.insert("default".into(), val);
                    }
                    None => errs.push(Diag::whole(format!("--set {k}: app.toml [config] `{k}` is not a table"))),
                }
            }
            Err(e) => errs.push(Diag::whole(e)),
        }
    }
    if !errs.is_empty() {
        return Err(CtlError::Invalid(errs));
    }
    let out = toml::to_string(&doc).map_err(|e| CtlError::Other(format!("--set: app.toml: {e}")))?;
    // validate before writing: min/max/enum on the new defaults
    mmux_fleet::AppManifest::parse(&out).map_err(|d| CtlError::Invalid(d.into_iter().map(|d| Diag::whole(format!("--set: {}", d.msg))).collect()))?;
    let mode = std::fs::metadata(&path)?.mode() & 0o777;
    std::fs::write(&path, out)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

// ------------------------------------------------------------------ install records

/// `<state>/install/<app>.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallRecord {
    /// The newest staged tree (what `rollout` deploys).
    pub staged: String,
    /// Installed trees, oldest first, the newest last (≤ [`KEEP`]).
    pub history: Vec<String>,
}

pub(crate) fn record_path(state: &Path, app: &str) -> PathBuf { state.join(INSTALL_DIR).join(format!("{app}.json")) }

pub(crate) fn stage_dir(state: &Path, app: &str, tree: &str) -> PathBuf { state.join(STAGE_DIR).join(app).join(tree) }

pub(crate) fn load_record(state: &Path, app: &str) -> InstallRecord {
    let Ok(b) = std::fs::read(record_path(state, app)) else { return InstallRecord::default() };
    serde_json::from_slice(&b).unwrap_or_else(|e| {
        tracing::warn!(%app, err = %e, "fleetctl: install record unreadable; treating as empty");
        InstallRecord::default()
    })
}

/// Write the record (0600, atomic) and drop cached trees nothing refers to
/// (`keep` = trees still placed somewhere).
pub(crate) fn save_record(state: &Path, app: &str, rec: &InstallRecord, keep: &BTreeSet<String>) -> Result<()> {
    let dir = state.join(INSTALL_DIR);
    mkdir_private(&dir)?;
    let path = record_path(state, app);
    let tmp = dir.join(format!(".{app}.json.{}.tmp", unique()));
    let body = serde_json::to_vec_pretty(rec).map_err(|e| CtlError::Other(format!("install record: {e}")))?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(&body)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &path)?;
    gc_cache(state, app, rec, keep);
    Ok(())
}

/// Forget `app`: record and cached trees.
pub(crate) fn forget(state: &Path, app: &str) {
    let _ = std::fs::remove_file(record_path(state, app));
    let _ = std::fs::remove_dir_all(state.join(STAGE_DIR).join(app));
}

fn gc_cache(state: &Path, app: &str, rec: &InstallRecord, keep: &BTreeSet<String>) {
    let Ok(rd) = std::fs::read_dir(state.join(STAGE_DIR).join(app)) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name != rec.staged && !rec.history.contains(&name) && !keep.contains(&name) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

// ------------------------------------------------------------------ git

async fn git(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never").env("GIT_CONFIG_NOSYSTEM", "1").stdin(std::process::Stdio::null()).kill_on_drop(true);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output()).await.map_err(|_| CtlError::Other(format!("git {} timed out", args.first().unwrap_or(&""))))?.map_err(|e| CtlError::Other(format!("git: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err: String = err.trim().chars().take(500).collect();
        return Err(CtlError::Other(format!("git {}: {err}", args.first().unwrap_or(&""))));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Clone `url` into `into`, check out `sha` detached, verify HEAD.
async fn checkout(url: &str, sha: &str, into: &Path) -> Result<()> {
    let into_s = into.to_string_lossy().into_owned();
    git(&["clone", "--quiet", "--no-checkout", "--", url, &into_s], None).await?;
    git(&["-c", "advice.detachedHead=false", "checkout", "--quiet", "--detach", sha], Some(into)).await.map_err(|e| invalid(format!("{url}#{sha}: {e}")))?;
    let head = git(&["rev-parse", "HEAD"], Some(into)).await?;
    if head != sha {
        return Err(invalid(format!("{url}: HEAD is {head}, not the pinned {sha}")));
    }
    Ok(())
}

impl Controller {
    /// `./dir` or `git+https://…#<40-hex sha>` / `git+ssh://…#<sha>` (and
    /// `git+file://` for local repos): copied into the controller cache,
    /// manifest loaded (`app.toml`, else `plugin.toml`), chunks + tree computed.
    /// Records the tree as the app's newest staged one (for `rollout`).
    pub async fn stage(&self, source: &str) -> Result<Staged> { self.stage_with(source, &[]).await }

    /// [`Controller::stage`] with install-time config overrides (`mmux apps
    /// install --set k=v`, f43): each value becomes that `[config]` field's
    /// `default` in the staged copy's app.toml, so it is part of the bundle
    /// (tree sha, consent plan) and reaches the services as
    /// `MMUX_CONFIG_<NAME>` and `app.hello` `config` (§7.1). Unknown keys,
    /// values of the wrong type and values outside min/max/enum are
    /// [`CtlError::Invalid`] (exit 2) and nothing is staged.
    pub async fn stage_with(&self, source: &str, sets: &[(String, String)]) -> Result<Staged> {
        let src = parse_source(source)?;
        let root = self.state_dir.join(STAGE_DIR);
        mkdir_private(&root)?;
        let tmp = root.join(format!(".tmp-{}", unique()));
        let res = async {
            match &src {
                Source::Dir(d) => {
                    let d = d.clone();
                    let t = tmp.clone();
                    tokio::task::spawn_blocking(move || {
                        mkdir_private(&t)?;
                        copy_tree(&d, &t)
                    })
                    .await
                    .map_err(|e| CtlError::Other(format!("stage: {e}")))??;
                }
                Source::Git { url, sha } => {
                    let clone = root.join(format!(".git-{}", unique()));
                    let r = async {
                        checkout(url, sha, &clone).await?;
                        let (c, t) = (clone.clone(), tmp.clone());
                        tokio::task::spawn_blocking(move || {
                            mkdir_private(&t)?;
                            copy_tree(&c, &t)
                        })
                        .await
                        .map_err(|e| CtlError::Other(format!("stage: {e}")))?
                    }
                    .await;
                    let _ = std::fs::remove_dir_all(&clone);
                    r?;
                }
            }
            let (t, s, sets) = (tmp.clone(), source.to_owned(), sets.to_vec());
            let staged = tokio::task::spawn_blocking(move || {
                apply_config_sets(&t, &sets)?;
                scan(&t, &s)
            })
            .await
            .map_err(|e| CtlError::Other(format!("stage: {e}")))??;
            let app = staged.manifest.name.clone();
            let fin = stage_dir(&self.state_dir, &app, &staged.tree);
            if fin.is_dir() {
                let _ = std::fs::remove_dir_all(&tmp);
            } else {
                mkdir_private(fin.parent().unwrap_or(&root))?;
                std::fs::rename(&tmp, &fin)?;
            }
            let mut staged = staged;
            let base = staged.dir.clone();
            staged.dir = fin.clone();
            for p in staged.chunks.values_mut() {
                if let Ok(rel) = p.strip_prefix(&base) {
                    *p = fin.join(rel);
                }
            }
            Ok::<_, CtlError>(staged)
        }
        .await;
        let _ = std::fs::remove_dir_all(&tmp);
        let staged = res?;
        let app = &staged.manifest.name;
        let mut rec = load_record(&self.state_dir, app);
        rec.staged = staged.tree.clone();
        save_record(&self.state_dir, app, &rec, &self.placed_trees(app))?;
        tracing::info!(%app, tree = %&staged.tree[..8], files = staged.files.len(), bytes = staged.bytes, "fleetctl: staged");
        Ok(staged)
    }

    /// Trees the newest placement refers to for `app` (kept in the cache).
    pub(crate) fn placed_trees(&self, app: &str) -> BTreeSet<String> {
        self.placement().and_then(|(_, p)| p.apps.get(app).cloned()).map(|ap| std::iter::once(ap.bundle.clone()).chain(ap.bundle_by_node.values().cloned()).filter(|t| !t.is_empty()).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_need_a_full_sha() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(parse_source(&format!("git+https://h/r.git#{sha}")).unwrap(), Source::Git { url: "https://h/r.git".into(), sha: sha.into() });
        assert!(matches!(parse_source(&format!("git+ssh://git@h/r#{}", sha.to_uppercase())).unwrap(), Source::Git { sha: s, .. } if s == sha));
        for bad in ["git+https://h/r#main", "git+https://h/r#v1.0", "git+https://h/r#0123456", "git+https://h/r", "git+http://h/r#0123456789abcdef0123456789abcdef01234567"] {
            let e = parse_source(bad).unwrap_err().to_string();
            assert!(e.contains("pin a full commit sha") || e.contains("git+https://"), "{bad}: {e}");
        }
        assert_eq!(parse_source("./x").unwrap(), Source::Dir("./x".into()));
    }

    #[test]
    fn globs_are_linear() {
        assert!(glob("a?c", "abc") && glob("*.l?g", "x.log") && glob("a*b*c", "aXbYbZc") && !glob("a*c", "abcd"));
        let t = std::time::Instant::now();
        assert!(!glob(&format!("{}b", "*a".repeat(40)), &"a".repeat(200)));
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn ignore_rules() {
        let ig = Ignore::new("# c\n*.log\nbuild/\n/top.txt\ndocs/*.tmp\n");
        let f = |p: &str, d: bool| ig.ignored(&p.split('/').collect::<Vec<_>>(), d);
        assert!(f(".git", true) && f("sub/.git", true));
        assert!(f("node_modules/.cache", true) && f("web/node_modules/.cache", true) && !f("node_modules", true));
        assert!(f("a.log", false) && f("x/y/a.log", false) && !f("a.logs", false));
        assert!(f("build", true) && !f("build", false));
        assert!(f("top.txt", false) && !f("sub/top.txt", false));
        assert!(f("docs/a.tmp", false) && !f("x/docs/a.tmp", false));
    }

    #[test]
    fn tree_sha_matches_the_documented_format() {
        let files = vec![
            BundleEntry { path: "b".into(), mode: 0o644, size: 1, chunks: vec!["bb".into()] },
            BundleEntry { path: "a".into(), mode: 0o755, size: 2, chunks: vec!["a1".into(), "a2".into()] },
        ];
        assert_eq!(tree_sha(&files), sha256_hex(b"a\x00493\x002\x00a1,a2\nb\x00420\x001\x00bb\n"));
    }
}
