<p align="center">
  <img src="docs/screenshots/icon.png" width="128" alt="mmux icon">
</p>

<h1 align="center">mmux</h1>

<p align="center"><b>One terminal for every machine.</b><br>
A Mac terminal multiplexer for your laptop, your dev boxes and the servers behind the corporate VPN, all in one window.</p>

<p align="center"><img src="docs/screenshots/default.png" alt="mmux: sessions from three machines side by side, with a live diff in the inspector"></p>

Each machine gets a color. Panes from `mbp`, `atlas` and `forge` sit side by side, and the inspector on the right
shows live git diffs, HTML pages and dev servers from whichever machine they live on. Sessions survive network
drops, sleeps, daemon upgrades and reboots.

[Explore three skins and three mesh apps](examples/README.md) · [Watch the field series](docs/videos/release-clips/README.md) · [Run the website](site/README.md)

## Features

- **Many machines, one window.** ssh hosts, bastions, VPN + Kerberos + MFA flows, AWS SSM, Tailscale, or any
  command or script as a connector. A connect sheet walks you through OTPs and logins.
- **Sessions that don't die.** A small daemon on each machine owns the shells. Close the laptop, lose Wi-Fi or
  switch networks: panes resume where they were, with no lost output.
- **Installs itself.** The first time you connect to a machine, mmux installs its daemon there and checks it
  against hashes compiled into the app. No setup on the remote.
- **Git-aware.** Sessions know their worktree. Diffs stay live in the inspector; stage or discard by hunk; create
  worktrees from the palette.
- **See remote artifacts.** `mmux open report.html` in a remote pane opens the page in a tab. A remote dev server
  on `localhost:5173` shows up in a tab too, websockets and hot reload included, tunneled through the existing
  connection. Nothing is exposed on the network.
- **Keyboard first.** A `⌃S` prefix, which-key hints, a command palette (`⌘K`), and TOML keymaps with modes.
- **Nested muxes work.** tmux, zellij and herdr inside mmux, over ssh, with keys passed through correctly.
- **Built for agents.** `mmux ctl` drives the whole app (panes, keys, clicks, screenshots) with approvals, so
  coding agents can work alongside you.
- **Plugins.** Plugins add inspector views (trees, tables, forms, markdown) and react to events. They run as
  processes or, optionally, as WASM.
- **Four themes.** graphite, dracula, nightfall and paper, with machine colors tuned per theme.

| | |
|---|---|
| ![Command palette](docs/screenshots/palette.png) <br> **Command palette** (`⌘K`) | ![Which-key](docs/screenshots/whichkey.png) <br> **Which-key** after the `⌃S` prefix |
| ![Corporate connect](docs/screenshots/connect.png) <br> **Corporate connect**: VPN, Kerberos, OTP | ![Plugin form](docs/screenshots/plugin-form.png) <br> **Plugin views** in the inspector |
| ![Remote page](docs/screenshots/remote-page.png) <br> **`mmux open report.html`** on a remote host | ![Remote dev server](docs/screenshots/remote-devserver.png) <br> **Remote dev server** in a tab, websockets included |

![Themes: graphite, dracula, nightfall, paper](docs/screenshots/themes.png)

## Install

**The app** requires macOS 14 or later on Apple Silicon. If a signed DMG is available, drag mmux to Applications. Otherwise follow [Building from source](#building-from-source) if licensed.

**The command-line tool.** mmux is one binary: the CLI, the daemon (`mmux daemon`, also runnable as `mmuxd`),
`mmux ctl` and `mmux open`. In the app, choose **mmux → Install Command-Line Tool…**. It puts two files in
`~/.local/bin`: `mmux`, and `mmuxd` as a link to it.

**Remote machines** need no manual mmux installation when the app bundles their platform. The app installs the same binary on them the first time you connect, for
Linux (x86_64, aarch64; static) and macOS (Apple Silicon, Intel).

### Uninstall

mmux keeps state in three places. Remove all three for a clean uninstall:
`~/Library/Application Support/mmux` (the app), `~/.local/share/mmux` (data), and
`~/.local/state/mmux`, on the Mac and on every Linux host. The last one is easy to miss:
`~/.local/state/mmux/fleet` holds the machine's fleet pin (`fleet.pub`), its machine key and the
signed fleet docs, and `~/.local/state/mmux/apps` holds installed app bundles and app state.
If you reinstall and set up a new fleet key, machines that still have the old pin refuse
enrollment (`fleet_mismatch`): use `mmux fleet enroll <host> --replace-key` rather than deleting
files by hand.

## Quick start

For source builds, [build the remote binaries first](#building-from-source). The app embeds their SHA256SUMS at compile time. Rebuild the core after changing them, before adding hosts.

Add machines to `~/.config/mmux/config.toml`:

```toml
[hosts.atlas]                 # plain ssh (uses your ~/.ssh/config)
connect = "ssh"
target  = "atlas"

# Workspace keys are 1 through 9, then a through z.
[workspaces.1]                # default host for new sessions, override with --host
name = "hero"
host = "atlas"

[hosts.prod-box]              # VPN + Kerberos + bastion
connect = "corp"
target  = "prod-box-17.internal"

[connectors.corp]
kind   = "command"
before = [{ run = "corp-vpn status && klist -s" }]
stream = "corp-ssh --bastion bastion.corp {target} -- {remote_mmuxd} bridge"
exec   = "corp-ssh --bastion bastion.corp {target} -- {cmd}"
```

Sign in to the VPN and obtain a ticket before connecting. Interactive connector steps
(`interactive = true`) require the CLI. For a refresh that needs no terminal input,
use a [blocking host-connect hook](docs/hooks.md) to run it before each connection.

ssh hosts use **QUIC over Tailscale by default**: the first connect installs mmuxd and pairs QUIC over ssh
(pinned certificates, UDP 7787 on the host's Tailscale address only), then the stream goes over QUIC, which
survives Wi-Fi changes. Without Tailscale on either machine, or where UDP is blocked (many corporate
networks), it falls back to ssh on its own; `mmux hosts` shows which one a machine uses and why.
`transport = "ssh"` in a host table opts out; `quic_bind = "0.0.0.0:7787"` serves QUIC to a host without
Tailscale (exposed on every interface). Pair a phone with `mmux quic pair-token --label iphone --host <h>`.

Then open mmux and pick a machine, or use the terminal:

```sh
mmux hosts                 # configured machines and their transport (quic, or ssh and why)
mmux new atlas             # new session on atlas, attached in this terminal (C-\ d detaches)
mmux attach atlas:dev      # reattach later, from anywhere
mmux ls                    # sessions and panes on every machine
```

In a remote pane:

```sh
mmux open out/report.html  # opens in an inspector tab, reloads when the file changes
mmux open http://localhost:5173   # the remote dev server, tunneled
```

**Keys:** `⌃S` is the prefix (press it and wait for hints). `⌘K` opens the palette, `⌃S o` opens a resource
(pages, files, diffs, dev servers), `⌃S i` shows or hides the inspector, and `⌃S [` / `⌃S ]` switch tabs.
Hints stay until you finish or press Esc. Set `[keys]` → `prefix_timeout_ms` for a deadline.
The picker searches the focused pane’s directory, home and known worktrees. Type
`url:` to show all listening ports, including those owned by other users.

To limit extra file searches, set `picker_scope` in the existing `[ui]` table of
`~/.config/mmux/config.toml`. The default `"home"` adds the focused machine’s home
and current directory. Use `"cwd"` for just the current directory (which can itself
be home), or `"catalog"` for no extra directory walks. All modes keep the standard
catalog, including worktrees and configured logs, plus recently opened items.
This setting controls discovery. It leaves file access permissions unchanged.

## How it works

```
 mmux.app (Swift: windows + drawing only)
   │  C ABI
 mmux-core (Rust: all app logic: connections, layout, keymap, palette, inspector, view models)
   │  framed protocol: CTRL + per-pane channels + FETCH (pages) + PORTFWD (dev servers)
   │  over ssh / your connector command / QUIC
 mmux daemon on each machine (Rust: PTYs, headless libghostty-vt screens, sessions,
                              worktrees, git, Neovim broker, plugins, journal for restore)
```

- The daemon is shaped like tmux: it owns the shells, so clients come and go. Each pane keeps a headless
  terminal screen, so reconnecting sends a snapshot plus the missed output instead of replaying everything.
- All logic lives in Rust and is tested headless. Swift only draws what the core publishes.
- Pages and dev servers are fetched by the remote daemon and carried over the same connection as the panes.

The full design, decisions and the feature-by-feature proof board are in
[`docs/design.html`](docs/design.html) (open it in a browser).

## Building from source

For those with a written agreement (see [License](#license)).

```sh
# Rust via rustup, Xcode and Python 3 are required.
mise install zig@0.16.0    # libghostty-vt needs Zig even on macOS
cargo install cargo-zigbuild
rustup target add aarch64-unknown-linux-musl x86_64-unknown-linux-musl
scripts/dist.sh            # stages remote binaries, hashes and the host CLI
REBUILD_CORE=1 scripts/build-app.sh  # embeds hashes and bundles binaries
```

Open `app/build/mmux.app`. For local terminal development only, you can run
`scripts/build-app.sh` after installing Zig and skip the cross builds and bundled CLI.

Maintainer packaging commands

```sh
scripts/package-dmg.sh     # signed app + styled DMG → dist/ (NOTARY_PROFILE=… to notarize)
scripts/release.sh 0.2.0   # cut a release: bump, tag, DMG, push, upload (docs/RELEASING.md)
cargo test --workspace     # Rust tests
scripts/e2e-up.sh && e2e/matrix/run.sh   # multi-machine tests on docker hosts
scripts/vm-run.sh 'scripts/ui-test.sh'   # UI tests: GUI tests run only inside a macOS VM
```

Build notes and the build log are in [`docs/BUILD.md`](docs/BUILD.md); cutting a release (tag → CI, or the local
script) is in [`docs/RELEASING.md`](docs/RELEASING.md). The core's C API is documented in
[`docs/ffi-api.md`](docs/ffi-api.md).

## License

**The app is free to use; the code is not open source.** You may install and use the official mmux releases
(the app, the `mmux` binary and the DMG) for free, for personal or commercial work, on as many machines as you
like. The source code in this repository is not licensed for copying, modification or redistribution. The plugin
SDK and the example plugins are MIT, so anyone can write plugins. See [LICENSE](LICENSE),
[sdk/LICENSE](sdk/LICENSE) and [THIRD_PARTY.md](THIRD_PARTY.md).

Report security problems privately as described in [SECURITY.md](SECURITY.md). Issues are welcome. Pull requests
are accepted only by prior arrangement ([CONTRIBUTING.md](CONTRIBUTING.md)).

Copyright © 2026 Calvin Grunewald
