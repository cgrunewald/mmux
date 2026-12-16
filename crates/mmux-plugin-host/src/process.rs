//! Process containment: spawn in a new process group with rlimits, read RSS, kill.

use std::path::Path;
use std::process::Stdio;

use tokio::process::{Child, Command};

/// Limits applied to one plugin process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcLimits {
    /// Resident-set cap enforced by the host watchdog (bytes).
    pub memory_bytes: u64,
    /// RLIMIT_CPU (seconds of CPU time); SIGXCPU at the soft limit.
    pub cpu_secs: u64,
    /// Optional RLIMIT_AS (bytes). Off by default: V8/JVM reserve huge virtual ranges.
    pub address_space_bytes: Option<u64>,
}

pub fn spawn(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    limits: ProcLimits,
) -> std::io::Result<Child> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let cpu = limits.cpu_secs;
    let addr = limits.address_space_bytes;
    // SAFETY: only async-signal-safe libc calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            cloexec_inherited_fds();
            let set = |res, cur: u64, max: u64| {
                let rl = libc::rlimit { rlim_cur: cur as libc::rlim_t, rlim_max: max as libc::rlim_t };
                if libc::setrlimit(res, &rl) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            };
            set(libc::RLIMIT_CORE, 0, 0)?;
            set(libc::RLIMIT_CPU, cpu, cpu.saturating_add(2))?;
            if let Some(a) = addr {
                set(libc::RLIMIT_AS, a, a)?;
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// Mark every fd ≥ 3 of the calling process close-on-exec. For a `pre_exec` closure (between
/// fork and exec: async-signal-safe libc calls only, no allocation), so the child keeps only
/// its stdio across the exec.
///
/// GH #1 / #15: on macOS std creates a spawn's pipes (stdout, stderr, and the exec-error pipe
/// whose EOF tells `spawn()` the exec happened) with `pipe()` and marks them close-on-exec
/// only afterwards. A fork on another thread in between hands that child the write ends
/// without the flag; they survived its exec, so a long-lived child (a service, a pane shell)
/// kept another spawn's exec-error pipe open and that `spawn()` never returned: an app
/// instance sat in `starting` with no pid and no restart for as long as the other lived.
pub fn cloexec_inherited_fds() {
    fn set(fd: libc::c_int) {
        // SAFETY: fcntl on any int is sound (EBADF for one that is not open).
        unsafe {
            let f = libc::fcntl(fd, libc::F_GETFD);
            if f >= 0 && f & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, f | libc::FD_CLOEXEC);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2; // Linux 5.11
        // SAFETY: a plain syscall; on an older kernel it fails and the scan below runs.
        if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) } == 0 {
            return;
        }
    }
    #[cfg(target_os = "macos")]
    {
        // the open fds, on the stack (the fd limit can be 1M: no scan up to it)
        const N: usize = 4096;
        let mut buf = [libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; N];
        let size = std::mem::size_of_val(&buf) as libc::c_int;
        // SAFETY: `buf` is `size` writable bytes.
        let n = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, buf.as_mut_ptr().cast(), size) };
        if n > 0 && n < size {
            for f in &buf[..n as usize / std::mem::size_of::<libc::proc_fdinfo>()] {
                if f.proc_fd > 2 {
                    set(f.proc_fd);
                }
            }
            return;
        }
    }
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `rl` is a valid rlimit.
    #[allow(clippy::unnecessary_cast)] // rlim_t is not u64 everywhere
    let max = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } == 0 { (rl.rlim_cur as u64).min(1 << 16) } else { 1024 };
    for fd in 3..max as libc::c_int {
        set(fd);
    }
}

/// SIGKILL the plugin's whole process group.
pub fn kill_group(pid: u32) {
    if pid > 0 {
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
}

/// Resident set size of `pid` in bytes, if readable.
#[cfg(target_os = "linux")]
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * page.max(4096) as u64)
}

#[cfg(target_os = "macos")]
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTASKINFO, 0, &mut info as *mut _ as *mut libc::c_void, size)
    };
    (n == size).then_some(info.pti_resident_size)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn rss_bytes(_pid: u32) -> Option<u64> { None }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_of_self_is_plausible() {
        let r = rss_bytes(std::process::id()).expect("rss readable");
        assert!(r > 100 * 1024 && r < 64 * 1024 * 1024 * 1024, "{r}");
    }
}
