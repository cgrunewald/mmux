//! VT-stream attach snapshots.
//!
//! Output layout (each part only when it differs from a fresh terminal):
//!
//! ```text
//! RIS
//! OSC 4/10/11/12   palette + default color overrides
//! OSC 2 / OSC 7    title, pwd
//! DECSCUSR         cursor shape
//! CSI ? n h/l      modes that don't change how content prints
//! [primary pass]   tabstops (formatter), then history+screen rows written
//!                  cell by cell (serialize_rows), then scroll region, cursor,
//!                  SGR, hyperlink, charsets, kitty keyboard (formatter)
//! kitty APC        re-transmit + re-place images visible on that screen
//! CSI ? 1049 h     only if the alternate screen is active, followed by the
//! [alt pass]       alternate screen rendered the same way
//! DECOM + CUP      origin mode (cursor re-placed relative to margins)
//! pending wrap     last-column char re-printed so the next char wraps
//! CSI ? 7 l, 4 h, 20 h   content-affecting modes, last
//! ```
//!
//! Rows are serialized from cells, not the formatter's text, because the
//! formatter paints blank cells with the previous run's SGR. Soft-wrapped
//! rows continue through autowrap so wrap flags (and reflow) survive; spacer
//! heads, erased-with-background cells and BCE on scroll are handled
//! explicitly.

use crate::{ffi, get_raw, grid_ref, mode_get, modes, selection, take_alloc, CursorStyle, Terminal};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::mem::{size_of, zeroed};
use std::ptr;

/// Every mode we know about (used for defaults and snapshot emission).
pub(crate) const ALL_MODES: &[u16] = &[
    modes::KAM,
    modes::INSERT,
    modes::SRM,
    modes::LINEFEED,
    modes::DECCKM,
    modes::COLUMN_132,
    modes::SLOW_SCROLL,
    modes::REVERSE_COLORS,
    modes::ORIGIN,
    modes::WRAPAROUND,
    modes::AUTOREPEAT,
    modes::X10_MOUSE,
    modes::CURSOR_BLINKING,
    modes::CURSOR_VISIBLE,
    modes::ENABLE_MODE_3,
    modes::REVERSE_WRAP,
    modes::ALT_SCREEN_LEGACY,
    modes::KEYPAD_KEYS,
    modes::BACKARROW_KEY,
    modes::LEFT_RIGHT_MARGIN,
    modes::NORMAL_MOUSE,
    modes::BUTTON_MOUSE,
    modes::ANY_MOUSE,
    modes::FOCUS_EVENT,
    modes::UTF8_MOUSE,
    modes::SGR_MOUSE,
    modes::ALT_SCROLL,
    modes::URXVT_MOUSE,
    modes::SGR_PIXELS_MOUSE,
    modes::NUMLOCK_KEYPAD,
    modes::ALT_ESC_PREFIX,
    modes::ALT_SENDS_ESC,
    modes::REVERSE_WRAP_EXT,
    modes::ALT_SCREEN,
    modes::SAVE_CURSOR,
    modes::ALT_SCREEN_SAVE,
    modes::BRACKETED_PASTE,
    modes::SYNC_OUTPUT,
    modes::GRAPHEME_CLUSTER,
    modes::COLOR_SCHEME_REPORT,
    modes::VISIBILITY_REPORT,
    modes::IN_BAND_RESIZE,
    modes::PASTE_EVENTS,
];

/// Modes never emitted up front: screen switches and save-cursor are
/// handled structurally, 132-column resizes/clears, synchronized output would
/// freeze the attaching renderer, and the content-affecting ones go last.
const LATE_OR_SKIPPED: &[u16] = &[
    modes::INSERT,
    modes::LINEFEED,
    modes::ORIGIN,
    modes::WRAPAROUND,
    modes::COLUMN_132,
    modes::ALT_SCREEN_LEGACY,
    modes::ALT_SCREEN,
    modes::SAVE_CURSOR,
    modes::ALT_SCREEN_SAVE,
    modes::SYNC_OUTPUT,
];

fn emit_mode(out: &mut Vec<u8>, m: u16, on: bool) {
    let v = m & 0x7fff;
    let ansi = m & 0x8000 != 0;
    let _ = write!(
        Bytes(out),
        "\x1b[{}{}{}",
        if ansi { "" } else { "?" },
        v,
        if on { 'h' } else { 'l' }
    );
}

struct Bytes<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for Bytes<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

fn osc_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

pub(crate) fn snapshot_vt(t: &Terminal, cap: usize) -> Vec<u8> {
    let raw = t.raw;
    let mut out: Vec<u8> = b"\x1bc".to_vec();

    emit_colors(raw, &mut out);
    if let Some(title) = t.title() {
        let _ = write!(Bytes(&mut out), "\x1b]2;{}\x1b\\", osc_text(&title));
    }
    if let Some(pwd) = t.pwd() {
        let _ = write!(Bytes(&mut out), "\x1b]7;{}\x1b\\", osc_text(&pwd));
    }

    let cur = t.cursor();
    if cur.style != CursorStyle::Block || cur.blinking {
        let n = match (cur.style, cur.blinking) {
            (CursorStyle::Block | CursorStyle::BlockHollow, true) => 1,
            (CursorStyle::Block | CursorStyle::BlockHollow, false) => 2,
            (CursorStyle::Underline, true) => 3,
            (CursorStyle::Underline, false) => 4,
            (CursorStyle::Bar, true) => 5,
            (CursorStyle::Bar, false) => 6,
        };
        let _ = write!(Bytes(&mut out), "\x1b[{n} q");
    }

    for &(m, def) in crate::default_modes() {
        if LATE_OR_SKIPPED.contains(&m) {
            continue;
        }
        let v = mode_get(raw, m);
        if v != def {
            emit_mode(&mut out, m, v);
        }
    }

    let trail = if t.is_alt_screen() {
        // Rebuild the primary screen from a clone switched back to it, then
        // enter the alternate screen and draw it.
        if let Ok(mut primary) = t.try_clone() {
            primary.feed(b"\x1b[?1049l");
            screen_pass(primary.raw, cap, false, &mut out);
            let pc = primary.cursor();
            out.extend_from_slice(&crate::kitty::replay(primary.raw, (pc.x, pc.y)));
        }
        // Enter the alt screen with a neutral pen: SGR, charsets, protection
        // and hyperlink state from the primary pass must not leak into it.
        out.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[0m\x1b(B\x1b)B\x0f\x1b[0\"q\x1b]8;;\x1b\\");
        screen_pass(raw, 0, true, &mut out)
    } else {
        screen_pass(raw, cap, true, &mut out)
    };

    let cur = t.cursor();
    out.extend_from_slice(&crate::kitty::replay(raw, (cur.x, cur.y)));
    finish(t, &trail, &mut out);
    out
}

/// Palette and default-color overrides (OSC 4 / 10 / 11 / 12).
fn emit_colors(raw: ffi::GhosttyTerminal, out: &mut Vec<u8>) {
    let pal: Option<[ffi::GhosttyColorRgb; 256]> = get_raw(raw, ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE);
    let def: Option<[ffi::GhosttyColorRgb; 256]> = get_raw(raw, ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT);
    if let (Some(p), Some(d)) = (pal, def) {
        for i in 0..256 {
            let (a, b) = (p[i], d[i]);
            if (a.r, a.g, a.b) != (b.r, b.g, b.b) {
                let _ = write!(Bytes(out), "\x1b]4;{i};rgb:{:02x}/{:02x}/{:02x}\x1b\\", a.r, a.g, a.b);
            }
        }
    }
    for (eff, dflt, n) in [
        (ffi::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND, ffi::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND_DEFAULT, 10),
        (ffi::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND, ffi::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND_DEFAULT, 11),
        (ffi::GHOSTTY_TERMINAL_DATA_COLOR_CURSOR, ffi::GHOSTTY_TERMINAL_DATA_COLOR_CURSOR_DEFAULT, 12),
    ] {
        let e: Option<ffi::GhosttyColorRgb> = get_raw(raw, eff);
        let d: Option<ffi::GhosttyColorRgb> = get_raw(raw, dflt);
        if let Some(e) = e {
            if d.map(|d| (d.r, d.g, d.b)) != Some((e.r, e.g, e.b)) {
                let _ = write!(Bytes(out), "\x1b]{n};rgb:{:02x}/{:02x}/{:02x}\x1b\\", e.r, e.g, e.b);
            }
        }
    }
}

struct Extras {
    tabstops: bool,
    screen: bool,
    scroll_region: bool,
}

fn format(raw: ffi::GhosttyTerminal, sel: Option<&ffi::GhosttySelection>, ex: Extras) -> Vec<u8> {
    unsafe {
        let mut o: ffi::GhosttyFormatterTerminalOptions = zeroed();
        o.size = size_of::<ffi::GhosttyFormatterTerminalOptions>();
        o.emit = ffi::GHOSTTY_FORMATTER_FORMAT_VT;
        o.unwrap = false;
        o.trim = false;
        o.extra.size = size_of::<ffi::GhosttyFormatterTerminalExtra>();
        o.extra.screen.size = size_of::<ffi::GhosttyFormatterScreenExtra>();
        o.extra.tabstops = ex.tabstops;
        o.extra.scrolling_region = ex.scroll_region;
        o.extra.keyboard = ex.screen;
        if ex.screen {
            let s = &mut o.extra.screen;
            s.cursor = true;
            s.style = true;
            s.hyperlink = true;
            s.protection = true;
            s.kitty_keyboard = true;
            s.charsets = true;
        }
        o.selection = sel.map_or(ptr::null(), |s| s as *const _);
        let mut f: ffi::GhosttyFormatter = ptr::null_mut();
        if ffi::ghostty_formatter_terminal_new(ptr::null(), &mut f, raw, o) != ffi::GHOSTTY_SUCCESS {
            return Vec::new();
        }
        let mut p: *mut u8 = ptr::null_mut();
        let mut n = 0usize;
        let rc = ffi::ghostty_formatter_format_alloc(f, ptr::null(), &mut p, &mut n);
        ffi::ghostty_formatter_free(f);
        if rc != ffi::GHOSTTY_SUCCESS {
            return Vec::new();
        }
        take_alloc(p, n)
    }
}

fn row_wraps(raw: ffi::GhosttyTerminal, y: u32) -> bool {
    let Some(r) = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_SCREEN, 0, y) else {
        return false;
    };
    unsafe {
        let mut row: ffi::GhosttyRow = 0;
        if ffi::ghostty_grid_ref_row(&r, &mut row) != ffi::GHOSTTY_SUCCESS {
            return false;
        }
        let mut wrap = false;
        ffi::ghostty_row_get(row, ffi::GHOSTTY_ROW_DATA_WRAP, &mut wrap as *mut _ as *mut c_void);
        wrap
    }
}

/// Emit one screen (history capped at `cap` rows + active area) and its
/// screen-level state. Returns the trailing extras (for margin parsing).
fn screen_pass(raw: ffi::GhosttyTerminal, cap: usize, scroll_region: bool, out: &mut Vec<u8>) -> Vec<u8> {
    let cols: u16 = get_raw(raw, ffi::GHOSTTY_TERMINAL_DATA_COLS).unwrap_or(1);
    let rows: u16 = get_raw(raw, ffi::GHOSTTY_TERMINAL_DATA_ROWS).unwrap_or(1);
    let total: usize = get_raw(raw, ffi::GHOSTTY_TERMINAL_DATA_TOTAL_ROWS).unwrap_or(rows as usize);
    let sb = total.saturating_sub(rows as usize);
    let start_y = (sb - cap.min(sb)) as u32;

    // Screen-level extras (tabstops up front; cursor, SGR pen, hyperlink,
    // protection, charsets, kitty keyboard, scroll region after) come from
    // the Ghostty formatter. Format a 1-cell selection and cut its content
    // out to isolate them. Rows themselves are serialized cell by cell below:
    // the formatter's VT output paints blank cells with the previous run's
    // SGR, which changes their rendering.
    let Some(last) = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_ACTIVE, cols - 1, rows as u32 - 1) else {
        return Vec::new();
    };
    let sel = selection(last, last);
    let content = format(raw, Some(&sel), Extras { tabstops: false, screen: false, scroll_region: false });
    let with_tabs = format(raw, Some(&sel), Extras { tabstops: true, screen: false, scroll_region: false });
    let full = format(raw, Some(&sel), Extras { tabstops: true, screen: true, scroll_region });
    let lead = with_tabs
        .ends_with(&content)
        .then(|| with_tabs.len() - content.len())
        .filter(|&l| full.len() >= l + content.len() && full[l..l + content.len()] == content[..])
        .or_else(|| find(&full, &content))
        .unwrap_or(0);
    let trail_at = (lead + content.len()).min(full.len());

    out.extend_from_slice(&full[..lead]);
    out.extend_from_slice(b"\x1b[H\x1b[0m");
    serialize_rows(raw, cols, rows, start_y, total as u32, out);
    let trail = full[trail_at..].to_vec();
    out.extend_from_slice(&trail);
    trail
}

/// What one cell needs to be reproduced.
enum CellOut {
    /// Spacer cells: produced by printing the wide char before/after them.
    Skip,
    /// Never-written blank in the default pen: nothing to do.
    Blank,
    /// Blank painted with a background (erase with bg): ECH under this pen.
    Erased(String),
    /// Printable grapheme with its pen, hyperlink and protection.
    Text { text: String, sgr: String, link: Vec<u8>, protected: bool, wide: bool },
}

fn read_cell(raw: ffi::GhosttyTerminal, x: u16, y: u32) -> (CellOut, ffi::GhosttyCellWide) {
    let Some(r) = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_SCREEN, x, y) else {
        return (CellOut::Blank, 0);
    };
    unsafe {
        let mut c: ffi::GhosttyCell = 0;
        if ffi::ghostty_grid_ref_cell(&r, &mut c) != ffi::GHOSTTY_SUCCESS {
            return (CellOut::Blank, 0);
        }
        let get = |d: ffi::GhosttyCellData| -> u64 {
            let mut v: u64 = 0;
            ffi::ghostty_cell_get(c, d, &mut v as *mut _ as *mut c_void);
            v
        };
        let wide = get(ffi::GHOSTTY_CELL_DATA_WIDE) as ffi::GhosttyCellWide;
        if wide == ffi::GHOSTTY_CELL_WIDE_SPACER_TAIL || wide == ffi::GHOSTTY_CELL_WIDE_SPACER_HEAD {
            return (CellOut::Skip, wide);
        }
        let tag = get(ffi::GHOSTTY_CELL_DATA_CONTENT_TAG) as ffi::GhosttyCellContentTag;
        let mut has_text = false;
        ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_HAS_TEXT, &mut has_text as *mut _ as *mut c_void);
        let mut styled = false;
        ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_HAS_STYLING, &mut styled as *mut _ as *mut c_void);
        let pen = if styled { sgr(&cell_style(&r)) } else { SGR0.to_string() };
        if !has_text {
            let out = match tag {
                ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                    let mut i: u8 = 0;
                    ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_COLOR_PALETTE, &mut i as *mut _ as *mut c_void);
                    CellOut::Erased(format!("\x1b[0;48;5;{i}m"))
                }
                ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                    let mut rgb: ffi::GhosttyColorRgb = zeroed();
                    ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_COLOR_RGB, &mut rgb as *mut _ as *mut c_void);
                    CellOut::Erased(format!("\x1b[0;48;2;{};{};{}m", rgb.r, rgb.g, rgb.b))
                }
                // A blank carrying a full style (e.g. a former spacer head):
                // ECH would keep only the background, so print a space.
                _ if pen != SGR0 => CellOut::Text { text: " ".into(), sgr: pen, link: Vec::new(), protected: false, wide: false },
                _ => CellOut::Blank,
            };
            return (out, wide);
        }
        let text = if tag == ffi::GHOSTTY_CELL_CONTENT_CODEPOINT {
            let cp = get(ffi::GHOSTTY_CELL_DATA_CODEPOINT) as u32;
            char::from_u32(cp).map(String::from).unwrap_or_default()
        } else {
            cell_text(&r)
        };
        let mut has_link = false;
        ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_HAS_HYPERLINK, &mut has_link as *mut _ as *mut c_void);
        let link = if has_link { hyperlink(&r) } else { Vec::new() };
        let mut protected = false;
        ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_PROTECTED, &mut protected as *mut _ as *mut c_void);
        let out = CellOut::Text { text, sgr: pen, link, protected, wide: wide == ffi::GHOSTTY_CELL_WIDE_WIDE };
        (out, wide)
    }
}

pub(crate) fn hyperlink(r: &ffi::GhosttyGridRef) -> Vec<u8> {
    unsafe {
        let mut n = 0usize;
        let rc = ffi::ghostty_grid_ref_hyperlink_uri(r, ptr::null_mut(), 0, &mut n);
        if rc != ffi::GHOSTTY_OUT_OF_SPACE || n == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; n];
        if ffi::ghostty_grid_ref_hyperlink_uri(r, buf.as_mut_ptr(), n, &mut n) != ffi::GHOSTTY_SUCCESS {
            return Vec::new();
        }
        buf.truncate(n);
        buf
    }
}

const SGR0: &str = "\x1b[0m";

struct Pen {
    sgr: String,
    link: Vec<u8>,
    protected: bool,
}

impl Pen {
    fn set(&mut self, out: &mut Vec<u8>, sgr: &str, link: &[u8], protected: bool) {
        if self.sgr != sgr {
            out.extend_from_slice(sgr.as_bytes());
            self.sgr = sgr.to_string();
        }
        if self.link != link {
            out.extend_from_slice(b"\x1b]8;;");
            out.extend_from_slice(link);
            out.extend_from_slice(b"\x1b\\");
            self.link = link.to_vec();
        }
        if self.protected != protected {
            out.extend_from_slice(if protected { b"\x1b[1\"q" } else { b"\x1b[0\"q" });
            self.protected = protected;
        }
    }
}

fn cuf(out: &mut Vec<u8>, n: u16) {
    if n > 0 {
        let _ = write!(Bytes(out), "\x1b[{n}C");
    }
}

/// Serialize screen rows `start_y..total` starting at home with a reset pen.
/// Soft-wrapped rows are continued through autowrap so wrap flags survive.
fn serialize_rows(raw: ffi::GhosttyTerminal, cols: u16, rows: u16, start_y: u32, total: u32, out: &mut Vec<u8>) {
    let mut pen = Pen { sgr: SGR0.to_string(), link: Vec::new(), protected: false };
    let mut continuation = false;
    // Receiver cursor row, to know when moving to the next row scrolls.
    let mut rr: u16 = 0;
    for y in start_y..total {
        let scrolls = y > start_y && rr + 1 >= rows;
        if y > start_y && !scrolls {
            rr += 1;
        }
        // A wrap that scrolls fills the new row with the pen's background;
        // blank cells in such a row must be erased back to the default pen.
        let mut bce_row = false;
        let wraps = y + 1 < total && row_wraps(raw, y);
        // `cx` is the receiver's cursor column; `cols` means pending wrap.
        let mut cx: u16 = 0;
        let mut last_wide = 0;
        let mut last_pen = SGR0.to_string();
        // Pending run of erased cells: (start column, count, pen).
        let mut erase: Option<(u16, u16, String)> = None;
        let flush = |out: &mut Vec<u8>, pen: &mut Pen, cx: &mut u16, erase: &mut Option<(u16, u16, String)>| {
            if let Some((start, n, sgr)) = erase.take() {
                cuf(out, start.saturating_sub(*cx));
                *cx = (*cx).max(start);
                pen.set(out, &sgr, &[], false);
                if n == 1 {
                    out.extend_from_slice(b"\x1b[X");
                } else {
                    let _ = write!(Bytes(out), "\x1b[{n}X");
                }
            }
        };
        for x in 0..cols {
            let (cell, wide) = read_cell(raw, x, y);
            last_wide = wide;
            last_pen = match &cell {
                CellOut::Erased(p) => p.clone(),
                _ => SGR0.to_string(),
            };
            if continuation && x == 0 {
                // The previous row left the cursor pending-wrap: something must
                // be printed here to wrap (and set the row's wrap flag).
                continuation = false;
                let first_pen = match &cell {
                    CellOut::Text { sgr, .. } | CellOut::Erased(sgr) => sgr.as_str(),
                    _ => SGR0,
                };
                bce_row = scrolls && first_pen != SGR0;
                match cell {
                    CellOut::Text { text, sgr, link, protected, wide } => {
                        pen.set(out, &sgr, &link, protected);
                        out.extend_from_slice(text.as_bytes());
                        cx = if wide { 2 } else { 1 };
                    }
                    CellOut::Erased(sgr) => {
                        pen.set(out, &sgr, &[], false);
                        out.extend_from_slice(b" \x08\x1b[X");
                    }
                    CellOut::Blank | CellOut::Skip => {
                        pen.set(out, SGR0, &[], false);
                        out.extend_from_slice(b" \x08\x1b[X");
                    }
                }
                continue;
            }
            match cell {
                CellOut::Blank if bce_row => match &mut erase {
                    Some((start, n, p)) if p == SGR0 && *start + *n == x => *n += 1,
                    _ => {
                        flush(out, &mut pen, &mut cx, &mut erase);
                        erase = Some((x, 1, SGR0.to_string()));
                    }
                },
                CellOut::Skip | CellOut::Blank => flush(out, &mut pen, &mut cx, &mut erase),
                CellOut::Erased(sgr) => match &mut erase {
                    Some((start, n, p)) if *p == sgr && *start + *n == x => *n += 1,
                    _ => {
                        flush(out, &mut pen, &mut cx, &mut erase);
                        erase = Some((x, 1, sgr));
                    }
                },
                CellOut::Text { text, sgr, link, protected, wide } => {
                    flush(out, &mut pen, &mut cx, &mut erase);
                    cuf(out, x.saturating_sub(cx));
                    pen.set(out, &sgr, &link, protected);
                    out.extend_from_slice(text.as_bytes());
                    cx = x + if wide { 2 } else { 1 };
                }
            }
        }
        flush(out, &mut pen, &mut cx, &mut erase);
        if wraps {
            if cx >= cols {
                // Already pending wrap.
            } else if last_wide == ffi::GHOSTTY_CELL_WIDE_SPACER_HEAD {
                cuf(out, (cols - 1).saturating_sub(cx));
                // Wrap a placeholder wide char in the spacer head's pen (this
                // re-creates the spacer head and the wrap), erase it with EL
                // (ECH or overprinting would also clear the spacer head; EL
                // also undoes any background fill from a scroll) and draw the
                // next row normally.
                let head = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_SCREEN, cols - 1, y)
                    .map_or_else(|| SGR0.to_string(), |r| sgr(&cell_style(&r)));
                pen.set(out, &head, &[], false);
                out.extend_from_slice("\u{3000}".as_bytes());
                pen.set(out, SGR0, &[], false);
                out.extend_from_slice(b"\r\x1b[K");
                continue;
            } else {
                // Blank last cell on a wrapped row: a space (in that cell's
                // pen) is the only way to reach pending-wrap.
                cuf(out, (cols - 1).saturating_sub(cx));
                pen.set(out, &last_pen, &[], false);
                out.push(b' ');
            }
            continuation = true;
        } else if y + 1 < total {
            // A scrolling LF fills the new row with the current background:
            // reset the pen first.
            pen.set(out, SGR0, &[], false);
            out.extend_from_slice(b"\r\n");
        }
    }
    pen.set(out, SGR0, &[], false);
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Parse the last `CSI t ; b <final>` in `b`.
fn last_margins(b: &[u8], fin: u8) -> Option<(u32, u32)> {
    let mut found = None;
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == 0x1b && b[i + 1] == b'[' {
            let mut j = i + 2;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b';') {
                j += 1;
            }
            if j < b.len() && b[j] == fin {
                let params = std::str::from_utf8(&b[i + 2..j]).unwrap_or("");
                let mut it = params.split(';').map(|p| p.parse::<u32>().ok());
                if let (Some(Some(a)), Some(Some(c))) = (it.next(), it.next()) {
                    found = Some((a, c));
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    found
}

/// Origin mode, pending wrap, and content-affecting modes.
fn finish(t: &Terminal, trail: &[u8], out: &mut Vec<u8>) {
    let raw = t.raw;
    let cur = t.cursor();
    let origin = mode_get(raw, modes::ORIGIN);
    let wrap = mode_get(raw, modes::WRAPAROUND);

    let (top, left) = if origin {
        let top = last_margins(trail, b'r').map_or(1, |(t, _)| t);
        let left = if mode_get(raw, modes::LEFT_RIGHT_MARGIN) {
            last_margins(trail, b's').map_or(1, |(l, _)| l)
        } else {
            1
        };
        (top, left)
    } else {
        (1, 1)
    };
    let cup = |out: &mut Vec<u8>, x: u16, y: u16| {
        let row = (y as u32 + 1).saturating_sub(top - 1).max(1);
        let col = (x as u32 + 1).saturating_sub(left - 1).max(1);
        let _ = write!(Bytes(out), "\x1b[{row};{col}H");
    };

    if origin {
        out.extend_from_slice(b"\x1b[?6h");
        cup(out, cur.x, cur.y);
    }

    if wrap {
        out.extend_from_slice(&pending_wrap_fixup(t, |out, x, y| cup(out, x, y)));
    }

    for m in [modes::WRAPAROUND, modes::INSERT, modes::LINEFEED] {
        let def = crate::default_modes().iter().find(|d| d.0 == m).is_some_and(|d| d.1);
        let v = mode_get(raw, m);
        if v != def {
            emit_mode(out, m, v);
        }
    }
}

/// If the cursor is pending-wrap, bytes that re-print the last-column cell
/// (positioned with `cup`) so a receiver ends up pending-wrap too, followed by
/// the cursor's SGR.
pub(crate) fn pending_wrap_fixup(t: &Terminal, cup: impl Fn(&mut Vec<u8>, u16, u16)) -> Vec<u8> {
    let mut out = Vec::new();
    let raw = t.raw;
    let cols = t.cols();
    let cur = t.cursor();
    if !cur.pending_wrap || cols == 0 {
        return out;
    }
    let mut x = cols - 1;
    let mut cell = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_ACTIVE, x, cur.y as u32);
    if let Some(r) = cell {
        if cell_wide(&r) == ffi::GHOSTTY_CELL_WIDE_SPACER_TAIL && x > 0 {
            x -= 1;
            cell = grid_ref(raw, ffi::GHOSTTY_POINT_TAG_ACTIVE, x, cur.y as u32);
        }
    }
    if let Some(r) = cell {
        let text = cell_text(&r);
        let style = cell_style(&r);
        cup(&mut out, x, cur.y);
        out.extend_from_slice(sgr(&style).as_bytes());
        out.extend_from_slice(if text.is_empty() { " " } else { &text }.as_bytes());
        if let Some(cs) = get_raw::<ffi::GhosttyStyle>(raw, ffi::GHOSTTY_TERMINAL_DATA_CURSOR_STYLE) {
            out.extend_from_slice(sgr(&cs).as_bytes());
        }
    }
    out
}

pub(crate) fn abs_cup(out: &mut Vec<u8>, x: u16, y: u16) {
    let _ = write!(Bytes(out), "\x1b[{};{}H", y + 1, x + 1);
}

fn cell_wide(r: &ffi::GhosttyGridRef) -> ffi::GhosttyCellWide {
    unsafe {
        let mut c: ffi::GhosttyCell = 0;
        ffi::ghostty_grid_ref_cell(r, &mut c);
        let mut w: ffi::GhosttyCellWide = 0;
        ffi::ghostty_cell_get(c, ffi::GHOSTTY_CELL_DATA_WIDE, &mut w as *mut _ as *mut c_void);
        w
    }
}

fn cell_text(r: &ffi::GhosttyGridRef) -> String {
    unsafe {
        let mut buf = [0u32; 16];
        let mut n = 0usize;
        if ffi::ghostty_grid_ref_graphemes(r, buf.as_mut_ptr(), buf.len(), &mut n) != ffi::GHOSTTY_SUCCESS {
            return String::new();
        }
        buf[..n].iter().filter_map(|&c| char::from_u32(c)).collect()
    }
}

fn cell_style(r: &ffi::GhosttyGridRef) -> ffi::GhosttyStyle {
    unsafe {
        let mut s: ffi::GhosttyStyle = zeroed();
        s.size = size_of::<ffi::GhosttyStyle>();
        ffi::ghostty_grid_ref_style(r, &mut s);
        s
    }
}

/// Encode a style as a single SGR sequence (starting from reset).
pub(crate) fn sgr(s: &ffi::GhosttyStyle) -> String {
    let mut p: Vec<String> = vec!["0".into()];
    if s.bold {
        p.push("1".into());
    }
    if s.faint {
        p.push("2".into());
    }
    if s.italic {
        p.push("3".into());
    }
    match s.underline {
        0 => {}
        1 => p.push("4".into()),
        n => p.push(format!("4:{n}")),
    }
    if s.blink {
        p.push("5".into());
    }
    if s.inverse {
        p.push("7".into());
    }
    if s.invisible {
        p.push("8".into());
    }
    if s.strikethrough {
        p.push("9".into());
    }
    if s.overline {
        p.push("53".into());
    }
    let color = |c: &ffi::GhosttyStyleColor, base: u32| -> Option<String> {
        unsafe {
            match c.tag {
                ffi::GHOSTTY_STYLE_COLOR_PALETTE => Some(format!("{base};5;{}", c.value.palette)),
                ffi::GHOSTTY_STYLE_COLOR_RGB => {
                    let r = c.value.rgb;
                    Some(format!("{base};2;{};{};{}", r.r, r.g, r.b))
                }
                _ => None,
            }
        }
    };
    p.extend(color(&s.fg_color, 38));
    p.extend(color(&s.bg_color, 48));
    p.extend(color(&s.underline_color, 58));
    format!("\x1b[{}m", p.join(";"))
}
