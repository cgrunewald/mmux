//! Agents on every connected machine, aggregated on the Mac (CONTRACTS §6–§8):
//! rows per pane, badges (sidebar session, pane header, status item, dock),
//! the Agents inspector tab, "seen", and the alert policy.
//!
//! ```text
//!  mmux-ffi ── Intent::AgentsList{host_id, list} ──► AgentsModel::apply_list
//!           ── Intent::AgentEvent{host_id, ev} ───► AgentsModel::apply_event ─► Effect::AgentAlert / DockBadge
//!           ── Intent::AgentsSupport{..} ─────────► AgentsModel::set_support   (Full | Legacy | None)
//!  store ─► InspectorContentView::Agents(AgentsModel::view(..))   (tab kind "agents", uri "agents:")
//!        ─► SidebarFoot.agents (AgentsModel::footer(..): the same rows, all states, `focus agent next` order; GH #28)
//!        ─► SessionRow.agents / PaneHeader.agent / StatusView.agents
//!  rows() is THE source for herdr's agent API, `ctl agents` and `mmux agents ls`.
//! ```
//!
//! Two clocks: daemons send `age_ms` (their clock, skew-free); rows keep
//! `since_ms` on the app clock (store `now_ms`, `Intent::Tick`).

use std::collections::{BTreeMap, BTreeSet};

use mmux_proto::{
    agents::{AgentListResult, AgentSource, AgentState, AgentStateEvent},
    ids::{HostId, PaneId, SessionId},
};
use serde::{Deserialize, Serialize};

use crate::{
    agents_config::AlertsConfig,
    layout::PaneRef,
    store::{AppState, Effect},
    view::{EmptyView, Status},
};

/// GH #28: element id prefix of the sidebar footer's agent rows (`sidebar.foot.agent:<host>/<pane>`).
pub const FOOT_ROW: &str = "sidebar.foot.agent:";

/// The Agents inspector tab's resource kind and uri.
pub const AGENTS_KIND: &str = "agents";
pub const AGENTS_URI: &str = "agents:";

/// What a host's daemon can tell us (CONTRACTS §3 "Versioning").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// `agents` cap: `agent.list` + `agent.state`.
    Full,
    /// h10 daemon: `pane.label.list` agent status + program names.
    Legacy,
    #[default]
    None,
}

/// One agent in one pane on one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRow {
    /// `<host>/<pane>`.
    pub key: String,
    /// Host name.
    pub host: String,
    pub host_id: HostId,
    pub pane: PaneRef,
    pub session: Option<SessionId>,
    pub session_name: String,
    pub app: String,
    pub label: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// App clock (ms) when the state began (clamped at 0: see `before_ms`).
    pub since_ms: u64,
    /// How long before app clock 0 the state began (a daemon `age_ms` older than the
    /// app's uptime); the time in state is `now - since_ms + before_ms` ([`AgentRow::age_at`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub before_ms: u64,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub title: String,
    pub detail: Option<String>,
    /// The user focused the pane since it went `done` (seen `done` renders as idle).
    pub seen: bool,
    /// From a legacy daemon (limited detection).
    pub legacy: bool,
    /// The agent runs on this machine, reached by `ssh` / `mosh` / `et` from the
    /// pane (`AgentInfo::via`). When that machine is connected and reports the same
    /// app itself, its row wins and this one is hidden ([`AgentsModel::shadowed`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

fn is_zero(v: &u64) -> bool { *v == 0 }

fn nil_pane() -> PaneRef { PaneRef::new(HostId::default(), PaneId::default()) }

impl Default for AgentRow {
    fn default() -> Self {
        Self {
            key: String::new(),
            host: String::new(),
            host_id: HostId::default(),
            pane: nil_pane(),
            session: None,
            session_name: String::new(),
            app: String::new(),
            label: String::new(),
            state: AgentState::default(),
            source: AgentSource::default(),
            since_ms: 0,
            before_ms: 0,
            cwd: None,
            branch: None,
            title: String::new(),
            detail: None,
            seen: false,
            legacy: false,
            via: None,
        }
    }
}

/// Counts for a sidebar session / pane header badge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentBadge {
    pub working: u16,
    pub blocked: u16,
    pub done: u16,
    pub idle: u16,
    /// The state that wins: blocked > working > done (unseen) > idle.
    pub top: AgentState,
    /// `◆1 ●2`.
    pub text: String,
    /// Pane header chip only: the source of the agent's state; `screen` = a heuristic guess (drawn dimmer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<AgentSource>,
}

/// Agents tab filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentFilter {
    #[default]
    All,
    /// `blocked`.
    Needs,
    Working,
    Done,
    Idle,
}

impl AgentFilter {
    pub const ALL: [AgentFilter; 5] = [Self::All, Self::Needs, Self::Working, Self::Done, Self::Idle];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Needs => "needs",
            Self::Working => "working",
            Self::Done => "done",
            Self::Idle => "idle",
        }
    }

    pub fn parse(s: &str) -> Option<Self> { Self::ALL.into_iter().find(|f| f.as_str() == s) }
}

/// The Agents inspector tab.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsView {
    /// `Agents · 5 on 3 machines`
    pub header: String,
    pub filter: AgentFilter,
    pub filters: Vec<AgentFilterView>,
    pub rows: Vec<AgentRowView>,
    /// One banner per legacy host.
    pub legacy: Vec<AgentLegacyView>,
    /// No agents (id `insp.agents.empty`).
    pub empty: Option<EmptyView>,
    /// The active tag filter pill (`insp.agents.tagfilter:clear`). // f52
    #[serde(skip_serializing_if = "Option::is_none")] // f52
    pub tag_filter: Option<crate::agent_sessions::TagFilterView>, // f52
}

/// A filter button (`insp.agents.filter:<f>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentFilterView {
    pub id: String,
    pub filter: AgentFilter,
    /// `Needs you 1`
    pub label: String,
    pub count: u32,
    pub active: bool,
}

/// One row of the Agents tab (`insp.agents.row:<host>/<pane>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRowView {
    pub id: String,
    /// [`AgentRow::key`].
    pub key: String,
    pub pane: PaneRef,
    pub host: String,
    /// `Claude Code`
    pub label: String,
    /// Shown state (seen `done` → `idle`).
    pub state: AgentState,
    /// `needs you · 1m`
    pub status: String,
    /// `mmux · atlas · permission: Bash`
    pub detail: String,
    pub seen: bool,
    /// Screen-sourced (heuristic) state.
    pub heuristic: bool,
    pub legacy: bool,
    /// `◆` / `●` / `✓` / `○` of the shown state.
    pub glyph: String,
    pub session: String,
    pub machine: String,
    /// Branch, else cwd.
    pub place: String,
    /// Time in state: `12s`, `4m`, `2h`.
    pub age: String,
    /// `permission: Bash`.
    pub note: Option<String>,
    /// The agent session's chips (harness, controller, tags, human mode). // f52
    #[serde(skip_serializing_if = "Option::is_none")] // f52
    pub agent_session: Option<crate::agent_sessions::SessionRowView>, // f52
    /// GH #28: what to call it: the pane's title when it is more than the program's name (Claude's
    /// task title), else the session name, else [`Self::label`].
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// GH #28: the Mac workspace whose tabs show the agent's pane; None = no pane on the Mac.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<crate::view::WorkspaceChip>,
    /// GH #28: a live agent session whose pane no Mac workspace shows (started in the background by an
    /// app): its id; opening the row runs `agents attach <id>` (into its machine's workspace) instead of
    /// focusing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
    /// GH #28: an app-started session's chip: the controlling (else starting) app and the value of its own
    /// tag (`<app>/…`): `factory · fx-0d7.3`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_chip: Option<String>,
}

impl Default for AgentRowView {
    fn default() -> Self {
        Self {
            id: String::new(),
            key: String::new(),
            pane: nil_pane(),
            host: String::new(),
            label: String::new(),
            state: AgentState::default(),
            status: String::new(),
            detail: String::new(),
            seen: false,
            heuristic: false,
            legacy: false,
            glyph: String::new(),
            session: String::new(),
            machine: String::new(),
            place: String::new(),
            age: String::new(),
            note: None,
            agent_session: None, // f52
            title: String::new(),
            workspace: None,
            attach: None,
            app_chip: None,
        }
    }
}

/// GH #28: the footer's order, like `focus agent next`: blocked, working, done (unseen), idle.
fn foot_rank(s: AgentState) -> u8 {
    match s {
        AgentState::Blocked => 0,
        AgentState::Working => 1,
        AgentState::Done => 2,
        AgentState::Idle => 3,
    }
}

/// GH #28: a pane title that names the task (Claude's `✳ fix PR #3046064`), without its spinner / mark;
/// None when it is only the program (`codex`, `claude`) or empty.
pub fn task_title(title: &str, app: &str, label: &str) -> Option<String> {
    let t = title.trim_start_matches(|c: char| c.is_whitespace() || !(c.is_alphanumeric() || c.is_ascii_punctuation())).trim();
    let plain = |x: &str| !x.is_empty() && t.eq_ignore_ascii_case(x);
    (!t.is_empty() && !plain(app) && !plain(label)).then(|| t.to_owned())
}

/// `atlas: limited detection · update mmuxd` (`insp.agents.legacy:<host>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentLegacyView {
    pub id: String,
    pub host: String,
    pub text: String,
}

/// Agents on every host, plus "seen", alert bookkeeping and the tab filter.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsModel {
    /// By [`AgentRow::key`].
    pub rows: BTreeMap<String, AgentRow>,
    pub support: BTreeMap<HostId, Support>,
    /// The Agents tab filter.
    pub filter: AgentFilter,
    /// The app is the active app (`Intent::AppActive`).
    pub app_active: bool,
    /// `[agents.alerts]` (copied from the config by [`sync`]).
    #[serde(skip)]
    pub alerts: AlertsConfig,
    /// `agents alerts on|off|toggle` (wins over `alerts.enabled`).
    #[serde(skip)]
    pub alerts_override: Option<bool>,
    /// The focused pane and whether its window is key in the active app.
    #[serde(skip)]
    focus: Option<(PaneRef, bool)>,
    /// Latest app clock seen (ages in badges).
    #[serde(skip)]
    now: u64,
    #[serde(skip)]
    book: AlertBook,
    /// Host / session names (filled by [`sync`]) for rows created between syncs.
    #[serde(skip)]
    names: Names,
    /// Panes whose `PaneInfo.agent/status` we set (reset when their row goes).
    #[serde(skip)]
    derived: BTreeSet<PaneRef>,
    /// Seen `done` rows of disconnected hosts: key → (host, state start). The
    /// next `agent.list` of that host keeps them seen when the same done comes back.
    #[serde(skip)]
    seen_gone: BTreeMap<String, (HostId, i128)>,
    /// Agent session records per machine (f52; live from the daemons, not persisted). // f52
    #[serde(skip)] // f52
    pub sessions: crate::agent_sessions::AgentSessions, // f52
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Names {
    hosts: BTreeMap<HostId, String>,
    sessions: BTreeMap<(HostId, SessionId), String>,
}

/// §7 bookkeeping.
#[derive(Debug, Clone, PartialEq, Default)]
struct AlertBook {
    next_id: u64,
    /// The state a pane last alerted for and when it left it (flap check, `per_pane_ms`).
    left: BTreeMap<String, (AgentState, u64)>,
    /// `(pane, state)` alerted and not left since.
    alerted: BTreeMap<String, AgentState>,
    /// Screen-sourced transitions waiting for `heuristic_confirm_ms`.
    pending: BTreeMap<String, AgentState>,
    /// Burst window start and alerts sent in it.
    window: Option<(u64, u32)>,
    /// Keys over the burst within the window (one summary at window end).
    overflow: Vec<String>,
    /// Last dock badge sent.
    dock: Option<String>,
}

/// How far apart (ms) two lists' start of the same `done` may be (clock reads, rounding).
const SEEN_SKEW_MS: i128 = 2_000;

/// Burst window (§7 rule 3).
pub const BURST_WINDOW_MS: u64 = 60_000;
/// Key of the coalesced summary alert.
pub const SUMMARY_KEY: &str = "agents:summary";

fn glyph(s: AgentState) -> &'static str {
    match s {
        AgentState::Blocked => "◆",
        AgentState::Working => "●",
        AgentState::Done => "✓",
        AgentState::Idle => "○",
    }
}

fn word(s: AgentState) -> &'static str {
    match s {
        AgentState::Blocked => "needs you",
        AgentState::Working => "working",
        AgentState::Done => "done",
        AgentState::Idle => "idle",
    }
}

/// `12s`, `4m`, `2h`, `3d`.
pub fn age(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

impl AgentRow {
    /// Time in state at app clock `now` (daemon `age_ms` at arrival + app time since).
    pub fn age_at(&self, now: u64) -> u64 { now.saturating_sub(self.since_ms) + self.before_ms }

    /// When the state began, on the app clock (negative: before the app started).
    fn start(&self) -> i128 { i128::from(self.since_ms) - i128::from(self.before_ms) }

    /// The state as shown: seen `done` renders as idle (§7 rule 7).
    pub fn shown(&self) -> AgentState {
        if self.state == AgentState::Done && self.seen {
            AgentState::Idle
        } else {
            self.state
        }
    }

    /// blocked, done (unseen), working, idle.
    fn rank(&self) -> u8 {
        match self.shown() {
            AgentState::Blocked => 0,
            AgentState::Done => 1,
            AgentState::Working => 2,
            AgentState::Idle => 3,
        }
    }
}

fn badge<'a>(rows: impl Iterator<Item = &'a AgentRow>) -> Option<AgentBadge> {
    let mut b = AgentBadge::default();
    let mut any = false;
    for r in rows {
        any = true;
        match r.shown() {
            AgentState::Blocked => b.blocked += 1,
            AgentState::Working => b.working += 1,
            AgentState::Done => b.done += 1,
            AgentState::Idle => b.idle += 1,
        }
    }
    if !any {
        return None;
    }
    // top: blocked > working > done (unseen) > idle
    b.top = if b.blocked > 0 {
        AgentState::Blocked
    } else if b.working > 0 {
        AgentState::Working
    } else if b.done > 0 {
        AgentState::Done
    } else {
        AgentState::Idle
    };
    let parts: Vec<String> = [(AgentState::Blocked, b.blocked), (AgentState::Working, b.working), (AgentState::Done, b.done)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(s, n)| format!("{}{n}", glyph(s)))
        .collect();
    b.text = if parts.is_empty() { format!("○{}", b.idle) } else { parts.join(" ") };
    Some(b)
}

impl AgentsModel {
    /// Nothing known yet (skipped when the state is serialized).
    pub fn is_empty(&self) -> bool { self.rows.is_empty() && self.support.is_empty() && self.filter == AgentFilter::default() && !self.app_active && self.sessions.is_empty() } // f52: + sessions

    /// Alerts on (`alerts.enabled`, overridden by `agents alerts on|off|toggle`).
    pub fn alerts_enabled(&self) -> bool { self.alerts_override.unwrap_or(self.alerts.enabled) }

    /// `agents alerts on|off|toggle` (`None` = toggle); returns the new setting.
    pub fn set_alerts(&mut self, on: Option<bool>) -> bool {
        let v = on.unwrap_or(!self.alerts_enabled());
        self.alerts_override = Some(v);
        v
    }

    fn row_from(&self, host: HostId, a: mmux_proto::agents::AgentInfo, now: u64) -> AgentRow {
        let pane = PaneRef::new(host, a.pane);
        let session = (a.session != SessionId::default()).then_some(a.session);
        let label = if a.label.is_empty() { a.app.clone() } else { a.label };
        AgentRow {
            key: pane.to_string(),
            host: self.names.hosts.get(&host).cloned().unwrap_or_default(),
            host_id: host,
            pane,
            session,
            session_name: session.and_then(|s| self.names.sessions.get(&(host, s)).cloned()).unwrap_or_default(),
            app: a.app,
            label,
            state: a.state,
            source: a.source,
            since_ms: now.saturating_sub(a.age_ms),
            before_ms: a.age_ms.saturating_sub(now),
            cwd: a.cwd,
            branch: None,
            title: String::new(),
            detail: a.detail,
            seen: false,
            legacy: self.support.get(&host) == Some(&Support::Legacy),
            via: a.via,
        }
    }

    /// Keep what the app learned about a row (names, seen) across an update.
    fn merge_old(new: &mut AgentRow, old: &AgentRow) {
        if new.state == old.state {
            new.since_ms = old.since_ms;
            new.before_ms = old.before_ms;
            new.seen = old.seen;
        }
        for (n, o) in [(&mut new.host, &old.host), (&mut new.session_name, &old.session_name), (&mut new.title, &old.title)] {
            if n.is_empty() {
                n.clone_from(o);
            }
        }
        if new.branch.is_none() {
            new.branch.clone_from(&old.branch);
        }
    }

    /// `agent.list` from `host` replaces its rows.
    pub fn apply_list(&mut self, host: HostId, l: AgentListResult, now: u64) {
        self.now = self.now.max(now);
        let keys: Vec<String> = self.rows.values().filter(|r| r.host_id == host).map(|r| r.key.clone()).collect();
        let old: BTreeMap<String, AgentRow> = keys.into_iter().filter_map(|k| self.rows.remove_entry(&k)).collect();
        let gone_seen: BTreeMap<String, i128> = {
            let keys: Vec<String> = self.seen_gone.iter().filter(|(_, (h, _))| *h == host).map(|(k, _)| k.clone()).collect();
            keys.into_iter().filter_map(|k| self.seen_gone.remove(&k).map(|(_, s)| (k, s))).collect()
        };
        for a in l.agents {
            let mut r = self.row_from(host, a, now);
            if let Some(o) = old.get(&r.key) {
                Self::merge_old(&mut r, o);
            }
            // the done the user saw before the link dropped (ages are ms-exact; allow skew)
            if r.state == AgentState::Done && gone_seen.get(&r.key).is_some_and(|s| (r.start() - s).abs() <= SEEN_SKEW_MS) {
                r.seen = true;
            }
            self.forget_left(&r.key, r.state, now);
            self.rows.insert(r.key.clone(), r);
        }
        for k in old.keys().filter(|k| !self.rows.contains_key(*k)).cloned().collect::<Vec<_>>() {
            self.forget(&k);
        }
    }

    /// One `agent.state` from `host`; returns alerts / dock badge effects.
    pub fn apply_event(&mut self, host: HostId, e: AgentStateEvent, now: u64) -> Vec<Effect> {
        self.now = self.now.max(now);
        let mut fx = self.roll_window(now);
        let key = PaneRef::new(host, e.agent.pane).to_string();
        if e.gone {
            self.rows.remove(&key);
            self.forget(&key);
        } else {
            let mut r = self.row_from(host, e.agent, now);
            let prev = match self.rows.get(&key) {
                Some(o) => {
                    Self::merge_old(&mut r, o);
                    Some(o.state)
                }
                None => e.prev,
            };
            let state = r.state;
            let screen = r.source == AgentSource::Screen;
            self.rows.insert(key.clone(), r);
            if prev != Some(state) {
                self.forget_left(&key, state, now);
                self.book.pending.remove(&key);
                fx.extend(self.consider(&key, prev, state, screen, now));
            }
        }
        fx.extend(self.dock_fx());
        fx
    }

    pub fn set_support(&mut self, host: HostId, s: Support) {
        self.support.insert(host, s);
        for r in self.rows.values_mut().filter(|r| r.host_id == host) {
            r.legacy = s == Support::Legacy;
        }
    }

    /// The host disconnected: its rows go.
    pub fn host_gone(&mut self, host: HostId) {
        let gone: Vec<String> = self.rows.values().filter(|r| r.host_id == host).map(|r| r.key.clone()).collect();
        for r in self.rows.values().filter(|r| r.host_id == host && r.state == AgentState::Done && r.seen) {
            self.seen_gone.insert(r.key.clone(), (host, r.start()));
        }
        for k in gone {
            self.rows.remove(&k);
            self.forget(&k);
        }
        self.support.remove(&host);
        self.sessions.host_gone(host); // f52
    }

    /// The user focused `pane` (marks its `done` seen when `key_window`).
    pub fn focused(&mut self, pane: PaneRef, key_window: bool, now: u64) {
        self.now = self.now.max(now);
        self.focus = Some((pane, key_window));
        if key_window {
            if let Some(r) = self.rows.get_mut(&pane.to_string()) {
                if r.state == AgentState::Done {
                    r.seen = true;
                }
            }
        }
    }

    /// No pane has focus (no window, empty tab).
    pub fn unfocused(&mut self) { self.focus = None; }

    /// Heuristic confirm and coalesced burst summary.
    pub fn tick(&mut self, now: u64) -> Vec<Effect> {
        self.now = self.now.max(now);
        let mut fx = Vec::new();
        let confirm = self.alerts.heuristic_confirm_ms;
        let due: Vec<(String, AgentState)> = self
            .book
            .pending
            .iter()
            .filter(|(k, s)| self.rows.get(*k).is_some_and(|r| r.state == **s && r.age_at(now) >= confirm))
            .map(|(k, s)| (k.clone(), *s))
            .collect();
        self.book.pending.retain(|k, s| self.rows.get(k).is_some_and(|r| r.state == *s) && !due.iter().any(|(d, _)| d == k));
        fx.extend(self.roll_window(now));
        for (k, s) in due {
            fx.extend(self.fire(&k, s, now));
        }
        fx.extend(self.roll_window(now));
        fx.extend(self.dock_fx());
        fx
    }

    /// `r` is an agent seen through ssh from a pane (`via` = host) whose machine is
    /// connected and lists the same app itself: the same agent twice. The remote
    /// daemon's row is the one shown (it has the exact pane, cwd and hook detail);
    /// this one is hidden from the list, counts, badges and alerts. Host names
    /// compare without case and domain (`atlas` = `atlas.lan`).
    pub fn shadowed(&self, r: &AgentRow) -> bool {
        let short = |h: &str| h.split('.').next().unwrap_or(h).to_ascii_lowercase();
        let Some(via) = r.via.as_deref().map(short) else { return false };
        self.rows.values().any(|o| o.via.is_none() && o.host_id != r.host_id && o.app == r.app && short(&o.host) == via)
    }

    /// Rows that are not [`Self::shadowed`].
    fn live(&self) -> impl Iterator<Item = &AgentRow> { self.rows.values().filter(|r| !self.shadowed(r)) }

    /// Every row: blocked, done (unseen), working, idle; then longest in state; then key.
    /// THE source for herdr, ctl and the CLI.
    pub fn rows(&self) -> Vec<&AgentRow> {
        let mut v: Vec<&AgentRow> = self.live().collect();
        v.sort_by(|a, b| (a.rank(), a.start(), &a.key).cmp(&(b.rank(), b.start(), &b.key)));
        v
    }

    /// The Agents inspector tab.
    pub fn view(&self, app: &AppState, filter: AgentFilter) -> AgentsView { self.view_with(app, filter, true) }

    /// GH #28: the sidebar footer's Agents tab: the inspector tab's rows (one model, so the two agree) with
    /// every state and no tag filter, ordered like `focus agent next` (blocked, working, done unseen, idle;
    /// then as [`Self::rows`]), with footer ids (`sidebar.foot.agent:<host>/<pane>`).
    pub fn footer(&self, app: &AppState) -> Vec<AgentRowView> {
        let mut rows = self.view_with(app, AgentFilter::All, false).rows;
        rows.sort_by_key(|r| foot_rank(r.state)); // stable: the inspector's order within a state
        for r in &mut rows {
            r.id = format!("{FOOT_ROW}{}", r.key);
        }
        rows
    }

    fn view_with(&self, app: &AppState, filter: AgentFilter, tag_filter: bool) -> AgentsView {
        let now = app.now_ms.max(self.now);
        let rows = self.rows();
        let pass = |f: AgentFilter, r: &AgentRow| match f {
            AgentFilter::All => true,
            AgentFilter::Needs => r.shown() == AgentState::Blocked,
            AgentFilter::Working => r.shown() == AgentState::Working,
            AgentFilter::Done => r.shown() == AgentState::Done,
            AgentFilter::Idle => r.shown() == AgentState::Idle,
        };
        let filters = AgentFilter::ALL
            .into_iter()
            .map(|f| {
                let count = rows.iter().filter(|r| pass(f, r)).count() as u32;
                let name = match f {
                    AgentFilter::All => "All",
                    AgentFilter::Needs => "Needs you",
                    AgentFilter::Working => "Working",
                    AgentFilter::Done => "Done",
                    AgentFilter::Idle => "Idle",
                };
                AgentFilterView { id: format!("insp.agents.filter:{}", f.as_str()), filter: f, label: format!("{name} {count}"), count, active: f == filter }
            })
            .collect();
        let machines: BTreeSet<HostId> = rows.iter().map(|r| r.host_id).collect();
        let header = if rows.is_empty() {
            "Agents".to_string()
        } else {
            let m = machines.len();
            format!("Agents · {} on {m} machine{}", rows.len(), if m == 1 { "" } else { "s" })
        };
        let host = |r: &AgentRow| if r.host.is_empty() { app.host_name(r.host_id) } else { r.host.clone() };
        let out: Vec<AgentRowView> = rows
            .iter()
            .filter(|r| pass(filter, r))
            .map(|r| {
                let shown = r.shown();
                let machine = host(r);
                let info = app.panes.get(&r.pane);
                let session = if !r.session_name.is_empty() {
                    r.session_name.clone()
                } else {
                    info.and_then(|i| i.session_name.clone()).unwrap_or_default()
                };
                let place = r
                    .branch
                    .clone()
                    .or_else(|| info.and_then(|i| i.branch.clone()))
                    .or_else(|| r.cwd.clone())
                    .or_else(|| info.map(|i| i.cwd.clone()).filter(|c| !c.is_empty()))
                    .unwrap_or_default();
                let when = age(r.age_at(now));
                let title = task_title(&r.title, &r.app, &r.label).or_else(|| (!session.is_empty()).then(|| session.clone())).unwrap_or_else(|| r.label.clone());
                let detail = [session.as_str(), machine.as_str(), place.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                AgentRowView {
                    id: format!("insp.agents.row:{}", r.key),
                    key: r.key.clone(),
                    pane: r.pane,
                    host: machine.clone(),
                    label: r.label.clone(),
                    state: shown,
                    status: format!("{} · {when}", word(shown)),
                    detail,
                    seen: r.seen,
                    heuristic: r.source == AgentSource::Screen,
                    legacy: r.legacy,
                    glyph: glyph(shown).into(),
                    session,
                    machine,
                    place,
                    age: when,
                    note: r.detail.clone(),
                    agent_session: None, // f52: filled by sessions.decorate
                    title,
                    workspace: None, // GH #28: `place`
                    attach: None,
                    app_chip: None,
                }
            })
            .collect();
        let legacy = self
            .support
            .iter()
            .filter(|(_, s)| **s == Support::Legacy)
            .map(|(h, _)| {
                let n = self.names.hosts.get(h).cloned().unwrap_or_else(|| app.host_name(*h));
                AgentLegacyView { id: format!("insp.agents.legacy:{n}"), text: format!("{n}: limited detection · update mmuxd"), host: n }
            })
            .collect();
        let empty = if rows.is_empty() {
            Some(EmptyView { title: "No agents yet".into(), detail: "run claude in any pane".into(), hints: Vec::new() })
        } else if out.is_empty() {
            Some(EmptyView { title: format!("No {} agents", filter.as_str()), detail: String::new(), hints: Vec::new() })
        } else {
            None
        };
        let mut v = AgentsView { header, filter, filters, rows: out, legacy, empty, tag_filter: None }; // f52: + tag_filter
        self.sessions.decorate(&mut v, app, tag_filter, |st| match filter { // f52: session chips, session-only rows, tag filter
            AgentFilter::All => true, // f52
            AgentFilter::Needs => st == AgentState::Blocked, // f52
            AgentFilter::Working => st == AgentState::Working, // f52
            AgentFilter::Done => st == AgentState::Done, // f52
            AgentFilter::Idle => st == AgentState::Idle, // f52
        }); // f52
        // GH #28: where each agent is on the Mac (workspace chip), or the session to attach when nowhere
        let shown = app.all_panes();
        for r in &mut v.rows {
            r.workspace = app.workspace_chip(r.pane);
            if !shown.contains(&r.pane) {
                r.attach = r.agent_session.as_ref().map(|s| s.id.clone()).filter(|sid| self.sessions.find(sid).is_some_and(|(_, s)| s.live()));
            }
        }
        v
    }

    pub fn session_badge(&self, s: (HostId, SessionId)) -> Option<AgentBadge> {
        badge(self.rows.values().filter(|r| r.host_id == s.0 && r.session == Some(s.1)))
    }

    /// Pane header chip; its text is `claude · needs you · 1m`.
    pub fn pane_badge(&self, p: PaneRef) -> Option<AgentBadge> {
        let r = self.rows.get(&p.to_string())?;
        let mut b = badge(std::iter::once(r))?;
        b.text = format!("{} · {} · {}", r.app, word(r.shown()), age(r.age_at(self.now)));
        b.source = Some(r.source);
        Some(b)
    }

    /// Status item: `◆ 1 needs you · ● 3 working`; None when there are no agents.
    pub fn status(&self) -> Option<String> {
        let b = badge(self.live())?;
        let parts: Vec<String> = [(AgentState::Blocked, b.blocked), (AgentState::Working, b.working), (AgentState::Done, b.done)]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(s, n)| format!("{} {n} {}", glyph(s), word(s)))
            .collect();
        Some(if parts.is_empty() { format!("○ {} idle", b.idle) } else { parts.join(" · ") })
    }

    /// Dock badge text per `alerts.dock_badge` (`needs` | `needs+done` | `off`); None clears it.
    pub fn dock_badge(&self) -> Option<String> {
        let n = match self.alerts.dock_badge.as_str() {
            "off" => 0,
            "needs+done" => self.live().filter(|r| matches!(r.shown(), AgentState::Blocked | AgentState::Done)).count(),
            _ => self.live().filter(|r| r.state == AgentState::Blocked).count(),
        };
        (n > 0).then(|| n.to_string())
    }

    /// `Effect::DockBadge` when the badge changed since the last one sent.
    pub fn dock_fx(&mut self) -> Option<Effect> {
        let d = self.dock_badge();
        (d != self.book.dock).then(|| {
            self.book.dock.clone_from(&d);
            Effect::DockBadge { text: d }
        })
    }

    /// A notification was clicked: mark its row seen; the pane to focus
    /// (the summary focuses the most urgent row).
    pub fn alert_clicked(&mut self, key: &str) -> Option<PaneRef> {
        let key = if key == SUMMARY_KEY { self.rows().first()?.key.clone() } else { key.to_string() };
        let r = self.rows.get_mut(&key)?;
        if r.state == AgentState::Done {
            r.seen = true;
        }
        Some(r.pane)
    }

    /// `agents next`: the blocked agent after `current`, then unseen done ones (wraps).
    pub fn next_target(&self, current: Option<PaneRef>) -> Option<PaneRef> {
        let c: Vec<PaneRef> = self.rows().into_iter().filter(|r| matches!(r.shown(), AgentState::Blocked | AgentState::Done)).map(|r| r.pane).collect();
        let i = current.and_then(|p| c.iter().position(|x| *x == p));
        match i {
            Some(i) => c.get((i + 1) % c.len()).copied(),
            None => c.first().copied(),
        }
    }

    // ------------------------------------------------------------ alerts (§7)

    /// A row's state changed away from what it was alerted for.
    fn forget_left(&mut self, key: &str, state: AgentState, now: u64) {
        if let Some(s) = self.book.alerted.get(key).copied().filter(|s| *s != state) {
            self.book.alerted.remove(key);
            self.book.left.insert(key.to_string(), (s, now));
        }
    }

    fn forget(&mut self, key: &str) {
        self.book.alerted.remove(key);
        self.book.pending.remove(key);
        self.book.left.remove(key);
    }

    /// Rule 1 + the Screen hold of rule 2.
    fn consider(&mut self, key: &str, prev: Option<AgentState>, state: AgentState, screen: bool, now: u64) -> Vec<Effect> {
        if !self.alerts_enabled() || !self.alerts.on.contains(&state) {
            return Vec::new();
        }
        let transition = match state {
            AgentState::Done => prev == Some(AgentState::Working),
            s => prev != Some(s),
        };
        if !transition {
            return Vec::new();
        }
        if screen && self.alerts.heuristic_confirm_ms > 0 {
            self.book.pending.insert(key.to_string(), state);
            return Vec::new();
        }
        self.fire(key, state, now)
    }

    /// Rule 2 suppressions, rule 3 burst, rule 4 content.
    fn fire(&mut self, key: &str, state: AgentState, now: u64) -> Vec<Effect> {
        let Some(r) = self.rows.get(key) else { return Vec::new() };
        if !self.alerts_enabled() || self.shadowed(r) {
            return Vec::new();
        }
        if !self.alerts.when_focused && self.focus == Some((r.pane, true)) {
            return Vec::new();
        }
        if self.book.alerted.get(key) == Some(&state) {
            return Vec::new();
        }
        // flapping: back in the state it alerted for within per_pane_ms of leaving it is the
        // same alert (a new prompt after the user answered the last one alerts again)
        if self.book.left.get(key).is_some_and(|(s, t)| *s == state && now.saturating_sub(*t) < self.alerts.per_pane_ms) {
            self.book.alerted.insert(key.to_string(), state);
            return Vec::new();
        }
        self.book.alerted.insert(key.to_string(), state);
        self.book.left.remove(key);
        let (_, sent) = self.book.window.get_or_insert((now, 0));
        if *sent >= self.alerts.burst {
            self.book.overflow.push(key.to_string());
            return Vec::new();
        }
        *sent += 1;
        let title = match state {
            AgentState::Done => format!("{} finished", r.label),
            _ => format!("{} needs you", r.label),
        };
        let place = r.detail.clone().or_else(|| r.cwd.clone()).unwrap_or_default();
        let body = [r.session_name.as_str(), r.host.as_str(), place.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let pane = r.pane;
        vec![self.alert(key.to_string(), pane, title, body, state)]
    }

    fn alert(&mut self, key: String, pane: PaneRef, title: String, body: String, state: AgentState) -> Effect {
        self.book.next_id += 1;
        let sound = match self.alerts.sound.as_str() {
            "all" => true,
            "blocked" => state == AgentState::Blocked,
            _ => false,
        };
        Effect::AgentAlert { id: self.book.next_id, key, pane, title, body, state, sound }
    }

    /// The burst window ended: one summary for what it held back (rows still in
    /// the state they would have alerted for).
    fn roll_window(&mut self, now: u64) -> Vec<Effect> {
        let Some((start, _)) = self.book.window else { return Vec::new() };
        if now.saturating_sub(start) < BURST_WINDOW_MS {
            return Vec::new();
        }
        self.book.window = None;
        let keys = std::mem::take(&mut self.book.overflow);
        let still: Vec<&AgentRow> = keys.iter().filter_map(|k| self.rows.get(k).filter(|r| self.book.alerted.get(k) == Some(&r.state))).collect();
        let Some(first) = still.first() else { return Vec::new() };
        let n = still.len();
        let blocked = still.iter().any(|r| r.state == AgentState::Blocked);
        let all_done = still.iter().all(|r| r.state == AgentState::Done);
        let agents = if n == 1 { "agent" } else { "agents" };
        let title = if all_done {
            format!("{n} {agents} finished")
        } else if still.iter().all(|r| r.state == AgentState::Blocked) {
            format!("{n} {agents} need{} you", if n == 1 { "s" } else { "" })
        } else {
            format!("{n} {agents} need attention")
        };
        let body = still.iter().map(|r| if r.host.is_empty() { r.label.clone() } else { format!("{} · {}", r.label, r.host) }).collect::<Vec<_>>().join(", ");
        let pane = first.pane;
        let state = if blocked { AgentState::Blocked } else { AgentState::Done };
        vec![self.alert(SUMMARY_KEY.into(), pane, title, body, state)]
    }
}

/// Store glue, run at the end of every reduce / key event (`AppState::finish`):
/// alert config, names, focus/"seen", the derived `PaneInfo.agent` / `status`
/// (so `focus agent next` and the sidebar see agents live), dock badge changes.
pub fn sync(app: &mut AppState, fx: &mut Vec<Effect>) {
    let now = app.now_ms;
    let m = &mut app.agents;
    if m.alerts != app.active.config.agents.alerts {
        m.alerts = app.active.config.agents.alerts.clone();
    }
    // names
    m.names.hosts = app.hosts.iter().map(|(id, h)| (*id, h.name.clone())).collect();
    m.names.sessions = app.sessions.iter().map(|s| ((s.host_id, s.id), s.name.clone())).collect();
    // focus → seen
    let key_window = m.app_active;
    let focused = if app.windows.is_empty() { None } else { app.focused_pane() };
    match focused {
        Some(p) => app.agents.focused(p, key_window, now),
        None => app.agents.unfocused(),
    }
    derive_pane_info(app);
    fx.extend(app.agents.dock_fx());
}

/// `PaneInfo.agent` / `PaneInfo.status` from the rows (blocked → Waiting, working →
/// Running, unseen done → Done, else Idle); also fills each row's names, branch, title.
pub fn derive_pane_info(app: &mut AppState) {
    let m = &mut app.agents;
    let mut now_set = BTreeSet::new();
    for r in m.rows.values_mut() {
        if let Some(h) = m.names.hosts.get(&r.host_id) {
            if r.host != *h {
                r.host.clone_from(h);
            }
        }
        let info = app.panes.get_mut(&r.pane);
        let sname = r.session.and_then(|s| m.names.sessions.get(&(r.host_id, s)).cloned()).or_else(|| info.as_ref().and_then(|i| i.session_name.clone()));
        if let Some(n) = sname {
            if r.session_name != n {
                r.session_name = n;
            }
        }
        let Some(info) = info else { continue };
        if r.branch != info.branch {
            r.branch.clone_from(&info.branch);
        }
        if r.title != info.title {
            r.title.clone_from(&info.title);
        }
        info.agent = true;
        info.status = match r.shown() {
            AgentState::Blocked => Status::Waiting,
            AgentState::Working => Status::Running,
            AgentState::Done => Status::Done,
            AgentState::Idle => Status::Idle,
        };
        now_set.insert(r.pane);
    }
    for p in m.derived.difference(&now_set) {
        if let Some(i) = app.panes.get_mut(p) {
            i.agent = false;
            i.status = Status::Idle;
        }
    }
    m.derived = now_set;
}

#[cfg(test)]
mod tests {
    //! a01: JSON round trip of every agents wire type (the app side speaks
    //! JSON: ctl, fixtures, `agent.state` bus data). mmux-proto has no
    //! serde_json, so it lives here; msgpack is in `mmux-proto/tests/agents.rs`.
    use std::collections::BTreeMap;

    use mmux_proto::{
        agents::*,
        ids::{PaneId, SessionId},
    };
    use serde::{de::DeserializeOwned, Serialize};

    fn js<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: T) {
        let s = serde_json::to_string(&v).unwrap();
        assert_eq!(serde_json::from_str::<T>(&s).unwrap(), v, "{s}");
    }

    fn info() -> AgentInfo {
        AgentInfo {
            pane: PaneId::from_u128(7),
            address: "t7".into(),
            session: SessionId::from_u128(3),
            app: "claude".into(),
            label: "Claude Code".into(),
            state: AgentState::Blocked,
            source: AgentSource::Hook,
            at: 1_700_000_000_000,
            age_ms: 95_000,
            pid: Some(4242),
            cwd: Some("/src".into()),
            detail: Some("permission: Bash".into()),
            seq: 3,
            via: None,
        }
    }

    #[test]
    fn wire_types_round_trip_json() {
        js(info());
        js(AgentListResult { agents: vec![info()], rev: 2 });
        js(AgentStateEvent { agent: info(), prev: Some(AgentState::Working), gone: false });
        js(AgentReportParams { address: Some("t7".into()), state: Some(AgentState::Done), event: Some("Stop".into()), ..Default::default() });
        js(AgentConfigureResult { apps: vec!["claude".into()] });
        let mut programs = BTreeMap::new();
        programs.insert("my-agent".to_owned(), ProgramRule { r#match: vec!["my-agent".into()], label: Some("My Agent".into()), ..Default::default() });
        js(AgentConfigureParams { table: AgentTable { heuristics: false, programs, ..Default::default() } });
        js(AgentTiming::default());
        // the JSON names are the contract's (`match`, snake_case enums)
        let v = serde_json::to_value(ProgramRule { r#match: vec!["x".into()], ..Default::default() }).unwrap();
        assert_eq!(v["match"][0], "x");
        assert_eq!(serde_json::to_value(AgentSource::Osc).unwrap(), "osc");
        let ev: AgentStateEvent = serde_json::from_str(r#"{"agent":{"app":"codex","state":"done"},"newer":1}"#).unwrap();
        assert_eq!((ev.agent.app.as_str(), ev.agent.state, ev.prev, ev.gone), ("codex", AgentState::Done, None, false));
    }

    /// a11: an agent that has been in its state longer than the app has run shows its real age
    /// (the app clock starts at 0, so `now - age_ms` alone would clamp to the app's uptime).
    #[test]
    fn age_older_than_app_uptime_is_the_daemons() {
        use crate::agents::{age, AgentsModel};
        use mmux_proto::ids::HostId;
        let host = HostId::from_u128(9);
        let mut m = AgentsModel::default();
        // app up 2 s; the daemon says blocked for 95 s, working for 1 s
        let mut working = info();
        working.pane = PaneId::from_u128(8);
        working.state = AgentState::Working;
        working.age_ms = 1_000;
        m.apply_list(host, AgentListResult { agents: vec![info(), working], rev: 1 }, 2_000);
        let r = &m.rows[&format!("{}/{}", host, PaneId::from_u128(7))];
        assert_eq!((r.since_ms, r.age_at(2_000)), (0, 95_000));
        assert_eq!(age(r.age_at(2_000)), "1m", "not the app's 2s uptime");
        // a young one is unaffected
        let w = &m.rows[&format!("{}/{}", host, PaneId::from_u128(8))];
        assert_eq!((w.since_ms, w.before_ms, w.age_at(2_000)), (1_000, 0, 1_000));
        // it keeps ticking on the app clock, and survives a relist in the same state
        assert_eq!(r.age_at(62_000), 155_000);
        let mut again = info();
        again.age_ms = 96_000;
        m.apply_list(host, AgentListResult { agents: vec![again], rev: 2 }, 3_000);
        assert_eq!(m.rows[&format!("{}/{}", host, PaneId::from_u128(7))].age_at(3_000), 96_000);
        // rows(): the older (pre-start) state sorts first within a rank
        let mut old_idle = info();
        old_idle.pane = PaneId::from_u128(10);
        old_idle.state = AgentState::Idle;
        old_idle.age_ms = 500_000;
        let mut new_idle = info();
        new_idle.pane = PaneId::from_u128(11);
        new_idle.state = AgentState::Idle;
        new_idle.age_ms = 100_000;
        m.apply_list(host, AgentListResult { agents: vec![new_idle, old_idle], rev: 3 }, 3_000);
        let order: Vec<String> = m.rows().iter().map(|r| r.key.clone()).collect();
        assert_eq!(order, vec![format!("{}/{}", host, PaneId::from_u128(10)), format!("{}/{}", host, PaneId::from_u128(11))]);
    }
}
