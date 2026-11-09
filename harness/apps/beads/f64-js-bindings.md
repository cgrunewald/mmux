# JS key bindings on Boa: `js "<snippet>"` / `js-file`, warm context with the mmux SDK surface (commands, machine(n), agents, panes, apps), budget + cancel; `mmux js` headless
Owns: `crates/mmux-js/**`, `crates/mmux-model/tests/js_bindings.rs`, `crates/mmux-cli/src/js.rs`, `docs/js.md`
Deps: f63-app-commands

Why: CONTRACTS §19.5 — user wants nvim-like scripting: key bindings that run JS using the SDK. Runtime: Boa (user decision 2026-12-08), already linked via mmux-herdr (Cargo.toml:11, api/herdr_mod.rs shows the host-function pattern).

Goal:
1. New crate `mmux-js` (reuse herdr's Boa version/features; no new JS engine): a context host with async job queue + Promise support; host bindings for `mmux.commands.run/list`, `mmux.machine(n)` / `mmux.machines(sel)` → `request/signal/agents.*/panes.*/apps.*` (§18; identity = user, same authority as the `mmux` CLI), `mmux.notify`, `mmux.state()` (read-only snapshot), `mmux.prompt(title)` (palette input → Promise), `console.log` → log at debug without args above trace.
2. Keymap: `js "<snippet>"`, `js-file <path>` (config-dir-relative, no `..`), `[[keys.command]] type = "js"`; one warm context per UI process in mmux-core, rebuilt on config reload; `[js] budget_ms` (default 2000) CPU budget via Boa's runtime limits/interrupt; Esc cancels a running snippet; errors → toast + log.
3. `mmux js "<snippet>"` / `mmux js -f file` (CLI, headless, Linux too) with the same surface minus UI-only bits (`state/prompt` → clear error).
4. docs/js.md: API reference + 6 examples (list PRs via gh-prs and pick one in the palette; split + start a Claude session tagged with the branch; cycle agent sessions needing you; tag the focused session; run `bd ready` on forge via an app; layout macro).
5. Size: re-measure `scripts/dist.sh` both musl targets; x86_64 must stay ≤ 30 MB (budget from dist.sh). If over, report numbers + options — don't change the budget.

Prove: model/ffi tests drive a key → snippet → commands run (state assertions), SDK calls against a fake fleet (agents list on another node via §18), Promise/await, budget kill (infinite loop stopped within budget + 200 ms, UI stays responsive), Esc cancel, js-file path escape refused, reload rebuilds context, no snippet text in logs at debug; `mmux js` headless test; nextest 2× --retries 0, clippy, dist.sh size. Break: remove the budget interrupt → the infinite-loop test fails (with a test-level timeout so it can't hang CI). CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f64.
