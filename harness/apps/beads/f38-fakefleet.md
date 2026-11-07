# fakefleet: the full fake fleet — Mac relay, ws hubs in accept mode, gateways, controller, link cuts, Mac down/up
Owns: `crates/mmux-fakefleet/src/lib.rs`, `crates/mmux-fakefleet/src/fleet.rs`, `crates/mmux-fakefleet/src/cut.rs`, `crates/mmux-fakefleet/src/bin/fake-service.rs`, `crates/mmux-fakefleet/tests/fakefleet.rs`, `crates/mmux-fakefleet/tests/fixtures/`
Deps: f02-skeleton, f21-hub-accept, f22-net-daemon, f23-gateway, f27-ctl-docs, f28-ctl-install

Contract: CONTRACTS §10.1 (all), §5.1 `MemDriver`/cut semantics, §9.8 (network.toml), §2 (temp HOME/XDG, `/tmp/mmf*` short socket paths).

Goal: one in-process harness every later proof uses; f02's thin `start` keeps working.
1. `FakeFleet::start(FleetSpec)`: temp root `/tmp/mmf<rand>` (short for unix sockets; removed on drop), HOME/XDG pointed inside it **for spawned services only** (never `std::env::set_var` on the test process), one `Daemon` per machine; `mac: true` → a Mac node with its daemon + a `Relay` (StaticNodes over unix sockets, fabric `home`) + a `Controller` (`FileKeyProvider`, `FileSecrets`, `DirectLink`); `network` → hubs per `[[hub]]` started with f21 `Hub::start` on `ws://127.0.0.1:0` (wss with `SelfSigned` when `tls = true`), the URLs substituted into the network doc before signing; enroll all; push docs; wait until every planned link is `up` (≤ 10 s, else a panic listing `net.status` of each node).
2. Link control (`cut.rs`): ws links dial through a per-link in-process TCP forwarder; `cut_link(node, fabric)` drops its TCP conns (the session must resume); `block_link` refuses new conns until `heal_link`; same for the Mac relay's unix-socket HostConns (`mac_down` stops relay + controller + Mac daemon's attachments; `mac_up` restarts them on the same state dirs).
3. `install`, `wait_running`, `request_as` (opens the instance's `MMUX_APP_SOCKET` as that instance), `net_status(node)`, `queue_stats(app, queue)`, `feed()` (merged relay events of Mac relay + hubs, for asserting routes and denials).
4. `fake-service` behaviours per §10.1 plus `queue-worker` (claims via the SDK in a loop, records every reply it saw to `$MMUX_APP_STATE/seen.jsonl`).

Prove: `cargo test -p mmux-fakefleet --test fakefleet`: the design topology (mac, omarchy, atlas, beads-hub, devbox-7; fabrics home + devboxes; mac gateway) starts in < 10 s; every node reports its links up; `cut_link("devbox-7","devboxes")` → `net.status` down then up within 3 s; `mac_down`/`mac_up` round trip; drop removes the temp root and leaves no child process (check `pgrep -f <root>`); the real home dir is untouched (assert `$HOME/.config/mmux` mtime unchanged when it exists); `cargo test -p mmux-fakefleet --test skeleton` (f02) still green. Break: make `cut_link` a no-op; the down-then-up assertion must fail. Restore.

Done: green, clippy clean; close reason gives startup time of the design topology.
