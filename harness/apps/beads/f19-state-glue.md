# state glue (C1/C2 daemon): KV and queue on the hosting role, over the app socket and mmux.kv / mmux.queue requests
Owns: `crates/mmuxd/src/apps/state.rs`, `crates/mmuxd/tests/apps_state.rs`
Deps: f11-kv, f12-queue, f16-appsock

Contract: CONTRACTS §8.1, §8.2, §9.3.3.2, §7.2 rows `kv.*`/`queue.*`.

Goal: app state reachable from the role's own service (socket) and from other roles of the same app (bus).
1. One `AppStore` per installed app on this node, opened lazily, closed when the app is removed (data dir kept until `apps rm --purge`).
2. Socket methods `kv.get|put|del|list|watch` (scope `local` default, `fleet` only on the role with `kv = true`), `queue.put|claim|heartbeat|ack|nack|list|stats` (only on the role whose manifest has `queue = "<name>"`; else `NotFound` reason `no_instance`); `watch` → `kv.changed` notifications on that socket.
3. A `BusSink` serving `mmux.kv.<op>` and `mmux.queue.<q>.<op>` for messages with `msg.app == app` (else `PermissionDenied` `app_scope`), on nodes that host the role; data shapes = the socket ones.
4. Expiry task every 1 s per queue (`Queue::expire(now)`); expired leases logged at debug (ids only).
5. Status for the inspector: `mmux.app.status` includes `queues: [{name, stats}]` for this node.

Prove: `cargo test -p mmuxd --test apps_state` (in-process daemons + relay from `tests/common`, services via the Rust SDK client): server role puts 10 items; a worker on another daemon claims via `mmux.queue.work.claim` → leases; heartbeat over the bus; the worker's daemon is cut (relay detaches it) → after the lease (test-shrunk 2 s) the item is ready again with attempt 2, and the stale lease's ack → `lease_lost`; another app's role calling `mmux.queue.work.claim` → `app_scope`; fleet KV CAS from two roles concurrently → one wins; `kv.watch` on the socket gets the change made over the bus; queue survives a daemon restart (same state dir). Break: skip the `msg.app` check in the sink; the cross-app case must fail. Restore.

Done: green, clippy clean.
