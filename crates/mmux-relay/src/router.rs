//! [`Relay`]: the public face of the Mac-side relay (docs/relay.html "How a
//! message moves"; harness/CONTRACTS.md "Routing rules").
//!
//! ```text
//!  Nodes ──(each node)──► relay.attach ─► pump conn.events()
//!    bus.outbound(F) ─► in-flight dedupe ─► from := F, to "mac" := local, hops+1 (> MAX_HOPS: drop)
//!       signal  ─► targets = [to] | every attached node ≠ F the policy allows
//!                   └─ to == F (e.g. `to: mac` from the Mac's own daemon): skipped, no echo
//!                   └─ per target: Policy ─► bus.deliver(to) ─► Routed   (denied ─► Denied)
//!                   └─ durable: bus.ack{[id]} to F once every target accepted / refused
//!                      (target offline: no ack, parked until it attaches; F redelivers too)
//!       request ─► Policy ─► bus.deliver(to) ─► bus.reply{ok|err} to F
//!                   denied ─► PermissionDenied · offline ─► RelayDown · late ─► Timeout
//!    relay.accepted ─► Bridges::on_accepted        relay.detached ─► NodeDetached
//! ```
//!
//! One supervisor task watches [`Nodes::changed`] (node add/remove, local
//! node change → policy rebuilt with the new `mac` alias) and runs one node
//! task per name. A node task waits for the node's client, sends
//! `relay.attach`, pumps that node's events and attaches again after every
//! reconnect (the daemon then re-emits its queued durable messages).
//!
//! [`Relay::set_config`] swaps the [`Policy`] atomically (the next routed
//! message sees it), reconfigures bridges and re-syncs push. Events from
//! `bridge.rs` / `push.rs` reach the feed through a forwarding task.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use mmux_core::conn::{Client, ConnError, HostConn};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::{t, Topic},
    methods::m,
    relay::{BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusMsg, BusReplyParams, RelayAttachParams, MAX_HOPS, SIGNAL_TTL_MS},
    Value,
};
use tokio::{sync::broadcast, task::AbortHandle};

use crate::{
    bridge::Bridges,
    exposes,
    feed::{Feed, NodeState, RelayEvent, RelayState},
    fleet::{self, FleetDocs, FleetState},
    nodes::Nodes,
    policy::{Policy, RelayConfig},
    push::Push,
};

/// How long a node task waits for a client before looking again.
const CLIENT_WAIT: Duration = Duration::from_secs(5);
/// Extra time the relay gives a request's `bus.deliver` beyond the request's
/// ttl, so the serving daemon's own `Timeout` is what comes back.
const REQUEST_MARGIN: Duration = Duration::from_secs(1);
/// Durable messages held for offline targets (beyond this the origin's
/// redelivery tick is the only path).
const MAX_PARKED: usize = 4096;

/// The running relay. Cheap to clone.
#[derive(Clone)]
pub struct Relay {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Arc<dyn Nodes>,
    name: String,
    cfg: Mutex<RelayConfig>,
    /// Rebuilt on `set_config` and when the local node changes; shared with bridges.
    policy: Arc<RwLock<Policy>>,
    config_error: Mutex<Option<String>>,
    events: broadcast::Sender<RelayEvent>,
    /// Subscribed before `start` emits anything; the first `events()` call gets it.
    first_events: Mutex<Option<broadcast::Receiver<RelayEvent>>>,
    feed: Mutex<Feed>,
    /// Every node the relay knows, attached or not.
    attached: Mutex<BTreeMap<String, NodeState>>,
    /// Message ids being routed right now (in-flight dedupe).
    inflight: Mutex<HashSet<String>>,
    /// Durable messages whose explicit target was offline: (id, target node) → (origin, msg as received).
    parked: Mutex<HashMap<(String, String), (String, BusMsg)>>,
    /// Fleet docs (role resolution, fleet policy); empty = legacy routing only.
    fleet: RwLock<Arc<FleetState>>,
    bridges: Bridges,
    push: Arc<Push>,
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

    /// The client of an attached node.
    fn client_of(&self, node: &str) -> Option<Client> {
        if !self.is_attached(node) {
            return None;
        }
        self.nodes.get(node).as_ref().and_then(HostConn::client)
    }

    fn rebuild_policy(&self) {
        let local = self.nodes.local();
        let p = Policy::new(&self.cfg.lock().unwrap(), local.as_deref());
        *self.policy.write().unwrap() = p;
        // `local` flags follow the local node.
        for (n, s) in self.attached.lock().unwrap().iter_mut() {
            s.local = local.as_deref() == Some(n.as_str());
        }
        // The local node may have moved to an already-attached node (no
        // attach/detach follows): `mac` bridge endpoints and rules re-resolve.
        self.bridges.recheck();
    }

    /// `mac` names the local node (as in policy); with no local node it is a
    /// literal node name.
    fn resolve(&self, node: &str) -> String {
        match self.nodes.local() {
            Some(l) if node == "mac" => l,
            _ => node.to_owned(),
        }
    }

    // TEST-ONLY negative control (bead 17, scripts/relay-demo.sh): MMUX_RELAY_NEGATIVE=allow-all turns the topic ACL off so the demo's denial step must fail.
    fn allows(&self, from: &str, to: &str, topic: &str) -> bool { std::env::var_os("MMUX_RELAY_NEGATIVE").is_some_and(|v| v == "allow-all") || self.policy.read().unwrap().allows_topic(from, to, topic) }

    fn fleet(&self) -> Arc<FleetState> { self.fleet.read().unwrap().clone() }

    /// `to` of a message → the nodes it goes to: a role target resolves
    /// through the placement (empty: no instance); anything else is itself.
    fn targets_of(&self, msg: &BusMsg, to: &str) -> Vec<String> {
        if to.starts_with(mmux_proto::fleet::ROLE_PREFIX) {
            fleet::resolve_target(&self.fleet(), msg)
        } else {
            vec![to.to_owned()]
        }
    }

    /// Policy for one resolved edge (relay.toml today; + the signed fleet policy: f20).
    fn check(&self, msg: &BusMsg, from: &str, to: &str) -> Result<(), fleet::Deny> { fleet::check(&self.fleet(), msg, from, to, self.allows(from, to, &msg.topic)) }

    fn push_bundles(&self, node: &str) -> Vec<PathBuf> { self.cfg.lock().unwrap().push.get(node).cloned().unwrap_or_default() }

    /// Install `node`'s configured bundles. Runs with an empty list too, so
    /// bundles this relay pushed earlier are removed when they leave `[push]`.
    fn sync_push(&self, node: &str) {
        let bundles = self.push_bundles(node);
        let Some(conn) = self.nodes.get(node) else { return };
        let (push, node) = (self.push.clone(), node.to_owned());
        tokio::spawn(async move { push.sync(&node, &conn, &bundles).await });
    }
}

impl Relay {
    /// Start routing between `nodes` under `cfg`; `name` is the relay's own
    /// name sent in `relay.attach` (`mac`). Must be called inside a tokio runtime.
    pub fn start(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str) -> Relay {
        let (events, first_events) = broadcast::channel(1024);
        // bridge.rs / push.rs emit here; a task forwards into the feed.
        let (side, side_rx) = broadcast::channel(1024);
        let policy = Arc::new(RwLock::new(Policy::new(&cfg, nodes.local().as_deref())));
        let (rules, bridges_n) = (cfg.allow.len(), cfg.bridges.len());
        let specs = cfg.bridges.clone();
        let inner = Arc::new(Inner {
            bridges: Bridges::new(nodes.clone(), policy.clone(), side.clone()),
            push: Arc::new(Push::new(side)),
            nodes,
            name: name.to_owned(),
            cfg: Mutex::new(cfg),
            policy,
            config_error: Mutex::new(None),
            events,
            first_events: Mutex::new(Some(first_events)),
            feed: Mutex::new(Feed::new()),
            attached: Mutex::new(BTreeMap::new()),
            inflight: Mutex::new(HashSet::new()),
            parked: Mutex::new(HashMap::new()),
            fleet: RwLock::new(Arc::new(FleetState::default())),
            tasks: Mutex::new(Vec::new()),
        });
        inner.emit(RelayEvent::ConfigLoaded { rules, bridges: bridges_n });
        inner.bridges.configure(&specs);
        let fwd = tokio::spawn(forward(inner.clone(), side_rx));
        let sup = tokio::spawn(supervise(inner.clone()));
        inner.tasks.lock().unwrap().extend([fwd.abort_handle(), sup.abort_handle()]);
        Relay { inner }
    }

    /// Swap the config (policy, bridges, push) atomically: the next routed
    /// message sees the new policy. Clears `config_error`; emits `ConfigLoaded`.
    pub fn set_config(&self, cfg: RelayConfig) {
        let i = &self.inner;
        let (rules, bridges, specs) = (cfg.allow.len(), cfg.bridges.len(), cfg.bridges.clone());
        *i.cfg.lock().unwrap() = cfg;
        i.rebuild_policy();
        *i.config_error.lock().unwrap() = None;
        i.emit(RelayEvent::ConfigLoaded { rules, bridges });
        i.bridges.configure(&specs);
        exposes::sync(&i.cfg.lock().unwrap(), &i.fleet());
        let attached: Vec<String> = i.attached.lock().unwrap().values().filter(|s| s.attached).map(|s| s.name.clone()).collect();
        for n in attached {
            i.sync_push(&n);
        }
    }

    /// Swap the fleet docs (role resolution, fleet policy); the next routed
    /// message sees them.
    pub fn set_fleet(&self, docs: FleetDocs) {
        let i = &self.inner;
        *i.fleet.write().unwrap() = Arc::new(FleetState::new(docs));
        exposes::sync(&i.cfg.lock().unwrap(), &i.fleet());
    }

    /// The fleet docs in force.
    pub fn fleet(&self) -> FleetDocs { self.inner.fleet().docs.clone() }

    /// The config file failed to load: keep the active config, report it
    /// (`ConfigError`, `state().config_error`) until the next `set_config`.
    pub fn config_error(&self, message: &str) {
        *self.inner.config_error.lock().unwrap() = Some(message.to_owned());
        self.inner.emit(RelayEvent::ConfigError { message: message.to_owned() });
    }

    /// Live events (each also lands in `state().feed`). The first call also gets what `start` emitted
    /// (`ConfigLoaded`, a `Denied` bridge, …): subscribing after `start` returned raced the forward task,
    /// which could deliver those before anyone listened.
    pub fn events(&self) -> broadcast::Receiver<RelayEvent> {
        self.inner.first_events.lock().unwrap().take().unwrap_or_else(|| self.inner.events.subscribe())
    }

    /// Snapshot for the UI.
    pub fn state(&self) -> RelayState {
        let i = &self.inner;
        RelayState {
            nodes: i.attached.lock().unwrap().values().cloned().collect(),
            bridges: i.bridges.state(),
            feed: i.feed.lock().unwrap().entries(),
            rules: i.cfg.lock().unwrap().allow.iter().map(|r| r.text.clone()).collect(),
            config_error: i.config_error.lock().unwrap().clone(),
        }
    }

    /// Close the bridge's active connections; it stays configured but down
    /// until `set_config` / restart.
    pub fn kill_bridge(&self, id: &str) { self.inner.bridges.kill(id); }

    /// Stop every task; nodes are left attached (they see the connection drop).
    pub async fn stop(&self) {
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

/// Forward bridge / push events into the feed + public channel.
async fn forward(inner: Arc<Inner>, mut rx: broadcast::Receiver<RelayEvent>) {
    loop {
        match rx.recv().await {
            Ok(ev) => inner.emit(ev),
            Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!("relay feed lagged {n} bridge/push events"),
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Run one node task per known name; start tasks for names that appear,
/// forget names that go; rebuild the policy (the local node may have changed).
async fn supervise(inner: Arc<Inner>) {
    let mut changed = inner.nodes.changed();
    let mut running: HashMap<String, AbortHandle> = HashMap::new();
    loop {
        inner.rebuild_policy();
        let names = inner.nodes.names();
        let mut gone = Vec::new();
        running.retain(|n, h| {
            let known = names.contains(n);
            if !known {
                gone.push(n.clone());
            }
            if !known || h.is_finished() {
                h.abort();
                return false;
            }
            true
        });
        for n in gone {
            let was = inner.attached.lock().unwrap().remove(&n).is_some_and(|s| s.attached);
            if was {
                inner.bridges.on_node_detached(&n);
                inner.emit(RelayEvent::NodeDetached { node: n });
            }
        }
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
        let queued = match client.call::<m::RelayAttach>(&RelayAttachParams { relay: inner.name.clone(), node: name.clone(), ..Default::default() }).await {
            Ok(r) => r.queued,
            Err(e) => {
                tracing::warn!(node = %name, "relay.attach: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        inner.set_attached(&name, true, queued);
        inner.emit(RelayEvent::NodeAttached { node: name.clone(), queued });
        inner.bridges.on_node_attached(&name);
        inner.sync_push(&name);
        unpark(&inner, &name);
        let replaced = pump(&inner, &name, &client, &mut events).await;
        inner.set_attached(&name, false, 0);
        inner.bridges.on_node_detached(&name);
        inner.emit(RelayEvent::NodeDetached { node: name.clone() });
        if replaced {
            // Another relay took this daemon over: do not fight it on this connection.
            client.closed().await;
        }
    }
}

/// Route the durable messages parked for `node`.
fn unpark(inner: &Arc<Inner>, node: &str) {
    let due: Vec<(String, BusMsg)> = {
        let mut p = inner.parked.lock().unwrap();
        let keys: Vec<(String, String)> = p.keys().filter(|(_, to)| to == node).cloned().collect();
        keys.into_iter().filter_map(|k| p.remove(&k)).collect()
    };
    for (from, mut msg) in due {
        msg.to = Some(node.to_owned()); // a parked role target goes to the node it was parked for
        tokio::spawn(route(inner.clone(), from, msg));
    }
}

/// Route `bus.outbound` from `client` until it closes (`false`) or another
/// relay replaces us (`true`).
async fn pump(inner: &Arc<Inner>, name: &str, client: &Client, events: &mut broadcast::Receiver<mmux_proto::Event>) -> bool {
    loop {
        let ev = tokio::select! {
            _ = client.closed() => return false,
            ev = events.recv() => ev,
        };
        match ev {
            Ok(e) if e.topic == t::BusOutbound::NAME => match e.decode::<t::BusOutbound>() {
                Ok(msg) => {
                    tokio::spawn(route(inner.clone(), name.to_owned(), msg));
                }
                Err(err) => tracing::warn!(node = %name, "bad bus.outbound: {err}"),
            },
            Ok(e) if e.topic == t::RelayAccepted::NAME => match e.decode::<t::RelayAccepted>() {
                Ok(acc) => inner.bridges.on_accepted(name, acc),
                Err(err) => tracing::warn!(node = %name, "bad relay.accepted: {err}"),
            },
            Ok(e) if e.topic == t::RelayDetached::NAME => {
                tracing::warn!(node = %name, "another relay attached to this node");
                return true;
            }
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!(node = %name, "relay lagged {n} events"),
            Err(broadcast::error::RecvError::Closed) => return false,
        }
    }
}

/// Removes an id from the in-flight set when its route finishes.
struct InFlight(Arc<Inner>, String);

impl Drop for InFlight {
    fn drop(&mut self) { self.0.inflight.lock().unwrap().remove(&self.1); }
}

/// One `bus.outbound` from node `from` (in-flight dedupe, then [`route_msg`]).
async fn route(inner: Arc<Inner>, from: String, msg: BusMsg) {
    if !inner.inflight.lock().unwrap().insert(msg.id.clone()) {
        tracing::debug!(id = %msg.id, "already routing; duplicate dropped");
        return;
    }
    let _guard = InFlight(inner.clone(), msg.id.clone());
    route_msg(&inner, &from, msg).await;
}

fn routed(msg: &BusMsg, to: &str, ok: bool, ms: u32, error: Option<String>) -> RelayEvent {
    RelayEvent::Routed { id: msg.id.clone(), topic: msg.topic.clone(), kind: msg.kind, from: msg.from.clone(), to: to.to_owned(), ok, ms, error }
}

fn denied(inner: &Inner, msg: &BusMsg, to: &str) {
    inner.emit(RelayEvent::Denied {
        id: msg.id.clone(),
        from: msg.from.clone(),
        to: to.to_owned(),
        what: format!("topic:{}", msg.topic),
        allow_hint: Policy::allow_hint_topic(&msg.from, to, &msg.topic),
    });
}

fn ms_since(t: Instant) -> u32 { t.elapsed().as_millis().min(u32::MAX as u128) as u32 }

fn rpc(code: ErrorCode, message: impl Into<String>) -> RpcError { RpcError::new(code, message) }

/// `bus.deliver` on `client`, bounded by `limit`; transport failures as RPC errors.
async fn deliver(client: &Client, msg: &BusMsg, limit: Duration) -> Result<BusDeliverResult, RpcError> {
    let to = msg.to.as_deref().unwrap_or("target");
    match tokio::time::timeout(limit, client.call::<m::BusDeliver>(&BusDeliverParams { msg: msg.clone() })).await {
        Ok(Ok(r)) => Ok(r),
        Ok(Err(ConnError::Rpc(e))) => Err(e),
        Ok(Err(ConnError::Timeout(_))) | Err(_) => Err(rpc(ErrorCode::Timeout, format!("{to} did not answer within {} ms", limit.as_millis()))),
        Ok(Err(ConnError::Closed(why))) => Err(rpc(ErrorCode::RelayDown, format!("connection to {to} closed: {why}"))),
        Ok(Err(e)) => Err(rpc(ErrorCode::Internal, e.to_string())),
    }
}

/// A delivery error the origin should not retry (durable ack anyway).
fn terminal(e: &RpcError) -> bool { !matches!(e.code, ErrorCode::Busy | ErrorCode::RelayDown | ErrorCode::Timeout | ErrorCode::Internal) }

/// `bus.reply` to the origin (its waiter may be gone: ignored).
async fn reply(inner: &Inner, from: &str, id: &str, r: Result<Value, RpcError>) {
    let Some(c) = inner.client_of(from) else { return };
    let (ok, err) = match r {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    if let Err(e) = c.call::<m::BusReply>(&BusReplyParams { id: id.to_owned(), ok, err }).await {
        tracing::debug!(%id, %from, "bus.reply failed: {e}");
    }
}

/// `bus.ack{[id]}` to the origin.
async fn ack(inner: &Inner, from: &str, id: &str) {
    inner.parked.lock().unwrap().retain(|(pid, _), _| pid != id);
    let Some(c) = inner.client_of(from) else { return };
    if let Err(e) = c.call::<m::BusAck>(&BusAckParams { ids: vec![id.to_owned()] }).await {
        tracing::debug!(%id, %from, "bus.ack failed: {e}");
    }
}

async fn route_msg(inner: &Arc<Inner>, from: &str, mut received: BusMsg) {
    // `to: "mac"` = the local node (parked copies keep the resolved name so
    // `unpark` finds them when that node attaches).
    received.to = received.to.map(|t| inner.resolve(&t));
    let mut msg = received.clone();
    msg.from = from.to_owned(); // the relay is authoritative for `from`
    msg.hops = msg.hops.saturating_add(1);
    let request = msg.kind == BusKind::Request;
    let durable = msg.durable && !request;
    let to = msg.to.clone().unwrap_or_default();

    if msg.hops > MAX_HOPS {
        let why = format!("dropped: more than {MAX_HOPS} hops");
        inner.emit(routed(&msg, &to, false, 0, Some(why.clone())));
        if request {
            reply(inner, from, &msg.id, Err(rpc(ErrorCode::InvalidParams, why))).await;
        } else if durable {
            ack(inner, from, &msg.id).await; // terminal: redelivering would loop again
        }
        return;
    }
    if durable && msg.sent_ms.saturating_add(msg.effective_ttl_ms()) < crate::now_ms() {
        inner.emit(routed(&msg, &to, false, 0, Some("expired".into())));
        ack(inner, from, &msg.id).await;
        return;
    }
    if request {
        return route_request(inner, from, msg).await;
    }

    let explicit = msg.to.is_some();
    let targets: Vec<String> = match &msg.to {
        // `role:<app>/<role>`: every placed instance (CONTRACTS §6.2.2)
        Some(t) => {
            let ts = inner.targets_of(&msg, t);
            if ts.is_empty() {
                inner.emit(routed(&msg, t, false, 0, Some(format!("{}: no instance", mmux_proto::fleet::reason::NO_INSTANCE))));
            }
            ts
        }
        // Broadcast: only edges the policy allows (no Denied per skipped node).
        None => inner.nodes.names().into_iter().filter(|n| n != from && inner.is_attached(n) && inner.allows(from, n, &msg.topic)).collect(),
    };
    let msg = Arc::new(msg);
    let mut all_done = true;
    let mut set = tokio::task::JoinSet::new();
    for to in targets {
        if to == from && msg.local_done {
            // No echo: the origin already dispatched this copy locally (the Mac's
            // daemon sending `agent.state` to `mac`). Durable: counts as done.
            // Without `local_done` (e.g. `mmux signal X --to mac` on the Mac's own
            // daemon) the origin gets it back like any other target.
            tracing::debug!(id = %msg.id, %from, "signal to its own origin: not echoed back");
            continue;
        }
        if explicit && inner.check(&msg, from, &to).is_err() {
            denied(inner, &msg, &to); // terminal for durable
            continue;
        }
        let Some(client) = inner.client_of(&to) else {
            let why = if inner.nodes.get(&to).is_some() { format!("{to} is not connected") } else { format!("unknown node {to}") };
            inner.emit(routed(&msg, &to, false, 0, Some(why)));
            if durable {
                let mut p = inner.parked.lock().unwrap();
                if p.len() < MAX_PARKED {
                    p.insert((msg.id.clone(), to.clone()), (from.to_owned(), received.clone()));
                }
                all_done = false; // the origin redelivers; the target gets it on attach
            }
            continue;
        };
        let (inner, msg) = (inner.clone(), msg.clone());
        set.spawn(async move {
            let started = Instant::now();
            let r = deliver(&client, &msg, Duration::from_millis(msg.effective_ttl_ms().min(SIGNAL_TTL_MS))).await;
            let ms = ms_since(started);
            let done = match &r {
                Ok(_) => true,
                Err(e) => {
                    tracing::debug!(id = %msg.id, from = %msg.from, %to, "deliver failed: {e:?}");
                    terminal(e)
                }
            };
            inner.emit(routed(&msg, &to, r.is_ok(), ms, r.err().map(|e| e.message)));
            done
        });
    }
    while let Some(r) = set.join_next().await {
        all_done &= r.unwrap_or(false);
    }
    if durable && all_done {
        ack(inner, from, &msg.id).await;
    }
}

/// A request: exactly one target; the outcome always goes back as `bus.reply`.
async fn route_request(inner: &Arc<Inner>, from: &str, msg: BusMsg) {
    let Some(target) = msg.to.clone().filter(|t| !t.is_empty()) else {
        inner.emit(routed(&msg, "", false, 0, Some("a request needs `to`".into())));
        return reply(inner, from, &msg.id, Err(rpc(ErrorCode::InvalidParams, "a request needs `to`"))).await;
    };
    if let Some(r) = crate::streams::intercept(from, &msg).await {
        inner.emit(routed(&msg, &target, r.is_ok(), 0, r.as_ref().err().map(|e| e.message.clone())));
        return reply(inner, from, &msg.id, r).await;
    }
    // a role target: the first attached instance in resolve order (CONTRACTS §6.2.2)
    let candidates = inner.targets_of(&msg, &target);
    let Some(to) = candidates.iter().find(|n| inner.is_attached(n)).or(candidates.first()).cloned() else {
        let why = format!("no instance of {target}");
        inner.emit(routed(&msg, &target, false, 0, Some(why.clone())));
        return reply(inner, from, &msg.id, Err(mmux_proto::fleet::fleet_error(ErrorCode::NotFound, mmux_proto::fleet::reason::NO_INSTANCE, why))).await;
    };
    if inner.check(&msg, from, &to).is_err() {
        denied(inner, &msg, &to);
        let hint = Policy::allow_hint_topic(from, &to, &msg.topic);
        return reply(inner, from, &msg.id, Err(rpc(ErrorCode::PermissionDenied, format!("relay policy denies {from} -> {to} topic:{}; {hint}", msg.topic)))).await;
    }
    let Some(client) = inner.client_of(&to) else {
        let why = format!("{to} is not connected");
        inner.emit(routed(&msg, &to, false, 0, Some(why.clone())));
        return reply(inner, from, &msg.id, Err(rpc(ErrorCode::RelayDown, why))).await;
    };
    let started = Instant::now();
    let r = deliver(&client, &msg, Duration::from_millis(msg.effective_ttl_ms()) + REQUEST_MARGIN).await;
    let ms = ms_since(started);
    match r {
        Ok(res) if res.duplicate => {
            // Already served under this id (the first route replied).
            inner.emit(routed(&msg, &to, true, ms, Some("duplicate".into())));
        }
        Ok(res) => {
            inner.emit(routed(&msg, &to, true, ms, None));
            reply(inner, from, &msg.id, Ok(res.reply.unwrap_or(Value::Nil))).await;
        }
        Err(e) => {
            inner.emit(routed(&msg, &to, false, ms, Some(e.message.clone())));
            reply(inner, from, &msg.id, Err(e)).await;
        }
    }
}
