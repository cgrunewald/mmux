# sdk rust: mmux-app-sdk for services — roles, requests with keys and retries, serve, keepAlive, KV, queue, panes, agents
Owns: `crates/mmux-app-sdk/`
Deps: f16-appsock, f19-state-glue

Contract: CONTRACTS §7.2 (socket methods + JSON-RPC error mapping from f16's close reason), §7.4 (all), §6.4, §8.

Goal: the Rust SDK, synchronous (std threads, no tokio), MIT.
1. `App::from_env()`, `request` with §7.4 retry rules (same key every attempt; `RelayDown`/`Timeout`/`Busy` retried with backoff 200 ms → 5 s until the deadline; other errors returned at once), `signal`, `serve`/`on` handlers (thread pool ≤ 8, panics → error reply, never crash the service), `keep_alive` (thread; stops on drop or `stop()`; reports `lease_lost` via a callback), `kv()`/`fleet_kv()`/`queue(name)` typed wrappers, `panes_spawn`, `agents_wait_done`, `secrets_get`, `streams` (open/accept returning `UnixStream`), `config::<T: DeserializeOwned>()`, `new_key()`, `run()` (blocks; SIGTERM → graceful stop within 5 s), `log`.
2. Reconnect: the app socket closing (daemon restart) → reconnect with backoff, re-`serve`; in-flight requests fail with `RelayDown` and are retried by the retry loop.
3. Errors: `AppError{code, reason, message}` mirroring §13.
4. Example `examples/worker.rs` mirroring the design's worker loop.

Prove: `cargo test -p mmux-app-sdk` (unit tests with a fake app socket server in-process: retries reuse the key; non-retryable errors returned at once; handler panic → error reply; keepAlive heartbeats at the interval and stops; reconnect after the fake server restarts re-registers serve patterns); `cargo test -p mmuxd --test apps_appsock` still green using the SDK; `cargo run -p mmux-app-sdk --example worker` compiles (`cargo build --examples`). Break: mint a new key per retry; the "retries reuse the key" test must fail. Restore.

Done: green, clippy clean, `cargo doc -p mmux-app-sdk` builds without warnings.
