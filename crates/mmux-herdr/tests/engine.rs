//! h13: the assembled Engine, headless, on the Pixel HQ fixture home (a temp copy of tests/fixtures/px-home;
//! never ~/.config). A fake `HerdrData` serves data shaped like the mmux bridge (space = session, one tab with the
//! split tree in `tree`, `t<n>` addresses) and records every `run`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mmux_herdr::{
    DataSnapshot, DisplayItem, Engine, ExecReq, ExecResult, HerdrData, Home, Input, Level, Mods,
    MonoMeasure, Rect, Slot,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const W: f32 = 1440.0;
const H: f32 = 900.0;

#[derive(Default)]
struct Fake {
    snap: Mutex<DataSnapshot>,
    runs: Mutex<Vec<(String, Value)>>,
}

impl Fake {
    fn runs(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.runs.lock().unwrap())
    }
}

impl HerdrData for Fake {
    fn snapshot(&self) -> DataSnapshot {
        self.snap.lock().unwrap().clone()
    }
    fn run(&self, cmd: &str, args: Value) -> Result<Value, String> {
        self.runs.lock().unwrap().push((cmd.to_string(), args));
        Ok(Value::Null)
    }
    fn exec(&self, _req: ExecReq) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult {
            code: 1,
            stdout: String::new(),
            stderr: "no exec in tests".into(),
        });
        rx
    }
    fn hc(&self, _args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult {
            code: 1,
            stdout: String::new(),
            stderr: "no hc in tests".into(),
        });
        rx
    }
}

fn program(key: &str) -> Value {
    let shell = key == "shell";
    json!({"key": key, "name": if shell { "zsh" } else { "Claude Code" },
           "icon": if shell { "icons/shell.svg" } else { "icons/claude.svg" },
           "tint": shell, "tile": null, "color": null, "shell": shell, "agent": !shell})
}

/// Two spaces (sessions); the active one shows two panes split side by side, the second has one agent pane.
fn snapshot(generation: u64, first_name: &str, active: usize) -> DataSnapshot {
    let spaces_def = [
        (
            "S1",
            first_name,
            vec![("H/p1", "t1", "shell"), ("H/p2", "t2", "claude")],
        ),
        ("S2", "docs", vec![("H/p3", "t3", "claude")]),
    ];
    let mut spaces = Vec::new();
    let mut panes = Vec::new();
    let mut terminals = Vec::new();
    let mut agents = Vec::new();
    let mut focused = None;
    for (i, (sid, name, ps)) in spaces_def.iter().enumerate() {
        let on = i == active;
        let tab = format!("{sid}:t");
        let leaves: Vec<Value> = ps
            .iter()
            .map(|(p, ..)| json!({"type": "leaf", "pane": p}))
            .collect();
        let root = if leaves.len() == 1 {
            leaves[0].clone()
        } else {
            json!({"type": "split", "axis": "row", "ratios": [1.0, 1.0], "children": leaves})
        };
        spaces.push(json!({
            "id": sid, "index": i + 1, "name": name, "named": true, "folder": "/src/app",
            "machine": null, "branch": "main", "active": on, "status": "working", "workspace": "1",
            "tabs": [{"id": tab, "index": 1, "name": name, "named": false, "active": true, "status": "working",
                      "panes": ps.len(), "zoomed": false, "settled": false, "settled_at": null,
                      "changed_at": null, "working_since": null,
                      "tree": {"root": root, "focused": ps[0].0, "zoomed": null}}]
        }));
        for (j, (p, addr, key)) in ps.iter().enumerate() {
            let is_focus = on && j == 0;
            let status = if *key == "shell" { "idle" } else { "working" };
            panes.push(
                json!({"pane": p, "terminal": addr, "tab": tab, "title": format!("{key} {addr}"),
                "name": null, "cwd": "/src/app", "branch": "main", "status": status, "app": null,
                "program": program(key), "focused": is_focus, "zoomed": false, "movable": true,
                "scroll": null, "program_background": null}),
            );
            terminals.push(
                json!({"address": addr, "pane": p, "machine": null, "state": "running",
                "status": status, "labels": {}, "program": program(key), "selection": null}),
            );
            if *key != "shell" {
                agents.push(json!({"address": addr, "pane": p, "space": sid, "space_name": name, "tab": tab,
                    "tab_index": 1, "tab_name": name, "status": status, "since": 1000, "app": "claude-code",
                    "program": program(key), "title": "claude", "pane_name": null, "seq": j + 1,
                    "pinned": false, "focused": is_focus}));
            }
            if is_focus {
                focused = Some(
                    json!({"space": sid, "tab": tab, "pane": p, "terminal": addr, "shown": null,
                    "agent": null, "cwd": "/src/app", "selection": null}),
                );
            }
        }
    }
    DataSnapshot {
        generation,
        machines: vec![json!({"name": null, "layout": "ready"})],
        spaces,
        agents,
        panes,
        terminals,
        focused,
        window: json!({"platform": "macos", "titlebar": "none", "buttons": false, "maximized": false,
                       "fullscreen": false, "active": true, "visible": true}),
        ..DataSnapshot::default()
    }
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

struct Fx {
    _dir: TempDir,
    e: Engine,
    data: Arc<Fake>,
    now: u64,
}

impl Fx {
    fn new() -> Fx {
        Fx::new_with(|_| {})
    }

    /// The fixture home, changed by `setup` before the engine starts.
    fn new_with(setup: impl FnOnce(&Path)) -> Fx {
        let dir = TempDir::new().unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/px-home");
        copy_dir(&src, dir.path());
        setup(dir.path());
        let data = Arc::new(Fake::default());
        *data.snap.lock().unwrap() = snapshot(1, "api", 0);
        let mut e = Engine::new(Home::new(dir.path()), data.clone(), Arc::new(MonoMeasure));
        e.runtime().set_watch_interval(0);
        e.runtime().set_offline(true); // Pixel HQ's update check must not reach GitHub (a toast opens)
        e.input(Input::Resize {
            w: W,
            h: H,
            scale: 2.0,
        });
        e.set_layout(Some("pixel-hq")).expect("pixel-hq loads");
        Fx {
            _dir: dir,
            e,
            data,
            now: 0,
        }
    }

    fn frame(&mut self) -> mmux_herdr::Frame {
        self.now += 16;
        self.e.frame(self.now)
    }

    fn errors(&self) -> Vec<String> {
        self.e
            .diags()
            .into_iter()
            .filter(|d| d.level == Level::Error)
            .map(|d| d.to_string())
            .collect()
    }

    fn click(&mut self, r: Rect) {
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let m = Mods::default();
        self.e.input(Input::MouseMove { x, y, mods: m });
        self.e.input(Input::MouseDown {
            x,
            y,
            button: 0,
            clicks: 1,
            mods: m,
        });
        self.e.input(Input::MouseUp {
            x,
            y,
            button: 0,
            mods: m,
        });
    }
}

fn pane_slots(f: &mmux_herdr::Frame) -> Vec<(String, Rect, [f32; 2])> {
    f.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Slot {
                rect,
                slot: Slot::Pane { pane, padding, .. },
            } => Some((pane.clone(), *rect, *padding)),
            _ => None,
        })
        .collect()
}

fn texts(f: &mmux_herdr::Frame) -> Vec<String> {
    f.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn first_frame_has_pane_slots_and_no_errors() {
    let mut fx = Fx::new();
    let f = fx.frame();
    let slots = pane_slots(&f);
    let names: Vec<&str> = slots.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(
        names,
        ["H/p1", "H/p2"],
        "one Pane slot per pane of the active space"
    );
    for (_, r, pad) in &slots {
        assert!(r.w > 100.0 && r.h > 100.0, "pane slot laid out: {r:?}");
        assert_eq!(*pad, [16.0, 14.0], "terminal_padding [v, h] of the layout");
    }
    // Pixel HQ mods drew: the brand, the space rows, pane headers
    let views: Vec<String> = fx.e.views().into_iter().map(|v| v.0).collect();
    for m in [
        "company-brand",
        "company-spaces",
        "company-agents",
        "company-tabs",
        "company-status",
        "company-pane",
    ] {
        assert!(views.iter().any(|v| v == m), "{m} placed: {views:?}");
    }
    assert_eq!(
        views.iter().filter(|v| *v == "company-pane").count(),
        2,
        "one header per pane"
    );
    assert!(f.items.len() > 200, "mods painted: {} items", f.items.len());
    assert!(f.traffic_lights.is_some(), "titlebar none → traffic lights");
    assert!(!f.drag_regions.is_empty(), "window_drag blocks");
    assert_eq!(fx.e.theme_name(), Some("pixel-hq"));
    assert!(fx.errors().is_empty(), "error diags: {:#?}", fx.errors());
}

/// A mod whose render spins inside a builtin callback (docs/fuzzing.md F11) is stopped by `mod_budget_ms`
/// (settings.json), disabled with an error Diag (the app's toast), and the frame and the next ones come back.
#[test]
fn spinning_mod_is_disabled_and_frames_keep_coming() {
    let mut fx = Fx::new_with(|home| {
        std::fs::write(home.join("settings.json"), r#"{"mod_budget_ms": 300}"#).unwrap();
        std::fs::write(
            home.join("mods/company-status/main.js"),
            "import { View } from \"gpui-kit\";\nexport default class Spin extends View {\n  render() { return [...Array(1e4)].map(() => { for (let i = 0; i < 9e6; i++); }).length + ''; }\n}\n",
        )
        .unwrap();
    });
    let t = Instant::now();
    let f = fx.frame();
    assert!(t.elapsed().as_secs_f32() < 5.0, "first frame took {:?}", t.elapsed());
    assert!(!pane_slots(&f).is_empty(), "the layout still draws");
    let errs = fx.errors();
    assert!(
        errs.iter().any(|e| e.contains("mods/company-status") && e.contains("disabled") && e.contains("300 ms")),
        "{errs:#?}"
    );
    for _ in 0..5 {
        let t = Instant::now();
        let f = fx.frame();
        assert!(t.elapsed().as_millis() < 500, "later frame took {:?}", t.elapsed());
        assert!(!pane_slots(&f).is_empty());
    }
}

#[test]
fn data_change_rerenders() {
    let mut fx = Fx::new();
    let has = |f: &mmux_herdr::Frame, s: &str| texts(f).iter().any(|t| t == s);
    let f = fx.frame();
    assert!(
        has(&f, "2 TYPING"),
        "status bar counts working agents: {:?}",
        texts(&f)
    );
    let mut next = snapshot(2, "api", 0);
    next.agents[0]["status"] = json!("blocked");
    *fx.data.snap.lock().unwrap() = next;
    // no data_changed yet: still the old data
    let f = fx.frame();
    assert!(has(&f, "2 TYPING"));
    fx.e.data_changed();
    let f = fx.frame();
    assert!(
        has(&f, "1 TYPING"),
        "re-rendered with the new data: {:?}",
        texts(&f)
    );
    // switching the active space re-lays the tab block with that space's tree
    *fx.data.snap.lock().unwrap() = snapshot(3, "api", 1);
    fx.e.data_changed();
    let f = fx.frame();
    let names: Vec<String> = pane_slots(&f).into_iter().map(|s| s.0).collect();
    assert_eq!(names, ["H/p3"]);
    assert!(fx.errors().is_empty(), "{:#?}", fx.errors());
}

#[test]
fn click_on_a_space_row_runs_the_mapped_select() {
    let mut fx = Fx::new();
    fx.frame();
    fx.frame();
    fx.data.runs();
    let r =
        fx.e.element_rect("company-spaces", "space-S2")
            .expect("space row S2 drawn");
    fx.click(r);
    fx.frame();
    let runs = fx.data.runs();
    assert!(
        runs.iter()
            .any(|(c, a)| c == "session select" && a["id"] == "S2"),
        "space.select → `session select {{id}}`: {runs:?}"
    );
}

#[test]
fn escape_closes_an_overlay() {
    let mut fx = Fx::new();
    fx.frame();
    // space.rename without a name asks with the shipped prompt (a dialog)
    fx.e.api().run("space.rename", &json!({"id": "S1"}));
    fx.frame();
    fx.frame();
    assert_eq!(fx.e.overlays().len(), 1, "prompt open");
    assert!(fx.e.element_rect("prompt", "prompt-input").is_some() || !fx.e.overlays().is_empty());
    fx.e.input(Input::Key {
        key: "escape".into(),
        chars: None,
        mods: Mods::default(),
        held: false,
    });
    fx.frame();
    assert!(fx.e.overlays().is_empty(), "Esc closed it");
    assert!(
        fx.data.runs().iter().all(|(c, _)| c != "session rename"),
        "cancel runs nothing"
    );
}

#[test]
fn six_hundred_frames_without_js_errors() {
    let mut fx = Fx::new();
    let mut slots = 0;
    for i in 0..600u64 {
        if i % 100 == 50 {
            let name = if i % 200 == 50 { "api" } else { "web" };
            *fx.data.snap.lock().unwrap() = snapshot(10 + i, name, ((i / 100) % 2) as usize);
            fx.e.data_changed();
        }
        if i % 37 == 0 {
            let m = Mods::default();
            fx.e.input(Input::MouseMove {
                x: 120.0 + i as f32 % 200.0,
                y: 200.0,
                mods: m,
            });
        }
        let f = fx.frame();
        slots += pane_slots(&f).len();
    }
    assert_eq!(fx.e.frame_count(), 600);
    assert!(slots >= 600, "every frame has pane slots");
    assert!(fx.errors().is_empty(), "JS errors: {:#?}", fx.errors());
}

#[test]
fn layout_off_and_theme_switch() {
    let mut fx = Fx::new();
    fx.frame();
    fx.e.set_theme("paper").expect("preset theme");
    assert_eq!(fx.e.theme_name(), Some("paper"));
    assert!(fx.e.set_theme("no-such-theme").is_err());
    assert_eq!(
        fx.e.theme_name(),
        Some("paper"),
        "a bad theme keeps the current one"
    );
    assert!(fx.e.set_layout(Some("no-such-layout")).is_err());
    fx.e.set_layout(None).unwrap();
    assert_eq!(
        fx.frame(),
        mmux_herdr::Frame::default(),
        "herdr off draws nothing"
    );
    assert!(fx.e.views().is_empty());
    fx.e.set_layout(Some("mmux")).unwrap();
    let f = fx.frame();
    let natives: Vec<String> = f
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Slot {
                slot: Slot::Native { name },
                ..
            } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(natives, ["mmux.sidebar", "mmux.inspector", "mmux.status"]);
}

/// Release only: p95 of 600 Pixel HQ frames (motion + periodic data changes) under 8 ms.
#[test]
#[cfg_attr(debug_assertions, ignore = "timing: run with --release")]
fn bench_pixel_hq_frame_p95_under_8ms() {
    let mut fx = Fx::new();
    for _ in 0..30 {
        fx.frame();
    }
    let mut times = Vec::new();
    for i in 0..600u64 {
        if i % 60 == 0 {
            *fx.data.snap.lock().unwrap() =
                snapshot(100 + i, if i % 120 == 0 { "api" } else { "web" }, 0);
            fx.e.data_changed();
        }
        let t = Instant::now();
        fx.frame();
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95 = times[times.len() * 95 / 100];
    let p50 = times[times.len() / 2];
    println!(
        "pixel hq frames: p50 {p50:.3} ms, p95 {p95:.3} ms, max {:.3} ms",
        times[times.len() - 1]
    );
    assert!(p95 < 8.0, "p95 {p95:.3} ms");
}
