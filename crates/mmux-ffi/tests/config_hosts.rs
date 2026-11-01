//! A `[hosts.*]` added to config.toml while the app runs appears in the sidebar and
//! is connected like one present at launch (no relaunch). Live core, no daemon.
//!
//! One test fn: it points HOME / MMUX_SOCKET away from any real daemon.

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;

fn row(h: &H, name: &str) -> Option<String> {
    h.core.with_state(|s| {
        s.view()
            .sidebar
            .hosts
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.label.clone())
    })
}

#[test]
fn host_added_to_config_appears_without_relaunch() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", dir.path().join("no-daemon.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let file = cfg.join("config.toml");
    let base = r#"
[connectors.denied]
kind = "command"
stream = "echo 'Permission denied (publickey).' >&2; exit 255"
exec = "echo 'Permission denied (publickey).' >&2; exit 255"
"#;
    std::fs::write(&file, base).unwrap();
    std::env::set_var("MMUX_CONFIG", &file);
    let h = start(
        CoreMode::Live {
            ctl_socket: None,
            ctl: false,
            connect: true,
        },
        dir,
    );
    until("launch connect ran", Duration::from_secs(10), || {
        h.core.recent_events().iter().any(|e| e["type"] == "host")
    });
    assert!(row(&h, "added").is_none());

    // first-run journey: append hosts while running
    std::fs::write(
        &file,
        format!("{base}\n[hosts.added]\nconnect = \"denied\"\n\n[hosts.manual]\nconnect = \"denied\"\nauto_connect = false\n"),
    )
    .unwrap();
    until("added host in the sidebar", Duration::from_secs(10), || {
        row(&h, "added").is_some()
    });
    until(
        "manual host in the sidebar",
        Duration::from_secs(10),
        || row(&h, "manual").is_some(),
    );
    // connected like a launch host: the connector ran (and failed here)
    until("added was connected", Duration::from_secs(10), || {
        h.core
            .recent_events()
            .iter()
            .any(|e| e["type"] == "host" && e["host"] == "added" && e["state"] == "failed")
    });
    assert_eq!(row(&h, "manual").as_deref(), Some("click to connect"));
    let added = |h: &H| {
        h.core
            .recent_events()
            .iter()
            .filter(|e| e["type"] == "host_added")
            .count()
    };
    assert_eq!(added(&h), 2);

    // a later unrelated edit does not add them twice
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}\n# touched\n")).unwrap();
    until("reloaded", Duration::from_secs(5), || {
        h.core
            .recent_events()
            .iter()
            .filter(|e| e["type"] == "config_reloaded")
            .count()
            >= 2
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(added(&h), 2);
    let rows = h.core.with_state(|s| {
        s.view()
            .sidebar
            .hosts
            .iter()
            .filter(|r| r.name == "added")
            .count()
    });
    assert_eq!(rows, 1);
}
