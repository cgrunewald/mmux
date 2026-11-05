//! h07 render: element tree → taffy → DisplayList; text, svg subset, motion.
//! Trees are built by real gpui-kit JS (kit + runtime) in a temp app home; text is measured with `MonoMeasure`
//! (size 10 → 6 px advance, 12.5 px line). Goldens: `tests/golden/render_*.json` (UPDATE_GOLDEN=1 rewrites).

use std::path::{Path, PathBuf};
use std::time::Instant;

use boa_engine::{Context, JsValue, NativeFunction, Source};
use mmux_herdr::js::runtime::{copy_props, current_copy, Runtime};
use mmux_herdr::kit::element::{take_root, Element};
use mmux_herdr::kit::parse::Easing;
use mmux_herdr::kit::{self};
use mmux_herdr::render::motion::{ease, frames_index, loop_value, spin_deg};
use mmux_herdr::render::svg::{parse, PathCmd};
use mmux_herdr::render::{
    Assets, FrameInfo, NoHost, RenderCx, RenderHost, Scene, TextDefaults, UiState,
};
use mmux_herdr::{DisplayItem, Home, MonoMeasure, Paint, Rect, Rgba};
use tempfile::TempDir;

// ------------------------------------------------------------------------------------------------ harness

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

const FAKE_HERDR: &str = r##"(() => {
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

/// A populated office: several spaces and agents so Pixel HQ's office draws its crew.
const POPULATED: &str = r##"globalThis.__fakeHerdr = (() => {
  const program = { key: "claude", name: "Claude", icon: "icons/claude.svg", tint: true, tile: null, color: "#d97757", shell: false, agent: true };
  const N = 6;
  const spaces = [], agents = [], panes = [], terminals = [];
  const statuses = ["working", "blocked", "idle", "done", "working", "idle"];
  for (let i = 0; i < N; i++) {
    const tab = { id: `s${i}:t`, index: 0, name: "main", named: false, active: i === 0, status: statuses[i], panes: 1, zoomed: false,
      settled: false, settled_at: null, changed_at: 1000, working_since: 1000 };
    spaces.push({ id: `s${i}`, index: i, name: `proj${i}`, named: true, folder: `/Users/test/proj${i}`, machine: null, branch: "main",
      active: i === 0, status: statuses[i], tabs: [tab], workspace: "w1" });
    agents.push({ address: `t${i}`, pane: `p${i}`, space: `s${i}`, space_name: `proj${i}`, tab: `s${i}:t`, tab_index: 0, tab_name: "main",
      status: statuses[i], since: 1000, app: "claude", program, title: "Claude Code", pane_name: "claude", seq: i, pinned: false, focused: i === 0 });
    panes.push({ pane: `p${i}`, terminal: `t${i}`, tab: `s${i}:t`, title: "Claude Code", name: "claude", cwd: `/Users/test/proj${i}`, branch: "main",
      status: statuses[i], app: "claude", program, focused: i === 0, zoomed: false, movable: true, scroll: null, program_background: null });
    terminals.push({ address: `t${i}`, state: "live", name: "claude", status: statuses[i], program, parent: null, machine: null,
      labels: { "agent.model": "opus" }, selection: null });
  }
  return { machines: [{ name: null, layout: "ready" }], spaces, agents, panes, terminals,
    focused: { space: "s0", tab: "s0:t", pane: "p0", terminal: "t0", shown: "t0", agent: "t0", cwd: "/Users/test/proj0", selection: null } };
})();"##;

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

fn runtime(home: &Path) -> Runtime {
    let mut rt = Runtime::new(&Home::new(home)).expect("runtime builds");
    rt.set_watch_interval(0);
    kit::register(&mut rt).expect("kit registers");
    fake_herdr(&mut rt);
    rt
}

/// Opens a one-off mod whose render body is `body`; returns (copy, first tree).
fn open_body(rt: &mut Runtime, home: &Path, name: &str, body: &str) -> (u64, Element) {
    write(
        home,
        &format!("mods/{name}/main.js"),
        &format!(
            "import {{ View, div, svg, image }} from \"gpui-kit\";\n\
             import {{ h_flex, v_flex, ScrollHandle, VirtualListScrollHandle, v_virtual_list }} from \"gpui-base\";\n\
             export default class M extends View {{\n  init(props, cx) {{ this.scroll = ScrollHandle.new(); this.vscroll = VirtualListScrollHandle.new(); globalThis.__view = this; this.n = 0; }}\n  render(cx) {{\n{body}\n  }}\n}}\n"
        ),
    );
    let copy = rt
        .open(name, serde_json::json!({}))
        .unwrap_or_else(|d| panic!("open {name}: {d}"));
    let el = tree(rt, copy);
    (copy, el)
}

fn tree(rt: &mut Runtime, copy: u64) -> Element {
    let v = rt.render(copy).unwrap_or_else(|d| panic!("render: {d}"));
    take_root(&v, copy, rt.context()).unwrap_or_else(|e| panic!("take_root: {e}"))
}

fn defaults() -> TextDefaults {
    TextDefaults {
        color: Rgba(200, 200, 200, 255),
        size: 10.0,
        family: "Mono".into(),
    }
}

struct Fx {
    _dir: TempDir,
    home: PathBuf,
    rt: Runtime,
    assets: Assets,
    ui: UiState,
    text: TextDefaults,
}

impl Fx {
    fn new() -> Fx {
        let dir = TempDir::new().unwrap();
        let home = dir.path().to_path_buf();
        let rt = runtime(&home);
        Fx {
            assets: Assets::new(&home),
            _dir: dir,
            home,
            rt,
            ui: UiState::default(),
            text: defaults(),
        }
    }

    /// Scene for a mod body.
    fn scene(&mut self, name: &str, body: &str) -> (u64, Scene) {
        let home = self.home.clone();
        let (copy, el) = open_body(&mut self.rt, &home, name, body);
        (copy, Scene::new(el))
    }

    /// One frame with the JS runtime as host.
    fn frame(
        &mut self,
        scene: &mut Scene,
        region: Rect,
        now: u64,
    ) -> (Vec<DisplayItem>, FrameInfo) {
        let mut out = Vec::new();
        let mut cx = RenderCx {
            measure: &MonoMeasure,
            assets: &mut self.assets,
            ui: &mut self.ui,
            host: &mut self.rt as &mut dyn RenderHost,
            text: &self.text,
            now_ms: now,
        };
        let info = scene.frame(region, &mut cx, &mut out);
        (out, info)
    }
}

const R: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);

fn golden(name: &str, items: &[DisplayItem]) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("render_{name}.json"));
    let got = serde_json::to_string_pretty(items).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() || !path.exists() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        got,
        want,
        "golden {} differs (UPDATE_GOLDEN=1 to accept)",
        path.display()
    );
}

fn rects(items: &[DisplayItem]) -> Vec<(Rect, Option<Paint>)> {
    items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, fill, .. } => Some((*rect, fill.clone())),
            _ => None,
        })
        .collect()
}

fn texts(items: &[DisplayItem]) -> Vec<(Rect, String)> {
    items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Text { rect, text, .. } => Some((*rect, text.clone())),
            _ => None,
        })
        .collect()
}

fn solid(hex: &str) -> Option<Paint> {
    Some(Paint::Solid(Rgba::parse(hex).unwrap()))
}

// ------------------------------------------------------------------------------------------------ goldens

#[test]
fn golden_flex() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "flex",
        r##"return div().size_full().p(8).bg("#101010").child(
             h_flex().gap(4).p(2).bg("#202020").border_1().border_color("#ff0000").rounded(4)
               .child(div().size(20).bg("#00ff00"))
               .child(div().w(30).h(10).bg("#0000ff"))
               .child(div().flex_1().h(6).bg("#ffffff"))
               .child("hi"))"##,
    );
    let (items, info) = fx.frame(&mut s, R, 0);
    golden("flex", &items);
    let r = rects(&items);
    // root fills the region; row is inset by root padding; children laid out with border+padding+gap
    assert_eq!(r[0], (Rect::new(0.0, 0.0, 200.0, 100.0), solid("#101010")));
    assert_eq!(r[1].0, Rect::new(8.0, 8.0, 184.0, 26.0));
    assert_eq!(r[2], (Rect::new(11.0, 11.0, 20.0, 20.0), solid("#00ff00")));
    assert_eq!(
        r[3],
        (Rect::new(35.0, 16.0, 30.0, 10.0), solid("#0000ff")),
        "h_flex centers items"
    );
    // flex_1 takes what is left after "hi" (2 chars × 6 px) and the gaps
    assert_eq!(r[4].0, Rect::new(69.0, 18.0, 104.0, 6.0));
    assert_eq!(
        texts(&items),
        vec![(Rect::new(177.0, 15.0, 12.0, 12.0), "hi".into())]
    );
    assert_eq!(info.next_wake_ms, None, "nothing moves");
}

#[test]
fn golden_absolute() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "abs",
        r##"return div().relative().size_full()
             .child(div().absolute().left(10).top(20).size(5).bg("#ff0000"))
             .child(div().absolute().right(0).bottom(0).w(50).h(10).bg("#00ff00"))
             .child(div().absolute().left("50%").top(0).w("10%").h(4).bg("#0000ff"))"##,
    );
    let (items, _) = fx.frame(&mut s, R, 0);
    golden("absolute", &items);
    let r = rects(&items);
    assert_eq!(r[0].0, Rect::new(10.0, 20.0, 5.0, 5.0));
    assert_eq!(r[1].0, Rect::new(150.0, 90.0, 50.0, 10.0));
    assert_eq!(r[2].0, Rect::new(100.0, 0.0, 20.0, 4.0));
}

#[test]
fn golden_truncate() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "trunc",
        r##"return v_flex().w(60)
             .child(div().truncate().child("abcdefghijklmnop"))
             .child(h_flex().w(60).child(div().w(20).h(4)).child(div().flex_1().truncate().child("0123456789")))
             .child(div().child("wrap me please"))
             .child(div().w(30).line_height(2).child("ab"))"##,
    );
    let (items, _) = fx.frame(&mut s, R, 0);
    golden("truncate", &items);
    let t = texts(&items);
    // 60 px / 6 px = 10 chars: 9 + "…"
    assert_eq!(
        t[0],
        (Rect::new(0.0, 0.0, 60.0, 13.0), "abcdefghi…".into()),
        "taffy rounds 12.5"
    );
    // a truncating flex item shrinks to 40 px → 6 chars incl. the ellipsis
    assert_eq!(t[1].1, "01234…");
    assert_eq!(t[1].0.w, 40.0);
    // wrapping text keeps its string and grows in height (14 chars / 10 per row = 2 rows)
    assert_eq!(t[2].1, "wrap me please");
    assert_eq!(t[2].0.h, 25.0);
    // line_height(2) multiplier: one row of 20 px
    assert_eq!(t[3].0.h, 20.0);
    let lh = items.iter().find_map(|i| match i {
        DisplayItem::Text {
            text,
            line_height,
            truncate,
            ..
        } if text == "ab" => Some((*line_height, *truncate)),
        _ => None,
    });
    assert_eq!(lh, Some((20.0, false)));
}

#[test]
fn golden_scroll() {
    let mut fx = Fx::new();
    let body = r##"return div().id("list").size(100).p(5).overflow_y_scrollbar().mode("always").track_scroll(this.scroll)
             .children([0,1,2,3,4,5,6,7,8,9].map(i => div().h(20).bg(i % 2 ? "#111111" : "#222222")))"##;
    let (_, mut s) = fx.scene("scroll", body);
    let key = format!("{}/list", s.node(s.root().unwrap()).unwrap().el.copy);
    assert_eq!(s.root().and_then(|r| s.node(r)).unwrap().key, key);
    fx.ui.scroll.insert(key.clone(), (0.0, 30.0));
    let (items, _) = fx.frame(&mut s, R, 0);
    golden("scroll", &items);
    // clip = padding box, children shifted up by the offset
    assert_eq!(
        items[0],
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            radius: Default::default()
        }
    );
    let r = rects(&items);
    // child 0 (5 - 30 = -25 .. -5) is scrolled out of the clip and culled; child 1 is first
    assert_eq!(r[0].0, Rect::new(5.0, 25.0 - 30.0, 90.0, 20.0));
    assert_eq!(r.len(), 6 + 1, "children 1..=6 visible, plus the thumb");
    let sb = s.node(s.root().unwrap()).unwrap().scroll.unwrap();
    assert_eq!(sb.content, (100.0, 210.0));
    assert_eq!(sb.offset, (0.0, 30.0));
    // thumb (mode always): 100*100/210 ≈ 47.6 long, 30/110 of the way
    let thumb = r.last().unwrap().0;
    assert!((thumb.h - 100.0 * 100.0 / 210.0).abs() < 0.01, "{thumb:?}");
    assert_eq!(*items.last().unwrap(), DisplayItem::PopClip);
    // the handle sees the laid-out position
    let y = fx
        .rt
        .context()
        .eval(Source::from_bytes("[__view.scroll.offset().y, __view.scroll.content_size().height, __view.scroll.viewport_size().height]".as_bytes()))
        .unwrap()
        .to_json(fx.rt.context())
        .unwrap();
    assert_eq!(y, Some(serde_json::json!([30, 210, 100])));
    // offsets clamp at the end; scroll_by stops there
    let root = s.root().unwrap();
    assert!(s.scroll_by(root, 0.0, 1000.0, &mut fx.ui));
    assert_eq!(fx.ui.scroll[&key], (0.0, 110.0));
    assert!(!s.scroll_by(root, 0.0, 10.0, &mut fx.ui));
    fx.ui.scroll.insert(key.clone(), (0.0, 5000.0));
    fx.frame(&mut s, R, 0);
    assert_eq!(fx.ui.scroll[&key], (0.0, 110.0));
    // scroll_to_item from JS reveals child 9 (bottom 210 → offset 110), consumed once
    fx.ui.scroll.insert(key.clone(), (0.0, 0.0));
    fx.rt
        .context()
        .eval(Source::from_bytes(
            "__view.scroll.scroll_to_item(9)".as_bytes(),
        ))
        .unwrap();
    fx.frame(&mut s, R, 0);
    assert_eq!(fx.ui.scroll[&key], (0.0, 110.0));
}

#[test]
fn golden_clip() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "clip",
        r##"return div().size(50).rounded(10).border_1().border_color("#ffffff").overflow_hidden().bg("#000000")
             .child(div().w(100).h(10).bg("#ff0000"))
             .child(div().absolute().left(200).top(0).size(10).bg("#00ff00"))
             .child(div().border_b(2).border_color("#0000ff").h(10))"##,
    );
    let (items, _) = fx.frame(&mut s, R, 0);
    golden("clip", &items);
    // rounded clip inside the border, radius reduced by the border width
    assert!(items.iter().any(|i| *i
        == DisplayItem::PushClip {
            rect: Rect::new(1.0, 1.0, 48.0, 48.0),
            radius: mmux_herdr::Corners::all(9.0)
        }));
    // the child outside the clip is culled; the overflowing one is kept (the app clips it)
    let r = rects(&items);
    assert!(r.iter().any(|(_, f)| *f == solid("#ff0000")));
    assert!(!r.iter().any(|(_, f)| *f == solid("#00ff00")));
    // a one-sided border is a thin rect at the bottom edge
    assert!(
        r.contains(&(Rect::new(1.0, 19.0, 48.0, 2.0), solid("#0000ff"))),
        "{r:?}"
    );
    // the uniform border rides on the box
    match &items[0] {
        DisplayItem::Rect { border, radius, .. } => {
            assert_eq!(*border, Some((1.0, Rgba(255, 255, 255, 255))));
            assert_eq!(radius.tl, 10.0);
        }
        other => panic!("{other:?}"),
    }
}

// ------------------------------------------------------------------------------------------------ state

#[test]
fn hover_and_active_styles_merge_and_hit_test() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.scene(
        "hover",
        r##"return div().id("root").size_full().bg("#000000")
             .child(div().id("btn").size(20).bg("#111111").cursor_pointer().hover(s => s.bg("#222222")).active(s => s.bg("#333333")))
             .child(div().id("box").absolute().left(50).top(0).size(30).overflow_hidden()
               .child(div().id("inner").absolute().left(20).top(0).size(30).bg("#444444")))"##,
    );
    let (items, _) = fx.frame(&mut s, R, 0);
    assert!(rects(&items).iter().any(|(_, f)| *f == solid("#111111")));
    // hit test: innermost first, up to the root
    let chain = s.hit_test(5.0, 5.0);
    let keys: Vec<&str> = chain
        .iter()
        .map(|i| s.node(*i).unwrap().key.as_str())
        .collect();
    assert_eq!(
        keys,
        vec![format!("{copy}/btn").as_str(), &format!("{copy}/root")]
    );
    assert_eq!(s.cursor(&chain), mmux_herdr::CursorKind::Pointer);
    // the clipped part of "inner" (x ≥ 80) is not hittable; the visible part is
    let k = |chain: Vec<usize>| s.node(chain[0]).unwrap().key.clone();
    assert_eq!(k(s.hit_test(75.0, 5.0)), format!("{copy}/inner"));
    assert_eq!(k(s.hit_test(85.0, 5.0)), format!("{copy}/root"));
    // hover → hover bg; active wins over hover
    fx.ui.hovered.insert(format!("{copy}/btn"));
    let (items, _) = fx.frame(&mut s, R, 0);
    assert!(rects(&items).iter().any(|(_, f)| *f == solid("#222222")));
    fx.ui.active = Some(format!("{copy}/btn"));
    let (items, _) = fx.frame(&mut s, R, 0);
    assert!(rects(&items).iter().any(|(_, f)| *f == solid("#333333")));
    assert!(s.hit_test(150.0, 99.0).len() == 1);
    assert!(s.hit_test(250.0, 5.0).is_empty());
}

#[test]
fn virtual_list_renders_only_the_visible_range() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "vlist",
        r##"globalThis.__ranges = [];
           return v_flex().size_full().child(
             v_virtual_list("rows", 1000, 20, i => "k" + i, (range) => {
               globalThis.__ranges.push([range.start, range.end]);
               const out = [];
               for (let i = range.start; i < range.end; i++) out.push(div().child("row " + i));
               return out;
             }).h(100).track_scroll(this.vscroll))"##,
    );
    let (items, info) = fx.frame(&mut s, R, 0);
    assert_eq!(info.layouts, 2, "materializing items re-runs layout");
    let t = texts(&items);
    assert_eq!(t.len(), 5);
    assert_eq!(t[0], (Rect::new(0.0, 0.0, 200.0, 13.0), "row 0".into()));
    assert_eq!(t[4].0.y, 80.0);
    // scroll by 210 → rows 10..16 (row 10 is 10 px above the top)
    let list = s
        .find(&format!(
            "{}/rows",
            s.node(s.root().unwrap()).unwrap().el.copy
        ))
        .unwrap();
    assert!(s.scroll_by(list, 0.0, 210.0, &mut fx.ui));
    let (items, _) = fx.frame(&mut s, R, 0);
    let t = texts(&items);
    assert_eq!(t.first().unwrap().1, "row 10");
    assert_eq!(t.first().unwrap().0.y, -10.0);
    assert_eq!(t.len(), 6);
    // a still frame does not call JS again
    fx.frame(&mut s, R, 0);
    let ranges = fx
        .rt
        .context()
        .eval(Source::from_bytes("__ranges".as_bytes()))
        .unwrap()
        .to_json(fx.rt.context())
        .unwrap();
    assert_eq!(ranges, Some(serde_json::json!([[0, 5], [10, 16]])));
    let sb = s.node(list).unwrap().scroll.unwrap();
    assert_eq!(sb.content.1, 20000.0);
    // scroll_to_bottom via the handle
    fx.rt
        .context()
        .eval(Source::from_bytes(
            "__view.vscroll.scroll_to_bottom()".as_bytes(),
        ))
        .unwrap();
    let (items, _) = fx.frame(&mut s, R, 0);
    assert_eq!(texts(&items).last().unwrap().1, "row 999");
    // hit testing reaches the materialized rows
    let chain = s.hit_test(5.0, 95.0);
    assert!(
        s.node(chain[0]).unwrap().key.contains("[999]"),
        "{}",
        s.node(chain[0]).unwrap().key
    );
}

// ------------------------------------------------------------------------------------------------ svg

fn svg_files() -> Vec<PathBuf> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let reference = crate_dir.join("../../harness/ref");
    let root = if reference.join("px/mods").is_dir() {
        reference
    } else {
        crate_dir.join("tests/fixtures")
    };
    let mut out = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "svg") {
                out.push(p);
            }
        }
    }
    walk(&root, &mut out);
    out.sort();
    out
}

#[test]
fn every_reference_svg_parses() {
    let files = svg_files();
    assert!(files.len() >= 20, "found {} svgs", files.len());
    let mut empty = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let p = parse(&src).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert!(p.view_box.w > 0.0 && p.view_box.h > 0.0, "{}", f.display());
        for path in &p.paths {
            assert!(
                matches!(path.cmds[0], PathCmd::MoveTo(..)),
                "{}",
                f.display()
            );
            for c in &path.cmds {
                let ok = match *c {
                    PathCmd::MoveTo(a, b) | PathCmd::LineTo(a, b) => a.is_finite() && b.is_finite(),
                    PathCmd::QuadTo(a, b, c, d) => [a, b, c, d].iter().all(|v| v.is_finite()),
                    PathCmd::CubicTo(a, b, c, d, e, g) => {
                        [a, b, c, d, e, g].iter().all(|v| v.is_finite())
                    }
                    PathCmd::Close => true,
                };
                assert!(ok, "{}: non-finite {c:?}", f.display());
            }
        }
        if p.paths.is_empty() {
            empty.push(f.file_name().unwrap().to_string_lossy().to_string());
        }
    }
    // only the raster-only layout preview (an <image>) has no vector shapes
    assert!(
        empty.iter().all(|n| n == "pixel-hq.svg"),
        "no shapes in: {empty:?}"
    );
    eprintln!("{} svgs parsed", files.len());
}

#[test]
fn svg_subset_shapes() {
    // pixel-spinner style: currentColor rects with per-shape opacity
    let p = parse(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="currentColor">
      <rect x="7" y="1" width="2" height="2" opacity="1.0" /><rect x="11" y="2" width="2" height="2" opacity="0.85" /></svg>"#).unwrap();
    assert_eq!(p.view_box, Rect::new(0.0, 0.0, 16.0, 16.0));
    assert_eq!(p.paths.len(), 2);
    assert_eq!(
        p.paths[0].cmds,
        vec![
            PathCmd::MoveTo(7.0, 1.0),
            PathCmd::LineTo(9.0, 1.0),
            PathCmd::LineTo(9.0, 3.0),
            PathCmd::LineTo(7.0, 3.0),
            PathCmd::Close
        ]
    );
    assert_eq!(p.paths[1].opacity, 0.85);
    assert_eq!(p.paths[0].fill, Some(Rgba::BLACK));
    // lucide style: stroke currentColor on the root, fill none, arcs and relative commands
    let p = parse(r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/><path d="M3 3a9 9 0 0 1 18 0"/></svg>"#).unwrap();
    assert_eq!(p.paths.len(), 3);
    assert!(p
        .paths
        .iter()
        .all(|x| x.fill.is_none() && x.stroke == Some((2.0, Rgba::BLACK))));
    // the circle passes through its 4 extreme points
    let ends: Vec<(f32, f32)> = p.paths[0]
        .cmds
        .iter()
        .filter_map(|c| match c {
            PathCmd::CubicTo(_, _, _, _, x, y) => Some((*x, *y)),
            _ => None,
        })
        .collect();
    for (x, y) in [(12.0, 22.0), (2.0, 12.0), (12.0, 2.0), (22.0, 12.0)] {
        assert!(
            ends.iter()
                .any(|(a, b)| (a - x).abs() < 1e-3 && (b - y).abs() < 1e-3),
            "{x},{y} in {ends:?}"
        );
    }
    // relative m + implicit l
    assert_eq!(
        p.paths[1].cmds,
        vec![
            PathCmd::MoveTo(9.0, 12.0),
            PathCmd::LineTo(11.0, 14.0),
            PathCmd::LineTo(15.0, 10.0)
        ]
    );
    // a half circle arc ends at (21,3) through the top (12,-6)
    let last = *p.paths[2].cmds.last().unwrap();
    assert!(
        matches!(last, PathCmd::CubicTo(_, _, _, _, x, y) if (x - 21.0).abs() < 1e-3 && (y - 3.0).abs() < 1e-3)
    );
    // transforms + groups + inherited fill + gradients by first stop + packed numbers/flags
    let p = parse(r##"<svg width="10" height="10"><defs><linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs>
      <g fill="#00ff00" transform="translate(1 2)"><rect width="1" height="1" transform="scale(2)"/></g>
      <rect width="1" height="1" fill="url(#g)"/><path d="M0 0a1 1 0 011 1l.5.5z"/><text>x</text></svg>"##).unwrap();
    assert_eq!(p.view_box, Rect::new(0.0, 0.0, 10.0, 10.0));
    assert_eq!(p.paths.len(), 3);
    assert_eq!(p.paths[0].fill, Some(Rgba(0, 255, 0, 255)));
    assert_eq!(p.paths[0].cmds[2], PathCmd::LineTo(3.0, 4.0));
    assert_eq!(p.paths[1].fill, Some(Rgba(255, 0, 0, 255)));
    assert!(
        matches!(p.paths[2].cmds[2], PathCmd::LineTo(x, y) if x == 1.5 && y == 1.5),
        "{:?}",
        p.paths[2].cmds
    );
    // garbage is an error, not a panic
    assert!(parse("<html></html>").is_err());
    assert!(parse("<svg width=\"1").is_err());
}

#[test]
fn svg_icons_draw_tinted_and_spin() {
    let mut fx = Fx::new();
    let src = svg_files()
        .into_iter()
        .find(|p| p.ends_with("company-agents/pixel-spinner.svg"))
        .expect("pixel-spinner.svg in the reference corpus");
    write(
        &fx.home,
        "mods/icons/spin.svg",
        &std::fs::read_to_string(src).unwrap(),
    );
    let (_, mut s) = fx.scene(
        "icons",
        r##"return h_flex().text_color("#ff8800")
             .child(svg("mods/icons/spin.svg").size(16).spin(1000))
             .child(svg("mods/icons/spin.svg"))
             .child(svg("mods/icons/missing.svg").size(8))"##,
    );
    let (items, info) = fx.frame(&mut s, R, 250);
    let svgs: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Svg {
                rect,
                paths,
                tint,
                rotate_deg,
                ..
            } => Some((*rect, paths.paths.len(), *tint, *rotate_deg)),
            _ => None,
        })
        .collect();
    assert_eq!(svgs.len(), 2, "missing svg draws nothing");
    assert_eq!(
        svgs[0],
        (
            Rect::new(0.0, 0.0, 16.0, 16.0),
            8,
            Some(Rgba(255, 136, 0, 255)),
            90.0
        )
    );
    // no size → intrinsic 16×16, no rotation
    assert_eq!(svgs[1].0, Rect::new(16.0, 0.0, 16.0, 16.0));
    assert_eq!(svgs[1].3, 0.0);
    assert_eq!(info.next_wake_ms, Some(33));
    let diags = fx.assets.take_diags();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].msg.contains("missing.svg"));
    fx.frame(&mut s, R, 300);
    assert!(fx.assets.take_diags().is_empty(), "reported once");
}

/// `image("x.svg")` (pasture's meadow and sheep): ImageIO decodes no SVG, so the engine draws it as an untinted
/// `Svg` item in its own colors; a png stays an `Image`.
#[test]
fn image_of_an_svg_file_draws_as_svg_in_its_own_colors() {
    let mut fx = Fx::new();
    let meadow = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ref/ex/pasture/mods/pasture/meadow.svg");
    write(
        &fx.home,
        "mods/pasture/meadow.svg",
        &std::fs::read_to_string(meadow).unwrap(),
    );
    let (_, mut s) = fx.scene(
        "pasture",
        r##"return div().relative().size_full().text_color("#ff8800")
             .child(image("mods/pasture/meadow.svg").absolute().size_full())
             .child(image("mods/pasture/gone.SVG").size(10))
             .child(image("mods/pasture/photo.png").size(10))"##,
    );
    let (items, _) = fx.frame(&mut s, R, 0);
    let svgs: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Svg { rect, paths, tint, .. } => Some((*rect, paths.paths.len(), *tint)),
            _ => None,
        })
        .collect();
    assert_eq!(svgs.len(), 1, "the meadow; an svg that does not load draws nothing (not an Image)");
    assert_eq!(svgs[0].0, R);
    assert!(svgs[0].1 > 10, "sky, sun, clouds, hills, fence");
    assert_eq!(svgs[0].2, None, "own colors, not the text color");
    let images: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Image { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(images, vec![fx.home.join("mods/pasture/photo.png")]);
}

// ------------------------------------------------------------------------------------------------ motion

#[test]
fn easing_curves() {
    for e in [
        Easing::Linear,
        Easing::EaseIn,
        Easing::EaseOut,
        Easing::EaseInOut,
    ] {
        assert_eq!(ease(e, 0.0), 0.0);
        assert!((ease(e, 1.0) - 1.0).abs() < 1e-5);
    }
    assert_eq!(ease(Easing::Linear, 0.3), 0.3);
    // CSS cubic-bezier reference values
    assert!((ease(Easing::EaseInOut, 0.5) - 0.5).abs() < 1e-4);
    assert!(
        (ease(Easing::EaseInOut, 0.25) - 0.1291).abs() < 1e-3,
        "{}",
        ease(Easing::EaseInOut, 0.25)
    );
    assert!(
        (ease(Easing::EaseIn, 0.5) - 0.3153).abs() < 1e-3,
        "{}",
        ease(Easing::EaseIn, 0.5)
    );
    assert!(
        (ease(Easing::EaseOut, 0.5) - 0.6847).abs() < 1e-3,
        "{}",
        ease(Easing::EaseOut, 0.5)
    );
}

#[test]
fn loop_frames_spin_values() {
    // from at t=0, to at period/2, back at period; eased halves
    let v = |t: f64| loop_value(0.2, 1.0, 1000.0, Easing::EaseInOut, t);
    assert_eq!(v(0.0), 0.2);
    assert!((v(500.0) - 1.0).abs() < 1e-5);
    assert!((v(1000.0) - 0.2).abs() < 1e-5);
    assert!((v(250.0) - 0.6).abs() < 1e-4);
    assert!((v(125.0) - (0.2 + 0.8 * 0.1291)).abs() < 1e-3);
    assert!((v(875.0) - v(125.0)).abs() < 1e-4, "symmetric swing");
    assert!((loop_value(0.0, 10.0, 400.0, Easing::Linear, 100.0) - 5.0).abs() < 1e-4);
    // frames cycle
    let idx: Vec<usize> = [0.0, 99.0, 100.0, 250.0, 300.0, 1000.0]
        .iter()
        .map(|t| frames_index(3, 100.0, *t))
        .collect();
    assert_eq!(idx, vec![0, 0, 1, 2, 0, 1]);
    // spin: one turn per ms
    assert_eq!(spin_deg(900.0, 0.0), 0.0);
    assert!((spin_deg(900.0, 225.0) - 90.0).abs() < 1e-4);
    assert!((spin_deg(900.0, 1125.0) - 90.0).abs() < 1e-4);
}

#[test]
fn motion_in_a_scene() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene(
        "motion",
        r##"return div().relative().size_full()
             .child(div().absolute().left(0).top(0).size(10).bg("#ff0000").loop("top", { from: 0, to: 40, period: 1000, easing: "linear" }))
             .child(div().absolute().left(20).top(0).size(10).bg("#00ff00").loop("opacity", { from: 0, to: 1, period: 400 }))
             .child(div().absolute().left(40).top(0).w(10).bg("#0000ff").loop("height", { from: 10, to: 30, period: 200, easing: "linear" }))
             .child(div().absolute().left(60).top(0).frames(["a", "bb", "ccc"], 250))"##,
    );
    let at = |fx: &mut Fx, s: &mut Scene, t: u64| fx.frame(s, R, t);
    let (items, info) = at(&mut fx, &mut s, 0);
    let r = rects(&items);
    assert_eq!(r[0].0.y, 0.0);
    assert_eq!(texts(&items)[0].1, "a");
    assert_eq!(info.next_wake_ms, Some(33), "loops run at ~30 fps");
    let op = |items: &[DisplayItem]| {
        items.iter().find_map(|i| match i {
            DisplayItem::Rect { fill, opacity, .. } if *fill == solid("#00ff00") => Some(*opacity),
            _ => None,
        })
    };
    assert_eq!(op(&items), None, "fully transparent: not emitted");
    let (items, _) = at(&mut fx, &mut s, 100);
    let o = op(&items).unwrap();
    assert!(
        (o - 0.5).abs() < 1e-4,
        "opacity loop at period/4 = mid: {o}"
    );
    // t = 250: top loop is half way up (linear: 250/500·40 = 20); height loop 100% through its 200 ms → back at 10 +
    let (items, _) = at(&mut fx, &mut s, 250);
    let r = rects(&items);
    assert_eq!(r[0].0.y, 20.0);
    assert_eq!(r[0].0.x, 0.0, "only the animated prop moves");
    assert_eq!(
        r[1].0,
        Rect::new(20.0, 0.0, 10.0, 10.0),
        "a sibling keeps its layout"
    );
    assert_eq!(
        r[2].0.h, 20.0,
        "height loop at 50 ms into its period: 10 + 20·(2·50/200)"
    );
    assert_eq!(texts(&items)[0].1, "bb");
    assert_eq!(texts(&items)[0].0.w, 12.0, "frames text is re-measured");
    let (items, _) = at(&mut fx, &mut s, 500);
    assert_eq!(rects(&items)[0].0.y, 40.0);
    assert_eq!(texts(&items)[0].1, "ccc");
    let (items, _) = at(&mut fx, &mut s, 600);
    let o = op(&items).unwrap();
    assert!(
        (o - 1.0).abs() < 1e-4,
        "opacity loop (period 400) at t=600 is at period/2 = to: {o}"
    );
}

#[test]
fn frames_wake_when_only_frames_run() {
    let mut fx = Fx::new();
    let (_, mut s) = fx.scene("frames", r##"return div().frames(["⠋", "⠙", "⠹"], 80)"##);
    let (_, info) = fx.frame(&mut s, R, 30);
    assert_eq!(info.next_wake_ms, Some(50));
    // display:none subtrees do not animate
    let (_, mut s) = fx.scene(
        "hidden",
        r##"return div().child(div().hidden().loop("opacity", {from: 0, to: 1}))"##,
    );
    let (items, info) = fx.frame(&mut s, R, 30);
    assert!(items.is_empty());
    assert_eq!(info.next_wake_ms, None);
}

#[test]
fn transition_animates_a_changed_target_across_renders() {
    let mut fx = Fx::new();
    let (copy, mut s) = fx.scene(
        "trans",
        r##"return div().relative().size_full().child(div().id("dot").absolute().top(0).left(this.n * 100).size(4).bg("#ffffff")
             .transition("left", { duration: 100, easing: "linear" }))"##,
    );
    let x = |items: &[DisplayItem]| rects(items)[0].0.x;
    let (items, info) = fx.frame(&mut s, R, 0);
    assert_eq!(x(&items), 0.0, "first value is not animated");
    assert_eq!(info.next_wake_ms, None);
    fx.rt
        .context()
        .eval(Source::from_bytes("__view.n = 1".as_bytes()))
        .unwrap();
    s.replace(tree(&mut fx.rt, copy));
    let (items, info) = fx.frame(&mut s, R, 1000);
    assert_eq!(x(&items), 0.0);
    assert_eq!(info.next_wake_ms, Some(16));
    let (items, _) = fx.frame(&mut s, R, 1050);
    assert_eq!(x(&items), 50.0);
    let (items, info) = fx.frame(&mut s, R, 1100);
    assert_eq!(x(&items), 100.0);
    assert_eq!(info.next_wake_ms, None, "settled");
}

// ------------------------------------------------------------------------------------------------ corpus + perf

fn corpus_root() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let reference = crate_dir.join("../../harness/ref");
    if reference.join("px/mods").is_dir() && reference.join("app/defaults/mods").is_dir() {
        reference
    } else {
        crate_dir.join("tests/fixtures/ref")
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

fn open_corpus_mod(home: &Path, name: &str) -> Option<(Runtime, u64)> {
    let root = corpus_root();
    let src = [
        root.join("px/mods").join(name),
        root.join("app/defaults/mods").join(name),
    ]
    .into_iter()
    .find(|p| p.join("main.js").is_file())?;
    copy_dir(&src, &home.join("mods").join(name));
    let mut rt = runtime(home);
    rt.context()
        .eval(Source::from_bytes(POPULATED.as_bytes()))
        .expect("fake data");
    let copy = rt.open(name, serde_json::json!({ "overlay": "o1" })).ok()?;
    rt.tick(1);
    Some((rt, copy))
}

/// Every Pixel HQ + default mod's first render goes through layout + paint without panicking.
#[test]
fn corpus_mods_lay_out_and_paint() {
    let root = corpus_root();
    let mut names = Vec::new();
    for d in [root.join("px/mods"), root.join("app/defaults/mods")] {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if e.path().join("main.js").is_file() {
                    names.push(e.file_name().to_string_lossy().to_string());
                }
            }
        }
    }
    names.sort();
    assert!(!names.is_empty());
    let mut report = Vec::new();
    for name in &names {
        let dir = TempDir::new().unwrap();
        let Some((mut rt, copy)) = open_corpus_mod(dir.path(), name) else {
            continue;
        };
        let Ok(v) = rt.render(copy) else { continue };
        let Ok(el) = take_root(&v, copy, rt.context()) else {
            continue;
        };
        let n = el.count();
        let mut scene = Scene::new(el);
        let mut assets = Assets::new(dir.path());
        let mut ui = UiState::default();
        let text = defaults();
        let mut out = Vec::new();
        let mut cx = RenderCx {
            measure: &MonoMeasure,
            assets: &mut assets,
            ui: &mut ui,
            host: &mut rt as &mut dyn RenderHost,
            text: &text,
            now_ms: 0,
        };
        scene.frame(Rect::new(0.0, 0.0, 1200.0, 800.0), &mut cx, &mut out);
        for i in &out {
            if let DisplayItem::Rect { rect, .. } | DisplayItem::Text { rect, .. } = i {
                assert!(
                    rect.x.is_finite() && rect.y.is_finite() && rect.w >= 0.0 && rect.h >= 0.0,
                    "{name}: {i:?}"
                );
            }
        }
        let pushes = out
            .iter()
            .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
            .count();
        let pops = out
            .iter()
            .filter(|i| matches!(i, DisplayItem::PopClip))
            .count();
        assert_eq!(pushes, pops, "{name}: balanced clips");
        report.push(format!("{name}: {n} nodes → {} items", out.len()));
    }
    eprintln!("{}", report.join("\n"));
    assert!(report.len() >= 20, "rendered {} mods", report.len());
}

/// Perf budget: the Pixel HQ office (company-agents, populated) lays out + paints in < 4 ms (release).
#[test]
#[cfg_attr(debug_assertions, ignore = "perf budget is for release builds")]
fn pixel_hq_office_frame_under_4ms() {
    let dir = TempDir::new().unwrap();
    let (mut rt, copy) = open_corpus_mod(dir.path(), "company-agents").expect("company-agents mod");
    let v = rt.render(copy).expect("render");
    let el = take_root(&v, copy, rt.context()).expect("tree");
    let n = el.count();
    let mut moving = 0;
    el.walk(&mut |e| moving += usize::from(!e.motion.is_empty()));
    let mut scene = Scene::new(el);
    let mut assets = Assets::new(dir.path());
    let mut ui = UiState::default();
    let text = defaults();
    let region = Rect::new(0.0, 0.0, 1440.0, 900.0);
    let frame = |t: u64, scene: &mut Scene, assets: &mut Assets, ui: &mut UiState| {
        let mut out = Vec::with_capacity(2048);
        let mut cx = RenderCx {
            measure: &MonoMeasure,
            assets,
            ui,
            host: &mut NoHost,
            text: &text,
            now_ms: t,
        };
        let info = scene.frame(region, &mut cx, &mut out);
        (out.len(), info)
    };
    frame(0, &mut scene, &mut assets, &mut ui); // warm: svg cache, first layout
    let mut worst = 0.0f64;
    let mut total = 0.0f64;
    let runs = 60;
    let mut items = 0;
    for i in 1..=runs {
        let t0 = Instant::now();
        let (k, _) = frame(i * 33, &mut scene, &mut assets, &mut ui);
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        items = k;
        worst = worst.max(dt);
        total += dt;
    }
    // a fresh render result (new tree) every frame is the heavier case
    let t0 = Instant::now();
    let v = rt.render(copy).expect("render");
    let el = take_root(&v, copy, rt.context()).expect("tree");
    let js_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    scene.replace(el);
    frame(5000, &mut scene, &mut assets, &mut ui);
    let rebuild = t1.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "office: {n} nodes ({moving} with motion), {items} items; motion frame avg {:.3} ms, worst {worst:.3} ms; rebuild+frame {rebuild:.3} ms (JS render {js_ms:.1} ms)",
        total / runs as f64
    );
    assert!(n >= 300, "office should be hundreds of nodes, got {n}");
    assert!(
        moving >= 10,
        "the office animates through .loop: {moving} moving nodes"
    );
    let avg = total / runs as f64;
    assert!(avg < 4.0, "avg {avg:.3} ms");
    assert!(rebuild < 4.0, "rebuild+frame {rebuild:.3} ms");
}

/// `Editor` code view tokenizer: CSS selectors / properties / functions / numbers, block comments across lines.
#[test]
fn code_view_tokenizes_css() {
    use mmux_herdr::render::code::{tokenize, LexState, Tok};
    let mut st = LexState::default();
    let toks = |v: Vec<(Tok, String)>| -> Vec<(Tok, String)> {
        v.into_iter().filter(|(_, s)| !s.trim().is_empty()).collect()
    };
    let l1 = toks(tokenize("css", ".grid, a:hover {", &mut st));
    assert_eq!(l1[0], (Tok::Type, ".grid".into()));
    assert!(l1.contains(&(Tok::Type, "a:hover".into())), "{l1:?}");
    let l2 = toks(tokenize("css", "  grid-template-columns: repeat(3, 1fr); /* three", &mut st));
    assert_eq!(l2[0], (Tok::Constant, "grid-template-columns".into()));
    assert!(l2.contains(&(Tok::Function, "repeat".into())), "{l2:?}");
    assert!(l2.contains(&(Tok::Number, "1fr".into())), "{l2:?}");
    assert_eq!(l2.last().unwrap().0, Tok::Comment);
    let l3 = toks(tokenize("css", "  columns */ color: \"x\";", &mut st));
    assert_eq!(l3[0], (Tok::Comment, "  columns */".into()));
    assert!(l3.contains(&(Tok::String, "\"x\"".into())), "{l3:?}");
    let l4 = toks(tokenize("css", "}", &mut st));
    assert_eq!(l4, vec![(Tok::Punctuation, "}".into())]);
    let l5 = toks(tokenize("css", "@media (x) {", &mut st));
    assert_eq!(l5[0], (Tok::Keyword, "@media".into()));
    // a slice that starts inside a rule: `prop: value;` before any `{` is a declaration, not a selector
    let mut st = LexState::default();
    let l6 = toks(tokenize("css", "  flex-direction: column;", &mut st));
    assert_eq!(l6[0], (Tok::Constant, "flex-direction".into()), "{l6:?}");
}

/// Code view spacing: spans advance by their width with spaces counted (measurers may trim them).
#[test]
fn code_view_keeps_indent_and_spaces() {
    use mmux_herdr::render::code::editor_items;
    use mmux_herdr::{DisplayItem, FontSpec, Rect, Rgba, TextMeasure};
    struct Trim;
    impl TextMeasure for Trim {
        fn measure(&self, s: &str, f: &FontSpec, _: Option<f32>) -> (f32, f32) {
            (s.trim().chars().count() as f32 * 10.0, f.size)
        }
    }
    let mut out = Vec::new();
    let opts = serde_json::json!({"language": "css"});
    editor_items(&mut out, &Trim, Rect::new(0.0, 0.0, 800.0, 100.0), "  a: 1 2;", &FontSpec::new("x", 10.0),
        Rgba::WHITE, opts.as_object().unwrap(), 1.0);
    // last match: the gutter's line number `1` comes first
    let x_of = |t: &str| out.iter().rev().find_map(|i| match i {
        DisplayItem::Text { text, rect, .. } if text == t => Some(rect.x),
        _ => None,
    }).unwrap();
    assert_eq!(x_of("1") - x_of("a"), 30.0, "`a: ` is 3 cells");
    assert_eq!(x_of("2") - x_of("1"), 20.0, "the space between 1 and 2 counts");
}
