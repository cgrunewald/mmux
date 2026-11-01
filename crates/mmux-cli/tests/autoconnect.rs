//! R-AUTOCONNECT docker e2e (matrix case i): a live app core (mmux-ffi, the
//! same code the Mac app runs) against the harness host atlas over real ssh.
//!   (a) atlas down at launch (`docker stop`) → Failed → `docker start` → it
//!       connects on the next slow retry, no click.
//!   (b) auth fails at launch (authorized_keys moved away, Fatal) → restored →
//!       a simulated wake (`system wake`) reconnects right away.
//! Needs scripts/e2e-up.sh; run through e2e/matrix/run.sh i (holds the lock).

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_ffi::{Core, CoreMode, Observer};
use serde_json::Value;

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }

fn docker(args: &[&str]) {
    let st = Command::new("docker").args(args).status().unwrap();
    assert!(st.success(), "docker {args:?}");
}

fn atlas_sh(cmd: &str) { docker(&["exec", "-u", "dev", "mmux-e2e-atlas", "sh", "-c", cmd]); }

fn wait_healthy() {
    let t = Instant::now();
    loop {
        let o = Command::new("docker").args(["inspect", "-f", "{{.State.Health.Status}}", "mmux-e2e-atlas"]).output().unwrap();
        if String::from_utf8_lossy(&o.stdout).trim() == "healthy" {
            return;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "atlas not healthy");
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn state(c: &Core) -> String {
    c.with_state(|s| s.hosts.values().find(|h| h.name == "atlas").map(|h| h.state.name().to_string()).unwrap_or_default())
}

fn label(c: &Core) -> String {
    c.with_state(|s| s.view().sidebar.hosts.iter().find(|h| h.name == "atlas").map(|h| h.label.clone()).unwrap_or_default())
}

fn until(what: &str, t: Duration, mut f: impl FnMut() -> bool) -> Duration {
    let t0 = Instant::now();
    while t0.elapsed() < t {
        if f() {
            return t0.elapsed();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out ({t:?}) waiting for {what}");
}

fn events(c: &Core) -> Vec<Value> { c.recent_events().into_iter().filter(|e| e["host"] == "atlas" && (e["type"] == "host" || e["type"] == "autoconnect")).collect() }

fn core(dir: &Path) -> Core {
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        format!(
            "[ui]\nauto_connect_retry = \"3s\"\nauto_connect_max = \"6s\"\n\n[hosts.atlas]\nssh_args = [\"-F\", \"{}\"]\n",
            root().join("e2e/.state/ssh_config").display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", cfg.join("config.toml"));
    Core::new(cfg, dir.join("data"), CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, Arc::new(Quiet)).unwrap()
}

fn setup() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // keep the local host off any real daemon on this Mac; no login-env capture in tests
    std::env::set_var("MMUX_SOCKET", dir.path().join("none.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::remove_var("XDG_RUNTIME_DIR");
    dir
}

#[test]
#[ignore = "docker e2e"]
fn ac_a_sshd_down_at_launch_connects_when_back_without_a_click() {
    let dir = setup();
    docker(&["stop", "-t", "1", "mmux-e2e-atlas"]);
    let _up = scopeguard(|| {
        let _ = Command::new("docker").args(["start", "mmux-e2e-atlas"]).status();
    });
    let c = core(dir.path());
    until("atlas failed", Duration::from_secs(30), || state(&c) == "failed");
    println!("launch: atlas {} · row \"{}\"", state(&c), label(&c));
    until("retry note", Duration::from_secs(5), || label(&c).starts_with("retrying"));
    println!("row while down: \"{}\"", label(&c));
    // a slow retry while still down fails quietly and backs off
    until("an automatic attempt while down", Duration::from_secs(10), || events(&c).iter().any(|e| e["attempt"].is_number()));
    until("it failed too", Duration::from_secs(10), || events(&c).iter().filter(|e| e["state"] == "failed").count() >= 2);
    println!("row after a failed retry: \"{}\"", label(&c));
    docker(&["start", "mmux-e2e-atlas"]);
    wait_healthy();
    let t = until("atlas connected without a click", Duration::from_secs(30), || state(&c) == "connected");
    println!("sshd back → connected {:.1}s after healthy, row \"{}\"", t.as_secs_f64(), label(&c));
    let ev = events(&c);
    for e in &ev {
        println!("  event {e}");
    }
    assert!(ev.iter().any(|e| e["state"] == "connected" && e["auto"] == true), "connected by an automatic attempt");
    assert!(c.with_state(|s| s.connect.as_ref().map(|x| x.prompt.is_none()).unwrap_or(true)), "no prompt");
    c.shutdown();
}

#[test]
#[ignore = "docker e2e"]
fn ac_b_auth_failure_then_restored_reconnects_on_wake() {
    let dir = setup();
    wait_healthy();
    // an earlier connect's ControlMaster (ControlPersist) would skip auth entirely
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    let _ = Command::new("ssh").args(["-F", &root().join("e2e/.state/ssh_config").display().to_string(), "-o", &format!("ControlPath=/tmp/mmux-{}/cm-%C", uid.trim()), "-O", "exit", "atlas"]).output();
    atlas_sh("mv ~/.ssh/authorized_keys ~/.ssh/authorized_keys.off");
    let restore = scopeguard(|| {
        let _ = Command::new("docker").args(["exec", "-u", "dev", "mmux-e2e-atlas", "sh", "-c", "[ -f ~/.ssh/authorized_keys.off ] && mv ~/.ssh/authorized_keys.off ~/.ssh/authorized_keys"]).status();
    });
    let c = core(dir.path());
    until("atlas failed (auth)", Duration::from_secs(30), || state(&c) == "failed");
    let err = events(&c).iter().find_map(|e| e["error"].as_str().map(str::to_string)).unwrap_or_default();
    println!("launch: atlas failed: {err}");
    assert!(err.contains("Permission denied"), "{err}");
    until("retry note", Duration::from_secs(5), || label(&c).starts_with("retrying"));
    // the first slow retry also fails (still denied): backoff grows to 6 s
    until("an automatic attempt while denied", Duration::from_secs(10), || events(&c).iter().any(|e| e["attempt"].is_number()));
    until("its failure", Duration::from_secs(10), || events(&c).iter().filter(|e| e["state"] == "failed").count() >= 2);
    println!("row while denied: \"{}\"", label(&c));
    drop(restore); // authorized_keys back
    std::thread::sleep(Duration::from_millis(3100)); // past the nudge gap (min(5 s, base))
    let t0 = Instant::now();
    c.command("system wake");
    until("atlas connected after wake", Duration::from_secs(20), || state(&c) == "connected");
    println!("restored + wake → connected in {:.1}s, row \"{}\"", t0.elapsed().as_secs_f64(), label(&c));
    assert!(c.recent_events().iter().any(|e| e["type"] == "autoconnect" && e["nudge"] == "wake"));
    for e in events(&c) {
        println!("  event {e}");
    }
    c.shutdown();
}

struct Guard<F: FnMut()>(F);
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) { (self.0)() }
}
fn scopeguard<F: FnMut()>(f: F) -> Guard<F> { Guard(f) }
