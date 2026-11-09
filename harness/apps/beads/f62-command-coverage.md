# every action is a command: Swift controls, sheet/palette keys, CLI verbs dispatch typed Commands; typed runtime registry; coverage test
Owns: `crates/mmux-model/src/command.rs`, `crates/mmux-model/src/registry.rs`, `crates/mmux-model/tests/command_coverage.rs`, `crates/mmux-cli/src/commands.rs`
Deps: f52-agents-ui-cli

Why: audit (orchestrator, 2026-12-08) — of 53 Swift control groups, only 24 dispatch a `Command`. 18 have none, 8 are partial, 2 change local state only, and 1 group (whichkey.item etc.) does nothing on click. Of 17 UI/app-changing CLI rows, only 3 use Command. Gaps:
- connect sheet submit/cancel/remember; consent approve/cancel/grant toggles; toast dismiss;
- inspector tab select; agents row focus + state filter; relay feed copy; host reconnect;
- plugin reload/form submit/actions with view context; apps rm/restart-instance/logs/rollback;
- split drag; ⌘-click open; ⌘V paste; palette/picker navigation keys (hard-coded in ffi `native_field_key`, core.rs:1503–1581); About/Quit;
- notification click; sidebar.session click; ctl message/notify(ttl)/say(ttl)/send-keys <pane>/paste-image; `mmux open`; ctl apps install/consent/rm/panel/plan/…
Full tables: ask the orchestrator or re-run the audit. Entry points: router `click_element_n` (core.rs:1976–2320), `reduce` (store.rs:4046), `Intent` (store.rs:587–757), REGISTRY (command.rs:1227).

Goal (CONTRACTS §19.1, §19.2):
1. Add Command variants (or args on existing ones) for every gap. Make the router and key intercepts dispatch them: palette/picker/sheet keys become bindings in a `palette`/`picker`/`sheet` mode, defaulted to today's keys, so they're rebindable. The Swift side calls `sink.command(...)`/Intent::Commands instead of bespoke Intents where the action is user-level.
2. Registry → typed `CommandSpec` with args and a runtime layer (`register/unregister` by source) that f63/f64 will use; palette, which-key, `mmux keys --list`, SKILL.md and new `mmux commands [--json] [--source …]` read it. Which-key items run their binding on click.
3. Coverage test (`command_coverage.rs`): enumerate router prefixes + key intercepts (generate the list from code, not by hand — e.g. a `#[test]` that walks a const table the router itself uses) and fail on any without a Command. Allowlist only pure text editing, with reasons.
4. Behaviour unchanged: every existing UI test (scripts/ui-test.sh shots via the VM path), model/ffi tests, and keymap defaults stay green; no visual change.

Prove: nextest -p mmux-model -p mmux-ffi -p mmux-cli 2× --retries 0; the Swift tests; ui-test shots unchanged (VM); `mmux commands --json` lists every builtin with args. Break: delete one router→Command mapping → coverage test names the element id. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f62.
