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
//! Fleet seams (harness/apps/CONTRACTS.md §6; f01b stubs, filled by f17):
//! relays are keyed by fabric (`relay.attach{fabric}`, `""` = `"default"`, the
//! legacy single relay); [`BusRouter`] picks the fabric a message leaves on
//! (default: `"default"`); [`MsgSigner`] / [`MsgVerifier`] sign outbound and
//! check inbound messages (defaults: no-op / accept); [`Bus::publish_app`]
//! stamps `msg.app` from the app socket identity ([`AppOrigin`]); `bus.forward`
//! (gateways) answers `UnknownMethod` until f17.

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
    fleet::{key_valid, parse_role_target, BusForwardParams, ROLE_PREFIX},
    relay::{
        pattern_specificity, pattern_valid, topic_matches, topic_valid, BusAckParams, BusDeliverParams, BusDeliverResult, BusKind, BusListenParams, BusMsg,
        BusPublishParams, BusPublishResult, BusReplyParams, RelayAttachParams, RelayAttachResult, RelayDetached, DEFAULT_REQUEST_TIMEOUT_MS, MAX_BUS_DATA, MAX_HOPS,
        PUBLISH_BURST, PUBLISH_RATE, SEEN_IDS,
    },
    value::Value,
    Envelope, Event, Frame,
};
use tokio::sync::oneshot;

use crate::{
    buskeys::KeyCache,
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
}

/// Accepts everything (today's rule).
pub struct AcceptAll;

impl MsgVerifier for AcceptAll {
    fn verify(&self, _msg: &BusMsg, _fabric: &str) -> Result<(), RpcError> { Ok(()) }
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
    /// Idempotency keys (CONTRACTS §6.4); applied by f17.
    pub keys: KeyCache,
    listeners: Mutex<HashMap<u64, Listener>>,
    seen: Mutex<Seen>,
    /// Requests published here, waiting for `bus.reply`, by message id.
    waiters: Mutex<HashMap<String, Waiter>>,
    /// `bus.publish` token buckets per connection ([`PUBLISH_RATE`], [`PUBLISH_BURST`]).
    buckets: Mutex<HashMap<u64, TokenBucket>>,
    /// Durable messages not yet acked by a relay (`None`: the queue failed to open).
    queue: Mutex<Option<BusQueue>>,
    redeliver_every: Mutex<Duration>,
}

/// Send one event frame straight to `out` (no `host.subscribe` filter).
fn push_event(out: &ConnOut, data: EventData) -> bool {
    match Event::from_data(&data).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
        Ok(f) => out.push_event(f),
        Err(e) => {
            tracing::warn!("bus: encode {}: {e}", data.topic());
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
                tracing::warn!("bus: durable queue under {}: {e}; durable messages are refused", state_dir.display());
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
            verifier: Mutex::new(Arc::new(AcceptAll)),
            keys: KeyCache::new(),
            listeners: Mutex::new(HashMap::new()),
            seen: Mutex::new(Seen::default()),
            waiters: Mutex::new(HashMap::new()),
            buckets: Mutex::new(HashMap::new()),
            queue: Mutex::new(queue),
            redeliver_every: Mutex::new(REDELIVER_EVERY),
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
        let allowed = self.buckets.lock().unwrap().entry(conn).or_insert_with(|| TokenBucket::new(PUBLISH_RATE, PUBLISH_BURST)).take();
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
            ..Default::default() // sig: the signer below; route: hubs; pv: f17
        };
        // Once, before queueing, so redeliveries carry the same signature.
        self.signer().sign(&mut msg);
        let id = msg.id.clone();

        // Local short-circuit: to == own node never leaves the daemon.
        // It counts as a delivery (the relay would add one too), so a hook that
        // republishes to its own node also stops after MAX_HOPS.
        if !node.is_empty() && msg.to.as_deref() == Some(node.as_str()) {
            if msg.hops >= MAX_HOPS {
                return Err(rpc(ErrorCode::InvalidParams, format!("dropped: more than {MAX_HOPS} hops")));
            }
            let mut msg = msg;
            msg.hops += 1;
            self.seen.lock().unwrap().insert(&msg.id);
            let r = self.dispatch(msg).await?;
            return Ok(BusPublishResult { id, queued: false, reply: r.reply });
        }

        let fabric = match self.router().next(&msg) {
            Ok(f) => Some(f),
            Err(_) if msg.durable => None, // queued until a route exists
            Err(e) => return Err(e),
        };
        let relay = fabric.and_then(|f| self.relays.lock().unwrap().get(&f).filter(|r| !r.out.is_closed()).map(|r| r.out.clone()));
        if msg.durable {
            let mut q = self.queue.lock().unwrap();
            let q = q.as_mut().ok_or_else(|| rpc(ErrorCode::Internal, "the durable queue is unavailable on this node"))?;
            q.push(&msg).map_err(|e| rpc(ErrorCode::Internal, format!("durable queue: {e}")))?;
        }
        let Some(out) = relay else {
            if msg.durable {
                tracing::debug!(id = %msg.id, "bus: no relay; queued");
                return Ok(BusPublishResult { id, queued: true, reply: None });
            }
            return Err(rpc(ErrorCode::RelayDown, "no relay attached"));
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
        self.verifier().verify(&p.msg, &fabric)?;
        if !self.seen.lock().unwrap().insert(&p.msg.id) {
            return Ok(BusDeliverResult { handlers: 0, duplicate: true, reply: None });
        }
        self.dispatch(p.msg).await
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

    /// Emit every pending durable message to the relay; returns the count.
    fn emit_pending(&self, out: &ConnOut) -> u32 {
        let pending = self.queue.lock().unwrap().as_mut().map(|q| q.pending(now_ms())).unwrap_or_default();
        let n = pending.len() as u32;
        for m in pending {
            push_event(out, EventData::BusOutbound(m));
        }
        n
    }

    /// `bus.forward{msg, fabric}` (hub → gateway, CONTRACTS §6.6).
    pub async fn forward(&self, _conn: &ConnCtx, p: BusForwardParams) -> Result<BusDeliverResult, RpcError> {
        // stub: f17 (gateway re-emit on `p.fabric`, route/hops/loop checks)
        let _ = p;
        Err(rpc(ErrorCode::UnknownMethod, "bus.forward is not implemented by this mmuxd (f17)"))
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
                let n = bus.emit_pending(&out);
                if n > 0 {
                    tracing::debug!(conn = id, "bus: redelivered {n} durable messages");
                }
            }
        });
        let old = self.relays.lock().unwrap().insert(fabric.clone(), RelayConn { id: conn.id, out: conn.out.clone(), tick });
        if let Some(old) = old {
            old.tick.abort();
            if old.id != conn.id {
                push_event(&old.out, EventData::RelayDetached(RelayDetached { by: p.relay.clone() }));
            }
        }
        let queued = self.emit_pending(&conn.out);
        tracing::info!(conn = conn.id, node = %p.node, relay = %p.relay, %fabric, queued, "relay attached");
        RelayAttachResult { queued }
    }

    /// A connection closed: drop its listener, waiters and bucket; clear the relay if it was it.
    pub fn conn_gone(&self, conn_id: u64) {
        self.listeners.lock().unwrap().remove(&conn_id);
        self.buckets.lock().unwrap().remove(&conn_id);
        // Dropping the senders wakes the parked publishes with "cancelled".
        self.waiters.lock().unwrap().retain(|_, w| w.conn != conn_id);
        self.relays.lock().unwrap().retain(|_, r| {
            let gone = r.id == conn_id;
            if gone {
                r.tick.abort();
            }
            !gone
        });
    }

    /// This daemon's node name (`""` before `relay.attach`).
    pub fn node(&self) -> String { self.node.lock().unwrap().clone() }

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

    /// Install the fabric router (f22); the default sends everything to `default`.
    pub fn set_router(&self, r: Arc<dyn BusRouter>) { *self.router.lock().unwrap() = r; }

    /// Install the outbound signer (f18); the default leaves messages unsigned.
    pub fn set_signer(&self, s: Arc<dyn MsgSigner>) { *self.signer.lock().unwrap() = s; }

    /// Install the inbound verifier (f18); the default accepts everything.
    pub fn set_verifier(&self, v: Arc<dyn MsgVerifier>) { *self.verifier.lock().unwrap() = v; }

    fn router(&self) -> Arc<dyn BusRouter> { self.router.lock().unwrap().clone() }
    fn signer(&self) -> Arc<dyn MsgSigner> { self.signer.lock().unwrap().clone() }
    fn verifier(&self) -> Arc<dyn MsgVerifier> { self.verifier.lock().unwrap().clone() }

    /// Requests parked waiting for `bus.reply` (tests, status).
    pub fn waiting(&self) -> usize { self.waiters.lock().unwrap().len() }

    /// Durable messages not yet acked.
    pub fn queued(&self) -> usize { self.queue.lock().unwrap().as_ref().map_or(0, BusQueue::len) }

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
