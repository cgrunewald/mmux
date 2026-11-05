//! The herdr gallery layouts (herdrdev/herdr-layout-examples, committed under tests/fixtures/ref/ex) running
//! headless on a home = the Pixel HQ fixture home + every example's layouts/ and mods/ (what
//! `mmux herdr add <ex> --all` puts there; scripts/ui-test.sh builds the same home for the herdr-ex-* states).
//! Regressions found by running them live: floating blocks that render nothing, window buttons over layouts
//! that leave them no room, `image("x.svg")`, Code's explorer/editor over a real folder.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mmux_herdr::{
    DataSnapshot, DisplayItem, Engine, ExecReq, ExecResult, HerdrData, Home, Input, Level, Mods,
    MonoMeasure, Rect,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const W: f32 = 1480.0;
const H: f32 = 860.0;

/// Data like the mmux bridge's; `exec` really runs the command (Code lists its folder with `sh`).
struct Fake {
    snap: Mutex<DataSnapshot>,
}

impl HerdrData for Fake {
    fn snapshot(&self) -> DataSnapshot {
        self.snap.lock().unwrap().clone()
    }
    fn run(&self, _cmd: &str, _args: Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn exec(&self, req: ExecReq) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let mut c = std::process::Command::new(&req.command);
        c.args(&req.args);
        if let Some(d) = &req.cwd {
            c.current_dir(d);
        }
        let r = match c.output() {
            Ok(o) => ExecResult {
                code: o.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&o.stdout).into(),
                stderr: String::from_utf8_lossy(&o.stderr).into(),
            },
            Err(e) => ExecResult {
                code: 127,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        };
        let _ = tx.send(r);
        rx
    }
    fn hc(&self, _args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult {
            code: 1,
            stdout: String::new(),
            stderr: "no hc".into(),
        });
        rx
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

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// px-home + each example's `layouts/` and `mods/`.
fn gallery_home(dst: &Path) {
    copy_dir(&fixtures().join("px-home"), dst);
    for e in std::fs::read_dir(fixtures().join("ref/ex")).unwrap() {
        let ex = e.unwrap().path();
        for sub in ["layouts", "mods"] {
            if ex.join(sub).is_dir() {
                copy_dir(&ex.join(sub), &dst.join(sub));
            }
        }
    }
}

fn program(key: &str) -> Value {
    json!({"key": key, "name": key, "icon": format!("icons/{key}.svg"), "tint": true, "tile": null,
           "color": null, "shell": key == "shell", "agent": key != "shell"})
}

/// One space (folder `folder`) with an agent pane at work and one waiting for you.
fn snapshot(folder: &str) -> DataSnapshot {
    let tab = "S1:t";
    let leaves = [("H/p1", "t1", "working"), ("H/p2", "t2", "blocked")];
    let mut panes = Vec::new();
    let mut agents = Vec::new();
    for (i, (p, addr, st)) in leaves.iter().enumerate() {
        panes.push(json!({"pane": p, "terminal": addr, "tab": tab, "title": addr, "name": null, "cwd": folder,
            "branch": "main", "status": st, "app": "claude", "program": program("claude"), "focused": i == 0,
            "zoomed": false, "movable": true, "scroll": null, "program_background": null, "labels": {}}));
        agents.push(json!({"address": addr, "pane": p, "space": "S1", "space_name": "site", "tab": tab,
            "tab_index": 1, "tab_name": "site", "status": st, "since": 1000, "app": "claude",
            "program": program("claude"), "title": addr, "pane_name": null, "seq": i + 1, "pinned": false,
            "focused": i == 0}));
    }
    DataSnapshot {
        generation: 1,
        machines: vec![json!({"name": null, "layout": "ready"})],
        spaces: vec![
            json!({"id": "S1", "index": 1, "name": "site", "named": true, "folder": folder,
            "machine": null, "branch": "main", "active": true, "status": "blocked", "workspace": "1",
            "tabs": [{"id": tab, "index": 1, "name": "site", "named": false, "active": true, "status": "blocked",
                "panes": 2, "zoomed": false, "settled": false, "settled_at": null, "changed_at": null,
                "working_since": null,
                "tree": {"root": {"type": "split", "axis": "row", "ratios": [1.0, 1.0],
                    "children": [{"type": "leaf", "pane": "H/p1"}, {"type": "leaf", "pane": "H/p2"}]},
                    "focused": "H/p1", "zoomed": null}}]}),
        ],
        agents,
        panes,
        focused: Some(
            json!({"space": "S1", "tab": tab, "pane": "H/p1", "terminal": "t1", "shown": null,
            "agent": "t1", "cwd": folder, "selection": null}),
        ),
        window: json!({"platform": "macos", "titlebar": "none", "buttons": false, "maximized": false,
                       "fullscreen": false, "active": true, "visible": true}),
        ..DataSnapshot::default()
    }
}

struct Fx {
    home: TempDir,
    e: Engine,
    now: u64,
}

impl Fx {
    fn new(layout: &str, folder: &str, shared: Option<Value>) -> Fx {
        let home = TempDir::new().unwrap();
        gallery_home(home.path());
        if let Some(s) = shared {
            std::fs::write(home.path().join("shared.json"), s.to_string()).unwrap();
        }
        let data = Arc::new(Fake {
            snap: Mutex::new(snapshot(folder)),
        });
        let mut e = Engine::new(Home::new(home.path()), data, Arc::new(MonoMeasure));
        e.runtime().set_watch_interval(0);
        e.runtime().set_offline(true);
        e.input(Input::Resize {
            w: W,
            h: H,
            scale: 2.0,
        });
        e.set_layout(Some(layout))
            .unwrap_or_else(|d| panic!("{layout} loads: {d:?}"));
        Fx { home, e, now: 0 }
    }

    /// Frames until async work (exec, readTextFile) settles.
    fn settle(&mut self) -> mmux_herdr::Frame {
        let mut f = None;
        for _ in 0..40 {
            self.now += 16;
            f = Some(self.e.frame(self.now));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        f.unwrap()
    }

    fn errors(&self) -> Vec<String> {
        self.e
            .diags()
            .into_iter()
            .filter(|d| d.level == Level::Error)
            .map(|d| d.to_string())
            .collect()
    }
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

/// Rects drawn with a shadow (floating frames; threads draws no other).
fn shadowed(f: &mmux_herdr::Frame) -> Vec<Rect> {
    f.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect {
                rect,
                shadow: Some(_),
                ..
            } => Some(*rect),
            _ => None,
        })
        .collect()
}

/// Threads' `details` floating block renders `div()` until its toggle is on: no frame (herdr: "render nothing
/// to hide it"). It was a fixed 240 × 130 box over the terminal. On, the frame fits the 280 px card.
#[test]
fn threads_floating_details_hidden_until_it_renders() {
    let mut fx = Fx::new("threads", "/nonexistent", None);
    let f = fx.settle();
    assert_eq!(shadowed(&f), vec![], "no floating frame for an empty mod");
    assert!(fx.errors().is_empty(), "{:#?}", fx.errors());

    let mut fx = Fx::new("threads", "/nonexistent", Some(json!({"t4.details": true})));
    let f = fx.settle();
    let frames = shadowed(&f);
    assert_eq!(frames.len(), 1, "the details card: {frames:?}");
    let r = frames[0];
    assert_eq!(r.w, 280.0, "sized to the card's w(280)");
    assert!(r.h > 10.0 && r.h < 400.0, "as tall as its rows: {r:?}");
    assert!(r.x > W / 2.0, "on the right edge: {r:?}");
}

/// Board, Mission, Chat, Call, Code and Pasture say `titlebar: "none"` but no `traffic_lights`, and draw their
/// title where macOS puts the buttons: hidden until the pointer is over that spot. Threads and Pixel HQ place
/// them (`traffic_lights`), so they always show there.
#[test]
fn window_buttons_hide_unless_the_layout_places_them() {
    for name in ["board", "mission", "chat", "call", "code", "pasture"] {
        let mut fx = Fx::new(name, "/nonexistent", None);
        let f = fx.settle();
        assert_eq!(f.traffic_lights, Some((12.0, 16.0)), "{name}");
        assert!(f.traffic_lights_hidden, "{name}: hidden by default");
        let m = Mods::default();
        fx.e.input(Input::MouseMove {
            x: 30.0,
            y: 20.0,
            mods: m,
        });
        assert!(
            !fx.settle().traffic_lights_hidden,
            "{name}: hovering their spot shows them"
        );
        fx.e.input(Input::MouseMove {
            x: 400.0,
            y: 300.0,
            mods: m,
        });
        assert!(fx.settle().traffic_lights_hidden, "{name}: hidden again");
        fx.e.input(Input::MouseMove {
            x: -1.0,
            y: -1.0,
            mods: m,
        });
        assert!(
            fx.settle().traffic_lights_hidden,
            "{name}: pointer left the window"
        );
    }
    for (name, at) in [("threads", (18.0, 17.0)), ("pixel-hq", (12.0, 16.0))] {
        let mut fx = Fx::new(name, "/nonexistent", None);
        let f = fx.settle();
        assert_eq!(f.traffic_lights, Some(at), "{name}");
        assert!(
            !f.traffic_lights_hidden,
            "{name}: placed by the layout, always shown"
        );
    }
}

/// Code lists the active space's folder with `sh` and shows lines 145–260 of `public/css/site.css` read-only.
#[test]
fn code_explorer_and_css_view_read_the_space_folder() {
    let site = TempDir::new().unwrap();
    let css: String = (1..=300)
        .map(|i| format!(".rule-{i} {{ color: red; }}\n"))
        .collect();
    std::fs::create_dir_all(site.path().join("public/css")).unwrap();
    std::fs::create_dir_all(site.path().join("src/pages")).unwrap();
    std::fs::write(site.path().join("public/css/site.css"), css).unwrap();
    std::fs::write(site.path().join("src/pages/index.astro"), "---\n---\n").unwrap();
    std::fs::write(site.path().join("README.md"), "# site\n").unwrap();
    let mut fx = Fx::new("code", site.path().to_str().unwrap(), None);
    let f = fx.settle();
    let t = texts(&f);
    // whole names: a row sized to its text is not ellipsized by layout rounding (it showed `c…` for `css`)
    for name in [
        "public",
        "css",
        "site.css",
        "src",
        "pages",
        "index.astro",
        "README.md",
    ] {
        assert!(t.iter().any(|x| x == name), "explorer row {name}: {t:?}");
    }
    // the code view: lines 145.. of the file, numbered from 1, highlighted with the mod's `syntax` colors
    assert!(
        t.iter().any(|x| x == ".rule-145"),
        "the slice starts at line 145"
    );
    assert!(t.iter().any(|x| x == ".rule-150"), "and runs on");
    assert!(!t.iter().any(|x| x == ".rule-144"), "nothing before it");
    let colored = |s: &str| {
        f.items.iter().find_map(|i| match i {
            DisplayItem::Text {
                text, color, font, ..
            } if text == s => Some((*color, font.family.clone())),
            _ => None,
        })
    };
    let hex = |h: &str| mmux_herdr::Rgba::parse(h).unwrap();
    assert_eq!(
        colored(".rule-145"),
        Some((hex("#d7ba7d"), "JetBrains Mono".into())),
        "selector = syntax.type"
    );
    assert_eq!(
        colored("color").map(|c| c.0),
        Some(hex("#9cdcfe")),
        "property = syntax.constant"
    );
    for n in ["1", "2", "6"] {
        assert!(
            t.iter().any(|x| x == n),
            "line number {n}: the slice is numbered from 1"
        );
    }
    assert!(
        t.iter().any(|x| x.contains("1 needs you")),
        "the blocked agent counts: {t:?}"
    );
    assert!(fx.errors().is_empty(), "{:#?}", fx.errors());
    drop(fx.home);
}
