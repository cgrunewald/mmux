//! Fleet docs in the router (CONTRACTS §6.2, §6.3, §6.7, §9.3, §9.6; bead
//! f20, gateway paths f23): role resolution, signature checks and the fleet
//! policy, as pure functions over the docs a relay holds.
//!
//! ```text
//!  Relay::set_fleet(FleetDocs) ─► FleetState::merged (per kind: older versions ignored)
//!  route_msg, per message (order of §6.7):
//!    loop / hops / expiry                          (router.rs)
//!    verify_arrival(msg, arrival node, link kind)  ─► the `from` the relay believes
//!       relay-mac + unsigned  → from := arrival (today's rule)
//!       ws / driver + unsigned → unsigned
//!       signed → verify_msg against from's roster key (not_in_roster / bad_signature),
//!                and from == arrival unless arrival is a gateway onto from's fabric
//!    resolve_role(msg) ─► nodes (placement order) | no_instance | placement_frozen
//!    check(msg, from, to, relay.toml allows) ─► relay.toml OR signed FleetPolicy
//! ```
//!
//! A relay without docs routes only legacy traffic: unsigned relay-mac
//! messages that are not app messages (an app message needs a policy doc).

use mmux_fleet::{msgsig, placement, FleetPolicy, MsgCtx, NetworkConfig, Placement, Roster, Topology};
use mmux_proto::{
    fleet::{parse_role_target, reason},
    relay::BusMsg,
};
use serde::{Deserialize, Serialize};

use crate::nodes::LinkKind;

/// The fleet docs a relay holds, each `(version, doc)`. The caller verified
/// them (fleet key, rollback) before handing them over (`DocStore::accept`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FleetDocs {
    /// Pinned fleet public key (base64), for verifying docs and rosters.
    pub fleet_pub: String,
    pub roster: Option<(u64, Roster)>,
    pub policy: Option<(u64, FleetPolicy)>,
    pub placement: Option<(u64, Placement)>,
    pub network: Option<(u64, NetworkConfig)>,
}

/// `Relay::fleet_versions()`: the version of each held doc, 0 = none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetVersions {
    pub roster: u64,
    pub policy: u64,
    pub placement: u64,
    pub network: u64,
}

/// What the router consults per message.
#[derive(Debug, Clone, Default)]
pub struct FleetState {
    pub docs: FleetDocs,
    /// Built from network + roster (gateway checks); `None` without both.
    topology: Option<Topology>,
}

/// Keep `new` only when it is at least as new as `held` (equal versions:
/// the caller's DocStore already refused a different body at the same version).
fn newer<T: Clone>(held: &Option<(u64, T)>, new: Option<(u64, T)>) -> (Option<(u64, T)>, bool) {
    match (held, new) {
        (Some(h), Some(n)) if n.0 < h.0 => (Some(h.clone()), true),
        (_, Some(n)) => (Some(n), false),
        (h, None) => (h.clone(), false),
    }
}

impl FleetState {
    pub fn new(docs: FleetDocs) -> FleetState {
        let topology = match (&docs.network, &docs.roster) {
            (Some((_, net)), Some((_, roster))) => Some(Topology::build(net, roster)),
            _ => None,
        };
        FleetState { docs, topology }
    }

    /// `self` updated with `new`, kind by kind: an older version of a kind is
    /// ignored (the held one stays), a missing kind keeps the held one. A
    /// different pinned fleet key → nothing changes (`Err`). Returns the kinds
    /// whose stale versions were ignored.
    pub fn merged(&self, new: FleetDocs) -> Result<(FleetState, Vec<&'static str>), String> {
        let held = &self.docs;
        if !held.fleet_pub.is_empty() && !new.fleet_pub.is_empty() && held.fleet_pub != new.fleet_pub {
            return Err(format!("{}: docs signed for another fleet", reason::FLEET_MISMATCH));
        }
        let mut stale = Vec::new();
        let (roster, s) = newer(&held.roster, new.roster);
        if s {
            stale.push("roster");
        }
        let (policy, s) = newer(&held.policy, new.policy);
        if s {
            stale.push("policy");
        }
        let (placement, s) = newer(&held.placement, new.placement);
        if s {
            stale.push("placement");
        }
        let (network, s) = newer(&held.network, new.network);
        if s {
            stale.push("network");
        }
        let fleet_pub = if new.fleet_pub.is_empty() { held.fleet_pub.clone() } else { new.fleet_pub };
        Ok((FleetState::new(FleetDocs { fleet_pub, roster, policy, placement, network }), stale))
    }

    /// The placement in force.
    pub fn placement(&self) -> Option<&Placement> { self.docs.placement.as_ref().map(|(_, p)| p) }

    pub fn roster(&self) -> Option<&Roster> { self.docs.roster.as_ref().map(|(_, r)| r) }

    pub fn policy(&self) -> Option<&FleetPolicy> { self.docs.policy.as_ref().map(|(_, p)| p) }

    /// Version of each held doc: `(roster, policy, placement, network)`, 0 = none.
    pub fn versions(&self) -> (u64, u64, u64, u64) {
        let v = self.fleet_versions();
        (v.roster, v.policy, v.placement, v.network)
    }

    pub fn fleet_versions(&self) -> FleetVersions {
        let v = |o: Option<u64>| o.unwrap_or(0);
        let d = &self.docs;
        FleetVersions {
            roster: v(d.roster.as_ref().map(|r| r.0)),
            policy: v(d.policy.as_ref().map(|r| r.0)),
            placement: v(d.placement.as_ref().map(|r| r.0)),
            network: v(d.network.as_ref().map(|r| r.0)),
        }
    }

    /// Is `node` a gateway (per the network doc) joining a fabric `origin` is on?
    pub fn is_gateway_for(&self, node: &str, origin: &str) -> bool {
        let Some(topo) = &self.topology else { return false };
        let origin_fabrics = topo.fabrics_of(origin);
        topo.gateways().iter().any(|(gw, fabrics)| gw == node && fabrics.iter().any(|f| origin_fabrics.contains(f)))
    }
}

/// Is `msg.to` a `role:<app>/<role>` target?
pub fn is_role_target(msg: &BusMsg) -> bool { msg.to.as_deref().is_some_and(|t| t.starts_with(mmux_proto::fleet::ROLE_PREFIX)) }

/// The nodes a `role:<app>/<role>` target resolves to, in placement order
/// with `msg.from` first if it hosts one (CONTRACTS §6.2.1). Empty: not a
/// role target, no placement, unknown role, or fenced (uncommitted).
pub fn resolve_target(state: &FleetState, msg: &BusMsg) -> Vec<String> { resolve_role(state, msg).unwrap_or_default() }

/// Like [`resolve_target`] but says why there is nothing: `no_instance`
/// (no placement, unknown app/role, malformed target) | `placement_frozen`
/// (the role is fenced during control failover, §9.6).
pub fn resolve_role(state: &FleetState, msg: &BusMsg) -> Result<Vec<String>, &'static str> {
    let Some((app, role)) = msg.to.as_deref().and_then(parse_role_target) else { return Err(reason::NO_INSTANCE) };
    let Some(p) = state.placement() else { return Err(reason::NO_INSTANCE) };
    // `failover = "app"` holders (§6.2.3) are not in the placement doc: the
    // router has no `mmux.role.holder` announcements yet, so placement order rules.
    placement::resolve_checked(p, app, role, &msg.from)
}

/// Why a message was refused.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Deny {
    /// §13 reason (`denied`, `app_scope`, `unsigned`, …).
    pub reason: String,
    /// The `mmux relay allow …` line or `[talk]` line that would allow it
    /// (signature denials: what was wrong).
    pub hint: Option<String>,
}

impl Deny {
    fn new(reason: &str, hint: impl Into<String>) -> Deny { Deny { reason: reason.to_owned(), hint: Some(hint.into()) } }
}

/// The signature step (§6.3.3): who sent `msg`, as far as this relay can
/// tell. `arrival` = the node whose connection it came in on; `link` = how
/// that node is connected. Ok = the `from` to route with.
pub fn verify_arrival(state: &FleetState, msg: &BusMsg, arrival: &str, link: LinkKind) -> Result<String, Deny> {
    if msg.sig.is_empty() {
        return match link {
            // Today's rule: the connection is the identity; the claim is overwritten.
            LinkKind::RelayMac => Ok(arrival.to_owned()),
            LinkKind::Ws | LinkKind::Driver => Err(Deny::new(reason::UNSIGNED, format!("{arrival} sent an unsigned message over a non-relay-mac link"))),
        };
    }
    let Some(roster) = state.roster() else {
        return match link {
            // No roster to check against: a relay-mac link still names the sender.
            LinkKind::RelayMac => Ok(arrival.to_owned()),
            LinkKind::Ws | LinkKind::Driver => Err(Deny::new(reason::NOT_IN_ROSTER, "this relay holds no roster")),
        };
    };
    msgsig::verify_msg(msg, roster).map_err(|r| Deny::new(r, format!("signature of {:?} arriving from {arrival}: {r}", msg.from)))?;
    if msg.from != arrival && !state.is_gateway_for(arrival, &msg.from) {
        return Err(Deny::new(reason::BAD_SIGNATURE, format!("signed by {} but arrived from {arrival}, which is not a gateway for it", msg.from)));
    }
    Ok(msg.from.clone())
}

/// May `msg` go from `from` to the resolved node `to`? `relay_allows` is the
/// relay.toml policy's answer (with its negative control applied). Allowed
/// when relay.toml allows **or** the signed [`FleetPolicy`] allows; an app
/// message needs a policy doc (a relay without docs routes only legacy traffic).
pub fn check(state: &FleetState, msg: &BusMsg, from: &str, to: &str, relay_allows: bool) -> Result<(), Deny> {
    let Some(policy) = state.policy() else {
        if !msg.app.is_empty() {
            return Err(Deny::new(reason::DENIED, format!("app {} message, but this relay holds no fleet policy (mmux fleet push)", msg.app)));
        }
        return if relay_allows { Ok(()) } else { Err(Deny { reason: reason::DENIED.into(), hint: None }) };
    };
    if relay_allows {
        return Ok(());
    }
    let empty_p = Placement::default();
    let empty_r = Roster::default();
    let ctx = MsgCtx { app: msg.app.clone(), from: from.to_owned(), to: to.to_owned(), topic: msg.topic.clone() };
    let d = policy.allows(&ctx, state.placement().unwrap_or(&empty_p), state.roster().unwrap_or(&empty_r));
    if d.allow {
        Ok(())
    } else {
        Err(Deny { reason: if d.reason.is_empty() { reason::DENIED.into() } else { d.reason }, hint: d.hint })
    }
}
