# GH #13: no way to stop one role on one machine; label removal doesn't unplace it
Owns: `crates/mmux-fleetctl/`, `crates/mmux-fleet/`, `crates/mmux-cli/src/apps/`, `crates/mmux-cli/tests/apps_cli.rs`, `crates/mmux-cli/tests/fleet_recovery.rs`, `crates/mmuxd/src/apps/fleetdocs.rs`, `crates/mmux-model/src/skill.rs`, `.claude/skills/mmux-apps/`, `docs/apps.md`
Deps: g10-memory-anon, g11-every-zero

GitHub issue #13 (`gh issue view 13 --repo cgrunewald/mmux`). There is no way to stop one role of an app on
one machine:
1. `mmux fleet label <host> <label> --rm` removed the label, but the role's instance on that host kept running.
2. `mmux apps install <dir>` again with the same bundle sent `0 chunk(s)` and did not place again.
3. `mmux apps` has no `stop` verb; the only way was `mmux apps rm <app>` then `install`.

Read g10's and g11's close reasons first (`bd show`): g11 changed `every` placement with zero matches and says
whether placement already follows roster/label changes.

Build:
- Placement follows label changes: when labels change (fleet docs: `crates/mmux-fleetctl/src/docs.rs`, the
  controller's re-solve near :720, and `crates/mmuxd/src/apps/fleetdocs.rs`), re-solve affected apps: instances
  whose machine no longer matches `where` are stopped/removed there; `every` roles gain instances on machines that
  now match. Respect epoch/fencing for `count` roles exactly as failover does (read `placement::fence`/`commit`).
- Re-running `mmux apps install` with an unchanged bundle re-solves placement and applies differences even when no
  chunks need sending (today it short-circuits).
- `mmux apps stop <app>/<role> [--node N]` and `mmux apps start <app>/<role> [--node N]`: an operator hold
  stored in the fleet docs (so it survives restarts and failover won't restart it elsewhere for a held `every`
  instance; for a `count` role, decide whether stop without --node pauses the role entirely or lets failover move
  it, and document the choice). `mmux apps status` shows held instances as `stopped (held)`. Follow the existing
  CLI conventions in `crates/mmux-cli/src/apps/mod.rs` (verbs list, usage text, --json).
- Agents use these too: add the verbs where the CLI/skill command lists live (`crates/mmux-model/src/skill.rs`
  if apps verbs are listed there, `.claude/skills/mmux-apps/`), and document in `docs/apps.md`.

Prove: fake-fleet end-to-end tests: (a) remove a label → instance on that host stops, other hosts untouched;
add it back → instance returns; (b) `apps stop x/worker --node forge` → stopped on forge only, survives a daemon
restart / re-install, `apps start` brings it back; (c) reinstall of an unchanged bundle after a label change
re-places. Break each once on purpose. Then `cargo +1.95.0 nextest run --workspace --retries 0` for the crates you
touched plus `-p mmux-cli`, and `cargo +1.95.0 clippy --workspace --all-targets -- -D warnings`. Use toolchain 1.95.0.
