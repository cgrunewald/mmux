# model apps (D2/D3 model): AppsModel, the Apps inspector view, contributions (status items, palette, badges, notifications)
Owns: `crates/mmux-model/src/apps.rs`, `crates/mmux-model/tests/apps.rs`
Deps: f01c-client-interfaces

Contract: CONTRACTS §12.1, §12.3, §7.3.6; pattern = `crates/mmux-model/src/agents.rs` (rows, views, effects, element ids) and `crates/mmux-model/src/relay.rs`.

Goal: pure model behaviour for the Apps view and every `[ui]` contribution.
1. `apply_status(FleetStatus, now)`, `apply_instance(node, InstanceStatus, now)` (newer `since_ms` wins; unknown app → row created with `needs_consent=false`), `host_gone(node)` (instances → `unknown`), `apply_status_text(app, text)` (≤ 64 chars, single line).
2. `view(&AppState, filter) -> AppsView` (rows sorted by name; app health `running|degraded|failed|consent`; instance rows with age text `2h`, restarts, version tree8, `old_daemon` banner per node), `logs_view(key, AppLogsResult)`.
3. Contributions: `status_items() -> Vec<StatusItem{id: "status.app:<app>", text, tooltip}>` (from `[ui] status` replies, polled by ffi every `every_ms` ≥ 5 s); `commands()` palette entries `<app>: <title>` → `Effect::AppAction{action:"command", target: topic}`; `pane_badge(pane) -> Option<AppBadge>` from `[ui] badges` signals (`{pane, text, tone}`, ≤ 16 chars, expires after 10 min without refresh); notifications from `[ui] notifications` topics → `Effect::AppNotify` (≤ 3 per app per minute, rest coalesced, like agents alerts).
4. Consent: `Intent::AppConsent{plan}` → `AppsModel.pending_consent` → view shows the sheet model (per node rows of roles/grants/talk/drivers/secrets, `added` marked); `AppConsentAnswer` → `Effect::AppAction{action:"consent", …}`.
5. Element ids per §12.3 from the view fields.

Prove: `cargo test -p mmux-model --test apps` (≥ 20 cases): status then instance updates fold correctly; host gone → `unknown` + app `degraded`; failed instance → app `failed`; status text truncation; palette command list from two apps; badge expiry with the store clock; notification burst coalescing; consent sheet model marks added grants; element ids present for every row/action; JSON view snapshot for the fixture data. Break: let an older `since_ms` overwrite a newer instance state; the out-of-order case must fail. Restore.

Done: green, clippy clean.
