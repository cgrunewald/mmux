//! The pure agent state machine (CONTRACTS §4, a03): presence, source
//! precedence (`Osc > Hook > Screen`), debounce and coalescing. No clock and no
//! I/O: every input carries `now_ms`.
//!
//! This is the a01 pass-through: `Osc` / `Report` set the state immediately
//! (creating the agent), an ended report removes it, everything else is
//! ignored and nothing is timed.

use std::collections::BTreeMap;

use mmux_proto::{
    agents::{AgentSource, AgentState, AgentTable},
    ids::PaneId,
};

/// One observation about a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obs {
    /// The pane's foreground program: its table app (`None` = no match) and pid.
    Process { app: Option<String>, pid: Option<u32> },
    /// OSC 7501 from the pane's output.
    Osc { state: AgentState, app: Option<String> },
    /// `agent.report` (hooks, `mmux agents report`).
    Report { state: Option<AgentState>, ended: bool, app: Option<String>, detail: Option<String> },
    /// Output activity and the last non-blank screen lines.
    Screen { output_bytes: u64, last_output_ms: u64, last_input_ms: u64, tail: Vec<String> },
    /// The user typed into the pane.
    Input,
}

/// An agent the engine tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub app: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// `now_ms` of the last state change.
    pub at: u64,
    pub pid: Option<u32>,
    pub detail: Option<String>,
}

/// One change to emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub pane: PaneId,
    /// The agent after the change (before it, when `gone`).
    pub agent: Agent,
    pub prev: Option<AgentState>,
    pub gone: bool,
}

/// The state machine for every pane of one daemon.
#[derive(Debug, Default)]
pub struct Engine {
    table: AgentTable,
    agents: BTreeMap<PaneId, Agent>,
}

impl Engine {
    pub fn new(table: AgentTable) -> Self { Self { table, agents: BTreeMap::new() } }

    pub fn table(&self) -> &AgentTable { &self.table }

    /// A new merged table (`agent.configure`, daemon.toml).
    pub fn set_table(&mut self, table: AgentTable) { self.table = table; }

    pub fn get(&self, pane: PaneId) -> Option<&Agent> { self.agents.get(&pane) }

    /// Every agent, by pane.
    pub fn agents(&self) -> impl Iterator<Item = (PaneId, &Agent)> { self.agents.iter().map(|(p, a)| (*p, a)) }

    /// Feed one observation.
    pub fn observe(&mut self, pane: PaneId, obs: Obs, now_ms: u64) -> Option<Change> {
        // stub: a03 (precedence, presence from Process, Screen heuristics, Input done→idle)
        match obs {
            Obs::Osc { state, app } => Some(self.set(pane, state, AgentSource::Osc, app, None, now_ms)),
            Obs::Report { ended: true, .. } => self.remove(pane),
            Obs::Report { state: Some(state), app, detail, .. } => Some(self.set(pane, state, AgentSource::Hook, app, detail, now_ms)),
            Obs::Report { .. } | Obs::Process { .. } | Obs::Screen { .. } | Obs::Input => None,
        }
    }

    /// Timers: appear/gone debounce, quiet → screen tail, coalesced emission.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Change> {
        // stub: a03
        let _ = now_ms;
        Vec::new()
    }

    /// The pane is gone: its agent goes too.
    pub fn remove(&mut self, pane: PaneId) -> Option<Change> {
        let agent = self.agents.remove(&pane)?;
        Some(Change { pane, prev: Some(agent.state), agent, gone: true })
    }

    fn set(&mut self, pane: PaneId, state: AgentState, source: AgentSource, app: Option<String>, detail: Option<String>, now_ms: u64) -> Change {
        let prev = self.agents.get(&pane).map(|a| a.state);
        let a = self.agents.entry(pane).or_insert_with(|| Agent {
            app: app.clone().unwrap_or_else(|| "agent".to_owned()),
            state,
            source,
            at: now_ms,
            pid: None,
            detail: None,
        });
        if let Some(app) = app {
            a.app = app;
        }
        a.state = state;
        a.source = source;
        a.at = now_ms;
        a.detail = detail;
        Change { pane, agent: a.clone(), prev, gone: false }
    }
}
