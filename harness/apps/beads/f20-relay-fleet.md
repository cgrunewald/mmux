# relay fleet (B1 + B2 + N4 at hubs): role resolution, signature checks and app-scoped signed policy in the router
Owns: `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/src/fleet.rs`, `crates/mmux-relay/src/feed.rs`, `crates/mmux-relay/tests/fleet.rs`
Deps: f01b-daemon-interfaces, f04-signed, f06-placement, f07-talk

Contract: CONTRACTS §6.2, §6.3, §6.7, §9.3, §9.6 (fence), §13; docs/relay.md §7, §9 (keep every rule).

Goal: any relay (the Mac's, or a hub in accept mode) enforces the signed fleet docs.
1. `Relay::set_fleet(FleetDocs{fleet_pub, roster, policy, placement, network})` (verified `SignedDoc`s; older versions ignored); `Relay::fleet_versions()`; a hub without docs routes only legacy (non-app, unsigned relay-mac) traffic.
2. `route_msg` order exactly §6.7: loop (`route` contains this relay's name → drop `loop`), hops, expiry, **signature** per §6.3.3 (arrival link kind from f01b's `Nodes::link_kind(name)`), **resolve** `role:` targets (requests: first attached instance in resolve order; signals: every instance; uncommitted → `Busy` `placement_frozen`; `msg.pv` newer than ours → wait ≤ 2 s for `set_fleet`, else `stale_placement`), **policy**: user relay.toml OR fleet rules (f07 `allows`), `route.push(self)` before delivery.
3. Denials emit `RelayEvent::Denied{…, reason}` (add `reason: Option<String>` to the event, serde default) and requests get `PermissionDenied` with `data.reason` + hint. `Routed` gets `resolved: Option<String>` (the node a role resolved to).
4. Hold `MMUX_RELAY_NEGATIVE=allow-all` as is.

Prove: `cargo test -p mmux-relay --test fleet` (StaticNodes daemons; a fake `Nodes` that reports `Ws` for chosen nodes): role request resolves to the placed node; failover fence (committed=false) → `placement_frozen`; signal to an `every` role reaches all 3; unsigned message from a `Ws` node → denied `unsigned`, from a `RelayMac` node → accepted with `from` overwritten; signed by forge but arriving from atlas (not a gateway) → denied; app A's worker → app B's server topic → denied `app_scope`; talk-allowed edge allowed, other topic denied with the `[talk]` hint; looped `route` → dropped; older `set_fleet` ignored; every existing `crates/mmux-relay/tests/*.rs` still green. Break: skip `verify_msg` for `Ws` links; the unsigned-from-Ws case must fail. Restore.

Done: green, clippy clean; close reason lists the pre-existing relay tests run.
