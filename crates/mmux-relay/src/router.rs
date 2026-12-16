//! [`Relay`]: the public face of the Mac-side relay (docs/relay.html "How a
//! message moves"; harness/CONTRACTS.md "Routing rules").
//!
//! ```text
//!  Nodes ──(each node)──► relay.attach ─► pump conn.events()
//!    bus.outbound(F) ─► in-flight dedupe ─► (CONTRACTS §6.7, in this order)
//!       route ∋ this relay: drop (loop) ─► hops+1 (> MAX_HOPS: drop) ─► expiry
//!       ─► signature (fleet::verify_arrival by F's LinkKind: from := F | the verified signer)
//!       ─► to "mac" := local ─► role:<app>/<role> → placement (pv newer: wait ≤ 2 s)
//!       ─► route += this relay
//!       signal  ─► targets = [to] | every instance of a role | every attached node ≠ F the policy allows
//!                   └─ to == F (e.g. `to: mac` from the Mac's own daemon): skipped, no echo
//!                   └─ per target: relay.toml OR fleet policy ─► bus.deliver(to) ─► Routed   (denied ─► Denied{reason})
//!                   └─ durable: bus.ack{[id]} to F once every target accepted / refused
//!                      (target offline: no ack, parked until it attaches; F redelivers too;
//!                       a parked role copy is re-resolved when it unparks or the placement changes)
//!       request ─► first attached instance ─► policy ─► bus.deliver(to) ─► bus.reply{ok|err} to F
//!                   denied ─► PermissionDenied · offline ─► RelayDown · late ─► Timeout
//!       gateways (f23, gateway.rs): a target not attached here and outside this hub's fabric
//!                   ─► next hop (network doc) ─► bus.forward{msg as signed, fabric} on the gateway
//!                   ─► its BusDeliverResult is the delivery result (requests: bus.reply to F;
//!                      durable: ack F only when it returns ok) ─► Routed{via: gateway}
//!                   unsigned ─► unsigned · no path ─► no_route · gateway already on route ─► loop
//!       arrival ≠ signed from: only a gateway onto this hub's fabric for that origin (else bad_signature)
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

use mmux_proto::fleet::{fleet_error, m as fm, reason, BusForwardParams};

use mmux_core::conn::{Client, ConnError, HostConn};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::{t, Topic},
    methods::m,
    relay::{BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusMsg, BusReplyParams, RelayAttachParams, MAX_HOPS, SIGNAL_TTL_MS},
    Value,
};
use tokio::{
    sync::{broadcast, watch},
    task::AbortHandle,
};

use crate::{
    bridge::Bridges,
    exposes,
    feed::{Feed, NodeState, RelayEvent, RelayState},
    fleet::{self, Deny, FleetDocs, FleetState, FleetVersions},
    gateway::{self, GatewayHop},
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
/// How long a role message whose `pv` is newer than the held placement waits
/// for `set_fleet` before `Busy stale_placement` (CONTRACTS §6.2.4).
const PV_WAIT: Duration = Duration::from_secs(2);

/// The network doc as a hub sees it (f23).
struct HubTopology {
    topo: mmux_fleet::Topology,
    /// Fabrics this relay is the hub of ([`gateway::hub_fabrics`]).
    mine: Vec<String>,
}

/// The running relay. Cheap to clone.
#[derive(Clone)]
pub struct Relay {
    inner: Arc<Inner>,
}

pub(crate) struct Inner { // f24: pub(crate) for streams::intercept
    pub(crate) nodes: Arc<dyn Nodes>, // f24
    name: String,
    /// The fabric sent in `relay.attach` (`""` = the legacy Mac relay, fabric `default`).
    fabric: String,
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
    /// Durable messages whose explicit target was offline: (id, target node) →
    /// (arrival node, msg exactly as received: signed fields untouched).
    parked: Mutex<HashMap<(String, String), (String, BusMsg)>>,
    /// Fleet docs (role resolution, fleet policy); empty = legacy routing only.
    fleet: RwLock<Arc<FleetState>>,
    /// Bumped by every `set_fleet` (role messages waiting on a newer `pv`).
    fleet_gen: watch::Sender<u64>,
    /// The network topology + the fabrics this relay is the hub of (f23
    /// gateways); `None` without both a network and a roster doc.
    topology: RwLock<Option<Arc<HubTopology>>>,
    bridges: Bridges,
    exposes: exposes::Exposes, // f25: app-owned expose bridges
    pub(crate) streams: crate::streams::Streams, // f24: app streams (splices, per-instance counts)
    push: Arc<Push>,
    /// Supervisor + node tasks (aborted by `stop`).
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Inner {
    pub(crate) fn emit(&self, ev: RelayEvent) { // f24: pub(crate)
        self.feed.lock().unwrap().push(crate::now_ms(), ev.clone());
        let _ = self.events.send(ev);
    }

    fn set_attached(&self, node: &str, attached: bool, queued: u32) {
        let local = self.nodes.local().as_deref() == Some(node);
        let mut a = self.attached.lock().unwrap();
        a.insert(node.to_owned(), NodeState { name: node.to_owned(), attached, queued, local });
    }

    pub(crate) fn is_attached(&self, node: &str) -> bool { self.attached.lock().unwrap().get(node).is_some_and(|s| s.attached) } // f24: pub(crate)

    /// The client of an attached node.
    pub(crate) fn client_of(&self, node: &str) -> Option<Client> { // f24: pub(crate)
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
        self.exposes.recheck();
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

    fn topology(&self) -> Option<Arc<HubTopology>> { self.topology.read().unwrap().clone() }

    /// Did `msg` already pass this relay? When the arrival node is this
    /// relay's own machine acting as gateway (the Mac: hub "mac" and gateway
    /// "mac"), the route's last entry is that gateway hop, not this relay (f23).
    fn looped(&self, msg: &BusMsg, arrival: &str) -> bool {
        let mut route = msg.route.as_slice();
        if arrival == self.name && route.last().is_some_and(|r| r == arrival) {
            route = &route[..route.len() - 1];
        }
        route.contains(&self.name)
    }

    /// Rebuild [`HubTopology`] from the held network + roster docs.
    fn rebuild_topology(&self) {
        let st = self.fleet();
        let t = match (&st.docs.network, &st.docs.roster) {
            (Some((_, net)), Some((_, roster))) => {
                let topo = mmux_fleet::Topology::build(net, roster);
                let mine = gateway::hub_fabrics(&topo, &self.name, &self.fabric);
                Some(Arc::new(HubTopology { topo, mine }))
            }
            _ => None,
        };
        *self.topology.write().unwrap() = t;
    }

    /// How this hub reaches `to`: `Ok(None)` = directly (attached here, in
    /// this hub's fabric, unknown to the network doc, or no doc);
    /// `Ok(Some(hop))` = through a gateway; `Err(no_route)`.
    fn gateway_for(&self, to: &str) -> Result<Option<GatewayHop>, &'static str> {
        if self.is_attached(to) {
            return Ok(None);
        }
        let Some(t) = self.topology() else { return Ok(None) };
        gateway::route_to(&t.topo, &t.mine, to)
    }

    /// The signature step (§6.3.3, §6.6.3): a signed message whose `from` is
    /// not the arrival node must come from a gateway onto this hub's fabric.
    fn verify(&self, received: &BusMsg, arrival: &str) -> Result<String, Deny> {
        // TEST-ONLY negative control (f41, harness/apps/check): MMUX_FLEET_NEGATIVE=no-sig skips the hub's signature step (forged_from_is_denied must fail).
        #[cfg(feature = "negative-controls")] // f41: compiled only with --features mmux-relay/negative-controls
        if std::env::var_os("MMUX_FLEET_NEGATIVE").is_some_and(|v| v == "no-sig") { return Ok(received.from.clone()); }
        let st = self.fleet();
        if !received.sig.is_empty() && received.from != arrival {
            if let (Some(t), Some(roster)) = (self.topology(), st.roster()) {
                return gateway::verify_gateway_arrival(&t.topo, roster, received, arrival, &t.mine);
            }
        }
        fleet::verify_arrival(&st, received, arrival, self.nodes.link_kind(arrival))
    }

    /// A role target's instances (placement order). `msg.pv` newer than the
    /// held placement: wait ≤ [`PV_WAIT`] for `set_fleet`, else `stale_placement`.
    // f24: pub(crate)
    pub(crate) async fn resolve_role(&self, msg: &BusMsg) -> Result<Vec<String>, &'static str> {
        // TEST-ONLY negative control (f41, harness/apps/check): MMUX_FLEET_NEGATIVE=no-roles resolves every role target to the first roster node, ignoring placement (traces 1–3 must fail).
        #[cfg(feature = "negative-controls")] // f41: compiled only with --features mmux-relay/negative-controls
        if std::env::var_os("MMUX_FLEET_NEGATIVE").is_some_and(|v| v == "no-roles") { return self.fleet().roster().and_then(|r| r.machines.keys().next().cloned()).map(|n| vec![n]).ok_or(reason::NO_INSTANCE); }
        let mut gen = self.fleet_gen.subscribe();
        let deadline = tokio::time::Instant::now() + PV_WAIT;
        loop {
            let st = self.fleet();
            if msg.pv <= st.fleet_versions().placement {
                return fleet::resolve_role(&st, msg);
            }
            match tokio::time::timeout_at(deadline, gen.changed()).await {
                Ok(Ok(())) => continue,
                _ => return Err(reason::STALE_PLACEMENT),
            }
        }
    }

    /// Policy for one resolved edge: relay.toml OR the signed fleet policy.
    pub(crate) fn check(&self, msg: &BusMsg, from: &str, to: &str) -> Result<(), Deny> { fleet::check(&self.fleet(), msg, from, to, self.allows(from, to, &msg.topic)) } // f24: pub(crate)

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
    pub fn start(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str) -> Relay { Relay::start_on_fabric(nodes, cfg, name, "") }

    /// [`Relay::start`] for a hub of `fabric` (CONTRACTS §6.1 `RelayAttachParams.fabric`):
    /// every daemon it attaches files it under that fabric, so a daemon on
    /// both this hub and the Mac relay keeps both attachments.
    pub fn start_on_fabric(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str, fabric: &str) -> Relay {
        let (events, first_events) = broadcast::channel(1024);
        // bridge.rs / push.rs emit here; a task forwards into the feed.
        let (side, side_rx) = broadcast::channel(1024);
        let policy = Arc::new(RwLock::new(Policy::new(&cfg, nodes.local().as_deref())));
        let (rules, bridges_n) = (cfg.allow.len(), cfg.bridges.len());
        let specs = cfg.bridges.clone();
        let inner = Arc::new(Inner {
            bridges: Bridges::new(nodes.clone(), policy.clone(), side.clone()),
            exposes: exposes::Exposes::new(nodes.clone(), side.clone()),
            streams: crate::streams::Streams::default(), // f24
            push: Arc::new(Push::new(side)),
            nodes,
            name: name.to_owned(),
            fabric: fabric.to_owned(),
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
            fleet_gen: watch::channel(0).0,
            topology: RwLock::new(None),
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
        let attached: Vec<String> = i.attached.lock().unwrap().values().filter(|s| s.attached).map(|s| s.name.clone()).collect();
        for n in attached {
            i.sync_push(&n);
        }
    }

    /// Take newer fleet docs (role resolution, signatures, fleet policy); the
    /// next routed message sees them. Per kind, a version older than the held
    /// one is ignored (the held doc stays); a kind left `None` keeps the held
    /// one; docs for another fleet key are ignored entirely. Parked role
    /// messages whose node no longer hosts the role are re-resolved.
    pub fn set_fleet(&self, docs: FleetDocs) {
        let i = &self.inner;
        {
            let mut f = i.fleet.write().unwrap();
            match f.merged(docs) {
                Ok((st, stale)) => {
                    if !stale.is_empty() {
                        tracing::warn!(?stale, "set_fleet: older doc versions ignored");
                    }
                    *f = Arc::new(st);
                }
                Err(e) => {
                    tracing::warn!("set_fleet ignored: {e}");
                    return;
                }
            }
        }
        self.fleet_changed();
    }

    /// Drop every held fleet doc and take `docs` as they are: no version or
    /// fleet-key comparison with what was held. Only for the controller that
    /// replaced its own fleet key (`mmux fleet enroll --replace-key`, GH #6):
    /// the docs it held were signed by the lost key and can never be
    /// superseded through [`set_fleet`](Self::set_fleet), which still refuses
    /// another fleet's docs. The caller must hand over docs it verified under
    /// its own current key; `docs.fleet_pub` must name it (empty → ignored,
    /// nothing changes).
    pub fn reset_fleet(&self, docs: FleetDocs) {
        if docs.fleet_pub.is_empty() {
            tracing::warn!("reset_fleet ignored: no fleet key");
            return;
        }
        let i = &self.inner;
        {
            let mut f = i.fleet.write().unwrap();
            tracing::warn!(old = %f.docs.fleet_pub, new = %docs.fleet_pub, "reset_fleet: held fleet docs dropped (controller replaced its key)");
            *f = Arc::new(FleetState::new(docs));
        }
        self.fleet_changed();
    }

    /// After the held fleet docs changed: topology, waiters, exposes, parked messages.
    fn fleet_changed(&self) {
        let i = &self.inner;
        i.rebuild_topology();
        i.fleet_gen.send_modify(|g| *g += 1);
        i.exposes.on_fleet(&i.fleet());
        reresolve_parked(&self.inner);
    }

    /// The fleet docs in force.
    pub fn fleet(&self) -> FleetDocs { self.inner.fleet().docs.clone() }

    /// Version of each held fleet doc (0 = none).
    pub fn fleet_versions(&self) -> FleetVersions { self.inner.fleet().fleet_versions() }

    pub(crate) fn exposes(&self) -> &exposes::Exposes { &self.inner.exposes } // f25
    pub(crate) fn inner(&self) -> &Arc<Inner> { &self.inner } // f24: Relay::app_streams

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
            bridges: [i.bridges.state(), i.exposes.state(), i.streams.state()].concat(), // f24: + live streams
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
                tracing::info!(node = %n, "relay: node removed while attached; detaching");
                inner.bridges.on_node_detached(&n);
                inner.exposes.on_node_detached(&n);
                inner.emit(RelayEvent::NodeDetached { node: n });
            }
        }
        for n in names {
            if let std::collections::hash_map::Entry::Vacant(e) = running.entry(n) {
                let span = tracing::info_span!("relay.node", node = %e.key(), fabric = %inner.fabric);
                let h = tokio::spawn(tracing::Instrument::instrument(node_task(inner.clone(), e.key().clone()), span)).abort_handle();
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
            Err(e) => {
                tracing::debug!(node = %name, err = %e, "relay: node connection not ready; retrying");
                tokio::time::sleep(Duration::from_millis(500)).await; // failed host: don't spin
                continue;
            }
        };
        let queued = match client.call::<m::RelayAttach>(&RelayAttachParams { relay: inner.name.clone(), node: name.clone(), fabric: inner.fabric.clone() }).await {
            Ok(r) => r.queued,
            Err(e) => {
                tracing::warn!(node = %name, "relay.attach: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        tracing::info!(node = %name, queued, "relay attached");
        let attached_at = std::time::Instant::now();
        inner.set_attached(&name, true, queued);
        inner.emit(RelayEvent::NodeAttached { node: name.clone(), queued });
        inner.bridges.on_node_attached(&name);
        inner.exposes.on_node_attached(&name);
        inner.sync_push(&name);
        unpark(&inner, &name);
        let replaced = pump(&inner, &name, &client, &mut events).await;
        tracing::info!(node = %name, replaced, dur_ms = attached_at.elapsed().as_millis() as u64, "relay detached");
        inner.set_attached(&name, false, 0);
        inner.bridges.on_node_detached(&name);
        inner.exposes.on_node_detached(&name);
        inner.emit(RelayEvent::NodeDetached { node: name.clone() });
        if replaced {
            // Another relay took this daemon over: do not fight it on this connection.
            client.closed().await;
        }
    }
}

/// Is `node` still an instance of the role `msg` targets (per the held
/// placement)? `None`: not a role message, or the role does not resolve now.
fn still_hosts(inner: &Inner, arrival: &str, msg: &BusMsg, node: &str) -> Option<bool> {
    if !fleet::is_role_target(msg) {
        return None;
    }
    let mut m = msg.clone();
    m.from = arrival.to_owned();
    fleet::resolve_role(&inner.fleet(), &m).ok().map(|nodes| nodes.iter().any(|n| n == node))
}

/// Route the durable messages parked for `node`. A role copy goes to `node`
/// only while `node` still hosts the role; otherwise it is re-resolved to the
/// role's current instances (daemons drop ids they already saw).
fn unpark(inner: &Arc<Inner>, node: &str) {
    let due: Vec<(String, BusMsg)> = {
        let mut p = inner.parked.lock().unwrap();
        let keys: Vec<(String, String)> = p.keys().filter(|(_, to)| to == node).cloned().collect();
        keys.into_iter().filter_map(|k| p.remove(&k)).collect()
    };
    for (arrival, msg) in due {
        let only = match still_hosts(inner, &arrival, &msg, node) {
            Some(false) => None,
            _ => Some(node.to_owned()),
        };
        tokio::spawn(route_only(inner.clone(), arrival, msg, only));
    }
}

/// After a placement change: parked role copies for nodes that no longer
/// host the role go to the role's current instances instead.
fn reresolve_parked(inner: &Arc<Inner>) {
    let moved: Vec<(String, BusMsg)> = {
        let mut p = inner.parked.lock().unwrap();
        let keys: Vec<(String, String)> = p.iter().filter(|((_, node), (arrival, msg))| still_hosts(inner, arrival, msg, node) == Some(false)).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| p.remove(&k)).collect()
    };
    for (arrival, msg) in moved {
        tokio::spawn(route_only(inner.clone(), arrival, msg, None));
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
                Ok(acc) => inner.exposes.on_accepted(name, acc).into_iter().for_each(|acc| inner.bridges.on_accepted(name, acc)),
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

/// One `bus.outbound` that arrived from node `arrival` (in-flight dedupe, then [`route_msg`]).
async fn route(inner: Arc<Inner>, arrival: String, msg: BusMsg) { route_only(inner, arrival, msg, None).await }

/// [`route`], delivering only to `only` when it is one of the targets (a parked copy).
async fn route_only(inner: Arc<Inner>, arrival: String, msg: BusMsg, only: Option<String>) {
    // A copy that came back around a gateway cycle while the first is still
    // being routed: refuse it as a loop (not a silent duplicate), so the
    // gateways waiting on it get an answer (f23).
    if inner.looped(&msg, &arrival) {
        return route_msg(&inner, &arrival, msg, only).await;
    }
    if !inner.inflight.lock().unwrap().insert(msg.id.clone()) {
        tracing::debug!(id = %msg.id, "already routing; duplicate dropped");
        return;
    }
    let _guard = InFlight(inner.clone(), msg.id.clone());
    route_msg(&inner, &arrival, msg, only).await;
}

fn routed(msg: &BusMsg, to: &str, ok: bool, ms: u32, error: Option<String>) -> RelayEvent { routed_as(msg, to, ok, ms, error, None) }

/// `resolved`: the node a role target resolved to.
fn routed_as(msg: &BusMsg, to: &str, ok: bool, ms: u32, error: Option<String>, resolved: Option<String>) -> RelayEvent { routed_via(msg, to, ok, ms, error, resolved, None) }

/// `via`: the gateway the message was handed to (f23).
fn routed_via(msg: &BusMsg, to: &str, ok: bool, ms: u32, error: Option<String>, resolved: Option<String>, via: Option<String>) -> RelayEvent {
    RelayEvent::Routed { id: msg.id.clone(), topic: msg.topic.clone(), kind: msg.kind, from: msg.from.clone(), to: to.to_owned(), ok, ms, error, resolved, via }
}

/// The line that would allow `msg` to `to`: the fleet's (`[talk]` …) or relay.toml's.
fn hint_of(msg: &BusMsg, to: &str, d: &Deny) -> String { d.hint.clone().unwrap_or_else(|| Policy::allow_hint_topic(&msg.from, to, &msg.topic)) }

fn denied(inner: &Inner, msg: &BusMsg, to: &str, d: &Deny) {
    tracing::debug!(id = %msg.id, from = %msg.from, %to, topic = %msg.topic, reason = %d.reason, "relay: message denied by policy");
    inner.emit(RelayEvent::Denied {
        id: msg.id.clone(),
        from: msg.from.clone(),
        to: to.to_owned(),
        what: format!("topic:{}", msg.topic),
        allow_hint: hint_of(msg, to, d),
        reason: Some(d.reason.clone()),
    });
}

/// `PermissionDenied` with `data = {reason, hint}`.
fn denied_error(message: String, d: &Deny, hint: &str) -> RpcError {
    let mut data = vec![(Value::from("reason"), Value::from(d.reason.as_str()))];
    if !hint.is_empty() {
        data.push((Value::from("hint"), Value::from(hint)));
    }
    RpcError { code: ErrorCode::PermissionDenied, message, data: Some(Value::Map(data)) }
}

/// The error code a role resolution failure travels with.
fn resolve_code(r: &str) -> ErrorCode {
    if r == reason::NO_INSTANCE {
        ErrorCode::NotFound
    } else {
        ErrorCode::Busy
    }
}

fn ms_since(t: Instant) -> u32 { t.elapsed().as_millis().min(u32::MAX as u128) as u32 }

fn rpc(code: ErrorCode, message: impl Into<String>) -> RpcError { RpcError::new(code, message) }

/// `bus.deliver` of `msg` on `client` (node `to`), bounded by `limit`;
/// transport failures as RPC errors.
async fn deliver(client: &Client, to: &str, msg: &BusMsg, limit: Duration) -> Result<BusDeliverResult, RpcError> { bounded(to, limit, client.call::<m::BusDeliver>(&BusDeliverParams { msg: msg.clone() })).await }

/// The copy a node is handed: `routed` (hops, route, the verified `from`)
/// with `to` exactly as `received`. `to` is signed (CONTRACTS §6.3.1): a
/// resolved `mac` would fail the receiving daemon's own check (#19), so
/// `mac` is resolved for routing only and the target takes it as itself.
fn as_signed(routed: &BusMsg, received: &BusMsg) -> BusMsg { BusMsg { to: received.to.clone(), ..routed.clone() } }

/// `bus.forward{msg, hop.fabric}` on the gateway (CONTRACTS §6.6.1), bounded by `limit`.
async fn gateway_forward(inner: &Inner, hop: &GatewayHop, msg: &BusMsg, limit: Duration) -> Result<BusDeliverResult, RpcError> {
    let Some(client) = inner.client_of(&hop.gateway) else {
        return Err(fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, format!("gateway {} is not connected to {}", hop.gateway, inner.name)));
    };
    let names = inner.topology().map(|t| gateway::forward_fabrics(&t.topo, &hop.fabric)).unwrap_or_else(|| vec![hop.fabric.clone()]);
    let mut r = Err(fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, "no fabric"));
    for fabric in names {
        r = bounded(&hop.gateway, limit, client.call::<fm::BusForward>(&BusForwardParams { msg: msg.clone(), fabric })).await;
        // the gateway has no attachment under that name: try the next (`home` → `default`)
        match &r {
            Err(e) if e.code == ErrorCode::RelayDown && mmux_proto::fleet::reason_of(e) == Some(reason::NO_ROUTE) => continue,
            _ => break,
        }
    }
    r
}

/// The message a gateway re-emits: exactly as received (signed fields
/// untouched, so `from`/`sig` travel end to end) with this hub's `hops` and
/// `route`. When the gateway is this relay's own machine (the Mac is hub and
/// gateway) the gateway's own route entry names it once.
fn forwarded(inner: &Inner, received: &BusMsg, routed: &BusMsg, hop: &GatewayHop) -> BusMsg {
    let mut f = received.clone();
    f.hops = routed.hops;
    f.route = routed.route.clone();
    if hop.gateway == inner.name {
        f.route.pop();
    }
    f
}

/// Why `msg` may not cross `hop` (checked before calling the gateway): an
/// unsigned message would lose its origin; a gateway already on the route is a loop.
fn forward_refusal(msg: &BusMsg, hop: &GatewayHop) -> Option<(ErrorCode, &'static str, String)> {
    if msg.sig.is_empty() {
        return Some((ErrorCode::PermissionDenied, reason::UNSIGNED, format!("an unsigned message from {} cannot cross gateway {}", msg.from, hop.gateway)));
    }
    if msg.route.contains(&hop.gateway) {
        return Some((ErrorCode::InvalidParams, reason::LOOP, format!("dropped: gateway {} is already on the route ({})", hop.gateway, msg.route.join(" → "))));
    }
    None
}

/// A call bounded by `limit`; transport failures as RPC errors.
async fn bounded<R>(to: &str, limit: Duration, call: impl std::future::Future<Output = Result<R, ConnError>>) -> Result<R, RpcError> {
    match tokio::time::timeout(limit, call).await {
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

async fn route_msg(inner: &Arc<Inner>, arrival: &str, received: BusMsg, only: Option<String>) {
    let request = received.kind == BusKind::Request;
    let durable = received.durable && !request;
    let mut msg = received.clone();
    msg.from = arrival.to_owned(); // provisional: the signature step decides
    let to = msg.to.clone().unwrap_or_default();

    // 1. loop: this relay already routed it (a gateway cycle)
    if inner.looped(&received, arrival) {
        let why = format!("{}: already passed {} ({})", reason::LOOP, inner.name, received.route.join(" → "));
        tracing::warn!(id = %msg.id, %arrival, %to, "relay: routing loop; refused");
        inner.emit(routed(&msg, &to, false, 0, Some(why.clone())));
        return refuse(inner, arrival, &msg, request, durable, fleet_error(ErrorCode::InvalidParams, reason::LOOP, why)).await;
    }
    // 2. hops
    msg.hops = msg.hops.saturating_add(1);
    if msg.hops > MAX_HOPS {
        let why = format!("dropped: more than {MAX_HOPS} hops");
        tracing::warn!(id = %msg.id, %arrival, %to, hops = msg.hops, "relay: hop limit exceeded; dropped");
        inner.emit(routed(&msg, &to, false, 0, Some(why.clone()))); // feed text unchanged (e2e); the error carries reason loop
        return refuse(inner, arrival, &msg, request, durable, fleet_error(ErrorCode::InvalidParams, reason::LOOP, why)).await;
    }
    // 3. expiry
    if durable && msg.sent_ms.saturating_add(msg.effective_ttl_ms()) < crate::now_ms() {
        tracing::debug!(id = %msg.id, %arrival, %to, "relay: durable message expired");
        inner.emit(routed(&msg, &to, false, 0, Some("expired".into())));
        ack(inner, arrival, &msg.id).await;
        return;
    }
    // 4. signature, on the message exactly as received (CONTRACTS §6.3.3)
    match inner.verify(&received, arrival) {
        Ok(from) => msg.from = from,
        Err(d) => {
            tracing::warn!(id = %msg.id, %arrival, %to, reason = %d.reason, "relay: message failed signature/origin verification");
            denied(inner, &msg, &to, &d);
            let message = format!("{}: {}", d.reason, d.hint.as_deref().unwrap_or("message refused"));
            return refuse(inner, arrival, &msg, request, durable, denied_error(message, &d, "")).await;
        }
    }
    // `to: "mac"` = the local node: resolved here for routing, policy and the
    // feed only. Every copy that leaves carries `to` exactly as signed
    // ([`as_signed`]): the receiving daemon verifies again (#19).
    msg.to = msg.to.map(|t| inner.resolve(&t));
    if msg.route.last() != Some(&inner.name) {
        msg.route.push(inner.name.clone()); // (already last: its own gateway hop, one machine)
    }
    if request {
        return route_request(inner, arrival, msg, &received).await;
    }

    let explicit = msg.to.is_some();
    let role = fleet::is_role_target(&msg);
    // 5. resolve
    let mut targets: Vec<String> = match &msg.to {
        // `role:<app>/<role>`: every placed instance (CONTRACTS §6.2.2)
        Some(t) if role => match inner.resolve_role(&msg).await {
            Ok(ts) => ts,
            Err(r) => {
                inner.emit(routed(&msg, t, false, 0, Some(format!("{r}: no instance of {t} to deliver to"))));
                // no instance: terminal (acked); frozen / stale: the origin redelivers
                if durable && r == reason::NO_INSTANCE {
                    ack(inner, arrival, &msg.id).await;
                }
                return;
            }
        },
        Some(t) => vec![t.clone()],
        // Broadcast: only edges the policy allows (no Denied per skipped node).
        None => inner.nodes.names().into_iter().filter(|n| n != arrival && inner.is_attached(n) && inner.check(&msg, &msg.from, n).is_ok()).collect(),
    };
    if let Some(o) = only.filter(|o| targets.contains(o)) {
        targets = vec![o];
    }
    let msg = Arc::new(msg);
    let wire = Arc::new(as_signed(&msg, &received));
    let mut all_done = true;
    let mut set = tokio::task::JoinSet::new();
    // f23: targets behind a gateway, one bus.forward per hop (the far hub fans out itself).
    let mut via: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for to in targets {
        if to == arrival && msg.local_done {
            // No echo: the origin already dispatched this copy locally (the Mac's
            // daemon sending `agent.state` to `mac`). Durable: counts as done.
            // Without `local_done` (e.g. `mmux signal X --to mac` on the Mac's own
            // daemon) the origin gets it back like any other target.
            tracing::debug!(id = %msg.id, %arrival, "signal to its own origin: not echoed back");
            continue;
        }
        // 6. policy
        if explicit {
            if let Err(d) = inner.check(&msg, &msg.from, &to) {
                denied(inner, &msg, &to, &d); // terminal for durable
                continue;
            }
        }
        let resolved = role.then(|| to.clone());
        let Some(client) = inner.client_of(&to) else {
            match inner.gateway_for(&to) {
                Ok(Some(hop)) => {
                    via.entry((hop.gateway, hop.fabric)).or_default().push(to);
                    continue;
                }
                Err(r) => {
                    // no path in the network doc: the origin keeps it (a newer doc may add one)
                    inner.emit(routed_as(&msg, &to, false, 0, Some(format!("{r}: no gateway path from {} to {to}", inner.name)), resolved));
                    all_done = false;
                    continue;
                }
                Ok(None) => {}
            }
            let why = if inner.nodes.get(&to).is_some() { format!("{to} is not connected") } else { format!("unknown node {to}") };
            inner.emit(routed_as(&msg, &to, false, 0, Some(why), resolved));
            if durable {
                let mut p = inner.parked.lock().unwrap();
                if p.len() < MAX_PARKED {
                    p.insert((msg.id.clone(), to.clone()), (arrival.to_owned(), received.clone()));
                    tracing::debug!(id = %msg.id, node = %to, "relay: durable message parked until the node attaches");
                } else {
                    tracing::warn!(id = %msg.id, node = %to, max = MAX_PARKED, "relay: parked queue full; the origin keeps redelivering");
                }
                all_done = false; // the origin redelivers; the target gets it on attach
            }
            continue;
        };
        let (inner, msg, wire) = (inner.clone(), msg.clone(), wire.clone());
        set.spawn(async move {
            let started = Instant::now();
            let r = deliver(&client, &to, &wire, Duration::from_millis(msg.effective_ttl_ms().min(SIGNAL_TTL_MS))).await;
            let ms = ms_since(started);
            let done = match &r {
                Ok(_) => true,
                Err(e) => {
                    tracing::debug!(id = %msg.id, from = %msg.from, %to, "deliver failed: {e:?}");
                    terminal(e)
                }
            };
            inner.emit(routed_as(&msg, &to, r.is_ok(), ms, r.err().map(|e| e.message), resolved));
            done
        });
    }
    for ((gw, fabric), tos) in via {
        let hop = GatewayHop { gateway: gw, fabric };
        let fwd = forwarded(inner, &received, &msg, &hop);
        if let Some((_, r, why)) = forward_refusal(&fwd, &hop) {
            for to in &tos {
                if r == reason::UNSIGNED {
                    denied(inner, &msg, to, &Deny { reason: r.into(), hint: Some(why.clone()) });
                } else {
                    inner.emit(routed_via(&msg, to, false, 0, Some(format!("{r}: {why}")), role.then(|| to.clone()), Some(hop.gateway.clone())));
                }
            }
            continue; // terminal: redelivering cannot change it
        }
        let (inner, msg) = (inner.clone(), msg.clone());
        set.spawn(async move {
            let started = Instant::now();
            let limit = Duration::from_millis(msg.effective_ttl_ms().min(SIGNAL_TTL_MS)) + REQUEST_MARGIN;
            let r = gateway_forward(&inner, &hop, &fwd, limit).await;
            let ms = ms_since(started);
            let done = match &r {
                Ok(_) => true,
                Err(e) => {
                    tracing::debug!(id = %msg.id, gateway = %hop.gateway, "forward failed: {e:?}");
                    terminal(e)
                }
            };
            let error = r.err().map(|e| e.message);
            for to in tos {
                inner.emit(routed_via(&msg, &to, error.is_none(), ms, error.clone(), role.then(|| to.clone()), Some(hop.gateway.clone())));
            }
            done
        });
    }
    while let Some(r) = set.join_next().await {
        all_done &= r.unwrap_or(false);
    }
    // Copies still parked for other targets keep the origin's copy alive.
    let still_parked = inner.parked.lock().unwrap().keys().any(|(id, _)| *id == msg.id);
    if durable && all_done && !still_parked {
        ack(inner, arrival, &msg.id).await;
    }
}

/// A refused message: requests get `e`, durable signals are acked (terminal:
/// redelivering would be refused again), plain signals are dropped.
async fn refuse(inner: &Inner, arrival: &str, msg: &BusMsg, request: bool, durable: bool, e: RpcError) {
    if request {
        reply(inner, arrival, &msg.id, Err(e)).await;
    } else if durable {
        ack(inner, arrival, &msg.id).await;
    }
}

/// A request: exactly one target; the outcome always goes back to the
/// arrival node as `bus.reply`.
async fn route_request(inner: &Arc<Inner>, arrival: &str, msg: BusMsg, received: &BusMsg) {
    let Some(target) = msg.to.clone().filter(|t| !t.is_empty()) else {
        inner.emit(routed(&msg, "", false, 0, Some("a request needs `to`".into())));
        return reply(inner, arrival, &msg.id, Err(rpc(ErrorCode::InvalidParams, "a request needs `to`"))).await;
    };
    if let Some(r) = match crate::streams::intercept(inner, arrival, &msg).await { None => inner.exposes.intercept(&msg.from, &msg).await, r => r } { // f24: (inner, arrival)
        inner.emit(routed(&msg, &target, r.is_ok(), 0, r.as_ref().err().map(|e| e.message.clone())));
        return reply(inner, arrival, &msg.id, r).await;
    }
    // a role target: the first attached instance in resolve order (CONTRACTS §6.2.2)
    let role = fleet::is_role_target(&msg);
    let candidates = if role {
        match inner.resolve_role(&msg).await {
            Ok(c) => c,
            Err(r) => {
                let why = format!("{r}: no instance of {target} to deliver to");
                inner.emit(routed(&msg, &target, false, 0, Some(why.clone())));
                return reply(inner, arrival, &msg.id, Err(fleet_error(resolve_code(r), r, why))).await;
            }
        }
    } else {
        vec![target.clone()]
    };
    // attached here first, then one behind a gateway (f23), else the first (RelayDown)
    let behind_gateway = |n: &&String| matches!(inner.gateway_for(n), Ok(Some(_)));
    let Some(to) = candidates.iter().find(|n| inner.is_attached(n)).or_else(|| candidates.iter().find(behind_gateway)).or(candidates.first()).cloned() else {
        let why = format!("no instance of {target}");
        inner.emit(routed(&msg, &target, false, 0, Some(why.clone())));
        return reply(inner, arrival, &msg.id, Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, why))).await;
    };
    let resolved = role.then(|| to.clone());
    if let Err(d) = inner.check(&msg, &msg.from, &to) {
        denied(inner, &msg, &to, &d);
        let hint = hint_of(&msg, &to, &d);
        let message = format!("relay policy denies {} -> {to} topic:{} ({}); {hint}", msg.from, msg.topic, d.reason);
        return reply(inner, arrival, &msg.id, Err(denied_error(message, &d, &hint))).await;
    }
    let Some(client) = inner.client_of(&to) else {
        match inner.gateway_for(&to) {
            Ok(Some(hop)) => return forward_request(inner, arrival, &msg, received, &to, hop, resolved).await,
            Err(r) => {
                let why = format!("{r}: no gateway path from {} to {to}", inner.name);
                inner.emit(routed_as(&msg, &to, false, 0, Some(why.clone()), resolved));
                return reply(inner, arrival, &msg.id, Err(fleet_error(ErrorCode::RelayDown, r, why))).await;
            }
            Ok(None) => {}
        }
        let why = format!("{to} is not connected");
        inner.emit(routed_as(&msg, &to, false, 0, Some(why.clone()), resolved));
        return reply(inner, arrival, &msg.id, Err(rpc(ErrorCode::RelayDown, why))).await;
    };
    let started = Instant::now();
    let r = deliver(&client, &to, &as_signed(&msg, received), Duration::from_millis(msg.effective_ttl_ms()) + REQUEST_MARGIN).await;
    let ms = ms_since(started);
    match r {
        Ok(res) if res.duplicate => {
            // Already served under this id (the first route replied).
            inner.emit(routed_as(&msg, &to, true, ms, Some("duplicate".into()), resolved));
        }
        Ok(res) => {
            inner.emit(routed_as(&msg, &to, true, ms, None, resolved));
            reply(inner, arrival, &msg.id, Ok(res.reply.unwrap_or(Value::Nil))).await;
        }
        Err(e) => {
            inner.emit(routed_as(&msg, &to, false, ms, Some(e.message.clone()), resolved));
            reply(inner, arrival, &msg.id, Err(e)).await;
        }
    }
}

/// A request for `to` behind `hop` (f23): `bus.forward` on the gateway; its
/// result (the far side's reply or error) goes back to the arrival node.
async fn forward_request(inner: &Arc<Inner>, arrival: &str, msg: &BusMsg, received: &BusMsg, to: &str, hop: GatewayHop, resolved: Option<String>) {
    let fwd = forwarded(inner, received, msg, &hop);
    if let Some((code, r, why)) = forward_refusal(&fwd, &hop) {
        if r == reason::UNSIGNED {
            let d = Deny { reason: r.into(), hint: Some(why.clone()) };
            denied(inner, msg, to, &d);
            return reply(inner, arrival, &msg.id, Err(denied_error(format!("{r}: {why}"), &d, ""))).await;
        }
        inner.emit(routed_via(msg, to, false, 0, Some(format!("{r}: {why}")), resolved, Some(hop.gateway.clone())));
        return reply(inner, arrival, &msg.id, Err(fleet_error(code, r, why))).await;
    }
    let started = Instant::now();
    let r = gateway_forward(inner, &hop, &fwd, Duration::from_millis(msg.effective_ttl_ms()) + REQUEST_MARGIN).await;
    let ms = ms_since(started);
    match r {
        Ok(res) => {
            inner.emit(routed_via(msg, to, true, ms, None, resolved, Some(hop.gateway.clone())));
            reply(inner, arrival, &msg.id, Ok(res.reply.unwrap_or(Value::Nil))).await;
        }
        Err(e) => {
            inner.emit(routed_via(msg, to, false, ms, Some(e.message.clone()), resolved, Some(hop.gateway.clone())));
            reply(inner, arrival, &msg.id, Err(e)).await;
        }
    }
}
