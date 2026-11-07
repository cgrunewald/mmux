//! Fake fleet for tests and app dev (harness/apps/CONTRACTS.md §10.1): N
//! in-process mmuxd daemons, the Mac relay, WebSocket hubs and gateways on
//! loopback, each daemon with its own temp `HOME` / `XDG_*`.
//!
//! ```text
//!  FakeFleet::start(FleetSpec) ─► daemons (temp sockets) + Relay("mac", StaticNodes) + controller
//!     install(dir) ─► stage + plan + approve all + apply      wait_running(app)
//!     request_as(node, app, role, to, topic, data) ─► that instance's app socket
//!     cut_link / heal_link · mac_down / mac_up · hub_url
//! ```
//!
//! f01b: the types; every operation returns an error until f02 (thin) and
//! f38 (full) fill them. `// stub: f02`.

use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use anyhow::{bail, Result};
use mmux_fleetctl::api::InstallReport;
use mmux_proto::error::{ErrorCode, RpcError};
use serde_json::Value;

/// The fleet to start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FleetSpec {
    pub machines: Vec<MachineSpec>,
    /// network.toml text; `None` = every machine on the Mac relay only.
    pub network: Option<String>,
    /// Start the Mac relay + controller.
    pub mac: bool,
}

/// One machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MachineSpec {
    pub name: String,
    pub labels: Vec<String>,
}

impl MachineSpec {
    pub fn new(name: &str) -> MachineSpec { MachineSpec { name: name.to_owned(), labels: Vec::new() } }
}

/// A running fake fleet.
pub struct FakeFleet {
    daemons: BTreeMap<String, Arc<mmuxd::Daemon>>,
    // stub: f02 (temp dirs, relay, hubs, controller)
}

fn not_yet() -> anyhow::Error { anyhow::anyhow!("mmux-fakefleet: not implemented yet (f02)") }

impl FakeFleet {
    /// Start every machine, enroll it, push the docs.
    pub async fn start(spec: FleetSpec) -> Result<FakeFleet> {
        // stub: f02
        let _ = spec;
        Err(not_yet())
    }

    /// The in-process daemon of `node` (panics on an unknown node: a test bug).
    pub fn daemon(&self, node: &str) -> &Arc<mmuxd::Daemon> { self.daemons.get(node).unwrap_or_else(|| panic!("fake fleet has no node {node:?}")) }

    /// Every node name.
    pub fn nodes(&self) -> Vec<String> { self.daemons.keys().cloned().collect() }

    /// Stage + plan + approve everything + apply the app in `dir`.
    pub async fn install(&self, dir: &Path) -> Result<InstallReport> {
        // stub: f02
        let _ = dir;
        Err(not_yet())
    }

    /// Until every instance of `app` is `running`.
    pub async fn wait_running(&self, app: &str, timeout: Duration) -> Result<()> {
        // stub: f02
        let _ = (app, timeout);
        bail!("mmux-fakefleet: wait_running not implemented yet (f02)")
    }

    /// A request from the instance `app/role` on `node` (through its app socket).
    pub async fn request_as(&self, node: &str, app: &str, role: &str, to: &str, topic: &str, data: Value) -> Result<Value, RpcError> {
        // stub: f02
        let _ = (node, app, role, to, topic, data);
        Err(RpcError::new(ErrorCode::Internal, "mmux-fakefleet: request_as not implemented yet (f02)"))
    }

    /// Drop `node`'s driver connection on `fabric` (the session must resume).
    pub fn cut_link(&self, node: &str, fabric: &str) {
        // stub: f38
        let _ = (node, fabric);
    }

    pub fn heal_link(&self, node: &str, fabric: &str) {
        // stub: f38
        let _ = (node, fabric);
    }

    /// Stop the Mac relay + controller.
    pub fn mac_down(&self) {
        // stub: f38
    }

    pub fn mac_up(&self) {
        // stub: f38
    }

    /// The hub URL of `fabric` (`wss://127.0.0.1:<port>/bus`).
    pub fn hub_url(&self, fabric: &str) -> String {
        // stub: f38
        let _ = fabric;
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stubs_fail_without_panicking() {
        assert!(FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas")], ..Default::default() }).await.is_err());
    }
}
