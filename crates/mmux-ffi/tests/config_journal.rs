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

/// fu bug 3: `[theme] name = "<file or name>"` and `ghostty = "<file or name>"` load the file (paths relative
/// to the config's folder, `~` = $HOME), apply it, reload when the theme file changes, and a broken theme file
/// is a config error (toast with the file and line; the last good theme stays).
#[test]
fn theme_files_named_in_config_load_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".config/ghostty/themes")).unwrap();
    // nextest runs each test in its own process: HOME / XDG only for this core (never the real home)
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::remove_var("MMUX_CONFIG");
    std::env::set_var("MMUX_HERDR_HOME", dir.path().join("herdr"));
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(cfg.join("themes")).unwrap();
    let sunset = cfg.join("themes/sunset.toml");
    std::fs::write(&sunset, "name = \"sunset\"\ninherits = \"paper\"\nbackground = \"#1d1a2b\"\n").unwrap();
    std::fs::write(cfg.join("config.toml"), "[theme]\nname = \"themes/sunset.toml\"\n").unwrap();
    let s = sock_path(&dir);
    let h = start(
        CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), false),
        dir,
    );
    let bg = |h: &H| view(h)["theme"]["background"].as_str().unwrap_or("").to_string();
    until("sunset.toml applied", Duration::from_secs(5), || theme(&h) == "sunset");
    assert_eq!(bg(&h), "#1d1a2b");

    // the theme file changes → reload (the config itself is unchanged)
    std::fs::write(&sunset, "name = \"sunset\"\ninherits = \"paper\"\nbackground = \"#2a2438\"\n").unwrap();
    until("theme file reload", Duration::from_secs(5), || bg(&h) == "#2a2438");

    // a broken theme file: error toast naming it and its line, the last good theme stays
    let toasts0 = h.obs.rec.lock().unwrap().toasts.len();
    std::fs::write(&sunset, "name = \"sunset\"\n\nbackground = \"nope\"\n").unwrap();
    until("theme error toast", Duration::from_secs(5), || {
        h.obs.rec.lock().unwrap().toasts[toasts0..]
            .iter()
            .any(|t| t["level"] == "error" && t["text"].as_str().is_some_and(|s| s.contains("sunset.toml") && s.contains("3:")))
    });
    assert_eq!(bg(&h), "#2a2438", "a bad theme file keeps the last good theme");

    // a herdr theme file under ~ (JSON)
    std::fs::write(
        home.join("px.json"),
        r##"{"background": "#1e1e2e", "foreground": "#cdd6f4", "selection": "#585b70",
            "ansi": ["#45475a","#f38ba8","#a6e3a1","#f9e2af","#89b4fa","#f5c2e7","#94e2d5","#bac2de",
                     "#585b70","#f38ba8","#a6e3a1","#f9e2af","#89b4fa","#f5c2e7","#94e2d5","#a6adc8"]}"##,
    )
    .unwrap();
    std::fs::write(h.dir.path().join("cfg/config.toml"), "[theme]\nname = \"~/px.json\"\n").unwrap();
    until("~/px.json applied", Duration::from_secs(5), || theme(&h) == "px" && bg(&h) == "#1e1e2e");

    // a Ghostty theme by name (~/.config/ghostty/themes/<Name>) and by path (relative to the config folder)
    std::fs::write(home.join(".config/ghostty/themes/Night Owl"), "background = #011627\nforeground = #d6deeb\npalette = 1=#ef5350\n").unwrap();
    std::fs::write(h.dir.path().join("cfg/config.toml"), "[theme]\nghostty = \"Night Owl\"\n").unwrap();
    until("ghostty by name", Duration::from_secs(5), || bg(&h) == "#011627");
    std::fs::write(h.dir.path().join("cfg/mine.ghostty"), "background = #102030\nforeground = #eeeeee\n").unwrap();
    std::fs::write(h.dir.path().join("cfg/config.toml"), "[theme]\nghostty = \"./mine.ghostty\"\n").unwrap();
    until("ghostty by path", Duration::from_secs(5), || bg(&h) == "#102030");

    // a herdr theme name works in mmux's own UI too: an engine preset and an installed themes/<name>.json
    std::fs::write(h.dir.path().join("cfg/config.toml"), "[theme]\nname = \"ink\"\n").unwrap();
    until("herdr preset ink", Duration::from_secs(5), || theme(&h) == "ink" && bg(&h) == "#0e1320");
}
