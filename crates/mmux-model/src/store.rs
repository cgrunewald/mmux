//! AppState store (§11 "AppState store (Elm-style)"): `reduce(&mut AppState, Intent)
//! -> Vec<Effect>`; effects are requests for the I/O layer (mmux-core). The view model
//! ([`AppState::view`]) and [`crate::view::diff`] produce the `StateDiff` Swift draws.
//!
//! Pure and deterministic: no clocks (time arrives in intents), no randomness (ids are
//! counters), no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_proto::model::PaneKind;
use serde::{Deserialize, Serialize};

use crate::command::{self, AgentsCmd, AppsCmd, Command, FocusTarget, GitCmd, GitUnit, InspectorCmd, PaneCmd, PasteCmd, RelayCmd, ResizeTarget, SessionCmd, TabCmd};
use crate::command::{ConnectCmd, ConsentCmd, PaletteCmd, PickerCmd, PluginViewCmd}; // f62
use crate::command::WebPaneCmd;
use crate::config::{self, Config, Diagnostic, ToastDelivery};
use crate::expr::{self, Context, Value};
use crate::keymap::{self, Engine, KeyResult, Keymap, TickResult};
use crate::keys::{self, KeyEvent};
use crate::layout::{self, CellGeom, Dir, LayoutNode, PaneRef, Rect, RectF, SplitDir};
use crate::palette::{self, Candidate, History, ItemKind, PaletteAction};
use crate::theme::{self, Appearance, Color, Theme};
use crate::view::{metrics, *};

macro_rules! id_type {
    ($n:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $n(pub u64);
        impl fmt::Display for $n {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}
id_type!(TabId);
id_type!(WindowId);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub name: String,
    pub layout: LayoutNode,
    pub focused: PaneRef,
    pub zoomed: Option<PaneRef>,
    /// Most recently focused first.
    #[serde(default)]
    pub mru: Vec<PaneRef>,
}

/// GH #27: [`AppState::web_pane_rows`]: web panes with a row of their own, and those nested under the
/// session (host, session, name) that owns their tab.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WebPaneRows {
    pub own: Vec<SessionRow>,
    pub nested: Vec<((HostId, SessionId, String), SessionRow)>,
}

impl WebPaneRows {
    /// The panels nested under the session row named `name` (rows group sessions by name).
    pub fn under(&self, name: &str) -> Vec<SessionRow> {
        self.nested.iter().filter(|(o, _)| o.2 == name).map(|(_, r)| r.clone()).collect()
    }
}

impl Tab {
    /// GH #27: the tab's terminals, last focused first (focused, then most recently focused, then layout
    /// order; may repeat): the first with a session owns the tab ([`AppState::tab_owner`]).
    pub fn terminals_by_focus(&self) -> impl Iterator<Item = PaneRef> + '_ {
        std::iter::once(self.focused).chain(self.mru.iter().copied()).chain(self.layout.leaves()).filter(|p| !p.is_web() && self.layout.contains(*p))
    }

    /// The tab's last focused terminal: "the pane" of a focused web pane's panel (apps.rs).
    pub fn last_terminal(&self) -> Option<PaneRef> {
        self.terminals_by_focus().next()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    pub host_id: HostId,
    pub kind: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectorTab {
    pub resource: Resource,
    pub title: String,
    pub pinned: bool,
    /// Follows the focused pane's worktree (the Changes tab).
    pub follow: bool,
    /// Diff cursor (G8): `hunk:<id>` | `file:<path>`; target of hunk actions / nvim open.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InspectorState {
    pub tabs: Vec<InspectorTab>,
    pub active: usize,
    /// Diff display: `unified` (default, also when empty) | `split` (aligned side by side).
    #[serde(default)]
    pub diff_layout: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    /// `1..9`, `a..z`
    pub index: String,
    pub name: String,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub last_focused: u64,
    #[serde(default)]
    pub inspector: InspectorState,
}

impl Workspace {
    fn empty(idx: &str) -> Self {
        Self { index: idx.into(), name: idx.into(), tabs: vec![], active_tab: 0, last_focused: 0, inspector: InspectorState::default() }
    }
}

/// h16: cols/rows of a hosted terminal area at the window's cell size (at least 1×1).
pub fn hosted_grid(h: &HostedPane, vp: &Viewport) -> (u16, u16) {
    let (cw, ch) = (vp.cell_w.max(1e-6), vp.cell_h.max(1e-6));
    let cols = (h.w / cw + 1e-6).floor().clamp(1.0, u16::MAX as f64) as u16;
    let rows = (h.h / ch + 1e-6).floor().clamp(1.0, u16::MAX as f64) as u16;
    (cols, rows)
}

/// A herdr skin the app knows about (mmux-ffi herdr.rs sends them: `Intent::HerdrSkins`): the palette offers
/// `herdr layout <layout>` for one that is on, `herdr enable <name>` for one that is off.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HerdrSkin {
    pub name: String,
    pub enabled: bool,
    /// Its layout is the one showing.
    #[serde(default)]
    pub showing: bool,
    /// Its layout(s), first = the one `herdr layout` shows.
    #[serde(default)]
    pub layouts: Vec<String>,
}

/// h16: a pane shown by another view (a herdr pane slot): its terminal area (grid, minus padding) in window
/// points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostedPane {
    pub pane: PaneRef,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl HostedPane {
    pub fn rect(&self) -> RectF {
        RectF { x: self.x, y: self.y, w: self.w, h: self.h }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Viewport {
    pub w: f64,
    pub h: f64,
    pub cell_w: f64,
    pub cell_h: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: WindowId,
    pub workspace: String,
    pub previous_workspace: Option<String>,
    pub viewport: Viewport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    #[default]
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
    Failed,
}

impl ConnState {
    pub fn name(self) -> &'static str {
        match self {
            ConnState::Connecting => "connecting",
            ConnState::Connected => "connected",
            ConnState::Reconnecting => "reconnecting",
            ConnState::Disconnected => "disconnected",
            ConnState::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostState {
    pub id: HostId,
    pub name: String,
    pub state: ConnState,
    pub latency_ms: Option<u32>,
    /// The Mac itself (default target for new panes).
    pub local: bool,
    /// Connector name (`corp`) when the host isn't in the config (fixtures); the
    /// sidebar label falls back to it (`corp · signed out`).
    #[serde(default)]
    pub connector: Option<String>,
    /// Sidebar rank for hosts not listed in the config (fixture order); else name order.
    #[serde(default)]
    pub order: Option<u32>,
    /// Transport of a live connection (`quic` / `ssh`, from `Intent::HostTransport`); shown
    /// after "connected" in the sidebar. None = not known (fixtures, local).
    #[serde(default)]
    pub transport: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneInfo {
    pub pane: Option<PaneRef>,
    pub session_id: Option<SessionId>,
    pub session_name: Option<String>,
    pub kind: PaneKind,
    pub program: Option<String>,
    pub title: String,
    pub cwd: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub alt_screen: bool,
    pub status: Status,
    pub exited: bool,
    /// A6: exit status of an exited pane (`pane.exited`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_signal: Option<i32>,
    /// A6: the pane is gone on its host (channel closed with an error, session dead); the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead: Option<String>,
    /// Runs an agent (for `focus agent next|prev`).
    pub agent: bool,
    /// Commits ahead/behind upstream (from the worktree's GitSummary).
    #[serde(default)]
    pub ahead: Option<u32>,
    #[serde(default)]
    pub behind: Option<u32>,
    /// Editor state from the mmux.nvim plugin (`nvim.buffer/cursor/diagnostics`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvim: Option<NvimState>,
}

/// What an editor pane has open (typed `nvim.*` daemon events).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimState {
    /// Absolute path of the current buffer (None: unnamed).
    pub path: Option<String>,
    pub buf: u64,
    pub modified: bool,
    /// 1-based (line, col).
    pub cursor: Option<(u32, u32)>,
    /// Counts for the current buffer.
    pub diagnostics: crate::view::DiagBadge,
}

impl NvimState {
    /// `nvim.buffer`: `enter`/`write` switch to (or refresh) the buffer; `delete` of the
    /// current buffer clears it. A different buffer drops the old diagnostics.
    pub fn on_buffer(&mut self, event: &str, buf: u64, path: Option<String>, modified: bool) {
        match event {
            "delete" if buf == self.buf => *self = NvimState::default(),
            "delete" => {}
            _ => {
                if buf != self.buf || path != self.path {
                    self.diagnostics = Default::default();
                    self.cursor = None;
                }
                self.buf = buf;
                self.path = path;
                self.modified = modified;
            }
        }
    }

    /// `nvim.cursor`: also tells which buffer is current (events can arrive before `enter`).
    pub fn on_cursor(&mut self, buf: u64, path: Option<String>, line: u32, col: u32) {
        if buf != self.buf {
            self.diagnostics = Default::default();
            self.modified = false;
        }
        self.buf = buf;
        if path.is_some() {
            self.path = path;
        }
        self.cursor = Some((line, col));
    }

    /// `nvim.diagnostics`: kept only for the current buffer.
    pub fn on_diagnostics(&mut self, buf: u64, counts: crate::view::DiagBadge) {
        if buf == self.buf || self.path.is_none() && self.buf == 0 {
            self.buf = buf;
            self.diagnostics = counts;
        }
    }

    /// File name of the current buffer.
    pub fn file_name(&self) -> Option<&str> {
        self.path.as_deref().map(|p| p.rsplit('/').next().unwrap_or(p)).filter(|f| !f.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionInfo {
    pub host_id: HostId,
    pub id: SessionId,
    pub name: String,
    pub branch: Option<String>,
    pub status: Status,
    /// Workspace index the sidebar groups it under (else: the workspace holding one of
    /// its panes, else a workspace named like its repo, else the current one).
    #[serde(default)]
    pub workspace: Option<String>,
    /// Attention text (`needs input`); waiting sessions default to "needs input".
    #[serde(default)]
    pub attention: Option<String>,
    /// Shown when there is no branch (`~/.config`).
    #[serde(default)]
    pub cwd: Option<String>,
}

/// Loaded body of an inspector resource (keyed by [`resource_key`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResourceBody {
    Loading,
    Diff {
        diff: mmux_proto::methods::GitDiffResult,
        branch: Option<String>,
        #[serde(default)]
        staged: bool,
        /// Per-file `(added, deleted)` from numstat, for paged / elided diffs whose
        /// `diff.files[].hunks` don't hold every line. Missing paths count their lines.
        #[serde(default)]
        stats: BTreeMap<String, (u32, u32)>,
    },
    Text { mime: String, text: String },
    /// `rev` bumps on `resource.changed` (live reload, R-OPEN): the web view reloads.
    Page {
        url: String,
        #[serde(default)]
        rev: u32,
    },
    Plugin { view: serde_json::Value },
    Error { message: String },
}

/// Sub-header text for a resource uri. `url` tabs show the origin as the host sees it
/// (`localhost:5173/app`), never the Mac's forwarded loopback port (R-PORTFWD).
pub fn display_uri(kind: &str, uri: &str) -> String {
    if kind != "url" {
        return uri.to_string();
    }
    let rest = uri.strip_prefix("http://").or_else(|| uri.strip_prefix("https://")).unwrap_or(uri);
    let (auth, path) = rest.find(['/', '?', '#']).map(|i| rest.split_at(i)).unwrap_or((rest, ""));
    let auth = ["127.0.0.1", "0.0.0.0", "[::1]"].iter().find_map(|l| auth.strip_prefix(l).map(|p| format!("localhost{p}"))).unwrap_or_else(|| auth.to_string());
    let path = if path == "/" { "" } else { path };
    format!("{auth}{path}")
}

pub fn resource_key(host_id: HostId, kind: &str, uri: &str) -> String {
    format!("{host_id}|{kind}|{uri}")
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "area", content = "id", rename_all = "snake_case")]
pub enum FocusArea {
    #[default]
    Pane,
    Sidebar,
    GitPanel,
    Palette,
    Picker,
    Inspector(String),
    Plugin(String),
    Sheet,
    /// GH #28: the sidebar footer's Agents list (`focus panel agents`; keys `[mode.agents.binding]`).
    Agents,
}

impl FocusArea {
    /// The `focus` value in `when` expressions.
    pub fn name(&self) -> String {
        match self {
            FocusArea::Pane => "pane".into(),
            FocusArea::Sidebar => "sidebar".into(),
            FocusArea::GitPanel => "git-panel".into(),
            FocusArea::Palette => "palette".into(),
            FocusArea::Picker => "picker".into(),
            FocusArea::Inspector(k) if k.is_empty() => "inspector".into(),
            FocusArea::Inspector(k) => format!("inspector:{k}"),
            FocusArea::Plugin(p) => format!("plugin:{p}"),
            FocusArea::Sheet => "sheet".into(),
            FocusArea::Agents => "agents".into(),
        }
    }
    pub fn parse(s: &str) -> Option<FocusArea> {
        Some(match s {
            "pane" => FocusArea::Pane,
            "sidebar" => FocusArea::Sidebar,
            "git-panel" | "git" => FocusArea::GitPanel,
            "palette" => FocusArea::Palette,
            "picker" => FocusArea::Picker,
            "inspector" => FocusArea::Inspector(String::new()),
            "sheet" => FocusArea::Sheet,
            "agents" => FocusArea::Agents,
            s => {
                if let Some(k) = s.strip_prefix("inspector:") {
                    FocusArea::Inspector(k.into())
                } else {
                    FocusArea::Plugin(s.strip_prefix("plugin:")?.into())
                }
            }
        })
    }
}

/// One openable resource for the inspector picker (`⌃S o`, the inspector's `+`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickerEntry {
    pub host_id: HostId,
    /// diff | file | page | url | log | pr
    pub kind: String,
    pub uri: String,
    pub title: String,
    /// Second line (`~/src/mmux/docs`, `dev server, port forwarded`).
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PickerState {
    pub query: String,
    /// Host chip filter; None = every machine.
    pub host: Option<HostId>,
    pub selected: usize,
}

impl PickerState {
    /// `url:` explicitly requests all listening ports, including system services.
    pub fn search(&self) -> (bool, &str) {
        let q = self.query.trim();
        match q.strip_prefix("url:") {
            Some(rest) => (true, rest.trim()),
            None => (false, q),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    pub items: Vec<palette::PaletteItem>,
    /// Choosing a machine for this command (`Split right on…`).
    #[serde(default)]
    pub choose_host: Option<String>,
    /// B2: a destructive command waiting for ⏎ (Close tab, Kill pane, Discard).
    #[serde(default)]
    pub confirm: Option<PaletteConfirm>,
    /// M10: the palette asks for text (Rename tab, New worktree branch); ⏎ runs
    /// `<command> <query>`.
    #[serde(default)]
    pub prompt: Option<PalettePrompt>,
    /// GH #29: `session switch`: the rows are every sidebar row of every workspace (most recent first).
    #[serde(default)]
    pub sessions: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteConfirm {
    /// Row title (`Close tab “1” and its 5 panes`).
    pub title: String,
    /// Second line (`⏎ to confirm · esc to cancel`).
    pub detail: String,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PalettePrompt {
    /// `Rename tab`
    pub title: String,
    /// Command the text is appended to (`tab rename`).
    pub command: String,
    /// Input placeholder (`New name for tab 1`).
    pub placeholder: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub level: String,
    /// What raised it (`config`): a later success clears toasts with the same key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// fu-ui: a button on the toast (`Undo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<crate::view::ToastAction>,
}

/// M12: below this window width the sidebar / inspector give room to the panes.
pub const NARROW_W: f64 = 1100.0;

/// V7: how far an off host's machine color is mixed toward the terminal background.
pub const HOST_OFF_DIM: f64 = 0.55;
/// The machine name of web panes (`layout::WEB_HOST`): element ids `pane:web/<id>`, refs `web/<id>`.
pub const WEB_HOST_NAME: &str = "web";
/// GH #29: the key mode `focus pane hints` turns on (`[mode.pane-hints.binding]`: 1..9 focus a pane).
pub const PANE_HINTS_MODE: &str = "pane-hints";

/// M14: how long a toast stays up (ms) before the I/O layer dismisses it.
pub fn toast_ttl_ms(level: &str) -> u64 {
    match level {
        "error" => 8_000,
        "warn" => 6_000,
        _ => 4_000,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Driving {
    pub agent: String,
    pub pointer: Option<(f64, f64)>,
    pub ripple: bool,
    /// What the agent is doing (`opening design.html from forge`).
    #[serde(default)]
    pub doing: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectStep {
    pub name: String,
    /// done | active | pending | failed
    pub state: String,
    /// Right-aligned detail (`corp-vpn`, `valid 10h`, `corp-ssh`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectSheet {
    pub host_id: HostId,
    pub steps: Vec<ConnectStep>,
    pub prompt: Option<String>,
    pub secret: bool,
    /// m3: the answer must be exactly this many digits (OTP).
    #[serde(default)]
    pub digits: Option<u32>,
    /// m3: why the last answer was refused.
    #[serde(default)]
    pub error: Option<String>,
    /// R-SSHPASS: "Remember password" offered (Some) and ticked (true).
    #[serde(default)]
    pub remember: Option<bool>,
}

/// Where a pane being spawned will go.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Placement {
    Split { workspace: String, tab: TabId, target: PaneRef, dir: SplitDir },
    NewTab { workspace: String },
    /// V6 restart: the new pane takes `target`'s place (target is closed).
    Replace { target: PaneRef },
}

/// Requests for the I/O layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum Effect {
    /// GH #27: `session` = the daemon session (by name) the pane joins, created if missing; the model decides
    /// it (the focused terminal's on the same host, a web pane's tab owner, or a new session for a web-only
    /// tab). None: the host's default.
    SpawnPane {
        request: u64,
        host_id: HostId,
        kind: PaneKind,
        cwd: Option<String>,
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    SendInput { pane: PaneRef, bytes: Vec<u8> },
    Resize { pane: PaneRef, cols: u16, rows: u16 },
    PaneFocused { pane: PaneRef },
    ClosePane { pane: PaneRef },
    KillPane { pane: PaneRef },
    RespawnPane { pane: PaneRef },
    DetachPane { pane: PaneRef },
    SessionNew { host_id: HostId, name: Option<String> },
    SessionAttach { host_id: HostId, name: String },
    SessionRename { host_id: HostId, session: Option<SessionId>, name: String },
    OpenResource { host_id: HostId, kind: String, uri: String },
    CloseResource { host_id: HostId, kind: String, uri: String },
    /// `ctl` / picker: list resources on a host.
    ResourcePicker,
    RunShell { command: String },
    /// R-AUTOCONNECT: the OS reported `wake` or `network` (a path change): retry offline hosts now.
    SystemEvent { event: String },
    Notify { text: String },
    ReloadConfig,
    /// R-SINGLE: install the bundled `mmux` CLI.
    InstallCli,
    /// `herdr layout|theme|reload …`: the app's herdr engine (mmux-ffi herdr.rs).
    Herdr { args: Vec<String> },
    Persist { json: String },
    Git { host_id: HostId, pane: Option<PaneRef>, focus: String, command: String },
    WorktreeNew { host_id: HostId, cwd: String, branch: Option<String>, base: Option<String>, prompt: bool },
    NvimOpen { host_id: HostId, pane: Option<PaneRef>, unit: Option<String> },
    Plugin { id: String, cmd: String, args: Vec<String> },
    /// G8 hunk actions: `git.stage` / `git.unstage` / `git.discard` on a worktree (Changes tab).
    GitApply { host_id: HostId, worktree: String, op: String, paths: Vec<String>, hunks: Vec<String> },
    /// N3: `nvim.open{worktree, path, line}` on the diff's host; the result comes back as
    /// `Intent::NvimOpened`.
    NvimOpenPath { host_id: HostId, worktree: String, path: String, line: Option<u32> },
    /// X4: `plugin.command{plugin, command, args, context}` on a host.
    PluginCall { host_id: Option<HostId>, plugin: String, command: String, args: serde_json::Value, context: serde_json::Value },
    /// Ask the user for text (native sheet), then dispatch `Command(<command> <text>)`.
    PromptText { title: String, command: String },
    ConnectAnswer { host_id: HostId, text: String, remember: bool },
    ConnectCancel { host_id: HostId },
    Talk { pane: Option<PaneRef> },
    StopAgent,
    /// Call `Intent::Tick` at this time (ms).
    ScheduleTick { at_ms: u64 },
    /// `relay kill-bridge <id>`: close the bridge's live connections (docs/relay.html).
    RelayKillBridge { id: String },
    /// `relay config`: open relay.toml in the inspector.
    RelayOpenConfig,
    /// An Apps-tab / palette action for the control plane (harness/apps/CONTRACTS.md §12.1):
    /// `action` = restart | logs | rollback | rm | open_panel; `target` = `<role>@<node>` or a panel.
    AppAction { app: String, action: String, target: Option<String> },
    /// Show the consent sheet for this `ConsentPlan` (JSON, §9.4).
    AppConsentPrompt { plan: serde_json::Value },
    /// A notification from an app (`mmux.app.notify`, `[ui]`).
    AppNotify { app: String, title: String, body: String },
    /// Reply to a web panel bridge call (`window.__mmuxAppReply(id, ok, value)`; §12.2).
    AppPanelReply { panel: String, id: u64, json: serde_json::Value },
    /// Post a macOS notification for an agent (`MMUX_ALERTS=log`: one JSON line instead).
    /// `key` = the row key (`<host>/<pane>`, the notification thread); click → `Intent::AgentAlertClicked`.
    AgentAlert { id: u64, key: String, pane: PaneRef, title: String, body: String, state: mmux_proto::agents::AgentState, sound: bool },
    /// Set (Some) or clear (None) the dock badge.
    DockBadge { text: Option<String> },
    /// Push the `[agents]` table to `host_id` (`agent.configure`), e.g. after a config reload.
    AgentConfigure { host_id: HostId },
    /// f52: an agent session control-socket call on `host_id` (`agents.release`, `agents.tag`); // f52
    /// the ffi feeds the returned record back as `Intent::AgentSessionChange`. // f52
    AgentSessionCall { host_id: HostId, method: String, params: serde_json::Value }, // f52
    /// `paste image`: collect the pasteboard's images/files and paste them into `pane` (Swift → `mmux_paste`).
    PasteImage { pane: Option<PaneRef> },
    /// f62: `host reconnect <name>`: retry the offline machine now.
    HostReconnect { name: String },
    /// f62: `copy <text>`: the Mac clipboard.
    Copy { text: String },
    /// f62: `open <target>`: `pane.open{source: click}` on the pane's machine (R-OPEN).
    PaneOpen { pane: PaneRef, target: String },
    /// f63: `open-url`: an https link for the Mac's browser (checked by the parser).
    OpenUrl { url: String },
    /// f62: `send-keys --pane`: keys encoded for the pane's terminal modes (as `ctl send-keys`).
    SendKeys { pane: PaneRef, keys: String },
    /// f62: `say --ttl`: clear the status line after `ttl_ms` unless a newer say replaced it.
    SayExpire { ttl_ms: u64, seq: u64 },
    /// f62: `talk <text>`: deliver a message to the waiting assistant.
    Message { pane: Option<PaneRef>, text: String },
    /// f62: `about` / `quit`: the Mac app (`mmux-event:app`).
    AppUi { action: String },
    /// f62: a runtime-registered command (`crate::registry`): the I/O layer runs its handler.
    RunRegistered { name: String, source: String, handler: crate::registry::Handler, args: Vec<String>, context: serde_json::Value },
    /// f64: `js` / `js-file` / `js-cancel` / `js-answer` for the UI process's JS engine (`context` = [`AppState::plugin_context`]).
    Js { cmd: crate::command::JsCmd, context: serde_json::Value }, // f64
    /// `hooks run|press|show`: the hook runner (mmux-ffi hooks.rs; docs/hooks.md).
    Hooks { cmd: crate::command::HooksCmd },
    /// The pair sheet wants a QR: one-time tokens from `hosts` for `label` (mmux-ffi pair.rs);
    /// the answer comes back as [`AppState::pair_done`] with the same `generation`.
    PairPhone { hosts: Vec<String>, label: String, generation: u64 },
}

impl Effect {
    /// The effect is addressed to a web pane (`layout::WEB_HOST`): no daemon has it, so the model drops it.
    pub fn targets_web(&self) -> bool {
        let web = |p: &PaneRef| p.is_web();
        let host = |h: &HostId| *h == layout::WEB_HOST;
        match self {
            Effect::SendInput { pane, .. }
            | Effect::Resize { pane, .. }
            | Effect::PaneFocused { pane }
            | Effect::ClosePane { pane }
            | Effect::KillPane { pane }
            | Effect::RespawnPane { pane }
            | Effect::DetachPane { pane }
            | Effect::PaneOpen { pane, .. }
            | Effect::SendKeys { pane, .. }
            | Effect::AgentAlert { pane, .. } => web(pane),
            Effect::Talk { pane } | Effect::PasteImage { pane } | Effect::Message { pane, .. } => pane.as_ref().is_some_and(web),
            Effect::Git { host_id, pane, .. } | Effect::NvimOpen { host_id, pane, .. } => host(host_id) || pane.as_ref().is_some_and(web),
            Effect::SpawnPane { host_id, .. }
            | Effect::SessionNew { host_id, .. }
            | Effect::SessionAttach { host_id, .. }
            | Effect::SessionRename { host_id, .. }
            | Effect::OpenResource { host_id, .. }
            | Effect::CloseResource { host_id, .. }
            | Effect::WorktreeNew { host_id, .. }
            | Effect::GitApply { host_id, .. }
            | Effect::NvimOpenPath { host_id, .. }
            | Effect::AgentConfigure { host_id }
            | Effect::AgentSessionCall { host_id, .. } => host(host_id),
            Effect::PluginCall { host_id, .. } => host_id.as_ref().is_some_and(host),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum Intent {
    /// A command string (chains with `;`).
    Command { text: String },
    Commands { commands: Vec<Command> },
    Tick { now_ms: u64 },
    Viewport { window: u64, w: f64, h: f64, cell_w: f64, cell_h: f64 },
    SidebarScroll { window: u64, offset: f64, hosts: f64 },
    /// GH #28: the sidebar footer's divider was dragged: the footer's new height in points (None = fit its rows).
    SidebarFootResize { height: Option<f64> },
    Focus { pane: PaneRef },
    FocusArea { area: FocusArea },
    /// Drag a split handle to point (x, y) in window coordinates.
    DragSplit { window: u64, path: Vec<usize>, boundary: usize, x: f64, y: f64 },
    ConfigLoaded { file: String, text: String },
    /// Theme files / Ghostty themes the I/O layer read (`ghostty:<Name>` keys for Ghostty).
    ThemeSources { sources: BTreeMap<String, String> },
    Appearance { appearance: Appearance },
    HostUpdate { host_id: HostId, name: String, state: ConnState, latency_ms: Option<u32>, local: bool },
    /// The transport a live host's connection uses now (`quic` / `ssh`; QUIC by default with
    /// ssh fallback). Sent before the `HostUpdate` that reports the (re)connect.
    HostTransport { host_id: HostId, transport: Option<String> },
    /// Sidebar metadata for a host that isn't in the config (fixtures): connector name + rank.
    HostMeta {
        host_id: HostId,
        #[serde(default)]
        connector: Option<String>,
        #[serde(default)]
        order: Option<u32>,
        /// Address shown in the connect sheet's `via` line (`prod-box-17.internal`).
        #[serde(default)]
        address: Option<String>,
    },
    /// R-AUTOCONNECT: the offline host's sidebar note (None clears it).
    HostRetry { host_id: HostId, label: Option<String> },
    PaneUpdate { pane: PaneRef, info: PaneInfo },
    PaneSpawned { request: u64, pane: PaneRef },
    PaneSpawnFailed { request: u64, error: String },
    PaneExited { pane: PaneRef },
    PaneClosed { pane: PaneRef },
    SessionUpdate { session: SessionInfo },
    /// GH #20: a session ended on its machine (the daemon's `session.changed` without a session,
    /// e.g. an app's per-job session after its last pane exited): its row goes, and tabs that
    /// showed only its panes close.
    SessionEnded { host_id: HostId, session: SessionId },
    PaletteOpen,
    PaletteQuery { query: String },
    PaletteMove { delta: i32 },
    PaletteAccept,
    PaletteClose,
    ToastDismiss { id: u64 },
    InspectorOpen { host_id: HostId, kind: String, uri: String, title: Option<String> },
    InspectorSelect { index: usize },
    InspectorClose { index: usize },
    ConnectProgress {
        host_id: HostId,
        steps: Vec<ConnectStep>,
        prompt: Option<String>,
        secret: bool,
        /// m3: OTP length; a submit that isn't exactly this many digits is refused.
        #[serde(default)]
        digits: Option<u32>,
    },
    ConnectSubmit { text: String },
    /// R-SSHPASS: offer "Remember password" on the open prompt of `host_id`.
    ConnectOffer { host_id: HostId },
    /// R-SSHPASS: the "Remember password" checkbox.
    ConnectRemember { on: bool },
    ConnectCancel,
    ConnectDone { host_id: HostId },
    AgentDriving { agent: String, pointer: Option<(f64, f64)>, click: bool },
    /// Swift: a native text field gained (`Some(element id)`) or lost (`None`) focus.
    TextFieldFocus { #[serde(default)] id: Option<String> },
    /// Picker: replace the resource catalog.
    PickerCatalog { entries: Vec<PickerEntry> },
    /// h16: the panes a herdr layout hosts in `window` (replaces the window's list; empty = none). Their
    /// terminal areas set their cols/rows (`Effect::Resize`) and take their mouse.
    HostedPanes { window: u64, panes: Vec<HostedPane> },
    /// The installed herdr skins and their on/off state (mmux-ffi herdr.rs, after a start or a change).
    HerdrSkins { skins: Vec<HerdrSkin> },
    PickerQuery { query: String },
    PickerMove { delta: i32 },
    /// Host chip (`None` = all machines).
    PickerHost { host: Option<String> },
    PickerAccept,
    PickerClose,
    /// Status line detail for the driving agent (ctl derives it from the target element).
    AgentDoing { text: Option<String> },
    /// M4: the agent's command finished (after a short linger): the ghost pointer and
    /// "is driving" go away. Unlike `UserInput`, the agent is not stopped.
    AgentIdle { agent: String },
    /// Real user input (mouse/keys) — takes control back from an agent.
    UserInput,
    Say { text: Option<String> },
    Startup,
    WorktreeCreated { host_id: HostId, path: String },
    /// Restore persisted workspaces.
    Restore { json: String },
    /// Swift reports element frames after a layout pass (`core.frames`).
    Frames { window: u64, frames: Vec<(String, RectF)> },
    /// The I/O layer loaded (or failed to load) an inspector resource.
    ResourceLoaded { host_id: HostId, kind: String, uri: String, body: ResourceBody },
    /// N3: `nvim.open` answered with the nvim pane: focus it, or insert it as a split
    /// right of the focused pane when it isn't in any layout.
    NvimOpened { host_id: HostId, pane: mmux_proto::ids::PaneId, spawned: bool },
    /// X4: run action `action` (index into the active plugin view's actions; the
    /// element id is `plugin.act:<n>`). Form submits pass the field `values`.
    PluginAction { action: usize, #[serde(default)] values: Option<serde_json::Value> },
    /// Z8: the user's text selection (Swift owns selection); sent with ⌃S a messages.
    Selection { #[serde(default)] pane: Option<PaneRef>, #[serde(default)] text: Option<String> },
    /// Y3: Ghostty config file contents (`ghostty_config = "…"`), None = none/unreadable.
    GhosttyConfig { path: Option<String>, text: Option<String> },
    /// Y4: a session layout from `layout.get` (or a remote put) won LWW: show it.
    SessionLayoutLoaded { host_id: HostId, session: SessionId, layout: crate::layoutsync::SessionLayout },
    /// The app's relay state (`mmux_relay::RelayState` as JSON; docs/relay.html).
    Relay { snapshot: crate::relay::RelaySnapshot },
    /// One `mmux_relay::RelayEvent` as JSON; the model decides toasts.
    RelayEvent { event: serde_json::Value },
    /// Fleet apps as the control plane sees them (harness/apps/CONTRACTS.md §12.1).
    AppsStatus { status: crate::apps::AppsSnapshot },
    /// Topic `app.instance` from `node`.
    AppInstance { node: String, ev: mmux_proto::fleet::InstanceStatus },
    /// `[ui] status` reply text for the app's status item (None hides it).
    AppStatusText { app: String, text: Option<String> },
    /// GH #3: a `[ui] status` reply with its attention flag (`{text, attention: true}` = something
    /// needs the user: the status item and the app's sidebar rows are marked). `AppStatusText` =
    /// this with `attention: false`.
    AppStatus { app: String, text: Option<String>, attention: bool },
    /// A consent plan to show (`ConsentPlan` JSON, §9.4).
    AppConsent { plan: serde_json::Value },
    /// The sheet's answer; `deselected` = `<node>:<grant>` the user unticked.
    AppConsentAnswer { app: String, approved: bool, deselected: Vec<String> },
    /// A signal of `app` from `node` delivered to the Mac (`[ui] badges` / `notifications` topics).
    AppSignal { node: String, app: String, topic: String, data: serde_json::Value },
    /// `app.logs` result for instance `key` (`<app>/<role>@<node>`): opens its log view.
    AppLogs { key: String, result: mmux_proto::fleet::AppLogsResult },
    /// A web panel bridge call `{id, op, args}` from panel `panel` of `app` (§12.2).
    AppPanelEvent { app: String, panel: String, json: serde_json::Value },
    /// `agent.list` from a host (on connect / reconnect).
    AgentsList { host_id: HostId, list: mmux_proto::agents::AgentListResult },
    /// One `agent.state` event from a host.
    AgentEvent { host_id: HostId, ev: mmux_proto::agents::AgentStateEvent },
    /// What the host's daemon supports (`agents` cap, legacy h10, nothing).
    AgentsSupport { host_id: HostId, support: crate::agents::Support },
    /// f52: `agents.sessions.list` from a host (on connect / reconnect). // f52
    AgentSessions { host_id: HostId, sessions: Vec<mmux_proto::agent_session::AgentSession> }, // f52
    /// f52: one `agent.session` record change from a host. // f52
    AgentSessionChange { host_id: HostId, change: mmux_proto::agent_session::SessionChange }, // f52
    /// The user clicked an agent notification (`key` = row key).
    AgentAlertClicked { key: String },
    /// The app became (`true`) or stopped being the active app.
    AppActive { active: bool },
    /// f63: replace every runtime command of `source` (a plugin's `[[contributes.commands]]`, …);
    /// app commands follow `AppsStatus` by themselves.
    RegisterCommands { source: crate::registry::Source, specs: Vec<crate::registry::CommandSpec> }, // f63
    /// f64: a JS snippet started (true) / the engine went idle (false): `js.running` in `when`.
    JsRunning { running: bool }, // f64
    /// Swift: the notification permission (`not-determined` / `denied` / `authorized` / `provisional` / `off`)
    /// and the Dock badge it set (read back from `NSApp.dockTile`). `alert_dropped`: an agent alert was not
    /// shown because notifications are off: the first one per launch toasts how to turn them on.
    NativeStatus {
        #[serde(default)]
        notifications: Option<String>,
        #[serde(default)]
        dock_badge: Option<String>,
        #[serde(default)]
        dock_badge_drawn: bool,
        #[serde(default)]
        alert_dropped: bool,
    },
    /// Paste upload progress (CONTRACTS §11): one toast per paste `id`, replaced in place.
    PasteProgress {
        id: u64,
        text: String,
        #[serde(default)]
        pct: Option<u8>,
        #[serde(default)]
        done: bool,
        #[serde(default)]
        error: Option<String>,
    },
}

/// Persisted part of the state (workspaces + windows).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Persisted {
    pub version: u32,
    pub workspaces: BTreeMap<String, Workspace>,
    pub windows: Vec<Window>,
    pub next_id: u64,
    /// Web panes (`layout::WEB_HOST` leaves) → the panel they show (`app:<app>/<panel>`); absent before web panes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub web_panes: BTreeMap<PaneId, String>,
    /// GH #28: the sidebar footer's tab (absent = Agents) and the height its divider was dragged to.
    #[serde(default, skip_serializing_if = "SidebarFootTab::is_default")]
    pub sidebar_foot: SidebarFootTab,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_foot_h: Option<f64>,
}

/// Active (last good) configuration and everything derived from it.
#[derive(Debug, Clone)]
pub struct ActiveConfig {
    pub config: Config,
    pub keymap: Keymap,
    pub theme: Theme,
    pub generation: u64,
}

impl Default for ActiveConfig {
    fn default() -> Self {
        let c = config::default_config();
        let (km, _) = keymap::compile(&c, None);
        ActiveConfig { config: c, keymap: km, theme: theme::builtin("graphite").expect("graphite"), generation: 0 }
    }
}

/// The toast for an agent alert macOS didn't show (`Intent::NativeStatus { alert_dropped }`), once per launch.
pub const NOTIFICATIONS_OFF: &str =
    "Notifications are off for mmux: agents that need you show here and in the Dock only. Turn them on in System Settings › Notifications › mmux.";

/// `Intent::NativeStatus` as last reported (empty until the app reports; `--offscreen` never does).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NativeStatus {
    #[serde(default)]
    pub notifications: String,
    /// `NSApp.dockTile.badgeLabel` after the app set it (None = no badge).
    #[serde(default)]
    pub dock_badge: Option<String>,
    /// The badge is drawn into the Dock tile by the app (notifications off: macOS hides `badgeLabel`).
    #[serde(default)]
    pub dock_badge_drawn: bool,
    /// The notifications-off toast was shown this launch.
    #[serde(default)]
    pub warned: bool,
}

/// `agents attach` waiting for the session's layout: where it goes (`AppState::pending_attach`).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingAttach {
    /// The workspace for a tab of its own.
    pub ws: String,
    /// No focus change.
    pub background: bool,
    /// `--split`: beside this pane, in its tab, instead of a tab of its own.
    pub beside: Option<(PaneRef, SplitDir)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    pub windows: Vec<Window>,
    pub focused_window: usize,
    pub workspaces: BTreeMap<String, Workspace>,
    pub hosts: BTreeMap<HostId, HostState>,
    /// `Intent::HostMeta` (connector, order), kept across `HostUpdate`s and applied to
    /// hosts that appear later.
    pub host_meta: BTreeMap<HostId, (Option<String>, Option<u32>)>,
    /// `Intent::HostMeta.address` (connect sheet `via` line).
    pub host_address: BTreeMap<HostId, String>,
    /// R-AUTOCONNECT: sidebar note for an offline host (`retrying in 4m`,
    /// `click to connect`), from `Intent::HostRetry`.
    #[serde(default)]
    pub host_retry: BTreeMap<HostId, String>,
    /// Element id of the native Swift text field that has keyboard focus (plugin form
    /// field…): plain keys go to it, not the pane (`Intent::TextFieldFocus`).
    pub text_field: Option<String>,
    /// Inspector resource picker (open when Some).
    pub picker: Option<PickerState>,
    /// Resources the picker offers (`Intent::PickerCatalog`).
    pub picker_catalog: Vec<PickerEntry>,
    /// Inspector tabs closed this run, newest first: the picker offers them back.
    #[serde(default)]
    pub picker_recent: Vec<PickerEntry>,
    pub panes: BTreeMap<PaneRef, PaneInfo>,
    /// Web panes: layout leaves on `layout::WEB_HOST` → the app panel each shows (`app:<app>/<panel>`).
    /// Mac-local (never a daemon's pane, never in a session layout); saved with the workspaces.
    #[serde(default)]
    pub web_panes: BTreeMap<PaneId, String>,
    #[serde(skip)]
    web_reloads: BTreeMap<PaneId, u64>,
    pub sessions: Vec<SessionInfo>,
    pub focus: FocusArea,
    pub palette: PaletteState,
    pub toasts: Vec<Toast>,
    pub driving: Option<Driving>,
    pub connect: Option<ConnectSheet>,
    pub say: Option<String>,
    pub appearance: Appearance,
    #[serde(skip)]
    sidebar_scroll: BTreeMap<u64, (Option<f64>, f64)>,
    /// GH #28: the sidebar footer's tab (persisted), the height its divider was dragged to (persisted), and
    /// the Agents list's selected row ([`crate::agents::AgentRowView::key`]).
    #[serde(default)]
    pub sidebar_foot: SidebarFootTab,
    #[serde(default)]
    pub sidebar_foot_h: Option<f64>,
    #[serde(default)]
    pub foot_sel: Option<String>,
    pub sidebar_visible: bool,
    pub inspector_visible: bool,
    pub git_panel_visible: bool,
    pub pending_spawns: BTreeMap<u64, Placement>,
    /// R2 M1/N2: splits issued while a spawn for the same workspace is still in flight
    /// run when it lands (so a burst splits the newest pane, never `NewTab` ×N or 0-col panes).
    #[serde(default)]
    pub deferred: std::collections::VecDeque<Command>,
    /// R2 N4: the next `NvimOpened` comes from a single hunk click — the inspector keeps the keyboard.
    #[serde(default)]
    pub nvim_keep_focus: bool,
    /// f62: commands registered at run time (apps, plugins, user; harness/apps/CONTRACTS.md §19.1).
    #[serde(skip)]
    pub commands: crate::registry::Registry,
    /// f64: a JS snippet is running (`Intent::JsRunning`); the default `esc` → `js-cancel` binding's `when`.
    #[serde(default)]
    pub js_running: bool, // f64
    /// The front hook sheet (set by the I/O layer's hook runner; docs/hooks.md).
    #[serde(default, skip)]
    pub hook_sheet: Option<crate::hooks::HookSheetView>,
    /// The "Pair a phone…" sheet (`pair-phone`; docs/mobile.md).
    #[serde(default, skip)]
    pub pair: Option<crate::pair::PairSheet>,
    /// f62: bumped by every `say`; a `say --ttl` clears only its own line (`Effect::SayExpire`).
    #[serde(default)]
    pub say_seq: u64,
    pub next_id: u64,
    pub now_ms: u64,
    pub history: History,
    pub config_diagnostics: Vec<Diagnostic>,
    pub theme_sources: BTreeMap<String, String>,
    /// Last sizes sent per pane (for Resize effects).
    pub sizes: BTreeMap<PaneRef, (u16, u16)>,
    /// h16: panes another view hosts (a herdr layout's pane slots), per window: their terminal areas in window
    /// points. These size the panes' grids (cols/rows) instead of mmux's own layout, and take their mouse.
    #[serde(default)]
    pub hosted: BTreeMap<u64, Vec<HostedPane>>,
    /// herdr skins (`Intent::HerdrSkins`); `None` = the herdr engine never reported (no palette rows).
    #[serde(default)]
    pub herdr_skins: Option<Vec<HerdrSkin>>,
    /// Element frames reported by Swift: window → id → rect.
    pub frames: BTreeMap<u64, BTreeMap<String, RectF>>,
    /// Loaded inspector bodies, by [`resource_key`].
    #[serde(default)]
    pub contents: BTreeMap<String, ResourceBody>,
    /// Z8: last selection reported by the app.
    #[serde(default)]
    pub selection: Option<(Option<PaneRef>, String)>,
    /// Y3: Ghostty config (path, text) for the terminal settings.
    #[serde(default)]
    pub ghostty: Option<(String, String)>,
    /// Y4: tab id → (host, session) of session-scoped tabs restored/synced from the daemon.
    #[serde(default)]
    pub synced_tabs: BTreeMap<u64, (HostId, SessionId)>,
    /// `agents attach`: a pane on its way (its session is being attached) → (workspace, background).
    #[serde(skip)]
    pub pending_attach: BTreeMap<PaneRef, PendingAttach>,
    /// The relay tab / status item / toasts (docs/relay.html).
    #[serde(default, skip_serializing_if = "crate::relay::RelayModel::is_empty")]
    pub relay: crate::relay::RelayModel,
    /// Agents on every machine (harness/agents/CONTRACTS.md §6).
    #[serde(default, skip_serializing_if = "crate::agents::AgentsModel::is_empty")]
    pub agents: crate::agents::AgentsModel,
    /// Fleet apps: the Apps tab, panels, status items, consent (harness/apps/CONTRACTS.md §12).
    #[serde(default, skip_serializing_if = "crate::apps::AppsModel::is_empty")]
    pub apps: crate::apps::AppsModel,
    /// Paste progress toasts and the clipboard-bridge toggle (CONTRACTS §11).
    #[serde(default)]
    pub paste: crate::paste::PasteState,
    /// What macOS does with the app's notifications and Dock badge (`Intent::NativeStatus`; `ctl state` → `native`).
    #[serde(default)]
    pub native: NativeStatus,
    #[serde(skip)]
    pub active: ActiveConfig,
    #[serde(skip)]
    pub engine: Engine,
    #[serde(skip)]
    in_hook: bool,
    /// GH #29: sidebar rows by when they were last focused, most recent first: (row key as `session open`
    /// takes it, the pane focused in it). Feeds `session back-and-forth` and the `session switch` order.
    #[serde(skip)]
    session_mru: Vec<(String, PaneRef)>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

/// Workspace index order: 1..9 then a..z.
pub fn ws_order(i: &str) -> (u8, String) {
    if i.chars().all(|c| c.is_ascii_digit()) {
        (0, format!("{:>4}", i))
    } else {
        (1, i.to_string())
    }
}

/// `workspace 10` → `a`, `11` → `b` … (positions beyond 9 continue into letters).
pub fn ws_index(n: &str) -> Option<String> {
    let n = n.trim().to_ascii_lowercase();
    if let Ok(v) = n.parse::<u32>() {
        return match v {
            1..=9 => Some(v.to_string()),
            10..=35 => Some(((b'a' + (v - 10) as u8) as char).to_string()),
            _ => None,
        };
    }
    config::valid_ws_index(&n).then_some(n)
}

impl AppState {
    pub fn new() -> Self {
        let mut s = AppState {
            windows: vec![Window { id: WindowId(1), workspace: "1".into(), previous_workspace: None, viewport: Viewport::default() }],
            focused_window: 0,
            workspaces: BTreeMap::new(),
            hosts: BTreeMap::new(),
            host_meta: BTreeMap::new(),
            host_address: BTreeMap::new(),
            host_retry: BTreeMap::new(),
            text_field: None,
            picker: None,
            picker_catalog: Vec::new(),
            picker_recent: Vec::new(),
            panes: BTreeMap::new(),
            web_panes: BTreeMap::new(),
            web_reloads: BTreeMap::new(),
            sessions: vec![],
            focus: FocusArea::Pane,
            palette: PaletteState::default(),
            toasts: vec![],
            driving: None,
            connect: None,
            say: None,
            appearance: Appearance::Dark,
            sidebar_scroll: BTreeMap::new(),
            sidebar_foot: SidebarFootTab::default(),
            sidebar_foot_h: None,
            foot_sel: None,
            sidebar_visible: true,
            inspector_visible: true,
            git_panel_visible: false,
            pending_spawns: BTreeMap::new(),
            deferred: Default::default(),
            nvim_keep_focus: false,
            commands: Default::default(), // f62
            js_running: false, // f64
            hook_sheet: None,
            pair: None,
            say_seq: 0, // f62
            next_id: 1,
            now_ms: 0,
            history: History::default(),
            config_diagnostics: vec![],
            theme_sources: BTreeMap::new(),
            sizes: BTreeMap::new(),
            hosted: BTreeMap::new(),
            herdr_skins: None,
            frames: BTreeMap::new(),
            contents: BTreeMap::new(),
            selection: None,
            ghostty: None,
            synced_tabs: BTreeMap::new(),
            pending_attach: BTreeMap::new(),
            relay: Default::default(),
            agents: Default::default(),
            apps: Default::default(),
            paste: Default::default(),
            native: Default::default(),
            active: ActiveConfig::default(),
            engine: Engine::new(),
            in_hook: false,
            session_mru: Vec::new(),
        };
        s.ensure_ws("1");
        s
    }

    /// Reserve a spawn request id whose `PaneSpawned` lands at `placement` (I/O-layer
    /// spawns, e.g. the worktree "new task" flow).
    pub fn reserve_spawn(&mut self, placement: Placement) -> u64 {
        let r = self.alloc();
        self.pending_spawns.insert(r, placement);
        r
    }

    fn alloc(&mut self) -> u64 {
        let i = self.next_id;
        self.next_id += 1;
        i
    }

    fn ensure_configured_workspaces(&mut self) {
        for (idx, cfg) in &self.active.config.workspaces {
            let name = cfg.name.as_deref().unwrap_or(idx);
            let w = self.workspaces.entry(idx.clone()).or_insert_with(|| Workspace::empty(idx));
            if w.name == *idx {
                w.name = name.to_owned();
            }
        }
    }

    // Config supplies defaults. Strip them before reload or persistence so only
    // deliberate renames override the next config, including across restarts.
    fn clear_configured_names(config: &Config, workspaces: &mut BTreeMap<String, Workspace>) {
        for (idx, cfg) in &config.workspaces {
            if let Some(w) = workspaces.get_mut(idx) {
                if cfg.name.as_ref() == Some(&w.name) {
                    w.name.clone_from(idx);
                }
            }
        }
    }

    fn ensure_ws(&mut self, idx: &str) {
        if !self.workspaces.contains_key(idx) {
            self.workspaces.insert(idx.to_owned(), Workspace::empty(idx));
        }
    }

    pub fn window(&self) -> &Window {
        &self.windows[self.focused_window.min(self.windows.len() - 1)]
    }
    fn window_mut(&mut self) -> &mut Window {
        let i = self.focused_window.min(self.windows.len() - 1);
        &mut self.windows[i]
    }
    pub fn ws_index(&self) -> String {
        self.window().workspace.clone()
    }
    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspaces.get(&self.window().workspace)
    }
    fn workspace_mut(&mut self) -> Option<&mut Workspace> {
        let i = self.window().workspace.clone();
        self.workspaces.get_mut(&i)
    }
    pub fn tab(&self) -> Option<&Tab> {
        let w = self.workspace()?;
        w.tabs.get(w.active_tab)
    }
    fn tab_mut(&mut self) -> Option<&mut Tab> {
        let w = self.workspace_mut()?;
        let i = w.active_tab;
        w.tabs.get_mut(i)
    }
    pub fn focused_pane(&self) -> Option<PaneRef> {
        self.tab().map(|t| t.focused)
    }
    pub fn focused_info(&self) -> Option<&PaneInfo> {
        self.focused_pane().and_then(|p| self.panes.get(&p))
    }
    pub fn host_name(&self, h: HostId) -> String {
        if h == layout::WEB_HOST {
            return WEB_HOST_NAME.into();
        }
        self.hosts.get(&h).map(|x| x.name.clone()).unwrap_or_else(|| short(&h.to_string()))
    }
    pub fn host_by_name(&self, n: &str) -> Option<HostId> {
        self.hosts
            .values()
            .find(|h| h.name == n)
            .map(|h| h.id)
            .or_else(|| n.parse().ok().filter(|id| self.hosts.contains_key(id)))
            .or_else(|| (n == WEB_HOST_NAME).then_some(layout::WEB_HOST)) // `focus pane web/<id>`
    }
    pub fn keymap(&self) -> &Keymap {
        &self.active.keymap
    }
    pub fn theme(&self) -> &Theme {
        &self.active.theme
    }

    /// Machine colors, assigned in sidebar order (local Mac, then config order), so the
    /// mock's mbp/atlas/forge/prod-box get palette slots 0/1/2/3 in every theme.
    pub fn host_colors(&self) -> BTreeMap<HostId, Color> {
        let hosts: Vec<(HostId, String)> = self.hosts_in_order().into_iter().map(|h| (h.id, h.name.clone())).collect();
        let ov: BTreeMap<String, Color> = self.active.config.hosts.iter().filter_map(|(n, h)| h.color.map(|c| (n.clone(), c))).collect();
        theme::assign_host_colors_ordered(&self.active.theme, &hosts, &ov)
    }

    /// Picker rows for the current query / host chip, best first (max 8).
    pub fn picker_items(&self) -> Vec<&PickerEntry> {
        let Some(p) = &self.picker else { return vec![] };
        let (urls, query) = p.search();
        let n_catalog = self.picker_catalog.len();
        let mut seen = std::collections::BTreeSet::new();
        let mut v: Vec<(i64, usize, &PickerEntry)> = self
            .picker_catalog
            .iter()
            .chain(self.picker_recent.iter())
            .enumerate()
            .filter(|(_, e)| seen.insert((e.host_id, e.kind.clone(), e.uri.clone())))
            .filter(|(_, e)| p.host.is_none_or(|h| h == e.host_id))
            .filter(|(_, e)| self.hosts.get(&e.host_id).is_some_and(|h| h.state == ConnState::Connected))
            .filter_map(|(i, e)| {
                if urls && e.kind != "url" {
                    return None;
                }
                if query.is_empty() {
                    return Some((0, i, e));
                }
                [(&e.title, 0), (&e.path, 5), (&e.uri, 8)]
                    .into_iter()
                    .filter(|(t, _)| matches!(e.kind.as_str(), "file" | "page" | "log") || palette::strong_match(query, t))
                    // earlier hits rank higher (`design.md` before `Changes in design-review`)
                    .filter_map(|(t, pen)| {
                        let tl = t.to_lowercase();
                        let at = tl.find(&query.to_lowercase()).map(|b| tl[..b].chars().count() as i64).unwrap_or(0);
                        palette::fuzzy_score(query, t).map(|s| s - pen - at / 4)
                    })
                    .max()
                    .map(|s| (s, i, e))
            })
            .collect();
        // ties (every row, with no query): the focused pane's machine first, then what you most
        // likely came for — its Changes, then pages / files / logs, listening ports last
        let here = self.focused_pane().map(|p| p.host_id);
        let wt = self.focused_info().and_then(|i| i.worktree.clone());
        // (the focused pane's own Changes first; tabs you just closed right after Changes)
        let rank = |i: usize, e: &PickerEntry| {
            let k = match e.kind.as_str() {
                "diff" if Some(&e.uri) == wt.as_ref() => -1,
                _ if i >= n_catalog => 1,
                "diff" => 0,
                "page" => 2,
                "file" => 3,
                "log" => 4,
                "pr" => 5,
                _ => 6,
            };
            (Some(e.host_id) != here, k)
        };
        v.sort_by_key(|(score, i, e)| {
            (!query.is_empty() && e.kind == "url", std::cmp::Reverse(*score), rank(*i, e), *i)
        });
        v.into_iter().take(8).map(|x| x.2).collect()
    }

    fn picker_view(&self, color: &dyn Fn(HostId) -> Color) -> Option<PickerView> {
        // focus moving elsewhere (click on a pane, palette) hides it
        let p = self.picker.as_ref().filter(|_| self.focus == FocusArea::Picker)?;
        let items = self.picker_items();
        let selected = p.selected.min(items.len().saturating_sub(1));
        // active chip: the filter, else the machine of the selected row
        let active = p.host.or_else(|| items.get(selected).map(|e| e.host_id));
        Some(PickerView {
            id: "picker".into(),
            query: p.query.clone(),
            placeholder: "Open a diff, file, page or log…".into(),
            hosts: self
                .hosts_in_order()
                .into_iter()
                .filter(|h| h.state == ConnState::Connected)
                .map(|h| PickerHostView { id: h.name.clone(), name: h.name.clone(), color: color(h.id), active: Some(h.id) == active })
                .collect(),
            items: items
                .iter()
                .enumerate()
                .map(|(i, e)| PickerItemView {
                    id: format!("picker.item:{i}"),
                    icon: picker_icon(&e.kind).into(),
                    title: e.title.clone(),
                    path: e.path.clone(),
                    kind: e.kind.clone(),
                    host: self.host_name(e.host_id),
                    uri: e.uri.clone(),
                })
                .collect(),
            selected,
        })
    }

    /// Human description of acting on an element, for the driving line
    /// (`insp.tab:doc` → `opening design.html from forge`).
    pub fn describe_element(&self, el: &str) -> Option<String> {
        if el.starts_with("insp.tab:") {
            let vm = self.view();
            let t = vm.inspector.tabs.iter().find(|t| t.id == el)?;
            return Some(format!("opening {} from {}", t.title, t.host));
        }
        if let Some(p) = el.strip_prefix("sidebar.session:").and_then(|n| self.web_row_pane(n)) {
            return Some(format!("focusing {}", self.web_pane_title(self.web_panes.get(&p.pane_id).map(String::as_str).unwrap_or_default())));
        }
        if let Some(n) = el.strip_prefix("sidebar.session:") {
            return Some(format!("opening {n}"));
        }
        if let Some(i) = el.strip_prefix("sidebar.ws:") {
            return self.workspaces.get(i).map(|w| format!("switching to {}", w.name));
        }
        if let Some(p) = el.strip_prefix("pane:") {
            return Some(format!("focusing the {} pane", p.split('/').next().unwrap_or(p)));
        }
        None
    }

    /// Connector name of a host (config `[hosts.X] connector`, else `HostMeta`).
    pub fn host_connector(&self, h: &HostState) -> Option<String> {
        self.active.config.hosts.get(&h.name).and_then(|c| c.raw.get("connector")).and_then(|v| v.as_str()).map(str::to_string).or_else(|| h.connector.clone())
    }

    /// Connect sheet sub-line: `via corp connector · prod-box-17.internal`.
    pub fn connect_via(&self, host: HostId) -> Option<String> {
        let h = self.hosts.get(&host)?;
        let c = self.host_connector(h)?;
        let cfg = self.active.config.hosts.get(&h.name);
        let addr = self
            .host_address
            .get(&host)
            .cloned()
            .or_else(|| cfg.and_then(|c| c.raw.get("address").or_else(|| c.raw.get("hostname")).and_then(|v| v.as_str()).map(str::to_string)))
            .or_else(|| cfg.and_then(|c| c.ssh.clone()))
            .unwrap_or_else(|| h.name.clone());
        Some(format!("via {c} connector · {addr}"))
    }

    /// R-AUTOCONNECT: connect `name` at launch and retry it on its own?
    /// `[hosts.X] auto_connect`, else `[ui] auto_connect` (default true).
    pub fn host_auto_connect(&self, name: &str) -> bool {
        let c = &self.active.config;
        c.hosts.get(name).and_then(|h| h.auto_connect).unwrap_or(c.ui.auto_connect)
    }

    /// Sidebar right label + dimmed flag for a host.
    pub fn host_label(&self, h: &HostState) -> (String, bool) {
        // (a failed host says so, or when it retries, even while its sheet still shows the failure)
        if self.connect.as_ref().is_some_and(|c| c.host_id == h.id) && !matches!(h.state, ConnState::Connected | ConnState::Failed) {
            // V24 (mock `connect`): the host being connected stays in its machine color
            return ("connecting…".into(), false);
        }
        let connector = self
            .active
            .config
            .hosts
            .get(&h.name)
            .and_then(|c| c.raw.get("connector"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| h.connector.clone());
        match h.state {
            ConnState::Connected if h.local => ("local".into(), false),
            ConnState::Connected => {
                let base = h.latency_ms.map(|l| format!("{l} ms")).unwrap_or_else(|| "connected".into());
                (match &h.transport { Some(t) => format!("{base} · {t}"), None => base }, false)
            }
            ConnState::Connecting => ("connecting…".into(), true),
            ConnState::Reconnecting => ("reconnecting…".into(), true),
            ConnState::Disconnected | ConnState::Failed if self.host_retry.contains_key(&h.id) => {
                let note = &self.host_retry[&h.id];
                if note.starts_with("no daemon build for ") { return (note.clone(), true); }
                (connector.map(|c| format!("{c} · {note}")).unwrap_or_else(|| note.clone()), true)
            }
            ConnState::Disconnected | ConnState::Failed => match connector {
                Some(c) => (format!("{c} · signed out"), true),
                None if h.state == ConnState::Failed => ("failed".into(), true),
                None => ("offline".into(), true),
            },
        }
    }

    /// Workspace index a session is grouped under in the sidebar.
    pub fn session_workspace(&self, s: &SessionInfo) -> Option<String> {
        if let Some(w) = &s.workspace {
            if self.workspaces.contains_key(w) {
                return Some(w.clone());
            }
        }
        let mut wss: Vec<&Workspace> = self.workspaces.values().collect();
        wss.sort_by_key(|w| ws_order(&w.index));
        for w in &wss {
            for t in &w.tabs {
                for p in t.layout.leaves() {
                    if self.panes.get(&p).map(|i| i.session_id == Some(s.id) || i.session_name.as_deref() == Some(&s.name)).unwrap_or(false) {
                        return Some(w.index.clone());
                    }
                }
            }
        }
        // a workspace named like the session's repo (worktree dir `<repo>.worktrees/…` or `<repo>`)
        let repo = s.cwd.as_deref().map(|c| {
            let c = c.trim_end_matches('/');
            let base = c.rsplit('/').nth(if c.contains(".worktrees/") { 1 } else { 0 }).unwrap_or(c);
            base.trim_end_matches(".worktrees").to_string()
        });
        if let Some(r) = repo {
            if let Some(w) = wss.iter().find(|w| w.name == r) {
                return Some(w.index.clone());
            }
        }
        None
    }

    /// Pane header labels: (path, right).
    pub fn pane_header_labels(&self, info: &PaneInfo) -> (String, Option<String>) {
        let editor = info.kind == PaneKind::Nvim || matches!(info.program.as_deref(), Some("nvim" | "vim" | "hx" | "helix"));
        if editor {
            // mmux.nvim told us the buffer: `nvim · fanout.rs`
            if let Some(f) = info.nvim.as_ref().and_then(|n| n.file_name()) {
                let prog = info.program.clone().unwrap_or_else(|| "nvim".into());
                let dirty = if info.nvim.as_ref().is_some_and(|n| n.modified) { " ●" } else { "" };
                return (format!("{prog} · {f}{dirty}"), None);
            }
            let t = if info.title.is_empty() { info.program.clone().unwrap_or_default() } else { info.title.clone() };
            return (t, None);
        }
        let sess_branch = info.session_id.and_then(|id| self.sessions.iter().find(|s| s.id == id)).or_else(|| {
            info.session_name.as_deref().and_then(|n| self.sessions.iter().find(|s| s.name == n))
        }).and_then(|s| s.branch.clone());
        let right = match (&info.branch, sess_branch) {
            (Some(b), Some(sb)) if *b != sb && !info.title.is_empty() => Some(info.title.clone()),
            (Some(b), _) => Some(b.clone()),
            (None, _) => None,
        };
        (tilde(&info.cwd), right)
    }

    #[allow(clippy::too_many_arguments)]
    fn diff_body_view(
        &self,
        host_id: HostId,
        diff: &mmux_proto::methods::GitDiffResult,
        branch: Option<&str>,
        staged: bool,
        stats: &BTreeMap<String, (u32, u32)>,
        color: Color,
        cursor: Option<&str>,
        split: bool,
    ) -> DiffView {
        use mmux_proto::model::LineKind;
        let host = self.host_name(host_id);
        let mut files = Vec::new();
        let (mut ta, mut td) = (0u32, 0u32);
        for f in &diff.files {
            let (mut a, mut d) = (0u32, 0u32);
            let mut hunks = Vec::new();
            for h in &f.hunks {
                let lines = h
                    .lines
                    .iter()
                    .map(|l| {
                        let (kind, no) = match l.kind {
                            LineKind::Add => {
                                a += 1;
                                ("add", l.new_no)
                            }
                            LineKind::Del => {
                                d += 1;
                                ("del", None)
                            }
                            LineKind::Ctx => ("ctx", l.new_no),
                        };
                        DiffLineView { kind: kind.into(), no, old_no: l.old_no, text: l.text.trim_end_matches('\n').to_string() }
                    })
                    .collect();
                hunks.push(DiffHunkView {
                    id: format!("insp.diff.hunk:{}", h.id.0),
                    hunk: h.id.0.clone(),
                    header: h.header.clone(),
                    stage_id: format!("insp.diff.stage:{}", h.id.0),
                    lines,
                    old_start: h.old_start,
                    new_start: h.new_start,
                    selected: cursor.and_then(|c| c.strip_prefix("hunk:")) == Some(h.id.0.as_str()),
                    discard_id: format!("insp.diff.discard:{}", h.id.0),
                    unstage_id: format!("insp.diff.unstage:{}", h.id.0),
                    rows: if split { crate::diffrows::split_rows(&h.lines) } else { vec![] },
                });
            }
            if let Some((sa, sd)) = stats.get(&f.path) {
                (a, d) = (*sa, *sd);
            }
            ta += a;
            td += d;
            files.push(DiffFileView {
                id: format!("insp.diff.file:{}", f.path),
                path: f.path.clone(),
                status: serde_json::to_value(f.status).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(),
                added: a,
                deleted: d,
                binary: f.binary,
                hunks,
                old_path: f.old_path.clone(),
                selected: cursor.and_then(|c| c.strip_prefix("file:")) == Some(f.path.as_str()),
                stage_id: format!("insp.diff.file_stage:{}", f.path),
                discard_id: format!("insp.diff.file_discard:{}", f.path),
            });
        }
        let n = files.len();
        DiffView {
            header: match branch {
                Some(b) => format!("{host} · {b}"),
                None => host.clone(),
            },
            machine: MachineDot { name: host, color, off: self.host_off(host_id) },
            files_count: n,
            added: ta,
            deleted: td,
            // m2: a pane outside any worktree (or a clean one) reads as a quiet "No changes"
            summary: if n == 0 { "No changes".into() } else { format!("{n} file{} · +{ta} −{td}", if n == 1 { "" } else { "s" }) },
            // R2 m2/N11: nothing to stage → no live "Stage all"
            stage_all_id: if n == 0 { String::new() } else { "insp.diff.stage_all".into() },
            staged,
            files,
            layout: if split { "split".into() } else { "unified".into() },
            cursor: cursor.map(str::to_string),
            unstage_all_id: if n == 0 { String::new() } else { "insp.diff.unstage_all".into() },
        }
    }

    fn inspector_content(&self, t: &InspectorTab, color: Color) -> InspectorContentView {
        if t.resource.kind == crate::apps::APPS_KIND {
            return InspectorContentView::Apps(self.apps.view(self.now_ms));
        }
        if t.resource.kind == crate::apps::APP_PANEL_KIND {
            let (app, panel) = crate::apps::parse_panel_uri(&t.resource.uri).unwrap_or_default();
            let installed = self.apps.app(&app);
            let revision = installed.map(|a| a.tree.clone()).unwrap_or_default();
            let entry = installed.and_then(|a| a.panels.iter().find(|p| p.name == panel)).map(|p| p.entry.clone()).unwrap_or_default();
            return InspectorContentView::AppPanel { app, panel, entry, revision };
        }
        if t.resource.kind == crate::agents::AGENTS_KIND {
            return InspectorContentView::Agents(self.agents.view(self, self.agents.filter));
        }
        if t.resource.kind == crate::relay::RELAY_KIND {
            let fg = self.active.theme.foreground;
            let colors = self.host_colors();
            let by_name = |n: &str| self.host_by_name(n).and_then(|h| colors.get(&h).copied()).unwrap_or(fg);
            return InspectorContentView::Relay(self.relay.view(&by_name, self.now_ms));
        }
        let host = self.host_name(t.resource.host_id);
        let header = format!("{host} · {}", display_uri(&t.resource.kind, &t.resource.uri));
        match self.contents.get(&resource_key(t.resource.host_id, &t.resource.kind, &t.resource.uri)) {
            None | Some(ResourceBody::Loading) => InspectorContentView::Loading { header },
            Some(ResourceBody::Diff { diff, branch, staged, stats }) => {
                let split = self.workspace().map(|w| w.inspector.diff_layout == "split").unwrap_or(false);
                InspectorContentView::Diff(self.diff_body_view(t.resource.host_id, diff, branch.as_deref(), *staged, stats, color, t.cursor.as_deref(), split))
            }
            Some(ResourceBody::Text { mime, text }) => InspectorContentView::Text { header, mime: mime.clone(), text: text.clone() },
            Some(ResourceBody::Page { url, rev }) => InspectorContentView::Page { header, url: url.clone(), rev: *rev },
            Some(ResourceBody::Plugin { view }) => {
                let model = crate::pluginview::split_kind(&t.resource.kind).map(|(p, v)| crate::pluginview::normalize(&p, &v, view, None));
                InspectorContentView::Plugin { header, view: view.clone(), model }
            }
            Some(ResourceBody::Error { message }) => InspectorContentView::Error { header, message: message.clone() },
        }
    }
    /// A6 (§7 reconnect, §11/§12): the pane's liveness and its overlay line. Order: dead,
    /// exited, then the host's connection (reconnecting keeps the stale screen visible).
    pub fn pane_state_view(&self, host: HostId, info: &PaneInfo) -> PaneStateView {
        let hn = self.host_name(host);
        let st = |conn: &str, text: String, color: &str, alpha: f64| PaneStateView {
            conn: conn.into(),
            overlay: Some(text),
            overlay_color: Some(color.into()),
            content_alpha: alpha,
            actions: vec![],
        };
        // exited / dead: the next step, as live keys (⏎ restarts, the close binding closes)
        let actions = || {
            let close = self.active.keymap.display_binding(&Command::Pane(PaneCmd::Close)).unwrap_or_else(|| "pane close".into());
            vec![PaneAction { id: "pane.restart".into(), key: "⏎".into(), title: "restart".into() }, PaneAction { id: "pane.close".into(), key: close, title: "close".into() }]
        };
        if let Some(r) = &info.dead {
            let r = r.trim();
            let mut v = st("dead", if r.is_empty() { format!("pane lost on {hn}") } else { format!("pane lost · {r}") }, "err", 0.4);
            v.actions = actions();
            return v;
        }
        if info.exited {
            // the screen of a finished process is dimmed like a dead one (V5)
            let mut v = match (info.exit_code, info.exit_signal) {
                (_, Some(sig)) => st("exited", format!("killed · signal {sig}"), "err", 0.6),
                (Some(c), _) if c != 0 => st("exited", format!("exited · status {c}"), "err", 0.6),
                _ => st("exited", "exited".into(), "muted", 0.6),
            };
            v.actions = actions();
            return v;
        }
        match self.hosts.get(&host).map(|h| h.state) {
            Some(ConnState::Reconnecting) | Some(ConnState::Connecting) => st("reconnecting", format!("reconnecting to {hn}…"), "warn", 0.55),
            Some(ConnState::Disconnected) | Some(ConnState::Failed) => st("stale", format!("{hn} offline · last output"), "muted", 0.45),
            _ => PaneStateView::default(),
        }
    }

    /// V7: the host isn't connected (dims its machine color on every surface).
    /// Host shown dimmed: not connected and not on its way (R2 N2: `connecting` keeps the
    /// full color everywhere, matching the sidebar's `connecting…` row and the sheet).
    pub fn host_off(&self, h: HostId) -> bool {
        self.hosts.get(&h).is_some_and(|x| !matches!(x.state, ConnState::Connected | ConnState::Connecting))
    }

    /// M11: what an empty workspace says: its sessions (click one to open it) and the
    /// keys that put a pane here.
    pub fn empty_workspace_view(&self, ws: &str) -> EmptyView {
        let name = self.workspaces.get(ws).map(|w| w.name.clone()).unwrap_or_else(|| ws.to_string());
        // an unnamed workspace is called by its number: "No panes in workspace 1", not "in 1"
        let name = if name == ws { format!("workspace {ws}") } else { name };
        let mut sessions: Vec<&SessionInfo> = self.sessions.iter().filter(|s| self.session_workspace(s).as_deref() == Some(ws)).collect();
        sessions.dedup_by(|a, b| a.name == b.name);
        let detail = match sessions.len() {
            0 => "Split or open a tab to start a shell here.".to_string(),
            1 => format!("Session {} is listed in the sidebar · click it to open it here.", sessions[0].name),
            n => format!("{n} sessions are listed in the sidebar · click one to open it here."),
        };
        let km = &self.active.keymap;
        let mut hints = vec![];
        for (c, t) in [(Command::Split { dir: SplitDir::Right, host: None, cmd: None }, "split"), (Command::Session(SessionCmd::New { name: None, host: None }), "new session"), (Command::Palette, "commands")] {
            if let Some(k) = km.display_binding(&c) {
                hints.push(KeyHint { key: k, title: t.into(), command: Some(c.to_string()) });
            }
        }
        EmptyView { title: format!("No panes in {name}"), detail, hints }
    }

    pub fn host_color(&self, h: HostId) -> Color {
        self.host_colors().get(&h).copied().unwrap_or(self.active.theme.foreground)
    }

    // ---------------------------------------------------------------- geometry

    /// Pane area of a window in points and its cell geometry.
    pub fn chrome(&self, wi: usize) -> (CellGeom, RectF, Option<RectF>, Option<RectF>, RectF, RectF) {
        let w = &self.windows[wi];
        let vp = w.viewport;
        let mut x0 = 0.0;
        let mut x1 = vp.w;
        let right = self.active.config.ui.sidebar_position == config::SidebarPosition::Right;
        // M12: a narrow window (< NARROW_W) shrinks the sidebar and the inspector so the
        // panes keep a usable share; at the mock size nothing changes
        let narrow = vp.w < NARROW_W;
        let sw = if narrow { (vp.w * 0.24).clamp(150.0, metrics::SIDEBAR_W) } else { metrics::SIDEBAR_W };
        let mut sidebar = None;
        if self.sidebar_visible {
            if right {
                sidebar = Some(RectF { x: vp.w - sw, y: 0.0, w: sw, h: vp.h });
                x1 -= sw;
            } else {
                sidebar = Some(RectF { x: 0.0, y: 0.0, w: sw, h: vp.h });
                x0 += sw;
            }
        }
        let mut inspector = None;
        // the inspector shows only when its workspace has tabs; collapsed, it is a thin rail
        let insp_tabs = self.workspaces.get(&w.workspace).is_some_and(|ws| !ws.inspector.tabs.is_empty());
        if insp_tabs {
            let share = if narrow { 0.42 } else { 0.5 };
            let iw = if self.inspector_visible {
                metrics::INSPECTOR_W.min(((x1 - x0) * share).max(0.0))
            } else {
                metrics::INSPECTOR_RAIL_W
            };
            if right {
                inspector = Some(RectF { x: x0, y: 0.0, w: iw, h: vp.h - metrics::STATUS_H });
                x0 += iw;
            } else {
                inspector = Some(RectF { x: x1 - iw, y: 0.0, w: iw, h: vp.h - metrics::STATUS_H });
                x1 -= iw;
            }
        }
        // mock: the sidebar runs full height; the status bar spans the content side only
        let (sx0, sx1) = match sidebar {
            Some(sb) if right => (0.0, sb.x),
            Some(sb) => (sb.x + sb.w, vp.w),
            None => (0.0, vp.w),
        };
        let status = RectF { x: sx0, y: (vp.h - metrics::STATUS_H).max(0.0), w: (sx1 - sx0).max(0.0), h: metrics::STATUS_H };
        // Workspace › Session › Pane: sessions are switched from the sidebar, so no tab bar
        let tabs_h = 0.0;
        let tabs = RectF { x: x0, y: 0.0, w: (x1 - x0).max(0.0), h: tabs_h };
        let gap = self.active.config.ui.gaps;
        let area = RectF {
            x: x0 + gap,
            y: tabs_h + gap,
            w: (x1 - x0 - 2.0 * gap).max(0.0),
            h: (vp.h - metrics::STATUS_H - tabs_h - 2.0 * gap).max(0.0),
        };
        let g = CellGeom { origin_x: area.x, origin_y: area.y, width: area.w, height: area.h, cell_w: vp.cell_w, cell_h: vp.cell_h };
        (g, area, sidebar, inspector, status, tabs)
    }

    /// Pane geometry in points: (rect, header, term, cols, rows). The header is
    /// `PANE_HEADER_H` high; the terminal grid sits inside `PANE_PAD_X` side and
    /// `PANE_PAD_TOP` top padding, and cols/rows are what fits there (= the PTY size).
    pub fn pane_geom(g: &CellGeom, r: Rect) -> (RectF, RectF, RectF, u16, u16) {
        let rect = g.to_points(r);
        let hh = metrics::PANE_HEADER_H.min(rect.h);
        let header = RectF { x: rect.x, y: rect.y, w: rect.w, h: hh };
        let term = RectF {
            x: rect.x + metrics::PANE_PAD_X,
            y: rect.y + hh + metrics::PANE_PAD_TOP,
            w: (rect.w - 2.0 * metrics::PANE_PAD_X).max(0.0),
            h: (rect.h - hh - metrics::PANE_PAD_TOP).max(0.0),
        };
        let (cw, ch) = (g.cell_w.max(1e-6), g.cell_h.max(1e-6));
        let cols = (term.w / cw + 1e-6).floor().max(0.0) as u16;
        let rows = (term.h / ch + 1e-6).floor().max(0.0) as u16;
        (rect, header, term, cols, rows)
    }

    /// V12: `pane_geom` with Ghostty's `window-padding-x/y` (when set) in place of the
    /// default terminal inset, so cols/rows sent to the PTY match what Swift draws.
    pub fn pane_geom_t(&self, g: &CellGeom, r: Rect) -> (RectF, RectF, RectF, u16, u16) {
        let (px, py) = self.term_padding();
        if px.is_none() && py.is_none() {
            return Self::pane_geom(g, r);
        }
        let px = px.unwrap_or(metrics::PANE_PAD_X);
        let py = py.unwrap_or(metrics::PANE_PAD_TOP);
        let rect = g.to_points(r);
        let hh = metrics::PANE_HEADER_H.min(rect.h);
        let header = RectF { x: rect.x, y: rect.y, w: rect.w, h: hh };
        let term = RectF { x: rect.x + px, y: rect.y + hh + py, w: (rect.w - 2.0 * px).max(0.0), h: (rect.h - hh - 2.0 * py).max(0.0) };
        let (cw, ch) = (g.cell_w.max(1e-6), g.cell_h.max(1e-6));
        let cols = (term.w / cw + 1e-6).floor().max(0.0) as u16;
        let rows = (term.h / ch + 1e-6).floor().max(0.0) as u16;
        (rect, header, term, cols, rows)
    }

    /// Ghostty `window-padding-x/y` (points), if configured.
    pub fn term_padding(&self) -> (Option<f64>, Option<f64>) {
        let Some((p, t)) = self.ghostty.as_ref() else { return (None, None) };
        let ts = crate::ghostty::settings(Some((p.as_str(), t.as_str())), &self.active.config.font);
        (ts.window_padding_x, ts.window_padding_y)
    }

    /// M1: splitting the focused pane keeps every pane at least MIN_COLS × MIN_ROWS — in
    /// cells of the layout *and* in real terminal cols/rows of the two halves (both directions).
    pub fn split_fits(&self, dir: SplitDir) -> bool {
        let Some(t) = self.tab() else { return true };
        let wi = self.focused_window.min(self.windows.len() - 1);
        let cg = self.chrome(wi).0;
        let g = cg.grid();
        let mut l = t.layout.clone();
        let probe = PaneRef::new(t.focused.host_id, PaneId::new());
        if !l.split_pane(t.focused, probe, dir) {
            return true;
        }
        let (mc, mr) = l.min_size();
        if mc > g.w || mr > g.h {
            return false;
        }
        l.rects_focus(g, Some(probe)).into_iter().filter(|(p, _)| *p == probe || *p == t.focused).all(|(_, r)| {
            let (_, _, _, cols, rows) = self.pane_geom_t(&cg, r);
            cols as i32 >= layout::MIN_COLS && rows as i32 >= layout::MIN_ROWS
        })
    }

    /// A pane spawn for the current workspace (split or new tab) hasn't landed yet.
    pub fn spawn_in_flight(&self) -> bool {
        let ws = self.ws_index();
        self.pending_spawns.values().any(|p| match p {
            Placement::Split { workspace, .. } | Placement::NewTab { workspace } => *workspace == ws,
            Placement::Replace { .. } => false,
        })
    }

    /// Run deferred splits until one is in flight again.
    fn run_deferred(&mut self, fx: &mut Vec<Effect>) {
        while !self.spawn_in_flight() {
            let Some(c) = self.deferred.pop_front() else { break };
            fx.extend(self.run_inner(c));
        }
    }

    pub fn grid(&self) -> Rect {
        self.chrome(self.focused_window.min(self.windows.len() - 1)).0.grid()
    }

    /// (pane, cell rect) of the visible panes of a window's active tab (zoom aware).
    pub fn tab_rects(&self, wi: usize) -> Vec<(PaneRef, Rect)> {
        let g = self.chrome(wi).0.grid();
        let w = &self.windows[wi];
        let Some(ws) = self.workspaces.get(&w.workspace) else { return vec![] };
        let Some(t) = ws.tabs.get(ws.active_tab) else { return vec![] };
        if let Some(z) = t.zoomed {
            return vec![(z, g)];
        }
        t.layout.rects_focus(g, Some(t.focused))
    }

    // ---------------------------------------------------------------- focus

    fn set_focus_pane(&mut self, p: PaneRef, fx: &mut Vec<Effect>) {
        // find the pane in any workspace/tab; switch to it
        let mut loc = None;
        for (wi, ws) in &self.workspaces {
            for (ti, t) in ws.tabs.iter().enumerate() {
                if t.layout.contains(p) {
                    loc = Some((wi.clone(), ti));
                }
            }
        }
        let Some((wi, ti)) = loc else { return };
        if self.window().workspace != wi {
            self.switch_ws(&wi);
        }
        let now = self.now_ms;
        let changed = {
            let ws = self.workspace_mut().expect("ws");
            ws.active_tab = ti;
            ws.last_focused = now;
            let t = &mut ws.tabs[ti];
            let changed = t.focused != p;
            if changed {
                let old = t.focused;
                t.mru.retain(|x| *x != old && *x != p);
                t.mru.insert(0, old);
                t.mru.truncate(16);
                t.focused = p;
                if t.zoomed.is_some() {
                    t.zoomed = Some(p);
                }
            }
            changed
        };
        self.focus = FocusArea::Pane;
        if changed {
            fx.push(Effect::PaneFocused { pane: p });
            self.inspector_follow(fx);
            self.run_hook("on-focus-changed", fx);
        }
    }

    fn switch_ws(&mut self, idx: &str) {
        self.ensure_ws(idx);
        let cur = self.window().workspace.clone();
        if cur == idx {
            return;
        }
        let now = self.now_ms;
        let w = self.window_mut();
        w.previous_workspace = Some(cur.clone());
        w.workspace = idx.to_string();
        let window = w.id.0;
        self.sidebar_scroll.entry(window).or_default().0 = None;
        if let Some(ws) = self.workspaces.get_mut(idx) {
            ws.last_focused = now;
        }
        self.drop_if_phantom(&cur);
    }

    /// m4: leaving a workspace that was only visited (no tabs, no inspector tabs, no
    /// sessions, no name or config of its own, not on another window) removes it, so
    /// `⌃⌥9` doesn't leave an empty "9" in the sidebar.
    fn drop_if_phantom(&mut self, idx: &str) {
        let Some(w) = self.workspaces.get(idx) else { return };
        let phantom = w.tabs.is_empty()
            && w.inspector.tabs.is_empty()
            && w.name == w.index
            && !self.active.config.workspaces.contains_key(idx)
            && !self.windows.iter().any(|x| x.workspace == idx)
            && !self.sessions.iter().any(|x| x.workspace.as_deref() == Some(idx));
        if phantom {
            self.workspaces.remove(idx);
        }
    }


    /// Insert a pane per `pl` (new split or new tab) and focus it.
    fn place_pane(&mut self, pl: Placement, pane: PaneRef, fx: &mut Vec<Effect>) {
        self.panes.entry(pane).or_insert_with(|| PaneInfo { pane: Some(pane), ..Default::default() });
        match pl {
            Placement::Split { workspace, tab, target, dir } => {
                let ok = self
                    .workspaces
                    .get_mut(&workspace)
                    .and_then(|w| w.tabs.iter_mut().find(|t| t.id == tab))
                    .map(|t| {
                        let ok = t.layout.split_pane(target, pane, dir);
                        t.zoomed = None;
                        ok
                    })
                    .unwrap_or(false);
                if !ok {
                    let id = self.alloc();
                    self.ensure_ws(&workspace);
                    let w = self.workspaces.get_mut(&workspace).expect("ws");
                    w.tabs.push(Tab { id: TabId(id), name: format!("{}", w.tabs.len() + 1), layout: LayoutNode::leaf(pane), focused: pane, zoomed: None, mru: vec![] });
                }
            }
            Placement::NewTab { workspace } => {
                let id = self.alloc();
                self.ensure_ws(&workspace);
                let w = self.workspaces.get_mut(&workspace).expect("ws");
                w.tabs.push(Tab { id: TabId(id), name: format!("{}", w.tabs.len() + 1), layout: LayoutNode::leaf(pane), focused: pane, zoomed: None, mru: vec![] });
                w.active_tab = w.tabs.len() - 1;
            }
            Placement::Replace { target } => {
                let mut placed = false;
                for w in self.workspaces.values_mut() {
                    for t in w.tabs.iter_mut() {
                        if t.layout.replace(target, pane) {
                            placed = true;
                            if t.focused == target {
                                t.focused = pane;
                            }
                            if t.zoomed == Some(target) {
                                t.zoomed = Some(pane);
                            }
                            t.mru.retain(|x| *x != target);
                        }
                    }
                }
                if placed {
                    // carry the old pane's place in the sidebar (session) over
                    let old = self.panes.remove(&target);
                    if let (Some(o), Some(n)) = (old, self.panes.get_mut(&pane)) {
                        n.session_name = n.session_name.take().or(o.session_name);
                    }
                    self.sizes.remove(&target);
                    fx.push(Effect::ClosePane { pane: target });
                } else {
                    let ws = self.ws_index();
                    return self.place_pane(Placement::NewTab { workspace: ws }, pane, fx);
                }
            }
        }
        self.set_focus_pane(pane, fx);
    }

    /// f43: the Apps tab has the keyboard (inspector shown and focused, Apps the active tab): its keys are
    /// `[mode.apps.binding]` (mmux-ffi core.rs runs them before the keymap).
    pub fn apps_tab_keys(&self) -> bool { // f43
        self.inspector_visible // f43
            && matches!(self.focus, FocusArea::Inspector(_)) // f43
            && self.workspace().and_then(|ws| ws.inspector.tabs.get(ws.inspector.active)).is_some_and(|t| t.resource.kind == crate::apps::APPS_KIND) // f43
    } // f43

    /// GH #28: the sidebar footer's Agents list has the keyboard (`focus panel agents`): its keys are
    /// `[mode.agents.binding]` (mmux-ffi core.rs runs them before the keymap).
    pub fn agents_foot_keys(&self) -> bool {
        self.focus == FocusArea::Agents && self.sidebar_visible && self.sidebar_foot == SidebarFootTab::Agents
    }

    /// GH #28: the workspace whose tabs show `p`, as the sidebar group header's chip (index, colour, key).
    pub fn workspace_chip(&self, p: PaneRef) -> Option<WorkspaceChip> {
        let w = self.workspaces.values().filter(|w| w.tabs.iter().any(|t| t.layout.contains(p))).min_by_key(|w| ws_order(&w.index))?;
        Some(WorkspaceChip {
            index: w.index.clone(),
            name: w.name.clone(),
            color: self.active.config.workspaces.get(&w.index).and_then(|c| c.color),
            key: self.active.keymap.display_binding(&Command::Workspace(w.index.clone())),
        })
    }

    /// GH #28: the sidebar footer (tabs with counts, the Agents rows, the selection).
    fn sidebar_foot_view(&self, hosts: usize) -> SidebarFoot {
        let agents = self.agents.footer(self);
        let count = |st: mmux_proto::agents::AgentState| agents.iter().filter(|r| r.state == st).count();
        use mmux_proto::agents::AgentState as S;
        let n = [(S::Blocked, "◆"), (S::Working, "●"), (S::Done, "✓")].map(|(st, g)| (st, g, count(st)));
        let shown: Vec<String> = n.iter().filter(|x| x.2 > 0).map(|(_, g, c)| format!("{g}{c}")).collect();
        let idle = count(S::Idle);
        let agents_count = if !shown.is_empty() { shown.join(" ") } else if idle > 0 { format!("○{idle}") } else { String::new() };
        let top = n.iter().find(|x| x.2 > 0).map(|x| x.0);
        let tabs = SidebarFootTab::ALL
            .into_iter()
            .map(|t| SidebarFootTabView {
                id: format!("sidebar.foot.tab:{}", t.as_str()),
                tab: t,
                label: if t == SidebarFootTab::Agents { "Agents".into() } else { "Hosts".into() },
                count: if t == SidebarFootTab::Agents { agents_count.clone() } else if hosts > 0 { hosts.to_string() } else { String::new() },
                count_state: if t == SidebarFootTab::Agents { top } else { None },
                active: t == self.sidebar_foot,
            })
            .collect();
        let focused = self.focus == FocusArea::Agents && self.sidebar_foot == SidebarFootTab::Agents;
        let selected = self.foot_sel.as_ref().and_then(|k| agents.iter().find(|r| r.key == *k)).map(|r| r.id.clone());
        SidebarFoot {
            tab: self.sidebar_foot,
            tabs,
            empty: agents.is_empty().then(|| "No agents running".to_string()),
            agents,
            selected,
            focused,
            height: self.sidebar_foot_h,
        }
    }

    /// GH #28: `agents select +n|-n|<key>` on the footer's Agents list (wraps; a key or row id picks it).
    fn foot_select(&mut self, t: &str) -> bool {
        let rows = self.agents.footer(self);
        if rows.is_empty() {
            return true; // nothing to move over (j/k on "No agents running")
        }
        let cur = self.foot_sel.as_ref().and_then(|k| rows.iter().position(|r| r.key == *k));
        let n = rows.len() as i64;
        let i = match t.parse::<i64>() {
            Ok(d) if t.starts_with(['+', '-']) => match cur {
                Some(c) => (c as i64 + d).rem_euclid(n) as usize,
                None if d < 0 => rows.len() - 1,
                None => 0,
            },
            _ => match rows.iter().position(|r| r.key == t || r.id == t) {
                Some(i) => i,
                None => return false,
            },
        };
        self.foot_sel = Some(rows[i].key.clone());
        true
    }

    /// GH #28: open a footer row: focus its pane (switching workspace and tab), or attach a managed session
    /// no Mac workspace shows (`agents attach <id>`: into its machine's workspace, then focused).
    fn foot_open(&mut self, key: &str, fx: &mut Vec<Effect>) {
        let Some(r) = self.agents.footer(self).into_iter().find(|r| r.key == key) else {
            return self.toast(format!("agents: no agent `{key}`"), "error");
        };
        self.foot_sel = Some(r.key.clone());
        let c = match r.attach {
            Some(sid) => Command::Agents(AgentsCmd::Attach { session: sid, workspace: None, background: false, split: None }),
            None => Command::Agents(AgentsCmd::Focus(r.key)),
        };
        fx.extend(self.run_inner(c));
    }

    /// The active inspector tab when it is a loaded diff: (resource, cursor, diff, staged).
    pub fn active_diff(&self) -> Option<(Resource, Option<String>, mmux_proto::methods::GitDiffResult, bool)> {
        let ws = self.workspace()?;
        let t = ws.inspector.tabs.get(ws.inspector.active)?;
        if t.resource.kind != "diff" {
            return None;
        }
        match self.contents.get(&resource_key(t.resource.host_id, &t.resource.kind, &t.resource.uri))? {
            ResourceBody::Diff { diff, staged, .. } => Some((t.resource.clone(), t.cursor.clone(), diff.clone(), *staged)),
            _ => None,
        }
    }

    /// Diff cursor items in display order: `file:<path>`, then its `hunk:<id>`s.
    fn diff_items(diff: &mmux_proto::methods::GitDiffResult) -> Vec<String> {
        let mut v = vec![];
        for f in &diff.files {
            v.push(format!("file:{}", f.path));
            for h in &f.hunks {
                v.push(format!("hunk:{}", h.id.0));
            }
        }
        v
    }

    fn diff_select(&mut self, t: &str) {
        let Some((_, cur, diff, _)) = self.active_diff() else { return };
        let items = Self::diff_items(&diff);
        let next = match t {
            "next" | "prev" => {
                if items.is_empty() {
                    return;
                }
                let i = cur.and_then(|c| items.iter().position(|x| *x == c));
                let n = items.len();
                Some(match (i, t) {
                    (None, "next") => items[0].clone(),
                    (None, _) => items[n - 1].clone(),
                    (Some(i), "next") => items[(i + 1).min(n - 1)].clone(),
                    (Some(i), _) => items[i.saturating_sub(1)].clone(),
                })
            }
            t => Some(t.to_string()),
        };
        if let Some(ws) = self.workspace_mut() {
            let a = ws.inspector.active;
            if let Some(tab) = ws.inspector.tabs.get_mut(a) {
                tab.cursor = next;
            }
        }
    }

    /// Resolve the diff cursor to (file path, hunk) — default: the first hunk.
    fn diff_target(diff: &mmux_proto::methods::GitDiffResult, cur: Option<&str>) -> Option<(String, Option<mmux_proto::model::Hunk>)> {
        match cur {
            Some(c) if c.starts_with("file:") => {
                let p = &c[5..];
                diff.files.iter().find(|f| f.path == p).map(|f| (f.path.clone(), None))
            }
            Some(c) if c.starts_with("hunk:") => {
                let h = &c[5..];
                diff.files.iter().find_map(|f| f.hunks.iter().find(|x| x.id.0 == h).map(|x| (f.path.clone(), Some(x.clone()))))
            }
            _ => diff.files.first().map(|f| (f.path.clone(), f.hunks.first().cloned())),
        }
    }

    fn inspector_diff_context(&self) -> bool {
        self.inspector_visible && matches!(self.focus, FocusArea::Inspector(_) | FocusArea::GitPanel)
    }

    /// G8: hunk/file actions on the Changes tab → `Effect::GitApply`. False = not a
    /// diff context (the caller falls back to the plain git event).
    fn git_from_inspector(&mut self, g: &GitCmd, fx: &mut Vec<Effect>) -> bool {
        let all = matches!(g, GitCmd::StageAll | GitCmd::UnstageAll);
        if matches!(g, GitCmd::Commit { .. }) || !(all || self.inspector_diff_context()) {
            return false;
        }
        let Some((res, cur, diff, _)) = self.active_diff() else { return false };
        let (op, unit) = match g {
            GitCmd::Stage(u) => ("stage", Some(*u)),
            GitCmd::Unstage(u) => ("unstage", Some(*u)),
            GitCmd::Discard(u) => ("discard", Some(*u)),
            GitCmd::StageAll => ("stage", None),
            GitCmd::UnstageAll => ("unstage", None),
            GitCmd::Commit { .. } => return false,
        };
        let (paths, hunks) = match unit {
            None => (diff.files.iter().map(|f| f.path.clone()).collect(), vec![]),
            Some(u) => match Self::diff_target(&diff, cur.as_deref()) {
                None => {
                    self.toast("nothing to act on in this diff", "info");
                    return true;
                }
                Some((path, Some(h))) if u == GitUnit::Hunk => {
                    let _ = path;
                    (vec![], vec![h.id.0])
                }
                Some((path, _)) => (vec![path], vec![]),
            },
        };
        fx.push(Effect::GitApply { host_id: res.host_id, worktree: res.uri, op: op.into(), paths, hunks });
        true
    }

    /// N3: `nvim open [hunk|file]` with the Changes tab focused → nvim.open on its host.
    fn nvim_from_inspector(&mut self, u: Option<GitUnit>, fx: &mut Vec<Effect>) -> bool {
        if !self.inspector_diff_context() {
            return false;
        }
        let Some((res, cur, diff, _)) = self.active_diff() else { return false };
        let Some((path, hunk)) = Self::diff_target(&diff, cur.as_deref()) else { return false };
        let line = match (u, hunk) {
            (Some(GitUnit::File), _) | (_, None) => None,
            (_, Some(h)) => Some(crate::diffrows::hunk_open_line(&h)),
        };
        fx.push(Effect::NvimOpenPath { host_id: res.host_id, worktree: res.uri, path, line });
        true
    }

    /// Context passed to plugins (`command.context`, `view.render`).
    pub fn plugin_context(&self) -> serde_json::Value {
        let p = self.focused_pane();
        let i = self.focused_info();
        serde_json::json!({
            "host": p.map(|p| self.host_name(p.host_id)),
            "pane": p.map(|p| p.pane_id.to_string()),
            "worktree": i.and_then(|i| i.worktree.clone()),
            "cwd": i.map(|i| i.cwd.clone()),
        })
    }

    /// The active tab's plugin view model, if it is a loaded plugin view.
    pub fn active_plugin_view(&self) -> Option<(Resource, crate::pluginview::PluginViewModel)> {
        let ws = self.workspace()?;
        let t = ws.inspector.tabs.get(ws.inspector.active)?;
        let (plugin, view_id) = crate::pluginview::split_kind(&t.resource.kind)?;
        match self.contents.get(&resource_key(t.resource.host_id, &t.resource.kind, &t.resource.uri))? {
            ResourceBody::Plugin { view } => Some((t.resource.clone(), crate::pluginview::normalize(&plugin, &view_id, view, None))),
            _ => None,
        }
    }

    fn plugin_action(&mut self, n: usize, values: Option<&serde_json::Value>, fx: &mut Vec<Effect>) {
        let Some((res, m)) = self.active_plugin_view() else {
            self.toast("no plugin view is active", "warn");
            return;
        };
        let Some(a) = m.actions.get(n) else {
            self.toast(format!("plugin view has no action {n}"), "warn");
            return;
        };
        let mut context = self.plugin_context();
        context["view"] = serde_json::json!(m.view);
        context["resource"] = serde_json::json!(res.uri);
        fx.push(Effect::PluginCall {
            host_id: Some(res.host_id),
            plugin: m.plugin.clone(),
            command: a.command.clone(),
            args: crate::pluginview::action_args(a, values),
            context,
        });
    }

    /// Y4: tabs whose panes all live in one daemon session on one host:
    /// (host, session, tab id, tab name, layout, focused).
    pub fn session_tabs(&self) -> Vec<(HostId, SessionId, TabId, String, LayoutNode, PaneRef)> {
        let mut out = vec![];
        for ws in self.workspaces.values() {
            for t in &ws.tabs {
                // web panes are Mac-local: the session's layout is the tab's terminals only
                let Some(layout) = t.layout.without_web() else { continue };
                let leaves = layout.leaves();
                let Some(first) = leaves.first() else { continue };
                let sid = self.panes.get(first).and_then(|i| i.session_id);
                let Some(sid) = sid else { continue };
                if leaves.iter().all(|p| p.host_id == first.host_id && self.panes.get(p).and_then(|i| i.session_id) == Some(sid)) {
                    let focused = if t.focused.is_web() { layout.first_leaf() } else { t.focused };
                    out.push((first.host_id, sid, t.id, t.name.clone(), layout, focused));
                }
            }
        }
        out
    }

    fn session_layout_loaded(&mut self, host: HostId, session: SessionId, l: &crate::layoutsync::SessionLayout, fx: &mut Vec<Effect>) {
        let Some(node) = l.root.to_node(host, None) else { return };
        let focus = l.focused.map(|p| PaneRef::new(host, p)).filter(|p| node.contains(*p)).unwrap_or_else(|| node.first_leaf());
        for p in node.leaves() {
            let e = self.panes.entry(p).or_insert_with(|| PaneInfo { pane: Some(p), ..Default::default() });
            e.session_id = Some(session);
        }
        // an existing tab showing this session (synced before, or same panes)
        let existing = self.session_tabs().into_iter().find(|(h, s, ..)| *h == host && *s == session).map(|x| x.2).or_else(|| {
            self.synced_tabs.iter().find(|(_, v)| **v == (host, session)).map(|(k, _)| TabId(*k))
        });
        let mut found = false;
        if let Some(tid) = existing {
            for w in self.workspaces.values_mut() {
                if let Some(t) = w.tabs.iter_mut().find(|t| t.id == tid) {
                    // the session's layout has the terminals; this tab's web panes stay (to the right)
                    let webs: Vec<PaneRef> = t.layout.leaves().into_iter().filter(|p| p.is_web()).collect();
                    t.layout = node.clone();
                    for p in webs {
                        let last = *t.layout.leaves().last().expect("a layout has a leaf");
                        t.layout.split_pane(last, p, SplitDir::Right);
                    }
                    t.layout.normalize();
                    if !l.name.is_empty() {
                        t.name = l.name.clone();
                    }
                    if !t.layout.contains(t.focused) {
                        t.focused = focus;
                    }
                    t.zoomed = None;
                    found = true;
                }
            }
        }
        // `agents attach`: the workspace it asked for, and no focus change in the background
        let target = node.leaves().into_iter().find_map(|p| self.pending_attach.remove(&p));
        // its panes are already in a tab (one `--split` put them beside other panes): leave that tab be
        let shown = !found && node.leaves().iter().all(|p| self.all_panes().contains(p));
        // `--split`: into the asking pane's tab, beside it
        let beside = target.as_ref().and_then(|t| t.beside).filter(|_| !found && !shown);
        let split_into = beside.and_then(|(b, d)| self.workspaces.iter().find_map(|(k, w)| w.tabs.iter().position(|t| t.layout.contains(b)).map(|i| (k.clone(), i, b, d))));
        if found || shown {
            if target.as_ref().is_some_and(|t| !t.background) {
                self.set_focus_pane(focus, fx);
            }
        } else if let Some((ws, i, b, d)) = split_into {
            let background = target.as_ref().is_some_and(|t| t.background);
            let w = self.workspaces.get_mut(&ws).expect("ws");
            w.tabs[i].layout.split_with(b, node, d);
            w.tabs[i].layout.normalize();
            if !background {
                w.active_tab = i;
                if ws != self.ws_index() {
                    fx.extend(self.run_inner(Command::Workspace(ws)));
                }
                self.set_focus_pane(focus, fx);
            }
        } else {
            let target = target.map(|t| (t.ws, t.background));
            let id = self.alloc();
            let (ws, background) = target.unwrap_or_else(|| (self.ws_index(), false));
            self.ensure_ws(&ws);
            let w = self.workspaces.get_mut(&ws).expect("ws");
            let name = if l.name.is_empty() { format!("{}", w.tabs.len() + 1) } else { l.name.clone() };
            w.tabs.push(Tab { id: TabId(id), name, layout: node, focused: focus, zoomed: None, mru: vec![] });
            if !background {
                w.active_tab = w.tabs.len() - 1;
            }
            self.synced_tabs.insert(id, (host, session));
            if !background {
                if ws != self.ws_index() {
                    fx.extend(self.run_inner(Command::Workspace(ws)));
                }
                self.set_focus_pane(focus, fx);
            }
        }
    }

    /// GH #20: `session` ended on `host`. Its sidebar row goes, and every tab that showed only its
    /// panes closes (the tab `agents attach` made for an app's job); a tab that also holds other
    /// panes keeps its layout. Focus moves only when it was in a closed tab.
    fn session_ended(&mut self, host: HostId, session: SessionId, fx: &mut Vec<Effect>) {
        self.sessions.retain(|s| !(s.host_id == host && s.id == session));
        let before = self.focused_pane();
        let mut gone: Vec<PaneRef> = Vec::new();
        for ws in self.workspaces.values_mut() {
            let mut i = 0;
            while i < ws.tabs.len() {
                let t = &ws.tabs[i];
                let synced = self.synced_tabs.get(&t.id.0) == Some(&(host, session));
                let leaves = t.layout.leaves();
                let only_its = leaves.iter().all(|p| {
                    let sid = self.panes.get(p).and_then(|x| x.session_id);
                    p.host_id == host && (sid == Some(session) || (sid.is_none() && synced))
                });
                if !only_its {
                    i += 1;
                    continue;
                }
                let t = ws.tabs.remove(i);
                self.synced_tabs.remove(&t.id.0);
                gone.extend(leaves);
                if i < ws.active_tab {
                    ws.active_tab -= 1;
                }
                ws.active_tab = ws.active_tab.min(ws.tabs.len().saturating_sub(1));
            }
        }
        self.pending_attach.retain(|p, _| !gone.contains(p));
        for p in gone {
            self.panes.remove(&p);
            self.sizes.remove(&p);
            fx.push(Effect::DetachPane { pane: p });
        }
        let after = self.focused_pane();
        if after != before {
            if let Some(p) = after {
                fx.push(Effect::PaneFocused { pane: p });
            }
        }
    }

    // ---------------------------------------------------------------- inspector

    fn inspector_follow(&mut self, fx: &mut Vec<Effect>) {
        let Some(p) = self.focused_pane() else { return };
        let Some(wt) = self.panes.get(&p).and_then(|i| i.worktree.clone()) else { return };
        let Some(ws) = self.workspace_mut() else { return };
        let res = Resource { host_id: p.host_id, kind: "diff".into(), uri: wt };
        match ws.inspector.tabs.iter_mut().find(|t| t.follow && !t.pinned) {
            Some(t) => {
                if t.resource != res {
                    let old = std::mem::replace(&mut t.resource, res.clone());
                    fx.push(Effect::CloseResource { host_id: old.host_id, kind: old.kind, uri: old.uri });
                    fx.push(Effect::OpenResource { host_id: res.host_id, kind: res.kind, uri: res.uri });
                }
            }
            None => {
                if ws.inspector.tabs.iter().any(|t| t.follow) {
                    return; // a pinned Changes tab exists; don't add another
                }
                ws.inspector.tabs.insert(0, InspectorTab { resource: res.clone(), title: "Changes".into(), pinned: false, follow: true, cursor: None });
                if !ws.inspector.tabs.is_empty() && ws.inspector.tabs.len() > 1 {
                    ws.inspector.active += 1;
                }
                fx.push(Effect::OpenResource { host_id: res.host_id, kind: res.kind, uri: res.uri });
            }
        }
    }

    // ---------------------------------------------------------------- hooks

    fn run_hook(&mut self, name: &str, fx: &mut Vec<Effect>) {
        if self.in_hook {
            return;
        }
        let Some(cmds) = self.active.config.hooks.get(name).cloned() else { return };
        self.in_hook = true;
        for c in cmds {
            match command::parse_chain(&c.value) {
                Ok(v) => {
                    for cmd in v {
                        fx.extend(self.run(cmd));
                    }
                }
                Err(e) => self.toast(format!("hook {name}: {}", e.message), "error"),
            }
        }
        self.in_hook = false;
    }

    fn toast(&mut self, text: impl Into<String>, level: &str) {
        self.push_toast(text.into(), level, None);
    }

    /// Add a toast (M14): an identical one already up is replaced (moved to the end,
    /// new id → fresh expiry) instead of stacking; at most 5 stay up.
    pub fn push_toast(&mut self, text: String, level: &str, key: Option<String>) -> u64 {
        let id = self.alloc();
        self.toasts.retain(|t| !(t.text == text && t.level == level));
        if let Some(k) = &key {
            self.toasts.retain(|t| t.key.as_ref() != Some(k));
        }
        self.toasts.push(Toast { id, text, level: level.into(), key, action: None });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
        id
    }

    /// [`Self::push_toast`] with a button (`Show`, `Retry`); `key` replaces an older toast with the same key.
    pub fn push_toast_action(&mut self, text: String, level: &str, key: Option<String>, action: Option<crate::view::ToastAction>) -> u64 {
        let id = self.push_toast(text, level, key);
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
            t.action = action;
        }
        id
    }

    // ---------------------------------------------------------------- config

    fn load_config(&mut self, file: &str, text: &str, fx: &mut Vec<Effect>) {
        let (user, mut diags) = config::parse_config(file, text);
        let defaults = config::default_config();
        let Some(user) = user else {
            self.reject(diags, fx);
            return;
        };
        let (km, kd) = keymap::compile(&defaults, Some(&user));
        diags.extend(kd);
        let merged = config::merge_settings(&defaults, &user);
        let theme = match self.resolve_theme(&merged) {
            Ok(t) => Some(t),
            Err(e) => {
                diags.push(Diagnostic::error(user.theme_loc.clone().unwrap_or(config::Loc { file: file.into(), line: 1, col: 1 }), e));
                None
            }
        };
        if diags.iter().any(|d| d.is_error()) {
            self.reject(diags, fx);
            return;
        }
        // apply
        if !km.modes.contains_key(&self.engine.mode) {
            self.engine.set_mode("main");
        }
        self.engine.cancel();
        let first = self.active.generation == 0;
        if merged.ui.picker_scope != self.active.config.ui.picker_scope {
            self.picker_catalog.clear();
            if let Some(picker) = self.picker.as_mut() {
                picker.selected = 0;
                fx.push(Effect::ResourcePicker);
            }
        }
        Self::clear_configured_names(&self.active.config, &mut self.workspaces);
        self.active = ActiveConfig { config: merged, keymap: km, theme: theme.expect("checked"), generation: self.active.generation + 1 };
        self.ensure_configured_workspaces();
        if first {
            self.sidebar_visible = self.active.config.ui.sidebar_visible;
            self.inspector_visible = self.active.config.ui.inspector_visible;
        }
        self.config_diagnostics = diags;
        // M14: a valid config clears the stale "config has errors" toast
        self.toasts.retain(|t| t.key.as_deref() != Some("config"));
    }

    fn reject(&mut self, diags: Vec<Diagnostic>, fx: &mut Vec<Effect>) {
        let errs: Vec<&Diagnostic> = diags.iter().filter(|d| d.is_error()).collect();
        // m12: short and readable — file name (not the temp path), line, the message first
        let msg = match errs.first() {
            Some(d) => {
                let file = d.loc.file.rsplit('/').next().unwrap_or(&d.loc.file);
                let more = if errs.len() > 1 { format!(" (+{} more)", errs.len() - 1) } else { String::new() };
                // R2 m12: TOML errors are multi-line (source excerpt + caret); the toast keeps
                // the first line so file:line and "Kept the last good config" stay visible
                let first = d.message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("config error");
                let first = first.trim_end_matches(['.', ':']);
                format!("{first} — {file}:{}{more}. Kept the last good config.", d.loc.line)
            }
            None => "config rejected. Kept the last good config.".into(),
        };
        self.push_toast(msg.clone(), "error", Some("config".into()));
        if self.active.config.ui.toast == ToastDelivery::System {
            fx.push(Effect::Notify { text: msg });
        }
        self.config_diagnostics = diags;
    }

    fn resolve_theme(&self, c: &Config) -> Result<Theme, String> {
        let src = self.theme_sources.clone();
        theme::resolve_theme(&c.theme, self.appearance, &move |n: &str| src.get(n).cloned())
    }

    // ---------------------------------------------------------------- keys

    /// FFI `core.key_event`: run the keymap engine; consumed commands execute here.
    pub fn key_event(&mut self, ev: &KeyEvent, now_ms: u64) -> (KeyResult, Vec<Effect>) {
        self.now_ms = self.now_ms.max(now_ms);
        let mut fx = Vec::new();
        if self.driving.is_some() {
            self.driving = None;
            fx.push(Effect::StopAgent);
            if ev.to_chord(self.active.keymap.layout).is_some_and(|c| c == keys::Chord::plain(keys::Key::Esc)) {
                return (KeyResult::Consumed { commands: vec![] }, fx);
            }
        }
        let km = self.active.keymap.clone();
        let hints = self.engine.mode == PANE_HINTS_MODE;
        let r = {
            let mut eng = self.engine.clone();
            let r = {
                let ctx = StateCtx { s: self, ext: None };
                eng.key_event(&km, ev, &ctx, now_ms)
            };
            self.engine = eng;
            r
        };
        // GH #29: pane hints end on any key (tmux `display-panes`): a key the mode does not bind is swallowed and ends them
        if hints && self.engine.mode == PANE_HINTS_MODE && matches!(&r, KeyResult::Consumed { commands } if commands.is_empty()) {
            self.engine.set_mode("main");
        }
        if let KeyResult::Consumed { commands } = &r {
            for c in commands.clone() {
                // R2 N12: closing a tab that holds more than one pane asks, like the palette path
                if c == Command::Tab(TabCmd::Close) && self.tab().is_some_and(|t| t.layout.leaves().len() > 1) {
                    self.open_confirm(&["tab close".to_string()]);
                    break;
                }
                fx.extend(self.run_inner(c));
            }
        }
        // V6: an exited / dead pane takes no input — ⏎ restarts it, other keys are ignored
        let r = match r {
            KeyResult::Passthrough if self.focus == FocusArea::Pane && self.focused_info().is_some_and(|i| i.exited || i.dead.is_some()) => {
                if ev.to_chord(km.layout).is_some_and(|c| c == keys::Chord::plain(keys::Key::Enter)) {
                    let c = Command::Pane(PaneCmd::Respawn);
                    fx.extend(self.run_inner(c.clone()));
                    KeyResult::Consumed { commands: vec![c] }
                } else {
                    KeyResult::Consumed { commands: vec![] }
                }
            }
            r => r,
        };
        if let Some(at) = self.engine.next_deadline(&km) {
            let at = self.apps.next_deadline().map_or(at, |r| r.min(at)); // fu-ui: one tick timer: never push a later one over a Remove's undo deadline
            fx.push(Effect::ScheduleTick { at_ms: at });
        }
        self.finish(&mut fx);
        (r, fx)
    }

    // ---------------------------------------------------------------- commands

    /// Run one command (records history for `repeat` and palette ranking).
    pub fn run(&mut self, c: Command) -> Vec<Effect> {
        let c2 = self.engine.expand_repeat(vec![c]);
        let mut fx = Vec::new();
        for c in c2 {
            fx.extend(self.run_inner(c));
        }
        fx
    }

    fn workspace_host(&self) -> Option<&str> {
        self.active.config.workspaces.get(&self.window().workspace)?.host.as_deref()
    }

    fn host_for(&self, name: &Option<String>) -> Result<HostId, String> {
        if name.is_none() {
            if let Some(p) = self.focused_pane().filter(|p| !p.is_web()) {
                return Ok(p.host_id);
            }
        }
        if let Some(n) = name.as_deref().or_else(|| self.workspace_host()) {
            return self.host_by_name(n).filter(|id| *id != layout::WEB_HOST).ok_or_else(|| format!("unknown host `{n}`"));
        }
        self.hosts
            .values()
            .find(|h| h.local)
            .or_else(|| self.hosts.values().find(|h| h.state == ConnState::Connected))
            .map(|h| h.id)
            .ok_or_else(|| "no host connected".to_string())
    }

    fn spawn(&mut self, host: HostId, kind: PaneKind, cmd: Option<String>, placement: Placement) -> Effect {
        // h16: a new pane lands in the focused terminal's session when it is on that host (that session's tab
        // is where it shows; herdr maps space = session), not the host's first session
        let session = self.focused_pane().filter(|p| p.host_id == host).and_then(|p| self.pane_session(p));
        self.spawn_in(host, session, kind, cmd, placement)
    }

    fn spawn_in(&mut self, host: HostId, session: Option<String>, kind: PaneKind, cmd: Option<String>, placement: Placement) -> Effect {
        let req = self.alloc();
        let cwd = self.focused_info().filter(|_| self.focused_pane().is_some_and(|p| p.host_id == host)).map(|i| i.cwd.clone()).filter(|c| !c.is_empty());
        let cg = self.chrome(self.focused_window.min(self.windows.len() - 1)).0;
        let (_, _, _, cols, rows) = self.pane_geom_t(&cg, cg.grid());
        let argv = cmd.map(|c| vec!["/bin/sh".into(), "-c".into(), c]).unwrap_or_default();
        self.pending_spawns.insert(req, placement);
        Effect::SpawnPane { request: req, host_id: host, kind, cwd, argv, cols: cols.max(1), rows: rows.max(1), session }
    }

    /// The name of terminal `p`'s daemon session (its own record, else the host's session list).
    fn pane_session(&self, p: PaneRef) -> Option<String> {
        let i = self.panes.get(&p)?;
        let sid = i.session_id;
        self.sessions.iter().find(|s| s.host_id == p.host_id && Some(s.id) == sid).map(|s| s.name.clone()).or_else(|| i.session_name.clone())
    }

    /// GH #27: the session that owns tab `t`: its last focused terminal's ([`Tab::terminals_by_focus`]; a
    /// terminal whose session isn't known yet, e.g. one just spawned, is skipped). None for a tab without
    /// terminals (only web panes) or none of whose terminals has a session yet.
    /// An app's own session (`app:<app>…`, an agent it started and a workspace shows) owns a tab only when no
    /// terminal of the person's own sessions is in it: focusing the agent doesn't take the tab's panels.
    pub fn tab_owner(&self, t: &Tab) -> Option<(HostId, SessionId, String)> {
        let owners = t.terminals_by_focus().filter_map(|p| {
            let sid = self.panes.get(&p)?.session_id?;
            Some((p.host_id, sid, self.pane_session(p)?))
        });
        let (apps, own): (Vec<_>, Vec<_>) = owners.partition(|o| o.2.starts_with("app:"));
        own.into_iter().next().or_else(|| apps.into_iter().next())
    }

    /// GH #27: host and session for a pane split off the focused pane (`split`, `pane new`). A focused web
    /// pane has no session: in a tab with an owner session the new terminal joins that session on its host;
    /// in a web-only tab it starts a new session (named like `session new`), which then owns the tab. An
    /// explicit `--host` other than the owner's keeps the host's default session.
    fn split_target(&self, host: &Option<String>) -> Result<(HostId, Option<String>), String> {
        if self.focused_pane().is_some_and(|p| p.is_web()) {
            let owner = self.tab().and_then(|t| self.tab_owner(t));
            let h = match (host, &owner) {
                (None, Some((h, ..))) => *h,
                _ => self.host_for(host)?,
            };
            return Ok(match owner {
                Some((oh, _, name)) => (h, (oh == h).then_some(name)),
                None => (h, Some(self.free_session_name())),
            });
        }
        let h = self.host_for(host)?;
        Ok((h, self.focused_pane().filter(|p| p.host_id == h).and_then(|p| self.pane_session(p))))
    }

    /// The first free `shell`, `shell 2`, … (sidebar rows go by name).
    fn free_session_name(&self) -> String {
        let taken = |n: &str| self.sessions.iter().any(|s| s.name == n);
        (1..).map(|i| if i == 1 { "shell".to_string() } else { format!("shell {i}") }).find(|n| !taken(n)).expect("a free name")
    }

    fn resolve_pane_ref(&self, r: &str) -> Option<PaneRef> {
        let (h, p) = r.split_once(['/', ':'])?;
        let host = self.host_by_name(h).or_else(|| h.parse::<HostId>().ok())?; // f62: + `<HOST_ULID>/…` (element ids)
        let p = p.to_ascii_uppercase();
        let hits: Vec<PaneRef> = self.all_panes().into_iter().filter(|x| x.host_id == host && x.pane_id.to_string().starts_with(&p)).collect();
        (hits.len() == 1).then(|| hits[0])
    }

    /// All panes in layout order (workspace, tab, leaf).
    pub fn all_panes(&self) -> Vec<PaneRef> {
        let mut ws: Vec<&Workspace> = self.workspaces.values().collect();
        ws.sort_by_key(|w| ws_order(&w.index));
        ws.iter().flat_map(|w| w.tabs.iter().flat_map(|t| t.layout.leaves())).collect()
    }

    fn run_inner(&mut self, c: Command) -> Vec<Effect> {
        let mut fx = Vec::new();
        let area = self.grid();
        if self.run_f62(&c, &mut fx) {
            return fx; // f62: the commands of CONTRACTS §19 (registry.rs routes and field modes)
        }
        match c {
            Command::Focus(t) => match t {
                FocusTarget::Dir(d) => {
                    if let Some(tab) = self.tab() {
                        if tab.zoomed.is_none() {
                            if let Some(n) = tab.layout.neighbor(area, tab.focused, d, &tab.mru) {
                                self.set_focus_pane(n, &mut fx);
                            }
                        }
                    }
                }
                FocusTarget::Next | FocusTarget::Prev => {
                    if let Some(tab) = self.tab() {
                        let l = tab.layout.leaves();
                        if let Some(i) = l.iter().position(|p| *p == tab.focused) {
                            let n = l.len();
                            let j = if t == FocusTarget::Next { (i + 1) % n } else { (i + n - 1) % n };
                            let p = l[j];
                            self.set_focus_pane(p, &mut fx);
                        }
                    }
                }
                FocusTarget::Last => {
                    if let Some(p) = self.tab().and_then(|t| t.mru.iter().copied().find(|p| t.layout.contains(*p))) {
                        self.set_focus_pane(p, &mut fx);
                    }
                }
                FocusTarget::Pane(r) => match self.resolve_pane_ref(&r) {
                    Some(p) => self.set_focus_pane(p, &mut fx),
                    None => self.toast(format!("no pane `{r}`"), "error"),
                },
                FocusTarget::Panel(n) => match FocusArea::parse(&n) {
                    Some(a) => {
                        if matches!(a, FocusArea::GitPanel) {
                            self.git_panel_visible = true;
                        }
                        // GH #28: the footer's Agents list: shown, on its tab, a row selected (the first that needs you)
                        if matches!(a, FocusArea::Agents) {
                            self.sidebar_visible = true;
                            self.sidebar_foot = SidebarFootTab::Agents;
                            if !self.foot_sel.as_ref().is_some_and(|k| self.agents.footer(self).iter().any(|r| r.key == *k)) {
                                self.foot_sel = self.agents.footer(self).first().map(|r| r.key.clone());
                            }
                        }
                        if matches!(a, FocusArea::Inspector(_)) {
                            self.inspector_visible = true;
                        }
                        self.focus = a;
                    }
                    None => self.toast(format!("no panel `{n}`"), "error"),
                },
                FocusTarget::AgentNext | FocusTarget::AgentPrev => {
                    let all = self.all_panes();
                    let agents: Vec<PaneRef> = all.iter().copied().filter(|p| self.panes.get(p).is_some_and(|i| i.agent)).collect();
                    if !agents.is_empty() {
                        let cur = self.focused_pane().and_then(|f| all.iter().position(|p| *p == f));
                        let pick = match (t, cur) {
                            (FocusTarget::AgentNext, Some(ci)) => agents.iter().copied().find(|p| all.iter().position(|x| x == p) > Some(ci)).unwrap_or(agents[0]),
                            (_, Some(ci)) => agents.iter().rev().copied().find(|p| all.iter().position(|x| x == p) < Some(ci)).unwrap_or(*agents.last().expect("nonempty")),
                            _ => agents[0],
                        };
                        self.set_focus_pane(pick, &mut fx);
                    }
                }
                // GH #29: pane hints are a one-shot key mode: the view numbers the panes while it is on
                FocusTarget::Hints => match self.tab() {
                    Some(t) if t.layout.leaves().len() > 1 => self.engine.set_mode(PANE_HINTS_MODE),
                    _ => {}
                },
                FocusTarget::Index(n) => {
                    if self.engine.mode == PANE_HINTS_MODE {
                        self.engine.set_mode("main");
                    }
                    if let Some(p) = self.tab().and_then(|t| t.layout.leaves().get(n - 1).copied()) {
                        self.set_focus_pane(p, &mut fx);
                    }
                }
            },
            Command::Move(d) => self.edit_layout(|l, f, _| l.move_pane(f, d)),
            Command::Swap(d) => {
                if let Some(tab) = self.tab_mut() {
                    if let Some(n) = tab.layout.neighbor(area, tab.focused, d, &[]) {
                        let f = tab.focused;
                        tab.layout.swap_panes(f, n);
                        tab.zoomed = None;
                    }
                }
            }
            Command::JoinWith(d) => self.edit_layout(|l, f, a| l.join_with(a, f, d)),
            Command::Split { dir, host, cmd } if self.spawn_in_flight() => {
                self.deferred.push_back(Command::Split { dir, host, cmd });
            }
            Command::Split { dir, host, cmd } => match self.split_target(&host) {
                Ok(_) if !self.split_fits(dir) => {
                    self.toast("no room to split this pane — close or zoom one first", "warn");
                }
                Ok((h, session)) => {
                    let ws = self.ws_index();
                    let placement = match self.tab() {
                        Some(t) => Placement::Split { workspace: ws, tab: t.id, target: t.focused, dir },
                        None => Placement::NewTab { workspace: ws },
                    };
                    let kind = if cmd.is_some() { PaneKind::Command } else { PaneKind::Shell };
                    fx.push(self.spawn_in(h, session, kind, cmd, placement));
                }
                Err(e) => self.toast(e, "error"),
            },
            Command::Resize { target, amount } => match target {
                ResizeTarget::Dir(d) => self.edit_layout(|l, f, a| l.resize_dir(a, f, d, amount)),
                ResizeTarget::Smart => self.edit_layout(|l, f, a| l.resize_smart(a, f, amount)),
                ResizeTarget::SmartOpposite => {
                    // resize along the opposite axis of the parent: grow/shrink via the grandparent
                    self.edit_layout(|l, f, a| {
                        let Some((axis, _)) = l.parent_layout(f) else { return false };
                        let d = match axis {
                            layout::Axis::H => {
                                if amount >= 0 {
                                    Dir::Down
                                } else {
                                    Dir::Up
                                }
                            }
                            layout::Axis::V => {
                                if amount >= 0 {
                                    Dir::Right
                                } else {
                                    Dir::Left
                                }
                            }
                        };
                        l.resize_dir(a, f, d, amount.abs())
                    })
                }
            },
            Command::BalanceSizes => self.edit_layout(|l, _, _| {
                l.balance();
                true
            }),
            Command::Zoom => {
                if let Some(t) = self.tab_mut() {
                    t.zoomed = if t.zoomed.is_some() { None } else { Some(t.focused) };
                }
            }
            Command::FlattenTab => self.edit_layout(|l, _, _| {
                l.flatten(layout::Axis::H);
                true
            }),
            Command::Layout(args) => self.edit_layout(|l, f, _| {
                let Some((axis, acc)) = l.parent_layout(f) else { return false };
                for a in &args {
                    let (ax, ac) = a.effect();
                    let differs = ax.is_some_and(|x| x != axis) || ac.is_some_and(|x| x != acc);
                    if differs {
                        return l.set_parent_layout(f, ax, ac);
                    }
                }
                false
            }),
            Command::Workspace(n) => match ws_index(&n).or_else(|| self.workspaces.values().find(|w| w.name == n).map(|w| w.index.clone())) {
                Some(i) => {
                    self.switch_ws(&i);
                    if let Some(p) = self.focused_pane() {
                        fx.push(Effect::PaneFocused { pane: p });
                    }
                    self.inspector_follow(&mut fx);
                    self.run_hook("on-focus-changed", &mut fx);
                }
                None => self.toast(format!("no workspace `{n}` (1..9, a..z)"), "error"),
            },
            Command::WorkspaceBackAndForth => {
                if let Some(p) = self.window().previous_workspace.clone() {
                    self.switch_ws(&p);
                }
            }
            Command::WorkspaceRename(None) => {
                let ws = self.ws_index();
                let cur = self.workspaces.get(&ws).map(|w| w.name.clone()).unwrap_or_default();
                let shown = if cur == ws { format!("workspace {ws}") } else { cur };
                self.open_prompt("Rename workspace", "workspace rename", &format!("New name for {shown}"));
            }
            Command::WorkspaceRename(Some(n)) => {
                let ws = self.ws_index();
                self.ensure_ws(&ws);
                if let Some(w) = self.workspaces.get_mut(&ws) {
                    let n = n.trim();
                    // an empty name goes back to the number ("Workspace 1")
                    w.name = if n.is_empty() { ws.clone() } else { n.to_string() };
                }
            }
            Command::MovePaneToWorkspace(n) => {
                let Some(target) = ws_index(&n) else {
                    self.toast(format!("no workspace `{n}`"), "error");
                    return fx;
                };
                if target == self.ws_index() {
                    return fx;
                }
                let Some(p) = self.focused_pane() else { return fx };
                self.remove_pane_from_layout(p);
                self.ensure_ws(&target);
                let id = self.alloc();
                let ws = self.workspaces.get_mut(&target).expect("ws");
                match ws.tabs.get_mut(ws.active_tab) {
                    Some(t) => {
                        let f = t.focused;
                        t.layout.split_pane(f, p, SplitDir::Right);
                        t.layout.normalize();
                    }
                    None => {
                        ws.tabs.push(Tab { id: TabId(id), name: format!("{}", ws.tabs.len() + 1), layout: LayoutNode::leaf(p), focused: p, zoomed: None, mru: vec![] });
                        ws.active_tab = ws.tabs.len() - 1;
                    }
                }
            }
            Command::Tab(t) => self.tab_cmd(t, &mut fx),
            Command::Pane(p) => self.pane_cmd(p, &mut fx),
            Command::Session(s) => match s {
                SessionCmd::New { name, host } => self.new_session(name, host, &mut fx),
                SessionCmd::Attach(name) => match self.host_for(&None) {
                    Ok(h) => fx.push(Effect::SessionAttach { host_id: h, name }),
                    Err(e) => self.toast(e, "error"),
                },
                SessionCmd::Rename(None) => self.rename_session_prompt("session rename"),
                SessionCmd::Rename(Some(name)) => {
                    if let Some(p) = self.focused_pane() {
                        let sid = self.panes.get(&p).and_then(|i| i.session_id);
                        fx.push(Effect::SessionRename { host_id: p.host_id, session: sid, name });
                    }
                }
                SessionCmd::Open(_) => {} // f62: run_f62
                SessionCmd::Select(n) => match self.current_group_rows().get(n - 1) {
                    Some((key, _)) => self.session_open(&key.clone(), &mut fx),
                    None => self.toast(format!("no session {n} in this workspace"), "info"),
                },
                SessionCmd::Switch => self.session_switch_open(),
                SessionCmd::BackAndForth => self.session_back_and_forth(&mut fx),
            },
            Command::SendKeys(k) => {
                if let (Some(p), Ok(chords)) = (self.focused_pane(), keys::parse_ctl_keys(&k)) {
                    let bytes: Vec<u8> = chords.iter().flat_map(|c| c.legacy_bytes()).collect();
                    fx.push(Effect::SendInput { pane: p, bytes });
                }
            }
            Command::SendPrefix => {
                if let Some(p) = self.focused_pane() {
                    fx.push(Effect::SendInput { pane: p, bytes: self.active.keymap.prefix.legacy_bytes() });
                }
            }
            // M10: no branch yet → ask for it in the palette, then run with --branch
            Command::WorktreeNew { branch: None, base, prompt: true } => {
                let cmd = match base {
                    Some(b) => format!("worktree new --base {} --branch", command::quote_arg(&b)),
                    None => "worktree new --branch".into(),
                };
                self.open_prompt("New worktree", &cmd, "Branch for the new worktree");
            }
            Command::WorktreeNew { branch: None, prompt: false, .. } => self.toast("worktree new: --branch is required (or --prompt)", "error"),
            Command::WorktreeNew { branch, base, prompt } => match self.host_for(&None) {
                Ok(h) => {
                    // the pane's directory (the daemon resolves its repo); `worktree` may be an id
                    let cwd = self.focused_info().map(|i| if i.cwd.is_empty() { i.worktree.clone().unwrap_or_default() } else { i.cwd.clone() }).unwrap_or_default();
                    fx.push(Effect::WorktreeNew { host_id: h, cwd, branch, base, prompt });
                }
                Err(e) => self.toast(e, "error"),
            },
            Command::Git(g) if self.git_from_inspector(&g, &mut fx) => {}
            Command::Git(g) => {
                let host = self.focused_pane().map(|p| p.host_id);
                if let Some(h) = host {
                    let s = Command::Git(g.clone()).to_string();
                    fx.push(Effect::Git { host_id: h, pane: self.focused_pane(), focus: self.focus.name(), command: s });
                }
                if let GitCmd::Commit { prompt: true, message: None } = g {
                    self.open_prompt("Commit", "git commit --message", "Commit message");
                }
            }
            Command::NvimOpen(u) if self.nvim_from_inspector(u, &mut fx) => {}
            Command::NvimOpen(u) => {
                if let Some(p) = self.focused_pane() {
                    fx.push(Effect::NvimOpen {
                        host_id: p.host_id,
                        pane: Some(p),
                        unit: u.map(|u| if u == GitUnit::Hunk { "hunk".into() } else { "file".into() }),
                    });
                }
            }
            Command::Palette => self.palette_open(),
            Command::SidebarFooter(_) => {} // GH #28: run_f62
            Command::PanelToggle(n) => match n.as_str() {
                "sidebar" => self.sidebar_visible = !self.sidebar_visible,
                "inspector" => self.inspector_visible = !self.inspector_visible,
                "git" | "git-panel" => {
                    self.git_panel_visible = !self.git_panel_visible;
                    if !self.git_panel_visible && self.focus == FocusArea::GitPanel {
                        self.focus = FocusArea::Pane;
                    }
                }
                o => self.toast(format!("no panel `{o}`"), "error"),
            },
            Command::Mode(m) if crate::registry::is_field_mode(&m) => self.toast(format!("mode {m} holds the keys of an open popover or sheet; bind keys in [mode.{m}.binding]"), "error"), // f62
            Command::Mode(m) => {
                if m == "resize" && self.focused_pane().is_none() {
                    // m9: nothing to resize
                    self.engine.set_mode("main");
                    self.toast("no panes to resize", "info");
                } else if self.active.keymap.modes.contains_key(&m) {
                    self.engine.set_mode(&m);
                } else {
                    self.toast(format!("no mode `{m}`"), "error");
                }
            }
            Command::ReloadConfig => fx.push(Effect::ReloadConfig),
            Command::InstallCli => fx.push(Effect::InstallCli),
            Command::Herdr(args) => fx.push(Effect::Herdr { args }),
            Command::ExecAndForget(s) => fx.push(Effect::RunShell { command: s }),
            Command::System(e) => fx.push(Effect::SystemEvent { event: e }),
            Command::Notify(t) => match self.active.config.ui.toast {
                ToastDelivery::App => self.toast(t, "info"),
                ToastDelivery::System => fx.push(Effect::Notify { text: t }),
                ToastDelivery::Off => {}
            },
            Command::Say(t) => {
                self.say_seq += 1; // f62: a newer say wins over a pending --ttl
                self.say = (!t.is_empty()).then_some(t); // f62: `say --clear`
            }
            Command::Plugin { id, cmd, args } => {
                let context = self.plugin_context();
                let host_id = self.focused_pane().map(|p| p.host_id);
                fx.push(Effect::PluginCall { host_id, command: format!("{id}.{cmd}"), plugin: id, args: serde_json::json!(args), context });
            }
            Command::Inspector(i) => self.inspector_cmd(i, &mut fx),
            Command::Relay(r) => match r {
                RelayCmd::Open => match self.hosts.values().find(|h| h.local).or_else(|| self.hosts.values().next()).map(|h| h.id) {
                    Some(h) => self.inspector_open(h, crate::relay::RELAY_KIND.into(), crate::relay::RELAY_URI.into(), Some("Relay".into()), &mut fx),
                    None => self.toast("relay: no machine yet", "error"),
                },
                RelayCmd::KillBridge(id) => fx.push(Effect::RelayKillBridge { id }),
                RelayCmd::Config => fx.push(Effect::RelayOpenConfig),
            },
            Command::Agents(a) => match a {
                AgentsCmd::Open => match self.hosts.values().find(|h| h.local).or_else(|| self.hosts.values().next()).map(|h| h.id) {
                    Some(h) => {
                        self.inspector_open(h, crate::agents::AGENTS_KIND.into(), crate::agents::AGENTS_URI.into(), Some("Agents".into()), &mut fx);
                        self.focus = FocusArea::Inspector(crate::agents::AGENTS_KIND.into()); // a17: ↑/↓/Enter work at once
                    }
                    None => self.toast("agents: no machine yet", "error"),
                },
                AgentsCmd::Next => match self.agents.next_target(self.focused_pane()) {
                    Some(p) => self.set_focus_pane(p, &mut fx),
                    None => self.toast("no agent needs you", "info"),
                },
                AgentsCmd::Alerts(on) => {
                    let on = self.agents.set_alerts(on);
                    self.toast(if on { "agent alerts on" } else { "agent alerts off" }, "info");
                }
                AgentsCmd::Release(sid) => match self.agents.sessions.call(&sid, "agents.release", serde_json::json!({"session": sid})) { // f52
                    Ok(e) => fx.push(e), // f52
                    Err(e) => self.toast(e, "error"), // f52
                }, // f52
                AgentsCmd::Tag(sid, kv) if kv.is_empty() => { // f52: ask for the tags
                    let what = self.agents.sessions.find(&sid).map(|(_, s)| s.harness.clone()).unwrap_or_else(|| "agent".into()); // f52
                    self.open_prompt(&format!("Tag this {what} session"), &format!("agents tag {sid}"), "key=value (several: space between)"); // f52
                } // f52
                AgentsCmd::Tag(sid, kv) => match crate::agent_sessions::AgentSessions::parse_tags(&kv).and_then(|set| self.agents.sessions.call(&sid, "agents.tag", serde_json::json!({"session": sid, "set": set}))) { // f52
                    Ok(e) => fx.push(e), // f52
                    Err(e) => self.toast(e, "error"), // f52
                }, // f52
                AgentsCmd::Untag(sid, ks) => match self.agents.sessions.call(&sid, "agents.tag", serde_json::json!({"session": sid, "remove": ks})) { // f52
                    Ok(e) => fx.push(e), // f52
                    Err(e) => self.toast(e, "error"), // f52
                }, // f52
                AgentsCmd::TagFilter(t) => self.agents.sessions.tag_filter = t.map(|t| { let (k, v) = t.split_once('=').unwrap_or((&t, "*")); (k.to_owned(), v.to_owned()) }), // f52
                AgentsCmd::Focus(_) | AgentsCmd::Filter(_) | AgentsCmd::Attach { .. } | AgentsCmd::Select(_) | AgentsCmd::Enter(_) => {} // f62: run_f62
            },
            Command::Apps(a) => match a {
                AppsCmd::Open => match self.hosts.values().find(|h| h.local).or_else(|| self.hosts.values().next()).map(|h| h.id) {
                    Some(h) => self.inspector_open(h, crate::apps::APPS_KIND.into(), crate::apps::APPS_URI.into(), Some("Apps".into()), &mut fx),
                    None => self.toast("apps: no machine yet", "error"),
                },
                // stub: f33 (target validation, row state)
                AppsCmd::Restart(app) => fx.push(Effect::AppAction { app, action: "restart".into(), target: None }),
                AppsCmd::Rollback(app) => fx.push(Effect::AppAction { app, action: "rollback".into(), target: None }),
                AppsCmd::Logs(t) => {
                    let (app, target) = match t.split_once('/') {
                        Some((a, r)) => (a.to_owned(), Some(r.to_owned())),
                        None => (t, None),
                    };
                    fx.push(Effect::AppAction { app, action: "logs".into(), target });
                }
                AppsCmd::Rm(_) | AppsCmd::Panel(_) | AppsCmd::Consent(_) => {} // f62: run_f62
                AppsCmd::Select(_) | AppsCmd::Toggle(_) | AppsCmd::Enter | AppsCmd::Ask(..) | AppsCmd::Cancel | AppsCmd::Back | AppsCmd::RmUndoable(_) | AppsCmd::Undo(_) => {} // f43: run_f62 (fu-ui: + RmUndoable, Undo)
                AppsCmd::Settings(_) | AppsCmd::Scope(..) | AppsCmd::Edit(_) | AppsCmd::Set(..) | AppsCmd::Unset(..) => {} // live settings: run_f62
            },
            Command::Paste(PasteCmd::Image) => fx.push(Effect::PasteImage { pane: self.focused_pane() }),
            Command::Paste(PasteCmd::ClipboardBridge(on)) => {
                self.paste.bridge = Some(on);
                self.toast(if on { "clipboard bridge on" } else { "clipboard bridge off" }, "info");
            }
            Command::Repeat => {
                if let Some(l) = self.engine.last_commands().map(|v| v.to_vec()) {
                    for c in l {
                        fx.extend(self.run_inner(c));
                    }
                }
            }
            Command::Talk => fx.push(Effect::Talk { pane: self.focused_pane() }),
            Command::Cancel => {
                self.palette.open = false;
                self.palette.confirm = None;
                self.palette.prompt = None;
                self.engine.cancel();
                if self.driving.take().is_some() {
                    fx.push(Effect::StopAgent);
                }
                if !matches!(self.focus, FocusArea::Pane) {
                    self.focus = FocusArea::Pane;
                }
            }
            // f62: handled by run_f62 before this match
            Command::PaletteOp(_) | Command::Picker(_) | Command::Connect(_) | Command::ToastDismiss(_) | Command::HostReconnect(_) | Command::PluginView(_) | Command::Press(_) | Command::Copy(_) | Command::Open { .. } | Command::OpenUrl(_)
            | Command::SendKeysTo { .. } | Command::NvimOpenKeepFocus(_) | Command::SayTtl { .. } | Command::NotifySystem(_) | Command::TalkText(_) | Command::About | Command::Quit | Command::Run { .. } => {}
            Command::Js(_) => {} // f64: run_f62
            Command::Hooks(_) | Command::PairPhone(_) => {} // run_f62
            Command::WebPane(w) => self.web_pane_cmd(w, &mut fx),
        }
        fx
    }

    fn edit_layout(&mut self, f: impl FnOnce(&mut LayoutNode, PaneRef, Rect) -> bool) {
        let area = self.grid();
        if let Some(t) = self.tab_mut() {
            let foc = t.focused;
            if f(&mut t.layout, foc, area) {
                t.zoomed = None;
                t.layout.normalize();
            }
        }
    }

    fn tab_cmd(&mut self, t: TabCmd, fx: &mut Vec<Effect>) {
        match t {
            // low-level: a view with a fresh shell. People get `session new` (⌃S c, ⌘T,
            // palette), so every view they open is a session in the sidebar.
            TabCmd::New => match self.host_for(&None) {
                Ok(h) => {
                    let ws = self.ws_index();
                    fx.push(self.spawn(h, PaneKind::Shell, None, Placement::NewTab { workspace: ws }));
                }
                Err(e) => self.toast(e, "error"),
            },
            // Workspace › Session › Pane: next/prev step through the sidebar's session rows
            // (opening a session that has no view yet); one row or none: cycle views as before
            TabCmd::Next | TabCmd::Prev if self.session_step(if matches!(t, TabCmd::Next) { 1 } else { -1 }, fx) => {}
            TabCmd::Next | TabCmd::Prev | TabCmd::Select(_) => {
                if let Some(ws) = self.workspace_mut() {
                    let n = ws.tabs.len();
                    if n > 0 {
                        ws.active_tab = match t {
                            TabCmd::Next => (ws.active_tab + 1) % n,
                            TabCmd::Prev => (ws.active_tab + n - 1) % n,
                            TabCmd::Select(i) => (i - 1).min(n - 1),
                            _ => ws.active_tab,
                        };
                    }
                }
                if let Some(p) = self.focused_pane() {
                    fx.push(Effect::PaneFocused { pane: p });
                }
                self.inspector_follow(fx);
            }
            TabCmd::Close => {
                let Some(ws) = self.workspace_mut() else { return };
                if ws.tabs.is_empty() {
                    return;
                }
                let t = ws.tabs.remove(ws.active_tab);
                ws.active_tab = ws.active_tab.min(ws.tabs.len().saturating_sub(1));
                for p in t.layout.leaves() {
                    if p.is_web() {
                        self.web_panes.remove(&p.pane_id);
                    } else {
                        fx.push(Effect::ClosePane { pane: p });
                    }
                }
            }
            // `tab rename` renames the session the tab shows
            TabCmd::Rename(None) => self.rename_session_prompt("tab rename"),
            TabCmd::Rename(Some(n)) => {
                if let Some(t) = self.tab_mut() {
                    t.name = n.clone();
                }
                if let Some(p) = self.focused_pane() {
                    let sid = self.panes.get(&p).and_then(|i| i.session_id);
                    fx.push(Effect::SessionRename { host_id: p.host_id, session: sid, name: n });
                }
            }
        }
    }

    fn pane_cmd(&mut self, p: PaneCmd, fx: &mut Vec<Effect>) {
        match p {
            PaneCmd::New { host, kind, cmd } => match self.split_target(&host) {
                Ok((h, session)) => {
                    let ws = self.ws_index();
                    let placement = match self.tab() {
                        Some(t) => Placement::Split { workspace: ws, tab: t.id, target: t.focused, dir: SplitDir::Right },
                        None => Placement::NewTab { workspace: ws },
                    };
                    let k = match kind.as_deref() {
                        Some("nvim") => PaneKind::Nvim,
                        Some("command") => PaneKind::Command,
                        Some("plugin") => PaneKind::Plugin,
                        _ if cmd.is_some() => PaneKind::Command,
                        _ => PaneKind::Shell,
                    };
                    fx.push(self.spawn_in(h, session, k, cmd, placement));
                }
                Err(e) => self.toast(e, "error"),
            },
            PaneCmd::Close | PaneCmd::Kill | PaneCmd::Detach if self.focused_pane().is_some_and(|p| p.is_web()) => {
                // a web pane has no process: close, kill and detach all just take it out of the layout
                if let Some(p) = self.focused_pane() {
                    self.remove_pane_from_layout(p);
                }
            }
            PaneCmd::Close => {
                if let Some(p) = self.focused_pane() {
                    self.remove_pane_from_layout(p);
                    fx.push(Effect::ClosePane { pane: p });
                }
            }
            PaneCmd::Kill => {
                if let Some(p) = self.focused_pane() {
                    fx.push(Effect::KillPane { pane: p });
                }
            }
            PaneCmd::Respawn => {
                if let Some(p) = self.focused_pane() {
                    let info = self.panes.get(&p).cloned().unwrap_or_default();
                    if info.exited || info.dead.is_some() {
                        // V6: restart = a fresh pane in the same place (same host, kind, cwd)
                        let req = self.alloc();
                        let cg = self.chrome(self.focused_window.min(self.windows.len() - 1)).0;
                        let r = self.tab_rects(self.focused_window.min(self.windows.len() - 1)).into_iter().find(|x| x.0 == p).map(|x| x.1).unwrap_or_else(|| cg.grid());
                        let (_, _, _, cols, rows) = self.pane_geom_t(&cg, r);
                        self.pending_spawns.insert(req, Placement::Replace { target: p });
                        let cwd = (!info.cwd.is_empty()).then(|| info.cwd.clone());
                        let session = self.pane_session(p);
                        fx.push(Effect::SpawnPane { request: req, host_id: p.host_id, kind: info.kind, cwd, argv: vec![], cols: cols.max(1), rows: rows.max(1), session });
                    } else {
                        fx.push(Effect::RespawnPane { pane: p });
                    }
                }
            }
            PaneCmd::Detach => {
                if let Some(p) = self.focused_pane() {
                    self.remove_pane_from_layout(p);
                    fx.push(Effect::DetachPane { pane: p });
                }
            }
            PaneCmd::Mark(prog) => {
                if let Some(p) = self.focused_pane() {
                    self.panes.entry(p).or_default().program = Some(prog);
                }
            }
        }
    }

    fn inspector_cmd(&mut self, i: InspectorCmd, fx: &mut Vec<Effect>) {
        match i {
            InspectorCmd::Tab(_) => {} // f62: run_f62
            // nothing to show: "show the inspector" means choose something to put in it
            InspectorCmd::Toggle if self.workspace().is_none_or(|w| w.inspector.tabs.is_empty()) => self.inspector_cmd(InspectorCmd::Picker, fx),
            InspectorCmd::Toggle => self.inspector_visible = !self.inspector_visible,
            InspectorCmd::Picker => {
                self.picker = Some(PickerState::default());
                self.focus = FocusArea::Picker;
                fx.push(Effect::ResourcePicker);
            }
            InspectorCmd::Next | InspectorCmd::Prev => {
                if let Some(ws) = self.workspace_mut() {
                    let n = ws.inspector.tabs.len();
                    if n > 0 {
                        ws.inspector.active = if i == InspectorCmd::Next { (ws.inspector.active + 1) % n } else { (ws.inspector.active + n - 1) % n };
                    }
                }
            }
            InspectorCmd::Follow => {
                if let Some(ws) = self.workspace_mut() {
                    let a = ws.inspector.active;
                    if let Some(t) = ws.inspector.tabs.get_mut(a) {
                        // following → frozen (pinned; stays the workspace's Changes tab);
                        // anything else → follows focus again
                        if t.follow && !t.pinned {
                            t.pinned = true;
                        } else {
                            t.follow = true;
                            t.pinned = false;
                        }
                    }
                }
                self.inspector_follow(fx);
            }
            InspectorCmd::Select(t) => self.diff_select(&t),
            InspectorCmd::Layout(l) => {
                if let Some(ws) = self.workspace_mut() {
                    let cur = if ws.inspector.diff_layout == "split" { "split" } else { "unified" };
                    ws.inspector.diff_layout = match l.as_str() {
                        "toggle" if cur == "split" => "unified".into(),
                        "toggle" => "split".into(),
                        l => l.into(),
                    };
                }
            }
            InspectorCmd::Pin => {
                if let Some(ws) = self.workspace_mut() {
                    let a = ws.inspector.active;
                    if let Some(t) = ws.inspector.tabs.get_mut(a) {
                        t.pinned = !t.pinned;
                    }
                }
            }
            InspectorCmd::Close => {
                let a = self.workspace().map(|w| w.inspector.active).unwrap_or(0);
                self.inspector_close(a, fx);
            }
            InspectorCmd::Open { kind, target } => {
                let (h, uri) = match target.split_once(':') {
                    Some((h, u)) => (Some(h.to_string()), u.to_string()),
                    None => (None, target.clone()),
                };
                match self.host_for(&h) {
                    Ok(host) => self.inspector_open(host, kind, uri, None, fx),
                    Err(e) => self.toast(e, "error"),
                }
            }
        }
    }

    fn inspector_open(&mut self, host: HostId, kind: String, uri: String, title: Option<String>, fx: &mut Vec<Effect>) {
        // web panes: a panel that is a pane in this workspace is not also an inspector tab: its pane (this
        // tab's mount first) is focused instead
        if kind == crate::apps::APP_PANEL_KIND {
            if let Some(p) = self.web_pane_in_tab(&uri).or_else(|| self.web_pane_in_workspace(&uri)) {
                self.set_focus_pane(p, fx);
                return;
            }
        }
        self.inspector_visible = true;
        let title = title.unwrap_or_else(|| match kind.as_str() {
            "diff" => "Changes".into(),
            "pr" => uri.clone(),
            "url" => display_uri("url", &uri),
            _ => uri.rsplit('/').next().unwrap_or(&uri).to_string(),
        });
        let Some(ws) = self.workspace_mut() else { return };
        let res = Resource { host_id: host, kind: kind.clone(), uri: uri.clone() };
        if let Some(i) = ws.inspector.tabs.iter().position(|t| t.resource == res) {
            ws.inspector.active = i;
            return;
        }
        ws.inspector.tabs.push(InspectorTab { resource: res, title, pinned: false, follow: false, cursor: None });
        ws.inspector.active = ws.inspector.tabs.len() - 1;
        // the relay / agents tabs are built from the model, nothing to load
        if kind != crate::relay::RELAY_KIND && kind != crate::agents::AGENTS_KIND && !crate::apps::is_model_kind(&kind) {
            fx.push(Effect::OpenResource { host_id: host, kind, uri });
        }
    }

    fn inspector_close(&mut self, idx: usize, fx: &mut Vec<Effect>) {
        let Some(ws) = self.workspace_mut() else { return };
        if idx >= ws.inspector.tabs.len() {
            return;
        }
        let t = ws.inspector.tabs.remove(idx);
        let path = if t.resource.kind == "diff" { String::new() } else { tilde(&t.resource.uri) };
        let back = PickerEntry { host_id: t.resource.host_id, kind: t.resource.kind.clone(), uri: t.resource.uri.clone(), title: t.title.clone(), path };
        if ws.inspector.active >= ws.inspector.tabs.len() {
            ws.inspector.active = ws.inspector.tabs.len().saturating_sub(1);
        } else if ws.inspector.active > idx {
            ws.inspector.active -= 1;
        }
        if t.resource.kind != crate::relay::RELAY_KIND && t.resource.kind != crate::agents::AGENTS_KIND && !crate::apps::is_model_kind(&t.resource.kind) {
            fx.push(Effect::CloseResource { host_id: t.resource.host_id, kind: t.resource.kind, uri: t.resource.uri });
        }
        self.picker_recent.retain(|e| !(e.host_id == back.host_id && e.uri == back.uri));
        self.picker_recent.insert(0, back);
        self.picker_recent.truncate(10);
    }

    // ---------------------------------------------------------------- web panes

    /// The first web pane of the current workspace that shows `uri` (`app:<app>/<panel>`), if any.
    fn web_pane_in_workspace(&self, uri: &str) -> Option<PaneRef> {
        let ws = self.workspace()?;
        ws.tabs.iter().flat_map(|t| t.layout.leaves()).find(|p| p.is_web() && self.web_panes.get(&p.pane_id).is_some_and(|u| u == uri))
    }

    /// GH #27: the web pane of the current tab that shows `uri`, if any (a panel is mounted once per tab).
    fn web_pane_in_tab(&self, uri: &str) -> Option<PaneRef> {
        self.tab()?.layout.leaves().into_iter().find(|p| p.is_web() && self.web_panes.get(&p.pane_id).is_some_and(|u| u == uri))
    }

    /// `web-pane open|tile|dock|reload` (docs/apps.md §8). GH #27: a panel is mounted at most once per tab, so it can
    /// be part of several sessions (one mount in each session's tab), even in one workspace. Opening a panel
    /// that already has a pane in this tab focuses it; in another tab it mounts again. In a workspace it is
    /// inspector tab or pane(s), not both: opening it as a pane moves it out of the inspector.
    fn web_pane_cmd(&mut self, c: WebPaneCmd, fx: &mut Vec<Effect>) {
        match c {
            WebPaneCmd::Open { uri, dir } => {
                if crate::apps::parse_panel_uri(&uri).is_none() {
                    self.toast(format!("not an app panel `{uri}` (app:<app>/<panel>)"), "error");
                    return;
                }
                if let Some(p) = self.web_pane_in_tab(&uri) {
                    self.set_focus_pane(p, fx);
                    return;
                }
                if self.tab().is_some() && !self.split_fits(dir) {
                    self.toast("no room to split this pane — close or zoom one first", "warn");
                    return;
                }
                // its inspector tab (if any) closes: the panel moves, it isn't copied
                if let Some(i) = self.workspace().and_then(|w| w.inspector.tabs.iter().position(|t| t.resource.kind == crate::apps::APP_PANEL_KIND && t.resource.uri == uri)) {
                    self.inspector_close(i, fx);
                }
                let p = PaneRef::new_web();
                self.web_panes.insert(p.pane_id, uri);
                let ws = self.ws_index();
                self.ensure_ws(&ws);
                let id = self.alloc();
                let w = self.workspaces.get_mut(&ws).expect("ws");
                match w.tabs.get_mut(w.active_tab) {
                    Some(t) => {
                        let f = t.focused;
                        t.layout.split_pane(f, p, dir);
                        t.layout.normalize();
                        t.zoomed = None;
                    }
                    None => {
                        w.tabs.push(Tab { id: TabId(id), name: format!("{}", w.tabs.len() + 1), layout: LayoutNode::leaf(p), focused: p, zoomed: None, mru: vec![] });
                        w.active_tab = w.tabs.len() - 1;
                    }
                }
                self.set_focus_pane(p, fx);
            }
            WebPaneCmd::Tile(dir) => {
                let t = self.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active)).filter(|t| t.resource.kind == crate::apps::APP_PANEL_KIND).map(|t| t.resource.uri.clone());
                match t {
                    Some(uri) => self.web_pane_cmd(WebPaneCmd::Open { uri, dir }, fx),
                    None => self.toast("web-pane tile: the inspector's active tab is not an app panel", "info"),
                }
            }
            WebPaneCmd::Reload => {
                let Some(p) = self.focused_pane().filter(|p| p.is_web()) else {
                    self.toast("web-pane reload: the focused pane is not a web pane", "info");
                    return;
                };
                *self.web_reloads.entry(p.pane_id).or_default() += 1;
            }
            WebPaneCmd::Dock => {
                let Some(p) = self.focused_pane().filter(|p| p.is_web()) else {
                    self.toast("web-pane dock: the focused pane is not a web pane", "info");
                    return;
                };
                let Some(uri) = self.web_panes.get(&p.pane_id).cloned() else { return };
                let Some(host) = self.hosts.values().find(|h| h.local).or_else(|| self.hosts.values().next()).map(|h| h.id) else {
                    self.toast("web-pane dock: no machine yet", "error");
                    return;
                };
                self.remove_pane_from_layout(p);
                let title = self.web_pane_title(&uri);
                self.inspector_open(host, crate::apps::APP_PANEL_KIND.into(), uri, Some(title), fx);
                self.focus = FocusArea::Pane;
                if let Some(f) = self.focused_pane() {
                    fx.push(Effect::PaneFocused { pane: f });
                }
            }
        }
    }

    /// A web pane's view: header `● <app>  <panel title>`, focus line in the theme's accent, no terminal.
    fn web_pane_view(&self, p: PaneRef, t: &Tab, (rect, header_rect, term_rect, cols, rows): (RectF, RectF, RectF, u16, u16)) -> PaneView {
        let uri = self.web_panes.get(&p.pane_id).cloned().unwrap_or_default();
        let (app, panel) = crate::apps::parse_panel_uri(&uri).unwrap_or_default();
        let installed = self.apps.app(&app);
        let entry = installed.and_then(|a| a.panels.iter().find(|d| d.name == panel)).map(|d| d.entry.clone()).unwrap_or_default();
        let title = self.web_pane_title(&uri);
        let tree = installed.map(|a| a.tree.as_str()).unwrap_or_default();
        let revision = format!("{tree}:{}", self.web_reloads.get(&p.pane_id).copied().unwrap_or_default());
        let is_focused_leaf = p == t.focused;
        let accent = self.active.theme.token("fn").unwrap_or(self.active.theme.foreground);
        // the app list is known and this app isn't in it (removed): say so instead of "Loading…" forever
        let gone = !app.is_empty() && installed.is_none() && !self.apps.apps.is_empty();
        PaneView {
            id: format!("pane:{WEB_HOST_NAME}/{}", p.pane_id),
            pane: p,
            rect,
            header_mid: crate::view::header_mid(&header_rect),
            header_rect,
            term_rect,
            cols,
            rows,
            focused: is_focused_leaf && self.focus == FocusArea::Pane,
            dimmed: !is_focused_leaf,
            zoomed: t.zoomed == Some(p),
            focus_line: is_focused_leaf.then_some(accent),
            header: PaneHeader {
                machine: app.clone(),
                machine_color: accent,
                cwd: title.clone(),
                branch: None,
                title: title.clone(),
                path: title.clone(),
                right: None,
                diagnostics: None,
                agent: None,
                app_badges: vec![],
                agent_human: None,
            },
            exited: false,
            conn: "live".into(),
            overlay: gone.then(|| format!("{app} is not installed")),
            overlay_color: gone.then(|| "muted".into()),
            content_alpha: 1.0,
            actions: vec![],
            web: Some(WebPaneView { app, panel, entry, title, revision }),
            hint: None,
        }
    }

    /// The panel's `[[ui.panel]] title` (else its name).
    pub fn web_pane_title(&self, uri: &str) -> String {
        let (app, panel) = crate::apps::parse_panel_uri(uri).unwrap_or_default();
        self.apps.app(&app).and_then(|a| a.panels.iter().find(|p| p.name == panel)).map(|p| p.title.clone()).filter(|t| !t.is_empty()).unwrap_or(panel)
    }

    /// GH #3, #27: the sidebar rows of every open web pane (app panel), in workspace / tab / layout order
    /// (herdr skins list the same rows). A web pane in a tab owned by a listed session ([`Self::tab_owner`])
    /// is part of that session: `nested` under its row ([`SessionRow::panels`]); one in a tab without
    /// terminals (or whose session isn't listed yet) is a row of its own, after the sessions.
    pub fn web_pane_rows(&self) -> WebPaneRows {
        let focused = self.focused_pane();
        let mut wss: Vec<&Workspace> = self.workspaces.values().collect();
        wss.sort_by_key(|w| ws_order(&w.index));
        let mut rows = WebPaneRows::default();
        for w in wss {
            for t in &w.tabs {
                let owner = self.tab_owner(t).filter(|(h, sid, _)| self.sessions.iter().any(|s| s.host_id == *h && s.id == *sid));
                for p in t.layout.leaves().into_iter().filter(|p| p.is_web()) {
                    let row = self.web_pane_row(p, &w.index, focused == Some(p));
                    match &owner {
                        Some(o) => rows.nested.push((o.clone(), row)),
                        None => rows.own.push(row),
                    }
                }
            }
        }
        rows
    }

    /// GH #3: a web pane's sidebar row (under workspace `ws`): the panel title, the app's live
    /// `[ui] status` text as the second line, and its status item's health as the glyph colour;
    /// an app that isn't running well (failed / degraded / needs consent) is marked like a
    /// waiting session (◆, the health word first in the meaning colour), and so is one whose
    /// status reply flagged attention (`{text, attention: true}`: the status text is the
    /// attention, in the waiting colour).
    fn web_pane_row(&self, p: PaneRef, ws: &str, active: bool) -> SessionRow {
        let uri = self.web_panes.get(&p.pane_id).cloned().unwrap_or_default();
        let (app, _) = crate::apps::parse_panel_uri(&uri).unwrap_or_default();
        // not installed (yet): no health to show (`""`); the pane itself says so
        let (text, state, needs_user) = self.apps.app_status(&app).unwrap_or_default();
        let health = crate::apps::AppsModel::health_word(state).map(str::to_owned);
        let flagged = needs_user && health.is_none();
        let attention = health.or_else(|| flagged.then(|| text.clone().unwrap_or_else(|| "needs you".into())));
        let status = match (&attention, state) {
            (Some(_), _) => Status::Waiting,
            (None, "running") => Status::Running,
            _ => Status::Idle,
        };
        let status_color = if flagged {
            self.active.config.status_colors.get("waiting").copied().or_else(|| self.active.theme.token("warn"))
        } else {
            self.active.theme.token(crate::apps::AppsModel::health_token(state))
        };
        let line = text.unwrap_or_else(|| app.clone());
        let detail = match &attention {
            // the flagged status text is the attention itself: not twice
            Some(_) if flagged => attention.clone().unwrap_or_default(),
            Some(a) if !line.is_empty() => format!("{a} · {line}"),
            Some(a) => a.clone(),
            None => line,
        };
        SessionRow {
            id: format!("{SIDEBAR_WEB_ROW}{}", p.pane_id),
            glyph: if attention.is_some() { Status::Waiting.glyph().into() } else { "●".into() },
            status,
            status_color,
            pulse: false,
            name: self.web_pane_title(&uri),
            branch: None,
            host_dots: vec![],
            active,
            detail,
            attention,
            workspace: Some(ws.to_owned()),
            agents: None,
            kind: SidebarRowKind::Web,
            app: (!app.is_empty()).then_some(app),
            pane: Some(format!("{WEB_HOST_NAME}/{}", p.pane_id)),
            panels: vec![],
            key_hint: None,
        }
    }

    /// GH #3: the web pane a sidebar row's session name names (`web/<pane-id>`), if it is open.
    fn web_row_pane(&self, name: &str) -> Option<PaneRef> {
        let id = name.strip_prefix(&SIDEBAR_WEB_ROW["sidebar.session:".len()..])?;
        self.all_panes().into_iter().find(|p| p.is_web() && p.pane_id.to_string() == id)
    }

    /// Remove a pane from whatever tab holds it; empty tabs close.
    fn remove_pane_from_layout(&mut self, p: PaneRef) {
        for ws in self.workspaces.values_mut() {
            let mut i = 0;
            while i < ws.tabs.len() {
                let t = &mut ws.tabs[i];
                if t.layout.contains(p) {
                    match t.layout.remove(p) {
                        None => {
                            ws.tabs.remove(i);
                            if ws.active_tab >= ws.tabs.len() {
                                ws.active_tab = ws.tabs.len().saturating_sub(1);
                            }
                            continue;
                        }
                        Some(_) => {
                            t.mru.retain(|x| *x != p);
                            if t.zoomed == Some(p) {
                                t.zoomed = None;
                            }
                            if t.focused == p {
                                t.focused = t.mru.iter().copied().find(|x| t.layout.contains(*x)).unwrap_or_else(|| t.layout.first_leaf());
                            }
                        }
                    }
                }
                i += 1;
            }
        }
        self.sizes.remove(&p);
        if p.is_web() {
            self.web_panes.remove(&p.pane_id);
        }
    }

    // ---------------------------------------------------------------- palette

    pub fn palette_candidates(&self) -> Vec<Candidate> {
        let km = &self.active.keymap;
        let mut out = Vec::new();
        // M10: text prompt — one row that runs `<command> <text>`
        if let Some(p) = &self.palette.prompt {
            let text = self.palette.query.trim();
            let (title, commands) = if text.is_empty() {
                (format!("{}: type a name", p.title), vec![])
            } else {
                (format!("{} “{text}”", p.title), vec![format!("{} {}", p.command, command::quote_arg(text))])
            };
            out.push(Candidate {
                kind: ItemKind::Command,
                title,
                subtitle: if text.is_empty() { "esc to cancel".into() } else { "⏎ to confirm · esc to cancel".into() },
                binding: None,
                host: None,
                action: PaletteAction::Run { commands },
                history_key: None,
                icon: "✎".into(),
                search: String::new(),
                ..Default::default()
            });
            return out;
        }
        // B2: confirm a destructive command
        if let Some(c) = &self.palette.confirm {
            out.push(Candidate {
                kind: ItemKind::Command,
                title: c.title.clone(),
                subtitle: c.detail.clone(),
                binding: None,
                host: None,
                action: PaletteAction::Run { commands: c.commands.clone() },
                history_key: None,
                icon: "⚠".into(),
                search: String::new(),
                ..Default::default()
            });
            out.push(Candidate {
                kind: ItemKind::Command,
                title: "Cancel".into(),
                subtitle: String::new(),
                binding: None,
                host: None,
                action: PaletteAction::Run { commands: vec![] },
                history_key: None,
                icon: "›".into(),
                search: String::new(),
                ..Default::default()
            });
            return out;
        }
        // GH #29: the session switcher lists the sidebar rows only
        if self.palette.sessions {
            return self.session_candidates(true);
        }
        let ctx = StateCtx { s: self, ext: None };
        if let Some(seq) = keys::parse_lookup_query(&self.palette.query, km.prefix) {
            if let Some(cmds) = km.lookup(&seq, &ctx) {
                let title = cmds.iter().map(|c| c.title()).collect::<Vec<_>>().join(", then ");
                out.push(Candidate {
                    kind: ItemKind::KeyLookup,
                    title: format!("{} → {title}", keys::seq_glyph(&seq)),
                    subtitle: keymap::fmt_cmds(&cmds),
                    binding: Some(keys::seq_glyph(&seq)),
                    host: None,
                    action: PaletteAction::Run { commands: cmds.iter().map(|c| c.to_string()).collect() },
                    history_key: None,
                    icon: "⌨".into(),
                    search: String::new(),
                    ..Default::default()
                });
            }
        }
        // `Split right on…` → pick a machine
        if let Some(cmd) = self.palette.choose_host.clone() {
            let title = command::parse(&cmd).map(|c| c.title()).unwrap_or_else(|_| cmd.clone());
            for h in self.hosts_in_order().into_iter().filter(|h| h.state == ConnState::Connected) {
                let run = format!("{cmd} --host {}", h.name);
                out.push(Candidate {
                    kind: ItemKind::Command,
                    title: format!("{title} on {}", h.name),
                    subtitle: self.host_label(h).0,
                    binding: None,
                    host: Some(h.name.clone()),
                    action: PaletteAction::Run { commands: vec![run.clone()] },
                    history_key: Some(run.clone()),
                    icon: palette_icon(&cmd).into(),
                    search: run,
                    ..Default::default()
                });
            }
            return out;
        }
        let mut seen = BTreeSet::new();
        let mut cmds: Vec<Command> = Vec::new();
        for b in &km.bindings {
            if b.commands.len() == 1 && b.when.is_none() && b.mode == "main" {
                cmds.push(b.commands[0].clone());
            }
        }
        // registry examples without flag variants (`split right --cmd htop` would repeat
        // "Split right"; machine choice is `Split right on…`)
        for s in command::registry().iter().filter(|s| s.palette) { // f62: popover / sheet commands are not rows
            for e in s.examples {
                if e.contains(" --") {
                    continue;
                }
                if let Ok(c) = command::parse(e) {
                    cmds.push(c);
                }
            }
        }
        // mode-only commands (reachable via chained bindings: ⌃S r then h)
        for b in &km.bindings {
            if b.mode != "main" && b.when.is_none() && b.commands.len() == 1 {
                cmds.push(b.commands[0].clone());
            }
        }
        let focused_host = self.focused_pane().map(|p| self.host_name(p.host_id));
        let mut titles = BTreeSet::new();
        let mut choose = Vec::new();
        // f62: runtime commands (apps, plugins, user) the registry lists for the palette
        let rctx = StateCtx { s: self, ext: None };
        let runtime: Vec<(Command, String)> = self
            .commands
            .runtime_all()
            .iter()
            .filter(|c| c.palette && c.when.as_deref().is_none_or(|w| expr::parse(w).is_ok_and(|e| expr::eval_bool(&e, &rctx))))
            .map(|c| (Command::Run { name: c.name.clone(), args: vec![] }, c.display_title()))
            .collect();
        cmds.extend(runtime.iter().map(|(c, _)| c.clone()));
        for c in cmds {
            let s = c.to_string();
            // skins: once the herdr engine reported the installed skins, their rows below replace the examples
            // that name one (`herdr layout pixel-hq` must not be offered while pixel-hq is off or not installed)
            if self.herdr_skins.is_some() && matches!(&c, Command::Herdr(a) if a.len() == 2 && a[0] != "theme" && a[1] != "off") {
                continue;
            }
            if matches!(c, Command::Palette | Command::Cancel) || !c.in_palette() && !matches!(c, Command::Run { .. }) || !seen.insert(s.clone()) {
                continue;
            }
            // f62: a runtime command's row shows its registered title
            let title = runtime.iter().find(|(r, _)| *r == c).map(|(_, t)| t.clone()).unwrap_or_else(|| c.title());
            // one row per title (bindings first, so the bound variant keeps its chip)
            if !titles.insert(title.clone()) {
                continue;
            }
            // human subtitle: where a new pane would go
            // ("on atlas" tells it apart from its `Split right on…` sibling)
            let spawns = s == "split right";
            out.push(Candidate {
                kind: ItemKind::Command,
                title,
                subtitle: if spawns { focused_host.as_ref().map(|h| format!("on {h}")).unwrap_or_default() } else { String::new() },
                binding: km.display_binding(&c),
                host: None,
                action: PaletteAction::Run { commands: vec![s.clone()] },
                history_key: Some(s.clone()),
                icon: palette_icon(&s).into(),
                search: s,
                ..Default::default()
            });
            let spawn = c.to_string();
            if HOST_CHOOSERS.contains(&spawn.as_str()) && self.hosts.values().filter(|h| h.state == ConnState::Connected).count() > 1 {
                choose.push(Candidate {
                    kind: ItemKind::Command,
                    title: format!("{} on…", c.title()),
                    subtitle: "choose a machine".into(),
                    binding: None,
                    host: None,
                    action: PaletteAction::ChooseHost { command: spawn.clone() },
                    history_key: None,
                    icon: palette_icon(&spawn).into(),
                    search: String::new(),
                    ..Default::default()
                });
            }
        }
        out.extend(choose);
        // web panes: every installed app panel can open as a pane next to the focused one
        for a in &self.apps.apps {
            for d in &a.panels {
                let uri = crate::apps::panel_uri(&a.name, &d.name);
                let run = Command::WebPane(WebPaneCmd::Open { uri: uri.clone(), dir: SplitDir::Right }).to_string();
                let label = if d.title.is_empty() { d.name.clone() } else { d.title.clone() };
                let title = format!("Open {label} as a pane");
                if !seen.insert(run.clone()) || !titles.insert(title.clone()) {
                    continue;
                }
                out.push(Candidate {
                    kind: ItemKind::Command,
                    title,
                    subtitle: format!("{} · web pane, right of the focused pane", a.name),
                    binding: None,
                    host: None,
                    action: PaletteAction::Run { commands: vec![run.clone()] },
                    history_key: Some(run.clone()),
                    icon: palette_icon(&run).into(),
                    search: format!("{run} {uri}"),
                    ..Default::default()
                });
            }
        }
        // skins: an enabled one offers its layout and `herdr disable`; one that is off only `herdr enable` (its
        // layout is hidden until then)
        for k in self.herdr_skins.iter().flatten() {
            let mut rows: Vec<(String, String)> = Vec::new();
            if k.enabled {
                if let Some(l) = k.layouts.first().filter(|_| !k.showing) {
                    rows.push((format!("herdr layout {}", command::quote_arg(l)), format!("skin {} · show it", k.name)));
                }
                let sub = if k.showing { "showing · turn off: back to mmux's own UI" } else { "turn off: hide its layout, its mods stop" };
                rows.push((format!("herdr disable {}", command::quote_arg(&k.name)), format!("skin {} · {sub}", k.name)));
            } else {
                rows.push((format!("herdr enable {}", command::quote_arg(&k.name)), format!("skin {} · off: its layout is hidden until enabled", k.name)));
            }
            for (run, subtitle) in rows {
                let Ok(c) = command::parse(&run) else { continue };
                let title = c.title();
                if !seen.insert(run.clone()) || !titles.insert(title.clone()) {
                    continue;
                }
                out.push(Candidate {
                    kind: ItemKind::Command,
                    title,
                    subtitle,
                    binding: km.display_binding(&c),
                    host: None,
                    action: PaletteAction::Run { commands: vec![run.clone()] },
                    history_key: Some(run.clone()),
                    icon: palette_icon(&run).into(),
                    search: run,
                    ..Default::default()
                });
            }
        }
        // a query word naming a machine (`omarchy`, `new session oma`) offers
        // "New session / Split right / Split down on omarchy"
        let words: Vec<String> = self.palette.query.split_whitespace().filter(|w| w.len() >= 2).map(|w| w.to_lowercase()).collect();
        for h in self.hosts_in_order().into_iter().filter(|h| h.state == ConnState::Connected) {
            if !words.iter().any(|w| h.name.to_lowercase().starts_with(w.as_str())) {
                continue;
            }
            for cmd in HOST_SPAWNS {
                let title = command::parse(cmd).map(|c| c.title()).unwrap_or_else(|_| cmd.to_string());
                let run = format!("{cmd} --host {}", h.name);
                out.push(Candidate {
                    kind: ItemKind::Command,
                    title: format!("{title} on {}", h.name),
                    subtitle: self.host_label(h).0,
                    binding: None,
                    host: Some(h.name.clone()),
                    action: PaletteAction::Run { commands: vec![run.clone()] },
                    history_key: Some(run.clone()),
                    icon: palette_icon(cmd).into(),
                    search: format!("{title} {} {run}", h.name),
                    ..Default::default()
                });
            }
        }
        // GH #29: sessions and app panels by name, with their workspace (`[2] devbox-2 · cg-devbox-2`)
        out.extend(self.session_candidates(false));
        let mut pane_wts = BTreeSet::new();
        for p in self.all_panes() {
            let info = self.panes.get(&p).cloned().unwrap_or_default();
            let host = self.host_name(p.host_id);
            if let Some(w) = &info.worktree {
                pane_wts.insert((p.host_id, w.clone()));
            }
            // mock: `cargo bench` · `forge · mmux · splice-bench`
            let title = match (&info.program, info.title.as_str()) {
                (_, "") => format!("{host} {}", tilde(&info.cwd)),
                (Some(prog), t) if !t.starts_with(prog.as_str()) => format!("{prog} {t}"),
                (_, t) => t.to_string(),
            };
            let repo = repo_name(info.worktree.as_deref().unwrap_or(&info.cwd));
            let mut sub = vec![host.clone()];
            if !repo.is_empty() {
                sub.push(repo);
            }
            if let Some(b) = &info.branch {
                sub.push(b.clone());
            }
            out.push(Candidate {
                kind: ItemKind::Pane,
                title,
                subtitle: sub.join(" · "),
                binding: None,
                host: Some(host),
                action: PaletteAction::FocusPane { pane: p },
                history_key: Some(format!("pane:{p}")),
                icon: String::new(),
                search: tilde(&info.cwd),
                ..Default::default()
            });
        }
        let mut wts = BTreeSet::new();
        for (p, info) in &self.panes {
            if let Some(w) = &info.worktree {
                // a worktree that has a pane is reached through that pane's row
                if pane_wts.contains(&(p.host_id, w.clone())) {
                    continue;
                }
                if wts.insert((p.host_id, w.clone())) {
                    let host = self.host_name(p.host_id);
                    out.push(Candidate {
                        kind: ItemKind::Worktree,
                        title: format!("{} {}", w.rsplit('/').next().unwrap_or(w), info.branch.clone().unwrap_or_default()).trim().to_string(),
                        subtitle: format!("{host}:{w}"),
                        binding: None,
                        host: Some(host.clone()),
                        action: PaletteAction::Worktree { host, path: w.clone() },
                        history_key: None,
                        icon: "⎇".into(),
                        search: String::new(),
                        ..Default::default()
                    });
                }
            }
        }
        out
    }

    fn palette_open(&mut self) {
        self.palette = PaletteState { open: true, ..Default::default() };
        self.focus = FocusArea::Palette;
        self.palette_refresh();
    }

    /// M10: ask for text in the palette (Rename tab, worktree branch); ⏎ runs
    /// `<command> <text>`, esc cancels.
    /// Step `delta` rows through the current workspace's sessions in the sidebar: focus the
    /// session's pane if it has a view, else attach it. False when there is nothing to step to.
    /// GH #27: an app panel nested under a session row is part of that session: it is not a step of its
    /// own (its focused pane makes the session row the current one, and stepping moves to the neighbour
    /// rows); a panel with a row of its own (a web-only tab) is a step.
    fn session_step(&mut self, delta: i32, fx: &mut Vec<Effect>) -> bool {
        let rows = self.current_group_rows();
        if rows.len() < 2 {
            return false;
        }
        let n = rows.len() as i32;
        let cur = rows.iter().position(|r| r.1).map(|i| i as i32).unwrap_or(if delta > 0 { -1 } else { 0 });
        let name = rows[(cur + delta).rem_euclid(n) as usize].0.clone();
        if let Some(p) = self.web_row_pane(&name) {
            self.set_focus_pane(p, fx);
            return true;
        }
        let pane = self.all_panes().into_iter().find(|p| self.pane_session(*p).as_deref() == Some(name.as_str()));
        if let Some(p) = pane {
            self.set_focus_pane(p, fx);
            self.inspector_follow(fx);
        } else if let Some(s) = self.sessions.iter().find(|s| s.name == name) {
            fx.push(Effect::SessionAttach { host_id: s.host_id, name: s.id.to_string() });
        }
        true
    }

    /// GH #29: the current workspace's sidebar rows as the session keys count them (`tab next|prev`,
    /// `session select <n>`, the prefix number chips): the group's session rows, then app panels with a row of
    /// their own, in sidebar order; a panel nested under a session row is part of that row (GH #27). Each is
    /// (row key as `session open` takes it, active).
    fn current_group_rows(&self) -> Vec<(String, bool)> {
        let ws = self.ws_index();
        self.view().sidebar.groups.into_iter().find(|g| g.index == ws).map(|g| g.sessions.iter().map(|r| (sidebar_row_key(r), r.active)).collect()).unwrap_or_default()
    }

    /// GH #29: the sidebar row the focused pane makes active, as the view marks it (its key): a terminal's
    /// session; a panel's owner session (GH #27), else the panel's own row. With the focused pane.
    fn focused_row_key(&self) -> Option<(String, PaneRef)> {
        let p = self.focused_pane()?;
        if !p.is_web() {
            return self.pane_session(p).map(|n| (n, p));
        }
        let owner = self.tab().and_then(|t| self.tab_owner(t)).filter(|(h, sid, _)| self.sessions.iter().any(|s| s.host_id == *h && s.id == *sid));
        Some((owner.map(|o| o.2).unwrap_or_else(|| format!("{WEB_HOST_NAME}/{}", p.pane_id)), p))
    }

    /// GH #29: `session back-and-forth`: the most recently focused row other than the current one that is still
    /// in the sidebar (any workspace): the pane last focused in it, else the row as a click opens it.
    fn session_back_and_forth(&mut self, fx: &mut Vec<Effect>) {
        let cur = self.focused_row_key().map(|k| k.0);
        let rows: BTreeSet<String> = self.view().sidebar.sessions.iter().map(sidebar_row_key).collect();
        let Some((key, pane)) = self.session_mru.iter().find(|(k, _)| Some(k) != cur.as_ref() && rows.contains(k)).cloned() else {
            self.toast("no previous session", "info");
            return;
        };
        if self.all_panes().contains(&pane) {
            self.set_focus_pane(pane, fx);
        } else {
            self.session_open(&key, fx);
        }
    }

    /// GH #29: `session switch`: the palette listing every sidebar row (again: close it). ⏎ right away goes
    /// to the most recent other row (the first row is the current one).
    fn session_switch_open(&mut self) {
        if self.palette.open && self.palette.sessions {
            self.palette = PaletteState::default();
            self.focus = FocusArea::Pane;
            return;
        }
        self.engine.cancel();
        self.palette = PaletteState { open: true, sessions: true, ..Default::default() };
        self.focus = FocusArea::Palette;
        self.palette_refresh();
        let cur = self.focused_row_key().map(|k| k.0);
        if let Some(i) = self.palette.items.iter().position(|it| it.c.row != cur) {
            self.palette.selected = i;
        }
    }

    /// GH #29: palette rows for the sidebar rows of every workspace (sessions, app panels: own rows and those
    /// nested under a session), in sidebar order, or for the switcher (`switcher`) most recently focused first
    /// (a nested panel right after its session). A row runs `session open <key>`, as a click on it does.
    fn session_candidates(&self, switcher: bool) -> Vec<Candidate> {
        let groups = self.view().sidebar.groups;
        let rank = |k: &str| self.session_mru.iter().position(|(x, _)| x == k).unwrap_or(usize::MAX);
        let mut out: Vec<(usize, Candidate)> = Vec::new();
        for g in &groups {
            let chip = if g.name == g.index { format!("[{}]", g.index) } else { format!("[{}] {}", g.index, g.name) };
            for r in &g.sessions {
                let owner = sidebar_row_key(r);
                for (row, nested) in std::iter::once((r, false)).chain(r.panels.iter().map(|p| (p, true))) {
                    let key = sidebar_row_key(row);
                    let web = row.kind == SidebarRowKind::Web;
                    let hosts: Vec<&str> = row.host_dots.iter().map(|d| d.name.as_str()).collect();
                    let mut sub = vec![chip.clone()];
                    if !hosts.is_empty() {
                        sub.push(hosts.join(" "));
                    }
                    if nested {
                        sub.push(format!("in {}", r.name));
                    }
                    sub.extend(if web { row.app.clone() } else { row.branch.clone() });
                    let run = Command::Session(SessionCmd::Open(key.clone())).to_string();
                    out.push((
                        rank(&owner),
                        Candidate {
                            kind: if web { ItemKind::Web } else { ItemKind::Session },
                            title: row.name.clone(),
                            subtitle: sub.join(" · "),
                            host: hosts.first().map(|h| h.to_string()),
                            action: PaletteAction::Run { commands: vec![run] },
                            // the switcher's order is the focus order, not palette use
                            history_key: (!switcher).then(|| format!("session:{key}")),
                            icon: if web { row.glyph.clone() } else { String::new() },
                            search: [row.app.clone().unwrap_or_default(), row.detail.clone()].join(" ").trim().to_string(),
                            workspace: Some(g.index.clone()),
                            workspace_color: g.color,
                            agents: row.agents.clone(),
                            row: Some(owner.clone()),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        if switcher {
            out.sort_by_key(|(r, _)| *r); // stable: sidebar order among rows never focused
        }
        out.into_iter().map(|(_, c)| c).collect()
    }

    /// `session new`: a session on `host` (else the focused pane's machine), named `name`
    /// or the first free `shell`, `shell 2`, … (sidebar rows go by name).
    fn new_session(&mut self, name: Option<String>, host: Option<String>, fx: &mut Vec<Effect>) {
        // A new session belongs to the workspace, even after a cross-host split.
        let host = host.or_else(|| self.workspace_host().map(str::to_owned));
        match self.host_for(&host) {
            Ok(h) => {
                let name = name.unwrap_or_else(|| self.free_session_name());
                fx.push(Effect::SessionNew { host_id: h, name: Some(name) });
            }
            Err(e) => self.toast(e, "error"),
        }
    }

    /// Ask for a session name; ⏎ runs `command <text>` (`tab rename` also names the view).
    fn rename_session_prompt(&mut self, command: &str) {
        let cur = self.focused_pane().and_then(|p| self.pane_session(p));
        match cur {
            Some(n) => self.open_prompt("Rename session", command, &format!("New name for {n}")),
            // GH #3: a web pane (its sidebar row's double click lands here) has no session
            None if self.focused_pane().is_some_and(|p| p.is_web()) => self.toast("a web pane has no session to rename", "info"),
            None if self.focused_pane().is_some() => self.open_prompt("Rename session", command, "New session name"),
            None => self.toast("no session to rename", "info"),
        }
    }

    pub fn open_prompt(&mut self, title: &str, command: &str, placeholder: &str) {
        self.engine.cancel();
        self.palette = PaletteState {
            open: true,
            prompt: Some(PalettePrompt { title: title.into(), command: command.into(), placeholder: placeholder.into() }),
            ..Default::default()
        };
        self.focus = FocusArea::Palette;
        self.palette_refresh();
    }

    /// Open the palette as a confirm dialog for `commands` (when they need one).
    pub fn open_confirm(&mut self, commands: &[String]) -> bool {
        let Some(c) = self.confirm_for(commands) else { return false };
        self.engine.cancel();
        self.palette = PaletteState { open: true, confirm: Some(c), ..Default::default() };
        self.focus = FocusArea::Palette;
        self.palette_refresh();
        true
    }

    /// B2: commands that destroy work ask first when run from the palette.
    fn confirm_for(&self, commands: &[String]) -> Option<PaletteConfirm> {
        let detail = "⏎ to confirm · esc to cancel".to_string();
        for s in commands {
            let Ok(v) = command::parse_chain(s) else { continue };
            for c in v {
                let title = match &c {
                    Command::Tab(TabCmd::Close) => {
                        let t = self.tab()?;
                        let n = t.layout.leaves().len();
                        format!("Close tab “{}” and its {n} pane{}", t.name, if n == 1 { "" } else { "s" })
                    }
                    Command::Pane(PaneCmd::Kill) => "Kill the process in this pane".into(),
                    Command::Git(GitCmd::Discard(u)) => format!("Discard this {} (can't be undone)", if *u == GitUnit::Hunk { "hunk" } else { "file's changes" }),
                    _ => continue,
                };
                return Some(PaletteConfirm { title, detail, commands: commands.to_vec() });
            }
        }
        None
    }

    fn palette_refresh(&mut self) {
        let c = self.palette_candidates();
        if self.palette.prompt.is_some() || self.palette.confirm.is_some() {
            // fixed rows: no ranking / filtering by the typed text
            self.palette.items = c.into_iter().map(|c| palette::PaletteItem { c, score: 0 }).collect();
            self.palette.selected = self.palette.selected.min(self.palette.items.len().saturating_sub(1));
            return;
        }
        if self.palette.sessions {
            // GH #29: one list in focus order (ties keep it), no sections, no command filtering
            self.palette.items = palette::rank(&self.palette.query, c, &palette::History::default(), 200);
            self.palette.selected = self.palette.selected.min(self.palette.items.len().saturating_sub(1));
            return;
        }
        let q = self.palette.query.trim().to_lowercase();
        let mut items = palette::rank(&self.palette.query, c, &self.history, 50);
        // B2: a destructive command never outranks its harmless sibling (`close` → Close pane)
        if !q.is_empty() {
            for it in items.iter_mut() {
                if let PaletteAction::Run { commands } = &it.c.action {
                    if self.confirm_for(commands).is_some() {
                        it.score -= 40;
                    }
                }
            }
            items.sort_by_key(|i| std::cmp::Reverse(i.score));
        }
        // unbound commands only when the query is their beginning (`inspector lay…`,
        // `Diff lay…`), so a short query lists what's on a key (mock: 3 rows for `spl`)
        if !q.is_empty() && self.palette.choose_host.is_none() {
            items.retain(|it| {
                it.c.kind != ItemKind::Command
                    || it.c.binding.is_some()
                    || it.c.host.is_some()
                    || matches!(it.c.action, PaletteAction::ChooseHost { .. })
                    || it.c.title.to_lowercase().starts_with(&q)
                    || it.c.search.starts_with(&q)
            });
        }
        self.palette.items = palette::group_by_kind(items);
        self.palette.selected = self.palette.selected.min(self.palette.items.len().saturating_sub(1));
    }

    fn palette_accept(&mut self, fx: &mut Vec<Effect>) {
        let Some(item) = self.palette.items.get(self.palette.selected).cloned() else { return };
        // B2: first ⏎ on a destructive command only asks
        if self.palette.confirm.is_none() && self.palette.prompt.is_none() {
            if let PaletteAction::Run { commands } = &item.c.action {
                if let Some(c) = self.confirm_for(commands) {
                    self.palette = PaletteState { open: true, confirm: Some(c), ..Default::default() };
                    self.focus = FocusArea::Palette;
                    self.palette_refresh();
                    return;
                }
            }
        }
        if self.palette.prompt.is_some() && self.palette.query.trim().is_empty() {
            return; // nothing typed yet
        }
        let was_dialog = self.palette.confirm.is_some() || self.palette.prompt.is_some();
        self.palette.open = false;
        self.palette.sessions = false;
        self.palette.confirm = None;
        self.palette.prompt = None;
        self.focus = FocusArea::Pane;
        if was_dialog {
            if let PaletteAction::Run { commands } = item.c.action {
                for s in commands {
                    match command::parse_chain(&s) {
                        Ok(v) => {
                            for c in v {
                                fx.extend(self.run(c));
                            }
                        }
                        Err(e) => self.toast(e.message, "error"),
                    }
                }
            }
            return;
        }
        if let Some(k) = &item.c.history_key {
            self.history.record(k);
        }
        match item.c.action {
            PaletteAction::Run { commands } => {
                for s in commands {
                    match command::parse_chain(&s) {
                        Ok(v) => {
                            for c in v {
                                fx.extend(self.run(c));
                            }
                        }
                        Err(e) => self.toast(e.message, "error"),
                    }
                }
            }
            PaletteAction::FocusPane { pane } => self.set_focus_pane(pane, fx),
            PaletteAction::ChooseHost { command } => {
                self.palette = PaletteState { open: true, choose_host: Some(command), ..Default::default() };
                self.focus = FocusArea::Palette;
                self.palette_refresh();
            }
            PaletteAction::Worktree { host, path } => {
                if let Some(h) = self.host_by_name(&host) {
                    let name = path.rsplit('/').next().map(String::from);
                    fx.push(Effect::SessionNew { host_id: h, name });
                }
            }
        }
    }

    // ---------------------------------------------------------------- sizes / persist

    fn sync_sizes(&mut self, fx: &mut Vec<Effect>) {
        let mut seen = BTreeSet::new();
        for wi in 0..self.windows.len() {
            let vp = self.windows[wi].viewport;
            if vp.cell_w <= 0.0 || vp.cell_h <= 0.0 {
                continue;
            }
            // h16: hosted panes take their grid from the host's terminal area
            let hosted = self.hosted.get(&self.windows[wi].id.0).cloned().unwrap_or_default();
            for h in &hosted {
                if !self.panes.contains_key(&h.pane) || !seen.insert(h.pane) {
                    continue;
                }
                let size = hosted_grid(h, &vp);
                if self.sizes.get(&h.pane) != Some(&size) {
                    self.sizes.insert(h.pane, size);
                    fx.push(Effect::Resize { pane: h.pane, cols: size.0, rows: size.1 });
                }
            }
            for (p, r) in self.tab_rects(wi) {
                if seen.contains(&p) || p.is_web() {
                    continue;
                }
                let g = self.chrome(wi).0;
                let (_, _, _, c, rr) = self.pane_geom_t(&g, r);
                let size = (c.max(1), rr.max(1));
                seen.insert(p);
                if self.sizes.get(&p) != Some(&size) {
                    self.sizes.insert(p, size);
                    fx.push(Effect::Resize { pane: p, cols: size.0, rows: size.1 });
                }
            }
        }
    }

    /// h16: the hosted pane under window point (x, y), with its terminal area.
    pub fn hosted_at(&self, window: u64, x: f64, y: f64) -> Option<HostedPane> {
        self.hosted.get(&window)?.iter().rev().find(|h| h.rect().contains(x, y)).copied()
    }

    pub fn persisted(&self) -> Persisted {
        let mut workspaces = self.workspaces.clone();
        Self::clear_configured_names(&self.active.config, &mut workspaces);
        Persisted { version: 1, workspaces, windows: self.windows.clone(), next_id: self.next_id, web_panes: self.web_panes.clone(), sidebar_foot: self.sidebar_foot, sidebar_foot_h: self.sidebar_foot_h }
    }

    pub fn persist_json(&self) -> String {
        serde_json::to_string(&self.persisted()).unwrap_or_default()
    }

    fn finish(&mut self, fx: &mut Vec<Effect>) {
        self.sync_sizes(fx);
        // GH #29: the focused sidebar row leads the session MRU (`session back-and-forth`, `session switch`)
        if let Some((k, p)) = self.focused_row_key() {
            match self.session_mru.first_mut() {
                Some(f) if f.0 == k => f.1 = p,
                _ => {
                    self.session_mru.retain(|f| f.0 != k);
                    self.session_mru.insert(0, (k, p));
                    self.session_mru.truncate(64);
                }
            }
        }
        // web panes have no daemon: nothing addressed to one leaves the model (keys, resizes, focus, close…)
        fx.retain(|e| !e.targets_web());
        if !self.web_panes.is_empty() {
            let live: BTreeSet<PaneId> = self.workspaces.values().flat_map(|w| w.tabs.iter().flat_map(|t| t.layout.leaves())).filter(|p| p.is_web()).map(|p| p.pane_id).collect();
            self.web_panes.retain(|id, _| live.contains(id));
        }
        self.web_reloads.retain(|id, _| self.web_panes.contains_key(id));
        // m9: a workspace with no panes has nothing to follow — its Changes tab goes
        // (it kept showing a closed pane's diff); an emptied inspector gives focus back
        for ws in self.workspaces.values_mut() {
            if ws.tabs.is_empty() {
                while let Some(i) = ws.inspector.tabs.iter().position(|t| t.follow && !t.pinned) {
                    let t = ws.inspector.tabs.remove(i);
                    if ws.inspector.active > i || ws.inspector.active >= ws.inspector.tabs.len() {
                        ws.inspector.active = ws.inspector.active.saturating_sub(1);
                    }
                    fx.push(Effect::CloseResource { host_id: t.resource.host_id, kind: t.resource.kind, uri: t.resource.uri });
                }
            }
        }
        if matches!(self.focus, FocusArea::Inspector(_)) && self.workspace().is_none_or(|w| w.inspector.tabs.is_empty()) {
            self.focus = FocusArea::Pane;
        }
        crate::agents::sync(self, fx);
    }

    // ---------------------------------------------------------------- pair a phone

    /// `pair-phone …` (docs/mobile.md): the sheet's state; every change asks for a new QR.
    fn pair_phone(&mut self, cmd: crate::command::PairCmd, fx: &mut Vec<Effect>) {
        use crate::command::PairCmd;
        let ask = match cmd {
            PairCmd::Open => {
                if self.pair.is_none() {
                    let hosts = self.hosts_in_order().into_iter().map(|h| (h.name.clone(), h.state == ConnState::Connected)).collect::<Vec<_>>();
                    self.pair = Some(crate::pair::PairSheet::new(hosts));
                }
                true
            }
            PairCmd::Close => {
                self.pair = None;
                false
            }
            _ if self.pair.is_none() => {
                self.toast("pair-phone: the Pair a phone sheet is not open", "error");
                false
            }
            PairCmd::Toggle(h) => {
                let found = self.pair.as_mut().is_some_and(|p| p.toggle(&h));
                if !found {
                    self.toast(format!("pair-phone: no machine `{h}` on the sheet"), "error");
                }
                found
            }
            PairCmd::Label(None) => {
                let cur = self.pair.as_ref().map(|p| p.label.clone()).unwrap_or_default();
                self.open_prompt("Phone name", "pair-phone label", &format!("Name for this phone ({cur})"));
                false
            }
            PairCmd::Label(Some(l)) => {
                let l = l.trim();
                if let Some(p) = self.pair.as_mut() {
                    p.label = if l.is_empty() { crate::pair::DEFAULT_LABEL.into() } else { l.chars().take(64).collect() };
                }
                true
            }
            PairCmd::Regenerate => true,
        };
        if ask {
            if let Some((hosts, label, generation)) = self.pair.as_mut().and_then(|p| p.request()) {
                fx.push(Effect::PairPhone { hosts, label, generation });
            }
        }
    }

    /// The I/O layer's answer to [`Effect::PairPhone`]. A stale one (the sheet changed since, or closed) is dropped.
    pub fn pair_done(&mut self, generation: u64, r: Result<crate::pair::PairDone, String>) {
        if let Some(p) = self.pair.as_mut() {
            p.finish(generation, r);
        }
    }

    // ---------------------------------------------------------------- view

    /// Hosts in sidebar order: an unconfigured local Mac first, then `[hosts.*]`
    /// in config file order, then any other host by name.
    pub fn hosts_in_order(&self) -> Vec<&HostState> {
        let order = &self.active.config.host_order;
        let mut v: Vec<&HostState> = self.hosts.values().collect();
        v.sort_by_key(|h| {
            match order.iter().position(|n| *n == h.name) {
                Some(i) => (1u8, i, String::new()),
                None if h.local && h.order.is_none() => (0, 0, String::new()),
                None => match h.order {
                    Some(o) => (2, o as usize, String::new()),
                    None => (3, 0, h.name.clone()),
                },
            }
        });
        v
    }

    pub fn view(&self) -> ViewModel {
        let colors = self.host_colors();
        let full = |h: HostId| colors.get(&h).copied().unwrap_or(self.active.theme.foreground);
        // V7: one host state for every surface — a host that isn't connected has its
        // machine color dimmed everywhere it appears (dots, pane header, focus line, tabs,
        // status bar). The sidebar host row keeps the full color plus `off` (the row dims).
        let dim_to = self.active.theme.token("term").unwrap_or(self.active.theme.background);
        let off = |h: HostId| self.host_off(h);
        let color = |h: HostId| if off(h) { full(h).mix(dim_to, HOST_OFF_DIM) } else { full(h) };
        let dot = |h: HostId| MachineDot { name: self.host_name(h), color: color(h), off: off(h) };
        let km = &self.active.keymap;
        let mut windows = Vec::new();
        for wi in 0..self.windows.len() {
            let w = &self.windows[wi];
            let (g, area, sidebar, insp, status, tabs_r) = self.chrome(wi);
            let ws = self.workspaces.get(&w.workspace);
            let tab = ws.and_then(|ws| ws.tabs.get(ws.active_tab));
            let mut panes = Vec::new();
            let mut handles = Vec::new();
            if let Some(t) = tab {
                // GH #29: pane hints number the tab's panes in layout order (`focus index <n>`)
                let leaves = t.layout.leaves();
                let hint = |p: PaneRef| (self.engine.mode == PANE_HINTS_MODE).then(|| leaves.iter().position(|x| *x == p)).flatten().filter(|i| *i < 9).map(|i| (i + 1).to_string());
                for (p, r) in self.tab_rects(wi) {
                    let (rect, header_rect, term_rect, cols, rows) = self.pane_geom_t(&g, r);
                    if p.is_web() {
                        let mut v = self.web_pane_view(p, t, (rect, header_rect, term_rect, cols, rows));
                        v.hint = hint(p);
                        panes.push(v);
                        continue;
                    }
                    let info = self.panes.get(&p).cloned().unwrap_or_default();
                    let focused = p == t.focused && self.focus == FocusArea::Pane;
                    let is_focused_leaf = p == t.focused;
                    let hn = self.host_name(p.host_id);
                    let ps = self.pane_state_view(p.host_id, &info);
                    panes.push(PaneView {
                        id: format!("pane:{hn}/{}", p.pane_id),
                        pane: p,
                        rect,
                        header_mid: crate::view::header_mid(&header_rect),
                        header_rect,
                        term_rect,
                        cols,
                        rows,
                        focused,
                        dimmed: !is_focused_leaf,
                        zoomed: t.zoomed == Some(p),
                        focus_line: is_focused_leaf.then(|| color(p.host_id)),
                        header: {
                            let (path, mut right) = self.pane_header_labels(&info);
                            // A6: the state pill takes the header's right label slot
                            if ps.overlay.is_some() {
                                right = None;
                            }
                            let diagnostics = info.nvim.as_ref().map(|n| n.diagnostics).filter(|d| *d != Default::default());
                            let agent = self.agents.pane_badge(p);
                            let app_badges = self.apps.pane_badge(&hn, p, self.now_ms);
                            let agent_human = self.agents.sessions.pane_human(p); // f52
                            PaneHeader { machine: hn, machine_color: color(p.host_id), cwd: tilde(&info.cwd), branch: info.branch.clone(), title: info.title.clone(), path, right, diagnostics, agent, app_badges, agent_human }
                        },
                        exited: info.exited,
                        conn: ps.conn,
                        overlay: ps.overlay,
                        overlay_color: ps.overlay_color,
                        content_alpha: ps.content_alpha,
                        actions: ps
                            .actions
                            .into_iter()
                            .map(|a| PaneAction { id: format!("{}:{}/{}", a.id, self.host_name(p.host_id), p.pane_id), ..a })
                            .collect(),
                        web: None,
                        hint: hint(p),
                    });
                }
                if t.zoomed.is_none() {
                    for h in t.layout.handles(g.grid()) {
                        let r = match h.axis {
                            layout::Axis::H => Rect::new(h.pos, h.span.y, 0, h.span.h),
                            layout::Axis::V => Rect::new(h.span.x, h.pos, h.span.w, 0),
                        };
                        let mut pr = g.to_points(r);
                        match h.axis {
                            layout::Axis::H => {
                                pr.x -= 3.0;
                                pr.w = 6.0;
                            }
                            layout::Axis::V => {
                                pr.y -= 3.0;
                                pr.h = 6.0;
                            }
                        }
                        handles.push(HandleView { path: h.path, boundary: h.boundary, axis: h.axis, rect: pr });
                    }
                }
            }
            let tabs = ws
                .map(|ws| {
                    ws.tabs
                        .iter()
                        .enumerate()
                        .map(|(i, t)| TabView { id: format!("tab:{}", i + 1), name: t.name.clone(), index: i + 1, active: i == ws.active_tab })
                        .collect()
                })
                .unwrap_or_default();
            windows.push(WindowView {
                id: w.id.0,
                workspace: w.workspace.clone(),
                tabs,
                panes,
                handles,
                sidebar_rect: sidebar,
                sidebar_scroll: SidebarScroll::default(),
                inspector_rect: insp,
                status_rect: status,
                tabs_rect: tabs_r,
                pane_area: area,
                empty: tab.is_none().then(|| self.empty_workspace_view(&w.workspace)),
            });
        }

        // sidebar
        let cur_ws = self.ws_index();
        let mut wss: Vec<&Workspace> = self.workspaces.values().filter(|w| !w.tabs.is_empty() || w.index == cur_ws || self.active.config.workspaces.contains_key(&w.index) || w.index.len() == 1 && w.index.as_bytes()[0].is_ascii_digit()).collect();
        wss.sort_by_key(|w| ws_order(&w.index));
        let workspaces: Vec<WorkspaceRow> = wss
            .iter()
            .map(|w| WorkspaceRow {
                id: format!("sidebar.ws:{}", w.index),
                index: w.index.clone(),
                name: w.name.clone(),
                active: w.index == cur_ws,
                panes: w.tabs.iter().map(|t| t.layout.leaves().len()).sum(),
                color: self.active.config.workspaces.get(&w.index).and_then(|c| c.color),
            })
            .collect();
        // sessions grouped by name across hosts
        let mut groups: Vec<(String, Vec<&SessionInfo>)> = Vec::new();
        let mounted: BTreeSet<SessionId> = self.all_panes().iter().filter_map(|p| self.panes.get(p).and_then(|i| i.session_id)).collect();
        // an app's own sessions (`app:<app>…`, its agents' panes) are listed only while a workspace shows them
        for s in self.sessions.iter().filter(|s| !s.name.starts_with("app:") || mounted.contains(&s.id)) {
            match groups.iter_mut().find(|g| g.0 == s.name) {
                Some(g) => g.1.push(s),
                None => groups.push((s.name.clone(), vec![s])),
            }
        }
        let focused_session = self.focused_pane().and_then(|p| self.pane_session(p));
        let web = self.web_pane_rows();
        let theme = &self.active.theme;
        let host_rank: Vec<HostId> = self.hosts_in_order().into_iter().map(|h| h.id).collect();
        let mut sessions: Vec<SessionRow> = groups
            .into_iter()
            .map(|(name, ss)| {
                let status = ss.iter().map(|s| s.status).max_by_key(|s| status_rank(*s)).unwrap_or_default();
                // machine dots: the session's own host(s) first, then hosts of its panes
                // in sidebar order
                let mut hosts: Vec<HostId> = Vec::new();
                for s in &ss {
                    if !hosts.contains(&s.host_id) {
                        hosts.push(s.host_id);
                    }
                }
                let mut extra: Vec<HostId> = Vec::new();
                for p in self.panes.keys() {
                    if self.pane_session(*p).as_deref() == Some(&name) && !hosts.contains(&p.host_id) && !extra.contains(&p.host_id) {
                        extra.push(p.host_id);
                    }
                }
                extra.sort_by_key(|h| host_rank.iter().position(|x| x == h).unwrap_or(usize::MAX));
                hosts.extend(extra);
                let branch = ss.iter().find_map(|s| s.branch.clone());
                let attention = ss.iter().find_map(|s| s.attention.clone()).or_else(|| (status == Status::Waiting).then(|| "needs input".to_string()));
                let detail = match (&branch, &attention) {
                    // V22: the attention text leads, so truncation eats the branch, not "needs input"
                    (Some(b), Some(a)) => format!("{a} · {b}"),
                    (Some(b), None) => b.clone(),
                    (None, Some(a)) => a.clone(),
                    (None, None) => ss.iter().find_map(|s| s.cwd.as_deref().map(tilde)).unwrap_or_default(),
                };
                // an explicit workspace on any same-named session wins over inferred ones
                let workspace = ss
                    .iter()
                    .find_map(|s| s.workspace.clone().filter(|w| self.workspaces.contains_key(w)))
                    .or_else(|| ss.iter().find_map(|s| self.session_workspace(s)));
                let status_color = match status {
                    Status::Waiting => self.active.config.status_colors.get("waiting").copied().or_else(|| theme.token("warn")),
                    s => self.active.config.status_colors.get(status_name(s)).copied(),
                };
                let agents = ss.iter().find_map(|s| self.agents.session_badge((s.host_id, s.id)));
                // GH #27: its panels (web panes in its tabs); a focused one makes the session the active row
                // the app's status text is the same on each of its panels: the first one shows it
                let mut panels = web.under(&name);
                let mut shown: BTreeSet<String> = BTreeSet::new();
                for p in &mut panels {
                    if p.attention.is_none() && !shown.insert(p.app.clone().unwrap_or_default()) {
                        p.detail.clear();
                    }
                }
                SessionRow {
                    agents,
                    id: format!("sidebar.session:{name}"),
                    glyph: status.glyph().into(),
                    status,
                    status_color,
                    pulse: status == Status::Running,
                    branch,
                    host_dots: hosts.iter().map(|h| dot(*h)).collect(),
                    active: focused_session.as_deref() == Some(&name) || panels.iter().any(|r| r.active),
                    name,
                    detail,
                    attention,
                    workspace,
                    kind: SidebarRowKind::Session,
                    app: None,
                    pane: None,
                    panels,
                    key_hint: None,
                }
            })
            .collect();
        // GH #3: web panes (app panels) without a session tab, after the sessions, in workspace / tab / layout order
        sessions.extend(web.own);
        let hosts: Vec<HostRow> = self
            .hosts_in_order()
            .into_iter()
            .map(|h| HostRow {
                id: format!("sidebar.host:{}", h.name),
                name: h.name.clone(),
                color: full(h.id),
                state: h.state.name().into(),
                latency: h.latency_ms.map(|l| format!("{l} ms")),
                label: self.host_label(h).0,
                off: self.host_label(h).1,
            })
            .collect();
        let mut sidebar_groups: Vec<SidebarGroup> = workspaces
            .iter()
            .map(|w: &WorkspaceRow| SidebarGroup {
                id: w.id.clone(),
                index: w.index.clone(),
                name: w.name.clone(),
                active: w.active,
                key: km.display_binding(&Command::Workspace(w.index.clone())),
                color: w.color,
                sessions: sessions
                    .iter()
                    .filter(|r| r.workspace.as_deref().unwrap_or(cur_ws.as_str()) == w.index)
                    .cloned()
                    .collect(),
            })
            .collect();
        // GH #29: while the prefix is pending, each row of the current workspace shows the key selecting it
        if let Some(pend) = self.engine.pending_seq().filter(|_| self.engine.mode == "main") {
            if let Some(g) = sidebar_groups.iter_mut().find(|g| g.index == cur_ws) {
                for (i, r) in g.sessions.iter_mut().enumerate() {
                    r.key_hint = select_key_hint(km, pend, i + 1);
                }
            }
        }
        let foot = self.sidebar_foot_view(hosts.len());
        let sidebar = SidebarView {
            visible: self.sidebar_visible,
            right: self.active.config.ui.sidebar_position == config::SidebarPosition::Right,
            workspaces,
            sessions,
            hosts,
            groups: sidebar_groups,
            foot,
        };

        for window in &mut windows {
            if let Some(rect) = window.sidebar_rect {
                let (offset, hosts) = self.sidebar_scroll.get(&window.id).copied().unwrap_or_default();
                window.sidebar_scroll = sidebar.scroll_layout(rect.h, &window.workspace, offset, hosts);
            }
        }

        // status bar
        let ctx = StateCtx { s: self, ext: None };
        let pending = self.engine.pending_seq().map(keys::seq_glyph);
        let mut hints = Vec::new();
        if let Some(seq) = self.engine.pending_seq() {
            // right after the prefix: the mock's short set (full list is the which-key popover)
            let short = if seq.len() == 1 && seq[0] == km.prefix { status_prefix_hints(km) } else { vec![] };
            if short.is_empty() {
                for e in self.engine.which_key(km).into_iter().take(10) {
                    hints.push(KeyHint { key: e.key, title: e.title, command: None });
                }
            } else {
                hints = short;
            }
        } else if !status_mode_hints(km, &self.engine.mode).is_empty() {
            hints = status_mode_hints(km, &self.engine.mode);
        } else if self.engine.mode != "main" {
            let mut seen = BTreeSet::new();
            for b in km.bindings.iter().filter(|b| b.mode == self.engine.mode && b.when.is_none()) {
                let k = keys::seq_glyph(&b.seq);
                if seen.insert(k.clone()) {
                    hints.push(KeyHint { key: k, title: b.title(), command: None });
                }
            }
        }
        let keys_to = self.engine.active_passthrough(km, &ctx).map(|r| match r.label.as_deref() {
            Some("nested-mux") | None => {
                let fi = self.focused_info();
                fi.and_then(|i| i.program.clone()).filter(|p| ["herdr", "tmux", "zellij", "screen"].contains(&p.as_str())).unwrap_or_else(|| "herdr".into())
            }
            Some(l) => l.to_string(),
        });
        let fp = self.focused_pane();
        // m8: a zoomed tab says so (and how to undo it) when nothing else is pending
        let zoomed = self.tab().is_some_and(|t| t.zoomed.is_some());
        if zoomed && hints.is_empty() && self.engine.mode == "main" {
            let key = km.display_binding(&Command::Zoom).unwrap_or_else(|| "zoom".into());
            hints.push(KeyHint { key, title: "unzoom".into(), command: Some(Command::Zoom.to_string()) });
        }
        // m14: idle main mode still says how to get going (after a prefix timeout too)
        if hints.is_empty() && self.engine.mode == "main" && self.engine.pending_seq().is_none() {
            if let Some(k) = km.display_binding(&Command::Palette) {
                hints.push(KeyHint { key: k, title: "commands".into(), command: Some(Command::Palette.to_string()) });
            }
            hints.push(KeyHint { key: km.prefix.glyph(), title: "keys".into(), command: Some("@prefix".into()) });
            // the inspector (and its "+") hides when its last tab closes: say how to bring one back
            if fp.is_some() && self.workspace().is_some_and(|w| w.inspector.tabs.is_empty()) {
                let c = Command::Inspector(InspectorCmd::Picker);
                if let Some(k) = km.display_binding(&c) {
                    hints.push(KeyHint { key: k, title: "inspector".into(), command: Some(c.to_string()) });
                }
            }
        }
        let status = StatusView {
            zoomed,
            relay: self.relay.status(self.now_ms),
            agents: self.agents.status(),
            apps: self.apps.status_items(),
            mode: (self.engine.mode != "main").then(|| self.engine.mode.clone()),
            mode_label: self.engine.mode.clone(),
            pending: pending.clone(),
            hints,
            keys_to: keys_to.map(|k| format!("keys → {k}")),
            driving: self.driving.as_ref().map(|d| match &d.doing {
                Some(x) => format!("{} is driving · {x} esc to stop", d.agent),
                None => format!("{} is driving · esc to stop", d.agent),
            }),
            say: self.say.clone(),
            machine: fp.map(|p| dot(p.host_id)),
            branch: self.focused_info().and_then(|i| i.branch.clone()),
            ahead: self.focused_info().and_then(|i| i.ahead).filter(|n| *n > 0),
            behind: self.focused_info().and_then(|i| i.behind).filter(|n| *n > 0),
            context: fp.map(|p| {
                let mut parts = vec![self.host_name(p.host_id)];
                let fi = self.focused_info();
                if let Some(b) = fi.and_then(|i| i.branch.clone()) {
                    parts.push(b);
                }
                let mut ab = String::new();
                if let Some(a) = fi.and_then(|i| i.ahead).filter(|n| *n > 0) {
                    ab.push_str(&format!("↑{a}"));
                }
                if let Some(b) = fi.and_then(|i| i.behind).filter(|n| *n > 0) {
                    if !ab.is_empty() {
                        ab.push(' ');
                    }
                    ab.push_str(&format!("↓{b}"));
                }
                if !ab.is_empty() {
                    parts.push(ab);
                }
                parts.join(" · ")
            }),
        };
        let which_key = (self.engine.which_key_visible()).then(|| {
            let entries = self.engine.which_key(km);
            let mut groups: Vec<WhichKeyGroup> = Vec::new();
            for e in entries {
                let t = e.group.title().to_string();
                let hint = KeyHint { key: e.key, title: e.title, command: None };
                match groups.iter_mut().find(|g| g.title == t) {
                    Some(g) => g.entries.push(hint),
                    None => groups.push(WhichKeyGroup { title: t, entries: vec![hint] }),
                }
            }
            WhichKeyView { sequence: pending.clone().unwrap_or_default(), groups }
        });
        let palette = self.palette.open.then(|| PaletteView {
            query: self.palette.query.clone(),
            placeholder: self.palette.prompt.as_ref().map(|p| p.placeholder.clone()).or_else(|| self.palette.sessions.then(|| "Switch to a session or app panel".into())),
            mode: if self.palette.sessions {
                "sessions".into()
            } else if self.palette.prompt.is_some() {
                "prompt".into()
            } else if self.palette.confirm.is_some() {
                "confirm".into()
            } else {
                "commands".into()
            },
            selected: self.palette.selected,
            items: self
                .palette
                .items
                .iter()
                .enumerate()
                .map(|(i, it)| PaletteRowView {
                    id: format!("palette.item:{i}"),
                    color: it.c.host.as_deref().and_then(|h| self.host_by_name(h)).map(color),
                    // GH #29: the switcher is one list in focus order (sessions and panels mixed)
                    section: if self.palette.sessions { "Sessions".into() } else { it.c.kind.section().into() },
                    section_start: i == 0 || !self.palette.sessions && self.palette.items[i - 1].c.kind != it.c.kind,
                    key_chips: it.c.binding.as_deref().map(key_chips).unwrap_or_default(),
                    matches: palette::match_positions(&self.palette.query, &it.c.title),
                    item: it.clone(),
                })
                .collect(),
        });
        let inspector = {
            let st = self.workspace().map(|w| w.inspector.clone()).unwrap_or_default();
            let mut kind_count: BTreeMap<String, usize> = BTreeMap::new();
            for t in &st.tabs {
                *kind_count.entry(kind_slug(&t.resource.kind)).or_default() += 1;
            }
            let mut kind_seen: BTreeMap<String, usize> = BTreeMap::new();
            InspectorView {
                visible: !st.tabs.is_empty(),
                collapsed: !self.inspector_visible,
                tabs: st
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let slug = kind_slug(&t.resource.kind);
                        let n = kind_seen.entry(slug.clone()).or_default();
                        *n += 1;
                        let id = if kind_count[&slug] == 1 { format!("insp.tab:{slug}") } else { format!("insp.tab:{slug}.{n}") };
                        InspectorTabView {
                            id,
                            title: t.title.clone(),
                            kind: t.resource.kind.clone(),
                            host: self.host_name(t.resource.host_id),
                            color: color(t.resource.host_id),
                            pinned: t.pinned,
                            follow: t.follow && !t.pinned,
                            active: i == st.active,
                            uri: t.resource.uri.clone(),
                        }
                    })
                    .collect(),
                content: st.tabs.get(st.active).map(|t| self.inspector_content(t, color(t.resource.host_id))),
                empty: st.tabs.is_empty().then(|| {
                    let open = km.display_binding(&Command::Inspector(InspectorCmd::Picker)).unwrap_or_else(|| "+".into());
                    EmptyView {
                        title: "Nothing open".into(),
                        detail: "Diffs, files, pages and logs from any machine open here.".into(),
                        hints: vec![KeyHint { key: open, title: "open".into(), command: None }],
                    }
                }),
            }
        };
        ViewModel {
            windows,
            sidebar,
            status,
            which_key,
            palette,
            picker: self.picker_view(&color),
            inspector,
            toasts: self.toasts.iter().map(|t| ToastView { id: t.id, text: t.text.clone(), level: t.level.clone(), key: t.key.clone(), action: t.action.clone() }).collect(),
            driving: self.driving.as_ref().map(|d| DrivingView { agent: d.agent.clone(), pointer: d.pointer, ripple: d.ripple }),
            connect: self.connect.as_ref().map(|c| ConnectView {
                id: "sheet.connect".into(),
                host: self.host_name(c.host_id),
                // R2 N2: the sheet brings the host online — always its real color, never the off-dim
                color: full(c.host_id),
                via: self.connect_via(c.host_id),
                steps: c.steps.iter().map(|s| ConnectStepView { name: s.name.clone(), state: s.state.clone(), detail: s.detail.clone() }).collect(),
                prompt: c.prompt.clone(),
                secret: c.secret,
                digits: c.digits,
                error: c.error.clone(),
                remember: c.remember,
                on_color: Some(full(c.host_id).text_on(&[self.active.theme.token("term").unwrap_or(Color::rgb(0, 0, 0)), self.active.theme.token("fg").unwrap_or(Color::rgb(255, 255, 255))])),
            }),
            consent: self.apps.consent_view(),
            hook: self.hook_sheet.clone(),
            pair: self.pair.as_ref().map(|p| p.view(|h| self.hosts.values().any(|x| x.name == h && x.state == ConnState::Connected))),
            theme: self.active.theme.clone(),
            host_colors: self.hosts.values().map(|h| (h.name.clone(), full(h.id))).collect(),
            focus: self.focus.name(),
            mode: self.engine.mode.clone(),
            terminal: crate::ghostty::settings(self.ghostty.as_ref().map(|(p, t)| (p.as_str(), t.as_str())), &self.active.config.font),
        }
    }
}

/// GH #29: the rest of the key sequence that runs `session select <n>` after the pending `pend` (`1` after ⌃S).
fn select_key_hint(km: &Keymap, pend: &[keys::Chord], n: usize) -> Option<String> {
    let want = Command::Session(SessionCmd::Select(n));
    km.bindings
        .iter()
        .find(|b| b.mode == "main" && b.when.is_none() && b.commands.len() == 1 && b.commands[0] == want && b.seq.len() > pend.len() && b.seq.starts_with(pend))
        .map(|b| keys::seq_glyph(&b.seq[pend.len()..]))
}

/// GH #29: a sidebar row's key as `session open` takes it (`sidebar.session:<key>`): the session name, or
/// `web/<pane>` for an app panel.
fn sidebar_row_key(r: &SessionRow) -> String {
    r.id.strip_prefix("sidebar.session:").map(str::to_owned).unwrap_or_else(|| r.name.clone())
}

/// Status-bar hints after the bare prefix (mock: `h j k l focus · c tab · \ split · o open · r resize`):
/// one hint per well-known command, keys of the four focus directions folded into one.
fn status_prefix_hints(km: &Keymap) -> Vec<KeyHint> {
    const WANT: [(&[&str], &str); 5] = [
        (&["focus left", "focus down", "focus up", "focus right"], "focus"),
        (&["session new"], "session"),
        (&["split right"], "split"),
        (&["inspector picker"], "open"),
        (&["mode resize"], "resize"),
    ];
    short_hints(km, "main", Some(km.prefix), &WANT)
}

/// Resize-mode hints (mock: `h j k l resize · = balance · esc done`).
fn status_mode_hints(km: &Keymap, mode: &str) -> Vec<KeyHint> {
    match mode {
        "resize" => short_hints(
            km,
            "resize",
            None,
            &[(&["resize left 2", "resize down 2", "resize up 2", "resize right 2"], "resize"), (&["balance-sizes"], "balance"), (&["mode main"], "done")],
        ),
        _ => vec![],
    }
}

/// One hint per wanted command group (all keys of a group must be bound), using the
/// first binding in `mode` (after `prefix`, if given) whose single command matches.
fn short_hints(km: &Keymap, mode: &str, prefix: Option<keys::Chord>, want: &[(&[&str], &str)]) -> Vec<KeyHint> {
    let n = if prefix.is_some() { 2 } else { 1 };
    let key_for = |cmd: &str| -> Option<String> {
        km.bindings
            .iter()
            .filter(|b| b.mode == mode && b.when.is_none() && b.seq.len() == n && prefix.is_none_or(|p| b.seq[0] == p) && b.commands.len() == 1)
            .find(|b| b.commands[0].to_string() == cmd)
            .map(|b| b.seq[n - 1].glyph())
    };
    let mut out = Vec::new();
    for (cmds, title) in want.iter().copied() {
        let keys: Vec<String> = cmds.iter().filter_map(|c| key_for(c)).collect();
        if keys.len() == cmds.len() {
            out.push(KeyHint { key: keys.join(" "), title: title.to_string(), command: (cmds.len() == 1).then(|| cmds[0].to_string()) });
        }
    }
    out
}

/// Picker row icon by resource kind (mock: `◧` page, `≡` file, `±` diff, `↻` url).
fn picker_icon(kind: &str) -> &'static str {
    match kind {
        "page" => "◧",
        "file" => "≡",
        "diff" => "±",
        "url" => "⊕", // V33: ↻ read as "reload"
        "log" => "☰",
        "pr" => "⇅",
        _ => "·",
    }
}

/// Commands that start a shell and take `--host`: the palette offers them per machine.
const HOST_SPAWNS: [&str; 3] = ["session new", "split right", "split down"];
/// Of those, the ones with a "… on…" machine-chooser row (mock: split right only).
const HOST_CHOOSERS: [&str; 2] = ["session new", "split right"];

/// Palette row icon for a command string (mock: `⫿` split right, `⊟` split down).
fn palette_icon(cmd: &str) -> &'static str {
    let w: Vec<&str> = cmd.split_whitespace().collect();
    match (w.first().copied().unwrap_or(""), w.get(1).copied().unwrap_or("")) {
        ("split", "right" | "left") => "⫿",
        ("split", _) => "⊟",
        ("tab", _) => "▭",
        ("focus", _) => "◎",
        ("resize" | "mode", _) => "⇔",
        ("zoom", _) => "⤢",
        ("inspector", _) => "◧",
        ("workspace", _) => "▦",
        ("pane", _) => "▢",
        ("web-pane", _) => "◫",
        ("theme", _) => "◐",
        _ => "›",
    }
}

/// Repo name of a path: `~/src/mmux.worktrees/feat-fanout` → `mmux`, `~/src/mmux` → `mmux`.
fn repo_name(path: &str) -> String {
    let p = path.trim_end_matches('/');
    if let Some(i) = p.find(".worktrees/") {
        return p[..i].rsplit('/').next().unwrap_or("").to_string();
    }
    p.rsplit('/').next().unwrap_or("").to_string()
}

fn status_rank(s: Status) -> u8 {
    match s {
        Status::Waiting => 3,
        Status::Running => 2,
        Status::Done => 1,
        Status::Idle => 0,
    }
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Running => "running",
        Status::Waiting => "waiting",
        Status::Done => "done",
        Status::Idle => "idle",
    }
}

/// Inspector tab id slug: diff, doc (pages), file, log, url, pr, plugin-<view>.
pub fn kind_slug(k: &str) -> String {
    match k {
        "page" => "doc".into(),
        k => k.replace(':', "-"),
    }
}

fn short(s: &str) -> String {
    s.chars().take(8).collect()
}

/// `⌃S r then h` → `["⌃S", "r", "h"]`; `⌃S \\` → `["⌃S", "\\"]`.
fn key_chips(b: &str) -> Vec<String> {
    b.split(' ').filter(|t| !t.is_empty() && *t != "then").map(str::to_string).collect()
}

/// Display form of a path (R3 N18): home-relative (`~/…`) and lexically normalized — no
/// `.` / `..` segments, no doubled slashes (`/Users/a/src/../x//y` → `~/x/y`).
pub fn tilde(p: &str) -> String {
    let p = normalize_path(p);
    for pre in ["/Users/", "/home/"] {
        if let Some(rest) = p.strip_prefix(pre) {
            if let Some(i) = rest.find('/') {
                return format!("~{}", &rest[i..]);
            }
            return "~".into();
        }
    }
    p
}

/// Lexical `.` / `..` resolution; a leading `~` or `/` is kept as the root.
pub fn normalize_path(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let (root, rest) = if let Some(r) = p.strip_prefix('/') {
        ("/", r)
    } else if p == "~" {
        ("~", "")
    } else if let Some(r) = p.strip_prefix("~/") {
        ("~/", r)
    } else {
        ("", p)
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(s) if *s != "..") {
                    out.pop();
                } else if root.is_empty() {
                    out.push("..");
                }
                // `..` above `/` or `~` stays at the root (display only)
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    match root {
        "~" | "~/" if joined.is_empty() => "~".into(),
        "/" => format!("/{joined}"),
        r => format!("{r}{joined}"),
    }
}

/// The reducer.
pub fn reduce(s: &mut AppState, intent: Intent) -> Vec<Effect> {
    let before = s.persist_json();
    let mut fx = Vec::new();
    match intent {
        Intent::Command { text } => match command::parse_chain(&text) {
            Ok(v) => {
                for c in v {
                    if c.recordable() {
                        // f62: popover navigation / answers are not history
                        s.history.record(&c.to_string());
                    }
                    fx.extend(s.run(c));
                }
            }
            Err(e) => s.toast(format!("{text}: {}", e.message), "error"),
        },
        Intent::Commands { commands } => {
            for c in commands {
                fx.extend(s.run(c));
            }
        }
        Intent::Tick { now_ms } => {
            s.now_ms = s.now_ms.max(now_ms);
            let km = s.active.keymap.clone();
            match s.engine.tick(&km, now_ms) {
                TickResult::TimedOut(cmds) => {
                    for c in cmds {
                        fx.extend(s.run_inner(c));
                    }
                }
                TickResult::ShowWhichKey | TickResult::Nothing => {}
            }
            // fu-ui: Removes whose undo window ended: the real `apps rm` now (before the next deadline is picked)
            for a in s.apps.due_removals(s.now_ms) {
                s.toasts.retain(|t| t.key.as_deref() != Some(&format!("apps.rm:{a}")));
                fx.extend(s.apps.click(&format!("insp.apps.action:rm:{a}")));
            }
            if let Some(at) = [s.engine.next_deadline(&km), s.paste.next_deadline(), s.apps.next_deadline()].into_iter().flatten().min() {
                fx.push(Effect::ScheduleTick { at_ms: at });
            }
            let now = s.now_ms;
            fx.extend(s.agents.tick(now));
            fx.extend(s.apps.tick(now));
            crate::paste::tick(s, now);
        }
        Intent::Viewport { window, w, h, cell_w, cell_h } => {
            let vp = Viewport { w, h, cell_w, cell_h };
            match s.windows.iter_mut().find(|x| x.id.0 == window) {
                Some(win) => win.viewport = vp,
                None => {
                    let ws = s.ws_index();
                    s.windows.push(Window { id: WindowId(window), workspace: ws, previous_workspace: None, viewport: vp });
                }
            }
        }
        Intent::SidebarScroll { window, offset, hosts } => {
            s.sidebar_scroll.insert(window, (Some(offset), hosts));
        }
        Intent::SidebarFootResize { height } => s.sidebar_foot_h = height.map(|h| h.max(metrics::SIDEBAR_FOOT_MIN_H)),
        Intent::Focus { pane } => s.set_focus_pane(pane, &mut fx),
        Intent::FocusArea { area } => s.focus = area,
        Intent::DragSplit { window, path, boundary, x, y } => {
            if let Some(wi) = s.windows.iter().position(|w| w.id.0 == window) {
                let g = s.chrome(wi).0;
                let grid = g.grid();
                let (cx, cy) = g.to_cell(x, y);
                let ws = s.windows[wi].workspace.clone();
                if let Some(t) = s.workspaces.get_mut(&ws).and_then(|w| {
                    let i = w.active_tab;
                    w.tabs.get_mut(i)
                }) {
                    if let Some(LayoutNode::Split { dir, .. }) = t.layout.node_at(&path) {
                        let pos = if *dir == layout::Axis::H { cx } else { cy };
                        t.layout.drag_boundary(grid, &path, boundary, pos);
                    }
                }
            }
        }
        Intent::ConfigLoaded { file, text } => s.load_config(&file, &text, &mut fx),
        Intent::ThemeSources { sources } => {
            s.theme_sources = sources;
            let c = s.active.config.clone();
            match s.resolve_theme(&c) {
                Ok(t) => s.active.theme = t,
                Err(e) => s.toast(e, "error"),
            }
        }
        Intent::Appearance { appearance } => {
            s.appearance = appearance;
            let c = s.active.config.clone();
            if let Ok(t) = s.resolve_theme(&c) {
                s.active.theme = t;
            }
        }
        Intent::HostUpdate { host_id, name, state, latency_ms, local } => {
            if matches!(state, ConnState::Disconnected | ConnState::Failed) {
                s.apps.host_gone(&name);
            }
            if state == ConnState::Connected {
                s.host_retry.remove(&host_id);
                // connected is the end of that machine's sheet, whichever path got there (a
                // reconnect never sends ConnectDone and left a stale ✗ Sign in + Verify up)
                if s.connect.as_ref().is_some_and(|c| c.host_id == host_id) {
                    s.connect = None;
                    if s.focus == FocusArea::Sheet {
                        s.focus = FocusArea::Pane;
                    }
                }
            }
            let (connector, order) = s.host_meta.get(&host_id).cloned().unwrap_or_default();
            let transport = s.hosts.get(&host_id).and_then(|h| h.transport.clone());
            s.hosts.insert(host_id, HostState { id: host_id, name, state, latency_ms, local, connector, order, transport });
        }
        Intent::HostTransport { host_id, transport } => {
            if let Some(h) = s.hosts.get_mut(&host_id) {
                h.transport = transport;
            }
        }
        Intent::HostRetry { host_id, label } => match label {
            Some(l) => {
                s.host_retry.insert(host_id, l);
            }
            None => {
                s.host_retry.remove(&host_id);
            }
        },
        Intent::HostMeta { host_id, connector, order, address } => {
            if let Some(h) = s.hosts.get_mut(&host_id) {
                h.connector = connector.clone();
                h.order = order;
            }
            s.host_meta.insert(host_id, (connector, order));
            match address {
                Some(a) => s.host_address.insert(host_id, a),
                None => s.host_address.remove(&host_id),
            };
        }
        Intent::PaneUpdate { pane, mut info } => {
            info.pane = Some(pane);
            // keep a manual `pane mark` unless the daemon reports a program
            if info.program.is_none() {
                info.program = s.panes.get(&pane).and_then(|o| o.program.clone());
            }
            s.panes.insert(pane, info);
            if s.focused_pane() == Some(pane) {
                s.inspector_follow(&mut fx);
            }
        }
        Intent::PaneSpawned { request, pane } => {
            if let Some(pl) = s.pending_spawns.remove(&request) {
                s.place_pane(pl, pane, &mut fx);
            }
            s.run_deferred(&mut fx);
        }
        Intent::NvimOpened { host_id, pane, spawned: _ } => {
            let keep = std::mem::take(&mut s.nvim_keep_focus).then(|| s.focus.clone());
            let p = PaneRef::new(host_id, pane);
            s.panes.entry(p).or_insert_with(|| PaneInfo { pane: Some(p), kind: PaneKind::Nvim, ..Default::default() });
            if s.workspaces.values().any(|w| w.tabs.iter().any(|t| t.layout.contains(p))) {
                s.set_focus_pane(p, &mut fx);
            } else {
                let ws = s.ws_index();
                let pl = match s.tab() {
                    Some(t) => Placement::Split { workspace: ws, tab: t.id, target: t.focused, dir: SplitDir::Right },
                    None => Placement::NewTab { workspace: ws },
                };
                s.place_pane(pl, p, &mut fx);
            }
            if let Some(f) = keep {
                s.focus = f;
            }
        }
        Intent::PluginAction { action, values } => s.plugin_action(action, values.as_ref(), &mut fx), // transport for `plugin action` (f62)
        Intent::Selection { pane, text } => s.selection = text.filter(|t| !t.is_empty()).map(|t| (pane, t)),
        Intent::GhosttyConfig { path, text } => s.ghostty = path.zip(text),
        Intent::SessionLayoutLoaded { host_id, session, layout } => s.session_layout_loaded(host_id, session, &layout, &mut fx),
        Intent::Relay { snapshot } => s.relay.apply_snapshot(snapshot),
        Intent::AgentsList { host_id, list } => {
            let now = s.now_ms;
            s.agents.apply_list(host_id, list, now);
        }
        Intent::AgentEvent { host_id, ev } => {
            let now = s.now_ms;
            fx.extend(s.agents.apply_event(host_id, ev, now));
        }
        Intent::AgentsSupport { host_id, support } => s.agents.set_support(host_id, support),
        Intent::AgentSessions { host_id, sessions } => s.agents.sessions.apply_list(host_id, sessions), // f52
        Intent::AgentSessionChange { host_id, change } => s.agents.sessions.apply_change(host_id, change), // f52
        Intent::AgentAlertClicked { key } => fx.extend(s.run_inner(Command::Agents(AgentsCmd::Focus(key)))), // f62
        Intent::AppActive { active } => s.agents.app_active = active,
        Intent::AppsStatus { status } => {
            s.apps.apply_status(status, s.now_ms);
            s.sync_app_commands(); // f63: [[commands]] come and go with install / rm / upgrade / consent
        }
        Intent::JsRunning { running } => s.js_running = running, // f64
        Intent::RegisterCommands { source, specs } => {
            if let Err(e) = s.commands.replace_source(&source, specs) {
                s.toast(format!("{source}: {e}"), "error"); // f63
            }
        }
        Intent::AppInstance { node, ev } => _ = s.apps.apply_instance(&node, ev, s.now_ms),
        Intent::AppStatusText { app, text } => s.apps.apply_status_text(&app, text),
        Intent::AppStatus { app, text, attention } => s.apps.apply_status_reply(&app, text, attention),
        Intent::AppSignal { node, app, topic, data } => {
            fx.extend(s.apps.apply_signal(&node, &app, &topic, &data, s.now_ms));
            fx.extend(s.apps.next_deadline().map(|at_ms| Effect::ScheduleTick { at_ms }));
        }
        Intent::AppLogs { key, result } => s.apps.apply_logs(&key, &result),
        Intent::AppConsent { plan } => fx.extend(s.apps.consent_prompt(plan)),
        Intent::AppConsentAnswer { app, approved, deselected } => fx.extend(s.apps.consent_answer(&app, approved, deselected)), // transport (f62: `apps consent approve|cancel`)
        Intent::AppPanelEvent { app, panel, json } => {
            let _ = (app, panel, json); // stub: f34 (bridge calls → Effect::AppPanelReply)
        }
        Intent::NativeStatus { notifications, dock_badge, dock_badge_drawn, alert_dropped } => {
            if let Some(n) = notifications {
                s.native.notifications = n;
            }
            s.native.dock_badge = dock_badge;
            s.native.dock_badge_drawn = dock_badge_drawn;
            if alert_dropped && !s.native.warned {
                s.native.warned = true;
                s.toast(NOTIFICATIONS_OFF, "warn");
            }
        }
        Intent::PasteProgress { id, text, pct, done, error } => crate::paste::on_progress(s, id, text, pct, done, error),
        Intent::RelayEvent { event } => {
            let now = s.now_ms;
            for (text, level) in s.relay.apply_event(&event, now) {
                s.toast(text, &level);
            }
        }
        Intent::PaneSpawnFailed { request, error } => {
            s.pending_spawns.remove(&request);
            s.toast(format!("couldn't start pane: {error}"), "error");
            s.deferred.clear();
        }
        // m5: only a pane we still know exits (a late `exited` after close must not
        // resurrect it as a `pane: null` ghost)
        Intent::PaneExited { pane } => {
            if let Some(p) = s.panes.get_mut(&pane) {
                p.exited = true;
                p.dead = None;
            }
        }
        Intent::PaneClosed { pane } => {
            s.remove_pane_from_layout(pane);
            s.panes.remove(&pane);
        }
        Intent::SessionUpdate { session } => match s.sessions.iter_mut().find(|x| x.host_id == session.host_id && x.id == session.id) {
            Some(x) => {
                // daemon updates don't know the app-side sidebar fields; keep them
                let mut session = session;
                session.workspace = session.workspace.or_else(|| x.workspace.take());
                session.attention = session.attention.or_else(|| x.attention.take());
                session.cwd = session.cwd.or_else(|| x.cwd.take());
                *x = session;
            }
            None => s.sessions.push(session),
        },
        Intent::SessionEnded { host_id, session } => s.session_ended(host_id, session, &mut fx),
        Intent::PaletteOpen => s.palette_open(),
        Intent::PaletteQuery { query } => {
            s.palette.query = query;
            s.palette.selected = 0;
            s.palette_refresh();
        }
        // f62: popover / sheet intents are their commands (CONTRACTS §19)
        Intent::PaletteMove { delta } => fx.extend(s.run_inner(Command::PaletteOp(PaletteCmd::Move(delta)))),
        Intent::PaletteAccept => fx.extend(s.run_inner(Command::PaletteOp(PaletteCmd::Accept(None)))),
        Intent::PaletteClose => fx.extend(s.run_inner(Command::PaletteOp(PaletteCmd::Close))),
        Intent::PickerCatalog { entries } => s.picker_catalog = entries,
        Intent::HerdrSkins { skins } => {
            s.herdr_skins = Some(skins);
            if s.palette.open {
                s.palette_refresh();
            }
        }
        Intent::HostedPanes { window, panes } => {
            if panes.is_empty() {
                s.hosted.remove(&window);
            } else {
                s.hosted.insert(window, panes);
            }
        }
        Intent::TextFieldFocus { id } => {
            // m13: a plugin form field with the keyboard is `focus == 'plugin:<id>'`
            let plugin = id.as_deref().filter(|f| f.starts_with("plugin.")).and_then(|_| {
                let ws = s.workspace()?;
                let t = ws.inspector.tabs.get(ws.inspector.active)?;
                crate::pluginview::split_kind(&t.resource.kind).map(|(p, _)| p)
            });
            match (&plugin, &s.focus) {
                (Some(p), _) => s.focus = FocusArea::Plugin(p.clone()),
                (None, FocusArea::Plugin(_)) if id.is_none() => s.focus = FocusArea::Pane,
                _ => {}
            }
            s.text_field = id;
        }
        Intent::PickerQuery { query } => {
            if let Some(p) = s.picker.as_mut() {
                p.query = query;
                p.selected = 0;
                // the machines search for the new text (resource.list)
                fx.push(Effect::ResourcePicker);
            }
        }
        Intent::PickerMove { delta } => fx.extend(s.run_inner(Command::Picker(PickerCmd::Move(delta)))),
        Intent::PickerHost { host } => fx.extend(s.run_inner(Command::Picker(PickerCmd::Host(host)))),
        Intent::PickerAccept => fx.extend(s.run_inner(Command::Picker(PickerCmd::Accept(None)))),
        Intent::PickerClose => fx.extend(s.run_inner(Command::Picker(PickerCmd::Close))),
        Intent::ToastDismiss { id } => fx.extend(s.run_inner(Command::ToastDismiss(id))),
        Intent::InspectorOpen { host_id, kind, uri, title } => s.inspector_open(host_id, kind, uri, title, &mut fx),
        Intent::InspectorSelect { index } => fx.extend(s.run_inner(Command::Inspector(InspectorCmd::Tab(index + 1)))),
        Intent::InspectorClose { index } => s.inspector_close(index, &mut fx),
        // a step that lands after its machine is already up ("omarchy: reconnected") doesn't
        // reopen the sheet: connected is its end
        Intent::ConnectProgress { host_id, prompt: None, .. }
            if s.hosts.get(&host_id).is_some_and(|h| h.state == ConnState::Connected) =>
        {
            if s.connect.as_ref().is_some_and(|c| c.host_id == host_id) {
                s.connect = None;
                if s.focus == FocusArea::Sheet {
                    s.focus = FocusArea::Pane;
                }
            }
        }
        Intent::ConnectProgress { host_id, steps, prompt, secret, digits } => {
            if prompt.is_some() {
                s.focus = FocusArea::Sheet;
            }
            // a step update keeps the checkbox of the same open prompt
            let remember = s.connect.as_ref().filter(|c| c.host_id == host_id && c.prompt == prompt && prompt.is_some()).and_then(|c| c.remember);
            s.connect = Some(ConnectSheet { host_id, steps, prompt, secret, digits, error: None, remember });
        }
        Intent::ConnectSubmit { text } => fx.extend(s.run_inner(Command::Connect(ConnectCmd::Submit(text)))), // f62
        Intent::ConnectOffer { host_id } => {
            if let Some(c) = s.connect.as_mut().filter(|c| c.host_id == host_id && c.prompt.is_some()) {
                c.remember.get_or_insert(false);
            }
        }
        Intent::ConnectRemember { on } => fx.extend(s.run_inner(Command::Connect(ConnectCmd::Remember(on)))), // f62
        Intent::ConnectCancel => fx.extend(s.run_inner(Command::Connect(ConnectCmd::Cancel))), // f62
        Intent::ConnectDone { host_id } => {
            if s.connect.as_ref().is_some_and(|c| c.host_id == host_id) {
                s.connect = None;
                if s.focus == FocusArea::Sheet {
                    s.focus = FocusArea::Pane;
                }
            }
        }
        Intent::AgentDriving { agent, pointer, click } => {
            let doing = s.driving.as_ref().filter(|d| d.agent == agent).and_then(|d| d.doing.clone());
            s.driving = Some(Driving { agent, pointer, ripple: click, doing });
        }
        Intent::AgentDoing { text } => {
            if let Some(d) = s.driving.as_mut() {
                d.doing = text;
            }
        }
        Intent::AgentIdle { agent } => {
            if s.driving.as_ref().is_some_and(|d| d.agent == agent) {
                s.driving = None;
            }
        }
        Intent::UserInput => {
            if s.driving.take().is_some() {
                fx.push(Effect::StopAgent);
            }
        }
        Intent::Say { text } => s.say = text,
        Intent::Startup => s.run_hook("after-startup", &mut fx),
        Intent::WorktreeCreated { .. } => s.run_hook("on-worktree-created", &mut fx),
        Intent::Frames { window, frames } => crate::element::ingest_frames(&mut s.frames, window, frames),
        Intent::ResourceLoaded { host_id, kind, uri, body } => {
            s.contents.insert(resource_key(host_id, &kind, &uri), body);
        }
        Intent::Restore { json } => match serde_json::from_str::<Persisted>(&json) {
            Ok(p) => {
                s.workspaces = p.workspaces;
                s.web_panes = p.web_panes;
                s.sidebar_foot = p.sidebar_foot; // GH #28
                s.sidebar_foot_h = p.sidebar_foot_h;
                // a web leaf whose panel is unknown (hand-edited state) leaves the layout instead of showing nothing
                let orphans: Vec<PaneRef> = s.all_panes().into_iter().filter(|p| p.is_web() && !s.web_panes.contains_key(&p.pane_id)).collect();
                for p in orphans {
                    s.remove_pane_from_layout(p);
                }
                if !p.windows.is_empty() {
                    s.windows = p.windows;
                }
                s.next_id = s.next_id.max(p.next_id);
                let cur = s.ws_index();
                s.ensure_ws(&cur);
                s.ensure_configured_workspaces();
                // M9: restored inspector tabs load their bodies (they were "Loading" forever)
                let mut seen = std::collections::BTreeSet::new();
                for w in s.workspaces.values() {
                    for t in &w.inspector.tabs {
                        let r = &t.resource;
                        if r.kind != crate::relay::RELAY_KIND && !crate::apps::is_model_kind(&r.kind) && seen.insert(resource_key(r.host_id, &r.kind, &r.uri)) {
                            fx.push(Effect::OpenResource { host_id: r.host_id, kind: r.kind.clone(), uri: r.uri.clone() });
                        }
                    }
                }
            }
            Err(e) => s.toast(format!("couldn't restore workspaces: {e}"), "error"),
        },
    }
    s.finish(&mut fx);
    let after = s.persist_json();
    if after != before {
        fx.push(Effect::Persist { json: after });
    }
    fx
}

// ==================================================================== contexts

/// Expression context over the app state (`when` + `wait --for`). `ext` resolves what
/// only the I/O layer knows (pane text, idle).
pub struct StateCtx<'a> {
    pub s: &'a AppState,
    pub ext: Option<&'a dyn Context>,
}

impl StateCtx<'_> {
    fn pane_field(&self, p: Option<PaneRef>, f: &str) -> Value {
        let Some(p) = p else { return Value::Null };
        let i = self.s.panes.get(&p);
        match f {
            "kind" => Value::Str(
                match i.map(|i| i.kind).unwrap_or_default() {
                    PaneKind::Shell => "shell",
                    PaneKind::Nvim => "nvim",
                    PaneKind::Command => "command",
                    PaneKind::Plugin => "plugin",
                }
                .into(),
            ),
            "program" => i.and_then(|i| i.program.clone()).into(),
            "title" => Value::Str(i.map(|i| i.title.clone()).unwrap_or_default()),
            "host" => Value::Str(self.s.host_name(p.host_id)),
            "worktree" => i.and_then(|i| i.worktree.clone()).into(),
            "branch" => i.and_then(|i| i.branch.clone()).into(),
            "cwd" => Value::Str(i.map(|i| i.cwd.clone()).unwrap_or_default()),
            "alt_screen" => Value::Bool(i.is_some_and(|i| i.alt_screen)),
            "exited" => Value::Bool(i.is_some_and(|i| i.exited)),
            "status" => Value::Str(status_name(i.map(|i| i.status).unwrap_or_default()).into()),
            "id" => Value::Str(p.to_string()),
            _ => Value::Null,
        }
    }
}

impl Context for StateCtx<'_> {
    fn resolve(&self, root: &str, args: Option<&[Value]>, fields: &[String]) -> Value {
        let s = self.s;
        let f0 = fields.first().map(|x| x.as_str());
        let v = match (root, args, f0) {
            ("focus", None, None) => Value::Str(s.focus.name()),
            ("js", None, Some("running")) => Value::Bool(s.js_running), // f64
            ("focus", None, Some("panel")) => Value::Str(s.focus.name()),
            ("focus", None, Some("pane")) => match fields.get(1) {
                Some(f) => self.pane_field(s.focused_pane(), f),
                None => s.focused_pane().map(|p| Value::Str(p.to_string())).unwrap_or(Value::Null),
            },
            ("pane", None, Some(f)) => self.pane_field(s.focused_pane(), f),
            ("pane", Some(a), Some(f)) if f != "text" => {
                let p = a.first().and_then(|v| v.as_str()).and_then(|r| s.resolve_pane_ref(r));
                self.pane_field(p, f)
            }
            ("mode", None, None) => Value::Str(s.engine.mode.clone()),
            ("workspace", None, None) => Value::Str(s.ws_index()),
            ("workspace", None, Some("name")) => s.workspace().map(|w| Value::Str(w.name.clone())).unwrap_or(Value::Null),
            ("tab", None, Some("name")) => s.tab().map(|t| Value::Str(t.name.clone())).unwrap_or(Value::Null),
            ("tab", None, Some("count")) => Value::Num(s.workspace().map(|w| w.tabs.len()).unwrap_or(0) as f64),
            ("tab", None, Some("panes")) => Value::Num(s.tab().map(|t| t.layout.leaves().len()).unwrap_or(0) as f64),
            ("host", Some(a), Some(f)) => {
                let h = a.first().and_then(|v| v.as_str()).and_then(|n| s.host_by_name(n)).and_then(|h| s.hosts.get(&h));
                match (h, f) {
                    (Some(h), "state") => Value::Str(h.state.name().into()),
                    (Some(h), "latency") => h.latency_ms.map(|l| Value::Num(l as f64)).unwrap_or(Value::Null),
                    (Some(h), "name") => Value::Str(h.name.clone()),
                    _ => Value::Null,
                }
            }
            ("hosts", None, Some("count")) => Value::Num(s.hosts.len() as f64),
            ("hosts", None, Some("connected")) => Value::Num(s.hosts.values().filter(|h| h.state == ConnState::Connected).count() as f64),
            ("palette", None, Some("open")) => Value::Bool(s.palette.open),
            ("palette", None, Some("query")) => Value::Str(s.palette.query.clone()),
            ("palette", None, Some("count")) => Value::Num(s.palette.items.len() as f64),
            ("inspector", None, Some("visible")) => Value::Bool(s.inspector_visible),
            ("inspector", None, Some("tab")) => s
                .workspace()
                .and_then(|w| w.inspector.tabs.get(w.inspector.active))
                .map(|t| Value::Str(t.title.clone()))
                .unwrap_or(Value::Null),
            ("inspector", None, Some("count")) => Value::Num(s.workspace().map(|w| w.inspector.tabs.len()).unwrap_or(0) as f64),
            ("toast", None, Some("count")) => Value::Num(s.toasts.len() as f64),
            ("toast", None, Some("last")) => s.toasts.last().map(|t| Value::Str(t.text.clone())).unwrap_or(Value::Null),
            ("driving", None, None) => Value::Bool(s.driving.is_some()),
            ("prefix_pending", None, None) => Value::Bool(s.engine.pending_seq().is_some()),
            _ => Value::Null,
        };
        if v == Value::Null {
            if let Some(e) = self.ext {
                return e.resolve(root, args, fields);
            }
        }
        v
    }
}

/// Evaluate a `wait --for` expression against the state (+ optional I/O context).
pub fn eval_wait(s: &AppState, src: &str, ext: Option<&dyn Context>) -> Result<bool, expr::ExprError> {
    let e = expr::compile(src, &expr::Schema::wait())?;
    Ok(expr::eval_bool(&e, &StateCtx { s, ext }))
}

/// Convenience: a pane ref from raw ids.
pub fn pane_ref(h: HostId, p: PaneId) -> PaneRef {
    PaneRef::new(h, p)
}

impl AppState {
    /// Element tree for a window (view model + reported frames).
    pub fn element_tree(&self, window: u64) -> crate::element::Element {
        let empty = BTreeMap::new();
        crate::element::build(&self.view(), window, self.frames.get(&window).unwrap_or(&empty))
    }
}

// ==================================================================== f62

/// f62 (harness/apps/CONTRACTS.md §19): the commands that used to be bespoke intents / ffi code —
/// popovers, sheets, toasts, the sidebar, the Apps / Agents tabs, runtime commands.
impl AppState {
    /// Run `c` if it is one of these; false = the caller's `match` runs it.
    fn run_f62(&mut self, c: &Command, fx: &mut Vec<Effect>) -> bool {
        match c.clone() {
            Command::PaletteOp(PaletteCmd::Close) => {
                if let Some(op) = self.palette.prompt.as_ref().and_then(|p| p.command.strip_prefix("js-answer ")).and_then(|o| o.parse().ok()) {
                    fx.push(Effect::Js { cmd: crate::command::JsCmd::Answer { op, text: String::new() }, context: serde_json::Value::Null }); // f64: Esc on mmux.prompt → null
                }
                self.palette.open = false;
                self.palette.confirm = None;
                self.palette.prompt = None;
                self.palette.choose_host = None;
                self.palette.sessions = false;
                self.focus = FocusArea::Pane;
            }
            Command::PaletteOp(PaletteCmd::Move(delta)) => {
                let n = self.palette.items.len() as i64;
                if n > 0 {
                    self.palette.selected = ((self.palette.selected as i64 + delta as i64).rem_euclid(n)) as usize;
                }
            }
            Command::PaletteOp(PaletteCmd::Accept(at)) => {
                let n = self.palette.items.len();
                if let (Some(i), true) = (at, n > 0) {
                    self.palette.selected = i % n;
                }
                self.palette_accept(fx);
            }
            Command::Picker(PickerCmd::Move(delta)) => {
                let n = self.picker_items().len();
                if let Some(p) = self.picker.as_mut() {
                    if n > 0 {
                        p.selected = (p.selected as i64 + delta as i64).rem_euclid(n as i64) as usize;
                    }
                }
            }
            Command::Picker(PickerCmd::Host(host)) => {
                let id = host.as_deref().and_then(|h| self.host_by_name(h));
                if let Some(p) = self.picker.as_mut() {
                    p.host = id;
                    p.selected = 0;
                }
            }
            Command::Picker(PickerCmd::Accept(at)) => {
                let n = self.picker_items().len();
                if let (Some(i), Some(p), true) = (at, self.picker.as_mut(), n > 0) {
                    p.selected = i % n;
                }
                let item = self.picker.as_ref().and_then(|p| self.picker_items().get(p.selected).map(|e| (*e).clone()));
                self.picker = None;
                self.focus = FocusArea::Pane;
                if let Some(e) = item {
                    self.inspector_open(e.host_id, e.kind, e.uri, Some(e.title), fx);
                }
            }
            Command::Picker(PickerCmd::Close) => {
                self.picker = None;
                self.focus = FocusArea::Pane;
            }
            Command::Connect(ConnectCmd::Submit(text)) => {
                // nothing asked: nothing to answer (Enter on a sheet that only shows steps)
                if let Some(c) = self.connect.as_mut().filter(|c| c.prompt.is_some()) {
                    // R-SSHPASS: a password is sent exactly as typed (spaces are part of it)
                    let t = if c.secret && c.digits.is_none() { text.as_str() } else { text.trim() };
                    match c.digits {
                        // m3: a code is exactly N digits; anything else stays in the sheet
                        Some(n) if t.chars().count() != n as usize || !t.chars().all(|ch| ch.is_ascii_digit()) => {
                            c.error = Some(format!("Enter the {n}-digit code (digits only)"));
                        }
                        _ => {
                            fx.push(Effect::ConnectAnswer { host_id: c.host_id, text: t.to_string(), remember: c.remember == Some(true) });
                            c.prompt = None;
                            c.error = None;
                            self.focus = FocusArea::Pane;
                        }
                    }
                }
            }
            Command::Connect(ConnectCmd::Remember(on)) => {
                if let Some(r) = self.connect.as_mut().and_then(|c| c.remember.as_mut()) {
                    *r = on;
                }
            }
            Command::Connect(ConnectCmd::Cancel) => {
                if let Some(c) = self.connect.take() {
                    fx.push(Effect::ConnectCancel { host_id: c.host_id });
                    self.focus = FocusArea::Pane;
                }
            }
            Command::ToastDismiss(id) => self.toasts.retain(|t| t.id != id),
            Command::Inspector(InspectorCmd::Tab(n)) => {
                if let Some(ws) = self.workspace_mut() {
                    if n >= 1 && n <= ws.inspector.tabs.len() {
                        ws.inspector.active = n - 1;
                    }
                }
            }
            Command::HostReconnect(name) if name == "--all" => {
                for h in self.hosts.values().filter(|h| matches!(h.state, ConnState::Disconnected | ConnState::Failed | ConnState::Reconnecting)) {
                    fx.push(Effect::HostReconnect { name: h.name.clone() });
                }
            }
            Command::HostReconnect(name) => match self.host_by_name(&name) {
                // only an offline machine retries (a click on a connected one does nothing)
                Some(h) => {
                    if self.hosts.get(&h).is_some_and(|h| matches!(h.state, ConnState::Disconnected | ConnState::Failed | ConnState::Reconnecting)) {
                        fx.push(Effect::HostReconnect { name });
                    }
                }
                None => self.toast(format!("no host `{name}`"), "error"),
            },
            Command::PluginView(PluginViewCmd::Action { index, values }) => {
                let v = match values.as_deref().map(serde_json::from_str::<serde_json::Value>) {
                    Some(Ok(v)) => Some(v),
                    Some(Err(e)) => {
                        self.toast(format!("plugin action: bad --values: {e}"), "error");
                        return true;
                    }
                    None => None,
                };
                self.plugin_action(index, v.as_ref(), fx);
            }
            Command::PluginView(PluginViewCmd::Reload) => {
                if let Some(r) = self.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active)).map(|t| t.resource.clone()) {
                    fx.push(Effect::OpenResource { host_id: r.host_id, kind: r.kind, uri: r.uri });
                }
            }
            Command::Press(k) => {
                let Ok(chords) = keys::parse_ctl_keys(&k) else { return true };
                // like ctl keys: pressing keys for someone never takes control back from a driving agent
                let stash = self.driving.take();
                for ch in chords {
                    let now = self.now_ms;
                    let (r, f) = self.key_event(&KeyEvent::from_chord(ch), now);
                    fx.extend(f);
                    if matches!(r, KeyResult::Passthrough) {
                        if let Some(p) = self.focused_pane() {
                            fx.push(Effect::SendInput { pane: p, bytes: ch.legacy_bytes() });
                        }
                    }
                }
                if self.driving.is_none() {
                    self.driving = stash;
                }
            }
            Command::Copy(text) => fx.push(Effect::Copy { text }),
            Command::OpenUrl(url) => fx.push(Effect::OpenUrl { url }), // f63
            Command::Js(cmd) => fx.push(Effect::Js { cmd, context: self.plugin_context() }), // f64
            Command::Hooks(cmd) => fx.push(Effect::Hooks { cmd }),
            Command::PairPhone(cmd) => self.pair_phone(cmd, fx),
            Command::Open { target, pane } => match pane.map(|r| self.resolve_pane_any(&r).ok_or(r)).unwrap_or_else(|| self.focused_pane().ok_or_else(|| "focused".into())) {
                Ok(p) => fx.push(Effect::PaneOpen { pane: p, target }),
                Err(r) => self.toast(format!("open: no pane `{r}`"), "error"),
            },
            Command::SendKeysTo { pane, keys } => match self.resolve_pane_any(&pane) {
                Some(p) => fx.push(Effect::SendKeys { pane: p, keys }),
                None => self.toast(format!("send-keys: no pane `{pane}`"), "error"),
            },
            Command::NvimOpenKeepFocus(u) => {
                self.nvim_keep_focus = true;
                fx.extend(self.run_inner(Command::NvimOpen(u)));
            }
            Command::SayTtl { text, ttl_ms } => {
                self.say_seq += 1;
                self.say = Some(text);
                fx.push(Effect::SayExpire { ttl_ms, seq: self.say_seq });
            }
            Command::NotifySystem(text) => fx.push(Effect::Notify { text }),
            Command::TalkText(text) => fx.push(Effect::Message { pane: self.focused_pane(), text }),
            Command::About => fx.push(Effect::AppUi { action: "about".into() }),
            Command::Quit => {
                // fu-ui: a Remove still in its undo window is cancelled, never half-done: nothing was sent yet, and the
                // app stays installed (quitting by any other path drops the in-memory window the same way)
                for a in std::mem::take(&mut self.apps.pending_rm).into_keys() {
                    self.toasts.retain(|t| t.key.as_deref() != Some(&format!("apps.rm:{a}")));
                }
                fx.push(Effect::AppUi { action: "quit".into() })
            }
            Command::Session(SessionCmd::Open(name)) => self.session_open(&name, fx),
            Command::Agents(AgentsCmd::Attach { session, workspace, background, split }) => self.agents_attach(&session, workspace, background, split, fx),
            Command::Agents(AgentsCmd::Focus(key)) => {
                if let Some(p) = self.agents.alert_clicked(&key) {
                    self.set_focus_pane(p, fx);
                } else if let Some(p) = self.resolve_pane_any(&key).filter(|p| self.all_panes().contains(p)) {
                    // GH #28: a session-only row (an agent session the daemon lists before its agent row)
                    self.set_focus_pane(p, fx);
                }
            }
            // GH #28: the sidebar footer's Agents list (keys: [mode.agents.binding])
            Command::Agents(AgentsCmd::Select(t)) => {
                if !self.foot_select(&t) {
                    self.toast(format!("agents select: no row `{t}`"), "error");
                }
            }
            Command::Agents(AgentsCmd::Enter(Some(key))) => self.foot_open(&key, fx),
            Command::Agents(AgentsCmd::Enter(None)) => {
                let sel = self.foot_sel.clone().filter(|k| self.agents.footer(self).iter().any(|r| r.key == *k));
                match sel.or_else(|| self.agents.footer(self).first().map(|r| r.key.clone())) {
                    Some(k) => self.foot_open(&k, fx),
                    None => self.toast("no agents running", "info"),
                }
            }
            Command::SidebarFooter(t) => {
                self.sidebar_foot = t.unwrap_or(self.sidebar_foot.other());
                self.sidebar_visible = true;
                // each tab starts at its top; the Agents list keeps the keyboard only on its own tab
                for v in self.sidebar_scroll.values_mut() {
                    v.1 = 0.0;
                }
                if self.focus == FocusArea::Agents && self.sidebar_foot != SidebarFootTab::Agents {
                    self.focus = FocusArea::Pane;
                }
            }
            Command::Agents(AgentsCmd::Filter(f)) => match crate::agents::AgentFilter::parse(&f) {
                Some(f) => self.agents.filter = f,
                None => self.toast(format!("agents filter: no filter `{f}`"), "error"),
            },
            // f43: the Apps tab's selection, expand / collapse and the inline confirm (keys: [mode.apps.binding])
            Command::Apps(AppsCmd::Select(t)) => { // f43
                if !self.apps.select(&t) { self.toast(format!("apps: no row `{t}`"), "error") } // f43
            } // f43
            Command::Apps(AppsCmd::Toggle(a)) => { // f43
                if !self.apps.toggle(&a) { self.toast(format!("apps: {a} is not installed"), "error") } // f43
            } // f43
            Command::Apps(AppsCmd::Enter) => match self.apps.selected_target() { // f43
                Some(t) if t.contains('/') => fx.extend(self.apps.click(&format!("insp.apps.action:logs:{t}"))), // f43
                Some(a) => _ = self.apps.toggle(&a), // f43
                None => _ = self.apps.select("+1"), // f43
            }, // f43
            Command::Apps(AppsCmd::Ask(k, a)) => { // f43
                let a = if a.is_empty() { self.apps.selected_target().map(|t| t.split('/').next().unwrap_or_default().to_owned()).unwrap_or_default() } else { a }; // f43: empty = the selected row's app
                if !self.apps.ask(&k, &a) { self.toast(if a.is_empty() { "apps: select an app first".to_owned() } else { format!("apps: {a} is not installed") }, "error") } // f43
            } // f43
            Command::Apps(AppsCmd::Cancel) => _ = self.apps.cancel_confirm(), // f43
            Command::Apps(AppsCmd::Back) => { // f43
                if !self.apps.cancel_confirm() { fx.extend(self.run_inner(Command::Focus(FocusTarget::Panel("pane".into())))) } // f43
            } // f43
            Command::Apps(AppsCmd::Restart(t)) if t.is_empty() => match self.apps.selected_target() { // f43: the selected row
                Some(t) if t.contains('/') => fx.extend(self.apps.click(&format!("insp.apps.action:restart:{t}"))), // f43
                Some(a) => fx.push(Effect::AppAction { app: a, action: "restart".into(), target: None }), // f43
                None => self.toast("apps restart: select an app or an instance", "error"), // f43
            }, // f43
            Command::Apps(AppsCmd::Logs(t)) if t.is_empty() => { // f43: the selected instance (an app: its first live one)
                let key = self.apps.selected_target().and_then(|t| if t.contains('/') { Some(t) } else { self.apps.app(&t)?.instances.iter().find(|i| !i.old_daemon).map(|i| i.key.clone()) }); // f43
                match key { // f43
                    Some(k) => fx.extend(self.apps.click(&format!("insp.apps.action:logs:{k}"))), // f43
                    None => self.toast("apps logs: select an instance", "error"), // f43
                } // f43
            } // f43
            Command::Apps(AppsCmd::Rollback(a)) => { // f43: the confirm (or a typed command) runs it and closes the confirm
                self.apps.confirming = None; // f43
                fx.push(Effect::AppAction { app: a, action: "rollback".into(), target: None }); // f43: as before (main match)
            } // f43
            // apps: the Apps tab's buttons (validated against the rows, like a click)
            Command::Apps(AppsCmd::Restart(t)) if t.contains('/') => fx.extend(self.apps.click(&format!("insp.apps.action:restart:{t}"))),
            Command::Apps(AppsCmd::Logs(t)) if t.contains('/') && self.apps.app(t.split('/').next().unwrap_or_default()).is_some() => {
                fx.extend(self.apps.click(&format!("insp.apps.action:logs:{t}")))
            }
            Command::Apps(AppsCmd::Rm(a)) => { // f43: + closes the inline confirm
                self.apps.confirming = None; // f43
                self.apps.pending_rm.remove(&a); // fu-ui: typed now, runs now
                self.toasts.retain(|t| t.key.as_deref() != Some(&format!("apps.rm:{a}"))); // fu-ui
                fx.extend(self.apps.click(&format!("insp.apps.action:rm:{a}"))) // f43
            } // f43
            // fu-ui: the Remove confirm: an undo toast, and `apps rm` only when its window ends (Apps tick)
            Command::Apps(AppsCmd::RmUndoable(a)) => {
                self.apps.confirming = None;
                if self.apps.app(&a).is_none() {
                    self.toast(format!("apps: {a} is not installed"), "error");
                } else {
                    self.apps.pending_rm.insert(a.clone(), None);
                    let key = format!("apps.rm:{a}");
                    let secs = crate::apps::RM_UNDO_MS / 1000;
                    let id = self.push_toast(format!("Removing {a} from all machines in {secs} s"), "warn", Some(key));
                    if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
                        t.action = Some(crate::view::ToastAction { label: "Undo".into(), id: format!("toast.undo:apps.rm:{a}") });
                    }
                    fx.push(Effect::ScheduleTick { at_ms: 0 }); // the next tick starts the window on the real clock
                }
            }
            Command::Apps(AppsCmd::Undo(a)) => {
                // empty = every Remove still in its window
                let undo: Vec<String> = if a.is_empty() { self.apps.pending_rm.keys().cloned().collect() } else { vec![a] };
                let kept: Vec<String> = undo.into_iter().filter(|a| self.apps.pending_rm.remove(a).is_some()).collect();
                for a in &kept {
                    self.toasts.retain(|t| t.key.as_deref() != Some(&format!("apps.rm:{a}")));
                }
                if kept.is_empty() {
                    self.toast("apps undo: nothing to undo", "info");
                } else {
                    self.toast(format!("Kept {}: nothing was removed", kept.join(", ")), "info");
                }
            }
            Command::Apps(AppsCmd::Panel(t)) => { // f43: empty = the selected row's app (its first panel)
                let t = if t.is_empty() { self.apps.selected_target().map(|t| t.split('/').next().unwrap_or_default().to_owned()).unwrap_or_default() } else { t }; // f43
                fx.extend(self.apps.click(&format!("insp.apps.action:panel:{t}"))) // f43
            } // f43
            // live settings (`mmux apps config`): the Settings section, its scope, one field's edit
            Command::Apps(AppsCmd::Settings(a)) => {
                if let Err(e) = self.apps.toggle_settings(&a) { self.toast(e, "error") }
            }
            Command::Apps(AppsCmd::Scope(a, sc)) => {
                if let Err(e) = self.apps.set_scope(&a, &sc) { self.toast(e, "error") }
            }
            Command::Apps(AppsCmd::Edit(t)) => match self.apps.setting_edit(&t) {
                Ok(crate::apps::SettingEdit::Effect(e)) => fx.push(e),
                Ok(crate::apps::SettingEdit::Prompt { title, command, placeholder }) => self.open_prompt(&title, &command, &placeholder),
                Err(e) => self.toast(e, "error"),
            },
            Command::Apps(AppsCmd::Set(a, sc, k, v)) => match self.apps.setting_set(&a, &sc, &k, &v) {
                Ok(e) => fx.push(e),
                Err(e) => self.toast(e, "error"),
            },
            Command::Apps(AppsCmd::Unset(a, sc, k)) => match self.apps.setting_unset(&a, &sc, &k) {
                Ok(e) => fx.push(e),
                Err(e) => self.toast(e, "error"),
            },
            Command::Apps(AppsCmd::Consent(ConsentCmd::Approve)) => fx.extend(self.apps.consent_answer("", true, Vec::new())),
            Command::Apps(AppsCmd::Consent(ConsentCmd::Cancel)) => fx.extend(self.apps.consent_answer("", false, Vec::new())),
            Command::Apps(AppsCmd::Consent(ConsentCmd::Toggle(ng))) => _ = self.apps.toggle_consent_grant(&ng),
            Command::Run { name, args } => self.run_registered(&name, args, fx),
            _ => return false,
        }
        true
    }

    /// A pane by ref (`host/<id prefix>`, `<HOST_ULID>/<PANE_ULID>`), in a layout or not.
    fn resolve_pane_any(&self, r: &str) -> Option<PaneRef> {
        if let Some(p) = self.resolve_pane_ref(r) {
            return Some(p);
        }
        let (h, p) = r.strip_prefix("pane:").unwrap_or(r).split_once(['/', ':'])?;
        let host = self.host_by_name(h).or_else(|| h.parse::<HostId>().ok())?;
        let p = p.to_ascii_uppercase();
        let hits: Vec<PaneRef> = self.panes.keys().copied().filter(|x| x.host_id == host && x.pane_id.to_string().starts_with(&p)).collect();
        (hits.len() == 1).then(|| hits[0])
    }

    /// `agents attach`: the agent's pane as a tab in `workspace` (default: the first workspace showing
    /// its machine, else the current one). The session holding the pane is attached; when its layout
    /// arrives, `session_layout_loaded` puts it there (`pending_attach`), focused unless `background`.
    fn agents_attach(&mut self, sid: &str, workspace: Option<String>, background: bool, split: Option<SplitDir>, fx: &mut Vec<Effect>) {
        let Some((host, rec)) = self.agents.sessions.find(sid).map(|(h, s)| (h, s.clone())) else {
            return self.toast(format!("agents attach: no agent session `{sid}`"), "error");
        };
        if rec.exited.is_some() {
            return self.toast(format!("agents attach: {sid} has exited"), "warn");
        }
        if self.host_off(host) {
            return self.toast(format!("agents attach: {sid}: its machine isn't connected"), "warn");
        }
        let p = PaneRef::new(host, rec.pane);
        if self.all_panes().contains(&p) {
            if !background {
                self.set_focus_pane(p, fx);
            }
            return;
        }
        let ws = workspace.unwrap_or_else(|| {
            let mut wss: Vec<&Workspace> = self.workspaces.values().collect();
            wss.sort_by_key(|w| ws_order(&w.index));
            wss.iter().find(|w| w.tabs.iter().any(|t| t.layout.leaves().iter().any(|l| l.host_id == host && !l.is_web()))).map(|w| w.index.clone()).unwrap_or_else(|| self.ws_index())
        });
        // --split: in the focused pane's tab, beside its roomiest pane (often the page that asked; from the
        // inspector, never a narrow terminal squeezed to a sliver)
        let beside = split.and_then(|d| {
            let f = self.focused_pane()?;
            let room = self.workspaces.values().flat_map(|w| w.tabs.iter()).find(|t| t.layout.contains(f)).map_or(f, |t| t.layout.roomiest());
            Some((room, d))
        });
        self.pending_attach.insert(p, PendingAttach { ws, background, beside });
        fx.push(Effect::SessionAttach { host_id: host, name: format!("pane:{}", rec.pane) });
    }

    /// `session open <name>` (the sidebar row): focus its pane — already on this row: step to its next
    /// view (a row can hold several), so every view stays reachable without a tab bar — else (M11)
    /// switch to its workspace and attach (its layout, or a fresh shell in the session).
    fn session_open(&mut self, name: &str, fx: &mut Vec<Effect>) {
        let mine: Vec<PaneRef> = self.all_panes().into_iter().filter(|p| self.pane_session(*p).as_deref() == Some(name)).collect();
        if mine.is_empty() {
            // GH #3: a web pane's sidebar row (`sidebar.session:web/<id>`)
            if let Some(p) = self.web_row_pane(name) {
                self.set_focus_pane(p, fx);
                return;
            }
        }
        let here = self.focused_pane().filter(|f| mine.contains(f));
        let pick = match (here, self.tab()) {
            (Some(f), Some(t)) => {
                let at = mine.iter().position(|x| *x == f).unwrap_or(0);
                (1..mine.len()).map(|k| mine[(at + k) % mine.len()]).find(|c| !t.layout.contains(*c)).or(Some(f))
            }
            _ => mine.first().copied(),
        };
        if let Some(p) = pick {
            self.set_focus_pane(p, fx);
            return;
        }
        let cur = self.ws_index();
        let mut c: Vec<SessionInfo> = self.sessions.iter().filter(|x| x.name == name).cloned().collect();
        c.sort_by_key(|x| self.session_workspace(x).as_deref() != Some(cur.as_str()));
        let Some(x) = c.into_iter().next() else { return };
        if self.host_off(x.host_id) {
            self.toast(format!("{name}: its machine isn't connected"), "warn");
            return;
        }
        if let Some(ws) = self.session_workspace(&x) {
            fx.extend(self.run_inner(Command::Workspace(ws)));
        }
        fx.push(Effect::SessionAttach { host_id: x.host_id, name: name.to_string() });
    }

    /// `Command::Run`: a runtime command (`crate::registry`), checked and handed to the I/O layer.
    /// f63: the registry's app commands = the apps' declared commands (consented apps only).
    fn sync_app_commands(&mut self) {
        let mut by: BTreeMap<String, Vec<crate::registry::CommandSpec>> = self.apps.apps.iter().map(|a| (a.name.clone(), Vec::new())).collect();
        for c in self.apps.commands() {
            let Some(role) = c.role.clone().filter(|r| !r.is_empty()) else { continue };
            let name = if c.name.is_empty() { format!("{}.{}", c.app, c.topic.strip_prefix(&format!("{}.", c.app)).unwrap_or(&c.topic).replace('.', "-")) } else { c.name.clone() };
            let mut spec = crate::registry::CommandSpec::new(&name, crate::registry::Source::App(c.app.clone())).title(&format!("{}: {}", c.app, c.title)).description(&c.description).handler(crate::registry::Handler::Bus { app: c.app.clone(), role, topic: c.topic.clone() });
            spec.args = c.args.clone();
            spec.usage = std::iter::once(name.clone()).chain(c.args.iter().map(|a| if a.required { format!("<{}>", a.name) } else { format!("[{}]", a.name) })).collect::<Vec<_>>().join(" ");
            spec.when = c.when.clone();
            by.entry(c.app.clone()).or_default().push(spec);
        }
        let gone: BTreeSet<String> = self.commands.runtime_all().iter().filter_map(|c| if let crate::registry::Source::App(a) = &c.source { Some(a.clone()) } else { None }).filter(|a| !by.contains_key(a)).collect();
        for a in gone {
            self.commands.unregister_source(&crate::registry::Source::App(a));
        }
        for (app, specs) in by {
            if let Err(e) = self.commands.replace_source(&crate::registry::Source::App(app.clone()), specs) {
                self.toast(format!("{app}: {e}"), "error");
            }
        }
    }

    fn run_registered(&mut self, name: &str, args: Vec<String>, fx: &mut Vec<Effect>) {
        let Some(spec) = self.commands.runtime(name).cloned() else {
            let ns = name.split('.').next().unwrap_or_default(); // f63: a binding to an app / plugin command that is not installed
            self.toast(if name.contains('.') { format!("{name}: not installed ({ns} has no such command; see `mmux commands`)") } else { format!("unknown command `{name}` (see `mmux commands`)") }, "error"); // f63
            return;
        };
        if let Some(w) = &spec.when {
            let ok = expr::parse(w).map(|e| expr::eval_bool(&e, &StateCtx { s: self, ext: None })).unwrap_or(false);
            if !ok {
                self.toast(format!("{name}: not available here ({w})"), "error");
                return;
            }
        }
        if let Err(e) = spec.check_args(&args) {
            self.toast(e, "error");
            return;
        }
        let context = self.plugin_context();
        match spec.handler {
            crate::registry::Handler::Plugin { plugin, command } => {
                let host_id = self.focused_pane().map(|p| p.host_id);
                fx.push(Effect::PluginCall { host_id, plugin, command, args: serde_json::json!(args), context });
            }
            crate::registry::Handler::Commands { commands } => {
                for c in commands {
                    match command::parse_chain(&c) {
                        // a macro runs builtins only (no runtime command: no loops)
                        Ok(v) if v.iter().any(|c| matches!(c, Command::Run { .. })) => self.toast(format!("{name}: a command chain can only run builtin commands"), "error"),
                        Ok(v) => v.into_iter().for_each(|c| fx.extend(self.run_inner(c))),
                        Err(e) => self.toast(format!("{name}: {c}: {}", e.message), "error"),
                    }
                }
            }
            handler => fx.push(Effect::RunRegistered { name: name.to_string(), source: spec.source.to_string(), handler, args, context }),
        }
    }
}
