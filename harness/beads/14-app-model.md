# app-model: the Relay inspector tab, status item and toasts in mmux-model
Owns: `crates/mmux-model/src/relay.rs`, `crates/mmux-model/tests/relay.rs`
Deps: 01-interfaces

Pure view logic, no I/O. From `Intent::Relay{snapshot}` and `Intent::RelayEvent{event}` build:
- `RelayView`: header `Relay · 3 nodes · 2 bridges`; node rows (host color dot, attached/off, queued count); bridge rows (`atlas:5432 → forge:5432`, up/down, `2 open · 18 total · ↑1.2 MB ↓4.0 MB`, error line, a kill action bound to `relay kill-bridge <id>`); feed rows newest first (time `14:02:11`, `forge → atlas`, topic, `12 ms` or the error, ok/denied/failed level); rules list; config error banner; an EmptyView when nothing is configured (title `No relay rules yet`, detail with `mmux relay allow 'forge -> atlas topic:deploy.**'`).
- `StatusView.relay`: `⇄ 2 bridges · 14 msgs` (messages routed in the last 5 min), None when idle and unconfigured; `!` suffix when config_error.
- Toasts: `Denied` → warn toast `forge → atlas deploy.done blocked · <allow_hint>` (deduped: one per (from,to,what) per 60 s); `ConfigError` → error toast once per distinct message; `BridgeDown` with reason → info toast.
- Commands: `relay open` opens/focuses the singleton relay tab; `relay kill-bridge <id>` → `Effect::RelayKillBridge`; `relay config` → `Effect::RelayOpenConfig`; palette entries appear.
- Element ids for ctl: `insp.relay.bridge:<id>`, `insp.relay.kill:<id>`, `insp.relay.feed:<n>` (follow element.rs conventions; element.rs is not yours: if ids must be registered there, note the needed lines for the orchestrator).
Follow the dense, exact copy style of existing view models (see `view.rs` doc comments and docs/mocks.html wording); use host colors for node names.

Prove: `cargo test -p mmux-model --test relay` covering: view from a snapshot fixture (golden JSON in the test), feed ordering + cap, status string thresholds, toast dedupe window (drive `Tick`), kill command produces the effect, empty state. Break the toast dedupe once and show a test fails.
