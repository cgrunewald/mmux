//! `mmux-vt`: a safe Rust wrapper over libghostty-vt (Ghostty, MIT).
//!
//! One [`Terminal`] per pane. The daemon uses it headless (feed PTY bytes,
//! answer queries via [`Terminal::take_replies`], produce attach snapshots
//! with [`Terminal::snapshot_vt`], journal with [`Terminal::snapshot_encode`]).
//! The client core uses the same type to render ([`Terminal::render`]) and to
//! encode input against the pane's live modes ([`Terminal::encode_key`] etc).
//!
//! Threading: a `Terminal` is `Send` but not `Sync`; use it from one task at a
//! time.

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    clippy::all
)]
pub mod ffi;
mod keys;
mod kitty;
mod snapshot;

pub use keys::Key;

use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("libghostty-vt {op} failed with code {code}")]
    Ghostty { op: &'static str, code: i32 },
    #[error("invalid snapshot: {0}")]
    Snapshot(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

fn check(op: &'static str, code: ffi::GhosttyResult) -> Result<()> {
    if code == ffi::GHOSTTY_SUCCESS {
        Ok(())
    } else {
        Err(Error::Ghostty { op, code })
    }
}

// ---------------------------------------------------------------------------
// Modes (the header defines these as macros over a static inline fn)
// ---------------------------------------------------------------------------

/// Pack a mode identifier the way `ghostty_mode_new` does.
pub const fn mode(value: u16, ansi: bool) -> u16 {
    (value & 0x7fff) | ((ansi as u16) << 15)
}

pub mod modes {
    use super::mode;
    pub const KAM: u16 = mode(2, true);
    pub const INSERT: u16 = mode(4, true);
    pub const SRM: u16 = mode(12, true);
    pub const LINEFEED: u16 = mode(20, true);
    pub const DECCKM: u16 = mode(1, false);
    pub const COLUMN_132: u16 = mode(3, false);
    pub const SLOW_SCROLL: u16 = mode(4, false);
    pub const REVERSE_COLORS: u16 = mode(5, false);
    pub const ORIGIN: u16 = mode(6, false);
    pub const WRAPAROUND: u16 = mode(7, false);
    pub const AUTOREPEAT: u16 = mode(8, false);
    pub const X10_MOUSE: u16 = mode(9, false);
    pub const CURSOR_BLINKING: u16 = mode(12, false);
    pub const CURSOR_VISIBLE: u16 = mode(25, false);
    pub const ENABLE_MODE_3: u16 = mode(40, false);
    pub const REVERSE_WRAP: u16 = mode(45, false);
    pub const ALT_SCREEN_LEGACY: u16 = mode(47, false);
    pub const KEYPAD_KEYS: u16 = mode(66, false);
    pub const BACKARROW_KEY: u16 = mode(67, false);
    pub const LEFT_RIGHT_MARGIN: u16 = mode(69, false);
    pub const NORMAL_MOUSE: u16 = mode(1000, false);
    pub const BUTTON_MOUSE: u16 = mode(1002, false);
    pub const ANY_MOUSE: u16 = mode(1003, false);
    pub const FOCUS_EVENT: u16 = mode(1004, false);
    pub const UTF8_MOUSE: u16 = mode(1005, false);
    pub const SGR_MOUSE: u16 = mode(1006, false);
    pub const ALT_SCROLL: u16 = mode(1007, false);
    pub const URXVT_MOUSE: u16 = mode(1015, false);
    pub const SGR_PIXELS_MOUSE: u16 = mode(1016, false);
    pub const NUMLOCK_KEYPAD: u16 = mode(1035, false);
    pub const ALT_ESC_PREFIX: u16 = mode(1036, false);
    pub const ALT_SENDS_ESC: u16 = mode(1039, false);
    pub const REVERSE_WRAP_EXT: u16 = mode(1045, false);
    pub const ALT_SCREEN: u16 = mode(1047, false);
    pub const SAVE_CURSOR: u16 = mode(1048, false);
    pub const ALT_SCREEN_SAVE: u16 = mode(1049, false);
    pub const BRACKETED_PASTE: u16 = mode(2004, false);
    pub const SYNC_OUTPUT: u16 = mode(2026, false);
    pub const GRAPHEME_CLUSTER: u16 = mode(2027, false);
    pub const COLOR_SCHEME_REPORT: u16 = mode(2031, false);
    pub const VISIBILITY_REPORT: u16 = mode(2033, false);
    pub const IN_BAND_RESIZE: u16 = mode(2048, false);
    pub const PASTE_EVENTS: u16 = mode(5522, false);
}

// ---------------------------------------------------------------------------
// Public value types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<ffi::GhosttyColorRgb> for Rgb {
    fn from(c: ffi::GhosttyColorRgb) -> Self {
        Rgb { r: c.r, g: c.g, b: c.b }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorStyle {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

impl CursorStyle {
    fn from_raw(v: i32) -> Self {
        match v {
            0 => CursorStyle::Bar,
            2 => CursorStyle::Underline,
            3 => CursorStyle::BlockHollow,
            _ => CursorStyle::Block,
        }
    }
}

/// Cursor state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// Column in the active area (0-based).
    pub x: u16,
    /// Row in the active area (0-based).
    pub y: u16,
    pub visible: bool,
    pub blinking: bool,
    pub style: CursorStyle,
    /// The next printed char soft-wraps first.
    pub pending_wrap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseTracking {
    None,
    X10,
    Normal,
    Button,
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseFormat {
    X10,
    Utf8,
    Sgr,
    Urxvt,
    SgrPixels,
}

/// Terminal modes relevant to attach, rendering, and input encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modes {
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub mouse_tracking: MouseTracking,
    pub mouse_format: MouseFormat,
    /// Current Kitty keyboard protocol flags (0 = legacy encoding).
    pub kitty_keyboard_flags: u8,
    pub cursor_visible: bool,
    pub focus_reporting: bool,
    pub cursor_keys_application: bool,
    pub keypad_application: bool,
    pub insert: bool,
    pub origin: bool,
    pub wraparound: bool,
    pub reverse_colors: bool,
    pub alt_scroll: bool,
    pub synchronized_output: bool,
    pub in_band_resize: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnderlineKind {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl UnderlineKind {
    fn from_raw(v: i32) -> Self {
        match v {
            1 => UnderlineKind::Single,
            2 => UnderlineKind::Double,
            3 => UnderlineKind::Curly,
            4 => UnderlineKind::Dotted,
            5 => UnderlineKind::Dashed,
            _ => UnderlineKind::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wide {
    Narrow,
    /// First half of a wide char; the next cell is a `SpacerTail`.
    Wide,
    /// Second half of a wide char. Don't draw.
    SpacerTail,
    /// Placeholder at end of a soft-wrapped line before a wide char. Don't draw.
    SpacerHead,
}

/// One rendered cell. Colors are resolved through the live palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    /// Full grapheme cluster (empty for blank cells and spacers).
    pub text: String,
    pub fg: Rgb,
    pub bg: Rgb,
    /// True when the cell has no explicit fg (uses the terminal default).
    pub fg_default: bool,
    /// True when the cell has no explicit bg (renderer may skip painting).
    pub bg_default: bool,
    pub underline_color: Option<Rgb>,
    pub bold: bool,
    pub faint: bool,
    pub italic: bool,
    pub underline: UnderlineKind,
    pub strikethrough: bool,
    pub overline: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub blink: bool,
    pub wide: Wide,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRow {
    /// Viewport row index.
    pub y: u16,
    pub cells: Vec<Cell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCursor {
    pub x: u16,
    pub y: u16,
    /// False when the cursor is hidden (DECTCEM) or outside the viewport.
    pub visible: bool,
    pub blinking: bool,
    pub style: CursorStyle,
    pub wide_tail: bool,
}

/// A render frame: only rows that changed since the last `render()`, unless
/// `full` is set (then every row is present).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub full: bool,
    /// Indices of rows included in `rows_data` (same order).
    pub dirty_rows: Vec<u16>,
    pub rows_data: Vec<FrameRow>,
    pub cursor: FrameCursor,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor_color: Option<Rgb>,
}

/// Which text to extract with [`Terminal::text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextRange {
    /// The active screen (what a fresh attach sees).
    Viewport,
    /// Up to `last_n` scrollback rows followed by the active screen.
    Scrollback { last_n: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyAction {
    Press,
    Repeat,
    Release,
}

/// Modifier bitmask (same layout as `GhosttyMods`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Mods(pub u16);

impl Mods {
    pub const NONE: Mods = Mods(0);
    pub const SHIFT: Mods = Mods(ffi::GHOSTTY_MODS_SHIFT as u16);
    pub const CTRL: Mods = Mods(ffi::GHOSTTY_MODS_CTRL as u16);
    pub const ALT: Mods = Mods(ffi::GHOSTTY_MODS_ALT as u16);
    pub const SUPER: Mods = Mods(ffi::GHOSTTY_MODS_SUPER as u16);
    pub const CAPS_LOCK: Mods = Mods(ffi::GHOSTTY_MODS_CAPS_LOCK as u16);
    pub const NUM_LOCK: Mods = Mods(ffi::GHOSTTY_MODS_NUM_LOCK as u16);
}

impl std::ops::BitOr for Mods {
    type Output = Mods;
    fn bitor(self, o: Mods) -> Mods {
        Mods(self.0 | o.0)
    }
}

/// A keyboard event from the UI.
///
/// `key` is the physical key (layout independent). The logical key is carried
/// by `unshifted_codepoint` (the character the key produces with no modifiers
/// in the current layout) plus `text` (the layout's text for this event,
/// without Ctrl/Meta transforms; never C0 controls).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub key: Key,
    pub action: KeyAction,
    pub mods: Mods,
    #[serde(default)]
    pub consumed_mods: Mods,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub unshifted_codepoint: Option<char>,
    #[serde(default)]
    pub composing: bool,
}

impl KeyEvent {
    pub fn press(key: Key) -> Self {
        KeyEvent {
            key,
            action: KeyAction::Press,
            mods: Mods::NONE,
            consumed_mods: Mods::NONE,
            text: None,
            unshifted_codepoint: None,
            composing: false,
        }
    }
    pub fn mods(mut self, m: Mods) -> Self {
        self.mods = m;
        self
    }
    pub fn text(mut self, t: &str) -> Self {
        self.text = Some(t.to_string());
        if let Some(c) = t.chars().next() {
            self.unshifted_codepoint.get_or_insert(c);
        }
        self
    }
    pub fn unshifted(mut self, c: char) -> Self {
        self.unshifted_codepoint = Some(c);
        self
    }
    pub fn action(mut self, a: KeyAction) -> Self {
        self.action = a;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Four,
    Five,
    Six,
    Seven,
    Eight,
    Nine,
    Ten,
    Eleven,
}

impl MouseButton {
    fn raw(self) -> ffi::GhosttyMouseButton {
        self as ffi::GhosttyMouseButton + 1
    }
}

/// A mouse event in surface pixels (origin top-left of the pane's grid).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MouseEvent {
    pub action: MouseAction,
    pub button: Option<MouseButton>,
    pub mods: Mods,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionAsAlt {
    False,
    True,
    Left,
    Right,
}

/// A Kitty graphics placement (enough to prove survival across snapshots;
/// pixel data access comes later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImagePlacement {
    pub image_id: u32,
    pub placement_id: u32,
    pub is_virtual: bool,
    pub z: i32,
    pub image_width: u32,
    pub image_height: u32,
    /// Viewport-relative grid position (may be negative when scrolled off).
    pub col: i32,
    pub row: i32,
    pub grid_cols: u32,
    pub grid_rows: u32,
    pub visible: bool,
}

// ---------------------------------------------------------------------------
// Callbacks (effects)
// ---------------------------------------------------------------------------

/// Heap-pinned state shared with libghostty-vt callbacks via userdata.
struct Effects {
    replies: Vec<u8>,
    bells: u32,
    title_changed: bool,
    pwd_changed: bool,
    cols: u16,
    rows: u16,
    cell_w: u32,
    cell_h: u32,
}

unsafe extern "C" fn cb_write_pty(
    _t: ffi::GhosttyTerminal,
    ud: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if ud.is_null() || data.is_null() {
        return;
    }
    let fx = &mut *(ud as *mut Effects);
    fx.replies.extend_from_slice(std::slice::from_raw_parts(data, len));
}

unsafe extern "C" fn cb_bell(_t: ffi::GhosttyTerminal, ud: *mut c_void) {
    if let Some(fx) = (ud as *mut Effects).as_mut() {
        fx.bells = fx.bells.saturating_add(1);
    }
}

unsafe extern "C" fn cb_title(_t: ffi::GhosttyTerminal, ud: *mut c_void) {
    if let Some(fx) = (ud as *mut Effects).as_mut() {
        fx.title_changed = true;
    }
}

unsafe extern "C" fn cb_pwd(_t: ffi::GhosttyTerminal, ud: *mut c_void) {
    if let Some(fx) = (ud as *mut Effects).as_mut() {
        fx.pwd_changed = true;
    }
}

static XTVERSION: &[u8] = b"mmux";

unsafe extern "C" fn cb_xtversion(_t: ffi::GhosttyTerminal, _ud: *mut c_void) -> ffi::GhosttyString {
    ffi::GhosttyString { ptr: XTVERSION.as_ptr(), len: XTVERSION.len() }
}

unsafe extern "C" fn cb_size(
    _t: ffi::GhosttyTerminal,
    ud: *mut c_void,
    out: *mut ffi::GhosttySizeReportSize,
) -> bool {
    let (Some(fx), Some(out)) = ((ud as *mut Effects).as_ref(), out.as_mut()) else {
        return false;
    };
    out.rows = fx.rows;
    out.columns = fx.cols;
    out.cell_width = fx.cell_w;
    out.cell_height = fx.cell_h;
    true
}

unsafe extern "C" fn cb_device_attributes(
    _t: ffi::GhosttyTerminal,
    _ud: *mut c_void,
    out: *mut ffi::GhosttyDeviceAttributes,
) -> bool {
    let Some(out) = out.as_mut() else { return false };
    // DA1: VT220-class with ANSI color (matches what xterm-ghostty advertises).
    out.primary.conformance_level = 62;
    out.primary.features[0] = 22;
    out.primary.num_features = 1;
    out.secondary.device_type = 1;
    out.secondary.firmware_version = 10;
    out.secondary.rom_cartridge = 0;
    out.tertiary.unit_id = 0;
    true
}

// ---------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------

const DEFAULT_CELL_W: u32 = 8;
const DEFAULT_CELL_H: u32 = 16;
const KITTY_STORAGE_LIMIT: u64 = 64 * 1024 * 1024;
const CONTINUATION_MAX: usize = 4 * 1024 * 1024;

/// A libghostty-vt terminal emulator instance.
pub struct Terminal {
    raw: ffi::GhosttyTerminal,
    fx: Box<Effects>,
    render: ffi::GhosttyRenderState,
    row_iter: ffi::GhosttyRenderStateRowIterator,
    row_cells: ffi::GhosttyRenderStateRowCells,
    key_enc: ffi::GhosttyKeyEncoder,
    mouse_enc: ffi::GhosttyMouseEncoder,
    scrollback_lines: usize,
    buttons_down: u16,
    option_as_alt: OptionAsAlt,
    force_full: bool,
}

// SAFETY: all handles are owned exclusively by this value and libghostty-vt
// has no thread affinity; the type is !Sync so access is serialized.
unsafe impl Send for Terminal {}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            ffi::ghostty_mouse_encoder_free(self.mouse_enc);
            ffi::ghostty_key_encoder_free(self.key_enc);
            ffi::ghostty_render_state_row_cells_free(self.row_cells);
            ffi::ghostty_render_state_row_iterator_free(self.row_iter);
            ffi::ghostty_render_state_free(self.render);
            ffi::ghostty_terminal_free(self.raw);
        }
    }
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("cols", &self.cols())
            .field("rows", &self.rows())
            .finish_non_exhaustive()
    }
}

impl Terminal {
    /// Create a terminal of `cols` x `rows` keeping about `scrollback_lines`
    /// lines of history (libghostty prunes at page granularity, so slightly
    /// more may be retained).
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Result<Self> {
        let mut raw: ffi::GhosttyTerminal = ptr::null_mut();
        check("terminal_new", unsafe {
            ffi::ghostty_terminal_new(ptr::null(), &mut raw, cols.max(1), rows.max(1))
        })?;
        Self::adopt(raw, scrollback_lines)
    }

    /// Wrap a raw terminal handle (fresh or decoded) and install our effects.
    fn adopt(raw: ffi::GhosttyTerminal, scrollback_lines: usize) -> Result<Self> {
        let mut t = Terminal {
            raw,
            fx: Box::new(Effects {
                replies: Vec::new(),
                bells: 0,
                title_changed: false,
                pwd_changed: false,
                cols: 0,
                rows: 0,
                cell_w: DEFAULT_CELL_W,
                cell_h: DEFAULT_CELL_H,
            }),
            render: ptr::null_mut(),
            row_iter: ptr::null_mut(),
            row_cells: ptr::null_mut(),
            key_enc: ptr::null_mut(),
            mouse_enc: ptr::null_mut(),
            scrollback_lines,
            buttons_down: 0,
            option_as_alt: OptionAsAlt::False,
            force_full: true,
        };
        unsafe {
            check("render_state_new", ffi::ghostty_render_state_new(ptr::null(), &mut t.render))?;
            check(
                "row_iterator_new",
                ffi::ghostty_render_state_row_iterator_new(ptr::null(), &mut t.row_iter),
            )?;
            check(
                "row_cells_new",
                ffi::ghostty_render_state_row_cells_new(ptr::null(), &mut t.row_cells),
            )?;
            check("key_encoder_new", ffi::ghostty_key_encoder_new(ptr::null(), &mut t.key_enc))?;
            check("mouse_encoder_new", ffi::ghostty_mouse_encoder_new(ptr::null(), &mut t.mouse_enc))?;

            t.fx.cols = t.cols();
            t.fx.rows = t.rows();
            let w: u32 = t.get(ffi::GHOSTTY_TERMINAL_DATA_WIDTH_PX).unwrap_or(0);
            let h: u32 = t.get(ffi::GHOSTTY_TERMINAL_DATA_HEIGHT_PX).unwrap_or(0);
            if w > 0 && h > 0 && t.fx.cols > 0 && t.fx.rows > 0 {
                t.fx.cell_w = w / t.fx.cols as u32;
                t.fx.cell_h = h / t.fx.rows as u32;
            }

            let ud: *mut Effects = &mut *t.fx;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_USERDATA, ud as *const c_void)?;
            let f: unsafe extern "C" fn(ffi::GhosttyTerminal, *mut c_void, *const u8, usize) = cb_write_pty;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_WRITE_PTY, f as *const c_void)?;
            let f: unsafe extern "C" fn(ffi::GhosttyTerminal, *mut c_void) = cb_bell;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_BELL, f as *const c_void)?;
            let f: unsafe extern "C" fn(ffi::GhosttyTerminal, *mut c_void) = cb_title;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, f as *const c_void)?;
            let f: unsafe extern "C" fn(ffi::GhosttyTerminal, *mut c_void) = cb_pwd;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_PWD_CHANGED, f as *const c_void)?;
            let f: unsafe extern "C" fn(ffi::GhosttyTerminal, *mut c_void) -> ffi::GhosttyString =
                cb_xtversion;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_XTVERSION, f as *const c_void)?;
            let f: unsafe extern "C" fn(
                ffi::GhosttyTerminal,
                *mut c_void,
                *mut ffi::GhosttySizeReportSize,
            ) -> bool = cb_size;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_SIZE, f as *const c_void)?;
            let f: unsafe extern "C" fn(
                ffi::GhosttyTerminal,
                *mut c_void,
                *mut ffi::GhosttyDeviceAttributes,
            ) -> bool = cb_device_attributes;
            t.set_ptr(ffi::GHOSTTY_TERMINAL_OPT_DEVICE_ATTRIBUTES, f as *const c_void)?;

            let lines: usize = scrollback_lines;
            t.set_val(ffi::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines)?;
            let limit: u64 = KITTY_STORAGE_LIMIT;
            t.set_val(ffi::GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &limit)?;
            let cont: usize = CONTINUATION_MAX;
            t.set_val(ffi::GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES, &cont)?;
        }
        Ok(t)
    }

    unsafe fn set_ptr(&mut self, opt: ffi::GhosttyTerminalOption, v: *const c_void) -> Result<()> {
        check("terminal_set", ffi::ghostty_terminal_set(self.raw, opt, v))
    }

    unsafe fn set_val<T>(&mut self, opt: ffi::GhosttyTerminalOption, v: &T) -> Result<()> {
        check("terminal_set", ffi::ghostty_terminal_set(self.raw, opt, v as *const T as *const c_void))
    }

    fn get<T: Copy>(&self, data: ffi::GhosttyTerminalData) -> Option<T> {
        get_raw(self.raw, data)
    }

    /// Raw handle, for advanced FFI use. Must not be freed.
    pub fn as_raw(&self) -> ffi::GhosttyTerminal {
        self.raw
    }

    // -- basic I/O ---------------------------------------------------------

    /// Feed PTY output bytes.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        unsafe { ffi::ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len()) }
    }

    /// Bytes the terminal wants written back to the PTY (DA, DSR/CPR, DECRQM,
    /// XTVERSION, size reports, ...). Drains the buffer.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.fx.replies)
    }

    /// Number of BELs since the last call. Drains the counter.
    pub fn take_bells(&mut self) -> u32 {
        std::mem::take(&mut self.fx.bells)
    }

    /// True if the title changed (OSC 0/2) since the last call.
    pub fn take_title_changed(&mut self) -> bool {
        std::mem::take(&mut self.fx.title_changed)
    }

    /// True if the pwd changed (OSC 7/9/1337) since the last call.
    pub fn take_pwd_changed(&mut self) -> bool {
        std::mem::take(&mut self.fx.pwd_changed)
    }

    /// Resize in cells, keeping the current cell pixel size.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let (w, h) = (self.fx.cell_w, self.fx.cell_h);
        self.resize_px(cols, rows, w, h)
    }

    /// Resize in cells and set the cell size in pixels (used by Kitty
    /// graphics, XTWINOPS size reports, and SGR-pixel mouse encoding).
    pub fn resize_px(&mut self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> Result<()> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        check("terminal_resize", unsafe {
            ffi::ghostty_terminal_resize(self.raw, cols, rows, cell_w, cell_h)
        })?;
        self.fx.cols = cols;
        self.fx.rows = rows;
        self.fx.cell_w = cell_w;
        self.fx.cell_h = cell_h;
        self.force_full = true;
        Ok(())
    }

    /// Full reset (RIS).
    pub fn reset(&mut self) {
        unsafe { ffi::ghostty_terminal_reset(self.raw) }
        self.force_full = true;
    }

    pub fn cols(&self) -> u16 {
        self.get(ffi::GHOSTTY_TERMINAL_DATA_COLS).unwrap_or(0)
    }

    pub fn rows(&self) -> u16 {
        self.get(ffi::GHOSTTY_TERMINAL_DATA_ROWS).unwrap_or(0)
    }

    /// Cell size in pixels as last set with [`Terminal::resize_px`].
    pub fn cell_size_px(&self) -> (u32, u32) {
        (self.fx.cell_w, self.fx.cell_h)
    }

    /// Rows of scrollback on the active screen.
    pub fn scrollback_rows(&self) -> usize {
        self.get(ffi::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS).unwrap_or(0)
    }

    /// Configured scrollback line cap.
    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_lines
    }

    /// Window title (OSC 0/2), if any.
    pub fn title(&self) -> Option<String> {
        self.get_string(ffi::GHOSTTY_TERMINAL_DATA_TITLE)
    }

    /// Working directory as reported by the shell (OSC 7 raw URI, or a path
    /// for OSC 9/1337), if any.
    pub fn pwd(&self) -> Option<String> {
        self.get_string(ffi::GHOSTTY_TERMINAL_DATA_PWD)
    }

    fn get_string(&self, data: ffi::GhosttyTerminalData) -> Option<String> {
        let s: ffi::GhosttyString = self.get(data)?;
        if s.ptr.is_null() || s.len == 0 {
            return None;
        }
        let b = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
        Some(String::from_utf8_lossy(b).into_owned())
    }

    /// Current value of a mode (see [`modes`]).
    pub fn mode(&self, m: u16) -> bool {
        mode_get(self.raw, m)
    }

    /// Set a mode's current value directly (no VT round trip).
    pub fn set_mode(&mut self, m: u16, value: bool) -> Result<()> {
        let cfg = ffi::GhosttyTerminalModeConfig { mode: m, value };
        unsafe { self.set_val(ffi::GHOSTTY_TERMINAL_OPT_MODE, &cfg) }
    }

    pub fn is_alt_screen(&self) -> bool {
        self.get::<ffi::GhosttyTerminalScreen>(ffi::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN)
            == Some(ffi::GHOSTTY_TERMINAL_SCREEN_ALTERNATE)
    }

    pub fn modes(&self) -> Modes {
        let m = |x| mode_get(self.raw, x);
        let mouse_tracking = if m(modes::ANY_MOUSE) {
            MouseTracking::Any
        } else if m(modes::BUTTON_MOUSE) {
            MouseTracking::Button
        } else if m(modes::NORMAL_MOUSE) {
            MouseTracking::Normal
        } else if m(modes::X10_MOUSE) {
            MouseTracking::X10
        } else {
            MouseTracking::None
        };
        let mouse_format = if m(modes::SGR_PIXELS_MOUSE) {
            MouseFormat::SgrPixels
        } else if m(modes::SGR_MOUSE) {
            MouseFormat::Sgr
        } else if m(modes::URXVT_MOUSE) {
            MouseFormat::Urxvt
        } else if m(modes::UTF8_MOUSE) {
            MouseFormat::Utf8
        } else {
            MouseFormat::X10
        };
        Modes {
            alt_screen: self.is_alt_screen(),
            bracketed_paste: m(modes::BRACKETED_PASTE),
            mouse_tracking,
            mouse_format,
            kitty_keyboard_flags: self.get(ffi::GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS).unwrap_or(0),
            cursor_visible: m(modes::CURSOR_VISIBLE),
            focus_reporting: m(modes::FOCUS_EVENT),
            cursor_keys_application: m(modes::DECCKM),
            keypad_application: m(modes::KEYPAD_KEYS),
            insert: m(modes::INSERT),
            origin: m(modes::ORIGIN),
            wraparound: m(modes::WRAPAROUND),
            reverse_colors: m(modes::REVERSE_COLORS),
            alt_scroll: m(modes::ALT_SCROLL),
            synchronized_output: m(modes::SYNC_OUTPUT),
            in_band_resize: m(modes::IN_BAND_RESIZE),
        }
    }

    /// Cursor position/visibility/shape for the active screen.
    pub fn cursor(&self) -> Cursor {
        let rc = self.render_cursor_state();
        Cursor {
            x: self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_X).unwrap_or(0),
            y: self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_Y).unwrap_or(0),
            visible: self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE).unwrap_or(true),
            blinking: rc.blinking,
            style: CursorStyle::from_raw(rc.visual_style),
            pending_wrap: self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_PENDING_WRAP).unwrap_or(false),
        }
    }

    /// Update the (shared) render state and read its cursor block. Updating
    /// only accumulates dirtiness, so this never hides changes from render().
    fn render_cursor_state(&self) -> ffi::GhosttyRenderStateCursor {
        unsafe {
            ffi::ghostty_render_state_update(self.render, self.raw);
            let mut c: ffi::GhosttyRenderStateCursor = zeroed();
            c.size = size_of::<ffi::GhosttyRenderStateCursor>();
            ffi::ghostty_render_state_get(
                self.render,
                ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR,
                &mut c as *mut _ as *mut c_void,
            );
            c
        }
    }

    // -- text --------------------------------------------------------------

    /// Plain text of the active screen or scrollback + screen. Rows are
    /// separated by `\n` (soft wraps kept as row breaks), trailing whitespace
    /// trimmed, trailing blank rows dropped.
    pub fn text(&self, range: TextRange) -> String {
        let (cols, rows) = (self.cols(), self.rows());
        let start_y = match range {
            TextRange::Viewport => None,
            TextRange::Scrollback { last_n } => {
                let sb = self.scrollback_rows();
                Some((sb - last_n.min(sb)) as u32)
            }
        };
        let start = match start_y {
            Some(y) => grid_ref(self.raw, ffi::GHOSTTY_POINT_TAG_SCREEN, 0, y),
            None => grid_ref(self.raw, ffi::GHOSTTY_POINT_TAG_ACTIVE, 0, 0),
        };
        let end = grid_ref(
            self.raw,
            ffi::GHOSTTY_POINT_TAG_ACTIVE,
            cols.saturating_sub(1),
            rows.saturating_sub(1) as u32,
        );
        let (Some(start), Some(end)) = (start, end) else {
            return String::new();
        };
        let sel = selection(start, end);
        let mut opts: ffi::GhosttyTerminalSelectionFormatOptions = unsafe { zeroed() };
        opts.size = size_of::<ffi::GhosttyTerminalSelectionFormatOptions>();
        opts.emit = ffi::GHOSTTY_FORMATTER_FORMAT_PLAIN;
        opts.unwrap = false;
        opts.trim = true;
        opts.selection = &sel;
        let mut p: *mut u8 = ptr::null_mut();
        let mut n = 0usize;
        let rc = unsafe {
            ffi::ghostty_terminal_selection_format_alloc(self.raw, ptr::null(), opts, &mut p, &mut n)
        };
        if rc != ffi::GHOSTTY_SUCCESS {
            return String::new();
        }
        let s = take_alloc(p, n);
        let mut s = String::from_utf8_lossy(&s).into_owned();
        while s.ends_with('\n') || s.ends_with(' ') {
            s.pop();
        }
        s
    }

    /// OSC 8 hyperlink URI of the cell at (`col`, `row`) of the active screen
    /// (same coordinates as [`TextRange::Viewport`] text), if any (R-OPEN ⌘-click).
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        if col >= self.cols() || row >= self.rows() {
            return None;
        }
        let r = grid_ref(self.raw, ffi::GHOSTTY_POINT_TAG_ACTIVE, col, row as u32)?;
        let uri = snapshot::hyperlink(&r);
        (!uri.is_empty()).then(|| String::from_utf8_lossy(&uri).into_owned())
    }

    // -- rendering -----------------------------------------------------------

    /// Produce a frame with the rows that changed since the last call
    /// (all rows on the first call, after resize/reset, or on a full redraw).
    pub fn render(&mut self) -> Frame {
        self.render_inner(false)
    }

    /// Produce a frame containing every row regardless of dirtiness.
    pub fn render_full(&mut self) -> Frame {
        self.render_inner(true)
    }

    fn render_inner(&mut self, force: bool) -> Frame {
        unsafe {
            let rs = self.render;
            ffi::ghostty_render_state_update(rs, self.raw);
            // Always consume the pending flag: a forced render satisfies it too.
            let pending = std::mem::take(&mut self.force_full);
            if force || pending {
                let full: ffi::GhosttyRenderStateDirty = ffi::GHOSTTY_RENDER_STATE_DIRTY_FULL;
                ffi::ghostty_render_state_set(
                    rs,
                    ffi::GHOSTTY_RENDER_STATE_OPTION_DIRTY,
                    &full as *const _ as *const c_void,
                );
            }
            let dirty: ffi::GhosttyRenderStateDirty = rs_get(rs, ffi::GHOSTTY_RENDER_STATE_DATA_DIRTY);
            let mut colors: ffi::GhosttyRenderStateColors = zeroed();
            colors.size = size_of::<ffi::GhosttyRenderStateColors>();
            ffi::ghostty_render_state_get(
                rs,
                ffi::GHOSTTY_RENDER_STATE_DATA_COLORS,
                &mut colors as *mut _ as *mut c_void,
            );
            let default_fg = Rgb::from(colors.foreground);
            let default_bg = Rgb::from(colors.background);
            let cols: u16 = rs_get(rs, ffi::GHOSTTY_RENDER_STATE_DATA_COLS);
            let rows: u16 = rs_get(rs, ffi::GHOSTTY_RENDER_STATE_DATA_ROWS);

            let mut c: ffi::GhosttyRenderStateCursor = zeroed();
            c.size = size_of::<ffi::GhosttyRenderStateCursor>();
            ffi::ghostty_render_state_get(rs, ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR, &mut c as *mut _ as *mut c_void);
            let cursor = FrameCursor {
                x: if c.viewport_has_value { c.viewport_x } else { 0 },
                y: if c.viewport_has_value { c.viewport_y } else { 0 },
                visible: c.visible && c.viewport_has_value,
                blinking: c.blinking,
                style: CursorStyle::from_raw(c.visual_style),
                wide_tail: c.viewport_has_value && c.wide_tail,
            };

            let mut iter = self.row_iter;
            ffi::ghostty_render_state_get(
                rs,
                ffi::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                &mut iter as *mut _ as *mut c_void,
            );
            let mut dirty_rows = Vec::new();
            let mut rows_data = Vec::new();
            let mut y: u16 = 0;
            let mut buf: Vec<u8> = vec![0; 64];
            while ffi::ghostty_render_state_row_iterator_next_dirty(iter, &mut y) {
                let mut cells_h = self.row_cells;
                ffi::ghostty_render_state_row_get(
                    iter,
                    ffi::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    &mut cells_h as *mut _ as *mut c_void,
                );
                let mut cells = Vec::with_capacity(cols as usize);
                while ffi::ghostty_render_state_row_cells_next(cells_h) {
                    cells.push(read_render_cell(cells_h, &colors, default_fg, default_bg, &mut buf));
                }
                dirty_rows.push(y);
                rows_data.push(FrameRow { y, cells });
            }
            ffi::ghostty_render_state_clean(rs);
            Frame {
                cols,
                rows,
                full: dirty == ffi::GHOSTTY_RENDER_STATE_DIRTY_FULL,
                dirty_rows,
                rows_data,
                cursor,
                default_fg,
                default_bg,
                cursor_color: colors.cursor_has_value.then(|| Rgb::from(colors.cursor)),
            }
        }
    }

    // -- encoders ------------------------------------------------------------

    /// macOS option-as-alt behaviour used by [`Terminal::encode_key`].
    pub fn set_option_as_alt(&mut self, v: OptionAsAlt) {
        self.option_as_alt = v;
    }

    /// Encode a key event for the PTY using the terminal's current modes
    /// (cursor-key/keypad application, Kitty flags, modifyOtherKeys, ...).
    pub fn encode_key(&mut self, ev: &KeyEvent) -> Vec<u8> {
        unsafe {
            let enc = self.key_enc;
            ffi::ghostty_key_encoder_setopt_from_terminal(enc, self.raw);
            let oaa: ffi::GhosttyOptionAsAlt = match self.option_as_alt {
                OptionAsAlt::False => ffi::GHOSTTY_OPTION_AS_ALT_FALSE,
                OptionAsAlt::True => ffi::GHOSTTY_OPTION_AS_ALT_TRUE,
                OptionAsAlt::Left => ffi::GHOSTTY_OPTION_AS_ALT_LEFT,
                OptionAsAlt::Right => ffi::GHOSTTY_OPTION_AS_ALT_RIGHT,
            };
            ffi::ghostty_key_encoder_setopt(
                enc,
                ffi::GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                &oaa as *const _ as *const c_void,
            );
            let mut e: ffi::GhosttyKeyEvent = ptr::null_mut();
            if ffi::ghostty_key_event_new(ptr::null(), &mut e) != ffi::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            ffi::ghostty_key_event_set_action(
                e,
                match ev.action {
                    KeyAction::Press => ffi::GHOSTTY_KEY_ACTION_PRESS,
                    KeyAction::Repeat => ffi::GHOSTTY_KEY_ACTION_REPEAT,
                    KeyAction::Release => ffi::GHOSTTY_KEY_ACTION_RELEASE,
                },
            );
            ffi::ghostty_key_event_set_key(e, ev.key.raw());
            ffi::ghostty_key_event_set_mods(e, ev.mods.0);
            ffi::ghostty_key_event_set_consumed_mods(e, ev.consumed_mods.0);
            ffi::ghostty_key_event_set_composing(e, ev.composing);
            // Text must outlive encode(); C0 controls are not allowed.
            let text: Option<&str> = ev
                .text
                .as_deref()
                .filter(|t| !t.is_empty() && !t.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f));
            match text {
                Some(t) => ffi::ghostty_key_event_set_utf8(e, t.as_ptr() as *const _, t.len()),
                None => ffi::ghostty_key_event_set_utf8(e, ptr::null(), 0),
            }
            if let Some(c) = ev.unshifted_codepoint {
                ffi::ghostty_key_event_set_unshifted_codepoint(e, c as u32);
            }
            let out = encode_into(|buf, cap, len| ffi::ghostty_key_encoder_encode(enc, e, buf, cap, len));
            ffi::ghostty_key_event_free(e);
            out
        }
    }

    /// Encode a mouse event using the terminal's tracking mode and format.
    /// Returns empty when the program hasn't enabled mouse reporting.
    pub fn encode_mouse(&mut self, ev: &MouseEvent) -> Vec<u8> {
        if let Some(b) = ev.button {
            let bit = 1u16 << (b as u16);
            match ev.action {
                MouseAction::Press => self.buttons_down |= bit,
                MouseAction::Release => self.buttons_down &= !bit,
                MouseAction::Motion => {}
            }
        }
        unsafe {
            let enc = self.mouse_enc;
            ffi::ghostty_mouse_encoder_setopt_from_terminal(enc, self.raw);
            let (cols, rows) = (self.cols() as u32, self.rows() as u32);
            let size = ffi::GhosttyMouseEncoderSize {
                size: size_of::<ffi::GhosttyMouseEncoderSize>(),
                screen_width: cols * self.fx.cell_w,
                screen_height: rows * self.fx.cell_h,
                cell_width: self.fx.cell_w.max(1),
                cell_height: self.fx.cell_h.max(1),
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            };
            ffi::ghostty_mouse_encoder_setopt(enc, ffi::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size as *const _ as *const c_void);
            let any = self.buttons_down != 0;
            ffi::ghostty_mouse_encoder_setopt(
                enc,
                ffi::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
                &any as *const _ as *const c_void,
            );
            let track = true;
            ffi::ghostty_mouse_encoder_setopt(
                enc,
                ffi::GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
                &track as *const _ as *const c_void,
            );
            let mut e: ffi::GhosttyMouseEvent = ptr::null_mut();
            if ffi::ghostty_mouse_event_new(ptr::null(), &mut e) != ffi::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            ffi::ghostty_mouse_event_set_action(
                e,
                match ev.action {
                    MouseAction::Press => ffi::GHOSTTY_MOUSE_ACTION_PRESS,
                    MouseAction::Release => ffi::GHOSTTY_MOUSE_ACTION_RELEASE,
                    MouseAction::Motion => ffi::GHOSTTY_MOUSE_ACTION_MOTION,
                },
            );
            match ev.button {
                Some(b) => ffi::ghostty_mouse_event_set_button(e, b.raw()),
                None => ffi::ghostty_mouse_event_clear_button(e),
            }
            ffi::ghostty_mouse_event_set_mods(e, ev.mods.0);
            ffi::ghostty_mouse_event_set_position(e, ffi::GhosttyMousePosition { x: ev.x, y: ev.y });
            let out = encode_into(|buf, cap, len| ffi::ghostty_mouse_encoder_encode(enc, e, buf, cap, len));
            ffi::ghostty_mouse_event_free(e);
            out
        }
    }

    /// Pixel position of the center of cell (`col`, `row`), for building
    /// [`MouseEvent`]s from grid coordinates.
    pub fn cell_center_px(&self, col: u16, row: u16) -> (f32, f32) {
        let (w, h) = (self.fx.cell_w as f32, self.fx.cell_h as f32);
        (col as f32 * w + w / 2.0, row as f32 * h + h / 2.0)
    }

    /// Encode pasted text: unsafe control bytes become spaces; wrapped in
    /// bracketed-paste markers when mode 2004 is on, else `\n` -> `\r`.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        let bracketed = self.mode(modes::BRACKETED_PASTE);
        let mut need = 0usize;
        let mut data = text.as_bytes().to_vec();
        unsafe {
            let rc = ffi::ghostty_paste_encode(
                data.as_mut_ptr() as *mut _,
                data.len(),
                bracketed,
                ptr::null_mut(),
                0,
                &mut need,
            );
            if rc != ffi::GHOSTTY_OUT_OF_SPACE && rc != ffi::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            let mut data = text.as_bytes().to_vec();
            let mut out = vec![0u8; need];
            let mut written = 0usize;
            let rc = ffi::ghostty_paste_encode(
                data.as_mut_ptr() as *mut _,
                data.len(),
                bracketed,
                out.as_mut_ptr() as *mut _,
                out.len(),
                &mut written,
            );
            if rc != ffi::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            out.truncate(written);
            out
        }
    }

    /// Encode a focus change (CSI I / CSI O). Empty unless mode 1004 is on.
    pub fn encode_focus(&self, focused: bool) -> Vec<u8> {
        if !self.mode(modes::FOCUS_EVENT) {
            return Vec::new();
        }
        let ev = if focused { ffi::GHOSTTY_FOCUS_GAINED } else { ffi::GHOSTTY_FOCUS_LOST };
        encode_into(|buf, cap, len| unsafe { ffi::ghostty_focus_encode(ev, buf, cap, len) })
    }

    // -- kitty graphics ------------------------------------------------------

    /// Kitty graphics placements on the active screen.
    pub fn images(&self) -> Vec<ImagePlacement> {
        let mut out = Vec::new();
        unsafe {
            let Some(g) = self.get::<ffi::GhosttyKittyGraphics>(ffi::GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS) else {
                return out;
            };
            if g.is_null() {
                return out;
            }
            let mut it: ffi::GhosttyKittyGraphicsPlacementIterator = ptr::null_mut();
            if ffi::ghostty_kitty_graphics_placement_iterator_new(ptr::null(), &mut it) != ffi::GHOSTTY_SUCCESS {
                return out;
            }
            if ffi::ghostty_kitty_graphics_get(
                g,
                ffi::GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR,
                &mut it as *mut _ as *mut c_void,
            ) == ffi::GHOSTTY_SUCCESS
            {
                while ffi::ghostty_kitty_graphics_placement_next(it) {
                    let pget = |d| {
                        let mut v: u32 = 0;
                        ffi::ghostty_kitty_graphics_placement_get(it, d, &mut v as *mut _ as *mut c_void);
                        v
                    };
                    let image_id = pget(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IMAGE_ID);
                    let placement_id = pget(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_PLACEMENT_ID);
                    let mut is_virtual = false;
                    ffi::ghostty_kitty_graphics_placement_get(
                        it,
                        ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IS_VIRTUAL,
                        &mut is_virtual as *mut _ as *mut c_void,
                    );
                    let mut z: i32 = 0;
                    ffi::ghostty_kitty_graphics_placement_get(
                        it,
                        ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Z,
                        &mut z as *mut _ as *mut c_void,
                    );
                    let img = ffi::ghostty_kitty_graphics_image(g, image_id);
                    let iget = |d| {
                        let mut v: u32 = 0;
                        if !img.is_null() {
                            ffi::ghostty_kitty_graphics_image_get(img, d, &mut v as *mut _ as *mut c_void);
                        }
                        v
                    };
                    let mut info: ffi::GhosttyKittyGraphicsPlacementRenderInfo = zeroed();
                    info.size = size_of::<ffi::GhosttyKittyGraphicsPlacementRenderInfo>();
                    if !img.is_null() {
                        ffi::ghostty_kitty_graphics_placement_render_info(it, img, self.raw, &mut info);
                    }
                    out.push(ImagePlacement {
                        image_id,
                        placement_id,
                        is_virtual,
                        z,
                        image_width: iget(ffi::GHOSTTY_KITTY_IMAGE_DATA_WIDTH),
                        image_height: iget(ffi::GHOSTTY_KITTY_IMAGE_DATA_HEIGHT),
                        col: info.viewport_col,
                        row: info.viewport_row,
                        grid_cols: info.grid_cols,
                        grid_rows: info.grid_rows,
                        visible: info.viewport_visible,
                    });
                }
            }
            ffi::ghostty_kitty_graphics_placement_iterator_free(it);
        }
        out.sort_by_key(|p| (p.image_id, p.placement_id));
        out
    }

    // -- binary snapshot -----------------------------------------------------

    /// Complete binary snapshot (libghostty-vt snapshot format v1 plus a small
    /// mmux header) for journaling. Restores everything, including Kitty
    /// images and unfinished escape sequences.
    pub fn snapshot_encode(&self) -> Result<Vec<u8>> {
        let mut p: *mut u8 = ptr::null_mut();
        let mut n = 0usize;
        check("snapshot_encode", unsafe {
            ffi::ghostty_snapshot_encode_alloc(self.raw, ptr::null(), &mut p, &mut n)
        })?;
        let body = take_alloc(p, n);
        // Ghostty's format does not carry Kitty image payloads; append VT
        // epilogues that re-create them (see kitty.rs): one for the active
        // screen and, while the alt screen is up, one for the primary screen.
        let c = self.cursor();
        let epi = kitty::replay(self.raw, (c.x, c.y));
        let prim = if self.is_alt_screen() {
            // Kitty storage is per screen and only the active one is exposed:
            // briefly switch to the primary screen (mode 47 neither clears nor
            // saves anything), read it, switch back and restore mode flags.
            let flags = [modes::ALT_SCREEN_LEGACY, modes::ALT_SCREEN, modes::ALT_SCREEN_SAVE].map(|m| (m, self.mode(m)));
            let write = |b: &[u8]| unsafe { ffi::ghostty_terminal_vt_write(self.raw, b.as_ptr(), b.len()) };
            write(b"\x1b[?47l");
            let px: u16 = self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_X).unwrap_or(0);
            let py: u16 = self.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_Y).unwrap_or(0);
            let prim = kitty::replay(self.raw, (px, py));
            write(b"\x1b[?47h");
            for (m, v) in flags {
                let cfg = ffi::GhosttyTerminalModeConfig { mode: m, value: v };
                unsafe { ffi::ghostty_terminal_set(self.raw, ffi::GHOSTTY_TERMINAL_OPT_MODE, &cfg as *const _ as *const c_void) };
            }
            prim
        } else {
            Vec::new()
        };
        let mut out = Vec::with_capacity(body.len() + epi.len() + prim.len() + 32);
        out.extend_from_slice(SNAP_MAGIC);
        out.extend_from_slice(&(self.scrollback_lines as u64).to_le_bytes());
        out.extend_from_slice(&self.fx.cell_w.to_le_bytes());
        out.extend_from_slice(&self.fx.cell_h.to_le_bytes());
        out.extend_from_slice(&(epi.len() as u32).to_le_bytes());
        out.extend_from_slice(&(prim.len() as u32).to_le_bytes());
        out.extend_from_slice(&epi);
        out.extend_from_slice(&prim);
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Restore a terminal from [`Terminal::snapshot_encode`] output.
    pub fn snapshot_decode(bytes: &[u8]) -> Result<Terminal> {
        let o = SNAP_MAGIC.len();
        if bytes.len() < o + 24 || &bytes[..o] != SNAP_MAGIC {
            return Err(Error::Snapshot("missing mmux-vt header"));
        }
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let sb = u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()) as usize;
        let (cw, ch) = (u32_at(o + 8), u32_at(o + 12));
        let (epi_len, prim_len) = (u32_at(o + 16) as usize, u32_at(o + 20) as usize);
        let epi_at = o + 24;
        let prim_at = epi_at + epi_len;
        let body_at = prim_at + prim_len;
        if bytes.len() < body_at {
            return Err(Error::Snapshot("truncated"));
        }
        let (epi, prim) = (&bytes[epi_at..prim_at], &bytes[prim_at..body_at]);
        let raw = decode_raw(&bytes[body_at..])?;
        let mut t = Terminal::adopt(raw, sb)?;
        t.fx.cell_w = cw;
        t.fx.cell_h = ch;
        if !prim.is_empty() {
            // Visit the primary screen without clearing either screen (mode 47
            // switches only), then restore the screen-mode flags verbatim.
            let flags: Vec<(u16, bool)> = [modes::ALT_SCREEN_LEGACY, modes::ALT_SCREEN, modes::ALT_SCREEN_SAVE]
                .iter()
                .map(|&m| (m, t.mode(m)))
                .collect();
            t.feed(b"\x1b[?47l");
            t.replay_epilogue(prim)?;
            t.feed(b"\x1b[?47h");
            for (m, v) in flags {
                t.set_mode(m, v)?;
            }
        }
        if !epi.is_empty() {
            t.replay_epilogue(epi)?;
        }
        t.take_replies();
        Ok(t)
    }

    /// Feed a Kitty epilogue with absolute positioning, then restore the
    /// cursor exactly (including pending wrap) and the modes bypassed.
    fn replay_epilogue(&mut self, epi: &[u8]) -> Result<()> {
        let fix = snapshot::pending_wrap_fixup(self, snapshot::abs_cup);
        let (origin, insert) = (self.mode(modes::ORIGIN), self.mode(modes::INSERT));
        self.set_mode(modes::ORIGIN, false)?;
        self.set_mode(modes::INSERT, false)?;
        self.feed(epi);
        self.feed(&fix);
        self.set_mode(modes::ORIGIN, origin)?;
        self.set_mode(modes::INSERT, insert)?;
        Ok(())
    }

    /// Deep copy via the binary snapshot codec.
    pub fn try_clone(&self) -> Result<Terminal> {
        Terminal::snapshot_decode(&self.snapshot_encode()?)
    }

    // -- VT snapshot -----------------------------------------------------------

    /// Attach snapshot as a VT byte stream. Feeding it to a fresh terminal of
    /// the same size reproduces the visible screen, cursor, SGR state, modes,
    /// title/pwd, palette overrides, alternate screen and (if `scrollback`)
    /// the scrollback up to the terminal's scrollback cap.
    pub fn snapshot_vt(&self, scrollback: bool) -> Vec<u8> {
        let cap = if scrollback { self.scrollback_lines } else { 0 };
        snapshot::snapshot_vt(self, cap)
    }

    /// Like [`Terminal::snapshot_vt`] with an explicit scrollback line cap.
    pub fn snapshot_vt_capped(&self, scrollback_lines: usize) -> Vec<u8> {
        snapshot::snapshot_vt(self, scrollback_lines)
    }
}

const SNAP_MAGIC: &[u8] = b"MMUXVT01";

fn decode_raw(body: &[u8]) -> Result<ffi::GhosttyTerminal> {
    unsafe {
        let mut dec: ffi::GhosttySnapshotDecoder = ptr::null_mut();
        check(
            "snapshot_decoder_new",
            ffi::ghostty_snapshot_decoder_new_buf(ptr::null(), &mut dec, body.as_ptr(), body.len()),
        )?;
        let mut raw: ffi::GhosttyTerminal = ptr::null_mut();
        let rc = ffi::ghostty_snapshot_decoder_decode(dec, &mut raw);
        ffi::ghostty_snapshot_decoder_free(dec);
        check("snapshot_decode", rc)?;
        Ok(raw)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn get_raw<T: Copy>(raw: ffi::GhosttyTerminal, data: ffi::GhosttyTerminalData) -> Option<T> {
    unsafe {
        let mut v: T = zeroed();
        let rc = ffi::ghostty_terminal_get(raw, data, &mut v as *mut T as *mut c_void);
        (rc == ffi::GHOSTTY_SUCCESS).then_some(v)
    }
}

pub(crate) fn mode_get(raw: ffi::GhosttyTerminal, m: u16) -> bool {
    let mut cfg = ffi::GhosttyTerminalModeConfig { mode: m, value: false };
    unsafe {
        ffi::ghostty_terminal_get(raw, ffi::GHOSTTY_TERMINAL_DATA_MODE, &mut cfg as *mut _ as *mut c_void);
    }
    cfg.value
}

unsafe fn rs_get<T: Copy>(rs: ffi::GhosttyRenderState, data: ffi::GhosttyRenderStateData) -> T {
    let mut v: T = zeroed();
    ffi::ghostty_render_state_get(rs, data, &mut v as *mut T as *mut c_void);
    v
}

pub(crate) fn grid_ref(raw: ffi::GhosttyTerminal, tag: ffi::GhosttyPointTag, x: u16, y: u32) -> Option<ffi::GhosttyGridRef> {
    unsafe {
        let mut p: ffi::GhosttyPoint = zeroed();
        p.tag = tag;
        p.value.coordinate = ffi::GhosttyPointCoordinate { x, y };
        let mut r: ffi::GhosttyGridRef = zeroed();
        r.size = size_of::<ffi::GhosttyGridRef>();
        (ffi::ghostty_terminal_grid_ref(raw, p, &mut r) == ffi::GHOSTTY_SUCCESS).then_some(r)
    }
}

pub(crate) fn selection(start: ffi::GhosttyGridRef, end: ffi::GhosttyGridRef) -> ffi::GhosttySelection {
    ffi::GhosttySelection { size: size_of::<ffi::GhosttySelection>(), start, end, rectangle: false }
}

/// Copy and free a buffer returned by an `*_alloc` API.
pub(crate) fn take_alloc(p: *mut u8, n: usize) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    unsafe {
        let v = std::slice::from_raw_parts(p, n).to_vec();
        ffi::ghostty_free(ptr::null(), p, n);
        v
    }
}

/// Run an encoder that follows the (buf, cap, out_len) + OUT_OF_SPACE protocol.
fn encode_into(mut f: impl FnMut(*mut std::ffi::c_char, usize, *mut usize) -> ffi::GhosttyResult) -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    let mut len = 0usize;
    let mut rc = f(buf.as_mut_ptr() as *mut _, buf.len(), &mut len);
    if rc == ffi::GHOSTTY_OUT_OF_SPACE {
        buf.resize(len, 0);
        rc = f(buf.as_mut_ptr() as *mut _, buf.len(), &mut len);
    }
    if rc != ffi::GHOSTTY_SUCCESS {
        return Vec::new();
    }
    buf.truncate(len);
    buf
}

unsafe fn read_render_cell(
    cells: ffi::GhosttyRenderStateRowCells,
    _colors: &ffi::GhosttyRenderStateColors,
    default_fg: Rgb,
    default_bg: Rgb,
    buf: &mut Vec<u8>,
) -> Cell {
    let mut raw: ffi::GhosttyCell = 0;
    ffi::ghostty_render_state_row_cells_get(
        cells,
        ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
        &mut raw as *mut _ as *mut c_void,
    );
    let mut wide: ffi::GhosttyCellWide = 0;
    ffi::ghostty_cell_get(raw, ffi::GHOSTTY_CELL_DATA_WIDE, &mut wide as *mut _ as *mut c_void);

    let mut gb = ffi::GhosttyBuffer { ptr: buf.as_mut_ptr(), cap: buf.len(), len: 0 };
    let mut rc = ffi::ghostty_render_state_row_cells_get(
        cells,
        ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
        &mut gb as *mut _ as *mut c_void,
    );
    if rc == ffi::GHOSTTY_OUT_OF_SPACE {
        buf.resize(gb.len, 0);
        gb = ffi::GhosttyBuffer { ptr: buf.as_mut_ptr(), cap: buf.len(), len: 0 };
        rc = ffi::ghostty_render_state_row_cells_get(
            cells,
            ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
            &mut gb as *mut _ as *mut c_void,
        );
    }
    let text = if rc == ffi::GHOSTTY_SUCCESS && gb.len > 0 {
        String::from_utf8_lossy(&buf[..gb.len]).into_owned()
    } else {
        String::new()
    };

    let mut style: ffi::GhosttyStyle = zeroed();
    style.size = size_of::<ffi::GhosttyStyle>();
    ffi::ghostty_render_state_row_cells_get(
        cells,
        ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
        &mut style as *mut _ as *mut c_void,
    );
    let mut fg: ffi::GhosttyColorRgb = zeroed();
    let fg_ok = ffi::ghostty_render_state_row_cells_get(
        cells,
        ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
        &mut fg as *mut _ as *mut c_void,
    ) == ffi::GHOSTTY_SUCCESS;
    let mut bg: ffi::GhosttyColorRgb = zeroed();
    let bg_ok = ffi::ghostty_render_state_row_cells_get(
        cells,
        ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
        &mut bg as *mut _ as *mut c_void,
    ) == ffi::GHOSTTY_SUCCESS;
    let underline_color = match style.underline_color.tag {
        ffi::GHOSTTY_STYLE_COLOR_RGB => Some(Rgb::from(style.underline_color.value.rgb)),
        ffi::GHOSTTY_STYLE_COLOR_PALETTE => {
            Some(Rgb::from(_colors.palette[style.underline_color.value.palette as usize]))
        }
        _ => None,
    };
    Cell {
        text,
        fg: if fg_ok { fg.into() } else { default_fg },
        bg: if bg_ok { bg.into() } else { default_bg },
        fg_default: !fg_ok,
        bg_default: !bg_ok,
        underline_color,
        bold: style.bold,
        faint: style.faint,
        italic: style.italic,
        underline: UnderlineKind::from_raw(style.underline),
        strikethrough: style.strikethrough,
        overline: style.overline,
        inverse: style.inverse,
        invisible: style.invisible,
        blink: style.blink,
        wide: match wide {
            ffi::GHOSTTY_CELL_WIDE_WIDE => Wide::Wide,
            ffi::GHOSTTY_CELL_WIDE_SPACER_TAIL => Wide::SpacerTail,
            ffi::GHOSTTY_CELL_WIDE_SPACER_HEAD => Wide::SpacerHead,
            _ => Wide::Narrow,
        },
    }
}

/// Default values of every mode on a freshly created terminal (cached).
pub(crate) fn default_modes() -> &'static [(u16, bool)] {
    static DEFAULTS: OnceLock<Vec<(u16, bool)>> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        let mut raw: ffi::GhosttyTerminal = ptr::null_mut();
        unsafe { ffi::ghostty_terminal_new(ptr::null(), &mut raw, 10, 4) };
        let v = snapshot::ALL_MODES.iter().map(|&m| (m, mode_get(raw, m))).collect();
        unsafe { ffi::ghostty_terminal_free(raw) };
        v
    })
}
