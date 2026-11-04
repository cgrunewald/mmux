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
//! One supervisor task watches [`Nodes::changed`] and runs one node task per
//! name. A node task waits for the node's client, sends `relay.attach`, pumps
//! that node's events and attaches again after every reconnect.
//!
//! Today (bead 02, skeleton): signals only, **allow-all placeholder policy**,
//! `from` overwritten, `hops` bounded, `Routed` per delivery. Bead 09 adds the
//! real [`crate::Policy`] (Denied), requests (`bus.reply`), durable acks,
//! in-flight dedupe, bridges and push.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mmux_core::conn::{Client, HostConn};
use mmux_proto::{
    events::{t, Topic},
    methods::m,
    relay::{BusDeliverParams, BusMsg, RelayAttachParams, MAX_HOPS},
};
use tokio::{sync::broadcast, task::AbortHandle};

use crate::{
    feed::{Feed, NodeState, RelayEvent, RelayState},
    nodes::Nodes,
    policy::RelayConfig,
};

/// How long a node task waits for a client before looking again.
const CLIENT_WAIT: Duration = Duration::from_secs(5);

/// The running relay. Cheap to clone.
#[derive(Clone)]
pub struct Relay {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Arc<dyn Nodes>,
    name: String,
    cfg: Mutex<RelayConfig>,
    events: broadcast::Sender<RelayEvent>,
    feed: Mutex<Feed>,
    /// Every node the relay knows, attached or not.
    attached: Mutex<BTreeMap<String, NodeState>>,
    /// Supervisor + node tasks (aborted by `stop`).
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Inner {
    fn emit(&self, ev: RelayEvent) {
        self.feed.lock().unwrap().push(crate::now_ms(), ev.clone());
        let _ = self.events.send(ev);
    }

    fn set_attached(&self, node: &str, attached: bool, queued: u32) {
        let local = self.nodes.local().as_deref() == Some(node);
        let mut a = self.attached.lock().unwrap();
        a.insert(node.to_owned(), NodeState { name: node.to_owned(), attached, queued, local });
    }

    fn is_attached(&self, node: &str) -> bool { self.attached.lock().unwrap().get(node).is_some_and(|s| s.attached) }

    /// Placeholder policy (bead 09 replaces it with `Policy::allows_topic`).
    fn allows(&self, _from: &str, _to: &str, _topic: &str) -> bool { true }
}

impl Relay {
    /// Start routing between `nodes` under `cfg`; `name` is the relay's own
    /// name sent in `relay.attach` (`mac`). Must be called inside a tokio runtime.
    pub fn start(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str) -> Relay {
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            nodes,
            name: name.to_owned(),
            cfg: Mutex::new(cfg),
            events,
            feed: Mutex::new(Feed::new()),
            attached: Mutex::new(BTreeMap::new()),
            tasks: Mutex::new(Vec::new()),
        });
        let sup = tokio::spawn(supervise(inner.clone()));
        inner.tasks.lock().unwrap().push(sup.abort_handle());
        Relay { inner }
    }

    /// Swap the config (policy, bridges, push) atomically.
    pub fn set_config(&self, cfg: RelayConfig) {
        *self.inner.cfg.lock().unwrap() = cfg; // bead 09: rebuild the policy, emit ConfigLoaded
    }

    /// Live events (each also lands in `state().feed`).
    pub fn events(&self) -> broadcast::Receiver<RelayEvent> { self.inner.events.subscribe() }

    /// Snapshot for the UI.
    pub fn state(&self) -> RelayState {
        RelayState {
            nodes: self.inner.attached.lock().unwrap().values().cloned().collect(),
            bridges: Vec::new(), // bead 11
            feed: self.inner.feed.lock().unwrap().entries(),
            rules: self.inner.cfg.lock().unwrap().allow.iter().map(|r| r.text.clone()).collect(),
            config_error: None, // bead 09
        }
    }

    /// Close the bridge's active connections; it stays configured but down
    /// until `set_config` / restart.
    pub fn kill_bridge(&self, _id: &str) {
        // bead 11
    }

    /// Stop every task; nodes are left attached (they see the connection drop).
    pub async fn stop(&self) {
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

/// Run one node task per known name; start tasks for names that appear.
async fn supervise(inner: Arc<Inner>) {
    let mut changed = inner.nodes.changed();
    let mut running: HashMap<String, AbortHandle> = HashMap::new();
    loop {
        let names = inner.nodes.names();
        running.retain(|n, h| {
            let keep = names.contains(n) && !h.is_finished();
            if !keep {
                h.abort();
            }
            keep
        });
        for n in names {
            if let std::collections::hash_map::Entry::Vacant(e) = running.entry(n) {
                let h = tokio::spawn(node_task(inner.clone(), e.key().clone())).abort_handle();
                inner.tasks.lock().unwrap().push(h.clone());
                e.insert(h);
            }
        }
        if changed.changed().await.is_err() {
            return;
        }
    }
}

/// Attach to `name`, pump its events, re-attach after each reconnect.
async fn node_task(inner: Arc<Inner>, name: String) {
    loop {
        let Some(conn) = inner.nodes.get(&name) else { return };
        // Subscribe before attaching so no `bus.outbound` is missed.
        let mut events = conn.events();
        let client = match conn.wait_client(CLIENT_WAIT).await {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(500)).await; // failed host: don't spin
                continue;
            }
        };
        let queued = match client.call::<m::RelayAttach>(&RelayAttachParams { relay: inner.name.clone(), node: name.clone() }).await {
            Ok(r) => r.queued,
            Err(e) => {
                tracing::warn!(node = %name, "relay.attach: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        inner.set_attached(&name, true, queued);
        inner.emit(RelayEvent::NodeAttached { node: name.clone(), queued });
        pump(&inner, &name, &client, &mut events).await;
        inner.set_attached(&name, false, 0);
        inner.emit(RelayEvent::NodeDetached { node: name.clone() });
    }
}

/// Route `bus.outbound` from `client` until it closes.
async fn pump(inner: &Arc<Inner>, name: &str, client: &Client, events: &mut broadcast::Receiver<mmux_proto::Event>) {
    loop {
        let ev = tokio::select! {
            _ = client.closed() => return,
            ev = events.recv() => ev,
        };
        match ev {
            Ok(e) if e.topic == t::BusOutbound::NAME => match e.decode::<t::BusOutbound>() {
                Ok(msg) => {
                    tokio::spawn(route(inner.clone(), name.to_owned(), msg));
                }
                Err(err) => tracing::warn!(node = %name, "bad bus.outbound: {err}"),
            },
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!(node = %name, "relay lagged {n} events"),
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// One `bus.outbound` from node `from`: overwrite `from`, bound hops, deliver.
async fn route(inner: Arc<Inner>, from: String, mut msg: BusMsg) {
    msg.from = from.clone(); // the relay is authoritative for `from`
    msg.hops = msg.hops.saturating_add(1);
    let routed = |to: &str, ok: bool, ms: u32, error: Option<String>, msg: &BusMsg| RelayEvent::Routed {
        id: msg.id.clone(),
        topic: msg.topic.clone(),
        kind: msg.kind,
        from: msg.from.clone(),
        to: to.to_owned(),
        ok,
        ms,
        error,
    };
    if msg.hops > MAX_HOPS {
        let to = msg.to.clone().unwrap_or_default();
        inner.emit(routed(&to, false, 0, Some(format!("dropped: more than {MAX_HOPS} hops")), &msg));
        return;
    }
    let targets: Vec<String> = match &msg.to {
        Some(t) => vec![t.clone()],
        None => inner.nodes.names().into_iter().filter(|n| *n != from && inner.is_attached(n)).collect(),
    };
    for to in targets {
        if !inner.allows(&from, &to, &msg.topic) {
            continue; // bead 09: Denied
        }
        let started = Instant::now();
        let r = match inner.nodes.get(&to).as_ref().and_then(HostConn::client) {
            None => Err(format!("{to} is not connected")),
            Some(c) => c.call::<m::BusDeliver>(&BusDeliverParams { msg: msg.clone() }).await.map(|_| ()).map_err(|e| e.to_string()),
        };
        let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        if let Err(e) = &r {
            tracing::debug!(id = %msg.id, %from, %to, "deliver failed: {e}");
        }
        inner.emit(routed(&to, r.is_ok(), ms, r.err(), &msg));
    }
}
