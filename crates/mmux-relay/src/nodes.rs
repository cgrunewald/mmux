//! Which daemons the relay can reach (docs/relay.html "How a message moves").
//!
//! The app implements [`Nodes`] over its live hosts (mmux-ffi); tests and the
//! headless `mmux relay` use [`StaticNodes`]. The Mac's own daemon is a node
//! like any other; [`Nodes::local`] names it (policy alias `mac`).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use mmux_core::conn::HostConn;
use tokio::sync::watch;

/// How a node's connection reached this relay (CONTRACTS §5.5, §6.3.3): the
/// signature rule depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LinkKind {
    /// The Mac dialed the daemon over ssh / QUIC (today's path; unsigned messages accepted).
    #[default]
    RelayMac,
    /// The daemon dialed a hub over WebSocket (accept mode).
    Ws,
    /// The daemon dialed through a custom link driver.
    Driver,
}

/// The set of daemons the relay routes between.
pub trait Nodes: Send + Sync + 'static {
    /// The connection to node `name`, if known (it may be reconnecting).
    fn get(&self, name: &str) -> Option<HostConn>;
    /// Every known node name.
    fn names(&self) -> Vec<String>;
    /// The Mac's own node; policy alias `mac`.
    fn local(&self) -> Option<String>;
    /// Bumps whenever the set (or the local node) changes.
    fn changed(&self) -> watch::Receiver<u64>;
    /// How node `name` is connected; every node of a Mac relay is [`LinkKind::RelayMac`].
    fn link_kind(&self, name: &str) -> LinkKind {
        let _ = name;
        LinkKind::RelayMac
    }
}

/// A hand-managed [`Nodes`]: `insert`, `remove`, `set_local`. Cheap to clone.
#[derive(Clone)]
pub struct StaticNodes {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Mutex<BTreeMap<String, HostConn>>,
    local: Mutex<Option<String>>,
    gen: watch::Sender<u64>,
}

impl Default for StaticNodes {
    fn default() -> Self { Self::new() }
}

impl StaticNodes {
    pub fn new() -> Self {
        Self { inner: Arc::new(Inner { nodes: Mutex::new(BTreeMap::new()), local: Mutex::new(None), gen: watch::channel(0).0 }) }
    }

    fn bump(&self) { self.inner.gen.send_modify(|g| *g += 1); }

    /// Add or replace node `name`.
    pub fn insert(&self, name: &str, conn: HostConn) {
        self.inner.nodes.lock().unwrap().insert(name.to_owned(), conn);
        self.bump();
    }

    /// Forget node `name` (no-op if unknown).
    pub fn remove(&self, name: &str) {
        let gone = self.inner.nodes.lock().unwrap().remove(name).is_some();
        if gone {
            self.bump();
        }
    }

    /// Name the Mac's own node (`""` = no local node).
    pub fn set_local(&self, name: &str) {
        *self.inner.local.lock().unwrap() = (!name.is_empty()).then(|| name.to_owned());
        self.bump();
    }
}

impl Nodes for StaticNodes {
    fn get(&self, name: &str) -> Option<HostConn> { self.inner.nodes.lock().unwrap().get(name).cloned() }
    fn names(&self) -> Vec<String> { self.inner.nodes.lock().unwrap().keys().cloned().collect() }
    fn local(&self) -> Option<String> { self.inner.local.lock().unwrap().clone() }
    fn changed(&self) -> watch::Receiver<u64> { self.inner.gen.subscribe() }
}
