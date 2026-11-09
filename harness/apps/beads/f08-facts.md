# facts (A2): each daemon reports os, arch, cpu, gpu, memory, disk, power, Tailscale for placement
Owns: `crates/mmuxd/src/apps/facts.rs`, `crates/mmuxd/tests/apps_facts.rs`
Deps: f01b-daemon-interfaces

Contract: CONTRACTS §9.5.3 (`Facts`), §7.2 (`fleet.facts`), §14.

Goal: `facts::collect() -> Facts` and the `fleet.facts` method (+ request topic `mmux.facts` from the control node).
1. Sources, no new deps, each bounded to 500 ms and failure-tolerant (unknown → empty/None, never an error): macOS `sysctl` (`hw.ncpu`, `hw.memsize`, `hw.optional.arm64`), `statvfs` on the state dir, `pmset -g batt` (power), `system_profiler SPDisplaysDataType -json` → gpu names (cache 10 min); Linux `/proc/cpuinfo`/`nproc`, `/proc/meminfo`, `statvfs`, `/sys/class/power_supply/*/online` (AC), gpus from `/proc/driver/nvidia/gpus/*/information` or `lspci` if present; Tailscale: `tailscale ip -4` / `tailscale status --json` `Self.DNSName` if the binary exists (timeout 500 ms); `mmuxd` = `crate::VERSION`; `caps` = `Daemon::caps()`.
2. Cache the whole struct 30 s (disk/power refresh each call cheaply); `fleet.facts` returns the cache.
3. Commands run with a scrubbed env and absolute paths where known; never through a shell.

Prove: `cargo test -p mmuxd --test apps_facts`: `fleet.facts` on an in-process daemon returns os/arch matching `std::env::consts`, `cpus ≥ 1`, `mem_bytes > 0`, `disk_free_bytes > 0`, caps include `apps`; with `PATH` pointing at an empty temp dir (no tailscale/pmset) it still answers within 2 s with `tailscale: None`; with a fake `tailscale` script on PATH printing `100.64.0.7` → `tailscale == Some("100.64.0.7")`; a fake `tailscale` that sleeps 5 s → answered within 1 s, `None`. Break: remove the per-source timeout; the sleeping-tailscale case must fail. Restore.

Done: green, clippy clean; close reason lists what each OS reported on this Mac (no personal data: counts and booleans only).
