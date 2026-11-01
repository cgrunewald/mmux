//! R-AUTOCONNECT in a live core (no docker): which hosts are retried on their
//! own, at what cadence, `system wake` retries now, `auto_connect = false` and
//! interactive connectors are left to the user. The docker version (real ssh to
//! atlas) is `autoconnect_e2e.rs`.
//!
//! One test fn: it points HOME / MMUX_SOCKET away from any real daemon.

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;
use serde_json::Value;

fn label(h: &H, name: &str) -> Option<String> {
    h.core.with_state(|s| s.view().sidebar.hosts.iter().find(|r| r.name == name).map(|r| r.label.clone()))
}

fn attempts(h: &H, name: &str) -> usize {
    h.core.recent_events().iter().filter(|e| e["type"] == "autoconnect" && e["host"] == name && e.get("attempt").is_some()).count()
}

fn host_events(h: &H, name: &str) -> Vec<Value> {
    h.core.recent_events().into_iter().filter(|e| e["type"] == "host" && e["host"] == name).collect()
}

#[test]
fn live_hosts_retry_on_their_own_except_manual_and_interactive() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", dir.path().join("no-daemon.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false"); // local bridge fails too
    std::env::set_var("MMUX_LOGIN_ENV", "0"); // tests don't capture the login env
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        r#"
[ui]
auto_connect_retry = 1
auto_connect_max = 2

[hosts.dead]                   # auth fails (Fatal): retried slowly
connect = "denied"

[hosts.manual]                 # never connected on its own
connect = "denied"
auto_connect = false

[hosts.vpnbox]                 # interactive before step: user-initiated only
connect = "corp"

[connectors.denied]
kind = "command"
stream = "echo 'dev@dead: Permission denied (publickey).' >&2; exit 255"
exec = "echo 'dev@dead: Permission denied (publickey).' >&2; exit 255"

[connectors.corp]
kind = "command"
before = [{ run = "exit 1", interactive = true }]
stream = "exit 255"
exec = "exit 255"
"#,
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", cfg.join("config.toml"));
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, dir);

    // dead: Failed at launch, then retried at 1 s, 2 s, 2 s … without a click
    until("dead scheduled", Duration::from_secs(10), || label(&h, "dead").is_some_and(|l| l.starts_with("retrying in")));
    let sheet = |h: &H| h.core.recent_events().iter().filter(|e| e["type"] == "connector" && e["host"] == "dead").count();
    let n0 = sheet(&h);
    assert!(n0 > 0, "the launch connect shows its steps");
    until("3 automatic attempts", Duration::from_secs(15), || attempts(&h, "dead") >= 3);
    assert!(host_events(&h, "dead").iter().any(|e| e["auto"] == true && e["state"] == "failed"), "automatic attempt ran");
    // quiet: an automatic attempt never opens the connect sheet
    assert_eq!(sheet(&h), n0, "automatic attempts post no connect-sheet steps");

    // manual: shown, not connected, not retried
    assert_eq!(label(&h, "manual").as_deref(), Some("click to connect"));
    assert_eq!(attempts(&h, "manual"), 0);
    assert!(host_events(&h, "manual").iter().all(|e| e["state"] == "disconnected"), "{:?}", host_events(&h, "manual"));

    // interactive connector: failed at launch (user-initiated), never retried automatically
    until("vpnbox failed", Duration::from_secs(10), || host_events(&h, "vpnbox").iter().any(|e| e["state"] == "failed"));
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(attempts(&h, "vpnbox"), 0);
    assert!(!label(&h, "vpnbox").unwrap().starts_with("retrying"), "{:?}", label(&h, "vpnbox"));

    // slow cadence (hot reload): the next automatic attempt is a minute away
    let text = std::fs::read_to_string(cfg.join("config.toml")).unwrap();
    std::fs::write(cfg.join("config.toml"), text.replace("auto_connect_retry = 1\nauto_connect_max = 2", "auto_connect_retry = 30\nauto_connect_max = 60")).unwrap();
    until("cadence reloaded", Duration::from_secs(10), || h.core.with_state(|s| s.active.config.ui.auto_connect_retry) == 30);
    let n = attempts(&h, "dead");
    until("one more attempt", Duration::from_secs(10), || attempts(&h, "dead") > n);
    until("its failure", Duration::from_secs(10), || label(&h, "dead").is_some_and(|l| l.ends_with('m')));
    assert_eq!(label(&h, "dead").as_deref(), Some("retrying in 1m"));
    // wake: an immediate retry, once past min_gap (5 s) since the last attempt
    std::thread::sleep(Duration::from_millis(5200));
    let before = attempts(&h, "dead");
    h.core.command("system wake");
    until("wake retry", Duration::from_millis(900), || attempts(&h, "dead") > before);
    assert!(h.core.recent_events().iter().any(|e| e["type"] == "autoconnect" && e["nudge"] == "wake"));

    // click on the manual host connects it (by hand), which still fails here
    h.core.click("sidebar.host:manual", 1);
    until("manual tried", Duration::from_secs(10), || host_events(&h, "manual").iter().any(|e| e["state"] == "failed"));
    assert_eq!(attempts(&h, "manual"), 0, "a click is not an automatic retry");
    // (the row reads "connecting…" while the failed sheet is up; the note stays)
    let id = mmux_ffi::core::host_id_for("manual");
    assert_eq!(h.core.with_state(|s| s.host_retry.get(&id).cloned()).as_deref(), Some("click to connect"));
    h.core.shutdown();
}
