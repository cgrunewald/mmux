# placement (A2 + B1 core): selectors, the placement solver, role resolution, the failover rule
Owns: `crates/mmux-fleet/src/placement.rs`, `crates/mmux-fleet/src/selector.rs`, `crates/mmux-fleet/tests/placement.rs`
Deps: f01-interfaces

Contract: CONTRACTS §6.2, §9.5, §9.6, §0 planner 8.

Goal: deterministic, pure placement (`now_ms` args, no clock reads).
1. `Selector::parse(&str) -> Result<Selector, String>` for `label:x`, `os:`, `arch:`, `fabric:`, `node:`, `role:<r>`, `gpu`, `power:ac`, `mem>=<GiB>`, `!` prefix; `matches(&Selector, &Candidate{node, labels, facts, fabrics, roles_here})`.
2. `solve(&SolveInput{manifests: BTreeMap<app, (AppManifest, tree)>, roster, facts, topology, current: Option<&Placement>, reachable, down_since, now_ms}) -> Result<Placement, Vec<PlaceError>>` per §9.5.1: count roles first (sticky holders while they match and are not excluded by failover), then every-roles; `!role:` exclusions; candidates need the `apps` cap in facts; `[network] needs` go through `need_supported(need, link) -> bool` (every built-in link supports every need in v1, so it returns true; it is the hook for drivers that can't stream). `PlaceError{app, role, reason: "no_candidate" | "count_unmet", detail}`; a partially placeable app is an error (never half-install). Output is byte-stable for equal inputs (BTreeMaps, sorted vecs).
3. `resolve(&Placement, app, role, from) -> Vec<String>` (keep f01's behaviour; add: uncommitted roles → empty + reason via `resolve_checked -> Result<Vec<String>, &'static str /* no_instance | placement_frozen */>`); `holder(app, role, announcements: &[(node, epoch)]) -> Option<String>` for `failover = "app"`.
4. `failover_due(&RolePlacement, holder_down_since: Option<u64>, now_ms, failover_after_ms, failover) -> bool` (only `control`); `fence(&Placement, app, role, new_holder) -> Placement` (v+1: `committed=false`, epoch+1) and `commit(&Placement, app, role) -> Placement` (v+2) helpers used by f27.

Prove: `cargo test -p mmux-fleet --test placement` (table-driven, ≥ 20 cases): the design's beads-fleet manifest on {atlas(always-on), forge(agents), omarchy(agents), mac-studio(agents)} → server on atlas, workers on the other three (`!role:server`); stickiness: adding a better-preferred machine does not move the server; holder down 119 s → not due, 121 s → due (control), never for `none`/`app`; fence/commit epochs; `every` with zero matches → `no_candidate`; old-daemon (no `apps` cap) never chosen; identical inputs → identical bytes; resolve own-node-first; `holder()` highest epoch then lowest name. Break: drop stickiness; the "better machine appears" case must fail. Restore.

Done: green, clippy clean.
