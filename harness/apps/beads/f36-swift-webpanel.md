# swift web panel (D1): sandboxed WKWebView panels, no network, a JS bridge limited to the panel's own app
Owns: `app/Sources/MmuxUI/WebPanel.swift`, `app/Resources/mmux-app-bridge.js`, `app/Tests/approved/apps-panel.png`, `app/Tests/approved/dracula-apps-panel.png`, `scripts/webpanel-sandbox-test.sh`
Deps: f34-ffi-apps

Contract: CONTRACTS §12.2 (all), §12.3 `apppanel:<app>/<panel>`; existing WKWebView use in `app/Sources/MmuxUI/InspectorView.swift` (scheme handler, offscreen snapshot for shots). Load `diptych-design`.

Goal: the panel host and the bridge.
1. `WebPanel` (an inspector tab for `app:<app>/<panel>`): `WKWebViewConfiguration` with `websiteDataStore = .nonPersistent()`, `mmux-app` `WKURLSchemeHandler` serving `mmux_app_panel_file(app, path)` with the §12.2 CSP header and correct MIME types, a compiled `WKContentRuleList` blocking every URL except `mmux-app://<app>/`, `WKNavigationDelegate` cancelling other origins and `target=_blank`, no file URL access, JavaScript allowed, `WKUserScript` injecting `mmux-app-bridge.js` at document start (main frame only) with `name`/`panel`/`theme` filled in.
2. `mmux-app-bridge.js`: the §12.2 API over `webkit.messageHandlers.mmuxApp`, promise bookkeeping, timeouts (default 30 s), `subscribe` callbacks, `mmux:theme` event on theme change; frozen object (`Object.freeze`), not writable by the page.
3. Script message handler → `PanelBridge::call` via core; replies/events → `evaluateJavaScript("__mmuxAppReply…")` on the main thread; panel closed → pending promises rejected `internal`.
4. Shots: offscreen snapshot like InspectorView's page shots.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="apps-panel dracula-apps-panel" scripts/ui-test.sh'` (fixture board renders rows from fixture replies via the bridge; look, then approve); `scripts/webpanel-sandbox-test.sh` (run via vm-run; loads a fixture panel whose JS tries `fetch('https://example.com')`, `new WebSocket(...)`, `<img src=http://…>`, `location = 'https://…'`, `window.open`, an iframe to another origin and `mmux.app.request` for another app's role; it writes results into the page title; the script asserts every network attempt failed and the cross-app call was denied, and that the ffi log shows no outbound request). Break: drop the content rule list; the sandbox test's `<img>`/`fetch` assertion must fail (CSP alone may block `fetch`; assert on `img` to an `http://127.0.0.1:<port>` server run by the test script that counts hits). Restore.

Done: PNGs approved after looking; sandbox test output in the close reason.
