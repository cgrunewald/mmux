# clip shim: xclip / wl-paste multi-call that reads the Mac clipboard image through the daemon
Owns: `crates/mmux-cli/src/clipshim.rs`, `crates/mmux-cli/tests/clipshim.rs`, `shell-integration/`
Deps: p05-clip-daemon

Contract: §12 items 1, 2, 5 (coverage statement); public docs only for what Claude Code invokes.

Goal: `clipshim::run(name, args)`:
1. `xclip -selection clipboard -t TARGETS -o` → types one per line; `-t image/png -o` → PNG bytes on stdout; `wl-paste --list-types` / `--type|-t image/png` likewise. Via `clip.get{pane: $MMUX_PANE}` on `$MMUXD_SOCKET`.
2. Anything else (copy-in, primary selection, other types, no `MMUX_PANE`) → exec the next real binary of the same name on PATH skipping `$MMUX_SHIM_DIR`; none → exit 1 with the real tool's usual "no data" style message on stderr.
3. Shell integration (bash/zsh/fish): after rc files, re-prepend `$MMUX_SHIM_DIR` to PATH when set (rc files that reset PATH must not drop it). Keep the existing shell-integration tests passing.

Prove: `cargo test -p mmux-cli --test clipshim` (in-process daemon + a test client answering `clip.request`): `xclip … -t image/png -o` via a symlink named `xclip` outputs sha-equal bytes; TARGETS lists `image/png`; `xclip -i` with a fake real `xclip` later on PATH is forwarded with identical args; no real xclip → exit 1; denied reply → exit 1, empty stdout. `shell-integration/tests` pass, plus a new case: an rc that sets `PATH=/usr/bin:/bin` still ends with the shim first. Break: forget to skip the shim dir when forwarding (exec loop); the forwarding test must fail (bounded by a timeout). Restore.

Done: green; docs/paste.md coverage text drafted in the close reason for p10.
