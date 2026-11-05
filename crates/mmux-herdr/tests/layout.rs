//! h04: layout tree → taffy → frames. Goldens under `tests/golden/layout_*.json` (regenerate with
//! `UPDATE_GOLDEN=1 cargo test -p mmux-herdr --test layout`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use mmux_herdr::formats::layout::{self, Layout, Size};
use mmux_herdr::layout::engine::{LayoutError, DIVIDER_HIT};
use mmux_herdr::layout::{
    compute, BlockContent, DividerRef, Env, Frames, LayoutEngine, LayoutState, PaneNode, PaneTree,
    SplitAxis,
};
use mmux_herdr::{DisplayItem, Home, Paint, Rect, Rgba, Slot};

// ------------------------------------------------------------------------------------------------ helpers

fn reference() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ref");
    assert!(
        p.join("px/layouts/pixel-hq.json").is_file(),
        "tests/fixtures/ref is missing ({})",
        p.display()
    );
    p
}

fn parse(text: &str) -> Layout {
    match layout::parse("layouts/t.json", text) {
        Ok(p) => p.value,
        Err(d) => panic!("layout does not parse: {d:?}"),
    }
}

fn load(rel: &str) -> Layout {
    parse(&fs::read_to_string(reference().join(rel)).unwrap())
}

fn palette() -> BTreeMap<String, Rgba> {
    [
        ("chrome", "#16161a"),
        ("canvas", "#101014"),
        ("background", "#1c1c22"),
        ("surface", "#24242c"),
        ("raised", "#2e2e38"),
        ("border", "#ffffff1a"),
        ("accent", "#7aa2f7"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), Rgba::parse(v).unwrap()))
    .collect()
}

fn frames(l: &Layout, w: f32, h: f32) -> Frames {
    let pal = palette();
    compute(l, &LayoutState::fresh(), &Env::new(w, h, &pal))
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

fn golden(name: &str, f: &Frames) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.json"));
    let got = serde_json::to_string_pretty(f).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &got).unwrap();
        return;
    }
    let want = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "missing golden {} (run with UPDATE_GOLDEN=1)",
            path.display()
        )
    });
    if got != want {
        let line = got
            .lines()
            .zip(want.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        panic!(
            "golden {name} differs at line {}:\n got: {}\nwant: {}",
            line + 1,
            got.lines().nth(line).unwrap_or(""),
            want.lines().nth(line).unwrap_or("")
        );
    }
}

fn two_panes() -> PaneTree {
    PaneTree::new(
        PaneNode::split(
            SplitAxis::Row,
            vec![PaneNode::leaf("p1"), PaneNode::leaf("p2")],
        ),
        Some("p1"),
    )
}

/// A row of children with the given size/min/max JSON fragments, laid out in `w`×100.
fn row_widths(w: f32, extra: &str, kids: &[&str]) -> Vec<f32> {
    let children: Vec<String> = kids
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let sep = if k.is_empty() { "" } else { ", " };
            format!(r#"{{ "id": "c{i}", "type": "block"{sep}{k} }}"#)
        })
        .collect();
    let text = format!(
        r#"{{ "id": "root", "type": "row"{extra}, "children": [{}] }}"#,
        children.join(", ")
    );
    let f = frames(&parse(&text), w, 100.0);
    (0..kids.len())
        .map(|i| f.rect(&format!("c{i}")).map(|r| r.w).unwrap_or(-1.0))
        .collect()
}

// ------------------------------------------------------------------------------------------------ goldens

#[test]
fn golden_pixel_hq_and_main() {
    let pal = palette();
    let panes = two_panes();
    for (name, rel) in [
        ("pixel_hq", "px/layouts/pixel-hq.json"),
        ("main", "app/defaults/layouts/main.json"),
    ] {
        let l = load(rel);
        for (w, h) in [(1440.0, 900.0), (900.0, 600.0)] {
            let env = Env::new(w, h, &pal).with_panes(&panes);
            let f = compute(&l, &LayoutState::fresh(), &env);
            assert!(f.diags.is_empty(), "{name}: {:?}", f.diags);
            golden(&format!("layout_{name}_{w}x{h}"), &f);
        }
    }
}

#[test]
fn pixel_hq_geometry_1440x900() {
    let pal = palette();
    let panes = two_panes();
    let l = load("px/layouts/pixel-hq.json");
    let f = compute(
        &l,
        &LayoutState::fresh(),
        &Env::new(1440.0, 900.0, &pal).with_panes(&panes),
    );
    // root: padding 8, gap 8, divider 0
    assert_eq!(f.rect("root"), Some(r(0.0, 0.0, 1440.0, 900.0)));
    assert_eq!(f.rect("sidebar"), Some(r(8.0, 8.0, 268.0, 884.0)));
    assert_eq!(f.rect("work"), Some(r(284.0, 8.0, 1148.0, 884.0)));
    // sidebar column: brand 46, footer 62, lists = rest (inside the 1 px border)
    assert_eq!(f.rect("brand"), Some(r(9.0, 9.0, 266.0, 46.0)));
    assert_eq!(f.rect("sidebar-footer"), Some(r(9.0, 829.0, 266.0, 62.0)));
    assert_eq!(f.rect("spaces"), Some(r(9.0, 55.0, 266.0, 104.0)));
    assert_eq!(f.rect("agents"), Some(r(9.0, 159.0, 266.0, 670.0)));
    // work column: tabs 42, status 28, gap 8; panel hidden → main fills work-body's padding box
    assert_eq!(f.rect("tabs"), Some(r(284.0, 8.0, 1148.0, 42.0)));
    assert_eq!(f.rect("status"), Some(r(284.0, 864.0, 1148.0, 28.0)));
    assert_eq!(f.rect("work-body"), Some(r(284.0, 58.0, 1148.0, 798.0)));
    assert_eq!(f.rect("main"), Some(r(292.0, 66.0, 1132.0, 782.0)));
    assert!(f.rect("panel").is_none() && f.rect("files").is_none());
    // two panes, gap 8 → 562 each; header 40 inside the 1 px border
    let p1 = f.pane("p1").unwrap();
    let p2 = f.pane("p2").unwrap();
    assert_eq!(p1.rect, r(292.0, 66.0, 562.0, 782.0));
    assert_eq!(p2.rect, r(862.0, 66.0, 562.0, 782.0));
    let h = p1.header.as_ref().unwrap();
    assert_eq!(h.rect, r(293.0, 67.0, 560.0, 40.0));
    assert_eq!(h.content.name, "company-pane");
    assert_eq!(p1.body, r(293.0, 107.0, 560.0, 740.0));
    assert_eq!(p1.grid, r(307.0, 123.0, 532.0, 708.0)); // terminal_padding [16, 14]
    assert_eq!(p1.border, Some((1.0, Rgba::parse("#89b4fa").unwrap())));
    assert_eq!(p2.border, Some((1.0, Rgba::parse("#313244").unwrap())));
    // chrome
    assert_eq!(f.traffic_lights, Some((12.0, 16.0)));
    assert_eq!(
        f.drag_regions,
        vec![f.rect("brand").unwrap(), f.rect("tabs").unwrap()]
    );
    // the sidebar|work boundary is draggable; the work column is not resizable
    assert!(f
        .dividers
        .iter()
        .any(|d| d.at.container.is_empty() && d.resizable));
    assert!(f
        .dividers
        .iter()
        .filter(|d| d.at.container == vec![1])
        .all(|d| !d.resizable));
}

#[test]
fn main_geometry_900x600() {
    let pal = palette();
    let panes = two_panes();
    let l = load("app/defaults/layouts/main.json");
    let f = compute(
        &l,
        &LayoutState::fresh(),
        &Env::new(900.0, 600.0, &pal).with_panes(&panes),
    );
    assert_eq!(f.rect("sidebar"), Some(r(0.0, 0.0, 268.0, 600.0)));
    assert_eq!(f.rect("work"), Some(r(268.0, 0.0, 632.0, 600.0)));
    // lists: two weight-1 blocks around a 1 px divider in 600-46-32 = 522
    assert_eq!(
        f.rect("spaces").unwrap().h + f.rect("agents").unwrap().h,
        521.0
    );
    // hidden left margin; right margin 8; sheet takes the rest; bottom strip 8
    assert!(f.rect("sheet-left-margin").is_none());
    assert_eq!(f.rect("sheet"), Some(r(268.0, 46.0, 624.0, 546.0)));
    assert_eq!(f.rect("main"), Some(r(268.0, 46.0, 624.0, 546.0)));
    // veil 0.15 over the unfocused pane, theme background
    let veil = Rgba::parse("#1c1c22").unwrap().with_alpha_mul(0.15);
    let p2 = f.pane("p2").unwrap();
    assert!(f.items.iter().any(|i| matches!(i,
        DisplayItem::Rect { rect, fill: Some(Paint::Solid(c)), .. } if *rect == p2.body && *c == veil)));
    // header 32, focus_lone false but split → focused pane gets the accent line
    assert_eq!(f.pane("p1").unwrap().border.unwrap().1, palette()["accent"]);
    assert_eq!(p2.header.as_ref().unwrap().rect.h, 32.0);
    assert!(p2.header.as_ref().unwrap().program_background);
}

// ------------------------------------------------------------------------------------------------ sizing

#[test]
fn weights_px_min_max_table() {
    let cases: &[(f32, &str, &[&str], &[f32])] = &[
        // px takes its share first; weights split the rest
        (
            1000.0,
            "",
            &[
                r#""size":{"px":100}"#,
                r#""size":{"weight":1}"#,
                r#""size":{"weight":3}"#,
            ],
            &[100.0, 225.0, 675.0],
        ),
        // no size = weight 1
        (
            1000.0,
            "",
            &[r#""size":{"px":100}"#, "", ""],
            &[100.0, 450.0, 450.0],
        ),
        (900.0, "", &[r#""size":{"weight":2}"#, ""], &[600.0, 300.0]),
        // min / max on weights
        (
            600.0,
            "",
            &[r#""size":{"weight":1},"min":400"#, r#""size":{"weight":1}"#],
            &[400.0, 200.0],
        ),
        (
            1000.0,
            "",
            &[r#""size":{"weight":1},"max":100"#, r#""size":{"weight":1}"#],
            &[100.0, 900.0],
        ),
        // min / max clamp px
        (
            1000.0,
            "",
            &[r#""size":{"px":2000},"max":300"#, ""],
            &[300.0, 700.0],
        ),
        (
            1000.0,
            "",
            &[r#""size":{"px":50},"min":80"#, ""],
            &[80.0, 920.0],
        ),
        // px overflow shrinks px siblings proportionally, never below min
        (
            1000.0,
            "",
            &[r#""size":{"px":600}"#, r#""size":{"px":600}"#],
            &[500.0, 500.0],
        ),
        (
            1000.0,
            "",
            &[r#""size":{"px":600},"min":600"#, r#""size":{"px":600}"#],
            &[600.0, 400.0],
        ),
        // gap, padding, divider strip
        (1010.0, r#", "gap": 10"#, &["", ""], &[500.0, 500.0]),
        (
            1040.0,
            r#", "padding": [5, 20]"#,
            &["", ""],
            &[500.0, 500.0],
        ),
        (
            1006.0,
            r#", "gap": 4, "divider": {"width": 2, "color": "border"}"#,
            &["", ""],
            &[500.0, 500.0],
        ),
        // hidden children take no space and no gap
        (
            1010.0,
            r#", "gap": 10"#,
            &["", r#""hidden":true"#, ""],
            &[500.0, -1.0, 500.0],
        ),
        // border insets content
        (
            1002.0,
            r#", "border": {"width": 1, "color": "border"}"#,
            &["", ""],
            &[500.0, 500.0],
        ),
    ];
    for (i, (w, extra, kids, want)) in cases.iter().enumerate() {
        let got = row_widths(*w, extra, kids);
        assert_eq!(&got, want, "case {i}: width {w}{extra} {kids:?}");
    }
}

#[test]
fn column_axis_and_zoom() {
    let l = parse(
        r#"{ "id": "root", "type": "column", "padding": 4, "gap": 2, "children": [
            { "id": "top", "type": "block", "size": {"px": 30} },
            { "id": "body", "type": "block", "min": 10 } ] }"#,
    );
    let f = frames(&l, 200.0, 100.0);
    assert_eq!(f.rect("top"), Some(r(4.0, 4.0, 192.0, 30.0)));
    assert_eq!(f.rect("body"), Some(r(4.0, 36.0, 192.0, 60.0)));
    let pal = palette();
    let mut env = Env::new(200.0, 100.0, &pal);
    env.zoom = 2.0;
    let f = compute(&l, &LayoutState::fresh(), &env);
    assert_eq!(f.rect("top"), Some(r(8.0, 8.0, 184.0, 60.0)));
    assert_eq!(f.rect("body"), Some(r(8.0, 72.0, 184.0, 20.0)));
}

// ------------------------------------------------------------------------------------------------ stack

#[test]
fn stack_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let home = Home::new(tmp.path());
    let l = load("px/layouts/pixel-hq.json");
    let pal = palette();
    let mut eng = LayoutEngine::new("pixel-hq", l, Some(home.clone()));
    assert!(!eng.set_hidden("panel", Some(false)).unwrap());
    let f = eng.frames(&Env::new(1440.0, 900.0, &pal));
    let files = f.rect("files").expect("active child laid out");
    assert_eq!(files, f.node("panel-body").unwrap().content);
    assert!(
        f.rect("changes").is_none(),
        "inactive stack child is not laid out"
    );
    assert!(f.blocks.iter().any(|b| b.id.as_deref() == Some("files")
        && matches!(&b.content, BlockContent::Mod { name, .. } if name == "files")));

    eng.select("panel-body", "changes").unwrap();
    let f = eng.frames(&Env::new(1440.0, 900.0, &pal));
    assert!(f.rect("files").is_none());
    assert_eq!(f.rect("changes"), Some(files));
    // panel: px 368 next to the weight main, inside work-body's 8 px padding, gap 8
    assert_eq!(f.rect("panel").unwrap().w, 368.0);
    assert_eq!(f.rect("main").unwrap().w, 1132.0 - 368.0 - 8.0);

    assert!(matches!(
        eng.select("panel-body", "nope"),
        Err(LayoutError::UnknownChild { .. })
    ));
    assert!(matches!(
        eng.select("main", "files"),
        Err(LayoutError::NotAStack(_))
    ));
    assert!(matches!(
        eng.select("ghost", "files"),
        Err(LayoutError::UnknownNode(_))
    ));

    // restored from disk
    let mut again = LayoutEngine::new("pixel-hq", load("px/layouts/pixel-hq.json"), Some(home));
    let f = again.frames(&Env::new(1440.0, 900.0, &pal));
    assert!(f.rect("changes").is_some() && f.rect("files").is_none());
}

#[test]
fn stack_without_active_shows_first_and_header_strip() {
    let l = parse(
        r#"{ "id": "s", "type": "stack", "header": "tabs", "children": [
            { "id": "a", "type": "block" }, { "id": "b", "type": "block" } ] }"#,
    );
    let f = frames(&l, 300.0, 200.0);
    assert_eq!(f.rect("a"), Some(r(0.0, 30.0, 300.0, 170.0)));
    assert!(f.rect("b").is_none());
    assert!(f.blocks.iter().any(|b| b.rect == r(0.0, 0.0, 300.0, 30.0)
        && b.content == BlockContent::StackHeader { mod_name: None }));
}

// ------------------------------------------------------------------------------------------------ dividers

#[test]
fn divider_drag_persisted_and_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let home = Home::new(tmp.path());
    let pal = palette();
    let env = || Env::new(1440.0, 900.0, &pal);
    let mut eng = LayoutEngine::new(
        "pixel-hq",
        load("px/layouts/pixel-hq.json"),
        Some(home.clone()),
    );
    let at = DividerRef {
        container: vec![],
        before: 0,
        after: 1,
    };
    assert!(matches!(
        eng.drag_divider(&at, 10.0),
        Err(LayoutError::NoFrames)
    ));
    let f = eng.frames(&env());
    let d = f.divider(&at).unwrap();
    assert_eq!(d.axis, SplitAxis::Row);
    assert!(d.hit.w >= DIVIDER_HIT && d.hit.contains(280.0, 400.0));

    assert_eq!(eng.drag_divider(&at, 100.0).unwrap(), 100.0);
    assert_eq!(eng.frames(&env()).rect("sidebar").unwrap().w, 368.0);
    // clamped at max 480, then at min 44
    assert_eq!(eng.drag_divider(&at, 1000.0).unwrap(), 112.0);
    eng.frames(&env());
    assert_eq!(eng.drag_divider(&at, -2000.0).unwrap(), 44.0 - 480.0);
    eng.frames(&env());
    eng.drag_divider(&at, 256.0).unwrap();
    assert_eq!(eng.frames(&env()).rect("sidebar").unwrap().w, 300.0);

    // the file is ours and readable
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(LayoutState::path(&home, "pixel-hq")).unwrap())
            .unwrap();
    assert_eq!(
        saved["sizes"]["sidebar"],
        serde_json::json!({ "px": 300.0 })
    );
    assert_eq!(saved["version"], 1);

    // a fresh engine restores it
    let mut again = LayoutEngine::new(
        "pixel-hq",
        load("px/layouts/pixel-hq.json"),
        Some(home.clone()),
    );
    assert!(again.diags().is_empty());
    let f = again.frames(&env());
    assert_eq!(f.rect("sidebar").unwrap().w, 300.0);
    assert_eq!(f.rect("work"), Some(r(316.0, 8.0, 1116.0, 884.0)));

    // the work column is not resizable
    let col = DividerRef {
        container: vec![1],
        before: 0,
        after: 1,
    };
    assert!(matches!(
        again.drag_divider(&col, 5.0),
        Err(LayoutError::NotResizable)
    ));
    assert!(matches!(
        again.drag_divider(
            &DividerRef {
                container: vec![],
                before: 0,
                after: 7
            },
            5.0
        ),
        Err(LayoutError::UnknownDivider)
    ));

    // a corrupt file → defaults + a warning
    fs::write(LayoutState::path(&home, "pixel-hq"), "{ nope").unwrap();
    let mut bad = LayoutEngine::new("pixel-hq", load("px/layouts/pixel-hq.json"), Some(home));
    assert_eq!(bad.diags().len(), 1);
    assert_eq!(bad.frames(&env()).rect("sidebar").unwrap().w, 268.0);
}

#[test]
fn weight_divider_trades_weight() {
    let tmp = tempfile::tempdir().unwrap();
    let home = Home::new(tmp.path());
    let pal = palette();
    let env = || Env::new(900.0, 600.0, &pal);
    let mut eng = LayoutEngine::new(
        "main",
        load("app/defaults/layouts/main.json"),
        Some(home.clone()),
    );
    let f = eng.frames(&env());
    let at = DividerRef {
        container: vec![0, 1],
        before: 0,
        after: 1,
    };
    let d = f.divider(&at).unwrap();
    assert_eq!(d.axis, SplitAxis::Column);
    assert_eq!(d.line.h, 1.0);
    let (s0, a0) = (f.rect("spaces").unwrap().h, f.rect("agents").unwrap().h);
    eng.drag_divider(&at, 60.0).unwrap();
    let f = eng.frames(&env());
    assert_eq!(f.rect("spaces").unwrap().h, s0 + 60.0);
    assert_eq!(f.rect("agents").unwrap().h, a0 - 60.0);
    match (
        eng.state().sizes.get("spaces"),
        eng.state().sizes.get("agents"),
    ) {
        (Some(Size::Weight(a)), Some(Size::Weight(b))) => assert!((a + b - 2.0).abs() < 1e-3),
        other => panic!("weights expected, got {other:?}"),
    }
    // min 90 holds
    let applied = eng.drag_divider(&at, -10_000.0).unwrap();
    let f = eng.frames(&env());
    assert_eq!(f.rect("spaces").unwrap().h, 90.0, "applied {applied}");
    // hover / active colors
    let mut e = env();
    e.divider_active = Some(&at);
    let f = compute(&eng.layout, eng.state(), &e);
    let accent = palette()["accent"];
    assert!(f.items.iter().any(|i| matches!(i,
        DisplayItem::Rect { rect, fill: Some(Paint::Solid(c)), .. } if *rect == f.divider(&at).unwrap().line && *c == accent)));
}

#[test]
fn hide_toggle_persisted() {
    let tmp = tempfile::tempdir().unwrap();
    let home = Home::new(tmp.path());
    let pal = palette();
    let mut eng = LayoutEngine::new(
        "pixel-hq",
        load("px/layouts/pixel-hq.json"),
        Some(home.clone()),
    );
    assert!(eng.set_hidden("sidebar", None).unwrap());
    let f = eng.frames(&Env::new(1440.0, 900.0, &pal));
    assert!(f.rect("sidebar").is_none());
    assert_eq!(f.rect("work"), Some(r(8.0, 8.0, 1424.0, 884.0)));
    let mut again = LayoutEngine::new("pixel-hq", load("px/layouts/pixel-hq.json"), Some(home));
    assert!(again
        .frames(&Env::new(1440.0, 900.0, &pal))
        .rect("sidebar")
        .is_none());
    again.reset().unwrap();
    assert!(again
        .frames(&Env::new(1440.0, 900.0, &pal))
        .rect("sidebar")
        .is_some());
}

// ------------------------------------------------------------------------------------------------ panes

const TAB: &str = r#"{ "id": "root", "type": "row", "terminal_padding": [4, 6], "children": [
    { "id": "main", "type": "block", "content": { "tab": "active", "pane": {
        "gap": 8, "radius": 6, "background": "surface",
        "border": { "width": 1, "color": "border" }, "focus": { "width": 2, "color": "accent" },
        "header": { "content": { "mod": "pane" }, "height": 20, "position": "top" } LONE } } } ] }"#;

fn tab_layout(lone: &str) -> Layout {
    parse(&TAB.replace("LONE", lone))
}

fn pane_frames(l: &Layout, panes: &PaneTree, hovered: Option<&str>) -> Frames {
    let pal = palette();
    let mut env = Env::new(1008.0, 508.0, &pal).with_panes(panes);
    env.hovered_pane = hovered;
    compute(l, &LayoutState::fresh(), &env)
}

fn slots(f: &Frames) -> Vec<(String, Rect)> {
    f.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Slot {
                rect,
                slot: Slot::Pane { pane, .. },
            } => Some((pane.clone(), *rect)),
            _ => None,
        })
        .collect()
}

#[test]
fn one_pane_bare_or_lone() {
    let one = PaneTree::single("p1");
    // default lone false: the pane fills the block bare
    let f = pane_frames(&tab_layout(""), &one, None);
    let p = f.pane("p1").unwrap();
    assert!(!p.framed && p.header.is_none() && p.border.is_none());
    assert_eq!(p.rect, r(0.0, 0.0, 1008.0, 508.0));
    assert_eq!(p.body, p.rect);
    assert_eq!(p.grid, r(6.0, 4.0, 996.0, 500.0));
    assert_eq!(slots(&f), vec![("p1".to_string(), p.body)]);
    assert!(!f
        .items
        .iter()
        .any(|i| matches!(i, DisplayItem::Rect { .. })));

    // lone: framed, header inside the (wider) border inset
    let f = pane_frames(&tab_layout(r#", "lone": true"#), &one, None);
    let p = f.pane("p1").unwrap();
    assert!(p.framed);
    assert_eq!(p.border, Some((2.0, palette()["accent"])));
    assert_eq!(p.header.as_ref().unwrap().rect, r(2.0, 2.0, 1004.0, 20.0));
    assert_eq!(p.body, r(2.0, 22.0, 1004.0, 484.0));

    // focus_lone false: the lone pane keeps the regular border
    let f = pane_frames(
        &tab_layout(r#", "lone": true, "focus_lone": false"#),
        &one,
        None,
    );
    assert_eq!(
        f.pane("p1").unwrap().border,
        Some((1.0, palette()["border"]))
    );
}

#[test]
fn two_and_four_pane_trees() {
    let l = tab_layout("");
    let f = pane_frames(&l, &two_panes(), None);
    let (p1, p2) = (f.pane("p1").unwrap(), f.pane("p2").unwrap());
    assert_eq!(p1.rect, r(0.0, 0.0, 500.0, 508.0));
    assert_eq!(p2.rect, r(508.0, 0.0, 500.0, 508.0));
    assert_eq!(p1.border, Some((2.0, palette()["accent"])));
    assert_eq!(p2.border, Some((1.0, palette()["border"])));
    assert_eq!(
        p2.body,
        r(510.0, 22.0, 496.0, 484.0),
        "inset by the focus width even when unfocused"
    );
    // frame paint: background + border + radius 6
    assert!(f.items.iter().any(|i| matches!(i,
        DisplayItem::Rect { rect, fill: Some(Paint::Solid(c)), radius, border: Some((w, _)), .. }
            if *rect == p2.rect && *c == palette()["surface"] && radius.tl == 6.0 && *w == 1.0)));
    assert_eq!(f.pane_dividers.len(), 1);
    assert_eq!(f.pane_dividers[0].hit, r(500.0, 0.0, 8.0, 508.0));

    // 2×2: column of two rows, focus bottom-right
    let four = PaneTree::new(
        PaneNode::split(
            SplitAxis::Column,
            vec![
                PaneNode::split(
                    SplitAxis::Row,
                    vec![PaneNode::leaf("a"), PaneNode::leaf("b")],
                ),
                PaneNode::split(
                    SplitAxis::Row,
                    vec![PaneNode::leaf("c"), PaneNode::leaf("d")],
                ),
            ],
        ),
        Some("d"),
    );
    let f = pane_frames(&l, &four, None);
    let want = [
        ("a", r(0.0, 0.0, 500.0, 250.0)),
        ("b", r(508.0, 0.0, 500.0, 250.0)),
        ("c", r(0.0, 258.0, 500.0, 250.0)),
        ("d", r(508.0, 258.0, 500.0, 250.0)),
    ];
    for (id, rect) in want {
        let p = f.pane(id).unwrap();
        assert_eq!(p.rect, rect, "{id}");
        assert_eq!(p.focused, id == "d");
        assert_eq!(p.header.as_ref().unwrap().rect.h, 20.0);
    }
    assert_eq!(slots(&f).len(), 4);
    assert_eq!(f.pane_dividers.len(), 3);

    // unequal ratios
    let mut uneven = two_panes();
    if let Some(PaneNode::Split { ratios, .. }) = uneven.root.as_mut() {
        *ratios = vec![3.0, 1.0];
    }
    let f = pane_frames(&l, &uneven, None);
    assert_eq!(f.pane("p1").unwrap().rect.w, 750.0);
    assert_eq!(f.pane("p2").unwrap().rect.w, 250.0);

    // zoomed: one pane fills the block, no frame (lone false)
    let mut z = four.clone();
    z.zoomed = Some("b".into());
    let f = pane_frames(&l, &z, None);
    assert_eq!(f.panes.len(), 1);
    assert_eq!(f.pane("b").unwrap().rect, r(0.0, 0.0, 1008.0, 508.0));
}

#[test]
fn hover_header_overlays_and_bottom_position() {
    let l = parse(&TAB.replace(
        r#""position": "top" } LONE"#,
        r#""position": "bottom", "reveal": "hover" } "#,
    ));
    let f = pane_frames(&l, &two_panes(), Some("p2"));
    let (p1, p2) = (f.pane("p1").unwrap(), f.pane("p2").unwrap());
    assert_eq!(
        p1.body,
        r(2.0, 2.0, 496.0, 504.0),
        "hover header never resizes the terminal"
    );
    let (h1, h2) = (p1.header.as_ref().unwrap(), p2.header.as_ref().unwrap());
    assert_eq!(h1.rect, r(2.0, 486.0, 496.0, 20.0));
    assert!(!h1.visible && h2.visible);
}

// ------------------------------------------------------------------------------------------------ blocks, paint, chrome

#[test]
fn builtin_blocks_are_native_slots() {
    let l = parse(
        r#"{ "id": "root", "type": "row", "children": [
            { "id": "side", "type": "block", "size": {"px": 200}, "content": { "mod": "mmux.sidebar" } },
            { "id": "js", "type": "block", "content": { "mod": "spaces", "props": {"x": 1} } },
            { "id": "term", "type": "block", "size": {"px": 100}, "content": { "terminal": "t7" } } ] }"#,
    );
    let f = frames(&l, 1000.0, 500.0);
    assert!(f.items.contains(&DisplayItem::Slot {
        rect: r(0.0, 0.0, 200.0, 500.0),
        slot: Slot::Native {
            name: "mmux.sidebar".into()
        },
    }));
    let js = f
        .blocks
        .iter()
        .find(|b| b.id.as_deref() == Some("js"))
        .unwrap();
    assert!(
        matches!(&js.content, BlockContent::Mod { name, props } if name == "spaces" && props["x"] == 1)
    );
    assert_eq!(js.rect, r(200.0, 0.0, 700.0, 500.0));
    assert!(f.items.iter().any(|i| matches!(i,
        DisplayItem::Slot { slot: Slot::Pane { pane, .. }, .. } if pane == "t7")));
    // not native for anything else
    assert_eq!(
        f.items
            .iter()
            .filter(|i| matches!(
                i,
                DisplayItem::Slot {
                    slot: Slot::Native { .. },
                    ..
                }
            ))
            .count(),
        1
    );
}

#[test]
fn box_paint_gradient_shadow_and_tokens() {
    let l = parse(
        r##"{ "id": "root", "type": "column", "colors": { "chrome": "#010203" }, "background": "chrome",
            "children": [
              { "id": "g", "type": "block", "background": { "gradient": ["#000000", "#ffffff"], "angle": 160 },
                "radius": 8, "shadow": "md", "border": { "width": 2, "color": "accent" } },
              { "id": "u", "type": "block", "background": "nope" } ] }"##,
    );
    let f = frames(&l, 100.0, 100.0);
    // the layout's own `colors` beat the theme
    assert!(
        matches!(&f.items[0], DisplayItem::Rect { fill: Some(Paint::Solid(c)), .. } if *c == Rgba(1, 2, 3, 255))
    );
    match &f.items[1] {
        DisplayItem::Rect {
            rect,
            fill: Some(Paint::Linear { angle_deg, stops }),
            radius,
            border,
            shadow,
            ..
        } => {
            assert_eq!(*rect, r(0.0, 0.0, 100.0, 50.0));
            assert_eq!(*angle_deg, 160.0);
            assert_eq!(stops, &vec![(0.0, Rgba::BLACK), (1.0, Rgba::WHITE)]);
            assert_eq!(radius.br, 8.0);
            assert_eq!(*border, Some((2.0, palette()["accent"])));
            assert!(shadow.is_some());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(f.items.len(), 2, "unknown token paints nothing");
    assert_eq!(f.diags.len(), 1);
    assert!(f.diags[0].msg.contains("nope"));
    // content rect is inside the 2 px border
    assert_eq!(f.node("g").unwrap().content, r(2.0, 2.0, 96.0, 46.0));
}

#[test]
fn titlebar_traffic_lights_and_drag_regions() {
    let l = parse(
        r#"{ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "bar", "type": "block", "size": {"px": 30}, "window_drag": true } ] }"#,
    );
    let f = frames(&l, 400.0, 300.0);
    assert_eq!(f.traffic_lights, Some((12.0, 16.0)));
    assert_eq!(f.traffic_lights_rect.unwrap().x, 12.0);
    assert_eq!(f.drag_regions, vec![r(0.0, 0.0, 30.0, 300.0)]);
    let frame = f.to_frame();
    assert_eq!(frame.traffic_lights, Some((12.0, 16.0)));
    assert_eq!(frame.drag_regions, f.drag_regions);
    // system title bar: nothing to place
    let l = parse(r#"{ "id": "root", "type": "row", "traffic_lights": [20, 20], "children": [] }"#);
    assert_eq!(frames(&l, 400.0, 300.0).traffic_lights, None);
}

#[test]
fn floating_blocks_place_and_peek() {
    let l = parse(
        r#"{ "id": "root", "type": "row", "floating": [
        { "id": "board", "content": { "mod": "board" }, "edge": "left", "align": "center", "peek": 52 },
        { "content": { "mod": "clippy" }, "edge": "bottom", "align": "end" } ], "children": [] }"#,
    );
    let pal = palette();
    let sizes: BTreeMap<String, (f32, f32)> = [
        ("board".to_string(), (200.0, 100.0)),
        ("root#1".to_string(), (80.0, 40.0)),
    ]
    .into();
    let mut env = Env::new(1000.0, 600.0, &pal);
    env.floating_sizes = Some(&sizes);
    let f = compute(&l, &LayoutState::fresh(), &env);
    let board = f.floating.iter().find(|x| x.key == "board").unwrap();
    // peeking: only 52 px show at the left edge; 5 px above and below the content
    assert_eq!(board.rect, r(-148.0, 245.0, 200.0, 110.0));
    assert_eq!(board.content_rect, r(-148.0, 250.0, 200.0, 100.0));
    let clippy = f.floating.iter().find(|x| x.key == "root#1").unwrap();
    assert_eq!(
        clippy.rect,
        r(1000.0 - 12.0 - 80.0, 600.0 - 12.0 - 50.0, 80.0, 50.0)
    );
    // hovered: slides out to the 12 px inset
    env.floating_hovered = Some("board");
    let f = compute(&l, &LayoutState::fresh(), &env);
    assert_eq!(
        f.floating.iter().find(|x| x.key == "board").unwrap().rect.x,
        12.0
    );
    // floating frames paint on top
    assert_eq!(f.floating[1].z, f.items.len());
}
