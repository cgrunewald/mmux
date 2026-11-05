//! What runs in a local pane, read from the OS. The pane's root process is the
//! pid the daemon reports (`pid` in `pane.label.*`), else the one whose env has
//! `MMUX_PANE=<pane id>` (the daemon sets it on every pane) and whose parent's
//! doesn't (macOS hides the env of Apple platform binaries, so that scan only
//! sees non-platform programs). The foreground program is the leader of the
//! root's tty foreground process group, followed down through wrappers
//! (`env`, `time`, …) to the program they run. Only this user's processes.
//!
//! macOS: libproc (`proc_listallpids`, `proc_pidinfo`) + `sysctl(KERN_PROCARGS2)`.
//! Linux: `/proc`. Elsewhere: nothing (callers report `null`s).

use std::collections::HashMap;

/// One process.
#[derive(Debug, Clone, Default)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Foreground process group of its controlling terminal (0 = none).
    pub tpgid: i32,
    pub argv: Vec<String>,
    /// `MMUX_PANE` from its env.
    pub pane: Option<String>,
}

/// The foreground program of a pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Foreground {
    pub pid: i32,
    pub name: String,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// A pane's processes.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneProc {
    pub pid: i32,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub foreground: Foreground,
}

/// This user's processes at one moment.
#[derive(Debug, Default)]
pub struct Table {
    procs: HashMap<i32, Proc>,
}

impl Table {
    pub fn read() -> Table {
        let mut procs = HashMap::new();
        for p in os::list() {
            procs.insert(p.pid, p);
        }
        Table { procs }
    }

    #[cfg(test)]
    fn from(v: Vec<Proc>) -> Table { Table { procs: v.into_iter().map(|p| (p.pid, p)).collect() } }

    /// The pane's root process: has `MMUX_PANE=pane`, its parent doesn't.
    fn root(&self, pane: &str) -> Option<&Proc> {
        let has = |p: &Proc| p.pane.as_deref() == Some(pane);
        self.procs.values().filter(|p| has(p) && !self.procs.get(&p.ppid).is_some_and(has)).min_by_key(|p| p.pid)
    }

    /// `pid`: the pane's root pid if the daemon reported it.
    pub fn pane(&self, pane: &str, pid: Option<i32>) -> Option<PaneProc> { self.pane_with(pane, pid, os::cwd) }

    /// Whether `pid` is a live process of this user.
    pub fn alive(&self, pid: i32) -> bool { self.procs.contains_key(&pid) }

    fn pane_with(&self, pane: &str, pid: Option<i32>, cwd: impl Fn(i32) -> Option<String>) -> Option<PaneProc> {
        let root = match pid {
            Some(pid) => self.procs.get(&pid)?,
            None => self.root(pane)?,
        };
        let fg = self.foreground(root);
        let argv = unwrap_argv(&fg.argv).to_vec();
        Some(PaneProc {
            pid: root.pid,
            argv: root.argv.clone(),
            cwd: cwd(root.pid),
            foreground: Foreground { pid: fg.pid, name: name_of(&argv), argv, cwd: cwd(fg.pid) },
        })
    }

    /// The program in front of `root`'s terminal: the leader of its tty's foreground process
    /// group (else `root`), then down through wrappers that run their program as a child
    /// (`time cmd`, `nice cmd` after a fork, …) to that child.
    fn foreground<'a>(&'a self, root: &'a Proc) -> &'a Proc {
        let mut fg = (root.tpgid > 0).then(|| self.procs.get(&root.tpgid)).flatten().unwrap_or(root);
        for _ in 0..8 {
            if !WRAPPERS.contains(&base(fg.argv.first().map_or("", String::as_str))) {
                break;
            }
            // the newest child: a wrapper runs one program
            match self.procs.values().filter(|p| p.ppid == fg.pid).max_by_key(|p| p.pid) {
                Some(c) => fg = c,
                None => break,
            }
        }
        fg
    }
}

/// Programs that only start another program (by exec or as a child).
const WRAPPERS: [&str; 8] = ["env", "nohup", "nice", "time", "timeout", "caffeinate", "stdbuf", "setsid"];

/// `argv` with leading `env [opts] [VAR=val…]` / `nohup` dropped: what such a wrapper is about to
/// exec. A pane is often caught between the two (a `#!/usr/bin/env python3` script is
/// `/usr/bin/env python3 …/hermes` until env execs), and the program is what it will be.
pub fn unwrap_argv(mut argv: &[String]) -> &[String] {
    loop {
        let rest = match argv.first().map(|a| base(a)) {
            Some("env") => {
                let mut i = 1;
                while let Some(a) = argv.get(i) {
                    match a.as_str() {
                        "--" => {
                            i += 1;
                            break;
                        }
                        "-u" | "-C" | "-P" | "--unset" | "--chdir" => i += 2,
                        a if a.starts_with('-') || a.contains('=') => i += 1,
                        _ => break,
                    }
                }
                &argv[i.min(argv.len())..]
            }
            Some("nohup") => argv[1..].strip_prefix(&["--".to_owned()][..]).unwrap_or(&argv[1..]),
            _ => return argv,
        };
        if rest.is_empty() {
            // a bare `env` (prints the environment) is itself the program
            return argv;
        }
        argv = rest;
    }
}

fn base(s: &str) -> &str { s.rsplit('/').next().unwrap_or(s) }

/// A program's name: the basename of argv[0] (login shells' leading `-`
/// dropped); for a script interpreter (`python3 …/hermes`, `node cli.js`),
/// the script's basename without its extension.
pub fn name_of(argv: &[String]) -> String {
    let Some(a0) = argv.first() else { return String::new() };
    let exe = base(a0.trim_start_matches('-'));
    let lower = exe.to_ascii_lowercase();
    let interp = ["python", "node", "bun", "deno", "ruby", "perl"].iter().any(|i| lower.strip_prefix(i).is_some_and(|r| r.chars().all(|c| c.is_ascii_digit() || c == '.')));
    if interp {
        if let Some(script) = argv[1..].iter().find(|a| !a.starts_with('-')) {
            let s = base(script);
            return s.rsplit_once('.').filter(|(n, e)| !n.is_empty() && matches!(*e, "py" | "js" | "mjs" | "cjs" | "ts" | "rb" | "pl")).map_or(s, |(n, _)| n).to_owned();
        }
    }
    exe.to_owned()
}

/// `MMUX_PANE` from a NUL-split env list.
fn pane_env<'a>(env: impl Iterator<Item = &'a [u8]>) -> Option<String> {
    env.filter_map(|e| e.strip_prefix(b"MMUX_PANE=")).map(|v| String::from_utf8_lossy(v).into_owned()).next()
}

#[cfg(target_os = "macos")]
mod os {
    use std::{ffi::c_void, mem};

    use super::{pane_env, Proc};

    pub fn list() -> Vec<Proc> {
        let uid = unsafe { libc::geteuid() };
        let mut pids = vec![0i32; 8192];
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), (pids.len() * mem::size_of::<i32>()) as i32) };
        if n <= 0 {
            return Vec::new();
        }
        pids.truncate(n as usize);
        pids.into_iter()
            .filter(|&pid| pid > 0)
            .filter_map(|pid| {
                let mut bi: libc::proc_bsdinfo = unsafe { mem::zeroed() };
                let sz = mem::size_of::<libc::proc_bsdinfo>() as i32;
                let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast::<c_void>(), sz) };
                if r != sz || bi.pbi_uid != uid {
                    return None;
                }
                let (argv, env) = procargs(pid).unwrap_or_default();
                Some(Proc { pid, ppid: bi.pbi_ppid as i32, tpgid: bi.e_tpgid as i32, pane: pane_env(env.iter().map(Vec::as_slice)), argv })
            })
            .collect()
    }

    /// argv and env from `KERN_PROCARGS2`: argc, exec path, NULs, argv…, env….
    fn procargs(pid: i32) -> Option<(Vec<String>, Vec<Vec<u8>>)> {
        let mut argmax: libc::c_int = 0;
        let mut size = mem::size_of::<libc::c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&mut argmax as *mut libc::c_int).cast::<c_void>(), &mut size, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        let mut buf = vec![0u8; argmax.max(4096) as usize];
        let mut size = buf.len();
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast::<c_void>(), &mut size, std::ptr::null_mut(), 0) } != 0 || size < 4 {
            return None;
        }
        buf.truncate(size);
        let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?) as usize;
        let mut rest = &buf[4..];
        // exec path, then NUL padding
        let end = rest.iter().position(|&b| b == 0)?;
        rest = &rest[end..];
        let start = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
        rest = &rest[start..];
        let mut parts = rest.split(|&b| b == 0);
        let argv: Vec<String> = parts.by_ref().take(argc).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let env = parts.take_while(|e| !e.is_empty()).map(<[u8]>::to_vec).collect();
        Some((argv, env))
    }

    pub fn cwd(pid: i32) -> Option<String> {
        let mut vi: libc::proc_vnodepathinfo = unsafe { mem::zeroed() };
        let sz = mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&mut vi as *mut libc::proc_vnodepathinfo).cast::<c_void>(), sz) };
        if r != sz {
            return None;
        }
        let raw = &vi.pvi_cdir.vip_path;
        let bytes: Vec<u8> = raw.iter().flatten().map(|&c| c as u8).take_while(|&b| b != 0).collect();
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::os::unix::fs::MetadataExt;

    use super::{pane_env, Proc};

    pub fn list() -> Vec<Proc> {
        let uid = unsafe { libc::geteuid() };
        let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
        dir.filter_map(Result::ok)
            .filter_map(|e| {
                let pid: i32 = e.file_name().to_str()?.parse().ok()?;
                if e.metadata().ok()?.uid() != uid {
                    return None;
                }
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                // fields after "(comm)": state ppid pgrp session tty_nr tpgid …
                let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
                let ppid = f.get(1)?.parse().ok()?;
                let tpgid = f.get(5)?.parse().ok()?;
                let argv = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let argv = argv.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
                let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                Some(Proc { pid, ppid, tpgid, argv, pane: pane_env(env.split(|&b| b == 0)) })
            })
            .collect()
    }

    pub fn cwd(pid: i32) -> Option<String> { std::fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|p| p.to_string_lossy().into_owned()) }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod os {
    use super::Proc;
    pub fn list() -> Vec<Proc> { Vec::new() }
    pub fn cwd(_: i32) -> Option<String> { None }
}

/// Whether [`Table::read`] can see processes on this OS.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> { s.iter().map(|x| (*x).to_owned()).collect() }

    #[test]
    fn names() {
        assert_eq!(name_of(&v(&["/usr/bin/vim", "x"])), "vim");
        assert_eq!(name_of(&v(&["-zsh"])), "zsh");
        assert_eq!(name_of(&v(&["/usr/bin/python3", "-u", "/home/u/.local/bin/hermes", "--tui"])), "hermes");
        assert_eq!(name_of(&v(&["python3.12", "agent.py"])), "agent");
        assert_eq!(name_of(&v(&["node", "/x/cli.mjs"])), "cli");
        assert_eq!(name_of(&v(&["nodemon", "a.js"])), "nodemon");
        assert_eq!(name_of(&v(&["python3"])), "python3");
        assert_eq!(name_of(&v(&["/Library/Frameworks/Python.framework/Versions/3.13/Resources/Python.app/Contents/MacOS/Python", "/x/hermes"])), "hermes");
        assert_eq!(name_of(&[]), "");
    }

    #[test]
    fn root_and_foreground() {
        let p = |pid, ppid, tpgid, pane: Option<&str>, argv: &[&str]| Proc { pid, ppid, tpgid, argv: v(argv), pane: pane.map(str::to_owned) };
        let t = Table::from(vec![
            p(10, 1, 0, None, &["mmuxd"]),
            p(20, 10, 30, Some("A"), &["-zsh"]),
            p(30, 20, 30, Some("A"), &["vim", "f"]),
            p(40, 30, 0, Some("A"), &["mmuxd"]), // a nested daemon started in pane A
            p(50, 40, 50, Some("B"), &["sh"]),
        ]);
        let a = t.pane_with("A", None, |pid| Some(format!("/cwd{pid}"))).unwrap();
        assert_eq!((a.pid, a.foreground.pid, a.foreground.name.as_str()), (20, 30, "vim"));
        assert_eq!(a.foreground.cwd.as_deref(), Some("/cwd30"));
        let b = t.pane_with("B", None, |_| None).unwrap();
        assert_eq!((b.pid, b.foreground.name.as_str()), (50, "sh"));
        assert!(t.pane_with("C", None, |_| None).is_none());
        // a pid from the daemon wins over the env scan
        let c = t.pane_with("C", Some(30), |_| None).unwrap();
        assert_eq!((c.pid, c.foreground.name.as_str()), (30, "vim"));
        assert!(t.pane_with("C", Some(99), |_| None).is_none() && !t.alive(99) && t.alive(30));
    }

    #[test]
    fn wrappers_are_skipped() {
        assert_eq!(unwrap_argv(&v(&["/usr/bin/env", "python3", "/x/bin/hermes"])), v(&["python3", "/x/bin/hermes"]));
        assert_eq!(unwrap_argv(&v(&["env", "-i", "-u", "X", "A=1", "--", "nohup", "--", "claude", "-c"])), v(&["claude", "-c"]));
        assert_eq!(unwrap_argv(&v(&["env", "-C", "/tmp", "vim"])), v(&["vim"]));
        assert_eq!(unwrap_argv(&v(&["env"])), v(&["env"]));
        assert_eq!(unwrap_argv(&v(&["env", "A=1"])), v(&["env", "A=1"]));
        assert_eq!(unwrap_argv(&v(&["vim", "env"])), v(&["vim", "env"]));

        let p = |pid, ppid, tpgid, argv: &[&str]| Proc { pid, ppid, tpgid, argv: v(argv), pane: None };
        let t = Table::from(vec![
            // daemon-reported root 20 caught mid-exec: still `/usr/bin/env python3 …/hermes`
            p(20, 1, 20, &["/usr/bin/env", "python3", "/x/bin/hermes"]),
            // a shell whose foreground job is `time hermes`: time forked hermes
            p(30, 1, 31, &["-zsh"]),
            p(31, 30, 31, &["/usr/bin/time", "hermes"]),
            p(32, 31, 31, &["/usr/bin/python3", "/x/bin/hermes"]),
        ]);
        let a = t.pane_with("A", Some(20), |_| None).unwrap();
        assert_eq!((a.pid, a.foreground.pid, a.foreground.name.as_str()), (20, 20, "hermes"));
        assert_eq!(a.foreground.argv, v(&["python3", "/x/bin/hermes"]));
        assert_eq!(a.argv[0], "/usr/bin/env", "the root's argv is what the OS says");
        let b = t.pane_with("B", Some(30), |_| None).unwrap();
        assert_eq!((b.pid, b.foreground.pid, b.foreground.name.as_str()), (30, 32, "hermes"));
    }
}
