# GH #6 follow-up: --replace-key through the running app, relay picks up the new key, docs
Owns: `crates/mmux-ffi/src/apps.rs`, `crates/mmux-ffi/tests/fleet_replace_key.rs`, `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/src/fleet.rs`, `crates/mmux-relay/tests/fleet_replace_key.rs`, `.claude/skills/mmux-network/references/fleet-relay.md`, `.claude/skills/mmux-network/SKILL.md`, `README.md`
Deps: g02-fleet-recovery

Bead g02 (commit 02d1e55e, `bd show <g02 id>` close reason + notes) added `fleet.replace_key`,
`Controller::enroll_replacing_key` and `mmux fleet enroll <host> --replace-key`. Two gaps remain:

1. `crates/mmux-ffi/src/apps.rs` `apps.fleet.enroll`: when `replace_key` is truthy (the CLI in app mode
   already sends `replace_key: true` after its tty/--yes confirmation; verify that in
   crates/mmux-cli/src/fleet.rs), call `ctl.enroll_replacing_key(&h)` instead of `ctl.enroll(&h)`.
   Today the app path does a plain enroll and gets fleet_mismatch again.
2. The running app's relay (`mmux-relay` `Router::set_fleet` / `FleetState::merged`) keeps docs signed by
   the old key and rejects docs for the new key ("docs signed for another fleet") until the app
   restarts. Add a way to drop the held docs when the controller replaced its own key (e.g.
   `Router::reset_fleet`, called by the ffi after `enroll_replacing_key` succeeds). It must not let an
   arbitrary new fleet key replace held docs outside that explicit controller path (no weakening of
   `merged`'s checks).
3. Docs: place the two doc texts from g02's close reason: the `--replace-key` text in
   `.claude/skills/mmux-network/references/fleet-relay.md` (and a one-line pointer in its SKILL.md
   where fleet_mismatch/enroll is mentioned), and the uninstall note (three state dirs incl.
   `~/.local/state/mmux`) in README.md (find or add a short "Uninstall" section near install).

Prove: `crates/mmux-ffi/tests/fleet_replace_key.rs` (app-mode enroll with replace_key on fake daemons
recovers from fleet_mismatch; without it, still fleet_mismatch) and
`crates/mmux-relay/tests/fleet_replace_key.rs` (after reset, the new fleet's docs are accepted; without
reset a different-key doc is still rejected), plus `cargo test -p mmux-relay -p mmux-ffi`. Break the
code once and show a test fails.
