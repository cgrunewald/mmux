//! h08 events: hit testing + pointer/key/scroll/focus/drag dispatch into JS.
//! Trees are built by real gpui-kit JS in a temp app home, laid out by h07 (`MonoMeasure`), then driven with
//! host `Input`s through `Events::dispatch`. Handlers append to `globalThis.log`.

use std::path::{Path, PathBuf};

use mmux_herdr::events::{Events, Layer, Outcome};
use mmux_herdr::js::runtime::Runtime;
use mmux_herdr::kit::element::take_root;
use mmux_herdr::kit::{self};
use mmux_herdr::render::{Assets, RenderCx, RenderHost, Scene, TextDefaults};
use mmux_herdr::{CursorKind, Effect, Home, Input, Mods, MonoMeasure, Rect, Rgba};
use serde_json::{json, Value};
use tempfile::TempDir;

const R: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);

struct Fx {
    _dir: TempDir,
    home: PathBuf,
    rt: Runtime,
    assets: Assets,
    ev: Events,
    text: TextDefaults,
    /// The mod last opened: its realm holds `globalThis.log`.
    last: String,
    /// Mods opened so far: one test bundle, so they share a realm (and `globalThis.log`).
    opened: Vec<String>,
}

impl Fx {
    fn new() -> Fx {
        let dir = TempDir::new().unwrap();
        let home = dir.path().to_path_buf();
        let mut rt = Runtime::new(&Home::new(&home)).expect("runtime builds");
        rt.set_watch_interval(0);
        kit::register(&mut rt).expect("kit registers");
        Fx {
            assets: Assets::new(&home),
            _dir: dir,
            home,
            rt,
            ev: Events::new(),
            last: String::new(),
            opened: Vec::new(),
            text: TextDefaults {
                color: Rgba(200, 200, 200, 255),
                size: 10.0,
                family: "Mono".into(),
            },
        }
    }

    /// Opens a mod whose `init` body is `init` and render body is `body`; returns (copy, laid-out scene).
    fn open(&mut self, name: &str, init: &str, body: &str) -> (u64, Scene) {
        let src = format!(
            "import {{ View, div }} from \"gpui-kit\";\n\
             import {{ h_flex, v_flex, InputState, Input, v_virtual_list }} from \"gpui-base\";\n\
             const log = (...a) => globalThis.log.push(a.length === 1 ? a[0] : a);\n\
             export default class M extends View {{\n  init(props, cx) {{ globalThis.log = []; globalThis.__view = this; {init} }}\n  render(cx) {{\n{body}\n  }}\n}}\n"
        );
        write(&self.home, &format!("mods/{name}/main.js"), &src);
        self.last = name.to_string();
        self.opened.push(name.to_string());
        let mods: serde_json::Map<String, Value> =
            self.opened.iter().map(|m| (m.clone(), json!(""))).collect();
        write(
            &self.home,
            ".state/approvals.json",
            &json!({"version": 1, "bundles": {"test": {"status": "approved", "mods": mods}}}).to_string(),
        );
        let copy = self
            .rt
            .open(name, json!({}))
            .unwrap_or_else(|d| panic!("open {name}: {d}"));
        let mut s = Scene::new(self.tree(copy));
        self.frame(&mut s);
        (copy, s)
    }

    fn tree(&mut self, copy: u64) -> mmux_herdr::kit::element::Element {
        let v = self
            .rt
            .render(copy)
            .unwrap_or_else(|d| panic!("render: {d}"));
        take_root(&v, copy, self.rt.context()).unwrap()
    }

    fn frame(&mut self, s: &mut Scene) -> Vec<mmux_herdr::DisplayItem> {
        let mut out = Vec::new();
        let mut cx = RenderCx {
            measure: &MonoMeasure,
            assets: &mut self.assets,
            ui: &mut self.ev.ui,
            host: &mut self.rt as &mut dyn RenderHost,
            text: &self.text,
            now_ms: 0,
        };
        s.frame(R, &mut cx, &mut out);
        out
    }

    /// Re-renders dirty copies into `s` and lays it out again.
    fn rerender(&mut self, copy: u64, s: &mut Scene) {
        if self.rt.take_dirty().contains(&copy) {
            let t = self.tree(copy);
            s.replace(t);
        }
        self.frame(s);
    }

    fn input(&mut self, s: &mut Scene, i: Input) -> Outcome {
        self.input_regions(s, &[], i)
    }

    fn input_regions(&mut self, s: &mut Scene, drag: &[Rect], i: Input) -> Outcome {
        let mut layers = [Layer::new(s)];
        self.ev.dispatch(&mut self.rt, &mut layers, drag, &i)
    }

    fn click(&mut self, s: &mut Scene, x: f32, y: f32) -> (Outcome, Outcome) {
        let a = self.input(s, down(x, y));
        let b = self.input(s, up(x, y));
        (a, b)
    }

    fn js(&mut self, code: &str) -> Value {
        let last = self.last.clone();
        let v = self
            .rt
            .eval_in_mod(&last, code)
            .unwrap_or_else(|e| panic!("{code}: {e}"));
        norm(v.to_json(self.rt.context()).unwrap().unwrap_or(Value::Null))
    }

    /// Drains `globalThis.log` (and asserts no handler threw).
    fn log(&mut self) -> Value {
        let d = self.rt.take_diags();
        assert!(d.is_empty(), "handler errors: {d:?}");
        self.js("(() => { const l = globalThis.log; globalThis.log = []; return l; })()")
    }
}

/// JS numbers come back as floats: integral ones compare as integers.
fn norm(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => json!(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, norm(v))).collect()),
        v => v,
    }
}

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

fn down(x: f32, y: f32) -> Input {
    Input::MouseDown {
        x,
        y,
        button: 0,
        clicks: 1,
        mods: Mods::default(),
    }
}
fn up(x: f32, y: f32) -> Input {
    Input::MouseUp {
        x,
        y,
        button: 0,
        mods: Mods::default(),
    }
}
fn mv(x: f32, y: f32) -> Input {
    Input::MouseMove {
        x,
        y,
        mods: Mods::default(),
    }
}
fn key(k: &str, chars: Option<&str>) -> Input {
    key_m(k, chars, Mods::default())
}
fn key_m(k: &str, chars: Option<&str>, mods: Mods) -> Input {
    Input::Key {
        key: k.into(),
        chars: chars.map(str::to_string),
        mods,
        held: false,
    }
}
fn typed(c: &str) -> Input {
    key(c, Some(c))
}
fn shift() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}
fn cmd() -> Mods {
    Mods {
        cmd: true,
        ..Mods::default()
    }
}

// ------------------------------------------------------------------------------------------------ pointer

#[test]
fn click_bubbles_and_stop_propagation() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "click",
        "",
        r##"return div().id("root").size_full().on_click(e => log("root"))
          .child(div().id("row").h(40).w_full().on_click(e => log(["row", e.click_count, e.modifiers.shift]))
            .child(div().id("inner").size(20).on_click(e => log("inner")))
            .child(div().id("stop").absolute().left(50).top(0).size(20).on_click((e, cx) => { log("stop"); cx.stop_propagation(); }))
            .child(div().id("off").absolute().left(100).top(0).size(20).disabled(true).on_click(e => log("off"))))"##,
    );
    // bubbles inner → row → root
    let (_, o) = fx.click(&mut s, 5.0, 5.0);
    assert!(o.handled && o.hit_layer == Some(0));
    assert_eq!(
        fx.log(),
        json!(["inner", ["row", 1, false], "root"]),
        "click bubbles innermost first"
    );
    // stop_propagation in the inner handler keeps the row and the root out
    fx.click(&mut s, 55.0, 5.0);
    assert_eq!(fx.log(), json!(["stop"]));
    // disabled element gets no click; its parents still do
    fx.click(&mut s, 105.0, 5.0);
    assert_eq!(fx.log(), json!([["row", 1, false], "root"]));
    // down on inner, up elsewhere in the row: inner is not clicked, row and root are
    fx.input(&mut s, down(5.0, 5.0));
    fx.input(&mut s, up(150.0, 30.0));
    assert_eq!(fx.log(), json!([["row", 1, false], "root"]));
    // click_count and modifiers come through (double click, shift)
    let m = shift();
    fx.input(
        &mut s,
        Input::MouseDown {
            x: 150.0,
            y: 30.0,
            button: 0,
            clicks: 2,
            mods: m,
        },
    );
    fx.input(
        &mut s,
        Input::MouseUp {
            x: 150.0,
            y: 30.0,
            button: 0,
            mods: m,
        },
    );
    assert_eq!(fx.log(), json!([["row", 2, true], "root"]));
    // right button: no click
    fx.input(
        &mut s,
        Input::MouseDown {
            x: 5.0,
            y: 5.0,
            button: 1,
            clicks: 1,
            mods: Mods::default(),
        },
    );
    fx.input(
        &mut s,
        Input::MouseUp {
            x: 5.0,
            y: 5.0,
            button: 1,
            mods: Mods::default(),
        },
    );
    assert_eq!(fx.log(), json!([]));
}

#[test]
fn mouse_down_up_move_window_and_out() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "mouse",
        "",
        r##"return div().id("root").size_full()
          .on_window_mouse_move(e => log(["wmove", e.position.x, e.local_position.x]))
          .on_window_mouse_up("left", e => log(["wup", e.button]))
          .child(div().id("a").absolute().left(10).top(10).size(20)
            .on_mouse_down("left", e => log(["down", e.button, e.local_position.x, e.local_position.y, e.bounds.width]))
            .on_mouse_down("right", e => log(["rdown"]))
            .on_mouse_up("left", e => log(["up"]))
            .on_mouse_move(e => log(["move", e.local_position.x, e.pressed_button ?? null]))
            .on_mouse_down_out(e => log(["out", e.local_position.x])))"##,
    );
    fx.input(&mut s, down(15.0, 12.0));
    assert_eq!(fx.log(), json!([["down", "left", 5, 2, 20]]));
    fx.input(&mut s, mv(16.0, 12.0));
    assert_eq!(
        fx.log(),
        json!([["move", 6, "left"], ["wmove", 16, 16]]),
        "move goes to the hovered element, then window-wide"
    );
    fx.input(&mut s, up(150.0, 50.0));
    assert_eq!(
        fx.log(),
        json!([["wup", "left"]]),
        "up outside: only the window observer"
    );
    fx.input(&mut s, mv(150.0, 50.0));
    assert_eq!(fx.log(), json!([["wmove", 150, 150]]));
    // a press outside the element: on_mouse_down_out with a local position past its edge
    fx.input(&mut s, down(150.0, 50.0));
    fx.input(&mut s, up(150.0, 50.0));
    assert_eq!(fx.log(), json!([["out", 140], ["wup", "left"]]));
    // the right button reaches only its own handler
    fx.input(
        &mut s,
        Input::MouseDown {
            x: 15.0,
            y: 12.0,
            button: 1,
            clicks: 1,
            mods: Mods::default(),
        },
    );
    assert_eq!(fx.log(), json!([["rdown"]]));
}

#[test]
fn hover_in_and_out() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "hover",
        "",
        r##"return div().id("root").size_full()
          .child(div().id("btn").size(20).bg("#111111").cursor_pointer().hover(s => s.bg("#222222"))
            .on_hover((h, cx) => log(["btn", h]))
            .child(div().id("dot").size(5).on_hover(h => log(["dot", h]))))"##,
    );
    let o = fx.input(&mut s, mv(10.0, 10.0));
    assert!(o.redraw);
    assert_eq!(o.cursor, CursorKind::Pointer);
    assert_eq!(fx.log(), json!([["btn", true]]));
    assert!(fx.ev.ui.hovered.contains(&format!("{copy}/btn")));
    assert!(fx.ev.ui.hovered.contains(&format!("{copy}/root")));
    // hover style shows on the next frame
    let items = fx.frame(&mut s);
    assert!(items.iter().any(|i| matches!(i, mmux_herdr::DisplayItem::Rect { fill: Some(mmux_herdr::Paint::Solid(c)), .. } if *c == Rgba(0x22, 0x22, 0x22, 255))));
    // moving within: no repeat; into the child: only the child enters
    let o = fx.input(&mut s, mv(12.0, 12.0));
    assert!(!o.redraw);
    assert_eq!(fx.log(), json!([]));
    fx.input(&mut s, mv(2.0, 2.0));
    assert_eq!(fx.log(), json!([["dot", true]]));
    // out of both
    let o = fx.input(&mut s, mv(150.0, 50.0));
    assert!(o.redraw);
    assert_eq!(o.cursor, CursorKind::Arrow);
    let mut l = fx.log().as_array().unwrap().clone();
    l.sort_by_key(|v| v.to_string());
    assert_eq!(l, vec![json!(["btn", false]), json!(["dot", false])]);
    assert!(!fx.ev.ui.hovered.contains(&format!("{copy}/btn")));
    let items = fx.frame(&mut s);
    assert!(!items.iter().any(|i| matches!(i, mmux_herdr::DisplayItem::Rect { fill: Some(mmux_herdr::Paint::Solid(c)), .. } if *c == Rgba(0x22, 0x22, 0x22, 255))));
    // hover state survives a re-render (keyed by scoped id)
    fx.input(&mut s, mv(10.0, 10.0));
    fx.log();
    fx.js("__view.n = 1");
    let t = fx.tree(copy);
    s.replace(t);
    fx.frame(&mut s);
    fx.input(&mut s, mv(11.0, 11.0));
    assert_eq!(fx.log(), json!([]), "no re-enter after a re-render");
}

#[test]
fn active_style_while_pressed() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "active",
        "",
        r##"return div().id("root").size_full().child(div().id("btn").size(20).bg("#111111").active(s => s.bg("#333333")).on_click(() => {}))"##,
    );
    let o = fx.input(&mut s, down(5.0, 5.0));
    assert!(o.redraw);
    assert_eq!(fx.ev.ui.active, Some(format!("{copy}/btn")));
    let o = fx.input(&mut s, up(5.0, 5.0));
    assert!(o.redraw);
    assert_eq!(fx.ev.ui.active, None);
}

// ------------------------------------------------------------------------------------------------ focus + keys

#[test]
fn focus_and_key_routing() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "keys",
        "this.a = cx.focus_handle(); this.b = cx.focus_handle();",
        r##"return div().id("root").size_full().on_key_down(e => log(["root", e.key]))
          .child(div().id("wrap").h(40).w_full()
            .on_key_down((e, cx) => { log(["wrap", e.key, e.keystroke, e.key_char ?? null, e.modifiers.platform]); if (e.key === "escape") cx.stop_propagation(); })
            .child(div().id("a").size(20).track_focus(this.a).focus(s => s.bg("#00ff00")).on_key_down(e => log(["a", e.key]))))
          .child(div().id("b").absolute().left(100).top(0).size(20).track_focus(this.b)
            .on_key_down((e, cx) => { log(["b", e.key]); cx.stop_propagation(); }))"##,
    );
    // nothing focused: keys go nowhere
    fx.input(&mut s, typed("x"));
    assert_eq!(fx.log(), json!([]));
    // a press on a tracked element focuses it
    let o = fx.input(&mut s, down(5.0, 5.0));
    fx.input(&mut s, up(5.0, 5.0));
    assert!(o.redraw);
    assert_eq!(fx.js("__view.a.is_focused()"), json!(true));
    assert_eq!(fx.ev.ui.focused, fx.rt.focused_handle());
    assert!(fx.ev.ui.focused.is_some());
    // keys walk the focus path: a → wrap → root
    fx.input(&mut s, key_m("s", Some("s"), cmd()));
    assert_eq!(
        fx.log(),
        json!([["a", "s"], ["wrap", "s", "cmd-s", "s", true], ["root", "s"]])
    );
    // stop_propagation in wrap keeps root out
    fx.input(&mut s, key("escape", None));
    assert_eq!(
        fx.log(),
        json!([["a", "escape"], ["wrap", "escape", "escape", null, false]])
    );
    // focus moves to b by a press; b stops everything
    fx.click(&mut s, 105.0, 5.0);
    assert_eq!(fx.js("__view.b.is_focused()"), json!(true));
    fx.input(&mut s, typed("q"));
    assert_eq!(fx.log(), json!([["b", "q"]]));
    // a press on nothing focusable keeps focus
    fx.click(&mut s, 150.0, 80.0);
    assert_eq!(fx.js("__view.b.is_focused()"), json!(true));
    // focus() from JS (outside any press) is honored for routing
    fx.js("__view.a.focus()");
    fx.input(&mut s, typed("z"));
    assert_eq!(fx.log().as_array().unwrap()[0], json!(["a", "z"]));
    let _ = copy;
}

#[test]
fn input_editing_and_events() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "input",
        r##"this.st = InputState.new({ placeholder: "Name" });
           this.st.on("change", (e, cx) => { log(["change", this.st.value()]); cx.notify(); });
           this.st.on("submit", (e) => log(["submit", this.st.value(), e.secondary, e.shift]));
           this.st.on("focus", () => log("focus"));
           this.st.on("blur", () => log("blur"));
           this.other = cx.focus_handle();"##,
        r##"return v_flex().id("root").size_full()
          .on_key_down((e, cx) => { log(["parent", e.key]); if (e.key === "up" || e.key === "#" || (e.key === "k" && e.modifiers.control)) cx.stop_propagation(); })
          .child(Input.new(this.st).id("in").h(20).w(150))
          .child(div().id("other").size(20).track_focus(this.other))"##,
    );
    // click focuses the input → focus event
    fx.click(&mut s, 5.0, 5.0);
    assert_eq!(fx.log(), json!(["focus"]));
    // typing: key_down bubbles first (the parent sees it), then the input edits and fires change
    for c in ["h", "i", "!"] {
        fx.input(&mut s, typed(c));
    }
    assert_eq!(
        fx.log(),
        json!([
            ["parent", "h"],
            ["change", "h"],
            ["parent", "i"],
            ["change", "hi"],
            ["parent", "!"],
            ["change", "hi!"]
        ])
    );
    fx.rerender(copy, &mut s);
    // backspace, left, shift-left selection, replace selection
    fx.input(&mut s, key("backspace", None));
    fx.input(&mut s, key("left", None));
    fx.input(&mut s, key_m("left", None, shift()));
    assert_eq!(
        fx.js("__view.st.selected_range()"),
        json!({"start": 1, "end": 0})
    );
    fx.input(&mut s, typed("H"));
    assert_eq!(fx.js("__view.st.value()"), json!("Hi"));
    // cmd-a + typing replaces all; utf-16 aware (emoji is 2 units)
    fx.input(&mut s, key_m("a", Some("a"), cmd()));
    fx.input(&mut s, typed("😀x"));
    assert_eq!(
        fx.js("__view.st.selected_range()"),
        json!({"start": 3, "end": 3})
    );
    fx.input(&mut s, key("left", None));
    fx.input(&mut s, key("backspace", None));
    assert_eq!(fx.js("__view.st.value()"), json!("x"));
    fx.log();
    // a parent that stops a key keeps it from the input (picker's up/down and ctrl-k)
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    fx.input(&mut s, key_m("k", Some("k"), ctrl));
    fx.input(&mut s, key("up", None));
    fx.input(&mut s, typed("#"));
    assert_eq!(
        fx.log(),
        json!([["parent", "k"], ["parent", "up"], ["parent", "#"]])
    );
    assert_eq!(fx.js("__view.st.value()"), json!("x"));
    // enter submits; cmd-enter is secondary
    fx.input(&mut s, key("enter", None));
    fx.input(&mut s, key_m("enter", None, cmd()));
    assert_eq!(
        fx.log(),
        json!([
            ["parent", "enter"],
            ["submit", "x", false, false],
            ["parent", "enter"],
            ["submit", "x", true, false]
        ])
    );
    // cmd-c copies to the clipboard queue; paste inserts
    fx.input(&mut s, key_m("a", Some("a"), cmd()));
    fx.input(&mut s, key_m("c", Some("c"), cmd()));
    assert_eq!(kit::take_clipboard(fx.rt.context()), vec!["x".to_string()]);
    fx.input(&mut s, key("paste", Some("yz")));
    assert_eq!(fx.js("__view.st.value()"), json!("yz"));
    fx.log();
    // focus moving away fires blur
    fx.click(&mut s, 5.0, 25.0);
    assert_eq!(fx.log(), json!(["blur"]));
    fx.input(&mut s, typed("q"));
    assert_eq!(
        fx.js("__view.st.value()"),
        json!("yz"),
        "unfocused input ignores keys"
    );
}

#[test]
fn key_bindings_dispatch_actions() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "actions",
        r##"this.h = cx.focus_handle(); this.h.focus();
           cx.bind_keys([{ keystroke: "cmd-s", action: "save", context: "Editor" }, { keystroke: "cmd-shift-p", action: "pal" }]);"##,
        r##"return div().id("root").size_full().on_action("pal", e => log(["root", e.action]))
          .child(div().id("ed").size(40).key_context("Editor").track_focus(this.h)
            .on_action("save", (e, cx) => log(["save", e.action])))"##,
    );
    fx.input(&mut s, key_m("s", Some("s"), cmd()));
    assert_eq!(fx.log(), json!([["save", "save"]]));
    let m = Mods {
        cmd: true,
        shift: true,
        ..Mods::default()
    };
    fx.input(&mut s, key_m("p", Some("P"), m));
    assert_eq!(fx.log(), json!([["root", "pal"]]));
    // window.dispatch_action reaches the same handler
    let ran = {
        let mut layers = [Layer::new(&mut s)];
        fx.ev.dispatch_action(&mut fx.rt, &mut layers, "save")
    };
    assert!(ran);
    assert_eq!(fx.log(), json!([["save", "save"]]));
}

// ------------------------------------------------------------------------------------------------ scroll

#[test]
fn scroll_a_list() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "scroll",
        "this.stop = false;",
        // `this` in an arrow nested in an arrow (vendored boa_ast patch, tests/js_semantics.rs).
        r##"return div().id("root").size_full().child(div().id("list").size(100).overflow_y_scroll()
          .children([0,1,2,3,4,5,6,7,8,9].map(i => div().id("r" + i).h(20)
            .on_scroll_wheel((e, cx) => { log(["row", i, e.delta.y, e.delta_lines ? e.delta_lines.y : null, e.touch_phase]); if (this.stop) cx.stop_propagation(); }))))"##,
    );
    let key = format!("{copy}/list");
    let sc = |dy: f32, lines: bool| Input::Scroll {
        x: 50.0,
        y: 50.0,
        dx: 0.0,
        dy,
        lines,
        phase: 2,
    };
    // negative delta (fingers up) scrolls toward the end
    let o = fx.input(&mut s, sc(-30.0, false));
    assert!(o.handled && o.redraw);
    assert_eq!(fx.ev.ui.scroll[&key], (0.0, 30.0));
    assert_eq!(fx.log(), json!([["row", 2, -30, null, "moved"]]));
    fx.frame(&mut s);
    // wheel lines are 20 px each; row 4 is under the pointer now (50 + 30 = 80)
    fx.input(&mut s, sc(-2.0, true));
    assert_eq!(fx.ev.ui.scroll[&key], (0.0, 70.0));
    assert_eq!(fx.log(), json!([["row", 4, -40, -2, "moved"]]));
    fx.frame(&mut s);
    // clamped at the end (content 200, viewport 100)
    fx.input(&mut s, sc(-500.0, false));
    assert_eq!(fx.ev.ui.scroll[&key], (0.0, 100.0));
    fx.frame(&mut s);
    // at the end, scrolling further does not move it and is not a redraw
    fx.log();
    let o = fx.input(&mut s, sc(-10.0, false));
    assert!(!o.redraw);
    // back toward the top
    fx.input(&mut s, sc(25.0, false));
    assert_eq!(fx.ev.ui.scroll[&key], (0.0, 75.0));
    fx.frame(&mut s);
    // a child that stops propagation keeps the list still
    fx.js("__view.stop = true");
    fx.log();
    fx.input(&mut s, sc(25.0, false));
    assert_eq!(fx.ev.ui.scroll[&key], (0.0, 75.0));
    assert_eq!(fx.log().as_array().unwrap().len(), 1);
    assert!(fx.rt.take_diags().is_empty());
}

// ------------------------------------------------------------------------------------------------ drag + drop

#[test]
fn drag_region_vs_button_inside_it() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "drag",
        "",
        r##"return h_flex().id("bar").w_full().h(30)
          .child(div().id("btn").size(20).on_click(() => log("btn")))
          .child(div().id("own").absolute().left(50).top(0).size(20).on_click(() => log("own"))
            .on_mouse_down("left", (e, cx) => cx.stop_propagation()))"##,
    );
    let bar = [Rect::new(0.0, 0.0, 200.0, 30.0)];
    let drag = |fx: &mut Fx, s: &mut Scene, x: f32, moved: bool| -> Vec<Effect> {
        let mut e = fx.input_regions(s, &bar, down(x, 5.0)).effects;
        if moved {
            e.extend(fx.input_regions(s, &bar, mv(x + 5.0, 6.0)).effects);
        }
        e.extend(fx.input_regions(s, &bar, up(x + 5.0, 6.0)).effects);
        e
    };
    // empty part of the bar: press + move drags the window
    assert_eq!(
        drag(&mut fx, &mut s, 120.0, true),
        vec![Effect::StartWindowDrag]
    );
    // press without a move is not a drag
    assert_eq!(drag(&mut fx, &mut s, 120.0, false), vec![]);
    // a plain button in the bar: a click still clicks…
    assert_eq!(drag(&mut fx, &mut s, 5.0, false), vec![]);
    assert_eq!(fx.log(), json!(["btn"]));
    // …and a press-drag on it moves the window instead of clicking
    assert_eq!(
        drag(&mut fx, &mut s, 5.0, true),
        vec![Effect::StartWindowDrag]
    );
    assert_eq!(fx.log(), json!([]));
    // a control that stops its mouse down owns the press: never a drag
    assert_eq!(drag(&mut fx, &mut s, 52.0, true), vec![]);
    assert_eq!(fx.log(), json!(["own"]));
    // outside the drag region: no drag
    assert_eq!(fx.input(&mut s, down(120.0, 50.0)).effects, vec![]);
    assert_eq!(fx.input(&mut s, mv(130.0, 55.0)).effects, vec![]);
}

#[test]
fn drop_files() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "drop",
        "",
        r##"return div().id("root").size_full().on_drop(e => log(["root", e.paths]))
          .child(div().id("zone").size(20).on_drop((e, cx) => { log(["zone", e.paths]); cx.stop_propagation(); }))"##,
    );
    let drop = |x| Input::Drop {
        x,
        y: 5.0,
        paths: vec!["/tmp/a.png".into(), "/tmp/b".into()],
    };
    let o = fx.input(&mut s, drop(5.0));
    assert!(o.handled);
    assert_eq!(fx.log(), json!([["zone", ["/tmp/a.png", "/tmp/b"]]]));
    fx.input(&mut s, drop(100.0));
    assert_eq!(fx.log(), json!([["root", ["/tmp/a.png", "/tmp/b"]]]));
}

// ------------------------------------------------------------------------------------------------ size + layers

#[test]
fn size_change_after_layout() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.open(
        "size",
        "this.w = 50;",
        r##"return div().id("root").size_full().child(div().id("box").w(this.w).h(10).on_size_change((sz, cx) => log([sz.width, sz.height])))"##,
    );
    assert!(fx.ev.after_frame(&mut fx.rt, &[&s]));
    assert_eq!(fx.log(), json!([[50, 10]]), "initial size");
    fx.frame(&mut s);
    assert!(!fx.ev.after_frame(&mut fx.rt, &[&s]), "unchanged: silent");
    fx.js("__view.w = 70");
    let t = fx.tree(copy);
    s.replace(t);
    fx.frame(&mut s);
    fx.ev.after_frame(&mut fx.rt, &[&s]);
    assert_eq!(fx.log(), json!([[70, 10]]));
}

#[test]
fn layers_topmost_first_and_modal() {
    let mut fx = Fx::new();
    let (_, mut base) = fx.open(
        "base",
        "",
        r##"return div().id("base").size_full().on_click(() => log("base"))"##,
    );
    let (_, mut top) = fx.open(
        "top",
        "",
        r##"return div().id("top").size(40).on_click(() => log("top"))"##,
    );
    fx.log();
    let mut run = |fx: &mut Fx, modal: bool, x: f32| -> Option<usize> {
        let mut o = None;
        for i in [down(x, 5.0), up(x, 5.0)] {
            let mut layers = [
                Layer::new(&mut base),
                if modal {
                    Layer::modal(&mut top)
                } else {
                    Layer::new(&mut top)
                },
            ];
            o = fx.ev.dispatch(&mut fx.rt, &mut layers, &[], &i).hit_layer;
        }
        o
    };
    assert_eq!(run(&mut fx, false, 5.0), Some(1));
    assert_eq!(fx.log(), json!(["top"]), "the overlay covers the base");
    assert_eq!(run(&mut fx, false, 100.0), Some(0));
    assert_eq!(
        fx.log(),
        json!(["base"]),
        "outside the overlay reaches the base"
    );
    assert_eq!(run(&mut fx, true, 100.0), None);
    assert_eq!(
        fx.log(),
        json!([]),
        "a modal overlay blocks the layers below"
    );
}

/// fu 6: `.on_item_click(key, cx)` / `.on_item_secondary_click(key, event, cx)` on a virtual list (gpui-kit.d.ts:
/// one handler for the list, `key` = the list's `get_key(index)` for the row under the pointer; the secondary
/// one fires on the right-button press, with `local_position`/`bounds` against the row, and bubbles on to the
/// elements around the list). Before: both were unknown element methods (warned, never called) — Herdr-Roundup's
/// roundup-files rows did nothing on click.
#[test]
fn virtual_list_item_click_and_secondary_click() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.open(
        "items",
        "this.keys = [\"a\", \"b\", \"c\", \"d\", \"e\", \"f\"];",
        r##"return div().id("root").size_full()
          .on_click(e => log("root-click"))
          .on_mouse_down("right", e => log(["root-right", e.local_position.y]))
          .child(v_virtual_list("rows", this.keys.length, 20, (i) => "k-" + this.keys[i],
              (r) => this.keys.slice(r.start, r.end).map((k) => div().id("row-" + k).w_full().child(k)
                .when(k === "b", (el) => el.on_click(e => log("row-b-click")))))
            .size_full()
            .on_item_click((key, cx) => log(["item", key, typeof cx.notify]))
            .on_item_secondary_click((key, e, cx) => log(["item2", key, e.button, e.local_position.y, e.bounds.height, e.position.y])))"##,
    );
    // the third row (y 40..60): its key, then the click bubbles on
    fx.click(&mut s, 10.0, 45.0);
    assert_eq!(fx.log(), json!([["item", "k-c", "function"], "root-click"]));
    // a row's own on_click runs first (innermost), then the list's item click
    fx.click(&mut s, 10.0, 25.0);
    assert_eq!(
        fx.log(),
        json!(["row-b-click", ["item", "k-b", "function"], "root-click"])
    );
    // right press over the fifth row: item2 with the row-relative event, then the outer right handler
    fx.input(
        &mut s,
        Input::MouseDown {
            x: 10.0,
            y: 87.0,
            button: 1,
            clicks: 1,
            mods: Mods::default(),
        },
    );
    assert_eq!(
        fx.log(),
        json!([["item2", "k-e", "right", 7, 20, 87], ["root-right", 87]])
    );
    fx.input(
        &mut s,
        Input::MouseUp {
            x: 10.0,
            y: 87.0,
            button: 1,
            mods: Mods::default(),
        },
    );
    assert_eq!(fx.log(), json!([]), "a right click is not an item click");
    // a left press is not a secondary click
    fx.input(&mut s, down(10.0, 5.0));
    assert_eq!(fx.log(), json!([]));
    fx.input(&mut s, up(10.0, 5.0));
    assert_eq!(fx.log(), json!([["item", "k-a", "function"], "root-click"]));
    let d = fx.rt.take_diags();
    assert!(d.is_empty(), "{d:?}");
}
