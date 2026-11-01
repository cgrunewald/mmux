//! R1: `mmuxd bridge` starts the daemon on demand and splices stdio ⇄ socket.
//! Also covers `serve --daemonize`, single-instance lock, `--version`, `--selftest`.

mod common;

use std::{process::Stdio, time::Duration};

use common::*;
use mmux_proto::methods::{m, Empty, SessionCreateParams};
use mmuxd::testclient::TestClient;
use tokio::process::{Child, Command};


impl Drop for Home {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid() {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

fn bridge(h: &Home) -> (Child, TestClient<tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>>) {
    let mut child = h.cmd(&["bridge"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let io = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    (child, TestClient::new(io))
}

fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }

#[tokio::test]
async fn bridge_starts_daemon_and_splices() {
    let h = Home::new();
    assert!(!h.sock().exists());
    let (mut child, mut c) = bridge(&h);
    let w = c.hello().await.expect("welcome through the bridge");
    assert_eq!(w.proto, 1);
    assert!(h.sock().exists(), "socket created at $XDG_RUNTIME_DIR/mmux/mmuxd.sock");
    let pid = h.daemon_pid().expect("pid file");
    assert!(alive(pid));
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "via-bridge".into(), worktree: None, cwd: None }).await;
    let p = spawn(&mut c, s.id, sh("echo bridged-$((6*7))"), (80, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("bridged-42")).await);

    // closing the bridge's stdin ends the bridge; the daemon keeps running
    drop(c);
    let st = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.expect("bridge exits on EOF").unwrap();
    assert!(st.success());
    assert!(alive(pid));

    // a second bridge reaches the same daemon and sees the session
    let (_child2, mut c2) = bridge(&h);
    let w2 = c2.hello().await.unwrap();
    assert_eq!(w2.host_id, w.host_id);
    let list = c2.ok::<m::SessionList>(&Empty {}).await;
    assert_eq!(list.sessions.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["via-bridge"]);
    assert_eq!(h.daemon_pid(), Some(pid), "no second daemon");
}

#[tokio::test]
async fn serve_daemonize_and_single_instance() {
    let h = Home::new();
    let st = h.cmd(&["serve", "--daemonize"]).status().await.unwrap();
    assert!(st.success());
    // returns only once the socket accepts connections
    let mut c = TestClient::connect(&h.sock()).await.expect("socket ready after --daemonize");
    c.hello().await.unwrap();
    let pid = h.daemon_pid().unwrap();
    // the daemon is detached into its own session
    assert_eq!(unsafe { libc::getsid(pid) }, pid);
    // dir/socket modes
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(h.sock().parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(h.sock()).unwrap().permissions().mode() & 0o777, 0o600);
    // second foreground serve on the same socket: lock held, not a service →
    // "already running", exit 0 (no restart loop, F4)
    let out = h.cmd(&["serve"]).output().await.unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(h.daemon_pid(), Some(pid));
    // --daemonize again is a no-op success
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    assert_eq!(h.daemon_pid(), Some(pid));
    // SIGTERM removes the socket
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..100 {
        if !h.sock().exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!h.sock().exists());
}

#[tokio::test]
async fn stale_socket_is_replaced() {
    let h = Home::new();
    std::fs::create_dir_all(h.sock().parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(h.sock()).unwrap()); // stale socket file, nobody listening
    assert!(h.sock().exists());
    let (_child, mut c) = bridge(&h);
    c.hello().await.expect("bridge recovers from a stale socket");
}

#[tokio::test]
async fn version_and_selftest() {
    let h = Home::new();
    let out = h.cmd(&["--version"]).output().await.unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), format!("mmuxd {}", mmuxd::VERSION));
    let out = h.cmd(&["--selftest"]).output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("selftest: PASS"));
}

/// Real transport (§7): `ssh -T host -- mmuxd bridge` against a remote host.
/// Opt-in: MMUX_E2E_SSH_CONFIG=<ssh_config> MMUX_E2E_HOST=atlas
/// MMUX_E2E_REMOTE_MMUXD=<path on host> cargo test -p mmuxd --test bridge -- --ignored
#[tokio::test]
#[ignore]
async fn ssh_bridge_to_remote_host() {
    let (Ok(cfg), Ok(host), Ok(remote)) =
        (std::env::var("MMUX_E2E_SSH_CONFIG"), std::env::var("MMUX_E2E_HOST"), std::env::var("MMUX_E2E_REMOTE_MMUXD"))
    else {
        eprintln!("SKIP: set MMUX_E2E_SSH_CONFIG, MMUX_E2E_HOST, MMUX_E2E_REMOTE_MMUXD");
        return;
    };
    let sock = format!("/tmp/mmuxd-e2e-{}/mmuxd.sock", std::process::id());
    let mut child = Command::new("ssh")
        .args(["-F", &cfg, "-T", "-o", "ServerAliveInterval=15", &host, "--", &remote, "bridge", "--socket", &sock])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let io = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let mut c = TestClient::new(io);
    let w = c.hello().await.expect("welcome over ssh");
    assert_eq!(w.os, "linux");
    eprintln!("remote welcome: {w:?}");
    subscribe(&mut c, &["pane.*"]).await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "ssh".into(), worktree: None, cwd: Some("/tmp".into()) }).await;
    let p = spawn(&mut c, s.id, sh("uname -sm; read x; echo got-$x; exit 5"), (80, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("Linux")).await, "{}", c.text(p.channel));
    c.input(p.channel, b"remote\r").await.unwrap();
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("got-remote")).await);
    let id = p.pane.id;
    assert!(c.wait_until(T, |c| has::<mmux_proto::events::t::PaneExited>(c, id, |d| d.status.code == Some(5))).await);
    eprintln!("remote pane output: {:?}", c.text(p.channel));
    // stop the remote daemon we started
    let _ = std::process::Command::new("ssh")
        .args(["-F", &cfg, &host, &format!("kill $(cat /tmp/mmuxd-e2e-{}/mmuxd.pid)", std::process::id())])
        .status();
}
