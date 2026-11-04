# bus-daemon: full bus semantics in mmuxd
Owns: `crates/mmuxd/src/bus.rs`, `crates/mmuxd/src/buscli.rs`, `crates/mmuxd/tests/bus.rs`
Deps: 02-skeleton

Complete `Bus` per CONTRACTS "Methods" and "Daemon-side seams":

- `bus.publish`: validation (topic grammar, MAX_BUS_DATA on the msgpack-encoded data, request needs `to`, durable only for signals → InvalidParams), per-connection token bucket (PUBLISH_RATE; reuse `server::TokenBucket`) → `Busy`; id = ULID; local short-circuit when `to == node`; no relay → durable goes to `BusQueue::push` (stub from 01 until 04 lands; call it anyway) with `queued:true`, else `RelayDown`; requests park a oneshot keyed by id, completed by `bus.reply`, `Timeout` after `timeout_ms`; dropped publisher connection cancels its waiters.
- `bus.deliver`: SEEN_IDS dedupe (LRU) → `duplicate:true, handlers:0`; signals fan out to every sink whose `on`∪`serve` matches + `bus.listen` connections (spawned, not awaited); requests pick the highest `pattern_specificity` serving sink (ties: sink order), await `request()` bounded by ttl/timeout → reply; none → NotFound `no handler for <topic>`; also mirror requests to listeners as `bus.inbound`.
- `bus.reply`, `bus.ack` (→ `BusQueue::ack`), `bus.listen` (validate patterns).
- `relay.attach`: last wins, old relay gets `relay.detached`; then emit `BusQueue::pending(now)` as `bus.outbound`; a 30 s redelivery tick while attached; `conn_gone` of the relay clears it.
- `set_sinks` used by hooks/plugins; `node()` before attach = `""`.
- buscli: full CLI per CONTRACTS (`--to --durable --ttl --wait --timeout`, `-` reads stdin, `--once`, exit codes 0/2/3/4/5/6). Durations: `500ms`, `30s`, `10m`, `1h`.

Prove: `cargo test -p mmuxd --test bus` covering: request/reply round trip through a fake relay connection (raw `framed` client in the test acting as relay); request Timeout; publisher disconnect cancels waiter; NotFound with no handler; most-specific serving sink wins (two fake sinks `db.*` vs `db.migrate`); dedupe (same id twice → second `duplicate`); RelayDown for non-durable without relay; durable without relay → queued then emitted as `bus.outbound` on attach; relay replaced → old gets `relay.detached`; rate limit trips at burst; oversize data and bad topics rejected; listener filtering. Plus CLI exit codes via the built `mmux` binary for denied(3, simulate with a fake relay replying PermissionDenied)/down(4)/timeout(5). Break the dedupe once and show a test fails.
