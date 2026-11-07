//! a04: `agents::procscan::foreground` against real processes in real ptys.
//! Each pane is `/bin/sh -i` in a pty (session leader with a controlling tty),
//! driven by typing into the master, the way a user would.

use std::{
    ffi::OsString,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mmuxd::{
    agents::procscan::{foreground, launched, Fg},
    pty::{self, ReadResult, SpawnSpec},
};

/// A pty pane; everything it started is killed on drop.
struct Pane {
    master: OwnedFd,
    pid: i32,
    out: String,
    kill: Vec<i32>,
    _tmp: tempfile::TempDir,
    dir: PathBuf,
}

impl Pane {
    fn spawn(argv: &[&str]) -> Pane {
        let tmp = tempfile::tempdir().unwrap();
        // canonical: macOS reports /private/var/… for /var/…
        let dir = tmp.path().canonicalize().unwrap();
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        let env: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), path),
            ("HOME".into(), dir.clone().into()),
            ("XDG_CONFIG_HOME".into(), dir.join("config").into()),
            ("XDG_CACHE_HOME".into(), dir.join("cache").into()),
            ("TERM".into(), "dumb".into()),
            ("PS1".into(), "$ ".into()),
            ("LANG".into(), "C".into()),
        ];
        let spec = SpawnSpec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            arg0: None,
            cwd: dir.clone(),
            env,
            cols: 120,
            rows: 40,
        };
        let c = pty::spawn(&spec).unwrap();
        Pane {
            pid: c.pid,
            master: c.master,
            out: String::new(),
            kill: Vec::new(),
            _tmp: tmp,
            dir,
        }
    }

    /// An interactive `sh` at its prompt.
    fn shell() -> Pane {
        let mut p = Pane::spawn(&["/bin/sh", "-i"]);
        p.send("echo READY\n");
        p.wait_out("READY\r\n");
        p
    }

    fn fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    fn send(&self, s: &str) {
        pty::write_master(self.fd(), s.as_bytes()).unwrap();
    }

    fn drain(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            let mut p = libc::pollfd {
                fd: self.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut p, 1, 0) } <= 0 {
                return;
            }
            match pty::read_master(self.fd(), &mut buf) {
                Ok(ReadResult::Data(n)) => self.out.push_str(&String::from_utf8_lossy(&buf[..n])),
                _ => return,
            }
        }
    }

    fn wait_out(&mut self, needle: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.out.contains(needle) {
            assert!(
                Instant::now() < end,
                "no {needle:?} in pane output: {:?}",
                self.out
            );
            std::thread::sleep(Duration::from_millis(20));
            self.drain();
        }
    }

    /// Polls `foreground(root)` until `ok`, else panics with the last value.
    fn wait_fg(&mut self, what: &str, ok: impl Fn(&Option<Fg>) -> bool) -> Option<Fg> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.drain();
            let fg = foreground(self.pid as u32);
            if ok(&fg) {
                if let Some(f) = &fg {
                    self.kill.push(f.pid as i32);
                }
                return fg;
            }
            assert!(
                Instant::now() < end,
                "{what}: last foreground {fg:?}; output {:?}",
                self.out
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// `foreground` stays `None` for a while (the shell is in front).
    fn stays_none(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.drain();
            let fg = foreground(self.pid as u32);
            assert_eq!(fg, None, "shell is in front; output {:?}", self.out);
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        for &p in self.kill.iter().chain([&self.pid]) {
            unsafe {
                let g = libc::getpgid(p);
                if g > 1 {
                    libc::kill(-g, libc::SIGKILL);
                }
                libc::kill(p, libc::SIGKILL);
            }
        }
        let end = Instant::now() + Duration::from_secs(5);
        while pty::try_wait(self.pid).is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn v(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| (*x).to_owned()).collect()
}

fn python3() -> &'static str {
    if Path::new("/usr/bin/python3").exists() {
        "/usr/bin/python3"
    } else {
        "python3"
    }
}

/// A wrapper that runs its program as a **child** (not by exec), so only the
/// descent finds the program: macOS `/usr/bin/time`, Linux coreutils `timeout`.
fn forking_wrapper() -> &'static str {
    if cfg!(target_os = "macos") {
        "/usr/bin/time"
    } else {
        "timeout 600"
    }
}

#[test]
fn shell_at_its_prompt_is_none() {
    let mut p = Pane::shell();
    p.stays_none(300);
    assert_eq!(foreground(0), None);
}

#[test]
fn exec_in_a_child_shows_the_new_program_with_its_cwd() {
    let mut p = Pane::shell();
    p.send("sh -c 'exec sleep 30'\n");
    let fg = p
        .wait_fg("sh -c exec sleep", |f| {
            f.as_ref().is_some_and(|f| f.argv == v(&["sleep", "30"]))
        })
        .unwrap();
    assert_ne!(fg.pid, p.pid as u32, "the job, not the shell");
    assert_eq!(
        fg.cwd.as_deref(),
        Some(p.dir.to_str().unwrap()),
        "cwd of the foreground program"
    );
    // ^C ends it; the shell is back in front
    p.send("\x03");
    p.wait_fg("after ^C", Option::is_none);
}

#[test]
fn background_job_is_not_the_foreground() {
    let mut p = Pane::shell();
    // `BG$((1+1))` so the echoed command line doesn't contain the marker
    p.send("sleep 31 & echo BG$((1+1))=$! END\n");
    // the echoed command line also ends in " END" (Linux may echo it first): wait for the real line
    let end = Instant::now() + Duration::from_secs(10);
    while !p.out.split("BG2=").nth(1).is_some_and(|t| t.contains(" END")) {
        assert!(Instant::now() < end, "no BG2=<pid> END in pane output: {:?}", p.out);
        std::thread::sleep(Duration::from_millis(20));
        p.drain();
    }
    let bg: i32 = p
        .out
        .split("BG2=")
        .nth(1)
        .unwrap()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    p.kill.push(bg);
    assert_eq!(
        unsafe { libc::kill(bg, 0) },
        0,
        "background sleep {bg} is running"
    );
    p.stays_none(400);
    assert_eq!(launched(p.pid as u32), vec![], "a background job (its own group) is not something the shell launched in front");
    // a foreground job next to it is seen, and it is not the background one
    p.send("sleep 32\n");
    let fg = p
        .wait_fg("sleep 32", |f| {
            f.as_ref().is_some_and(|f| f.argv == v(&["sleep", "32"]))
        })
        .unwrap();
    assert_ne!(fg.pid as i32, bg);
}

#[test]
fn env_nohup_wrapped_agent_resolves_to_the_script() {
    let mut p = Pane::shell();
    let script = p.dir.join("claude");
    std::fs::write(&script, "import time\ntime.sleep(600)\n").unwrap();
    let script = script.to_str().unwrap().to_owned();
    // env and nohup exec; the forking wrapper keeps itself as the group leader
    p.send(&format!(
        "env FOO=1 nohup {} {} -I {script}\n",
        forking_wrapper(),
        python3()
    ));
    // python3 itself, not the wrapper whose argv also ends with the script
    let fg = p
        .wait_fg("env … nohup … python3 -I claude", |f| {
            // `env …` / `nohup …` also end with the script until they exec: wait for python3 itself
            f.as_ref().is_some_and(|f| {
                f.argv.last() == Some(&script)
                    && f.argv[0].rsplit('/').next().is_some_and(|b| b.to_ascii_lowercase().starts_with("python"))
            })
        })
        .unwrap();
    assert_eq!(
        fg.argv[1..],
        v(&["-I", &script]),
        "python3's argv, not the wrapper's: {:?}",
        fg.argv
    );
    assert!(
        // the macOS /usr/bin/python3 shim can land in Python.app's `…/MacOS/Python`
        fg.argv[0].rsplit('/').next().unwrap().to_ascii_lowercase().starts_with("python"),
        "{:?}",
        fg.argv
    );
    assert_eq!(fg.cwd.as_deref(), Some(p.dir.to_str().unwrap()));
}

#[test]
fn plain_env_nohup_python_resolves_to_the_script() {
    let mut p = Pane::shell();
    let script = p.dir.join("claude");
    std::fs::write(&script, "import time\ntime.sleep(600)\n").unwrap();
    let script = script.to_str().unwrap().to_owned();
    p.send(&format!("env FOO=1 nohup {} -I {script}\n", python3()));
    p.wait_fg("env FOO=1 nohup python3 -I claude", |f| {
        f.as_ref().is_some_and(|f| f.argv.last() == Some(&script))
    });
}

#[test]
fn a_pane_whose_root_is_the_program_reports_the_root() {
    let mut p = Pane::spawn(&["/bin/sh", "-c", "exec sleep 33"]);
    let fg = p
        .wait_fg("root exec'd sleep", |f| {
            f.as_ref().is_some_and(|f| f.argv == v(&["sleep", "33"]))
        })
        .unwrap();
    assert_eq!(fg.pid, p.pid as u32);
}

#[test]
fn other_users_processes_are_not_read() {
    // pid 1 (launchd / init) belongs to root; tests never run as root here
    if unsafe { libc::geteuid() } != 0 {
        assert_eq!(foreground(1), None);
    }
}

/// A launcher in front (the group leader) and the program it runs as a child
/// in its group: `launched` follows the group down, `foreground` stays the leader.
#[test]
fn launched_follows_the_foreground_group_down() {
    let mut p = Pane::shell();
    let script = p.dir.join("claude");
    std::fs::write(&script, "import time\ntime.sleep(600)\n").unwrap();
    let script = script.to_str().unwrap().to_owned();
    p.send(&format!("{py} -c 'import subprocess, sys; subprocess.run(sys.argv[1:])' {py} {script}\n", py = python3()));
    let fg = p.wait_fg("python launcher", |f| f.as_ref().is_some_and(|f| f.argv.get(1).map(String::as_str) == Some("-c"))).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let l = loop {
        // (macOS's /usr/bin/python3 shim runs `xcodebuild -license check` as a short-lived child, which can
        // still be in the group next to the script: wait for it to go)
        let l = launched(fg.pid);
        if (l.len() == 1 && l[0].argv.last() == Some(&script)) || Instant::now() > end {
            break l;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(l[0].argv.last(), Some(&script), "{l:?}");
    p.kill.push(l[0].pid as i32);
    assert_eq!(l[0].cwd.as_deref(), Some(p.dir.to_str().unwrap()));
}
