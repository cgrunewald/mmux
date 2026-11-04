# hooks: hook bundles, runner, and hook.install/list/remove
Owns: `crates/mmuxd/src/hooks.rs`, `crates/mmuxd/tests/hooks.rs`
Deps: 01-interfaces

Implement `Hooks` per CONTRACTS "hook.toml" and "Methods":

- load every `<data_dir>/hooks/*/hook.toml` (bad manifests are skipped with a warning, not fatal); each valid hook is one `BusSink` (`on`, `serve`).
- runner: spawn `run` with cwd = bundle dir, the env vars, stdin JSON, stdout cap 256 KiB, stderr tail 2 KiB, timeout kills the process group (`setsid`/killpg as plugins do), ≤ 4 concurrent per hook, ≤ 64 queued else `Busy`. `request()` returns parsed stdout; `signal()` ignores output.
- `hook.install`: verify `bundle_sha256` + MAX_BUNDLE_BYTES; reject absolute paths, `..`, symlink tricks; write to a temp dir then rename over `<data_dir>/hooks/<name>` (or the plugin dir for `kind=plugin`, then ask the plugin host to rescan via the existing install path); preserve modes; record sha in `<dir>/.mmux-bundle.json`; same sha → no-op; hot-reload: after install/remove/reload call `daemon.bus.set_sinks("hooks", hooks.sinks())` (01 wires the first call at startup).
- `hook.list` (both kinds), `hook.remove`.

Prove: `cargo test -p mmuxd --test hooks` covering: a shell hook gets env+stdin and its stdout is the reply; non-zero exit → error with stderr tail; timeout kills a `sleep 30` child and its grandchild; concurrency cap → Busy; install with wrong sha refused; `../x` path refused; reinstall same sha is a no-op (mtime unchanged); new sha replaces atomically; remove. Break the path check once and show a test fails.
