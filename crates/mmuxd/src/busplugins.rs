//! Process plugins on the bus (docs/relay.html "Plugin bus"): one [`BusSink`]
//! per enabled plugin with `signal:<pattern>` activations or `[bus] serve`
//! patterns. Signals arrive as `event{topic:"bus.message"}`, requests as the
//! JSON-RPC request `bus.request{msg}`.
//!
//! stub: bead 07 (07-plugin-bus).

use std::sync::Arc;

use mmux_plugin_host::PluginHost;

use crate::bus::BusSink;

/// Sinks for the plugins that subscribe or serve.
pub fn plugin_sinks(_host: &PluginHost) -> Vec<Arc<dyn BusSink>> {
    Vec::new() // stub: bead 07
}
