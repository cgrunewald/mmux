# model: AgentsModel — aggregate per host, badges, Agents tab view, status, seen, alert policy
Owns: `crates/mmux-model/src/agents.rs`, `crates/mmux-model/tests/agents.rs`
Deps: a01-interfaces

Contract: §6 (every fn), §7 (all 7 rules), §8 (ids/labels), §3 versioning (legacy rows).

Goal: pure model logic, app clock only (`now` args / store `Intent::Tick`).
1. Rows keyed `<host>/<pane>`; `since_ms = now − age_ms` on list/event; host gone drops its rows; legacy hosts mark rows `legacy`.
2. Badges: per session and per pane (`◆1 ●2 ✓1`, top = blocked > working > done(unseen) > idle); `status()` = `◆ 1 needs you · ● 3 working` (None when no agents); `dock_badge()` per `dock_badge` mode.
3. View: header `Agents · 5 on 3 machines`; rows `state glyph · label · session · machine · branch/cwd · time in state (12s, 4m, 2h)`, sorted blocked, done(unseen), working, idle, then age; filters; empty view (`No agents yet` + hint `run claude in any pane`); legacy banner per host.
4. Seen: `focused(pane, key_window)` marks seen; seen done renders idle.
5. Alerts: §7 rules 1–4 → `Effect::AgentAlert`; `Effect::DockBadge` on change; `AgentAlertClicked` → focus effects (reuse the store's focus path).
6. Derive `PaneInfo.agent` and `PaneInfo.status` (Running/Waiting/Done) from rows so `focus agent next` and sidebar Waiting work live (store wiring by a01 calls `derive_pane_info`).

Prove: `cargo test -p mmux-model --test agents` driving `Intent::Tick`: alert on working→blocked; no alert when focused + key window; second blocked within 30 s on the same pane suppressed; 5 panes block in 10 s → 3 alerts + 1 summary; Screen-sourced blocked alerts only after 5 s held; done unseen then focus → idle glyph and dock badge drops; legacy host banner; view golden JSON; `rows()` order. Break: ignore `per_pane_ms`; the rate-limit test must fail. Restore.

Done: green, clippy clean; close reason lists the golden file and any element id changes.
