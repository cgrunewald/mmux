# bundles (A4): content-addressed chunk store, versions, rollback, sha checks, resumable installs, no 768 KiB cap
Owns: `crates/mmuxd/src/apps/bundles.rs`, `crates/mmuxd/tests/apps_bundles.rs`
Deps: f01b-daemon-interfaces

Contract: CONTRACTS §9.7 (all), §13 `bundle_sha`, `bundle_missing`, `too_large`; today's install checks in `crates/mmuxd/src/hooks.rs` (path rules, staging + rename) to port.

Goal: the full `BundleStore` behind `bundle.*` methods and `mmux.bundle.*` request topics (control node only; `PermissionDenied` otherwise).
1. `have`, `put` (verify sha256 of bytes before writing; write tmp + fsync + rename; ≤ `CHUNK`; existing chunk → no-op), `commit` (all chunks present else `NotFound` `bundle_missing` with the missing list; tree sha recomputed per §9.7.2, mismatch → `InvalidParams` `bundle_sha`; path rules; size/file caps → `too_large`; materialize into a staging dir then rename to `<data_dir>/apps/<app>/bundles/<tree8>/`; modes kept, `.mmux-bundle.json` record), `activate` (atomic symlink swap `current → bundles/<tree8>`; notifies `Apps::reconcile`), `list`, `remove` (not the active one).
2. GC: keep the 3 newest versions per app + the active one; chunks referenced by no kept version deleted (mark-and-sweep at commit and at boot); chunk dir ≤ 2 GiB total, oldest-unreferenced-first.
3. Concurrency: two commits of the same tree at once → one materialization; `put` of the same chunk concurrently → one file; a crash mid-commit leaves no partial `bundles/<tree8>` (boot removes stale staging dirs).

Prove: `cargo test -p mmuxd --test apps_bundles`: a 3 MiB bundle (≫ 768 KiB) round-trips; resume: put half the chunks, "disconnect", `have` lists exactly the other half, finish, commit; wrong chunk bytes → refused; tree mismatch → `bundle_sha`; `../x`, `/abs`, 300-byte path, depth 17 → refused; 3 versions + activate oldest = rollback, files match byte for byte; 5 versions → 3 kept + active, unreferenced chunks gone; concurrent same-tree commits; `mmux.bundle.put` from a non-control node (roster) → `PermissionDenied`; via a control node allowed. Break: skip the per-chunk sha check on `put`; the wrong-bytes case must fail. Restore.

Done: green, clippy clean.
