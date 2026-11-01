# mmux (multimachinemux)

A Mac app that muxes terminal sessions across machines. Sessions know their git worktree, git status and diffs stay live, panes can drive Neovim, and plugins can extend it.

- **mmuxd**: a Rust daemon on each machine, shaped like tmux. It owns the PTYs, a headless libghostty-vt screen for each pane, sessions and worktrees, git, the Neovim broker and plugins.
- **mmux-core**: a Rust library holding all of the app's logic: connections, state, layout geometry, the keymap engine, commands, config, view models and persistence. It reaches Swift through UniFFI, and the `mmux` CLI uses it too.
- **mmux.app**: Swift, **UI only**. It renders core's state, hosts the libghostty surfaces and forwards input events to core.
- **Keys**: herdr/aerospace-style TOML (prefix, modes, chained commands, ranges, `when` conditions). Every binding is a command in the language the CLI and palette share.
- **Transport**: `ssh host mmuxd bridge` connects ssh's stdio to the daemon's Unix socket. The app installs the daemon on remote hosts automatically.
- **One binary**: `mmux` is the CLI, the daemon (`mmux daemon …`, or run as `mmuxd`), `mmux ctl` and `mmux open`. Installing is one file plus a link: `~/.local/bin/mmux` and `~/.local/bin/mmuxd -> mmux`. On a Mac, run `scripts/install.sh` (after `scripts/dist.sh`) or use the app menu **mmux → Install Command-Line Tool…**. Remote hosts get the same layout from bootstrap.

Full design and task board: open [`docs/design.html`](docs/design.html) in a browser.
