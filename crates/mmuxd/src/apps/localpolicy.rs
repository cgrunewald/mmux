//! The signed talk rules on local delivery (harness/apps/CONTRACTS.md §6.7,
//! §9.3, §9.5, §13; bead f44).
//!
//! An app message the bus delivers on this node never meets a hub: one sent
//! to this node's own name, or a role request this node serves itself (f17).
//! The hub's policy step is reproduced here from the same verified docs and
//! the same evaluation ([`mmux_fleet::FleetPolicy::allows`],
//! [`mmux_fleet::placement::resolve_checked`]) the relay uses
//! (`mmux_relay::fleet::{resolve_role, check}`), so a local denial carries
//! the reason and hint a relay would give for the same message.
//!
//! ```text
//!  Apps::bind / Apps::on_docs_changed ─► install(bus, fleetdocs)
//!     verified Policy + Placement + Roster ─► one Signed snapshot
//!     ─► Bus::set_placement (fence, pv, which role requests stay local)
//!     ─► Bus::set_local_policy (talk check on local paths)
//!  Bus::publish (app message, local path) ─► Signed::check, in the hub's order (§6.7):
//!     role target ─► resolve_checked: fenced → Busy placement_frozen · none → NotFound no_instance
//!     policy      ─► no Policy doc → PermissionDenied denied (fail closed)
//!                 ─► FleetPolicy::allows(app, from = this node, to = this node, topic)
//!                    deny → PermissionDenied, data {reason, hint}
//! ```
//!
//! Non-app messages (`msg.app` empty: plugins, hooks, agents, v1 topics)
//! never reach [`LocalPolicy::check`] (the bus skips it), so they behave as
//! before. The daemon holds no `relay.toml`, so only the signed policy can
//! allow an app message here (the relay allows if either does).

use std::sync::{Arc, Weak};

use mmux_fleet::{placement, FleetPolicy, MsgCtx, Placement, Roster};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, parse_role_target, reason},
    relay::BusMsg,
    value::Value,
};

use crate::{
    apps::fleetdocs::FleetDocs,
    bus::{Bus, LocalPolicy, RolePlacement},
};

/// The verified docs one install saw, as the bus consults them.
pub struct Signed {
    /// This node's name comes from the bus (relay attach / enroll can set it later).
    bus: Weak<Bus>,
    policy: Option<(u64, FleetPolicy)>,
    placement: Option<(u64, Placement)>,
    roster: Roster,
}

impl Signed {
    pub fn new(bus: &Arc<Bus>, policy: Option<(u64, FleetPolicy)>, placement: Option<(u64, Placement)>, roster: Option<(u64, Roster)>) -> Signed {
        Signed { bus: Arc::downgrade(bus), policy, placement, roster: roster.map(|(_, r)| r).unwrap_or_default() }
    }

    /// The Policy version held (0 = none: every app message is refused).
    pub fn policy_version(&self) -> u64 { self.policy.as_ref().map_or(0, |(v, _)| *v) }

    fn node(&self) -> String { self.bus.upgrade().map(|b| b.node()).unwrap_or_default() }
}

/// Install the newest verified Policy + Placement (+ Roster for `mac` ends) on
/// `bus`. Called at bind and after every accepted doc change; a missing
/// Policy doc installs the fail-closed check, never the allow-all default.
pub fn install(bus: &Arc<Bus>, docs: &FleetDocs) {
    let s = Arc::new(Signed::new(bus, docs.policy(), docs.placement(), docs.roster()));
    tracing::debug!(policy = s.policy_version(), placement = s.version(), "local policy installed");
    bus.set_placement(s.clone());
    bus.set_local_policy(s);
}

impl RolePlacement for Signed {
    fn version(&self) -> u64 { self.placement.as_ref().map_or(0, |(v, _)| *v) }

    /// Placed here per the newest placement, committed or not: a fenced role
    /// stays local so [`Signed::check`] answers `placement_frozen` (as a hub
    /// would) instead of the request leaving for a hub that routes nothing.
    fn hosts(&self, app: &str, role: &str) -> Option<bool> {
        let (_, p) = self.placement.as_ref()?;
        let node = self.node();
        if node.is_empty() {
            return None;
        }
        Some(p.apps.get(app).and_then(|a| a.roles.get(role)).is_some_and(|rp| rp.nodes.iter().any(|n| *n == node)))
    }
}

impl LocalPolicy for Signed {
    /// `msg` is an app message delivered on this node (`from` = this node,
    /// and so is the resolved target).
    fn check(&self, msg: &BusMsg) -> Result<(), RpcError> {
        let empty = Placement::default();
        let placed = self.placement.as_ref().map_or(&empty, |(_, p)| p);
        // 1. role resolution (the hub's resolve_role)
        if let Some(target) = msg.to.as_deref().filter(|t| t.starts_with(mmux_proto::fleet::ROLE_PREFIX)) {
            let resolved = match parse_role_target(target) {
                Some((app, role)) if self.placement.is_some() => placement::resolve_checked(placed, app, role, &msg.from).map(|_| ()),
                _ => Err(reason::NO_INSTANCE),
            };
            if let Err(r) = resolved {
                let code = if r == reason::NO_INSTANCE { ErrorCode::NotFound } else { ErrorCode::Busy };
                return Err(fleet_error(code, r, format!("{r}: no instance of {target} to deliver to")));
            }
        }
        // 2. policy (the hub's check, with no relay.toml to fall back on)
        let (from, to) = (msg.from.as_str(), msg.from.as_str());
        let Some((_, policy)) = &self.policy else {
            let hint = format!("app {} message, but this node holds no fleet policy (mmux fleet push)", msg.app);
            return Err(denied(msg, to, reason::DENIED, &hint));
        };
        let ctx = MsgCtx { app: msg.app.clone(), from: from.to_owned(), to: to.to_owned(), topic: msg.topic.clone() };
        let d = policy.allows(&ctx, placed, &self.roster);
        if d.allow {
            return Ok(());
        }
        let r = if d.reason.is_empty() { reason::DENIED } else { d.reason.as_str() };
        // the relay's fallback hint when the decision carries none
        let hint = d.hint.unwrap_or_else(|| format!("mmux relay allow '{from} -> {to} topic:{}'", msg.topic));
        Err(denied(msg, to, r, &hint))
    }
}

/// `PermissionDenied` with `data = {reason, hint}` (the relay's shape).
fn denied(msg: &BusMsg, to: &str, r: &str, hint: &str) -> RpcError {
    tracing::debug!(id = %msg.id, app = %msg.app, from = %msg.from, %to, topic = %msg.topic, reason = r, "local policy denied");
    RpcError {
        code: ErrorCode::PermissionDenied,
        message: format!("local policy denies {} -> {to} topic:{} ({r}); {hint}", msg.from, msg.topic),
        data: Some(Value::Map(vec![(Value::from("reason"), Value::from(r)), (Value::from("hint"), Value::from(hint))])),
    }
}
