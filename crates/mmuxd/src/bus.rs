//! The daemon's end of the bus (docs/relay.html "How a message moves";
//! harness/CONTRACTS.md "Methods", "Daemon-side seams").
//!
//! ```text
//!  bus.publish (process / hook / plugin)
//!     ├─ to == node ─────────────► deliver locally
//!     ├─ relay attached ─────────► bus.outbound ══► relay   (requests park until bus.reply / Timeout)
//!     └─ no relay: durable ──────► BusQueue (queued:true) · else RelayDown
//!  bus.deliver (relay) ─► dedupe (SEEN_IDS) ─► signal: every matching sink + bus.listen conn
//!                                          └─► request: most specific serving sink → reply
//! ```
//!
//! Sinks come from [`crate::hooks`] (`"hooks"`) and [`crate::busplugins`]
//! (`"plugins"`) via [`Bus::set_sinks`]. `bus.outbound` / `bus.inbound` go
//! straight to one connection's `ConnOut`, bypassing `host.subscribe`.
//!
//! Today (bead 02, skeleton): signals only, delivered to `bus.listen`
//! connections; `relay.attach` stores the relay connection and node name.
//! Bead 03 adds requests (`bus.reply` waiters, Timeout), sinks, durable
//! (`BusQueue`, `bus.ack`, redelivery) and the publish rate limit.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    events::EventData,
    methods::{Call, Empty},
    relay::{
        pattern_valid, topic_matches, topic_valid, BusDeliverParams, BusDeliverResult, BusKind, BusListenParams, BusMsg, BusPublishParams, BusPublishResult,
        RelayAttachParams, RelayAttachResult, RelayDetached, MAX_BUS_DATA, SEEN_IDS,
    },
    value::Value,
    Envelope, Event, Frame,
};

use crate::{
    daemon::{ok, rpc, Daemon},
    outq::ConnOut,
    server::ConnCtx,
};

/// Something on this node that handles bus messages (a hook, a plugin).
#[async_trait]
pub trait BusSink: Send + Sync {
    fn name(&self) -> String;
    /// Signal patterns.
    fn on(&self) -> Vec<String>;
    /// Request patterns.
    fn serve(&self) -> Vec<String>;
    async fn signal(&self, msg: &BusMsg);
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError>;
}

/// The attached relay connection.
struct RelayConn {
    id: u64,
    out: Arc<ConnOut>,
}

/// A `bus.listen` connection and its patterns.
struct Listener {
    out: Arc<ConnOut>,
    patterns: Vec<String>,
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
    #[allow(dead_code)] // bead 03: BusQueue lives under <state_dir>/bus
    state_dir: PathBuf,
    /// `(source, sink)` in `set_sinks` order.
    sinks: Mutex<Vec<(String, Arc<dyn BusSink>)>>,
    /// This daemon's node name as the relay knows it (`""` before attach).
    node: Mutex<String>,
    relay: Mutex<Option<RelayConn>>,
    listeners: Mutex<HashMap<u64, Listener>>,
    seen: Mutex<Seen>,
}

/// Send one event frame straight to `out` (no `host.subscribe` filter).
fn push_event(out: &ConnOut, data: EventData) {
    match Event::from_data(&data).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
        Ok(f) => {
            out.push_event(f);
        }
        Err(e) => tracing::warn!("bus: encode {}: {e}", data.topic()),
    }
}

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

impl Bus {
    pub fn new(state_dir: &Path) -> Arc<Bus> {
        Arc::new(Bus {
            state_dir: state_dir.to_path_buf(),
            sinks: Mutex::new(Vec::new()),
            node: Mutex::new(String::new()),
            relay: Mutex::new(None),
            listeners: Mutex::new(HashMap::new()),
            seen: Mutex::new(Seen::default()),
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
            Call::BusPublish(p) => ok(&self.publish(p)?),
            Call::BusDeliver(p) => ok(&self.deliver(p)?),
            Call::BusListen(p) => ok(&self.listen(conn, p)?),
            Call::RelayAttach(p) => ok(&self.attach(conn, p)),
            // bead 03: complete waiting requests / drop acked durable ids
            Call::BusReply(_) | Call::BusAck(_) => ok(&Empty {}),
            c => Err(rpc(ErrorCode::Internal, format!("bus: {} is not a bus method", c.method()))),
        }
    }

    /// `bus.publish` (skeleton: signals only, no durable queue).
    fn publish(&self, p: BusPublishParams) -> Result<BusPublishResult, RpcError> {
        if !topic_valid(&p.topic) {
            return Err(rpc(ErrorCode::InvalidParams, format!("invalid topic {:?}", p.topic)));
        }
        let size = mmux_proto::value::to_msgpack(&p.data).map_err(|e| e.to_rpc())?.len();
        if size > MAX_BUS_DATA {
            return Err(rpc(ErrorCode::InvalidParams, format!("bus data is {size} bytes (max {MAX_BUS_DATA})")));
        }
        if p.kind == BusKind::Request {
            return Err(rpc(ErrorCode::Internal, "bus requests are not implemented yet")); // bead 03
        }
        let node = self.node();
        let msg = BusMsg {
            id: ulid::Ulid::new().to_string(),
            topic: p.topic,
            kind: p.kind,
            from: node.clone(),
            to: p.to,
            data: p.data,
            durable: p.durable,
            ttl_ms: p.ttl_ms,
            sent_ms: now_ms(),
            hops: 0,
        };
        let id = msg.id.clone();
        if !node.is_empty() && msg.to.as_deref() == Some(node.as_str()) {
            self.fan_out(&msg);
            return Ok(BusPublishResult { id, queued: false, reply: None });
        }
        let relay = self.relay.lock().unwrap().as_ref().map(|r| r.out.clone());
        match relay {
            Some(out) if !out.is_closed() => {
                tracing::debug!(id = %msg.id, topic = %msg.topic, "bus.outbound");
                push_event(&out, EventData::BusOutbound(msg));
                Ok(BusPublishResult { id, queued: false, reply: None })
            }
            _ => Err(rpc(ErrorCode::RelayDown, "no relay attached")), // bead 03/04: durable → queue
        }
    }

    /// `bus.deliver` (skeleton: `bus.listen` connections only, no sinks).
    fn deliver(&self, p: BusDeliverParams) -> Result<BusDeliverResult, RpcError> {
        let msg = p.msg;
        if !self.seen.lock().unwrap().insert(&msg.id) {
            return Ok(BusDeliverResult { handlers: 0, duplicate: true, reply: None });
        }
        if msg.kind == BusKind::Request {
            return Err(rpc(ErrorCode::NotFound, format!("no handler for {}", msg.topic))); // bead 03: serving sinks
        }
        let handlers = self.fan_out(&msg);
        Ok(BusDeliverResult { handlers, duplicate: false, reply: None })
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

    /// `relay.attach`: this connection becomes the relay (last wins).
    fn attach(&self, conn: &Arc<ConnCtx>, p: RelayAttachParams) -> RelayAttachResult {
        *self.node.lock().unwrap() = p.node.clone();
        let old = self.relay.lock().unwrap().replace(RelayConn { id: conn.id, out: conn.out.clone() });
        if let Some(old) = old.filter(|o| o.id != conn.id) {
            push_event(&old.out, EventData::RelayDetached(RelayDetached { by: p.relay.clone() }));
        }
        tracing::info!(conn = conn.id, node = %p.node, relay = %p.relay, "relay attached");
        RelayAttachResult { queued: 0 } // bead 04: queued durable messages
    }

    /// A connection closed: drop its listeners and waiters; clear the relay if it was it.
    pub fn conn_gone(&self, conn_id: u64) {
        self.listeners.lock().unwrap().remove(&conn_id);
        let mut r = self.relay.lock().unwrap();
        if r.as_ref().is_some_and(|r| r.id == conn_id) {
            *r = None;
        }
    }

    /// This daemon's node name (`""` before `relay.attach`).
    pub fn node(&self) -> String { self.node.lock().unwrap().clone() }

    /// The attached relay connection's id.
    pub fn relay_conn(&self) -> Option<u64> { self.relay.lock().unwrap().as_ref().map(|r| r.id) }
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
}
