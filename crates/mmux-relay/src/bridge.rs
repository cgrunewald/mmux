//! Bridges (docs/relay.html "How a bridge moves bytes"): node A listens on its
//! own 127.0.0.1:p (`relay.listen`); each accepted connection arrives as a
//! PORTFWD channel (`relay.accepted`) which the relay splices to a
//! `resource.portfwd.open{port: q}` channel on node B.
//!
//! ```text
//!  client ─TCP─► A:127.0.0.1:p ══ relay.accepted ch ══► Mac ChanStream::adopt
//!                                                        │ splice (bytes_up / bytes_down)
//!  B:127.0.0.1:q ◄─TCP─ mmuxd(B) ◄══ PORTFWD ch ═════════┘ ChanStream::open_portfwd
//! ```
//!
//! stub: bead 11 (11-bridges). Internal, driven by the router.
#![allow(dead_code)] // stub: bead 11

use std::sync::{Arc, RwLock};

use mmux_proto::relay::RelayAccepted;
use tokio::sync::broadcast;

use crate::{
    feed::{BridgeState, RelayEvent},
    nodes::Nodes,
    policy::{BridgeSpec, Policy},
};

pub(crate) struct Bridges {
    nodes: Arc<dyn Nodes>,
    policy: Arc<RwLock<Policy>>,
    events_tx: broadcast::Sender<RelayEvent>,
}

impl Bridges {
    pub(crate) fn new(nodes: Arc<dyn Nodes>, policy: Arc<RwLock<Policy>>, events_tx: broadcast::Sender<RelayEvent>) -> Bridges { Bridges { nodes, policy, events_tx } }

    /// Diff-apply the configured bridges (listen new, unlisten removed).
    pub(crate) fn configure(&self, _specs: &[BridgeSpec]) {}

    /// A listener on `node` accepted a connection: splice it to the target.
    pub(crate) fn on_accepted(&self, _node: &str, _ev: RelayAccepted) {}

    /// Re-listen the bridges whose `from` is `node`.
    pub(crate) fn on_node_attached(&self, _node: &str) {}

    /// Mark bridges touching `node` down.
    pub(crate) fn on_node_detached(&self, _node: &str) {}

    /// Close active splices and unlisten.
    pub(crate) fn kill(&self, _id: &str) {}

    pub(crate) fn state(&self) -> Vec<BridgeState> { Vec::new() }
}
