//! `FleetLink` impls (CONTRACTS §9.9; bead f27): `DirectLink` (a `HostConn`
//! per node), `BusLink` (requests `mmux.<method>` through the controller's own
//! daemon, for nodes only a hub reaches), `MultiLink` (Direct, then Bus).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use mmux_core::conn::HostConn;

use crate::api::{CtlError, FleetLink};

/// Calls daemon methods directly over connections the controller holds.
#[derive(Default)]
pub struct DirectLink {
    conns: Mutex<BTreeMap<String, Arc<HostConn>>>,
}

impl DirectLink {
    pub fn new() -> Self { Self::default() }

    pub fn add(&self, node: &str, conn: Arc<HostConn>) { self.conns.lock().unwrap_or_else(|e| e.into_inner()).insert(node.to_owned(), conn); }

    pub fn remove(&self, node: &str) { self.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(node); }
}

#[async_trait]
impl FleetLink for DirectLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        // stub: f27
        let _ = (node, method, params);
        Err(CtlError::NotImplemented("f27"))
    }

    fn reachable(&self) -> BTreeSet<String> {
        // stub: f27 (only connected ones)
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }
}

/// Requests `mmux.<method>` to a node via the controller's own daemon socket.
pub struct BusLink {
    daemon_socket: PathBuf,
}

impl BusLink {
    pub fn new(daemon_socket: PathBuf) -> Self { Self { daemon_socket } }
}

#[async_trait]
impl FleetLink for BusLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        // stub: f27
        let _ = (node, method, params, &self.daemon_socket);
        Err(CtlError::NotImplemented("f27"))
    }

    fn reachable(&self) -> BTreeSet<String> {
        // stub: f27
        BTreeSet::new()
    }
}

/// Direct first, then Bus.
pub struct MultiLink {
    pub direct: Arc<DirectLink>,
    pub bus: Arc<BusLink>,
}

#[async_trait]
impl FleetLink for MultiLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        // stub: f27
        let _ = (node, method, params);
        Err(CtlError::NotImplemented("f27"))
    }

    fn reachable(&self) -> BTreeSet<String> {
        let mut r = self.direct.reachable();
        r.extend(self.bus.reachable());
        r
    }
}
