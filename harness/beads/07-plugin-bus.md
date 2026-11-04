# plugin-bus: process plugins subscribe, serve and publish on the bus
Owns: `crates/mmux-plugin-host/`, `crates/mmux-plugin-sdk/`, `sdk/ts/`, `crates/mmuxd/src/busplugins.rs`, `crates/mmuxd/tests/busplugins.rs`, `plugins/examples/bus-echo/`
Deps: 01-interfaces

- Manifest: activation `signal:<pattern>` (signals) and a new optional `[bus] serve = ["db.migrate"]` (requests). Validate patterns with `mmux_proto::relay::topic_valid`-style checks (pattern grammar).
- Permission `bus.publish` (new `Permission` variant): lets the plugin call `bus.publish` through the existing plugin→daemon request path; without it → PermissionDenied (the existing permission gate).
- Host→plugin: signals arrive as the existing `event{topic:"bus.message", data: <BusMsg as JSON>}` (lazy activation on first match); requests as a new JSON-RPC request `bus.request{msg}` → result is the reply; plugin errors → RpcError; the existing 5 s RPC timeout applies unless the msg ttl is shorter.
- `busplugins.rs`: `plugin_sinks(&PluginHost) -> Vec<Arc<dyn BusSink>>`, one per enabled plugin with signal activations or serve patterns; refreshed after plugin install/enable/disable (call `daemon.bus.set_sinks("plugins", …)`; 01 put the startup call in daemon.rs, you may need the orchestrator to add the refresh calls next to the existing `set_worktree_roots` call: note it).
- SDK: Rust `mmux-plugin-sdk` and TS `sdk/ts` helpers: `onSignal(pattern, fn)`, `serve(pattern, fn)`, `publish(topic, data, opts)`; typed `BusMsg`.
- Example plugin `plugins/examples/bus-echo/` (TS or shell+node, whatever the other examples use) that serves `echo.**` with its input.

Prove: `cargo test -p mmux-plugin-host` and `cargo test -p mmuxd --test busplugins` covering: signal activation starts a lazy plugin and it receives the message; serve request round trip; plugin without `bus.publish` permission is refused, with it the publish reaches the bus; plugin crash during a request → error not hang; disabled plugin is removed from sinks. `cd sdk/ts && npm test` (or the existing TS check) passes. Break the permission gate once and show a test fails.
