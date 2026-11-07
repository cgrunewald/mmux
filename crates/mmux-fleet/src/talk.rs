//! `[talk]` → app-scoped fleet rules, built-ins, and the fleet policy check
//! (CONTRACTS §6.7, §9.3; bead f07).

use crate::types::{AppManifest, Decision, FleetPolicy, FleetRule, MsgCtx, Placement, Roster};

/// Compile an app's `[talk]` table (§9.3.2).
pub fn compile_talk(m: &AppManifest) -> Vec<FleetRule> {
    // stub: f07
    let _ = m;
    Vec::new()
}

/// The always-on rules (§9.3.3). `agents = false` drops only the agents rule
/// (the existing `builtin = { agents = false }` opt-out).
pub fn builtin_rules(agents: bool) -> Vec<FleetRule> {
    // stub: f07
    let _ = agents;
    Vec::new()
}

impl FleetPolicy {
    /// Check one message (role ends via `placement`, `mac` = the roster's control nodes).
    pub fn allows(&self, ctx: &MsgCtx, placement: &Placement, roster: &Roster) -> Decision {
        // stub: f07 (denies until then)
        let _ = (placement, roster);
        Decision { allow: false, rule: None, reason: mmux_proto::fleet::reason::DENIED.into(), hint: Some(format!("fleet policy not implemented (f07): {} -> {} {}", ctx.from, ctx.to, ctx.topic)) }
    }
}
