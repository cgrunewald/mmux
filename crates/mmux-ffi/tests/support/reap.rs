//! f41: a test's `mmuxd serve` never outlives the test, even when the test
//! binary is killed (timeout, SIGKILL) and no `Drop` runs.
//!
//! ```text
//!  spawn mmuxd ─► Watchdog: sh polling the test pid every second
//!                   test process gone ─► SIGKILL the daemon + every process naming its dir
//!  Drop (normal end / panic) ─► SIGKILL the daemon, wait, stop the watchdog
//!  end of test ─► assert_none_under(root): pgrep -f <root> empty (else killed and reported)
//! ```
//!
//! Used by `paste_hard.rs` and `relay.rs` (`#[path = "support/reap.rs"] mod reap;`).

#![allow(dead_code)]

use std::{
    os::unix::process::CommandExt as _,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// A detached `sh` that SIGKILLs `pid` and everything whose command line names
/// `dir` once this test process is gone. Stopped (killed) on drop.
pub struct Watchdog(Option<Child>);

impl Watchdog {
    pub fn start(pid: u32, dir: &Path) -> Watchdog {
        const SCRIPT: &str = r#"t=$1; c=$2; d=$3; while kill -0 "$t" 2>/dev/null; do sleep 1; done; kill -9 "$c" 2>/dev/null; pkill -9 -f "$d""#;
        let child = Command::new("/bin/sh")
            .args(["-c", SCRIPT, "mmux-test-watchdog", &std::process::id().to_string(), &pid.to_string()])
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0) // not in the test's group: a ^C to the test must not take the watchdog first
            .spawn()
            .ok();
        Watchdog(child)
    }
}

impl Watchdog {
    /// Stop watching (the daemon is gone already). Idempotent.
    pub fn stop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) { self.stop(); }
}

/// Wait for `sock` to accept, up to 60 s (a fresh 100 MB debug mmuxd's first
/// exec can stall > 30 s on a loaded machine); on timeout or an early exit,
/// panic with the process state and the daemon log.
pub fn wait_socket(sock: &Path, child: &mut Child, name: &str, log: &Path) {
    let t = Instant::now();
    while std::os::unix::net::UnixStream::connect(sock).is_err() {
        let exited = child.try_wait().ok().flatten();
        if exited.is_some() || t.elapsed() > Duration::from_secs(60) {
            let ps = Command::new("ps").args(["-o", "pid,ppid,stat,time,etime,command", "-p", &child.id().to_string()]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            panic!("mmuxd {name} did not start in {:?} (exit {exited:?})\nps:\n{ps}log ({}):\n{}", t.elapsed(), log.display(), std::fs::read_to_string(log).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `pgrep -fl <dir>`.
pub fn procs_under(dir: &Path) -> String {
    Command::new("pgrep").arg("-fl").arg(dir).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default()
}

/// `pkill -9 -f <dir>`.
pub fn kill_under(dir: &Path) { let _ = Command::new("pkill").arg("-9").arg("-f").arg(dir).status(); }

/// After the test's daemons are gone: nothing naming `root` may still run.
/// Waits ≤ 10 s for stragglers, then kills them and panics with the list
/// (unless the thread is already panicking: then only kills).
pub fn assert_none_under(root: &Path) {
    let end = Instant::now() + Duration::from_secs(10);
    let mut left = procs_under(root);
    while !left.is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
        left = procs_under(root);
    }
    if left.is_empty() {
        return;
    }
    kill_under(root);
    if !std::thread::panicking() {
        panic!("processes left under {} after the test:\n{left}", root.display());
    }
}
