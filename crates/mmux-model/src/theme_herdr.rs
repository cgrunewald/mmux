//! herdr-app theme files ⇄ mmux [`Theme`] (h03), so a herdr theme works in plain mmux
//! (`theme import herdr <file>`) and an mmux theme can be written as a herdr theme.
//!
//! A herdr theme (`themes/<name>.json`, INVENTORY §1.1) is `{background, foreground, selection, cursor?,
//! ansi: [16], colors?: {token: color}}`. Terminal colors map 1:1 (`selection` ↔ `selection_bg`). mmux
//! interface tokens are derived from the terminal colors exactly as for Ghostty imports
//! ([`theme_from_ghostty`]); herdr panel-token overrides in `colors{}` then replace the mmux tokens they
//! correspond to ([`TOKEN_MAP`]). herdr tokens without an mmux counterpart are kept in
//! [`HerdrTheme::colors`] only. Pure: the caller reads the file.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::theme::{theme_from_ghostty, Appearance, Color, GhosttyTheme, Theme, ThemeDiag};

/// A herdr-app theme file.
#[derive(Debug, Clone, PartialEq)]
pub struct HerdrTheme {
    pub background: Color,
    pub foreground: Color,
    pub selection: Color,
    pub cursor: Option<Color>,
    pub ansi: [Color; 16],
    /// Panel-token overrides (`colors{}`), token name → color.
    pub colors: BTreeMap<String, Color>,
}

/// herdr panel token ↔ mmux interface token. Used both ways.
pub const TOKEN_MAP: [(&str, &str); 13] = [
    ("chrome", "side"),
    ("surface", "insp"),
    ("popover", "pop"),
    ("border", "line"),
    ("input", "input"), // fu-ui: herdr input = control outline (was line2, a hairline)
    ("hover", "hover"),
    ("selected", "sel"),
    ("muted", "muted"),
    ("dim", "faint"),
    ("accent", "fn"),
    ("done", "ok"),
    ("blocked", "err"),
    ("working", "warn"),
];

fn diag(line: usize, col: usize, message: String) -> ThemeDiag {
    ThemeDiag { line: line.max(1), col: col.max(1), message }
}

fn color_of(key: &str, v: &Value, errs: &mut Vec<ThemeDiag>) -> Option<Color> {
    match v.as_str().map(str::parse::<Color>) {
        Some(Ok(c)) => Some(c),
        _ => {
            errs.push(diag(1, 1, format!("{key}: invalid color {v}")));
            None
        }
    }
}

/// Parse a herdr theme JSON file. Unknown top-level keys are ignored; missing required keys, bad colors and
/// an `ansi` that is not exactly 16 colors are errors. JSON syntax errors carry line/column; value errors
/// point at 1:1 (serde_json keeps no value spans).
pub fn parse_herdr_theme(src: &str) -> Result<HerdrTheme, Vec<ThemeDiag>> {
    let v: Value = serde_json::from_str(src).map_err(|e| vec![diag(e.line(), e.column(), e.to_string())])?;
    let Some(o) = v.as_object() else {
        return Err(vec![diag(1, 1, "a herdr theme must be a JSON object".into())]);
    };
    let mut errs = Vec::new();
    let req = |key: &str, errs: &mut Vec<ThemeDiag>| match o.get(key) {
        Some(v) => color_of(key, v, errs),
        None => {
            errs.push(diag(1, 1, format!("missing required key {key:?}")));
            None
        }
    };
    let background = req("background", &mut errs);
    let foreground = req("foreground", &mut errs);
    let selection = req("selection", &mut errs);
    let cursor = o.get("cursor").and_then(|v| color_of("cursor", v, &mut errs));
    let ansi = match o.get("ansi").and_then(Value::as_array) {
        Some(a) if a.len() == 16 => {
            let cs: Vec<Option<Color>> = a.iter().map(|c| color_of("ansi", c, &mut errs)).collect();
            cs.into_iter().collect::<Option<Vec<_>>>().map(|v| <[Color; 16]>::try_from(v).expect("16"))
        }
        Some(a) => {
            errs.push(diag(1, 1, format!("ansi needs 16 colors, got {}", a.len())));
            None
        }
        None => {
            errs.push(diag(1, 1, "missing required key \"ansi\" (16 colors)".into()));
            None
        }
    };
    let mut colors = BTreeMap::new();
    match o.get("colors") {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if let Some(c) = color_of(&format!("colors.{k}"), v, &mut errs) {
                    colors.insert(k.clone(), c);
                }
            }
        }
        Some(_) => errs.push(diag(1, 1, "colors must be an object of colors".into())),
    }
    match (background, foreground, selection, ansi) {
        (Some(background), Some(foreground), Some(selection), Some(ansi)) if errs.is_empty() => {
            Ok(HerdrTheme { background, foreground, selection, cursor, ansi, colors })
        }
        _ => Err(errs),
    }
}

/// A herdr theme as an mmux [`Theme`] named `name`.
pub fn theme_from_herdr(name: &str, h: &HerdrTheme) -> Theme {
    let g = GhosttyTheme {
        palette: (0u8..16).zip(h.ansi).collect(),
        background: Some(h.background),
        foreground: Some(h.foreground),
        cursor_color: h.cursor,
        cursor_text: None,
        selection_background: Some(h.selection),
        selection_foreground: None,
    };
    let mut t = theme_from_ghostty(name, &g, None);
    // Light/dark from the pair itself (a light theme can have a mid-grey background).
    t.appearance = if h.background.luminance() < h.foreground.luminance() { Appearance::Dark } else { Appearance::Light };
    for (herdr, mmux) in TOKEN_MAP {
        if let Some(c) = h.colors.get(herdr) {
            t.ui.insert(mmux.to_string(), *c);
        }
    }
    if let Some(c) = h.colors.get("foreground") {
        t.ui.insert("fg".into(), *c);
    }
    t
}

/// An mmux [`Theme`] as a herdr theme. Interface tokens with a herdr counterpart go to `colors{}`.
pub fn herdr_from_theme(t: &Theme) -> HerdrTheme {
    let colors: BTreeMap<String, Color> = TOKEN_MAP
        .iter()
        .filter_map(|(herdr, mmux)| t.ui.get(*mmux).map(|c| (herdr.to_string(), *c)))
        .chain(t.ui.get("fg").filter(|c| **c != t.foreground).map(|c| ("foreground".to_string(), *c)))
        .collect();
    HerdrTheme {
        background: t.background,
        foreground: t.foreground,
        selection: t.selection_bg.unwrap_or_else(|| t.background.mix(t.foreground, 0.2)),
        cursor: t.cursor,
        ansi: t.ansi,
        colors,
    }
}

/// mmux's built-in theme `name` (graphite, dracula, nightfall, paper) as a herdr theme file's text
/// (`themes/<name>.json`, trailing newline). `None` = not an mmux built-in. The herdr engine only knows its
/// own presets plus `themes/*.json`, so `mmux herdr theme <name>` and the app's `herdr theme <name>` write
/// this file for an mmux built-in the engine has no preset for; from then on every side sees the same name.
pub fn builtin_herdr_theme_json(name: &str) -> Option<String> {
    crate::theme::builtin(name).map(|t| herdr_theme_json(&herdr_from_theme(&t)) + "\n")
}

/// herdr theme JSON (2-space pretty), keys in the documented order.
pub fn herdr_theme_json(h: &HerdrTheme) -> String {
    let mut o = Map::new();
    let s = |c: &Color| Value::String(c.to_string());
    o.insert("background".into(), s(&h.background));
    o.insert("foreground".into(), s(&h.foreground));
    o.insert("selection".into(), s(&h.selection));
    if let Some(c) = &h.cursor {
        o.insert("cursor".into(), s(c));
    }
    o.insert("ansi".into(), Value::Array(h.ansi.iter().map(s).collect()));
    if !h.colors.is_empty() {
        o.insert("colors".into(), Value::Object(h.colors.iter().map(|(k, c)| (k.clone(), s(c))).collect()));
    }
    serde_json::to_string_pretty(&Value::Object(o)).expect("json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{builtin, BUILTIN_THEMES};

    const PIXEL_HQ: &str = r##"{
      "background": "#1e1e2e", "foreground": "#cdd6f4", "selection": "#585b70", "cursor": "#89b4fa",
      "ansi": ["#45475a","#f38ba8","#a6e3a1","#f9e2af","#89b4fa","#f5c2e7","#94e2d5","#bac2de",
               "#585b70","#f38ba8","#a6e3a1","#f9e2af","#89b4fa","#f5c2e7","#94e2d5","#a6adc8"]
    }"##;

    const WIN98: &str = r##"{
      "background": "#ffffff", "foreground": "#c0c0c0", "selection": "#000080", "cursor": "#c0c0c0",
      "ansi": ["#555555","#aa0000","#00aa00","#aa5500","#0000bb","#aa00aa","#00aaaa","#aaaaaa",
               "#555555","#ff5555","#55ff55","#ffff55","#5555ff","#ff55ff","#55ffff","#ffffff"],
      "colors": { "foreground": "#000000", "surface": "#c0c0c0", "border": "#808080", "ring": "#000000",
                  "accent": "#000080", "blocked": "#ff0000" }
    }"##;

    #[test]
    fn herdr_to_mmux_keeps_terminal_colors_exact() {
        for src in [PIXEL_HQ, WIN98] {
            let h = parse_herdr_theme(src).unwrap();
            let t = theme_from_herdr("x", &h);
            assert_eq!(t.background, h.background);
            assert_eq!(t.foreground, h.foreground);
            assert_eq!(t.ansi, h.ansi);
            assert_eq!(t.cursor, h.cursor);
            assert_eq!(t.selection_bg, Some(h.selection));
            // and back: bg/fg/ansi/selection/cursor exact, overrides with an mmux counterpart survive
            let back = herdr_from_theme(&t);
            assert_eq!((back.background, back.foreground, back.ansi), (h.background, h.foreground, h.ansi));
            assert_eq!((back.selection, back.cursor), (h.selection, h.cursor));
            for (k, c) in &h.colors {
                if TOKEN_MAP.iter().any(|(hk, _)| hk == k) || k == "foreground" {
                    assert_eq!(back.colors.get(k), Some(c), "colors.{k}");
                }
            }
        }
    }

    #[test]
    fn mmux_builtins_round_trip_through_herdr_json() {
        for n in BUILTIN_THEMES {
            let t = builtin(n).unwrap();
            let json = herdr_theme_json(&herdr_from_theme(&t));
            let h = parse_herdr_theme(&json).unwrap();
            let t2 = theme_from_herdr(n, &h);
            assert_eq!((t2.background, t2.foreground, t2.ansi), (t.background, t.foreground, t.ansi), "{n}");
            assert_eq!(t2.appearance, t.appearance, "{n}");
            for (_, mmux) in TOKEN_MAP {
                assert_eq!(t2.ui.get(mmux), t.ui.get(mmux), "{n}: {mmux}");
            }
        }
    }

    #[test]
    fn overrides_map_to_mmux_tokens_and_appearance() {
        let t = theme_from_herdr("win98", &parse_herdr_theme(WIN98).unwrap());
        assert_eq!(t.appearance, Appearance::Light);
        assert_eq!(t.token("insp"), Some("#c0c0c0".parse().unwrap()));
        assert_eq!(t.token("line"), Some("#808080".parse().unwrap()));
        assert_eq!(t.token("fn"), Some("#000080".parse().unwrap()));
        assert_eq!(t.token("err"), Some("#ff0000".parse().unwrap()));
        assert_eq!(t.token("fg"), Some("#000000".parse().unwrap()));
        let px = theme_from_herdr("px", &parse_herdr_theme(PIXEL_HQ).unwrap());
        assert_eq!(px.appearance, Appearance::Dark);
    }

    #[test]
    fn bad_files_are_errors() {
        assert!(parse_herdr_theme("[]").is_err());
        assert!(parse_herdr_theme("{").is_err());
        let e = parse_herdr_theme(&PIXEL_HQ.replace(r##","#a6adc8"]"##, "]")).unwrap_err();
        assert!(e[0].message.contains("16 colors, got 15"), "{e:?}");
        let e = parse_herdr_theme(&PIXEL_HQ.replace("#cdd6f4", "nope")).unwrap_err();
        assert!(e[0].message.contains("foreground"), "{e:?}");
        let e = parse_herdr_theme(r##"{"foreground":"#fff"}"##).unwrap_err();
        assert!(e.iter().any(|d| d.message.contains("background")));
    }
}
