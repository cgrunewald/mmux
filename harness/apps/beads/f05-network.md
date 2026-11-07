# network (N3 core): network.toml, topology, cross-fabric paths, the per-daemon route table
Owns: `crates/mmux-fleet/src/network.rs`, `crates/mmux-fleet/src/route.rs`, `crates/mmux-fleet/tests/network.rs`, `crates/mmux-fleet/tests/fixtures/network/`
Deps: f01-interfaces

Contract: CONTRACTS §6.2, §6.5, §6.6, §9.8; the design's two network.toml examples (copy verbatim as fixtures, merged into one file `design.toml`).

Goal: pure network logic every hub, daemon and the CLI share.
1. `parse(text) -> Result<NetworkConfig, Vec<Diag>>` with every §9.8 validation (unique fabric/link/driver names; each fabric exactly one hub; non-`mac` hub has a `[[hub]]`; gateways name existing fabrics and ≥ 2 of them; durations `"15s"`; token env names; driver sha; `machines` entries are selectors or names; `[machines.X] links` name existing links/fabrics). Unknown keys → error.
2. `Topology::build(&NetworkConfig, &Roster) -> Topology`: fabric membership by selector against roster labels/names (a machine may be in several fabrics); `fabrics_of(node)`, `hub_of(fabric) -> HubRef{node: Option<String>, url: Option<String>, mac: bool}`, `links_for(node) -> Vec<LinkPlan{fabric, link, driver, url, auth, proxy, pin, heartbeat_ms, order}>` (machine `links` order first, then fabric order), `gateways() -> Vec<(node, Vec<fabric>)>`, `is_gateway_between(node, fa, fb)`.
3. `path(from, to) -> Result<Vec<PathHop>, NoRoute>`: same fabric → `[from ─link→ hub → to]`; else BFS over fabrics joined by gateways, fewest gateways, ties by fabric then gateway name; `PathHop{node, via, fabric}`; `format_path(&[PathHop], ms: Option<u32>) -> String` exactly like §6.6.4.
4. `route.rs`: `RouteTable::build(&Topology, &Placement, me)`; `next(&RouteTable, to: &str /* node | mac | role:a/r */, app) -> Result<NextHop{fabric, via_gateway}, &'static str /* no_route | no_instance */>` per §6.5, resolving roles with `placement::resolve` (f01 real) and preferring the machine's `links` order; `reachable_fabrics(up: &BTreeSet<String>)` filter so a down fabric is skipped when another path exists.

Prove: `cargo test -p mmux-fleet --test network`: the design fixture → devbox-7 ∈ devboxes, omarchy ∈ home (+ tailscale link first), mac is gateway home↔devboxes; `path(omarchy, beads-hub)` formats to `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops` (no ms); `path(devbox-7, beads-hub)` is 1 hop; unreachable fabric → `NoRoute`; three fabrics chained by two gateways → shortest path, tie broken by name; `next()` with omarchy's `links = ["tailscale", "relay-mac"]` picks devboxes when tailscale is up and home otherwise; role target resolves through placement; ≥ 15 invalid-config fixtures each with line/col. Break: make BFS prefer the longest path; the chained-gateways case must fail. Restore.

Done: green, clippy clean.
