//! network.toml, topology and cross-fabric paths (CONTRACTS §6.5, §6.6, §9.8;
//! bead f05).
//!
//! f01 ships a minimal `parse` (serde into the f01 types); validation is f05's.

use std::collections::BTreeSet;

use crate::{
    error::Diag,
    types::{AuthDecl, NetworkConfig, PathHop, Roster, Topology},
};

/// The fabric of the legacy single relay (`RelayAttachParams.fabric = ""`).
pub const DEFAULT_FABRIC: &str = "default";
/// `hub = "mac"` / `link = "relay-mac"`.
pub const MAC: &str = "mac";
pub const LINK_RELAY_MAC: &str = "relay-mac";
pub const LINK_WS: &str = "ws";
/// Default heartbeat.
pub const DEFAULT_HEARTBEAT_MS: u64 = 15_000;

/// Parse and validate network.toml text.
pub fn parse(text: &str) -> Result<NetworkConfig, Vec<Diag>> {
    // stub: f05 (every §9.8 validation, unknown keys); the serde parse below is real.
    toml::from_str(text).map_err(|e| vec![Diag::from_toml(text, &e)])
}

/// Topology internals, owned by f05 (wrapped by the opaque [`Topology`]).
#[derive(Debug, Clone, Default)]
pub struct TopologyData {
    // stub: f05
    pub(crate) config: NetworkConfig,
}

/// Where a fabric's hub runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HubRef {
    pub node: Option<String>,
    pub url: Option<String>,
    /// The Mac relay (`hub = "mac"`).
    pub mac: bool,
}

/// One way for a node to reach a fabric, in try order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkPlan {
    pub fabric: String,
    /// `ws` | `relay-mac` | `[[link]]` name.
    pub link: String,
    /// `[[driver]]` name for custom links.
    pub driver: Option<String>,
    pub url: Option<String>,
    pub auth: AuthDecl,
    pub proxy: Option<String>,
    pub pin: Option<String>,
    pub heartbeat_ms: u64,
    pub order: u32,
}

/// No path between two nodes.
#[derive(Debug, Clone, PartialEq, Eq, Default, thiserror::Error)]
#[error("no route from {from} to {to}")]
pub struct NoRoute {
    pub from: String,
    pub to: String,
}

impl Topology {
    /// Fabric membership by selector against roster labels/names.
    pub fn build(cfg: &NetworkConfig, roster: &Roster) -> Topology {
        // stub: f05
        let _ = roster;
        Topology(TopologyData { config: cfg.clone() })
    }

    /// The network config this topology was built from.
    pub fn config(&self) -> &NetworkConfig { &self.0.config }

    /// Fabrics `node` belongs to.
    pub fn fabrics_of(&self, node: &str) -> Vec<String> {
        // stub: f05
        let _ = node;
        Vec::new()
    }

    pub fn hub_of(&self, fabric: &str) -> Option<HubRef> {
        // stub: f05
        let _ = fabric;
        None
    }

    /// Machine `links` order first, then fabric order.
    pub fn links_for(&self, node: &str) -> Vec<LinkPlan> {
        // stub: f05
        let _ = node;
        Vec::new()
    }

    /// `(gateway node, fabrics it joins)`.
    pub fn gateways(&self) -> Vec<(String, Vec<String>)> {
        // stub: f05
        Vec::new()
    }

    pub fn is_gateway_between(&self, node: &str, fa: &str, fb: &str) -> bool {
        // stub: f05
        let _ = (node, fa, fb);
        false
    }

    /// Fewest gateways; ties by fabric then gateway name.
    pub fn path(&self, from: &str, to: &str) -> Result<Vec<PathHop>, NoRoute> {
        // stub: f05
        Err(NoRoute { from: from.to_owned(), to: to.to_owned() })
    }

    /// Fabrics of every node, for the route table (f05).
    pub fn nodes(&self) -> BTreeSet<String> {
        // stub: f05
        BTreeSet::new()
    }
}

/// `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms` (CONTRACTS §6.6.4).
pub fn format_path(hops: &[PathHop], ms: Option<u32>) -> String {
    // stub: f05
    let _ = (hops, ms);
    String::new()
}
