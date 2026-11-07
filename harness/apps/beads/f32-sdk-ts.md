# sdk ts: @mmux/app-sdk (the design's worker code runs as written) and @mmux/link-sdk (custom drivers)
Owns: `sdk/app-ts/`, `sdk/link-ts/`
Deps: f01c-client-interfaces, f15-link-stdio, f16-appsock, f19-state-glue

Contract: CONTRACTS §7.2, §7.4 (all), §5.4 (link ops), f16's JSON-RPC error mapping, f31's retry rules (same semantics).

Goal: zero-runtime-dependency ESM packages (node ≥ 22), TypeScript sources, `dist/` committed (like `sdk/ts`).
1. `@mmux/app-sdk`: `App` with every §7.4 member; `app.loop(fn)` (runs fn forever, errors logged + 1 s pause, SIGTERM → finish the current iteration ≤ 5 s then exit 0); durations `"30s"`; `keepAlive` returns `{stop()}`; reconnect like f31; `dist/index.js` is **one self-contained file** (apps vendor it as `vendor/mmux-app-sdk.mjs`); `.d.ts` types.
2. `@mmux/link-sdk`: `driver({dial(target, conn), listen?(url, accept)})` speaking §5.4 on stdio; `conn.open()`, `conn.frame(Uint8Array)`, `conn.closed(reason)`; returned `{send(bytes), close()}`; logs go to stderr / `log` op.
3. The design's worker snippet (`harness/apps/design.html`, "The worker's code is the same in both") compiles under `tsc --strict` against the package (test file `test/design-worker.ts`, type-check only).

Prove: `cd sdk/app-ts && npm run build && npm test` (`node --test`: against a node fake app socket server: request retries reuse the key; non-retryable errors surface; serve handler errors become error replies; keepAlive interval + stop; reconnect re-serves; `loop` + SIGTERM exits 0 within 5 s); `npm run typecheck` includes `design-worker.ts`; `cd sdk/link-ts && npm run build && npm test` (`node --test` spawns `test/fixtures/tcp-driver.mjs` built on the package and plays the bus side of §5.4 from JS: hello/ready, dial → open, frames both ways to a local `node:net` echo server, close/closed, bad line → conn closed). Break: generate a fresh key per retry; the key-reuse test must fail. Restore.

Done: green; `dist/` rebuilt and committed by the orchestrator; no npm runtime deps (`npm ls --prod` empty).
