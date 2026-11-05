//! `Editor.new(EditorState.new({...}))` drawn as a code view (AG:1377-1381: "a code view (readonly) or editor
//! with syntax highlighting, line numbers and folding").
//!
//! Decisions (the docs leave the look open; ours):
//! - Font: `font_family` (default JetBrains Mono, the shipped terminal font), `font_size` (default the element's
//!   text size). Rows are 1.6 × the size. Tabs show as `tab_size` spaces (default 2).
//! - Gutter: 1-based line numbers, right-aligned, 12 px in, 24 px before the code, in the `line_number` syntax
//!   color (default a dim gray).
//! - Highlighting is a small tokenizer, not a grammar: comments (`/* */`, `//`, `#` for shell/python/yaml/toml),
//!   strings, numbers (with units), `@rules`, function calls `name(`; CSS adds selectors (`type`) and property
//!   names (`constant`). Colors come from `syntax` keys (`keyword string comment function type number constant
//!   variable operator punctuation`), else a dark-editor palette. Unknown languages get the shared rules.
//! - Folding, the caret and soft wrap are not drawn; long lines and rows past the bottom are clipped.

use serde_json::{Map, Value};

use crate::{Corners, DisplayItem, FontSpec, Rect, Rgba, TextAlign, TextMeasure};

/// Row height as a multiple of the font size.
pub const ROW: f32 = 1.6;
const GUTTER_PAD: f32 = 12.0;
const GUTTER_GAP: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tok {
    Plain,
    Keyword,
    String,
    Comment,
    Function,
    Type,
    Number,
    Constant,
    Punctuation,
}

impl Tok {
    fn key(self) -> &'static str {
        match self {
            Tok::Plain => "",
            Tok::Keyword => "keyword",
            Tok::String => "string",
            Tok::Comment => "comment",
            Tok::Function => "function",
            Tok::Type => "type",
            Tok::Number => "number",
            Tok::Constant => "constant",
            Tok::Punctuation => "punctuation",
        }
    }
    fn default_color(self) -> Option<Rgba> {
        let hex = match self {
            Tok::Plain | Tok::Punctuation => return None,
            Tok::Keyword => "#569cd6",
            Tok::String => "#ce9178",
            Tok::Comment => "#6a9955",
            Tok::Function => "#dcdcaa",
            Tok::Type => "#d7ba7d",
            Tok::Number => "#b5cea8",
            Tok::Constant => "#9cdcfe",
        };
        Rgba::parse(hex).ok()
    }
}

/// Tokenizer state carried across lines (block comments).
#[derive(Debug, Clone, Copy, Default)]
pub struct LexState {
    in_block_comment: bool,
    /// CSS: inside `{ … }` (declarations), else selectors.
    css_depth: u32,
}

fn hash_comments(lang: &str) -> bool {
    matches!(
        lang,
        "sh" | "bash" | "zsh" | "shell" | "python" | "py" | "yaml" | "yml" | "toml" | "ruby" | "rb"
    )
}

/// One line → `(token, text)` spans covering it.
pub fn tokenize(lang: &str, line: &str, st: &mut LexState) -> Vec<(Tok, String)> {
    let css = matches!(lang, "css" | "scss" | "less");
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<(Tok, String)> = Vec::new();
    let push = |out: &mut Vec<(Tok, String)>, t: Tok, s: String| {
        if s.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((lt, ls)) if *lt == t => ls.push_str(&s),
            _ => out.push((t, s)),
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let rest = |n: usize| chars.get(i + n).copied();
        if st.in_block_comment {
            let start = i;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            if i < chars.len() {
                i += 2;
                st.in_block_comment = false;
            }
            push(
                &mut out,
                Tok::Comment,
                chars[start..i.min(chars.len())].iter().collect(),
            );
            continue;
        }
        if c == '/' && rest(1) == Some('*') {
            st.in_block_comment = true;
            push(&mut out, Tok::Comment, "/*".into());
            i += 2;
            continue;
        }
        if (c == '/' && rest(1) == Some('/') && !css) || (c == '#' && hash_comments(lang)) {
            push(&mut out, Tok::Comment, chars[i..].iter().collect());
            break;
        }
        if c == '"' || c == '\'' || c == '`' {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i] != c {
                if chars[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(chars.len());
            push(&mut out, Tok::String, chars[start..i].iter().collect());
            continue;
        }
        let ident = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-';
        let prev_ident = i > 0 && ident(chars[i - 1]);
        if (c.is_ascii_digit() || (c == '.' && rest(1).is_some_and(|d| d.is_ascii_digit())))
            && !prev_ident
        {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '%')
            {
                i += 1;
            }
            push(&mut out, Tok::Number, chars[start..i].iter().collect());
            continue;
        }
        if c == '@' {
            let start = i;
            i += 1;
            while i < chars.len() && ident(chars[i]) {
                i += 1;
            }
            push(&mut out, Tok::Keyword, chars[start..i].iter().collect());
            continue;
        }
        if css {
            match c {
                '{' => st.css_depth += 1,
                '}' => st.css_depth = st.css_depth.saturating_sub(1),
                _ => {}
            }
            // a selector line opens a block or continues a list; a `prop: value;` line seen before any `{`
            // (a slice that starts inside a rule) is a declaration
            let selector_line = line.contains('{') || line.trim_end().ends_with(',');
            if st.css_depth == 0
                && selector_line
                && c != '{'
                && c != '}'
                && !c.is_whitespace()
                && c != ','
            {
                // selector run up to `{` or `,`
                let start = i;
                while i < chars.len() && chars[i] != '{' && chars[i] != ',' {
                    i += 1;
                }
                let sel: String = chars[start..i].iter().collect();
                let trimmed = sel.trim_end().len();
                push(&mut out, Tok::Type, sel[..trimmed].to_string());
                push(&mut out, Tok::Plain, sel[trimmed..].to_string());
                continue;
            }
        }
        if ident(c) && !c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && ident(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let next = chars.get(j).copied();
            let t = if next == Some('(') {
                Tok::Function
            } else if css && next == Some(':') && (st.css_depth > 0 || !line.contains('{')) {
                Tok::Constant
            } else {
                Tok::Plain
            };
            push(&mut out, t, word);
            continue;
        }
        let t = if "{}()[];:,".contains(c) {
            Tok::Punctuation
        } else {
            Tok::Plain
        };
        push(&mut out, t, c.to_string());
        i += 1;
    }
    out
}

/// Paints the code view of `value` into `rect` (clipped).
#[allow(clippy::too_many_arguments)]
pub fn editor_items(
    out: &mut Vec<DisplayItem>,
    m: &dyn TextMeasure,
    rect: Rect,
    value: &str,
    base_font: &FontSpec,
    fg: Rgba,
    options: &Map<String, Value>,
    opacity: f32,
) {
    let family = options
        .get("font_family")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("JetBrains Mono");
    let size = options
        .get("font_size")
        .and_then(Value::as_f64)
        .map(|s| s as f32)
        .filter(|s| *s > 0.0)
        .unwrap_or(base_font.size);
    let font = FontSpec::new(family, size);
    let lang = options
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let tab = " ".repeat(
        options
            .get("tab_size")
            .and_then(Value::as_u64)
            .unwrap_or(2)
            .clamp(1, 16) as usize,
    );
    let syntax = options.get("syntax").and_then(Value::as_object);
    let color_of = |t: Tok| -> Rgba {
        syntax
            .and_then(|s| s.get(t.key()))
            .and_then(Value::as_str)
            .and_then(|c| Rgba::parse(c).ok())
            .or_else(|| t.default_color())
            .unwrap_or(fg)
    };
    let gutter_color = syntax
        .and_then(|s| s.get("line_number"))
        .and_then(Value::as_str)
        .and_then(|c| Rgba::parse(c).ok())
        .unwrap_or(Rgba(0x85, 0x85, 0x85, 0xff));
    let lines: Vec<&str> = value.split('\n').collect();
    let row = (size * ROW).round();
    let digits = lines.len().max(1).to_string();
    let num_w = m.measure(&"0".repeat(digits.len()), &font, None).0;
    let code_x = rect.x + GUTTER_PAD + num_w + GUTTER_GAP;
    out.push(DisplayItem::PushClip {
        rect,
        radius: Corners::ZERO,
    });
    let mut st = LexState::default();
    for (i, line) in lines.iter().enumerate() {
        let y = rect.y + i as f32 * row;
        let line = line.replace('\t', &tab);
        let spans = tokenize(&lang, &line, &mut st);
        if y > rect.bottom() {
            continue; // keep lexing state, draw nothing
        }
        out.push(DisplayItem::Text {
            rect: Rect::new(rect.x + GUTTER_PAD, y, num_w, row),
            text: (i + 1).to_string(),
            font: font.clone(),
            color: gutter_color,
            align: TextAlign::Right,
            truncate: false,
            line_height: row,
            opacity,
        });
        let mut x = code_x;
        for (t, s) in spans {
            // measurers drop leading/trailing spaces; measure spaces as `0` (exact for monospace fonts)
            let w = m.measure(&s.replace(' ', "0"), &font, None).0;
            if x < rect.right() && !s.trim().is_empty() {
                out.push(DisplayItem::Text {
                    rect: Rect::new(x, y, w.max(1.0), row),
                    text: s.clone(),
                    font: font.clone(),
                    color: color_of(t),
                    align: TextAlign::Left,
                    truncate: false,
                    line_height: row,
                    opacity,
                });
            }
            x += w;
        }
    }
    out.push(DisplayItem::PopClip);
}
