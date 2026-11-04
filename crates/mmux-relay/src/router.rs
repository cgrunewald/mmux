//! [`Relay`]: the public face of the Mac-side relay (docs/relay.html "How a
//! message moves"; harness/CONTRACTS.md "Routing rules").
//!
//! ```text
//!  Nodes ──(each node)──► relay.attach ─► pump conn.events()
//!                           bus.outbound ─► from := node, hops+1 ─► Policy ─► bus.deliver(to)
//!                                                         └─ denied ─► Denied / bus.reply{err}
//!                           relay.accepted ─► Bridges::on_accepted
//! ```
//!
//! stub: bead 02 (skeleton) then 09 (router) implement this; today every method
//! compiles and does nothing, and `state()` is empty.

use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use crate::{
    feed::{RelayEvent, RelayState},
    nodes::Nodes,
    policy::RelayConfig,
};

/// The running relay. Cheap to clone.
#[derive(Clone)]
pub struct Relay {
    inner: Arc<Inner>,
}

struct Inner {
    #[allow(dead_code)] // stub: bead 02/09
    nodes: Arc<dyn Nodes>,
    #[allow(dead_code)] // stub: bead 02/09
    name: String,
    cfg: Mutex<RelayConfig>,
    events: broadcast::Sender<RelayEvent>,
}

impl Relay {
    /// Start routing between `nodes` under `cfg`; `name` is the relay's own
    /// name sent in `relay.attach` (`mac`). Must be called inside a tokio runtime.
    pub fn start(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str) -> Relay {
        let (events, _) = broadcast::channel(1024);
        Relay { inner: Arc::new(Inner { nodes, name: name.to_owned(), cfg: Mutex::new(cfg), events }) }
    }

    /// Swap the config (policy, bridges, push) atomically.
    pub fn set_config(&self, cfg: RelayConfig) {
        *self.inner.cfg.lock().unwrap() = cfg; // stub: bead 09
    }

    /// Live events (each also lands in `state().feed`).
    pub fn events(&self) -> broadcast::Receiver<RelayEvent> { self.inner.events.subscribe() }

    /// Snapshot for the UI.
    pub fn state(&self) -> RelayState {
        RelayState::default() // stub: bead 09
    }

    /// Close the bridge's active connections; it stays configured but down
    /// until `set_config` / restart.
    pub fn kill_bridge(&self, _id: &str) {
        // stub: bead 11
    }

    /// Stop every task; nodes are left attached (they see the connection drop).
    pub async fn stop(&self) {
        // stub: bead 02/09
    }
}
