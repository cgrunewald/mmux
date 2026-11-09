# queue (C2 store): durable queue with leases, heartbeats, ack/nack, expiry, dead letters, idempotent put
Owns: `crates/mmux-appstate/src/queue.rs`, `crates/mmux-appstate/tests/queue.rs`
Deps: f01-interfaces

Contract: CONTRACTS §8, §8.2 (all); the design's "Claim" and "Heartbeat or fail over" steps.

Goal: `Queue` in the app's `state.redb` (tables per queue name), every op one durable transaction, time via `now_ms` args.
1. `put(item, key) -> id` (same key within 24 h → the same id, no second item), `claim(worker, max, lease_ms, now) -> Vec<Lease>` (ordering per §8.2; skips `not_before > now`; lease id = ULID; `attempt` starts at 1), `heartbeat(lease, lease_ms, now)` (`LeaseLost` when expired or unknown — an expired lease is **never** revived even if not yet reclaimed), `ack(lease, result)` (→ done; keep 1000 newest done), `nack(lease, retry_in_ms, now)`, `expire(now) -> Vec<id>`, `list(state, limit)`, `stats()`, `get(id)`.
2. Limits per §8.2 → `QueueError::{TooLarge, Full, BadLease}`; `max_attempts` per queue (default 5) then `dead`; `requeue(id)` moves dead → ready.
3. Claims are exclusive: no item is ever leased to two live leases (the property the beads demo relies on).

Prove: `cargo test -p mmux-appstate --test queue`: 32 concurrent claimers over 500 items → every item claimed exactly once (no duplicates, none lost); lease expiry at `now ≥ expires` returns the item with attempt 2 and the old lease's `heartbeat`/`ack` → `LeaseLost`; heartbeat extends; nack with delay respects `not_before`; 5 expiries → dead, `requeue` revives; idempotent put by key; priority ordering; reopen mid-lease keeps the lease and its expiry; proptest against an in-memory model with a fake clock. Break: let `heartbeat` revive an expired-but-unclaimed lease; the "expired lease never revived" case must fail. Restore.

Done: green, clippy clean; close reason has claim throughput on this Mac (items/s, durable).
