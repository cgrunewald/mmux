//! The process on the other end of a local unix socket, and whether it is a
//! process of a pane (CONTRACTS §12 item 6, §14: `clip.get`, `agent.report`).
//!
//! ```text
//! accept ─▶ Peer { pid, id: kernel identity of the process that connect()ed }
//!             macOS: LOCAL_PEERTOKEN audit token → pid + pidversion (Ident::Version)
//!             Linux: SO_PEERPIDFD (≥ 6.5) → a pidfd (Ident::PidFd); older: start time (Ident::Start)
//!   request that names a pane ─▶ Peer::current()? ── version changed / pidfd dead / start changed ─▶ refused
//!                               └▶ of_pane(pid, pane shell pid):
//!                                    same session ∨ same controlling tty ∨ pane shell among ppid ancestors
//!                               └▶ Peer::current() again (the walk read state by pid)
//! ```
//!
//! The token and the pidfd are taken by the kernel at `connect()`, so a pid
//! reused between connect and accept can't pass for the peer: pidversion is
//! bumped for every new process (never shared by two processes with the same
//! pid), and a pidfd names one process for its lifetime (it never follows the
//! pid to a new process). The start-time fallback is read at accept, so it
//! still trusts the pid for that short window.
//!
//! None of the three pane relations can be faked by another process of the same user: a
//! session is joined only by being born into it, a terminal that is already a
//! session's controlling terminal can't be taken without root, and a parent is
//! chosen by the kernel at fork. A pane process that double-forks and lets its
//! child be reparented (to init / launchd) *and* calls `setsid` loses all three.

use std::os::fd::BorrowedFd;
#[cfg(target_os = "linux")]
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
};

use mmux_proto::{error::ErrorCode, ids::PaneId, RpcError};

use crate::{daemon::rpc, server::ConnCtx};

/// What names one process for its whole life, unlike its pid.
#[derive(Debug, Clone)]
pub enum Ident {
    /// macOS pidversion (`audit_token_t` val\[7\], `proc_uniqidentifierinfo.p_idversion`).
    #[cfg(target_os = "macos")]
    Version(i32),
    /// Linux pidfd (`SO_PEERPIDFD` or `pidfd_open`): signal 0 through it fails once the process is gone.
    #[cfg(target_os = "linux")]
    PidFd(Arc<OwnedFd>),
    /// [`start_time`] read at accept (no kernel identity here).
    Start(u64),
    /// Nothing known: never current.
    Unknown,
}

impl PartialEq for Ident {
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            #[cfg(target_os = "macos")]
            (Ident::Version(a), Ident::Version(b)) => a == b,
            #[cfg(target_os = "linux")]
            (Ident::PidFd(a), Ident::PidFd(b)) => Arc::ptr_eq(a, b),
            (Ident::Start(a), Ident::Start(b)) => a == b,
            (Ident::Unknown, Ident::Unknown) => true,
            _ => false,
        }
    }
}
impl Eq for Ident {}

/// A local socket's peer process, taken at accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    /// The identity of that process (what [`Peer::current`] checks).
    pub id: Ident,
}

impl Peer {
    /// The peer of the connected unix socket `sock` (`pid`: `SO_PEERCRED` /
    /// `LOCAL_PEEREPID`, used when the kernel gives no identity). Call right at accept.
    pub fn of_socket(sock: BorrowedFd<'_>, pid: Option<i32>) -> Option<Peer> {
        #[cfg(target_os = "macos")]
        if let Some((pid, v)) = peer_token(sock) {
            return (pid > 0).then_some(Peer { pid, id: Ident::Version(v) });
        }
        #[cfg(target_os = "linux")]
        if let (Some(pid), Some(fd)) = (pid.filter(|p| *p > 0), peer_pidfd(sock)) {
            return Some(Peer { pid, id: Ident::PidFd(Arc::new(fd)) });
        }
        let _ = sock;
        Peer::at_accept(pid)
    }

    /// The process `pid` is now (no socket: tests, or a kernel without
    /// socket identities); the identity read now, so the pid is trusted until then.
    pub fn at_accept(pid: Option<i32>) -> Option<Peer> {
        let pid = pid.filter(|p| *p > 0)?;
        #[cfg(target_os = "macos")]
        if let Some(v) = pid_version(pid) {
            return Some(Peer { pid, id: Ident::Version(v) });
        }
        #[cfg(target_os = "linux")]
        if let Some(fd) = pidfd_open(pid) {
            return Some(Peer { pid, id: Ident::PidFd(Arc::new(fd)) });
        }
        Some(Peer { pid, id: start_time(pid).map_or(Ident::Unknown, Ident::Start) })
    }

    /// `pid` still names the process that connected. False once it exited,
    /// even if the pid was reused since.
    pub fn current(&self) -> bool {
        match &self.id {
            #[cfg(target_os = "macos")]
            Ident::Version(v) => pid_version(self.pid) == Some(*v),
            #[cfg(target_os = "linux")]
            Ident::PidFd(fd) => pidfd_alive(fd),
            Ident::Start(s) => start_time(self.pid) == Some(*s),
            Ident::Unknown => false,
        }
    }
}

/// `LOCAL_PEERTOKEN`: the peer's audit token as the kernel saved it at
/// `connect()` → (pid = val\[5\], pidversion = val\[7\]).
#[cfg(target_os = "macos")]
fn peer_token(sock: BorrowedFd<'_>) -> Option<(i32, i32)> {
    use std::os::fd::AsRawFd;
    let mut t = [0u32; 8];
    let mut len = std::mem::size_of_val(&t) as libc::socklen_t;
    // SAFETY: `t` is a writable audit_token_t-sized buffer and `len` says so.
    let r = unsafe { libc::getsockopt(sock.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERTOKEN, t.as_mut_ptr().cast(), &mut len) };
    (r == 0 && len as usize == std::mem::size_of_val(&t)).then_some((t[5] as i32, t[7] as i32))
}

/// `struct proc_uniqidentifierinfo` (<sys/proc_info.h>; not in the libc crate).
#[cfg(target_os = "macos")]
#[repr(C)]
struct UniqIdentifierInfo {
    uuid: [u8; 16],
    uniqueid: u64,
    puniqueid: u64,
    idversion: i32,
    orig_ppidversion: i32,
    reserve2: u64,
    reserve3: u64,
}

#[cfg(target_os = "macos")]
const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

/// `pid`'s pidversion now (the audit token's val\[7\]); `None`: gone.
#[cfg(target_os = "macos")]
pub fn pid_version(pid: i32) -> Option<i32> {
    // SAFETY: plain-old-data, all zeroes is valid.
    let mut u: UniqIdentifierInfo = unsafe { std::mem::zeroed() };
    let sz = std::mem::size_of::<UniqIdentifierInfo>() as i32;
    // SAFETY: `u` is a properly sized, writable proc_uniqidentifierinfo.
    let r = unsafe { libc::proc_pidinfo(pid, PROC_PIDUNIQIDENTIFIERINFO, 0, (&mut u as *mut UniqIdentifierInfo).cast(), sz) };
    (r == sz).then_some(u.idversion)
}

/// `SO_PEERPIDFD` (Linux ≥ 6.5): a pidfd for the process that `connect()`ed.
#[cfg(target_os = "linux")]
fn peer_pidfd(sock: BorrowedFd<'_>) -> Option<OwnedFd> {
    let mut fd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `fd` is a writable c_int and `len` says so.
    let r = unsafe { libc::getsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERPIDFD, (&mut fd as *mut libc::c_int).cast(), &mut len) };
    // SAFETY: on success the kernel installed a new fd that we now own.
    (r == 0 && fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `pidfd_open(pid)` (Linux ≥ 5.3).
#[cfg(target_os = "linux")]
fn pidfd_open(pid: i32) -> Option<OwnedFd> {
    // SAFETY: no memory arguments; a new fd on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    // SAFETY: on success the kernel installed a new fd that we now own.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// The process behind `fd` has not been reaped (its pid can't name another process yet).
#[cfg(target_os = "linux")]
fn pidfd_alive(fd: &OwnedFd) -> bool {
    // SAFETY: signal 0 = existence check only; null siginfo is allowed.
    let r = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), 0, std::ptr::null::<libc::siginfo_t>(), 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether process `caller` is a process of the pane whose shell (session
/// leader, `setsid` at spawn) is `root`: the same session, the same
/// controlling terminal, or `root` among its ancestors (a pane program's
/// `setsid` child that has no terminal any more).
pub fn of_pane(caller: i32, root: i32) -> bool {
    if caller <= 0 || root <= 0 {
        return false;
    }
    // SAFETY: getsid has no memory preconditions; -1 = no such process.
    let (a, b) = unsafe { (libc::getsid(caller), libc::getsid(root)) };
    if a > 0 && a == b {
        return true;
    }
    if matches!((ctty(caller), ctty(root)), (Some(a), Some(b)) if a == b) {
        return true;
    }
    descends_from(caller, root)
}

/// `root` is `pid`'s parent, grandparent, … (≤ 64 steps, stops at pid 1).
pub fn descends_from(pid: i32, root: i32) -> bool {
    let mut p = pid;
    for _ in 0..64 {
        match ppid(p) {
            Some(q) if q == root => return true,
            Some(q) if q > 1 && q != p => p = q,
            _ => return false,
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn bsdinfo(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `bi` is a properly sized, writable proc_bsdinfo.
    let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast(), sz) };
    (r == sz).then_some(bi)
}

/// `pid`'s start time (µs since the epoch on macOS, clock ticks since boot on
/// Linux: `/proc/<pid>/stat` field 22). Only compared with itself.
#[cfg(target_os = "macos")]
pub fn start_time(pid: i32) -> Option<u64> { bsdinfo(pid).map(|b| b.pbi_start_tvsec * 1_000_000 + b.pbi_start_tvusec) }

#[cfg(target_os = "macos")]
fn ppid(pid: i32) -> Option<i32> { bsdinfo(pid).map(|b| b.pbi_ppid as i32) }

/// The device of `pid`'s controlling terminal (`None`: none, gone, or unknown here).
#[cfg(target_os = "macos")]
pub fn ctty(pid: i32) -> Option<u64> {
    // NODEV (all ones) = no controlling terminal
    bsdinfo(pid).filter(|b| b.e_tdev != 0 && b.e_tdev != u32::MAX).map(|b| u64::from(b.e_tdev))
}

/// `/proc/<pid>/stat` fields after `(comm)`: index 0 = field 3 (state).
#[cfg(target_os = "linux")]
fn stat_field(pid: i32, field: usize) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    s.rsplit_once(')')?.1.split_whitespace().nth(field - 3)?.parse().ok()
}

/// `pid`'s start time (µs since the epoch on macOS, clock ticks since boot on
/// Linux: `/proc/<pid>/stat` field 22). Only compared with itself.
#[cfg(target_os = "linux")]
pub fn start_time(pid: i32) -> Option<u64> { stat_field(pid, 22) }

#[cfg(target_os = "linux")]
fn ppid(pid: i32) -> Option<i32> { stat_field(pid, 4).map(|p| p as i32) }

/// The device of `pid`'s controlling terminal (`None`: none, gone, or unknown here).
#[cfg(target_os = "linux")]
pub fn ctty(pid: i32) -> Option<u64> { stat_field(pid, 7).filter(|t| *t != 0) }

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn start_time(_: i32) -> Option<u64> { None }
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn ppid(_: i32) -> Option<i32> { None }
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn ctty(_: i32) -> Option<u64> { None }

/// Who besides a process of the pane may make a request that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Others {
    /// Nobody (`clip.get`: the clipboard leaves the Mac).
    Refused,
    /// The app's connections (`agent.report`): QUIC / in-process ones (no local
    /// process) and local ones from a process outside every pane of this daemon
    /// (the app on this Mac, the `mmuxd bridge` its ssh starts, `mmux ctl` tooling).
    App,
}

impl crate::Daemon {
    /// The pane shell pid of every live pane.
    fn pane_roots(&self) -> Vec<(PaneId, Option<u32>)> { self.panes.lock().unwrap().values().map(|h| (h.id, h.info.lock().unwrap().pane.pid)).collect() }

    /// May `conn` make `method` naming `pane`? A process of the pane always;
    /// `others` says who else. `Err(PermissionDenied)` names why not.
    pub(crate) fn check_caller(&self, conn: &ConnCtx, pane: PaneId, method: &str, others: Others) -> Result<(), RpcError> {
        let roots = self.pane_roots();
        let root = roots.iter().find(|(id, _)| *id == pane).and_then(|(_, r)| *r).map(|r| r as i32);
        let deny = |who: String, why: &str| {
            tracing::info!(%pane, "{method} refused: {who} {why}");
            Err(rpc(ErrorCode::PermissionDenied, format!("{method}: {who} {why}; $MMUX_PANE alone is not trusted")))
        };
        let Some(p) = &conn.peer else {
            return match (others, conn.internal) {
                (Others::App, false) => Ok(()),
                (_, true) => deny("a plugin".into(), &format!("is not a process of pane {pane}")),
                (Others::Refused, false) => deny("a caller without a local process".into(), &format!("is not a process of pane {pane} (not in its session, not on its terminal)")),
            };
        };
        let who = format!("pid {}", p.pid);
        if !p.current() {
            return deny(who, "exited (or its pid now names another process) since it connected");
        }
        let mine = root.is_some_and(|r| of_pane(p.pid, r));
        let outside = || !roots.iter().any(|(_, r)| r.is_some_and(|r| of_pane(p.pid, r as i32)));
        let ok = mine || (others == Others::App && outside());
        // the walk read /proc state of `p.pid`: still the same process?
        if !p.current() {
            return deny(who, "exited (or its pid now names another process) since it connected");
        }
        if ok {
            return Ok(());
        }
        match others {
            Others::Refused => deny(who, &format!("is not a process of pane {pane} (not in its session, not on its terminal, not its descendant)")),
            Others::App => deny(who, &format!("is not a process of pane {pane} but of another pane (a pane may report only on itself)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn setsid(cmd: &mut Command) -> &mut Command {
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(cmd, || {
                libc::setsid();
                Ok(())
            })
        }
    }

    /// This process vs. a child in ours vs. a `setsid` child (ancestor walk)
    /// vs. a `setsid` grandchild orphaned by its parent (reparented: nothing).
    #[test]
    fn of_pane_is_session_terminal_or_ancestor() {
        let me = std::process::id() as i32;
        assert!(of_pane(me, me));
        let mut same = Command::new("sleep").arg("5").spawn().unwrap();
        let mut other = setsid(Command::new("sleep").arg("5")).spawn().unwrap();
        // sh (new session) starts `sleep` in the background, prints its pid, exits: sleep is reparented
        let orphan = setsid(Command::new("/bin/sh").args(["-c", "sleep 5 </dev/null >/dev/null 2>&1 & echo $!"]))
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        let orphan: i32 = String::from_utf8_lossy(&orphan.stdout).trim().parse().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(of_pane(same.id() as i32, me), "a child in the same session");
        assert!(of_pane(other.id() as i32, me), "a setsid child: the pane is its parent");
        assert!(!of_pane(orphan, me), "a setsid grandchild whose parent exited");
        assert!(!of_pane(me, other.id() as i32), "the parent is not of its child's pane");
        assert!(!of_pane(0, me) && !of_pane(me, 0) && !of_pane(-1, me) && !of_pane(i32::MAX, me));
        for c in [&mut same, &mut other] {
            let _ = c.kill();
            let _ = c.wait();
        }
        // SAFETY: plain kill of our own orphaned sleep.
        unsafe { libc::kill(orphan, libc::SIGKILL) };
    }

    /// A child that is started, identified, then killed and reaped: its identity
    /// (whatever kind this platform uses) names a process that is gone.
    fn dead_ident() -> Ident {
        let mut c = Command::new("sleep").arg("5").spawn().unwrap();
        let p = Peer::at_accept(Some(c.id() as i32)).unwrap();
        assert!(p.current(), "{p:?}");
        c.kill().unwrap();
        c.wait().unwrap();
        assert!(!p.current(), "exited and reaped: {p:?}");
        p.id
    }

    /// The identity is stable for a live process and fails once the pid names
    /// something else (here: our pid with another process's identity).
    #[test]
    fn peer_current_follows_the_process_not_the_pid() {
        let me = Peer::at_accept(Some(std::process::id() as i32)).unwrap();
        assert!(me.current(), "{me:?}");
        #[cfg(target_os = "macos")]
        assert!(matches!(me.id, Ident::Version(_)), "kernel identity on macOS: {me:?}");
        #[cfg(target_os = "linux")]
        assert!(matches!(me.id, Ident::PidFd(_) | Ident::Start(_)), "{me:?}");
        assert!(!Peer { id: dead_ident(), ..me.clone() }.current(), "another process under the same pid");
        assert!(!Peer { id: Ident::Unknown, ..me.clone() }.current(), "nothing known");
        let st = start_time(me.pid).unwrap();
        assert!(Peer { id: Ident::Start(st), ..me.clone() }.current(), "start-time fallback, same process");
        assert!(!Peer { id: Ident::Start(st + 1), ..me.clone() }.current(), "start-time fallback, other process");
        assert_eq!(Peer::at_accept(Some(0)), None);
        assert_eq!(Peer::at_accept(None), None);
    }

    /// This test binary, re-run as [`connect_helper`]: connects to `sock`, prints `MMUX-PEER-CONNECTED`, sleeps `secs`, exits.
    fn connect_from_child(sock: &std::path::Path, secs: u32) -> std::process::Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "peer::tests::connect_helper", "--nocapture", "--test-threads=1"])
            .env("MMUX_PEER_HELPER", sock)
            .env("MMUX_PEER_HELPER_SECS", secs.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Not a test on its own: the child of [`connect_from_child`] (no perl / nc on minimal Linux images).
    #[test]
    fn connect_helper() {
        let Some(sock) = std::env::var_os("MMUX_PEER_HELPER") else { return };
        let secs: u64 = std::env::var("MMUX_PEER_HELPER_SECS").unwrap().parse().unwrap();
        let _s = std::os::unix::net::UnixStream::connect(sock).unwrap();
        use std::io::Write;
        let mut o = std::io::stdout();
        o.write_all(b"\nMMUX-PEER-CONNECTED\n").unwrap();
        o.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(secs));
        std::process::exit(0);
    }

    /// The kernel's identity of the process that connect()ed: right for a live
    /// peer, and not current for a peer that exited before the accept (macOS
    /// audit token, Linux ≥ 6.5 pidfd; the start-time fallback sees it gone too).
    #[test]
    fn of_socket_names_the_connecting_process() {
        use std::{os::fd::AsFd, os::unix::net::UnixListener};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let l = UnixListener::bind(&path).unwrap();
        // live peer: same pid as the child, current
        let mut live = connect_from_child(&path, 5);
        read_c(&mut live);
        let (s, _) = l.accept().unwrap();
        let p = Peer::of_socket(s.as_fd(), Some(live.id() as i32)).unwrap();
        assert_eq!(p.pid, live.id() as i32, "{p:?}");
        assert!(p.current(), "{p:?}");
        #[cfg(target_os = "macos")]
        assert!(matches!(p.id, Ident::Version(_)), "LOCAL_PEERTOKEN: {p:?}");
        #[cfg(target_os = "linux")]
        {
            // a kernel ≥ 6.5 must give SO_PEERPIDFD (the fallback would hide a broken getsockopt)
            let rel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            let v: Vec<u32> = rel.split(|c: char| !c.is_ascii_digit()).take(2).filter_map(|x| x.parse().ok()).collect();
            if v.len() == 2 && (v[0], v[1]) >= (6, 5) {
                assert!(linux_peerpidfd(), "kernel {rel}: SO_PEERPIDFD");
            }
            if linux_peerpidfd() {
                assert!(matches!(p.id, Ident::PidFd(_)), "SO_PEERPIDFD: {p:?}");
            }
        }
        // the identity comes from the kernel's record of connect(), not from the pid we pass
        let me = std::process::id() as i32;
        let q = Peer::of_socket(s.as_fd(), Some(me)).unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(q.pid, live.id() as i32, "LOCAL_PEERTOKEN names the connecting process: {q:?}");
        #[cfg(target_os = "linux")]
        if let Ident::PidFd(fd) = &q.id {
            let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd())).unwrap();
            let pid = info.lines().find_map(|l| l.strip_prefix("Pid:")).map(|v| v.trim().parse::<i32>().unwrap());
            assert_eq!(pid, Some(live.id() as i32), "SO_PEERPIDFD names the connecting process: {info}");
        }
        live.kill().unwrap();
        live.wait().unwrap();
        assert!(!p.current(), "exited after accept: {p:?}");
        // a peer that connected and was reaped before the accept
        let mut gone = connect_from_child(&path, 0);
        read_c(&mut gone);
        let gpid = gone.id() as i32;
        gone.wait().unwrap();
        let (s, _) = l.accept().unwrap();
        let p = Peer::of_socket(s.as_fd(), Some(gpid));
        assert!(!p.as_ref().is_some_and(Peer::current), "exited before accept: {p:?}");
    }

    /// Wait for the helper's `MMUX-PEER-CONNECTED` line (it connected); the test harness may print before it.
    fn read_c(c: &mut std::process::Child) {
        use std::io::BufRead;
        let out = c.stdout.as_mut().unwrap();
        let mut r = std::io::BufReader::new(out);
        let mut l = String::new();
        while r.read_line(&mut l).unwrap() > 0 {
            if l.contains("MMUX-PEER-CONNECTED") {
                return;
            }
            l.clear();
        }
        panic!("helper exited without connecting");
    }

    /// The kernel here has `SO_PEERPIDFD` (≥ 6.5).
    #[cfg(target_os = "linux")]
    fn linux_peerpidfd() -> bool {
        use std::os::fd::AsFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        peer_pidfd(a.as_fd()).is_some()
    }
}
