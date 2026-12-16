# GH #11: the memory limit counts mmapped file pages, so services that run git on a big repo are killed
Owns: `crates/mmuxd/src/apps/supervisor.rs`, `crates/mmuxd/src/apps/jobs.rs`, `crates/mmuxd/tests/`, `docs/apps.md`
Deps:

GitHub issue #11 (`gh issue view 11 --repo cgrunewald/mmux`). The supervisor sums RSS over a service's
process group (`group_rss`, `crates/mmuxd/src/apps/supervisor.rs:858`; the watchdog near :814, and the job
runner's copy in `jobs.rs:829`) and `killpg`s it over `limits.memory_mb`. RSS counts file-backed mmapped
pages, so `git fetch` / `git worktree add` on a large repo (git mmaps pack files) gets SIGKILLed mid-write
and leaves `index.lock` / half-made worktrees behind.

Build: the limit measures anonymous (private, non-file) memory.
- Linux: per process, `RssAnon` (+ `RssShmem` only if you can justify it) from `/proc/<pid>/status`, summed over
  the group. Fall back to the current RSS reading only if the field is missing (old kernels), and say so in a comment.
- macOS (mmuxd runs there too): find the anonymous/footprint equivalent (e.g. `proc_pid_rusage` `ri_phys_footprint`,
  which excludes clean file-backed pages) instead of `ri_resident_size`/RSS; read the code to see what it uses today.
- One function used by both the supervisor and jobs.rs; the kill message keeps its shape but names what it measured
  (e.g. `memory 1298 MB (anonymous) over the 1024 MB limit (SIGKILL)`).
- `docs/apps.md`: where `limits.memory_mb` is described, say exactly what is measured on Linux and macOS and that
  mmapped files (git packs) don't count.

Prove: a test (Linux and macOS, real process) that mmaps and touches a file far larger than a small limit is NOT
killed, while one that allocates and touches that much anonymous memory IS killed. Keep it inside the CI time budget
(small sizes, a small `memory_mb`, generous `wait_until` caps per CLAUDE.md). Break it once on purpose (go back to RSS)
and see the mmap test fail. Run `cargo +1.95.0 nextest run -p mmuxd --retries 0` and
`cargo +1.95.0 clippy -p mmuxd --all-targets -- -D warnings`. Use toolchain 1.95.0 (CI's); the default 1.100 gives
unrelated clippy errors.
