//! p09: herdr's `terminal.paste_image` (keys.json `ctrl-v`, a mod's `run()`) runs mmux's paste path: the
//! command reaches the bridge as `terminal paste-image`, which hands the app a `paste_image` effect (Swift
//! `HerdrCanvasView` → `PasteBridge` on the focused pane, as ⌘V with an image). A fixture core
//! (three-hosts.json) + a temp copy of the Pixel HQ home (never ~/.config).

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use mmux_ffi::herdr::{self, Running, StartOptions};
use mmux_herdr::{Diag, Effect, HerdrData, MonoMeasure};
use serde_json::{json, Value};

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

fn start_px(h: &H) -> Arc<Running> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr/tests/fixtures/px-home");
    let home = h.dir.path().join("herdr-home");
    copy_dir(&src, &home);
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    let opts = StartOptions {
        home: Some(home.display().to_string()),
        layout: Some("pixel-hq".into()),
        ..Default::default()
    };
    herdr::start(&h.core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
    let r = herdr::running(&h.core).expect("running");
    r.handle.input(mmux_herdr::Input::Resize {
        w: 1440.0,
        h: 900.0,
        scale: 2.0,
    });
    r
}

/// Runs herdr command `name` on the engine thread as a key would (`HerdrApi::run`) and returns the diags it
/// filed (an unmapped `Route::Mmux` verb files "… is not available in mmux yet").
fn run_cmd(r: &Running, name: &'static str, args: Value) -> Vec<Diag> {
    r.handle
        .call(
            move |e| {
                e.api().run(name, &args);
                e.api().take_diags()
            },
            Some(Duration::from_secs(10)),
        )
        .expect("engine answers")
}

fn ready() -> (H, Arc<Running>) {
    let h = fixture();
    until("panes", Duration::from_secs(10), || {
        h.core
            .with_state(|a| a.all_panes().len() >= 2 && a.focused_pane().is_some())
    });
    let r = start_px(&h);
    // the bridge's address cache (`atlas/t1` → pane) fills with the first snapshot
    until("snapshot", Duration::from_secs(10), || {
        !r.bridge.snapshot().terminals.is_empty()
    });
    r.bridge.take_app_effects();
    (h, r)
}

/// The engine-run command lands as exactly one `paste_image` app effect for the focused pane, files no
/// "not available" diag, and leaves focus alone (Swift pastes into the focused pane).
#[test]
fn paste_image_command_emits_the_app_effect_for_the_focused_pane() {
    let (h, r) = ready();
    assert!(herdr::command_supported("terminal.paste_image"));
    assert!(herdr::MAPPED_VERBS.contains(&"terminal paste-image"));
    let before = h.core.with_state(|a| a.focused_pane());

    let diags = run_cmd(&r, "terminal.paste_image", json!({}));
    assert!(diags.is_empty(), "no unknown-command diag: {diags:?}");
    assert_eq!(
        r.bridge.take_app_effects(),
        vec![Effect::App("paste_image".into())],
        "terminal paste-image → the paste_image app effect"
    );
    assert_eq!(
        h.core.with_state(|a| a.focused_pane()),
        before,
        "focus unchanged"
    );

    // the diag channel works: a still-unmapped verb does file one (so the empty list above means something)
    let d = run_cmd(&r, "terminal.search", json!({}));
    assert!(
        d.iter().any(|d| d.msg.contains("not available")),
        "control: unmapped verb files a diag: {d:?}"
    );
    assert!(r.bridge.take_app_effects().is_empty());

    // the bridge's own entry point answers too (mods' run() reach it the same way)
    r.bridge.run("terminal paste-image", json!({})).unwrap();
    assert_eq!(
        r.bridge.take_app_effects(),
        vec![Effect::App("paste_image".into())]
    );
}

/// A command naming a terminal (`{terminal: "<machine>/tN"}`) focuses that pane first, so the paste goes to
/// it; the effect still reaches Swift through the frame's `effects`.
#[test]
fn paste_image_names_a_terminal_focuses_it_and_reaches_the_frame() {
    let (h, r) = ready();
    let focused = h.core.with_state(|a| a.focused_pane()).unwrap();
    let snap = r.bridge.snapshot();
    let other = snap
        .terminals
        .iter()
        .find(|t| t["pane"].as_str() != Some(focused.to_string().as_str()))
        .unwrap_or_else(|| panic!("a second terminal: {:?}", snap.terminals))
        .clone();
    let addr = other["address"].as_str().unwrap().to_string();
    let key = other["pane"].as_str().unwrap().to_string();

    let diags = r
        .handle
        .call(
            move |e| {
                e.api()
                    .run("terminal.paste_image", &json!({ "terminal": addr }));
                e.api().take_diags()
            },
            Some(Duration::from_secs(10)),
        )
        .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    until(
        "focus moves to the named terminal",
        Duration::from_secs(5),
        || {
            h.core
                .with_state(|a| a.focused_pane())
                .is_some_and(|p| p.to_string() == key)
        },
    );
    // the app path: queued effects ride out with the next frame
    let mut seen = false;
    for n in 0..200u64 {
        if let Some(j) = r.frame_json(10_000 + n) {
            let f: Value = serde_json::from_str(&j).unwrap();
            seen = f["effects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["t"] == "app" && e["v"] == "paste_image");
            break;
        }
    }
    assert!(seen, "paste_image app effect in the frame");
}
