//! fu bug 2: the most recent explicit layout / theme choice wins, whoever made it. `mmux herdr use|theme`
//! (the CLI) and the app's `herdr layout|theme` (palette) both record it in `<home>/picks.json`; the CLI also
//! switches a running app over its ctl socket. Headless core (mmux-ffi fixture mode) + a temp copy of the
//! Pixel HQ fixture home; never ~/.config, never the Mac app.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mmux_ffi::herdr::{self, StartOptions};
use mmux_ffi::{Core, CoreMode, Observer};
use serde_json::{json, Value};

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct App {
    dir: tempfile::TempDir,
    core: Core,
    sock: String,
}

impl App {
    fn new() -> App {
        let dir = tempfile::tempdir().unwrap();
        let fx = json!({
            "hosts": [{"name": "atlas", "local": true}],
            "sessions": [{"host": "atlas", "name": "work"}],
            "panes": {"a": {"host": "atlas", "session": "work", "cwd": "/tmp"}},
            "workspaces": [{"index": "1", "name": "w", "tabs": [{"name": "main", "focused": "a", "layout": {"pane": "a"}}]}],
            "focus": "a"
        });
        let p = dir.path().join("fx.json");
        std::fs::write(&p, fx.to_string()).unwrap();
        let mut sock = dir.path().join("c.sock").display().to_string();
        if sock.len() > 100 {
            sock = format!("/tmp/mmux-picks-test-{}.sock", std::process::id());
        }
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr/tests/fixtures/px-home"),
            &dir.path().join("herdr"),
        );
        // offline: Pixel HQ's update check would reach GitHub
        std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
        let core = Core::new(
            dir.path().join("cfg"),
            dir.path().join("data"),
            CoreMode::fixture(p.display().to_string()).with_ctl(Some(sock.clone()), true),
            Arc::new(Quiet),
        )
        .unwrap();
        App { dir, core, sock }
    }
    fn home(&self) -> String {
        self.dir.path().join("herdr").display().to_string()
    }
    /// An app launch: the engine starts with no layout option (what the Mac app does without
    /// `$MMUX_HERDR_LAYOUT`), so it opens with the remembered choice.
    fn launch(&self) {
        let opts = StartOptions { home: Some(self.home()), ..Default::default() };
        herdr::start(&self.core, opts, Arc::new(mmux_herdr::MonoMeasure)).expect("herdr starts");
    }
    fn quit(&self) {
        herdr::stop(&self.core);
    }
    fn state(&self) -> Value {
        serde_json::from_str(&herdr::running(&self.core).expect("running").state_json()).unwrap()
    }
    /// `mmux herdr …` against this home; `live` = the app's ctl socket is reachable.
    fn cli(&self, args: &[&str], live: bool) -> String {
        let o = Command::new(env!("CARGO_BIN_EXE_mmux"))
            .arg("herdr")
            .args(args)
            .env("MMUX_HERDR_HOME", self.home())
            .env("HOME", self.dir.path())
            .env("MMUX_CTL", if live { self.sock.clone() } else { "/nonexistent/ctl.sock".into() })
            .env("MMUX_CONFIG", "/nonexistent/config.toml")
            .output()
            .unwrap();
        let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "mmux herdr {args:?}: {out}");
        out
    }
}

#[test]
fn the_most_recent_layout_choice_wins_cli_or_app() {
    let app = App::new();
    app.launch();
    // picked in the app (palette `herdr layout mmux`)
    app.core.command("herdr layout mmux");
    until("app pick mmux", || app.state()["layout"] == "mmux");
    app.quit();

    // the app is not running: `mmux herdr use pixel-hq` applies at the next launch
    app.cli(&["use", "pixel-hq"], false);
    app.launch();
    assert_eq!(app.state()["layout"], "pixel-hq", "CLI use after an app pick wins at the next launch");

    // the app is running: the CLI switches it now, and the next launch keeps it
    app.core.command("herdr layout mmux");
    until("app pick mmux again", || app.state()["layout"] == "mmux");
    let out = app.cli(&["use", "pixel-hq"], true);
    assert!(out.contains("running app: herdr layout pixel-hq"), "{out}");
    until("live switch to pixel-hq", || app.state()["layout"] == "pixel-hq");
    app.quit();
    app.launch();
    assert_eq!(app.state()["layout"], "pixel-hq");

    // the palette still works and, being the latest choice, wins the next launch
    app.core.command("herdr layout mmux");
    until("palette mmux", || app.state()["layout"] == "mmux");
    app.quit();
    app.launch();
    assert_eq!(app.state()["layout"], "mmux", "a palette pick after the CLI wins");

    // off from the CLI sticks too
    app.quit();
    app.cli(&["use", "off"], false);
    app.launch();
    assert!(app.state()["layout"].is_null(), "use off → mmux's own UI at the next launch");
    app.quit();
    app.core.shutdown();
}

#[test]
fn the_most_recent_theme_choice_wins_and_mmux_builtins_work_in_herdr() {
    let app = App::new();
    app.launch();
    app.core.command("herdr layout mmux");
    app.core.command("herdr theme paper");
    until("app theme paper", || app.state()["theme"] == "paper");
    app.quit();
    // dracula is an mmux built-in: the CLI accepts it, and the engine can load it (no fallback to graphite)
    app.cli(&["theme", "dracula"], false);
    app.launch();
    assert_eq!(app.state()["theme"], "dracula", "CLI theme after an app pick wins at the next launch");
    let diags = app.state()["diags"].to_string();
    assert!(!diags.contains("no theme named"), "{diags}");
    // live, and a name only the engine had (ink) is accepted by the CLI now
    let out = app.cli(&["theme", "ink"], true);
    assert!(out.contains("running app: herdr theme ink"), "{out}");
    until("live theme ink", || app.state()["theme"] == "ink");
    // the palette picks an mmux built-in: an engine preset, so no file is written
    app.core.command("herdr theme nightfall");
    until("palette nightfall", || app.state()["theme"] == "nightfall");
    let themes = std::path::Path::new(&app.home()).join("themes");
    assert!(!themes.join("nightfall.json").exists() && !themes.join("dracula.json").exists());
    app.quit();
    app.launch();
    assert_eq!(app.state()["theme"], "nightfall");
    app.quit();
    app.core.shutdown();
}
