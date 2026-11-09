//! h03: theme → panel tokens. Our own derivation (see `src/derive.rs`); these tests pin its contract:
//! every reference theme derives all tokens, the contrast floor holds, the cascade order wins, and the
//! light/dark switch picks the right ratios.

use std::path::{Path, PathBuf};

use mmux_herdr::derive::{
    self, contrast, lightness, mix, Appearance, Oklab, MARK_CONTRAST, MARK_TOKENS, PRESETS,
    TEXT_CONTRAST, TEXT_TOKENS, TOKENS,
};
use mmux_herdr::formats::{layout, theme, theme::ThemeFile, ColorRef};
use mmux_herdr::Rgba;

fn ref_dir() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ref");
    assert!(p.is_dir(), "tests/fixtures/ref is missing ({})", p.display());
    p
}

fn ref_themes() -> Vec<(String, ThemeFile)> {
    let r = ref_dir();
    let mut out = Vec::new();
    for rel in [
        "app/defaults/themes/atom-one-dark.json",
        "app/defaults/themes/win98.json",
        "px/themes/pixel-hq.json",
    ] {
        let text = std::fs::read_to_string(r.join(rel)).unwrap();
        let parsed = theme::parse(rel, &text).unwrap_or_else(|e| panic!("{rel}: {e:?}"));
        out.push((rel.to_string(), parsed.value));
    }
    out
}

fn all_themes() -> Vec<(String, ThemeFile)> {
    let mut v = ref_themes();
    for p in PRESETS {
        v.push((p.to_string(), derive::preset(p).unwrap()));
    }
    v
}

fn rgba(s: &str) -> Rgba {
    Rgba::parse(s).unwrap()
}

#[test]
fn every_theme_derives_every_token() {
    for (name, t) in all_themes() {
        let p = derive::derive(&t);
        for tok in TOKENS {
            let c = p.get(tok).unwrap_or_else(|| panic!("{name}: no {tok}"));
            if tok != "selection" {
                assert_eq!(c.3, 255, "{name}: derived {tok} is opaque");
            }
        }
        for i in 0..16 {
            assert_eq!(
                p.get(&format!("ansi{i}")),
                Some(t.ansi[i]),
                "{name}: ansi{i}"
            );
        }
        assert_eq!(p.tokens.len(), 23 + 16, "{name}: no extra derived tokens");
        assert_eq!(p.get("background"), Some(t.background), "{name}");
        assert_eq!(p.get("selection"), Some(t.selection), "{name}");
        let json = p.to_json();
        assert_eq!(json["background"], t.background.to_hex());
    }
}

#[test]
fn appearance_switch() {
    let expect = [
        ("app/defaults/themes/atom-one-dark.json", Appearance::Dark),
        ("app/defaults/themes/win98.json", Appearance::Light),
        ("px/themes/pixel-hq.json", Appearance::Dark),
        ("graphite", Appearance::Dark),
        ("ink", Appearance::Dark),
        ("moss", Appearance::Dark),
        ("paper", Appearance::Light),
    ];
    let themes = all_themes();
    for (name, want) in expect {
        let t = &themes.iter().find(|(n, _)| n == name).unwrap().1;
        let p = derive::derive(t);
        assert_eq!(p.appearance, want, "{name}");
        // Dark uses the bright ansi slots for status/accent (when they read), light the normal ones.
        let (blocked, accent) = match want {
            Appearance::Dark => (t.ansi[9], t.ansi[12]),
            Appearance::Light => (t.ansi[1], t.ansi[4]),
        };
        if contrast(blocked, t.background) >= MARK_CONTRAST {
            assert_eq!(p.get("blocked"), Some(blocked), "{name}: blocked slot");
        }
        if contrast(accent, t.background) >= MARK_CONTRAST {
            assert_eq!(p.get("accent"), Some(accent), "{name}: accent slot");
        }
    }
}

#[test]
fn dark_and_light_ratios_differ() {
    // graphite and paper share nothing but the rule; check the per-appearance steps land where the rule says.
    let g = derive::derive(&derive::preset("graphite").unwrap());
    let p = derive::derive(&derive::preset("paper").unwrap());
    let drop = |pal: &derive::Palette, tok: &str| {
        lightness(pal.get("background").unwrap()) - lightness(pal.get(tok).unwrap())
    };
    assert!((drop(&g, "canvas") - derive::DARK.canvas_drop).abs() < 0.01);
    assert!((drop(&p, "canvas") - derive::LIGHT.canvas_drop).abs() < 0.01);
    // Raised moves toward the foreground: lighter on dark, darker on light.
    assert!(drop(&g, "raised") < 0.0);
    assert!(drop(&p, "raised") > 0.0);
    assert_eq!(
        g.get("raised"),
        Some(mix(rgba("#191b24"), rgba("#dfe2ea"), derive::DARK.raised))
    );
}

#[test]
fn contrast_floor_holds() {
    for (name, t) in all_themes() {
        let p = derive::derive(&t);
        let bgs = ["canvas", "background", "chrome"].map(|k| p.get(k).unwrap());
        for tok in TEXT_TOKENS {
            let c = p.get(tok).unwrap();
            for (bg_name, bg) in ["canvas", "background", "chrome"].iter().zip(bgs) {
                let r = contrast(c, bg);
                assert!(
                    r >= TEXT_CONTRAST,
                    "{name}: {tok} {c} on {bg_name} {bg} = {r:.2}"
                );
            }
        }
        for tok in MARK_TOKENS {
            let r = contrast(p.get(tok).unwrap(), bgs[1]);
            assert!(r >= MARK_CONTRAST, "{name}: {tok} on background = {r:.2}");
        }
        let r = contrast(
            p.get("accent_foreground").unwrap(),
            p.get("accent").unwrap(),
        );
        assert!(
            r >= TEXT_CONTRAST,
            "{name}: accent_foreground on accent = {r:.2}"
        );
        let r = contrast(p.get("solid_foreground").unwrap(), p.get("solid").unwrap());
        assert!(
            r >= TEXT_CONTRAST,
            "{name}: solid_foreground on solid = {r:.2}"
        );
        // Text hierarchy survives the floor: foreground ≥ muted ≥ dim in contrast on canvas.
        let on = |tok: &str| contrast(p.get(tok).unwrap(), bgs[0]);
        assert!(on("foreground") >= on("muted") - 1e-9, "{name}");
        assert!(on("muted") >= on("dim") - 1e-9, "{name}");
    }
}

#[test]
fn floor_lifts_unreadable_foreground() {
    // win98's terminal fg (#c0c0c0) on white is ~1.8:1; the derived panel foreground must be lifted.
    let (_, w) = ref_themes()
        .into_iter()
        .find(|(n, _)| n.contains("win98"))
        .unwrap();
    assert!(contrast(w.foreground, w.background) < TEXT_CONTRAST);
    let d = derive::derive(&w);
    assert_ne!(d.get("foreground"), Some(w.foreground));
    assert!(contrast(d.get("foreground").unwrap(), d.get("canvas").unwrap()) >= TEXT_CONTRAST);
}

#[test]
fn theme_colors_override_derived() {
    let (_, w) = ref_themes()
        .into_iter()
        .find(|(n, _)| n.contains("win98"))
        .unwrap();
    let p = derive::theme_palette(&w);
    for (k, c) in &w.colors {
        assert_eq!(p.get(k), Some(*c), "win98 colors.{k}");
    }
    // `ring` is not one of the 23 but an override may add it.
    assert_eq!(p.get("ring"), Some(rgba("#000000")));
    // Tokens it does not name stay derived.
    assert_eq!(p.get("canvas"), derive::derive(&w).get("canvas"));
}

#[test]
fn layout_colors_win_over_theme_colors() {
    let r = ref_dir();
    let (_, w) = ref_themes()
        .into_iter()
        .find(|(n, _)| n.contains("win98"))
        .unwrap();
    let layer: Vec<(String, ColorRef)> = vec![
        ("surface".into(), ColorRef::Hex(rgba("#123456"))),
        ("chrome".into(), ColorRef::Token("raised".into())),
        (
            "terminal_foreground".into(),
            ColorRef::Hex(rgba("#ffffff80")),
        ),
        ("hover".into(), ColorRef::Token("no_such_token".into())),
    ];
    let settings: Vec<(String, ColorRef)> = vec![
        ("surface".into(), ColorRef::Hex(rgba("#abcdef"))),
        ("dim".into(), ColorRef::Hex(rgba("#0a0b0c"))),
    ];
    let (p, diags) = derive::resolve(&w, &[&settings, &layer], "layouts/x.json");
    assert_eq!(
        p.get("surface"),
        Some(rgba("#123456")),
        "layout > settings > theme"
    );
    assert_eq!(
        p.get("dim"),
        Some(rgba("#0a0b0c")),
        "settings > theme colors"
    );
    assert_eq!(
        p.get("chrome"),
        Some(rgba("#dfdfdf")),
        "token ref → theme-level raised"
    );
    assert_eq!(p.get("terminal_foreground"), Some(rgba("#ffffff80")));
    assert_eq!(
        p.get("hover"),
        Some(rgba("#dfdfdf")),
        "bad ref keeps theme colors.hover"
    );
    assert_eq!(diags.len(), 1);
    assert!(diags[0].msg.contains("no_such_token"), "{:?}", diags[0]);

    // Pixel HQ: its layout colors over its theme.
    let text = std::fs::read_to_string(r.join("px/layouts/pixel-hq.json")).unwrap();
    let lay = layout::parse("layouts/pixel-hq.json", &text).unwrap().value;
    let (_, px) = ref_themes()
        .into_iter()
        .find(|(n, _)| n.contains("pixel-hq"))
        .unwrap();
    let (p, diags) = derive::resolve(&px, &[&lay.root.look.colors], "layouts/pixel-hq.json");
    assert!(diags.is_empty(), "{diags:?}");
    for (tok, hex) in [
        ("accent", "#89b4fa"),
        ("chrome", "#181825"),
        ("canvas", "#11111b"),
        ("background", "#1e1e2e"),
        ("surface", "#262637"),
        ("raised", "#313244"),
        ("border", "#ffffff14"),
        ("hover", "#ffffff10"),
        ("selected", "#ffffff14"),
    ] {
        assert_eq!(p.get(tok), Some(rgba(hex)), "pixel-hq {tok}");
    }
    // Tokens Pixel HQ leaves to derivation are still there and readable.
    for tok in ["dim", "muted", "blocked", "input", "popover", "solid"] {
        assert!(p.get(tok).is_some(), "pixel-hq {tok}");
    }
}

#[test]
fn oklab_round_trips_srgb() {
    for s in [
        "#000000", "#ffffff", "#1e1e2e", "#89b4fa", "#ff0000", "#00ff00", "#0000ff", "#c0c0c0",
    ] {
        let c = rgba(s);
        assert_eq!(Oklab::from_rgba(c).to_rgba(255), c, "{s}");
    }
    assert!((lightness(rgba("#ffffff")) - 1.0).abs() < 1e-3);
    assert_eq!(mix(rgba("#102030"), rgba("#ffffff"), 0.0), rgba("#102030"));
    assert_eq!(mix(rgba("#102030"), rgba("#ffffff"), 1.0), rgba("#ffffff"));
}

#[test]
fn presets_exist_and_unknown_is_none() {
    for p in PRESETS {
        assert!(derive::preset(p).is_some(), "{p}");
    }
    assert!(derive::preset("GRAPHITE").is_some());
    assert!(derive::preset("solarized").is_none());
}

/// fu: mmux's own built-in themes (dracula, nightfall, …) are engine presets, built from mmux's theme data, so
/// a layout or a pick naming one loads with no `themes/<name>.json` written. Before: `preset("dracula")` was
/// `None` and the CLI / app wrote the file on first pick.
#[test]
fn mmux_builtin_themes_are_presets() {
    for name in mmux_model::theme::BUILTIN_THEMES {
        assert!(PRESETS.contains(&name), "{name} is not in PRESETS");
        let p = derive::preset(name).unwrap_or_else(|| panic!("no preset {name}"));
        if ["dracula", "nightfall"].contains(&name) {
            // exactly the file mmux used to write on first pick
            let text = mmux_model::theme_herdr::builtin_herdr_theme_json(name).unwrap();
            let file = theme::parse(&format!("themes/{name}.json"), &text)
                .unwrap()
                .value;
            assert_eq!(p, file, "{name}");
        }
    }
    assert_eq!(
        derive::preset("dracula").unwrap().background,
        rgba("#282a36")
    );
    assert_eq!(derive::preset("Nightfall"), derive::preset("nightfall"));
}
