//! `blocks = "connect"` in a live core (no docker; docs/hooks.md): a startup hook holds the launch
//! connect of a remote host until it ends, the local machine is not held. Its own test binary: it
//! sets HOME / MMUX_CONFIG / MMUX_* for the whole process (tests/hooks.rs runs fixture cores).

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;
use serde_json::{json, Value};

const LOAD: Duration = Duration::from_secs(45);

fn sheet(h: &H) -> Value {
    view(h).get("hook").cloned().unwrap_or(Value::Null)
}

fn runs(h: &H, name: &str) -> Vec<Value> {
    let r = h.core.ctl(json!({"id": 1, "cmd": "hooks", "args": {"op": "log"}}));
    r["result"].as_array().cloned().unwrap_or_default().into_iter().filter(|r| r["hook"] == name).collect()
}

/// Live mode (no docker): a startup hook with blocks = "connect" holds the launch connect of a
/// remote host until it ends; the local machine is not held. One test fn: it sets HOME / MMUX_*.
#[test]
fn blocks_connect_holds_the_launch_connect_until_the_hook_ends() {
    let _g = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", dir.path().join("no-daemon.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_HOOK_SHELL", "/bin/sh");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let t = dir.path().display().to_string();
    std::fs::write(
        cfg.join("config.toml"),
        r#"
[ui]
auto_connect_retry = 3600

[hosts.shared-a]
connect = "shared"

[hosts.shared-b]
connect = "shared"

[connectors.shared]
kind = "command"
before = ["if [ ! -f $T/fresh ]; then sleep 120 & echo $! > $T/child; echo check >> $T/checks; wait; else echo check >> $T/checks; fi"]
stream = "echo attempt >> $T/shared; exit 255"
exec = "echo attempt >> $T/shared; exit 255"

[[hook]]
name = "refresh"
on = "resume"
ui = "none"
run = "touch $T/fresh"
blocks = "connect"

[hosts.devbox]
connect = "probe"

[hosts.stripe-box]
connect = "probe2"

[connectors.probe2]
kind = "command"
stream = "echo attempt >> $T/stripe; exit 255"
exec = "echo attempt >> $T/stripe; exit 255"

[connectors.probe]
kind = "command"
stream = "echo attempt >> $T/attempts; exit 255"
exec = "echo attempt >> $T/attempts; exit 255"

[[hook]]
name = "security-key"
on = "startup"
title = "Touch your security key"
run = "echo touch it; while [ ! -f $T/touched ]; do sleep 0.02; done"
blocks = "connect"

[[hook]]
name = "stripe-key"
on = "host-connect"
when = "host =~ /stripe/"
run = "echo $MMUX_HOOK_HOST >> $T/pre; while [ ! -f $T/pre-ok ]; do sleep 0.02; done"
blocks = "connect"
"#
        .replace("$T", &t),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", cfg.join("config.toml"));
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, dir);
    let attempts = || std::fs::read_to_string(Path::new(&t).join("attempts")).map(|s| s.lines().count()).unwrap_or(0);
    // the hook runs; devbox waits at the gate (the event says so) while the local machine's connect went ahead
    until("devbox waits at the gate", LOAD, || h.core.recent_events().iter().any(|e| e["type"] == "hooks" && e["gate"] == "wait" && e["host"] == "devbox"));
    until("sheet up", LOAD, || sheet(&h)["output"] == json!(["touch it"]));
    until("local connect attempted", LOAD, || h.core.recent_events().iter().any(|e| e["type"] == "host" && e["state"] == "failed" && e["host"] != "devbox"));
    assert_eq!(attempts(), 0, "devbox's connector never ran while the hook held it");
    // touch → hook ok → the gate opens → devbox's connector runs
    std::fs::write(Path::new(&t).join("touched"), "").unwrap();
    until("devbox attempted", LOAD, || attempts() >= 1);
    let ev = h.core.recent_events();
    let released = ev.iter().position(|e| e["type"] == "hooks" && e["gate"] == "released").expect("released");
    let opened = ev.iter().position(|e| e["type"] == "hooks" && e["gate"] == "open" && e["host"] == "devbox").expect("open");
    assert!(released < opened);
    assert_eq!(runs(&h, "security-key")[0]["result"], "ok");
    // stripe-box: its pre-connect hook (host-connect + blocks, `when` matches) runs first and holds it
    let stripe = || std::fs::read_to_string(Path::new(&t).join("stripe")).map(|s| s.lines().count()).unwrap_or(0);
    until("pre-connect hook for stripe-box", LOAD, || std::fs::read_to_string(Path::new(&t).join("pre")).is_ok_and(|s| s == "stripe-box\n"));
    assert_eq!(stripe(), 0, "stripe-box waits for its pre-connect hook");
    std::fs::write(Path::new(&t).join("pre-ok"), "").unwrap();
    until("stripe-box attempted", LOAD, || stripe() >= 1);
    let r = runs(&h, "stripe-key");
    assert_eq!((r.len(), r[0]["host"].as_str(), r[0]["event"].as_str()), (1, Some("stripe-box"), Some("host-connect")));
    // devbox doesn't match `when`: never ran it; a click on stripe-box must run the gate again
    assert!(!std::fs::read_to_string(Path::new(&t).join("pre")).unwrap().contains("devbox"));
    std::fs::remove_file(Path::new(&t).join("pre-ok")).unwrap();
    until("first stripe-box attempt failed", LOAD, || h.core.recent_events().iter().any(|e| e["type"] == "host" && e["host"] == "stripe-box" && e["state"] == "failed"));
    let previous = stripe();
    h.core.command("host reconnect stripe-box");
    until("retry gated", LOAD, || std::fs::read_to_string(Path::new(&t).join("pre")).is_ok_and(|s| s == "stripe-box\nstripe-box\n"));
    assert_eq!(stripe(), previous);
    std::fs::write(Path::new(&t).join("pre-ok"), "").unwrap();
    until("stripe-box attempted again", LOAD, || stripe() > previous);
    assert_eq!(runs(&h, "stripe-key").len(), 2);

    // Both hosts share the same hung prepare. Refresh through the same
    // queue as a resume hook, without waiting out the two-minute timeout.
    let checks = || std::fs::read_to_string(Path::new(&t).join("checks")).unwrap_or_default();
    until("shared prepare started", LOAD, || checks() == "check\n");
    h.core.command("hooks run refresh");
    until("shared prepare released both hosts", LOAD, || ["shared-a", "shared-b"].iter().all(|name| {
        h.core.recent_events().iter().any(|e| e["type"] == "host" && e["host"] == *name && e["state"] == "failed")
    }));
    assert_eq!(checks(), "check\ncheck\n");
    assert!(Path::new(&t).join("shared").exists());
    let pid: i32 = std::fs::read_to_string(Path::new(&t).join("child")).unwrap().trim().parse().unwrap();
    // SAFETY: signal zero only probes whether the process still exists.
    until("cancelled prepare child reaped", LOAD, || unsafe { libc::kill(pid, 0) == -1 });
}
