//! The daemon end of the network layer (CONTRACTS §5.5, §6.5, §6.6.2, §9.8; bead f22).
//!
//! ```text
//!  signed Network + Roster (+ Placement) docs ─► Net::reload ─► Net::apply(&Topology, me)
//!     RouteTable::build ─► NetRouter (Bus::set_router)     Topology ─► NetGateway (Bus::set_gateway)
//!     LinkPlan per fabric (not relay-mac, not a Mac hub, not our own hub)
//!        └─► SessionClient (ws built in │ [[driver]] via StdioDriver once consented)
//!               signer = machine key, token = $<auth.env> from the daemon's environment
//!               each SessionStream ─► server::handle_conn (the hub drives it: relay.attach{fabric})
//!     plans gone / changed ─► SessionHandle::close (bye) ─► the stream ends ─► the attachment goes
//!  net.status ─► NetStatus (per fabric: session state | relay attachment, rtt, queued durable,
//!               attached = in the router's up set)
//!  topic net.link on every change (Bus::relay_changes: at once on attach / detach; else the tick)
//!  net.path ─► Topology::path + mmux.net.ping (≤ 5 s)      wait_routable ─► `mmux net wait`
//! ```
//!
//! Routing (§6.5): a fabric is *up* when the bus holds its relay attachment
//! (`default` stands in for this node's relay-mac fabrics: the Mac relay
//! attaches without a fabric) **and**, for a dialed fabric, its session is
//! `Up`. `route::next` prefers up fabrics and otherwise returns an attached
//! one (the session layer buffers and replays; durable messages also wait in
//! the bus queue). Without a network doc the router is the legacy one:
//! `default` if attached, else the only attachment.
//!
//! *Attached* (`FabricStatus::attached`) is exactly that up set. A dialed link reads `up` as
//! soon as its session is, but the hub drives the node over the session: its HostConn moves
//! onto a new session after its reconnect backoff (20 ms ± 20 %) and sends `relay.attach`, and
//! only then does the fabric route. An attachment made over an earlier session of the link
//! (closed plan, resume lost) is *superseded*: it counts for nothing until the hub re-attaches.

pub mod dial;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock, RwLock, Weak},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_fleet::{
    network::{format_path, LinkPlan, LINK_RELAY_MAC, MAC},
    placement,
    route::{self, RouteTable},
    MachineKey, NextHop, Placement, Roster, Topology,
};
use mmux_link::{
    session::{LinkState, SessionClient, SessionHandle, SessionOpts},
    stdio::{DriverSpec, StdioDriver},
    LinkDriver,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, parse_role_target, reason, t as ft, FabricStatus, NetPath, NetPathParams, NetStatus, ROLE_PREFIX},
    relay::{BusKind, BusMsg, BusPublishParams},
    value::Value,
    Event,
};

use crate::{
    apps::fleetdocs::MACHINE_KEY_FILE,
    bus::{Bus, BusRouter, BusSink, GatewayCheck, NotAGateway, DEFAULT_FABRIC},
    daemon::Daemon,
};

/// `net.path` round trip: a request to the target node's daemon.
pub const NET_PING: &str = "mmux.net.ping";
/// The bus sink source the ping handler registers under.
pub const SINK_SOURCE: &str = "net";
/// `net.path` waits at most this long for the ping.
pub const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// Attachment changes (the bus has no hook) are noticed this often.
const TICK: Duration = Duration::from_millis(200);
/// Rate-limit bucket of the daemon's own pings.
const PING_CONN: u64 = u64::MAX - 3;
/// f57: default cap of the redial backoff (daemon.toml `[net] redial_max_ms`): a hub that is
/// reachable again is redialed within this (+20 % jitter), so a link recovers in ≤ 5 s, well
/// inside app leases (CONTRACTS §5.2.3 had 30 s; a hub restart then cost devboxes their leases).
pub const REDIAL_MAX: Duration = Duration::from_secs(3);

/// f57: how long the hub may leave a ping unanswered before the link reports `stale` instead of
/// `up` (and stops counting as up for routing): `[net] stale_after_ms`, else 2 × the fabric
/// heartbeat (one pong missed, plus slack; the session gives up at 2 × heartbeat + min(5 s, heartbeat)).
pub fn stale_after(cfg: &crate::config::NetSection, heartbeat: Duration) -> Duration {
    if cfg.stale_after_ms > 0 {
        Duration::from_millis(cfg.stale_after_ms)
    } else {
        heartbeat * 2
    }
}

/// Link sessions of this daemon, one per fabric it dials.
pub struct Net {
    sh: Arc<Shared>,
}

/// What the network doc says for this node.
#[derive(Clone)]
struct View {
    topo: Topology,
    table: RouteTable,
    me: String,
    version: u64,
    /// A placement doc is held (role targets resolve at the origin).
    placed: bool,
    /// Fabrics of this node whose hub is the Mac relay (attached as `default`).
    relay_mac: BTreeSet<String>,
}

/// One dialed fabric.
struct Link {
    key: String,
    plan: LinkPlan,
    hub: String,
    handle: Arc<Mutex<Option<SessionHandle>>>,
    error: Arc<Mutex<Option<String>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(h) = self.handle.lock().unwrap().take() {
            h.close();
        }
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// Last reported state of one fabric (for `since_ms` and `net.link`).
#[derive(Clone, PartialEq)]
struct Tracked {
    status: FabricStatus,
}

struct Shared {
    bus: Weak<Bus>,
    daemon: OnceLock<Weak<Daemon>>,
    view: RwLock<Option<View>>,
    links: Mutex<BTreeMap<String, Link>>,
    tracked: Mutex<BTreeMap<String, Tracked>>,
    env: RwLock<dial::EnvFn>,
    drivers: RwLock<BTreeMap<String, Arc<dyn LinkDriver>>>,
    opts: RwLock<SessionOpts>,
    ticker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    net_cfg: RwLock<crate::config::NetSection>, // f57: [net] redial / stale timers
    /// Per dialed fabric: the relay conn attached over an earlier session of its link (the plan
    /// was replaced, or resume was lost and the session yielded a new stream). It does not count
    /// as attached; dropped once the bus holds another conn for the fabric (or none).
    superseded: Mutex<BTreeMap<String, u64>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(t) = self.ticker.lock().unwrap().take() {
            t.abort();
        }
    }
}

fn now_ms() -> u64 { crate::now_ms() }

fn state_name(s: &LinkState) -> &'static str {
    match s {
        LinkState::Connecting => "connecting",
        LinkState::Up { .. } => "up",
        LinkState::Down { .. } => "down",
        LinkState::Closed => "closed",
    }
}

/// f57: `up`, or `stale` when the hub has not answered a ping within `stale_after` (half-open,
/// frozen hub, our writes stuck): the link must not claim `up` while the hub cannot hear us.
fn live_state(h: &SessionHandle, stale_after: Duration) -> &'static str {
    match h.silent_for() {
        Some(silent) if silent > stale_after => "stale",
        Some(_) => "up",
        None => state_name(&h.state().borrow()),
    }
}

impl Net {
    pub fn new(bus: Arc<Bus>) -> Arc<Net> {
        let sh = Arc::new(Shared {
            bus: Arc::downgrade(&bus),
            daemon: OnceLock::new(),
            view: RwLock::new(None),
            links: Mutex::new(BTreeMap::new()),
            tracked: Mutex::new(BTreeMap::new()),
            env: RwLock::new(dial::process_env()),
            drivers: RwLock::new(BTreeMap::new()),
            opts: RwLock::new(SessionOpts { backoff_max: REDIAL_MAX, ..SessionOpts::default() }), // f57: redial cap
            ticker: Mutex::new(None),
            net_cfg: RwLock::new(crate::config::NetSection::default()), // f57
            superseded: Mutex::new(BTreeMap::new()),
        });
        bus.set_router(Arc::new(NetRouter(Arc::downgrade(&sh))));
        Arc::new(Net { sh })
    }

    /// Called once when the daemon is built: the ping handler, the status
    /// ticker, and the network doc held on disk. `[apps] enabled = false`:
    /// nothing (an old daemon has no network layer).
    pub fn bind(&self, d: &Arc<Daemon>) {
        let _ = self.sh.daemon.set(Arc::downgrade(d));
        if !d.apps.enabled() {
            return;
        }
        {
            // f57: [net] timers from daemon.toml (set_session_opts, a test seam, still wins)
            let net = d.cfg.daemon.net.clone();
            self.sh.opts.write().unwrap().backoff_max = Duration::from_millis(net.redial_max_ms.max(1));
            *self.sh.net_cfg.write().unwrap() = net;
        }
        d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(PingSink(Arc::downgrade(&d.bus))) as Arc<dyn BusSink>]);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&self.sh);
            let mut relays = d.bus.relay_changes();
            let t = rt.spawn(async move {
                loop {
                    // an attach / detach is seen at once (net.link `attached`); the rest on the tick
                    tokio::select! {
                        _ = tokio::time::sleep(TICK) => {}
                        r = relays.changed() => if r.is_err() { return },
                    }
                    let Some(sh) = weak.upgrade() else { return };
                    sh.refresh();
                }
            });
            *self.sh.ticker.lock().unwrap() = Some(t);
        }
        self.reload();
    }

    /// Test seam: the daemon environment the tokens are read from.
    pub fn set_env(&self, env: dial::EnvFn) { *self.sh.env.write().unwrap() = env; }

    /// Test seam: use `driver` for every plan whose transport is `name`
    /// (`ws` replaces the built-in driver). Takes effect on the next dial.
    pub fn set_driver(&self, name: &str, driver: Arc<dyn LinkDriver>) { self.sh.drivers.write().unwrap().insert(name.to_owned(), driver); }

    /// Session timers (backoff, resume window); the heartbeat comes from each fabric.
    pub fn set_session_opts(&self, opts: SessionOpts) { *self.sh.opts.write().unwrap() = opts; }

    /// f57 test seam: the `[net]` timers (stale window) without a daemon.toml.
    pub fn set_net_config(&self, cfg: crate::config::NetSection) { *self.sh.net_cfg.write().unwrap() = cfg; }

    /// Re-read the held Network, Roster and Placement docs and apply them.
    /// Called at boot and whenever a doc is accepted.
    pub fn reload(&self) {
        let Some(d) = self.sh.daemon() else { return };
        if !d.apps.enabled() {
            return;
        }
        let fd = &d.apps.fleetdocs;
        let Some((version, cfg)) = fd.network() else {
            tracing::debug!("net: no network doc held; legacy routing");
            self.clear();
            return;
        };
        let roster: Roster = fd.roster().map(|(_, r)| r).unwrap_or_default();
        let topo = Topology::build(&cfg, &roster);
        let me = machine_key(&d).and_then(|k| roster.machines.iter().find(|(_, m)| m.sign_pub == k.public().0).map(|(n, _)| n.clone())).unwrap_or_else(|| d.bus.node());
        if me.is_empty() {
            tracing::info!("net: network doc v{version} held, but this node is not in the roster yet");
            self.clear();
            return;
        }
        tracing::info!(node = %me, version, "net: applying the network doc");
        self.apply_versioned(&topo, &me, version);
    }

    /// Apply a topology for node `me` (CONTRACTS §5.5): route table, gateway
    /// check, one session per dialed fabric; sessions of plans that are gone
    /// or changed are closed.
    pub fn apply(&self, topo: &Topology, me: &str) { let v = self.sh.view.read().unwrap().as_ref().map_or(0, |v| v.version); self.apply_versioned(topo, me, v) } // f41: the read guard no longer lives through apply_versioned (it deadlocked on the view's write lock)

    fn apply_versioned(&self, topo: &Topology, me: &str, version: u64) {
        let sh = &self.sh;
        let d = sh.daemon();
        let placement: Option<Placement> = d.as_ref().and_then(|d| d.apps.fleetdocs.placement()).map(|(_, p)| p);
        let placed = placement.is_some();
        let table = RouteTable::build(topo, &placement.unwrap_or_default(), me);
        let plans = topo.links_for(me);
        let relay_mac: BTreeSet<String> = table
            .fabrics()
            .iter()
            .filter(|f| topo.hub_of(f).is_some_and(|h| h.mac) || plans.iter().any(|p| p.fabric == **f && p.link == LINK_RELAY_MAC))
            .cloned()
            .collect();
        *sh.view.write().unwrap() = Some(View { topo: topo.clone(), table, me: me.to_owned(), version, placed, relay_mac: relay_mac.clone() });
        if let Some(bus) = sh.bus.upgrade() {
            if bus.node().is_empty() {
                bus.set_node(me);
            }
            bus.set_gateway(Arc::new(NetGateway { topo: topo.clone(), me: me.to_owned(), relay_mac }));
        }

        // first dialed plan per fabric, in try order
        let mut want: BTreeMap<String, (LinkPlan, String)> = BTreeMap::new();
        for p in plans {
            let hub = topo.hub_of(&p.fabric).unwrap_or_default();
            if want.contains_key(&p.fabric) || !dial::dialed(&p, hub.node.as_deref(), hub.mac, me) {
                continue;
            }
            let label = hub.node.clone().or(hub.url.clone()).unwrap_or_default();
            want.insert(p.fabric.clone(), (p, label));
        }
        let env = sh.env.read().unwrap().clone();
        let key = d.as_ref().and_then(machine_key);
        let mut start = Vec::new();
        {
            let mut links = sh.links.lock().unwrap();
            let mut gone: Vec<Link> = Vec::new();
            let fabrics: Vec<String> = links.keys().cloned().collect();
            for f in fabrics {
                // a link that never started (no key / token / driver) is retried on every apply
                let l = &links[&f];
                let running = l.task.as_ref().is_some_and(|t| !t.is_finished());
                let keep = running && want.get(&f).is_some_and(|(p, _)| l.key == dial::plan_key(p, dial::token(p, &env).ok().flatten().as_deref()));
                if !keep {
                    gone.extend(links.remove(&f));
                }
            }
            for (f, (plan, hub)) in want {
                if links.contains_key(&f) {
                    continue;
                }
                let tok = dial::token(&plan, &env);
                let k = dial::plan_key(&plan, tok.as_ref().ok().cloned().flatten().as_deref());
                let link = Link { key: k, plan: plan.clone(), hub: hub.clone(), handle: Arc::new(Mutex::new(None)), error: Arc::new(Mutex::new(None)), task: None };
                match (&key, tok) {
                    (None, _) => {
                        tracing::warn!(fabric = %f, hub = %hub, "net: not enrolled (no machine key); the link is not dialed");
                        *link.error.lock().unwrap() = Some("not enrolled: no machine key to sign the link proof".into())
                    }
                    (_, Err(e)) => {
                        tracing::warn!(fabric = %f, hub = %hub, err = %e, "net: link auth unavailable; the link is not dialed");
                        *link.error.lock().unwrap() = Some(e)
                    }
                    (Some(key), Ok(tok)) => start.push((f.clone(), plan, hub, key.clone(), tok, link.handle.clone(), link.error.clone())),
                }
                links.insert(f, link);
            }
            for l in &gone {
                tracing::info!(fabric = %l.plan.fabric, "net: link plan gone or changed; closing the session");
                sh.supersede(&l.plan.fabric);
            }
            drop(gone); // Link::drop: close (bye), stop redialing
        }
        for (fabric, plan, hub, key, tok, slot, err) in start {
            let task = sh.start_session(me, plan, hub, key, tok, slot, err);
            if let Some(l) = sh.links.lock().unwrap().get_mut(&fabric) {
                l.task = Some(task);
            }
        }
        sh.refresh();
    }

    /// No network doc: legacy routing, no sessions.
    fn clear(&self) {
        *self.sh.view.write().unwrap() = None;
        let gone: Vec<Link> = std::mem::take(&mut *self.sh.links.lock().unwrap()).into_values().collect();
        for l in &gone {
            self.sh.supersede(&l.plan.fabric);
        }
        drop(gone);
        if let Some(bus) = self.sh.bus.upgrade() {
            bus.set_gateway(Arc::new(NotAGateway));
        }
        self.sh.refresh();
    }

    /// The fabric a message to `to` (node | `mac` | `role:<app>/<role>`) of
    /// `app` leaves on right now (the router's choice; topology fabric names).
    pub fn next_hop(&self, to: &str, app: &str) -> Result<NextHop, RpcError> {
        let attached = self.sh.attached();
        let up = self.sh.up_set(&attached);
        let view = self.sh.view.read().unwrap().clone().ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::NO_ROUTE, "no network doc held"))?;
        let mut t = view.table.clone();
        t.reachable_fabrics(&up);
        route::next(&t, to, app).map_err(|r| route_error(r, to))
    }

    /// `net.status`.
    pub fn status(&self, node: &str) -> NetStatus {
        let fabrics = self.sh.compute();
        let view = self.sh.view.read().unwrap().clone();
        let queued = self.sh.bus.upgrade().map_or(0, |b| b.queued()) as u32;
        let node = view.as_ref().map(|v| v.me.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| node.to_owned());
        NetStatus { node, fabrics, queued, network_version: view.map_or(0, |v| v.version) }
    }

    /// `net.path{from?, to}`: the topology path; measured when `from` is this node.
    pub async fn path(&self, p: &NetPathParams) -> Result<NetPath, RpcError> {
        let view = self.sh.view.read().unwrap().clone().ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::NO_ROUTE, "no network doc held on this node"))?;
        let from = p.from.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| view.me.clone());
        let to = match p.to.strip_prefix(ROLE_PREFIX) {
            Some(_) => {
                let (app, role) = parse_role_target(&p.to).ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, format!("invalid role target {:?}", p.to)))?;
                let placement = self.sh.daemon().and_then(|d| d.apps.fleetdocs.placement()).map(|(_, p)| p).unwrap_or_default();
                placement::resolve(&placement, app, role, &from).into_iter().next().ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance of {app}/{role}")))?
            }
            None => p.to.clone(),
        };
        let hops = view.topo.path(&from, &to).map_err(|e| fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, e.to_string()))?;
        let ms = if from == view.me && to != view.me { self.ping(&to).await } else { None };
        Ok(NetPath { text: format_path(&hops, ms), hops, ms })
    }

    /// One `mmux.net.ping` request to `to`'s daemon; the round trip in ms.
    async fn ping(&self, to: &str) -> Option<u32> {
        let bus = self.sh.bus.upgrade()?;
        let p = BusPublishParams { topic: NET_PING.into(), kind: BusKind::Request, to: Some(to.to_owned()), timeout_ms: PING_TIMEOUT.as_millis() as u64, ..Default::default() };
        let t0 = Instant::now();
        match tokio::time::timeout(PING_TIMEOUT, bus.publish(PING_CONN, p)).await {
            Ok(Ok(_)) => Some(t0.elapsed().as_millis().max(1) as u32),
            Ok(Err(e)) => {
                tracing::debug!(%to, "net.path: ping: {}", e.message);
                None
            }
            Err(_) => {
                tracing::debug!(%to, dur_ms = PING_TIMEOUT.as_millis() as u64, "net.path: ping timed out");
                None
            }
        }
    }
}

/// `no_route` / `no_instance` as wire errors.
fn route_error(r: &'static str, to: &str) -> RpcError {
    match r {
        reason::NO_INSTANCE => fleet_error(ErrorCode::NotFound, r, format!("no instance for {to}")),
        _ => fleet_error(ErrorCode::RelayDown, r, format!("no route to {to}")),
    }
}

/// The machine key, if this daemon is enrolled (never created here).
fn machine_key(d: &Arc<Daemon>) -> Option<Arc<MachineKey>> {
    let path = d.apps.fleetdocs.dir().join(MACHINE_KEY_FILE);
    if !path.exists() {
        return None;
    }
    MachineKey::load_or_create(&path).ok().map(Arc::new)
}

impl Shared {
    fn daemon(&self) -> Option<Arc<Daemon>> { self.daemon.get().and_then(Weak::upgrade) }

    /// Fabrics the bus holds a relay attachment for (not one made over an earlier session of the link).
    fn attached(&self) -> BTreeSet<String> {
        let Some(bus) = self.bus.upgrade() else { return BTreeSet::new() };
        let conns = bus.relay_conns();
        let mut old = self.superseded.lock().unwrap();
        old.retain(|f, id| conns.iter().any(|(g, c)| g == f && c == id)); // re-attached or detached: forget it
        conns.into_iter().filter(|(f, id)| old.get(f) != Some(id)).map(|(f, _)| f).collect()
    }

    /// The link of `fabric` is leaving its session (plan closed, or a new session replaced it):
    /// the attachment the bus holds for it now was made over that session.
    fn supersede(&self, fabric: &str) {
        if let Some(id) = self.bus.upgrade().and_then(|b| b.relay_of(fabric)) {
            tracing::debug!(%fabric, conn = id, "net: the attachment belongs to an earlier link session");
            self.superseded.lock().unwrap().insert(fabric.to_owned(), id);
        }
    }

    /// Whether a dialed fabric's session is up and the hub answers its pings (`true` for fabrics not dialed).
    fn link_up(&self, fabric: &str) -> bool {
        match self.links.lock().unwrap().get(fabric) {
            None => true,
            Some(l) => l.handle.lock().unwrap().as_ref().is_some_and(|h| live_state(h, self.stale_after(&l.plan)) == "up"), // f57: stale is not up
        }
    }

    /// f57: the stale window of a link (its fabric's heartbeat).
    fn stale_after(&self, plan: &LinkPlan) -> Duration { stale_after(&self.net_cfg.read().unwrap(), Duration::from_millis(plan.heartbeat_ms.max(100))) }

    /// The attachment a topology fabric is filed under (`default` for the Mac relay).
    fn attachment(view: &View, attached: &BTreeSet<String>, fabric: &str) -> Option<String> {
        if attached.contains(fabric) {
            Some(fabric.to_owned())
        } else if view.relay_mac.contains(fabric) && attached.contains(DEFAULT_FABRIC) {
            Some(DEFAULT_FABRIC.to_owned())
        } else {
            None
        }
    }

    /// Topology fabrics of this node that are attached and whose link is up.
    fn up_set(&self, attached: &BTreeSet<String>) -> BTreeSet<String> {
        let Some(view) = self.view.read().unwrap().clone() else { return BTreeSet::new() };
        view.table.fabrics().iter().filter(|f| Self::attachment(&view, attached, f).is_some() && self.link_up(f)).cloned().collect()
    }

    /// Start the session for one plan; every yielded stream gets `handle_conn`.
    #[allow(clippy::too_many_arguments)]
    fn start_session(
        self: &Arc<Self>,
        me: &str,
        plan: LinkPlan,
        hub: String,
        key: Arc<MachineKey>,
        token: Option<String>,
        slot: Arc<Mutex<Option<SessionHandle>>>,
        err: Arc<Mutex<Option<String>>>,
    ) -> tokio::task::JoinHandle<()> {
        let sh = Arc::downgrade(self);
        let me = me.to_owned();
        let mut opts = self.opts.read().unwrap().clone();
        opts.heartbeat = Duration::from_millis(plan.heartbeat_ms.max(100));
        tokio::spawn(async move {
            let driver = {
                let Some(s) = sh.upgrade() else { return };
                s.driver_for(&plan).await
            };
            let driver = match driver {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(fabric = %plan.fabric, link = %plan.link, err = %e, "net: no link driver; the link is not dialed");
                    *err.lock().unwrap() = Some(e);
                    if let Some(s) = sh.upgrade() {
                        s.refresh();
                    }
                    return;
                }
            };
            let target = dial::target(&plan, &hub, token.clone());
            let hello = dial::hello(&plan, &me, token);
            tracing::info!(fabric = %plan.fabric, link = %plan.link, describe = %dial::describe(&plan), "net: dialing the fabric hub");
            let signer = Arc::new(dial::LinkKeySigner { node: me.clone(), key });
            let (mut streams, handle) = SessionClient::start_with(driver, target, hello, signer, opts);
            let mut state = handle.state();
            *slot.lock().unwrap() = Some(handle);
            if let Some(s) = sh.upgrade() {
                s.refresh();
            }
            loop {
                tokio::select! {
                    s = streams.recv() => {
                        let Some(stream) = s else { break };
                        let Some(s) = sh.upgrade() else { break };
                        // a new session (first, or resume lost): an attachment held now came over an earlier one
                        s.supersede(&plan.fabric);
                        s.refresh();
                        let Some(d) = s.daemon() else { break };
                        tracing::info!(fabric = %plan.fabric, session = %stream.session(), "net: link session stream; serving the hub");
                        tokio::spawn(crate::server::handle_conn(d, stream));
                    }
                    r = state.changed() => {
                        if r.is_err() { break; }
                        let st = state.borrow_and_update().clone();
                        match &st {
                            LinkState::Down { reason, retry_in_ms } => {
                                tracing::debug!(fabric = %plan.fabric, hub = %hub, err = %reason, retry_in_ms, "net: link session down; redialing");
                                *err.lock().unwrap() = Some(reason.clone());
                            }
                            LinkState::Up { rtt_ms, .. } => tracing::debug!(fabric = %plan.fabric, hub = %hub, rtt_ms = ?rtt_ms, "net: link session up"),
                            LinkState::Closed => tracing::debug!(fabric = %plan.fabric, hub = %hub, "net: link session closed"),
                            LinkState::Connecting => {}
                        }
                        tracing::debug!(fabric = %plan.fabric, state = state_name(&st), "net: link state");
                        let Some(s) = sh.upgrade() else { break };
                        s.refresh();
                    }
                }
            }
        })
    }

    /// The driver for a plan: a test override, the built-in ws driver, or a
    /// consented `[[driver]]` (its sha256 approved in some app's consent).
    async fn driver_for(&self, plan: &LinkPlan) -> Result<Arc<dyn LinkDriver>, String> {
        let name = dial::transport(plan).to_owned();
        if let Some(d) = self.drivers.read().unwrap().get(&name) {
            return Ok(d.clone());
        }
        if dial::is_ws(plan) {
            return Ok(dial::ws_driver(plan));
        }
        let decl = self.view.read().unwrap().as_ref().and_then(|v| v.topo.config().driver.iter().find(|d| d.name == name).cloned()).ok_or_else(|| format!("unknown link driver {name}"))?;
        let d = self.daemon().ok_or("daemon gone")?;
        let sha = decl.sha256.trim_start_matches("sha256:").to_ascii_lowercase();
        let consent = d.apps.fleetdocs.policy().map(|(_, p)| p.consent).unwrap_or_default();
        let app = consent.values().find(|c| c.drivers.iter().any(|s| s.trim_start_matches("sha256:").eq_ignore_ascii_case(&sha))).map(|c| c.app.clone());
        let Some(app) = app else {
            return Err(format!("{}: driver {name} (sha256 {sha:.12}) is not approved in any consent", reason::CONSENT_REQUIRED));
        };
        let dir = d.apps.bundles.active_dir(&app).unwrap_or_else(|| d.apps.fleetdocs.dir().to_path_buf());
        let spec = DriverSpec { name: name.clone(), exec: decl.exec.clone(), dir, env: BTreeMap::new(), sha256: sha };
        StdioDriver::spawn(spec).await.map(|s| Arc::new(s) as Arc<dyn LinkDriver>).map_err(|e| format!("driver {name}: {e}"))
    }

    /// Per-fabric status, `since_ms` tracked across calls.
    fn compute(&self) -> Vec<FabricStatus> {
        let attached = self.attached();
        let Some(view) = self.view.read().unwrap().clone() else {
            // legacy: one entry per relay attachment
            return attached
                .into_iter()
                .map(|f| FabricStatus { link: if f == DEFAULT_FABRIC { LINK_RELAY_MAC.into() } else { String::new() }, hub: if f == DEFAULT_FABRIC { MAC.into() } else { String::new() }, fabric: f, state: "up".into(), attached: Some(true), ..Default::default() }) // legacy routing: any attachment
                .map(|s| self.since(s))
                .collect();
        };
        let up = self.up_set(&attached);
        let pending = self.bus.upgrade().map(|b| b.pending()).unwrap_or_default();
        let mut queued: BTreeMap<String, u32> = BTreeMap::new();
        {
            let mut t = view.table.clone();
            t.reachable_fabrics(&up);
            for m in &pending {
                let f = match m.to.as_deref().filter(|t| !t.is_empty()) {
                    Some(to) => route::next(&t, to, &m.app).map(|h| h.fabric).ok(),
                    None => view.table.fabrics().first().cloned(),
                };
                if let Some(f) = f {
                    *queued.entry(f).or_default() += 1;
                }
            }
        }
        let plans = view.topo.links_for(&view.me);
        let links = self.links.lock().unwrap();
        let mut out = Vec::new();
        for f in view.table.fabrics() {
            let mut s = FabricStatus { fabric: f.clone(), queued: queued.get(f).copied().unwrap_or(0), attached: Some(up.contains(f)), ..Default::default() };
            match links.get(f) {
                Some(l) => {
                    s.link = l.plan.link.clone();
                    s.hub = l.hub.clone();
                    s.describe = dial::describe(&l.plan);
                    s.last_error = l.error.lock().unwrap().clone();
                    let stale_after = self.stale_after(&l.plan); // f57
                    let st = l.handle.lock().unwrap().as_ref().map(|h| (h.state().borrow().clone(), live_state(h, stale_after))); // f57: + liveness
                    match st.map(|(st, live)| (st, live == "stale")) {
                        Some((LinkState::Up { .. }, true)) => s.state = "stale".into(), // f57: no pong within the window
                        Some((LinkState::Up { since_ms, rtt_ms }, false)) => {
                            s.state = "up".into();
                            s.since_ms = since_ms;
                            s.rtt_ms = rtt_ms;
                        }
                        Some((LinkState::Down { retry_in_ms, .. }, _)) => {
                            s.state = "down".into();
                            s.retry_in_ms = Some(retry_in_ms);
                        }
                        Some((st, _)) => s.state = state_name(&st).into(), // f57: tuple
                        None if s.last_error.is_some() => s.state = "down".into(),
                        None => s.state = "connecting".into(),
                    }
                }
                None => {
                    let p = plans.iter().find(|p| p.fabric == *f);
                    s.link = p.map(|p| p.link.clone()).unwrap_or_default();
                    let hub = view.topo.hub_of(f).unwrap_or_default();
                    s.hub = hub.node.or(hub.url).unwrap_or_default();
                    s.describe = if view.relay_mac.contains(f) { LINK_RELAY_MAC.into() } else { format!("hub on {}", view.me) };
                    s.state = if Self::attachment(&view, &attached, f).is_some() { "up" } else { "down" }.into();
                }
            }
            out.push(s);
        }
        drop(links);
        out.into_iter().map(|s| self.since(s)).collect()
    }

    /// `since_ms`: when the state last changed (Up carries the session's own);
    /// `attached_since_ms`: when the fabric last became attached (0 while not).
    fn since(&self, mut s: FabricStatus) -> FabricStatus {
        let tracked = self.tracked.lock().unwrap();
        let prev = tracked.get(&s.fabric).map(|p| &p.status);
        let now = now_ms();
        if s.since_ms == 0 {
            s.since_ms = match prev {
                Some(p) if p.state == s.state => p.since_ms,
                _ => now,
            };
        }
        if s.attached == Some(true) {
            s.attached_since_ms = match prev {
                Some(p) if p.attached == Some(true) && p.attached_since_ms > 0 => p.attached_since_ms,
                _ => now,
            };
        }
        s
    }

    /// Recompute; `net.link` for every fabric whose state, error or queue changed.
    fn refresh(&self) {
        let out = self.compute();
        let mut changed = Vec::new();
        {
            let mut tracked = self.tracked.lock().unwrap();
            let names: BTreeSet<String> = out.iter().map(|s| s.fabric.clone()).collect();
            tracked.retain(|f, p| {
                let keep = names.contains(f);
                if !keep {
                    tracing::info!(fabric = %f, link = %p.status.link, hub = %p.status.hub, "net: fabric no longer in this node's plan");
                }
                keep
            });
            for s in &out {
                log_transition(tracked.get(&s.fabric).map(|p| &p.status), s);
                let differs = tracked.get(&s.fabric).is_none_or(|p| p.status.state != s.state || p.status.attached != s.attached || p.status.last_error != s.last_error || p.status.queued != s.queued || p.status.link != s.link);
                if differs {
                    changed.push(s.clone());
                }
                tracked.insert(s.fabric.clone(), Tracked { status: s.clone() });
            }
        }
        if changed.is_empty() {
            return;
        }
        let Some(d) = self.daemon() else { return };
        for s in changed {
            tracing::debug!(fabric = %s.fabric, state = %s.state, attached = ?s.attached, queued = s.queued, "net.link");
            match Event::typed::<ft::NetLink>(&s) {
                Ok(ev) => {
                    let _ = d.events.send(ev); // no subscriber is fine
                }
                Err(e) => tracing::warn!(fabric = %s.fabric, err = %e, "net: encode net.link"),
            }
        }
    }
}

/// One info/warn line per fabric attach/detach and link state transition (the `net.link`
/// topic carries every change; this is the daemon-log trail of the ones that matter).
fn log_transition(prev: Option<&FabricStatus>, s: &FabricStatus) {
    let Some(p) = prev else {
        tracing::debug!(fabric = %s.fabric, link = %s.link, hub = %s.hub, state = %s.state, attached = ?s.attached, "net: fabric tracked");
        return;
    };
    if p.attached != s.attached {
        if s.attached == Some(true) {
            tracing::info!(fabric = %s.fabric, link = %s.link, hub = %s.hub, state = %s.state, "net: fabric attached");
        } else {
            let err = s.last_error.as_deref().unwrap_or("");
            tracing::warn!(fabric = %s.fabric, link = %s.link, hub = %s.hub, state = %s.state, err, "net: fabric detached");
        }
    }
    if p.state != s.state {
        match s.state.as_str() {
            "down" | "stale" => {
                let err = s.last_error.as_deref().unwrap_or("");
                tracing::warn!(fabric = %s.fabric, hub = %s.hub, from = %p.state, to = %s.state, retry_in_ms = ?s.retry_in_ms, err, "net: link state");
            }
            _ => tracing::info!(fabric = %s.fabric, hub = %s.hub, from = %p.state, to = %s.state, rtt_ms = ?s.rtt_ms, "net: link state"),
        }
    } else if p.last_error != s.last_error {
        if let Some(err) = s.last_error.as_deref() {
            tracing::warn!(fabric = %s.fabric, hub = %s.hub, state = %s.state, err, "net: link error");
        }
    }
}

// ------------------------------------------------------------------ router

/// Picks the fabric a message leaves on (CONTRACTS §6.5), installed on the bus by [`Net::new`].
struct NetRouter(Weak<Shared>);

impl NetRouter {
    /// No network doc: `default` if attached, else the first attachment.
    fn legacy(attached: &BTreeSet<String>) -> String {
        if attached.contains(DEFAULT_FABRIC) {
            return DEFAULT_FABRIC.to_owned();
        }
        attached.iter().next().cloned().unwrap_or_else(|| DEFAULT_FABRIC.to_owned())
    }
}

impl BusRouter for NetRouter {
    fn next(&self, msg: &BusMsg) -> Result<String, RpcError> {
        let Some(sh) = self.0.upgrade() else { return Ok(DEFAULT_FABRIC.to_owned()) };
        let attached = sh.attached();
        let up = sh.up_set(&attached);
        let Some(view) = sh.view.read().unwrap().clone() else { return Ok(Self::legacy(&attached)) };
        let first_up = || view.table.fabrics().iter().find(|f| up.contains(*f)).and_then(|f| Shared::attachment(&view, &attached, f));
        let to = msg.to.clone().unwrap_or_default();
        if to.is_empty() {
            return Ok(first_up().unwrap_or_else(|| Self::legacy(&attached)));
        }
        let mut t = view.table.clone();
        t.reachable_fabrics(&up);
        match route::next(&t, &to, &msg.app) {
            // not attached (no attachment, or one over an earlier session of the link): no route
            Ok(h) => Shared::attachment(&view, &attached, &h.fabric).ok_or_else(|| fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, format!("no relay attached for fabric {} (to {to})", h.fabric))),
            // no placement held here: let the hub resolve the role
            Err(reason::NO_INSTANCE) if !view.placed => Ok(first_up().unwrap_or_else(|| Self::legacy(&attached))),
            // a node the network doc does not know: the legacy relay may still reach it
            Err(reason::NO_ROUTE) if !to.starts_with(ROLE_PREFIX) && !view.topo.nodes().contains(&to) && attached.contains(DEFAULT_FABRIC) => Ok(DEFAULT_FABRIC.to_owned()),
            Err(r) => Err(route_error(r, &to)),
        }
    }

    /// Runs under the bus's relay lock: no bus calls here.
    fn accepts(&self, msg: &BusMsg, fabric: &str) -> bool {
        let Some(sh) = self.0.upgrade() else { return fabric == DEFAULT_FABRIC };
        let Some(view) = sh.view.read().unwrap().clone() else { return true };
        let to = msg.to.clone().unwrap_or_default();
        if to.is_empty() {
            return true;
        }
        let cands: Vec<String> = if fabric == DEFAULT_FABRIC { view.relay_mac.iter().cloned().collect() } else { vec![fabric.to_owned()] };
        if fabric == DEFAULT_FABRIC && !to.starts_with(ROLE_PREFIX) && !view.topo.nodes().contains(&to) {
            return true;
        }
        cands.into_iter().any(|c| {
            let mut t = view.table.clone();
            t.reachable_fabrics(&BTreeSet::from([c.clone()]));
            match route::next(&t, &to, &msg.app) {
                Ok(h) => h.fabric == c,
                Err(reason::NO_INSTANCE) => !view.placed,
                Err(_) => false,
            }
        })
    }
}

// ------------------------------------------------------------------ gateway

/// `bus.forward` is allowed when the signed network doc makes this node a
/// `[[gateway]]` between the arrival fabric and the target fabric (§6.6.2).
/// `default` (the Mac relay) stands for this node's relay-mac fabrics.
pub struct NetGateway {
    pub topo: Topology,
    pub me: String,
    pub relay_mac: BTreeSet<String>,
}

impl NetGateway {
    fn names(&self, fabric: &str) -> Vec<String> {
        if fabric.is_empty() || fabric == DEFAULT_FABRIC {
            self.relay_mac.iter().cloned().collect()
        } else {
            vec![fabric.to_owned()]
        }
    }
}

impl GatewayCheck for NetGateway {
    fn is_gateway(&self, arrival: &str, fabric: &str) -> bool {
        self.names(arrival).iter().any(|a| self.names(fabric).iter().any(|f| self.topo.is_gateway_between(&self.me, a, f)))
    }
}

// ------------------------------------------------------------------ ping

/// Answers `mmux.net.ping` (any node, non-app messages only) with this node's name.
struct PingSink(Weak<Bus>);

#[async_trait]
impl BusSink for PingSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }
    fn on(&self) -> Vec<String> { Vec::new() }
    fn serve(&self) -> Vec<String> { vec![NET_PING.to_owned()] }
    fn accepts(&self, msg: &BusMsg) -> bool { msg.app.is_empty() }
    async fn signal(&self, _msg: &BusMsg) {}
    async fn request(&self, _msg: &BusMsg) -> Result<Value, RpcError> {
        let node = self.0.upgrade().map(|b| b.node()).unwrap_or_default();
        Ok(Value::Map(vec![(Value::from("node"), Value::from(node))]))
    }
}

// ------------------------------------------------------------------ CLI text

/// `home: hub mac unreachable 14m · 1 durable queued · links: tailscale down, relay-mac down`
/// (the design's "Mac closed" trace): one line per fabric of `s`. `now_ms` = wall clock.
pub fn status_text(s: &NetStatus, now_ms: u64) -> String {
    let links: Vec<String> = s.fabrics.iter().map(|f| format!("{} {}", if f.link.is_empty() { &f.fabric } else { &f.link }, f.state)).collect();
    let mut lines = Vec::new();
    for f in &s.fabrics {
        let age = human(now_ms.saturating_sub(f.since_ms));
        let mut line = match f.state.as_str() {
            "up" => {
                // the link is up but the hub has not attached over it yet: sends get no_route
                let attaching = if f.attached == Some(false) { " (attaching)" } else { "" };
                let mut l = format!("{}: hub {} up{attaching} {age}", f.fabric, f.hub);
                if let Some(r) = f.rtt_ms {
                    l.push_str(&format!(" · rtt {r} ms"));
                }
                if f.queued > 0 {
                    l.push_str(&format!(" · {} durable queued", f.queued));
                }
                l
            }
            "connecting" => format!("{}: hub {} connecting {age} · {} durable queued", f.fabric, f.hub, f.queued),
            "stale" => format!("{}: hub {} not answering {age} · {} durable queued", f.fabric, f.hub, f.queued), // f57
            _ => format!("{}: hub {} unreachable {age} · {} durable queued · links: {}", f.fabric, f.hub, f.queued, links.join(", ")),
        };
        if f.state != "up" {
            if let Some(e) = &f.last_error {
                line.push_str(&format!(" · last error: {e}"));
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

// ------------------------------------------------------------------ net wait

/// Whether fabric `f` routes now: `attached`, or for a daemon from before that field, `up`.
pub fn fabric_routable(f: &FabricStatus) -> bool { f.attached.unwrap_or(f.state == "up") }

/// `Ok` when every fabric in `want` (none named: every fabric of the node, at least one) is in
/// `s` and routable; else what is missing, e.g. `devboxes up (attaching)`.
pub fn routable(s: &NetStatus, want: &[String]) -> Result<(), String> {
    let mut missing = Vec::new();
    if want.is_empty() {
        if s.fabrics.is_empty() {
            missing.push("no fabric attached".to_owned());
        }
        missing.extend(s.fabrics.iter().filter(|f| !fabric_routable(f)).map(fabric_word));
    } else {
        for w in want {
            match s.fabrics.iter().find(|f| f.fabric == *w) {
                Some(f) if fabric_routable(f) => {}
                Some(f) => missing.push(fabric_word(f)),
                None => missing.push(format!("{w} not a fabric of {}", s.node)),
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing.join(", "))
    }
}

fn fabric_word(f: &FabricStatus) -> String {
    match (f.state.as_str(), f.attached) {
        ("up", Some(false)) => format!("{} up (attaching)", f.fabric),
        (st, _) => format!("{} {st}", f.fabric),
    }
}

/// `mmux net wait`: poll `fetch` (one node's `net.status`) every `poll` until [`routable`] for
/// `want`, or `timeout`. `Ok`: the status that was routable (a send right after it routes).
/// `Err`: what was still missing (or the last fetch error) when the time ran out.
pub async fn wait_routable<F, Fut>(mut fetch: F, want: &[String], timeout: Duration, poll: Duration) -> Result<NetStatus, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<NetStatus, String>>,
{
    let end = tokio::time::Instant::now() + timeout;
    loop {
        let why = match fetch().await {
            Ok(s) => match routable(&s, want) {
                Ok(()) => return Ok(s),
                Err(m) => m,
            },
            Err(e) => e,
        };
        if tokio::time::Instant::now() >= end {
            return Err(why);
        }
        tokio::time::sleep(poll.min(end.saturating_duration_since(tokio::time::Instant::now())).max(Duration::from_millis(1))).await;
    }
}

/// `14m`, `3s`, `2h`, `1d`.
fn human(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_matches_the_mac_closed_trace() {
        let now = 10_000_000;
        let s = NetStatus {
            node: "omarchy".into(),
            fabrics: vec![
                FabricStatus { fabric: "devboxes".into(), link: "tailscale".into(), hub: "beads-hub".into(), state: "down".into(), since_ms: now - 60_000, ..Default::default() },
                FabricStatus { fabric: "home".into(), link: "relay-mac".into(), hub: "mac".into(), state: "down".into(), since_ms: now - 14 * 60_000, queued: 1, ..Default::default() },
            ],
            queued: 1,
            network_version: 3,
        };
        let text = status_text(&s, now);
        assert_eq!(text.lines().nth(1), Some("home: hub mac unreachable 14m · 1 durable queued · links: tailscale down, relay-mac down"), "{text}");
    }

    #[test]
    fn redial_cap_keeps_recovery_under_5s() {
        // f57: default redial cap 3 s (+20 % jitter = 3.6 s) — a reachable hub is redialed in < 5 s
        assert_eq!(REDIAL_MAX, Duration::from_secs(3));
        assert_eq!(crate::config::NetSection::default().redial_max_ms, 3_000);
        assert!(REDIAL_MAX.mul_f64(1.2) < Duration::from_secs(5));
    }

    #[test]
    fn up_but_not_attached_reads_as_attaching() {
        let f = |attached| FabricStatus { fabric: "devboxes".into(), hub: "beads-hub".into(), state: "up".into(), since_ms: 1_000, rtt_ms: Some(3), attached, ..Default::default() };
        let s = |a| NetStatus { node: "devbox-7".into(), fabrics: vec![f(a)], ..Default::default() };
        assert_eq!(status_text(&s(Some(false)), 4_000), "devboxes: hub beads-hub up (attaching) 3s · rtt 3 ms");
        assert_eq!(status_text(&s(Some(true)), 4_000), "devboxes: hub beads-hub up 3s · rtt 3 ms");
        assert_eq!(status_text(&s(None), 4_000), "devboxes: hub beads-hub up 3s · rtt 3 ms", "an older daemon: as before");
    }

    #[test]
    fn routable_needs_every_wanted_fabric_attached() {
        let f = |name: &str, state: &str, attached| FabricStatus { fabric: name.into(), state: state.into(), attached, ..Default::default() };
        let s = |fabrics| NetStatus { node: "mac".into(), fabrics, ..Default::default() };
        let both = s(vec![f("home", "up", Some(true)), f("devboxes", "up", Some(false))]);
        assert_eq!(routable(&both, &[]), Err("devboxes up (attaching)".into()));
        assert_eq!(routable(&both, &["home".into()]), Ok(()));
        assert_eq!(routable(&both, &["devboxes".into()]), Err("devboxes up (attaching)".into()));
        assert_eq!(routable(&both, &["corp".into()]), Err("corp not a fabric of mac".into()));
        assert_eq!(routable(&s(vec![]), &[]), Err("no fabric attached".into()));
        assert_eq!(routable(&s(vec![f("home", "down", Some(false))]), &[]), Err("home down".into()));
        // a daemon from before `attached`: `up` is all it can say
        assert_eq!(routable(&s(vec![f("home", "up", None)]), &[]), Ok(()));
    }

    #[test]
    fn stale_link_reads_as_not_answering() {
        // f57
        let s = NetStatus { node: "devbox-7".into(), fabrics: vec![FabricStatus { fabric: "devboxes".into(), hub: "hub".into(), state: "stale".into(), since_ms: 1_000, ..Default::default() }], ..Default::default() };
        assert_eq!(status_text(&s, 4_000), "devboxes: hub hub not answering 3s · 0 durable queued");
    }
}
