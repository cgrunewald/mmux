//! The process on the other end of a local unix socket, and whether it is a
//! process of a pane (CONTRACTS §12 item 6, §14: `clip.get`, `agent.report`).
//!
//! ```text
//! accept ─▶ Peer { pid (SO_PEERCRED / LOCAL_PEEREPID), start (proc start time) }
//!   request that names a pane ─▶ Peer::current()? ── start time changed / gone ─▶ refused (pid reused)
//!                               └▶ of_pane(pid, pane shell pid):
//!                                    same session ∨ same controlling tty ∨ pane shell among ppid ancestors
//! ```
//!
//! None of the three can be faked by another process of the same user: a
//! session is joined only by being born into it, a terminal that is already a
//! session's controlling terminal can't be taken without root, and a parent is
//! chosen by the kernel at fork. A pane process that double-forks and lets its
//! child be reparented (to init / launchd) *and* calls `setsid` loses all three.

use mmux_proto::{error::ErrorCode, ids::PaneId, RpcError};

use crate::{daemon::rpc, server::ConnCtx};

/// A local socket's peer process, taken at accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    /// [`start_time`] of `pid` at accept (`None`: it was already gone, or unknown here).
    pub start: Option<u64>,
}

impl Peer {
    /// The peer `pid`, with its start time read now (call right at accept).
    pub fn at_accept(pid: Option<i32>) -> Option<Peer> { pid.filter(|p| *p > 0).map(|pid| Peer { pid, start: start_time(pid) }) }

    /// `pid` still names the process that connected: alive with the same
    /// start time. False once it exited, even if the pid was reused since.
    pub fn current(&self) -> bool { self.start.is_some() && start_time(self.pid) == self.start }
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
        let Some(p) = conn.peer else {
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

    /// The start time is stable for a live process and differs (or is gone)
    /// once the pid names something else.
    #[test]
    fn peer_current_follows_start_time() {
        let me = Peer::at_accept(Some(std::process::id() as i32)).unwrap();
        assert!(me.start.is_some() && me.current(), "{me:?}");
        assert!(!Peer { start: me.start.map(|s| s + 1), ..me }.current(), "another process under the same pid");
        assert!(!Peer { start: None, ..me }.current(), "start unknown at accept");
        let mut c = Command::new("sleep").arg("5").spawn().unwrap();
        let p = Peer::at_accept(Some(c.id() as i32)).unwrap();
        assert!(p.current());
        c.kill().unwrap();
        c.wait().unwrap();
        assert!(!p.current(), "exited");
        assert_eq!(Peer::at_accept(Some(0)), None);
        assert_eq!(Peer::at_accept(None), None);
    }
}
