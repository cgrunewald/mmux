//! `mmux herdr check`'s real load, like `herdr-app check`: mods are loaded, `init()` runs (with `checking()`
//! true) and their views render over fake live data, headless.
//!
//! 1. The home is copied to a temp folder first (no `.state/`, no `shared.json`: shared state starts empty; no
//!    `.trash/`; every skin is checked, on or off), so
//!    nothing a mod writes during the check reaches the real home. The temp copy is removed afterwards.
//! 2. A fresh [`Engine`] (and Boa context) per layout, over its own copy, fed by [`CheckData`]: two spaces,
//!    three panes, one agent, an active window. `exec` and `hc` are never run (they answer exit 127), `run`
//!    commands are accepted and dropped. One layout's JS state never reaches the next (persona5 then board
//!    once died of a stack-limit panic on a shared context).
//! 3. Each layout asked for: `set_layout`, then [`FRAMES`] frames 16 ms apart (timers, async results and
//!    re-renders all run on that clock).
//! 4. Every mod asked for that no layout loaded is then opened once on its own (a single-block inline layout,
//!    `props {}`), all on one more engine, so a broken unused mod is caught too. A mod with only `link.js` (no
//!    `main.js`), or whose default export has no `render`, is loaded but not opened.
//! 5. A panic in a load is caught: an error diag `the check crashed: <message>` on the layout (or, after the
//!    batch of mods crashed and each was retried on its own engine, on the mod). Never an unwind out of here.
//! 6. The result: every diagnostic the engines noted (deduplicated, file:line relative to the home), plus the
//!    mods whose module failed to load.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::{DataSnapshot, Diag, Engine, ExecReq, ExecResult, HerdrData, Home, Input, TextMeasure};

/// Frames run per layout (and once for the standalone mods).
pub const FRAMES: u64 = 60;
/// Window size the check lays out at.
pub const WINDOW: (f32, f32) = (1440.0, 900.0);

/// What to load.
#[derive(Debug, Clone, Default)]
pub struct CheckPlan {
    /// Layouts to show (names in `layouts/`).
    pub layouts: Vec<String>,
    /// Mods to open on their own when no layout loaded them (names in `mods/`).
    pub mods: Vec<String>,
}

/// What the load found.
#[derive(Debug, Default)]
pub struct CheckReport {
    pub diags: Vec<Diag>,
    /// Mods whose module (or an import of it) failed to load.
    pub failed_mods: Vec<String>,
    /// Mods that were loaded (by a layout or on their own).
    pub loaded_mods: Vec<String>,
    /// Mods opened on their own (no layout loaded them).
    pub standalone: Vec<String>,
    pub frames: u64,
}

/// Fake live data for checks: two spaces (`check` with a shell and an agent side by side, `docs` with one shell),
/// three terminals, one working agent. `exec`/`hc` are never run.
pub struct CheckData {
    snap: DataSnapshot,
}

impl Default for CheckData {
    fn default() -> Self {
        CheckData {
            snap: check_snapshot(),
        }
    }
}

fn not_run() -> oneshot::Receiver<ExecResult> {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(ExecResult {
        code: 127,
        stdout: String::new(),
        stderr: "not run during mmux herdr check".into(),
    });
    rx
}

impl HerdrData for CheckData {
    fn snapshot(&self) -> DataSnapshot {
        self.snap.clone()
    }
    fn run(&self, _cmd: &str, _args: Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn exec(&self, _req: ExecReq) -> oneshot::Receiver<ExecResult> {
        not_run()
    }
    fn hc(&self, _args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        not_run()
    }
}

fn program(key: &str) -> Value {
    let shell = key == "shell";
    json!({"key": key, "name": if shell { "zsh" } else { "Claude Code" },
           "icon": if shell { "icons/shell.svg" } else { "icons/claude.svg" },
           "tint": shell, "tile": null, "color": null, "shell": shell, "agent": !shell})
}

/// `(space id, name, [(pane, address, program key)])`.
type SpaceDef = (
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str, &'static str)>,
);

/// The snapshot [`CheckData`] serves (shapes as the mmux bridge makes them; see CONTRACTS "The herdr module").
pub fn check_snapshot() -> DataSnapshot {
    let defs: [SpaceDef; 2] = [
        (
            "S1",
            "check",
            vec![("H/p1", "t1", "shell"), ("H/p2", "t2", "claude")],
        ),
        ("S2", "docs", vec![("H/p3", "t3", "shell")]),
    ];
    let (mut spaces, mut panes, mut terminals, mut agents) = (vec![], vec![], vec![], vec![]);
    let mut focused = None;
    for (i, (sid, name, ps)) in defs.iter().enumerate() {
        let on = i == 0;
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
        let status = if ps.iter().any(|p| p.2 != "shell") {
            "working"
        } else {
            "idle"
        };
        spaces.push(json!({
            "id": sid, "index": i + 1, "name": name, "named": true, "folder": "/tmp",
            "machine": null, "branch": "main", "active": on, "status": status, "workspace": "1",
            "tabs": [{"id": tab, "index": 1, "name": name, "named": false, "active": true, "status": status,
                      "panes": ps.len(), "zoomed": false, "settled": false, "settled_at": null,
                      "changed_at": null, "working_since": null,
                      "tree": {"root": root, "focused": ps[0].0, "zoomed": null}}]
        }));
        for (j, (p, addr, key)) in ps.iter().enumerate() {
            let is_focus = on && j == 0;
            let status = if *key == "shell" { "idle" } else { "working" };
            let labels = if *key == "shell" {
                json!({})
            } else {
                json!({"agent.context": "42", "agent.model": "Opus"})
            };
            panes.push(
                json!({"pane": p, "terminal": addr, "tab": tab, "title": format!("{key} {addr}"),
                "name": null, "cwd": "/tmp", "branch": "main", "status": status, "app": null,
                "program": program(key), "focused": is_focus, "zoomed": false, "movable": true,
                "scroll": null, "program_background": null}),
            );
            terminals.push(
                json!({"address": addr, "pane": p, "machine": null, "state": "running",
                "status": status, "labels": labels, "program": program(key), "selection": null}),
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
                    "agent": null, "cwd": "/tmp", "selection": null}),
                );
            }
        }
    }
    DataSnapshot {
        generation: 1,
        machines: vec![json!({"name": null, "layout": "ready"})],
        spaces,
        agents,
        panes,
        terminals,
        focused,
        // herdr-app's check has no window (`window()` is null) but also runs no timers or later async states;
        // this check runs both (60 frames), so mods see the window the app would give them (Pixel HQ's
        // company-spaces reads `window().active` from a poll)
        window: json!({"platform": "macos", "titlebar": "none", "buttons": false, "maximized": false,
                       "fullscreen": false, "active": true, "visible": true}),
        ..DataSnapshot::default()
    }
}

/// The mod's default export is a class with a `render` method (a mod with a view).
fn has_view(e: &mut Engine, m: &str) -> bool {
    let Some(class) = e.runtime().mod_default(m).and_then(|v| v.as_object()) else {
        return false;
    };
    let ctx = e.js();
    let Ok(proto) = class.get(boa_engine::js_string!("prototype"), ctx) else {
        return false;
    };
    proto.as_object().is_some_and(|p| {
        p.has_property(boa_engine::js_string!("render"), ctx)
            .unwrap_or(false)
    })
}

/// A temp folder removed on drop.
struct TempHome(PathBuf);
impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copies the home (minus state) into `to`. Symlinks are skipped (as `add`/`import` do).
fn copy_home(from: &Path, to: &Path, top: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let n = name.to_string_lossy();
        if n == ".git" || n == ".DS_Store" || (top && (n == ".state" || n == "shared.json" || n == crate::skins::TRASH)) {
            continue;
        }
        let ty = e.file_type()?;
        let dst = to.join(&name);
        if ty.is_dir() {
            copy_home(&e.path(), &dst, false)?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}

fn temp_home() -> std::io::Result<TempHome> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("mmux-herdr-check-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(TempHome(dir))
}

/// Loads `plan` from `home` (see module docs): each layout on a fresh engine, then the mods no layout loaded on
/// one more (each on its own if that one crashed). `extra_mods` are mod folders outside the home, copied into
/// the temp home's `mods/<folder name>` first (name them in `plan.mods` by that folder name).
///
/// A panic in a load becomes an error diag. While the check runs the process panic hook is silenced (a
/// crash is reported as a diag, not printed); it is restored afterwards.
pub fn load_check(
    home: &Home,
    extra_mods: &[PathBuf],
    plan: &CheckPlan,
    measure: Arc<dyn TextMeasure>,
) -> CheckReport {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let report = load_each(home, extra_mods, plan, measure);
    std::panic::set_hook(prev);
    report
}

/// [`load_once`], a panic as its message.
fn load_caught(
    home: &Home,
    extra_mods: &[PathBuf],
    plan: &CheckPlan,
    measure: &Arc<dyn TextMeasure>,
) -> Result<CheckReport, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        load_once(home, extra_mods, plan, measure.clone())
    }))
    .map_err(|e| {
        e.downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "panic".into())
    })
}

fn merge(all: &mut CheckReport, r: CheckReport) {
    for d in r.diags {
        if !all.diags.contains(&d) {
            all.diags.push(d);
        }
    }
    for (to, from) in [
        (&mut all.failed_mods, r.failed_mods),
        (&mut all.loaded_mods, r.loaded_mods),
        (&mut all.standalone, r.standalone),
    ] {
        for m in from {
            if !to.contains(&m) {
                to.push(m);
            }
        }
    }
    all.frames += r.frames;
}

fn crashed(all: &mut CheckReport, label: &str, msg: &str) {
    all.diags
        .push(Diag::error(label, format!("the check crashed: {msg}")));
}

fn load_each(
    home: &Home,
    extra_mods: &[PathBuf],
    plan: &CheckPlan,
    measure: Arc<dyn TextMeasure>,
) -> CheckReport {
    let mut all = CheckReport::default();
    for l in &plan.layouts {
        let p = CheckPlan {
            layouts: vec![l.clone()],
            mods: Vec::new(),
        };
        match load_caught(home, extra_mods, &p, &measure) {
            Ok(r) => merge(&mut all, r),
            Err(msg) => crashed(&mut all, &format!("layouts/{l}.json"), &msg),
        }
    }
    let rest: Vec<String> = plan
        .mods
        .iter()
        .filter(|m| !all.loaded_mods.contains(m))
        .cloned()
        .collect();
    if !rest.is_empty() {
        let p = CheckPlan {
            layouts: Vec::new(),
            mods: rest.clone(),
        };
        match load_caught(home, extra_mods, &p, &measure) {
            Ok(r) => merge(&mut all, r),
            Err(_) => {
                for m in rest {
                    let p = CheckPlan {
                        layouts: Vec::new(),
                        mods: vec![m.clone()],
                    };
                    match load_caught(home, extra_mods, &p, &measure) {
                        Ok(r) => merge(&mut all, r),
                        Err(msg) => crashed(&mut all, &format!("mods/{m}"), &msg),
                    }
                }
            }
        }
    }
    all.failed_mods.sort();
    all.loaded_mods.sort();
    all
}

/// One engine over one temp copy of the home: `plan`'s layouts in turn, then its mods no layout loaded.
fn load_once(
    home: &Home,
    extra_mods: &[PathBuf],
    plan: &CheckPlan,
    measure: Arc<dyn TextMeasure>,
) -> CheckReport {
    let mut report = CheckReport::default();
    let tmp = match temp_home() {
        Ok(t) => t,
        Err(e) => {
            report
                .diags
                .push(Diag::error("check", format!("temp folder: {e}")));
            return report;
        }
    };
    let copied = copy_home(home.root(), &tmp.0, true).and_then(|_| {
        for m in extra_mods {
            let name = m.file_name().unwrap_or_default();
            copy_home(m, &tmp.0.join("mods").join(name), false)?;
        }
        Ok(())
    });
    if let Err(e) = copied {
        report
            .diags
            .push(Diag::error("check", format!("copying the home: {e}")));
        return report;
    }
    let th = Home::new(&tmp.0);
    let mut e = Engine::new(th.clone(), Arc::new(CheckData::default()), measure);
    e.runtime().set_watch_interval(0);
    e.api().set_checking(true);
    e.input(Input::Resize {
        w: WINDOW.0,
        h: WINDOW.1,
        scale: 2.0,
    });
    let mut now = 1_000u64;
    let mut run_frames = |e: &mut Engine| {
        for _ in 0..FRAMES {
            now += 16;
            e.input(Input::Tick { now_ms: now });
            let _ = e.frame(now);
        }
    };
    for name in &plan.layouts {
        // errors are noted by the engine (collected below)
        if e.set_layout(Some(name)).is_ok() {
            run_frames(&mut e);
        }
    }
    let loaded: BTreeSet<String> = e.runtime().loaded_mods().into_iter().collect();
    let mut standalone = Vec::new();
    for m in &plan.mods {
        if loaded.contains(m) || !th.mod_dir(m).join("main.js").is_file() {
            continue;
        }
        // load errors are noted; a mod without a view (no `render`) is loaded only, like herdr-app's check
        if e.runtime().load_mod(m).is_ok() && has_view(&mut e, m) {
            standalone.push(m.clone());
        }
    }
    for m in &standalone {
        let tree = json!({"type": "block", "content": {"mod": m}});
        if e.set_layout_tree(&format!("check-{m}"), &tree).is_ok() {
            run_frames(&mut e);
        }
    }
    let _ = e.set_layout(None);
    let mut diags = e.diags();
    // what the runtime filed after the last frame (load errors of mods no layout opened)
    for d in e.runtime().take_diags() {
        if !diags.contains(&d) {
            diags.push(d);
        }
    }
    let mut loaded = e.runtime().loaded_mods();
    loaded.sort();
    for m in &loaded {
        if e.runtime().mod_default(m).is_none() {
            report.failed_mods.push(m.clone());
        }
    }
    report.loaded_mods = loaded;
    report.standalone = standalone;
    report.frames = e.frame_count();
    // paths into the temp copy print home-relative
    let mut roots = vec![format!("{}/", tmp.0.display())];
    if let Ok(c) = tmp.0.canonicalize() {
        roots.push(format!("{}/", c.display()));
    }
    let rel = |s: &str| {
        roots
            .iter()
            .fold(s.to_string(), |s, r| s.replace(r.as_str(), ""))
    };
    report.diags = diags
        .into_iter()
        .map(|mut d| {
            d.file = rel(&d.file);
            d.msg = rel(&d.msg);
            d
        })
        .collect();
    report
}
