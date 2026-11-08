# apps run and register commands: ui.commands.run (grant ui.commands, §18), manifest [[commands]] in palette/which-key/keymap, plugin contributes.commands wired
Owns: `crates/mmux-ffi/src/app_commands.rs`, `crates/mmux-fleet/src/commands.rs`, `crates/mmux-fakefleet/tests/app_commands.rs`, `crates/mmux-app-sdk/src/commands.rs`, `sdk/app-ts/src/commands.ts`
Deps: f62-command-coverage

Why: CONTRACTS §19.3/§19.4. Today apps cannot run commands; app `[ui] commands` (fleet types.rs:732, model apps.rs:793–815 `AppsModel::commands/run_command`) and plugin `[[contributes.commands]]` are declared but never reach the palette or keymap.

Goal:
1. `ui.commands.run {commands, context?}` on the UI node (mmux-core via the app relay), grant `ui.commands` (powerful in the consent sheet, optional allowlist by command name), target-side check, §18 remote (`machine("mac").commands.run`), forbidden list per §19.3. Rust SDK `app.commands()`, TS `app.commands` + `machine(n).commands`; panel bridge `mmux.app.commands.run` (same grant). Re-vendor beads-fleet/fleet-health/gh-prs SDK copies if dist changes (README sha256).
2. Manifest `[[commands]]` (+ `[ui] commands` alias) → f62's runtime registry as `<app>.<name>` with typed args; running one = bus request to role/topic; appear/disappear with install/rm/upgrade/consent; palette + which-key + `mmux commands` + keymap bindable (a binding to a not-installed app command shows "not installed", doesn't error the config). Consent sheet lists declared commands.
3. Plugin `[[contributes.commands]]` fetched from the plugin host and registered as `<plugin>.<id>` (same path).
4. Use gh-prs (f61) in a test: `[[commands]] refresh` → `gh-prs.refresh` bound to a key refreshes via the fake gh.

Prove: fakefleet test — app runs `split right; focus left` on the mac node with the grant, refused without (`denied`), allowlist enforced, forbidden commands refused even with the grant, remote from a devbox works via §18; app command registered, listed, bound, run, removed on `apps rm`; plugin command listed and run. nextest 2× --retries 0, TS tests, clippy. Break: skip the target-side grant check → the denied test fails. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f63.
