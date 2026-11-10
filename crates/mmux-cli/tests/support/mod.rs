//! Test helpers: a PTY driver for `mmux attach` / `mmux new`, and a runner
//! for one-shot `mmux` commands.
#![allow(dead_code)]

use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, IntoRawFd},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The built `mmux`. f43: also marks this process as the one every daemon it starts (directly, via
/// `--daemonize` or a bridge autostart: they inherit the env) must exit with (`TEST_EXIT_WITH_PID`,
/// mmuxd cli.rs), so a test SIGKILLed by its runner leaves no `mmux daemon serve` behind.
pub fn mmux_bin() -> PathBuf {
    static SET: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    SET.get_or_init(|| std::env::set_var("TEST_EXIT_WITH_PID", std::process::id().to_string())); // f43
    let b = PathBuf::from(env!("CARGO_BIN_EXE_mmux"));
    mmux_testkit::warm(&b); // a fresh build's first-exec scan is paid here, not inside a timed step
    b
}

/// A child process on a pseudo-terminal (it is the controlling tty).
pub struct Pty {
    pub child: Child,
    master: File,
    pub out: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    pub fn spawn(args: &[&str], env: &[(&str, String)]) -> Pty {
        let ws = nix::pty::Winsize { ws_row: 30, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
        let p = nix::pty::openpty(Some(&ws), None).expect("openpty");
        let slave = p.slave.into_raw_fd();
        let mut cmd = Command::new(mmux_bin());
        cmd.args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        unsafe {
            cmd.stdin(Stdio::from_raw_fd(libc::dup(slave)))
                .stdout(Stdio::from_raw_fd(libc::dup(slave)))
                .stderr(Stdio::from_raw_fd(slave));
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn mmux");
        let master = File::from(p.master);
        let out = Arc::new(Mutex::new(Vec::new()));
        let (mut r, o) = (master.try_clone().unwrap(), out.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => o.lock().unwrap().extend_from_slice(&buf[..n]),
                }
            }
        });
        Pty { child, master, out }
    }

    pub fn text(&self) -> String { String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned() }

    pub fn write(&mut self, b: &[u8]) {
        self.master.write_all(b).unwrap();
        self.master.flush().unwrap();
    }

    /// Wait until the output (after byte `from`) contains `needle`.
    pub fn wait_for(&self, needle: &str, from: usize, timeout: Duration) -> Result<(), String> {
        let t = Instant::now();
        loop {
            {
                let o = self.out.lock().unwrap();
                let s = String::from_utf8_lossy(&o[from.min(o.len())..]);
                if s.contains(needle) {
                    return Ok(());
                }
            }
            if t.elapsed() > timeout {
                return Err(format!("timeout waiting for {needle:?}; output:\n{}", self.text()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait until `needle` occurs at least `n` times after byte `from`.
    pub fn wait_count(&self, needle: &str, n: usize, from: usize, timeout: Duration) -> Result<(), String> {
        let t = Instant::now();
        loop {
            {
                let o = self.out.lock().unwrap();
                if String::from_utf8_lossy(&o[from.min(o.len())..]).matches(needle).count() >= n {
                    return Ok(());
                }
            }
            if t.elapsed() > timeout {
                return Err(format!("timeout waiting for {n}x {needle:?}; output:\n{}", self.text()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn len(&self) -> usize { self.out.lock().unwrap().len() }

    pub fn resize(&self, cols: u16, rows: u16) {
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Result<i32, String> {
        let t = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(50)); // drain
                return Ok(st.code().unwrap_or(-1));
            }
            if t.elapsed() > timeout {
                let _ = self.child.kill();
                return Err(format!("mmux did not exit; output:\n{}", self.text()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) { let _ = self.child.kill(); }
}

/// Run `mmux args…` to completion: (exit code, stdout, stderr).
pub fn run(args: &[&str], env: &[(&str, String)]) -> (i32, String, String) {
    let mut c = Command::new(mmux_bin());
    c.args(args).stdin(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().expect("run mmux");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
