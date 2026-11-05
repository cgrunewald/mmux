//! h06 kit: gpui-kit / gpui-base native modules → retained element tree + Style.
//! Every test uses a temp app home (never the real ~/.config). `herdr` is a fake registered here (h09 builds
//! the real one).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use boa_engine::{Context, JsValue, NativeFunction, Source};
use mmux_herdr::js::runtime::{copy_props, current_copy, Runtime};
use mmux_herdr::kit::element::{
    take_root, Element, ElementKind, EventKind, InputStateData, Motion, MotionProp,
};
use mmux_herdr::kit::parse::{length_str, Easing, LenKind, Length, MouseButton};
use mmux_herdr::kit::style::{
    Align, Display, FlexDirection, Justify, LineHeight, Overflow, Position, ScrollbarMode,
};
use mmux_herdr::kit::{self, METHODS};
use mmux_herdr::{CursorKind, Diag, Home, Paint, Rgba, TextAlign};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

const FAKE_HERDR: &str = r##"(() => {
  // Live data: empty unless a test sets globalThis.__fakeHerdr (see POPULATED).
  const D = () => globalThis.__fakeHerdr ?? {};
  const never = () => new Promise(() => {});
  const theme = new Proxy({}, { get: (t, k) => (typeof k === "symbol" || k in Object.prototype) ? undefined : "#808080" });
  const watch = () => { const p = never(); p.cancel = () => {}; return p; };
  return {
    machines: () => D().machines ?? [], spaces: () => D().spaces ?? [], agents: () => D().agents ?? [],
    panes: () => D().panes ?? [], terminals: () => D().terminals ?? [],
    terminalRows: () => null, focused: () => D().focused ?? null, layout: () => ({}), layoutOptions: () => ({}),
    unavailableLayoutOptions: () => ({}), layouts: () => ["main"], commands: () => [],
    window: () => ({ platform: "macos", titlebar: "none", buttons: true, maximized: false, fullscreen: false, active: true, visible: true }),
    placement: () => null, theme: () => theme, themes: () => [], fonts: () => [],
    settings: () => ({ font_family: "JetBrains Mono", font_size: 13, zoom: 1 }), keys: () => [],
    updates: () => ({ app: { version: "0.1.0", ready: null, updates: true }, notes: [],
      core: { version: null, managed: null, ready: null, updating: false, error: null }, checked: null, checks: true, checking: false }),
    telemetry: () => null, shared: () => null, setShared: () => null, nextCommand: never, setAgentOrder: () => null,
    run: () => null, exec: async () => ({ code: 0, stdout: "", stderr: "" }), hc: async () => ({ code: 0, stdout: "[]", stderr: "" }),
    home: () => "/Users/test", checking: () => false, readTextFile: async () => null, writeTextFile: async () => null,
    watchFolder: watch, knownAgents: async () => [], pickFolder: async () => null, pickFiles: async () => null,
    playSound: () => null, openOverlay: () => "overlay-1", closeOverlay: () => null, notify: () => "toast-1",
    setWindowTitle: () => null, setBadge: () => null, presentUpdateNotes: () => null,
  };
})()"##;

/// One space / tab / pane / agent terminal, shaped like herdr.d.ts.
const POPULATED: &str = r##"globalThis.__fakeHerdr = (() => {
  const program = { key: "claude", name: "Claude", icon: "icons/claude.svg", tint: true, tile: null, color: "#d97757", shell: false, agent: true };
  const tab = { id: "s1:t", index: 0, name: "main", named: false, active: true, status: "working", panes: 1, zoomed: false,
    settled: false, settled_at: null, changed_at: 1000, working_since: 1000 };
  return {
    machines: [{ name: null, layout: "ready" }],
    spaces: [{ id: "s1", index: 0, name: "mmux", named: true, folder: "/Users/test/proj", machine: null, branch: "main",
      active: true, status: "working", tabs: [tab], workspace: "w1" }],
    agents: [{ address: "t1", pane: "p1", space: "s1", space_name: "mmux", tab: "s1:t", tab_index: 0, tab_name: "main",
      status: "working", since: 1000, app: "claude", program, title: "Claude Code", pane_name: "claude", seq: 1, pinned: false, focused: true }],
    panes: [{ pane: "p1", terminal: "t1", tab: "s1:t", title: "Claude Code", name: "claude", cwd: "/Users/test/proj", branch: "main",
      status: "working", app: "claude", program, focused: true, zoomed: false, movable: true, scroll: null, program_background: null }],
    terminals: [{ address: "t1", state: "live", name: "claude", status: "working", program, parent: null, machine: null,
      labels: { "agent.model": "opus" }, selection: null }],
    focused: { space: "s1", tab: "s1:t", pane: "p1", terminal: "t1", shown: "t1", agent: "t1", cwd: "/Users/test/proj", selection: null },
  };
})();"##;

/// Fake `herdr`: plausible empty data (or [`POPULATED`]); `props()` reads the running copy's props, `appHome()` the temp home.
fn fake_herdr(rt: &mut Runtime) {
    let home = rt.home().to_string_lossy().to_string();
    rt.register_native_module("herdr", move |ctx: &mut Context| {
        let o = ctx.eval(Source::from_bytes(FAKE_HERDR.as_bytes()))?;
        let o = o.as_object().expect("fake herdr object");
        let mut out = Vec::new();
        for k in o.own_property_keys(ctx)? {
            let v = o.get(k.clone(), ctx)?;
            out.push((k.to_string(), v));
        }
        let props = NativeFunction::from_fn_ptr(|_, _, ctx| {
            let p = current_copy(ctx)
                .and_then(|c| copy_props(ctx, c))
                .unwrap_or(serde_json::Value::Null);
            JsValue::from_json(&p, ctx)
        })
        .to_js_function(ctx.realm());
        out.push(("props".into(), props.into()));
        let h = home.clone();
        let app_home = unsafe {
            NativeFunction::from_closure(move |_, _, _| {
                Ok(JsValue::from(boa_engine::JsString::from(h.as_str())))
            })
        }
        .to_js_function(ctx.realm());
        out.push(("appHome".into(), app_home.into()));
        Ok(out)
    });
}

fn runtime(home: &TempDir) -> Runtime {
    let mut rt = Runtime::new(&Home::new(home.path())).expect("runtime builds");
    rt.set_watch_interval(0);
    kit::register(&mut rt).expect("kit registers");
    fake_herdr(&mut rt);
    rt
}

/// Opens a one-off mod whose render body is `body` and returns its first render tree.
fn render_body(rt: &mut Runtime, home: &Path, name: &str, body: &str) -> Element {
    write(
        home,
        &format!("mods/{name}/main.js"),
        &format!(
            "import {{ View, div, svg, image, PathBuilder, Background }} from \"gpui-kit\";\n\
             import {{ h_flex, v_flex, InputState, Input, ScrollHandle, Scrollbar, TextView, v_virtual_list }} from \"gpui-base\";\n\
             export default class M extends View {{\n  init(props, cx) {{ this.h = cx.focus_handle(); this.input = InputState.new({{ value: \"abc\", placeholder: \"type\" }}); this.scroll = ScrollHandle.new(); }}\n  render(cx) {{\n{body}\n  }}\n}}\n"
        ),
    );
    let copy = rt
        .open(name, serde_json::json!({}))
        .unwrap_or_else(|d| panic!("open {name}: {d}"));
    tree(rt, copy)
}

fn tree(rt: &mut Runtime, copy: u64) -> Element {
    let v = rt.render(copy).unwrap_or_else(|d| panic!("render: {d}"));
    take_root(&v, copy, rt.context()).unwrap_or_else(|e| panic!("take_root: {e}"))
}

fn errors(rt: &Runtime) -> Vec<Diag> {
    rt.diags().into_iter().filter(|d| d.is_error()).collect()
}

// ------------------------------------------------------------------------------------------------ parse

#[test]
fn length_parse_table() {
    use LenKind::{Absolute, Definite};
    let ok = [
        ("12", LenKind::Length, Length::Px(12.0)),
        ("12px", LenKind::Length, Length::Px(12.0)),
        ("1.5rem", LenKind::Length, Length::Px(24.0)),
        ("50%", LenKind::Length, Length::Percent(50.0)),
        ("auto", LenKind::Length, Length::Auto),
        ("2rem", Absolute, Length::Px(32.0)),
        ("10%", Definite, Length::Percent(10.0)),
    ];
    for (s, k, want) in ok {
        assert_eq!(length_str(s, k).unwrap(), want, "{s}");
    }
    for (s, k) in [
        ("auto", Definite),
        ("50%", Absolute),
        ("auto", Absolute),
        ("12em", LenKind::Length),
        ("px", LenKind::Length),
        ("", LenKind::Length),
    ] {
        assert!(length_str(s, k).is_err(), "{s:?} should fail for {k:?}");
    }
}

// ------------------------------------------------------------------------------------------------ method table

type Check = fn(&Element) -> bool;

/// `(chain on div(), expected)` for every P0 builder method (PX or P0D count > 0) plus the P1 style ones.
fn table() -> Vec<(&'static str, Check)> {
    vec![
        // position
        (".absolute()", |e| e.style.position == Position::Absolute),
        (".absolute().relative()", |e| {
            e.style.position == Position::Relative
        }),
        (".top(3)", |e| e.style.inset.top == Length::Px(3.0)),
        (".left(\"4px\")", |e| e.style.inset.left == Length::Px(4.0)),
        (".right(\"50%\")", |e| {
            e.style.inset.right == Length::Percent(50.0)
        }),
        (".bottom(\"1rem\")", |e| {
            e.style.inset.bottom == Length::Px(16.0)
        }),
        (".inset_0()", |e| {
            e.style.inset.top == Length::ZERO
                && e.style.inset.left == Length::ZERO
                && e.style.inset.right == Length::ZERO
                && e.style.inset.bottom == Length::ZERO
        }),
        (".inset(2)", |e| e.style.inset.right == Length::Px(2.0)),
        // layout / flex
        (".flex()", |e| e.style.display == Display::Flex),
        (".gap(6)", |e| {
            e.style.gap_x == Length::Px(6.0) && e.style.gap_y == Length::Px(6.0)
        }),
        (".items_center()", |e| {
            e.style.align_items == Some(Align::Center)
        }),
        (".items_start()", |e| {
            e.style.align_items == Some(Align::Start)
        }),
        (".items_end()", |e| e.style.align_items == Some(Align::End)),
        (".items_stretch()", |e| {
            e.style.align_items == Some(Align::Stretch)
        }),
        (".flex_none()", |e| {
            e.style.flex_grow == 0.0 && e.style.flex_shrink == 0.0
        }),
        (".flex_1()", |e| {
            e.style.flex_grow == 1.0
                && e.style.flex_shrink == 1.0
                && e.style.flex_basis == Length::Percent(0.0)
        }),
        (".flex_auto()", |e| {
            e.style.flex_grow == 1.0 && e.style.flex_basis == Length::Auto
        }),
        (".flex_initial()", |e| {
            e.style.flex_grow == 0.0 && e.style.flex_shrink == 1.0
        }),
        (".justify_center()", |e| {
            e.style.justify_content == Some(Justify::Center)
        }),
        (".justify_between()", |e| {
            e.style.justify_content == Some(Justify::Between)
        }),
        (".justify_end()", |e| {
            e.style.justify_content == Some(Justify::End)
        }),
        (".justify_around()", |e| {
            e.style.justify_content == Some(Justify::Around)
        }),
        (".flex_wrap()", |e| e.style.flex_wrap),
        (".flex_col()", |e| {
            e.style.flex_direction == FlexDirection::Column
        }),
        (".flex_shrink(0)", |e| e.style.flex_shrink == 0.0),
        (".flex_shrink_0()", |e| e.style.flex_shrink == 0.0),
        (".flex_grow(2)", |e| e.style.flex_grow == 2.0),
        (".flex_basis(\"25%\")", |e| {
            e.style.flex_basis == Length::Percent(25.0)
        }),
        (".self_start()", |e| {
            e.style.align_self == Some(Align::Start)
        }),
        (".self_end()", |e| e.style.align_self == Some(Align::End)),
        // sizing
        (".h(10)", |e| e.style.height == Length::Px(10.0)),
        (".w(\"auto\")", |e| e.style.width == Length::Auto),
        (".size(8)", |e| {
            e.style.width == Length::Px(8.0) && e.style.height == Length::Px(8.0)
        }),
        (".size_full()", |e| {
            e.style.width == Length::FULL && e.style.height == Length::FULL
        }),
        (".min_w(0)", |e| e.style.min_width == Length::ZERO),
        (".min_h(\"2rem\")", |e| {
            e.style.min_height == Length::Px(32.0)
        }),
        (".max_w(300)", |e| e.style.max_width == Length::Px(300.0)),
        (".max_h(\"80%\")", |e| {
            e.style.max_height == Length::Percent(80.0)
        }),
        (".w_full()", |e| e.style.width == Length::FULL),
        (".h_full()", |e| e.style.height == Length::FULL),
        // spacing
        (".p(4)", |e| {
            e.style.padding.top == Length::Px(4.0) && e.style.padding.left == Length::Px(4.0)
        }),
        (".px(5)", |e| {
            e.style.padding.left == Length::Px(5.0)
                && e.style.padding.right == Length::Px(5.0)
                && e.style.padding.top == Length::ZERO
        }),
        (".py(6)", |e| {
            e.style.padding.top == Length::Px(6.0)
                && e.style.padding.bottom == Length::Px(6.0)
                && e.style.padding.left == Length::ZERO
        }),
        (".pl(1)", |e| e.style.padding.left == Length::Px(1.0)),
        (".pr(2)", |e| e.style.padding.right == Length::Px(2.0)),
        (".pt(3)", |e| e.style.padding.top == Length::Px(3.0)),
        (".pb(4)", |e| e.style.padding.bottom == Length::Px(4.0)),
        (".mx(\"auto\")", |e| {
            e.style.margin.left == Length::Auto && e.style.margin.right == Length::Auto
        }),
        (".my(2)", |e| {
            e.style.margin.top == Length::Px(2.0) && e.style.margin.bottom == Length::Px(2.0)
        }),
        (".mt(1)", |e| e.style.margin.top == Length::Px(1.0)),
        (".mb(1)", |e| e.style.margin.bottom == Length::Px(1.0)),
        (".ml(1)", |e| e.style.margin.left == Length::Px(1.0)),
        (".mr(1)", |e| e.style.margin.right == Length::Px(1.0)),
        // color / border / radius
        (".bg(\"#ff0000\")", |e| {
            e.style.background == Some(Paint::Solid(Rgba(255, 0, 0, 255)))
        }),
        (".border_color(\"#00ff0088\")", |e| {
            e.style.border_color == Some(Rgba(0, 255, 0, 136))
        }),
        (".border_1()", |e| {
            e.style.border_widths.top == 1.0 && e.style.border_widths.left == 1.0
        }),
        (".border_2()", |e| e.style.border_widths.bottom == 2.0),
        (".border(3)", |e| e.style.border_widths.right == 3.0),
        (".border_b(1)", |e| {
            e.style.border_widths.bottom == 1.0 && e.style.border_widths.top == 0.0
        }),
        (".border_t(1)", |e| {
            e.style.border_widths.top == 1.0 && e.style.border_widths.bottom == 0.0
        }),
        (".border_l(1)", |e| {
            e.style.border_widths.left == 1.0 && e.style.border_widths.right == 0.0
        }),
        (".border_r(1)", |e| e.style.border_widths.right == 1.0),
        (".border_dashed()", |e| e.style.border_dashed),
        (".rounded(6)", |e| {
            e.style.radius.tl == 6.0 && e.style.radius.br == 6.0
        }),
        (".rounded_t(4)", |e| {
            e.style.radius.tl == 4.0 && e.style.radius.tr == 4.0 && e.style.radius.bl == 0.0
        }),
        (".rounded_bl(3)", |e| {
            e.style.radius.bl == 3.0 && e.style.radius.br == 0.0
        }),
        (".rounded_full()", |e| e.style.radius.tr == 9999.0),
        (".opacity(0.5)", |e| e.style.opacity == 0.5),
        // text / font
        (".text_color(\"#123\")", |e| {
            e.style.text_color == Some(Rgba(0x11, 0x22, 0x33, 255))
        }),
        (".text_size(11.5)", |e| e.style.text_size == Some(11.5)),
        (".text_size(\"0.75rem\")", |e| {
            e.style.text_size == Some(12.0)
        }),
        (".font_family(\"JetBrains Mono\")", |e| {
            e.style.font_family.as_deref() == Some("JetBrains Mono")
        }),
        (".font_bold()", |e| e.style.font_weight == Some(700)),
        (".font_semibold()", |e| e.style.font_weight == Some(600)),
        (".font_medium()", |e| e.style.font_weight == Some(500)),
        (".font_weight(450)", |e| e.style.font_weight == Some(450)),
        (".truncate()", |e| {
            e.style.truncate
                && e.style.nowrap == Some(true)
                && e.style.overflow_x == Overflow::Hidden
        }),
        (".text_right()", |e| {
            e.style.text_align == Some(TextAlign::Right)
        }),
        (".text_center()", |e| {
            e.style.text_align == Some(TextAlign::Center)
        }),
        (".whitespace_nowrap()", |e| e.style.nowrap == Some(true)),
        (".underline()", |e| e.style.underline == Some(true)),
        (".line_height(1.45)", |e| {
            e.style.line_height == Some(LineHeight::Mul(1.45))
        }),
        (".line_height(\"18px\")", |e| {
            e.style.line_height == Some(LineHeight::Px(18.0))
        }),
        // overflow / scroll
        (".overflow_hidden()", |e| {
            e.style.overflow_x == Overflow::Hidden && e.style.overflow_y == Overflow::Hidden
        }),
        (".overflow_y_scrollbar()", |e| {
            e.style.overflow_y == Overflow::Scroll && e.style.scrollbar_y && !e.style.scrollbar_x
        }),
        (".overflow_x_scrollbar()", |e| {
            e.style.overflow_x == Overflow::Scroll && e.style.scrollbar_x
        }),
        (".overflow_y_scroll()", |e| {
            e.style.overflow_y == Overflow::Scroll && !e.style.scrollbar_y
        }),
        (".overflow_x_scroll()", |e| {
            e.style.overflow_x == Overflow::Scroll
        }),
        (".mode(\"always\")", |e| {
            e.style.scrollbar_mode == Some(ScrollbarMode::Always)
        }),
        (".viewport_from_layout()", |e| {
            e.attr("viewport_from_layout") == Some("true")
        }),
        // cursors
        (".cursor_pointer()", |e| {
            e.style.cursor == Some(CursorKind::Pointer)
        }),
        (".cursor_text()", |e| {
            e.style.cursor == Some(CursorKind::Text)
        }),
        (".cursor_grab()", |e| {
            e.style.cursor == Some(CursorKind::Grab)
        }),
        (".cursor_grabbing()", |e| {
            e.style.cursor == Some(CursorKind::Grabbing)
        }),
        // structure / attributes
        (".id(\"row\")", |e| {
            e.id.as_deref().is_some_and(|id| id.ends_with("/row"))
        }),
        (".tooltip(\"hi\")", |e| e.tooltip.as_deref() == Some("hi")),
        (".key_context(\"Menu\")", |e| {
            e.attr("key_context") == Some("Menu")
        }),
        (".accessibility_label(\"x\")", |e| {
            e.attr("accessibility_label") == Some("x")
        }),
        (".child(\"a\").child(1).child(null).child(false)", |e| {
            e.children.len() == 2 && e.children[1].text.as_deref() == Some("1")
        }),
        (".children([\"a\", div(), [div()]])", |e| {
            e.children.len() == 3 && e.children[2].kind == ElementKind::Div
        }),
        (".children(new Set([\"x\"]))", |e| e.children.len() == 1),
        (
            ".when(true, el => el.h(1)).when(false, el => el.w(1))",
            |e| e.style.height == Length::Px(1.0) && e.style.width == Length::Auto,
        ),
        (".map(el => el.h(2))", |e| e.style.height == Length::Px(2.0)),
        (".hover(s => s.bg(\"#000\").text_color(\"#fff\"))", |e| {
            e.hover.as_ref().is_some_and(|r| r.ops.len() == 2) && e.style.background.is_none()
        }),
        (".active(s => { s.opacity(0.5); })", |e| {
            e.active.as_ref().is_some_and(|r| r.ops.len() == 1)
        }),
        (".focus(s => s.border_color(\"#00f\"))", |e| {
            e.focus_style.is_some()
        }),
        (".track_focus(this.h)", |e| e.focus_handle.is_some()),
        (".track_scroll(this.scroll)", |e| e.scroll_handle.is_some()),
        // events
        (".on_click(() => 1)", |e| e.handlers.has(EventKind::Click)),
        (".on_mouse_down(\"left\", () => 1)", |e| {
            e.handlers
                .get(EventKind::MouseDown)
                .next()
                .is_some_and(|h| h.button == Some(MouseButton::Left))
        }),
        (".on_mouse_up(\"right\", () => 1)", |e| {
            e.handlers
                .get(EventKind::MouseUp)
                .next()
                .is_some_and(|h| h.button == Some(MouseButton::Right))
        }),
        (".on_window_mouse_up(\"left\", () => 1)", |e| {
            e.handlers.has(EventKind::WindowMouseUp)
        }),
        (".on_key_down(() => 1).on_key_up(() => 1)", |e| {
            e.handlers.has(EventKind::KeyDown) && e.handlers.has(EventKind::KeyUp)
        }),
        (".on_size_change(() => 1)", |e| {
            e.handlers.has(EventKind::SizeChange)
        }),
        (".on_hover(() => 1)", |e| e.handlers.has(EventKind::Hover)),
        (
            ".on_mouse_move(() => 1).on_window_mouse_move(() => 1)",
            |e| e.handlers.has(EventKind::MouseMove) && e.handlers.has(EventKind::WindowMouseMove),
        ),
        (".on_scroll_wheel(() => 1)", |e| {
            e.handlers.has(EventKind::ScrollWheel)
        }),
        (".on_drop(() => 1)", |e| e.handlers.has(EventKind::Drop)),
        (".on_modifiers_changed(() => 1)", |e| {
            e.handlers.has(EventKind::ModifiersChanged)
        }),
        (".on_mouse_down_out(() => 1)", |e| {
            e.handlers.has(EventKind::MouseDownOut)
        }),
        (".on_action(\"menu::cancel\", () => 1)", |e| {
            e.handlers
                .get(EventKind::Action)
                .next()
                .is_some_and(|h| h.action.as_deref() == Some("menu::cancel"))
        }),
        // motion
        (
            ".loop(\"opacity\", { from: 0.2, to: 1, period: 1200 })",
            |e| {
                e.motion
                    == vec![Motion::Loop {
                        prop: MotionProp::Opacity,
                        from: 0.2,
                        to: 1.0,
                        period_ms: 1200.0,
                        easing: Easing::EaseInOut,
                    }]
            },
        ),
        (
            ".loop(\"top\", { from: 0, to: 3, period: 10, easing: \"linear\" })",
            |e| matches!(e.motion[0], Motion::Loop { prop: MotionProp::Top, period_ms, easing: Easing::Linear, .. } if period_ms == 100.0),
        ),
        (
            ".transition(\"left\", 200)",
            |e| matches!(e.motion[0], Motion::Transition { prop: MotionProp::Left, duration_ms, .. } if duration_ms == 200.0),
        ),
        (
            ".transition(\"top\", { duration: 300, delay: 50, easing: \"ease-out\" })",
            |e| {
                e.motion[0]
                    == Motion::Transition {
                        prop: MotionProp::Top,
                        duration_ms: 300.0,
                        delay_ms: 50.0,
                        easing: Easing::EaseOut,
                    }
            },
        ),
        (".frames([\"a\", \"b\"], 120)", |e| {
            e.motion[0]
                == Motion::Frames {
                    list: vec!["a".into(), "b".into()],
                    ms: 120.0,
                }
        }),
        (".spin(900)", |e| e.motion[0] == Motion::Spin { ms: 900.0 }),
    ]
}

#[test]
fn every_p0_method_maps_to_its_style_field() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    let t = table();
    let items: Vec<String> = t.iter().map(|(chain, _)| format!("div(){chain}")).collect();
    let body = format!(
        "    return div().children([\n      {}\n    ]);",
        items.join(",\n      ")
    );
    let root = render_body(&mut rt, home.path(), "table", &body);
    assert!(errors(&rt).is_empty(), "diags: {:?}", rt.diags());
    assert_eq!(root.children.len(), t.len());
    let failed: Vec<&str> = t
        .iter()
        .zip(&root.children)
        .filter(|((_, check), el)| !check(el))
        .map(|((chain, _), _)| *chain)
        .collect();
    assert!(failed.is_empty(), "wrong mapping for: {failed:#?}");
    assert!(kit::unknown_methods(rt.context()).is_empty());
}

#[test]
fn factories_build_the_right_kinds() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    let root = render_body(
        &mut rt,
        home.path(),
        "kinds",
        r##"    return v_flex().child(h_flex()).child(svg("mods/x/a.svg")).child(image("icons/b.png"))
      .child(Input.new(this.input)).child(Scrollbar.vertical("sb")).child(TextView.html("tv", "<b>a &amp; b</b>"))
      .child(v_virtual_list("vl", 3, 20, i => `k${i}`, (r) => [div()]))
      .child(window.paint_path(PathBuilder.fill().move_to(0, 0).line_to("100%", 0).close().build(), Background.linear_gradient(90, "#000", "#fff")))
      .child("text");"##,
    );
    assert!(errors(&rt).is_empty(), "diags: {:?}", rt.diags());
    assert_eq!(root.style.display, Display::Flex);
    assert_eq!(root.style.flex_direction, FlexDirection::Column);
    let c = &root.children;
    assert_eq!(c[0].style.display, Display::Flex);
    assert_eq!(c[0].style.flex_direction, FlexDirection::Row);
    assert_eq!(
        c[0].style.align_items,
        Some(Align::Center),
        "h_flex centers items"
    );
    assert_eq!(
        (c[1].kind, c[1].src.as_deref()),
        (ElementKind::Svg, Some("mods/x/a.svg"))
    );
    assert_eq!(
        (c[2].kind, c[2].src.as_deref()),
        (ElementKind::Image, Some("icons/b.png"))
    );
    assert_eq!(c[3].kind, ElementKind::Input);
    let st = c[3]
        .input
        .as_ref()
        .unwrap()
        .downcast_ref::<InputStateData>()
        .unwrap()
        .clone();
    assert_eq!(
        (st.value.as_str(), st.placeholder.as_str()),
        ("abc", "type")
    );
    assert_eq!(c[4].attr("scrollbar"), Some("y"));
    assert_eq!(c[5].children[0].text.as_deref(), Some("a & b"));
    let vl = c[6].virtual_list.as_ref().unwrap();
    assert_eq!((vl.count, vl.sizes.as_slice()), (3, &[20.0][..]));
    assert!(
        matches!(&c[7].style.background, Some(Paint::Linear { angle_deg, stops }) if *angle_deg == 90.0 && stops.len() == 2)
    );
    assert_eq!(
        (c[8].kind, c[8].text.as_deref()),
        (ElementKind::Text, Some("text"))
    );
}

#[test]
fn h_flex_v_flex_defaults() {
    // The "break h_flex once" target: h_flex = flex + row + items_center, v_flex = flex + column.
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    let root = render_body(
        &mut rt,
        home.path(),
        "flexes",
        "    return div().child(h_flex()).child(v_flex()).child(div().h_flex());",
    );
    let (h, v, m) = (
        &root.children[0].style,
        &root.children[1].style,
        &root.children[2].style,
    );
    assert_eq!(
        (h.display, h.flex_direction, h.align_items),
        (Display::Flex, FlexDirection::Row, Some(Align::Center))
    );
    assert_eq!(
        (v.display, v.flex_direction, v.align_items),
        (Display::Flex, FlexDirection::Column, None)
    );
    assert_eq!(m, h);
    assert_eq!(
        root.style.display,
        Display::Block,
        "div() is block by default"
    );
    let t = h.to_taffy();
    assert_eq!(t.display, taffy::Display::Flex);
    assert_eq!(t.flex_direction, taffy::FlexDirection::Row);
}

#[test]
fn unknown_method_is_a_noop_with_one_diag_per_name() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    let root = render_body(
        &mut rt,
        home.path(),
        "unknown",
        "    return div().frobnicate(1).h(4).frobnicate().zorp().child(div().zorp()).w(2);",
    );
    assert_eq!(root.style.height, Length::Px(4.0));
    assert_eq!(root.style.width, Length::Px(2.0));
    assert_eq!(root.children.len(), 1);
    assert_eq!(
        kit::unknown_methods(rt.context()),
        vec!["frobnicate".to_string(), "zorp".to_string()]
    );
    let diags: Vec<Diag> = rt
        .diags()
        .into_iter()
        .filter(|d| d.msg.contains("unknown element method"))
        .collect();
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(diags[0].file.starts_with("mods/unknown"), "{diags:?}");
    // Elements are still not thenables and JSON-safe.
    let root = render_body(&mut rt, home.path(), "probe", "    const d = div(); return String(typeof d.then) + typeof d.toJSON + String(d instanceof Object);");
    assert_eq!(root.text.as_deref(), Some("undefinedundefinedtrue"));
}

#[test]
fn bad_values_throw_and_consumed_elements_throw() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    let cases = [
        ("p_auto", "div().p(\"auto\")", "not allowed"),
        ("rounded_pct", "div().rounded(\"50%\")", "not allowed"),
        ("bad_color", "div().bg(\"red\")", "invalid color"),
        (
            "reuse",
            "const a = div(); div().child(a); return div().child(a);",
            "already used",
        ),
        (
            "bad_button",
            "div().on_mouse_down(\"top\", () => 1)",
            "mouse button",
        ),
        ("not_fn", "div().on_click(3)", "expected a function"),
    ];
    for (name, code, want) in cases {
        let body = if code.contains("return") {
            format!("    {code}")
        } else {
            format!("    return {code};")
        };
        write(
            home.path(),
            &format!("mods/{name}/main.js"),
            &format!("import {{ View, div }} from \"gpui-kit\";\nexport default class M extends View {{ render(cx) {{\n{body}\n }} }}\n"),
        );
        let copy = rt.open(name, serde_json::json!({})).unwrap();
        let err = rt.render(copy).expect_err(name);
        assert!(err.msg.contains(want), "{name}: {err}");
    }
    // undefined/null style args are ignored with one warning, not a crash.
    let root = render_body(
        &mut rt,
        home.path(),
        "undef",
        "    return div().bg(undefined).h(null).w(3);",
    );
    assert_eq!(root.style.width, Length::Px(3.0));
    assert!(rt
        .diags()
        .iter()
        .any(|d| d.msg.contains(".bg(undefined) ignored")));
}

#[test]
fn handlers_are_js_functions_callable_with_a_cx() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    write(
        home.path(),
        "mods/clicks/main.js",
        r#"import { View, div } from "gpui-kit";
export default class M extends View {
  init() { this.n = 0; }
  render(cx) {
    return div().id("btn").on_click((e, cx) => { this.n += e.click_count; cx.notify(); cx.write_to_clipboard("copied " + this.n); })
      .child(String(this.n));
  }
}
"#,
    );
    let copy = rt.open("clicks", serde_json::json!({})).unwrap();
    let root = tree(&mut rt, copy);
    assert_eq!(root.id.as_deref(), Some(format!("{copy}/btn").as_str()));
    assert_eq!(root.copy, copy);
    let h = root
        .handlers
        .get(EventKind::Click)
        .next()
        .unwrap()
        .f
        .clone();
    let ev = JsValue::from_json(&serde_json::json!({"click_count": 2}), rt.context()).unwrap();
    rt.call(root.copy, &JsValue::from(h), &JsValue::undefined(), &[ev])
        .unwrap();
    assert!(
        rt.is_dirty(copy),
        "cx.notify() from the handler marks the copy dirty"
    );
    assert_eq!(
        kit::take_clipboard(rt.context()),
        vec!["copied 2".to_string()]
    );
    let root = tree(&mut rt, copy);
    assert_eq!(root.children[0].text.as_deref(), Some("2"));
}

#[test]
fn input_state_methods_and_cx_bind_keys() {
    let home = TempDir::new().unwrap();
    let mut rt = runtime(&home);
    write(
        home.path(),
        "mods/inp/main.js",
        r#"import { View, div } from "gpui-kit";
import { InputState, Input } from "gpui-base";
export default class M extends View {
  init(props, cx) {
    this.s = InputState.new({ value: "héllo" });
    this.log = [];
    this.s.on("change", (_e, cx) => this.log.push("change"));
    this.s.set_selected_range({ start: 1, end: 5 });
    this.s.replace("EY");
    this.v1 = this.s.value();
    this.s.focus();
    this.f1 = this.s.is_focused();
    this.s.blur();
    this.n = cx.bind_keys([{ keystroke: "ctrl-shift-m", action: "mod.open:x" }, { keystroke: "escape", action: "close", context: "Menu" }]);
  }
  render(cx) { return Input.new(this.s).child(`${this.v1}|${this.f1}|${this.s.is_focused()}|${this.n}|${JSON.stringify(this.s.selected_range())}`); }
}
"#,
    );
    let copy = rt.open("inp", serde_json::json!({})).unwrap();
    let root = tree(&mut rt, copy);
    assert!(errors(&rt).is_empty(), "{:?}", rt.diags());
    assert_eq!(
        root.children[0].text.as_deref(),
        Some(r#"hEY|true|false|2|{"start":3,"end":3}"#)
    );
    let st = root
        .input
        .as_ref()
        .unwrap()
        .downcast_ref::<InputStateData>()
        .unwrap()
        .clone();
    assert_eq!(st.handlers("change").count(), 1);
    let kb = kit::key_bindings(rt.context());
    assert_eq!(kb.len(), 2);
    assert_eq!(
        (kb[1].action.as_str(), kb[1].context.as_deref(), kb[1].copy),
        ("close", Some("Menu"), copy)
    );
}

#[test]
fn methods_tsv_names_are_all_known() {
    // our method-usage table, generated from the reference corpus; committed under fixtures/
    let tsv = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ref/methods.tsv");
    let src = std::fs::read_to_string(&tsv).unwrap_or_else(|e| panic!("{}: {e}", tsv.display()));
    let known: BTreeSet<&str> = METHODS.iter().copied().collect();
    let mut missing = Vec::new();
    for line in src.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        // name, PX, defaults, FRAME, EX, declared-on, line, signature
        if f.len() < 6 || !f[5].split(',').any(|d| d == "NativeElement") {
            continue;
        }
        let used_p0_p1 = f[1] != "0" || f[2] != "0";
        if used_p0_p1 && !known.contains(f[0]) {
            missing.push(f[0]);
        }
    }
    assert!(
        missing.is_empty(),
        "NativeElement methods used by PX/defaults but not implemented: {missing:?}"
    );
}

// ------------------------------------------------------------------------------------------------ corpus

/// Copies every mod dir (`<src>/<name>/main.js`) into `<home>/mods/`.
fn copy_mods(src: &Path, home: &Path, names: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(src) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("main.js").is_file())
        .collect();
    dirs.sort();
    for d in dirs {
        let name = d.file_name().unwrap().to_string_lossy().to_string();
        copy_dir(&d, &home.join("mods").join(&name));
        names.push(name);
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// Props the host would pass to overlay / header mods (INVENTORY §2.3 "Host-driven mod contracts").
fn props_for(name: &str) -> serde_json::Value {
    use serde_json::json;
    match name {
        "menu" => {
            json!({"tab": "pane", "target": {"pane": "p1", "terminal": "t1"}, "overlay": "o1"})
        }
        "toast" | "company-toast" => {
            json!({"title": "Hello", "body": "body", "level": "info", "overlay": "o1"})
        }
        "prompt" => {
            json!({"title": "Name", "hint": "", "value": "", "command": {"name": "space.rename", "args": {}}, "overlay": "o1"})
        }
        "confirm" => {
            json!({"title": "Sure?", "detail": "", "command": {"name": "space.close", "args": {}}, "overlay": "o1"})
        }
        "worktree" => json!({"space": "s1", "action": "new", "overlay": "o1"}),
        "pane" | "company-pane" | "peek" => {
            json!({"pane": "p1", "terminal": "t1", "overlay": "o1"})
        }
        _ => json!({"overlay": "o1"}),
    }
}

/// Opens every Pixel HQ + herdr-app default mod and builds its first render tree.
fn render_corpus(populated: bool) {
    // The local reference copies (harness/ref, complete) when present, else the committed fixture copy (h15).
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let reference = crate_dir.join("../../harness/ref");
    let root = if reference.join("px/mods").is_dir() && reference.join("app/defaults/mods").is_dir()
    {
        reference
    } else {
        crate_dir.join("tests/fixtures/ref")
    };
    eprintln!("corpus: {}", root.display());
    let home = TempDir::new().unwrap();
    let mut names = Vec::new();
    copy_mods(&root.join("px/mods"), home.path(), &mut names);
    copy_mods(&root.join("app/defaults/mods"), home.path(), &mut names);
    if names.is_empty() {
        // Fall back to the vendored defaults shipped in the crate.
        copy_mods(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("defaults/mods"),
            home.path(),
            &mut names,
        );
    }
    assert!(!names.is_empty(), "no mods found");
    let mut rt = runtime(&home);
    if populated {
        rt.context()
            .eval(Source::from_bytes(POPULATED.as_bytes()))
            .expect("fake data");
    }
    let mut report = Vec::new();
    let mut failures = Vec::new();
    for name in &names {
        let copy = match rt.open(name, props_for(name)) {
            Ok(c) => c,
            Err(d) => {
                failures.push(format!("{name}: open: {d}"));
                continue;
            }
        };
        rt.tick(1);
        let v = match rt.render(copy) {
            Ok(v) => v,
            Err(d) => {
                failures.push(format!("{name}: render: {d}"));
                continue;
            }
        };
        match take_root(&v, copy, rt.context()) {
            Ok(el) => report.push(format!("{name}: {} nodes", el.count())),
            Err(e) => failures.push(format!("{name}: tree: {e}")),
        }
    }
    eprintln!(
        "populated={populated}: {} mods rendered:\n  {}",
        report.len(),
        report.join("\n  ")
    );
    let unknown = kit::unknown_methods(rt.context());
    let errs: Vec<String> = errors(&rt).iter().map(|d| d.to_string()).collect();
    for d in rt.diags().iter().filter(|d| !d.is_error()) {
        eprintln!("  diag: {d}");
    }
    assert!(
        failures.is_empty(),
        "render failures:\n{}",
        failures.join("\n")
    );
    assert!(unknown.is_empty(), "unknown-method diags: {unknown:?}");
    assert!(errs.is_empty(), "error diags:\n{}", errs.join("\n"));
    assert_eq!(report.len(), names.len());
}

#[test]
fn first_render_of_every_pixel_hq_and_default_mod() {
    render_corpus(false);
}

#[test]
fn first_render_of_every_mod_with_one_space_and_agent() {
    render_corpus(true);
}
