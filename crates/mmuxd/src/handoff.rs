//! Re-exec upgrade handoff (§15, task H1).
//!
//! ```text
//! mmuxd upgrade ──SIGUSR2──▶ old daemon
//!   1. freeze every pane actor: flush input, encode the full emulator
//!      (snapshot_encode: screen + scrollback + modes + Kitty images),
//!      hand back the PTY master (FD_CLOEXEC cleared) + child pid + seq
//!   2. manifest (sessions, panes, fds, vt snapshots) → a memory-only fd
//!      (memfd / unlinked shm; never on disk), titles + command lines redacted
//!      like the journal; the listening socket is a dup without CLOEXEC
//!   3. execve(<installed mmuxd>, serve --socket S --handoff-fd N)
//!        same pid: PTY children stay our children (waitpid keeps working),
//!        systemd/launchd see the same main pid; client connections close
//! new daemon ◀─ reads the manifest, adopts listener + masters, restarts the
//!   pane actors at the old seq (clients resume with resume_seq), nvim brokers
//! exec failure → the old daemon adopts its own manifest again and keeps going.
//! ```

use std::{
    ffi::{CString, OsStr},
    os::{
        fd::{FromRawFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use base64::Engine;
use mmux_proto::{
    ids::SessionId,
    model::{Pane, Session},
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::{pane::PaneCmd, Daemon};

pub const MANIFEST_VERSION: u32 = 1;

/// One pane as handed over.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandedPane {
    pub pane: Pane,
    /// PTY master (inherited fd), -1 when the child had already exited.
    pub fd: RawFd,
    pub pid: i32,
    pub seq: u64,
    /// `mmux_vt::Terminal::snapshot_encode`, base64.
    pub vt: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub from_version: String,
    pub from_started_at: u64,
    /// Listening socket (inherited fd), -1 if none.
    pub listener_fd: RawFd,
    pub sessions: Vec<Session>,
    pub scrollback: Vec<(SessionId, bool)>,
    pub panes: Vec<HandedPane>,
    /// Agent states (daemon memory): carried so a blocked agent stays blocked.
    #[serde(default)]
    pub agents: Vec<crate::agents::Handed>,
}

/// What a pane actor hands back when frozen.
#[derive(Debug)]
pub struct Frozen {
    pub pane: Pane,
    pub fd: RawFd,
    pub pid: i32,
    pub seq: u64,
    pub vt: Vec<u8>,
}

static EXE: OnceLock<PathBuf> = OnceLock::new();

/// Remember the binary path at startup: after `mv mmuxd.new mmuxd` the
/// running image's `/proc/self/exe` says "(deleted)", the path is what we
/// exec. `$MMUX_HANDOFF_EXE` overrides (tests).
pub fn record_exe() {
    if let Some(p) = std::env::args_os().next().and_then(|a| link_path(Path::new(&a))).or_else(|| std::env::current_exe().ok()) {
        let _ = EXE.set(p);
    }
}

/// R-SINGLE: started through the `mmuxd` link (`~/.local/bin/mmuxd` → `mmux`), keep
/// re-execing / spawning through the link, not the resolved `mmux` (`current_exe`), so the
/// daemon keeps its `mmuxd` process name (pgrep/pkill/systemd) and its argv shape.
/// Only an explicit path (with a `/`) counts; a bare name falls back to `current_exe`.
fn link_path(argv0: &Path) -> Option<PathBuf> {
    if argv0.file_name()? != "mmuxd" || argv0.parent().is_none_or(|d| d.as_os_str().is_empty()) {
        return None;
    }
    std::fs::symlink_metadata(argv0).ok()?.file_type().is_symlink().then_some(())?;
    Some(std::fs::canonicalize(argv0.parent()?).ok()?.join("mmuxd"))
}

/// This binary as recorded at start ([`record_exe`]; the `mmuxd` link when started through it).
pub fn self_path() -> Option<PathBuf> { EXE.get().cloned().or_else(|| std::env::current_exe().ok()) }

pub fn exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MMUX_HANDOFF_EXE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    EXE.get().cloned().or_else(|| std::env::current_exe().ok())
}

pub fn set_cloexec(fd: RawFd, on: bool) -> std::io::Result<()> {
    unsafe {
        let f = libc::fcntl(fd, libc::F_GETFD);
        if f < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let nf = if on { f | libc::FD_CLOEXEC } else { f & !libc::FD_CLOEXEC };
        if libc::fcntl(fd, libc::F_SETFD, nf) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// `dup` of `fd` (≥ 3, close-on-exec) kept for the handoff.
pub fn dup_cloexec(fd: RawFd) -> std::io::Result<RawFd> {
    let r = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// Memory-only fd of `len` bytes, mapped read-write: memfd on Linux, an
/// unlinked POSIX shm object elsewhere. Never a file on disk (private panes'
/// screens are in the manifest).
fn anon_fd(len: usize) -> std::io::Result<RawFd> {
    #[cfg(target_os = "linux")]
    let fd = unsafe { libc::memfd_create(c"mmux-handoff".as_ptr(), 0) };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe {
        let name = CString::new(format!("/mmux-h{}-{}", std::process::id(), crate::now_ms() % 1_000_000)).unwrap();
        let fd = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600 as libc::c_uint);
        if fd >= 0 {
            libc::shm_unlink(name.as_ptr());
        }
        fd
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::ftruncate(fd, len as libc::off_t) } != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(fd)
}

fn map(fd: RawFd, len: usize, write: bool) -> std::io::Result<*mut u8> {
    let prot = if write { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
    if p == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    Ok(p.cast())
}

/// Serialize `m` into a memory-only fd (no CLOEXEC): 8-byte length + JSON.
pub fn write_manifest(m: &Manifest) -> std::io::Result<RawFd> {
    let body = serde_json::to_vec(m).map_err(std::io::Error::other)?;
    let len = body.len() + 8;
    let fd = anon_fd(len)?;
    match map(fd, len, true) {
        Ok(p) => unsafe {
            std::ptr::copy_nonoverlapping((body.len() as u64).to_le_bytes().as_ptr(), p, 8);
            std::ptr::copy_nonoverlapping(body.as_ptr(), p.add(8), body.len());
            libc::munmap(p.cast(), len);
        },
        Err(e) => {
            unsafe { libc::close(fd) };
            return Err(e);
        }
    }
    set_cloexec(fd, false)?;
    Ok(fd)
}

/// Read (and close) a manifest fd.
pub fn read_manifest(fd: RawFd) -> std::io::Result<Manifest> {
    let f = unsafe { std::fs::File::from_raw_fd(fd) };
    let size = f.metadata()?.len() as usize;
    if size < 8 {
        return Err(std::io::Error::other("handoff manifest truncated"));
    }
    let p = map(fd, size, false)?;
    let body = unsafe {
        let mut n = [0u8; 8];
        std::ptr::copy_nonoverlapping(p, n.as_mut_ptr(), 8);
        let n = (u64::from_le_bytes(n) as usize).min(size - 8);
        let v = std::slice::from_raw_parts(p.add(8), n).to_vec();
        libc::munmap(p.cast(), size);
        v
    };
    drop(f);
    let m: Manifest = serde_json::from_slice(&body).map_err(std::io::Error::other)?;
    if m.version != MANIFEST_VERSION {
        return Err(std::io::Error::other(format!("handoff manifest v{} (want v{MANIFEST_VERSION})", m.version)));
    }
    Ok(m)
}

/// The pane metadata that crosses the exec gets the same treatment as the
/// journal (§16, review-2 F9): command lines and titles redacted, secret env
/// overrides dropped. (The live screen itself travels in `vt`.)
pub fn scrub(p: &mut Pane) {
    p.last_command = p.last_command.as_deref().map(crate::config::redact_command);
    p.title = crate::config::redact_command(&p.title);
    p.env_overrides.retain(|k, _| !crate::daemon::is_secret_env(k));
}

pub fn b64(b: &[u8]) -> String { base64::engine::general_purpose::STANDARD.encode(b) }
pub fn unb64(s: &str) -> Vec<u8> { base64::engine::general_purpose::STANDARD.decode(s).unwrap_or_default() }

/// Freeze every pane and build the manifest. Pane actors stop; their masters
/// now belong to the manifest.
pub async fn collect(d: &Arc<Daemon>, listener_fd: RawFd) -> Manifest {
    let hs: Vec<_> = d.panes.lock().unwrap().values().cloned().collect();
    let mut waits = Vec::new();
    for h in hs {
        let (tx, rx) = oneshot::channel();
        if h.send(PaneCmd::Handoff(tx)) {
            waits.push(rx);
        }
    }
    let mut panes = Vec::new();
    for w in waits {
        if let Ok(Ok(mut f)) = tokio::time::timeout(Duration::from_secs(5), w).await {
            scrub(&mut f.pane);
            panes.push(HandedPane { pane: f.pane, fd: f.fd, pid: f.pid, seq: f.seq, vt: b64(&f.vt) });
        }
    }
    let sessions: Vec<Session> = d.sessions.lock().unwrap().values().cloned().collect();
    Manifest {
        version: MANIFEST_VERSION,
        from_version: crate::VERSION.to_owned(),
        from_started_at: d.started_at,
        listener_fd,
        sessions,
        scrollback: d.scrollback_overrides(),
        panes,
        agents: d.agents_handoff(),
    }
}

/// R-SINGLE: the daemon CLI is `mmux daemon …` in the single `mmux` binary and
/// plain `mmuxd …` for a `mmuxd` binary or link. `Some("daemon")` when `exe` is `mmux`.
pub fn daemon_prefix(exe: &Path) -> Option<&'static str> {
    (exe.file_name().and_then(OsStr::to_str) == Some("mmux")).then_some("daemon")
}

/// argv for the new image.
pub fn exec_argv(exe: &Path, socket: &Path, manifest_fd: RawFd) -> Vec<CString> {
    let c = |s: &OsStr| CString::new(s.as_bytes()).unwrap_or_default();
    let mut v = vec![c(exe.as_os_str())];
    v.extend(daemon_prefix(exe).map(|p| c(OsStr::new(p))));
    v.extend([
        c(OsStr::new("serve")),
        c(OsStr::new("--socket")),
        c(socket.as_os_str()),
        c(OsStr::new("--handoff-fd")),
        c(OsStr::new(&manifest_fd.to_string())),
    ]);
    v
}

/// Hand over to the installed binary. Returns only on failure, after the
/// daemon has re-adopted its panes.
pub async fn run(d: &Arc<Daemon>, listener_dup: RawFd, socket: &Path) -> String {
    let Some(exe) = exe() else {
        tracing::error!("handoff: no executable path; staying up");
        return "no executable path".into();
    };
    let t0 = std::time::Instant::now();
    tracing::info!(exe = %exe.display(), version = env!("CARGO_PKG_VERSION"), "handoff: freezing panes, exec {}", exe.display());
    d.begin_handoff().await;
    let m = collect(d, listener_dup).await;
    let n = m.panes.len();
    let err = match write_manifest(&m) {
        Ok(mfd) => {
            if let Err(e) = set_cloexec(listener_dup, false) {
                tracing::warn!(err = %e, "handoff: clearing FD_CLOEXEC on the listener");
            }
            for p in &m.panes {
                if p.fd >= 0 {
                    if let Err(e) = set_cloexec(p.fd, false) {
                        tracing::warn!(pane = %p.pane.id, err = %e, "handoff: clearing FD_CLOEXEC on a pty master");
                    }
                }
            }
            if let Some(j) = &d.journal {
                if let Err(e) = j.sync() {
                    tracing::warn!(err = %e, "handoff: journal fsync before exec");
                }
            }
            let argv = exec_argv(&exe, socket, mfd);
            let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            tracing::info!(panes = n, dur_ms = t0.elapsed().as_millis() as u64, "handoff: exec with {n} pane(s)");
            // execv keeps the environment (INVOCATION_ID etc.) and the pid.
            unsafe { libc::execv(ptrs[0], ptrs.as_ptr()) };
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(mfd) };
            format!("exec {}: {e}", exe.display())
        }
        Err(e) => format!("manifest: {e}"),
    };
    tracing::error!(err = %err, panes = n, "handoff failed ({err}); resuming in place");
    if let Err(e) = set_cloexec(listener_dup, true) {
        tracing::warn!(err = %e, "handoff: restoring FD_CLOEXEC on the listener");
    }
    d.adopt(m, true);
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_memory_only_and_redacted() {
        let mut pane = Pane { title: "mysql -psecretpw prod".into(), last_command: Some("export GITHUB_TOKEN=ghp_SECRET".into()), ..Default::default() };
        pane.env_overrides.insert("GITHUB_TOKEN".into(), "ghp_ENV".into());
        pane.env_overrides.insert("KEEP".into(), "kept".into());
        scrub(&mut pane);
        let m = Manifest { version: MANIFEST_VERSION, listener_fd: -1, panes: vec![HandedPane { pane, fd: -1, pid: 1, seq: 9, vt: b64(b"screen") }], ..Default::default() };
        let fd = write_manifest(&m).unwrap();
        // no name anywhere: an unlinked memory object
        #[cfg(target_os = "linux")]
        {
            let l = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
            assert!(l.to_string_lossy().starts_with("/memfd:"), "memfd, not a file: {l:?}");
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0);
            assert_eq!(st.st_nlink, 0, "manifest has no directory entry");
        }
        let back = read_manifest(fd).unwrap();
        let json = serde_json::to_string(&back).unwrap();
        for secret in ["secretpw", "ghp_SECRET", "ghp_ENV"] {
            assert!(!json.contains(secret), "{secret} leaked: {json}");
        }
        let p = &back.panes[0];
        assert!(p.pane.title.contains(crate::config::REDACTED), "{}", p.pane.title);
        assert!(p.pane.last_command.as_deref().unwrap().contains(crate::config::REDACTED));
        assert_eq!(p.pane.env_overrides.get("KEEP").map(String::as_str), Some("kept"));
        assert_eq!((p.seq, unb64(&p.vt)), (9, b"screen".to_vec()));
    }
}
