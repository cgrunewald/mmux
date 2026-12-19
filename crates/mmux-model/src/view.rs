//! View models handed to Swift (§11 "Swift is the view layer only", §12 UX rules).
//! Swift draws these; it never branches on domain state. Every field a screen needs
//! is computed here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::layout::{Axis, PaneRef, RectF};
use crate::palette::PaletteItem;
use crate::theme::{Color, Theme};

/// Fixed chrome metrics in points (the mocks' proportions).
pub mod metrics {
    pub const SIDEBAR_W: f64 = 232.0;
    pub const INSPECTOR_W: f64 = 420.0;
    /// Collapsed inspector: a rail with the expand button and the tab count.
    pub const INSPECTOR_RAIL_W: f64 = 28.0;
    pub const STATUS_H: f64 = 26.0;
    /// Pane header line (mock: 26pt, 11.5pt text).
    pub const PANE_HEADER_H: f64 = 26.0;
    /// The inspector's tab strip (its labels sit on the window's top chrome line, at half of it).
    pub const INSPECTOR_TABS_H: f64 = 44.0;
    /// GH #26: where a pane's header text line sits below the header's top: the window's top chrome
    /// line (the inspector tab labels'), the same for every pane kind, so neighbours line up.
    pub const PANE_HEADER_TEXT_Y: f64 = INSPECTOR_TABS_H / 2.0;
    /// Terminal grid padding inside a pane (mock: 14pt sides, 6pt under the header).
    pub const PANE_PAD_X: f64 = 14.0;
    pub const PANE_PAD_TOP: f64 = 6.0;
    /// GH #34: a workspace header of the sidebar (a section label; Swift `SidebarView.wsHeadH`) and the gap after each
    /// workspace's rows (`SidebarView.groupGap`).
    pub const SIDEBAR_WS_HEAD_H: f64 = 22.0;
    pub const SIDEBAR_GROUP_GAP: f64 = 12.0;
    /// GH #27: one app panel line nested under its session's sidebar row (Swift `SidebarView.panelH`).
    pub const SIDEBAR_PANEL_H: f64 = 20.0;
    /// GH #28: the sidebar footer's tab strip (`Agents ◆1 ●3 · Hosts 11`; Swift `SidebarView.footTabsH`).
    pub const SIDEBAR_FOOT_TABS_H: f64 = 26.0;
    /// GH #28: one agent row of the footer (two lines; Swift `SidebarView.agentH`).
    pub const SIDEBAR_AGENT_H: f64 = 38.0;
    /// GH #28: the footer's "No agents running" line.
    pub const SIDEBAR_FOOT_EMPTY_H: f64 = 30.0;
    /// GH #28: rows the footer shows before it scrolls (until the divider is dragged).
    pub const SIDEBAR_FOOT_ROWS: usize = 6;
    /// GH #28: the dragged footer keeps the tab strip plus one row, and leaves the list this much.
    pub const SIDEBAR_FOOT_MIN_H: f64 = SIDEBAR_FOOT_TABS_H + SIDEBAR_AGENT_H;
    pub const SIDEBAR_LIST_MIN_H: f64 = 80.0;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineDot {
    pub name: String,
    /// Already dimmed when the host is not connected (one source for every surface).
    pub color: Color,
    /// The host is not connected (reconnecting / offline / signed out).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

/// An empty area's quiet text (M11 empty workspace, m9 empty inspector).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmptyView {
    /// `No panes in ledger-api`
    pub title: String,
    /// `2 sessions on forge, atlas · click one in the sidebar to open it`
    #[serde(default)]
    pub detail: String,
    /// Keys that fill it (`⌃S \` split, `⌃S c` new tab, `⌘K` commands).
    #[serde(default)]
    pub hints: Vec<KeyHint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneHeader {
    pub machine: String,
    pub machine_color: Color,
    pub cwd: String,
    pub branch: Option<String>,
    pub title: String,
    /// Left label after the machine name: the cwd, or `program · file` for editors
    /// (mock: `nvim · fanout.rs`).
    #[serde(default)]
    pub path: String,
    /// Right-aligned label: the branch, or the pane's title when the pane is off its
    /// session's branch (mock: forge `bench`). None for editors.
    #[serde(default)]
    pub right: Option<String>,
    /// Editor diagnostics badge for the open buffer (`nvim.diagnostics`); None when clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<DiagBadge>,
    /// Agent chip (`pane.agent:<host>/<pane>`, label `claude · needs you · 1m`); None = no agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::agents::AgentBadge>,
    /// App badges (`pane.appbadge:<app>/<host>/<pane>`, `[ui] badges`; harness/apps/CONTRACTS.md §12).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_badges: Vec<crate::apps::AppBadge>,
    /// f52: a human has control of this pane's agent session (`pane.agenthuman:<sid>`, Release `pane.agentrelease:<sid>`). // f52
    #[serde(default, skip_serializing_if = "Option::is_none")] // f52
    pub agent_human: Option<crate::agent_sessions::HumanView>, // f52
}

/// Diagnostic counts for a pane header badge (mock: red `2` / amber `1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiagBadge {
    pub error: u32,
    pub warn: u32,
    pub info: u32,
    pub hint: u32,
}

/// GH #26: the y of the header text line for a header at `header`: [`metrics::PANE_HEADER_TEXT_Y`]
/// below its top (clamped to 2pt past its bottom for short headers).
pub fn header_mid(header: &RectF) -> f64 { header.y + metrics::PANE_HEADER_TEXT_Y.min(header.h + 2.0) }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneView {
    /// Element id `pane:<host>/<pane-id>`.
    pub id: String,
    pub pane: PaneRef,
    /// Whole pane (header line + terminal).
    pub rect: RectF,
    /// Header line (one cell row).
    pub header_rect: RectF,
    /// GH #26: the y (window points) of the header's text line: one rule for terminal and web
    /// panes ([`header_mid`]), so headers side by side line up.
    #[serde(default)]
    pub header_mid: f64,
    /// Terminal grid area.
    pub term_rect: RectF,
    pub cols: u16,
    pub rows: u16,
    pub focused: bool,
    /// Non-focused panes are drawn at ~60%.
    pub dimmed: bool,
    pub zoomed: bool,
    /// 2px line above the focused pane, in its machine colour.
    pub focus_line: Option<Color>,
    pub header: PaneHeader,
    pub exited: bool,
    /// A6: `live` | `reconnecting` | `stale` | `dead` | `exited`.
    #[serde(default = "live")]
    pub conn: String,
    /// A6: one line over the pane (`reconnecting to atlas…`, `exited · status 1`).
    #[serde(default)]
    pub overlay: Option<String>,
    /// A6: theme token for the overlay text and edge (`warn`, `err`, `muted`).
    #[serde(default)]
    pub overlay_color: Option<String>,
    /// A6: opacity of the terminal contents (stale screens fade; 1 = live).
    #[serde(default = "one")]
    pub content_alpha: f64,
    /// Exited / dead panes: what the user can do (`⏎ restart · ⌃S x close`), drawn as
    /// one quiet line (Swift: at the pane bottom). Keys are live (⏎ restarts) and each
    /// `id` (`pane.restart:<host>/<pane>`, `pane.close:<host>/<pane>`) is clickable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<PaneAction>,
    /// A web pane (an app panel as a tile, docs/apps.md §8): Swift shows the panel's sandboxed web view in
    /// `term_rect` instead of a terminal. None for terminals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<WebPaneView>,
    /// GH #29: while pane hints are up (`focus pane hints`, ⌃S q), the number that focuses this pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The panel a web pane shows: the same shape as `InspectorContentView::AppPanel` (Swift `AppPanelModel`).
/// `app` / `panel` come from the pane's own record (`app:<app>/<panel>`), never from the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPaneView {
    /// Installed bundle plus the pane-local reload count.
    #[serde(default)]
    pub revision: String,
    pub app: String,
    pub panel: String,
    /// The panel's `[[ui.panel]] entry` (empty until the app is known: Swift shows "Loading…").
    #[serde(default)]
    pub entry: String,
    /// `[[ui.panel]] title` (else the panel name), for the header.
    #[serde(default)]
    pub title: String,
}

/// An exited / dead pane's next step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneAction {
    pub id: String,
    pub key: String,
    pub title: String,
}

fn live() -> String {
    "live".into()
}
fn one() -> f64 {
    1.0
}

/// A6 pane state fields (the tail of [`PaneView`]), computed by `AppState::pane_state_view`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneStateView {
    pub conn: String,
    pub overlay: Option<String>,
    pub overlay_color: Option<String>,
    pub content_alpha: f64,
    #[serde(default)]
    pub actions: Vec<PaneAction>,
}

impl Default for PaneStateView {
    fn default() -> Self {
        PaneStateView { conn: live(), overlay: None, overlay_color: None, content_alpha: 1.0, actions: vec![] }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandleView {
    pub path: Vec<usize>,
    pub boundary: usize,
    pub axis: Axis,
    pub rect: RectF,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabView {
    pub id: String,
    pub name: String,
    pub index: usize,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    pub id: u64,
    pub workspace: String,
    pub tabs: Vec<TabView>,
    pub panes: Vec<PaneView>,
    pub handles: Vec<HandleView>,
    pub sidebar_rect: Option<RectF>,
    #[serde(default)]
    pub sidebar_scroll: SidebarScroll,
    pub inspector_rect: Option<RectF>,
    pub status_rect: RectF,
    pub tabs_rect: RectF,
    pub pane_area: RectF,
    /// M11: the workspace has no panes — quiet text centred in `pane_area`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty: Option<EmptyView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRow {
    pub id: String,
    pub index: String,
    pub name: String,
    pub active: bool,
    pub panes: usize,
    pub color: Option<Color>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Waiting,
    Done,
    #[default]
    Idle,
}

impl Status {
    /// ● running, ◆ needs input, ✓ done, ○ idle (§12).
    pub fn glyph(self) -> &'static str {
        match self {
            Status::Running => "●",
            Status::Waiting => "◆",
            Status::Done => "✓",
            Status::Idle => "○",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub glyph: String,
    pub status: Status,
    /// Colour for the glyph (meaning colour for waiting; else None = text colour).
    pub status_color: Option<Color>,
    /// Running dot pulses (respecting reduced motion is Swift's job).
    pub pulse: bool,
    pub name: String,
    pub branch: Option<String>,
    pub host_dots: Vec<MachineDot>,
    pub active: bool,
    /// Second line: `branch · attention`, or the cwd when there is no branch.
    #[serde(default)]
    pub detail: String,
    /// e.g. "needs input" (waiting sessions).
    #[serde(default)]
    pub attention: Option<String>,
    /// Workspace index the session is grouped under.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Agents badge (`sidebar.agents:<host>/<session>`, `◆1 ●2`); None = no agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<crate::agents::AgentBadge>,
    /// GH #3: what the row is. `web` rows are app panels open as web panes: `name` = the
    /// panel title, `detail` = the app's live `[ui] status` text, `attention` = the app's
    /// health word when it isn't running well (as the status bar item shows it). Their id is
    /// `sidebar.session:web/<pane-id>` (click = focus that pane).
    #[serde(default, skip_serializing_if = "SidebarRowKind::is_session")]
    pub kind: SidebarRowKind,
    /// `web` rows: the app that serves the panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// `web` rows: the pane ref (`web/<pane-id>`, for `focus pane`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// GH #27: session rows: the app panels mounted in the session's tabs (web panes in a tab this session
    /// owns), as `web` rows drawn nested under it (one line each, [`metrics::SIDEBAR_PANEL_H`]); each keeps
    /// its own id `sidebar.session:web/<pane>`. A focused one marks this row active too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<SessionRow>,
    /// GH #29: while the prefix is pending, the key that selects this row of the current workspace
    /// (`session select <n>`: `1` for ⌃S 1), drawn as a chip on the row; None otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
}

/// GH #3: the kind of a sidebar row ([`SessionRow::kind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarRowKind {
    /// A terminal session (the default; not serialized, so older JSON is unchanged).
    #[default]
    Session,
    /// An app panel open as a web pane.
    Web,
}

impl SidebarRowKind {
    pub fn is_session(&self) -> bool {
        *self == SidebarRowKind::Session
    }
}

/// Element-id prefix of a web pane's sidebar row (the session route; `session open web/<id>`
/// focuses the web pane).
pub const SIDEBAR_WEB_ROW: &str = "sidebar.session:web/";

/// One sidebar section: a workspace and its sessions (mock: mmux / ledger-api / dotfiles).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidebarGroup {
    /// Same id as the workspace row (`sidebar.ws:<index>`).
    /// `sessions` lists the workspace's session rows, then its web pane rows (GH #3) in tab
    /// and layout order.
    pub id: String,
    pub index: String,
    pub name: String,
    pub active: bool,
    /// Key chip for selecting it (`⌃⌥1`), if bound.
    pub key: Option<String>,
    pub color: Option<Color>,
    pub sessions: Vec<SessionRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostRow {
    pub id: String,
    pub name: String,
    pub color: Color,
    pub state: String,
    pub latency: Option<String>,
    /// Right label: `local`, `18 ms`, `corp · signed out`, `connecting…`, `offline`.
    #[serde(default)]
    pub label: String,
    /// Not connected (draw dimmed).
    #[serde(default)]
    pub off: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidebarView {
    pub visible: bool,
    pub right: bool,
    pub workspaces: Vec<WorkspaceRow>,
    pub sessions: Vec<SessionRow>,
    /// The footer's Hosts tab (GH #28: kept here, not copied into `foot`: every host surface reads it).
    pub hosts: Vec<HostRow>,
    /// Sessions grouped by workspace, in workspace order (draw these; `sessions` is
    /// the same rows flat).
    #[serde(default)]
    pub groups: Vec<SidebarGroup>,
    /// GH #28: the tabbed footer (Agents, Hosts).
    #[serde(default)]
    pub foot: SidebarFoot,
}

/// GH #28: the sidebar footer's tab (persisted with the workspaces; `sidebar footer agents|hosts|toggle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarFootTab {
    #[default]
    Agents,
    Hosts,
}

impl SidebarFootTab {
    pub const ALL: [SidebarFootTab; 2] = [Self::Agents, Self::Hosts];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Hosts => "hosts",
        }
    }
    pub fn parse(s: &str) -> Option<Self> { Self::ALL.into_iter().find(|t| t.as_str() == s) }
    pub fn is_default(&self) -> bool { *self == Self::default() }
    pub fn other(self) -> Self {
        match self {
            Self::Agents => Self::Hosts,
            Self::Hosts => Self::Agents,
        }
    }
}

/// GH #28: one footer tab (`sidebar.foot.tab:agents|hosts`): `Agents` + `◆1 ●3`, `Hosts` + `11`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarFootTabView {
    pub id: String,
    pub tab: SidebarFootTab,
    pub label: String,
    /// `◆1 ●3` (agents: the badge text of the rows) / `11` (hosts); empty = nothing to count.
    #[serde(default)]
    pub count: String,
    /// The count's colour: the top agent state's (`warn` when one needs you), else None = muted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_state: Option<mmux_proto::agents::AgentState>,
    pub active: bool,
}

/// GH #28: the sidebar footer: a tab strip over every agent session (default) or the hosts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarFoot {
    pub tab: SidebarFootTab,
    pub tabs: Vec<SidebarFootTabView>,
    /// The Agents tab: the inspector Agents tab's rows ([`crate::agents::AgentsModel::footer`]: all states,
    /// no tag filter) ordered like `focus agent next` (blocked, working, done unseen, idle); ids
    /// `sidebar.foot.agent:<host>/<pane>`.
    pub agents: Vec<crate::agents::AgentRowView>,
    /// `No agents running` when there are none (id `sidebar.foot.empty`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty: Option<String>,
    /// The selected row's id (j/k, ↑/↓ while the list has the keyboard: `focus panel agents`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// The Agents list has the keyboard (draw the selection; keys are `[mode.agents.binding]`).
    pub focused: bool,
    /// The footer height the user dragged the divider to (`sidebar.foot.divider`); None = fit the rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
}

impl SidebarFoot {
    /// Height of the shown tab's whole body (below the tab strip), unscrolled.
    pub fn body_h(&self, hosts: &[HostRow]) -> f64 {
        match self.tab {
            SidebarFootTab::Hosts => 18.0 + hosts.iter().map(|h| if h.label.starts_with("no daemon build for ") { 40.0 } else { 23.5 }).sum::<f64>(),
            SidebarFootTab::Agents if self.agents.is_empty() => metrics::SIDEBAR_FOOT_EMPTY_H,
            SidebarFootTab::Agents => 8.0 + self.agents.len() as f64 * metrics::SIDEBAR_AGENT_H,
        }
    }
    /// The body the footer fits before it scrolls: every host; up to [`metrics::SIDEBAR_FOOT_ROWS`] agents.
    fn fit_h(&self, hosts: &[HostRow]) -> f64 {
        match self.tab {
            SidebarFootTab::Agents if self.agents.len() > metrics::SIDEBAR_FOOT_ROWS => {
                8.0 + metrics::SIDEBAR_FOOT_ROWS as f64 * metrics::SIDEBAR_AGENT_H
            }
            _ => self.body_h(hosts),
        }
    }
}

/// GH #28: the workspace an agent's pane is in, drawn as the sidebar group header's chip: its index in its colour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChip {
    /// `1`…`9`, `a`…
    pub index: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    /// The key that selects it (`⌃⌥1`), if bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Independent, clipped scrollers. All lengths in points, matching SidebarView.swift.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SidebarScroll {
    pub offset: f64,
    pub max_offset: f64,
    pub footer_top: f64,
    pub host_offset: f64,
    pub host_max: f64,
}

impl SidebarScroll {
    pub fn wheel(&mut self, y: f64, dy: f64, precise: bool) {
        let delta = if precise { dy } else { dy * 24.0 };
        if y >= self.footer_top {
            self.host_offset = (self.host_offset - delta).clamp(0.0, self.host_max);
        } else if y >= 50.0 {
            self.offset = (self.offset - delta).clamp(0.0, self.max_offset);
        }
    }
}

impl SidebarView {
    /// Until the user manually scrolls, reveal the focused row and its heading when possible.
    pub fn scroll_layout(&self, height: f64, workspace: &str, manual: Option<f64>, hosts: f64) -> SidebarScroll {
        let available = (height - 50.0).max(0.0);
        // GH #28: the footer = its tab strip + the shown tab's body; it fits its rows (agents: up to
        // SIDEBAR_FOOT_ROWS) within a third of the sidebar, or takes the height its divider was dragged to
        let tabs = metrics::SIDEBAR_FOOT_TABS_H;
        let footer = tabs + self.foot.body_h(&self.hosts);
        let pinned = match self.foot.height {
            Some(h) => h.clamp(metrics::SIDEBAR_FOOT_MIN_H.min(available), (available - metrics::SIDEBAR_LIST_MIN_H).max(metrics::SIDEBAR_FOOT_MIN_H).min(available)),
            None => (tabs + self.foot.fit_h(&self.hosts)).min(available / 3.0),
        };
        let visible = available - pinned;
        let mut y = 0.0_f64;
        let mut reveal = 0.0;
        for group in &self.groups {
            y += metrics::SIDEBAR_WS_HEAD_H;
            let mut end = y;
            for (i, row) in group.sessions.iter().enumerate() {
                let detail = !row.detail.is_empty() || row.branch.as_deref().is_some_and(|b| !b.is_empty())
                    || row.attention.as_deref().is_some_and(|a| !a.is_empty()) || row.agents.as_ref().is_some_and(|a| !a.text.is_empty());
                y += if detail { 42.0 } else { 24.0 };
                y += row.panels.len() as f64 * metrics::SIDEBAR_PANEL_H; // GH #27: nested panel lines
                if i == 0 || row.active {
                    end = y;
                }
            }
            if group.index == workspace {
                reveal = (end - visible).max(0.0);
            }
            y += metrics::SIDEBAR_GROUP_GAP;
        }
        let max_offset = (y - visible).max(0.0);
        let host_max = (footer - pinned).max(0.0);
        // GH #28: while the Agents list has the keyboard, its selected row stays in view
        let mut host_offset = hosts.clamp(0.0, host_max);
        if let Some(i) = self.foot.focused.then(|| self.foot.selected.as_ref().and_then(|s| self.foot.agents.iter().position(|r| r.id == *s))).flatten() {
            let top = 4.0 + i as f64 * metrics::SIDEBAR_AGENT_H;
            let view = pinned - tabs;
            host_offset = host_offset.max(top + metrics::SIDEBAR_AGENT_H + 4.0 - view).min(top).clamp(0.0, host_max);
        }
        SidebarScroll {
            offset: manual.unwrap_or(reveal).clamp(0.0, max_offset),
            max_offset,
            footer_top: height - pinned,
            host_offset,
            host_max,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyHint {
    pub key: String,
    pub title: String,
    /// What clicking the hint runs (status bar): a command, or `@prefix` to press the prefix key.
    /// None for hints that stand for several keys (`h j k l focus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusView {
    /// Mode name when not main.
    pub mode: Option<String>,
    /// Pending key sequence, e.g. `⌃S`.
    pub pending: Option<String>,
    /// Next keys (pending prefix or mode keys).
    pub hints: Vec<KeyHint>,
    /// "keys → herdr" when a nested multiplexer owns ctrl/alt keys.
    pub keys_to: Option<String>,
    /// "claude is driving · esc to stop".
    pub driving: Option<String>,
    /// One line from `say`.
    pub say: Option<String>,
    pub machine: Option<MachineDot>,
    pub branch: Option<String>,
    /// Commits ahead/behind upstream for the focused pane's worktree.
    #[serde(default)]
    pub ahead: Option<u32>,
    #[serde(default)]
    pub behind: Option<u32>,
    /// Ready-made right side: `atlas · feat/fanout · ↑2` (draw after a dot in `machine.color`).
    #[serde(default)]
    pub context: Option<String>,
    /// Left side: the current mode's name, always set (`main`, `resize`, …).
    #[serde(default)]
    pub mode_label: String,
    /// m8: the focused tab is zoomed (a `⌃S z unzoom` hint is in `hints`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zoomed: bool,
    /// Relay item (`⇄ 2 bridges · 14 msgs`); None when the relay has no rules, bridges or
    /// traffic (docs/relay.html).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// Agents item (`status.agents`, `◆ 1 needs you · ● 3 working`); None = no agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<String>,
    /// App status items (`status.app:<app>`, label = the `[ui] status` reply; harness/apps/CONTRACTS.md §12).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<crate::apps::StatusItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhichKeyGroup {
    pub title: String,
    pub entries: Vec<KeyHint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhichKeyView {
    pub sequence: String,
    pub groups: Vec<WhichKeyGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteView {
    pub query: String,
    pub items: Vec<PaletteRowView>,
    pub selected: usize,
    /// Input placeholder (prompt mode: `New name for tab 1`); None = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// `commands` (default) | `prompt` (M10: the input is the answer) | `confirm` (B2).
    #[serde(default)]
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteRowView {
    pub id: String,
    #[serde(flatten)]
    pub item: PaletteItem,
    pub color: Option<Color>,
    /// Section label (`Commands`, `Panes`, `Worktrees`, `Key`); rows arrive grouped.
    #[serde(default)]
    pub section: String,
    /// First row of its section (draw the label above it).
    #[serde(default)]
    pub section_start: bool,
    /// Key chips, one per chord (`["⌃S", "\\"]`); `then` sequences flatten in order.
    #[serde(default)]
    pub key_chips: Vec<String>,
    /// Char indices of `title` matched by the query (bold them).
    #[serde(default)]
    pub matches: Vec<usize>,
}

/// Resource picker (mock: query, machine chips, rows `icon title / path … kind`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickerView {
    pub id: String,
    pub query: String,
    pub placeholder: String,
    /// Connected machines; element ids `picker.host:<name>`.
    pub hosts: Vec<PickerHostView>,
    /// Element ids `picker.item:<i>`.
    pub items: Vec<PickerItemView>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickerHostView {
    pub id: String,
    pub name: String,
    pub color: Color,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickerItemView {
    pub id: String,
    pub icon: String,
    pub title: String,
    pub path: String,
    pub kind: String,
    pub host: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectorTabView {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub host: String,
    pub color: Color,
    pub pinned: bool,
    pub follow: bool,
    pub active: bool,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectorView {
    /// Shown at all: the workspace has inspector tabs.
    pub visible: bool,
    /// Shown as a rail (`inspector toggle`, the collapse button).
    #[serde(default)]
    pub collapsed: bool,
    pub tabs: Vec<InspectorTabView>,
    /// Body of the active tab.
    #[serde(default)]
    pub content: Option<InspectorContentView>,
    /// m9: no tabs open — quiet text (`+ or ⌃S o opens a diff, file, page or log`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty: Option<EmptyView>,
}

/// Active inspector tab body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InspectorContentView {
    Diff(DiffView),
    /// File / log text.
    Text { header: String, mime: String, text: String },
    /// Page or forwarded URL: load `url` (an `mmux://` or `http://127.0.0.1:<port>` URL) in a web view.
    Page {
        header: String,
        url: String,
        /// Live reload (R-OPEN): reload the web view when this changes.
        #[serde(default)]
        rev: u32,
    },
    /// Plugin view (SDK view JSON, rendered natively). `model` = the normalized view
    /// model (X4): render this; `view` stays for older renderers.
    Plugin {
        header: String,
        view: serde_json::Value,
        #[serde(default)]
        model: Option<crate::pluginview::PluginViewModel>,
    },
    Loading { header: String },
    Error { header: String, message: String },
    /// Relay tab (kind `relay`, uri `relay:`; docs/relay.html), built by [`crate::relay`].
    Relay(crate::relay::RelayView),
    /// Agents tab (kind `agents`, uri `agents:`), built by [`crate::agents`].
    Agents(crate::agents::AgentsView),
    /// Apps tab (kind `apps`, uri `apps:`), built by [`crate::apps`].
    Apps(crate::apps::AppsView),
    /// An app's web panel (kind `app-panel`, uri `app:<app>/<panel>`): Swift loads
    /// `mmux-app://<app>/<entry>` in a sandboxed web view (harness/apps/CONTRACTS.md §12.2).
    AppPanel { app: String, panel: String, #[serde(default)] entry: String, #[serde(default)] revision: String }, // f36: entry = the panel's [[ui.panel]] entry
}

/// Inspector "Changes" body (mock: `atlas · feat/fanout   2 files · +14 −3  [Stage all]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffView {
    /// `atlas · feat/fanout`
    pub header: String,
    pub machine: MachineDot,
    pub files_count: usize,
    pub added: u32,
    pub deleted: u32,
    /// `2 files · +14 −3`
    pub summary: String,
    /// Element id of the "Stage all" button.
    pub stage_all_id: String,
    pub staged: bool,
    pub files: Vec<DiffFileView>,
    /// G8: `unified` | `split` (draw `hunks[].rows` side by side).
    #[serde(default)]
    pub layout: String,
    /// Diff cursor: `hunk:<id>` | `file:<path>` (also `selected` on the item).
    #[serde(default)]
    pub cursor: Option<String>,
    /// Element id of "Unstage all" (`insp.diff.unstage_all`), for staged diffs.
    #[serde(default)]
    pub unstage_all_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffFileView {
    pub id: String,
    pub path: String,
    pub status: String,
    pub added: u32,
    pub deleted: u32,
    pub binary: bool,
    pub hunks: Vec<DiffHunkView>,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub selected: bool,
    /// Buttons: `insp.diff.file_stage:<path>`, `insp.diff.file_discard:<path>`.
    /// Double-clicking `id` opens the file in nvim (N3).
    #[serde(default)]
    pub stage_id: String,
    #[serde(default)]
    pub discard_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffHunkView {
    /// `insp.diff.hunk:<hunk id>`
    pub id: String,
    pub hunk: String,
    pub header: String,
    /// Element id of this hunk's "Stage hunk" button (`insp.diff.stage:<hunk id>`).
    pub stage_id: String,
    pub lines: Vec<DiffLineView>,
    #[serde(default)]
    pub old_start: u32,
    #[serde(default)]
    pub new_start: u32,
    #[serde(default)]
    pub selected: bool,
    /// `insp.diff.discard:<hunk id>` (unstaged diffs) / `insp.diff.unstage:<hunk id>` (staged).
    #[serde(default)]
    pub discard_id: String,
    #[serde(default)]
    pub unstage_id: String,
    /// Aligned side-by-side rows; filled only when `DiffView.layout == "split"`.
    #[serde(default)]
    pub rows: Vec<crate::diffrows::SplitRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffLineView {
    /// `ctx` | `add` | `del`
    pub kind: String,
    /// Gutter number (new side; none for deletions).
    pub no: Option<u32>,
    pub text: String,
    /// Old-side number (none for additions).
    #[serde(default)]
    pub old_no: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToastView {
    pub id: u64,
    pub text: String,
    pub level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// fu-ui: a button on the toast (`Undo`): its label and element id (a click runs the id's route).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ToastAction>,
}

/// fu-ui: a toast's button.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastAction {
    pub label: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrivingView {
    pub agent: String,
    pub pointer: Option<(f64, f64)>,
    pub ripple: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectStepView {
    pub name: String,
    pub state: String,
    /// Right-aligned dim detail (`corp-vpn`, `valid 10h`).
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectView {
    pub id: String,
    pub host: String,
    pub color: Color,
    pub steps: Vec<ConnectStepView>,
    pub prompt: Option<String>,
    pub secret: bool,
    /// Sub-line under the title: `via corp connector · prod-box-17.internal`.
    #[serde(default)]
    pub via: Option<String>,
    /// m3: the answer is a code of exactly this many digits (accept digits only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digits: Option<u32>,
    /// m3: why the last answer was refused (`Enter the 6-digit code`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// R2 N2: label color on `color` (Verify button), ≥ 4.5:1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_color: Option<Color>,
    /// R-SSHPASS: "Remember password" checkbox (None = not offered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<bool>,
}

/// Everything Swift draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModel {
    pub windows: Vec<WindowView>,
    pub sidebar: SidebarView,
    pub status: StatusView,
    pub which_key: Option<WhichKeyView>,
    pub palette: Option<PaletteView>,
    /// Inspector resource picker (`⌃S o` / the inspector's `+`).
    #[serde(default)]
    pub picker: Option<PickerView>,
    pub inspector: InspectorView,
    pub toasts: Vec<ToastView>,
    pub driving: Option<DrivingView>,
    pub connect: Option<ConnectView>,
    /// The apps consent sheet (`sheet.consent`; harness/apps/CONTRACTS.md §9.4, §12.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<crate::apps::ConsentView>,
    /// The hook sheet (`sheet.hook`; docs/hooks.md): a lifecycle hook or a JS `mmux.ui.sheet`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<crate::hooks::HookSheetView>,
    /// The "Pair a phone…" sheet (`sheet.pair`; docs/mobile.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<crate::pair::PairSheetView>,
    pub theme: Theme,
    pub host_colors: BTreeMap<String, Color>,
    pub focus: String,
    pub mode: String,
    /// Y3: terminal settings (Ghostty config passthrough + `[font]`).
    #[serde(default)]
    pub terminal: crate::ghostty::TerminalSettings,
}

/// Changed top-level sections of the view model (JSON values), sent to Swift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateDiff {
    pub seq: u64,
    pub full: bool,
    pub changed: BTreeMap<String, serde_json::Value>,
}

impl StateDiff {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
    }
}

/// Section-level diff. `prev = None` → full snapshot.
pub fn diff(prev: Option<&ViewModel>, next: &ViewModel, seq: u64) -> StateDiff {
    let n = serde_json::to_value(next).unwrap_or_default();
    let nm = n.as_object().cloned().unwrap_or_default();
    let mut changed = BTreeMap::new();
    match prev {
        None => {
            changed.extend(nm);
            StateDiff { seq, full: true, changed }
        }
        Some(p) => {
            let pv = serde_json::to_value(p).unwrap_or_default();
            let pm = pv.as_object().cloned().unwrap_or_default();
            // a section that went away (an `Option` skipped when None: a closed sheet) is sent as null
            for k in pm.keys().filter(|k| !nm.contains_key(*k)) {
                changed.insert(k.clone(), serde_json::Value::Null);
            }
            for (k, v) in nm {
                if pm.get(&k) != Some(&v) {
                    changed.insert(k, v);
                }
            }
            StateDiff { seq, full: false, changed }
        }
    }
}
