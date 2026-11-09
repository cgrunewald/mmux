# client interfaces: model, ffi, Swift and TS SDK stubs for apps, web panels and consent
Owns: `crates/mmux-model/src/apps.rs`, `crates/mmux-model/src/lib.rs`, `crates/mmux-model/src/store.rs`, `crates/mmux-model/src/view.rs`, `crates/mmux-model/src/element.rs`, `crates/mmux-model/src/command.rs`, `crates/mmux-ffi/src/apps.rs`, `crates/mmux-ffi/src/webpanel.rs`, `crates/mmux-ffi/src/lib.rs`, `crates/mmux-ffi/src/core.rs`, `crates/mmux-ffi/src/capi.rs`, `crates/mmux-ffi/src/ctl.rs`, `crates/mmux-ffi/src/fixture.rs`, `crates/mmux-ffi/fixtures/apps.json`, `app/Sources/MmuxUI/AppsView.swift`, `app/Sources/MmuxUI/WebPanel.swift`, `app/Sources/MmuxUI/ConsentSheet.swift`, `app/Sources/MmuxUI/AppContrib.swift`, `app/Sources/MmuxUI/Model.swift`, `app/Sources/MmuxUI/InspectorBodies.swift`, `app/Sources/MmuxUI/CoreAdapter.swift`, `app/Sources/MmuxUI/RootView.swift`, `app/Sources/mmux/CoreBridge.swift`, `app/Resources/mmux-app-bridge.js`, `scripts/ui-test.sh`, `sdk/app-ts/`, `sdk/link-ts/`
Deps: f01-interfaces

Contract: CONTRACTS §12 (all), §7.4 (SDK names), §5.4 (link-sdk ops).

Goal: the client side compiles with every app seam present, old fixtures and the full ui-test suite unchanged.
1. **mmux-model**: `apps.rs` with §12.1 types, `AppsModel` methods returning empty (`apply_status`, `apply_instance`, `view`, `status_items`, `commands`, `pane_badge`); store: `AppState.apps`, the §12.1 Intents/Effects, `InspectorContentView::{Apps, AppPanel}`, tab kinds `apps` / `app-panel`, `StatusView.apps` (all `#[serde(default)]`); commands `apps open|restart|rollback|logs` registered; element.rs emits §12.3 ids from view fields.
2. **mmux-ffi**: `apps.rs` stubs `on_connect`, `on_event`, `ctl_apps(..) -> Value`, `load_fixture`, `handle_effect`; `webpanel.rs` `PanelBridge::call(panel, json) -> json` stub answering `{code:"internal"}`; `Out::AppConsent`, `Out::AppPanelReply`, `Out::AppNotify` + C callback kinds `app_consent`, `app_panel_reply`, `app_notify`; ctl verbs `apps` (`--json`), `apps consent approve|cancel`; fixture `apps: Option<Value>` passthrough; `fixtures/apps.json` = `{"base": "three-hosts.json", "apps": [...]}` with two apps (beads-fleet: server on atlas, workers on forge+mac; fleet-health: every machine, one `failed`), schema documented at the top of `apps.rs`.
3. **Swift**: `AppsView.swift`, `WebPanel.swift` (empty `NSView`), `ConsentSheet.swift`, `AppContrib.swift` placeholders; Model.swift decodes the new optional fields (old JSON still decodes); InspectorBodies `.apps` / `.appPanel` cases; CoreBridge/CoreAdapter route the 3 callback kinds; `mmux-app-bridge.js` defines `window.mmux.app` with every §12.2 member rejecting `{code:"internal"}`.
4. `scripts/ui-test.sh`: the §12.4 states (steps, `fix_for` → `apps.json`), listed in `APPS=` and included in ALL. They fail until f35–f37 land; that is expected.
5. **sdk/app-ts** (`@mmux/app-sdk`, MIT, no runtime deps, ESM, `tsc` → `dist/index.js` committed, like `sdk/ts`): §7.4 names typed, bodies throw `not implemented` except a real `Client` (unix socket, Content-Length JSON-RPC; port `sdk/ts/src` framing). **sdk/link-ts** (`@mmux/link-sdk`): `driver({dial})` types + §5.4 op types.

Prove:
- `cargo build --workspace --all-targets`; `cargo clippy -p mmux-model -p mmux-ffi --all-targets -- -D warnings`; `cargo test -p mmux-model`, `cargo test -p mmux-ffi`: no new failures (record counts).
- `cargo test -p mmux-ffi apps_fixture` (new unit test in `apps.rs`): `apps.json` parses; an old fixture without `apps` still loads.
- `scripts/build-app.sh` builds (host build only; do not launch).
- `cd sdk/app-ts && npm run build && npm test` (one test: Client round trip against a node fake server over a temp unix socket); same for `sdk/link-ts`.
- `scripts/vm-run.sh 'ONLY="default palette agents-view relay" scripts/ui-test.sh'`: still PASS (old states unchanged).
- Break: make `InspectorContentView::Apps` serialize under a different tag; the model's view round-trip test must fail. Restore.

Done: green; every stub `// stub: fNN`; close reason lists every shared-file line added.
