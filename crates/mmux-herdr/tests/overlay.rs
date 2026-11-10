//! h12: overlays, toasts, host prompt/confirm. A temp app home (never ~/.config) holds the vendored `prompt`,
//! `confirm` and `toast` mods plus small test mods; a fake `HerdrData` records commands. Every frame runs the
//! pipeline h13 uses: tick → api.poll → overlays.apply → overlays.tick → rerender → frame; input goes through
//! `Overlays::dispatch` with a full-window base layer whose handlers count clicks and moves.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mmux_herdr::api::{HerdrApi, UiRequest};
use mmux_herdr::events::{Events, Layer, Outcome};
use mmux_herdr::js::Runtime;
use mmux_herdr::kit::{self, element::take_root};
use mmux_herdr::overlay::{
    Kind, Overlays, MAX_TOASTS, TOAST_H, TOAST_INSET, TOAST_TIMEOUT_MS, TOAST_W,
};
use mmux_herdr::render::{Assets, RenderCx, RenderHost, Scene, TextDefaults};
use mmux_herdr::{
    DataSnapshot, DisplayItem, ExecReq, ExecResult, HerdrData, Home, Input, Mods, MonoMeasure,
    Rect, Rgba,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const W: f32 = 800.0;
const H: f32 = 600.0;
const WIN: Rect = Rect::new(0.0, 0.0, W, H);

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
        oneshot::channel().1
    }
    fn hc(&self, _args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        oneshot::channel().1
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn vendored(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("defaults/mods")
        .join(name)
}

const BASE: &str = r#"import { View, div } from "gpui-kit";
export default class Base extends View {
  init() { globalThis.log = []; globalThis.moves = 0; }
  render() {
    return div().id("base").size_full()
      .on_click(() => globalThis.log.push("base"))
      .on_mouse_move(() => { globalThis.moves += 1; });
  }
}
"#;

const PANEL: &str = r#"import { View, div } from "gpui-kit";
import { props } from "herdr";
export default class Panel extends View {
  render() {
    const p = props();
    return div().id("panel").size_full()
      .on_click(() => globalThis.log.push(`panel:${p.overlay}:${p.n ?? ""}`));
  }
}
"#;

const AUTO: &str = r#"import { View, div } from "gpui-kit";
export default class Auto extends View {
  render() { return div().id("auto").w_full().child(div().h(100)); }
}
"#;

const OPENER: &str = r#"import { View, div } from "gpui-kit";
import { openOverlay, notify } from "herdr";
export default class Opener extends View {
  init() { globalThis.opened = openOverlay({ mod: "panel", kind: "dialog", width: 300, height: 200, props: { n: 7 } }); }
  render() { return div(); }
}
"#;

fn tokens() -> BTreeMap<String, String> {
    [
        ("popover", "#202030"),
        ("foreground", "#eeeeee"),
        ("background", "#101010"),
        ("dim", "#888888"),
        ("muted", "#999999"),
        ("input", "#333333"),
        ("raised", "#303040"),
        ("solid", "#4070ff"),
        ("solid_foreground", "#ffffff"),
        ("accent", "#89b4fa"),
        ("hover", "#ffffff10"),
        ("border", "#ffffff14"),
        ("blocked", "#e8744f"),
        ("working", "#89b4fa"),
        ("done", "#8ec07c"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

struct Fx {
    _dir: TempDir,
    rt: Runtime,
    api: HerdrApi,
    data: Arc<Fake>,
    ov: Overlays,
    ev: Events,
    assets: Assets,
    text: TextDefaults,
    base_copy: u64,
    base: Scene,
    now: u64,
    items: Vec<DisplayItem>,
    rest: Vec<UiRequest>,
}

impl Fx {
    fn new() -> Fx {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        for m in ["prompt", "confirm", "toast"] {
            for f in ["main.js", "mod.json"] {
                let src = std::fs::read_to_string(vendored(m).join(f)).unwrap();
                write(&root, &format!("mods/{m}/{f}"), &src);
            }
        }
        write(&root, "mods/base/main.js", BASE);
        write(&root, "mods/panel/main.js", PANEL);
        write(&root, "mods/auto/main.js", AUTO);
        write(&root, "mods/opener/main.js", OPENER);
        write(
            &root,
            "mods/picker2/main.js",
            &PANEL.replace("class Panel", "class Picker2"),
        );
        write(
            &root,
            "mods/picker2/mod.json",
            r#"{ "place": "none", "overlay": { "kind": "popup", "at": "top", "offset": 40, "width": 640, "height": 0.8 } }"#,
        );
        write(
            &root,
            "mods/bare/main.js",
            &PANEL.replace("class Panel", "class Bare"),
        );
        write(
            &root,
            "mods/bare/mod.json",
            r#"{ "place": "none", "overlay": { "frame": "none", "width": 200, "height": 100 } }"#,
        );
        write(
            &root,
            "mods/pinned/main.js",
            &PANEL.replace("class Panel", "class Pinned"),
        );
        write(
            &root,
            "mods/pinned/mod.json",
            r#"{ "place": "none", "overlay": { "kind": "dialog", "width": 200, "height": 100, "at": { "x": 30, "y": 40 } } }"#,
        );
        // the test mods share `globalThis.log`: one bundle, so one realm (js/realms.rs)
        write(
            &root,
            ".state/approvals.json",
            r#"{ "version": 1, "bundles": { "test": { "status": "approved", "mods": {
                "base": "", "panel": "", "auto": "", "opener": "", "picker2": "", "bare": "", "pinned": "" } } } }"#,
        );
        let home = Home::new(&root);
        let mut rt = Runtime::new(&home).expect("runtime builds");
        rt.set_watch_interval(0);
        kit::register(&mut rt).expect("kit registers");
        let data = Arc::new(Fake::default());
        *data.snap.lock().unwrap() = DataSnapshot {
            generation: 1,
            spaces: vec![
                json!({"id": "s1", "index": 1, "name": "api", "active": true, "tabs": []}),
            ],
            ..DataSnapshot::default()
        };
        let api = HerdrApi::install(&mut rt, home.clone(), data.clone());
        api.set_theme_tokens(tokens());
        let base_copy = rt.open("base", json!({})).expect("base opens");
        let mut ov = Overlays::new(home.clone());
        ov.set_window(W, H);
        let mut fx = Fx {
            assets: Assets::new(&root),
            _dir: dir,
            rt,
            api,
            data,
            ov,
            ev: Events::new(),
            text: TextDefaults {
                color: Rgba(200, 200, 200, 255),
                size: 10.0,
                family: "Mono".into(),
            },
            base_copy,
            base: Scene::new(mmux_herdr::kit::element::Element::text(String::new(), 0)),
            now: 0,
            items: Vec::new(),
            rest: Vec::new(),
        };
        fx.step(0);
        fx
    }

    /// One host frame at `now`.
    fn step(&mut self, now: u64) {
        self.now = now;
        self.rt.tick(now);
        self.api.poll(&mut self.rt);
        let ui = self.api.take_ui();
        let rest = self.ov.apply(&mut self.rt, ui, self.ev.pointer(), now);
        self.rest.extend(rest);
        self.ov.tick(&mut self.rt, now);
        let dirty = self.rt.take_dirty();
        if dirty.contains(&self.base_copy) {
            let v = self.rt.render(self.base_copy).expect("base renders");
            let el = take_root(&v, self.base_copy, self.rt.context()).unwrap();
            self.base.replace(el);
        }
        self.ov.rerender(&mut self.rt, &dirty);
        let mut out = Vec::new();
        let mut cx = RenderCx {
            measure: &MonoMeasure,
            assets: &mut self.assets,
            ui: &mut self.ev.ui,
            host: &mut self.rt as &mut dyn RenderHost,
            text: &self.text,
            now_ms: now,
        };
        self.base.frame(WIN, &mut cx, &mut out);
        self.ov.frame(&mut cx, &mut out);
        self.items = out;
        let d = self.ov.take_diags();
        assert!(d.is_empty(), "overlay diags: {d:?}");
        let d = self.rt.take_diags();
        assert!(d.is_empty(), "js diags: {d:?}");
    }

    fn input(&mut self, i: Input) -> Outcome {
        let out = self.ov.dispatch(
            &mut self.ev,
            &mut self.rt,
            vec![Layer::new(&mut self.base)],
            &[],
            &i,
        );
        self.step(self.now);
        out
    }

    fn click(&mut self, x: f32, y: f32) {
        self.input(Input::MouseDown {
            x,
            y,
            button: 0,
            clicks: 1,
            mods: Mods::default(),
        });
        self.input(Input::MouseUp {
            x,
            y,
            button: 0,
            mods: Mods::default(),
        });
    }

    fn key(&mut self, key: &str, chars: Option<&str>) -> Outcome {
        self.input(Input::Key {
            key: key.into(),
            chars: chars.map(str::to_string),
            mods: Mods::default(),
            held: false,
        })
    }

    fn open(&mut self, id: &str, spec: Value) {
        self.api_push(UiRequest::OpenOverlay {
            id: id.into(),
            spec,
            opener: Some("test".into()),
        });
    }

    fn api_push(&mut self, r: UiRequest) {
        let rest = self
            .ov
            .apply(&mut self.rt, vec![r], self.ev.pointer(), self.now);
        self.rest.extend(rest);
        self.step(self.now);
    }

    fn js(&mut self, code: &str) -> Value {
        let v = self
            .rt
            .eval_in_mod("base", code)
            .unwrap_or_else(|e| panic!("{code}: {e}"));
        v.to_json(self.rt.context()).unwrap().unwrap_or(Value::Null)
    }

    /// Drains `globalThis.log`.
    fn log(&mut self) -> Vec<String> {
        let v = self.js("(() => { const l = globalThis.log; globalThis.log = []; return l; })()");
        serde_json::from_value(v).unwrap()
    }

    fn rect(&self, id: &str) -> Rect {
        self.ov
            .get(id)
            .unwrap_or_else(|| panic!("{id} not open"))
            .rect
    }

    fn ids(&self) -> Vec<String> {
        self.ov.list().iter().map(|o| o.id.clone()).collect()
    }

    fn backdrops(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Rect { rect, shadow: None, border: None, .. } if *rect == WIN))
            .count()
    }

    fn frame_at(&self, r: Rect) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i, DisplayItem::Rect { rect, border: Some(_), .. } if *rect == r))
    }
}

// ------------------------------------------------------------------------------------------- geometry

#[test]
fn geometry_of_each_kind() {
    let mut fx = Fx::new();
    fx.input(Input::MouseMove {
        x: 700.0,
        y: 500.0,
        mods: Mods::default(),
    });

    // dialog: centered, dims the window, host frame
    fx.open(
        "d",
        json!({"mod": "panel", "kind": "dialog", "width": 400, "height": 300}),
    );
    assert_eq!(fx.rect("d"), Rect::new(200.0, 150.0, 400.0, 300.0));
    assert_eq!(fx.backdrops(), 1);
    assert!(fx.frame_at(fx.rect("d")));
    fx.api_push(UiRequest::CloseOverlay { id: "d".into() });
    assert!(fx.ov.is_empty());
    assert_eq!(fx.backdrops(), 0);

    // sizes ≤ 1 are shares of the window; default kind = dialog
    fx.open("s", json!({"mod": "panel", "width": 0.5, "height": 0.25}));
    assert_eq!(fx.ov.get("s").unwrap().kind, Kind::Dialog);
    assert_eq!(fx.rect("s"), Rect::new(200.0, 225.0, 400.0, 150.0));
    fx.api_push(UiRequest::CloseOverlay { id: "s".into() });

    // popup at the pointer (default), kept inside the window; no backdrop
    fx.open(
        "p",
        json!({"mod": "panel", "kind": "popup", "width": 200, "height": 100}),
    );
    assert_eq!(fx.rect("p"), Rect::new(592.0, 492.0, 200.0, 100.0));
    assert_eq!(fx.backdrops(), 0);
    fx.api_push(UiRequest::CloseOverlay { id: "p".into() });

    // popup at {x, y}
    fx.open("q", json!({"mod": "panel", "kind": "popup", "width": 200, "height": 100, "at": {"x": 50, "y": 60}}));
    assert_eq!(fx.rect("q"), Rect::new(50.0, 60.0, 200.0, 100.0));
    fx.api_push(UiRequest::CloseOverlay { id: "q".into() });

    // mod.json overlay defaults: popup at top + offset, share height
    fx.open("k", json!({"mod": "picker2"}));
    let k = fx.ov.get("k").unwrap();
    assert_eq!(k.kind, Kind::Popup);
    assert_eq!(k.rect, Rect::new(80.0, 40.0, 640.0, 480.0));
    fx.api_push(UiRequest::CloseOverlay { id: "k".into() });

    // frame "none" from mod.json: no host frame, still clipped to its rect
    fx.open("b", json!({"mod": "bare"}));
    let r = fx.rect("b");
    assert_eq!(r, Rect::new(300.0, 250.0, 200.0, 100.0));
    assert!(!fx.frame_at(r));
    assert!(fx
        .items
        .iter()
        .any(|i| matches!(i, DisplayItem::PushClip { rect, .. } if *rect == r)));
    fx.api_push(UiRequest::CloseOverlay { id: "b".into() });

    // spec frame "none" on a framed mod
    fx.open(
        "n",
        json!({"mod": "panel", "frame": "none", "width": 100, "height": 100}),
    );
    assert!(!fx.frame_at(fx.rect("n")));
    fx.api_push(UiRequest::CloseOverlay { id: "n".into() });

    // no height: as tall as the content
    fx.open("a", json!({"mod": "auto", "width": 300}));
    assert_eq!(fx.rect("a"), Rect::new(250.0, 250.0, 300.0, 100.0));
    fx.api_push(UiRequest::CloseOverlay { id: "a".into() });

    // window: rendered like a dialog for now, but no backdrop
    fx.open(
        "w",
        json!({"mod": "panel", "kind": "window", "width": 300, "height": 200}),
    );
    assert_eq!(fx.rect("w"), Rect::new(250.0, 200.0, 300.0, 200.0));
    assert_eq!(fx.backdrops(), 0);

    // too big for the window: clamped inside it
    fx.open(
        "big",
        json!({"mod": "panel", "width": 2000, "height": 2000}),
    );
    assert_eq!(fx.rect("big"), Rect::new(8.0, 8.0, 784.0, 584.0));

    // z order: windows under dialogs
    assert_eq!(fx.ids(), vec!["w", "big"]);
}

// ------------------------------------------------------------------------------------------- input

#[test]
fn dialogs_block_input_below() {
    let mut fx = Fx::new();
    fx.click(10.0, 10.0);
    assert_eq!(fx.log(), vec!["base"]);

    // a mod's openOverlay goes through the herdr module's queue
    let c = fx.rt.open("opener", json!({})).unwrap();
    fx.step(1);
    let id = fx.js("globalThis.opened").as_str().unwrap().to_string();
    assert_eq!(fx.rect(&id), Rect::new(250.0, 200.0, 300.0, 200.0));

    // clicks inside reach the dialog (props carry the overlay id)
    fx.click(400.0, 300.0);
    assert_eq!(fx.log(), vec![format!("panel:{id}:7")]);

    // moves and scrolls below a dialog don't reach the layout
    let moves = fx.js("globalThis.moves");
    fx.input(Input::MouseMove {
        x: 20.0,
        y: 20.0,
        mods: Mods::default(),
    });
    assert_eq!(
        fx.js("globalThis.moves"),
        moves,
        "move reached the layout under a dialog"
    );

    // a click beside a (non-modal) dialog closes it and is used up
    fx.click(10.0, 10.0);
    assert!(fx.log().is_empty(), "click went through a dialog");
    assert!(fx.ov.get(&id).is_none());
    fx.rt.close(c).unwrap();

    // modal: a click beside doesn't close it, and still doesn't go through
    fx.open(
        "m",
        json!({"mod": "panel", "modal": true, "width": 300, "height": 200}),
    );
    fx.click(10.0, 10.0);
    assert!(fx.log().is_empty());
    assert!(fx.ov.get("m").is_some());
    let moves = fx.js("globalThis.moves");
    fx.input(Input::MouseMove {
        x: 30.0,
        y: 30.0,
        mods: Mods::default(),
    });
    assert_eq!(fx.js("globalThis.moves"), moves);
    // Esc still closes it (the panel has no key handler: the host closes it)
    let out = fx.key("escape", None);
    assert!(out.handled);
    assert!(fx.ov.is_empty());

    // windows don't block: the layout gets the click, the window stays
    fx.open(
        "w",
        json!({"mod": "panel", "kind": "window", "width": 300, "height": 200}),
    );
    fx.click(10.0, 10.0);
    assert_eq!(fx.log(), vec!["base"]);
    assert!(fx.ov.get("w").is_some());
    // Esc doesn't close windows
    fx.key("escape", None);
    assert!(fx.ov.get("w").is_some());
}

#[test]
fn popup_closes_on_outside_click() {
    let mut fx = Fx::new();
    fx.open("a", json!({"mod": "panel", "kind": "popup", "width": 300, "height": 300, "at": {"x": 100, "y": 100}}));
    fx.open("b", json!({"mod": "panel", "kind": "popup", "width": 100, "height": 100, "at": {"x": 150, "y": 150}, "props": {"n": 2}}));
    // inside the top one: it gets the click, both stay
    fx.click(160.0, 160.0);
    assert_eq!(fx.log(), vec!["panel:b:2"]);
    assert_eq!(fx.ids(), vec!["a", "b"]);
    // inside the lower one only: the upper closes, the lower gets the click
    fx.click(120.0, 120.0);
    assert_eq!(fx.ids(), vec!["a"]);
    assert_eq!(fx.log(), vec!["panel:a:"]);
    // beside every popup: all close, the press is used up
    fx.click(600.0, 500.0);
    assert!(fx.ov.is_empty());
    assert!(
        fx.log().is_empty(),
        "the dismissing click reached the layout"
    );
    // and the next click reaches the layout again
    fx.click(600.0, 500.0);
    assert_eq!(fx.log(), vec!["base"]);
}

#[test]
fn key_reuses_and_keep() {
    let mut fx = Fx::new();
    let spec = |n: u32, at: bool| {
        let mut s = json!({"mod": "panel", "kind": "window", "key": "w", "width": 200, "height": 100, "props": {"n": n}});
        if at {
            s["at"] = json!({"x": 10, "y": 20});
        }
        s
    };
    fx.open("o1", spec(1, true));
    let c1 = fx.ov.get("o1").unwrap().copy;
    assert_eq!(fx.rect("o1"), Rect::new(10.0, 20.0, 200.0, 100.0));
    // same key again: replaces the open one, in its place; both ids answer to it
    fx.open("o2", spec(2, false));
    assert_eq!(fx.ov.len(), 1);
    let o = fx.ov.get("o2").unwrap();
    assert_ne!(o.copy, c1);
    assert_eq!(o.rect, Rect::new(10.0, 20.0, 200.0, 100.0));
    assert!(!fx.rt.copies().contains(&c1), "replaced copy still alive");
    assert!(fx.ov.get("o1").is_some());
    fx.click(50.0, 50.0);
    assert_eq!(fx.log(), vec!["panel:o1:2"]);
    // closing by the newer id closes it; the spot is remembered for the key
    fx.api_push(UiRequest::CloseOverlay { id: "o2".into() });
    assert!(fx.ov.is_empty());
    fx.open("o3", spec(3, false));
    assert_eq!(fx.rect("o3"), Rect::new(10.0, 20.0, 200.0, 100.0));
    // keep: listed for the next start until closed
    assert!(fx.ov.kept().is_empty());
    let mut k = spec(4, false);
    k["keep"] = json!(true);
    fx.open("o4", k.clone());
    assert_eq!(fx.ov.kept(), vec![k]);
    fx.api_push(UiRequest::CloseOverlay { id: "o4".into() });
    assert!(fx.ov.kept().is_empty());
}

// ------------------------------------------------------------------------------------------- toasts

fn notify(fx: &mut Fx, id: &str, note: Value) {
    fx.api_push(UiRequest::Notify {
        id: id.into(),
        note,
    });
}

#[test]
fn toasts_time_out_stack_and_run_their_action() {
    let mut fx = Fx::new();
    fx.step(1000);
    notify(&mut fx, "n1", json!({"title": "one"}));
    fx.step(2000);
    notify(
        &mut fx,
        "n2",
        json!({"title": "two", "level": "error", "timeout": 2000}),
    );
    notify(
        &mut fx,
        "n3",
        json!({"title": "three", "timeout": 0,
        "action": {"name": "space.new", "args": {"name": "from-toast"}}}),
    );
    assert_eq!(fx.ov.get("n1").unwrap().kind, Kind::Toast);

    // stacked bottom-right, newest lowest; no backdrop
    let x = W - TOAST_INSET - TOAST_W;
    assert_eq!(
        fx.rect("n3"),
        Rect::new(x, H - TOAST_INSET - TOAST_H, TOAST_W, TOAST_H)
    );
    assert_eq!(
        fx.rect("n2"),
        Rect::new(x, H - TOAST_INSET - 2.0 * TOAST_H - 8.0, TOAST_W, TOAST_H)
    );
    assert_eq!(
        fx.rect("n1"),
        Rect::new(x, H - TOAST_INSET - 3.0 * TOAST_H - 16.0, TOAST_W, TOAST_H)
    );
    assert_eq!(fx.backdrops(), 0);
    // the toast mod drew the titles
    let texts: Vec<&str> = fx
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    for t in ["one", "two", "three"] {
        assert!(texts.contains(&t), "{t} not drawn: {texts:?}");
    }
    // props carry the resolved timeout and the overlay id
    let c1 = fx.ov.get("n1").unwrap().copy;
    let props = fx
        .rt
        .host_call(c1, false, |ctx, _| {
            Ok(mmux_herdr::js::runtime::copy_props(ctx, c1))
        })
        .unwrap()
        .unwrap();
    assert_eq!(props["timeout"], json!(TOAST_TIMEOUT_MS));
    assert_eq!(props["overlay"], json!("n1"));

    // the host closes each after its timeout (n2: 2000 + 2000)
    assert_eq!(fx.ov.next_wake_ms(2000), Some(2000));
    fx.step(3999);
    assert_eq!(fx.ids(), vec!["n1", "n2", "n3"]);
    fx.step(4000);
    assert_eq!(fx.ids(), vec!["n1", "n3"]);
    // the stack closes up
    assert_eq!(
        fx.rect("n1"),
        Rect::new(x, H - TOAST_INSET - 2.0 * TOAST_H - 8.0, TOAST_W, TOAST_H)
    );
    fx.step(1000 + TOAST_TIMEOUT_MS);
    assert_eq!(fx.ids(), vec!["n3"]);
    // timeout 0: stays until clicked
    fx.step(1_000_000);
    assert_eq!(fx.ids(), vec!["n3"]);
    assert_eq!(fx.ov.next_wake_ms(1_000_000), None);

    // toasts don't block the layout
    fx.click(10.0, 10.0);
    assert_eq!(fx.log(), vec!["base"]);

    // click: the toast mod runs its action and closes itself
    let r = fx.rect("n3");
    fx.click(r.x + 20.0, r.y + 20.0);
    assert_eq!(
        fx.data.runs(),
        vec![("session new".to_string(), json!({"name": "from-toast"}))]
    );
    assert!(fx.ov.is_empty());

    // at most MAX_TOASTS: the oldest go
    for i in 0..MAX_TOASTS + 2 {
        notify(&mut fx, &format!("m{i}"), json!({"title": format!("m{i}")}));
    }
    assert_eq!(fx.ids(), vec!["m2", "m3", "m4", "m5"]);
}

#[test]
fn layout_toast_mod_and_fallback() {
    let mut fx = Fx::new();
    let root = fx.rt.home();
    write(
        &root,
        "mods/my-toast/main.js",
        &PANEL.replace("class Panel", "class MyToast"),
    );
    fx.ov.set_toast_mod(Some("my-toast".into()));
    notify(&mut fx, "t1", json!({"title": "x"}));
    assert_eq!(fx.ov.get("t1").unwrap().mod_name, "my-toast");
    fx.ov.set_toast_mod(Some("nope".into()));
    let ui = vec![UiRequest::Notify {
        id: "t2".into(),
        note: json!({"title": "y"}),
    }];
    fx.ov.apply(&mut fx.rt, ui, None, 0);
    assert_eq!(fx.ov.get("t2").unwrap().mod_name, "toast");
    let d = fx.ov.take_diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].msg.contains("nope"));
}

// ------------------------------------------------------------------------------------------- prompt / confirm

#[test]
fn prompt_fills_a_missing_name_then_runs_the_command() {
    let mut fx = Fx::new();
    // a key (or a mod's run) without a name asks the person
    fx.api.run("space.rename", &json!({"id": "s1"}));
    fx.step(10);
    assert!(fx.data.runs().is_empty());
    let o = fx.ov.top_dismissable().expect("prompt open");
    assert_eq!((o.mod_name.as_str(), o.kind), ("prompt", Kind::Dialog));
    let id = o.id.clone();
    let r = fx.rect(&id);
    assert_eq!(r.w, 440.0);
    assert_eq!(r.x, (W - 440.0) / 2.0);
    assert!(r.h > 60.0 && r.h < 400.0, "prompt sized to content: {r:?}");
    assert_eq!(fx.backdrops(), 1);
    // the current name is in the field, selected: typing replaces it
    for c in ["w", "e", "b"] {
        fx.key(c, Some(c));
    }
    fx.key("enter", None);
    assert_eq!(
        fx.data.runs(),
        vec![(
            "session rename".to_string(),
            json!({"id": "s1", "name": "web"})
        )]
    );
    assert!(fx.ov.is_empty(), "prompt still open: {:?}", fx.ids());

    // Esc cancels: the prompt closes itself, nothing runs, the dialog under it stays
    fx.open(
        "under",
        json!({"mod": "panel", "width": 600, "height": 500}),
    );
    fx.api.run("space.rename", &json!({"id": "s1"}));
    fx.step(20);
    assert_eq!(fx.ov.len(), 2);
    fx.key("escape", None);
    assert_eq!(fx.ids(), vec!["under"]);
    assert!(fx.data.runs().is_empty());
}

#[test]
fn confirm_runs_the_command_with_confirmed() {
    let mut fx = Fx::new();
    fx.api.run("space.close", &json!({"id": "s1"}));
    fx.step(10);
    let o = fx.ov.top_dismissable().expect("confirm open");
    assert_eq!(o.mod_name, "confirm");
    let r = o.rect;
    assert_eq!((r.w, r.h), (440.0, 180.0));
    // the detail names the space
    assert!(fx
        .items
        .iter()
        .any(|i| matches!(i, DisplayItem::Text { text, .. } if text.contains("api"))));
    fx.key("enter", None);
    assert_eq!(
        fx.data.runs(),
        vec![(
            "session close".to_string(),
            json!({"id": "s1", "confirmed": true})
        )]
    );
    assert!(fx.ov.is_empty());
}

#[test]
fn mod_open_toggles_and_overlay_close() {
    let mut fx = Fx::new();
    let cmd = |name: &str, args: Value| UiRequest::Command {
        name: name.into(),
        args,
    };
    fx.api_push(cmd("mod.open", json!({"name": "picker2"})));
    let o = fx.ov.top_dismissable().unwrap();
    assert_eq!(
        (o.mod_name.as_str(), o.rect),
        ("picker2", Rect::new(80.0, 40.0, 640.0, 480.0))
    );
    fx.api_push(cmd("mod.open", json!({"name": "picker2"})));
    assert!(fx.ov.is_empty());
    // overlay.close: by id, else the top dialog/popup (not windows)
    fx.open(
        "w",
        json!({"mod": "panel", "kind": "window", "width": 100, "height": 100}),
    );
    fx.open("d1", json!({"mod": "panel", "width": 100, "height": 100}));
    fx.open("d2", json!({"mod": "panel", "width": 100, "height": 100}));
    fx.api_push(cmd("overlay.close", json!({})));
    assert_eq!(fx.ids(), vec!["w", "d1"]);
    fx.api_push(cmd("overlay.close", json!({"id": "w"})));
    assert_eq!(fx.ids(), vec!["d1"]);
    // other UI commands are handed back
    fx.api_push(cmd("app.help", json!({})));
    assert_eq!(fx.rest, vec![cmd("app.help", json!({}))]);
    // layout overlays: a warning, nothing opens
    let rest = fx.ov.apply(
        &mut fx.rt,
        vec![UiRequest::OpenOverlay {
            id: "l".into(),
            spec: json!({"layout": {"type": "column"}}),
            opener: None,
        }],
        None,
        0,
    );
    assert!(rest.is_empty());
    assert!(fx.ov.get("l").is_none());
    assert_eq!(fx.ov.take_diags().len(), 1);
}

/// fu 5: mod.json `overlay.at` as a point `{x, y}` places the overlay there, as `openOverlay`'s `at` does; the
/// spec's own `at` still wins. Before: the mod.json failed to parse, so its overlay defaults were all dropped
/// (centered).
#[test]
fn modjson_at_point_places_the_overlay() {
    let mut fx = Fx::new();
    fx.open("m", json!({"mod": "pinned"}));
    assert_eq!(fx.rect("m"), Rect::new(30.0, 40.0, 200.0, 100.0));
    fx.api_push(UiRequest::CloseOverlay { id: "m".into() });
    fx.open("m2", json!({"mod": "pinned", "at": {"x": 70, "y": 80}}));
    assert_eq!(fx.rect("m2"), Rect::new(70.0, 80.0, 200.0, 100.0));
}
