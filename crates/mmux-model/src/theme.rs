//! Themes (design.html §11 "Color & themes", task T1).
//!
//! A theme is one set of named colors: interface tokens (the CSS variables of
//! docs/mocks.html), a machine palette, and the 16 terminal colors. Built-ins:
//! graphite (default), dracula, nightfall, paper (light). Ghostty theme files can
//! be imported for the terminal colors. Pure: every file read is done by the I/O
//! layer and handed in through a `load` closure.

use std::{collections::BTreeMap, fmt, str::FromStr};

use mmux_proto::ids::HostId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

// ---------------------------------------------------------------- Color

/// An sRGB color with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    /// WCAG relative luminance (0 = black, 1 = white), ignoring alpha.
    pub fn luminance(&self) -> f64 {
        fn ch(v: u8) -> f64 {
            let c = v as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * ch(self.r) + 0.7152 * ch(self.g) + 0.0722 * ch(self.b)
    }
    /// WCAG contrast ratio with `other` (1..21).
    pub fn contrast(&self, other: &Color) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    /// Text color for labels drawn on this color: the first candidate with ≥ 4.5:1,
    /// else black or white, whichever reads better.
    pub fn text_on(&self, candidates: &[Color]) -> Color {
        candidates.iter().copied().find(|c| self.contrast(c) >= 4.5).unwrap_or_else(|| {
            let (k, w) = (Color::rgb(0, 0, 0), Color::rgb(255, 255, 255));
            if self.contrast(&k) >= self.contrast(&w) { k } else { w }
        })
    }
    /// `#rrggbb`, alpha dropped.
    pub fn hex6(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
    /// Same color with alpha set from a 0..1 float.
    pub fn with_alpha(self, a: f64) -> Self {
        Self { a: alpha_u8(a), ..self }
    }
    /// Linear mix: `t = 0` → self, `t = 1` → other (alpha of self kept).
    pub fn mix(self, other: Color, t: f64) -> Self {
        let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round().clamp(0.0, 255.0) as u8;
        Self { r: m(self.r, other.r), g: m(self.g, other.g), b: m(self.b, other.b), a: self.a }
    }
}

fn alpha_u8(a: f64) -> u8 {
    (a.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid color {0:?}")]
pub struct ColorParseError(pub String);

fn hexpair(s: &str) -> Option<u8> {
    u8::from_str_radix(s, 16).ok()
}

fn parse_hex(h: &str) -> Option<Color> {
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        3 => {
            let d = |i: usize| hexpair(&h[i..i + 1]).map(|v| v * 17);
            Some(Color::rgb(d(0)?, d(1)?, d(2)?))
        }
        6 | 8 => {
            let p = |i: usize| hexpair(&h[i..i + 2]);
            let a = if h.len() == 8 { p(6)? } else { 255 };
            Some(Color::rgba(p(0)?, p(2)?, p(4)?, a))
        }
        _ => None,
    }
}

fn parse_func(s: &str) -> Option<Color> {
    let (name, rest) = s.split_once('(')?;
    let inner = rest.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let comp = |p: &str| p.parse::<u16>().ok().filter(|v| *v <= 255).map(|v| v as u8);
    match (name.trim(), parts.len()) {
        ("rgb", 3) => Some(Color::rgb(comp(parts[0])?, comp(parts[1])?, comp(parts[2])?)),
        ("rgba", 4) => {
            let a: f64 = parts[3].parse().ok()?;
            if !(0.0..=1.0).contains(&a) {
                return None;
            }
            Some(Color::rgba(comp(parts[0])?, comp(parts[1])?, comp(parts[2])?, alpha_u8(a)))
        }
        _ => None,
    }
}

impl FromStr for Color {
    type Err = ColorParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        let c = if let Some(h) = t.strip_prefix('#') {
            parse_hex(h)
        } else if t.contains('(') {
            parse_func(t)
        } else if t.len() == 6 {
            // Ghostty allows bare rrggbb.
            parse_hex(t)
        } else {
            None
        };
        c.ok_or_else(|| ColorParseError(s.to_string()))
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.a == 255 {
            write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            write!(f, "#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

fn c(s: &str) -> Color {
    s.parse().expect("builtin color")
}

// ---------------------------------------------------------------- Theme

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    Light,
    Dark,
}

/// The interface tokens every theme defines (CSS variables of docs/mocks.html).
///
/// fu-ui (WCAG 2.2 AA, Diptych review): every token drawn as meaningful text (`fg`, `text`, `muted`, `ok`,
/// `err`, `warn`, `kw`, `fn`, `addfg`, `delfg`) is ≥ 4.5:1 on every surface it sits on (see [`TEXT_TOKENS`],
/// [`text_surfaces`]); `input` (control outlines: fields, buttons, checkboxes, OTP boxes) is ≥ 3:1.
/// `faint`, `line` and `line2` are decorative only (separators, hairlines, a scroller knob): never text
/// a reader needs, never the only edge of a control.
pub const UI_TOKENS: [&str; 22] = [
    "term", "side", "insp", "line", "line2", "fg", "muted", "faint", "hover", "sel", "add", "del",
    "addfg", "delfg", "ok", "err", "warn", "kw", "fn", "text", "pop", "input",
];

/// fu-ui: the tokens drawn as text a reader needs (≥ 4.5:1 on every [`text_surfaces`] entry).
pub const TEXT_TOKENS: [&str; 10] = ["fg", "text", "muted", "ok", "err", "warn", "kw", "fn", "addfg", "delfg"];

/// fu-ui: the scrim under the palette / connect sheet (Overlays.swift `rgba(10,11,16,.28)`).
pub const SCRIM: Color = Color::rgba(10, 11, 16, 71);

/// `fg` composited over an opaque `bg` (alpha ignored on the result), as the screen shows it.
pub fn over(fg: Color, bg: Color) -> Color {
    let a = fg.a as f64 / 255.0;
    let m = |x: u8, y: u8| (x as f64 * a + y as f64 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
    Color::rgb(m(fg.r, bg.r), m(fg.g, bg.g), m(fg.b, bg.b))
}

/// fu-ui: every opaque surface text is drawn on in the Mac app, by name: the pane / status bar (`term`),
/// the inspector (`insp`), the sidebar (`side` over `term`), popovers and toasts (`pop` over `term`, over
/// the scrim, over `insp`), selected rows (`sel` over `insp` / `side` / `term`) and hovered fields
/// (`hover` over `insp`).
pub fn text_surfaces(t: &Theme) -> Vec<(&'static str, Color)> {
    let tk = |k: &str| t.token(k).unwrap_or(t.background);
    let term = over(tk("term"), t.background);
    let insp = over(tk("insp"), term);
    let side = over(tk("side"), term);
    vec![
        ("term", term),
        ("insp", insp),
        ("side/term", side),
        ("pop/term", over(tk("pop"), term)),
        ("pop/scrim", over(tk("pop"), over(SCRIM, term))),
        ("pop/insp", over(tk("pop"), insp)),
        ("sel/insp", over(tk("sel"), insp)),
        ("sel/side", over(tk("sel"), side)),
        ("sel/term", over(tk("sel"), term)),
        ("hover/insp", over(tk("hover"), insp)),
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub appearance: Appearance,
    pub ui: BTreeMap<String, Color>,
    pub machine: Vec<Color>,
    #[serde(with = "ansi_serde")]
    pub ansi: [Color; 16],
    pub background: Color,
    pub foreground: Color,
    pub cursor: Option<Color>,
    pub selection_bg: Option<Color>,
    pub selection_fg: Option<Color>,
}

mod ansi_serde {
    use super::Color;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(a: &[Color; 16], s: S) -> Result<S::Ok, S::Error> {
        a.as_slice().serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[Color; 16], D::Error> {
        let v = Vec::<Color>::deserialize(d)?;
        let n = v.len();
        v.try_into()
            .map_err(|_| serde::de::Error::custom(format!("ansi needs 16 colors, got {n}")))
    }
}

impl Theme {
    /// Interface token lookup (`fg`, `term`, …).
    pub fn token(&self, name: &str) -> Option<Color> {
        self.ui.get(name).copied()
    }
}

pub const BUILTIN_THEMES: [&str; 4] = ["graphite", "dracula", "nightfall", "paper"];

/// `:root` block of docs/mocks.html (graphite) — every other built-in inherits it.
const GRAPHITE_UI: [(&str, &str); 22] = [
    ("term", "#191b24"),
    ("side", "rgba(30, 33, 45, .82)"),
    ("insp", "#1c1f29"),
    ("line", "rgba(255,255,255,.06)"),
    ("line2", "rgba(255,255,255,.1)"),
    ("fg", "#dfe2ea"),
    ("muted", "#9399a9"), // fu-ui: was #8a90a2 (4.1:1 on a selected sidebar row)
    ("faint", "#5c6274"), // decorative only (fu-ui)
    ("hover", "rgba(255,255,255,.04)"),
    ("sel", "rgba(255,255,255,.07)"),
    ("add", "rgba(127,214,180,.11)"),
    ("del", "rgba(240,120,130,.11)"),
    ("addfg", "#9fe0c4"),
    ("delfg", "#f3a0a8"),
    ("ok", "#9fe0c4"),
    ("err", "#f3a0a8"),
    ("warn", "#f5d06a"),
    ("kw", "#c7a6ff"),
    ("fn", "#8fb8ff"),
    ("text", "#c9cdd8"),
    ("pop", "rgba(36,39,52,.92)"),
    // fu-ui: control outlines ≥ 3:1 (line2 is 1.3:1, a hairline)
    ("input", "rgba(255,255,255,.36)"),
];

const DRACULA_UI: &[(&str, &str)] = &[
    ("term", "#282a36"),
    ("side", "rgba(33,34,44,.86)"),
    ("insp", "#21222c"),
    ("fg", "#f8f8f2"),
    ("muted", "#a9adc4"),
    ("faint", "#6272a4"),
    ("add", "rgba(80,250,123,.1)"),
    ("del", "rgba(255,85,85,.12)"),
    ("addfg", "#7dfb9f"),
    ("delfg", "#ff8a8a"),
    ("ok", "#50fa7b"),
    ("err", "#ff7c7c"), // fu-ui: was #ff5555 (3.7:1 on a selected row); the ANSI red stays official
    ("warn", "#f1fa8c"),
    ("kw", "#ff79c6"),
    ("fn", "#8be9fd"),
    ("text", "#e4e4de"),
    ("pop", "rgba(40,42,54,.94)"),
];

const PAPER_UI: &[(&str, &str)] = &[
    ("term", "#fbfbfa"),
    ("side", "rgba(238,238,235,.86)"),
    ("insp", "#f5f5f3"),
    ("line", "rgba(0,0,0,.07)"),
    ("line2", "rgba(0,0,0,.12)"),
    ("fg", "#24262d"),
    ("muted", "#5d6370"), // fu-ui: was #646a78
    ("faint", "#9ea2ad"), // decorative only (fu-ui)
    ("hover", "rgba(0,0,0,.035)"),
    ("sel", "rgba(0,0,0,.06)"),
    ("add", "rgba(34,149,108,.1)"),
    ("del", "rgba(205,60,75,.09)"),
    // fu-ui: paper's coloured text darkened to ≥ 4.5:1 on every surface (was 2.9–4.4:1 on a selected sidebar
    // row): addfg #1d7a58, delfg #b8394a, ok #22956c, err #c63b4c, warn #7f6b00, kw #8a4fd6, fn #3d6fd9
    ("addfg", "#1b7051"),
    ("delfg", "#b13747"),
    ("ok", "#1a7051"),
    ("err", "#b0334c"),
    // R3: ochre, off amber so atlas can be amber
    ("warn", "#6c6400"),
    ("kw", "#7b46be"),
    ("fn", "#345fbb"),
    ("text", "#3b3e47"),
    ("pop", "rgba(252,252,250,.94)"),
    ("input", "rgba(0,0,0,.43)"), // fu-ui: control outlines ≥ 3:1
];

const NIGHTFALL_UI: &[(&str, &str)] = &[
    ("term", "#0f1a1c"),
    ("side", "rgba(18,32,34,.86)"),
    ("insp", "#122023"),
    ("fg", "#dfe9e6"),
    ("muted", "#86a19c"),
    ("faint", "#4f6965"),
    ("add", "rgba(138,208,255,.1)"),
    ("del", "rgba(255,158,138,.11)"),
    ("addfg", "#a9dcff"),
    ("delfg", "#ffb3a3"),
    ("ok", "#8fe3b8"),
    ("err", "#ff9e8a"),
    ("warn", "#e9d36a"),
    ("kw", "#d6a8ff"),
    ("fn", "#8ad0ff"),
    ("text", "#c6d4d1"),
    ("pop", "rgba(20,36,38,.94)"),
];

struct Spec {
    name: &'static str,
    appearance: Appearance,
    ui: &'static [(&'static str, &'static str)],
    /// mbp, atlas, forge, prod, then extras.
    machine: &'static [&'static str],
    ansi: [&'static str; 16],
    bg: &'static str,
    fg: &'static str,
    cursor: &'static str,
    sel_bg: &'static str,
}

const SPECS: [Spec; 4] = [
    Spec {
        name: "graphite",
        appearance: Appearance::Dark,
        ui: &[],
        // R3 V8 (tests/theme.rs): slots 0 blue · 1 amber · 2 green · 3 rose · then violet, teal;
        // ΔE2000 ≥ 20 from ok/warn/err/addfg/delfg (amber ≥ 25 from warn), ≥ 20 apart, ≥ 3:1
        machine: &["#14abeb", "#b87750", "#73a440", "#cd5ea9", "#9c95f9", "#12968c"],
        ansi: [
            "#2a2d3a", "#f3a0a8", "#9fe0c4", "#f5d06a", "#8fb8ff", "#c7a6ff", "#7fd6d6", "#c9cdd8",
            "#5c6274", "#f7b8be", "#b5ead3", "#f8dc8c", "#a9c8ff", "#d6bdff", "#9fe3e3", "#dfe2ea",
        ],
        bg: "#191b24",
        fg: "#dfe2ea",
        cursor: "#dfe2ea",
        sel_bg: "#343949",
    },
    Spec {
        name: "dracula",
        appearance: Appearance::Dark,
        ui: DRACULA_UI,
        machine: &["#26aaf1", "#da892b", "#7ba22f", "#e448a5", "#a396e8", "#01aea1"],
        // Official Dracula palette.
        ansi: [
            "#21222c", "#ff5555", "#50fa7b", "#f1fa8c", "#bd93f9", "#ff79c6", "#8be9fd", "#f8f8f2",
            "#6272a4", "#ff6e6e", "#69ff94", "#ffffa5", "#d6acff", "#ff92df", "#a4ffff", "#ffffff",
        ],
        bg: "#282a36",
        fg: "#f8f8f2",
        cursor: "#f8f8f2",
        sel_bg: "#44475a",
    },
    Spec {
        name: "nightfall",
        appearance: Appearance::Dark,
        ui: NIGHTFALL_UI,
        machine: &["#1a8bdd", "#aa7e46", "#74972f", "#dd5885", "#b091e9", "#009690"],
        ansi: [
            "#1a2a2d", "#ff9e8a", "#8fe3b8", "#e9d36a", "#8ad0ff", "#d6a8ff", "#7fd6c9", "#c6d4d1",
            "#4f6965", "#ffb3a3", "#a9ecc9", "#f2df8a", "#a9dcff", "#e2c0ff", "#a0e3d9", "#dfe9e6",
        ],
        bg: "#0f1a1c",
        fg: "#dfe9e6",
        cursor: "#dfe9e6",
        sel_bg: "#22383b",
    },
    Spec {
        name: "paper",
        appearance: Appearance::Light,
        ui: PAPER_UI,
        // paper's ok/addfg greens leave no mid-tone green ≥ 20 away: forge's slot is teal
        machine: &["#055987", "#9b4004", "#0594a3", "#d95ba7", "#6c4776", "#897cdb"],
        ansi: [
            // V1: every entry is text on #fbfbfa → WCAG AA (≥ 4.5:1), "white" included
            "#24262d", "#c63b4c", "#1a7f5a", "#8f5e00", "#3d6fd9", "#8a4fd6", "#167377", "#6a6f7b",
            "#646a78", "#b8394a", "#146b4c", "#7a5000", "#2c56b8", "#7440bd", "#0f6266", "#4f5360",
        ],
        bg: "#fbfbfa",
        fg: "#24262d",
        cursor: "#24262d",
        sel_bg: "#dfe3ec",
    },
];

fn build(spec: &Spec) -> Theme {
    let mut ui: BTreeMap<String, Color> =
        GRAPHITE_UI.iter().map(|(k, v)| (k.to_string(), c(v))).collect();
    for (k, v) in spec.ui {
        ui.insert(k.to_string(), c(v));
    }
    Theme {
        name: spec.name.to_string(),
        appearance: spec.appearance,
        ui,
        machine: spec.machine.iter().map(|s| c(s)).collect(),
        ansi: spec.ansi.map(c),
        background: c(spec.bg),
        foreground: c(spec.fg),
        cursor: Some(c(spec.cursor)),
        selection_bg: Some(c(spec.sel_bg)),
        selection_fg: None,
    }
}

/// A built-in theme by name (case-insensitive).
pub fn builtin(name: &str) -> Option<Theme> {
    let n = name.trim().to_ascii_lowercase();
    SPECS.iter().find(|s| s.name == n).map(build)
}

// ---------------------------------------------------------------- diagnostics

/// A problem in a theme source; 1-based line and column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeDiag {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl fmt::Display for ThemeDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let before = &src[..offset.min(src.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rfind('\n').map_or(before.len(), |i| before.len() - i - 1) + 1;
    (line, col)
}

// ---------------------------------------------------------------- Ghostty themes

/// The terminal colors of a Ghostty theme file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GhosttyTheme {
    pub palette: BTreeMap<u8, Color>,
    pub background: Option<Color>,
    pub foreground: Option<Color>,
    pub cursor_color: Option<Color>,
    pub cursor_text: Option<Color>,
    pub selection_background: Option<Color>,
    pub selection_foreground: Option<Color>,
}

fn unquote(v: &str) -> &str {
    let v = v.trim();
    if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

/// Parse a Ghostty theme file (`key = value`, `palette = N=#hex`, `#` comments).
/// Unknown keys are ignored; bad colors and palette indices are errors.
pub fn parse_ghostty_theme(src: &str) -> Result<GhosttyTheme, Vec<ThemeDiag>> {
    let mut t = GhosttyTheme::default();
    let mut errs = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let line = i + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(eq) = raw.find('=') else {
            let col = raw.len() - raw.trim_start().len() + 1;
            errs.push(ThemeDiag { line, col, message: format!("expected `key = value`, got {trimmed:?}") });
            continue;
        };
        let key = raw[..eq].trim();
        let vstart = eq + 1 + (raw[eq + 1..].len() - raw[eq + 1..].trim_start().len());
        let col = vstart + 1;
        let value = unquote(&raw[eq + 1..]);
        let color = |v: &str| v.parse::<Color>().map_err(|_| format!("invalid color {v:?} for {key}"));
        let res: Result<(), String> = match key {
            "palette" => (|| {
                let (n, v) = value
                    .split_once('=')
                    .ok_or_else(|| format!("palette entry must be N=#hex, got {value:?}"))?;
                let idx: u8 = n
                    .trim()
                    .parse()
                    .map_err(|_| format!("palette index {:?} out of range 0..255", n.trim()))?;
                let col = v.trim().parse::<Color>().map_err(|_| format!("invalid color {:?} for palette {idx}", v.trim()))?;
                t.palette.insert(idx, col);
                Ok(())
            })(),
            "background" => color(value).map(|c| t.background = Some(c)),
            "foreground" => color(value).map(|c| t.foreground = Some(c)),
            "cursor-color" => color(value).map(|c| t.cursor_color = Some(c)),
            "cursor-text" => color(value).map(|c| t.cursor_text = Some(c)),
            "selection-background" => color(value).map(|c| t.selection_background = Some(c)),
            "selection-foreground" => color(value).map(|c| t.selection_foreground = Some(c)),
            _ => Ok(()),
        };
        if let Err(message) = res {
            errs.push(ThemeDiag { line, col, message });
        }
    }
    if errs.is_empty() {
        Ok(t)
    } else {
        Err(errs)
    }
}

/// Build a theme from a Ghostty theme. Terminal colors come from `g`. With a
/// `base`, its interface tokens and machine palette are kept (the theme sets
/// them); without one they are derived from the terminal colors.
pub fn theme_from_ghostty(name: &str, g: &GhosttyTheme, base: Option<&Theme>) -> Theme {
    let fallback = base.cloned().unwrap_or_else(|| builtin("graphite").unwrap());
    let mut ansi = fallback.ansi;
    for (i, col) in &g.palette {
        if (*i as usize) < 16 {
            ansi[*i as usize] = *col;
        }
    }
    let bg = g.background.unwrap_or(fallback.background);
    let fg = g.foreground.unwrap_or(fallback.foreground);
    let terminal = |mut t: Theme| {
        t.name = name.to_string();
        t.ansi = ansi;
        t.background = bg;
        t.foreground = fg;
        t.cursor = g.cursor_color.or(t.cursor);
        t.selection_bg = g.selection_background.or(t.selection_bg);
        t.selection_fg = g.selection_foreground.or(t.selection_fg);
        t
    };
    if let Some(b) = base {
        return terminal(b.clone());
    }
    let appearance = if bg.luminance() > 0.4 { Appearance::Light } else { Appearance::Dark };
    let (red, green, yellow, blue, magenta) = (ansi[1], ansi[2], ansi[3], ansi[4], ansi[5]);
    let ui: BTreeMap<String, Color> = [
        ("term", bg),
        ("side", bg.mix(fg, 0.04).with_alpha(0.86)),
        ("insp", bg.mix(fg, 0.03)),
        ("line", fg.with_alpha(0.06)),
        ("line2", fg.with_alpha(0.1)),
        ("fg", fg),
        ("muted", fg.mix(bg, 0.4)),
        ("faint", fg.mix(bg, 0.6)),
        ("hover", fg.with_alpha(0.04)),
        ("sel", fg.with_alpha(0.07)),
        ("add", green.with_alpha(0.11)),
        ("del", red.with_alpha(0.11)),
        ("addfg", ansi[10]),
        ("delfg", ansi[9]),
        ("ok", green),
        ("err", red),
        ("warn", yellow),
        ("kw", magenta),
        ("fn", blue),
        ("text", fg.mix(bg, 0.1)),
        ("pop", bg.mix(fg, 0.06).with_alpha(0.92)),
        ("input", fg.mix(bg, 0.55)), // fu-ui: control outlines
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let machine = vec![ansi[12], ansi[11], ansi[10], ansi[13], ansi[14], ansi[9]];
    terminal(Theme { appearance, ui, machine, ..fallback })
}

/// libghostty config lines carrying the theme's terminal colors.
pub fn ghostty_config_lines(theme: &Theme) -> Vec<String> {
    let mut out: Vec<String> =
        theme.ansi.iter().enumerate().map(|(i, c)| format!("palette = {i}={}", c.hex6())).collect();
    out.push(format!("background = {}", theme.background.hex6()));
    out.push(format!("foreground = {}", theme.foreground.hex6()));
    if let Some(c) = theme.cursor {
        out.push(format!("cursor-color = {}", c.hex6()));
    }
    if let Some(c) = theme.selection_bg {
        out.push(format!("selection-background = {}", c.hex6()));
    }
    if let Some(c) = theme.selection_fg {
        out.push(format!("selection-foreground = {}", c.hex6()));
    }
    out
}

// ---------------------------------------------------------------- mmux theme files

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    name: Option<String>,
    appearance: Option<Appearance>,
    inherits: Option<toml::Spanned<String>>,
    #[serde(default)]
    colors: BTreeMap<String, toml::Spanned<String>>,
    machine: Option<Vec<toml::Spanned<String>>>,
    ansi: Option<toml::Spanned<Vec<toml::Spanned<String>>>>,
    background: Option<toml::Spanned<String>>,
    foreground: Option<toml::Spanned<String>>,
    cursor: Option<toml::Spanned<String>>,
    selection_bg: Option<toml::Spanned<String>>,
    selection_fg: Option<toml::Spanned<String>>,
}

/// Parse an mmux theme file (TOML): `name`, `appearance`, `inherits` (a built-in,
/// default graphite), `[colors] <token> = "#hex"`, `machine = [..]`, `ansi = [16]`,
/// `background`, `foreground`, `cursor`, `selection_bg`, `selection_fg`.
pub fn parse_theme_file(src: &str) -> Result<Theme, Vec<ThemeDiag>> {
    let file: ThemeFile = toml::from_str(src).map_err(|e| {
        let (line, col) = e.span().map_or((1, 1), |s| line_col(src, s.start));
        vec![ThemeDiag { line, col, message: e.message().to_string() }]
    })?;
    let mut errs = Vec::new();
    let diag = |errs: &mut Vec<ThemeDiag>, span: std::ops::Range<usize>, message: String| {
        let (line, col) = line_col(src, span.start);
        errs.push(ThemeDiag { line, col, message });
    };
    let mut theme = match &file.inherits {
        Some(i) => match builtin(i.get_ref()) {
            Some(t) => t,
            None => {
                diag(&mut errs, i.span(), format!("unknown built-in theme {:?}", i.get_ref()));
                builtin("graphite").unwrap()
            }
        },
        None => builtin("graphite").unwrap(),
    };
    let col_of = |errs: &mut Vec<ThemeDiag>, s: &toml::Spanned<String>| -> Option<Color> {
        match s.get_ref().parse() {
            Ok(c) => Some(c),
            Err(_) => {
                diag(errs, s.span(), format!("invalid color {:?}", s.get_ref()));
                None
            }
        }
    };
    if let Some(n) = file.name {
        theme.name = n;
    }
    if let Some(a) = file.appearance {
        theme.appearance = a;
    }
    for (k, v) in &file.colors {
        let Some(col) = col_of(&mut errs, v) else { continue };
        if UI_TOKENS.contains(&k.as_str()) {
            theme.ui.insert(k.clone(), col);
        } else {
            // The key's span isn't kept by toml's map deserializer; point at the value's line.
            let (line, _) = line_col(src, v.span().start);
            errs.push(ThemeDiag { line, col: 1, message: format!("unknown color token {k:?} (known: {})", UI_TOKENS.join(", ")) });
        }
    }
    if let Some(m) = &file.machine {
        let v: Vec<Color> = m.iter().filter_map(|s| col_of(&mut errs, s)).collect();
        if v.is_empty() {
            errs.push(ThemeDiag { line: 1, col: 1, message: "machine palette must not be empty".into() });
        } else {
            theme.machine = v;
        }
    }
    if let Some(a) = &file.ansi {
        if a.get_ref().len() != 16 {
            diag(&mut errs, a.span(), format!("ansi needs 16 colors, got {}", a.get_ref().len()));
        } else {
            for (i, s) in a.get_ref().iter().enumerate() {
                if let Some(c) = col_of(&mut errs, s) {
                    theme.ansi[i] = c;
                }
            }
        }
    }
    for (field, slot) in [(&file.background, 0), (&file.foreground, 1)] {
        if let Some(s) = field {
            if let Some(c) = col_of(&mut errs, s) {
                if slot == 0 {
                    theme.background = c
                } else {
                    theme.foreground = c
                }
            }
        }
    }
    for (field, slot) in [(&file.cursor, 0), (&file.selection_bg, 1), (&file.selection_fg, 2)] {
        if let Some(s) = field {
            let c = col_of(&mut errs, s);
            match slot {
                0 => theme.cursor = c.or(theme.cursor),
                1 => theme.selection_bg = c.or(theme.selection_bg),
                _ => theme.selection_fg = c.or(theme.selection_fg),
            }
        }
    }
    if errs.is_empty() {
        Ok(theme)
    } else {
        Err(errs)
    }
}

// ---------------------------------------------------------------- resolution

/// The `[theme]` config section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeSettings {
    /// Built-in name or a theme file (resolved through `load`).
    pub name: Option<String>,
    /// Ghostty theme name; loaded as `load("ghostty:<Name>")`.
    pub ghostty: Option<String>,
    /// `(light, dark)`: follow the macOS appearance.
    pub auto: Option<(String, String)>,
    /// Interface token overrides.
    pub colors: BTreeMap<String, Color>,
}

/// `~/themes/px.json` → `px`; a plain name stays.
fn theme_file_stem(n: &str) -> String {
    let base = n.rsplit(['/', '\\']).next().unwrap_or(n);
    base.rsplit_once('.').map_or(base, |(s, _)| s).to_string()
}

/// What [`resolve_theme`]'s `load` will be asked for under `s`: every theme name that is not a built-in
/// (`name`, both `auto` names) and `ghostty:<g>`. The app reads these (files, herdr themes) before resolving.
pub fn theme_refs(s: &ThemeSettings) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let names = s.name.iter().chain(s.auto.iter().flat_map(|(l, d)| [l, d]));
    for n in names {
        if builtin(n).is_none() && !out.contains(n) {
            out.push(n.clone());
        }
    }
    if let Some(g) = &s.ghostty {
        out.push(format!("ghostty:{g}"));
    }
    out
}

/// Resolve the active theme. `load(name)` returns a theme file's text, and
/// `load("ghostty:<Name>")` a Ghostty theme's text (None = not found).
pub fn resolve_theme(
    s: &ThemeSettings,
    appearance: Appearance,
    load: &dyn Fn(&str) -> Option<String>,
) -> Result<Theme, String> {
    let name = match &s.auto {
        Some((light, dark)) => Some(match appearance {
            Appearance::Light => light.clone(),
            Appearance::Dark => dark.clone(),
        }),
        None => s.name.clone(),
    };
    let base = match &name {
        Some(n) => Some(match builtin(n) {
            Some(t) => t,
            None => {
                let text = load(n).ok_or_else(|| format!("theme {n:?} not found (not a built-in or a readable theme file)"))?;
                let errs = |e: Vec<ThemeDiag>| {
                    format!("theme {n:?}: {}", e.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("; "))
                };
                if text.trim_start().starts_with('{') {
                    // a herdr theme (`themes/<name>.json`), named after its file
                    let h = crate::theme_herdr::parse_herdr_theme(&text).map_err(errs)?;
                    crate::theme_herdr::theme_from_herdr(&theme_file_stem(n), &h)
                } else {
                    parse_theme_file(&text).map_err(errs)?
                }
            }
        }),
        None => None,
    };
    let mut theme = match &s.ghostty {
        Some(g) => {
            let text = load(&format!("ghostty:{g}")).ok_or_else(|| format!("ghostty theme {g:?} not found"))?;
            let gt = parse_ghostty_theme(&text).map_err(|e| {
                format!("ghostty theme {g:?}: {}", e.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("; "))
            })?;
            let tname = name.clone().unwrap_or_else(|| g.clone());
            theme_from_ghostty(&tname, &gt, base.as_ref())
        }
        None => base.unwrap_or_else(|| builtin("graphite").unwrap()),
    };
    for (k, v) in &s.colors {
        if !UI_TOKENS.contains(&k.as_str()) {
            return Err(format!("unknown color token {k:?} in [theme] colors"));
        }
        theme.ui.insert(k.clone(), *v);
    }
    Ok(theme)
}

// ---------------------------------------------------------------- host colors

/// Machine colors: `[hosts.<name>] color` overrides win; every other host takes
/// the next machine-palette slot in host-id order (wrapping), so the result is
/// stable for a given host set regardless of input order.
pub fn assign_host_colors(
    theme: &Theme,
    hosts: &[(HostId, String)],
    overrides: &BTreeMap<String, Color>,
) -> BTreeMap<HostId, Color> {
    let mut sorted: Vec<&(HostId, String)> = hosts.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    sorted.dedup_by(|a, b| a.0 == b.0);
    let mut out = BTreeMap::new();
    let mut slot = 0usize;
    for (id, name) in sorted {
        let col = if let Some(c) = overrides.get(name) {
            *c
        } else if theme.machine.is_empty() {
            theme.foreground
        } else {
            let c = theme.machine[slot % theme.machine.len()];
            slot += 1;
            c
        };
        out.insert(*id, col);
    }
    out
}

/// Like [`assign_host_colors`] but slots follow the given order (the sidebar order:
/// local Mac, then `[hosts.*]` in config order).
pub fn assign_host_colors_ordered(
    theme: &Theme,
    hosts: &[(HostId, String)],
    overrides: &BTreeMap<String, Color>,
) -> BTreeMap<HostId, Color> {
    let mut out = BTreeMap::new();
    let mut slot = 0usize;
    for (id, name) in hosts {
        if out.contains_key(id) {
            continue;
        }
        let col = if let Some(c) = overrides.get(name) {
            *c
        } else if theme.machine.is_empty() {
            theme.foreground
        } else {
            let c = theme.machine[slot % theme.machine.len()];
            slot += 1;
            c
        };
        out.insert(*id, col);
    }
    out
}
