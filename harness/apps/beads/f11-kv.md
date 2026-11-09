# kv (C1 store): per-app KV with revisions, compare-and-set, prefix listing and watch, on redb
Owns: `crates/mmux-appstate/src/kv.rs`, `crates/mmux-appstate/tests/kv.rs`
Deps: f01-interfaces

Contract: CONTRACTS §8, §8.1; preflight `crates/mmux-appstate/tests/preflight_redb.rs` (API shape, durability).

Goal: `KvStore` (both scopes share the code; separate tables `kv_local` / `kv_fleet` in the app's `state.redb`).
1. `get`, `put(key, value, if_rev) -> Result<u64>`, `delete(key, if_rev)`, `list(prefix, after, limit ≤ 500)`, `watch(prefix) -> broadcast::Receiver<KvEvent>` (events sent after commit; a lagging watcher gets `Lagged` and must re-list: document it), `len()`.
2. Values stored as JSON bytes; limits per §8.1 → `KvError::TooLarge` / `TooMany`; `if_rev` semantics: `Some(0)` = must not exist, `Some(n)` = must equal; mismatch → `KvError::Conflict{have}`.
3. Every write is one durable redb transaction; `put` from many tasks is serialized by redb (no extra lock); reads never block on writes.

Prove: `cargo test -p mmux-appstate --test kv`: CAS create-only (`if_rev: Some(0)`) from 16 concurrent tasks → exactly one wins, 15 `Conflict`; rev increments; delete with stale rev refused; list pagination by `after` returns every key once in order; watch sees put/delete in commit order and nothing from an aborted (conflicting) write; reopen keeps data; 64 KiB + 1 value → `TooLarge`; proptest: a random op sequence matches an in-memory BTreeMap model. Break: emit the watch event before commit; the "aborted write emits nothing" case must fail. Restore.

Done: green, clippy clean.
