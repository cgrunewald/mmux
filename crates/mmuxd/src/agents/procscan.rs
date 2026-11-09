//! A pane's foreground program from the OS (CONTRACTS §2, a04): macOS libproc,
//! Linux `/proc`. Port of `mmux-cli` `hc::proc` (tty foreground process group,
//! then down through wrappers), without the pty master fd and without a full
//! process-table walk:
//!
//! ```text
//! root (the pane's shell) ─ tpgid ─▶ group leader ─ wrapper? ─▶ its newest child ─ … (≤ 8)
//! ```
//!
//! 1. The root's tty foreground process group (macOS `proc_bsdinfo.e_tpgid`,
//!    Linux `/proc/<pid>/stat` field 8); its leader is the foreground job.
//!    No group, or the leader is gone: the root itself.
//! 2. While that process is a wrapper (`env`, `nohup`, `time`, …) that runs its
//!    program as a child, go to its newest child. A wrapper caught before it
//!    execs (`/usr/bin/env python3 …/claude`) stays: its argv already names the
//!    program, and `agents_match::unwrap_argv` (a05) strips the wrapper.
//! 3. Only this user's processes. The root shell in front → `None`.
//!
//! The argv is what the OS reports (`KERN_PROCARGS2` / `/proc/<pid>/cmdline`);
//! naming it is `agents_match`'s job. Elsewhere than macOS/Linux: always `None`.

/// The program in front of a pane's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fg {
    pub pid: u32,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// Programs that only start another program (by exec or as a child).
/// Same list as `mmux-cli` `hc::proc::WRAPPERS`.
const WRAPPERS: [&str; 8] = [
    "env",
    "nohup",
    "nice",
    "time",
    "timeout",
    "caffeinate",
    "stdbuf",
    "setsid",
];

/// Shells: when the root is still one of these and is in front, the pane is at its prompt.
const SHELLS: [&str; 12] = [
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "xonsh", "elvish",
];

/// Wrapper levels followed at most (`env nohup time nice …`).
const MAX_DEPTH: usize = 8;

/// One process, as much as the scan needs.
#[derive(Debug, Clone, Default)]
struct Proc {
    pid: i32,
    /// Its process group.
    pgid: i32,
    /// Foreground process group of its controlling terminal (≤ 0 = none).
    tpgid: i32,
    argv: Vec<String>,
}

fn base(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn is_wrapper(argv: &[String]) -> bool {
    WRAPPERS.contains(&base(argv.first().map_or("", String::as_str)))
}

fn is_shell(argv: &[String]) -> bool {
    SHELLS.contains(&base(
        argv.first()
            .map_or("", String::as_str)
            .trim_start_matches('-'),
    ))
}

/// The foreground program of the pane whose root (shell) process is `root_pid`.
/// `None`: the root is gone or not this user's, or the shell itself is in front.
pub fn foreground(root_pid: u32) -> Option<Fg> {
    let root_pid = i32::try_from(root_pid).ok().filter(|&p| p > 0)?;
    let root = os::proc(root_pid)?;
    let mut fg = match root.tpgid {
        t if t > 0 && t != root.pid => os::proc(t).unwrap_or_else(|| root.clone()),
        _ => root.clone(),
    };
    for _ in 0..MAX_DEPTH {
        if !is_wrapper(&fg.argv) {
            break;
        }
        // the newest child: a wrapper runs one program
        match os::children(fg.pid).into_iter().max().and_then(os::proc) {
            Some(c) => fg = c,
            None => break, // not forked yet, or about to exec: its argv says what it runs
        }
    }
    if fg.pid == root.pid && is_shell(&fg.argv) {
        return None;
    }
    Some(Fg {
        pid: fg.pid as u32,
        cwd: os::cwd(fg.pid),
        argv: fg.argv,
    })
}

/// What `pid` started in its own process group, nearest first: its newest
/// child in that group, that child's, … (≤ [`MAX_DEPTH`]). A launcher in front
/// (`npm exec` / `npx` → `sh -c` → `claude`, a Python or Node wrapper using
/// `subprocess`, a pane command `sh -c 'claude; exec $SHELL'`) is not the agent;
/// what it launched may be. Background jobs of an interactive shell are in
/// other groups and are not followed. Empty when `pid` is gone or started nothing.
pub fn launched(pid: u32) -> Vec<Fg> {
    let Some(mut cur) = i32::try_from(pid).ok().filter(|&p| p > 0).and_then(os::proc) else { return Vec::new() };
    let mut out = Vec::new();
    for _ in 0..MAX_DEPTH {
        let pgid = cur.pgid;
        let next = os::children(cur.pid).into_iter().filter_map(os::proc).filter(|c| c.pgid == pgid).max_by_key(|c| c.pid);
        let Some(next) = next else { break };
        out.push(Fg { pid: next.pid as u32, cwd: os::cwd(next.pid), argv: next.argv.clone() });
        cur = next;
    }
    out
}

/// `pid`'s live children (this user's), as programs.
pub fn children(pid: u32) -> Vec<Fg> {
    let Ok(pid) = i32::try_from(pid) else { return Vec::new() };
    os::children(pid).into_iter().filter_map(os::proc).map(|c| Fg { pid: c.pid as u32, cwd: None, argv: c.argv }).collect()
}

/// The pids of `pid`'s live children, whoever owns them (a setuid `SCREEN`,
/// `login`): only for walking down to this user's processes.
pub fn child_pids(pid: u32) -> Vec<u32> {
    i32::try_from(pid).map(|p| os::children(p).into_iter().map(|c| c as u32).collect()).unwrap_or_default()
}

/// The executable of `pid` (this user's), absolute.
pub fn exe(pid: u32) -> Option<String> { os::exe(i32::try_from(pid).ok()?) }

/// One variable of `pid`'s environment (this user's; macOS: as it was at exec).
pub fn env_var(pid: u32, key: &str) -> Option<String> {
    let pid = i32::try_from(pid).ok()?;
    os::proc(pid)?;
    os::environ(pid).into_iter().find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=').map(str::to_owned))
}

/// fu-agents: `pid`'s ancestors, nearest first, through `root` (included) — empty when `pid` is
/// `root` or not under it (≤ 32 levels; this user's processes only, as [`parent`]).
pub fn ancestors(pid: u32, root: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = pid;
    while cur != root && out.len() < 32 {
        match parent(cur) {
            Some(p) => {
                out.push(p);
                cur = p;
            }
            None => return Vec::new(),
        }
    }
    if cur == root { out } else { Vec::new() }
}

/// The parent of `pid` (this user's).
pub fn parent(pid: u32) -> Option<u32> { os::ppid(i32::try_from(pid).ok()?).and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 1) }

/// Every process of this user that runs `name` (its argv[0]'s base name).
pub fn named(name: &str) -> Vec<u32> {
    os::all().into_iter().filter_map(os::proc).filter(|p| p.argv.first().is_some_and(|a| base(a) == name)).map(|p| p.pid as u32).collect()
}

/// `pid` is a live process (anyone's).
pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks; EPERM = there, someone else's.
    i32::try_from(pid).is_ok_and(|p| p > 0 && (unsafe { libc::kill(p, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)))
}

/// The terminal device `pid` has on stdin / stdout / stderr (Linux `/proc`; `None` elsewhere).
pub fn tty_of(pid: u32) -> Option<String> {
    (0..3).find_map(|fd| {
        let l = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()?.to_string_lossy().into_owned();
        (l.starts_with("/dev/pts/") || l.starts_with("/dev/tty")).then_some(l)
    })
}

/// `pid` (this user's) has `path` open (Linux `/proc/<pid>/fd`; `false` elsewhere).
pub fn has_open(pid: u32, path: &str) -> bool {
    std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|d| d.flatten().any(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.as_os_str() == path)))
}

#[cfg(target_os = "macos")]
mod os {
    use std::{ffi::c_void, mem};

    use super::Proc;

    /// `pid` if it is this user's: its tty foreground group and argv.
    pub fn proc(pid: i32) -> Option<Proc> {
        let mut bi: libc::proc_bsdinfo = unsafe { mem::zeroed() };
        let sz = mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: `bi` is a properly sized, writable proc_bsdinfo.
        let r = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut bi as *mut libc::proc_bsdinfo).cast::<c_void>(),
                sz,
            )
        };
        // SAFETY: geteuid has no preconditions.
        if r != sz || bi.pbi_uid != unsafe { libc::geteuid() } {
            return None;
        }
        // mid-exec or just exited: no argv yet; the caller sees an empty one
        Some(Proc {
            pid,
            pgid: bi.pbi_pgid as i32,
            tpgid: bi.e_tpgid as i32,
            argv: procargs(pid).map(|a| a.0).unwrap_or_default(),
        })
    }

    pub fn environ(pid: i32) -> Vec<String> { procargs(pid).map(|a| a.1).unwrap_or_default() }

    /// Every pid.
    pub fn all() -> Vec<i32> {
        let mut pids = vec![0i32; 8192];
        // SAFETY: the buffer is `pids.len()` i32s, and its byte size is passed.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), (pids.len() * mem::size_of::<i32>()) as i32) };
        if n <= 0 {
            return Vec::new();
        }
        pids.truncate((n as usize).min(pids.len()));
        pids.retain(|&p| p > 0);
        pids
    }

    pub fn ppid(pid: i32) -> Option<i32> {
        let mut bi: libc::proc_bsdinfo = unsafe { mem::zeroed() };
        let sz = mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: `bi` is a properly sized, writable proc_bsdinfo.
        let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast::<c_void>(), sz) };
        // SAFETY: geteuid has no preconditions.
        (r == sz && bi.pbi_uid == unsafe { libc::geteuid() }).then_some(bi.pbi_ppid as i32)
    }

    pub fn exe(pid: i32) -> Option<String> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` is writable for its length, which is passed.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    /// The live children of `pid`.
    pub fn children(pid: i32) -> Vec<i32> {
        let mut pids = vec![0i32; 256];
        // SAFETY: the buffer is `pids.len()` i32s, and its byte size is passed.
        let n = unsafe {
            libc::proc_listchildpids(
                pid,
                pids.as_mut_ptr().cast::<c_void>(),
                (pids.len() * mem::size_of::<i32>()) as i32,
            )
        };
        if n <= 0 {
            return Vec::new();
        }
        // returns a count of pids (not bytes) on current macOS; clamp either way
        pids.truncate((n as usize).min(pids.len()));
        pids.retain(|&p| p > 0);
        pids
    }

    /// argv and environment from `KERN_PROCARGS2`: argc, exec path, NUL padding, argv…, env….
    fn procargs(pid: i32) -> Option<(Vec<String>, Vec<String>)> {
        let mut argmax: libc::c_int = 0;
        let mut size = mem::size_of::<libc::c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: `argmax` is a c_int and `size` its size.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&mut argmax as *mut libc::c_int).cast::<c_void>(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return None;
        }
        let mut buf = vec![0u8; argmax.max(4096) as usize];
        let mut size = buf.len();
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: `buf` is writable for `size` bytes.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast::<c_void>(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
            || size < 4
        {
            return None;
        }
        buf.truncate(size);
        let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?) as usize;
        let mut rest = &buf[4..];
        let end = rest.iter().position(|&b| b == 0)?;
        rest = &rest[end..];
        let start = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
        rest = &rest[start..];
        let mut it = rest.split(|&b| b == 0).map(|a| String::from_utf8_lossy(a).into_owned());
        let argv: Vec<String> = it.by_ref().take(argc).collect();
        let env = it.take_while(|e| !e.is_empty()).collect();
        Some((argv, env))
    }

    pub fn cwd(pid: i32) -> Option<String> {
        let mut vi: libc::proc_vnodepathinfo = unsafe { mem::zeroed() };
        let sz = mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        // SAFETY: `vi` is a properly sized, writable proc_vnodepathinfo.
        let r = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut vi as *mut libc::proc_vnodepathinfo).cast::<c_void>(),
                sz,
            )
        };
        if r != sz {
            return None;
        }
        let bytes: Vec<u8> = vi
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|&c| c as u8)
            .take_while(|&b| b != 0)
            .collect();
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::os::unix::fs::MetadataExt;

    use super::Proc;

    fn mine(pid: i32) -> bool {
        // SAFETY: geteuid has no preconditions.
        std::fs::metadata(format!("/proc/{pid}"))
            .is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
    }

    /// Fields after "(comm)": state ppid pgrp session tty_nr tpgid …
    fn stat(pid: i32) -> Option<Vec<String>> {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        Some(
            s.rsplit_once(')')?
                .1
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        )
    }

    pub fn proc(pid: i32) -> Option<Proc> {
        if !mine(pid) {
            return None;
        }
        let st = stat(pid)?;
        let pgid = st.get(2)?.parse().ok()?;
        let tpgid = st.get(5)?.parse().ok()?;
        let argv = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv = argv
            .split(|&b| b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        Some(Proc { pid, pgid, tpgid, argv })
    }

    /// The live children of `pid`: `/proc/<pid>/task/*/children` when the kernel has it,
    /// else a walk of `/proc` (only when descending a wrapper).
    pub fn children(pid: i32) -> Vec<i32> {
        let tasks = format!("/proc/{pid}/task");
        if std::fs::metadata(format!("{tasks}/{pid}/children")).is_ok() {
            let Ok(dir) = std::fs::read_dir(&tasks) else {
                return Vec::new();
            };
            return dir
                .filter_map(Result::ok)
                .filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok())
                .flat_map(|s| {
                    s.split_whitespace()
                        .filter_map(|p| p.parse().ok())
                        .collect::<Vec<i32>>()
                })
                .collect();
        }
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
            .filter(|&c| stat(c).and_then(|f| f.get(1)?.parse::<i32>().ok()) == Some(pid))
            .collect()
    }

    /// Every pid.
    pub fn all() -> Vec<i32> {
        std::fs::read_dir("/proc").map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()).unwrap_or_default()
    }

    pub fn ppid(pid: i32) -> Option<i32> {
        if !mine(pid) {
            return None;
        }
        stat(pid)?.get(1)?.parse().ok()
    }

    pub fn environ(pid: i32) -> Vec<String> {
        let b = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        b.split(|&c| c == 0).filter(|e| !e.is_empty()).map(|e| String::from_utf8_lossy(e).into_owned()).collect()
    }

    pub fn exe(pid: i32) -> Option<String> {
        if !mine(pid) {
            return None;
        }
        std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().into_owned())
    }

    pub fn cwd(pid: i32) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod os {
    use super::Proc;
    pub fn proc(_: i32) -> Option<Proc> {
        None
    }
    pub fn children(_: i32) -> Vec<i32> {
        Vec::new()
    }
    pub fn cwd(_: i32) -> Option<String> {
        None
    }
    pub fn environ(_: i32) -> Vec<String> {
        Vec::new()
    }
    pub fn ppid(_: i32) -> Option<i32> {
        None
    }
    pub fn all() -> Vec<i32> {
        Vec::new()
    }
    pub fn exe(_: i32) -> Option<String> {
        None
    }
}

/// Whether [`foreground`] can see processes on this OS.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn wrappers_and_shells() {
        assert!(
            is_wrapper(&v(&["/usr/bin/env", "A=1", "x"]))
                && is_wrapper(&v(&["nohup", "x"]))
                && is_wrapper(&v(&["/usr/bin/time", "x"]))
        );
        assert!(!is_wrapper(&v(&["vim", "env"])) && !is_wrapper(&[]));
        assert!(
            is_shell(&v(&["-zsh"]))
                && is_shell(&v(&["/bin/sh"]))
                && !is_shell(&v(&["python3", "sh"]))
        );
    }

    #[test]
    fn bad_roots_are_none() {
        assert_eq!(foreground(0), None);
        assert_eq!(foreground(u32::MAX), None);
    }
}
