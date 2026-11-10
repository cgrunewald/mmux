//! Hook bundles (docs/relay.html "hook.toml"; harness/CONTRACTS.md "hook.toml",
//! "Methods"): `<data_dir>/hooks/<name>/hook.toml` plus scripts, each one
//! [`BusSink`]; `hook.install` / `hook.list` / `hook.remove` for hook and
//! plugin bundles (plugins go through the plugin host's own install path).
//!
//! ```text
//!  bus.deliver ─► HookSink (on / serve) ─► admit (≤ 4 running + ≤ 64 queued, else Busy)
//!                   │                         └─► spawn run[] in its own process group
//!                   │                              cwd = bundle · env MMUX_BUS_* (incl. HOPS) · PATH = daemon dir first
//!                   │                              stdin = data JSON · stdout ≤ 256 KiB = reply
//!                   │                              exit ≠ 0 → error + stderr tail (2 KiB)
//!                   │                              timeout → killpg(SIGKILL) → Timeout
//!                   ├─ signal(): admitted, then runs in the background (output ignored)
//!                   └─ request(): awaits the run; stdout JSON (else a string) is the reply
//!
//!  hook.install ─► name / size / sha / path checks ─► write <root>/.tmp-<name>-<n>/
//!                  (modes kept, .mmux-bundle.json) ─► rename over <root>/<name>
//!                  hook:   reload ─► bus.set_sinks("hooks")
//!                  plugin: PluginHost::install(staging) ─► bus.set_sinks("plugins")
//! ```
//!
//! Process containment is the plugin host's ([`mmux_plugin_host::process`]):
//! a new process group, RLIMIT_CORE = 0, RLIMIT_CPU ≈ the timeout, killpg on timeout.
//! Bus `data` is user data: it is never logged.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, RwLock, Weak,
    },
    time::Duration,
};

use async_trait::async_trait;
use mmux_plugin_host::{
    convert::{json_to_mp, mp_to_json},
    manifest::{valid_name, Manifest},
    process,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    methods::{Call, Empty},
    relay::{
        bundle_sha256, pattern_valid, BundleKind, BusKind, BusMsg, HookInfo, HookInstallParams, HookListResult,
        MAX_BUNDLE_BYTES,
    },
    value::{to_value, Value},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};

use crate::{bus::BusSink, daemon::Daemon};

/// Manifest file of a hook bundle.
pub const HOOK_FILE: &str = "hook.toml";
/// Install record inside an installed bundle dir (`{name, kind, sha256}`).
pub const BUNDLE_FILE: &str = ".mmux-bundle.json";
/// Largest stdout a hook may write (its reply).
pub const MAX_STDOUT: usize = 256 * 1024;
/// How much of stderr ends up in an error.
pub const STDERR_TAIL: usize = 2 * 1024;
/// Runs at once per hook.
pub const MAX_CONCURRENT: usize = 4;
/// Runs waiting per hook before `Busy`.
pub const MAX_QUEUED: usize = 64;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// Longest bundle-relative path, and deepest nesting.
const MAX_PATH_LEN: usize = 256;
const MAX_PATH_DEPTH: usize = 16;

fn rpc(code: ErrorCode, msg: impl Into<String>) -> RpcError { RpcError::new(code, msg) }

// ------------------------------------------------------------------ manifest

/// `hook.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HookManifest {
    pub name: String,
    /// Signal patterns this hook runs for.
    pub on: Vec<String>,
    /// Request patterns this hook answers.
    pub serve: Vec<String>,
    /// argv; a relative `argv[0]` with a `/` is bundle-relative, a bare name uses `PATH`.
    pub run: Vec<String>,
    pub timeout_ms: u64,
}

impl Default for HookManifest {
    fn default() -> Self {
        Self { name: String::new(), on: vec![], serve: vec![], run: vec![], timeout_ms: DEFAULT_TIMEOUT_MS }
    }
}

impl HookManifest {
    pub fn parse(text: &str) -> Result<HookManifest, String> {
        let m: HookManifest = toml::from_str(text).map_err(|e| format!("{HOOK_FILE}: {e}"))?;
        if !valid_name(&m.name) {
            return Err(format!("bad hook name `{}` (want [a-z0-9][a-z0-9._-]*)", m.name));
        }
        if m.run.first().is_none_or(|p| p.is_empty()) {
            return Err("run must name a program".into());
        }
        if let Some(p) = m.on.iter().chain(&m.serve).find(|p| !pattern_valid(p)) {
            return Err(format!("bad pattern `{p}`"));
        }
        if m.timeout_ms == 0 || m.timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!("timeout_ms must be 1..={MAX_TIMEOUT_MS}"));
        }
        Ok(m)
    }
}

/// `.mmux-bundle.json`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
struct BundleRecord {
    name: String,
    kind: BundleKind,
    sha256: String,
}

fn read_record(dir: &Path) -> Option<BundleRecord> {
    serde_json::from_slice(&std::fs::read(dir.join(BUNDLE_FILE)).ok()?).ok()
}

// ------------------------------------------------------------------ hooks

/// What a running hook needs from the daemon (socket, node name), bound late:
/// `Hooks` is built before the `Daemon` that owns it.
#[derive(Default)]
struct Ctx {
    daemon: Mutex<Weak<Daemon>>,
}

impl Ctx {
    fn socket_and_node(&self) -> (String, String) {
        match self.daemon.lock().unwrap().upgrade() {
            Some(d) => (d.cfg.socket.to_string_lossy().into_owned(), d.bus.node()),
            None => (crate::open::cli_socket().to_string_lossy().into_owned(), String::new()),
        }
    }
}

pub struct Hooks {
    data_dir: PathBuf,
    ctx: Arc<Ctx>,
    loaded: RwLock<Vec<Arc<HookSink>>>,
    /// Serializes install / remove.
    edit: tokio::sync::Mutex<()>,
}

impl Hooks {
    /// Load every `<data_dir>/hooks/*/hook.toml` (bad ones are skipped with a warning).
    pub fn load(data_dir: &Path) -> Arc<Hooks> {
        let h = Hooks {
            data_dir: data_dir.to_path_buf(),
            ctx: Arc::default(),
            loaded: RwLock::new(vec![]),
            edit: tokio::sync::Mutex::new(()),
        };
        h.reload();
        Arc::new(h)
    }

    /// `<data_dir>/hooks`.
    pub fn dir(&self) -> PathBuf { self.data_dir.join("hooks") }

    /// Give running hooks the daemon's socket and node name (`MMUXD_SOCKET`, `MMUX_NODE`).
    pub fn bind(&self, daemon: &Arc<Daemon>) { *self.ctx.daemon.lock().unwrap() = Arc::downgrade(daemon); }

    /// One sink per valid hook, in name order.
    pub fn sinks(&self) -> Vec<Arc<dyn BusSink>> {
        self.loaded.read().unwrap().iter().map(|s| s.clone() as Arc<dyn BusSink>).collect()
    }

    /// Re-read the hooks dir. A hook whose manifest and sha did not change keeps
    /// its sink (and with it its running / queued count).
    pub fn reload(&self) {
        let dir = self.dir();
        let mut found = vec![];
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                let Some(fname) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else { continue };
                if fname.starts_with('.') || !p.is_dir() || !p.join(HOOK_FILE).exists() {
                    continue;
                }
                let m = match std::fs::read_to_string(p.join(HOOK_FILE)).map_err(|e| e.to_string()).and_then(|t| HookManifest::parse(&t)) {
                    Ok(m) if m.name == fname => m,
                    Ok(m) => {
                        tracing::warn!(hook = %fname, manifest_name = %m.name, "hook: dir name differs from the manifest name; skipped");
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(hook = %fname, dir = %p.display(), err = %e, "hook: bad manifest; skipped");
                        continue;
                    }
                };
                let sha = read_record(&p).map(|r| r.sha256).unwrap_or_default();
                found.push((p, m, sha));
            }
        }
        let mut loaded = self.loaded.write().unwrap();
        let next: Vec<Arc<HookSink>> = found
            .into_iter()
            .map(|(dir, m, sha)| {
                loaded.iter().find(|s| s.dir == dir && s.m == m && s.sha == sha).cloned().unwrap_or_else(|| {
                    Arc::new(HookSink {
                        m,
                        dir,
                        sha,
                        ctx: self.ctx.clone(),
                        sem: Arc::new(Semaphore::new(MAX_CONCURRENT)),
                        in_flight: Arc::new(AtomicUsize::new(0)),
                    })
                })
            })
            .collect();
        let names: Vec<&str> = next.iter().map(|s| s.m.name.as_str()).collect();
        tracing::debug!(count = next.len(), hooks = ?names, "hooks: loaded");
        *loaded = next;
    }

    /// `hook.list`, `hook.install`, `hook.remove`. After a change the bus gets
    /// fresh sinks (`"hooks"`, or `"plugins"` for plugin bundles).
    pub async fn call(&self, daemon: &Arc<Daemon>, call: Call) -> Result<Value, RpcError> {
        self.bind(daemon);
        let enc = |v: &dyn ErasedSer| v.value();
        match call {
            Call::HookList(_) => enc(&HookListResult { hooks: self.list(daemon) }),
            Call::HookInstall(p) => {
                let _g = self.edit.lock().await;
                let (name, kind, files) = (p.name.clone(), p.kind, p.files.len());
                let bytes: usize = p.files.iter().map(|f| f.bytes.len()).sum();
                let r = match p.kind {
                    BundleKind::Hook => self.install_hook(daemon, p).await,
                    BundleKind::Plugin => self.install_plugin(daemon, p).await,
                };
                match &r {
                    Ok(i) => tracing::info!(hook = %name, kind = ?kind, files, bytes, sha256 = %i.sha256, "hook.install: installed"),
                    Err(e) => tracing::warn!(hook = %name, kind = ?kind, files, bytes, err = %e.message, "hook.install: failed"),
                }
                enc(&r?)
            }
            Call::HookRemove(p) => {
                let _g = self.edit.lock().await;
                match self.remove(daemon, &p.name).await {
                    Ok(()) => tracing::info!(hook = %p.name, "hook.remove: removed"),
                    Err(e) => {
                        tracing::warn!(hook = %p.name, err = %e.message, "hook.remove: failed");
                        return Err(e);
                    }
                }
                enc(&Empty {})
            }
            c => Err(rpc(ErrorCode::UnknownMethod, format!("{} is not a hook call", c.method()))),
        }
    }

    fn list(&self, daemon: &Daemon) -> Vec<HookInfo> {
        let mut out: Vec<HookInfo> = self.loaded.read().unwrap().iter().map(|s| s.info()).collect();
        let pdir = daemon.plugins.config().plugins_dir.clone();
        if let Ok(rd) = std::fs::read_dir(&pdir) {
            for e in rd.flatten() {
                let p = e.path();
                let hidden = p.file_name().and_then(|n| n.to_str()).is_none_or(|n| n.starts_with('.'));
                if hidden {
                    continue;
                }
                if let Some(r) = read_record(&p).filter(|r| r.kind == BundleKind::Plugin) {
                    out.push(plugin_info(&p, r.sha256));
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then((a.kind as u8).cmp(&(b.kind as u8))));
        out
    }

    async fn install_hook(&self, daemon: &Arc<Daemon>, p: HookInstallParams) -> Result<HookInfo, RpcError> {
        check_bundle(&p)?;
        let m = p
            .files
            .iter()
            .find(|f| f.path == HOOK_FILE)
            .ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("bundle has no {HOOK_FILE}")))
            .and_then(|f| HookManifest::parse(&String::from_utf8_lossy(&f.bytes)).map_err(|e| rpc(ErrorCode::InvalidParams, e)))?;
        if m.name != p.name {
            return Err(rpc(ErrorCode::InvalidParams, format!("{HOOK_FILE} names `{}`, bundle is `{}`", m.name, p.name)));
        }
        let root = self.dir();
        let dst = root.join(&p.name);
        if read_record(&dst).is_some_and(|r| r.sha256 == p.sha256 && r.kind == BundleKind::Hook) {
            if let Some(s) = self.loaded.read().unwrap().iter().find(|s| s.m.name == p.name) {
                return Ok(s.info()); // same sha: no-op
            }
        }
        let name = p.name.clone();
        blocking(move || {
            let staging = stage(&root, &p)?;
            commit(&root, &staging, &name).map_err(|e| {
                let _ = std::fs::remove_dir_all(&staging);
                rpc(ErrorCode::Internal, format!("install: {e}"))
            })
        })
        .await?;
        self.reload();
        daemon.bus.set_sinks("hooks", self.sinks());
        let info = self.loaded.read().unwrap().iter().find(|s| s.m.name == m.name).map(|s| s.info());
        info.ok_or_else(|| rpc(ErrorCode::Internal, format!("hook `{}` did not load after install", m.name)))
    }

    async fn install_plugin(&self, daemon: &Arc<Daemon>, p: HookInstallParams) -> Result<HookInfo, RpcError> {
        check_bundle(&p)?;
        let root = daemon.plugins.config().plugins_dir.clone();
        let dst = root.join(&p.name);
        if let Some(r) = read_record(&dst).filter(|r| r.sha256 == p.sha256 && r.kind == BundleKind::Plugin) {
            return Ok(plugin_info(&dst, r.sha256)); // same sha: no-op
        }
        let name = p.name.clone();
        let staging = {
            let root = root.clone();
            blocking(move || {
                let staging = stage(&root, &p)?;
                match Manifest::load(&staging) {
                    Ok(m) if m.name == name => Ok(staging),
                    Ok(m) => {
                        let _ = std::fs::remove_dir_all(&staging);
                        Err(rpc(ErrorCode::InvalidParams, format!("plugin.toml names `{}`, bundle is `{name}`", m.name)))
                    }
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&staging);
                        Err(rpc(ErrorCode::InvalidParams, e.to_string()))
                    }
                }
            })
            .await?
        };
        // The plugin host's own install path: copy (modes kept) + atomic commit + registry update.
        let r = daemon.plugins.install(&staging.to_string_lossy()).await;
        if let Err(e) = std::fs::remove_dir_all(&staging) {
            tracing::debug!(err = %e, "hook.install: staging dir cleanup");
        }
        r?;
        daemon.bus.set_sinks("plugins", crate::busplugins::plugin_sinks(&daemon.plugins));
        let sha = read_record(&dst).map(|r| r.sha256).unwrap_or_default();
        Ok(plugin_info(&dst, sha))
    }

    async fn remove(&self, daemon: &Arc<Daemon>, name: &str) -> Result<(), RpcError> {
        if !valid_name(name) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad bundle name `{name}`")));
        }
        let hdir = self.dir().join(name);
        if hdir.join(HOOK_FILE).exists() || read_record(&hdir).is_some() {
            let root = self.dir();
            let n = name.to_owned();
            blocking(move || discard(&root, &n).map_err(|e| rpc(ErrorCode::Internal, format!("remove: {e}")))).await?;
            self.reload();
            daemon.bus.set_sinks("hooks", self.sinks());
            return Ok(());
        }
        let root = daemon.plugins.config().plugins_dir.clone();
        if read_record(&root.join(name)).is_some_and(|r| r.kind == BundleKind::Plugin) {
            if let Err(e) = daemon.plugins.disable(name).await {
                if e.code != ErrorCode::NotFound {
                    return Err(e);
                }
            }
            let n = name.to_owned();
            blocking(move || discard(&root, &n).map_err(|e| rpc(ErrorCode::Internal, format!("remove: {e}")))).await?;
            daemon.plugins.load_dir().await;
            daemon.bus.set_sinks("plugins", crate::busplugins::plugin_sinks(&daemon.plugins));
            return Ok(());
        }
        Err(rpc(ErrorCode::NotFound, format!("no bundle `{name}`")))
    }
}

/// Lets `call` encode either result type through one closure.
trait ErasedSer {
    fn value(&self) -> Result<Value, RpcError>;
}

impl<T: Serialize> ErasedSer for T {
    fn value(&self) -> Result<Value, RpcError> { to_value(self).map_err(|e| e.to_rpc()) }
}

fn plugin_info(dir: &Path, sha256: String) -> HookInfo {
    let (name, on) = match Manifest::load(dir) {
        Ok(m) => (m.name, m.activation.iter().filter_map(|a| a.strip_prefix("signal:")).map(str::to_owned).collect()),
        Err(_) => (dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), vec![]),
    };
    HookInfo { name, kind: BundleKind::Plugin, sha256, on, serve: vec![] }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, RpcError> + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?
}

// ------------------------------------------------------------------ install

/// A bundle-relative path: `seg(/seg)*`, no empty / `.` / `..` segments, no leading `/`.
pub fn safe_rel_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= MAX_PATH_LEN
        && !p.contains('\0')
        && p.split('/').count() <= MAX_PATH_DEPTH
        && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
        && p != BUNDLE_FILE
}

/// Name, size, sha and path checks (no disk access).
fn check_bundle(p: &HookInstallParams) -> Result<(), RpcError> {
    if !valid_name(&p.name) {
        return Err(rpc(ErrorCode::InvalidParams, format!("bad bundle name `{}`", p.name)));
    }
    let total: usize = p.files.iter().map(|f| f.bytes.len()).sum();
    if total > MAX_BUNDLE_BYTES {
        return Err(rpc(ErrorCode::InvalidParams, format!("bundle is {total} bytes (max {MAX_BUNDLE_BYTES})")));
    }
    if let Some(f) = p.files.iter().find(|f| !safe_rel_path(&f.path)) {
        return Err(rpc(ErrorCode::InvalidParams, format!("unsafe path `{}`", f.path)));
    }
    let sha = bundle_sha256(&p.files);
    if !sha.eq_ignore_ascii_case(&p.sha256) {
        return Err(rpc(ErrorCode::InvalidParams, format!("sha256 mismatch: bundle is {sha}")));
    }
    Ok(())
}

fn unique() -> String { ulid::Ulid::new().to_string().to_lowercase() }

/// Write the bundle into a fresh `<root>/.tmp-<name>-<n>` (dot dirs are never
/// loaded). Files are created new (a duplicate or file/dir clash fails), modes
/// are kept (permission bits only), and every parent must resolve inside the
/// staging dir, so no symlink can redirect a write.
fn stage(root: &Path, p: &HookInstallParams) -> Result<PathBuf, RpcError> {
    let io = |e: std::io::Error| rpc(ErrorCode::Internal, format!("install: {e}"));
    std::fs::create_dir_all(root).map_err(io)?;
    let staging = root.join(format!(".tmp-{}-{}", p.name, unique()));
    std::fs::create_dir(&staging).map_err(io)?;
    let res = (|| {
        let base = staging.canonicalize().map_err(io)?;
        for f in &p.files {
            let dst = staging.join(&f.path);
            let parent = dst.parent().unwrap_or(&staging);
            std::fs::create_dir_all(parent).map_err(|e| rpc(ErrorCode::InvalidParams, format!("`{}`: {e}", f.path)))?;
            if !parent.canonicalize().map_err(io)?.starts_with(&base) {
                return Err(rpc(ErrorCode::InvalidParams, format!("unsafe path `{}`", f.path)));
            }
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dst)
                .map_err(|e| rpc(ErrorCode::InvalidParams, format!("`{}`: {e}", f.path)))?;
            out.write_all(&f.bytes).map_err(io)?;
            let mode = match f.mode & 0o777 {
                0 => 0o644,
                m => m,
            };
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode)).map_err(io)?;
        }
        let rec = BundleRecord { name: p.name.clone(), kind: p.kind, sha256: p.sha256.to_lowercase() };
        std::fs::write(staging.join(BUNDLE_FILE), serde_json::to_vec_pretty(&rec).expect("record serializes")).map_err(io)?;
        Ok(())
    })();
    match res {
        Ok(()) => Ok(staging),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// Replace `<root>/<name>` with `staging`. An existing dir is swapped in one
/// step (`renamex_np(RENAME_SWAP)` / `renameat2(RENAME_EXCHANGE)`), so
/// `<root>/<name>` is always the whole old or the whole new bundle; where the
/// filesystem cannot swap, the old dir is renamed aside first.
fn commit(root: &Path, staging: &Path, name: &str) -> std::io::Result<PathBuf> {
    let dst = root.join(name);
    if dst.exists() && swap(staging, &dst).is_ok() {
        let _ = std::fs::remove_dir_all(staging); // now holds the old bundle
        return Ok(dst);
    }
    if dst.exists() {
        let old = root.join(format!(".old-{name}-{}", unique()));
        std::fs::rename(&dst, &old)?;
        if let Err(e) = std::fs::rename(staging, &dst) {
            let _ = std::fs::rename(&old, &dst);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(old);
    } else {
        std::fs::rename(staging, &dst)?;
    }
    Ok(dst)
}

/// Atomically exchange two paths.
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let ca = CString::new(a.as_os_str().as_bytes())?;
    let cb = CString::new(b.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    // SAFETY: two valid NUL-terminated paths.
    let rc = unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_SWAP) };
    #[cfg(target_os = "linux")]
    // SAFETY: two valid NUL-terminated paths; renameat2 via syscall works on glibc and musl.
    let rc = unsafe {
        libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, ca.as_ptr(), libc::AT_FDCWD, cb.as_ptr(), libc::RENAME_EXCHANGE) as libc::c_int
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let rc = {
        let _ = (&ca, &cb);
        return Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn discard(root: &Path, name: &str) -> std::io::Result<()> {
    let old = root.join(format!(".old-{name}-{}", unique()));
    std::fs::rename(root.join(name), &old)?;
    std::fs::remove_dir_all(old)
}

// ------------------------------------------------------------------ runner

/// One loaded hook.
pub struct HookSink {
    m: HookManifest,
    dir: PathBuf,
    sha: String,
    ctx: Arc<Ctx>,
    sem: Arc<Semaphore>,
    /// Running + waiting.
    in_flight: Arc<AtomicUsize>,
}

/// One admitted run; frees its place on drop.
struct Admit(Arc<AtomicUsize>);

impl Drop for Admit {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

impl HookSink {
    fn info(&self) -> HookInfo {
        HookInfo { name: self.m.name.clone(), kind: BundleKind::Hook, sha256: self.sha.clone(), on: self.m.on.clone(), serve: self.m.serve.clone() }
    }

    fn admit(&self) -> Result<Admit, RpcError> {
        if self.in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_CONCURRENT + MAX_QUEUED {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(rpc(ErrorCode::Busy, format!("hook `{}`: {MAX_CONCURRENT} running and {MAX_QUEUED} queued", self.m.name)));
        }
        Ok(Admit(self.in_flight.clone()))
    }

    async fn run(&self, admit: Admit, msg: &BusMsg) -> Result<Value, RpcError> {
        run_admitted(&self.sem, admit, &self.m, &self.dir, &self.ctx, msg).await
    }
}

#[async_trait]
impl BusSink for HookSink {
    fn name(&self) -> String { format!("hook:{}", self.m.name) }
    fn on(&self) -> Vec<String> { self.m.on.clone() }
    fn serve(&self) -> Vec<String> { self.m.serve.clone() }

    /// Admits and returns at once; the run happens in the background.
    async fn signal(&self, msg: &BusMsg) {
        let admit = match self.admit() {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(hook = %self.m.name, req = %msg.id, topic = %msg.topic, err = %e.message, "hook: busy; dropped a signal");
                return;
            }
        };
        let (sem, m, dir, ctx, msg) = (self.sem.clone(), self.m.clone(), self.dir.clone(), self.ctx.clone(), msg.clone());
        tokio::spawn(async move {
            if let Err(e) = run_admitted(&sem, admit, &m, &dir, &ctx, &msg).await {
                tracing::debug!(hook = %m.name, req = %msg.id, topic = %msg.topic, err = %e.message, "hook: signal run failed");
            }
        });
    }

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let admit = self.admit()?;
        self.run(admit, msg).await
    }
}

/// Wait for one of the [`MAX_CONCURRENT`] places, then run.
async fn run_admitted(sem: &Semaphore, _admit: Admit, m: &HookManifest, dir: &Path, ctx: &Ctx, msg: &BusMsg) -> Result<Value, RpcError> {
    let _permit = sem.acquire().await.map_err(|_| rpc(ErrorCode::Internal, "hook closed"))?;
    run_hook(m, dir, ctx, msg).await
}

/// Read up to `cap` bytes, then drain the rest (so the writer never blocks).
/// Returns `(bytes, overflowed)`.
async fn read_capped(mut r: impl AsyncRead + Unpin, cap: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    let mut over = false;
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) if !over && out.len() + n <= cap => out.extend_from_slice(&buf[..n]),
            Ok(_) => over = true,
        }
    }
    (out, over)
}

/// Read everything, keep the last `tail` bytes.
async fn read_tail(mut r: impl AsyncRead + Unpin, tail: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 8 * 1024];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > 2 * tail {
                    out.drain(..out.len() - tail);
                }
            }
        }
    }
    if out.len() > tail {
        out.drain(..out.len() - tail);
    }
    out
}

fn program(dir: &Path, argv0: &str) -> PathBuf {
    let p = Path::new(argv0);
    if p.is_absolute() || !argv0.contains('/') {
        p.to_path_buf() // absolute, or a bare name for PATH lookup
    } else {
        dir.join(p)
    }
}

fn path_env() -> String {
    let own = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let rest = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    match own {
        Some(d) => format!("{}:{rest}", d.display()),
        None => rest,
    }
}

/// One hook run, inside a `hook` span (hook, topic, req, kind): debug on start, info on a clean
/// exit, warn on a failure / timeout, each with `dur_ms` (and `exit`). Never logs data, stdout or stderr.
async fn run_hook(m: &HookManifest, dir: &Path, ctx: &Ctx, msg: &BusMsg) -> Result<Value, RpcError> {
    use tracing::Instrument as _;
    let kind = match msg.kind {
        BusKind::Signal => "signal",
        BusKind::Request => "request",
    };
    let span = tracing::info_span!("hook", hook = %m.name, topic = %msg.topic, req = %msg.id, kind);
    run_hook_inner(m, dir, ctx, msg).instrument(span).await
}

async fn run_hook_inner(m: &HookManifest, dir: &Path, ctx: &Ctx, msg: &BusMsg) -> Result<Value, RpcError> {
    let t0 = std::time::Instant::now();
    let dur_ms = || t0.elapsed().as_millis() as u64;
    let (socket, node) = ctx.socket_and_node();
    let kind = match msg.kind {
        BusKind::Signal => "signal",
        BusKind::Request => "request",
    };
    let env: Vec<(String, String)> = [
        ("MMUX_BUS_ID", msg.id.clone()),
        ("MMUX_BUS_TOPIC", msg.topic.clone()),
        ("MMUX_BUS_FROM", msg.from.clone()),
        ("MMUX_BUS_KIND", kind.to_owned()),
        // `mmux signal` in the hook carries it on, so republish loops die at MAX_HOPS.
        ("MMUX_BUS_HOPS", msg.hops.to_string()),
        ("MMUX_NODE", node),
        ("MMUXD_SOCKET", socket),
        ("PATH", path_env()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let timeout = Duration::from_millis(m.timeout_ms);
    let limits = process::ProcLimits { memory_bytes: 0, cpu_secs: m.timeout_ms.div_ceil(1000) + 1, address_space_bytes: None };
    let mut child = process::spawn(&program(dir, &m.run[0]), &m.run[1..], dir, &env, limits).map_err(|e| {
        tracing::warn!(argv0 = %m.run[0], err = %e, "hook: spawn failed");
        rpc(ErrorCode::Internal, format!("hook `{}`: spawn {}: {e}", m.name, m.run[0]))
    })?;
    let pid = child.id().unwrap_or(0);
    tracing::debug!(argv0 = %m.run[0], args = m.run.len() - 1, pid, timeout_ms = m.timeout_ms, "hook: started");
    let input = serde_json::to_vec(&mp_to_json(&msg.data)).unwrap_or_else(|_| b"null".to_vec());
    let stdin = child.stdin.take();
    let feed = tokio::spawn(async move {
        if let Some(mut w) = stdin {
            let _ = w.write_all(&input).await; // a hook may ignore stdin (EPIPE)
            let _ = w.shutdown().await;
        }
    });
    let out = tokio::spawn(read_capped(child.stdout.take().expect("piped"), MAX_STDOUT));
    let err = tokio::spawn(read_tail(child.stderr.take().expect("piped"), STDERR_TAIL));
    let done = tokio::time::timeout(timeout, async {
        let status = child.wait().await;
        // stdout EOF also waits for grandchildren that kept the pipe open
        let (out, over) = out.await.unwrap_or_default();
        (status, out, over)
    })
    .await;
    let Ok((status, stdout, over)) = done else {
        process::kill_group(pid);
        let _ = child.kill().await;
        feed.abort();
        err.abort();
        tracing::warn!(pid, timeout_ms = m.timeout_ms, dur_ms = dur_ms(), "hook: timed out; process group killed");
        return Err(rpc(ErrorCode::Timeout, format!("hook `{}` timed out after {} ms", m.name, m.timeout_ms)));
    };
    feed.abort();
    let stderr = err.await.unwrap_or_default();
    let status = status.map_err(|e| {
        tracing::warn!(pid, err = %e, dur_ms = dur_ms(), "hook: wait failed");
        rpc(ErrorCode::Internal, format!("hook `{}`: wait: {e}", m.name))
    })?;
    if !status.success() {
        {
            use std::os::unix::process::ExitStatusExt as _;
            tracing::warn!(pid, exit = ?status.code(), signal = ?status.signal(), stderr_bytes = stderr.len(), dur_ms = dur_ms(), "hook: failed");
        }
        let why = match status.code() {
            Some(c) => format!("exit {c}"),
            None => "killed by a signal".to_owned(),
        };
        let tail = String::from_utf8_lossy(&stderr);
        return Err(rpc(ErrorCode::Internal, format!("hook `{}` failed ({why}): {}", m.name, tail.trim_end())));
    }
    if over {
        tracing::warn!(pid, max_bytes = MAX_STDOUT, dur_ms = dur_ms(), "hook: reply over the stdout cap");
        return Err(rpc(ErrorCode::Internal, format!("hook `{}`: reply over {MAX_STDOUT} bytes", m.name)));
    }
    tracing::info!(pid, exit = 0, bytes = stdout.len(), dur_ms = dur_ms(), "hook: finished");
    Ok(parse_reply(&stdout))
}

/// stdout → reply: JSON if it parses, else the text (trailing newline trimmed); empty → nil.
pub fn parse_reply(stdout: &[u8]) -> Value {
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return Value::Nil;
    }
    match serde_json::from_slice::<serde_json::Value>(stdout) {
        Ok(j) => json_to_mp(&j),
        Err(_) => Value::from(String::from_utf8_lossy(stdout).trim_end_matches(['\n', '\r']).to_owned()),
    }
}
