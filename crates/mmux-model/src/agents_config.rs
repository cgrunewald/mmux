//! `[agents]` in config.toml (CONTRACTS §4 "Config"): the detection table the
//! app pushes to every daemon (`agent.configure`) and the alert policy the
//! model applies (§7). Diagnostics like the rest of config.toml (line/col;
//! unknown key = warning).
//!
//! ```toml
//! [agents]
//! enabled = true
//! heuristics = true
//! [agents.alerts]
//! on = ["blocked", "done"]
//! [agents.timing]
//! quiet_ms = 4000
//! [agents.programs.my-agent]
//! match = ["my-agent"]
//! ```

use mmux_proto::agents::{AgentState, AgentTable};
use serde::{Deserialize, Serialize};
use toml_edit::Item;

use crate::config::{Diagnostic, SourceMap};

/// `[agents]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsConfig {
    /// `enabled`, `heuristics`, `[agents.timing]`, `[agents.programs.*]`.
    pub table: AgentTable,
    pub alerts: AlertsConfig,
}

/// `[agents.alerts]` (§7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub enabled: bool,
    /// Transitions that alert.
    pub on: Vec<AgentState>,
    /// `none` | `blocked` | `all`.
    pub sound: String,
    /// `needs` | `needs+done` | `off`.
    pub dock_badge: String,
    pub per_pane_ms: u64,
    /// Alerts per minute; the rest coalesce into one summary.
    pub burst: u32,
    pub when_focused: bool,
    /// Screen-sourced states alert only after holding this long.
    pub heuristic_confirm_ms: u64,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            on: vec![AgentState::Blocked, AgentState::Done],
            sound: "blocked".into(),
            dock_badge: "needs".into(),
            per_pane_ms: 30_000,
            burst: 3,
            when_focused: false,
            heuristic_confirm_ms: 5_000,
        }
    }
}

/// Parse the `[agents]` item of config.toml (`sm` locates diagnostics).
pub fn parse(item: &Item, sm: &SourceMap) -> (AgentsConfig, Vec<Diagnostic>) {
    // stub: a07
    let _ = (item, sm);
    (AgentsConfig::default(), Vec::new())
}
