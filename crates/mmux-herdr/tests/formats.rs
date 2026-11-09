//! h02: every herdr-app file format + the home dir (listing, import, add).
//!
//! The corpus test reads `tests/fixtures/ref/` (committed copies of harness/ref: herdr-app's shipped JSON, Pixel HQ,
//! layout examples; see tests/fixtures/NOTICE); every JSON there must parse with zero errors and zero warnings.

use std::fs;
use std::path::{Path, PathBuf};

use mmux_herdr::formats::keys::{self, Action, Chord, Scope};
use mmux_herdr::formats::layout::{self, Background, Content, NodeKind, OptionKind, Size};
use mmux_herdr::formats::modjson::{self, Dim, OverlayKind, Place};
use mmux_herdr::formats::{json, programs, settings, theme, ColorRef, ThemeRef};
use mmux_herdr::home::{HomeError, HOME_ENV};
use mmux_herdr::{Diag, Home, Rgba};

fn reference() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ref");
    assert!(
        p.join("px/layouts/pixel-hq.json").is_file(),
        "tests/fixtures/ref is missing ({}): the reference copies are needed for the corpus tests",
        p.display()
    );
    p
}

fn json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.file_name().unwrap().to_str().unwrap().starts_with('.') {
            continue;
        }
        if p.is_dir() {
            json_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "json") {
            out.push(p);
        }
    }
}

/// Which parser a path gets.
fn kind_of(p: &Path) -> &'static str {
    let name = p.file_name().unwrap().to_str().unwrap();
    let parent = p.parent().unwrap().file_name().unwrap().to_str().unwrap();
    match (parent, name) {
        ("layouts", _) => "layout",
        ("themes", _) => "theme",
        (_, "mod.json") => "mod",
        (_, "keys.json" | "keys.macos.json") => "keys",
        (_, "programs.json") => "programs",
        (_, "settings.json") => "settings",
        _ => "json",
    }
}

fn diags_of(kind: &str, file: &str, text: &str) -> Vec<Diag> {
    fn d<T>(r: Result<mmux_herdr::formats::Parsed<T>, Vec<Diag>>) -> Vec<Diag> {
        match r {
            Ok(p) => p.warnings,
            Err(e) => e,
        }
    }
    match kind {
        "layout" => d(layout::parse(file, text)),
        "theme" => d(theme::parse(file, text)),
        "mod" => d(modjson::parse(file, text)),
        "keys" => d(keys::parse(file, text)),
        "programs" => d(programs::parse(file, text)),
        "settings" => d(settings::parse(file, text)),
        _ => match json::parse(text) {
            Ok(_) => vec![],
            Err(e) => vec![Diag::error(file, e.msg).at(e.line)],
        },
    }
}

#[test]
fn corpus_parses_with_zero_diagnostics() {
    let r = reference();
    let mut files = Vec::new();
    for sub in ["app/defaults", "px", "ex"] {
        json_files(&r.join(sub), &mut files);
    }
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    let mut bad = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&r).unwrap().display().to_string();
        let text = fs::read_to_string(f).unwrap();
        // serde_json agrees the file is valid JSON (our reader must not be looser or stricter on the corpus)
        serde_json::from_str::<serde_json::Value>(&text)
            .unwrap_or_else(|e| panic!("{rel}: serde_json: {e}"));
        assert_eq!(
            json::parse(&text).unwrap().to_value(),
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            "{rel}: reader disagrees with serde_json"
        );
        let kind = kind_of(f);
        *counts.entry(kind).or_default() += 1;
        bad.extend(diags_of(kind, &rel, &text));
    }
    for d in &bad {
        eprintln!("{d}");
    }
    assert!(
        bad.is_empty(),
        "{} diagnostics on the reference corpus",
        bad.len()
    );
    // every format is exercised: 11 layouts (3 defaults + px + 7 examples), 3 themes, 3 keys, 1 programs
    assert_eq!(counts["layout"], 11, "{counts:?}");
    assert_eq!(counts["theme"], 3, "{counts:?}");
    assert_eq!(counts["keys"], 3, "{counts:?}");
    assert_eq!(counts["programs"], 1, "{counts:?}");
    assert!(counts["mod"] >= 50, "{counts:?}");
}

#[test]
fn pixel_hq_layout_values() {
    let r = reference();
    let text = fs::read_to_string(r.join("px/layouts/pixel-hq.json")).unwrap();
    let l = layout::parse("layouts/pixel-hq.json", &text).unwrap().value;
    assert_eq!(l.root.id.as_deref(), Some("root"));
    assert_eq!(l.root.kind, NodeKind::Row);
    assert_eq!(l.titlebar.as_deref(), Some("none"));
    assert_eq!(l.traffic_lights, Some([12.0, 16.0]));
    assert_eq!(l.toast.as_deref(), Some("company-toast"));
    assert_eq!(l.preview.as_deref(), Some("layouts/pixel-hq.svg"));
    assert_eq!(l.look().theme, Some(ThemeRef::Name("pixel-hq".into())));
    assert_eq!(l.look().terminal_padding, Some([16.0, 14.0]));
    assert_eq!(l.look().terminal_opacity, Some(1.0));
    let keys: Vec<&str> = l.look().colors.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "accent",
            "chrome",
            "canvas",
            "background",
            "surface",
            "raised",
            "border",
            "hover",
            "selected"
        ]
    );
    assert_eq!(
        l.look().color("border"),
        Some(&ColorRef::Hex(Rgba(255, 255, 255, 0x14)))
    );
    assert_eq!(l.root.padding, Some([8.0, 8.0]));
    assert_eq!(
        l.root.background,
        Some(Background::Color(ColorRef::Hex(Rgba(
            0x11, 0x11, 0x1b, 255
        ))))
    );
    let d = l.root.divider.as_ref().unwrap();
    assert_eq!(
        (d.width, &d.color),
        (0.0, &ColorRef::Hex(Rgba::TRANSPARENT))
    );

    let sidebar = l.find("sidebar").unwrap();
    assert_eq!(sidebar.size, Some(Size::Px(268.0)));
    assert_eq!((sidebar.min, sidebar.max), (Some(44.0), Some(480.0)));
    assert_eq!(sidebar.resizable, Some(false));
    assert!(l.find("brand").unwrap().window_drag);
    assert_eq!(l.find("agents").unwrap().size, Some(Size::Weight(1.0)));
    match &l.find("sidebar-footer").unwrap().content {
        Some(Content::Mod(m)) => {
            assert_eq!(m.name, "company-brand");
            assert_eq!(m.props.get("footer"), Some(&serde_json::Value::Bool(true)));
        }
        c => panic!("{c:?}"),
    }
    let Some(Content::Tab { tab, pane: Some(p) }) = &l.find("main").unwrap().content else {
        panic!("main is a tab block");
    };
    assert_eq!(tab, "active");
    assert_eq!(
        (p.gap, p.radius, p.lone, p.focus_lone),
        (Some(8.0), Some(0.0), true, true)
    );
    assert_eq!(
        p.focus.as_ref().unwrap().color,
        ColorRef::Hex(Rgba(0x89, 0xb4, 0xfa, 255))
    );
    let h = p.header.as_ref().unwrap();
    assert_eq!(
        (h.content.name.as_str(), h.height),
        ("company-pane", Some(40.0))
    );
    assert!(l.find("panel").unwrap().hidden);
    let stack = l.find("panel-body").unwrap();
    assert_eq!(
        (stack.kind, stack.active.as_deref()),
        (NodeKind::Stack, Some("files"))
    );
    assert_eq!(stack.children.len(), 2);
    assert_eq!(l.root.line, 1);
    assert_eq!(l.find("sidebar").unwrap().line, 8);
}

#[test]
fn gradient_background_and_floating() {
    let r = reference();
    let text = fs::read_to_string(r.join("ex/threads/layouts/threads.json")).unwrap();
    let l = layout::parse("layouts/threads.json", &text).unwrap().value;
    let mut grads = Vec::new();
    l.root.walk(&mut |n| {
        if let Some(Background::Gradient { colors, angle }) = &n.background {
            grads.push((colors.clone(), *angle));
        }
    });
    assert_eq!(
        grads,
        vec![(
            vec![
                ColorRef::Hex(Rgba(0x1d, 0x3b, 0x8f, 255)),
                ColorRef::Hex(Rgba(0x0e, 0x0e, 0x10, 255))
            ],
            160.0
        )]
    );
    // default angle, 3 stops, token colors
    let g = r##"{"type":"block","background":{"gradient":["#000","accent","#ffffff80"]}}"##;
    let l = layout::parse("g.json", g).unwrap().value;
    assert_eq!(
        l.root.background,
        Some(Background::Gradient {
            colors: vec![
                ColorRef::Hex(Rgba(0, 0, 0, 255)),
                ColorRef::Token("accent".into()),
                ColorRef::Hex(Rgba(255, 255, 255, 0x80))
            ],
            angle: 180.0
        })
    );
    // floating blocks (win98 clippy)
    let text = fs::read_to_string(r.join("app/defaults/layouts/win98.json")).unwrap();
    let l = layout::parse("layouts/win98.json", &text).unwrap().value;
    let mut fl = Vec::new();
    l.root.walk(&mut |n| fl.extend(n.floating.iter().cloned()));
    assert!(!fl.is_empty(), "win98 has floating blocks");
}

#[test]
fn main_layout_options_in_file_order() {
    let r = reference();
    let text = fs::read_to_string(r.join("app/defaults/layouts/main.json")).unwrap();
    let l = layout::parse("layouts/main.json", &text).unwrap().value;
    let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
    // file order: compare with the order the keys appear in the text
    let mut want: Vec<(usize, String)> = raw["options"]
        .as_object()
        .unwrap()
        .keys()
        .map(|k| (text.find(&format!("\"{k}\": {{")).unwrap(), k.clone()))
        .collect();
    want.sort();
    let got: Vec<&str> = l.options.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(
        got,
        want.iter().map(|(_, k)| k.as_str()).collect::<Vec<_>>()
    );
    let gaps = l.option("pane_gaps").unwrap();
    let OptionKind::Choice { default, choices } = &gaps.kind else {
        panic!()
    };
    assert_eq!(default, "off");
    assert_eq!(
        choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
        ["off", "4", "8", "12"]
    );
    let four = gaps.set.iter().find(|s| s.value == "4").unwrap();
    let ids: Vec<&str> = four.patches.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["sheet", "main", "panel"]);
    assert_eq!(four.patches[0].1["gap"], serde_json::json!(4));
}

#[test]
fn theme_modjson_keys_programs_values() {
    let r = reference();
    let t = theme::parse(
        "themes/pixel-hq.json",
        &fs::read_to_string(r.join("px/themes/pixel-hq.json")).unwrap(),
    )
    .unwrap()
    .value;
    assert_eq!(t.background, Rgba(0x1e, 0x1e, 0x2e, 255));
    assert_eq!(t.cursor, Some(Rgba(0x89, 0xb4, 0xfa, 255)));
    assert!(t.colors.is_empty());
    let w = theme::parse(
        "themes/win98.json",
        &fs::read_to_string(r.join("app/defaults/themes/win98.json")).unwrap(),
    )
    .unwrap()
    .value;
    assert!(w.color("ring").is_some());

    let p = fs::read_to_string(r.join("app/defaults/mods/picker/mod.json")).unwrap();
    let m = modjson::parse("mods/picker/mod.json", &p).unwrap().value;
    let ov = m.overlay.unwrap();
    assert_eq!(m.place, Place::None);
    assert_eq!(ov.kind, Some(OverlayKind::Popup));
    assert_eq!(
        (ov.width, ov.height),
        (Some(Dim::Px(640.0)), Some(Dim::Share(0.8)))
    );
    assert_eq!(
        (ov.at.as_ref().and_then(|a| a.name()), ov.offset),
        (Some("top"), Some(40.0))
    );

    let k = keys::parse(
        "keys.macos.json",
        &fs::read_to_string(r.join("app/defaults/keys.macos.json")).unwrap(),
    )
    .unwrap()
    .value;
    let cmd_p = vec![Chord::parse("cmd-p").unwrap()];
    assert_eq!(
        k.lookup(&Scope::Global, &cmd_p),
        Some(&Action::Command {
            name: "mod.open".into(),
            arg: Some("picker".into())
        })
    );
    let tp = keys::parse(
        "keys.json",
        &fs::read_to_string(r.join("ex/tmux-prefix/keys.json")).unwrap(),
    )
    .unwrap()
    .value;
    assert!(tp.section(&Scope::Mod("tmux-prefix".into())).is_some());

    let progs = programs::parse(
        "programs.json",
        &fs::read_to_string(r.join("app/defaults/programs.json")).unwrap(),
    )
    .unwrap()
    .value;
    assert_eq!(progs.programs.len(), 124);
    assert_eq!(progs.programs[0].0, "claude");
    let claude = progs.get("claude").unwrap();
    assert_eq!(claude.run.as_deref(), Some(&["claude".to_string()][..]));
    assert_eq!(
        claude.matches.as_deref(),
        Some(&["claude-code".to_string()][..])
    );
    // field-by-field merge
    let top = programs::parse(
        "p.json",
        r#"{"programs":{"claude":{"name":"Mine"},"new":{"name":"N"}},"shells":["xonsh","zz"]}"#,
    )
    .unwrap()
    .value;
    let merged = top.merge_over(&progs);
    let c = merged.get("claude").unwrap();
    assert_eq!(
        (c.name.as_deref(), c.icon.as_deref()),
        (Some("Mine"), Some("icons/claude.svg"))
    );
    assert_eq!(merged.programs.len(), 125);
    assert_eq!(merged.shells.iter().filter(|s| *s == "xonsh").count(), 1);
    assert_eq!(merged.shells.last().map(String::as_str), Some("zz"));
}

#[test]
fn keys_syntax_and_macos_merge() {
    let c = Chord::parse("ctrl-shift-t").unwrap();
    assert!(c.mods.ctrl && c.mods.shift && !c.mods.cmd);
    assert_eq!(c.key, "t");
    assert_eq!(Chord::parse("cmd--").unwrap().key, "-");
    assert_eq!(Chord::parse("cmd-alt-]").unwrap().key, "]");
    assert!(Chord::parse("ctrl-bogus-x").is_none());
    assert!(Chord::parse("").is_none());
    assert_eq!(keys::parse_chords("ctrl-b c").unwrap().len(), 2);

    let base = r#"{"global":{"ctrl-t":"tab.new","ctrl-1":"space.select:1"},"terminal":{"ctrl-c":"terminal"}}"#;
    let mac = r#"{"global":{"ctrl-t":"send:hi","cmd-k":{"command":"layout.resize","args":{"id":"sidebar","px":240}}}}"#;
    let mut k = keys::parse("keys.json", base).unwrap().value;
    k.merge(&keys::parse("keys.macos.json", mac).unwrap().value);
    let g = k.section(&Scope::Global).unwrap();
    assert_eq!(g.bindings.len(), 3);
    assert_eq!(g.bindings[0].action, Action::Send("hi".into()));
    assert_eq!(
        g.bindings[1].action,
        Action::Command {
            name: "space.select".into(),
            arg: Some("1".into())
        }
    );
    let Action::CommandArgs { name, args } = &g.bindings[2].action else {
        panic!()
    };
    assert_eq!(
        (name.as_str(), &args["px"]),
        ("layout.resize", &serde_json::json!(240))
    );
    assert_eq!(
        k.lookup(&Scope::Terminal, &[Chord::parse("ctrl-c").unwrap()]),
        Some(&Action::Terminal)
    );

    // through the home: keys.macos.json merged only when asked
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("keys.json"), base).unwrap();
    fs::write(tmp.path().join("keys.macos.json"), mac).unwrap();
    let home = Home::new(tmp.path());
    let t = vec![Chord::parse("ctrl-t").unwrap()];
    let plain = home.load_keys(false).unwrap().value;
    assert_eq!(
        plain.lookup(&Scope::Global, &t),
        Some(&Action::Command {
            name: "tab.new".into(),
            arg: None
        })
    );
    let macos = home.load_keys(true).unwrap().value;
    assert_eq!(
        macos.lookup(&Scope::Global, &t),
        Some(&Action::Send("hi".into()))
    );
}

/// (parser, file, text, expected `file:line: level: ` prefix, expected message substring)
const MALFORMED: &[(&str, &str, &str, &str, &str)] = &[
    // syntax
    ("layout", "layouts/a.json", "{\n  \"type\": \"row\",\n}", "layouts/a.json:3: error: ", "trailing comma"),
    ("layout", "layouts/a.json", "{\"type\": \"row\"\n\"id\": 1}", "layouts/a.json:2: error: ", "expected ',' or '}'"),
    ("theme", "themes/t.json", "", "themes/t.json:1: error: ", "empty file"),
    ("keys", "keys.json", "{\"global\": {\"a\": \"x\n\"}}", "keys.json:1: error: ", "unescaped newline"),
    ("settings", "settings.json", "{} {}", "settings.json:1: error: ", "trailing characters"),
    ("mod", "mods/m/mod.json", "{\n\n  \"place\": nul }", "mods/m/mod.json:3: error: ", "invalid literal"),
    // layout structure
    ("layout", "layouts/a.json", "{\n  \"id\": \"root\"\n}", "layouts/a.json:1: error: ", "needs \"type\""),
    ("layout", "layouts/a.json", "{\n  \"type\": \"grid\"\n}", "layouts/a.json:2: error: ", "\"grid\" is not one of block, row, column, stack"),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\",\"id\":\"x\",\"children\":[\n  {\"type\":\"block\",\n   \"id\":\"x\"}]}",
        "layouts/a.json:3: error: ",
        "duplicate node id \"x\" (first on line 1)",
    ),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"size\": {\"px\": 1, \"weight\": 2}}", "layouts/a.json:2: error: ", "exactly one of"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"size\": {\"px\": -4}}", "layouts/a.json:2: error: ", "\"px\": must be ≥ 0"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n\n \"background\": \"#12345\"}", "layouts/a.json:3: error: ", "invalid color \"#12345\""),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"background\": \"Red Thing\"}", "layouts/a.json:2: error: ", "invalid color"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"background\": {\"gradient\": [\"#000\"]}}", "layouts/a.json:2: error: ", "at least 2 colors, got 1"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"background\": {\"gradient\": [\"#000\",\n \"#zzz\"]}}", "layouts/a.json:3: error: ", "invalid color \"#zzz\""),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"background\": {\"gradient\": [\"#000\", \"#fff\"], \"angle\": \"up\"}}", "layouts/a.json:2: error: ", "\"angle\": expected a number, got string"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"background\": {\"image\": \"a.png\", \"fit\": \"tile\"}}", "layouts/a.json:2: error: ", "\"tile\" is not one of cover, contain"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"border\": {\"width\": 1}}", "layouts/a.json:2: error: ", "needs \"width\" and \"color\""),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"padding\": [1, 2, 3]}", "layouts/a.json:2: error: ", "[a, b]"),
    ("layout", "layouts/a.json", "{\"type\":\"row\",\n \"corners\": {\"radii\": [1,2,3], \"outside\": \"chrome\"}}", "layouts/a.json:2: error: ", "four numbers"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"content\": {\"mod\": \"a\", \"tab\": \"active\"}}", "layouts/a.json:2: error: ", "exactly one of"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"content\": {\"tab\": \"active\", \"pane\": {\"veil\": 2}}}", "layouts/a.json:2: error: ", "\"veil\": must be 0..1"),
    ("layout", "layouts/a.json", "{\"type\":\"block\",\n \"content\": {\"tab\": \"active\", \"pane\": {\"header\": {\"height\": 30}}}}", "layouts/a.json:2: error: ", "needs \"content\""),
    ("layout", "layouts/a.json", "{\"type\":\"row\",\n \"floating\": [{\"content\": {\"mod\": \"x\"}, \"edge\": \"middle\"}]}", "layouts/a.json:2: error: ", "\"middle\" is not one of top, right, bottom, left"),
    ("layout", "layouts/a.json", "{\"type\":\"row\",\n \"theme\": {\"light\": \"paper\"}}", "layouts/a.json:2: error: ", "needs both \"light\" and \"dark\""),
    ("layout", "layouts/a.json", "{\"type\":\"row\", \"options\": {\n \"Bad-Key\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true}}}", "layouts/a.json:2: error: ", "must match"),
    ("layout", "layouts/a.json", "{\"type\":\"row\", \"options\": {\n \"o\": {\"kind\": \"switch\", \"label\": \"\", \"default\": true}}}", "layouts/a.json:2: error: ", "\"label\": must not be empty"),
    ("layout", "layouts/a.json", "{\"type\":\"row\", \"options\": {\n \"o\": {\"kind\": \"switch\", \"label\": \"x\",\n \"default\": \"yes\"}}}", "layouts/a.json:3: error: ", "\"default\": expected true or false"),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"options\": {\"o\": {\"kind\": \"choice\", \"label\": \"x\", \"default\": \"a\",\n \"choices\": [{\"value\": \"a\", \"label\": \"A\"}]}}}",
        "layouts/a.json:2: error: ",
        "needs 2 to 6 choices, got 1",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"options\": {\"o\": {\"kind\": \"choice\", \"label\": \"x\",\n \"default\": \"c\", \"choices\": [{\"value\": \"a\", \"label\": \"A\"}, {\"value\": \"b\", \"label\": \"B\"}]}}}",
        "layouts/a.json:2: error: ",
        "default \"c\" is not one of its choices",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\n \"maybe\": {}}}}}",
        "layouts/a.json:2: error: ",
        "\"set\" value \"maybe\" is not declared",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\"on\": {\n \"nope\": {\"hidden\": true}}}}}}",
        "layouts/a.json:2: error: ",
        "unknown node id \"nope\"",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\"on\": {\"r\": {\n \"theme\": \"ink\"}}}}}}",
        "layouts/a.json:2: error: ",
        "\"theme\" cannot be set by an option (theme changes)",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\"on\": {\"r\": {\n \"children\": []}}}}}}",
        "layouts/a.json:2: error: ",
        "(structure changes)",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\"on\": {\"r\": {\n \"content\": {\"pane\": {\"gap\": 2}}}}}}}}",
        "layouts/a.json:2: error: ",
        "only the look of an existing tab block",
    ),
    (
        "layout",
        "layouts/a.json",
        "{\"type\":\"row\", \"id\": \"r\", \"options\": {\"o\": {\"kind\": \"switch\", \"label\": \"x\", \"default\": true, \"set\": {\"on\": {\"r\": {\"gap\":\n \"wide\"}}}}}}",
        "layouts/a.json:2: error: ",
        "\"gap\": expected a number, got string",
    ),
    // theme
    ("theme", "themes/t.json", "{\n \"background\": \"#000\", \"foreground\": \"#fff\", \"selection\": \"#333\"\n}", "themes/t.json:1: error: ", "missing required key \"ansi\""),
    (
        "theme",
        "themes/t.json",
        "{\"background\": \"#000\", \"foreground\": \"#fff\", \"selection\": \"#333\",\n \"ansi\": [\"#000\"]}",
        "themes/t.json:2: error: ",
        "exactly 16 colors, got 1",
    ),
    ("theme", "themes/t.json", "{\"background\": \"black\"}", "themes/t.json:1: error: ", "invalid color \"black\""),
    // mod.json
    ("mod", "mods/m/mod.json", "{\n \"place\": \"middle\"}", "mods/m/mod.json:2: error: ", "\"middle\" is not one of"),
    ("mod", "mods/m/mod.json", "{\"overlay\": {\n \"kind\": \"sheet\"}}", "mods/m/mod.json:2: error: ", "\"sheet\" is not one of dialog, popup, window"),
    ("mod", "mods/m/mod.json", "{\"overlay\": {\"width\":\n -3}}", "mods/m/mod.json:2: error: ", "must be > 0"),
    ("mod", "mods/m/mod.json", "{\"link_handlers\": [\n {\"kind\": \"file\"}]}", "mods/m/mod.json:2: error: ", "needs \"kind\" and \"pattern\""),
    ("mod", "mods/m/mod.json", "[1]", "mods/m/mod.json:1: error: ", "expected an object, got array"),
    // keys
    ("keys", "keys.json", "{\"global\": {\n \"ctrl-bogus-x\": \"tab.new\"}}", "keys.json:2: error: ", "invalid keystroke \"ctrl-bogus-x\""),
    ("keys", "keys.json", "{\"global\": {\n \"ctrl-t\": 5}}", "keys.json:2: error: ", "expected an action string"),
    ("keys", "keys.json", "{\"global\": {\n \"ctrl-t\": {\"args\": {}}}}", "keys.json:2: error: ", "needs \"command\""),
    ("keys", "keys.json", "{\"global\": {\"ctrl-t\": {\"command\": \"x\",\n \"args\": [1]}}}", "keys.json:2: error: ", "\"args\": expected an object"),
    ("keys", "keys.json", "{\"global\": {\"ctrl-t\":\n \"bad name\"}}", "keys.json:2: error: ", "invalid action"),
    // programs
    ("programs", "programs.json", "{\"programs\": {\"x\": {\n \"tile\": \"blue\"}}}", "programs.json:2: error: ", "invalid color \"blue\""),
    ("programs", "programs.json", "{\"shells\": [\"zsh\",\n 3]}", "programs.json:2: error: ", "expected a string item"),
    // settings
    ("settings", "settings.json", "{\n \"appearance\": \"dim\"}", "settings.json:2: error: ", "\"dim\" is not one of light, dark"),
    ("settings", "settings.json", "{\"sounds\": {\n \"enabled\": \"yes\"}}", "settings.json:2: error: ", "expected true or false"),
    ("settings", "settings.json", "{\"layouts\": {\n \"main\": 3}}", "settings.json:2: error: ", "expected an object"),
];

#[test]
fn malformed_inputs_report_exact_file_and_line() {
    let mut failures = Vec::new();
    for (kind, file, text, prefix, needle) in MALFORMED {
        let diags = diags_of(kind, file, text);
        let errors: Vec<String> = diags
            .iter()
            .filter(|d| d.is_error())
            .map(|d| d.to_string())
            .collect();
        let hit = errors
            .iter()
            .any(|e| e.starts_with(prefix) && e.contains(needle));
        if !hit {
            failures.push(format!(
                "{kind} {text:?}\n  want {prefix}…{needle}\n  got  {errors:?}"
            ));
        }
        // an error means no value: the caller keeps the last good file
        let is_err = match *kind {
            "layout" => layout::parse(file, text).is_err(),
            "theme" => theme::parse(file, text).is_err(),
            "mod" => modjson::parse(file, text).is_err(),
            "keys" => keys::parse(file, text).is_err(),
            "programs" => programs::parse(file, text).is_err(),
            _ => settings::parse(file, text).is_err(),
        };
        if !is_err {
            failures.push(format!("{kind} {text:?}: parsed Ok despite an error"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn unknown_keys_are_kept_and_warned_once() {
    let text = "{\"type\":\"row\",\n \"sparkle\": 1, \"children\": [\n {\"type\":\"block\", \"sparkle\": 2},\n {\"type\":\"block\", \"glow\": true}]}";
    let p = layout::parse("layouts/u.json", text).unwrap();
    assert_eq!(p.value.root.extra["sparkle"], serde_json::json!(1));
    assert_eq!(
        p.value.root.children[0].extra["sparkle"],
        serde_json::json!(2)
    );
    let w: Vec<String> = p.warnings.iter().map(|d| d.to_string()).collect();
    assert_eq!(
        w,
        [
            "layouts/u.json:2: warning: unknown node key \"sparkle\" (kept, ignored)",
            "layouts/u.json:4: warning: unknown node key \"glow\" (kept, ignored)"
        ]
    );
    // root-only keys elsewhere, unknown option kind, duplicate key: warnings, not errors
    let text = "{\"type\":\"row\", \"options\": {\"z\": {\"kind\": \"slider\"}}, \"children\": [\n {\"type\":\"block\", \"toast\": \"t\", \"id\": \"a\", \"id\": \"b\"}]}";
    let p = layout::parse("layouts/u.json", text).unwrap();
    assert!(p.value.options.is_empty());
    assert_eq!(p.value.root.children[0].id.as_deref(), Some("b"));
    let w: Vec<String> = p.warnings.iter().map(|d| d.to_string()).collect();
    assert!(
        w.iter()
            .any(|s| s.contains("unknown kind \"slider\" (skipped)")),
        "{w:?}"
    );
    assert!(
        w.iter()
            .any(|s| s.starts_with("layouts/u.json:2: warning: \"toast\" only counts on the root")),
        "{w:?}"
    );
    assert!(
        w.iter().any(|s| s.contains("duplicate key \"id\"")),
        "{w:?}"
    );
    // clamped look values warn
    let p = settings::parse(
        "settings.json",
        "{\"zoom\": 9, \"theme\": {\"light\": \"paper\", \"dark\": \"ink\"}, \"future\": 1}",
    )
    .unwrap();
    assert_eq!(p.value.zoom, Some(3.0));
    assert_eq!(
        p.value.look.theme,
        Some(ThemeRef::ByAppearance {
            light: "paper".into(),
            dark: "ink".into()
        })
    );
    assert_eq!(p.value.raw["future"], serde_json::json!(1));
    assert_eq!(p.warnings.len(), 2, "{:?}", p.warnings);
}

#[test]
fn json_reader_matches_serde() {
    let cases = [
        r#"{"a": [1, -2.5e3, true, false, null], "b": {"c": "\u00e9\ud83d\ude00\n\"\\\/"}}"#,
        "[]",
        "{}",
        "\u{feff}{\"x\": 0}",
        r#""just a string""#,
    ];
    for c in cases {
        let ours = json::parse(c).unwrap().to_value();
        let theirs: serde_json::Value =
            serde_json::from_str(c.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(ours, theirs, "{c}");
    }
    for bad in [
        "{\"a\":1,}",
        "[1,]",
        "01",
        "1.",
        "-",
        "\"\\x\"",
        "\"\\ud800\"",
        "{'a':1}",
        "{\"a\" 1}",
        "nul",
        "[1 2]",
    ] {
        assert!(json::parse(bad).is_err(), "{bad} should fail");
        assert!(
            serde_json::from_str::<serde_json::Value>(bad).is_err(),
            "{bad} (serde agrees)"
        );
    }
    let deep = "[".repeat(300) + &"]".repeat(300);
    assert!(json::parse(&deep).is_err());
    // lines
    let j = json::parse("{\n\"a\":\n\n  [1,\n   2]}").unwrap();
    assert_eq!(j.members().unwrap()[0].line, 2);
    let a = j.get("a").unwrap();
    assert_eq!(a.line, 4);
    assert_eq!(a.as_array().unwrap()[1].line, 5);
}

// ---------------------------------------------------------------- home

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

fn rels(v: &[PathBuf]) -> Vec<String> {
    v.iter().map(|p| p.display().to_string()).collect()
}

#[test]
fn home_env_listing_and_loading() {
    let tmp = tempfile::tempdir().unwrap();
    // from_env honours MMUX_HERDR_HOME (only this test touches the variable in this binary)
    std::env::set_var(HOME_ENV, tmp.path());
    assert_eq!(Home::from_env().unwrap().root(), tmp.path());
    std::env::remove_var(HOME_ENV);

    let home = Home::new(tmp.path());
    assert!(home.layouts().is_empty() && home.themes().is_empty() && home.mods().is_empty());
    let r = reference();
    write(
        &home.layout_path("pixel-hq"),
        &fs::read_to_string(r.join("px/layouts/pixel-hq.json")).unwrap(),
    );
    write(&home.layout_path("broken"), "{");
    write(&home.layouts_dir().join(".state/x.json"), "{}");
    write(&home.layouts_dir().join("pixel-hq.svg"), "<svg/>");
    write(
        &home.theme_path("pixel-hq"),
        &fs::read_to_string(r.join("px/themes/pixel-hq.json")).unwrap(),
    );
    write(&home.mod_dir("a").join("mod.json"), "{\"place\": \"left\"}");
    write(&home.mod_dir("b").join("main.js"), "export default 1");
    write(&home.mod_dir("not-a-mod").join("readme.txt"), "");
    assert_eq!(home.layouts(), ["broken", "pixel-hq"]);
    assert_eq!(home.themes(), ["pixel-hq"]);
    assert_eq!(home.mods(), ["a", "b"]);
    assert!(home.load_layout("pixel-hq").is_ok());
    let e = home.load_layout("broken").unwrap_err();
    assert_eq!(
        e[0].to_string(),
        "layouts/broken.json:1: error: invalid JSON: unexpected end of file"
    );
    assert_eq!(home.load_mod_json("a").unwrap().value.place, Place::Left);
    assert_eq!(home.load_mod_json("b").unwrap().value.place, Place::None);
    assert!(home.load_theme("pixel-hq").is_ok());
    // missing optional files = defaults
    assert!(home.load_settings().unwrap().value.raw.is_empty());
    assert!(home.load_programs().unwrap().value.programs.is_empty());
    assert!(home.load_keys(true).unwrap().value.sections.is_empty());
    let missing = home.load_layout("nope").unwrap_err();
    assert!(
        missing[0]
            .to_string()
            .starts_with("layouts/nope.json: error: cannot read"),
        "{}",
        missing[0]
    );
}

/// A fake herdr-app home built from the reference defaults.
fn fake_herdr_app(dir: &Path) {
    let r = reference();
    let d = r.join("app/defaults");
    for f in ["keys.json", "keys.macos.json", "programs.json"] {
        fs::copy(d.join(f), dir.join(f)).unwrap();
    }
    write(&dir.join("settings.json"), "{\"zoom\": 1.25}");
    for l in ["main", "win98"] {
        write(
            &dir.join(format!("layouts/{l}.json")),
            &fs::read_to_string(d.join(format!("layouts/{l}.json"))).unwrap(),
        );
    }
    write(&dir.join("layouts/.state/main.json"), "{\"clicks\": 1}");
    write(
        &dir.join("themes/win98.json"),
        &fs::read_to_string(d.join("themes/win98.json")).unwrap(),
    );
    write(
        &dir.join("mods/picker/mod.json"),
        &fs::read_to_string(d.join("mods/picker/mod.json")).unwrap(),
    );
    write(&dir.join("mods/picker/main.js"), "export default class {}");
    write(&dir.join("icons/claude.svg"), "<svg/>");
    write(&dir.join("fonts/x.ttf"), "font");
    write(&dir.join("shared.json"), "{}");
    write(&dir.join("view.json"), "{}");
    write(&dir.join("frame/welcome/mod.json"), "{}");
}

#[test]
fn import_is_idempotent_and_refuses_overwrite() {
    let src = tempfile::tempdir().unwrap();
    fake_herdr_app(src.path());
    let dst = tempfile::tempdir().unwrap();
    let home = Home::new(dst.path().join("herdr"));

    let rep = home.import_from(src.path(), false).unwrap();
    let mut copied = rels(&rep.copied);
    copied.sort();
    assert_eq!(
        copied,
        [
            "fonts/x.ttf",
            "icons/claude.svg",
            "keys.json",
            "keys.macos.json",
            "layouts/main.json",
            "layouts/win98.json",
            "mods/picker/main.js",
            "mods/picker/mod.json",
            "programs.json",
            "settings.json",
            "themes/win98.json"
        ]
    );
    assert!(
        !home.root().join("layouts/.state").exists(),
        ".state is never imported"
    );
    assert!(!home.root().join("shared.json").exists() && !home.root().join("frame").exists());
    assert_eq!(home.layouts(), ["main", "win98"]);
    assert_eq!(home.load_settings().unwrap().value.zoom, Some(1.25));
    assert_eq!(home.load_keys(true).unwrap().value.sections.len(), 2);

    // again: nothing to do
    let rep = home.import_from(src.path(), false).unwrap();
    assert!(rep.copied.is_empty() && rep.overwritten.is_empty());
    assert_eq!(rep.unchanged.len(), 11);

    // a local edit: refused, nothing written, even the new file
    fs::write(home.root().join("settings.json"), "{\"zoom\": 2}").unwrap();
    write(
        &src.path().join("themes/new.json"),
        &fs::read_to_string(src.path().join("themes/win98.json")).unwrap(),
    );
    match home.import_from(src.path(), false) {
        Err(HomeError::Conflicts(c)) => assert_eq!(rels(&c), ["settings.json"]),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        fs::read_to_string(home.root().join("settings.json")).unwrap(),
        "{\"zoom\": 2}"
    );
    assert!(!home.theme_path("new").exists());

    // force: overwrites
    let rep = home.import_from(src.path(), true).unwrap();
    assert_eq!(rels(&rep.overwritten), ["settings.json"]);
    assert_eq!(rels(&rep.copied), ["themes/new.json"]);
    assert_eq!(home.load_settings().unwrap().value.zoom, Some(1.25));

    // not a folder
    assert!(matches!(
        home.import_from(&src.path().join("nope"), false),
        Err(HomeError::NotADir(_))
    ));
}

#[cfg(unix)]
#[test]
fn import_skips_symlinks() {
    let src = tempfile::tempdir().unwrap();
    write(&src.path().join("mods/m/mod.json"), "{}");
    std::os::unix::fs::symlink("/etc/hosts", src.path().join("mods/m/link")).unwrap();
    let dst = tempfile::tempdir().unwrap();
    let home = Home::new(dst.path());
    let rep = home.import_from(src.path(), false).unwrap();
    assert_eq!(rels(&rep.skipped), ["mods/m/link"]);
    assert!(!dst.path().join("mods/m/link").exists());
}

#[test]
fn add_pixel_hq_tree() {
    let r = reference();
    let dst = tempfile::tempdir().unwrap();
    let home = Home::new(dst.path());
    let rep = home.add(&r.join("px"), false).unwrap();
    assert!(rep.keys_added.is_empty());
    assert_eq!(home.layouts(), ["pixel-hq"]);
    assert_eq!(home.themes(), ["pixel-hq"]);
    let mods = home.mods();
    for m in [
        "company-agents",
        "company-brand",
        "company-hotkeys",
        "company-music",
        "company-pane",
        "company-spaces",
        "company-status",
        "company-switcher",
        "company-tabs",
        "company-toast",
    ] {
        assert!(mods.contains(&m.to_string()), "{m} in {mods:?}");
    }
    // recipe/readme stay out; every mod file came along byte for byte
    assert!(!dst.path().join("RECIPE.md").exists() && !dst.path().join("README.md").exists());
    let mut src_files = Vec::new();
    fn all(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                all(&p, out)
            } else {
                out.push(p)
            }
        }
    }
    for d in ["layouts", "mods", "themes"] {
        all(&r.join("px").join(d), &mut src_files);
    }
    for f in &src_files {
        let rel = f.strip_prefix(r.join("px")).unwrap();
        assert_eq!(
            fs::read(f).unwrap(),
            fs::read(dst.path().join(rel)).unwrap(),
            "{}",
            rel.display()
        );
    }
    assert_eq!(
        rep.copied.len(),
        src_files.len(),
        "every layouts/ mods/ themes/ file, nothing else"
    );
    // the installed tree loads clean
    let l = home.load_layout("pixel-hq").unwrap();
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    for m in &mods {
        assert!(home.load_mod_json(m).unwrap().warnings.is_empty(), "{m}");
    }
    let mut referenced = Vec::new();
    l.value.root.walk(&mut |n| {
        if let Some(Content::Mod(m)) = &n.content {
            referenced.push(m.name.clone());
        }
    });
    for m in referenced
        .iter()
        .filter(|m| !["files", "changes"].contains(&m.as_str()))
    {
        assert!(mods.contains(m), "layout references {m}, installed");
    }

    // again: idempotent; a local edit is refused
    assert!(home.add(&r.join("px"), false).unwrap().copied.is_empty());
    fs::write(home.layout_path("pixel-hq"), "{}").unwrap();
    assert!(matches!(
        home.add(&r.join("px"), false),
        Err(HomeError::Conflicts(_))
    ));
    assert_eq!(
        rels(&home.add(&r.join("px"), true).unwrap().overwritten),
        ["layouts/pixel-hq.json"]
    );

    // nothing to add
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        home.add(empty.path(), false),
        Err(HomeError::NothingToAdd(_))
    ));
}

#[test]
fn add_merges_a_keys_fragment() {
    let r = reference();
    let dst = tempfile::tempdir().unwrap();
    let home = Home::new(dst.path());
    write(
        &dst.path().join("keys.json"),
        "{\n  \"global\": {\n    \"ctrl-b\": \"tab.new\",\n    \"ctrl-t\": \"tab.new\"\n  }\n}\n",
    );
    let rep = home.add(&r.join("ex/tmux-prefix"), false).unwrap();
    assert!(home.mods().contains(&"tmux-prefix".to_string()));
    // ctrl-b was already bound differently: kept and reported
    assert!(
        rep.keys_conflicts
            .contains(&("global".into(), "ctrl-b".into())),
        "{rep:?}"
    );
    assert!(
        rep.keys_added.iter().any(|(s, _)| s == "mod:tmux-prefix"),
        "{rep:?}"
    );
    let k = home.load_keys(false).unwrap().value;
    let b = vec![Chord::parse("ctrl-b").unwrap()];
    assert_eq!(
        k.lookup(&Scope::Global, &b),
        Some(&Action::Command {
            name: "tab.new".into(),
            arg: None
        })
    );
    assert!(k.section(&Scope::Mod("tmux-prefix".into())).is_some());
    // order kept: the person's sections first
    assert_eq!(k.sections[0].scope, Scope::Global);
    assert_eq!(
        k.section(&Scope::Global).unwrap().bindings[1].keys,
        "ctrl-t"
    );
    // force replaces
    let rep = home.add(&r.join("ex/tmux-prefix"), true).unwrap();
    assert!(rep
        .keys_conflicts
        .contains(&("global".into(), "ctrl-b".into())));
    let k = home.load_keys(false).unwrap().value;
    assert_eq!(
        k.lookup(&Scope::Global, &b),
        Some(&Action::Command {
            name: "mod.open".into(),
            arg: Some("tmux-prefix".into())
        })
    );
}

/// fu 3: `version` and `$schema` at the top of a layout or a mod.json are metadata: kept, never warned about
/// (Herdr-Roundup's layout and better-*/branch-* mod.json carry them). Elsewhere they are still unknown keys.
#[test]
fn version_and_schema_are_known_metadata() {
    let text = "{\"$schema\": \"./layout.schema.json\", \"version\": \"0.11.0\", \"type\": \"row\", \"children\": [\n {\"type\": \"block\", \"version\": 2}]}";
    let p = layout::parse("layouts/v.json", text).unwrap();
    let w: Vec<String> = p.warnings.iter().map(|d| d.to_string()).collect();
    assert_eq!(
        w,
        ["layouts/v.json:2: warning: unknown node key \"version\" (kept, ignored)"],
        "only the nested node's version warns"
    );
    assert_eq!(p.value.root.extra["version"], serde_json::json!("0.11.0"));
    assert_eq!(
        p.value.root.extra["$schema"],
        serde_json::json!("./layout.schema.json")
    );
    let m = modjson::parse(
        "mods/m/mod.json",
        "{\n \"$schema\": \"./mod.schema.json\",\n \"version\": \"2.6.0\",\n \"place\": \"none\"}",
    )
    .unwrap();
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert_eq!(m.value.extra["version"], serde_json::json!("2.6.0"));
}

/// fu 5: mod.json `overlay.at` is a name (`"top"`) or a window point `{x, y}`, as `openOverlay`'s `at` is.
/// Before: `"at": expected a string, got object` (eva-launch).
#[test]
fn modjson_overlay_at_takes_a_point() {
    let text = "{ \"place\": \"none\", \"title\": \"Operation Start\", \"overlay\": { \"kind\": \"window\", \"width\": 1, \"height\": 1, \"at\": { \"x\": 0, \"y\": 0 }, \"frame\": \"none\" } }";
    let p = modjson::parse("mods/eva-launch/mod.json", text).unwrap_or_else(|d| panic!("{}", d[0]));
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    let ov = p.value.overlay.unwrap();
    assert_eq!(
        serde_json::to_value(&ov.at).unwrap(),
        serde_json::json!({"x": 0.0, "y": 0.0})
    );
    // a string still works; a half point or another type is an error naming the shapes
    let p = modjson::parse("mods/m/mod.json", "{\"overlay\": {\"at\": \"top\"}}").unwrap();
    assert_eq!(
        serde_json::to_value(&p.value.overlay.unwrap().at).unwrap(),
        serde_json::json!("top")
    );
    for bad in ["{\"x\": 1}", "7", "{\"x\": 1, \"y\": \"2\"}"] {
        let d = modjson::parse(
            "mods/m/mod.json",
            &format!("{{\"overlay\": {{\"at\": {bad}}}}}"),
        )
        .unwrap_err();
        assert!(
            d[0].msg
                .contains("\"at\": expected a string or {\"x\": number, \"y\": number}"),
            "{bad}: {}",
            d[0]
        );
    }
}
