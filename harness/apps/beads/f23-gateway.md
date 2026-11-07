# gateway (N2/N3): hubs forward across fabrics through gateway nodes; origin from/sig travel end to end
Owns: `crates/mmux-relay/src/gateway.rs`, `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/tests/gateway.rs`
Deps: f05-network, f17-bus-v2, f20-relay-fleet

Contract: CONTRACTS §6.6 (all), §6.3.3, §6.7; the design's "Home worker, devbox server" trace.

Goal: a hub delivers to targets outside its fabric via `bus.forward` on a gateway node.
1. `gateway::next_hop(&Topology, my_fabric, target_node) -> Option<GatewayHop{gateway, fabric}>` (f05 `path`); router: target not attached here and not in this fabric → next hop; gateway attached here → `bus.forward{msg, fabric}` (requests: reply back to origin as today; durable signals: ack the origin only when forward returns ok); no gateway → `no_route`.
2. Accepting from a gateway (§6.6.3): a signed message whose `from` ≠ arrival node is accepted only if the arrival node is a gateway between the origin's fabric and this hub's fabric and the sig verifies; else `PermissionDenied` (`bad_signature` / `denied`).
3. `route` and `hops` per §6.6.2; a message that crossed `MAX_HOPS` is dropped with the reason in the feed.
4. Feed: `Routed{via: Some(gateway)}` (add the field, serde default).

Prove: `cargo test -p mmux-relay --test gateway` (two relays = Mac (home, StaticNodes) and hub (devboxes, accept mode or test Nodes), one daemon `mac` attached to both with `fabric` home/devboxes, f17's bus.forward + f22's GatewayCheck — use a test `GatewayCheck` if f22 is not closed): omarchy (home) → `role:beads/server` on beads-hub (devboxes) request answered; reply path correct; durable signal across the gateway acked once delivered; a non-gateway node relaying someone else's signed message → denied; forged `from` through the gateway → `bad_signature`; route loop (two gateways forwarding to each other) → dropped `loop`; hop limit. Break: overwrite `from` with the arrival node for gateway arrivals; the "origin from preserved" assertion must fail. Restore.

Done: green, clippy clean.
