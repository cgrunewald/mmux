//! R-SINGLE: the one `mmux` binary installed as `~/.local/bin/mmux` + a `mmuxd` link, run
//! for real (no fakes): every face (`mmux …`, `mmux daemon …`, `mmuxd …`, `mmux open`), a
//! daemon started through the link keeps the link as its executable (process name, argv),
//! `mmux ls`/`mmux new` work against it, a pane finds `mmux open` on its PATH, and
//! `mmuxd upgrade` (handoff) re-execs in place through the link.

mod support;

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use support::{mmux_bin, run};

struct Inst {
    home: tempfile::TempDir,
    sockdir: tempfile::TempDir,
}

impl Inst {
    /// `$HOME/.local/bin/{mmux, mmuxd -> mmux}`, as install.sh / bootstrap / install-cli leave it.
    fn new() -> Inst {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(mmux_bin(), bin.join("mmux")).unwrap();
        std::os::unix::fs::symlink("mmux", bin.join("mmuxd")).unwrap();
        // a copy is a new file to macOS: its first-exec scan (seconds under load) is paid here, not in a test step
        mmux_testkit::warm(bin.join("mmux"));
        // short: unix socket paths are limited to ~104 bytes on macOS
        let sockdir = tempfile::Builder::new().prefix("mms").tempdir_in("/tmp").unwrap();
        Inst { home, sockdir }
    }
    fn bin(&self, name: &str) -> PathBuf { self.home.path().join(".local/bin").join(name) }
    fn sock(&self) -> PathBuf { self.sockdir.path().join("d.sock") }
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.home.path().display().to_string()),
            ("MMUX_SOCKET", self.sock().display().to_string()),
            ("MMUX_CONFIG", self.home.path().join("none.toml").display().to_string()),
        ]
    }
    fn sh(&self, exe: &str, args: &[&str]) -> (i32, String, String) {
        let mut c = Command::new(self.bin(exe));
        c.args(args);
        for (k, v) in self.env() {
            c.env(k, v);
        }
        // ETXTBSY: a parallel test forked while our fs::copy still had the new binary open for writing;
        // the child holds that fd until its own exec (a Linux fork/exec race), so the exec is retried
        let mut tries = 0;
        let o = loop {
            match c.output() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => break r.unwrap(),
            }
        };
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }
    fn daemon_pid(&self) -> Option<String> {
        let o = Command::new("pgrep").args(["-f", &format!("serve --socket {}", self.sock().display())]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().next().map(str::to_owned)
    }
}

impl Drop for Inst {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid() {
            let _ = Command::new("kill").arg(&pid).status();
        }
    }
}

fn cmdline(pid: &str) -> String {
    let o = Command::new("ps").args(["-o", "command=", "-p", pid]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

fn wait_file(p: &Path, want: &str) -> String {
    let t0 = Instant::now();
    loop {
        let s = std::fs::read_to_string(p).unwrap_or_default();
        if s.contains(want) || t0.elapsed() > Duration::from_secs(20) {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn every_face_of_the_single_binary() {
    let i = Inst::new();
    let v = env!("CARGO_PKG_VERSION");
    assert_eq!(i.sh("mmux", &["--version"]).1.trim(), format!("mmux {v}"));
    assert_eq!(i.sh("mmux", &["daemon", "--version"]).1.trim(), format!("mmuxd {v}"));
    assert_eq!(i.sh("mmuxd", &["--version"]).1.trim(), format!("mmuxd {v}"));
    let (code, _, err) = i.sh("mmux", &["open"]);
    assert_eq!(code, 2);
    assert!(err.contains("usage: mmux open"), "{err}");
    let (code, out, _) = i.sh("mmux", &["daemon", "--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("bridge") && out.contains("upgrade"), "{out}");
    let (code, out, err) = run(&["ctl", "--help"], &[]);
    if cfg!(target_os = "macos") {
        assert!(out.contains("mmux-ctl") || err.contains("mmux-ctl"), "{out}{err}");
    } else {
        assert_eq!(code, 2);
    }
}

#[test]
fn daemon_through_the_link_cli_open_and_handoff() {
    let i = Inst::new();
    // `mmux ls` with no daemon: the local connector starts one through `~/.local/bin/mmuxd bridge`
    let (code, out, err) = i.sh("mmux", &["new", "local", "-s", "single", "-d"]);
    assert_eq!(code, 0, "{out}{err}");
    let pid = i.daemon_pid().expect("daemon running");
    let cmd = cmdline(&pid);
    let link = std::fs::canonicalize(i.home.path().join(".local/bin")).unwrap().join("mmuxd");
    assert!(cmd.starts_with(&format!("{} serve", link.display())), "daemon keeps the mmuxd link as its exe: {cmd}");
    let (code, ls, err) = i.sh("mmux", &["ls"]);
    assert_eq!(code, 0, "{err}");
    assert!(ls.contains("single"), "{ls}");

    // `mmux open` from inside a pane: PATH has the daemon's dir, MMUX_PANE/MMUXD_SOCKET are set
    let w = i.home.path().join("w");
    std::fs::create_dir_all(&w).unwrap();
    std::fs::write(w.join("report.html"), "<h1>r</h1>").unwrap();
    let script = format!("cd {} && mmux open report.html > out.txt 2>&1; echo rc=$? >> out.txt; sleep 30", w.display());
    let (code, _, err) = i.sh("mmux", &["new", "local", "-s", "opener", "-d", "--", "sh", "-c", &script]);
    assert_eq!(code, 0, "{err}");
    let out = wait_file(&w.join("out.txt"), "rc=");
    assert!(out.contains("mmux: opening page") && out.contains("rc=0"), "{out}");

    // handoff (`mmuxd upgrade`): same pid, still the link, sessions kept
    let (code, out, err) = i.sh("mmuxd", &["upgrade"]);
    assert_eq!(code, 0, "{out}{err}");
    let t0 = Instant::now();
    while i.sh("mmux", &["ls"]).0 != 0 && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(i.daemon_pid().as_deref(), Some(pid.as_str()), "handoff keeps the pid");
    let cmd2 = cmdline(&pid);
    assert!(cmd2.starts_with(&format!("{} serve", link.display())) && cmd2.contains("--handoff-fd"), "re-exec'd through the link: {cmd2}");
    let (_, ls2, _) = i.sh("mmux", &["ls"]);
    assert!(ls2.contains("single") && ls2.contains("opener"), "{ls2}");
}
