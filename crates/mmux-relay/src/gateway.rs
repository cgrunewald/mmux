//! Gateways (CONTRACTS §6.6; bead f23): a hub whose target is outside its
//! fabric hands the message to a gateway daemon with `bus.forward{msg, fabric}`;
//! a hub accepts `from ≠ arrival` only from a gateway onto its own fabric.
//!
//! ```text
//!  omarchy ─relay-mac→ hub "mac" (home) ── target beads-hub ∉ home
//!     next_hop(topo, home, beads-hub) = GatewayHop{gateway: mac, fabric: devboxes}
//!     ─► bus.forward{msg, devboxes} on mac's daemon (hops+1, route += mac)
//!     ─► bus.outbound on mac's devboxes attachment ─► hub beads-hub (devboxes)
//!          arrival mac ≠ from omarchy: verify_gateway_arrival
//!            sig verifies against omarchy's roster key           else bad_signature / not_in_roster
//!            mac is a [[gateway]] joining devboxes (this hub) and a
//!            fabric F ≠ devboxes that omarchy's fabrics reach       else bad_signature ("not a gateway")
//! ```
//!
//! f20's check accepted any `[[gateway]]` node joining one of the origin's
//! fabrics; this one also requires the gateway to join **this hub's** fabric
//! (a gateway between home and lab cannot inject into devboxes) and accepts
//! chains (origin in F0, gateways F0→F1→F2, hub of F2: the last gateway joins
//! F1, which F0 reaches).

use std::collections::BTreeSet;

use mmux_fleet::{msgsig, network::DEFAULT_FABRIC, Roster, Topology};
use mmux_proto::{fleet::reason, relay::BusMsg};

use crate::fleet::Deny;

/// The next hop for a target this hub cannot reach directly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GatewayHop {
    /// The gateway node to call `bus.forward` on.
    pub gateway: String,
    /// The fabric it re-emits on.
    pub fabric: String,
}

/// The fabrics a relay named `name` is the hub of. `fabric` = the one it was
/// started for (`Relay::start_on_fabric`); `""` (the Mac relay) = every fabric
/// whose hub is the node `name` (`hub = "mac"`), else `default`.
pub fn hub_fabrics(topo: &Topology, name: &str, fabric: &str) -> Vec<String> {
    if !fabric.is_empty() {
        return vec![fabric.to_owned()];
    }
    let mine: Vec<String> = topo.config().fabric.iter().filter(|f| topo.hub_of(&f.name).and_then(|h| h.node).as_deref() == Some(name)).map(|f| f.name.clone()).collect();
    if mine.is_empty() {
        vec![DEFAULT_FABRIC.to_owned()]
    } else {
        mine
    }
}

/// Where a hub of `my_fabric` sends a message for `target`: `None` when the
/// target is in `my_fabric` (deliver directly), unknown to the network doc,
/// or unreachable (no gateway path; [`route_to`] tells these apart).
pub fn next_hop(topo: &Topology, my_fabric: &str, target: &str) -> Option<GatewayHop> { route_to(topo, &[my_fabric.to_owned()], target).ok().flatten() }

/// [`next_hop`] for a hub of several fabrics. `Ok(None)` = direct (the target
/// is in one of `mine`, or the network doc does not know it: legacy routing);
/// `Ok(Some(hop))` = through `hop.gateway` onto `hop.fabric` (fewest gateways,
/// ties by name: f05 `fabric_chain`); `Err(no_route)` = known, but no path.
pub fn route_to(topo: &Topology, mine: &[String], target: &str) -> Result<Option<GatewayHop>, &'static str> {
    let theirs: BTreeSet<String> = topo.fabrics_of(target).into_iter().collect();
    if theirs.is_empty() || mine.iter().any(|f| theirs.contains(f)) {
        return Ok(None);
    }
    let chain = topo.fabric_chain(mine, &theirs).ok_or(reason::NO_ROUTE)?;
    let (fabric, gateway) = chain.get(1).cloned().ok_or(reason::NO_ROUTE)?;
    Ok(Some(GatewayHop { gateway, fabric }))
}

/// The `fabric` names to try in `bus.forward` for `fabric`: the name itself,
/// then `default` when the Mac relay is its hub — the Mac relay (started
/// without a fabric) attaches daemons as `default`, so a gateway's bus files
/// that attachment under `default`, not `home`.
pub fn forward_fabrics(topo: &Topology, fabric: &str) -> Vec<String> {
    let mut v = vec![fabric.to_owned()];
    if fabric != DEFAULT_FABRIC && topo.hub_of(fabric).is_some_and(|h| h.mac) {
        v.push(DEFAULT_FABRIC.to_owned());
    }
    v
}

/// May `arrival` hand this hub (of `mine`) a message whose origin is `origin`?
/// Only a `[[gateway]]` node joining one of `mine` and some other fabric that
/// `origin`'s fabrics reach (directly or through more gateways).
pub fn gateway_may_carry(topo: &Topology, arrival: &str, origin: &str, mine: &[String]) -> bool {
    if arrival == origin {
        return true;
    }
    let origin_fabrics = topo.fabrics_of(origin);
    if origin_fabrics.is_empty() {
        return false;
    }
    topo.gateways().iter().filter(|(gw, fabs)| gw == arrival && fabs.iter().any(|f| mine.contains(f))).any(|(_, fabs)| {
        fabs.iter().filter(|f| !mine.contains(f)).any(|far| {
            let goal: BTreeSet<String> = [far.clone()].into();
            topo.fabric_chain(&origin_fabrics, &goal).is_some()
        })
    })
}

/// The signature step for a signed message with `from ≠ arrival` (CONTRACTS
/// §6.6.3): the origin's signature must verify against the roster **and**
/// `arrival` must be a gateway onto this hub's fabric for it. Ok = the
/// origin's `from`, kept end to end.
pub fn verify_gateway_arrival(topo: &Topology, roster: &Roster, msg: &BusMsg, arrival: &str, mine: &[String]) -> Result<String, Deny> {
    msgsig::verify_msg(msg, roster).map_err(|r| Deny { reason: r.to_owned(), hint: Some(format!("signature of {:?} arriving from {arrival}: {r}", msg.from)) })?;
    if !gateway_may_carry(topo, arrival, &msg.from, mine) {
        return Err(Deny {
            reason: reason::BAD_SIGNATURE.to_owned(),
            hint: Some(format!("signed by {} but arrived from {arrival}, which is not a gateway onto {} for it", msg.from, mine.join(","))),
        });
    }
    Ok(msg.from.clone())
}
