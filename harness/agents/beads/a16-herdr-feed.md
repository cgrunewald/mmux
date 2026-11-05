# herdr feed: herdr's agent API reads AgentsModel (single source)
Owns: `crates/mmux-ffi/src/herdr.rs`, `crates/mmux-ffi/tests/herdr_agents.rs`
Deps: a09-ffi

Contract: §6 `AgentsModel::rows()` is the only agent source; harness/herdr/CONTRACTS.md "The herdr module" shapes (herdr.d.ts via INVENTORY §2.1).

Goal: replace the label-derived agent logic in `herdr.rs` (`is_agent = info.agent || labels…state`, `status_word`, the `agents` array, `terminals[].status/agent/report/status_at`, `focused.agent`, space/tab status) with reads of `AgentsModel::rows()`: status words `working|blocked|done|idle`, `since` from `since_ms` (wall clock), `app`/`program` from the row, address from labels as today. Labels stay the source for `labels`/`name` only. Snapshot `generation` bumps on agent changes.
Note: another worker is fixing "herdr layouts show 0 agents" in a different worktree. Before starting, `git log origin/main -- crates/mmux-ffi/src/herdr.rs`; if that fix has landed, ask the orchestrator to merge it into `agents` first and build on it; do not re-implement its internals.

Prove: `cargo test -p mmux-ffi --test herdr_agents`: a store with rows from two machines (no labels at all) → `DataSnapshot.agents` has both with herdr shapes; a row going blocked flips the space status to `blocked` and bumps `generation`; a pane with only an OSC label but no row is NOT an agent (single source); `cargo test -p mmux-herdr --test pixel_hq` still passes. Break: keep the old `labels.state` fallback; the single-source test must fail. Restore.

Done: green; close reason states how it relates to the concurrent herdr fix.
