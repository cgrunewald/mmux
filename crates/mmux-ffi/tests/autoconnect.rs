//! R-AUTOCONNECT in a live core (no docker): which hosts are retried on their
//! own, at what cadence, `system wake` retries now, `auto_connect = false` and
//! interactive connectors are left to the user. The docker version (real ssh to
//! atlas) is `autoconnect_e2e.rs`.
//!
//! One test fn: it points HOME / MMUX_SOCKET away from any real daemon.
//!
//! f59: every wait is on the condition itself, with a deadline ([`LOAD`]) that only matters when
//! the machine is starved (a 10 s deadline failed under a concurrent build); the cadence under test
//! is the production timer `[ui] auto_connect_retry` / `auto_connect_max`, already configurable
//! (1 s / 2 s here). What must NOT happen (vpnbox / manual retried) is checked after the retry
//! driver has demonstrably run again, not after a fixed sleep.

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;
use serde_json::Value;

/// Deadline for waits on progress (an attempt, a state, a reload): returns as soon as the
/// condition holds, so it costs nothing on a healthy run.
const LOAD: Duration = Duration::from_secs(45);

fn label(h: &H, name: &str) -> Option<String> {
    h.core.with_state(|s| {
        s.view()
            .sidebar
            .hosts
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.label.clone())
    })
}

fn attempts(h: &H, name: &str) -> usize {
    h.core
        .recent_events()
        .iter()
        .filter(|e| e["type"] == "autoconnect" && e["host"] == name && e.get("attempt").is_some())
        .count()
}

fn host_events(h: &H, name: &str) -> Vec<Value> {
    h.core
        .recent_events()
        .into_iter()
        .filter(|e| e["type"] == "host" && e["host"] == name)
        .collect()
}

#[test]
fn live_hosts_retry_on_their_own_except_manual_and_interactive() {
    let laps = Laps::new("autoconnect");
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", dir.path().join("no-daemon.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false"); // local bridge fails too
    std::env::set_var("MMUX_LOGIN_ENV", "0"); // tests don't capture the login env
    std::env::set_var("MMUX_BOOTSTRAP", "auto");
    std::env::set_var("MMUX_DIST", dir.path().join("empty-dist"));
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    // R-SSHPASS-like: the launch attempt is denied; later attempts ask for a password (fd 4/5)
    let pw = dir.path().join("pwlike");
    std::fs::write(
        &pw,
        format!(
            "#!/bin/sh\n[ \"$1\" = warm ] && exit 0\ncat <&3 >/dev/null\nm={}/pw-tried\nif [ ! -f $m ]; then : > $m; echo 'Permission denied (password).' >&2; exit 255; fi\n\
             printf '%s\\n' '{{\"prompt\":\"dev@pwlike password:\",\"secret\":true,\"id\":\"pw\"}}' >&4\nIFS= read -r a <&5\n\
             echo 'Permission denied (password).' >&2; exit 255\n",
            dir.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&pw, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // the first exec of a just-written file waits on macOS's assessment (seconds under load):
    // pay it here, not inside pwlike's launch attempt (the connector execs the path itself)
    assert!(std::process::Command::new(&pw).arg("warm").status().unwrap().success());
    std::fs::write(
        cfg.join("config.toml"),
        r#"
[ui]
auto_connect_retry = 1
auto_connect_max = 2

[hosts.dead]                   # auth fails (Fatal): retried slowly
connect = "denied"

[hosts.unbuilt]
connect = "linux"

[connectors.linux]
kind = "command"
exec = "echo 'uname=Linux aarch64'"
stream = "exit 1"

[hosts.manual]                 # never connected on its own
connect = "denied"
auto_connect = false

[hosts.vpnbox]                 # interactive before step: user-initiated only
connect = "corp"

[hosts.pwlike]                 # auto attempt needs a password: "Sign in", no more retries
connect = "pwscript"

[connectors.pwscript]
kind = "script"
path = "PWSCRIPT"

[connectors.denied]
kind = "command"
stream = "echo 'dev@dead: Permission denied (publickey).' >&2; exit 255"
exec = "echo 'dev@dead: Permission denied (publickey).' >&2; exit 255"

[connectors.corp]
kind = "command"
before = [{ run = "exit 1", interactive = true }]
stream = "exit 255"
exec = "exit 255"
"#
        .replace("PWSCRIPT", &pw.display().to_string()),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", cfg.join("config.toml"));
    let h = start(
        CoreMode::Live {
            ctl_socket: None,
            ctl: false,
            connect: true,
        },
        dir,
    );

    laps.lap("core up");
    // dead: Failed at launch, then retried at 1 s, 2 s, 2 s … without a click
    until("dead scheduled", LOAD, || {
        label(&h, "dead").is_some_and(|l| l.starts_with("retrying in"))
    });
    let sheet = |h: &H| {
        h.core
            .recent_events()
            .iter()
            .filter(|e| e["type"] == "connector" && e["host"] == "dead")
            .count()
    };
    let n0 = sheet(&h);
    assert!(n0 > 0, "the launch connect shows its steps");
    until("3 automatic attempts", LOAD, || {
        attempts(&h, "dead") >= 3
    });
    assert!(
        host_events(&h, "dead")
            .iter()
            .any(|e| e["auto"] == true && e["state"] == "failed"),
        "automatic attempt ran"
    );
    // quiet: an automatic attempt never opens the connect sheet
    assert_eq!(
        sheet(&h),
        n0,
        "automatic attempts post no connect-sheet steps"
    );

    laps.lap("dead: 3 automatic attempts");
    // pwlike: the automatic attempt would have to ask → quiet failure, row "Sign in", no more retries
    until("pwlike needs the user", LOAD, || {
        label(&h, "pwlike").as_deref() == Some("Sign in")
    });
    assert!(h
        .core
        .recent_events()
        .iter()
        .any(|e| e["type"] == "autoconnect" && e["host"] == "pwlike" && e["skip"] == "needs_user"));
    let n = attempts(&h, "pwlike");
    assert_eq!(n, 1);
    assert!(
        h.core.with_state(|s| s
            .connect
            .as_ref()
            .map(|c| c.prompt.is_none())
            .unwrap_or(true)),
        "no sheet prompt from an automatic attempt"
    );

    laps.lap("pwlike: Sign in");
    // manual: shown, not connected, not retried
    assert_eq!(label(&h, "manual").as_deref(), Some("click to connect"));
    assert_eq!(attempts(&h, "manual"), 0);
    assert!(
        host_events(&h, "manual")
            .iter()
            .all(|e| e["state"] == "disconnected"),
        "{:?}",
        host_events(&h, "manual")
    );

    until("missing daemon build", LOAD, || {
        label(&h, "unbuilt").as_deref() == Some("no daemon build for Linux aarch64")
    });

    // interactive connector: failed at launch (user-initiated), never retried automatically
    until("vpnbox failed", LOAD, || {
        host_events(&h, "vpnbox")
            .iter()
            .any(|e| e["state"] == "failed")
    });
    assert!(host_events(&h, "vpnbox").iter().any(|e| e["error"].as_str().is_some_and(|v| v.contains("[connectors.corp] interactive = true"))));
    // not a fixed sleep: the retry driver runs another round (dead's next attempt, ≤ 2 s away)
    // after vpnbox failed, and it does not pick vpnbox (or manual)
    let d = attempts(&h, "dead");
    until("another retry round", LOAD, || attempts(&h, "dead") > d);
    assert_eq!(attempts(&h, "unbuilt"), 0, "a missing local build cannot recover on retry");
    assert_eq!(label(&h, "unbuilt").as_deref(), Some("no daemon build for Linux aarch64"));
    assert_eq!(attempts(&h, "vpnbox"), 0);
    assert_eq!(attempts(&h, "manual"), 0, "auto_connect = false is never retried");
    assert!(
        !label(&h, "vpnbox").unwrap().starts_with("retrying"),
        "{:?}",
        label(&h, "vpnbox")
    );

    laps.lap("vpnbox: not retried");
    // slow cadence (hot reload): the next automatic attempt is a minute away
    let text = std::fs::read_to_string(cfg.join("config.toml")).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        text.replace(
            "auto_connect_retry = 1\nauto_connect_max = 2",
            "auto_connect_retry = 30\nauto_connect_max = 60",
        ),
    )
    .unwrap();
    until("cadence reloaded", LOAD, || {
        h.core.with_state(|s| s.active.config.ui.auto_connect_retry) == 30
    });
    let n = attempts(&h, "dead");
    until("one more attempt", LOAD, || {
        attempts(&h, "dead") > n
    });
    until("its failure", LOAD, || {
        label(&h, "dead").is_some_and(|l| l.ends_with('m'))
    });
    assert_eq!(label(&h, "dead").as_deref(), Some("retrying in 1m"));
    // wake: an immediate retry, once past min_gap (5 s, the production floor; = the base when the
    // base is shorter) since the last attempt. The sleep is that timer itself, not a guess.
    std::thread::sleep(Duration::from_millis(5200));
    let before = attempts(&h, "dead");
    let woke = std::time::Instant::now();
    h.core.command("system wake");
    // the wake moved dead's attempt (scheduled ~55 s out) to now: it must land long before the
    // schedule would (10 s, not 0.9 s: the driver thread can be starved for a second under load)
    until("wake retry", Duration::from_secs(10), || {
        attempts(&h, "dead") > before
    });
    eprintln!("f59 autoconnect: wake retry {:?} after the wake", woke.elapsed());
    assert!(h
        .core
        .recent_events()
        .iter()
        .any(|e| e["type"] == "autoconnect" && e["nudge"] == "wake" && e["hosts"].as_u64() >= Some(1)),
        "the wake made a scheduled host due");
    assert_eq!(
        attempts(&h, "pwlike"),
        1,
        "a wake does not retry a host that needs a sign-in"
    );
    assert_eq!(label(&h, "pwlike").as_deref(), Some("Sign in"));

    laps.lap("wake retry");
    // click on the manual host connects it (by hand), which still fails here
    h.core.click("sidebar.host:manual", 1);
    until("manual tried", LOAD, || {
        host_events(&h, "manual")
            .iter()
            .any(|e| e["state"] == "failed")
    });
    assert_eq!(
        attempts(&h, "manual"),
        0,
        "a click is not an automatic retry"
    );
    // (the row reads "connecting…" while the failed sheet is up; the note stays)
    let id = mmux_ffi::core::host_id_for("manual");
    assert_eq!(
        h.core
            .with_state(|s| s.host_retry.get(&id).cloned())
            .as_deref(),
        Some("click to connect")
    );
    h.core.shutdown();
    laps.lap("done");
}
