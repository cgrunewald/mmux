# durable: the daemon's on-disk queue for durable signals
Owns: `crates/mmuxd/src/busqueue.rs`, `crates/mmuxd/tests/busqueue.rs`
Deps: 01-interfaces

`BusQueue` per CONTRACTS: `<state_dir>/bus/queue.jsonl` (dir 0700, file 0600), one JSON record per line (`{"op":"push","msg":…}` / `{"op":"ack","ids":[…]}`), replayed on open; compaction when the file passes 1 MiB or on open (write temp + fsync + rename, like `journal.rs`); torn last line tolerated; `pending(now_ms)` drops expired (`sent_ms + ttl_ms < now`, default ttl when 0) and returns oldest first; cap 10 000 messages or 64 MiB (oldest dropped, counted); `ack` of unknown ids is a no-op. Never log `data`.

Prove: `cargo test -p mmuxd --test busqueue` covering: push/ack/reopen keeps only unacked; TTL expiry; torn tail; compaction keeps state across a "crash" between rename and truncate (simulate like `journal.rs` tests do); cap eviction; file modes. Break compaction (skip acks) once and show a test fails.
