//! App streams through the relay (CONTRACTS §7.5; bead f24): a
//! `mmux.stream.open` request is answered by the relay, which splices the two
//! daemons' channels like a bridge.

use mmux_proto::{error::RpcError, relay::BusMsg, Value};

/// Handle `msg` here instead of delivering it. `None` = not a stream request:
/// route it as usual.
pub async fn intercept(from: &str, msg: &BusMsg) -> Option<Result<Value, RpcError>> {
    // stub: f24 (mmux.stream.open → channel splice)
    let _ = (from, msg);
    None
}
