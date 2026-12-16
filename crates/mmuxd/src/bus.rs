//! The daemon's end of the bus (docs/relay.html "How a message moves";
//! harness/CONTRACTS.md "Methods", "Daemon-side seams").
//!
//! ```text
//!  bus.publish (process / hook / plugin) ─► rate limit (per conn) ─► validate ─► mint id, hops = params.hops
//!     ├─ to == node ─────────────► hops + 1 (> MAX_HOPS → InvalidParams) ─► dispatch locally (signal: fan out · request: serve → reply)
//!     ├─ durable ────────────────► BusQueue (kept until bus.ack; re-emitted on attach + every 30 s)
//!     ├─ relay attached ─────────► bus.outbound ══► relay   (requests park a waiter until bus.reply / Timeout)
//!     └─ no relay: durable → queued:true · else RelayDown
//!  bus.deliver (relay) ─► dedupe (SEEN_IDS) ─► signal: every matching sink (spawned) + bus.listen conns
//!                                          └─► request: most specific serving sink → reply (mirrored to listeners)
//!  relay.attach ─► last wins (old gets relay.detached) ─► queued durable msgs as bus.outbound
//! ```
//!
//! Sinks come from [`crate::hooks`] (`"hooks"`) and [`crate::busplugins`]
//! (`"plugins"`) via [`Bus::set_sinks`]. `bus.outbound` / `bus.inbound` go
//! straight to one connection's `ConnOut`, bypassing `host.subscribe`.
//! `bus.reply` / `bus.ack` are accepted only from an attached relay
//! connection (anything else could forge replies or drop durable messages).
//!
//! Fleet (harness/apps/CONTRACTS.md §6, §14; bead f17):
//!
//! ```text
//!  relay.attach{fabric} ─► relays[fabric] ("" = default; last wins per fabric; relay.detached
//!                          only to the replaced conn of that fabric) ─► pending durable msgs the
//!                          router sends this way ─► redelivery tick for this attachment
//!  publish ─► sign once (MsgSigner, before queueing) ─► BusRouter::next(msg) = fabric
//!     ├─ durable ─► queue ─► bus.outbound on every attached fabric the router accepts (or wait)
//!     └─ else ───► the fabric's attachment, or RelayDown `no_route`
//!  bus.deliver ─► signature (unsigned only on legacy fabrics; MsgVerifier) ─► role fence
//!              (`role:` target this node no longer hosts → NotFound `stale_placement`)
//!              ─► dedupe id ─► key cache (KeyCache: requests once, signals once) ─► dispatch
//!  bus.forward{msg, fabric} (gateway) ─► relay conn only ─► hops+1 ≤ MAX_HOPS, self ∉ route
//!              ─► signature ─► GatewayCheck(arrival, fabric) ─► route += node
//!              ─► bus.outbound on `fabric` ─► request: far reply · durable: far ack · plain: sent
//! ```
//!
//! Seams other beads install: [`BusRouter`] (f22), [`MsgSigner`] /
//! [`MsgVerifier`] (f18), [`GatewayCheck`] (net), [`RolePlacement`] (apps).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use async_trait::async_trait;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::EventData,
    methods::{Call, Empty},
    fleet::{fleet_error, key_valid, parse_role_target, reason, BusForwardParams, ROLE_PREFIX},
    relay::{
        pattern_specificity, pattern_valid, topic_matches, topic_valid, BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusListenParams, BusMsg,
        BusPublishParams, BusPublishResult, BusReplyParams, RelayAttachParams, RelayAttachResult, RelayDetached, DEFAULT_REQUEST_TIMEOUT_MS, MAX_BUS_DATA, MAX_HOPS,
        PUBLISH_BURST, PUBLISH_RATE, SEEN_IDS,
    },
    value::Value,
    Envelope, Event, Frame,
};
use tokio::sync::{oneshot, watch};

use crate::{
    buskeys::{KeyCache, KeyLookup},
    busqueue::BusQueue,
    daemon::{ok, rpc, Daemon},
    outq::ConnOut,
    server::{ConnCtx, TokenBucket},
};

/// How often unacked durable messages are re-emitted while a relay is attached.
pub const REDELIVER_EVERY: Duration = Duration::from_secs(30);
/// Conn id the daemon publishes its own signals as (`agent.state`, harness/agents/CONTRACTS.md §5).
pub const AGENT_CONN: u64 = u64::MAX - 1;

/// Something on this node that handles bus messages (a hook, a plugin).
#[async_trait]
pub trait BusSink: Send + Sync {
    fn name(&self) -> String;
    /// Signal patterns.
    fn on(&self) -> Vec<String>;
    /// Request patterns.
    fn serve(&self) -> Vec<String>;
    /// Whether this sink takes `msg` at all (app instances take only their
    /// own app's messages, CONTRACTS §7.2.2). A sink that does not accept is
    /// skipped as if its patterns did not match.
    fn accepts(&self, _msg: &BusMsg) -> bool { true }
    async fn signal(&self, msg: &BusMsg);
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError>;
}

/// The fabric of the legacy single relay (`relay.attach` without `fabric`).
pub const DEFAULT_FABRIC: &str = "default";

/// Who published an app message: the app socket identity (CONTRACTS §7.2.1).
/// `msg.app` comes from here, never from params.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppOrigin {
    pub app: String,
    pub role: String,
    /// This node (informational; `from` is always the bus's node).
    pub node: String,
    /// Rate-limit bucket (the app socket connection id).
    pub conn: u64,
}

/// Picks the fabric a message leaves on (CONTRACTS §6.5). f22 installs the
/// route-table router via [`Bus::set_router`].
pub trait BusRouter: Send + Sync {
    /// The fabric for `msg`; errors carry a §13 reason (`no_route`, `no_instance`).
    fn next(&self, msg: &BusMsg) -> Result<String /* fabric */, RpcError>;
    /// Whether a pending durable `msg` may leave on `fabric` (re-emit on
    /// attach / tick). Default: the router's choice is `fabric`.
    fn accepts(&self, msg: &BusMsg, fabric: &str) -> bool { self.next(msg).is_ok_and(|f| f == fabric) }
}

/// Today's routing: everything leaves on the `default` attachment.
pub struct DefaultRouter;

impl BusRouter for DefaultRouter {
    fn next(&self, _msg: &BusMsg) -> Result<String, RpcError> { Ok(DEFAULT_FABRIC.to_owned()) }
}

/// Signs outbound messages (CONTRACTS §6.3.2). f18 installs the machine-key signer.
pub trait MsgSigner: Send + Sync {
    fn sign(&self, msg: &mut BusMsg);
}

/// Unenrolled: messages go out unsigned (legacy).
pub struct NoSigner;

impl MsgSigner for NoSigner {
    fn sign(&self, _msg: &mut BusMsg) {}
}

/// Checks inbound `bus.deliver` / `bus.forward` (CONTRACTS §6.3.4). f18 installs the roster verifier.
pub trait MsgVerifier: Send + Sync {
    /// `fabric` = the arrival attachment's fabric (`""` = not from an attached relay).
    fn verify(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError>;
    /// A fabric on which an unsigned message is accepted (today's relay-mac
    /// rule, §6.3.3, §14). Default: `default`, `relay-mac`, and `""` (a local
    /// client, not an attached relay).
    fn legacy(&self, fabric: &str) -> bool { fabric.is_empty() || fabric == DEFAULT_FABRIC || fabric == "relay-mac" }
}

/// No roster held (unenrolled; the default): an unsigned message is
/// accepted only on a legacy fabric (today's rule), `unsigned` elsewhere; a
/// signed one cannot be checked here and passes (the hub verified it).
pub struct NoRoster;

impl MsgVerifier for NoRoster {
    fn verify(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError> {
        if msg.sig.is_empty() && !self.legacy(fabric) {
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::UNSIGNED, format!("unsigned message from {} on fabric {fabric}", msg.from)));
        }
        Ok(())
    }
}

/// Whether this node is a gateway between two fabrics (CONTRACTS §6.6); the
/// net layer installs the signed network doc's answer via [`Bus::set_gateway`].
pub trait GatewayCheck: Send + Sync {
    fn is_gateway(&self, arrival: &str, fabric: &str) -> bool;
}

/// Not a gateway (the default): `bus.forward` is refused.
pub struct NotAGateway;

impl GatewayCheck for NotAGateway {
    fn is_gateway(&self, _arrival: &str, _fabric: &str) -> bool { false }
}

/// This node's newest verified placement as the bus needs it (CONTRACTS
/// §6.2.5 fence, §6.1 `pv`); apps installs it via [`Bus::set_placement`].
pub trait RolePlacement: Send + Sync {
    /// The placement version (`0` = none held).
    fn version(&self) -> u64;
    /// Whether this node hosts `app`/`role`; `None` = no placement held (accept).
    fn hosts(&self, app: &str, role: &str) -> Option<bool>;
}

/// No placement held: `pv` stays 0, role targets are not fenced.
pub struct NoPlacement;

impl RolePlacement for NoPlacement {
    fn version(&self) -> u64 { 0 }
    fn hosts(&self, _app: &str, _role: &str) -> Option<bool> { None }
}

/// The talk-rule check for app messages that never reach a hub (to this
/// node's own name, or a role request it serves itself; CONTRACTS §6.7).
/// The installer (signed `FleetPolicy` + placement + roster) answers with a
/// §13 reason (`denied`, `app_scope`) on refusal.
pub trait LocalPolicy: Send + Sync {
    fn check(&self, msg: &BusMsg) -> Result<(), RpcError>;
}

/// No signed policy held: local app messages pass (today's rule).
pub struct AllowLocal;

impl LocalPolicy for AllowLocal {
    fn check(&self, _msg: &BusMsg) -> Result<(), RpcError> { Ok(()) }
}

/// The clock the key cache runs on (ms since the epoch; tests move it).
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Forgets an in-flight key if the first run is cancelled before `finish`.
struct KeyGuard<'a> {
    keys: &'a KeyCache,
    id: Option<(String, String, String)>,
}

impl Drop for KeyGuard<'_> {
    fn drop(&mut self) {
        if let Some((app, from, key)) = self.id.take() {
            self.keys.abandon(&app, &from, &key);
        }
    }
}

/// One attached relay connection.
struct RelayConn {
    id: u64,
    out: Arc<ConnOut>,
    /// The redelivery tick for this attachment.
    tick: tokio::task::JoinHandle<()>,
}

/// A `bus.listen` connection and its patterns.
struct Listener {
    out: Arc<ConnOut>,
    patterns: Vec<String>,
}

/// A `bus.publish` request waiting for its `bus.reply`.
struct Waiter {
    conn: u64,
    tx: oneshot::Sender<Result<Value, RpcError>>,
}

/// Receiver dedupe window: the last [`SEEN_IDS`] delivered ids.
#[derive(Default)]
struct Seen {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl Seen {
    /// `true` if `id` is new (and remember it).
    fn insert(&mut self, id: &str) -> bool {
        if !self.set.insert(id.to_owned()) {
            return false;
        }
        self.order.push_back(id.to_owned());
        if self.order.len() > SEEN_IDS {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

/// Per-daemon bus state: sinks, listeners, the attached relay, waiting requests.
pub struct Bus {
    state_dir: PathBuf,
    /// `(source, sink)` in `set_sinks` order.
    sinks: Mutex<Vec<(String, Arc<dyn BusSink>)>>,
    /// This daemon's node name as the relay knows it (`""` before attach).
    node: Mutex<String>,
    /// Attached relays by fabric (`default` = the legacy single relay).
    relays: Mutex<HashMap<String, RelayConn>>,
    router: Mutex<Arc<dyn BusRouter>>,
    signer: Mutex<Arc<dyn MsgSigner>>,
    verifier: Mutex<Arc<dyn MsgVerifier>>,
    gateway: Mutex<Arc<dyn GatewayCheck>>,
    placement: Mutex<Arc<dyn RolePlacement>>,
    clock: Mutex<Clock>,
    local_policy: Mutex<Arc<dyn LocalPolicy>>,
    /// Idempotency keys (CONTRACTS §6.4), applied in `bus.deliver`.
    pub keys: KeyCache,
    /// `bus.forward`ed durable signals waiting for the far relay's `bus.ack`, by id.
    ack_waiters: Mutex<HashMap<String, Vec<oneshot::Sender<()>>>>,
    listeners: Mutex<HashMap<u64, Listener>>,
    seen: Mutex<Seen>,
    /// Requests published here, waiting for `bus.reply`, by message id.
    waiters: Mutex<HashMap<String, Waiter>>,
    /// `bus.publish` token buckets per connection ([`PUBLISH_RATE`], [`PUBLISH_BURST`]).
    buckets: Mutex<HashMap<u64, TokenBucket>>,
    /// Durable messages not yet acked by a relay (`None`: the queue failed to open).
    queue: Mutex<Option<BusQueue>>,
    redeliver_every: Mutex<Duration>,
    /// Bumped on every relay attach and detach ([`Bus::relay_changes`]).
    relay_gen: watch::Sender<u64>,
}

/// Send one event frame straight to `out` (no `host.subscribe` filter).
fn push_event(out: &ConnOut, data: EventData) -> bool {
    match Event::from_data(&data).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
        Ok(f) => out.push_event(f),
        Err(e) => {
            tracing::warn!(topic = %data.topic(), err = %e, "bus: encode event");
            false
        }
    }
}

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// The highest specificity among `patterns` that match `topic`.
fn best_match(patterns: &[String], topic: &str) -> Option<(u32, u32)> {
    patterns.iter().filter(|p| topic_matches(p, topic)).map(|p| pattern_specificity(p)).max()
}

impl Bus {
    pub fn new(state_dir: &Path) -> Arc<Bus> {
        let queue = match BusQueue::open(state_dir) {
            Ok(q) => Some(q),
            Err(e) => {
                tracing::warn!(dir = %state_dir.display(), err = %e, "bus: durable queue unavailable; durable messages are refused");
                None
            }
        };
        Arc::new(Bus {
            state_dir: state_dir.to_path_buf(),
            sinks: Mutex::new(Vec::new()),
            node: Mutex::new(String::new()),
            relays: Mutex::new(HashMap::new()),
            router: Mutex::new(Arc::new(DefaultRouter)),
            signer: Mutex::new(Arc::new(NoSigner)),
            verifier: Mutex::new(Arc::new(NoRoster)),
            gateway: Mutex::new(Arc::new(NotAGateway)),
            placement: Mutex::new(Arc::new(NoPlacement)),
            clock: Mutex::new(Arc::new(now_ms)),
            local_policy: Mutex::new(Arc::new(AllowLocal)),
            keys: KeyCache::new(),
            ack_waiters: Mutex::new(HashMap::new()),
            listeners: Mutex::new(HashMap::new()),
            seen: Mutex::new(Seen::default()),
            waiters: Mutex::new(HashMap::new()),
            buckets: Mutex::new(HashMap::new()),
            queue: Mutex::new(queue),
            redeliver_every: Mutex::new(REDELIVER_EVERY),
            relay_gen: watch::channel(0).0,
        })
    }

    /// Replace every sink from `source` (`"hooks"`, `"plugins"`); order kept.
    pub fn set_sinks(&self, source: &str, sinks: Vec<Arc<dyn BusSink>>) {
        let mut s = self.sinks.lock().unwrap();
        s.retain(|(src, _)| src != source);
        s.extend(sinks.into_iter().map(|k| (source.to_owned(), k)));
    }

    /// Current sinks, in order.
    pub fn sinks(&self) -> Vec<Arc<dyn BusSink>> { self.sinks.lock().unwrap().iter().map(|(_, s)| s.clone()).collect() }

    /// `bus.publish`, `bus.deliver`, `bus.reply`, `bus.ack`, `bus.listen`, `relay.attach`.
    pub async fn call(self: &Arc<Self>, _daemon: &Arc<Daemon>, conn: &Arc<ConnCtx>, call: Call) -> Result<Value, RpcError> {
        match call {
            Call::BusPublish(p) => ok(&self.publish(conn.id, p).await?),
            Call::BusDeliver(p) => ok(&self.deliver(conn, p).await?),
            Call::BusListen(p) => ok(&self.listen(conn, p)?),
            Call::RelayAttach(p) => ok(&self.attach(conn, p)),
            Call::BusReply(p) => {
                self.only_relay(conn, "bus.reply")?;
                self.reply(p);
                ok(&Empty {})
            }
            Call::BusAck(p) => {
                self.only_relay(conn, "bus.ack")?;
                self.ack(p);
                ok(&Empty {})
            }
            c => Err(rpc(ErrorCode::Internal, format!("bus: {} is not a bus method", c.method()))),
        }
    }

    fn only_relay(&self, conn: &ConnCtx, method: &str) -> Result<(), RpcError> {
        if self.fabric_of(conn.id).is_some() {
            Ok(())
        } else {
            Err(rpc(ErrorCode::PermissionDenied, format!("{method} is for the attached relay")))
        }
    }

    /// `bus.publish` from connection `conn` (no app identity: `msg.app` stays empty).
    pub(crate) async fn publish(self: &Arc<Self>, conn: u64, p: BusPublishParams) -> Result<BusPublishResult, RpcError> { self.publish_inner(conn, None, p).await }

    /// Publish for an app instance: `msg.app` = `origin.app` (CONTRACTS §6.1, §7.2.1).
    pub async fn publish_app(self: &Arc<Self>, origin: AppOrigin, p: BusPublishParams) -> Result<BusPublishResult, RpcError> { self.publish_inner(origin.conn, Some(origin), p).await }

    async fn publish_inner(self: &Arc<Self>, conn: u64, origin: Option<AppOrigin>, p: BusPublishParams) -> Result<BusPublishResult, RpcError> {
        // App instances are rate limited by the app socket (CONTRACTS §7.2), not here.
        let allowed = origin.is_some() || self.buckets.lock().unwrap().entry(conn).or_insert_with(|| TokenBucket::new(PUBLISH_RATE, PUBLISH_BURST)).take();
        if !allowed {
            return Err(rpc(ErrorCode::Busy, format!("bus.publish rate limited ({PUBLISH_RATE}/s, burst {PUBLISH_BURST})")));
        }
        if !topic_valid(&p.topic) {
            return Err(rpc(ErrorCode::InvalidParams, format!("invalid topic {:?}", p.topic)));
        }
        let size = mmux_proto::value::to_msgpack(&p.data).map_err(|e| e.to_rpc())?.len();
        if size > MAX_BUS_DATA {
            return Err(rpc(ErrorCode::InvalidParams, format!("bus data is {size} bytes (max {MAX_BUS_DATA})")));
        }
        let request = p.kind == BusKind::Request;
        if request && p.to.as_deref().is_none_or(str::is_empty) {
            return Err(rpc(ErrorCode::InvalidParams, "a request needs `to`"));
        }
        if request && p.durable {
            return Err(rpc(ErrorCode::InvalidParams, "only signals can be durable"));
        }
        // `role:<app>/<role>` targets pass; a malformed one does not (CONTRACTS §6.2).
        if let Some(to) = p.to.as_deref().filter(|t| t.starts_with(ROLE_PREFIX)) {
            if parse_role_target(to).is_none() {
                return Err(rpc(ErrorCode::InvalidParams, format!("invalid role target {to:?} (role:<app>/<role>)")));
            }
        }
        if !p.key.is_empty() && !key_valid(&p.key) {
            return Err(rpc(ErrorCode::InvalidParams, "invalid idempotency key (1..=64 bytes of [A-Za-z0-9._:-])"));
        }
        // Causality: a republish carries the hops of the message it handles.
        if p.hops > MAX_HOPS {
            return Err(rpc(ErrorCode::InvalidParams, format!("hops {} is more than {MAX_HOPS}", p.hops)));
        }
        // A request's ttl is its timeout, so the serving node bounds it too.
        let timeout_ms = match (p.timeout_ms, p.ttl_ms) {
            (t, _) if t > 0 => t,
            (_, t) if t > 0 => t,
            _ => DEFAULT_REQUEST_TIMEOUT_MS,
        };
        let node = self.node();
        let mut msg = BusMsg {
            id: ulid::Ulid::new().to_string(),
            topic: p.topic,
            kind: p.kind,
            from: node.clone(),
            to: p.to,
            data: p.data,
            durable: p.durable,
            ttl_ms: if request { timeout_ms } else { p.ttl_ms },
            sent_ms: now_ms(),
            hops: p.hops,
            // only a signal's local copy can already have gone out
            local_done: p.local_done && !request,
            app: origin.map(|o| o.app).unwrap_or_default(),
            key: p.key,
            ..Default::default() // sig: the signer below; route: hubs
        };
        // The placement version a role target was resolved with (§6.1, §6.2.4).
        if msg.to.as_deref().is_some_and(|t| t.starts_with(ROLE_PREFIX)) {
            msg.pv = self.placement().version();
        }
        // Once, before queueing, so redeliveries carry the same signature.
        self.signer().sign(&mut msg);
        let id = msg.id.clone();

        // Local short-circuit: to == own node never leaves the daemon.
        // It counts as a delivery (the relay would add one too), so a hook that
        // republishes to its own node also stops after MAX_HOPS.
        // A request to a role this node hosts is served here (the sender's own
        // node first, CONTRACTS §6.2.1); signals go through the hub to every instance.
        let local_role = request
            && msg.to.as_deref().and_then(parse_role_target).is_some_and(|(app, role)| self.placement().hosts(app, role) == Some(true));
        if local_role || (!node.is_empty() && msg.to.as_deref() == Some(node.as_str())) {
            // No hub on this path: the local talk check stands in for it (§6.7).
            if !msg.app.is_empty() {
                self.local_policy().check(&msg)?;
            }
            if msg.hops >= MAX_HOPS {
                return Err(rpc(ErrorCode::InvalidParams, format!("dropped: more than {MAX_HOPS} hops")));
            }
            let mut msg = msg;
            msg.hops += 1;
            self.seen.lock().unwrap().insert(&msg.id);
            let r = self.dispatch(msg).await?;
            return Ok(BusPublishResult { id, queued: false, reply: r.reply });
        }

        let router = self.router();
        if msg.durable {
            {
                let mut q = self.queue.lock().unwrap();
                let q = q.as_mut().ok_or_else(|| rpc(ErrorCode::Internal, "the durable queue is unavailable on this node"))?;
                q.push(&msg).map_err(|e| rpc(ErrorCode::Internal, format!("durable queue: {e}")))?;
            }
            // Every attachment the router lets it leave on (receivers dedupe by id;
            // an ack from any relay removes it).
            let outs: Vec<Arc<ConnOut>> = self.relays.lock().unwrap().iter().filter(|(f, r)| !r.out.is_closed() && router.accepts(&msg, f)).map(|(_, r)| r.out.clone()).collect();
            if outs.is_empty() {
                tracing::debug!(id = %msg.id, "bus: no route attached; queued");
                return Ok(BusPublishResult { id, queued: true, reply: None });
            }
            tracing::debug!(id = %msg.id, topic = %msg.topic, n = outs.len(), "bus.outbound (durable)");
            for out in outs {
                push_event(&out, EventData::BusOutbound(msg.clone()));
            }
            return Ok(BusPublishResult { id, queued: false, reply: None });
        }
        let fabric = router.next(&msg)?;
        let relay = self.relays.lock().unwrap().get(&fabric).filter(|r| !r.out.is_closed()).map(|r| r.out.clone());
        let Some(out) = relay else {
            let what = if fabric == DEFAULT_FABRIC { "no relay attached".to_owned() } else { format!("no relay attached for fabric {fabric}") };
            return Err(fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, what));
        };
        if !request {
            tracing::debug!(id = %msg.id, topic = %msg.topic, "bus.outbound");
            if !push_event(&out, EventData::BusOutbound(msg.clone())) && !msg.durable {
                return Err(rpc(ErrorCode::Busy, "relay connection is backed up"));
            }
            return Ok(BusPublishResult { id, queued: false, reply: None });
        }

        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().insert(id.clone(), Waiter { conn, tx });
        tracing::debug!(id = %msg.id, topic = %msg.topic, "bus.outbound (request)");
        if !push_event(&out, EventData::BusOutbound(msg)) {
            self.waiters.lock().unwrap().remove(&id);
            return Err(rpc(ErrorCode::Busy, "relay connection is backed up"));
        }
        let r = tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await;
        self.waiters.lock().unwrap().remove(&id);
        match r {
            Ok(Ok(Ok(v))) => Ok(BusPublishResult { id, queued: false, reply: Some(v) }),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err(rpc(ErrorCode::Internal, "request cancelled")),
            Err(_) => Err(rpc(ErrorCode::Timeout, format!("no reply within {timeout_ms} ms"))),
        }
    }

    /// `bus.deliver`: verify, dedupe, then dispatch.
    async fn deliver(&self, conn: &ConnCtx, p: BusDeliverParams) -> Result<BusDeliverResult, RpcError> {
        let fabric = self.fabric_of(conn.id).unwrap_or_default();
        self.check_sig(&p.msg, &fabric)?;
        self.fence(&p.msg)?;
        if !self.seen.lock().unwrap().insert(&p.msg.id) {
            return Ok(BusDeliverResult { handlers: 0, duplicate: true, reply: None });
        }
        if p.msg.key.is_empty() {
            return self.dispatch(p.msg).await;
        }
        self.dispatch_keyed(p.msg).await
    }

    /// Inbound signature rule (CONTRACTS §6.3.3–4), enforced by the installed
    /// [`MsgVerifier`]: unsigned only on a legacy fabric, a present signature
    /// must verify. Denials carry the reason; nothing is dispatched.
    fn check_sig(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError> {
        self.verifier().verify(msg, fabric).inspect_err(|e| tracing::debug!(id = %msg.id, from = %msg.from, %fabric, err = %e.message, "bus: refused"))
    }

    /// The role fence (CONTRACTS §6.2.5): a role message for a role this node
    /// does not host per its newest placement is refused.
    fn fence(&self, msg: &BusMsg) -> Result<(), RpcError> {
        let Some((app, role)) = msg.to.as_deref().and_then(parse_role_target) else { return Ok(()) };
        let p = self.placement();
        if p.hosts(app, role) == Some(false) {
            return Err(fleet_error(
                ErrorCode::NotFound,
                reason::STALE_PLACEMENT,
                format!("{} does not host {app}/{role} (placement v{})", self.node(), p.version()),
            ));
        }
        Ok(())
    }

    /// A message with an idempotency key (CONTRACTS §6.4): signals once per
    /// `(app, from, key)`; requests run once, later ones get the stored reply
    /// or wait for the first run.
    async fn dispatch_keyed(&self, msg: BusMsg) -> Result<BusDeliverResult, RpcError> {
        let now = (self.clock())();
        if msg.kind == BusKind::Signal {
            if self.keys.seen_signal(&msg.app, &msg.from, &msg.key, now) {
                return Ok(BusDeliverResult { handlers: 0, duplicate: true, reply: None });
            }
            return self.dispatch(msg).await;
        }
        match self.keys.begin(&msg.app, &msg.from, &msg.key, now) {
            // handlers: 0 = the handler did not run (the relay feed marks it dedup).
            KeyLookup::Hit(r) => r.map(|v| BusDeliverResult { handlers: 0, duplicate: false, reply: Some(v) }),
            KeyLookup::InFlight(mut rx) => {
                let ttl = msg.effective_ttl_ms();
                match tokio::time::timeout(Duration::from_millis(ttl), rx.wait_for(Option::is_some)).await {
                    Ok(Ok(r)) => r.clone().unwrap_or_else(|| Err(rpc(ErrorCode::Internal, "key: empty result"))).map(|v| BusDeliverResult { handlers: 0, duplicate: false, reply: Some(v) }),
                    Ok(Err(_)) => Err(rpc(ErrorCode::Internal, format!("the first delivery with key {} was cancelled", msg.key))),
                    Err(_) => Err(rpc(ErrorCode::Timeout, format!("the first delivery with key {} did not finish within {ttl} ms", msg.key))),
                }
            }
            KeyLookup::Miss => {
                let mut guard = KeyGuard { keys: &self.keys, id: Some((msg.app.clone(), msg.from.clone(), msg.key.clone())) };
                let (app, from, key) = (msg.app.clone(), msg.from.clone(), msg.key.clone());
                let r = self.dispatch(msg).await;
                let stored = r.as_ref().map(|d| d.reply.clone().unwrap_or(Value::Nil)).map_err(Clone::clone);
                self.keys.finish(&app, &from, &key, &stored, (self.clock())());
                guard.id = None;
                r
            }
        }
    }

    /// Hand one (new) message to this node's sinks and listeners.
    async fn dispatch(&self, msg: BusMsg) -> Result<BusDeliverResult, RpcError> {
        if msg.kind == BusKind::Signal {
            let handlers = self.dispatch_local(msg);
            return Ok(BusDeliverResult { handlers, duplicate: false, reply: None });
        }

        let sinks: Vec<Arc<dyn BusSink>> = self.sinks.lock().unwrap().iter().map(|(_, s)| s.clone()).filter(|s| s.accepts(&msg)).collect();
        self.fan_out(&msg);
        let mut best: Option<((u32, u32), Arc<dyn BusSink>)> = None;
        for s in sinks {
            if let Some(spec) = best_match(&s.serve(), &msg.topic) {
                if best.as_ref().is_none_or(|(b, _)| spec > *b) {
                    best = Some((spec, s));
                }
            }
        }
        let Some((_, sink)) = best else {
            return Err(rpc(ErrorCode::NotFound, format!("no handler for {}", msg.topic)));
        };
        let ttl = msg.effective_ttl_ms();
        match tokio::time::timeout(Duration::from_millis(ttl), sink.request(&msg)).await {
            Ok(Ok(v)) => Ok(BusDeliverResult { handlers: 1, duplicate: false, reply: Some(v) }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(rpc(ErrorCode::Timeout, format!("{} did not reply within {ttl} ms", sink.name()))),
        }
    }

    /// Fan a signal out to this node's matching sinks (each spawned) and
    /// `bus.listen` connections, without the relay; returns the handler count.
    /// The daemon's own signals (`agent.state`, conn [`AGENT_CONN`]) come
    /// straight here. Must be called inside a tokio runtime.
    pub(crate) fn dispatch_local(&self, msg: BusMsg) -> u32 {
        let sinks: Vec<Arc<dyn BusSink>> = self.sinks.lock().unwrap().iter().map(|(_, s)| s.clone()).filter(|s| s.accepts(&msg)).collect();
        let mut handlers = self.fan_out(&msg);
        let msg = Arc::new(msg);
        for s in sinks {
            if best_match(&s.on(), &msg.topic).or_else(|| best_match(&s.serve(), &msg.topic)).is_none() {
                continue;
            }
            handlers += 1;
            let msg = msg.clone();
            tokio::spawn(async move { s.signal(&msg).await });
        }
        handlers
    }

    /// Emit `bus.inbound` to every listener whose patterns match; returns the count.
    fn fan_out(&self, msg: &BusMsg) -> u32 {
        let outs: Vec<Arc<ConnOut>> = self
            .listeners
            .lock()
            .unwrap()
            .values()
            .filter(|l| l.patterns.iter().any(|p| topic_matches(p, &msg.topic)))
            .map(|l| l.out.clone())
            .collect();
        for out in &outs {
            push_event(out, EventData::BusInbound(msg.clone()));
        }
        outs.len() as u32
    }

    /// `bus.reply`: complete the waiting `bus.publish` (unknown id: late, ignored).
    fn reply(&self, p: BusReplyParams) {
        let Some(w) = self.waiters.lock().unwrap().remove(&p.id) else {
            tracing::debug!(id = %p.id, "bus.reply for no waiter (late)");
            return;
        };
        let r = match p.err {
            Some(e) => Err(e),
            None => Ok(p.ok.unwrap_or(Value::Nil)),
        };
        let _ = w.tx.send(r);
    }

    /// `bus.ack`: drop delivered (or terminally refused) durable messages.
    fn ack(&self, p: BusAckParams) {
        if let Some(q) = self.queue.lock().unwrap().as_mut() {
            q.ack(&p.ids);
        }
        let mut w = self.ack_waiters.lock().unwrap();
        for id in &p.ids {
            for tx in w.remove(id).unwrap_or_default() {
                let _ = tx.send(());
            }
        }
    }

    /// `bus.listen`: replace this connection's patterns (`[]` = stop).
    fn listen(&self, conn: &Arc<ConnCtx>, p: BusListenParams) -> Result<Empty, RpcError> {
        if let Some(bad) = p.patterns.iter().find(|p| !pattern_valid(p)) {
            return Err(rpc(ErrorCode::InvalidParams, format!("invalid pattern {bad:?}")));
        }
        let mut l = self.listeners.lock().unwrap();
        if p.patterns.is_empty() {
            l.remove(&conn.id);
        } else {
            l.insert(conn.id, Listener { out: conn.out.clone(), patterns: p.patterns });
        }
        Ok(Empty {})
    }

    /// Emit every pending durable message the router lets leave on `fabric`
    /// to that attachment; returns the count.
    fn emit_pending(&self, fabric: &str, out: &ConnOut) -> u32 {
        let pending = self.queue.lock().unwrap().as_mut().map(|q| q.pending(now_ms())).unwrap_or_default();
        let router = self.router();
        let mut n = 0;
        for m in pending.into_iter().filter(|m| router.accepts(m, fabric)) {
            push_event(out, EventData::BusOutbound(m));
            n += 1;
        }
        n
    }

    /// `bus.forward{msg, fabric}` (hub → gateway, CONTRACTS §6.6.2): re-emit
    /// `msg` (hops + 1, route += this node; `from`/`sig` unchanged) on
    /// `fabric`'s attachment and return the far side's result.
    pub async fn forward(&self, conn: &ConnCtx, p: BusForwardParams) -> Result<BusDeliverResult, RpcError> {
        let Some(arrival) = self.fabric_of(conn.id) else {
            return Err(rpc(ErrorCode::PermissionDenied, "bus.forward is for an attached relay"));
        };
        let fabric = if p.fabric.is_empty() { DEFAULT_FABRIC.to_owned() } else { p.fabric };
        let node = self.node();
        let mut msg = p.msg;
        if msg.hops >= MAX_HOPS {
            tracing::info!(id = %msg.id, hops = msg.hops, "bus.forward: dropped (hop limit)");
            return Err(fleet_error(ErrorCode::InvalidParams, reason::LOOP, format!("dropped: more than {MAX_HOPS} hops")));
        }
        if msg.route.contains(&node) {
            tracing::info!(id = %msg.id, route = ?msg.route, "bus.forward: dropped (loop)");
            return Err(fleet_error(ErrorCode::InvalidParams, reason::LOOP, format!("dropped: {node} is already on the route {:?}", msg.route)));
        }
        self.check_sig(&msg, &arrival)?;
        if !self.gateway().is_gateway(&arrival, &fabric) {
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{node} is not a gateway from {arrival} to {fabric}")));
        }
        let out = self.relays.lock().unwrap().get(&fabric).filter(|r| !r.out.is_closed()).map(|r| r.out.clone());
        let Some(out) = out else {
            return Err(fleet_error(ErrorCode::RelayDown, reason::NO_ROUTE, format!("{node} has no relay attached for fabric {fabric}")));
        };
        msg.hops += 1;
        msg.route.push(node);
        let id = msg.id.clone();
        tracing::debug!(%id, topic = %msg.topic, %arrival, %fabric, "bus.forward → bus.outbound");

        match (msg.kind, msg.durable) {
            (BusKind::Signal, false) => {
                if !push_event(&out, EventData::BusOutbound(msg)) {
                    return Err(rpc(ErrorCode::Busy, "relay connection is backed up"));
                }
                Ok(BusDeliverResult { handlers: 0, duplicate: false, reply: None })
            }
            (BusKind::Signal, true) => {
                let wait = msg.effective_ttl_ms().min(DEFAULT_REQUEST_TIMEOUT_MS);
                let (tx, rx) = oneshot::channel();
                self.ack_waiters.lock().unwrap().entry(id.clone()).or_default().push(tx);
                if !push_event(&out, EventData::BusOutbound(msg)) {
                    self.ack_waiters.lock().unwrap().remove(&id);
                    return Err(rpc(ErrorCode::Busy, "relay connection is backed up"));
                }
                let r = tokio::time::timeout(Duration::from_millis(wait), rx).await;
                self.ack_waiters.lock().unwrap().remove(&id);
                match r {
                    Ok(Ok(())) => Ok(BusDeliverResult { handlers: 0, duplicate: false, reply: None }),
                    Ok(Err(_)) => Err(rpc(ErrorCode::Internal, "forward cancelled")),
                    Err(_) => {
                        tracing::debug!(%id, %fabric, dur_ms = wait, "bus.forward: no ack (timeout)");
                        Err(rpc(ErrorCode::Timeout, format!("no ack from fabric {fabric} within {wait} ms")))
                    }
                }
            }
            (BusKind::Request, _) => {
                let ttl = msg.effective_ttl_ms();
                let (tx, rx) = oneshot::channel();
                self.waiters.lock().unwrap().insert(id.clone(), Waiter { conn: conn.id, tx });
                if !push_event(&out, EventData::BusOutbound(msg)) {
                    self.waiters.lock().unwrap().remove(&id);
                    return Err(rpc(ErrorCode::Busy, "relay connection is backed up"));
                }
                let r = tokio::time::timeout(Duration::from_millis(ttl), rx).await;
                self.waiters.lock().unwrap().remove(&id);
                match r {
                    Ok(Ok(Ok(v))) => Ok(BusDeliverResult { handlers: 1, duplicate: false, reply: Some(v) }),
                    Ok(Ok(Err(e))) => Err(e),
                    Ok(Err(_)) => Err(rpc(ErrorCode::Internal, "forward cancelled")),
                    Err(_) => {
                        tracing::debug!(%id, %fabric, dur_ms = ttl, "bus.forward: no reply (timeout)");
                        Err(rpc(ErrorCode::Timeout, format!("no reply from fabric {fabric} within {ttl} ms")))
                    }
                }
            }
        }
    }

    /// `relay.attach`: this connection becomes the relay of its fabric (last
    /// wins per fabric), then gets every queued durable message and a redelivery tick.
    fn attach(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: RelayAttachParams) -> RelayAttachResult {
        *self.node.lock().unwrap() = p.node.clone();
        let fabric = if p.fabric.is_empty() { DEFAULT_FABRIC.to_owned() } else { p.fabric.clone() };
        let every = *self.redeliver_every.lock().unwrap();
        let weak: Weak<Bus> = Arc::downgrade(self);
        let (id, out, f) = (conn.id, conn.out.clone(), fabric.clone());
        let tick = tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(bus) = weak.upgrade() else { return };
                if bus.relay_of(&f) != Some(id) || out.is_closed() {
                    return;
                }
                let n = bus.emit_pending(&f, &out);
                if n > 0 {
                    tracing::debug!(conn = id, count = n, "bus: redelivered durable messages");
                }
            }
        });
        let old = self.relays.lock().unwrap().insert(fabric.clone(), RelayConn { id: conn.id, out: conn.out.clone(), tick });
        if let Some(old) = old {
            old.tick.abort();
            if old.id != conn.id {
                tracing::info!(conn = old.id, by_conn = conn.id, %fabric, by = %p.relay, "relay replaced by a newer attachment");
                push_event(&old.out, EventData::RelayDetached(RelayDetached { by: p.relay.clone() }));
            }
        }
        let queued = self.emit_pending(&fabric, &conn.out);
        tracing::info!(conn = conn.id, node = %p.node, relay = %p.relay, %fabric, queued, "relay attached");
        self.relay_gen.send_modify(|g| *g += 1);
        RelayAttachResult { queued }
    }

    /// A connection closed: drop its listener, waiters and bucket; clear the relay if it was it.
    pub fn conn_gone(&self, conn_id: u64) {
        self.listeners.lock().unwrap().remove(&conn_id);
        self.buckets.lock().unwrap().remove(&conn_id);
        // Dropping the senders wakes the parked publishes with "cancelled".
        self.waiters.lock().unwrap().retain(|_, w| w.conn != conn_id);
        let mut detached = false;
        self.relays.lock().unwrap().retain(|fabric, r| {
            let gone = r.id == conn_id;
            if gone {
                r.tick.abort();
                detached = true;
                tracing::info!(conn = conn_id, %fabric, "relay detached (connection closed)");
            }
            !gone
        });
        if detached {
            self.relay_gen.send_modify(|g| *g += 1);
        }
    }

    /// This daemon's node name (`""` before `relay.attach`).
    pub fn node(&self) -> String { self.node.lock().unwrap().clone() }

    /// Is a message with this `to` addressed to this node by name? Its own
    /// node name, or `mac`: a relay resolves `mac` to its local node (the
    /// Mac's daemon) for routing only and delivers `to` as signed (#19), so a
    /// delivered `to: "mac"` names the node it was delivered to.
    pub fn addressed_here(&self, to: Option<&str>) -> bool {
        let node = self.node();
        !node.is_empty() && to.is_some_and(|t| t == node || t == mmux_fleet::network::MAC)
    }

    /// The legacy (`default` fabric) relay connection's id.
    pub fn relay_conn(&self) -> Option<u64> { self.relay_of(DEFAULT_FABRIC) }

    /// The relay connection attached for `fabric`.
    pub fn relay_of(&self, fabric: &str) -> Option<u64> { self.relays.lock().unwrap().get(fabric).map(|r| r.id) }

    /// The fabric `conn` is the attached relay of, if any.
    pub fn fabric_of(&self, conn: u64) -> Option<String> { self.relays.lock().unwrap().iter().find(|(_, r)| r.id == conn).map(|(f, _)| f.clone()) }

    /// Attached relays: `(fabric, conn id)`, sorted by fabric.
    pub fn relay_conns(&self) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = self.relays.lock().unwrap().iter().map(|(f, r)| (f.clone(), r.id)).collect();
        v.sort();
        v
    }

    /// Changes on every relay attach and detach (`net` recomputes link status on it at once
    /// instead of on its next tick, so `net.link` reports `attached` promptly).
    pub fn relay_changes(&self) -> watch::Receiver<u64> { self.relay_gen.subscribe() }

    /// Install the fabric router (f22); the default sends everything to `default`.
    pub fn set_router(&self, r: Arc<dyn BusRouter>) { *self.router.lock().unwrap() = r; }

    /// Install the outbound signer (f18); the default leaves messages unsigned.
    pub fn set_signer(&self, s: Arc<dyn MsgSigner>) { *self.signer.lock().unwrap() = s; }

    /// Install the inbound verifier (f18); the default accepts everything.
    pub fn set_verifier(&self, v: Arc<dyn MsgVerifier>) { *self.verifier.lock().unwrap() = v; }

    /// Install the gateway check (net); the default refuses every `bus.forward`.
    pub fn set_gateway(&self, g: Arc<dyn GatewayCheck>) { *self.gateway.lock().unwrap() = g; }

    /// Install this node's placement view (apps); the default holds none.
    pub fn set_placement(&self, p: Arc<dyn RolePlacement>) { *self.placement.lock().unwrap() = p; }

    /// Install the local talk check (fleet policy holder); the default allows.
    pub fn set_local_policy(&self, p: Arc<dyn LocalPolicy>) { *self.local_policy.lock().unwrap() = p; }

    /// Set this daemon's node name before any `relay.attach` (`fleet.enroll`);
    /// a later `relay.attach` names the node as the relay knows it.
    pub fn set_node(&self, name: &str) { *self.node.lock().unwrap() = name.to_owned(); }

    /// Replace the key cache's clock (tests; default: the system clock).
    pub fn set_clock(&self, c: Clock) { *self.clock.lock().unwrap() = c; }

    fn local_policy(&self) -> Arc<dyn LocalPolicy> { self.local_policy.lock().unwrap().clone() }
    fn gateway(&self) -> Arc<dyn GatewayCheck> { self.gateway.lock().unwrap().clone() }
    fn placement(&self) -> Arc<dyn RolePlacement> { self.placement.lock().unwrap().clone() }
    fn clock(&self) -> Clock { self.clock.lock().unwrap().clone() }
    fn router(&self) -> Arc<dyn BusRouter> { self.router.lock().unwrap().clone() }
    fn signer(&self) -> Arc<dyn MsgSigner> { self.signer.lock().unwrap().clone() }
    fn verifier(&self) -> Arc<dyn MsgVerifier> {
        // TEST-ONLY negative control (f41, harness/apps/check): MMUX_FLEET_NEGATIVE=no-sig skips the daemons' signature checks (forged_from_is_denied must fail).
        #[cfg(feature = "negative-controls")] // f41: compiled only with --features mmuxd/negative-controls
        if std::env::var_os("MMUX_FLEET_NEGATIVE").is_some_and(|v| v == "no-sig") { return Arc::new(NoRoster); }
        self.verifier.lock().unwrap().clone()
    }

    /// Requests parked waiting for `bus.reply` (tests, status).
    pub fn waiting(&self) -> usize { self.waiters.lock().unwrap().len() }

    /// Durable messages not yet acked.
    pub fn queued(&self) -> usize { self.queue.lock().unwrap().as_ref().map_or(0, BusQueue::len) }

    /// Unacked durable messages, oldest first (net.status counts them per fabric). // f22
    pub fn pending(&self) -> Vec<BusMsg> { self.queue.lock().unwrap().as_mut().map(|q| q.pending(now_ms())).unwrap_or_default() } // f22

    /// The daemon state dir the durable queue lives under (`<state_dir>/bus/`).
    pub fn state_dir(&self) -> &Path { &self.state_dir }

    /// Redelivery interval for attachments made after this call (tests;
    /// default [`REDELIVER_EVERY`]).
    pub fn set_redeliver_every(&self, every: Duration) { *self.redeliver_every.lock().unwrap() = every; }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_window_forgets_the_oldest() {
        let mut s = Seen::default();
        assert!(s.insert("a"));
        assert!(!s.insert("a"));
        for i in 0..SEEN_IDS {
            assert!(s.insert(&i.to_string()));
        }
        assert!(s.insert("a"), "a fell out of the window");
    }

    #[test]
    fn best_match_prefers_literal_segments() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(best_match(&p(&["db.migrate"]), "db.migrate") > best_match(&p(&["db.*"]), "db.migrate"));
        assert_eq!(best_match(&p(&["deploy.*"]), "db.migrate"), None);
    }
}
