//! f64 (CONTRACTS §19.5): JS key bindings in the real app core (fixture mode, headless):
//! key → `js '…'` → `mmux.commands.run` → panes; the CPU budget kills a spinning snippet while the
//! core keeps answering; Esc cancels; a config reload rebuilds the warm context.
mod common;
use common::*;
use std::time::{Duration, Instant};

use mmux_ffi::{KeyInput, KeyOutcome};

const WAIT: Duration = Duration::from_secs(15);

fn core_with(config: &str) -> H {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cfg")).unwrap();
    std::fs::write(dir.path().join("cfg/config.toml"), config).unwrap();
    let s = sock_path(&dir);
    start(mmux_ffi::CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), true), dir)
}

fn press(h: &H, keycode: u16, chars: &str, mods: u8) -> KeyOutcome {
    h.core.key_event(&KeyInput { keycode, chars: chars.into(), mods, ..Default::default() })
}

/// ctrl+s then `chars`.
fn prefixed(h: &H, keycode: u16, chars: &str) {
    assert_eq!(press(h, 1, "s", 1), KeyOutcome::Pending);
    assert_eq!(press(h, keycode, chars, 0), KeyOutcome::Consumed);
}

fn toasts(h: &H) -> Vec<String> {
    h.obs.rec.lock().unwrap().toasts.iter().filter_map(|t| t["text"].as_str().map(str::to_owned)).collect()
}

fn running(h: &H) -> bool {
    h.core.with_state(|s| s.js_running)
}

fn panes(h: &H) -> usize {
    view(h)["windows"][0]["panes"].as_array().unwrap().len()
}

const CONFIG: &str = r#"
[js]
budget_ms = 300

[mode.main.binding]
prefix-g = '''js 'const r = await mmux.commands.run("split right"); mmux.notify("js-ok " + r.ok + " " + mmux.state().tab.panes)' '''
prefix-y = "js 'while (true) {}'"
"#;

#[test]
fn a_key_runs_js_that_runs_commands_in_the_core() {
    let h = core_with(CONFIG);
    let n0 = panes(&h);
    prefixed(&h, 5, "g");
    until("the split", WAIT, || panes(&h) == n0 + 1);
    until("the js toast", WAIT, || toasts(&h).iter().any(|t| t == &format!("js-ok true {}", n0 + 1)));
}

#[test]
fn a_spinning_snippet_is_killed_while_the_core_answers() {
    let h = core_with(CONFIG);
    prefixed(&h, 16, "y");
    let t = Instant::now();
    // the 300 ms budget is CPU time of the JS thread: "stopped in time" is measured in CPU time too
    let cpu = mmux_testkit::Stopwatch::start();
    until("js.running", WAIT, || running(&h));
    let mut worst = Duration::ZERO;
    while running(&h) {
        let r = Instant::now();
        let _ = h.core.view_json();
        h.core.command("focus left");
        worst = worst.max(r.elapsed());
        assert!(t.elapsed() < WAIT, "the budget did not stop the snippet");
    }
    let took = cpu.elapsed();
    // the engine-level tests hold the +200 ms bound; here the ffi hops add slack (Stopwatch: min(wall, CPU))
    assert!(took < Duration::from_millis(1500), "stopped after {took:?}");
    assert!(worst < mmux_testkit::scaled(Duration::from_millis(250)), "the core took {worst:?} to answer while JS spun");
    until("the budget toast", WAIT, || toasts(&h).iter().any(|t| t == "Script stopped: it ran longer than 300 ms") /* fu-ui: plain words */ && toasts(&h).iter().all(|t| !t.contains("Error")));
}

#[test]
fn esc_cancels_and_reload_rebuilds() {
    let h = core_with(&CONFIG.replace("budget_ms = 300", "budget_ms = 60000"));
    prefixed(&h, 16, "y");
    until("js.running", WAIT, || running(&h));
    let t = mmux_testkit::Stopwatch::start(); // a busy machine may not schedule the JS thread at once
    assert_eq!(press(&h, 53, "\u{1b}", 0), KeyOutcome::Consumed);
    until("cancelled", WAIT, || !running(&h));
    assert!(t.elapsed() < Duration::from_millis(1000), "{:?}", t.elapsed());
    until("the cancel toast", WAIT, || toasts(&h).iter().any(|t| t == "JS snippet cancelled"));

    // warm context: globals survive runs; a config reload rebuilds it
    let bump = r#"js 'globalThis.n = (globalThis.n || 0) + 1; mmux.notify("n" + n + "@" + mmux.state().focus)'"#;
    h.core.command(bump);
    until("n1", WAIT, || toasts(&h).iter().any(|t| t.starts_with("n1@")));
    h.core.command(bump);
    until("n2", WAIT, || toasts(&h).iter().any(|t| t.starts_with("n2@")));
    let builds = mmux_ffi::js::engine_builds(&h.core).expect("engine started");
    std::fs::write(h.dir.path().join("cfg/config.toml"), CONFIG.replace("budget_ms = 300", "budget_ms = 500")).unwrap();
    h.core.command("reload-config");
    until("reloaded", WAIT, || h.core.with_state(|s| s.active.config.js.budget_ms == 500));
    let before = toasts(&h).iter().filter(|t| t.starts_with("n1@")).count();
    h.core.command(bump);
    until("n1 again", WAIT, || toasts(&h).iter().filter(|t| t.starts_with("n1@")).count() > before);
    assert_eq!(mmux_ffi::js::engine_builds(&h.core), Some(builds + 1), "the reload rebuilt the context");
}
