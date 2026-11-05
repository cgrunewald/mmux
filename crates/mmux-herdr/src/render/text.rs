//! Text layout. `TextMeasure`/`MonoMeasure` live in `crate::types` (h01) and are re-exported here.
//!
//! - [`TextStyle`] is the resolved (inherited) text style of a node: GPUI text styles cascade, so every
//!   `None` field of a [`Style`] takes the parent's value; the root takes [`TextDefaults`].
//! - Line height: a `line_height(n)` multiplier or px; unset = the measurer's own line height.
//! - Truncation: [`ellipsize`] shortens a single line to fit a width, ending in `…` (whole chars only).

use crate::kit::style::{LineHeight, Style};
pub use crate::types::{FontSpec, MonoMeasure, TextMeasure};
use crate::types::{Rgba, TextAlign};

/// Text style of the root of a view (the app passes the theme's foreground and settings' font).
#[derive(Debug, Clone, PartialEq)]
pub struct TextDefaults {
    pub color: Rgba,
    pub size: f32,
    pub family: String,
}

impl Default for TextDefaults {
    fn default() -> Self {
        TextDefaults {
            color: Rgba::WHITE,
            size: 16.0,
            family: "system-ui".into(),
        }
    }
}

/// Resolved text style of a node.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub font: FontSpec,
    pub color: Rgba,
    pub bg: Option<Rgba>,
    pub line_height: Option<LineHeight>,
    pub align: TextAlign,
    pub nowrap: bool,
    /// Inherited from an ancestor with `truncate()`.
    pub truncate: bool,
    pub underline: bool,
}

impl TextStyle {
    pub fn root(d: &TextDefaults) -> Self {
        TextStyle {
            font: FontSpec::new(d.family.clone(), d.size),
            color: d.color,
            bg: None,
            line_height: None,
            align: TextAlign::Left,
            nowrap: false,
            truncate: false,
            underline: false,
        }
    }

    /// This style refined by a node's own text fields.
    pub fn inherit(&self, s: &Style) -> TextStyle {
        let mut t = self.clone();
        t.refine(s);
        t
    }

    /// In-place [`Self::inherit`]. Returns false (and leaves `self` untouched) when `s` sets no text field.
    pub fn refine(&mut self, s: &Style) -> bool {
        let any = s.text_color.is_some()
            || s.text_bg.is_some()
            || s.text_size.is_some()
            || s.font_family.is_some()
            || s.font_weight.is_some()
            || s.italic.is_some()
            || s.line_height.is_some()
            || s.text_align.is_some()
            || s.truncate
            || s.nowrap.is_some()
            || s.underline.is_some();
        if !any {
            return false;
        }
        if let Some(c) = s.text_color {
            self.color = c;
        }
        // text background does not inherit into nested boxes' own backgrounds, but applies to their text
        if let Some(c) = s.text_bg {
            self.bg = Some(c);
        }
        if let Some(z) = s.text_size {
            self.font.size = z;
        }
        if let Some(f) = &s.font_family {
            self.font.family.clone_from(f);
        }
        if let Some(w) = s.font_weight {
            self.font.weight = w;
        }
        if let Some(i) = s.italic {
            self.font.italic = i;
        }
        if let Some(l) = s.line_height {
            self.line_height = Some(l);
        }
        if let Some(a) = s.text_align {
            self.align = a;
        }
        if s.truncate {
            self.truncate = true;
        }
        if let Some(n) = s.nowrap {
            self.nowrap = n;
        }
        if let Some(u) = s.underline {
            self.underline = u;
        }
        true
    }

    /// Single line: `truncate()` or `whitespace_nowrap()`.
    pub fn single_line(&self) -> bool {
        self.truncate || self.nowrap
    }

    /// Line height in px (`natural` = the measurer's one-line height).
    pub fn line_px(&self, natural: f32) -> f32 {
        match self.line_height {
            Some(LineHeight::Mul(m)) => m * self.font.size,
            Some(LineHeight::Px(p)) => p,
            None => natural,
        }
    }
}

/// One-line height the measurer reports for this font.
pub fn natural_line(m: &dyn TextMeasure, font: &FontSpec) -> f32 {
    m.measure("M", font, None).1
}

/// Measures `text` with line height applied: (width, height).
pub fn measure(m: &dyn TextMeasure, text: &str, ts: &TextStyle, max_w: Option<f32>) -> (f32, f32) {
    let max_w = if ts.single_line() { None } else { max_w };
    let (w, h) = m.measure(text, &ts.font, max_w);
    if ts.line_height.is_none() {
        return (w, h);
    }
    let nat = natural_line(m, &ts.font).max(0.01);
    let rows = (h / nat).round().max(1.0);
    (w, rows * ts.line_px(nat))
}

/// Widest single word (CSS min-content of wrapping text).
pub fn min_content(m: &dyn TextMeasure, text: &str, ts: &TextStyle) -> f32 {
    if ts.single_line() {
        return m.measure(text, &ts.font, None).0;
    }
    text.split_whitespace()
        .map(|w| m.measure(w, &ts.font, None).0)
        .fold(0.0, f32::max)
}

/// A text fits a box this much narrower than it: taffy rounds both edges of a box to whole px, so a box sized to
/// its text can come out up to 1 px short (the explorer in herdr-layout-examples' Code showed `c…` for `css`).
pub const ROUNDING_SLACK: f32 = 1.0;

/// `text` shortened to fit `max_w` on one line, ending in `…`. Unchanged when it already fits.
pub fn ellipsize(m: &dyn TextMeasure, text: &str, font: &FontSpec, max_w: f32) -> String {
    let line = text.split('\n').next().unwrap_or("");
    // layout rounds box edges to whole px, which can shave < 1 px off a box sized to its own text
    let fits = |s: &str| m.measure(s, font, None).0 <= max_w + ROUNDING_SLACK;
    if line.len() == text.len() && fits(line) {
        return line.to_string();
    }
    let chars: Vec<char> = line.chars().collect();
    if fits(&format!("{line}…")) && line.len() < text.len() {
        return format!("{line}…");
    }
    // largest n with chars[..n] + "…" fitting (binary search: width is monotone in n)
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "…";
        if fits(&s) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return if fits("…") {
            "…".into()
        } else {
            String::new()
        };
    }
    let mut s: String = chars[..lo].iter().collect();
    let trimmed = s.trim_end().len();
    s.truncate(trimmed);
    s.push('…');
    s
}
