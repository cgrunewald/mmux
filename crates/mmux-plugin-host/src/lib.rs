//! mmux plugin host (design §10): manifest + registry (X1), process host with
//! JSON-RPC over stdio, lazy activation, timeouts, rlimits and crash-loop disable
//! (X2), the permission-gated plugin API (X3), and (feature `wasm`, H4) a wasmtime
//! component host for sandboxed `runtime = "wasm"` plugins.
//!
//! The daemon owns a [`PluginHost`] and drains [`HostChannels`]:
//! * `requests`: plugin→daemon calls ([`PluginRequest`]) that already passed the
//!   permission check; the daemon executes them and answers on `reply`.
//! * `events`: `plugin.view_updated` / `plugin.notify` [`EventData`] to broadcast.
//!
//! Every plugin→host request goes through [`limits`] first (in-flight cap + token bucket per plugin; a
//! plugin over the limit for `abuse_after` is stopped and disabled).
//!
//! Bus (docs/relay.html "Plugin bus"): [`PluginHost::bus_plugins`],
//! [`PluginHost::bus_signal`], [`PluginHost::bus_request`],
//! [`PluginHost::changed`]; `mmuxd::busplugins` wraps them as bus sinks.
//!
//! [`EventData`]: mmux_proto::EventData

pub mod convert;
mod host;
pub mod limits;
pub mod manifest;
pub mod policy;
pub mod process;
pub mod registry;

pub use host::{BusPlugin, EventStats, HostChannels, HostConfig, PluginHost, PluginRequest};
pub use manifest::Manifest;
pub use mmux_plugin_sdk::Permission;
