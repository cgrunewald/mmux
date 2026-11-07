//! Bundle push to one node: `bundle.have` → `put` missing chunks (≤ 4 in
//! flight) → `commit` (CONTRACTS §9.7; bead f28).

use mmux_proto::fleet::BundleInfo;

use crate::api::{CtlError, FleetLink, Result, Staged};

/// Chunk puts in flight per node.
pub const PUTS_IN_FLIGHT: usize = 4;
/// Nodes pushed in parallel.
pub const NODES_IN_FLIGHT: usize = 4;

/// Push `staged` to `node` and commit it; → the committed bundle and the number of chunks sent.
pub async fn push_bundle(link: &dyn FleetLink, node: &str, staged: &Staged) -> Result<(BundleInfo, u64)> {
    // stub: f28
    let _ = (link, node, staged);
    Err(CtlError::NotImplemented("f28"))
}
