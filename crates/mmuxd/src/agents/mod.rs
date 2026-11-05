//! Agent tracking in the daemon (CONTRACTS §3–§5): every coding agent in
//! this daemon's panes, from four sources, as `agent.list` / `agent.report` /
//! `agent.configure` and the `agent.state` event + bus signal.
//!
//! ```text
//! OSC 7501 ─▶ labels::on_agent_status ─▶ agents_on_osc ─┐
//! agent.report (hooks, CLI) ───────────────────────────┤
//! procscan (every scan_ms) ─▶ Obs::Process ─────────────┼─▶ Engine ─▶ Change ─▶ agent.state event
//! PaneNote::AgentScreen ─▶ agents_on_screen ────────────┤                    └▶ bus::publish_state
//! pane input ─▶ agents_on_input ────────────────────────┘
//! 250 ms task ─▶ agents_tick ─▶ Engine::tick
//! ```
//!
//! Layout: [`engine`] (a03), [`procscan`] (a04), [`screen`] (a06), [`bus`] (a15);
//! this file is the registry and glue (a02).

pub mod bus;
pub mod engine;
pub mod procscan;
pub mod screen;

use std::sync::{atomic::AtomicU64, Mutex};

use mmux_proto::{
    agents::{self, AgentCall, AgentConfigureResult, AgentListResult, AgentState, AgentTable},
    error::{ErrorCode, RpcError},
    ids::PaneId,
    methods::Call,
    value::Value,
};

use crate::{
    daemon::{ok, rpc},
    Daemon,
};

/// The daemon's agent registry.
#[derive(Debug, Default)]
pub struct Agents {
    pub engine: Mutex<engine::Engine>,
    /// Per-daemon, monotonic: bumps on every emitted change ([`agents::AgentInfo::seq`]).
    pub seq: AtomicU64,
    /// `daemon.toml [agents]`: overrides the table the app pushes (key by key).
    pub local: Option<AgentTable>,
}

impl Agents {
    /// `local` = `daemon.toml [agents]`.
    pub fn new(local: Option<AgentTable>) -> Self {
        // stub: a02 (built-in table merged with `local`)
        Self { engine: Mutex::new(engine::Engine::new(local.clone().unwrap_or_default())), seq: AtomicU64::new(0), local }
    }
}

impl Daemon {
    /// `agent.*` requests; `None` = not an agent method.
    pub(crate) fn agent_call(&self, call: &Call) -> Option<Result<Value, RpcError>> {
        let c = match agents::decode(call)? {
            Ok(c) => c,
            Err(e) => return Some(Err(e.to_rpc())),
        };
        // stub: a02
        Some(match c {
            AgentCall::List => ok(&AgentListResult::default()),
            AgentCall::Configure(p) => ok(&AgentConfigureResult { apps: p.table.programs.keys().cloned().collect() }),
            AgentCall::Report(_) => Err(rpc(ErrorCode::UnknownMethod, "agent.report is not implemented by this mmuxd yet")),
        })
    }

    /// OSC 7501 from pane `id` (called by `labels::on_agent_status`).
    pub fn agents_on_osc(&self, id: PaneId, state: AgentState, app: Option<String>) {
        // stub: a02
        let _ = (id, state, app);
    }

    /// Output activity + screen tail of pane `pane` (`PaneNote::AgentScreen`).
    pub fn agents_on_screen(&self, pane: PaneId, active: bool, last_output_ms: u64, last_input_ms: u64, tail: Vec<String>) {
        // stub: a02 (feeds Obs::Screen; a06 sends the note)
        let _ = (pane, active, last_output_ms, last_input_ms, tail);
    }

    /// The user typed into pane `id` (`done` → `idle`).
    pub fn agents_on_input(&self, id: PaneId) {
        // stub: a02
        let _ = id;
    }

    /// Every 250 ms: process scan when due, engine timers, emit changes.
    pub fn agents_tick(&self, now_ms: u64) {
        // stub: a02
        let _ = now_ms;
    }
}
