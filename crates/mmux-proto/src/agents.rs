//! Agent tracking (CONTRACTS §3): every coding agent in every pane, its state,
//! and the table that detects it.
//!
//! - Methods: `agent.list`, `agent.report`, `agent.configure` ([`m`]).
//! - Topic: `agent.state` ([`t`]).
//! - Capability: [`crate::handshake::caps::AGENTS`].
//!
//! Like [`crate::labels`], everything here is typed but decodes as
//! `Call::Unknown` / `EventData::Unknown`, so older peers keep working: use
//! [`m`] with `Request::typed`, [`decode`] on the server, and [`t`] with
//! `Event::decode`. Every struct is `#[serde(default)]`: a newer daemon's
//! unknown fields are ignored and missing ones take their defaults.
//! [`AgentState`] is frozen: a new state needs a new cap.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use crate::labels::AgentState;
use crate::{
    ids::{PaneId, SessionId},
    methods::Empty,
};

/// Programs in one table.
pub const MAX_PROGRAMS: usize = 64;
/// Patterns per list (`match`, `argv`, `blocked`, `idle`, `working`).
pub const MAX_PATTERNS: usize = 16;
/// Bytes per pattern.
pub const MAX_PATTERN: usize = 128;
/// Bytes of [`AgentInfo::detail`].
pub const MAX_DETAIL: usize = 256;
/// `agent.report` calls per second per pane; excess → `Busy`.
pub const REPORT_RATE: u32 = 20;
/// Non-blank screen lines the screen patterns see.
pub const SCREEN_LINES: usize = 8;

/// Where an agent's state came from. State precedence: `Osc > Hook > Screen`;
/// `Process` only says the agent is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    Osc,
    Hook,
    Screen,
    #[default]
    Process,
}

impl AgentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Osc => "osc",
            Self::Hook => "hook",
            Self::Screen => "screen",
            Self::Process => "process",
        }
    }
}

/// One agent in one pane.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentInfo {
    pub pane: PaneId,
    /// `t<n>`.
    pub address: String,
    pub session: SessionId,
    /// Table key: `claude`, `codex`, …
    pub app: String,
    /// `Claude Code`.
    pub label: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// Daemon epoch ms of the last state change.
    pub at: u64,
    /// `now - at`, computed at send time (clients use it and ignore clock skew).
    pub age_ms: u64,
    pub pid: Option<u32>,
    pub cwd: Option<String>,
    /// ≤ [`MAX_DETAIL`] bytes: `permission: Bash`, `turn complete`.
    pub detail: Option<String>,
    /// Per-daemon, monotonic; bumps on every emitted change.
    pub seq: u64,
    /// The machine the agent runs on when it is not this daemon's: the pane runs
    /// `ssh` / `mosh` / `et` to it (its destination as typed: `box`, not `dev@box:22`).
    /// Absent from older daemons and for local agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// `agent.list {}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentListResult {
    pub agents: Vec<AgentInfo>,
    pub rev: u64,
}

/// Topic `agent.state`: one emitted change.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentStateEvent {
    pub agent: AgentInfo,
    pub prev: Option<AgentState>,
    /// The agent left the pane (ended, process gone, pane died).
    pub gone: bool,
}

/// `agent.report` (hooks, `mmux agents report`) → [`AgentInfo`]. From a pane
/// with no detected agent it creates one (app from params, else `"agent"`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentReportParams {
    pub pane: PaneId,
    /// `t<n>`; wins over `pane` when given.
    pub address: Option<String>,
    /// `None` + `ended`: the agent session ended.
    pub state: Option<AgentState>,
    pub ended: bool,
    pub app: Option<String>,
    /// Hook event name, kept in `detail`.
    pub event: Option<String>,
    pub detail: Option<String>,
    /// The agent's working directory, from the hook JSON (`cwd`): picks the pane
    /// when several run the app and `pane` may be stale (Codex's shared app-server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The agent's session / thread id from the hook JSON (`session_id`, Codex
    /// `notify`'s `thread-id`): reports of one session go to one pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `agent.configure` → [`AgentConfigureResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfigureParams {
    pub table: AgentTable,
}

/// The apps of the merged table, after `agent.configure`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfigureResult {
    pub apps: Vec<String>,
}

/// The detection table (`[agents]` in config.toml / daemon.toml).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTable {
    pub enabled: bool,
    /// Screen/activity heuristics (source `Screen`); false = process/OSC/hooks only.
    pub heuristics: bool,
    /// Keyed by app (`claude`, `codex`, …).
    pub programs: BTreeMap<String, ProgramRule>,
    pub timing: AgentTiming,
}

impl Default for AgentTable {
    fn default() -> Self { Self { enabled: true, heuristics: true, programs: BTreeMap::new(), timing: AgentTiming::default() } }
}

/// How to recognise one app and read its screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProgramRule {
    /// `false` removes the app when merged.
    pub enabled: bool,
    /// Program names compared to `name_of(unwrap_argv(argv))`.
    pub r#match: Vec<String>,
    /// Substrings that must all occur in the joined argv.
    pub argv: Vec<String>,
    pub label: Option<String>,
    /// Screen patterns (literal, case-sensitive; `^` / `$` anchor to line start / end;
    /// a `(?i)` prefix ignores ASCII case).
    pub blocked: Vec<String>,
    pub idle: Vec<String>,
    pub working: Vec<String>,
    /// `Some(false)`: no screen heuristic for this app (presence from the process
    /// table only; states only from OSC / hooks). For generic program names that
    /// personal scripts also use (`pi`, `omp`, `crush`). `None` = inherit (on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<bool>,
    /// `Some(false)`: don't recognise this app by its UI on the screen (the
    /// layouts mmuxd knows: Claude Code, Codex, Gemini CLI; presence behind a
    /// plain `ssh box`, "ready" = done, redraws without its working indicator).
    /// `None` = inherit (on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<bool>,
}

impl Default for ProgramRule {
    fn default() -> Self {
        Self { enabled: true, r#match: vec![], argv: vec![], label: None, blocked: vec![], idle: vec![], working: vec![], screen: None, fingerprint: None }
    }
}

impl ProgramRule {
    /// Whether the screen heuristic may set this app's state ([`ProgramRule::screen`]).
    pub fn screen_on(&self) -> bool { self.screen != Some(false) }
}

/// State machine timing, in ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTiming {
    /// A matching program must hold this long before the agent appears.
    pub appear_ms: u64,
    /// The program must be gone this long before the agent goes.
    pub gone_ms: u64,
    /// Process scan period.
    pub scan_ms: u64,
    /// Output window that counts as active.
    pub active_window_ms: u64,
    /// Quiet this long after work → read the screen tail.
    pub quiet_ms: u64,
    /// Work at least this long before an idle pattern means `done`.
    pub min_work_ms: u64,
    /// One emitted change per pane per this window (latest wins).
    pub coalesce_ms: u64,
}

impl Default for AgentTiming {
    fn default() -> Self {
        Self { appear_ms: 500, gone_ms: 1000, scan_ms: 1000, active_window_ms: 2000, quiet_ms: 4000, min_work_ms: 3000, coalesce_ms: 250 }
    }
}

/// Method markers (they decode as `Call::Unknown`; see [`decode`]).
pub mod m {
    use super::*;
    use crate::methods::Method;

    /// Every agent on this daemon.
    #[derive(Debug, Clone, Copy)]
    pub struct AgentList;
    impl Method for AgentList {
        const NAME: &'static str = "agent.list";
        type Params = Empty;
        type Result = AgentListResult;
    }

    /// A hook / `mmux agents report` tells the daemon an agent's state.
    #[derive(Debug, Clone, Copy)]
    pub struct AgentReport;
    impl Method for AgentReport {
        const NAME: &'static str = "agent.report";
        type Params = AgentReportParams;
        type Result = AgentInfo;
    }

    /// The app pushes its `[agents]` table.
    #[derive(Debug, Clone, Copy)]
    pub struct AgentConfigure;
    impl Method for AgentConfigure {
        const NAME: &'static str = "agent.configure";
        type Params = AgentConfigureParams;
        type Result = AgentConfigureResult;
    }
}

/// Every method name in this module.
pub const METHODS: &[&str] = &["agent.list", "agent.report", "agent.configure"];

/// Topic markers (they decode as `EventData::Unknown`; use `Event::decode::<t::X>`).
pub mod t {
    use super::*;
    use crate::events::Topic;

    /// An agent appeared, changed state, or went.
    #[derive(Debug, Clone, Copy)]
    pub struct AgentStateChanged;
    impl Topic for AgentStateChanged {
        const NAME: &'static str = "agent.state";
        type Data = AgentStateEvent;
    }
}

/// Every topic name in this module.
pub const TOPICS: &[&str] = &["agent.state"];

/// A decoded agent request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCall {
    List,
    Report(AgentReportParams),
    Configure(AgentConfigureParams),
}

/// `None` = not an agent method; `Some(Err)` = agent method with bad params.
pub fn decode(call: &crate::methods::Call) -> Option<Result<AgentCall, crate::error::ProtoError>> {
    use crate::methods::raw;
    if let Some(r) = raw::decode::<m::AgentList>(call) {
        return Some(r.map(|_| AgentCall::List));
    }
    if let Some(r) = raw::decode::<m::AgentReport>(call) {
        return Some(r.map(AgentCall::Report));
    }
    raw::decode::<m::AgentConfigure>(call).map(|r| r.map(AgentCall::Configure))
}
