# Wave 3b — plugin host library + SDKs + examples (tasks X1 X2 X3 X5)
Own: crates/mmux-plugin-host (new library), crates/mmux-plugin-sdk (new, Rust SDK), sdk/ts (TypeScript SDK),
plugins/examples/{hello-world,pr-status}. The daemon agent wires the host into mmuxd later: expose a clean async API
(PluginHost::load_dir, enable/disable/install(source), dispatch_event(topic,data), command(plugin,id,args,ctx),
view(plugin,view,ctx), and an outbound channel of PluginRequest{plugin, method, params, reply} for plugin→daemon calls
that the daemon executes after the host's permission check).
Spec: §10 Plugins (manifest plugin.toml fields: name, version, exec, activation, permissions, contributes.commands/views
with location+kind; JSON-RPC 2.0 over stdio with LSP Content-Length framing; host→plugin initialize/event/command/
view.render/shutdown; plugin→host: daemon methods allowed by permissions + view.update/notify/pane.decorate; declared UI
schema tree|list|table|markdown|form with actions bound to commands; rlimits memory/CPU; 5 s RPC timeout; 3 crashes in
60 s → disabled + notification; permissions git.read git.write pane.read pane.write pane.spawn fs.read(worktree-scoped)
net(advisory); lazy activation; install from dir or git URL; grants persisted). Use mmux-proto types for plugin.*
methods and plugin.view_updated / plugin.notify events.
Define the view schema precisely as Rust serde types in the SDK (shared by host validation and the app renderer later)
and document it in crates/mmux-plugin-sdk/README.md.
Examples: hello-world (Rust, uses the SDK: a command + a markdown view), pr-status (TypeScript via sdk/ts, runs with
node; shows a tree view of a fake PR for the worktree's branch using `git` read permission; no network needed in tests —
make the data come from a local fixture env var).
Tests: framing, initialize handshake, lazy activation on matching event, command round trip, view render validation
(reject invalid schema), permission denial (plugin calls git.write without grant → error), timeout, crash loop disable,
rlimit enforcement (memory hog plugin killed), install from local dir + from a local git repo URL. Ensure Linux passes
too (zigbuild test binary + run in docker atlas; node may need installing there — add it to e2e/docker/Dockerfile ONLY
if missing, it's owned by the harness; note it in your report instead if you can't).
Proof: docs/proof/{X1,X2,X3,X5}.txt.
