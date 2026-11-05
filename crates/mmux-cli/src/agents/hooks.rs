//! `mmux agents hooks install|uninstall|status claude|codex` and the hook
//! event → agent state map (harness/agents/CONTRACTS.md §0, a14). Formats
//! from the agents' public docs only.

use mmux_proto::agents::AgentReportParams;
use serde_json::Value;

/// `args` start after `hooks`. Exit code.
pub fn run(args: &[String]) -> i32 {
    // stub: a14
    let _ = args;
    eprintln!("mmux agents hooks: not implemented yet");
    2
}

/// One hook payload from `app` (`claude`, `codex`) → the report to send, or
/// None for events that don't change state.
#[allow(dead_code)] // stub: a14 calls it
pub fn map_event(app: &str, payload: &Value) -> Option<AgentReportParams> {
    // stub: a14
    let _ = (app, payload);
    None
}
