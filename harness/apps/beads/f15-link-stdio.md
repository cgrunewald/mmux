# link stdio (N1): custom link drivers as sha-pinned programs speaking newline JSON on stdio; example drivers
Owns: `crates/mmux-link/src/stdio.rs`, `crates/mmux-link/src/bin/mmux-link-pipe.rs`, `crates/mmux-link/tests/stdio.rs`, `plugins/examples/link-tcp/`
Deps: f01-interfaces

Contract: CONTRACTS §5.4 (all), §5.1; the design's "Custom link driver" trace and its `corp-proxy.mjs` sketch.

Goal: `StdioDriver: LinkDriver` (+ `LinkListener` when the driver has cap `listen`).
1. Spawn (port containment from `mmux_plugin_host::process::spawn`), sha256 pin check of `exec[0]`'s resolved file before each start (`driver_sha`), `hello`/`ready` within 5 s, conn ids, `dial` → `open`|`closed` within the timeout, frames b64 both ways, `close`/`closed`, `log` → `tracing::debug!` (never frames), limits per §5.4.1, crash → all conns closed + restart with backoff (1 s → 60 s) and `LinkState`-style status (`StdioDriver::status()`).
2. `mmux-link-pipe` (Rust test driver bin): dials `tcp://host:port` and pipes ws-free length-prefixed frames, or with `--via-connect <proxy>` tunnels through CONNECT; listen mode on `tcp://127.0.0.1:0` (prints the port in `ready`). Flags to misbehave for tests: `--garble-every N`, `--exit-after N`, `--no-ready`, `--oversize`.
3. `plugins/examples/link-tcp/` (node ≥ 22, **no npm deps**): `driver.mjs` implementing the same tcp framing with `node:net` (+ optional CONNECT via `HTTPS_PROXY`), README with the `[[driver]]` / fabric snippet and how to compute its sha256, MIT header.

Prove: `cargo test -p mmux-link --test stdio`: Rust pipe driver dial + listen pair round-trips frames; through `testproxy` CONNECT; `--exit-after 3` → conns closed, driver restarted, a new dial works; `--garble-every 5` → the session layer (f13 may still be a stub: test at `LinkConn` level that bad b64 closes that conn only); `--no-ready` → spawn error in 5 s; sha mismatch → `driver_sha` and the program never runs (marker file absent); `--oversize` line → conn closed, driver stays up; the node example passes the same round-trip test when `node` is on PATH (skip with a printed reason otherwise). Break: skip the sha check; the "never runs" case must fail. Restore.

Done: green, clippy clean; close reason includes the example's sha256.
