//! `agent.state` on the bus (CONTRACTS §5, a15): every emitted change as a bus
//! signal, dispatched locally (hooks, plugins, `mmux listen`) as conn
//! [`crate::bus::AGENT_CONN`], and toward the Mac when a relay is attached.

use mmux_proto::agents::AgentStateEvent;

use crate::Daemon;

/// Publish one emitted change.
pub fn publish_state(d: &Daemon, ev: &AgentStateEvent) {
    // stub: a15
    let _ = (d, ev);
}
