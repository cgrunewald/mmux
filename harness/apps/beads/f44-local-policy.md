# local policy (B2 at the daemon): install the signed Policy and Placement on each daemon's bus so local delivery obeys the same talk rules as the relay
Owns: `crates/mmuxd/src/apps/localpolicy.rs`, `crates/mmuxd/tests/apps_localpolicy.rs`
Deps: f17-bus-v2, f18-fleetdocs, f20-relay-fleet, f22-net-daemon

Contract: CONTRACTS §6.7 (check order), §9.5 (Policy, Placement), §13 (deny reasons). Design §"Talk rules" (deny by default; app-internal rule; built-ins only if in the Policy).

Why: f17 added `Bus::set_local_policy` / `set_placement` with allow-all / no-placement defaults. f20 enforces the signed policy at relays and hubs, but a message delivered on the same node (app A → app B both on atlas, or a role request this node hosts, served locally per f17) never reaches a relay. Today nothing installs the signed docs on the bus, so local delivery skips the talk rules. That is a hole.

Goal:
1. `localpolicy::install(d)`: on boot and on every `on_docs_changed`, build a `LocalPolicy` from the verified Policy doc (reuse `mmux_fleet::talk` — the same evaluation the relay uses, never a second rule engine) and a `RolePlacement` from the verified Placement doc, and install both on the bus. No Policy doc → deny every app message (fail closed), same as f20.
2. Local delivery checks run in the f20 order: role resolution (fenced → `Busy placement_frozen`), then policy (`PermissionDenied` with reason + `[talk]` hint in `data`, same shape as the relay).
3. Non-app traffic (no `app` field: plugins, hooks, agents, existing v1 topics) keeps today's behaviour exactly.
4. One line each in `apps/mod.rs` (`// f44`) to call `install` at bind and on docs change.

Prove: `cargo test -p mmuxd --test apps_localpolicy`, in-process daemon with an enrolled fleet key and signed docs:
- two apps on one node, no `[talk]` rule between them → app A's request to app B is `PermissionDenied` (reason from §13), B's handler never runs; add the rule in a new Policy version → allowed without restart; revoke → denied again.
- app-internal: role worker → role server of the same app on the same node is allowed by the app-internal rule.
- fenced role (placement committed=false) hosted locally → `Busy placement_frozen`.
- no Policy doc → app messages denied; a plain v1 `bus.publish` with no app identity still behaves exactly as before (compare against the existing `bus` tests).
- the denial carries the same `reason` and hint as the relay's for the same message (assert against `mmux_relay` fleet check on identical inputs, or a shared helper).
Break: install allow-all instead of the signed policy; the cross-app case must fail. Restore.

Also re-run: `cargo test -p mmuxd --test bus --test bus_v2 --test apps_appsock --test apps_state`, `cargo test -p mmux-fakefleet --test skeleton`.

Done: green, clippy clean; close reason lists every mod.rs line added.
