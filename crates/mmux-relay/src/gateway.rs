//! Gateways (CONTRACTS §6.6; bead f23): a hub whose target is outside its
//! fabric hands the message to a gateway daemon with `bus.forward{msg, fabric}`.

use mmux_proto::relay::BusMsg;

use crate::fleet::FleetState;

/// The next hop for a target this hub cannot reach directly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GatewayHop {
    /// The gateway node to call `bus.forward` on.
    pub gateway: String,
    /// The fabric it re-emits on.
    pub fabric: String,
}

/// `None` = deliver directly (or no path).
pub fn next_hop(state: &FleetState, msg: &BusMsg, to: &str) -> Option<GatewayHop> {
    // stub: f23 (BFS over fabrics in the network doc, fewest gateways, ties by name)
    let _ = (state, msg, to);
    None
}
