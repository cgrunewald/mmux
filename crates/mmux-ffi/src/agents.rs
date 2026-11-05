//! Agents on the app side (CONTRACTS §3 "Versioning", §6, a09): the per-host
//! feed, the legacy path for old daemons, `ctl agents`, and fixture agents.
//!
//! ```text
//! host connected ─▶ on_connect: caps has `agents`?
//!     yes ─▶ agent.configure (table from config.toml) ─▶ agent.list ─▶ Intent::AgentsList; subscribe agent.*
//!     no  ─▶ legacy: pane.label.list agent_status + pane.program (agents_match) ─▶ Intent::AgentsSupport{Legacy}
//! daemon event ─▶ on_event: agent.state ─▶ Intent::AgentEvent
//! Effect::AgentAlert ─▶ Out::AgentAlert(json) + ctl event {"type":"agent_alert",…}
//! Effect::DockBadge ─▶ Out::DockBadge
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;

use mmux_model::layout::PaneRef;
use mmux_proto::events::EventData;
use serde_json::{json, Value};

use crate::core::{HostHandle, Inner};

/// `h` just connected (after the standard subscribe).
pub fn on_connect(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    // stub: a09
    let _ = (i, h);
}

/// One daemon event the generic handler didn't take (`agent.state` arrives
/// as `EventData::Unknown`).
pub fn on_event(i: &Arc<Inner>, h: &HostHandle, d: &EventData) {
    // stub: a09
    let _ = (i, h, d);
}

/// `ctl agents [--json]`: `{agents: [rows], badge, status, alerts: [last 20]}`.
pub fn ctl_agents(i: &Arc<Inner>, a: &Value) -> Value {
    // stub: a09
    let _ = (i, a);
    json!({"agents": [], "badge": null, "status": null, "alerts": []})
}

/// Fixture mode: the fixture's `agents` part (CONTRACTS §6 schema) fed
/// through the same intents; `panes` = fixture pane key → pane.
pub fn load_fixture(i: &Arc<Inner>, agents: Option<&Value>, panes: &BTreeMap<String, PaneRef>) {
    // stub: a09
    let _ = (i, agents, panes);
}
