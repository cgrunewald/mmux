# supervisor (A3): long-running services with restart backoff, health checks, log rings, limits, start on boot
Owns: `crates/mmuxd/src/apps/supervisor.rs`, `crates/mmuxd/tests/apps_supervisor.rs`, `crates/mmuxd/tests/fixtures/apps/`
Deps: f01b-daemon-interfaces

Contract: CONTRACTS §7.1, §7.3 (all), §13 `crash_loop`; port process containment from `crates/mmux-plugin-host/src/process.rs` (process group, rlimits, RSS read, killpg).

Goal: replace f01b's spawn-once stub with the full supervisor, same API.
1. State machine per instance: `starting → running ⇄ unhealthy → backoff → starting …`, `stopped`, `failed`; every transition emits `InstanceStatus` on the daemon's `app.instance` topic (coalesce ≤ 4/s per instance, terminal states never dropped).
2. Restart policy + backoff + crash-loop exactly per §7.3.1; `restart()` resets the crash-loop window; a new version (`ensure` with a different `version`) restarts with the new dir.
3. Health per §7.3.2 through a `HealthProbe` trait the glue implements for `req:` (bus request to the instance) — tests pass a fake probe; `tcp:` and `exec:` and `push` are implemented here.
4. Logs per §7.3.3: line splitting, 4 KiB cap per line (rest dropped with `…`), 512 KiB ring with `dropped` count, `since_seq` paging; supervisor lines with the exit status / signal name.
5. Limits per §7.3.4; stop = SIGTERM to the group, SIGKILL after 5 s; `shutdown_all()` stops all in parallel ≤ 6 s total; daemon handoff (re-exec) keeps nothing (services restart after; document it).
6. `ensure` is idempotent and concurrency-safe (two `ensure` for the same instance at once → one process).

Prove: `cargo test -p mmuxd --test apps_supervisor` with shell fixtures in `tests/fixtures/apps/` (no network): `always` restarts a service that exits 0; `on-failure` does not; backoff gaps grow 1, 2, 4 s (assert with tolerance using the supervisor's recorded timestamps, test-shrunk base via `SupervisorOpts{backoff_base_ms}`); 10 crashes → `failed` + `crash_loop`, `restart()` revives; health `exec:` failing 3× → `unhealthy` → restarted; `push` missing → restart; memory limit: a script allocating past `memory_mb` is killed and restarted (Linux/macOS RSS via the ported reader); logs: 600 KiB of output keeps the newest 512 KiB, `dropped > 0`, a 10 KiB line is cut to 4 KiB; stdout and stderr interleave with `seq` order; SIGTERM-ignoring service killed after 5 s; two concurrent `ensure` → one pid; env has every §7.1 var and no secret; old version stopped when `ensure` gets a new one. Break: never reset the backoff after a healthy period; the "healthy 60 s then crash restarts after 1 s" case must fail. Restore.

Done: green, clippy clean; close reason lists every state transition test.
