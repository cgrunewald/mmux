# push: install hook and plugin bundles on hosts from relay.toml
Owns: `crates/mmux-relay/src/push.rs`, `crates/mmux-relay/tests/push.rs`, `crates/mmux-relay/tests/fixtures/`
Deps: 05-hooks, 08-policy, 09-router

`read_bundle(dir)`: name/kind from `hook.toml` or `plugin.toml`; every regular file under dir (skip `.git`, `node_modules`, dotfiles except the manifest), relative paths, modes; refuse symlinks pointing outside; total ≤ MAX_BUNDLE_BYTES. `Push::sync(node, conn, bundles)`: `hook.list`, install those whose sha differs, never remove bundles the config did not push (track pushed names per node in the daemon's `HookInfo`? no: remove only names previously pushed by this relay in this run). Emit `Pushed`/`PushFailed`. The router calls `sync` on every attach for nodes listed in `[push]` (only those nodes: per-host approval).

Prove: `cargo test -p mmux-relay --test push` with a real daemon: pushing a hook bundle installs it and a subsequent signal runs it (a hook that writes a marker file); second sync is a no-op (no `hook.install` call: count via the daemon's `hook.list` sha + mtime); editing a file re-pushes; a node not in `[push]` gets nothing; a bundle with `../` symlink refused. Break the sha comparison once and show the no-op test fails.
