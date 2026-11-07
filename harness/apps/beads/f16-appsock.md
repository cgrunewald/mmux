# appsock: the host API for services — identity, grants, requests with keys, serve/on, panes, agents
Owns: `crates/mmuxd/src/apps/appsock.rs`, `crates/mmuxd/tests/apps_appsock.rs`
Deps: f01b-daemon-interfaces

Contract: CONTRACTS §7.1, §7.2 (all), §6.1–§6.4 (what the daemon stamps), §0 planner 2; framing = `mmux_plugin_sdk::framing` (tokio feature); permission style = `crates/mmux-plugin-host/src/policy.rs` `access_for`.

Goal: the full app socket replacing f01b's minimal one, same `AppSocket::bind` API.
1. Bind per instance at `MMUX_APP_SOCKET` (dir `0700`, socket `0600`, stale socket removed, peer uid = daemon uid else refuse); ≤ 4 conns; JSON-RPC 2.0 batch-free; unknown method → `-32601`; RPC errors map `RpcError{code, message, data.reason}` → JSON-RPC `error{code: -32000, message, data:{code, reason}}` (document the mapping at the top of the file; SDKs depend on it).
2. Every §7.2 method this bead owns (`app.hello`, `bus.*`, `health.ok`, `pane.*`, `agents.*`, `log`); `kv.*`/`queue.*`/`secret.get`/`stream.*` dispatch to `apps::state` / `apps::secrets` / `apps::streams` (stubs until f19/f26/f24).
3. Outbound: `Bus::publish_app(AppOrigin{app, role, node}, params)` so the bus stamps `app`, `from`, `key`, `pv`, signature (signer from f18 when present). `bus.serve`/`bus.on` patterns ⊆ the role's manifest `serve`/`on` else `InvalidParams`; inbound requests → notification `bus.request{id, msg}` and the reply via `bus.respond` within the msg ttl (late → dropped, `Timeout` already returned); ≤ 256 in flight (`Busy`).
4. Grants per §7.2.4 from `Consent` for this node (signed Policy doc via `apps::fleetdocs`; until f18 the stub store); checked per call; revocation applies to the next call. `pane.spawn` spawns detached panes tagged with the app (`PaneSpawnParams` env `MMUX_APP=<app>`), `agents.wait` uses the agent registry (`Daemon.agents`) with a timeout.
5. Rate limit 200 req/s per instance (token bucket from `server.rs`), message ≤ `MAX_BUS_DATA`.

Prove: `cargo test -p mmuxd --test apps_appsock` (in-process daemon, the Rust SDK client from f01 as caller): `app.hello` returns identity + config; serve a pattern not in the manifest → `InvalidParams`; request to self-role round-trips; a request carrying a `key` reaches the sink with `msg.key` and `msg.app` set and `from` = node, and a client-supplied `app` in params is ignored; `pane.spawn` without the grant → `PermissionDenied` reason `grant_missing`, with it → a pane whose env has `MMUX_APP`; revoke (push a new Policy doc) → the next call denied without restart; 300 req/s → some `Busy`; 257 in-flight inbound → `Busy`; respond after ttl → dropped; a second uid can't connect (skip on CI without a second uid; test the uid check function directly); 5th connection refused. Break: take `app` from the request params when present; the "client-supplied app ignored" case must fail. Restore.

Done: green, clippy clean; close reason lists the JSON-RPC error mapping.
