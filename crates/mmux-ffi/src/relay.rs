//! The relay inside the app (docs/relay.html "UI"; harness/CONTRACTS.md "App").
//!
//! ```text
//!  Inner.hosts ─► Nodes impl ─► mmux_relay::Relay::start(nodes, load(default_path()), "mac")
//!  relay.toml (polled like config_watch) ─► Relay::set_config
//!  Relay::events()  ─► Intent::RelayEvent{event}
//!  Relay::state()   ─► Intent::Relay{snapshot}   (throttled ≤ 4/s)
//!  Effect::RelayKillBridge ─► Relay::kill_bridge · Effect::RelayOpenConfig ─► file tab on the local host
//! ```
//!
//! stub: bead 15 (15-ffi); `start` is called once from live-mode startup.

use std::sync::Arc;

use crate::core::Inner;

/// Start the app's relay (live mode only; called once from `Inner::startup`).
pub fn start(_i: &Arc<Inner>) {
    // stub: bead 15
}

/// `Effect::RelayKillBridge`.
pub fn kill_bridge(_i: &Arc<Inner>, _id: &str) {
    // stub: bead 15
}

/// `Effect::RelayOpenConfig`: open `relay.toml` in the inspector (create a commented one if missing).
pub fn open_config(_i: &Arc<Inner>) {
    // stub: bead 15
}
