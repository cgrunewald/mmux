//! mmux relay (docs/relay.html): the Mac-side hub that routes bus messages and
//! port bridges between the daemons it is connected to. Every byte rides a
//! connection the Mac dialed out; nodes never talk to each other.
//!
//! ```text
//!   atlas mmuxd ══╗                         ╔══ forge mmuxd
//!                 ╠══ Relay (router.rs) ════╣
//!   mac  mmuxd ═══╝   policy · feed · state  ╚══ …
//!        bus.outbound ─► ACL ─► bus.deliver / bus.reply / bus.ack
//!        relay.accepted ─► Bridges ─► ChanStream splice ─► resource.portfwd.open
//! ```
//!
//! - [`nodes`]: [`Nodes`] (who is connected), [`StaticNodes`] for tests / headless.
//! - [`feed`]: [`RelayEvent`], [`RelayState`] and the [`Feed`] ring (what the UI shows).
//! - [`policy`]: `relay.toml` → [`RelayConfig`], [`Policy`] (deny by default).
//! - [`router`]: [`Relay`], the public face.
//! - `bridge`, `push`: internal, driven by the router; [`read_bundle`].

pub mod bridge;
pub mod feed;
pub mod nodes;
pub mod policy;
pub mod push;
pub mod router;

pub use feed::{BridgeState, Feed, FeedEntry, NodeState, RelayEvent, RelayState, FEED_LEN};
pub use nodes::{Nodes, StaticNodes};
pub use policy::{BridgeSpec, Cap, NodePat, Policy, PolicyError, RelayConfig, Rule};
pub use push::read_bundle;
pub use router::Relay;

/// Milliseconds since the unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
