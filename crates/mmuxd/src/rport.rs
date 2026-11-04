//! Bridge listeners (docs/relay.html "How a bridge moves bytes"): `relay.listen`
//! binds `127.0.0.1:<port>` on this node for the relay; every accepted TCP
//! connection becomes a PORTFWD channel on the relay connection, announced with
//! a `relay.accepted` event. Listeners die with the relay connection.
//!
//! ```text
//!  TCP client ─► 127.0.0.1:p (this node) ─accept─► open PORTFWD ch on relay conn
//!                                                  ─► event relay.accepted{listener, channel, port}
//! ```
//!
//! stub: bead 06 (06-rport).

use std::sync::Arc;

use mmux_proto::{
    error::{ErrorCode, RpcError},
    relay::{RelayListenParams, RelayListenResult},
};

use crate::{daemon::Daemon, server::ConnCtx};

pub struct RPorts {}

impl RPorts {
    pub fn new() -> Arc<RPorts> { Arc::new(RPorts {}) }

    /// `relay.listen` (only from the relay connection, else `PermissionDenied`).
    pub async fn listen(&self, _daemon: &Arc<Daemon>, _conn: &Arc<ConnCtx>, _params: RelayListenParams) -> Result<RelayListenResult, RpcError> {
        Err(RpcError::new(ErrorCode::Internal, "relay.listen not implemented")) // stub: bead 06
    }

    /// `relay.unlisten`: close the listener (open channels keep running).
    pub fn unlisten(&self, _id: &str) {
        // stub: bead 06
    }

    /// A connection closed: its listeners close.
    pub fn conn_gone(&self, _conn_id: u64) {
        // stub: bead 06
    }
}
