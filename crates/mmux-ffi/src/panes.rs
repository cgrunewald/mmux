//! Per-pane libghostty-vt terminals (D16): feed daemon bytes, render changed rows into
//! [`PaneFrame`]s, encode keys / mouse / paste with the pane's modes.

use std::collections::HashMap;

use mmux_vt::{
    Cell, CursorStyle, Frame, Key as VKey, KeyAction, KeyEvent as VKeyEvent, Mods as VMods,
    MouseAction, MouseButton, MouseEvent as VMouse, Rgb, Terminal, UnderlineKind, Wide,
};

use crate::types::*;

pub const SCROLLBACK: usize = 10_000;

/// One attached pane's emulator + frame bookkeeping.
pub struct PaneTerm {
    pub term: Terminal,
    /// Frames emitted so far.
    pub seq: u64,
    /// Bytes fed since the last frame (or a full redraw was requested).
    pub dirty: bool,
    pub want_full: bool,
    pub bells: u32,
    pub title_changed: bool,
    /// Pixel cell size (for mouse encoding).
    pub cell_px: (f64, f64),
    /// Theme default fg/bg stamped on the last frame (a change forces a full frame).
    pub defaults: Option<(String, String)>,
    /// Mouse selection: (anchor, head) in viewport cells; `selecting` while the button is down.
    pub sel: Option<((u16, u16), (u16, u16))>,
    pub selecting: bool,
    /// V1: the theme's 16 ANSI colors, loaded into the emulator's palette (None =
    /// libghostty's built-in palette).
    pub ansi: Option<[[u8; 3]; 16]>,
}

impl PaneTerm {
    pub fn new(cols: u16, rows: u16) -> Self {
        let term = Terminal::new(cols.max(1), rows.max(1), SCROLLBACK).expect("terminal");
        PaneTerm {
            term,
            seq: 0,
            dirty: true,
            want_full: true,
            bells: 0,
            title_changed: false,
            cell_px: (8.0, 16.0),
            defaults: None,
            sel: None,
            selecting: false,
            ansi: None,
        }
    }

    pub fn feed(&mut self, b: &[u8]) {
        self.term.feed(b);
        self.bells += self.term.take_bells();
        if self.term.take_title_changed() {
            self.title_changed = true;
        }
        self.dirty = true;
    }

    pub fn reset_with(&mut self, b: &[u8]) {
        self.term.reset();
        // a full reset drops the palette: put the theme's back
        if let Some(a) = self.ansi {
            apply_palette(&self.term, Some(a));
        }
        self.feed(b);
        self.want_full = true;
    }

    /// V1: use the theme's ANSI 0–15 for indexed colors (SGR 30–37/90–97, 38;5;n<16).
    /// A change re-sends a full frame.
    pub fn set_ansi(&mut self, ansi: Option<[[u8; 3]; 16]>) {
        if self.ansi == ansi {
            return;
        }
        self.ansi = ansi;
        apply_palette(&self.term, ansi);
        self.want_full = true;
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (w, h) = self.cell_px;
        let _ = self.term.resize_px(
            cols.max(1),
            rows.max(1),
            w.round().max(1.0) as u32,
            h.round().max(1.0) as u32,
        );
        self.dirty = true;
        self.want_full = true;
    }

    /// Render a frame of changed rows (None if nothing changed).
    /// Like [`Self::frame`], but default fg/bg come from the app theme (`#fg`, `#bg`):
    /// libghostty-vt's built-in defaults are dark, which hides default text on light
    /// themes (UX-1 C5). A theme change re-sends a full frame.
    pub fn frame_themed(
        &mut self,
        pane: &str,
        defaults: Option<(String, String)>,
    ) -> Option<PaneFrame> {
        self.frame_themed_ansi(pane, defaults, None)
    }

    /// [`Self::frame_themed`] + the theme's ANSI palette (V1).
    pub fn frame_themed_ansi(
        &mut self,
        pane: &str,
        defaults: Option<(String, String)>,
        ansi: Option<[[u8; 3]; 16]>,
    ) -> Option<PaneFrame> {
        if ansi.is_some() {
            self.set_ansi(ansi);
        }
        if defaults.is_some() && self.defaults != defaults {
            self.defaults = defaults.clone();
            self.want_full = true;
        }
        let mut f = self.frame(pane)?;
        if let Some((fg, bg)) = defaults {
            f.default_fg = fg;
            f.default_bg = bg;
        }
        f.selection = self.selection();
        f.mouse_reporting = self.term.modes().mouse_tracking != mmux_vt::MouseTracking::None;
        Some(f)
    }

    /// Normalized selection (start before end in reading order); None when empty.
    pub fn selection(&self) -> Option<SelectionView> {
        let (a, b) = self.sel?;
        if a == b {
            return None;
        }
        let (s, e) = if (a.1, a.0) <= (b.1, b.0) {
            (a, b)
        } else {
            (b, a)
        };
        Some(SelectionView { start: s, end: e })
    }

    /// m7: the word (non-blank run of word characters, `_ - . / ~ :` included) under
    /// `cell` in the viewport; None on blank.
    pub fn word_at(&self, cell: (u16, u16)) -> Option<((u16, u16), (u16, u16))> {
        let text = self.term.text(mmux_vt::TextRange::Viewport);
        let line: Vec<char> = text.split('\n').nth(cell.1 as usize)?.chars().collect();
        let word = |c: char| c.is_alphanumeric() || "_-./~:".contains(c);
        let x = cell.0 as usize;
        if !line.get(x).is_some_and(|c| word(*c)) {
            return None;
        }
        let mut a = x;
        while a > 0 && word(line[a - 1]) {
            a -= 1;
        }
        let mut b = x;
        while b + 1 < line.len() && word(line[b + 1]) {
            b += 1;
        }
        Some(((a as u16, cell.1), (b as u16, cell.1)))
    }

    /// R-OPEN ⌘-click: what's under `cell` — an OSC 8 hyperlink, else a URL or
    /// path-looking token in the text ([`link_token`]). The daemon resolves it.
    pub fn link_at(&self, cell: (u16, u16)) -> Option<String> {
        if let Some(u) = self.term.hyperlink_at(cell.0, cell.1) {
            return Some(u);
        }
        let text = self.term.text(mmux_vt::TextRange::Viewport);
        link_token(text.split('\n').nth(cell.1 as usize)?, cell.0 as usize)
    }

    /// Set / clear the selection; the next frame carries it.
    pub fn set_selection(&mut self, sel: Option<((u16, u16), (u16, u16))>) {
        if self.sel != sel {
            self.sel = sel;
            self.dirty = true;
        }
    }

    /// Text under the selection (viewport rows; trailing blanks trimmed per row).
    pub fn selection_text(&self) -> Option<String> {
        let s = self.selection()?;
        let text = self.term.text(mmux_vt::TextRange::Viewport);
        let rows: Vec<&str> = text.split('\n').collect();
        let mut out = Vec::new();
        for y in s.start.1..=s.end.1 {
            let line: Vec<char> = rows
                .get(y as usize)
                .map(|r| r.chars().collect())
                .unwrap_or_default();
            let from = if y == s.start.1 {
                s.start.0 as usize
            } else {
                0
            };
            let to = if y == s.end.1 {
                (s.end.0 as usize + 1).min(line.len())
            } else {
                line.len()
            };
            let seg: String = line
                .get(from.min(line.len())..to.max(from).min(line.len()))
                .map(|c| c.iter().collect())
                .unwrap_or_default();
            out.push(seg.trim_end().to_string());
        }
        Some(out.join("\n"))
    }

    pub fn frame(&mut self, pane: &str) -> Option<PaneFrame> {
        if !self.dirty && !self.want_full {
            return None;
        }
        let full = std::mem::take(&mut self.want_full);
        self.dirty = false;
        let f = if full {
            self.term.render_full()
        } else {
            self.term.render()
        };
        self.seq += 1;
        let title = std::mem::take(&mut self.title_changed)
            .then(|| self.term.title())
            .flatten();
        let bells = std::mem::take(&mut self.bells);
        Some(convert(pane, self.seq, &f, title, bells))
    }

    /// Plain text of the viewport + `scrollback` rows (ctl read-pane, wait --for).
    pub fn text(&self, scrollback: usize) -> String {
        if scrollback == 0 {
            self.term.text(mmux_vt::TextRange::Viewport)
        } else {
            self.term
                .text(mmux_vt::TextRange::Scrollback { last_n: scrollback })
        }
    }
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

fn style_of(c: &Cell) -> CellStyle {
    use style_flags::*;
    let mut flags = 0;
    for (on, b) in [
        (c.bold, BOLD),
        (c.faint, FAINT),
        (c.italic, ITALIC),
        (c.strikethrough, STRIKE),
        (c.overline, OVERLINE),
        (c.inverse, INVERSE),
        (c.invisible, INVISIBLE),
        (c.blink, BLINK),
    ] {
        if on {
            flags |= b;
        }
    }
    CellStyle {
        fg: (!c.fg_default).then(|| hex(c.fg)),
        bg: (!c.bg_default).then(|| hex(c.bg)),
        ul: c.underline_color.map(hex),
        flags,
        u: match c.underline {
            UnderlineKind::None => 0,
            UnderlineKind::Single => 1,
            UnderlineKind::Double => 2,
            UnderlineKind::Curly => 3,
            UnderlineKind::Dotted => 4,
            UnderlineKind::Dashed => 5,
        },
    }
}

/// mmux-vt frame → PaneFrame (runs of same-style cells, style table).
pub fn convert(pane: &str, seq: u64, f: &Frame, title: Option<String>, bells: u32) -> PaneFrame {
    let mut styles: Vec<CellStyle> = Vec::new();
    let mut idx: HashMap<CellStyle, u32> = HashMap::new();
    let mut sid = |s: CellStyle| -> u32 {
        if let Some(i) = idx.get(&s) {
            return *i;
        }
        let i = styles.len() as u32;
        styles.push(s.clone());
        idx.insert(s, i);
        i
    };
    let mut lines = Vec::with_capacity(f.rows_data.len());
    for r in &f.rows_data {
        let mut runs: Vec<Run> = Vec::new();
        for (here, c) in (0u16..).zip(r.cells.iter()) {
            if matches!(c.wide, Wide::SpacerTail | Wide::SpacerHead) {
                // the wide head already accounted for 2 cells; a head spacer is blank
                if c.wide == Wide::SpacerHead {
                    push(&mut runs, here, 1, " ", sid(style_of(c)), false);
                }
                continue;
            }
            let wide = c.wide == Wide::Wide;
            let t = if c.text.is_empty() {
                " "
            } else {
                c.text.as_str()
            };
            push(
                &mut runs,
                here,
                if wide { 2 } else { 1 },
                t,
                sid(style_of(c)),
                wide,
            );
        }
        lines.push(RowView { y: r.y, runs });
    }
    let cur = f.cursor;
    PaneFrame {
        pane: pane.to_string(),
        seq,
        cols: f.cols,
        rows: f.rows,
        full: f.full,
        default_fg: hex(f.default_fg),
        default_bg: hex(f.default_bg),
        cursor: CursorView {
            x: cur.x,
            y: cur.y,
            visible: cur.visible,
            blinking: cur.blinking,
            style: match cur.style {
                CursorStyle::Bar => "bar",
                CursorStyle::Block => "block",
                CursorStyle::Underline => "underline",
                CursorStyle::BlockHollow => "block_hollow",
            }
            .into(),
            color: f.cursor_color.map(hex),
            wide: cur.wide_tail,
        },
        styles,
        lines,
        title,
        bells,
        selection: None,
        mouse_reporting: false,
    }
}

fn push(runs: &mut Vec<Run>, x: u16, w: u16, t: &str, s: u32, wide: bool) {
    if let Some(last) = runs.last_mut() {
        if last.s == s && last.wide == wide && last.x + last.w == x {
            last.w += w;
            last.t.push_str(t);
            return;
        }
    }
    runs.push(Run {
        x,
        w,
        t: t.to_string(),
        s,
        wide,
    });
}

// ------------------------------------------------------------------ keys

/// macOS virtual keycode → physical key.
pub fn vkey_for_keycode(code: u16) -> VKey {
    use VKey::*;
    match code {
        0 => A,
        1 => S,
        2 => D,
        3 => F,
        4 => H,
        5 => G,
        6 => Z,
        7 => X,
        8 => C,
        9 => V,
        10 => IntlBackslash,
        11 => B,
        12 => Q,
        13 => W,
        14 => E,
        15 => R,
        16 => Y,
        17 => T,
        18 => Digit1,
        19 => Digit2,
        20 => Digit3,
        21 => Digit4,
        22 => Digit6,
        23 => Digit5,
        24 => Equal,
        25 => Digit9,
        26 => Digit7,
        27 => Minus,
        28 => Digit8,
        29 => Digit0,
        30 => BracketRight,
        31 => O,
        32 => U,
        33 => BracketLeft,
        34 => I,
        35 => P,
        36 => Enter,
        37 => L,
        38 => J,
        39 => Quote,
        40 => K,
        41 => Semicolon,
        42 => Backslash,
        43 => Comma,
        44 => Slash,
        45 => N,
        46 => M,
        47 => Period,
        48 => Tab,
        49 => Space,
        50 => Backquote,
        51 => Backspace,
        53 => Escape,
        65 => NumpadDecimal,
        67 => NumpadMultiply,
        69 => NumpadAdd,
        71 => NumpadClear,
        75 => NumpadDivide,
        76 => NumpadEnter,
        78 => NumpadSubtract,
        81 => NumpadEqual,
        82 => Numpad0,
        83 => Numpad1,
        84 => Numpad2,
        85 => Numpad3,
        86 => Numpad4,
        87 => Numpad5,
        88 => Numpad6,
        89 => Numpad7,
        91 => Numpad8,
        92 => Numpad9,
        96 => F5,
        97 => F6,
        98 => F7,
        99 => F3,
        100 => F8,
        101 => F9,
        103 => F11,
        105 => F13,
        107 => F14,
        109 => F10,
        111 => F12,
        113 => F15,
        114 => Help,
        115 => Home,
        116 => PageUp,
        117 => Delete,
        118 => F4,
        119 => End,
        120 => F2,
        121 => PageDown,
        122 => F1,
        123 => ArrowLeft,
        124 => ArrowRight,
        125 => ArrowDown,
        126 => ArrowUp,
        _ => Unidentified,
    }
}

pub fn vmods(m: u8) -> VMods {
    let mut v = VMods::NONE;
    if m & 1 != 0 {
        v = v | VMods::CTRL;
    }
    if m & 2 != 0 {
        v = v | VMods::ALT;
    }
    if m & 4 != 0 {
        v = v | VMods::SHIFT;
    }
    if m & 8 != 0 {
        v = v | VMods::SUPER;
    }
    v
}

/// Swift key event → libghostty-vt key event.
pub fn vt_key(k: &KeyInput) -> VKeyEvent {
    let mut ev = VKeyEvent::press(vkey_for_keycode(k.keycode)).mods(vmods(k.mods));
    ev.action = if k.is_release {
        KeyAction::Release
    } else if k.is_repeat {
        KeyAction::Repeat
    } else {
        KeyAction::Press
    };
    let printable =
        |s: &str| !s.is_empty() && !s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f);
    let text = k
        .text
        .clone()
        .filter(|t| printable(t))
        .or_else(|| (k.mods & (1 | 8) == 0 && printable(&k.chars)).then(|| k.chars.clone()));
    ev.text = text;
    ev.unshifted_codepoint = k
        .chars
        .chars()
        .next()
        .filter(|c| !c.is_control())
        .map(|c| c.to_ascii_lowercase());
    ev
}

/// Mouse event in pane pixels.
pub fn vt_mouse(
    action: MouseAction,
    button: Option<MouseButton>,
    mods: u8,
    px: f32,
    py: f32,
) -> VMouse {
    VMouse {
        action,
        button,
        mods: vmods(mods),
        x: px,
        y: py,
    }
}

/// Key event for a chord typed by `ctl keys` that passes through to a pane.
pub fn key_from_model(ev: &mmux_model::keys::KeyEvent) -> KeyInput {
    KeyInput::from_model(ev, true)
}

/// Load `ansi` over libghostty's default 256-color palette (None = back to the default).
fn apply_palette(term: &Terminal, ansi: Option<[[u8; 3]; 16]>) {
    use mmux_vt::ffi;
    let raw = term.as_raw();
    unsafe {
        match ansi {
            Some(a) => {
                let mut pal: [ffi::GhosttyColorRgb; 256] = std::mem::zeroed();
                let rc = ffi::ghostty_terminal_get(
                    raw,
                    ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT,
                    pal.as_mut_ptr() as *mut std::ffi::c_void,
                );
                if rc != ffi::GHOSTTY_SUCCESS {
                    return;
                }
                for (i, c) in a.iter().enumerate() {
                    pal[i] = ffi::GhosttyColorRgb {
                        r: c[0],
                        g: c[1],
                        b: c[2],
                    };
                }
                ffi::ghostty_terminal_set(
                    raw,
                    ffi::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                    pal.as_ptr() as *const std::ffi::c_void,
                );
            }
            None => {
                ffi::ghostty_terminal_set(
                    raw,
                    ffi::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                    std::ptr::null(),
                );
            }
        }
    }
}

/// R-OPEN: the URL or path under column `x` of `line`, for ⌘-click. A token is a
/// whitespace-delimited run with surrounding quotes/brackets and trailing
/// punctuation trimmed; it counts when it is an `http(s)://` / `file://` URL or
/// looks like a path (contains `/`, or has a file extension). Compiler-style
/// `:line[:col]` suffixes are dropped (`src/a.rs:12:5` → `src/a.rs`).
pub fn link_token(line: &str, x: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if x >= chars.len() || chars[x].is_whitespace() {
        return None;
    }
    let mut a = x;
    while a > 0 && !chars[a - 1].is_whitespace() {
        a -= 1;
    }
    let mut b = x;
    while b + 1 < chars.len() && !chars[b + 1].is_whitespace() {
        b += 1;
    }
    let mut tok: String = chars[a..=b].iter().collect();
    // a URL may start mid-token (`url=http://…`, `(http://…)`)
    if let Some(i) = ["http://", "https://", "file://"]
        .iter()
        .filter_map(|p| tok.find(p))
        .min()
    {
        tok = tok[i..].to_string();
    }
    let tok = tok.trim_start_matches(['(', '[', '{', '<', '"', '\'', '`']);
    let mut tok = tok
        .trim_end_matches([')', ']', '}', '>', '"', '\'', '`', ',', ';', '.', '!', '?'])
        .to_string();
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
    {
        return (tok.len() > 8).then_some(tok);
    }
    if tok.contains("://") {
        return None;
    }
    // src/a.rs:12:5 / out/report.html:3 → the path
    for _ in 0..2 {
        if let Some((head, tail)) = tok.rsplit_once(':') {
            if !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_digit()) {
                tok = head.to_string();
            }
        }
    }
    let ext = std::path::Path::new(&tok)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric())
        });
    let looks = tok.contains('/') || ext;
    (looks && !tok.is_empty() && tok != "/" && !tok.contains(':')).then_some(tok)
}

#[cfg(test)]
mod link_tests {
    use super::link_token;

    #[test]
    fn tokens_under_the_cursor() {
        let l =
            "wrote out/report.html (12 KB) — see http://localhost:5173/app, or src/main.rs:12:5.";
        let at = |needle: &str| {
            link_token(
                l,
                l.chars()
                    .position(|_| true)
                    .map(|_| l[..l.find(needle).unwrap()].chars().count() + 1)
                    .unwrap(),
            )
        };
        assert_eq!(at("out/report.html").as_deref(), Some("out/report.html"));
        assert_eq!(
            at("http://localhost").as_deref(),
            Some("http://localhost:5173/app")
        );
        assert_eq!(at("src/main.rs").as_deref(), Some("src/main.rs"));
        assert_eq!(at("(12").as_deref(), None, "not a path");
        assert_eq!(at("wrote"), None);
        assert_eq!(
            link_token("open \"~/notes.md\" now", 7).as_deref(),
            Some("~/notes.md")
        );
        assert_eq!(
            link_token("url=https://example.com/x", 2).as_deref(),
            Some("https://example.com/x")
        );
        assert_eq!(link_token("Cargo.toml", 0).as_deref(), Some("Cargo.toml"));
        assert_eq!(link_token("12:30:01 done", 1), None);
        assert_eq!(link_token("ssh://host/x", 2), None);
        assert_eq!(link_token("a  b", 1), None, "blank");
        assert_eq!(link_token("x", 5), None, "past the end");
    }
}
