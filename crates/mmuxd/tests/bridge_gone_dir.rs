//! A `bridge` for a socket whose directory is gone must not start a daemon
//! there. `mmux agents watch` (and any reconnecting client) re-runs the
//! connector's `mmuxd bridge --socket <temp>/d.sock`; after a demo or test
//! removed its temp dir, start-on-demand used to re-create the dir and run a
//! fresh daemon in it, forever (16 orphans found after agents-demo runs).

use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn bridge_does_not_resurrect_a_daemon_in_a_removed_socket_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let gone = tmp.path().join("mad.demo/atlas");
    let sock = gone.join("d.sock");
    let t0 = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_mmuxd"))
        .args(["bridge", "--socket"])
        .arg(&sock)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path().join("home"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let took = t0.elapsed();
    // if a daemon was started anyway, stop it before asserting
    if let Ok(pid) = std::fs::read_to_string(sock.with_extension("pid")) {
        if let Ok(pid) = pid.trim().parse::<i32>() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    assert!(!out.status.success(), "bridge succeeded: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!gone.exists(), "bridge re-created {} and started a daemon there", gone.display());
    assert!(took < Duration::from_secs(5), "took {took:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not starting"), "{err}");
}
