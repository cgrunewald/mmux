//! Accept mode (CONTRACTS §0 planner 2–3, §5.2, §9.8 `[[hub]]`; bead f21): a
//! hub is a [`Relay`] whose [`Nodes`] are the daemons that dialed in over
//! authenticated link sessions.
//!
//! ```text
//!  WsListener ─► SessionServer (RosterAuth) ─► AcceptNodes (HostConn per node, link_kind = Ws)
//!                                                └─► Relay::start(.., hub node name) ◄─ fleet docs from the local daemon
//! ```

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use mmux_core::conn::HostConn;
use tokio::sync::watch;

use crate::{
    nodes::{LinkKind, Nodes},
    Relay,
};

/// The nodes of an accept-mode hub.
#[derive(Clone)]
pub struct AcceptNodes {
    inner: Arc<AcceptInner>,
}

struct AcceptInner {
    nodes: Mutex<BTreeMap<String, (HostConn, LinkKind)>>,
    local: Mutex<Option<String>>,
    gen: watch::Sender<u64>,
}

impl Default for AcceptNodes {
    fn default() -> Self { Self::new() }
}

impl AcceptNodes {
    pub fn new() -> AcceptNodes { AcceptNodes { inner: Arc::new(AcceptInner { nodes: Mutex::new(BTreeMap::new()), local: Mutex::new(None), gen: watch::channel(0).0 }) } }

    /// An authenticated session for `name` arrived (or replaced its old one).
    pub fn insert(&self, name: &str, conn: HostConn, kind: LinkKind) {
        // stub: f21 (reuse the HostConn and swap its stream on resume-lost)
        self.inner.nodes.lock().unwrap().insert(name.to_owned(), (conn, kind));
        self.inner.gen.send_modify(|g| *g += 1);
    }

    pub fn remove(&self, name: &str) {
        if self.inner.nodes.lock().unwrap().remove(name).is_some() {
            self.inner.gen.send_modify(|g| *g += 1);
        }
    }

    /// The hub box's own daemon.
    pub fn set_local(&self, name: &str) {
        *self.inner.local.lock().unwrap() = (!name.is_empty()).then(|| name.to_owned());
        self.inner.gen.send_modify(|g| *g += 1);
    }
}

impl Nodes for AcceptNodes {
    fn get(&self, name: &str) -> Option<HostConn> { self.inner.nodes.lock().unwrap().get(name).map(|(c, _)| c.clone()) }
    fn names(&self) -> Vec<String> { self.inner.nodes.lock().unwrap().keys().cloned().collect() }
    fn local(&self) -> Option<String> { self.inner.local.lock().unwrap().clone() }
    fn changed(&self) -> watch::Receiver<u64> { self.inner.gen.subscribe() }
    fn link_kind(&self, name: &str) -> LinkKind { self.inner.nodes.lock().unwrap().get(name).map_or(LinkKind::Ws, |(_, k)| *k) }
}

/// TLS of the hub listener.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HubTls {
    Files {
        cert: PathBuf,
        key: PathBuf,
    },
    /// rcgen self-signed, persisted in this dir.
    SelfSigned(PathBuf),
    /// `ws://` (loopback tests only).
    #[default]
    Plain,
}

/// `mmux hub run` / `[[hub]]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HubConfig {
    pub fabric: String,
    /// `wss://0.0.0.0:8443/bus`.
    pub listen: String,
    pub tls: HubTls,
    /// The hub box's own daemon socket.
    pub local_socket: Option<PathBuf>,
    pub state_dir: PathBuf,
}

/// A running hub.
pub struct Hub {
    pub relay: Relay,
    pub nodes: AcceptNodes,
    /// The bound URL (`wss://127.0.0.1:54321/bus`).
    pub url: String,
    /// The cert pin (`sha256:<hex>`), if TLS.
    pub fingerprint: Option<String>,
}

/// Starting a hub failed.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("not implemented yet ({0})")]
    NotImplemented(&'static str),
    #[error("{0}")]
    Other(String),
}

impl Hub {
    /// Bind the listener and start routing. Must be called inside a tokio runtime.
    pub async fn start(cfg: HubConfig) -> Result<Hub, HubError> {
        // stub: f21 (WsListener + SessionServer + RosterAuth + Relay::start + fleet docs from the local daemon)
        let _ = cfg;
        Err(HubError::NotImplemented("f21"))
    }
}
