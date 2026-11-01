//! Records crossing the FFI boundary (JSON shapes documented in docs/ffi-api.md).

use mmux_model::keys::{KeyEvent, Mods};
use mmux_model::layout::RectF;
use serde::{Deserialize, Serialize};

/// How the core gets its hosts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CoreMode {
    /// Real hosts from config (`[hosts.*]`) through mmux-core's connection layer.
    Live {
        #[serde(default)]
        ctl_socket: Option<String>,
        #[serde(default = "yes")]
        ctl: bool,
        /// false = don't connect any host (UI development, tests).
        #[serde(default = "yes")]
        connect: bool,
    },
    /// Fake in-process hosts described by a fixture JSON file (Z7).
    Fixture {
        path: String,
        #[serde(default)]
        ctl_socket: Option<String>,
        #[serde(default = "yes")]
        ctl: bool,
    },
}

fn yes() -> bool {
    true
}

impl CoreMode {
    pub fn live() -> Self {
        CoreMode::Live {
            ctl_socket: None,
            ctl: true,
            connect: true,
        }
    }
    pub fn fixture(path: impl Into<String>) -> Self {
        CoreMode::Fixture {
            path: path.into(),
            ctl_socket: None,
            ctl: true,
        }
    }
    pub fn ctl_socket(&self) -> Option<&str> {
        match self {
            CoreMode::Live { ctl_socket, .. } | CoreMode::Fixture { ctl_socket, .. } => {
                ctl_socket.as_deref()
            }
        }
    }
    pub fn ctl_enabled(&self) -> bool {
        match self {
            CoreMode::Live { ctl, .. } | CoreMode::Fixture { ctl, .. } => *ctl,
        }
    }
    pub fn with_ctl(mut self, socket: Option<String>, enabled: bool) -> Self {
        match &mut self {
            CoreMode::Live {
                ctl_socket, ctl, ..
            }
            | CoreMode::Fixture {
                ctl_socket, ctl, ..
            } => {
                *ctl_socket = socket;
                *ctl = enabled;
            }
        }
        self
    }
}

/// A key press from Swift (or synthesized by ctl).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct KeyInput {
    pub keycode: u16,
    #[serde(default)]
    pub chars: String,
    /// `characters` (with modifiers / IME result).
    #[serde(default)]
    pub text: Option<String>,
    /// MMUX_MOD_* bits: ctrl=1 alt=2 shift=4 cmd=8.
    #[serde(default)]
    pub mods: u8,
    #[serde(default)]
    pub is_repeat: bool,
    #[serde(default)]
    pub is_release: bool,
    #[serde(default)]
    pub synthetic: bool,
}

impl KeyInput {
    pub fn model_event(&self) -> KeyEvent {
        KeyEvent {
            keycode: self.keycode,
            chars: self.chars.clone(),
            mods: Mods(self.mods),
            repeat: self.is_repeat,
        }
    }
    pub fn from_model(ev: &KeyEvent, synthetic: bool) -> Self {
        KeyInput {
            keycode: ev.keycode,
            chars: ev.chars.clone(),
            text: None,
            mods: ev.mods.0,
            is_repeat: ev.repeat,
            is_release: false,
            synthetic,
        }
    }
}

/// `MMUX_KEY_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyOutcome {
    Consumed = 0,
    Passthrough = 1,
    Pending = 2,
    Ignored = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKind {
    #[default]
    Down,
    Up,
    Move,
    Drag,
    Scroll,
}

impl MouseKind {
    pub fn from_raw(v: i32) -> Option<Self> {
        Some(match v {
            0 => MouseKind::Down,
            1 => MouseKind::Up,
            2 => MouseKind::Move,
            3 => MouseKind::Drag,
            4 => MouseKind::Scroll,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    None,
    Left,
    Right,
    Middle,
}

impl Button {
    pub fn from_raw(v: i32) -> Self {
        match v {
            1 => Button::Left,
            2 => Button::Right,
            3 => Button::Middle,
            _ => Button::None,
        }
    }
}

/// A mouse event from Swift (or synthesized by ctl).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MouseInput {
    pub window: u64,
    pub x: f64,
    pub y: f64,
    pub kind: MouseKind,
    #[serde(default)]
    pub button: Button,
    #[serde(default)]
    pub mods: u8,
    #[serde(default = "one")]
    pub click_count: u8,
    #[serde(default)]
    pub dx: f64,
    #[serde(default)]
    pub dy: f64,
    #[serde(default)]
    pub precise: bool,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(default)]
    pub element: Option<String>,
}

fn one() -> u8 {
    1
}

/// `core.frames(window, [...])` entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementFrame {
    pub id: String,
    pub rect: RectF,
}

// ----------------------------------------------------------------- PaneFrame

/// Cell style; `PaneFrame.styles[i]`. Colors `#rrggbb`, `None` = terminal default.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CellStyle {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bg: Option<String>,
    /// Underline colour.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ul: Option<String>,
    /// bold=1 faint=2 italic=4 strike=8 overline=16 inverse=32 invisible=64 blink=128
    #[serde(default)]
    pub flags: u16,
    /// Underline: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    #[serde(default)]
    pub u: u8,
}

pub mod style_flags {
    pub const BOLD: u16 = 1;
    pub const FAINT: u16 = 2;
    pub const ITALIC: u16 = 4;
    pub const STRIKE: u16 = 8;
    pub const OVERLINE: u16 = 16;
    pub const INVERSE: u16 = 32;
    pub const INVISIBLE: u16 = 64;
    pub const BLINK: u16 = 128;
}

/// A run of same-styled cells starting at column `x`, `w` cells wide.
/// `wide` = every grapheme in `t` occupies two cells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub x: u16,
    pub w: u16,
    pub t: String,
    pub s: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wide: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowView {
    pub y: u16,
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorView {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    pub blinking: bool,
    /// block | bar | underline | block_hollow
    pub style: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub color: Option<String>,
    #[serde(default)]
    pub wide: bool,
}

/// What Swift draws for one pane (D16): only rows that changed unless `full`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneFrame {
    /// `<HOST_ULID>/<PANE_ULID>`
    pub pane: String,
    /// Per-pane frame counter (gaps = coalesced frames).
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    pub full: bool,
    pub default_fg: String,
    pub default_bg: String,
    pub cursor: CursorView,
    pub styles: Vec<CellStyle>,
    /// Changed rows (all rows when `full`), ascending `y`.
    pub lines: Vec<RowView>,
    /// Terminal title changed to this.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub title: Option<String>,
    /// Bells since the previous frame.
    #[serde(default)]
    pub bells: u32,
    /// Core-owned text selection (mouse drag), viewport cells, reading order, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<SelectionView>,
    /// The program has mouse reporting on: drags go to it (shift+drag still selects).
    #[serde(default)]
    pub mouse_reporting: bool,
}

/// Selection on a pane: `start`..=`end` (x = column, y = viewport row), `start` first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionView {
    pub start: (u16, u16),
    pub end: (u16, u16),
}

// ----------------------------------------------------------------- ctl → Swift

/// A mark drawn by `shot --marks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub label: String,
    pub id: String,
    pub rect: RectF,
}

/// Requests the core forwards to Swift (`on_ctl_request`); Swift answers with
/// `ctl_reply(request_id, CtlUiResult)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CtlUiRequest {
    /// Synthesize a click (NSEvent down+up through the window's normal handling).
    Click {
        window: u64,
        x: f64,
        y: f64,
        button: Button,
        count: u8,
        mods: Vec<String>,
    },
    /// Pointer move / hover.
    Move { window: u64, x: f64, y: f64 },
    /// Press at (x,y), move to (to_x,to_y), release.
    Drag {
        window: u64,
        x: f64,
        y: f64,
        to_x: f64,
        to_y: f64,
        mods: Vec<String>,
    },
    Scroll {
        window: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    /// Raw key events for a native text field that owns focus (prompt sheets).
    Keys { window: u64, events: Vec<KeyInput> },
    /// Render the window (optionally cropped) to a PNG at `out`.
    Shot {
        window: u64,
        out: String,
        scale: f64,
        crop: Option<RectF>,
        marks: Vec<Mark>,
    },
    /// Z10 `mmux ctl --os`: perform `request` (click/move/drag/scroll/keys) as real system-wide
    /// CGEvents at the window's screen position. Needs the Accessibility permission; reply ok
    /// once the app received the last event.
    Os {
        window: u64,
        request: Box<CtlUiRequest>,
    },
    /// `[ctl] require_approval`: ask the user once per group ("pointer", "send-keys", "keys", "type").
    /// Reply ok=true to allow, ok=false to refuse.
    Approve {
        window: u64,
        agent: String,
        what: String,
    },
}

/// Swift's answer to a [`CtlUiRequest`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CtlUiResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// shot: written file and its pixel size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

/// `scheme_fetch` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemeResponse {
    pub status: i32,
    pub mime: String,
    pub body: Vec<u8>,
}
