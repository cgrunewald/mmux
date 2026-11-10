//! Process plugins on the bus (docs/relay.html "Plugin bus"): one [`BusSink`]
//! per enabled plugin with `signal:<pattern>` activations or `[bus] serve`
//! patterns. Signals arrive as `event{topic:"bus.message"}`, requests as the
//! JSON-RPC request `bus.request{msg}` (see `mmux_plugin_host::PluginHost`'s
//! bus methods). Publishing (`bus.publish`, permission `bus.publish`) goes the
//! ordinary plugin→daemon request path, so it needs nothing here; the host's
//! request limits (`mmux_plugin_host::limits`: in flight + rate) apply to it.
//!
//! ```text
//!  Bus ─ sink.signal(msg) ─► PluginSink ─► host.bus_signal  ─► (lazy start) event bus.message
//!      ─ sink.request(msg) ► PluginSink ─► host.bus_request ─► (lazy start) bus.request → reply
//!  host.changed() ─► watch() ─► bus.set_sinks("plugins", plugin_sinks(host))
//! ```

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use mmux_plugin_host::PluginHost;
use mmux_proto::{error::RpcError, relay::BusMsg, value::Value};

use crate::bus::{Bus, BusSink};

/// One enabled plugin as a bus sink. Patterns are a snapshot; the host
/// re-checks enablement and patterns on every message, so a stale sink can
/// never start a disabled plugin.
struct PluginSink {
    host: PluginHost,
    name: String,
    on: Vec<String>,
    serve: Vec<String>,
}

#[async_trait]
impl BusSink for PluginSink {
    fn name(&self) -> String { format!("plugin:{}", self.name) }
    fn on(&self) -> Vec<String> { self.on.clone() }
    fn serve(&self) -> Vec<String> { self.serve.clone() }

    async fn signal(&self, msg: &BusMsg) {
        if let Err(e) = self.host.bus_signal(&self.name, msg).await {
            tracing::warn!(plugin = %self.name, topic = %msg.topic, err = %e, "bus signal not delivered");
        }
    }

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> { self.host.bus_request(&self.name, msg).await }
}

/// Sinks for the plugins that subscribe or serve.
pub fn plugin_sinks(host: &PluginHost) -> Vec<Arc<dyn BusSink>> {
    host.bus_plugins()
        .into_iter()
        .map(|p| Arc::new(PluginSink { host: host.clone(), name: p.name, on: p.on, serve: p.serve }) as Arc<dyn BusSink>)
        .collect()
}

/// Keep `bus`'s `"plugins"` sinks in step with the host: set them now, then
/// again after every install / enable / disable / crash-loop disable /
/// `load_dir` ([`PluginHost::changed`]). Stops when the bus is dropped.
/// Needs a tokio runtime.
pub fn watch(bus: &Arc<Bus>, host: &PluginHost) {
    bus.set_sinks("plugins", plugin_sinks(host));
    let (weak, host, mut changed): (Weak<Bus>, _, _) = (Arc::downgrade(bus), host.clone(), host.changed());
    tokio::spawn(async move {
        while changed.changed().await.is_ok() {
            let Some(bus) = weak.upgrade() else { break };
            bus.set_sinks("plugins", plugin_sinks(&host));
        }
    });
}
