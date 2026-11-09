use std::collections::BTreeMap;

use mmux_model::theme::*;
use mmux_proto::ids::HostId;
use proptest::prelude::*;

fn col(s: &str) -> Color {
    s.parse().unwrap()
}

// ---------------------------------------------------------------- Color

#[test]
fn color_parse_hex_forms() {
    assert_eq!(col("#abc"), Color::rgb(0xaa, 0xbb, 0xcc));
    assert_eq!(col("#191b24"), Color::rgb(0x19, 0x1b, 0x24));
    assert_eq!(col("#191B24"), Color::rgb(0x19, 0x1b, 0x24));
    assert_eq!(col("#11223344"), Color::rgba(0x11, 0x22, 0x33, 0x44));
    assert_eq!(col("282a36"), Color::rgb(0x28, 0x2a, 0x36));
    assert_eq!(col("  #fff  "), Color::rgb(255, 255, 255));
}

#[test]
fn color_parse_functions() {
    assert_eq!(col("rgb(1,2,3)"), Color::rgb(1, 2, 3));
    assert_eq!(col("rgba(30, 33, 45, .82)"), Color::rgba(30, 33, 45, 209));
    assert_eq!(col("rgba(255,255,255,.06)"), Color::rgba(255, 255, 255, 15));
    assert_eq!(col("rgba(0,0,0,0.035)"), Color::rgba(0, 0, 0, 9));
    assert_eq!(col("rgba(0,0,0,1)"), Color::rgb(0, 0, 0));
    assert_eq!(col("rgba(0,0,0,0)").a, 0);
}

#[test]
fn color_parse_errors() {
    for bad in ["", "#", "#12", "#12345", "#gggggg", "red", "rgb(1,2)", "rgb(256,0,0)", "rgba(1,2,3,1.5)", "rgba(1,2,3,x)", "hsl(1,2,3)", "12345"] {
        assert!(bad.parse::<Color>().is_err(), "{bad:?} should fail");
    }
}

#[test]
fn color_display_and_serde_roundtrip() {
    assert_eq!(Color::rgb(0x19, 0x1b, 0x24).to_string(), "#191b24");
    assert_eq!(Color::rgba(1, 2, 3, 4).to_string(), "#01020304");
    let c = col("rgba(30, 33, 45, .82)");
    let j = serde_json::to_string(&c).unwrap();
    assert_eq!(j, "\"#1e212dd1\"");
    assert_eq!(serde_json::from_str::<Color>(&j).unwrap(), c);
    assert!(serde_json::from_str::<Color>("\"nope\"").is_err());
}

#[test]
fn color_luminance() {
    assert!((Color::rgb(255, 255, 255).luminance() - 1.0).abs() < 1e-9);
    assert!(Color::rgb(0, 0, 0).luminance().abs() < 1e-9);
    assert!(col("#fbfbfa").luminance() > 0.9);
    assert!(col("#191b24").luminance() < 0.02);
}

proptest! {
    #[test]
    fn prop_color_display_parse_roundtrip(r: u8, g: u8, b: u8, a: u8) {
        let c = Color::rgba(r, g, b, a);
        prop_assert_eq!(c.to_string().parse::<Color>().unwrap(), c);
    }
}

// ---------------------------------------------------------------- built-ins (exact mocks.html values)

fn tok(t: &Theme, k: &str) -> Color {
    t.token(k).unwrap_or_else(|| panic!("{} missing {k}", t.name))
}

#[test]
fn builtins_exist_and_have_every_token() {
    for n in BUILTIN_THEMES {
        let t = builtin(n).unwrap();
        assert_eq!(t.name, n);
        for k in UI_TOKENS {
            assert!(t.ui.contains_key(k), "{n} missing {k}");
        }
        assert_eq!(t.ui.len(), UI_TOKENS.len());
        assert!(t.machine.len() >= 4);
    }
    assert!(builtin("DRACULA").is_some());
    assert!(builtin("solarized").is_none());
}

#[test]
fn graphite_matches_root() {
    let t = builtin("graphite").unwrap();
    assert_eq!(t.appearance, Appearance::Dark);
    assert_eq!(tok(&t, "term"), col("#191b24"));
    assert_eq!(tok(&t, "side"), col("rgba(30, 33, 45, .82)"));
    assert_eq!(tok(&t, "line"), col("rgba(255,255,255,.06)"));
    assert_eq!(tok(&t, "fg"), col("#dfe2ea"));
    assert_eq!(tok(&t, "warn"), col("#f5d06a"));
    assert_eq!(tok(&t, "pop"), col("rgba(36,39,52,.92)"));
    assert_eq!(&t.machine[..4], &[col("#14abeb"), col("#b87750"), col("#73a440"), col("#cd5ea9")] /* V8: no meaning hue */);
}

#[test]
fn dracula_matches_block_and_inherits_root() {
    let t = builtin("dracula").unwrap();
    assert_eq!(tok(&t, "term"), col("#282a36"));
    assert_eq!(tok(&t, "side"), col("rgba(33,34,44,.86)"));
    assert_eq!(tok(&t, "faint"), col("#6272a4"));
    assert_eq!(tok(&t, "kw"), col("#ff79c6"));
    // inherited from :root
    assert_eq!(tok(&t, "line"), col("rgba(255,255,255,.06)"));
    assert_eq!(tok(&t, "line2"), col("rgba(255,255,255,.1)"));
    assert_eq!(tok(&t, "hover"), col("rgba(255,255,255,.04)"));
    assert_eq!(&t.machine[..4], &[col("#26aaf1"), col("#da892b"), col("#7ba22f"), col("#e448a5")] /* V8: no meaning hue */);
    // official Dracula ANSI
    assert_eq!(t.ansi[1], col("#ff5555"));
    assert_eq!(t.ansi[2], col("#50fa7b"));
    assert_eq!(t.ansi[8], col("#6272a4"));
    assert_eq!(t.ansi[15], col("#ffffff"));
    assert_eq!(t.background, col("#282a36"));
}

#[test]
fn paper_matches_block_and_is_light() {
    let t = builtin("paper").unwrap();
    assert_eq!(t.appearance, Appearance::Light);
    assert_eq!(tok(&t, "term"), col("#fbfbfa"));
    assert_eq!(tok(&t, "line"), col("rgba(0,0,0,.07)"));
    assert_eq!(tok(&t, "hover"), col("rgba(0,0,0,.035)"));
    assert_eq!(tok(&t, "err"), col("#b0334c")); // fu-ui: was #c63b4c (AA on every surface)
    assert_eq!(tok(&t, "pop"), col("rgba(252,252,250,.94)"));
    assert_eq!(&t.machine[..3], &[col("#055987"), col("#9b4004"), col("#0594a3")] /* V8: no meaning hue */);
    assert!(t.background.luminance() > 0.4);
}

#[test]
fn nightfall_matches_block_and_inherits_root() {
    let t = builtin("nightfall").unwrap();
    assert_eq!(tok(&t, "term"), col("#0f1a1c"));
    assert_eq!(tok(&t, "insp"), col("#122023"));
    assert_eq!(tok(&t, "ok"), col("#8fe3b8"));
    assert_eq!(tok(&t, "sel"), col("rgba(255,255,255,.07)"));
    assert_eq!(&t.machine[..3], &[col("#1a8bdd"), col("#aa7e46"), col("#74972f")] /* V8: no meaning hue */);
}

#[test]
fn theme_serde_roundtrip() {
    for n in BUILTIN_THEMES {
        let t = builtin(n).unwrap();
        let j = serde_json::to_value(&t).unwrap();
        assert_eq!(j["ansi"].as_array().unwrap().len(), 16);
        assert_eq!(j["appearance"], if n == "paper" { "light" } else { "dark" });
        let back: Theme = serde_json::from_value(j).unwrap();
        assert_eq!(back, t);
    }
}

// ---------------------------------------------------------------- Ghostty

const GHOSTTY_SAMPLE: &str = r##"
# A theme
palette = 0=#21222c
palette = 1=#ff5555
palette = 9 = #ff6e6e
palette = 12=d6acff
background = "#fafafa"
foreground = #383a42
cursor-color = #526fff
cursor-text = '#ffffff'
selection-background = #e5e5e6
selection-foreground = #383a42
font-family = "Something"   # unknown keys ignored
"##;

#[test]
fn ghostty_parse_sample() {
    let g = parse_ghostty_theme(GHOSTTY_SAMPLE).unwrap();
    assert_eq!(g.palette.len(), 4);
    assert_eq!(g.palette[&1], col("#ff5555"));
    assert_eq!(g.palette[&9], col("#ff6e6e"));
    assert_eq!(g.palette[&12], col("#d6acff"));
    assert_eq!(g.background, Some(col("#fafafa")));
    assert_eq!(g.foreground, Some(col("#383a42")));
    assert_eq!(g.cursor_color, Some(col("#526fff")));
    assert_eq!(g.cursor_text, Some(col("#ffffff")));
    assert_eq!(g.selection_background, Some(col("#e5e5e6")));
    assert_eq!(g.selection_foreground, Some(col("#383a42")));
}

#[test]
fn ghostty_parse_errors_have_line_numbers() {
    let src = "background = #000000\npalette = 300=#ffffff\nforeground = notacolor\njunk line\npalette = 3\n";
    let errs = parse_ghostty_theme(src).unwrap_err();
    let lines: Vec<usize> = errs.iter().map(|e| e.line).collect();
    assert_eq!(lines, vec![2, 3, 4, 5]);
    assert!(errs[0].message.contains("300"));
    assert!(errs[1].message.contains("foreground"));
    assert_eq!(errs[1].col, 14);
    assert_eq!(errs[2].col, 1);
}

#[test]
fn ghostty_empty_and_comments_only() {
    let g = parse_ghostty_theme("# only\n\n   \n").unwrap();
    assert_eq!(g, GhosttyTheme::default());
}

#[test]
fn ghostty_config_lines_roundtrip() {
    for n in BUILTIN_THEMES {
        let t = builtin(n).unwrap();
        let lines = ghostty_config_lines(&t);
        assert_eq!(lines[0], format!("palette = 0={}", t.ansi[0].hex6()));
        let g = parse_ghostty_theme(&lines.join("\n")).unwrap();
        for i in 0..16u8 {
            assert_eq!(g.palette[&i], t.ansi[i as usize]);
        }
        assert_eq!(g.background, Some(t.background));
        assert_eq!(g.foreground, Some(t.foreground));
        assert_eq!(g.cursor_color, t.cursor);
        assert_eq!(g.selection_background, t.selection_bg);
    }
}

#[test]
fn theme_from_ghostty_derives_light_ui() {
    let g = parse_ghostty_theme(GHOSTTY_SAMPLE).unwrap();
    let t = theme_from_ghostty("OneLight", &g, None);
    assert_eq!(t.name, "OneLight");
    assert_eq!(t.appearance, Appearance::Light);
    assert_eq!(t.background, col("#fafafa"));
    assert_eq!(tok(&t, "term"), col("#fafafa"));
    assert_eq!(tok(&t, "fg"), col("#383a42"));
    assert_eq!(tok(&t, "err"), col("#ff5555"));
    assert_eq!(t.ansi[12], col("#d6acff"));
    assert_eq!(t.machine[0], col("#d6acff"));
    assert_eq!(t.ui.len(), UI_TOKENS.len());
    assert_eq!(t.cursor, Some(col("#526fff")));
}

#[test]
fn theme_from_ghostty_dark_detection() {
    let g = parse_ghostty_theme("background = #101010\nforeground = #eeeeee").unwrap();
    assert_eq!(theme_from_ghostty("x", &g, None).appearance, Appearance::Dark);
}

#[test]
fn theme_from_ghostty_with_base_keeps_ui() {
    let g = parse_ghostty_theme(GHOSTTY_SAMPLE).unwrap();
    let base = builtin("graphite").unwrap();
    let t = theme_from_ghostty("graphite", &g, Some(&base));
    assert_eq!(t.ui, base.ui);
    assert_eq!(t.machine, base.machine);
    assert_eq!(t.appearance, Appearance::Dark);
    assert_eq!(t.ansi[1], col("#ff5555"));
    assert_eq!(t.ansi[2], base.ansi[2]); // not in ghostty palette → kept
    assert_eq!(t.background, col("#fafafa"));
}

// ---------------------------------------------------------------- theme files

#[test]
fn theme_file_parse() {
    let src = r##"
name = "mine"
appearance = "light"
inherits = "paper"
machine = ["#111111", "#222222"]
background = "#ffffff"
cursor = "#ff0000"
[colors]
fg = "#000000"
line = "rgba(0,0,0,.2)"
"##;
    let t = parse_theme_file(src).unwrap();
    assert_eq!(t.name, "mine");
    assert_eq!(t.appearance, Appearance::Light);
    assert_eq!(tok(&t, "fg"), col("#000000"));
    assert_eq!(tok(&t, "line"), col("rgba(0,0,0,.2)"));
    assert_eq!(tok(&t, "err"), col("#b0334c")); // inherited from paper (fu-ui: was #c63b4c)
    assert_eq!(t.machine, vec![col("#111111"), col("#222222")]);
    assert_eq!(t.background, col("#ffffff"));
    assert_eq!(t.cursor, Some(col("#ff0000")));
}

#[test]
fn theme_file_defaults_to_graphite() {
    let t = parse_theme_file("name = \"x\"").unwrap();
    assert_eq!(t.ui, builtin("graphite").unwrap().ui);
}

#[test]
fn theme_file_unknown_token_error() {
    let src = "name = \"x\"\n[colors]\nfg = \"#000000\"\nbogus = \"#ffffff\"\n";
    let e = parse_theme_file(src).unwrap_err();
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].line, 4);
    assert!(e[0].message.contains("bogus"));
}

#[test]
fn theme_file_bad_color_and_ansi_len_and_unknown_key() {
    let e = parse_theme_file("[colors]\nfg = \"#zzz\"\n").unwrap_err();
    assert_eq!((e[0].line, e[0].col), (2, 6));
    let e = parse_theme_file("ansi = [\"#000000\"]\n").unwrap_err();
    assert!(e[0].message.contains("16"));
    let e = parse_theme_file("name = \"x\"\nwat = 1\n").unwrap_err();
    assert_eq!(e[0].line, 2);
    let e = parse_theme_file("inherits = \"nope\"\n").unwrap_err();
    assert!(e[0].message.contains("nope"));
    let e = parse_theme_file("name = [\n").unwrap_err();
    assert!(!e.is_empty());
}

#[test]
fn theme_file_full_ansi() {
    let ansi: Vec<String> = (0..16).map(|i| format!("\"#0000{:02x}\"", i)).collect();
    let t = parse_theme_file(&format!("ansi = [{}]", ansi.join(","))).unwrap();
    assert_eq!(t.ansi[15], Color::rgb(0, 0, 15));
}

// ---------------------------------------------------------------- resolve

fn loader(name: &str) -> Option<String> {
    match name {
        "ghostty:OneLight" => Some(GHOSTTY_SAMPLE.to_string()),
        "ghostty:Broken" => Some("background = nope".into()),
        "~/themes/mine.toml" => Some("name = \"mine\"\n[colors]\nfg = \"#123456\"\n".into()),
        "bad.toml" => Some("[colors]\nnope = \"#000000\"\n".into()),
        _ => None,
    }
}

#[test]
fn resolve_default_is_graphite() {
    let t = resolve_theme(&ThemeSettings::default(), Appearance::Dark, &loader).unwrap();
    assert_eq!(t, builtin("graphite").unwrap());
}

#[test]
fn resolve_builtin_name() {
    let s = ThemeSettings { name: Some("Dracula".into()), ..Default::default() };
    assert_eq!(resolve_theme(&s, Appearance::Light, &loader).unwrap().name, "dracula");
}

#[test]
fn resolve_auto_follows_appearance() {
    let s = ThemeSettings {
        name: Some("dracula".into()),
        auto: Some(("paper".into(), "graphite".into())),
        ..Default::default()
    };
    assert_eq!(resolve_theme(&s, Appearance::Light, &loader).unwrap().name, "paper");
    assert_eq!(resolve_theme(&s, Appearance::Dark, &loader).unwrap().name, "graphite");
}

#[test]
fn resolve_builtin_plus_ghostty_merges() {
    let s = ThemeSettings { name: Some("nightfall".into()), ghostty: Some("OneLight".into()), ..Default::default() };
    let t = resolve_theme(&s, Appearance::Dark, &loader).unwrap();
    let nf = builtin("nightfall").unwrap();
    assert_eq!(t.name, "nightfall");
    assert_eq!(t.ui, nf.ui); // theme sets UI
    assert_eq!(t.ansi[1], col("#ff5555")); // terminal from ghostty
    assert_eq!(t.background, col("#fafafa"));
}

#[test]
fn resolve_ghostty_alone_derives_ui() {
    let s = ThemeSettings { ghostty: Some("OneLight".into()), ..Default::default() };
    let t = resolve_theme(&s, Appearance::Dark, &loader).unwrap();
    assert_eq!(t.name, "OneLight");
    assert_eq!(t.appearance, Appearance::Light);
    assert_eq!(tok(&t, "term"), col("#fafafa"));
}

#[test]
fn resolve_theme_file_and_overrides() {
    let mut colors = BTreeMap::new();
    colors.insert("warn".to_string(), col("#abcdef"));
    let s = ThemeSettings { name: Some("~/themes/mine.toml".into()), colors, ..Default::default() };
    let t = resolve_theme(&s, Appearance::Dark, &loader).unwrap();
    assert_eq!(t.name, "mine");
    assert_eq!(tok(&t, "fg"), col("#123456"));
    assert_eq!(tok(&t, "warn"), col("#abcdef"));
}

#[test]
fn resolve_errors() {
    let missing = ThemeSettings { name: Some("nowhere.toml".into()), ..Default::default() };
    assert!(resolve_theme(&missing, Appearance::Dark, &loader).unwrap_err().contains("not found"));
    let bad = ThemeSettings { name: Some("bad.toml".into()), ..Default::default() };
    assert!(resolve_theme(&bad, Appearance::Dark, &loader).unwrap_err().contains("nope"));
    let g = ThemeSettings { ghostty: Some("Missing".into()), ..Default::default() };
    assert!(resolve_theme(&g, Appearance::Dark, &loader).unwrap_err().contains("Missing"));
    let g = ThemeSettings { ghostty: Some("Broken".into()), ..Default::default() };
    assert!(resolve_theme(&g, Appearance::Dark, &loader).is_err());
    let mut colors = BTreeMap::new();
    colors.insert("bogus".to_string(), col("#000"));
    let o = ThemeSettings { colors, ..Default::default() };
    assert!(resolve_theme(&o, Appearance::Dark, &loader).unwrap_err().contains("bogus"));
}

// ---------------------------------------------------------------- host colors

fn hosts(n: u128) -> Vec<(HostId, String)> {
    (1..=n).map(|i| (HostId::from_u128(i * 7919), format!("h{i}"))).collect()
}

#[test]
fn host_colors_in_palette_order_by_id() {
    let t = builtin("graphite").unwrap();
    let mut hs = hosts(3);
    hs.reverse();
    let m = assign_host_colors(&t, &hs, &BTreeMap::new());
    let ids: Vec<HostId> = m.keys().copied().collect();
    assert_eq!(m[&ids[0]], t.machine[0]);
    assert_eq!(m[&ids[1]], t.machine[1]);
    assert_eq!(m[&ids[2]], t.machine[2]);
}

#[test]
fn host_colors_override_does_not_consume_slot() {
    let t = builtin("graphite").unwrap();
    let hs = hosts(3);
    let mut ov = BTreeMap::new();
    ov.insert("h1".to_string(), col("#f0b36a"));
    let m = assign_host_colors(&t, &hs, &ov);
    assert_eq!(m[&hs[0].0], col("#f0b36a"));
    assert_eq!(m[&hs[1].0], t.machine[0]);
    assert_eq!(m[&hs[2].0], t.machine[1]);
}

#[test]
fn host_colors_wrap() {
    let t = builtin("dracula").unwrap();
    let n = t.machine.len() as u128 + 2;
    let hs = hosts(n);
    let m = assign_host_colors(&t, &hs, &BTreeMap::new());
    assert_eq!(m.len(), n as usize);
    assert_eq!(m[&hs[t.machine.len()].0], t.machine[0]);
    assert_eq!(m[&hs[t.machine.len() + 1].0], t.machine[1]);
}

#[test]
fn host_colors_duplicates_and_empty_palette() {
    let mut t = builtin("graphite").unwrap();
    let mut hs = hosts(2);
    hs.push(hs[0].clone());
    assert_eq!(assign_host_colors(&t, &hs, &BTreeMap::new()).len(), 2);
    t.machine.clear();
    let m = assign_host_colors(&t, &hs, &BTreeMap::new());
    assert!(m.values().all(|c| *c == t.foreground));
}

proptest! {
    #[test]
    fn prop_host_colors_stable_under_permutation(ids in proptest::collection::btree_set(any::<u128>(), 0..12), seed: u64) {
        let t = builtin("graphite").unwrap();
        let hs: Vec<(HostId, String)> = ids.iter().map(|i| (HostId::from_u128(*i), format!("h{i}"))).collect();
        let mut shuffled = hs.clone();
        // deterministic shuffle from seed
        let mut s = seed | 1;
        for i in (1..shuffled.len()).rev() {
            s ^= s << 13; s ^= s >> 7; s ^= s << 17;
            shuffled.swap(i, (s % (i as u64 + 1)) as usize);
        }
        let a = assign_host_colors(&t, &hs, &BTreeMap::new());
        let b = assign_host_colors(&t, &shuffled, &BTreeMap::new());
        prop_assert_eq!(&a, &b);
        // first min(n, palette) hosts get distinct colors
        let k = hs.len().min(t.machine.len());
        let firsts: std::collections::BTreeSet<_> = a.values().take(k).map(|c| c.to_string()).collect();
        prop_assert_eq!(firsts.len(), k);
    }
}

#[allow(dead_code)]
fn hue(c: Color) -> f64 {
    let (r, g, b) = (c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let d = mx - mn;
    if d == 0.0 {
        return 0.0;
    }
    let h = if mx == r { ((g - b) / d).rem_euclid(6.0) } else if mx == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    h * 60.0
}

fn contrast(a: Color, b: Color) -> f64 {
    let (x, y) = (a.luminance(), b.luminance());
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// CIE L*a*b* (D65) of an sRGB color.
fn lab(c: Color) -> (f64, f64, f64) {
    let lin = |v: u8| {
        let c = v as f64 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(c.r), lin(c.g), lin(c.b));
    let (x, y, z) = (0.4124 * r + 0.3576 * g + 0.1805 * b, 0.2126 * r + 0.7152 * g + 0.0722 * b, 0.0193 * r + 0.1192 * g + 0.9505 * b);
    let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x / 0.95047), f(y), f(z / 1.08883));
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

/// LCh(ab) hue in degrees.
fn lch_hue(c: Color) -> f64 {
    let (_, a, b) = lab(c);
    b.atan2(a).to_degrees().rem_euclid(360.0)
}

#[allow(dead_code)]
fn hue_gap(a: f64, b: f64) -> f64 {
    let d = (a - b).abs() % 360.0;
    d.min(360.0 - d)
}

/// CIEDE2000 colour difference.
fn de2000(c1: Color, c2: Color) -> f64 {
    let ((l1, a1, b1), (l2, a2, b2)) = (lab(c1), lab(c2));
    let (c1s, c2s) = (a1.hypot(b1), a2.hypot(b2));
    let cb = (c1s + c2s) / 2.0;
    let g = 0.5 * (1.0 - (cb.powi(7) / (cb.powi(7) + 25f64.powi(7))).sqrt());
    let (a1p, a2p) = ((1.0 + g) * a1, (1.0 + g) * a2);
    let (c1p, c2p) = (a1p.hypot(b1), a2p.hypot(b2));
    let h = |b: f64, a: f64| b.atan2(a).to_degrees().rem_euclid(360.0);
    let (h1p, h2p) = (h(b1, a1p), h(b2, a2p));
    let dl = l2 - l1;
    let dc = c2p - c1p;
    let mut dh = h2p - h1p;
    if c1p * c2p == 0.0 {
        dh = 0.0;
    } else if dh > 180.0 {
        dh -= 360.0;
    } else if dh < -180.0 {
        dh += 360.0;
    }
    let dhh = 2.0 * (c1p * c2p).sqrt() * (dh / 2.0).to_radians().sin();
    let lb = (l1 + l2) / 2.0;
    let cbp = (c1p + c2p) / 2.0;
    let hb = if c1p * c2p == 0.0 {
        h1p + h2p
    } else if (h1p - h2p).abs() <= 180.0 {
        (h1p + h2p) / 2.0
    } else if h1p + h2p < 360.0 {
        (h1p + h2p + 360.0) / 2.0
    } else {
        (h1p + h2p - 360.0) / 2.0
    };
    let cos = |d: f64| d.to_radians().cos();
    let t = 1.0 - 0.17 * cos(hb - 30.0) + 0.24 * cos(2.0 * hb) + 0.32 * cos(3.0 * hb + 6.0) - 0.20 * cos(4.0 * hb - 63.0);
    let dth = 30.0 * (-((hb - 275.0) / 25.0).powi(2)).exp();
    let rc = 2.0 * (cbp.powi(7) / (cbp.powi(7) + 25f64.powi(7))).sqrt();
    let sl = 1.0 + 0.015 * (lb - 50.0).powi(2) / (20.0 + (lb - 50.0).powi(2)).sqrt();
    let sc = 1.0 + 0.045 * cbp;
    let sh = 1.0 + 0.015 * cbp * t;
    let rt = -(2.0 * dth).to_radians().sin() * rc;
    ((dl / sl).powi(2) + (dc / sc).powi(2) + (dhh / sh).powi(2) + rt * (dc / sc) * (dhh / sh)).sqrt()
}

#[test]
fn de2000_matches_reference_pairs() {
    // identity, symmetry, and black↔white = 100 (L* 0 → 100, no chroma)
    let c = |s: &str| s.parse::<Color>().unwrap();
    assert!(de2000(c("#ffffff"), c("#ffffff")) < 1e-9);
    assert!((de2000(c("#ff0000"), c("#00ff00")) - de2000(c("#00ff00"), c("#ff0000"))).abs() < 1e-9);
    let d = de2000(c("#000000"), c("#ffffff"));
    assert!((d - 100.0).abs() < 0.5, "{d}");
}

/// LCh(ab) chroma.
fn chroma(c: Color) -> f64 {
    let (_, a, b) = lab(c);
    a.hypot(b)
}

/// Composite an rgba token over an opaque background.
fn over(fg: Color, bg: Color) -> Color {
    let a = fg.a as f64 / 255.0;
    let m = |x: u8, y: u8| (x as f64 * a + y as f64 * (1.0 - a)).round() as u8;
    Color::rgb(m(fg.r, bg.r), m(fg.g, bg.g), m(fg.b, bg.b))
}

fn in_hue(h: f64, lo: f64, hi: f64) -> bool {
    if lo <= hi { (lo..=hi).contains(&h) } else { h >= lo || h <= hi }
}

/// R3 V8 (orchestrator rule, round 3), every built-in theme:
/// 1. ≥ 6 machine slots, each theme its own palette;
/// 2. slot order follows the mock: 0 blue (local Mac), 1 amber/orange (atlas), 2 green (forge),
///    3 pink/rose (prod-box), then extra hues;
/// 3. CIEDE2000 ≥ 20 from ok, warn, err, addfg, delfg; the amber slot ≥ 25 from warn;
/// 4. ≥ 20 between any two machine colors;
/// 5. no neon, no mud, never grey: L* 56–80 / C* 35–72 on dark themes, L* 35–58 / C* 30–62 on paper (C* ≥ 30 always);
/// 6. ≥ 3:1 on the pane header (`term`), status bar / inspector (`insp`) and sidebar (`side` over `term`).
#[test]
fn machine_colors_never_collide_with_meaning_colors() {
    for name in ["graphite", "dracula", "nightfall", "paper"] {
        let t = builtin(name).unwrap();
        // paper: its ok / addfg greens (L* 45–55) leave no mid-tone green ≥ 20 away, so forge's
        // slot is the nearest clear hue, teal
        let green = if name == "paper" { (190.0, 245.0) } else { (120.0, 165.0) };
        let hue_bands = [(235.0, 290.0), (45.0, 75.0), green, (330.0, 20.0)];
        let m = &t.machine;
        assert!(m.len() >= 6, "{name}: {} machine colors", m.len());
        for (i, (lo, hi)) in hue_bands.iter().enumerate() {
            let h = lch_hue(m[i]);
            assert!(in_hue(h, *lo, *hi), "{name} slot {i} {} hue {h:.0}° not in {lo}–{hi}", m[i].hex6());
        }
        let warn = t.token("warn").unwrap();
        assert!(de2000(m[1], warn) >= 25.0, "{name} amber {} vs warn {}: {:.1}", m[1].hex6(), warn.hex6(), de2000(m[1], warn));
        for k in ["ok", "warn", "err", "addfg", "delfg"] {
            let mc = t.token(k).unwrap();
            for (i, c) in m.iter().enumerate() {
                let de = de2000(*c, mc);
                assert!(de >= 20.0, "{name} machine[{i}] {} vs {k} {}: ΔE2000 {de:.1}", c.hex6(), mc.hex6());
            }
        }
        let term = t.token("term").unwrap();
        let bgs = [term, t.token("insp").unwrap(), over(t.token("side").unwrap(), term)];
        let (lb, cb) = if name == "paper" { ((35.0, 58.0), (30.0, 62.0)) } else { ((56.0, 80.0), (35.0, 72.0)) };
        for (i, a) in m.iter().enumerate() {
            let (l, _, _) = lab(*a);
            let c = chroma(*a);
            assert!(l >= lb.0 - 0.5 && l <= lb.1 + 0.5, "{name} machine[{i}] {} L* {l:.0}", a.hex6());
            assert!(c >= 30.0 && c >= cb.0 - 0.5 && c <= cb.1 + 0.5, "{name} machine[{i}] {} C* {c:.0}", a.hex6());
            for bg in bgs {
                assert!(contrast(*a, bg) >= 3.0, "{name} machine[{i}] {} on {}: {:.2}:1", a.hex6(), bg.hex6(), contrast(*a, bg));
            }
            for (j, b) in m.iter().enumerate().skip(i + 1) {
                let de = de2000(*a, *b);
                assert!(de >= 20.0, "{name} machine[{i}] {} vs machine[{j}] {}: ΔE2000 {de:.1}", a.hex6(), b.hex6());
            }
        }
    }
}

/// R3: paper's warn is an ochre, still readable text (≥ 4.5:1) on its background.
#[test]
fn paper_warn_is_readable_ochre() {
    let t = builtin("paper").unwrap();
    let w = t.token("warn").unwrap();
    assert!(contrast(w, t.token("term").unwrap()) >= 4.5);
    let h = lch_hue(w);
    assert!((75.0..=100.0).contains(&h), "warn hue {h:.0}");
}

/// R3 R3: six hosts get six different colors in every theme.
#[test]
fn six_hosts_get_six_colors() {
    for name in ["graphite", "dracula", "nightfall", "paper"] {
        let t = builtin(name).unwrap();
        let hosts: Vec<(HostId, String)> = (1..=6).map(|i| (HostId::from_u128(i), format!("h{i}"))).collect();
        let m = assign_host_colors_ordered(&t, &hosts, &BTreeMap::new());
        let set: std::collections::BTreeSet<String> = m.values().map(|c| c.hex6()).collect();
        assert_eq!(set.len(), 6, "{name}");
    }
}

/// V1: paper's 16 terminal colors are readable text on its background (WCAG AA 4.5:1).
#[test]
fn paper_ansi_meets_wcag_aa() {
    let t = builtin("paper").unwrap();
    let bg = t.token("term").unwrap_or(t.background);
    for (i, c) in t.ansi.iter().enumerate().skip(1) {
        let r = contrast(*c, bg);
        assert!(r >= 4.5, "paper ansi[{i}] {} on {}: {r:.2}:1", c.hex6(), bg.hex6());
    }
}
