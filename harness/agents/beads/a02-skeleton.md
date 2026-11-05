# skeleton: one claude-like pane becomes an agent on agent.list and agent.state, end to end in mmuxd
Owns: `crates/mmuxd/src/agents/mod.rs`, `crates/mmuxd/tests/agents_skeleton.rs`, `crates/mmuxd/tests/fixtures/agents/fake-agent.py`
Deps: a01-interfaces

Contract: §3 (wire, errors, report semantics), §4 (precedence: glue only), §1 stand-ins.

Goal: the registry glue, thin but real, so every later daemon bead plugs into a running path.
1. `Agents` registry per pane: `Entry{app, label, state, source, at, seq, pid, cwd, detail}`; `agent.list` (live panes only, address order, `age_ms` = now − at), `agent.report` (resolve pane by id or `t<n>`, rate limit REPORT_RATE → `Busy`, creates the agent), `agent.configure` (validate limits → `InvalidParams`; merge via `agents_match::merge`, keep in memory).
2. Feeds `engine` with Osc (from labels' `agents_on_osc`), Report, Input (`pane.write` from a client), Process (every `scan_ms`: `procscan::foreground(pid)` → `agents_match::match_app`), Screen (from pane notes) and calls `engine.tick` from `agents_tick`.
3. Every engine `Change` → `agent.state` event (`AgentStateEvent{agent, prev, gone}`) on the daemon event stream + `bus::publish_state`. Pane exit/close → `gone`.
4. `fake-agent.py` (python3, `#!/usr/bin/env -S python3 -I`): `--osc`, `--hook-cmd <cmd>`, `--script "work:2,ask,work:1,done"`: prints spinner lines while working, prints `Do you want to proceed? (y/n)` and reads a line when asking, prints `? for shortcuts` when done/idle. Copied into a temp bin dir as `claude`/`codex` by tests.

Prove: `cargo test -p mmuxd --test agents_skeleton` with an in-process daemon (`tests/common`): spawn a pane running fake `claude --osc --script work:1,ask`; `agent.list` shows `app=claude state=working source=osc` then `blocked`; a subscribed client receives the two `agent.state` events in order with increasing `seq`; `agent.report{address:"t1", state:"done"}` from a second connection updates it; bad address → `NotFound`; 25 reports in 1 s → at least one `Busy`; killing the pane emits `gone:true`. a03 may replace the stub engine while you work: Process presence then waits `appear_ms`, so wait on conditions (≤ 3 s), never fixed sleeps. Break: drop the `seq` bump on emit; the ordering assertion must fail. Restore.

Done: test green, clippy clean for mmuxd, close reason lists the exact event order observed.
