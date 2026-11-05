# ffi: per-host agent feed into the model, legacy daemons, alerts out, ctl agents, fixture
Owns: `crates/mmux-ffi/src/agents.rs`, `crates/mmux-ffi/tests/agents.rs`, `crates/mmux-ffi/fixtures/agents.json`, `crates/mmux-ffi/src/fixture.rs`
Deps: a02-skeleton, a05-table, a07-config, a08-model

Contract: §3 versioning table, §6 FFI paragraph + fixture schema, §7 (effects), §8 (`ctl agents`).

Goal: the app sees every machine's agents.
1. On connect/reconnect: caps → Full: `agent.configure{table from config.toml}` then `agent.list` → `Intent::AgentsList`; subscribe `agent.state` → `Intent::AgentEvent`. Legacy (labels only): `pane.label.list` + `pane.agent_status`/`pane.program` events through `agents_match` → synthesized list/events with `Support::Legacy`. Neither: program names only. Config reload re-sends `agent.configure` to every Full host.
2. Effects: `AgentAlert` → `Out::AgentAlert(json)` + ctl event `{"type":"agent_alert",…}`; `DockBadge` → `Out::DockBadge`; `AgentConfigure{host}`.
3. `ctl agents [--json]`: `{agents: rows, badge, status, alerts: last 20}`.
4. Fixture mode: `fixtures/agents.json` = three-hosts base + agents on ≥ 6 panes over 3 machines (blocked w/ detail, working, done unseen, idle, one heuristic, one legacy host) + a script flipping one pane to blocked at 800 ms (for `agents-alert`).

Prove: `cargo test -p mmux-ffi --test agents`: core with two in-process daemons (one Full, one forced legacy by a test daemon without the `agents` cap): a fake `claude --osc` on each shows up in `ctl agents` with the right `legacy` flag; a state change reaches the store and produces one `agent_alert` event; config reload sends `agent.configure` (observed on the daemon); host disconnect drops its rows; the fixture loads to the expected view JSON (golden). Break: skip `agent.configure` on reconnect; the reconnect test must fail. Restore.

Done: green, clippy clean; fixture schema documented in the fixture.rs header comment.
