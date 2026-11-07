//! The per-daemon route table (CONTRACTS §6.5; bead f05).

use std::collections::BTreeSet;

use mmux_proto::fleet::reason;

use crate::types::{NextHop, Placement, Topology};

/// Which fabric a message leaves on, for one daemon.
#[derive(Debug, Clone, Default)]
pub struct RouteTable {
    // stub: f05
    me: String,
    up: Option<BTreeSet<String>>,
}

impl RouteTable {
    pub fn build(topo: &Topology, placement: &Placement, me: &str) -> RouteTable {
        // stub: f05
        let _ = (topo, placement);
        RouteTable { me: me.to_owned(), up: None }
    }

    pub fn me(&self) -> &str { &self.me }

    /// Only route over these fabrics (links that are up), when another path exists.
    pub fn reachable_fabrics(&mut self, up: &BTreeSet<String>) {
        // stub: f05
        self.up = Some(up.clone());
    }
}

/// The next hop for a message to `to` (node | `mac` | `role:<app>/<role>`) of `app`.
/// Errors are §13 reasons: `no_route`, `no_instance`.
pub fn next(table: &RouteTable, to: &str, app: &str) -> Result<NextHop, &'static str> {
    // stub: f05
    let _ = (table, to, app);
    Err(reason::NO_ROUTE)
}
