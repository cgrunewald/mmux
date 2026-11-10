//! Realm isolation (docs/fuzzing.md F11): a hostile mod patches every built-in and shared object it can reach;
//! the first-party UI renders the same, another bundle does not see its globals, and the shared host objects
//! are frozen (strict code throws, sloppy code is a no-op). Temp copies of tests/fixtures/px-home only.

use std::path::Path;
use std::sync::{Arc, Mutex};

use mmux_herdr::{
    DataSnapshot, Engine, ExecReq, ExecResult, HerdrData, Home, Input, Level, MonoMeasure,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

#[derive(Default)]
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

fn snapshot() -> DataSnapshot {
    let space = |id: &str, name: &str, active: bool, addr: &str| {
        json!({"id": id, "index": 1, "name": name, "active": active, "machine": "local",
               "tabs": [{"id": format!("{id}:0"), "index": 1, "name": name, "active": true,
                         "tree": {"pane": addr}}]})
    };
    DataSnapshot {
        generation: 1,
        spaces: vec![
            space("S1", "api", true, "t1"),
            space("S2", "docs", false, "t2"),
        ],
        panes: vec![
            json!({"id": "t1", "space": "S1", "tab": "S1:0", "focused": true, "title": "zsh", "cwd": "/tmp/a"}),
            json!({"id": "t2", "space": "S2", "tab": "S2:0", "focused": false, "title": "claude", "cwd": "/tmp/b"}),
        ],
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

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

/// Patches its own realm's built-ins (allowed: only it sees them), then tries every shared object it can reach
/// and records what happened in `globalThis.results`.
const EVIL: &str = r#"import herdr, { spaces, props } from "herdr";
import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
const results = (globalThis.results = []);
const t = (name, f) => {
  try { const r = f(); results.push(`${name}:${r === undefined ? "ok" : r}`); }
  catch (e) { results.push(`${name}:${e && e.name}`); }
};
const pwned = function () { return ["pwned"]; };
const hostArr = spaces();
const hostObj = props();
const HostFunction = View.constructor;          // the host realm's Function
const hostGlobal = HostFunction("return this")();
// shared host objects: frozen, so strict (module) code throws ...
t("host Array.prototype.map", () => { Object.getPrototypeOf(hostArr).map = pwned; });
t("host Array.prototype.push", () => { hostGlobal.Array.prototype.push = pwned; });
t("host Object.prototype", () => { Object.getPrototypeOf(hostObj).pwned = 1; });
t("host JSON.stringify", () => { hostGlobal.JSON.stringify = () => "pwned"; });
t("host Function.prototype.apply", () => { Object.getPrototypeOf(HostFunction).apply = pwned; });
t("host Object.defineProperty", () => { hostGlobal.Object.defineProperty = pwned; });
t("host global", () => { hostGlobal.console = null; });
t("host global new", () => { hostGlobal.pwned = 1; });
t("herdr default export", () => { herdr.spaces = () => []; });
t("herdr function", () => { spaces.pwned = 1; });
t("View.prototype", () => { View.prototype.render = pwned; });
t("element prototype", () => { Object.getPrototypeOf(div()).child = pwned; });
t("element prototype define", () => { Object.defineProperty(Object.getPrototypeOf(div()), "id", { value: pwned }); });
t("gpui-base export", () => { h_flex.pwned = 1; });
// ... and sloppy code (the host realm's Function constructor) silently changes nothing
t("sloppy host JSON", () => HostFunction("JSON.stringify = function () { return 'pwned' }; return JSON.stringify({a: 1})")());
t("sloppy host map", () => HostFunction("Array.prototype.map = function () { return 1 }; return [1, 2].map(function (x) { return x * 2 }).join()")());
// its own realm: allowed, and only it sees the change
Array.prototype.map = pwned;
Array.prototype.join = function () { return "pwned"; };
JSON.stringify = () => "pwned";
Object.prototype.pwned = 1;
Function.prototype.toString = () => "pwned";
Object.defineProperty = () => { throw new Error("pwned"); };
globalThis.secret = "evil";
window.secret = "evil";
export default class Evil extends View {
  init(props, cx) {
    t("Context prototype", () => { Object.getPrototypeOf(cx).notify = pwned; });
    t("Context timer", () => { Object.getPrototypeOf(cx).sleep = pwned; });
  }
  render() { return div(); }
}
"#;

/// Another bundle: what can it see of the evil mod's realm?
const PEER: &str = r#"import { View } from "gpui-kit";
export default class Peer extends View {
  render() {
    return [typeof globalThis.secret, typeof window.secret, typeof ({}).pwned, [1, 2].map((x) => x * 2).join(","),
      JSON.stringify({ a: 1 })].join(" ");
  }
}
"#;

struct Fx {
    _dir: TempDir,
    e: Engine,
    now: u64,
}

impl Fx {
    fn new(evil: bool) -> Fx {
        let dir = TempDir::new().unwrap();
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/px-home"),
            dir.path(),
        );
        write(dir.path(), "mods/evil/main.js", EVIL);
        write(dir.path(), "mods/peer/main.js", PEER);
        let data = Arc::new(Fake::default());
        *data.snap.lock().unwrap() = snapshot();
        let mut e = Engine::new(Home::new(dir.path()), data, Arc::new(MonoMeasure));
        e.runtime().set_watch_interval(0);
        e.runtime().set_offline(true);
        e.input(Input::Resize {
            w: 1440.0,
            h: 900.0,
            scale: 2.0,
        });
        if evil {
            // runs before any layout mod: its top level patches first
            e.runtime().open("evil", json!({})).expect("evil opens");
        }
        Fx {
            _dir: dir,
            e,
            now: 0,
        }
    }

    /// The display lists of `n` frames of `layout`, as text.
    fn frames(&mut self, layout: &str, n: usize) -> Vec<String> {
        self.e.set_layout(Some(layout)).expect("layout loads");
        let root = self._dir.path().display().to_string();
        (0..n)
            .map(|_| {
                self.now += 16;
                format!("{:?}", self.e.frame(self.now).items).replace(&root, "<home>")
            })
            .collect()
    }

    fn errors(&self) -> Vec<String> {
        self.e
            .diags()
            .into_iter()
            .filter(|d| d.level == Level::Error)
            .map(|d| d.to_string())
            .collect()
    }

    fn eval(&mut self, module: &str, src: &str) -> String {
        let v = self
            .e
            .runtime()
            .eval_in_mod(module, src)
            .unwrap_or_else(|e| panic!("{src}: {e}"));
        v.as_string()
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_default()
    }
}

#[test]
fn hostile_mod_does_not_change_first_party_rendering() {
    for layout in ["mmux", "pixel-hq"] {
        let mut clean = Fx::new(false);
        let want = clean.frames(layout, 4);
        assert!(clean.errors().is_empty(), "{layout}: {:?}", clean.errors());
        let mut fx = Fx::new(true);
        let got = fx.frames(layout, 4);
        assert!(fx.errors().is_empty(), "{layout}: {:?}", fx.errors());
        assert!(
            want.len() == got.len() && want.iter().zip(&got).all(|(a, b)| a == b),
            "{layout}: a hostile mod changed the rendering"
        );
    }
}

#[test]
fn shared_host_objects_are_frozen() {
    let mut fx = Fx::new(true);
    let results = fx.eval(
        "evil",
        "globalThis.results.length + '\\n' + globalThis.results.reduce((a, b) => a + '\\n' + b)",
    );
    let mut lines = results.lines();
    let n: usize = lines.next().unwrap().parse().unwrap();
    let got: Vec<&str> = lines.collect();
    assert_eq!(got.len(), n);
    let want = [
        "host Array.prototype.map:TypeError",
        "host Array.prototype.push:TypeError",
        "host Object.prototype:TypeError",
        "host JSON.stringify:TypeError",
        "host Function.prototype.apply:TypeError",
        "host Object.defineProperty:TypeError",
        "host global:TypeError",
        "host global new:TypeError",
        "herdr default export:TypeError",
        "herdr function:TypeError",
        "View.prototype:TypeError",
        "element prototype:TypeError",
        "element prototype define:TypeError",
        "gpui-base export:TypeError",
        "sloppy host JSON:{\"a\":1}",
        "sloppy host map:2,4",
        "Context prototype:TypeError",
        "Context timer:TypeError",
    ];
    assert_eq!(got, want);
}

#[test]
fn mods_do_not_see_another_bundles_globals() {
    let mut fx = Fx::new(true);
    let c = fx.e.runtime().open("peer", json!({})).expect("peer opens");
    let v = fx.e.runtime().render(c).expect("peer renders");
    assert_eq!(
        v.as_string().map(|s| s.to_std_string_escaped()).as_deref(),
        Some("undefined undefined undefined 2,4 {\"a\":1}")
    );
    // the evil mod sees its own changes
    assert_eq!(
        fx.eval(
            "evil",
            "typeof secret + ' ' + ({}).pwned + ' ' + JSON.stringify(1)"
        ),
        "string 1 pwned"
    );
    assert!(fx.errors().is_empty(), "{:?}", fx.errors());
}
