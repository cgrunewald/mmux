//! Theme → panel tokens (h03).
//!
//! A herdr theme file gives 4 base colors + 16 ansi (INVENTORY §1.1). Mods read ~23 panel tokens through
//! `theme()` (AG:1406-1411). herdr's own derivation is undocumented; **this rule is ours**:
//!
//! 1. Appearance: the theme is dark when its background is darker (OKLab L) than its foreground.
//! 2. Every panel token is an OKLab mix of background toward foreground (or the reverse for text) with a
//!    fixed ratio per token and appearance ([`DARK`] / [`LIGHT`]). `canvas`/`chrome` step the background
//!    lightness down instead, so cards (`background`) sit on a darker canvas in both appearances.
//! 3. Accent and status colors come from the ansi palette: bright slots (9..12) on dark, normal (1..4) on light.
//! 4. Contrast floor: text tokens ([`TEXT_TOKENS`]) are pushed away from the background lightness until they
//!    read ≥ 4.5:1 on `canvas`, `background` and `chrome`; status/accent ≥ 3:1 on `background`.
//! 5. Cascade: layout colors > theme `colors{}` > derived. Overrides replace only the named token (no
//!    re-derivation). A layout color may name a token (`"chrome"`); it resolves against the theme level.
//!
//! Built-in presets `graphite`, `ink`, `moss` (dark) and `paper` (light) are our own palettes; `dracula` and
//! `nightfall` are mmux's own built-in themes (mmux-model's theme data, converted the way
//! `mmux_model::theme_herdr` writes a herdr theme file), so every mmux theme name loads with no file.

use std::collections::BTreeMap;

use crate::formats::theme::ThemeFile;
use crate::formats::ColorRef;
use crate::types::{Diag, Rgba};

/// The panel tokens every theme defines (ansi0..15 come on top).
pub const TOKENS: [&str; 23] = [
    "background",
    "canvas",
    "chrome",
    "surface",
    "popover",
    "raised",
    "hover",
    "selected",
    "border",
    "input",
    "foreground",
    "muted",
    "dim",
    "accent",
    "accent_foreground",
    "solid",
    "solid_foreground",
    "selection",
    "working",
    "blocked",
    "done",
    "idle",
    "unknown",
];

/// Tokens drawn as text on panels: each derived one reads ≥ [`TEXT_CONTRAST`] on canvas/background/chrome.
pub const TEXT_TOKENS: [&str; 3] = ["foreground", "muted", "dim"];
/// Tokens drawn as marks (dots, rings, badges): each derived one reads ≥ [`MARK_CONTRAST`] on background.
pub const MARK_TOKENS: [&str; 5] = ["accent", "working", "blocked", "done", "idle"];
pub const TEXT_CONTRAST: f64 = 4.5;
pub const MARK_CONTRAST: f64 = 3.0;

/// Built-in preset names (`theme: "graphite"` etc.; AG:475). Every mmux built-in theme
/// (`mmux_model::theme::BUILTIN_THEMES`) is one.
pub const PRESETS: [&str; 6] = ["graphite", "ink", "moss", "paper", "dracula", "nightfall"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

/// Fixed mixing ratios for one appearance. `t` = share of the far color in an OKLab mix.
#[derive(Debug, Clone, Copy)]
pub struct Ratios {
    /// OKLab L drop of `canvas` / `chrome` below the background.
    pub canvas_drop: f64,
    pub chrome_drop: f64,
    /// bg → fg.
    pub surface: f64,
    pub popover: f64,
    pub raised: f64,
    pub hover: f64,
    pub selected: f64,
    pub border: f64,
    pub input: f64,
    /// fg → bg.
    pub muted: f64,
    pub dim: f64,
    /// ansi slots: accent, working, blocked, done.
    pub accent: usize,
    pub working: usize,
    pub blocked: usize,
    pub done: usize,
}

pub const DARK: Ratios = Ratios {
    canvas_drop: 0.045,
    chrome_drop: 0.025,
    surface: 0.04,
    popover: 0.07,
    raised: 0.10,
    hover: 0.07,
    selected: 0.12,
    border: 0.15,
    input: 0.25,
    muted: 0.28,
    dim: 0.48,
    accent: 12,
    working: 11,
    blocked: 9,
    done: 10,
};

pub const LIGHT: Ratios = Ratios {
    canvas_drop: 0.06,
    chrome_drop: 0.035,
    surface: 0.025,
    popover: 0.0,
    raised: 0.05,
    hover: 0.05,
    selected: 0.09,
    border: 0.13,
    input: 0.24,
    muted: 0.25,
    dim: 0.42,
    accent: 4,
    working: 3,
    blocked: 1,
    done: 2,
};

/// The resolved color set mods see through `theme()`: the 23 tokens, `ansi0..15`, plus any extra token an
/// override named (`ring`, `terminal_foreground`, …).
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub appearance: Appearance,
    pub tokens: BTreeMap<String, Rgba>,
}

impl Palette {
    pub fn get(&self, token: &str) -> Option<Rgba> {
        self.tokens.get(token).copied()
    }
    pub fn is_dark(&self) -> bool {
        self.appearance == Appearance::Dark
    }
    /// `{token: "#rrggbb[aa]"}` — the shape `theme()` returns to JS.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.tokens
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.to_hex())))
                .collect(),
        )
    }
}

// ---------------------------------------------------------------------------------------------- OKLab

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

fn to_linear(v: u8) -> f64 {
    let c = v as f64 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(c: f64) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

impl Oklab {
    pub fn from_rgba(c: Rgba) -> Oklab {
        let (r, g, b) = (to_linear(c.0), to_linear(c.1), to_linear(c.2));
        let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
        let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
        let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
        Oklab {
            l: 0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
            a: 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
            b: 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
        }
    }
    /// Back to sRGB (gamut-clipped per channel) with the given alpha.
    pub fn to_rgba(self, alpha: u8) -> Rgba {
        let l = self.l + 0.396_337_777_4 * self.a + 0.215_803_757_3 * self.b;
        let m = self.l - 0.105_561_345_8 * self.a - 0.063_854_172_8 * self.b;
        let s = self.l - 0.089_484_177_5 * self.a - 1.291_485_548 * self.b;
        let (l, m, s) = (l * l * l, m * m * m, s * s * s);
        Rgba(
            from_linear(4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s),
            from_linear(-1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s),
            from_linear(-0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s),
            alpha,
        )
    }
}

/// OKLab mix: `t = 0` → `a`, `t = 1` → `b`. Alpha of `a` kept.
pub fn mix(a: Rgba, b: Rgba, t: f64) -> Rgba {
    if t <= 0.0 {
        return a;
    }
    let (x, y) = (Oklab::from_rgba(a), Oklab::from_rgba(b));
    Oklab {
        l: x.l + (y.l - x.l) * t,
        a: x.a + (y.a - x.a) * t,
        b: x.b + (y.b - x.b) * t,
    }
    .to_rgba(a.3)
}

/// Same hue/chroma, lightness shifted by `dl` (OKLab L units).
pub fn shift_l(c: Rgba, dl: f64) -> Rgba {
    let mut o = Oklab::from_rgba(c);
    o.l = (o.l + dl).clamp(0.0, 1.0);
    o.to_rgba(c.3)
}

pub fn lightness(c: Rgba) -> f64 {
    Oklab::from_rgba(c).l
}

/// WCAG relative luminance, alpha ignored.
pub fn luminance(c: Rgba) -> f64 {
    0.2126 * to_linear(c.0) + 0.7152 * to_linear(c.1) + 0.0722 * to_linear(c.2)
}

/// WCAG contrast ratio (1..21), alpha ignored.
pub fn contrast(a: Rgba, b: Rgba) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Push `c` toward black or white (OKLab, whichever direction can reach the floor on every `bgs`) until it
/// reads ≥ `floor` on all of them. Returns `c` unchanged when it already does.
pub fn ensure_contrast(c: Rgba, bgs: &[Rgba], floor: f64) -> Rgba {
    let ok = |x: Rgba| bgs.iter().all(|b| contrast(x, *b) >= floor);
    if ok(c) {
        return c;
    }
    let mean_l = bgs.iter().map(|b| lightness(*b)).sum::<f64>() / bgs.len().max(1) as f64;
    let ends = if lightness(c) >= mean_l {
        [Rgba::WHITE, Rgba::BLACK]
    } else {
        [Rgba::BLACK, Rgba::WHITE]
    };
    for end in ends {
        for i in 1..=40 {
            let x = mix(c, end, i as f64 / 40.0);
            if ok(x) {
                return x;
            }
        }
    }
    // No mix reaches the floor on every background: take the better pole.
    let score = |x: Rgba| bgs.iter().map(|b| contrast(x, *b)).fold(f64::MAX, f64::min);
    if score(Rgba::WHITE) >= score(Rgba::BLACK) {
        Rgba::WHITE
    } else {
        Rgba::BLACK
    }
}

// ---------------------------------------------------------------------------------------------- derive

pub fn appearance_of(background: Rgba, foreground: Rgba) -> Appearance {
    if lightness(background) < lightness(foreground) {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

/// Derived palette (no overrides): the 23 tokens + `ansi0..15`.
pub fn derive(t: &ThemeFile) -> Palette {
    let (bg, fg) = (t.background, t.foreground);
    let appearance = appearance_of(bg, fg);
    let r = match appearance {
        Appearance::Dark => DARK,
        Appearance::Light => LIGHT,
    };
    let opaque = |c: Rgba| Rgba(c.0, c.1, c.2, 255);
    let (bg, fg) = (opaque(bg), opaque(fg));
    let ansi = t.ansi.map(opaque);
    let toward = |x: f64| mix(bg, fg, x);
    let canvas = shift_l(bg, -r.canvas_drop);
    let chrome = shift_l(bg, -r.chrome_drop);
    let panels = [canvas, bg, chrome];
    let text = |c: Rgba| ensure_contrast(c, &panels, TEXT_CONTRAST);
    let mark = |c: Rgba| ensure_contrast(c, &[bg], MARK_CONTRAST);

    // Muted/dim mix from the (floored) foreground and never out-read the step above them.
    let weaker = |c: Rgba, above: Rgba| {
        if contrast(c, canvas) > contrast(above, canvas) {
            above
        } else {
            c
        }
    };
    let foreground = text(fg);
    let muted = weaker(text(mix(foreground, bg, r.muted)), foreground);
    let dim = weaker(text(mix(foreground, bg, r.dim)), muted);
    let accent = mark(ansi[r.accent]);
    let accent_foreground = ensure_contrast(
        if contrast(bg, accent) >= contrast(fg, accent) {
            bg
        } else {
            fg
        },
        &[accent],
        TEXT_CONTRAST,
    );
    let solid = foreground;
    let solid_foreground = ensure_contrast(bg, &[solid], TEXT_CONTRAST);

    let mut tokens: BTreeMap<String, Rgba> = [
        ("background", bg),
        ("canvas", canvas),
        ("chrome", chrome),
        ("surface", toward(r.surface)),
        ("popover", toward(r.popover)),
        ("raised", toward(r.raised)),
        ("hover", toward(r.hover)),
        ("selected", toward(r.selected)),
        ("border", toward(r.border)),
        ("input", toward(r.input)),
        ("foreground", foreground),
        ("muted", muted),
        ("dim", dim),
        ("accent", accent),
        ("accent_foreground", accent_foreground),
        ("solid", solid),
        ("solid_foreground", solid_foreground),
        ("selection", t.selection),
        ("working", mark(ansi[r.working])),
        ("blocked", mark(ansi[r.blocked])),
        ("done", mark(ansi[r.done])),
        ("idle", mark(dim)),
        ("unknown", dim),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (i, c) in t.ansi.iter().enumerate() {
        tokens.insert(format!("ansi{i}"), *c);
    }
    Palette { appearance, tokens }
}

/// Derived palette with the theme file's own `colors{}` applied.
pub fn theme_palette(t: &ThemeFile) -> Palette {
    let mut p = derive(t);
    for (k, c) in &t.colors {
        p.tokens.insert(k.clone(), *c);
    }
    p
}

/// Full cascade: layout `colors` > theme `colors{}` > derived. `layers` are applied in order (later wins),
/// e.g. `[settings.look.colors, layout.look.colors]`. A [`ColorRef::Token`] resolves against the theme-level
/// palette; an unknown token name is skipped with a warning naming `file`.
pub fn resolve(
    t: &ThemeFile,
    layers: &[&[(String, ColorRef)]],
    file: &str,
) -> (Palette, Vec<Diag>) {
    let base = theme_palette(t);
    let mut out = base.clone();
    let mut diags = Vec::new();
    for layer in layers {
        for (k, cref) in layer.iter() {
            let c = match cref {
                ColorRef::Hex(c) => Some(*c),
                ColorRef::Token(name) => base.get(name),
            };
            match c {
                Some(c) => {
                    out.tokens.insert(k.clone(), c);
                }
                None => diags.push(Diag::warn(
                    file,
                    format!("colors.{k}: unknown theme color {cref:?}; kept the theme's"),
                )),
            }
        }
    }
    (out, diags)
}

// ---------------------------------------------------------------------------------------------- presets

fn h(s: &str) -> Rgba {
    Rgba::parse(s).expect("preset color")
}

fn preset_file(bg: &str, fg: &str, sel: &str, cursor: &str, ansi: [&str; 16]) -> ThemeFile {
    ThemeFile {
        background: h(bg),
        foreground: h(fg),
        selection: h(sel),
        cursor: Some(h(cursor)),
        ansi: ansi.map(h),
        colors: Vec::new(),
        extra: Default::default(),
    }
}

/// One of mmux's own built-in themes as a herdr theme file: the text `mmux_model` gives for it, parsed.
fn mmux_builtin(name: &str) -> Option<ThemeFile> {
    let text = mmux_model::theme_herdr::builtin_herdr_theme_json(name)?;
    crate::formats::theme::parse(&format!("themes/{name}.json"), &text)
        .ok()
        .map(|p| p.value)
}

/// A built-in preset as a theme file (case-insensitive name).
pub fn preset(name: &str) -> Option<ThemeFile> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        // mmux's own themes (graphite and paper below share their bases with mmux's)
        n @ ("dracula" | "nightfall") => return mmux_builtin(n),
        // Same base as mmux's own graphite.
        "graphite" => preset_file(
            "#191b24",
            "#dfe2ea",
            "#343949",
            "#dfe2ea",
            [
                "#2a2d3a", "#e8838d", "#86d1b0", "#e8c25a", "#7ea8f2", "#b896f2", "#6fc6c6",
                "#c9cdd8", "#5c6274", "#f7b8be", "#b5ead3", "#f8dc8c", "#a9c8ff", "#d6bdff",
                "#9fe3e3", "#dfe2ea",
            ],
        ),
        // Blue-black ink with cool paper-white text.
        "ink" => preset_file(
            "#0e1320",
            "#d8deea",
            "#26324d",
            "#9ab8ff",
            [
                "#1b2233", "#e26d7a", "#6cc49a", "#d9b45a", "#6c9cf0", "#a88ae8", "#5fb8c8",
                "#b4bccc", "#4a5570", "#f28c97", "#8edcb4", "#ecca74", "#9ab8ff", "#c3a9f7",
                "#84d0dd", "#eef2f8",
            ],
        ),
        // Green-grey forest floor with warm text.
        "moss" => preset_file(
            "#161c17",
            "#dbe3d3",
            "#2f3d30",
            "#b5d48a",
            [
                "#232b24", "#d9776a", "#8fbf6a", "#d6b65e", "#77a7b8", "#b08cc0", "#6fb5a0",
                "#bcc6b4", "#556152", "#ec948a", "#b5d48a", "#e8cc7c", "#99c3d2", "#c8a8d6",
                "#8ccfba", "#eef3e8",
            ],
        ),
        // Same base as mmux's own paper.
        "paper" => preset_file(
            "#fbfbfa",
            "#24262d",
            "#dfe3ec",
            "#24262d",
            [
                "#24262d", "#c63b4c", "#1a7f5a", "#8f5e00", "#3d6fd9", "#8a4fd6", "#167377",
                "#6a6f7b", "#646a78", "#b8394a", "#146b4c", "#7a5000", "#2c56b8", "#7440bd",
                "#0f6266", "#4f5360",
            ],
        ),
        _ => return None,
    })
}
