//! Core types shared by every herdr bead (CONTRACTS "Core types"). Owned by h01; other beads use these and
//! ask the orchestrator before changing a signature.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::render::svg::SvgPaths;

// ---------------------------------------------------------------------------------------------- geometry

/// Axis-aligned rectangle in window points (origin top-left, y down).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    /// True when the rect has no area (w or h ≤ 0).
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
    /// Half-open hit test: left/top edges inside, right/bottom edges outside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    /// Overlap of two rects, `None` when they do not overlap.
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        (r > x && b > y).then(|| Rect::new(x, y, r - x, b - y))
    }
    /// Smallest rect containing both (an empty rect contributes nothing).
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }
    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    /// Shrinks by `d` on every side (negative grows); w/h clamp at 0.
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }
}

// ---------------------------------------------------------------------------------------------- color

/// 8-bit RGBA. Parsed from `#rgb`, `#rrggbb` or `#rrggbbaa` (the only forms gpui-kit's `Color` allows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid color {0:?}: expected #rgb, #rrggbb or #rrggbbaa")]
pub struct ColorError(pub String);

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba(0, 0, 0, 0);
    pub const BLACK: Rgba = Rgba(0, 0, 0, 255);
    pub const WHITE: Rgba = Rgba(255, 255, 255, 255);

    /// Strict parse: leading `#`, then exactly 3, 6 or 8 hex digits (either case). No whitespace, no names.
    pub fn parse(s: &str) -> Result<Rgba, ColorError> {
        let err = || ColorError(s.to_string());
        let hex = s.strip_prefix('#').ok_or_else(err)?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err());
        }
        let nib = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).map_err(|_| err());
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| err());
        match hex.len() {
            3 => Ok(Rgba(nib(0)? * 17, nib(1)? * 17, nib(2)? * 17, 255)),
            6 => Ok(Rgba(byte(0)?, byte(2)?, byte(4)?, 255)),
            8 => Ok(Rgba(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            _ => Err(err()),
        }
    }

    /// `#rrggbb` when opaque, else `#rrggbbaa` (lowercase).
    pub fn to_hex(&self) -> String {
        if self.3 == 255 {
            format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.0, self.1, self.2, self.3)
        }
    }

    /// Same color with alpha multiplied by `f` (clamped to 0..=1).
    pub fn with_alpha_mul(&self, f: f32) -> Rgba {
        Rgba(
            self.0,
            self.1,
            self.2,
            (self.3 as f32 * f.clamp(0.0, 1.0)).round() as u8,
        )
    }
}

impl FromStr for Rgba {
    type Err = ColorError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Rgba::parse(s)
    }
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

// ---------------------------------------------------------------------------------------------- paint

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Paint {
    Solid(Rgba),
    /// CSS-style angle (0 = to top, 90 = to right); stops are (offset 0..=1, color).
    Linear {
        angle_deg: f32,
        stops: Vec<(f32, Rgba)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Corners {
    pub tl: f32,
    pub tr: f32,
    pub br: f32,
    pub bl: f32,
}

impl Corners {
    pub const ZERO: Corners = Corners {
        tl: 0.0,
        tr: 0.0,
        br: 0.0,
        bl: 0.0,
    };
    pub const fn all(r: f32) -> Self {
        Corners {
            tl: r,
            tr: r,
            br: r,
            bl: r,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontSpec {
    pub family: String,
    /// Points.
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
}

impl FontSpec {
    pub fn new(family: impl Into<String>, size: f32) -> Self {
        FontSpec {
            family: family.into(),
            size,
            weight: 400,
            italic: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
    ScaleDown,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorKind {
    #[default]
    Arrow,
    Pointer,
    Text,
    Grab,
    Grabbing,
    ResizeCol,
    ResizeRow,
    Crosshair,
    NotAllowed,
}

// ---------------------------------------------------------------------------------------------- display list

/// What the app draws, in window points, back-to-front.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum DisplayItem {
    Rect {
        rect: Rect,
        fill: Option<Paint>,
        radius: Corners,
        /// (width, color)
        border: Option<(f32, Rgba)>,
        shadow: Option<Shadow>,
        opacity: f32,
    },
    Text {
        rect: Rect,
        text: String,
        font: FontSpec,
        color: Rgba,
        align: TextAlign,
        truncate: bool,
        line_height: f32,
        opacity: f32,
    },
    Image {
        rect: Rect,
        path: PathBuf,
        fit: ImageFit,
        radius: Corners,
        opacity: f32,
        grayscale: bool,
    },
    Svg {
        rect: Rect,
        paths: Arc<SvgPaths>,
        tint: Option<Rgba>,
        rotate_deg: f32,
        opacity: f32,
    },
    PushClip {
        rect: Rect,
        radius: Corners,
    },
    PopClip,
    /// A live mmux surface the app composites here: a terminal pane, or a native mmux panel.
    Slot {
        rect: Rect,
        slot: Slot,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Slot {
    /// `pane` = mmux pane id. `padding` = terminal grid inset `[vertical, horizontal]` in points.
    Pane {
        pane: String,
        padding: [f32; 2],
        opacity: f32,
    },
    /// `mmux.sidebar`, `mmux.inspector`, `mmux.status`, `mmux.palette`.
    Native { name: String },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Frame {
    pub items: Vec<DisplayItem>,
    pub drag_regions: Vec<Rect>,
    pub cursor: CursorKind,
    /// Traffic-light origin (x, y) when the layout positions them (`titlebar: "none"`).
    pub traffic_lights: Option<(f32, f32)>,
    /// The layout did not place the window buttons (no `traffic_lights` key): the app hides them while this is
    /// true (the pointer is not over their spot). See `lights_hidden`.
    #[serde(default)]
    pub traffic_lights_hidden: bool,
    /// Milliseconds until the engine needs another `frame()` (motion, timers); `None` = idle.
    pub next_wake_ms: Option<u64>,
}

// ---------------------------------------------------------------------------------------------- text

/// Host text measurement (CoreText in the app, [`MonoMeasure`] in tests). Returns (width, height).
pub trait TextMeasure: Send + Sync {
    fn measure(&self, text: &str, font: &FontSpec, max_w: Option<f32>) -> (f32, f32);
}

/// Fixed-advance measurer for tests: advance = 0.6·size per char, line height = 1.25·size.
/// Lines split on `\n`; with `max_w`, each line char-wraps (at least one char per row).
/// Empty text measures (0, one line).
#[derive(Debug, Clone, Copy, Default)]
pub struct MonoMeasure;

impl MonoMeasure {
    pub const ADVANCE: f32 = 0.6;
    pub const LINE: f32 = 1.25;
}

impl TextMeasure for MonoMeasure {
    fn measure(&self, text: &str, font: &FontSpec, max_w: Option<f32>) -> (f32, f32) {
        let adv = Self::ADVANCE * font.size;
        let line_h = Self::LINE * font.size;
        let per_row = match max_w {
            Some(m) if adv > 0.0 => ((m / adv).floor() as usize).max(1),
            _ => usize::MAX,
        };
        let (mut w, mut rows) = (0.0f32, 0usize);
        for line in text.split('\n') {
            let n = line.chars().count();
            let r = if n == 0 { 1 } else { n.div_ceil(per_row) };
            rows += r;
            w = w.max(n.min(per_row) as f32 * adv);
        }
        (w, rows.max(1) as f32 * line_h)
    }
}

// ---------------------------------------------------------------------------------------------- data bridge

/// `exec(command, args, {cwd, on, timeout})` request (herdr.d.ts).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ExecReq {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// Machine name; `None` = local.
    pub on: Option<String>,
    /// Default 30_000, capped at 600_000 by the caller (h09).
    pub timeout_ms: u64,
}

/// `{code, stdout, stderr}` (herdr.d.ts `ExecResult`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Live data snapshot; serde shapes = herdr.d.ts (INVENTORY §2.1). `generation` bumps on any change.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DataSnapshot {
    pub generation: u64,
    pub machines: Vec<Value>,
    pub spaces: Vec<Value>,
    pub agents: Vec<Value>,
    pub panes: Vec<Value>,
    pub terminals: Vec<Value>,
    pub focused: Option<Value>,
    pub keys: Vec<Value>,
    pub settings: Map<String, Value>,
    pub window: Value,
    pub updates: Value,
}

/// mmux ↔ herdr data bridge, implemented by mmux-ffi (h13) and by test fakes.
pub trait HerdrData: Send + Sync {
    /// Cheap clone of the current live data.
    fn snapshot(&self) -> DataSnapshot;
    fn run(&self, cmd: &str, args: Value) -> Result<Value, String>;
    fn exec(&self, req: ExecReq) -> oneshot::Receiver<ExecResult>;
    fn hc(&self, args: Vec<String>) -> oneshot::Receiver<ExecResult>;
}

// ---------------------------------------------------------------------------------------------- input / effects

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Mods {
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    /// ⌘ (GPUI "platform").
    #[serde(default)]
    pub cmd: bool,
    /// fn (GPUI "function").
    #[serde(default)]
    pub function: bool,
}

/// Window input from the app. Coordinates in window points. `button`: 0 left, 1 right, 2 middle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Input {
    Resize {
        w: f32,
        h: f32,
        scale: f32,
    },
    MouseMove {
        x: f32,
        y: f32,
        #[serde(default)]
        mods: Mods,
    },
    MouseDown {
        x: f32,
        y: f32,
        button: u8,
        clicks: u8,
        #[serde(default)]
        mods: Mods,
    },
    MouseUp {
        x: f32,
        y: f32,
        button: u8,
        #[serde(default)]
        mods: Mods,
    },
    /// `lines`: deltas are in lines (wheel) not points (trackpad). `phase`: 0 none, 1 began, 2 changed, 3 ended.
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        lines: bool,
        phase: u8,
    },
    /// `key`: GPUI key name ("a", "enter", "escape", "left", …); `chars`: typed text; `held`: auto-repeat.
    Key {
        key: String,
        chars: Option<String>,
        #[serde(default)]
        mods: Mods,
        held: bool,
    },
    Drop {
        x: f32,
        y: f32,
        paths: Vec<String>,
    },
    WindowActive(bool),
    Tick {
        now_ms: u64,
    },
}

/// Things only the app can do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Effect {
    PlaySound(PathBuf),
    SetBadge(Option<String>),
    SetTitle(Option<String>),
    OpenUrl(String),
    FocusPane(String),
    PickFolder {
        req: u64,
        prompt: Option<String>,
    },
    PickFiles {
        req: u64,
        multiple: bool,
    },
    StartWindowDrag,
    Log {
        level: u8,
        msg: String,
    },
    /// Put text on the system clipboard (`cx.write_to_clipboard`, input cmd-c/cmd-x).
    Clipboard(String),
    /// Zoom (maximize) the window: a double click on a `window_drag` region.
    Maximize,
    /// h16: an app-level action only the app can do, from a mapped herdr command: `minimize`, `close_window`,
    /// `quit`, `hide`, `hide_others`, `zoom_in`, `zoom_out`, `zoom_reset` (terminal font), `paste` (clipboard
    /// text into the focused terminal).
    App(String),
}

// ---------------------------------------------------------------------------------------------- diagnostics

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::Info => "info",
            Level::Warn => "warning",
            Level::Error => "error",
        })
    }
}

/// A JS error or bad file, shown as a toast by the app. Display: `file:line: level: msg` (line omitted if unknown).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Diag {
    pub file: String,
    pub line: Option<u32>,
    pub msg: String,
    pub level: Level,
}

impl Diag {
    pub fn new(level: Level, file: impl Into<String>, msg: impl Into<String>) -> Self {
        Diag {
            file: file.into(),
            line: None,
            msg: msg.into(),
            level,
        }
    }
    pub fn error(file: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::new(Level::Error, file, msg)
    }
    pub fn warn(file: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::new(Level::Warn, file, msg)
    }
    pub fn info(file: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::new(Level::Info, file, msg)
    }
    pub fn at(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
    pub fn is_error(&self) -> bool {
        self.level == Level::Error
    }
}

impl fmt::Display for Diag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "{}:{}: {}: {}", self.file, l, self.level, self.msg),
            None => write!(f, "{}: {}: {}", self.file, self.level, self.msg),
        }
    }
}

impl std::error::Error for Diag {}
