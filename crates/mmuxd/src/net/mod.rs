//! The daemon end of the network layer (CONTRACTS §5.5, §6.5, §9.8; bead f22).
//!
//! ```text
//!  signed Network + Roster docs ─► Net::apply ─► one link session per fabric (dial.rs)
//!     each SessionStream ─► server::handle_conn (the hub drives it, relay.attach{fabric})
//!  Bus::set_router(route table)    net.status ─► NetStatus    net.path ─► NetPath
//! ```
//!
//! f01b: `status()` reports the relay attachments the bus holds today;
//! sessions, routing and `net.path` are `// stub: f22`.

pub mod dial;

use std::sync::Arc;

use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{FabricStatus, NetPath, NetPathParams, NetStatus},
};

use crate::bus::Bus;

/// Link sessions of this daemon.
pub struct Net {
    bus: Arc<Bus>,
}

impl Net {
    pub fn new(bus: Arc<Bus>) -> Arc<Net> { Arc::new(Net { bus }) }

    /// `net.status`: one entry per relay attachment (today: `default` over relay-mac).
    pub fn status(&self, node: &str) -> NetStatus {
        // stub: f22 (sessions per fabric from the network doc, rtt, retry, queued per fabric, topic net.link)
        let fabrics = self
            .bus
            .relay_conns()
            .into_iter()
            .map(|(fabric, _)| FabricStatus { link: if fabric == crate::bus::DEFAULT_FABRIC { "relay-mac".into() } else { String::new() }, fabric, state: "up".into(), ..Default::default() })
            .collect();
        NetStatus { node: node.to_owned(), fabrics, queued: self.bus.queued() as u32, network_version: 0 }
    }

    /// `net.path{from?, to}`.
    pub async fn path(&self, p: &NetPathParams) -> Result<NetPath, RpcError> {
        // stub: f22
        let _ = p;
        Err(RpcError::new(ErrorCode::Internal, "net.path is not implemented yet (f22)"))
    }
}
