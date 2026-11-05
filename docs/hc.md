# `hc`: herdr-core's CLI over mmuxd

`hc` is a second binary of `mmux-cli` (`crates/mmux-cli/src/bin/hc.rs`), installed beside `mmux`
(`scripts/install.sh` copies it when it sits next to the `mmux` it installs). It implements the
subset of herdr-core's `hc` that Pixel HQ and the herdr default mods call, so their scripts run
unchanged in mmux panes. The JSON shapes are mmux's own, built from the fields those scripts read.

## Commands

| Command | Does |
| --- | --- |
| `hc ls [--json] [--on <machine>]` | Every terminal (pane) of one daemon: this machine's, or `--on` a host from the mmux config. |
| `hc get [<addr>] [--json]` | One terminal. `<addr>` defaults to `$HC_TERMINAL_ID`. |
| `hc label [<addr>] k=v… [k=] [--json]` | Set labels; `k=` (empty value) removes `k`. All or nothing. `--json` prints the terminal. |
| `hc send <addr> <text>` | Types `<text>` into the terminal, then Enter (`\r`, 60 ms later so a TUI doesn't read it as part of a paste). More words are joined with spaces. |
| `hc machine ls [--json] [--no-probe]` | Remote hosts from the mmux config, each probed (connect + `host.info`, 3 s). This computer is not listed: a host named `local` or using the `local` connector is skipped (the app's rule for sidebar hosts), since Pixel HQ draws "this computer" as its own line. |
| `hc machine add <target> \| --via <target> [--name N] [--connect C] [--json]` | Append `[hosts.N]` (`target`, optional `connect`) to the config. Name defaults to the target's host part (`me@vps.example.com` → `vps`). |
| `hc machine rename <from> <to> [--json]` | Rename `[hosts.<from>]` (and its sub-tables). A host without `target` keeps its old name as its target. |
| `hc machine rm <name> [--json]` | Remove `[hosts.<name>]` and its sub-tables. |

Config edits are textual (comments and layout stay), are parsed back with mmux's config parser,
and are written atomically. The config is `$MMUX_CONFIG`, else `~/.config/mmux/config.toml`.
Machine names that `add`/`rename` accept: `[a-z0-9][a-z0-9_.-]{0,31}`, not `local`.
`--temp`, `--session` and `machine login`/`update` are not supported (usage error).

Exit codes: **0** ok, **1** error (daemon or config), **2** usage (bad arguments, bad address,
no address and no `$HC_TERMINAL_ID`). With `--json`, an error also prints
`{"error": {"code": "error" | "usage", "message": "…"}}` on stdout; the message is always on stderr.

## Addresses

- `t<n>`: a pane of this machine's daemon (`n` ≥ 1, no leading zeros). The daemon numbers panes
  `t1, t2, …` and gives every pane `HC_TERMINAL_ID=t<n>` (and `MMUX_HERDR=1`).
- `<machine>/t<n>`: a pane on a host from the mmux config. `hc` strips the prefix and asks that
  host's daemon, connecting the way `mmux` does (`Registry` → connector → `HostConn`; bootstrap
  follows `$MMUX_BOOTSTRAP`). A machine that is not in the config is an error (no implicit ssh).
- `local/t<n>` = `t<n>`. A pane id (26-character ULID) works in place of `t<n>`.
- This machine's daemon: `$MMUX_SOCKET`, then the usual socket paths (as `mmux ls local`).

## JSON

### Terminal (`hc get --json`, `hc label --json`, rows of `hc ls --json`)

```json
{
  "address": "t3",                    // "<machine>/t3" for another machine
  "pane": "01J…",                     // mmux pane id
  "machine": null,                    // host name, null = this machine
  "state": "live",                    // "exited" only when the pane's known pid is gone
  "status": "working",                // OSC 7501 state: working|blocked|idle|done, null if none reported
  "agent": "claude",                  // OSC 7501 app=, or null
  "status_at": 1764870000000,         // ms since the epoch the status was reported, or null
  "session": "01J…", "session_name": "work",
  "name": null, "parent": null,       // herdr terminal names / `hc run` parents: none in mmux
  "cwd": "/Users/me/src/app",         // foreground's cwd, else the pane process's, else the session's
  "pid": 4242,                        // pane's root process (the shell the daemon started), or null (see Process info)
  "argv": ["/bin/zsh", "-l"],         // its argv, or null
  "foreground": {                     // the program in front of the pane's tty (see Process info), or null
    "pid": 4300, "name": "hermes", "argv": ["/usr/bin/python3", "/home/me/.local/bin/hermes", "--tui"], "cwd": "/Users/me/src/app"
  },
  "labels": {"agent.context": "42", "agent.model": "Opus 4"}
}
```

`foreground.name` is the basename of `argv[0]` (a login shell's leading `-` dropped); for a script
interpreter (`python*`, `node`, `bun`, `deno`, `ruby`, `perl`) it is the script's basename without
its extension, so `python3 …/hermes` is `hermes`. `foreground.argv` has leading `env [opts] [VAR=val…]`
and `nohup` dropped, so `/usr/bin/env python3 …/hermes` (a `#!/usr/bin/env python3` script caught
before env execs) is `["python3", "…/hermes"]`, name `hermes`.

### `hc ls --json`

`{"terminals": [<terminal>, …]}` in address order.

### `hc machine ls --json`

Remote machines only (see `machine ls` above).


```json
{"machines": [{"name": "vps", "target": "me@vps.example.com", "connect": "ssh", "temporary": false,
               "state": "connected", "why": null, "version": "0.1.0"}]}
```

`state`: `connected` (probe answered; `version` = its daemon version), `unreachable` (`why` says
why), `unknown` (`--no-probe`). `temporary` is always false (mmux has no temporary machines).

### Others

- `hc machine add --json`: `{"machine": {"name", "target", "connect", "temporary"}}`
- `hc machine rename --json`: `{"machine": {…}, "from": "<old name>"}`
- `hc machine rm --json`: `{"removed": "<name>"}`
- `hc send --json`: `{"sent": true, "address": "t3"}`

## Process info

For **this machine's** panes `hc` reads the OS (only the calling user's processes; Linux: `/proc`;
macOS: libproc + `KERN_PROCARGS2`):

1. **Root** (`pid`, `argv`): the pid the daemon reports in `pane.label.get/list` replies (the
   process it spawned for the pane, usually the shell). From a daemon without `pid`: the process
   whose environment has `MMUX_PANE=<pane id>` and whose parent's doesn't (macOS hides the
   environment of Apple platform binaries such as `/bin/zsh`, so there the topmost readable
   process, or `null`s for a shell at its prompt).
2. **Foreground**: the leader of the root's tty foreground process group (else the root), then
   down through wrappers that run their program as a child (`env`, `nohup`, `nice`, `time`,
   `timeout`, `caffeinate`, `stdbuf`, `setsid`: their newest child). Its `argv` is then unwrapped
   (`env …`/`nohup` dropped, see above), covering a wrapper caught before it execs.

So a shell pane running `hermes` has `pid` = the shell, `foreground.pid`/`name` = hermes; a pane
spawned straight into a program has `pid` = `foreground.pid`.

- **Other machines** (`<machine>/t<n>`): `pid`, `argv`, `foreground` are `null`; `cwd` is the session's.

With `foreground` null, Pixel HQ's `hermes-announce.sh` and the Hermes plugin skip the terminal
(they only write to a tty whose foreground is Hermes), which is their behaviour for terminals they
can't inspect.

## Pixel HQ uses

| Caller | Call | Reads |
| --- | --- | --- |
| `claude-statusline.sh` | `hc label "$HC_TERMINAL_ID" agent.context=… claude.model=… agent.quota= …` | exit code only |
| `opencode-status.js`, `opencode-hp/tui.tsx`, `claude-activity.py`, `company-agents` | `hc label <t> k=v…` | — |
| `hermes-announce.sh`, `hermes-status` plugin, `company-agents` | `hc get <t> --json` | `state`, `status`, `pid`, `foreground.{name,argv,pid,cwd}`, `cwd` |
| `hermes-status` plugin | `hc ls --json` | `terminals[].address`, `terminals[].state` |
| `company-agents` | `hc send <t> /compact` | exit code |
| `company-spaces`, herdr `sheet-side`, `settings` | `hc machine ls/rename/rm/add … --json` | `machines[].{name,state,why,temporary,target,version}`, `error.message` |
