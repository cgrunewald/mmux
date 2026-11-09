//! Paste, app side (CONTRACTS §11): files from ⌘V / drop / `ctl paste-image`
//! land on the pane's machine and their paths are typed into the pane.
//!
//! ```text
//! mmux_paste(json) / ctl paste-image ─▶ paste_files(inner, PasteReq)
//!   pane (req.pane | focused) ─▶ its HostHandle (the pane's own machine; jump hosts are the connector's job)
//!   PasteTarget{agent app, foreground, local?, caps has "files"?, os, [paste] + bridge_on} ─▶ paste::decide
//!     Refuse(msg) ─▶ error toast (`atlas: mmuxd can't receive files · update with `mmux host test atlas``), Err
//!   sha256 per file (blocking pool) ─▶ paste::begin(id, total, now)
//!   local host:  copy into the local paste dir (`<sha8>-<safe>`, 0700 dir, 0600 file; same sha → reuse)
//!   remote host: file.put.begin ─ have? ─▶ skip the bytes
//!                               └ chunks, ≤ MAX_IN_FLIGHT (4) in flight, PasteProgress per ack ─▶ commit (sha checked)
//!   pane closed / host gone at any point ─▶ file.put.abort, error toast, nothing typed
//!   PasteProgress done ─▶ input? Path: Inner pane ← encode_paste(path_input(paths)): quoted, space-joined, one trailing space (bracketed per mode 2004)
//!                                CtrlV: stage the path for the bridge (p07 reads [`staged`]), pane ← "\x16"
//! ```
//!
//! Every PasteProgress is wrapped in `Intent::Tick{now}` so the toast clock is
//! current and the store schedules the next paste deadline (show at 400 ms,
//! linger 2 s) through its single `ScheduleTick`.
//!
//! Never logs file bytes (trace: lengths only).

use std::collections::VecDeque;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use mmux_core::conn::ConnError;
use mmux_model::layout::PaneRef;
use mmux_model::paste::{self as mp, PasteDecision, PasteMode, PasteTarget};
use mmux_model::store::Intent;
use mmux_proto::files::{
    m, FilePutAbortParams, FilePutBeginParams, FilePutChunkParams, FilePutCommitParams, Purpose, CHUNK, MAX_FILE,
    MAX_IN_FLIGHT,
};
use mmux_proto::handshake::caps;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::core::{HostHandle, Inner, PaneOp};

/// One file to paste (a temp file Swift wrote, or a file the user dropped).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteFile {
    /// Local path to read.
    pub path: String,
    /// Name to keep on the far side (`Screenshot.png`); empty = from `path`.
    pub name: String,
    /// `image/png`; empty = from the extension.
    pub mime: String,
}

/// `mmux_paste` JSON / `ctl paste-image` args.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteReq {
    /// Pane ref (`atlas/01J…`, `atlas:name`); `None` = the focused pane.
    pub pane: Option<String>,
    pub files: Vec<PasteFile>,
    /// Type the paths into the pane (false: upload only, `--no-input`).
    pub input: bool,
}

impl Default for PasteReq {
    fn default() -> Self { Self { pane: None, files: vec![], input: true } }
}

/// What a paste did (`ctl paste-image` result).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteResult {
    pub host: String,
    /// Paths on the pane's machine, in request order.
    pub paths: Vec<String>,
    pub sha256s: Vec<String>,
    /// Total bytes of the files.
    pub bytes: u64,
}

/// How long to wait for a reconnecting host before refusing the paste.
pub const CONNECT_WAIT: Duration = Duration::from_secs(10);
/// How often an upload checks that its pane and host are still there.
const ALIVE_POLL: Duration = Duration::from_millis(50);

// ------------------------------------------------------------ bridge staging

/// Paths staged for the clipboard bridge (CtrlV mode), per pane: the newest
/// file uploaded for it. p07 serves it on the next `clip.request` from that pane.
static STAGED: Mutex<Vec<(PaneRef, String)>> = Mutex::new(Vec::new());

/// The file staged for `pane`'s clipboard bridge (CtrlV mode), on the pane's machine.
pub fn staged(pane: &PaneRef) -> Option<String> {
    STAGED.lock().unwrap().iter().rev().find(|(p, _)| p == pane).map(|(_, s)| s.clone())
}

fn stage(pane: PaneRef, path: String) {
    let mut s = STAGED.lock().unwrap();
    s.retain(|(p, _)| *p != pane);
    s.push((pane, path));
    while s.len() > 64 {
        s.remove(0);
    }
}

// ------------------------------------------------------------ names, dirs

/// The paste dir on this Mac (same rule as mmuxd, CONTRACTS §10.1): macOS
/// `~/Library/Caches/mmux/paste`, else `$XDG_CACHE_HOME/mmux/paste` or `~/.cache/mmux/paste`.
pub fn local_paste_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".cache"))
    };
    base.join("mmux/paste")
}

/// File extension for a mime type (mmuxd's table).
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

/// Mime type from a file name's extension; `application/octet-stream` when unknown.
pub fn mime_for_name(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "json" => "application/json",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
    .into()
}

/// mmuxd's name rule (CONTRACTS §10.2): `[A-Za-z0-9._-]` only, no leading
/// dots/dashes, ≤ 64 B, `paste` when empty, extension forced from the mime.
pub fn safe_name(name: &str, mime: &str) -> String {
    const MAX_SAFE: usize = 64;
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
    let stem = &stem[..stem.len().min(room)];
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_owned(),
    }
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// sha256 (hex) and size of a file, streamed.
fn sha256_file(p: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((hex(&h.finalize()), n))
}

/// Copy `src` into the local paste dir as `<sha8>-<safe>` (0700 dir, 0600
/// file, written to a temp name then renamed). A file already there with the
/// same sha is reused. Returns its path.
fn local_copy(dir: &Path, src: &Path, name: &str, mime: &str, sha: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let dest = dir.join(format!("{}-{}", &sha[..8], safe_name(name, mime)));
    if std::fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file()) && sha256_file(&dest).is_ok_and(|(s, _)| s == sha) {
        return Ok(dest);
    }
    // one temp name per copy: two pastes of the same file at once must not share (and unlink) it
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = dir.join(format!(".{}-{}-{}.part", &sha[..8], std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
    let copied = (|| {
        let mut h = Sha256::new();
        let mut inp = std::fs::File::open(src)?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let k = inp.read(&mut buf)?;
            if k == 0 {
                break;
            }
            h.update(&buf[..k]);
            out.write_all(&buf[..k])?;
        }
        out.sync_all()?;
        if hex(&h.finalize()) != sha {
            return Err(std::io::Error::other("file changed while pasting (sha256 mismatch)"));
        }
        std::fs::rename(&tmp, &dest)
    })();
    if copied.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    copied.map(|()| dest)
}

// ------------------------------------------------------------ progress

/// `Tick{now}` ─ PasteProgress ─ `Tick{now}`: the clock is current for
/// `on_progress`, and the following Tick schedules the next paste deadline.
fn progress(i: &Arc<Inner>, id: u64, text: String, pct: Option<u8>, done: bool, error: Option<String>) {
    i.apply(Intent::Tick { now_ms: i.now_ms() });
    i.apply(Intent::PasteProgress { id, text, pct, done, error });
    i.apply(Intent::Tick { now_ms: i.now_ms() });
}

/// `Uploading 2 images to atlas` (`Copying` on the local host, `files` when not all are images).
fn base_text(verb: &str, files: &[Prepared], host: &str) -> String {
    let n = files.len();
    let images = files.iter().all(|f| f.mime.starts_with("image/"));
    let what = match (images, n) {
        (true, 1) => "image",
        (true, _) => "images",
        (false, 1) => "file",
        (false, _) => "files",
    };
    format!("{verb} {n} {what} to {host}")
}

// ------------------------------------------------------------ the engine

/// A file with its name, mime, size and sha256 known.
struct Prepared {
    path: PathBuf,
    name: String,
    mime: String,
    size: u64,
    sha: String,
}

/// Why an upload stopped.
enum Stop {
    /// Pane closed or host gone: aborted, nothing typed.
    Gone(String),
    Failed(String),
}

impl Stop {
    fn msg(self) -> String {
        match self {
            Stop::Gone(m) | Stop::Failed(m) => m,
        }
    }
}

/// The message for a failed `file.put.*` call to `host`: a dropped connection (killed daemon, cut
/// network) is said plainly as "paste failed · lost connection to <host>", a stalled one (no answer
/// within the call timeout: hung host, frozen link) as "paste failed · <host> isn't responding", the
/// transport's words ("connection closed: write: io: Broken pipe", "timed out waiting for
/// file.put.chunk") only in the debug log; anything else as `<host>: <call>: <error>`.
fn call_failed(host: &str, call: &str, e: &ConnError) -> String {
    match e {
        ConnError::Closed(_) | ConnError::Proto(mmux_proto::error::ProtoError::Closed) => {
            tracing::debug!(host, "paste: {call}: {e}");
            format!("paste failed · lost connection to {host}")
        }
        ConnError::Timeout(_) => {
            tracing::debug!(host, "paste: {call}: {e}");
            format!("paste failed · {host} isn't responding")
        }
        _ => format!("{host}: {call}: {e}"),
    }
}

/// The pane is still there (attached, not exited) and its host still connected.
fn alive(i: &Arc<Inner>, pane: &PaneRef) -> Result<(), String> {
    if i.down.load(Ordering::SeqCst) {
        return Err("paste cancelled · the app is quitting".into());
    }
    if i.host(&pane.host_id).is_none() {
        return Err("paste cancelled · the host went away".into());
    }
    let open = i.pane(pane).is_some() && i.st.lock().unwrap().app.panes.get(pane).is_some_and(|p| !p.exited);
    if !open {
        return Err("paste cancelled · the pane closed".into());
    }
    Ok(())
}

/// Upload `req.files` to the pane's machine and (when `req.input`) type their paths.
pub async fn paste_files(i: &Arc<Inner>, req: PasteReq) -> Result<PasteResult, String> {
    let id = i.next_req.fetch_add(1, Ordering::Relaxed);
    let fail = |msg: String| -> Result<PasteResult, String> {
        progress(i, id, String::new(), None, true, Some(msg.clone()));
        Err(msg)
    };
    // 1. pane and its host
    let pane = match req.pane.as_deref() {
        Some(r) => i.resolve_pane_err(r),
        None => i.focused_pane().ok_or_else(|| "paste: no focused pane".to_string()),
    };
    let pane = match pane {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let host_name = i.st.lock().unwrap().app.host_name(pane.host_id);
    let Some(h) = i.host(&pane.host_id) else { return fail(format!("{host_name}: not connected")) };
    if req.files.is_empty() {
        return fail("paste: no files".into());
    }
    // 2. the files (size limit before any work)
    let mut files = vec![];
    for f in &req.files {
        let path = PathBuf::from(&f.path);
        let meta = match tokio::fs::metadata(&path).await {
            Ok(m) if m.is_file() => m,
            Ok(_) => return fail(format!("paste: {} is not a file", f.path)),
            Err(e) => return fail(format!("paste: {}: {e}", f.path)),
        };
        if meta.len() > MAX_FILE {
            return fail(format!("paste: {} is too large (max {} MiB)", f.path, MAX_FILE >> 20));
        }
        let name = if f.name.is_empty() { path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { f.name.clone() };
        let mime = if f.mime.is_empty() { mime_for_name(&name) } else { f.mime.clone() };
        files.push(Prepared { path, name, mime, size: meta.len(), sha: String::new() });
    }
    // 3. what the paste does (p03): local? files cap? agent? foreground?
    let local = h.local && h.fake.is_none();
    let (has_files, os) = if local {
        (true, std::env::consts::OS.to_string())
    } else {
        match h.conn.wait_client(CONNECT_WAIT).await {
            Ok(c) => {
                let w = c.welcome();
                (w.as_ref().is_some_and(|w| w.has_cap(caps::FILES)), w.map(|w| w.os).unwrap_or_default())
            }
            Err(e) => return fail(format!("{host_name}: not connected ({e})")),
        }
    };
    let target = {
        let st = i.st.lock().unwrap();
        let app = &st.app;
        let mut config = app.active.config.paste.clone();
        config.clipboard_bridge = app.paste.bridge_on(&config);
        PasteTarget {
            host: host_name.clone(),
            agent_app: app.agents.rows().into_iter().find(|r| r.pane == pane).map(|r| r.app.clone()),
            foreground: app.panes.get(&pane).and_then(|p| p.program.clone()),
            host_is_local: local,
            host_has_files: has_files,
            host_os: os,
            config,
        }
    };
    let PasteDecision { mode, warn } = mp::decide(&target);
    if let PasteMode::Refuse(msg) = mode {
        return fail(msg);
    }
    if let Some(w) = warn {
        i.toast_pub(w, "warn");
    }
    // 4. sha256 per file (off the runtime threads)
    let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    let shas = tokio::task::spawn_blocking(move || paths.iter().map(|p| sha256_file(p)).collect::<Result<Vec<_>, _>>()).await;
    match shas {
        Ok(Ok(v)) => {
            for (f, (sha, n)) in files.iter_mut().zip(v) {
                f.sha = sha;
                f.size = n;
            }
        }
        Ok(Err(e)) => return fail(format!("paste: {e}")),
        Err(e) => return fail(format!("paste: {e}")),
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    if files.iter().any(|f| f.size > MAX_FILE) {
        return fail(format!("paste: a file grew past {} MiB", MAX_FILE >> 20));
    }
    // 5. put them on the pane's machine, with progress
    let now = i.now_ms();
    i.mutate(|s| mp::begin(s, id, total, now));
    let text = base_text(if local { "Copying" } else { "Uploading" }, &files, &host_name);
    progress(i, id, text.clone(), Some(0), false, None);
    let mut out = vec![];
    let mut sent = 0u64;
    let mut last_pct = 0u8;
    for f in &files {
        if let Err(e) = alive(i, &pane) {
            return fail(e);
        }
        let r = if local {
            let (dir, src, name, mime, sha) = (local_paste_dir(), f.path.clone(), f.name.clone(), f.mime.clone(), f.sha.clone());
            match tokio::task::spawn_blocking(move || local_copy(&dir, &src, &name, &mime, &sha)).await {
                Ok(Ok(p)) => Ok(p.display().to_string()),
                Ok(Err(e)) => Err(Stop::Failed(format!("paste: {e}"))),
                Err(e) => Err(Stop::Failed(format!("paste: {e}"))),
            }
        } else {
            let mut on_ack = |n: u64| {
                sent += n;
                let pct = (sent * 100).checked_div(total).map_or(100, |p| p.min(100) as u8);
                if pct != last_pct {
                    last_pct = pct;
                    progress(i, id, text.clone(), Some(pct), false, None);
                }
            };
            upload(i, &h, &pane, f, &mut on_ack, Duration::from_millis(target.config.stall_timeout_ms)).await // f48
        };
        match r {
            Ok(p) => out.push(p),
            Err(s) => return fail(s.msg()),
        }
    }
    // 6. the paths go into the pane only if it is still there (never before every commit returned)
    if let Err(e) = alive(i, &pane) {
        return fail(e);
    }
    let verb = if local { "Copied" } else { "Uploaded" };
    progress(i, id, base_text(verb, &files, &host_name), None, true, None);
    if req.input {
        let Some(ph) = i.pane(&pane) else { return fail("paste cancelled · the pane closed".into()) };
        let bytes = match mode {
            PasteMode::CtrlV => {
                if let Some(p) = out.last() {
                    stage(pane, p.clone());
                }
                b"\x16".to_vec()
            }
            _ => ph.term.lock().unwrap().term.encode_paste(&mp::path_input(&out)),
        };
        tracing::trace!(len = bytes.len(), "paste: typing paths");
        let _ = ph.ops.send(PaneOp::Input(bytes));
    }
    Ok(PasteResult { host: host_name, paths: out, sha256s: files.iter().map(|f| f.sha.clone()).collect(), bytes: total })
}

type ChunkFut = Pin<Box<dyn Future<Output = Result<(), ConnError>> + Send>>;

/// One `file.put.chunk` in flight: its length, the call, its result once in.
struct Flight {
    n: u64,
    fut: ChunkFut,
    done: Option<Result<(), ConnError>>,
}

/// Drive every chunk call in flight; resolves with the oldest one's (length, result) once it is in.
async fn front_done(q: &mut VecDeque<Flight>) -> (u64, Result<(), ConnError>) {
    std::future::poll_fn(|cx| {
        for fl in q.iter_mut().filter(|f| f.done.is_none()) {
            if let Poll::Ready(r) = fl.fut.as_mut().poll(cx) {
                fl.done = Some(r);
            }
        }
        match q.front().map(|f| f.done.is_some()) {
            Some(true) => {
                let fl = q.pop_front().unwrap();
                Poll::Ready((fl.n, fl.done.unwrap()))
            }
            Some(false) => Poll::Pending,
            None => Poll::Ready((0, Ok(()))),
        }
    })
    .await
}

/// `call` unanswered within `stall` (`[paste] stall_timeout_ms`) → `ConnError::Timeout`, as the // f48
/// connection's own call timeout (the same 30 s by default) would say it. // f48
async fn within<T>(stall: Duration, method: &str, call: impl Future<Output = Result<T, ConnError>>) -> Result<T, ConnError> {
    tokio::time::timeout(stall, call).await.unwrap_or_else(|_| Err(ConnError::Timeout(method.to_owned()))) // f48
}

/// `file.put.begin` ─ (have → skip) ─ chunks (≤ [`MAX_IN_FLIGHT`]) ─ commit.
/// `on_ack(n)` after each acknowledged chunk. Pane/host gone → `file.put.abort`.
/// Each call unanswered within `stall` fails the upload ("<host> isn't responding").
async fn upload(i: &Arc<Inner>, h: &Arc<HostHandle>, pane: &PaneRef, f: &Prepared, on_ack: &mut impl FnMut(u64), stall: Duration) -> Result<String, Stop> {
    let conn = h.conn.clone();
    let begin = FilePutBeginParams { name: f.name.clone(), size: f.size, sha256: f.sha.clone(), mime: f.mime.clone(), purpose: Purpose::Paste };
    let b = within(stall, "file.put.begin", conn.call::<m::FilePutBegin>(&begin)).await.map_err(|e| Stop::Failed(call_failed(&h.name, "file.put.begin", &e)))?; // f48
    let upload = b.upload.clone();
    // The abort is sent in the background: the error toast must not wait for it (a stalled host
    // would hold it a second call timeout). The daemon drops the upload with its connection or
    // after UPLOAD_IDLE_MS anyway.
    let abort = |why: Stop| {
        let (conn, upload) = (conn.clone(), upload.clone());
        tokio::spawn(async move {
            let _ = conn.call::<m::FilePutAbort>(&FilePutAbortParams { upload }).await;
        });
        std::future::ready(why)
    };
    if b.have.is_none() {
        let chunk = match b.chunk {
            0 => CHUNK,
            c => c.min(CHUNK),
        } as usize;
        let mut file = match std::fs::File::open(&f.path) {
            Ok(x) => x,
            Err(e) => return Err(abort(Stop::Failed(format!("paste: {e}"))).await),
        };
        // Chunk calls are driven here, not spawned: each is polled once as it is queued, so its
        // request goes out before the next one's (in-order arrival, ≤ MAX_IN_FLIGHT pipelined).
        let mut inflight: VecDeque<Flight> = VecDeque::new();
        let mut offset = 0u64;
        loop {
            let done_reading = offset >= f.size;
            if inflight.len() >= MAX_IN_FLIGHT || (done_reading && !inflight.is_empty()) {
                let r = loop {
                    tokio::select! {
                        r = front_done(&mut inflight) => break r,
                        _ = tokio::time::sleep(ALIVE_POLL) => {
                            if let Err(e) = alive(i, pane) {
                                return Err(abort(Stop::Gone(e)).await);
                            }
                        }
                    }
                };
                match r {
                    (n, Ok(())) => on_ack(n),
                    (_, Err(e)) => return Err(abort(Stop::Failed(call_failed(&h.name, "file.put.chunk", &e))).await),
                }
                continue;
            }
            if done_reading {
                break;
            }
            if let Err(e) = alive(i, pane) {
                return Err(abort(Stop::Gone(e)).await);
            }
            let want = chunk.min((f.size - offset) as usize);
            let mut data = vec![0u8; want];
            if let Err(e) = file.read_exact(&mut data) {
                return Err(abort(Stop::Failed(format!("paste: {e}"))).await);
            }
            // test-only negative control (scripts/paste-demo.sh): one flipped byte in the last chunk → commit refused (sha256 mismatch)
            if offset + want as u64 == f.size && std::env::var("MMUX_PASTE_NEGATIVE").as_deref() == Ok("corrupt") { data[want - 1] ^= 1 }
            tracing::trace!(offset, len = want, "paste: chunk");
            let p = FilePutChunkParams { upload: upload.clone(), offset, data };
            let c = conn.clone();
            let fut: ChunkFut = Box::pin(async move { within(stall, "file.put.chunk", c.call::<m::FilePutChunk>(&p)).await.map(|_| ()) }); // f48
            let mut fl = Flight { n: want as u64, fut, done: None };
            std::future::poll_fn(|cx| {
                if let Poll::Ready(r) = fl.fut.as_mut().poll(cx) {
                    fl.done = Some(r);
                }
                Poll::Ready(())
            })
            .await;
            inflight.push_back(fl);
            offset += want as u64;
        }
    } else {
        on_ack(f.size);
    }
    if let Err(e) = alive(i, pane) {
        return Err(abort(Stop::Gone(e)).await);
    }
    let r = within(stall, "file.put.commit", conn.call::<m::FilePutCommit>(&FilePutCommitParams { upload: upload.clone() })).await; // f48
    match r {
        Ok(r) if r.sha256 == f.sha => Ok(r.path),
        Ok(_) => Err(Stop::Failed(format!("{}: sha256 mismatch after upload", h.name))),
        Err(e) => Err(abort(Stop::Failed(call_failed(&h.name, "file.put.commit", &e))).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dropped connection mid-upload reads "paste failed · lost connection to atlas", a stalled
    /// host (call timeout) "paste failed · atlas isn't responding"; a daemon's refusal keeps its words.
    #[test]
    fn lost_connection_is_said_plainly() {
        let lost = "paste failed · lost connection to atlas";
        assert_eq!(call_failed("atlas", "file.put.chunk", &ConnError::Closed("write: io: Broken pipe (os error 32)".into())), lost);
        assert_eq!(call_failed("atlas", "file.put.commit", &ConnError::Closed("host connection dropped".into())), lost);
        assert_eq!(call_failed("atlas", "file.put.begin", &ConnError::Proto(mmux_proto::error::ProtoError::Closed)), lost);
        let refused = ConnError::Rpc(mmux_proto::error::RpcError::new(mmux_proto::error::ErrorCode::InvalidParams, "sha256 mismatch"));
        assert_eq!(call_failed("atlas", "file.put.commit", &refused), "atlas: file.put.commit: InvalidParams: sha256 mismatch");
        let stalled = "paste failed · atlas isn't responding";
        assert_eq!(call_failed("atlas", "file.put.chunk", &ConnError::Timeout("file.put.chunk".into())), stalled);
        assert_eq!(call_failed("atlas", "file.put.begin", &ConnError::Timeout("file.put.begin".into())), stalled);
    }

    /// f48: the stall bound defaults to the connection's call timeout (30 s) and, shortened, turns an
    /// unanswered call into the same "isn't responding" failure; an answer within it passes through.
    #[test]
    fn stall_timeout_default_and_short() {
        assert_eq!(mp::STALL_TIMEOUT_MS, 30_000);
        assert_eq!(Duration::from_millis(mp::PasteConfig::default().stall_timeout_ms), mmux_core::conn::ClientOpts::default().call_timeout);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let t0 = std::time::Instant::now();
        let r: Result<(), ConnError> = rt.block_on(within(Duration::from_millis(100), "file.put.chunk", std::future::pending()));
        let e = r.unwrap_err();
        assert!(t0.elapsed() >= Duration::from_millis(100) && t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        assert_eq!(call_failed("atlas", "file.put.chunk", &e), "paste failed · atlas isn't responding");
        assert_eq!(rt.block_on(within(Duration::from_millis(100), "file.put.begin", async { Ok::<_, ConnError>(7) })).unwrap(), 7);
    }

    /// Two pastes of the same file into local panes at once (same sha, same process): both succeed
    /// and each returned path holds the whole file when it is returned (it gets typed right away).
    #[test]
    fn concurrent_local_copies_of_one_file_both_land_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("big.bin");
        let data: Vec<u8> = (0..8u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let (sha, _) = sha256_file(&src).unwrap();
        for round in 0..4 {
            let dir = tmp.path().join(format!("paste{round}"));
            let go = Arc::new(std::sync::Barrier::new(2));
            let hs: Vec<_> = (0..2)
                .map(|_| {
                    let (dir, src, sha, go) = (dir.clone(), src.clone(), sha.clone(), go.clone());
                    std::thread::spawn(move || {
                        go.wait();
                        let p = local_copy(&dir, &src, "big.bin", "", &sha)?;
                        // what the pane would open right now
                        Ok::<_, std::io::Error>((p.clone(), sha256_file(&p)?))
                    })
                })
                .collect();
            for h in hs {
                let (p, (got, n)) = h.join().unwrap().unwrap_or_else(|e| panic!("round {round}: a concurrent local paste failed: {e}"));
                assert_eq!((got.as_str(), n), (sha.as_str(), data.len() as u64), "round {round}: {} was not whole when returned", p.display());
            }
            let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().ends_with(".part")).collect();
            assert!(left.is_empty(), "round {round}: partials left: {left:?}");
        }
    }
}
