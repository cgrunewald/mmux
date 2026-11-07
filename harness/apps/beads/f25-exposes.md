# exposes (B4): an app names a service port; other roles and the Mac's browser open it by name, not port
Owns: `crates/mmux-relay/src/exposes.rs`, `crates/mmux-relay/tests/exposes.rs`
Deps: f01b-daemon-interfaces, f06-placement

Contract: CONTRACTS §7.2 (`exposes` in the role), §12.2 `openExpose`; relay bridges `crates/mmux-relay/src/bridge.rs` (`BridgeSpec`, `Bridges::configure`), docs/relay.md §8.

Goal: `[roles.web] exposes = { ui = 8080 }` → dynamic bridges managed by the relay from placement.
1. `exposes::sync(&Relay, &Placement, &manifests)`: for every exposed `(app, name, port)` on its placed node(s): a bridge `mac:<auto> → <node>:<port>` with id `app:<app>/<name>` (first instance in resolve order), plus on request `open(app, name, from_node) -> port` a bridge `<from_node>:<auto> → <node>:<port>` for other roles (allowed only within the same app). Port rules from today's bridges (loopback only, `port:` caps implied for these app-owned bridges only).
2. `Relay::expose_port(app, name) -> Option<(node, local_port)>` for the Mac (ffi uses it to open `http://127.0.0.1:<port>`); request topic `mmux.expose.open{name}` for services (`app.exposes.open` in SDKs → local port on their node).
3. Re-sync on placement change (holder moved → bridge re-pointed, old one torn down); removal on app rm.

Prove: `cargo test -p mmux-relay --test exposes` (StaticNodes daemons, a tiny HTTP echo on the target's 127.0.0.1): `expose_port` returns a Mac port that serves the target's echo; a worker of the same app opens it by name and connects; another app → denied; placement moves the role → the bridge follows within 2 s; app removed → bridge down. Break: skip the same-app check; the other-app case must fail. Restore.

Done: green, clippy clean.
