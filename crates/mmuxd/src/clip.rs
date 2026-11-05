//! Clipboard bridge, daemon side (CONTRACTS §12): the `xclip` / `wl-paste`
//! shim in a pane asks `clip.get`; the daemon emits `clip.request` to the app,
//! waits ≤ `CLIP_TIMEOUT_MS` for the first `clip.reply`, and hands the shim
//! the uploaded file's path.
//!
//! ```text
//! shim ─clip.get{pane}─▶ daemon ─clip.request{id}─▶ app (gated, p07)
//!                          ▲                          │ file.put (purpose Clip)
//!                          └────── clip.reply{id, path} ◀┘  first reply wins; 5 s → Timeout
//! ```
//!
//! - Who may ask (§12 item 6): `$MMUX_PANE` is only a claim, any process of
//!   this user can set it. `clip.get` is served only when the caller (the unix
//!   socket's peer process, [`ConnCtx::peer_pid`]) is a process of that pane:
//!   in the session of the pane's shell, or with the pane's pty as its
//!   controlling terminal ([`of_pane`]). Anyone else (another pane, cron, a
//!   plugin, QUIC) → `PermissionDenied` before the app is asked, so a forged
//!   `$MMUX_PANE` gets nothing even right after the user's Ctrl+V there.
//! - No connection subscribed to `clip.request` → `NotFound "no app attached"`.
//! - The gate (explicit Ctrl+V within 3 s, ≤ 1 image / pane / 2 s, opt-in) is
//!   the app's (p07); here: ≤ [`MAX_PENDING_PER_PANE`] waiting reads per pane
//!   (more → `Busy`), only subscribed connections may reply, and the reply's
//!   path must be a regular file directly in the paste dir.
//! - Clip files: the replied file is hard-linked to `<paste dir>/clip/<id>.<ext>`
//!   and that link is what the shim gets; it is deleted after [`CLIP_FILE_TTL_MS`].
//!   The upload itself stays in the paste dir under the normal retention (it may
//!   be the same sha as a path-pasted file, so deleting it could break a pasted path).
//! - Shim dir (`$XDG_DATA_HOME/mmux/shim/bin`, Linux only): `xclip` / `wl-paste`
//!   symlinks to the running executable, made on the first [`shim_dir`] call (the
//!   first pane spawn), which pane env then puts first on `PATH` ([`prepend_shim`]).
//!   `DISPLAY` / `WAYLAND_DISPLAY` are never invented (§13.6).

use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, SystemTime},
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::Topic,
    files::{t, ClipCall, ClipGetParams, ClipGetResult, ClipReplyParams, ClipRequest, CLIP_TIMEOUT_MS},
    ids::PaneId,
    methods::Empty,
    value::Value,
    Event,
};
use tokio::sync::oneshot;

use crate::{
    daemon::{ok, rpc},
    server::ConnCtx,
    Daemon,
};

/// `true` once the bridge works: the daemon then advertises `caps::CLIP`.
pub const IMPLEMENTED: bool = true;

/// A clip file handed to a shim is deleted this long after the reply.
pub const CLIP_FILE_TTL_MS: u64 = 60_000;

/// `clip.get`s waiting for a reply per pane; one more → `Busy`.
pub const MAX_PENDING_PER_PANE: usize = 2;

/// Names the shim answers to (CONTRACTS §12 item 1).
pub const SHIM_NAMES: [&str; 2] = ["xclip", "wl-paste"];

struct Waiter {
    pane: PaneId,
    tx: oneshot::Sender<Result<ClipGetResult, RpcError>>,
}

/// Pending `clip.request`s (id → waiting `clip.get`).
pub struct Clip {
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Waiter>>,
    timeout_ms: AtomicU64,
    ttl_ms: AtomicU64,
}

impl Default for Clip {
    fn default() -> Self {
        Self { next: AtomicU64::new(0), pending: Mutex::default(), timeout_ms: AtomicU64::new(CLIP_TIMEOUT_MS), ttl_ms: AtomicU64::new(CLIP_FILE_TTL_MS) }
    }
}

impl std::fmt::Debug for Clip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Clip").field("pending", &self.pending()).finish() }
}

impl Clip {
    /// How long `clip.get` waits (default [`CLIP_TIMEOUT_MS`]; tests shorten it).
    pub fn set_timeout_ms(&self, ms: u64) { self.timeout_ms.store(ms, Ordering::Relaxed) }

    pub fn timeout_ms(&self) -> u64 { self.timeout_ms.load(Ordering::Relaxed) }

    /// How long a clip file lives (default [`CLIP_FILE_TTL_MS`]; tests shorten it).
    pub fn set_file_ttl_ms(&self, ms: u64) { self.ttl_ms.store(ms, Ordering::Relaxed) }

    /// `clip.get`s waiting for a reply.
    pub fn pending(&self) -> usize { self.pending.lock().unwrap().len() }

    fn take(&self, id: u64) -> Option<Waiter> { self.pending.lock().unwrap().remove(&id) }
}

/// Removes the waiter however `clip.get` ends (reply, timeout, dropped).
struct Parked<'a>(&'a Clip, u64);

impl Drop for Parked<'_> {
    fn drop(&mut self) { self.0.take(self.1); }
}

/// Where the `xclip` / `wl-paste` links to the `mmux` binary live; `None` =
/// no shim on this machine (not Linux, or linking failed). Linked on first call.
pub fn shim_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let dir = crate::paths::data_dir().join("shim/bin");
        match link_shims(&dir, &exe) {
            Ok(()) => Some(dir),
            Err(e) => {
                tracing::warn!("clipboard shim: can't link into {}: {e}", dir.display());
                None
            }
        }
    })
    .clone()
}

/// `dir/{xclip,wl-paste}` → symlinks to `exe` (replaced atomically when they
/// point elsewhere, e.g. after an upgrade). `dir` is created `0700`.
pub fn link_shims(dir: &Path, exe: &Path) -> io::Result<()> {
    crate::paths::ensure_private_dir(dir)?;
    for name in SHIM_NAMES {
        let link = dir.join(name);
        if std::fs::read_link(&link).is_ok_and(|t| t == exe) {
            continue;
        }
        let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(exe, &tmp)?;
        if let Err(e) = std::fs::rename(&tmp, &link) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
}

/// Pane env: `MMUX_SHIM_DIR = dir` and `dir` first on `PATH`.
pub fn prepend_shim(env: &mut Vec<(OsString, OsString)>, dir: &std::path::Path) {
    let cur = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
    let rest: Vec<PathBuf> = std::env::split_paths(&cur).filter(|p| p != dir).collect();
    let path = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest)).unwrap_or(cur);
    env.retain(|(k, _)| k != "PATH" && k != "MMUX_SHIM_DIR");
    env.push(("PATH".into(), path));
    env.push(("MMUX_SHIM_DIR".into(), dir.as_os_str().to_owned()));
}

/// Whether process `caller` is a process of the pane whose shell (session
/// leader, `setsid` at spawn) is `root`: the same session, or the same
/// controlling terminal. Neither can be faked by another process of the same
/// user: a session is joined only by being born into it, and a terminal that
/// is already a session's controlling terminal can't be taken without root.
/// A pane program that detaches its own child (`setsid`) loses both.
pub fn of_pane(caller: i32, root: i32) -> bool {
    if caller <= 0 || root <= 0 {
        return false;
    }
    // SAFETY: getsid has no memory preconditions; -1 = no such process.
    let (a, b) = unsafe { (libc::getsid(caller), libc::getsid(root)) };
    if a > 0 && a == b {
        return true;
    }
    matches!((ctty(caller), ctty(root)), (Some(a), Some(b)) if a == b)
}

/// The device of `pid`'s controlling terminal (`None`: none, gone, or unknown here).
#[cfg(target_os = "macos")]
fn ctty(pid: i32) -> Option<u64> {
    let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `bi` is a properly sized, writable proc_bsdinfo.
    let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast(), sz) };
    // NODEV (all ones) = no controlling terminal
    (r == sz && bi.e_tdev != 0 && bi.e_tdev != u32::MAX).then_some(u64::from(bi.e_tdev))
}

/// The device of `pid`'s controlling terminal (`None`: none, gone, or unknown here).
#[cfg(target_os = "linux")]
fn ctty(pid: i32) -> Option<u64> {
    // after "(comm)": state ppid pgrp session tty_nr …
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tty: u64 = s.rsplit_once(')')?.1.split_whitespace().nth(4)?.parse().ok()?;
    (tty != 0).then_some(tty)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn ctty(_: i32) -> Option<u64> { None }

/// Delete regular files in `dir` older than `ttl` (clip links left by a previous run).
fn sweep(dir: &Path, ttl: Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for e in rd.flatten() {
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        let old = m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|a| a > ttl);
        if m.file_type().is_file() && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

impl Daemon {
    /// One `clip.*` request from `conn` (`clip.get` from a shim, `clip.reply` from the app).
    pub(crate) async fn clip_call(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: ClipCall) -> Result<Value, RpcError> {
        match call {
            ClipCall::Get(p) => ok(&self.clip_get(conn, p).await?),
            ClipCall::Reply(p) => {
                self.clip_reply(conn, p)?;
                ok(&Empty {})
            }
        }
    }

    async fn clip_get(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: ClipGetParams) -> Result<ClipGetResult, RpcError> {
        let root = match self.panes.lock().unwrap().get(&p.pane) {
            Some(h) => h.info.lock().unwrap().pane.pid,
            None => return Err(rpc(ErrorCode::NotFound, format!("no pane {}", p.pane))),
        };
        let caller = conn.peer_pid;
        if !matches!((caller, root), (Some(c), Some(r)) if of_pane(c, r as i32)) {
            let who = caller.map_or_else(|| "a caller without a local process".to_owned(), |c| format!("pid {c}"));
            tracing::info!(pane = %p.pane, "clip.get refused: {who} is not a process of the pane");
            return Err(rpc(
                ErrorCode::PermissionDenied,
                format!("clip.get: {who} is not a process of pane {} (not in its session, not on its terminal); $MMUX_PANE alone is not trusted", p.pane),
            ));
        }
        if self.subscribers(t::ClipRequest::NAME).is_empty() {
            return Err(rpc(ErrorCode::NotFound, "no app attached"));
        }
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut pend = self.clip.pending.lock().unwrap();
            if pend.values().filter(|w| w.pane == p.pane).count() >= MAX_PENDING_PER_PANE {
                return Err(rpc(ErrorCode::Busy, "clipboard read already pending for this pane"));
            }
            let id = self.clip.next.fetch_add(1, Ordering::Relaxed) + 1;
            pend.insert(id, Waiter { pane: p.pane, tx });
            id
        };
        let _parked = Parked(&self.clip, id);
        let req = ClipRequest { id, pane: p.pane, mime: p.mime, list: p.list };
        let ev = Event::typed::<t::ClipRequest>(&req).map_err(|e| e.to_rpc())?;
        let _ = self.events.send(ev);
        tracing::debug!(id, pane = %p.pane, list = p.list, "clip.request");
        match tokio::time::timeout(Duration::from_millis(self.clip.timeout_ms()), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(rpc(ErrorCode::Internal, "clipboard request dropped")),
            Err(_) => Err(rpc(ErrorCode::Timeout, "no clipboard reply from the app")),
        }
    }

    /// First reply for an id wins (a refused one, bad path → `InvalidParams`, doesn't
    /// count); replies for unknown, answered or timed-out ids are ignored.
    fn clip_reply(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: ClipReplyParams) -> Result<(), RpcError> {
        if !conn.subs.lock().unwrap().matches(t::ClipRequest::NAME) {
            return Err(rpc(ErrorCode::PermissionDenied, "clip.reply from a connection not subscribed to clip.request"));
        }
        let src = match (&p.path, p.ok) {
            (Some(path), true) if self.clip.pending.lock().unwrap().contains_key(&p.id) => Some(self.clip_source(path)?),
            _ => None,
        };
        let Some(w) = self.clip.take(p.id) else {
            tracing::debug!(id = p.id, "clip.reply ignored (answered or timed out)");
            return Ok(());
        };
        let r = if !p.ok {
            Err(rpc(ErrorCode::NotFound, p.error.unwrap_or_else(|| "no image".into())))
        } else {
            match src {
                Some(src) => self.clip_link(p.id, &src).map(|l| ClipGetResult { types: p.types, path: Some(l.to_string_lossy().into_owned()) }),
                None => Ok(ClipGetResult { types: p.types, path: None }),
            }
        };
        let _ = w.tx.send(r);
        Ok(())
    }

    /// The replied path: absolute, a regular file (not a symlink) directly in the paste dir.
    fn clip_source(&self, path: &str) -> Result<PathBuf, RpcError> {
        let bad = || rpc(ErrorCode::InvalidParams, "clip.reply path is not an uploaded file");
        let p = Path::new(path);
        if !p.is_absolute() {
            return Err(bad());
        }
        let m = std::fs::symlink_metadata(p).map_err(|_| bad())?;
        if !m.file_type().is_file() {
            return Err(bad());
        }
        let dir = std::fs::canonicalize(self.files.dir()).map_err(|_| bad())?;
        let parent = p.parent().and_then(|d| std::fs::canonicalize(d).ok()).ok_or_else(bad)?;
        if parent != dir {
            return Err(bad());
        }
        Ok(p.to_path_buf())
    }

    /// Hard-link (else copy) `src` to `<paste dir>/clip/<id>.<ext>`, deleted after the TTL.
    fn clip_link(self: &Arc<Self>, id: u64, src: &Path) -> Result<PathBuf, RpcError> {
        let internal = |e: io::Error| rpc(ErrorCode::Internal, format!("clip file: {e}"));
        let dir = self.files.dir().join("clip");
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.file_type().is_dir()) {
            return Err(rpc(ErrorCode::Internal, format!("{} is not a directory", dir.display())));
        }
        crate::paths::ensure_private_dir(&dir).map_err(internal)?;
        let ttl = Duration::from_millis(self.clip.ttl_ms.load(Ordering::Relaxed));
        sweep(&dir, ttl);
        let dst = match src.extension() {
            Some(ext) => dir.join(format!("{id}.{}", ext.to_string_lossy())),
            None => dir.join(id.to_string()),
        };
        let _ = std::fs::remove_file(&dst);
        if std::fs::hard_link(src, &dst).is_err() {
            std::fs::copy(src, &dst).map_err(internal)?;
        }
        let del = dst.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let _ = std::fs::remove_file(&del);
        });
        Ok(dst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This process vs. a child in a new session (`setsid`, no terminal) vs. a child in ours.
    #[test]
    fn of_pane_is_session_or_terminal() {
        let me = std::process::id() as i32;
        assert!(of_pane(me, me));
        let mut same = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("5");
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                libc::setsid();
                Ok(())
            })
        };
        let mut other = cmd.spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(of_pane(same.id() as i32, me), "a child in the same session");
        assert!(!of_pane(other.id() as i32, me), "a child in its own session");
        assert!(!of_pane(me, other.id() as i32));
        assert!(!of_pane(0, me) && !of_pane(me, 0) && !of_pane(-1, me) && !of_pane(i32::MAX, me));
        for c in [&mut same, &mut other] {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    #[test]
    fn shim_goes_first_on_path_once() {
        let mut env = vec![("PATH".into(), OsString::from("/usr/bin:/shim:/bin")), ("HOME".into(), "/h".into())];
        prepend_shim(&mut env, std::path::Path::new("/shim"));
        let get = |k: &str| env.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("PATH"), OsString::from("/shim:/usr/bin:/bin"));
        assert_eq!(get("MMUX_SHIM_DIR"), OsString::from("/shim"));
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
    }
}
