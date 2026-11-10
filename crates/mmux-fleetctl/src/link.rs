//! `FleetLink` impls (CONTRACTS §9.9; bead f27): `DirectLink` (a `HostConn`
//! per node), `BusLink` (requests `mmux.<method>` through the controller's own
//! daemon, for nodes only a hub reaches), `MultiLink` (Direct, then Bus).
//!
//! ```text
//!  DirectLink::call(node, "fleet.push", json) ─► HostConn::call_raw (msgpack) ─► node's daemon
//!  BusLink::call(node, "fleet.push", json)    ─► own daemon: bus.publish{request, to: node,
//!                                                 topic: mmux.fleet.push} ─► hub ─► node
//!  MultiLink: Direct when the node is connected, else (or when Direct is unreachable) Bus
//! ```
//!
//! The f18 bus sink serves only `mmux.fleet.push|docs|get` and refuses
//! requests from the node itself, so the controller reaches its own daemon
//! (and every node it holds a connection to) through `DirectLink`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mmux_core::{
    conn::{Backoff, ConnError, ConnState, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    fleet::topics,
    methods::m,
    relay::{BusKind, BusPublishParams},
    value::to_value,
    Value,
};

use crate::api::{CtlError, FleetLink};

/// How long one call may take before the node counts as unreachable.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// JSON → msgpack value (named maps).
pub fn json_to_value(v: &serde_json::Value) -> Result<Value, CtlError> { to_value(v).map_err(|e| CtlError::Other(format!("encode params: {e}"))) }

/// msgpack value → JSON. Binary becomes an array of byte numbers (what a
/// `Vec<u8>` / `serde_bytes` field decodes from again); non-string map keys
/// are rendered as text; ext values become `null`.
pub fn value_to_json(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Nil | Value::Ext(..) => J::Null,
        Value::Boolean(b) => J::Bool(*b),
        Value::Integer(i) => match (i.as_u64(), i.as_i64()) {
            (Some(u), _) => J::from(u),
            (None, Some(s)) => J::from(s),
            _ => J::Null,
        },
        Value::F32(f) => serde_json::Number::from_f64(f64::from(*f)).map_or(J::Null, J::Number),
        Value::F64(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Value::String(s) => J::String(s.as_str().map_or_else(|| String::from_utf8_lossy(s.as_bytes()).into_owned(), str::to_owned)),
        Value::Binary(b) => J::Array(b.iter().map(|x| J::from(*x)).collect()),
        Value::Array(a) => J::Array(a.iter().map(value_to_json).collect()),
        Value::Map(kv) => J::Object(
            kv.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Value::String(s) => s.as_str().map_or_else(|| String::from_utf8_lossy(s.as_bytes()).into_owned(), str::to_owned),
                        other => other.to_string(),
                    };
                    (key, value_to_json(v))
                })
                .collect(),
        ),
    }
}

/// A `ConnError` from `node` as a `CtlError`: daemon errors keep their
/// `RpcError` (and §13 reason); a dropped / timed-out connection = unreachable.
fn conn_err(node: &str, e: ConnError) -> CtlError {
    match e {
        ConnError::Rpc(error) | ConnError::Incompatible(error) => CtlError::Rpc { node: node.to_owned(), error },
        ConnError::Closed(_) | ConnError::Timeout(_) => CtlError::Unreachable(node.to_owned()),
        ConnError::Proto(p) => CtlError::Other(format!("{node}: protocol: {p}")),
    }
}

fn is_connected(c: &HostConn) -> bool { matches!(*c.state().borrow(), ConnState::Connected(_)) }

// ------------------------------------------------------------------ direct

/// Calls daemon methods directly over connections the controller holds.
#[derive(Default)]
pub struct DirectLink {
    conns: Mutex<BTreeMap<String, Arc<HostConn>>>,
}

impl DirectLink {
    pub fn new() -> Self { Self::default() }

    pub fn add(&self, node: &str, conn: Arc<HostConn>) { self.conns.lock().unwrap_or_else(|e| e.into_inner()).insert(node.to_owned(), conn); }

    pub fn remove(&self, node: &str) { self.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(node); }

    /// The connection to `node`, if the controller holds one.
    pub fn conn(&self, node: &str) -> Option<Arc<HostConn>> { self.conns.lock().unwrap_or_else(|e| e.into_inner()).get(node).cloned() }
}

#[async_trait]
impl FleetLink for DirectLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        let conn = self.conn(node).ok_or_else(|| CtlError::Unreachable(node.to_owned()))?;
        let params = json_to_value(&params)?;
        let started = std::time::Instant::now();
        let r = match tokio::time::timeout(CALL_TIMEOUT, conn.call_raw(method, params)).await {
            Ok(Ok(v)) => Ok(value_to_json(&v)),
            Ok(Err(e)) => Err(conn_err(node, e)),
            Err(_) => Err(CtlError::Unreachable(node.to_owned())),
        };
        let dur_ms = started.elapsed().as_millis() as u64;
        match &r {
            Ok(_) => tracing::debug!(%node, req = method, dur_ms, "fleetctl: direct call ok"),
            Err(e) => tracing::debug!(%node, req = method, dur_ms, err = %e, "fleetctl: direct call failed"),
        }
        r
    }

    /// Nodes whose connection is up now.
    fn reachable(&self) -> BTreeSet<String> {
        let conns = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        conns.iter().filter(|(_, c)| is_connected(c)).map(|(n, _)| n.clone()).collect()
    }
}

// ------------------------------------------------------------------ bus

/// Requests `mmux.<method>` to a node via the controller's own daemon socket.
/// The node's daemon serves only the reserved methods it exposes on the bus
/// (`fleet.push|docs|get` today) and only for a roster control node.
pub struct BusLink {
    daemon_socket: PathBuf,
    conn: tokio::sync::Mutex<Option<HostConn>>,
    /// Nodes whose last call through the bus succeeded.
    seen: Mutex<BTreeSet<String>>,
}

impl BusLink {
    pub fn new(daemon_socket: PathBuf) -> Self { Self { daemon_socket, conn: tokio::sync::Mutex::new(None), seen: Mutex::new(BTreeSet::new()) } }

    /// The controller's own daemon (connected on first use, kept).
    async fn own(&self) -> Result<HostConn, CtlError> {
        let mut g = self.conn.lock().await;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let connector: DynConnector = Arc::new(LocalConnector { socket: Some(self.daemon_socket.clone()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts { client_name: "mmux-fleetctl".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_secs(2)), ..Default::default() };
        let c = tokio::time::timeout(CALL_TIMEOUT, HostConn::connect("fleetctl-local", connector, ui, opts))
            .await
            .map_err(|_| CtlError::Unreachable("local daemon".into()))?
            .map_err(|f| CtlError::Other(format!("local daemon: {f}")))?;
        tracing::debug!(socket = %self.daemon_socket.display(), "fleetctl: connected to the local daemon (bus link)");
        *g = Some(c.clone());
        Ok(c)
    }

    fn mark(&self, node: &str, ok: bool) {
        let mut s = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if ok {
            s.insert(node.to_owned());
        } else {
            s.remove(node);
        }
    }
}

#[async_trait]
impl FleetLink for BusLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        let own = self.own().await?;
        let p = BusPublishParams {
            topic: topics::for_method(method),
            kind: BusKind::Request,
            to: Some(node.to_owned()),
            data: { let mut d = json_to_value(&params)?; if let Value::Map(kv) = &mut d { for (_, v) in kv.iter_mut().filter(|(k, _)| k.as_str() == Some("bytes")) { if let Value::Array(a) = v { *v = Value::Binary(a.iter().filter_map(|x| x.as_u64().map(|b| b as u8)).collect()); } } } d }, // f38: byte arrays (bundle.put chunks) as msgpack bin, not int arrays (~1.5x, a 192 KiB chunk broke MAX_BUS_DATA)
            timeout_ms: CALL_TIMEOUT.as_millis() as u64,
            ..Default::default()
        };
        let r = tokio::time::timeout(CALL_TIMEOUT + Duration::from_secs(1), own.call::<m::BusPublish>(&p)).await;
        let r = match r {
            Ok(Ok(r)) => Ok(r.reply.map(|v| value_to_json(&v)).unwrap_or(serde_json::Value::Null)),
            Ok(Err(e)) => Err(conn_err(node, e)),
            Err(_) => Err(CtlError::Unreachable(node.to_owned())),
        };
        // an error may come from the hub (no route, relay down): only a reply counts
        if let Err(e) = &r {
            tracing::debug!(%node, req = method, err = %e, "fleetctl: bus call failed");
        }
        self.mark(node, r.is_ok());
        r
    }

    /// Nodes the last bus call reached.
    fn reachable(&self) -> BTreeSet<String> { self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone() }
}

// ------------------------------------------------------------------ multi

/// Direct first, then Bus.
pub struct MultiLink {
    pub direct: Arc<DirectLink>,
    pub bus: Arc<BusLink>,
}

#[async_trait]
impl FleetLink for MultiLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError> {
        if self.direct.reachable().contains(node) {
            match self.direct.call(node, method, params.clone()).await {
                Err(CtlError::Unreachable(_)) => {}
                other => return other,
            }
        }
        self.bus.call(node, method, params).await
    }

    fn reachable(&self) -> BTreeSet<String> {
        let mut r = self.direct.reachable();
        r.extend(self.bus.reachable());
        r
    }
}
