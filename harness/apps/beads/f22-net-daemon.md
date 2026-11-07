# net daemon (N3): bring up one link session per fabric from the signed network doc, route by fabric, link health, net.status / net.path
Owns: `crates/mmuxd/src/net/mod.rs`, `crates/mmuxd/src/net/dial.rs`, `crates/mmuxd/tests/net.rs`
Deps: f05-network, f13-link-session, f14-link-ws, f17-bus-v2

Contract: CONTRACTS §5.2–§5.5, §6.5, §6.6.2 (gateway check), §9.8; the design's "Mac closed" trace (`mmux net status` line).

Goal: the daemon end of the network layer.
1. `Net::apply(&Topology, me)` on every accepted Network/Roster doc: for each `LinkPlan` of this node with a non-`relay-mac`, non-`mac` hub: start a `SessionClient` (driver `ws` built in; custom drivers via `StdioDriver` once consented — consent check through `apps::fleetdocs`), `Signer` = machine key; each yielded `SessionStream` → `server::handle_conn(daemon, stream)` (the hub drives it and sends `relay.attach{fabric}`); plans that disappear → sessions closed. Token from `auth.env` read from the **daemon's** environment (`daemon.toml [net] env_file` optional), never logged, never sent over relay-mac.
2. `BusRouter` impl: `route::next` with the current `RouteTable` and the set of fabrics whose attachment is up (`Bus` attachment state); install via `Bus::set_router`. `GatewayCheck` impl from `Topology::is_gateway_between`.
3. `net.status` → `NetStatus` (per fabric: hub, link, state from `SessionHandle::state()` or the relay attachment, since, rtt, `queued_durable` for messages routed to it, last error); topic `net.link` on changes; text form for the CLI: `home: hub mac unreachable 14m · 1 durable queued · links: tailscale down, relay-mac down`.
4. `net.path{from, to}` → `NetPath` with `format_path` and measured ms when `from == me` (a `mmux.net.ping` request to the target, ≤ 5 s).

Prove: `cargo test -p mmuxd --test net` (in-process: a hub = `mmux_relay` accept mode from f21 if closed, else a minimal test hub built from `SessionServer` + `Relay` + test `Nodes`; network doc signed with test keys): a daemon in fabric `devboxes` dials the hub and attaches with `fabric = devboxes`; a daemon in `home` + `devboxes` (gateway) holds two attachments; messages pick the fabric per route; cut the ws link → `net.status` shows `down` then `up` (resumed) and no message lost; hub gone → durable messages queue, `queued_durable` counts them, flushed after the hub returns; a network doc removing the fabric closes the session; token never in `net.status` or logs (tracing capture); `net.path` text for the 3-node design topology. Break: route ignoring link state (always first plan); the "tailscale down → relay-mac" case must fail. Restore.

Done: green, clippy clean.
