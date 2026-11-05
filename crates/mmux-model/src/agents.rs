//! Agents on every connected machine, aggregated on the Mac (CONTRACTS §6–§8):
//! rows per pane, badges (sidebar session, pane header, status item, dock),
//! the Agents inspector tab, "seen", and the alert policy.
//!
//! ```text
//!  mmux-ffi ── Intent::AgentsList{host_id, list} ──► AgentsModel::apply_list
//!           ── Intent::AgentEvent{host_id, ev} ───► AgentsModel::apply_event ─► Effect::AgentAlert / DockBadge
//!           ── Intent::AgentsSupport{..} ─────────► AgentsModel::set_support   (Full | Legacy | None)
//!  store ─► InspectorContentView::Agents(AgentsModel::view(..))   (tab kind "agents", uri "agents:")
//!        ─► SessionRow.agents / PaneHeader.agent / StatusView.agents
//!  rows() is THE source for herdr's agent API, `ctl agents` and `mmux agents ls`.
//! ```
//!
//! Two clocks: daemons send `age_ms` (their clock, skew-free); rows keep
//! `since_ms` on the app clock (store `now_ms`, `Intent::Tick`).

use std::collections::BTreeMap;

use mmux_proto::{
    agents::{AgentListResult, AgentSource, AgentState, AgentStateEvent},
    ids::{HostId, PaneId, SessionId},
};
use serde::{Deserialize, Serialize};

use crate::{layout::PaneRef, store::AppState, store::Effect, view::EmptyView};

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
    /// App clock (ms) when the state began.
    pub since_ms: u64,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub title: String,
    pub detail: Option<String>,
    /// The user focused the pane since it went `done` (seen `done` renders as idle).
    pub seen: bool,
    /// From a legacy daemon (limited detection).
    pub legacy: bool,
}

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
            cwd: None,
            branch: None,
            title: String::new(),
            detail: None,
            seen: false,
            legacy: false,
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
    /// The state that wins: blocked > done (unseen) > working > idle.
    pub top: AgentState,
    /// `◆1 ●2`.
    pub text: String,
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
    /// `Agents · 1 needs you · 3 working`
    pub header: String,
    pub filter: AgentFilter,
    pub filters: Vec<AgentFilterView>,
    pub rows: Vec<AgentRowView>,
    /// One banner per legacy host.
    pub legacy: Vec<AgentLegacyView>,
    /// No agents (id `insp.agents.empty`).
    pub empty: Option<EmptyView>,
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
        }
    }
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
}

impl AgentsModel {
    /// Nothing known yet (skipped when the state is serialized).
    pub fn is_empty(&self) -> bool { *self == Self::default() }

    /// `agent.list` from `host` replaces its rows.
    pub fn apply_list(&mut self, host: HostId, l: AgentListResult, now: u64) {
        // stub: a08
        let _ = (host, l, now);
    }

    /// One `agent.state` from `host`; returns alerts / dock badge effects.
    pub fn apply_event(&mut self, host: HostId, e: AgentStateEvent, now: u64) -> Vec<Effect> {
        // stub: a08
        let _ = (host, e, now);
        Vec::new()
    }

    pub fn set_support(&mut self, host: HostId, s: Support) {
        // stub: a08
        let _ = (host, s);
    }

    /// The host disconnected: its rows go.
    pub fn host_gone(&mut self, host: HostId) {
        // stub: a08
        let _ = host;
    }

    /// The user focused `pane` (marks its `done` seen when `key_window`).
    pub fn focused(&mut self, pane: PaneRef, key_window: bool, now: u64) {
        // stub: a08
        let _ = (pane, key_window, now);
    }

    /// Heuristic confirm and coalesced burst summary.
    pub fn tick(&mut self, now: u64) -> Vec<Effect> {
        // stub: a08
        let _ = now;
        Vec::new()
    }

    /// Every row, by key. THE source for herdr, ctl and the CLI.
    pub fn rows(&self) -> Vec<&AgentRow> { self.rows.values().collect() }

    /// The Agents inspector tab.
    pub fn view(&self, app: &AppState, filter: AgentFilter) -> AgentsView {
        // stub: a08 (rows, counts, legacy banners)
        let _ = app;
        let filters = AgentFilter::ALL
            .into_iter()
            .map(|f| AgentFilterView { id: format!("insp.agents.filter:{}", f.as_str()), filter: f, label: f.as_str().into(), count: 0, active: f == filter })
            .collect();
        AgentsView {
            header: "Agents".into(),
            filter,
            filters,
            rows: Vec::new(),
            legacy: Vec::new(),
            empty: Some(EmptyView { title: "No agents".into(), detail: String::new(), hints: Vec::new() }),
        }
    }

    pub fn session_badge(&self, s: (HostId, SessionId)) -> Option<AgentBadge> {
        // stub: a08
        let _ = s;
        None
    }

    pub fn pane_badge(&self, p: PaneRef) -> Option<AgentBadge> {
        // stub: a08
        let _ = p;
        None
    }

    /// Status item: `◆ 1 needs you · ● 3 working`; None when there are no agents.
    pub fn status(&self) -> Option<String> {
        // stub: a08
        None
    }

    /// Dock badge text; None clears it.
    pub fn dock_badge(&self) -> Option<String> {
        // stub: a08
        None
    }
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
}
