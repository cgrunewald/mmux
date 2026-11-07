//! Fleet docs in the router (CONTRACTS §6.2, §6.3, §6.7, §9.3; f01b stubs →
//! f20 → f23): role resolution, signature checks and the fleet policy.
//!
//! ```text
//!  Relay::set_fleet(FleetDocs) ─► FleetState (newest docs)        exposes::sync
//!  route_msg: to = role:<app>/<role> ─► resolve_target ─► nodes (placement order)
//!             every target ─► check (relay.toml policy today; + signed FleetPolicy: f20)
//! ```
//!
//! f01b: `resolve_target` is **minimal real** (f01 `placement::resolve`);
//! `check` allows exactly what the existing relay.toml policy allows.

use mmux_fleet::{placement, FleetPolicy, NetworkConfig, Placement, Roster};
use mmux_proto::{fleet::parse_role_target, relay::BusMsg};

/// The fleet docs a relay holds, each `(version, doc)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FleetDocs {
    /// Pinned fleet public key (base64), for verifying docs and rosters.
    pub fleet_pub: String,
    pub roster: Option<(u64, Roster)>,
    pub policy: Option<(u64, FleetPolicy)>,
    pub placement: Option<(u64, Placement)>,
    pub network: Option<(u64, NetworkConfig)>,
}

/// What the router consults per message.
#[derive(Debug, Clone, Default)]
pub struct FleetState {
    pub docs: FleetDocs,
}

impl FleetState {
    pub fn new(docs: FleetDocs) -> FleetState {
        // stub: f20 (verify each doc, keep the newer of old/new per kind)
        FleetState { docs }
    }

    /// The placement in force.
    pub fn placement(&self) -> Option<&Placement> { self.docs.placement.as_ref().map(|(_, p)| p) }

    /// Version of each held doc: `(roster, policy, placement, network)`, 0 = none.
    pub fn versions(&self) -> (u64, u64, u64, u64) {
        let v = |o: Option<u64>| o.unwrap_or(0);
        let d = &self.docs;
        (v(d.roster.as_ref().map(|r| r.0)), v(d.policy.as_ref().map(|r| r.0)), v(d.placement.as_ref().map(|r| r.0)), v(d.network.as_ref().map(|r| r.0)))
    }
}

/// The nodes a `role:<app>/<role>` target resolves to, in placement order
/// with `msg.from` first if it hosts one (CONTRACTS §6.2.1). Empty: not a
/// role target, no placement, unknown role, or fenced (uncommitted).
pub fn resolve_target(state: &FleetState, msg: &BusMsg) -> Vec<String> {
    let Some((app, role)) = msg.to.as_deref().and_then(parse_role_target) else { return Vec::new() };
    let Some(p) = state.placement() else { return Vec::new() };
    // stub: f20 (failover = "app" holders, pv / stale_placement, placement_frozen)
    placement::resolve(p, app, role, &msg.from)
}

/// Why a message was refused.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Deny {
    /// §13 reason (`denied`, `app_scope`, `unsigned`, …).
    pub reason: String,
    /// The `mmux relay allow …` line or `[talk]` line that would allow it.
    pub hint: Option<String>,
}

/// May `msg` go from `from` to the resolved node `to`? `relay_allows` is the
/// relay.toml policy's answer (with its negative control applied).
pub fn check(state: &FleetState, msg: &BusMsg, from: &str, to: &str, relay_allows: bool) -> Result<(), Deny> {
    // stub: f20 (signature per arrival link kind, signed FleetPolicy rules, app-scoped and built-in rules)
    let _ = (state, msg, from, to);
    if relay_allows {
        Ok(())
    } else {
        Err(Deny { reason: mmux_proto::fleet::reason::DENIED.into(), hint: None })
    }
}
