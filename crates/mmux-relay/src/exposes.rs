//! Exposed service ports (B4; bead f25): roles name a port (`exposes = { ui =
//! 8080 }`); other roles and the Mac's browser open it by name, over bridges.

use crate::{fleet::FleetState, policy::RelayConfig};

/// Reconcile the expose bridges with the config and the placement (called on
/// every `set_config` / `set_fleet`).
pub fn sync(cfg: &RelayConfig, fleet: &FleetState) {
    // stub: f25 (expose bridges from placement + manifests)
    let _ = (cfg, fleet);
}
