//! `file.put.*` (CONTRACTS §10): chunked, sha256-checked uploads into this
//! machine's paste dir, so a ⌘V / drop of an image on the Mac becomes a path
//! the pane's program can open.
//!
//! ```text
//! file.put.begin{name,size,sha256,mime} ─▶ have? → path (skip bytes) : .<upload>.part (0600, O_EXCL)
//! file.put.chunk{offset = bytes so far, data: bin} ─▶ append (in order, else InvalidParams)
//! file.put.commit ─▶ size + sha256 check ─▶ rename to <sha8>-<safe>.<ext> ─▶ FilePutResult{path}
//! file.put.abort / idle UPLOAD_IDLE_MS / connection gone ─▶ delete the part
//! ```
//!
//! - Dir ([`paste_dir`]): macOS `~/Library/Caches/mmux/paste`, else
//!   `$XDG_CACHE_HOME/mmux/paste` or `~/.cache/mmux/paste`; mode `0700`, never
//!   a symlink. Nothing from the wire becomes a path: upload ids are ours and
//!   only looked up, names go through [`safe_name`].
//! - Chunks run as concurrent request tasks, so a chunk that arrives a little
//!   ahead of its predecessor (≤ `MAX_IN_FLIGHT` chunks ahead) waits up to
//!   [`REORDER_WAIT_MS`] for it; anything else out of order is `InvalidParams`.
//! - Cleanup ([`cleanup`]) runs on the first `file.put` after start, then
//!   hourly: files older than `[paste] keep_days`, then oldest-first down to
//!   [`MAX_DIR_BYTES`]; stale partials too. It is lazy so a daemon that never
//!   receives a file never touches the cache dir.

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, SystemTime},
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    files::{FileCall, FilePutBeginParams, FilePutBeginResult, FilePutChunkParams, FilePutResult, CHUNK, MAX_FILE, MAX_IN_FLIGHT, MAX_UPLOADS, UPLOAD_IDLE_MS},
    methods::Empty,
    value::Value,
};
use sha2::{Digest, Sha256};

use crate::{
    daemon::{ok, rpc},
    server::ConnCtx,
    Daemon,
};

/// `true` once uploads work: the daemon then advertises `caps::FILES`.
pub const IMPLEMENTED: bool = true;

/// The paste dir is trimmed oldest-first to this size (§13.8).
pub const MAX_DIR_BYTES: u64 = 512 * 1024 * 1024;
/// How long a chunk that is ahead of the bytes written waits for the earlier ones.
pub const REORDER_WAIT_MS: u64 = 1_000;
/// Cleanup period after the first run.
const CLEANUP_EVERY: Duration = Duration::from_secs(3600);
/// Idle-upload sweep period.
const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// Longest `<safe>` part of a file name.
const MAX_SAFE: usize = 64;

/// Where pasted files land on this machine (CONTRACTS §10 rule 1).
pub fn paste_dir() -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        crate::paths::home().join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| crate::paths::home().join(".cache"))
    };
    base.join("mmux/paste")
}

/// File extension for a mime type (`image/png` → `png`); `None` = keep the name's.
pub fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/tiff" => "tiff",
        "image/heic" => "heic",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "application/json" => "json",
        "application/zip" => "zip",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        _ => return None,
    })
}

/// `name` reduced to `[A-Za-z0-9._-]`, no leading dots/dashes, ≤ 64 bytes,
/// `paste` when nothing is left, extension forced from `mime` when known
/// (CONTRACTS §10 rule 2). `../../etc/passwd` + `image/png` → `etcpasswd.png`.
pub fn safe_name(name: &str, mime: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    let kept = kept.trim_start_matches(['.', '-']).trim_end_matches('.');
    let (stem, ext) = match ext_for_mime(mime) {
        Some(e) => (kept.rsplit_once('.').map_or(kept, |(s, _)| s).trim_end_matches('.'), Some(e.to_owned())),
        None => match kept.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e.chars().take(16).collect())),
            _ => (kept, None),
        },
    };
    let stem = if stem.is_empty() { "paste" } else { stem };
    let room = MAX_SAFE.saturating_sub(ext.as_ref().map_or(0, |e| e.len() + 1)).max(1);
    let stem = &stem[..stem.len().min(room)]; // ASCII only: any byte index is a char boundary
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_owned(),
    }
}

/// What [`cleanup`] removed (file names).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Cleaned {
    pub expired: Vec<String>,
    pub trimmed: Vec<String>,
    pub partials: Vec<String>,
}

/// CONTRACTS §10 rule 4: delete regular files older than `keep_days`
/// (`0` = no age limit), then oldest-first until the rest is ≤ `cap` bytes;
/// `.part` files idle longer than `UPLOAD_IDLE_MS` go too. Symlinks and other
/// non-regular entries are left alone (never followed).
pub fn cleanup(dir: &Path, now: SystemTime, keep_days: u32, cap: u64) -> Cleaned {
    let mut out = Cleaned::default();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    let age = |m: &std::fs::Metadata| m.modified().ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
    let keep = Duration::from_secs(u64::from(keep_days) * 86_400);
    let mut live: Vec<(SystemTime, u64, String)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        if !m.file_type().is_file() {
            continue;
        }
        if name.starts_with('.') && name.ends_with(".part") {
            if age(&m) > Duration::from_millis(UPLOAD_IDLE_MS) && std::fs::remove_file(e.path()).is_ok() {
                out.partials.push(name);
            }
            continue;
        }
        if keep_days > 0 && age(&m) > keep {
            if std::fs::remove_file(e.path()).is_ok() {
                out.expired.push(name);
            }
            continue;
        }
        live.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), name));
    }
    live.sort();
    let mut total: u64 = live.iter().map(|l| l.1).sum();
    for (_, len, name) in live {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(dir.join(&name)).is_ok() {
            total -= len;
            out.trimmed.push(name);
        }
    }
    out
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

fn bad(msg: impl Into<String>) -> RpcError { rpc(ErrorCode::InvalidParams, msg) }

/// Create the paste dir 0700 and refuse a symlinked or foreign one.
fn prepare_dir(dir: &Path) -> std::io::Result<()> {
    if let Ok(m) = std::fs::symlink_metadata(dir) {
        if !m.file_type().is_dir() {
            return Err(std::io::Error::other(format!("{} is not a directory", dir.display())));
        }
    }
    crate::paths::ensure_private_dir(dir)?;
    let m = std::fs::symlink_metadata(dir)?;
    if !m.file_type().is_dir() || m.uid() != unsafe { libc::getuid() } {
        return Err(std::io::Error::other(format!("{} is not a private directory", dir.display())));
    }
    Ok(())
}

/// A file in `dir` named `<sha8>-*` with this size and sha256.
fn find_have(dir: &Path, sha: &str, size: u64) -> Option<PathBuf> {
    let prefix = format!("{}-", &sha[..8]);
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&prefix) {
            continue;
        }
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if !m.file_type().is_file() || m.len() != size {
            continue;
        }
        let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&p) else { continue };
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let ok = loop {
            match f.read(&mut buf) {
                Ok(0) => break true,
                Ok(n) => h.update(&buf[..n]),
                Err(_) => break false,
            }
        };
        if ok && hex(&h.finalize()) == sha {
            return Some(p);
        }
    }
    None
}

/// Mutable side of one upload.
struct UpState {
    file: Option<std::fs::File>,
    hasher: Sha256,
    written: u64,
}

struct Upload {
    conn: u64,
    size: u64,
    sha: String,
    /// `.<id>.part`; `None` when [`Upload::have`] is set.
    part: Option<PathBuf>,
    dest: PathBuf,
    have: Option<PathBuf>,
    last_ms: AtomicU64,
    dead: AtomicBool,
    st: tokio::sync::Mutex<UpState>,
    advanced: tokio::sync::Notify,
}

impl Upload {
    fn kill(&self) {
        self.dead.store(true, Ordering::SeqCst);
        if let Some(p) = &self.part {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Open uploads (per connection) and the paste dir.
#[derive(Default)]
pub struct Files {
    dir: OnceLock<PathBuf>,
    started: tokio::sync::OnceCell<Result<(), String>>,
    uploads: Mutex<HashMap<String, Arc<Upload>>>,
    next: AtomicU64,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files").field("dir", &self.dir.get()).field("uploads", &self.uploads.lock().map(|u| u.len()).unwrap_or(0)).finish()
    }
}

impl Files {
    /// Use `dir` instead of [`paste_dir`]. Only before the first upload
    /// (tests); returns `false` if the dir is already fixed.
    pub fn set_dir(&self, dir: PathBuf) -> bool { self.dir.set(dir).is_ok() }

    /// The paste dir in use.
    pub fn dir(&self) -> &Path { self.dir.get_or_init(paste_dir) }

    /// Open uploads (all connections).
    pub fn open_uploads(&self) -> usize { self.uploads.lock().unwrap().len() }

    /// `conn` closed: its uploads die with it (partials deleted).
    pub fn conn_gone(&self, conn: u64) {
        let gone: Vec<Arc<Upload>> = {
            let mut u = self.uploads.lock().unwrap();
            let ids: Vec<String> = u.iter().filter(|(_, v)| v.conn == conn).map(|(k, _)| k.clone()).collect();
            ids.iter().filter_map(|k| u.remove(k)).collect()
        };
        for up in gone {
            up.kill();
        }
    }

    /// Abort uploads idle longer than `UPLOAD_IDLE_MS` at `now_ms`; returns how many.
    pub fn sweep_idle(&self, now_ms: u64) -> usize {
        let gone: Vec<Arc<Upload>> = {
            let mut u = self.uploads.lock().unwrap();
            let ids: Vec<String> = u.iter().filter(|(_, v)| now_ms.saturating_sub(v.last_ms.load(Ordering::Relaxed)) > UPLOAD_IDLE_MS).map(|(k, _)| k.clone()).collect();
            ids.iter().filter_map(|k| u.remove(k)).collect()
        };
        let n = gone.len();
        for up in gone {
            tracing::debug!("file.put: idle upload aborted");
            up.kill();
        }
        n
    }

    fn get(&self, conn: u64, id: &str) -> Result<Arc<Upload>, RpcError> {
        self.uploads.lock().unwrap().get(id).filter(|u| u.conn == conn).cloned().ok_or_else(|| bad("unknown upload"))
    }

    fn take(&self, conn: u64, id: &str) -> Option<Arc<Upload>> {
        let mut u = self.uploads.lock().unwrap();
        if u.get(id).is_some_and(|x| x.conn == conn) {
            u.remove(id)
        } else {
            None
        }
    }
}

impl Daemon {
    /// One `file.put.*` request from `conn`.
    pub(crate) async fn file_call(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: FileCall) -> Result<Value, RpcError> {
        self.files_start().await?;
        match call {
            FileCall::Begin(p) => ok(&self.file_begin(conn.id, p).await?),
            FileCall::Chunk(p) => {
                self.file_chunk(conn.id, p).await?;
                ok(&Empty {})
            }
            FileCall::Commit(p) => ok(&self.file_commit(conn.id, &p.upload).await?),
            FileCall::Abort(p) => {
                if let Some(up) = self.files.take(conn.id, &p.upload) {
                    up.kill();
                }
                ok(&Empty {})
            }
        }
    }

    /// First use: prepare the dir, run cleanup, start the idle sweep + hourly cleanup.
    async fn files_start(self: &Arc<Self>) -> Result<(), RpcError> {
        let r = self
            .files
            .started
            .get_or_init(|| async {
                let dir = self.files.dir().to_path_buf();
                let keep = self.cfg.daemon.paste.keep_days;
                let d = dir.clone();
                let r = tokio::task::spawn_blocking(move || {
                    prepare_dir(&d)?;
                    let c = cleanup(&d, SystemTime::now(), keep, MAX_DIR_BYTES);
                    if c != Cleaned::default() {
                        tracing::info!(expired = c.expired.len(), trimmed = c.trimmed.len(), partials = c.partials.len(), "paste dir cleanup");
                    }
                    Ok::<(), std::io::Error>(())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
                if let Err(e) = &r {
                    tracing::warn!(dir = %dir.display(), err = %e, "paste dir cleanup failed");
                    return r;
                }
                let weak = Arc::downgrade(self);
                tokio::spawn(async move {
                    let mut t = tokio::time::interval(SWEEP_EVERY);
                    let mut last_clean = tokio::time::Instant::now();
                    loop {
                        t.tick().await;
                        let Some(d) = weak.upgrade() else { break };
                        d.files.sweep_idle(crate::now_ms());
                        if last_clean.elapsed() >= CLEANUP_EVERY {
                            last_clean = tokio::time::Instant::now();
                            let dir = d.files.dir().to_path_buf();
                            let keep = d.cfg.daemon.paste.keep_days;
                            drop(d);
                            let _ = tokio::task::spawn_blocking(move || cleanup(&dir, SystemTime::now(), keep, MAX_DIR_BYTES)).await;
                        }
                    }
                });
                r
            })
            .await;
        r.clone().map_err(|e| rpc(ErrorCode::Internal, format!("paste dir: {e}")))
    }

    async fn file_begin(&self, conn: u64, p: FilePutBeginParams) -> Result<FilePutBeginResult, RpcError> {
        if p.size > MAX_FILE {
            return Err(bad(format!("file too large: {} bytes (max {MAX_FILE})", p.size)));
        }
        let sha = p.sha256.to_ascii_lowercase();
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("sha256 must be 64 hex digits"));
        }
        let busy = || rpc(ErrorCode::Busy, format!("too many open uploads on this connection (max {MAX_UPLOADS})"));
        let count = |u: &HashMap<String, Arc<Upload>>| u.values().filter(|x| x.conn == conn).count();
        if count(&self.files.uploads.lock().unwrap()) >= MAX_UPLOADS {
            return Err(busy());
        }
        let dir = self.files.dir().to_path_buf();
        let dest = dir.join(format!("{}-{}", &sha[..8], safe_name(&p.name, &p.mime)));
        let id = format!("u{}x{:x}", self.files.next.fetch_add(1, Ordering::Relaxed), crate::now_ms() & 0xff_ffff);
        // every upload re-checks the dir: it may have been deleted (`rm -rf ~/.cache`) or
        // swapped for a symlink since the daemon's first paste
        let have = {
            let (d, s, n) = (dir.clone(), sha.clone(), p.size);
            tokio::task::spawn_blocking(move || prepare_dir(&d).map(|()| find_have(&d, &s, n)))
                .await
                .map_err(|e| rpc(ErrorCode::Internal, format!("paste dir: {e}")))?
                .map_err(|e| rpc(ErrorCode::Internal, format!("paste dir: {e}")))?
        };
        let (part, file) = match &have {
            Some(_) => (None, None),
            None => {
                let part = dir.join(format!(".{id}.part"));
                let f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&part)
                    .map_err(|e| rpc(ErrorCode::Internal, format!("paste file: {e}")))?;
                (Some(part), Some(f))
            }
        };
        let up = Arc::new(Upload {
            conn,
            size: p.size,
            sha,
            part,
            dest,
            have: have.clone(),
            last_ms: AtomicU64::new(crate::now_ms()),
            dead: AtomicBool::new(false),
            st: tokio::sync::Mutex::new(UpState { file, hasher: Sha256::new(), written: 0 }),
            advanced: tokio::sync::Notify::new(),
        });
        {
            let mut u = self.files.uploads.lock().unwrap();
            if count(&u) >= MAX_UPLOADS {
                drop(u);
                up.kill();
                return Err(busy());
            }
            u.insert(id.clone(), up);
        }
        tracing::debug!(conn, size = p.size, have = have.is_some(), "file.put.begin");
        Ok(FilePutBeginResult { upload: id, have: have.map(|h| h.to_string_lossy().into_owned()), chunk: CHUNK })
    }

    async fn file_chunk(&self, conn: u64, p: FilePutChunkParams) -> Result<(), RpcError> {
        let up = self.files.get(conn, &p.upload)?;
        up.last_ms.store(crate::now_ms(), Ordering::Relaxed);
        if up.have.is_some() {
            return Err(bad("this file is already here: commit without sending bytes"));
        }
        if p.data.len() > CHUNK as usize {
            return Err(bad(format!("chunk too large: {} bytes (max {CHUNK})", p.data.len())));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(REORDER_WAIT_MS);
        let mut st = loop {
            let st = up.st.lock().await;
            if up.dead.load(Ordering::SeqCst) {
                return Err(bad("upload aborted"));
            }
            if p.offset == st.written {
                break st;
            }
            let ahead = MAX_IN_FLIGHT as u64 * u64::from(CHUNK);
            if p.offset < st.written || p.offset > st.written + ahead {
                return Err(bad(format!("out of order: offset {} but {} bytes written", p.offset, st.written)));
            }
            // an earlier chunk's task hasn't run yet: wait for it (bounded)
            let advanced = up.advanced.notified();
            tokio::pin!(advanced);
            advanced.as_mut().enable();
            let written = st.written;
            drop(st);
            if tokio::time::timeout_at(deadline, advanced).await.is_err() {
                return Err(bad(format!("out of order: offset {} but {written} bytes written", p.offset)));
            }
        };
        if st.written + p.data.len() as u64 > up.size {
            return Err(bad(format!("chunk past the declared size {}", up.size)));
        }
        let Some(f) = st.file.as_mut() else { return Err(bad("upload closed")) };
        if let Err(e) = f.write_all(&p.data) {
            drop(st);
            if let Some(x) = self.files.take(conn, &p.upload) {
                x.kill();
            }
            return Err(rpc(ErrorCode::Internal, format!("paste file write: {e}")));
        }
        tracing::trace!(len = p.data.len(), "file.put.chunk");
        st.hasher.update(&p.data);
        st.written += p.data.len() as u64;
        drop(st);
        up.advanced.notify_waiters();
        if up.dead.load(Ordering::SeqCst) {
            up.kill(); // aborted while we wrote: the part is already unlinked; drop it again to be sure
            return Err(bad("upload aborted"));
        }
        Ok(())
    }

    async fn file_commit(&self, conn: u64, id: &str) -> Result<FilePutResult, RpcError> {
        let up = self.files.take(conn, id).ok_or_else(|| bad("unknown upload"))?;
        let mut st = up.st.lock().await;
        if let Some(h) = &up.have {
            // keep a re-pasted file from expiring
            if let Ok(f) = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open(h) {
                let _ = f.set_modified(SystemTime::now());
            }
            return Ok(FilePutResult { path: h.to_string_lossy().into_owned(), size: up.size, sha256: up.sha.clone() });
        }
        let fail = |e: RpcError| {
            up.kill();
            Err(e)
        };
        if st.written != up.size {
            return fail(bad(format!("size mismatch: {} bytes received, {} declared", st.written, up.size)));
        }
        let got = hex(&st.hasher.clone().finalize());
        if got != up.sha {
            tracing::debug!("file.put.commit: sha256 mismatch");
            return fail(bad("sha256 mismatch"));
        }
        let Some(f) = st.file.take() else { return fail(bad("upload closed")) };
        if let Err(e) = f.sync_all() {
            return fail(rpc(ErrorCode::Internal, format!("paste file sync: {e}")));
        }
        drop(f);
        let part = up.part.clone().unwrap_or_default();
        if let Err(e) = std::fs::rename(&part, &up.dest) {
            return fail(rpc(ErrorCode::Internal, format!("paste file rename: {e}")));
        }
        tracing::debug!(conn, size = up.size, "file.put.commit");
        Ok(FilePutResult { path: up.dest.to_string_lossy().into_owned(), size: up.size, sha256: up.sha.clone() })
    }
}
