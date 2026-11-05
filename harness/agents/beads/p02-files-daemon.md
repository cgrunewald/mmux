# files: chunked, sha-checked file.put into the paste dir, limits and cleanup
Owns: `crates/mmuxd/src/files.rs`, `crates/mmuxd/tests/files.rs`
Deps: p01-paste-interfaces

Contract: §10 daemon file rules 1–5 + limits; existing `sha2` dep.

Goal: `file.put.begin/chunk/commit/abort` per §10: dedupe by sha (`have` path), in-order chunks, `.part` with `O_EXCL` 0600 in a 0700 dir, verify size + sha on commit, atomic rename, sanitized names, mime → extension, per-connection upload cap (`Busy`), idle abort, cleanup by age then size cap at start + hourly (daemon.toml `[paste] keep_days`, field added by p01). Flip `IMPLEMENTED` so `caps::FILES` is advertised.

Prove: `cargo test -p mmuxd --test files` (temp HOME + XDG_CACHE_HOME): 1 MiB PNG in 4 chunks → path under the cache dir, bytes sha-equal, mode 0600, dir 0700; same sha again → `have` and no bytes sent; wrong sha → `InvalidParams` and no file left; out-of-order offset → `InvalidParams`; 64 MiB + 1 → `InvalidParams` at begin; name `../../etc/passwd` → stays in the dir as `<sha8>-etcpasswd.png`; 9th concurrent upload → `Busy`; connection drop → `.part` gone; cleanup removes an 8-day-old file and trims to the cap oldest-first; caps include `files`. Break: skip the sha comparison on commit; the wrong-sha test must fail. Restore.

Done: green, clippy clean.
