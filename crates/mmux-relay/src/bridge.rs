//! Bridges (docs/relay.html "How a bridge moves bytes"): node A listens on its
//! own 127.0.0.1:p (`relay.listen`); each accepted connection arrives as a
//! PORTFWD channel (`relay.accepted`) which the relay splices to a
//! `resource.portfwd.open{port: q}` channel on node B.
//!
//! ```text
//!  client ─TCP─► A:127.0.0.1:p ══ relay.accepted ch ══► Mac ChanStream::adopt
//!                                                        │ splice (bytes_up = A→B, bytes_down = B→A)
//!  B:127.0.0.1:q ◄─TCP─ mmuxd(B) ◄══ PORTFWD ch ═════════┘ ChanStream::open_portfwd
//! ```
//!
//! Lifecycle of one bridge (all transitions emit `BridgeUp` / `BridgeDown`):
//!
//! ```text
//!  configure ─► policy allows A -> B port:q? ──no──► Denied + down("denied …")
//!                 │yes
//!                 ▼ A attached?  ──► relay.listen{id, port: p} on A ─► listening
//!  up = listening ∧ B attached ∧ ¬denied ∧ ¬killed
//!  A detached ─► not listening (the daemon dropped the listener); A attached ─► listen again
//!  B detached ─► down (listener kept: accepted conns wait ≤ 30 s for B, or close at
//!                once when B is not a known node)
//!  kill ─► abort splices (CLOSE both channels) + relay.unlisten; down until configure
//!  removed from config ─► abort splices + relay.unlisten
//!  local node attached / detached (or `Nodes::local()` changed) ─► re-check every
//!                bridge (the router rebuilt the policy; `mac` rules re-resolve)
//!  `Nodes::local()` changed (router `rebuild_policy` ─► recheck) ─► `mac`
//!                endpoints re-resolve (a moved endpoint = removed + added)
//! ```
//!
//! A bridge endpoint named `mac` is the local node, as in policy (with no
//! local node it is a node literally named `mac`). At most one `relay.listen`
//! per bridge and epoch is in flight (`pending`): attaching A then B used to
//! start two, and the loser's `AddrInUse` reported a live bridge down.
//!
//! Every async step (listen, accept) carries the bridge's `epoch`; a result
//! from an older epoch (the bridge was reconfigured, killed or its node
//! detached meanwhile) is discarded.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{atomic::Ordering, Arc, Mutex, RwLock},
    time::Duration,
};

use mmux_core::conn::{splice, ChanStream, Client, SpliceCounters};
use mmux_proto::{
    methods::m,
    relay::{RelayAccepted, RelayListenParams, RelayUnlistenParams},
};
use tokio::{
    sync::{broadcast, watch},
    task::AbortHandle,
};

use crate::{
    feed::{BridgeState, RelayEvent},
    nodes::Nodes,
    policy::{BridgeSpec, Policy},
};

/// How long an accepted connection waits for the target node to be attached.
pub const TARGET_WAIT: Duration = Duration::from_secs(30);

/// The configured bridges and their live connections. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Bridges {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Arc<dyn Nodes>,
    policy: Arc<RwLock<Policy>>,
    events_tx: broadcast::Sender<RelayEvent>,
    st: Mutex<St>,
    /// Bumps on every attach (accepted conns waiting for their target look again).
    attach_gen: watch::Sender<u64>,
}

#[derive(Default)]
struct St {
    bridges: BTreeMap<String, Bridge>,
    /// Nodes the router reports attached.
    attached: HashSet<String>,
    next_conn: u64,
    next_epoch: u64,
    /// The policy's local node when `mac` was last resolved (configure, recheck,
    /// attach/detach).
    last_local: Option<String>,
    /// The bridges as configured (`mac` unresolved), for re-resolving.
    raw: Vec<BridgeSpec>,
}

struct Bridge {
    spec: BridgeSpec,
    epoch: u64,
    listening: bool,
    /// Epoch of the `relay.listen` in flight, if any (no second one for it).
    pending: Option<u64>,
    denied: bool,
    killed: bool,
    /// Last `relay.listen` failure (cleared by a successful listen).
    listen_error: Option<String>,
    /// What `state()` and the last event said.
    up: bool,
    /// Accept tasks (waiting for the target or splicing): conn id → task.
    conns: HashMap<u64, Conn>,
    total: u64,
    /// Bytes of finished connections.
    done_up: u64,
    done_down: u64,
}

struct Conn {
    task: AbortHandle,
    /// Set once the splice runs (counts as `active`).
    counters: Option<Arc<SpliceCounters>>,
}

impl Bridge {
    fn new(spec: BridgeSpec, epoch: u64) -> Bridge {
        Bridge { spec, epoch, listening: false, pending: None, denied: false, killed: false, listen_error: None, up: false, conns: HashMap::new(), total: 0, done_up: 0, done_down: 0 }
    }

    /// Why the bridge is down (`None` = up).
    fn down_reason(&self, attached: &HashSet<String>) -> Option<String> {
        let s = &self.spec;
        if self.killed {
            Some("killed".into())
        } else if self.denied {
            Some(format!("denied: {}", Policy::allow_hint_port(&s.from_node, &s.to_node, s.to_port)))
        } else if let Some(e) = &self.listen_error {
            Some(format!("listen on {}:{}: {e}", s.from_node, s.from_port))
        } else if !attached.contains(&s.from_node) {
            Some(format!("{} is not connected", s.from_node))
        } else if !self.listening {
            Some(format!("listening on {}:{}…", s.from_node, s.from_port))
        } else if !attached.contains(&s.to_node) {
            Some(format!("{} is not connected", s.to_node))
        } else {
            None
        }
    }

    /// Abort every connection (dropping the streams CLOSEs both channels).
    fn close_conns(&mut self) {
        for (_, c) in self.conns.drain() {
            c.task.abort();
            if let Some(k) = c.counters {
                self.done_up += k.bytes_ab.load(Ordering::Relaxed);
                self.done_down += k.bytes_ba.load(Ordering::Relaxed);
            }
        }
    }
}

fn id_of(spec: &BridgeSpec) -> String { if spec.id.is_empty() { spec.default_id() } else { spec.id.clone() } }

/// `mac` = the local node (as in policy); else the name as written.
fn resolve(node: &str, local: Option<&str>) -> String {
    match local {
        Some(l) if node == "mac" => l.to_owned(),
        _ => node.to_owned(),
    }
}

/// `spec` with its id filled in (from the spec as written, so it stays stable)
/// and `mac` endpoints resolved.
fn resolved(spec: &BridgeSpec, local: Option<&str>) -> BridgeSpec {
    BridgeSpec { id: id_of(spec), from_node: resolve(&spec.from_node, local), to_node: resolve(&spec.to_node, local), ..spec.clone() }
}

impl Bridges {
    pub(crate) fn new(nodes: Arc<dyn Nodes>, policy: Arc<RwLock<Policy>>, events_tx: broadcast::Sender<RelayEvent>) -> Bridges {
        Bridges { inner: Arc::new(Inner { nodes, policy, events_tx, st: Mutex::new(St::default()), attach_gen: watch::channel(0).0 }) }
    }

    /// Diff-apply the configured bridges: new → listen (if the policy allows
    /// the port edge), removed → close + unlisten, changed endpoints → both.
    /// Every bridge is re-checked against the current policy; a killed bridge
    /// comes back.
    pub(crate) fn configure(&self, specs: &[BridgeSpec]) { self.apply(Some(specs), true); }

    /// The router rebuilt the policy: if `Nodes::local()` moved since `mac`
    /// was last resolved, re-resolve every bridge's endpoints and re-check
    /// each one against the new policy (without reviving a killed bridge).
    pub(crate) fn recheck(&self) {
        let moved = self.inner.st.lock().unwrap().last_local != self.inner.policy_local();
        if moved {
            self.apply(None, false);
        }
    }

    /// `configure` (`specs` = the new config, `revive` = killed bridges come
    /// back) or re-resolve the current config (`specs` = `None`).
    fn apply(&self, specs: Option<&[BridgeSpec]>, revive: bool) {
        let mut unlisten = Vec::new();
        let mut check = Vec::new();
        {
            let mut st = self.inner.st.lock().unwrap();
            if let Some(specs) = specs {
                st.raw = specs.to_vec();
            }
            let local = self.inner.policy_local();
            let want: BTreeMap<String, BridgeSpec> = st.raw.iter().map(|s| (id_of(s), resolved(s, local.as_deref()))).collect();
            st.last_local = local;
            let gone: Vec<String> = st.bridges.iter().filter(|(id, b)| want.get(*id) != Some(&b.spec)).map(|(id, _)| id.clone()).collect();
            for id in gone {
                let mut b = st.bridges.remove(&id).unwrap();
                b.close_conns();
                // unconditionally: a listen may still be in flight
                unlisten.push((b.spec.from_node.clone(), id.clone()));
                if b.up {
                    self.inner.emit(RelayEvent::BridgeDown { id, reason: "removed from relay.toml".into() });
                }
            }
            for (id, spec) in want {
                if !st.bridges.contains_key(&id) {
                    st.next_epoch += 1;
                    let e = st.next_epoch;
                    st.bridges.insert(id.clone(), Bridge::new(spec, e));
                } else if revive {
                    let b = st.bridges.get_mut(&id).unwrap();
                    b.killed = false;
                    b.listen_error = None;
                }
                check.push(id);
            }
        }
        for (node, id) in unlisten {
            self.inner.unlisten(&node, &id);
        }
        for id in check {
            self.inner.check(&id);
        }
    }

    /// A listener on `node` accepted a connection: splice it to the target.
    pub(crate) fn on_accepted(&self, node: &str, ev: RelayAccepted) {
        let inner = self.inner.clone();
        let mut st = inner.st.lock().unwrap();
        st.next_conn += 1;
        let conn_id = st.next_conn;
        let Some(client) = inner.nodes.get(node).as_ref().and_then(|c| c.client()) else { return };
        let target = st.bridges.get(&ev.listener).filter(|b| b.spec.from_node == node && !b.killed && !b.denied).map(|b| (b.spec.clone(), b.epoch));
        let Some((spec, epoch)) = target else {
            // Not ours (anymore): take the channel and close it.
            tracing::debug!(%node, listener = %ev.listener, "relay.accepted for no live bridge; closing");
            tokio::spawn(async move {
                if let Ok(mut s) = ChanStream::adopt(&client, ev.channel).await {
                    s.close().await;
                }
            });
            return;
        };
        let task = tokio::spawn(accept(inner.clone(), client, ev, spec.clone(), epoch, conn_id));
        let b = st.bridges.get_mut(&spec.id).expect("checked above");
        b.conns.insert(conn_id, Conn { task: task.abort_handle(), counters: None });
    }

    /// Re-listen the bridges whose `from` is `node` (a reattached daemon has
    /// no listeners: they died with the old relay connection); bridges whose
    /// `to` is `node` come up. The local node (or a changed one) re-checks
    /// every bridge: the router rebuilt the policy, and `mac` rules may now
    /// allow or deny bridges that do not touch `node`.
    pub(crate) fn on_node_attached(&self, node: &str) {
        self.recheck();
        let ids: Vec<String> = {
            let mut st = self.inner.st.lock().unwrap();
            st.attached.insert(node.to_owned());
            let all = self.inner.local_moved(&mut st, node);
            st.next_epoch += 1;
            let e = st.next_epoch;
            let mut ids = Vec::new();
            for (id, b) in st.bridges.iter_mut() {
                if b.spec.from_node == node {
                    b.listening = false;
                    b.listen_error = None;
                    b.epoch = e; // drop in-flight listens from before
                }
                if all || b.spec.from_node == node || b.spec.to_node == node {
                    ids.push(id.clone());
                }
            }
            ids
        };
        self.inner.attach_gen.send_modify(|g| *g += 1);
        for id in ids {
            self.inner.check(&id);
        }
    }

    /// Mark bridges touching `node` down. A detached `from` node lost its
    /// listeners; accepted connections fail with the connection on their own.
    /// The local node (or a changed one) re-checks every bridge, as on attach.
    pub(crate) fn on_node_detached(&self, node: &str) {
        self.recheck();
        let mut st = self.inner.st.lock().unwrap();
        st.attached.remove(node);
        let recheck: Vec<String> = if self.inner.local_moved(&mut st, node) { st.bridges.keys().cloned().collect() } else { Vec::new() };
        st.next_epoch += 1;
        let e = st.next_epoch;
        let St { bridges, attached, .. } = &mut *st;
        for b in bridges.values_mut() {
            if b.spec.from_node == node {
                b.listening = false;
                b.epoch = e;
            }
            if b.spec.from_node == node || b.spec.to_node == node {
                self.inner.update(b, attached);
            }
        }
        drop(st);
        for id in recheck {
            self.inner.check(&id);
        }
    }

    /// Close active splices and unlisten; the bridge stays down until the
    /// next `configure`.
    pub(crate) fn kill(&self, id: &str) {
        let unlisten = {
            let mut st = self.inner.st.lock().unwrap();
            st.next_epoch += 1;
            let e = st.next_epoch;
            let St { bridges, attached, .. } = &mut *st;
            let Some(b) = bridges.get_mut(id) else { return };
            b.killed = true;
            b.epoch = e;
            b.close_conns();
            b.listening = false;
            self.inner.update(b, attached);
            b.spec.from_node.clone()
        };
        self.inner.unlisten(&unlisten, id); // even if a listen is still in flight

    }

    pub(crate) fn state(&self) -> Vec<BridgeState> {
        let st = self.inner.st.lock().unwrap();
        st.bridges
            .iter()
            .map(|(id, b)| {
                let live = b.conns.values().filter_map(|c| c.counters.as_ref());
                let (mut up, mut down, mut active) = (b.done_up, b.done_down, 0u32);
                for k in live {
                    up += k.bytes_ab.load(Ordering::Relaxed);
                    down += k.bytes_ba.load(Ordering::Relaxed);
                    active += 1;
                }
                let s = &b.spec;
                BridgeState {
                    id: id.clone(),
                    from: format!("{}:{}", s.from_node, s.from_port),
                    to: format!("{}:{}", s.to_node, s.to_port),
                    up: b.up,
                    active,
                    total: b.total,
                    bytes_up: up,
                    bytes_down: down,
                    error: b.down_reason(&st.attached),
                }
            })
            .collect()
    }
}

impl Inner {
    /// The local node of the policy in force. Not `Nodes::local()`: that one
    /// moves first, and an attach/detach handled between the move and the
    /// router's `rebuild_policy` would record the move as seen (checking
    /// against the old policy), so the rebuild's `recheck` found nothing to do
    /// and a bridge stayed denied (the `local_node_change_rechecks_…` flake).
    fn policy_local(&self) -> Option<String> { self.policy.read().unwrap().local().map(str::to_owned) }

    fn emit(&self, ev: RelayEvent) { let _ = self.events_tx.send(ev); }

    /// `node` is the local node, or the local node changed since the last
    /// attach/detach: the router rebuilt the policy (`mac` resolves anew)
    /// before telling us, so every bridge needs its allow check again.
    fn local_moved(&self, st: &mut St, node: &str) -> bool {
        let local = self.policy_local();
        let moved = local.as_deref() == Some(node) || local != st.last_local;
        st.last_local = local;
        moved
    }

    /// Recompute `up` and emit `BridgeUp` / `BridgeDown` on a change.
    fn update(&self, b: &mut Bridge, attached: &HashSet<String>) {
        let reason = b.down_reason(attached);
        let up = reason.is_none();
        if up != b.up {
            b.up = up;
            let id = b.spec.id.clone();
            self.emit(match reason {
                None => RelayEvent::BridgeUp { id },
                Some(reason) => RelayEvent::BridgeDown { id, reason },
            });
        }
    }

    /// Re-check bridge `id` against the policy and listen if it should.
    fn check(self: &Arc<Self>, id: &str) {
        let allowed = {
            let st = self.st.lock().unwrap();
            let Some(b) = st.bridges.get(id) else { return };
            self.policy.read().unwrap().allows_port(&b.spec.from_node, &b.spec.to_node, b.spec.to_port)
        };
        let mut st = self.st.lock().unwrap();
        st.next_epoch += 1;
        let fresh = st.next_epoch;
        let St { bridges, attached, .. } = &mut *st;
        let Some(b) = bridges.get_mut(id) else { return };
        let s = b.spec.clone();
        if !allowed {
            let newly = !b.denied;
            b.denied = true;
            b.epoch = fresh;
            b.close_conns();
            b.listening = false;
            if newly {
                tracing::warn!(bridge = %s.id, from = %s.from_node, to = %s.to_node, port = s.to_port, "bridge denied by policy");
                self.emit(RelayEvent::Denied {
                    id: s.id.clone(),
                    from: s.from_node.clone(),
                    to: s.to_node.clone(),
                    what: format!("port:{}", s.to_port),
                    allow_hint: Policy::allow_hint_port(&s.from_node, &s.to_node, s.to_port),
                    reason: None,
                });
            }
            self.update(b, attached);
            drop(st);
            self.unlisten(&s.from_node, &s.id); // even if a listen is still in flight
            return;
        }
        b.denied = false;
        // One listen per epoch: a second `check` (e.g. the to-node attaching
        // while the first listen is in flight) must not race it on the daemon.
        let want_listen = !b.killed && !b.listening && b.listen_error.is_none() && b.pending != Some(b.epoch) && attached.contains(&s.from_node);
        let epoch = b.epoch;
        if want_listen {
            b.pending = Some(epoch);
        }
        self.update(b, attached);
        drop(st);
        if want_listen {
            tokio::spawn(listen(self.clone(), s, epoch));
        }
    }

    /// `relay.unlisten{id}` on `node`, in the background (best effort).
    fn unlisten(&self, node: &str, id: &str) {
        let Some(client) = self.nodes.get(node).as_ref().and_then(|c| c.client()) else { return };
        let id = id.to_owned();
        tokio::spawn(async move {
            if let Err(e) = client.call::<m::RelayUnlisten>(&RelayUnlistenParams { id: id.clone() }).await {
                tracing::debug!(bridge = %id, "relay.unlisten: {e}");
            }
        });
    }

    /// The client of `node` once it is attached, waiting up to [`TARGET_WAIT`];
    /// `Err` at once when `node` is not a known node.
    async fn wait_attached(&self, node: &str) -> Result<Client, String> {
        let mut gen = self.attach_gen.subscribe();
        let wait = async {
            loop {
                let Some(conn) = self.nodes.get(node) else { return Err(format!("unknown node {node}")) };
                if self.st.lock().unwrap().attached.contains(node) {
                    if let Some(c) = conn.client() {
                        return Ok(c);
                    }
                }
                // re-check on the next attach, or every 250 ms (a client may appear without one)
                let _ = tokio::time::timeout(Duration::from_millis(250), gen.changed()).await;
            }
        };
        tokio::time::timeout(TARGET_WAIT, wait).await.unwrap_or_else(|_| Err(format!("{node} not connected within {} s", TARGET_WAIT.as_secs())))
    }
}

/// `relay.listen{id, port: from_port}` on the from-node.
async fn listen(inner: Arc<Inner>, spec: BridgeSpec, epoch: u64) {
    let clear_pending = |inner: &Inner| {
        if let Some(b) = inner.st.lock().unwrap().bridges.get_mut(&spec.id).filter(|b| b.pending == Some(epoch)) {
            b.pending = None;
        }
    };
    let Some(client) = inner.nodes.get(&spec.from_node).as_ref().and_then(|c| c.client()) else { return clear_pending(&inner) };
    let r = client.call::<m::RelayListen>(&RelayListenParams { id: spec.id.clone(), port: spec.from_port }).await;
    clear_pending(&inner);
    let mut st = inner.st.lock().unwrap();
    let St { bridges, attached, .. } = &mut *st;
    let Some(b) = bridges.get_mut(&spec.id).filter(|b| b.epoch == epoch && b.spec == spec) else {
        // Stale. If the bridge no longer wants this listener (removed, changed,
        // killed, denied) and our listen won a race with its unlisten, undo it.
        let unwanted = bridges.get(&spec.id).is_none_or(|b| b.spec == spec && (b.killed || b.denied));
        drop(st);
        if r.is_ok() && unwanted {
            inner.unlisten(&spec.from_node, &spec.id);
        }
        return;
    };
    match r {
        Ok(res) if res.port == spec.from_port => {
            tracing::info!(bridge = %spec.id, node = %spec.from_node, port = spec.from_port, "bridge listening");
            b.listening = true;
            b.listen_error = None;
        }
        Ok(res) => {
            tracing::warn!(bridge = %spec.id, node = %spec.from_node, want = spec.from_port, got = res.port, "relay.listen bound a different port");
            b.listen_error = Some(format!("bound port {} instead", res.port))
        }
        Err(e) => {
            tracing::warn!(bridge = %spec.id, "relay.listen on {}: {e}", spec.from_node);
            b.listen_error = Some(e.to_string());
        }
    }
    inner.update(b, attached);
}

/// One accepted connection: adopt it on A, reach B, splice, account.
async fn accept(inner: Arc<Inner>, client_a: Client, ev: RelayAccepted, spec: BridgeSpec, epoch: u64, conn_id: u64) {
    let finish = |inner: &Inner, counters: Option<&SpliceCounters>| {
        let mut st = inner.st.lock().unwrap();
        if let Some(b) = st.bridges.get_mut(&spec.id) {
            if b.conns.remove(&conn_id).is_some() {
                if let Some(k) = counters {
                    b.done_up += k.bytes_ab.load(Ordering::Relaxed);
                    b.done_down += k.bytes_ba.load(Ordering::Relaxed);
                }
            }
        }
    };
    let mut a = match ChanStream::adopt(&client_a, ev.channel).await {
        Ok(a) => a,
        Err(e) => {
            tracing::debug!(bridge = %spec.id, "adopt: {e}");
            return finish(&inner, None);
        }
    };
    let allowed = inner.policy.read().unwrap().allows_port(&spec.from_node, &spec.to_node, spec.to_port);
    let b = if !allowed {
        Err("denied".to_owned())
    } else {
        match inner.wait_attached(&spec.to_node).await {
            Ok(cb) => ChanStream::open_portfwd(&cb, spec.to_port).await.map_err(|e| format!("{}:{}: {e}", spec.to_node, spec.to_port)),
            Err(e) => Err(e),
        }
    };
    let b = match b {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(bridge = %spec.id, node = %spec.to_node, err = %e, "bridge target unreachable; connection dropped");
            a.close().await;
            return finish(&inner, None);
        }
    };
    let counters = Arc::new(SpliceCounters::default());
    let live = {
        let mut st = inner.st.lock().unwrap();
        match st.bridges.get_mut(&spec.id).filter(|br| br.epoch == epoch && br.conns.contains_key(&conn_id)) {
            Some(br) => {
                br.total += 1;
                br.conns.get_mut(&conn_id).unwrap().counters = Some(counters.clone());
                true
            }
            None => false,
        }
    };
    if !live {
        // killed / reconfigured while we reached B: dropping the streams CLOSEs both
        a.close().await;
        return finish(&inner, None);
    }
    // splice CLOSEs both channels, also answering a daemon's EOF-CLOSE (that
    // CLOSE is what frees the daemon's socket and listener slot).
    let started = std::time::Instant::now();
    if let Err(e) = splice(a, b, counters.clone()).await {
        tracing::debug!(bridge = %spec.id, "splice ended: {e}");
    }
    tracing::debug!(bridge = %spec.id, conn = conn_id, bytes = counters.bytes_ab.load(Ordering::Relaxed) + counters.bytes_ba.load(Ordering::Relaxed), dur_ms = started.elapsed().as_millis() as u64, "bridge connection closed");
    finish(&inner, Some(&counters));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{nodes::StaticNodes, policy};

    /// The flake in `tests/bridges.rs::local_node_change_rechecks_bridges_that_do_not_touch_it`:
    /// the local node moves gamma → alpha, and a node attach/detach (another
    /// task) reaches the bridges before the router's supervisor rebuilds the
    /// policy. That event must not mark the move as handled, or the rebuild's
    /// `recheck` sees no move and the bridge stays denied for good.
    #[tokio::test]
    async fn a_node_event_between_local_move_and_policy_rebuild_does_not_eat_the_recheck() {
        let cfg = policy::parse("allow = [\"mac -> beta port:9\"]\n\n[[bridge]]\nid = \"pg\"\nfrom = \"alpha:8\"\nto = \"beta:9\"\n").unwrap();
        let nodes = StaticNodes::new();
        nodes.set_local("gamma");
        let pol = Arc::new(RwLock::new(Policy::new(&cfg, Some("gamma"))));
        let (tx, _rx) = broadcast::channel(64);
        let b = Bridges::new(Arc::new(nodes.clone()), pol.clone(), tx);
        let denied = |b: &Bridges| b.state()[0].error.as_deref().is_some_and(|e| e.starts_with("denied"));
        b.configure(&cfg.bridges);
        assert!(denied(&b), "gamma local: mac -> beta doesn't cover alpha");

        nodes.set_local("alpha");
        b.on_node_detached("gamma"); // the node task's event wins the race with the supervisor
        // the supervisor: rebuild_policy → recheck
        *pol.write().unwrap() = Policy::new(&cfg, Some("alpha"));
        b.recheck();
        assert!(!denied(&b), "alpha local again: {:?}", b.state()[0]);
    }
}
