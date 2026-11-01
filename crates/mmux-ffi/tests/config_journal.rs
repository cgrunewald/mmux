//! Config hot reload (Q4) + app journal (Y8).
mod common;
use common::*;
use std::time::Duration;

use mmux_ffi::journal::Journal;
use mmux_ffi::CoreMode;

fn theme(h: &H) -> String {
    view(h)["theme"]["name"].as_str().unwrap().to_string()
}

#[test]
fn config_hot_reload_and_bad_config_keeps_last_good() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("config.toml"), "[theme]\nname = \"dracula\"\n").unwrap();
    let s = sock_path(&dir);
    let h = start(
        CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), false),
        dir,
    );
    assert_eq!(theme(&h), "dracula", "config read at startup");
    // edit → reload
    std::fs::write(cfg.join("config.toml"), "[theme]\nname = \"paper\"\n").unwrap();
    until("reload to paper", Duration::from_secs(5), || {
        theme(&h) == "paper"
    });
    // broken TOML → last good kept, error toast + diagnostics
    let toasts0 = h.obs.rec.lock().unwrap().toasts.len();
    std::fs::write(cfg.join("config.toml"), "[theme\nname = \"nightfall\"\n").unwrap();
    until("error toast", Duration::from_secs(5), || {
        h.obs.rec.lock().unwrap().toasts.len() > toasts0
    });
    assert_eq!(theme(&h), "paper", "bad config keeps the last good one");
    let st: serde_json::Value = serde_json::from_str(&h.core.state_json(None).unwrap()).unwrap();
    assert!(!st["config_diagnostics"].as_array().unwrap().is_empty());
    assert!(h
        .obs
        .rec
        .lock()
        .unwrap()
        .toasts
        .iter()
        .any(|t| t["level"] == "error"));
    // fixed again
    std::fs::write(cfg.join("config.toml"), "[theme]\nname = \"nightfall\"\n").unwrap();
    until("reload to nightfall", Duration::from_secs(5), || {
        theme(&h) == "nightfall"
    });
    // keymap change applies live: prefix ctrl+b
    std::fs::write(cfg.join("config.toml"), "[keys]\nprefix = \"ctrl+b\"\n").unwrap();
    until("prefix reload", Duration::from_secs(5), || {
        h.core.key_event(&mmux_ffi::KeyInput {
            keycode: 11,
            chars: "b".into(),
            mods: 1,
            ..Default::default()
        }) == mmux_ffi::KeyOutcome::Pending
    });
}

fn live(dir: tempfile::TempDir) -> H {
    let mode: CoreMode =
        serde_json::from_str(r#"{"mode":"live","connect":false,"ctl":false}"#).unwrap();
    start(mode, dir)
}

#[test]
fn app_journal_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let keep = dir.path().to_path_buf();
    {
        let h = live(dir);
        h.core.viewport(1, 1200.0, 800.0, 8.0, 17.0, 2.0);
        h.core.command("workspace 3");
        h.core.dispatch_json(r#"{"intent":"inspector_open","host_id":"01JD7000000000000000000000","kind":"page","uri":"~/src/mmux/docs/design.html","title":"design.html"}"#).unwrap();
        h.core.dispatch_json(r#"{"intent":"inspector_open","host_id":"01JD7000000000000000000000","kind":"log","uri":"~/x.log","title":"log"}"#).unwrap();
        h.core.command("workspace 2");
        until("journal written", Duration::from_secs(3), || {
            Journal::new(&data)
                .load()
                .is_some_and(|j| j.contains("\"2\""))
        });
        h.core.shutdown();
        std::mem::forget(h.dir); // keep the directory for the second run
    }
    // second run restores windows, workspaces, inspector tabs
    let obs = FakeObs::new();
    let core = mmux_ffi::Core::new(
        keep.join("cfg"),
        data.clone(),
        serde_json::from_str(r#"{"mode":"live","connect":false,"ctl":false}"#).unwrap(),
        obs.clone(),
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&core.view_json()).unwrap();
    assert_eq!(v["windows"][0]["workspace"], "2");
    core.command("workspace 3");
    let v: serde_json::Value = serde_json::from_str(&core.view_json()).unwrap();
    let it: Vec<_> = v["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(it, ["design.html", "log"]);
    core.shutdown();
    // files are private
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(data.join("journal"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(m, 0o700);
    let m = std::fs::metadata(data.join("journal/app.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(m, 0o600);
    let _ = std::fs::remove_dir_all(&keep);
}

#[test]
fn journal_torn_last_line_is_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::new(dir.path());
    j.write_now(r#"{"version":1,"a":1}"#);
    j.write_now(r#"{"version":1,"a":2}"#);
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(j.log_path())
        .unwrap();
    f.write_all(br#"{"version":1,"a":3"#).unwrap(); // torn
    assert_eq!(j.load().unwrap(), r#"{"version":1,"a":2}"#);
    j.compact();
    assert_eq!(std::fs::read_to_string(j.log_path()).unwrap(), "");
    assert_eq!(j.load().unwrap(), r#"{"version":1,"a":2}"#);
}

#[test]
fn fixture_layout_is_journaled() {
    let h = fixture();
    let data = h.core.data_dir().to_path_buf();
    h.core.command("workspace 2");
    until("persist", Duration::from_secs(3), || {
        Journal::new(&data)
            .load()
            .is_some_and(|j| j.contains("\"leaf\"") && j.contains("\"workspace\":\"2\""))
    });
}
