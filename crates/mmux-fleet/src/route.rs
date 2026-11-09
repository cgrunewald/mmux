//! The per-daemon route table (CONTRACTS §6.5; bead f05).
//!
//! `next()` picks the fabric a message leaves this daemon on:
//! 1. role targets resolve through [`placement::resolve`] (own node first,
//!    then placement order; none → `no_instance`); the first instance with a
//!    route wins;
//! 2. a fabric the target is a member of that this node attaches to, in this
//!    node's `links` order → that fabric, no gateway;
//! 3. else the attached fabric with the fewest gateways to the target (ties
//!    by fabric name, then gateway name) → that fabric + the first gateway;
//! 4. else `no_route`.
//!
//! With [`RouteTable::reachable_fabrics`] set, fabrics whose link is down are
//! skipped as long as an up fabric has a route; otherwise the down fabric is
//! still returned (durable messages wait in its queue).

use std::collections::BTreeSet;

use mmux_proto::fleet::reason;

use crate::{
    network::{DEFAULT_FABRIC, MAC},
    placement,
    types::{NextHop, Placement, Topology},
};

/// Which fabric a message leaves on, for one daemon.
#[derive(Debug, Clone, Default)]
pub struct RouteTable {
    me: String,
    topo: Topology,
    placement: Placement,
    /// Fabrics this node attaches to, in try order (`links_for(me)`).
    mine: Vec<String>,
    /// Fabrics whose link is up; `None` = assume all.
    up: Option<BTreeSet<String>>,
}

impl RouteTable {
    pub fn build(topo: &Topology, placement: &Placement, me: &str) -> RouteTable {
        let mut mine: Vec<String> = Vec::new();
        for p in topo.links_for(me) {
            if !mine.contains(&p.fabric) {
                mine.push(p.fabric);
            }
        }
        RouteTable { me: me.to_owned(), topo: topo.clone(), placement: placement.clone(), mine, up: None }
    }

    pub fn me(&self) -> &str { &self.me }

    /// Fabrics this node attaches to, in try order.
    pub fn fabrics(&self) -> &[String] { &self.mine }

    /// Only route over these fabrics (links that are up), when another path exists.
    pub fn reachable_fabrics(&mut self, up: &BTreeSet<String>) { self.up = Some(up.clone()); }

    /// Route to one node over the given attached fabrics.
    fn to_node(&self, mine: &[String], to: &str) -> Option<NextHop> {
        let target: BTreeSet<String> = self.topo.fabrics_of(to).into_iter().collect();
        if let Some(f) = mine.iter().find(|f| target.contains(*f)) {
            return Some(NextHop { fabric: f.clone(), via_gateway: None });
        }
        // Fewest gateways; ties by fabric name, then gateway name.
        let mut best: Option<Vec<(String, String)>> = None;
        for f in mine {
            if let Some(chain) = self.topo.fabric_chain(std::slice::from_ref(f), &target) {
                let better = match &best {
                    None => true,
                    Some(b) => (chain.len(), &chain) < (b.len(), b),
                };
                if better {
                    best = Some(chain);
                }
            }
        }
        let chain = best?;
        Some(NextHop { fabric: chain[0].0.clone(), via_gateway: chain.get(1).map(|(_, gw)| gw.clone()) })
    }

    /// The first target routable over up fabrics; else the first routable over
    /// any attached fabric.
    fn route(&self, targets: &[String]) -> Option<NextHop> {
        if let Some(up) = &self.up {
            let live: Vec<String> = self.mine.iter().filter(|f| up.contains(*f)).cloned().collect();
            if let Some(h) = targets.iter().find_map(|t| self.to_node(&live, t)) {
                return Some(h);
            }
        }
        targets.iter().find_map(|t| self.to_node(&self.mine, t))
    }
}

/// The next hop for a message to `to` (node | `mac` | `role:<app>/<role>`) of `app`.
/// `role:<role>` (no `/`) means a role of `app`. Errors are §13 reasons:
/// `no_route`, `no_instance`.
pub fn next(table: &RouteTable, to: &str, app: &str) -> Result<NextHop, &'static str> {
    let targets: Vec<String> = match to.strip_prefix("role:") {
        Some(rest) => {
            let (a, r) = rest.split_once('/').unwrap_or((app, rest));
            let nodes = placement::resolve(&table.placement, a, r, &table.me);
            if nodes.is_empty() {
                return Err(reason::NO_INSTANCE);
            }
            nodes
        }
        None if to.is_empty() => return Err(reason::NO_ROUTE),
        None if to == MAC => vec![MAC.to_owned()],
        None => vec![to.to_owned()],
    };
    // No fabrics at all: the legacy single relay carries everything.
    if table.topo.config().fabric.is_empty() {
        return Ok(NextHop { fabric: DEFAULT_FABRIC.into(), via_gateway: None });
    }
    table.route(&targets).ok_or(reason::NO_ROUTE)
}
