# fleetdocs (N4 daemon): machine identity, enrollment with fleet-key pinning, verified doc store, signer and verifier for the bus
Owns: `crates/mmuxd/src/apps/fleetdocs.rs`, `crates/mmuxd/tests/apps_fleetdocs.rs`
Deps: f01b-daemon-interfaces, f04-signed

Contract: CONTRACTS §9.1, §9.2, §6.3, §13 `fleet_mismatch`.

Goal: the daemon's trust anchor.
1. `FleetDocs::open(state_dir)`: `MachineKey` at `<state_dir>/fleet/machine.key` (created at `fleet.enroll`, not at boot), `DocStore` at `<state_dir>/fleet/`, pinned fleet key.
2. Methods: `fleet.identity` (no key yet → `sign_pub` empty, `enrolled:false`), `fleet.enroll{node, fleet_pub}` (pin on first call; same key again → idempotent; different → `PermissionDenied` `fleet_mismatch`; sets the bus node name), `fleet.push{docs}` (verify each with `DocStore::accept`; per-doc accepted/rejected with reason; any accepted → `Apps::on_docs_changed()` + topic `fleet.docs`), `fleet.docs`, `fleet.get{kind}`; also served as request topics `mmux.fleet.push|docs|get` for the control node (roster `control`) only.
3. Implements `MsgSigner` (machine key, after enrollment) and `MsgVerifier` (roster from the store; reasons per f04) and installs them on the bus at enrollment / boot.
4. Who may call `fleet.enroll` / `fleet.push` directly: local unix-socket clients that are not processes of a pane (`peer::Others::App` rule, `crates/mmuxd/src/peer.rs`) and QUIC/link connections from the attached relay; plugins and pane processes → `PermissionDenied`.

Prove: `cargo test -p mmuxd --test apps_fleetdocs`: enroll creates a `0600` key and pins; re-enroll same key idempotent; another fleet key → `fleet_mismatch`; push roster v1, policy v1, placement v1 → accepted, `fleet.docs` lists them, `app.status` reconcile triggered (observe via a counter); push v1 again → accepted unchanged; push v0 → rejected `Stale`; a doc signed by another key → rejected `bad_signature`; restart the daemon (new `Daemon` on the same state dir) → docs and pin survive; outbound bus messages are signed after enrollment (inspect `bus.outbound` sig) and unsigned before; `fleet.push` from a pane process (spawn `mmux`-style client inside a pane, as `crates/mmuxd/tests/report_caller.rs` does) → `PermissionDenied`. Break: skip the version check in `accept` use (call a raw write); the v0 case must fail. Restore.

Done: green, clippy clean.
