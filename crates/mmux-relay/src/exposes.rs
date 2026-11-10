//! Exposed service ports (B4; bead f25, CONTRACTS §7.2 `exposes`, §12.2
//! `openExpose`): a role names a port (`[roles.web] exposes = { ui = 8080 }`);
//! the Mac's browser and the app's other roles open it **by name**. The relay
//! keeps one dynamic bridge per opener, pointed at the placed instance.
//!
//! ```text
//!  manifests + placement ─► want():
//!    app:<app>/<name>          mac:<auto>  ══► <first in resolve(app, role, mac)>:<port>
//!    app:<app>/<name>@<node>   node:<auto> ══► <first in resolve(app, role, node)>:<port>
//!                              (only after open(app, name, from_app == app, node))
//!  reconcile: new ─► relay.listen{id, port: 0 | last bound} on `from`
//!             target moved ─► same listener, live conns closed, next conn goes to the new holder
//!             gone (app rm, unplaced, fenced) ─► conns closed + relay.unlisten
//!  relay.accepted{listener: ours} ─► adopt ─► open_portfwd(to, port) ─► splice
//! ```
//!
//! The guarantees of today's bridges hold because the same pieces carry the
//! bytes (docs/relay.md §8): the listener is the daemon's `relay.listen`
//! (127.0.0.1 only, ≤ 256 live channels per listener), the splice is
//! `mmux_core::conn::splice` (credit-based flow control). These bridges are
//! **not** in relay.toml: the manifest's `exposes` plus the placement are the
//! grant (port caps implied for these app-owned bridges only), and opening
//! one from another node is allowed only for a node running the same app.
//!
//! Auto ports: the first listen asks for port 0; the bound port is kept, so a
//! reattached daemon listens on the same port again (falls back to 0 if taken).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};

use mmux_core::conn::{splice, ChanStream, Client, SpliceCounters};
use mmux_fleet::{placement, AppManifest, Placement};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, topics},
    methods::m,
    relay::{BusMsg, RelayAccepted, RelayListenParams, RelayUnlistenParams},
    Value,
};
use tokio::{
    sync::{broadcast, watch},
    task::AbortHandle,
};

use crate::{
    bridge::TARGET_WAIT,
    feed::{BridgeState, RelayEvent},
    fleet::FleetState,
    nodes::Nodes,
    router::Relay,
};

/// Bridge id prefix of app-owned bridges.
pub const ID_PREFIX: &str = "app:";
/// How long [`Relay::open_expose`] waits for the opener's listener.
pub const OPEN_WAIT: Duration = Duration::from_secs(10);

/// `app:<app>/<name>` (the Mac's bridge).
pub fn mac_id(app: &str, name: &str) -> String { format!("{ID_PREFIX}{app}/{name}") }

/// `app:<app>/<name>@<node>` (a role's bridge on `node`).
pub fn node_id(app: &str, name: &str, node: &str) -> String { format!("{ID_PREFIX}{app}/{name}@{node}") }

/// Set the app manifests (their `exposes`) and the placement, then reconcile
/// the expose bridges. [`Relay::set_fleet`] re-syncs with the fleet placement
/// later; [`Relay::set_app_manifests`] with new manifests.
pub fn sync(relay: &Relay, placement: &Placement, manifests: &[AppManifest]) {
    let x = relay.exposes();
    {
        let mut st = x.inner.st.lock().unwrap();
        st.placement = Some(placement.clone());
        st.manifests = manifests.iter().map(|m| (m.name.clone(), m.clone())).collect();
    }
    x.reconcile();
}

impl Relay {
    /// Replace the installed apps' manifests (install, upgrade, `apps rm`):
    /// bridges of apps no longer listed go down.
    pub fn set_app_manifests(&self, manifests: &[AppManifest]) {
        let x = self.exposes();
        x.inner.st.lock().unwrap().manifests = manifests.iter().map(|m| (m.name.clone(), m.clone())).collect();
        x.reconcile();
    }

    /// The Mac's port for `app`'s exposed `name`: `(target node, 127.0.0.1 port
    /// on the Mac)` once the listener is bound; `None` while it is not (not
    /// exposed, not placed, Mac daemon not attached yet).
    pub fn expose_port(&self, app: &str, name: &str) -> Option<(String, u16)> { self.exposes().port_of(&mac_id(app, name)) }

    /// A bridge on `from_node` to `app`'s exposed `name`, for a role of
    /// `from_app` running there: the local port on `from_node`. Only within
    /// the same app (`PermissionDenied`, reason `app_scope`); unknown app or
    /// name, or no placed instance → `NotFound` `no_instance`; `from_node`
    /// not connected → `RelayDown`.
    pub async fn open_expose(&self, app: &str, name: &str, from_app: &str, from_node: &str) -> Result<u16, RpcError> { self.exposes().open(app, name, from_app, from_node).await }
}

/// The app-owned bridges of one relay. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Exposes {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Arc<dyn Nodes>,
    events_tx: broadcast::Sender<RelayEvent>,
    st: Mutex<St>,
    /// Bumps on every attach (accepted conns waiting for their target look again).
    attach_gen: watch::Sender<u64>,
    /// Bumps on every bridge state change (`open` waits on it).
    changed: watch::Sender<u64>,
}

#[derive(Default)]
struct St {
    manifests: BTreeMap<String, AppManifest>,
    placement: Option<Placement>,
    /// `(app, name, from_node)` opened by a role ([`Exposes::open`]).
    opened: BTreeSet<(String, String, String)>,
    attached: HashSet<String>,
    bridges: BTreeMap<String, Bridge>,
    /// The local node when `mac` was last resolved.
    last_local: String,
    next_epoch: u64,
    next_conn: u64,
}

/// One wanted bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Want {
    from: String,
    to: String,
    port: u16,
}

struct Bridge {
    id: String,
    want: Want,
    /// Bumped on every (re)listen, detach, re-point: older async results are dropped.
    epoch: u64,
    /// Bound port (kept across reattaches).
    bound: Option<u16>,
    listening: bool,
    pending: Option<u64>,
    error: Option<String>,
    up: bool,
    conns: HashMap<u64, Conn>,
    total: u64,
    done_up: u64,
    done_down: u64,
}

struct Conn {
    task: AbortHandle,
    counters: Option<Arc<SpliceCounters>>,
}

impl Bridge {
    fn new(id: String, want: Want, epoch: u64) -> Bridge {
        Bridge { id, want, epoch, bound: None, listening: false, pending: None, error: None, up: false, conns: HashMap::new(), total: 0, done_up: 0, done_down: 0 }
    }

    fn down_reason(&self, attached: &HashSet<String>) -> Option<String> {
        let w = &self.want;
        if let Some(e) = &self.error {
            Some(format!("listen on {}: {e}", w.from))
        } else if !attached.contains(&w.from) {
            Some(format!("{} is not connected", w.from))
        } else if !self.listening {
            Some(format!("listening on {}…", w.from))
        } else if !attached.contains(&w.to) {
            Some(format!("{} is not connected", w.to))
        } else {
            None
        }
    }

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

/// The first exposing role of `app` that names `name`, and its port.
fn exposed<'a>(m: &'a AppManifest, name: &str) -> Option<(&'a str, u16)> {
    m.roles.iter().find_map(|(r, role)| role.exposes.get(name).map(|p| (r.as_str(), *p)))
}

/// Does `node` run any role of `app`?
fn hosts_app(p: &Placement, app: &str, node: &str) -> bool { p.apps.get(app).is_some_and(|a| a.roles.values().any(|r| r.committed && r.nodes.iter().any(|n| n == node))) }

/// Every bridge the manifests, placement and opens ask for, by id.
fn want(st: &St, local: &str) -> BTreeMap<String, Want> {
    let mut out = BTreeMap::new();
    let Some(p) = &st.placement else { return out };
    for (app, m) in &st.manifests {
        if !p.apps.contains_key(app) {
            continue;
        }
        let mut seen = BTreeSet::new();
        for (role, r) in &m.roles {
            for (name, port) in &r.exposes {
                if !seen.insert(name.clone()) {
                    continue; // two roles expose one name: the first role (name order) wins
                }
                if let Some(to) = placement::resolve(p, app, role, local).into_iter().next() {
                    out.insert(mac_id(app, name), Want { from: local.to_owned(), to, port: *port });
                }
            }
        }
    }
    for (app, name, from) in &st.opened {
        let Some((role, port)) = st.manifests.get(app).and_then(|m| exposed(m, name)) else { continue };
        if !hosts_app(p, app, from) {
            continue;
        }
        if let Some(to) = placement::resolve(p, app, role, from).into_iter().next() {
            out.insert(node_id(app, name, from), Want { from: from.clone(), to, port });
        }
    }
    out
}

fn rpc(code: ErrorCode, msg: impl Into<String>) -> RpcError { RpcError::new(code, msg) }

/// `data.<key>` as a string.
fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v {
        Value::Map(kv) => kv.iter().find(|(k, _)| k.as_str() == Some(key)).and_then(|(_, v)| v.as_str()),
        _ => None,
    }
}

impl Exposes {
    pub(crate) fn new(nodes: Arc<dyn Nodes>, events_tx: broadcast::Sender<RelayEvent>) -> Exposes {
        Exposes { inner: Arc::new(Inner { nodes, events_tx, st: Mutex::new(St::default()), attach_gen: watch::channel(0).0, changed: watch::channel(0).0 }) }
    }

    /// The fleet docs changed: take the placement in force and reconcile.
    pub(crate) fn on_fleet(&self, fleet: &FleetState) {
        self.inner.st.lock().unwrap().placement = fleet.placement().cloned();
        self.reconcile();
    }

    /// The local node may have moved (`mac` re-resolves).
    pub(crate) fn recheck(&self) {
        let moved = self.inner.st.lock().unwrap().last_local != self.inner.local();
        if moved {
            self.reconcile();
        }
    }

    /// Diff-apply [`want`]: new → listen, gone → close + unlisten, target
    /// moved → close live conns (the listener stays: same port).
    fn reconcile(&self) {
        let mut unlisten = Vec::new();
        let mut check = Vec::new();
        {
            let local = self.inner.local();
            let mut st = self.inner.st.lock().unwrap();
            st.last_local = local.clone();
            // forget opens whose app / name / opener is gone
            let keep: BTreeSet<(String, String, String)> = st
                .opened
                .iter()
                .filter(|(app, name, from)| st.manifests.get(app).and_then(|m| exposed(m, name)).is_some() && st.placement.as_ref().is_some_and(|p| hosts_app(p, app, from)))
                .cloned()
                .collect();
            st.opened = keep;
            let want = want(&st, &local);
            let gone: Vec<String> = st.bridges.iter().filter(|(id, b)| want.get(*id).is_none_or(|w| w.from != b.want.from)).map(|(id, _)| id.clone()).collect();
            for id in gone {
                let mut b = st.bridges.remove(&id).unwrap();
                b.close_conns();
                unlisten.push((b.want.from.clone(), id.clone()));
                if b.up {
                    self.inner.emit(RelayEvent::BridgeDown { id, reason: "app bridge removed".into() });
                }
            }
            for (id, w) in want {
                st.next_epoch += 1;
                let e = st.next_epoch;
                match st.bridges.get_mut(&id) {
                    None => {
                        st.bridges.insert(id.clone(), Bridge::new(id.clone(), w, e));
                    }
                    Some(b) if b.want != w => {
                        tracing::debug!(bridge = %id, from = %b.want.to, to = %w.to, "expose target moved");
                        b.close_conns(); // they reach the old holder
                        b.want = w;
                    }
                    Some(_) => {}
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
        self.inner.bump();
    }

    pub(crate) fn on_node_attached(&self, node: &str) {
        self.recheck();
        let ids: Vec<String> = {
            let mut st = self.inner.st.lock().unwrap();
            st.attached.insert(node.to_owned());
            st.next_epoch += 1;
            let e = st.next_epoch;
            for b in st.bridges.values_mut().filter(|b| b.want.from == node) {
                // a reattached daemon has no listeners: listen again (same port)
                b.listening = false;
                b.error = None;
                b.epoch = e;
            }
            st.bridges.keys().cloned().collect()
        };
        self.inner.attach_gen.send_modify(|g| *g += 1);
        for id in ids {
            self.inner.check(&id);
        }
    }

    pub(crate) fn on_node_detached(&self, node: &str) {
        self.recheck();
        let mut st = self.inner.st.lock().unwrap();
        st.attached.remove(node);
        st.next_epoch += 1;
        let e = st.next_epoch;
        let St { bridges, attached, .. } = &mut *st;
        for b in bridges.values_mut() {
            if b.want.from == node {
                b.listening = false;
                b.epoch = e;
            }
            if b.want.from == node || b.want.to == node {
                self.inner.update(b, attached);
            }
        }
        drop(st);
        self.inner.bump();
    }

    /// `relay.accepted` from `node`: ours → spliced here (`None`); anything
    /// else goes back to the relay.toml bridges.
    pub(crate) fn on_accepted(&self, node: &str, ev: RelayAccepted) -> Option<RelayAccepted> {
        let inner = self.inner.clone();
        let mut st = inner.st.lock().unwrap();
        let Some(b) = st.bridges.get(&ev.listener).filter(|b| b.want.from == node) else { return Some(ev) };
        let want = b.want.clone();
        let client = inner.nodes.get(node).as_ref().and_then(|c| c.client())?;
        st.next_conn += 1;
        let conn_id = st.next_conn;
        let id = ev.listener.clone();
        let task = tokio::spawn(accept(inner.clone(), client, ev, id.clone(), want, conn_id));
        st.bridges.get_mut(&id).expect("checked above").conns.insert(conn_id, Conn { task: task.abort_handle(), counters: None });
        None
    }

    /// `mmux.expose.open{name}` from a service (msg.app = its app): answered
    /// here with `{port, node}` (the local port on its own node). `None` = not
    /// an expose request.
    pub(crate) async fn intercept(&self, from: &str, msg: &BusMsg) -> Option<Result<Value, RpcError>> {
        if msg.topic != topics::EXPOSE_OPEN {
            return None;
        }
        let Some(name) = str_field(&msg.data, "name") else { return Some(Err(rpc(ErrorCode::InvalidParams, "mmux.expose.open needs {name}"))) };
        // `app` in data defaults to the sender's own app; the same-app check decides.
        let app = str_field(&msg.data, "app").unwrap_or(&msg.app);
        Some(self.open(app, name, &msg.app, from).await.map(|port| Value::Map(vec![(Value::from("port"), Value::from(port)), (Value::from("node"), Value::from(from))])))
    }

    async fn open(&self, app: &str, name: &str, from_app: &str, from_node: &str) -> Result<u16, RpcError> {
        let id = node_id(app, name, from_node);
        {
            let mut st = self.inner.st.lock().unwrap();
            if st.manifests.get(app).and_then(|m| exposed(m, name)).is_none() {
                return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("app {app} exposes no {name:?}")));
            }
            if from_app != app {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::APP_SCOPE, format!("{name:?} of app {app} is open only to {app}'s own roles (caller: {from_app:?})")));
            }
            let Some(p) = st.placement.clone() else { return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no placement for app {app}"))) };
            if !hosts_app(&p, app, from_node) {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::APP_SCOPE, format!("{from_node} runs no role of app {app}")));
            }
            st.opened.insert((app.to_owned(), name.to_owned(), from_node.to_owned()));
        }
        self.reconcile();
        let mut changed = self.inner.changed.subscribe();
        let wait = async {
            loop {
                {
                    let st = self.inner.st.lock().unwrap();
                    let Some(b) = st.bridges.get(&id) else { return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance of {app}'s {name:?}"))) };
                    if let (true, Some(port)) = (b.listening, b.bound) {
                        return Ok(port);
                    }
                    if let Some(e) = &b.error {
                        return Err(rpc(ErrorCode::Busy, format!("listen on {from_node}: {e}")));
                    }
                }
                let _ = tokio::time::timeout(Duration::from_millis(250), changed.changed()).await;
            }
        };
        match tokio::time::timeout(OPEN_WAIT, wait).await {
            Ok(r) => r,
            Err(_) if !self.inner.st.lock().unwrap().attached.contains(from_node) => Err(rpc(ErrorCode::RelayDown, format!("{from_node} is not connected"))),
            Err(_) => Err(rpc(ErrorCode::Timeout, format!("no listener on {from_node} within {} s", OPEN_WAIT.as_secs()))),
        }
    }

    /// `(target node, bound port)` of bridge `id` while it listens.
    fn port_of(&self, id: &str) -> Option<(String, u16)> {
        let st = self.inner.st.lock().unwrap();
        let b = st.bridges.get(id)?;
        if !b.listening {
            return None;
        }
        Some((b.want.to.clone(), b.bound?))
    }

    pub(crate) fn state(&self) -> Vec<BridgeState> {
        let st = self.inner.st.lock().unwrap();
        st.bridges
            .iter()
            .map(|(id, b)| {
                let (mut up, mut down, mut active) = (b.done_up, b.done_down, 0u32);
                for k in b.conns.values().filter_map(|c| c.counters.as_ref()) {
                    up += k.bytes_ab.load(Ordering::Relaxed);
                    down += k.bytes_ba.load(Ordering::Relaxed);
                    active += 1;
                }
                BridgeState {
                    id: id.clone(),
                    from: format!("{}:{}", b.want.from, b.bound.map(|p| p.to_string()).unwrap_or_else(|| "auto".into())),
                    to: format!("{}:{}", b.want.to, b.want.port),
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
    /// `mac`: the local node, or a node literally named `mac`.
    fn local(&self) -> String { self.nodes.local().unwrap_or_else(|| "mac".into()) }

    fn emit(&self, ev: RelayEvent) { let _ = self.events_tx.send(ev); }

    fn bump(&self) { self.changed.send_modify(|g| *g += 1); }

    fn update(&self, b: &mut Bridge, attached: &HashSet<String>) {
        let reason = b.down_reason(attached);
        let up = reason.is_none();
        if up != b.up {
            b.up = up;
            let id = b.id.clone();
            self.emit(match reason {
                None => RelayEvent::BridgeUp { id },
                Some(reason) => RelayEvent::BridgeDown { id, reason },
            });
        }
    }

    /// Listen if the bridge should; refresh `up`.
    fn check(self: &Arc<Self>, id: &str) {
        let mut st = self.st.lock().unwrap();
        let St { bridges, attached, .. } = &mut *st;
        let Some(b) = bridges.get_mut(id) else { return };
        let want_listen = !b.listening && b.error.is_none() && b.pending != Some(b.epoch) && attached.contains(&b.want.from);
        let (from, port, epoch) = (b.want.from.clone(), b.bound.unwrap_or(0), b.epoch);
        if want_listen {
            b.pending = Some(epoch);
        }
        self.update(b, attached);
        drop(st);
        if want_listen {
            tokio::spawn(listen(self.clone(), id.to_owned(), from, port, epoch));
        }
    }

    fn unlisten(&self, node: &str, id: &str) {
        let Some(client) = self.nodes.get(node).as_ref().and_then(|c| c.client()) else { return };
        let id = id.to_owned();
        tokio::spawn(async move {
            if let Err(e) = client.call::<m::RelayUnlisten>(&RelayUnlistenParams { id: id.clone() }).await {
                tracing::debug!(bridge = %id, "relay.unlisten: {e}");
            }
        });
    }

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
                let _ = tokio::time::timeout(Duration::from_millis(250), gen.changed()).await;
            }
        };
        tokio::time::timeout(TARGET_WAIT, wait).await.unwrap_or_else(|_| Err(format!("{node} not connected within {} s", TARGET_WAIT.as_secs())))
    }
}

/// `relay.listen{id, port}` on the opener's node (port 0 = auto; a kept port
/// that is taken now falls back to auto).
async fn listen(inner: Arc<Inner>, id: String, from: String, port: u16, epoch: u64) {
    let Some(client) = inner.nodes.get(&from).as_ref().and_then(|c| c.client()) else {
        if let Some(b) = inner.st.lock().unwrap().bridges.get_mut(&id).filter(|b| b.pending == Some(epoch)) {
            b.pending = None;
        }
        return;
    };
    let mut r = client.call::<m::RelayListen>(&RelayListenParams { id: id.clone(), port }).await;
    if r.is_err() && port != 0 {
        r = client.call::<m::RelayListen>(&RelayListenParams { id: id.clone(), port: 0 }).await;
    }
    let mut st = inner.st.lock().unwrap();
    let St { bridges, attached, .. } = &mut *st;
    let Some(b) = bridges.get_mut(&id).filter(|b| b.want.from == from) else {
        drop(st);
        if r.is_ok() {
            inner.unlisten(&from, &id); // removed while listening
        }
        return;
    };
    if b.pending == Some(epoch) {
        b.pending = None;
    }
    if b.epoch != epoch {
        return; // reattached / detached meanwhile: that event listens again
    }
    match r {
        Ok(res) => {
            tracing::info!(bridge = %id, node = %from, port = res.port, "expose listening");
            b.listening = true;
            b.bound = Some(res.port);
            b.error = None;
        }
        Err(e) => {
            tracing::warn!(bridge = %id, "relay.listen on {from}: {e}");
            b.error = Some(e.to_string());
        }
    }
    inner.update(b, attached);
    drop(st);
    inner.bump();
}

/// One accepted connection: adopt it on the opener's node, reach the target, splice.
async fn accept(inner: Arc<Inner>, client_a: Client, ev: RelayAccepted, id: String, want: Want, conn_id: u64) {
    let finish = |inner: &Inner, counters: Option<&SpliceCounters>| {
        let mut st = inner.st.lock().unwrap();
        if let Some(b) = st.bridges.get_mut(&id) {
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
            tracing::debug!(bridge = %id, "adopt: {e}");
            return finish(&inner, None);
        }
    };
    let b = match inner.wait_attached(&want.to).await {
        Ok(cb) => ChanStream::open_portfwd(&cb, want.port).await.map_err(|e| format!("{}:{}: {e}", want.to, want.port)),
        Err(e) => Err(e),
    };
    let b = match b {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(bridge = %id, err = %e, "expose target unreachable; connection dropped");
            a.close().await;
            return finish(&inner, None);
        }
    };
    let counters = Arc::new(SpliceCounters::default());
    let live = {
        let mut st = inner.st.lock().unwrap();
        match st.bridges.get_mut(&id).filter(|br| br.want == want && br.conns.contains_key(&conn_id)) {
            Some(br) => {
                br.total += 1;
                br.conns.get_mut(&conn_id).unwrap().counters = Some(counters.clone());
                true
            }
            None => false,
        }
    };
    if !live {
        a.close().await;
        return finish(&inner, None);
    }
    let started = std::time::Instant::now();
    if let Err(e) = splice(a, b, counters.clone()).await {
        tracing::debug!(bridge = %id, "splice ended: {e}");
    }
    tracing::debug!(bridge = %id, conn = conn_id, bytes = counters.bytes_ab.load(Ordering::Relaxed) + counters.bytes_ba.load(Ordering::Relaxed), dur_ms = started.elapsed().as_millis() as u64, "expose connection closed");
    finish(&inner, Some(&counters));
}
