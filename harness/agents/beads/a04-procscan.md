# procscan: a pane's foreground program argv from the OS (macOS libproc, Linux /proc)
Owns: `crates/mmuxd/src/agents/procscan.rs`, `crates/mmuxd/tests/agents_procscan.rs`
Deps: a01-interfaces

Contract: §4 "Detection table" item 1; port behavior from `crates/mmux-cli/src/hc/proc.rs` (tpgid → leader → wrapper-child descent, `WRAPPERS`).

Goal: `foreground(root_pid: u32) -> Option<Fg{pid, argv, cwd}>` without the pty master fd: root's tty foreground process group (macOS `proc_pidinfo` `e_tpgid`, Linux `/proc/<pid>/stat` field 8) → leader → down through wrapper processes (`env`, `nohup`, `nice`, `time`, `timeout`, `caffeinate`, `stdbuf`, `setsid`) to their newest child; argv via `KERN_PROCARGS2` / `/proc/<pid>/cmdline`; this user's processes only; `None` when the shell itself is in front. Cost: one targeted read per pane per `scan_ms` (no full process-table walk unless descending a wrapper).

Prove: `cargo test -p mmuxd --test agents_procscan` on the host OS with real processes: a pty running `sh` → None; `sh -c 'exec sleep 30'` in front → argv `["sleep","30"]`; `env FOO=1 nohup python3 -I <tmp>/claude` → argv ends with the script path (so `name_of` gives `claude`); a background job (`sleep 30 &`) is not the foreground; cwd matches the temp dir. Break: skip the wrapper descent; the `env … nohup` case must fail. Restore.

Done: green on macOS (and Linux if available: say which); no duplicate of the pure argv helpers (those are a05's); clippy clean.
