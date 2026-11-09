//! h09: the `herdr` module. Every test uses a temp app home (MMUX_HERDR_HOME-style root, never ~/.config) and a
//! fake `HerdrData`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use boa_engine::{js_string, JsValue};
use mmux_herdr::api::commands::{self, AskKind, Tier, COMMANDS};
use mmux_herdr::api::herdr_mod::export_names;
use mmux_herdr::api::{HerdrApi, UiRequest};
use mmux_herdr::formats::keys::Action;
use mmux_herdr::js::Runtime;
use mmux_herdr::{DataSnapshot, Diag, Effect, ExecReq, ExecResult, HerdrData, Home};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

// ------------------------------------------------------------------------------------------- fixtures

#[derive(Default)]
struct Fake {
    snap: Mutex<DataSnapshot>,
    runs: Mutex<Vec<(String, Value)>>,
    execs: Mutex<Vec<ExecReq>>,
    hcs: Mutex<Vec<Vec<String>>>,
    /// Senders of calls left pending (kept alive so the receiver sees Empty, not Closed).
    parked: Mutex<Vec<oneshot::Sender<ExecResult>>>,
}

impl Fake {
    fn runs(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.runs.lock().unwrap())
    }
    fn bump(&self, f: impl FnOnce(&mut DataSnapshot)) {
        let mut s = self.snap.lock().unwrap();
        f(&mut s);
        s.generation += 1;
    }
}

impl HerdrData for Fake {
    fn snapshot(&self) -> DataSnapshot {
        self.snap.lock().unwrap().clone()
    }
    fn run(&self, cmd: &str, args: Value) -> Result<Value, String> {
        self.runs.lock().unwrap().push((cmd.to_string(), args));
        if cmd == "session move" {
            return Err("no such session".into());
        }
        Ok(Value::Null)
    }
    fn exec(&self, req: ExecReq) -> oneshot::Receiver<ExecResult> {
        self.execs.lock().unwrap().push(req.clone());
        let (tx, rx) = oneshot::channel();
        let ok = |stdout: String| ExecResult {
            code: 0,
            stdout,
            stderr: String::new(),
        };
        match req.command.as_str() {
            "slow" => self.parked.lock().unwrap().push(tx),
            "gone" => drop(tx),
            "big" => {
                let _ = tx.send(ok("x".repeat(9 * 1024 * 1024)));
            }
            "cat" => {
                let r = match std::fs::read_to_string(&req.args[0]) {
                    Ok(t) => ok(t),
                    Err(e) => ExecResult {
                        code: 1,
                        stdout: String::new(),
                        stderr: e.to_string(),
                    },
                };
                let _ = tx.send(r);
            }
            "/bin/sh" => {
                // knownAgents: pretend `claude` is installed, nothing else.
                let _ = tx.send(ok("claude\n".into()));
            }
            _ => {
                let _ = tx.send(ExecResult {
                    code: 3,
                    stdout: format!("ran {} {:?}", req.command, req.args),
                    stderr: "warn".into(),
                });
            }
        }
        rx
    }
    fn hc(&self, args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        self.hcs.lock().unwrap().push(args.clone());
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult {
            code: 0,
            stdout: format!("[{:?}]", args.join(" ")),
            stderr: String::new(),
        });
        rx
    }
}

fn program(key: &str) -> Value {
    json!({"key": key, "name": key, "icon": null, "tint": false, "tile": null, "color": null, "shell": false, "agent": true})
}

/// A snapshot in herdr.d.ts shapes (what h13's bridge produces).
fn fake_snapshot() -> DataSnapshot {
    let tab = json!({"id": "s1:t", "index": 1, "name": "1", "named": false, "active": true, "status": "working",
        "panes": 1, "zoomed": false, "settled": false, "settled_at": null, "changed_at": null, "working_since": 5});
    DataSnapshot {
        generation: 1,
        machines: vec![
            json!({"name": null, "layout": "ready"}),
            json!({"name": "box", "layout": "loading"}),
        ],
        spaces: vec![
            json!({"id": "s1", "index": 1, "name": "api", "named": true, "folder": "/src/api",
            "machine": null, "branch": "main", "active": true, "status": "working", "tabs": [tab], "workspace": "w"}),
        ],
        agents: vec![
            json!({"address": "t1", "pane": "p1", "space": "s1", "space_name": "api", "tab": "s1:t",
            "tab_index": 1, "tab_name": "1", "status": "working", "since": 10, "app": "claude-code",
            "program": program("claude"), "title": "claude", "pane_name": null, "seq": 3, "pinned": false, "focused": true}),
        ],
        panes: vec![
            json!({"pane": "p1", "terminal": "t1", "tab": "s1:t", "title": "claude", "name": "main pane", "cwd": "/src/api",
            "branch": "main", "status": "working", "app": "claude-code", "program": program("claude"), "focused": true,
            "zoomed": false, "movable": false, "scroll": null, "program_background": null}),
        ],
        terminals: vec![
            json!({"address": "t1", "state": "live", "name": null, "status": "working", "program": program("claude"),
            "parent": null, "machine": null, "labels": {"agent.model": "opus"}, "report": "working", "selection": null}),
        ],
        focused: Some(
            json!({"space": "s1", "tab": "s1:t", "pane": "p1", "terminal": "t1", "shown": null, "agent": null,
            "cwd": "/src/api", "selection": null}),
        ),
        keys: vec![],
        settings: serde_json::Map::from_iter([("zoom".to_string(), json!(1.25))]),
        window: json!({"platform": "macos", "titlebar": "none", "buttons": false, "maximized": false,
            "fullscreen": false, "active": true, "visible": true}),
        updates: Value::Null,
    }
}

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

struct Env {
    _home: TempDir,
    root: std::path::PathBuf,
    fake: Arc<Fake>,
    rt: Runtime,
    api: HerdrApi,
}

fn env() -> Env {
    env_with(|_| {})
}

fn env_with(files: impl FnOnce(&Path)) -> Env {
    let home = TempDir::new().unwrap();
    let root = home.path().to_path_buf();
    files(&root);
    let fake = Arc::new(Fake::default());
    *fake.snap.lock().unwrap() = fake_snapshot();
    let mut rt = Runtime::new(&Home::new(&root)).expect("runtime");
    rt.set_watch_interval(0);
    let view = rt.view_class();
    rt.register_native_module("gpui-kit", move |_| {
        Ok(vec![("View".to_string(), JsValue::from(view.clone()))])
    });
    let api = HerdrApi::install(&mut rt, Home::new(&root), fake.clone());
    Env {
        _home: home,
        root,
        fake,
        rt,
        api,
    }
}

impl Env {
    fn mod_src(&self, name: &str, src: &str) {
        write(&self.root, &format!("mods/{name}/main.js"), src);
    }
    fn render(&mut self, copy: u64) -> Value {
        let v = self
            .rt
            .render(copy)
            .unwrap_or_else(|d| panic!("render: {d}"));
        let s = v
            .as_string()
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_else(|| panic!("render returned {}", v.display()));
        serde_json::from_str(&s).unwrap_or_else(|e| panic!("bad json {s}: {e}"))
    }
    fn frame(&mut self, now: u64) {
        self.rt.tick(now);
        self.api.poll(&mut self.rt);
    }
    fn call(&mut self, copy: u64, method: &str, args: &[JsValue]) {
        let view = self.rt.view_object(copy).unwrap();
        let f = view.get(js_string!(method), self.rt.context()).unwrap();
        self.rt
            .call(copy, &f, &JsValue::from(view), args)
            .unwrap_or_else(|d| panic!("{method}: {d}"));
    }
    fn errors(&self) -> Vec<Diag> {
        self.rt
            .diags()
            .into_iter()
            .filter(|d| d.is_error())
            .collect()
    }
}

/// A mod whose render returns `JSON.stringify(globalThis.out)` and whose init runs `body` (async, gets `h`).
const HARNESS: &str = r#"import { View } from "gpui-kit";
import * as h from "herdr";
globalThis.out = {};
const out = globalThis.out;
export default class T extends View {
  init(props, cx) { cx.spawn(async (cx) => { try { await (BODY)(h, out, cx); } catch (e) { out.error = String(e && e.stack || e); } }); }
  render() { return JSON.stringify(out); }
}
"#;

fn harness(body: &str) -> String {
    HARNESS.replace("BODY", body)
}

fn keys_of(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {v}"))
        .keys()
        .cloned()
        .collect();
    k.sort();
    k
}

fn sorted(v: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = v.iter().map(|s| s.to_string()).collect();
    k.sort();
    k
}

// ------------------------------------------------------------------------------------------- exports

const P0: &[&str] = &[
    "agents",
    "appHome",
    "checking",
    "closeOverlay",
    "exec",
    "focused",
    "hc",
    "home",
    "keys",
    "knownAgents",
    "layout",
    "machines",
    "nextCommand",
    "notify",
    "openOverlay",
    "panes",
    "props",
    "readTextFile",
    "run",
    "setAgentOrder",
    "setBadge",
    "setShared",
    "settings",
    "shared",
    "spaces",
    "terminals",
    "theme",
    "updates",
    "watchFolder",
    "window",
    "writeTextFile",
];
const P1: &[&str] = &["layoutOptions", "layouts", "placement", "playSound"];
const P2: &[&str] = &[
    "commands",
    "fonts",
    "themes",
    "telemetry",
    "presentUpdateNotes",
    "feedbackPreview",
    "feedbackPasteImage",
    "feedbackPickImages",
    "feedbackAttachImages",
    "feedbackClearImages",
    "sendFeedback",
    "pickFiles",
    "pickFolder",
    "setWindowTitle",
    "terminalRows",
    "unavailableLayoutOptions",
];

#[test]
fn every_export_exists() {
    let names = export_names();
    assert_eq!(P0.len(), 31);
    for n in P0.iter().chain(P1).chain(P2) {
        assert!(names.contains(n), "missing export {n}");
    }
    assert_eq!(names.len(), P0.len() + P1.len() + P2.len(), "{names:?}");
}

#[test]
fn p0_exports_return_dts_shapes() {
    let mut e = env_with(|r| {
        write(
            r,
            "settings.json",
            r#"{ "font_size": 13, "layouts": { "pixel": { "compact": true, "detail": "nope" } } }"#,
        );
        write(
            r,
            "keys.json",
            r#"{ "global": { "cmd-t": "tab.new", "cmd-1": "space.select:1" }, "terminal": { "ctrl-a": "send:x" } }"#,
        );
        write(
            r,
            "programs.json",
            r#"{ "programs": { "claude": { "name": "Claude Code", "icon": "icons/claude.svg", "tint": true, "run": ["claude"] }, "codex": { "run": ["codex"] }, "nvim": { "name": "Neovim" } } }"#,
        );
        write(r, "layouts/main.json", "{}");
        write(r, "layouts/aaa.json", "{}");
        write(r, "layouts/pixel.json", "{}");
        write(r, "notes.txt", "hello");
    });
    e.api.set_theme_tokens(BTreeMap::from([
        ("foreground".to_string(), "#eeeeee".to_string()),
        ("chrome".to_string(), "#101010".to_string()),
    ]));
    let tree = json!({"theme": "ink", "terminal_padding": 6, "root": {"kind": "row"},
        "options": {"compact": {"kind": "switch", "label": "C", "default": false},
                    "detail": {"kind": "choice", "label": "D", "default": "short",
                               "choices": [{"value": "short", "label": "S"}, {"value": "full", "label": "F"}]},
                    "weird": {"kind": "slider", "label": "W", "default": 1}}});
    e.api.set_layout(Some("pixel".into()), tree.clone());
    let notes = e.root.join("notes.txt");
    e.mod_src(
        "probe",
        &harness(&format!(
            r#"async (h, out, cx) => {{
  const sync = {{}};
  for (const n of ["machines","spaces","agents","panes","terminals","focused","layout","layoutOptions","layouts",
                   "window","placement","theme","settings","keys","updates","props","home","appHome","checking"]) sync[n] = h[n]();
  sync.shared = h.shared("nothing") === undefined;
  sync.sharedLayout = h.shared("layout");
  sync.setShared = h.setShared("k", {{a: 1}});
  sync.setAgentOrder = h.setAgentOrder(["t1"]);
  sync.setBadge = h.setBadge("3");
  sync.notify = h.notify({{title: "hi", level: "info"}});
  sync.openOverlay = h.openOverlay({{mod: "menu", props: {{tab: "pane"}}, kind: "popup"}});
  sync.closeOverlay = h.closeOverlay(sync.openOverlay);
  sync.run = h.run("tab.next");
  sync.playSound = h.playSound("done");
  sync.commandsLen = h.commands().length;
  const w = h.watchFolder(h.appHome());
  sync.watchCancel = typeof w.cancel;
  w.cancel();
  sync.watchAfterCancel = await w;
  out.sync = sync;
  out.exec = await h.exec("echo", ["a", "b"], {{ cwd: "/tmp" }});
  out.hc = await h.hc(["ls", "--json"]);
  out.read = await h.readTextFile({notes:?});
  out.readMissing = await h.readTextFile({notes:?} + ".missing");
  out.write = await h.writeTextFile({notes:?} + ".new", "x", null);
  out.known = await h.knownAgents();
  out.pickFolder = await h.pickFolder();
  h.run("probe.ping");
  out.next = await h.nextCommand();
}}"#,
            notes = notes.to_string_lossy()
        )),
    );
    let c =
        e.rt.open("probe", json!({"pane": "p1", "terminal": "t1"}))
            .unwrap();
    for t in 1..5 {
        e.frame(t);
    }
    let out = e.render(c);
    assert!(out.get("error").is_none(), "{out:#}");
    assert!(e.errors().is_empty(), "{:?}", e.errors());
    let s = &out["sync"];

    // live data in d.ts shapes, straight from the snapshot
    assert_eq!(
        s["machines"][1],
        json!({"name": "box", "layout": "loading"})
    );
    assert_eq!(
        keys_of(&s["spaces"][0]),
        sorted(&[
            "id",
            "index",
            "name",
            "named",
            "folder",
            "machine",
            "branch",
            "active",
            "status",
            "tabs",
            "workspace"
        ])
    );
    assert_eq!(
        keys_of(&s["spaces"][0]["tabs"][0]),
        sorted(&[
            "id",
            "index",
            "name",
            "named",
            "active",
            "status",
            "panes",
            "zoomed",
            "settled",
            "settled_at",
            "changed_at",
            "working_since"
        ])
    );
    assert_eq!(s["agents"][0]["program"]["key"], "claude");
    assert_eq!(s["agents"][0]["address"], "t1");
    assert_eq!(s["panes"][0]["pane"], "p1");
    assert_eq!(s["terminals"][0]["labels"]["agent.model"], "opus");
    assert_eq!(s["focused"]["terminal"], "t1");
    assert_eq!(s["window"]["platform"], "macos");
    // updates: no host data → a never-updating build in the d.ts shape
    assert_eq!(
        keys_of(&s["updates"]),
        sorted(&["app", "notes", "core", "checked", "checks", "checking"])
    );
    assert_eq!(s["updates"]["app"]["updates"], false);
    // layout / options / layouts / settings / keys / theme
    assert_eq!(s["layout"], tree);
    assert_eq!(
        s["layoutOptions"],
        json!({"compact": true, "detail": "short"})
    );
    assert_eq!(s["layouts"], json!(["main", "aaa", "pixel"]));
    assert_eq!(s["settings"]["font_size"], 13);
    assert_eq!(
        s["settings"]["theme"], "ink",
        "layout look overrides settings.json"
    );
    assert_eq!(s["settings"]["terminal_padding"], 6);
    assert_eq!(s["settings"]["zoom"], 1.25, "live values from the snapshot");
    assert_eq!(s["settings"]["terminal_line_height"], 1);
    assert_eq!(
        s["keys"],
        json!([{"section": "global", "keys": "cmd-t", "action": "tab.new"},
               {"section": "global", "keys": "cmd-1", "action": "space.select:1"},
               {"section": "terminal", "keys": "ctrl-a", "action": "send:x"}])
    );
    assert_eq!(
        s["theme"],
        json!({"chrome": "#101010", "foreground": "#eeeeee"})
    );
    assert_eq!(s["placement"], Value::Null);
    // state
    assert_eq!(s["props"], json!({"pane": "p1", "terminal": "t1"}));
    assert_eq!(s["appHome"], e.root.to_string_lossy().as_ref());
    assert!(s["home"].as_str().is_some_and(|h| !h.is_empty()));
    assert_eq!(s["checking"], false);
    assert_eq!(s["shared"], true);
    assert_eq!(s["sharedLayout"], "pixel");
    for k in [
        "setShared",
        "setAgentOrder",
        "setBadge",
        "closeOverlay",
        "run",
        "playSound",
    ] {
        assert_eq!(s[k], Value::Null, "{k} returns null");
    }
    assert_eq!(e.api.agent_order(), vec!["t1"]);
    assert_eq!(s["commandsLen"], COMMANDS.len());
    // watchFolder: a promise with cancel(); cancel resolves []
    assert_eq!(s["watchCancel"], "function");
    assert_eq!(s["watchAfterCancel"], json!([]));
    assert_eq!(e.api.watch_count(), 0);
    // async
    assert_eq!(
        out["exec"],
        json!({"code": 3, "stdout": "ran echo [\"a\", \"b\"]", "stderr": "warn"})
    );
    let req = e.fake.execs.lock().unwrap()[0].clone();
    assert_eq!(req.cwd.as_deref(), Some("/tmp"));
    assert_eq!(req.timeout_ms, 30_000);
    assert_eq!(out["hc"]["code"], 0);
    assert_eq!(e.fake.hcs.lock().unwrap()[0], vec!["ls", "--json"]);
    assert_eq!(out["read"], "hello");
    assert_eq!(out["readMissing"], Value::Null);
    assert_eq!(out["write"], Value::Null);
    assert_eq!(
        std::fs::read_to_string(e.root.join("notes.txt.new")).unwrap(),
        "x"
    );
    assert_eq!(
        out["known"],
        json!([
            {"key": "claude", "name": "Claude Code", "icon": "icons/claude.svg", "tint": true, "tile": null, "color": null,
             "shell": false, "agent": true, "run": ["claude"], "installed": true},
            {"key": "codex", "name": "codex", "icon": null, "tint": false, "tile": null, "color": null,
             "shell": false, "agent": true, "run": ["codex"], "installed": false}
        ])
    );
    assert_eq!(out["pickFolder"], Value::Null);
    assert_eq!(out["next"], "ping");
    // host queues
    let ui = e.api.take_ui();
    assert!(
        matches!(&ui[0], UiRequest::Notify { id, note } if id == s["notify"].as_str().unwrap() && note["title"] == "hi")
    );
    assert!(matches!(&ui[1], UiRequest::OpenOverlay { id, spec, opener }
        if id == s["openOverlay"].as_str().unwrap() && spec["mod"] == "menu" && opener.as_deref() == Some("probe")));
    assert!(
        matches!(&ui[2], UiRequest::CloseOverlay { id } if id == s["openOverlay"].as_str().unwrap())
    );
    assert_eq!(
        e.api.take_effects(),
        vec![
            Effect::SetBadge(Some("3".into())),
            Effect::PlaySound("done".into())
        ]
    );
    assert!(e.fake.runs().contains(&("tab next".to_string(), json!({}))));
}

// ------------------------------------------------------------------------------------------- invalidation

const COUNTER: &str = r#"import { View } from "gpui-kit";
import { shared, setShared } from "herdr";
export default class C extends View {
  render() { globalThis.renders = (globalThis.renders ?? 0) + 1; return JSON.stringify({ v: shared("n") ?? null }); }
  bump() { setShared("n", (shared("n") ?? 0) + 1); setShared("n", shared("n") + 1); setShared("other", true); }
  same() { setShared("n", shared("n")); }
}
"#;

#[test]
fn set_shared_rerenders_every_copy_once() {
    let mut e = env();
    e.mod_src("ca", COUNTER);
    e.mod_src("cb", COUNTER);
    let copies = vec![
        e.rt.open("ca", json!({"i": 1})).unwrap(),
        e.rt.open("ca", json!({"i": 2})).unwrap(),
        e.rt.open("cb", Value::Null).unwrap(),
    ];
    e.frame(1);
    assert_eq!(e.rt.take_dirty(), copies, "new copies start dirty");
    for &c in &copies {
        e.render(c);
    }
    e.frame(2);
    assert!(e.rt.take_dirty().is_empty());

    // three setShared calls in one handler → each copy re-renders exactly once, next frame nothing.
    e.call(copies[0], "bump", &[]);
    e.frame(3);
    assert_eq!(e.rt.take_dirty(), copies);
    for &c in &copies {
        assert_eq!(e.render(c), json!({"v": 2}));
    }
    e.frame(4);
    assert!(e.rt.take_dirty().is_empty(), "coalesced: no second render");
    e.frame(5);
    assert!(e.rt.take_dirty().is_empty());

    // an unchanged value does not invalidate
    e.call(copies[1], "same", &[]);
    e.frame(6);
    assert!(e.rt.take_dirty().is_empty());

    // persisted atomically to <home>/shared.json, read back by a fresh runtime
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(e.root.join("shared.json")).unwrap())
            .unwrap();
    assert_eq!(saved, json!({"n": 2, "other": true}));
    let leftovers: Vec<_> = std::fs::read_dir(&e.root)
        .unwrap()
        .flatten()
        .filter(|d| d.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
    let mut e2 = env_with(|r| write(r, "shared.json", &saved.to_string()));
    e2.mod_src("ca", COUNTER);
    let c = e2.rt.open("ca", Value::Null).unwrap();
    assert_eq!(e2.render(c), json!({"v": 2}));
}

#[test]
fn data_generation_change_rerenders_once() {
    let mut e = env();
    e.mod_src("ca", COUNTER);
    let a = e.rt.open("ca", Value::Null).unwrap();
    let b = e.rt.open("ca", json!(1)).unwrap();
    e.frame(1);
    e.rt.take_dirty();
    // data_changed without a generation bump: nothing
    e.api.data_changed();
    e.frame(2);
    assert!(e.rt.take_dirty().is_empty());
    // two bumps before one frame: one render each
    e.fake.bump(|s| s.spaces.clear());
    e.api.data_changed();
    e.fake.bump(|s| s.agents.clear());
    e.api.data_changed();
    e.frame(3);
    assert_eq!(e.rt.take_dirty(), vec![a, b]);
    e.frame(4);
    assert!(e.rt.take_dirty().is_empty());
    // theme tokens and layout changes invalidate too (once)
    e.api
        .set_theme_tokens(BTreeMap::from([("dim".into(), "#777777".into())]));
    e.api.set_layout(Some("main".into()), json!({}));
    e.frame(5);
    assert_eq!(e.rt.take_dirty(), vec![a, b]);
    e.frame(6);
    assert!(e.rt.take_dirty().is_empty());
}

// ------------------------------------------------------------------------------------------- commands

/// Every table row: (herdr name, args) → expected dispatch.
enum Want {
    Mmux(&'static str, Value),
    Engine(Value),
    Ui(Value),
}

fn expected_rows() -> Vec<(&'static str, Value, Want)> {
    use Want::*;
    vec![
        (
            "space.new",
            json!({"name": "x", "machine": "box", "argv": ["claude"]}),
            Mmux(
                "session new",
                json!({"name": "x", "host": "box", "argv": ["claude"]}),
            ),
        ),
        (
            "space.close",
            json!({"id": "s1", "confirmed": true}),
            Mmux("session close", json!({"id": "s1", "confirmed": true})),
        ),
        (
            "space.rename",
            json!({"id": "s1", "name": "n"}),
            Mmux("session rename", json!({"id": "s1", "name": "n"})),
        ),
        (
            "space.move",
            json!({"id": "s1", "index": 2}),
            Mmux("session move", json!({"id": "s1", "index": 2})),
        ),
        (
            "space.select",
            json!({"index": 2}),
            Mmux("session select", json!({"index": 2})),
        ),
        ("space.next", json!({}), Mmux("session next", json!({}))),
        ("space.prev", json!({}), Mmux("session prev", json!({}))),
        (
            "tab.new",
            json!({"space": "s1", "mod": "files"}),
            Mmux("tab new", json!({"space": "s1", "mod": "files"})),
        ),
        (
            "tab.close",
            json!({"id": "s1:t"}),
            Mmux("tab close", json!({"id": "s1:t"})),
        ),
        (
            "tab.rename",
            json!({"name": ""}),
            Mmux("tab rename", json!({"name": ""})),
        ),
        (
            "tab.move",
            json!({"by": -1}),
            Mmux("tab move", json!({"by": -1})),
        ),
        (
            "tab.select",
            json!({"index": 1}),
            Mmux("tab select", json!({"index": 1})),
        ),
        ("tab.next", json!({}), Mmux("tab next", json!({}))),
        ("tab.prev", json!({}), Mmux("tab prev", json!({}))),
        (
            "tab.settle",
            json!({"id": "s1:t"}),
            Mmux("tab settle", json!({"id": "s1:t"})),
        ),
        (
            "pane.split",
            json!({"direction": "right"}),
            Mmux("split", json!({"direction": "right"})),
        ),
        (
            "pane.close",
            json!({"pane": "p1"}),
            Mmux("pane close", json!({"pane": "p1"})),
        ),
        ("pane.zoom", json!({}), Mmux("zoom", json!({}))),
        (
            "pane.rename",
            json!({"pane": "p1", "name": "w"}),
            Mmux("pane rename", json!({"pane": "p1", "name": "w"})),
        ),
        (
            "pane.focus",
            json!({"terminal": "t1"}),
            Mmux("focus pane", json!({"terminal": "t1"})),
        ),
        (
            "pane.go",
            json!({"direction": "left"}),
            Mmux("focus", json!({"direction": "left"})),
        ),
        (
            "pane.swap",
            json!({"direction": "up"}),
            Mmux("swap", json!({"direction": "up"})),
        ),
        (
            "terminal.right_click",
            json!({"to": "menu"}),
            Ui(json!({"to": "menu"})),
        ),
        (
            "terminal.pin",
            json!({"terminal": "t1", "pinned": true}),
            Mmux("pane pin", json!({"terminal": "t1", "pinned": true})),
        ),
        (
            "terminal.kill",
            json!({"terminal": "t1"}),
            Mmux("pane kill", json!({"terminal": "t1"})),
        ),
        (
            "terminal.peek",
            json!({"terminal": "t1"}),
            Ui(json!({"terminal": "t1"})),
        ),
        (
            "terminal.select_all",
            json!({}),
            Mmux("terminal select-all", json!({})),
        ),
        ("terminal.copy", json!({}), Mmux("terminal copy", json!({}))),
        (
            "terminal.paste",
            json!({}),
            Mmux("terminal paste", json!({})),
        ),
        (
            "terminal.paste_image",
            json!({}),
            Mmux("terminal paste-image", json!({})),
        ),
        (
            "terminal.search",
            json!({}),
            Mmux("terminal search", json!({})),
        ),
        (
            "agent.focus",
            json!({"terminal": "t1"}),
            Mmux("focus pane", json!({"terminal": "t1"})),
        ),
        ("agent.next", json!({}), Mmux("focus agent next", json!({}))),
        ("agent.prev", json!({}), Mmux("focus agent prev", json!({}))),
        (
            "layout.switch",
            json!({"name": "pixel"}),
            Mmux("herdr layout", json!({"name": "pixel"})),
        ),
        (
            "layout.set",
            json!({"layout": {"root": {}}}),
            Engine(json!({"layout": {"root": {}}})),
        ),
        (
            "layout.toggle",
            json!({"id": "side"}),
            Engine(json!({"id": "side"})),
        ),
        (
            "layout.show",
            json!({"id": "side"}),
            Engine(json!({"id": "side"})),
        ),
        (
            "layout.hide",
            json!({"id": "side"}),
            Engine(json!({"id": "side"})),
        ),
        (
            "layout.resize",
            json!({"id": "side", "px": 240}),
            Engine(json!({"id": "side", "px": 240})),
        ),
        (
            "layout.select",
            json!({"stack": "st", "child": "a"}),
            Engine(json!({"stack": "st", "child": "a"})),
        ),
        (
            "mod.open",
            json!({"name": "picker"}),
            Ui(json!({"name": "picker"})),
        ),
        ("overlay.close", json!({}), Ui(json!({}))),
        ("app.help", json!({}), Ui(json!({}))),
        ("app.palette", json!({}), Mmux("palette", json!({}))),
        (
            "app.settings",
            json!({"section": "look"}),
            Mmux("app settings", json!({"section": "look"})),
        ),
        (
            "app.theme",
            json!({"name": "ink"}),
            Mmux("herdr theme", json!({"name": "ink"})),
        ),
        ("app.zoom_in", json!({}), Mmux("app zoom-in", json!({}))),
        ("app.zoom_out", json!({}), Mmux("app zoom-out", json!({}))),
        (
            "app.zoom_reset",
            json!({}),
            Mmux("app zoom-reset", json!({})),
        ),
        ("app.quit", json!({}), Mmux("app quit", json!({}))),
        ("app.hide", json!({}), Mmux("app hide", json!({}))),
        (
            "app.hide_others",
            json!({}),
            Mmux("app hide-others", json!({})),
        ),
        ("window.close", json!({}), Mmux("window close", json!({}))),
        (
            "window.minimize",
            json!({}),
            Mmux("window minimize", json!({})),
        ),
        (
            "window.maximize",
            json!({}),
            Mmux("window maximize", json!({})),
        ),
    ]
}

#[test]
fn command_table_rows() {
    let rows = expected_rows();
    // the table is exactly INVENTORY §3b P0 (34) + P0-keys (19) + P1 (3), each with an expectation
    let count = |t: Tier| COMMANDS.iter().filter(|c| c.tier == t).count();
    assert_eq!(
        (count(Tier::P0), count(Tier::P0Keys), count(Tier::P1)),
        (34, 19, 3)
    );
    assert_eq!(rows.len(), COMMANDS.len());
    for c in COMMANDS {
        assert!(
            rows.iter().any(|(n, _, _)| *n == c.name),
            "row {} untested",
            c.name
        );
    }
    let e = env();
    for (name, args, want) in rows {
        e.api.run(name, &args);
        let (runs, engine, ui) = (e.fake.runs(), e.api.take_engine_commands(), e.api.take_ui());
        match want {
            Want::Mmux(cmd, a) => {
                assert_eq!(runs, vec![(cmd.to_string(), a)], "{name}");
                assert!(engine.is_empty() && ui.is_empty(), "{name}");
            }
            Want::Engine(a) => {
                assert_eq!(engine, vec![(name.to_string(), a)], "{name}");
                assert!(runs.is_empty() && ui.is_empty(), "{name}");
            }
            Want::Ui(a) => {
                assert_eq!(
                    ui,
                    vec![UiRequest::Command {
                        name: name.into(),
                        args: a
                    }],
                    "{name}"
                );
                assert!(runs.is_empty() && engine.is_empty(), "{name}");
            }
        }
    }
    // only the bridge's own failure ("session move") produced a diag
    let diags = e.api.take_diags();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].msg.contains("space.move: no such session"));
}

#[test]
fn commands_needing_input_and_mod_commands() {
    let e = env();
    // rename without a name → prompt with the current name; the prompt mod re-runs {...args, name}
    e.api.run("space.rename", &json!({}));
    e.api.run("pane.rename", &json!({"pane": "p1"}));
    e.api.run("space.close", &json!({"id": "s1"}));
    e.api.run("tab.close", &json!({}));
    let ui = e.api.take_ui();
    let asks: Vec<_> = ui
        .iter()
        .filter_map(|u| match u {
            UiRequest::Ask(a) => Some(a.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(asks.len(), 3);
    assert_eq!(asks[0].kind, AskKind::Prompt);
    assert_eq!(asks[0].mod_name, "prompt");
    assert_eq!(asks[0].props["value"], "api");
    assert_eq!(asks[0].props["title"], "rename space");
    assert_eq!(
        asks[0].props["command"],
        json!({"name": "space.rename", "args": {}})
    );
    assert_eq!(asks[1].props["value"], "main pane");
    assert_eq!(
        asks[1].props["command"],
        json!({"name": "pane.rename", "args": {"pane": "p1"}})
    );
    assert_eq!(asks[2].kind, AskKind::Confirm);
    assert_eq!(asks[2].mod_name, "confirm");
    assert_eq!(asks[2].props["title"], "Close space?");
    assert!(asks[2].props["detail"].as_str().unwrap().starts_with("api"));
    assert_eq!(
        asks[2].props["command"],
        json!({"name": "space.close", "args": {"id": "s1", "confirmed": true}})
    );
    assert_eq!(
        e.fake.runs(),
        vec![("tab close".to_string(), json!({}))],
        "tab.close does not ask"
    );
    // answering re-runs through the table
    let c = &asks[2].props["command"];
    e.api.run(c["name"].as_str().unwrap(), &c["args"]);
    assert_eq!(
        e.fake.runs(),
        vec![(
            "session close".to_string(),
            json!({"id": "s1", "confirmed": true})
        )]
    );

    // missing required arg → warning, nothing runs
    e.api.run("space.move", &json!({"id": "s1"}));
    assert!(e.fake.runs().is_empty());
    let d = e.api.take_diags();
    assert!(
        d[0].msg.contains("missing required argument `index`"),
        "{d:?}"
    );

    // unmapped (P2 / unknown) → one warning per name, null
    e.api.run("terminal.scroll", &json!({"lines": 3}));
    e.api.run("terminal.scroll", &json!({"lines": 3}));
    e.api.run("app.reset", &json!({}));
    let d = e.api.take_diags();
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(e.fake.runs().is_empty());

    // key actions: "name:arg" fills the first declared argument (numbers for numeric args)
    assert!(e
        .api
        .run_action(&Action::parse_str("pane.split:right").unwrap()));
    assert!(e
        .api
        .run_action(&Action::parse_str("space.select:3").unwrap()));
    assert!(!e.api.run_action(&Action::parse_str("send:ls").unwrap()));
    assert_eq!(
        e.fake.runs(),
        vec![
            ("split".to_string(), json!({"direction": "right"})),
            ("session select".to_string(), json!({"index": 3})),
        ]
    );
    // mod commands: "<mod>.<cmd>" classification
    assert_eq!(
        commands::mod_command("company-agents.update"),
        Some(("company-agents", "update"))
    );
    assert_eq!(commands::mod_command("tab.next"), None);
    assert_eq!(commands::mod_command("pane.nonexistent"), None);
}

const LISTENER: &str = r#"import { View } from "gpui-kit";
import { nextCommand, run } from "herdr";
globalThis.got = globalThis.got ?? [];
export default class L extends View {
  init(props, cx) { cx.spawn(async (cx) => { for (;;) { const c = await nextCommand(); globalThis.got.push(`${props.i}:${c}`); } }); }
  render() { return JSON.stringify(globalThis.got); }
  send(name) { run(name); }
}
"#;

#[test]
fn next_command_queue_and_delivery() {
    let mut e = env();
    e.mod_src("company", LISTENER);
    // before anyone listens: queued, newest 64 kept
    for i in 0..70 {
        e.api.deliver("company", &format!("c{i}"));
    }
    let a = e.rt.open("company", json!({"i": 1})).unwrap();
    e.frame(1);
    let got = e.render(a);
    let got = got.as_array().unwrap();
    assert_eq!(got.len(), 64);
    assert_eq!(got[0], "1:c6");
    assert_eq!(got[63], "1:c69");
    // a run("company.update") from a mod reaches the waiting copy (and a second copy of the same mod)
    let b = e.rt.open("company", json!({"i": 2})).unwrap();
    e.frame(2);
    e.call(a, "send", &[JsValue::from(js_string!("company.update"))]);
    e.frame(3);
    let got = e.render(a);
    let got: Vec<&str> = got
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(&got[64..], &["1:update", "2:update"]);
    let _ = b;
    assert!(e.errors().is_empty(), "{:?}", e.errors());
}

// ------------------------------------------------------------------------------------------- exec / files

#[test]
fn exec_timeout_and_cap() {
    let mut e = env();
    e.mod_src(
        "ex",
        &harness(
            r#"async (h, out, cx) => {
  h.exec("slow", [], { timeout: 1000 }).then(() => { out.slow = "resolved"; }, (err) => { out.slow = String(err.message); });
  h.exec("gone").then(() => { out.gone = "resolved"; }, (err) => { out.gone = String(err.message); });
  h.exec("slow", [], { timeout: 10000000 }).catch(() => {});
  const big = await h.exec("big");
  out.bigLen = big.stdout.length;
}"#,
        ),
    );
    let c = e.rt.open("ex", Value::Null).unwrap();
    e.frame(10);
    let out = e.render(c);
    assert_eq!(out["bigLen"], 8 * 1024 * 1024, "8 MiB cap");
    assert_eq!(out["gone"], "could not start (the bridge dropped the call)");
    assert!(out.get("slow").is_none(), "still running at 10 ms");
    let reqs = e.fake.execs.lock().unwrap().clone();
    assert_eq!(reqs[0].timeout_ms, 1000);
    assert_eq!(reqs[2].timeout_ms, 600_000, "timeout capped at 10 minutes");
    assert_eq!(reqs[3].timeout_ms, 30_000, "default 30 s");
    e.frame(999); // started at host time 0 (during open)
    assert!(e.render(c).get("slow").is_none());
    assert_eq!(e.api.pending_ops(), 2);
    e.frame(1000);
    assert_eq!(e.render(c)["slow"], "timed out after 1000 ms");
    // closing a copy drops its pending calls without settling them
    e.rt.close(c).unwrap();
    e.frame(700_000);
    assert_eq!(e.api.pending_ops(), 0);
}

#[test]
fn write_text_file_compare_and_swap() {
    let mut e = env();
    let f = e.root.join("sub/dir/state.json");
    let big = e.root.join("big.txt");
    std::fs::write(&big, "y".repeat(1024 * 1024 + 1)).unwrap();
    e.mod_src(
        "cas",
        &harness(&format!(
            r#"async (h, out) => {{
  const f = {f:?};
  const r = async (p) => {{ try {{ return ["ok", await p]; }} catch (err) {{ return ["err", String(err.message)]; }} }};
  out.create = await r(h.writeTextFile(f, "a", null));
  out.createAgain = await r(h.writeTextFile(f, "z", null));
  out.swap = await r(h.writeTextFile(f, "b", "a"));
  out.stale = await r(h.writeTextFile(f, "c", "a"));
  out.read = await h.readTextFile(f);
  out.big = await r(h.readTextFile({big:?}));
  out.remote = await h.readTextFile(f, {{ on: "box" }});
  out.remoteMissing = await h.readTextFile(f + ".nope", {{ on: "box" }});
}}"#,
            f = f.to_string_lossy(),
            big = big.to_string_lossy()
        )),
    );
    let c = e.rt.open("cas", Value::Null).unwrap();
    e.frame(1);
    e.frame(2);
    let out = e.render(c);
    assert_eq!(out["create"], json!(["ok", null]));
    assert_eq!(out["createAgain"][0], "err");
    assert!(out["createAgain"][1].as_str().unwrap().starts_with("stale"));
    assert_eq!(out["swap"], json!(["ok", null]));
    assert_eq!(out["stale"][0], "err");
    assert_eq!(out["read"], "b");
    assert_eq!(out["big"][0], "err");
    assert!(out["big"][1].as_str().unwrap().contains("1 MiB"));
    assert_eq!(out["remote"], "b");
    assert_eq!(out["remoteMissing"], Value::Null);
    let remote = e.fake.execs.lock().unwrap()[0].clone();
    assert_eq!(
        (remote.command.as_str(), remote.on.as_deref()),
        ("cat", Some("box"))
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "b");
    let tmp: Vec<_> = std::fs::read_dir(f.parent().unwrap())
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(tmp.len(), 1, "no temp files left: {tmp:?}");
}

#[test]
fn watch_folder_polls_mtimes() {
    let mut e = env();
    let dir = e.root.join("repo");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "1").unwrap();
    e.mod_src(
        "w",
        &harness(&format!(
            r#"async (h, out) => {{ out.batches = []; for (let i = 0; i < 2; i++) out.batches.push(await h.watchFolder({d:?})); }}"#,
            d = dir.to_string_lossy()
        )),
    );
    let c = e.rt.open("w", Value::Null).unwrap();
    e.frame(1);
    assert_eq!(e.api.watch_count(), 1);
    e.frame(400);
    assert_eq!(e.render(c)["batches"], json!([]));
    std::fs::write(dir.join("src/b.txt"), "new").unwrap();
    e.frame(450); // < 500 ms since the last poll: not yet
    assert_eq!(e.render(c)["batches"], json!([]));
    e.frame(1000);
    let b = dir.join("src/b.txt");
    let src = dir.join("src");
    assert_eq!(
        e.render(c)["batches"],
        json!([[src.to_string_lossy(), b.to_string_lossy()]])
    );
    // the second watch is armed; closing the copy releases it
    assert_eq!(e.api.watch_count(), 1);
    e.rt.close(c).unwrap();
    e.frame(1600);
    assert_eq!(e.api.watch_count(), 0);
}

#[test]
fn home_files_reload_live() {
    let mut e = env_with(|r| write(r, "settings.json", r#"{ "font_size": 12 }"#));
    e.mod_src(
        "s",
        r#"import { View } from "gpui-kit";
import { settings } from "herdr";
export default class S extends View { render() { return JSON.stringify(settings().font_size); } }
"#,
    );
    let c = e.rt.open("s", Value::Null).unwrap();
    e.frame(1);
    e.rt.take_dirty();
    assert_eq!(e.render(c), json!(12));
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&e.root, "settings.json", r#"{ "font_size": 15 }"#);
    e.frame(600);
    assert_eq!(
        e.rt.take_dirty(),
        vec![c],
        "settings.json change re-renders"
    );
    assert_eq!(e.render(c), json!(15));
}

/// Regression (found by `mmux herdr check` on Pixel HQ): with no font size in settings.json or the layout,
/// `settings().font_size` was undefined and the `changes` mod sized its rows from it (`text_size(undefined)`,
/// NaN row heights). It is the engine's default text size; a set value still wins.
#[test]
fn settings_font_sizes_default_when_unset() {
    let mut e = env();
    e.mod_src(
        "s",
        r#"import { View } from "gpui-kit";
import { settings } from "herdr";
export default class S extends View { render() { const s = settings(); return JSON.stringify([s.font_size, s.ui_font_size]); } }
"#,
    );
    let c = e.rt.open("s", Value::Null).unwrap();
    e.frame(1);
    assert_eq!(e.render(c), json!([13, 13]));
    let mut e = env_with(|r| write(r, "settings.json", r#"{ "font_size": 11 }"#));
    e.mod_src(
        "s",
        r#"import { View } from "gpui-kit";
import { settings } from "herdr";
export default class S extends View { render() { const s = settings(); return JSON.stringify([s.font_size, s.ui_font_size]); } }
"#,
    );
    let c = e.rt.open("s", Value::Null).unwrap();
    e.frame(1);
    assert_eq!(e.render(c), json!([11, 13]));
}

/// fu 4: two stores on one shared.json (two processes: the app and `mmux herdr use`, or two app windows).
/// `set` re-reads the file and merges only its own key, so neither clobbers the other's change; the write is
/// atomic (temp + rename, no temp left behind). Before: each store rewrote the file from its own memory.
#[test]
fn shared_store_set_merges_with_the_file() {
    use mmux_herdr::api::shared::SharedStore;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        "shared.json",
        &json!({"layout": "office", "keep": 1}).to_string(),
    );
    let mut a = SharedStore::load(root);
    let mut b = SharedStore::load(root);
    assert!(a.set("n", Some(json!(1))).unwrap());
    assert!(b.set("layout", Some(json!("board"))).unwrap());
    assert!(
        a.set("keep", None).unwrap(),
        "a removes a key b's write still had"
    );
    let read = || -> Value {
        serde_json::from_str(&std::fs::read_to_string(root.join("shared.json")).unwrap()).unwrap()
    };
    assert_eq!(read(), json!({"layout": "board", "n": 1}));
    // the store that wrote last sees the merged file
    assert_eq!(a.get("layout"), Some(&json!("board")));
    // an unchanged value (against the file, not a stale memory) writes nothing
    assert!(!b.set("n", Some(json!(1))).unwrap());
    assert_eq!(b.get("n"), Some(&json!(1)));
    // an outside edit between two sets survives
    write(
        root,
        "shared.json",
        &json!({"layout": "board", "n": 1, "outside": true}).to_string(),
    );
    assert!(b.set("m", Some(json!(2))).unwrap());
    assert_eq!(
        read(),
        json!({"layout": "board", "n": 1, "outside": true, "m": 2})
    );
    let leftovers: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter(|d| d.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
    // a file that is not a JSON object is replaced from memory (as before), not merged
    write(root, "shared.json", "not json");
    assert!(b.set("z", Some(json!(true))).unwrap());
    assert_eq!(read()["z"], json!(true));
}
