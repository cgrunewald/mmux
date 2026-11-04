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
//! stub: bead 02 (skeleton) then 03 (bus-daemon) implement `call`.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    methods::Call,
    relay::BusMsg,
    value::Value,
};

use crate::{daemon::Daemon, server::ConnCtx};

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

/// Per-daemon bus state: sinks, listeners, the attached relay, waiting requests.
pub struct Bus {
    #[allow(dead_code)] // stub: bead 03 (BusQueue lives under <state_dir>/bus)
    state_dir: PathBuf,
    /// `(source, sink)` in `set_sinks` order.
    sinks: Mutex<Vec<(String, Arc<dyn BusSink>)>>,
}

impl Bus {
    pub fn new(state_dir: &Path) -> Arc<Bus> { Arc::new(Bus { state_dir: state_dir.to_path_buf(), sinks: Mutex::new(Vec::new()) }) }

    /// Replace every sink from `source` (`"hooks"`, `"plugins"`); order kept.
    pub fn set_sinks(&self, source: &str, sinks: Vec<Arc<dyn BusSink>>) {
        let mut s = self.sinks.lock().unwrap();
        s.retain(|(src, _)| src != source);
        s.extend(sinks.into_iter().map(|k| (source.to_owned(), k)));
    }

    /// Current sinks, in order.
    pub fn sinks(&self) -> Vec<Arc<dyn BusSink>> { self.sinks.lock().unwrap().iter().map(|(_, s)| s.clone()).collect() }

    /// `bus.publish`, `bus.deliver`, `bus.reply`, `bus.ack`, `bus.listen`, `relay.attach`.
    pub async fn call(self: &Arc<Self>, _daemon: &Arc<Daemon>, _conn: &Arc<ConnCtx>, call: Call) -> Result<Value, RpcError> {
        // stub: bead 02/03
        Err(RpcError::new(ErrorCode::Internal, format!("{} not implemented", call.method())))
    }

    /// A connection closed: drop its listeners and waiters; clear the relay if it was it.
    pub fn conn_gone(&self, _conn_id: u64) {
        // stub: bead 02/03
    }

    /// This daemon's node name (`""` before `relay.attach`).
    pub fn node(&self) -> String {
        String::new() // stub: bead 02/03
    }

    /// The attached relay connection's id.
    pub fn relay_conn(&self) -> Option<u64> {
        None // stub: bead 02/03
    }
}
