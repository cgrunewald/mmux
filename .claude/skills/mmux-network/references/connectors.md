# Hosts and connectors: every key

Sources: `crates/mmux-core/src/connector/{config,ssh,script,quic}.rs`, `crates/mmux-model/src/config.rs`
(`parse_host`, `[ui]`), `crates/mmux-core/src/bootstrap/mod.rs`, README "Quick start".

## `[hosts.<name>]`

| key | default | meaning |
| --- | --- | --- |
| `connect` | `"ssh"` | `ssh`, `local`, or a `[connectors.<x>]` name |
| `target` | the host name | what the connector dials (`user@host`, an ssh alias, an id) |
| `user` | — | user for the connector |
| `ssh_args` | `[]` | extra ssh options (after the connector's `args`) |
| `remote_mmuxd` | `~/.local/bin/mmuxd` | daemon path on the host |
| `color` | palette slot | machine color (`#rrggbb`, `rgb()`, …) |
| `auto_connect` | `[ui] auto_connect` | `false`: connect only on click / `host reconnect` |
| `default_session`, `shell`, `env = {K = "v"}` | — | session defaults on that host |
| any other key | — | available to templates as `{host.<key>}` and to scripts on fd 3 |

A host that is not configured still works by name: `mmux ls box` = implicit `ssh box`.
The sidebar lists hosts in file order. `hc machine add|rename|rm` edits these tables textually.

## `[connectors.<name>]` kinds

| kind | keys |
| --- | --- |
| `ssh` | `args = [...]` (defaults added to every host using it) |
| `command` (default kind) | `stream` (required), `exec` (required), `upload`, `before = [{run, interactive?, name?}]`, `reauth_on`, `session_ttl` |
| `script` | `path` (relative = next to config.toml; `~` expands), `reauth_on`, `session_ttl` |
| `quic` | `fingerprint` (required, `sha256:…`), `addr` (default `{target}`), `identity` (default `~/.config/mmux/quic`) |
| `local` | — |

Templates: `{target}`, `{user}`, `{remote_mmuxd}`, `{cmd}` (exec), `{src}` `{dst}` (upload), `{host.<key>}`, `{env.VAR}`;
values are quoted for their context; `{raw.<name>}` inserts unquoted; `{{`/`}}` = literal braces. `reauth_on`: `"exit:255"`, `"stderr~=<regex>"`, OR'd.
`session_ttl`: `"10h"`, `"30m"`, `"1d"`, `"1h30m"` or seconds.

## Built-in ssh

`/usr/bin/ssh -T -o ServerAliveInterval=15 -o ServerAliveCountMax=3 [args] target -- '~/.local/bin/mmuxd' bridge`.
`$MMUX_SSH` = another ssh binary. Remote command lines are wrapped `exec sh -c '…'` (fish login shells work).
Password/keyboard-interactive: askpass + one ControlMaster per connect unless your ssh config already multiplexes;
prompt timeout 180 s; `MMUX_SSH_ASKPASS=0` disables.

## Script connector protocol

- Called as `<path> stream|exec|prepare`; host table as JSON on fd 3 (then EOF).
- `exec`: remote argv after `--`, command line in `$MMUX_CMD`; stdin/stdout/stderr are the command's.
- `stream`: after setup, stdin/stdout is the byte stream to `mmuxd bridge` (end with `exec … mmuxd bridge`).
- Progress/prompts out on fd 4, answers in on fd 5 (JSON lines):
  - `{"step":"Checking VPN","state":"ok"}`
  - `{"prompt":"Okta verification code","secret":true,"id":"otp"}` → `{"id":"otp","value":"482913"}` (or `"cancelled":true`)
  - `{"open_url":"https://…"}`, `{"notify":"Cert valid until 18:40"}`
- Exit: 0 ok · 75 retry · 77 reauth · other fatal. Env: `MMUX_HOST`, `MMUX_TARGET`, `MMUX_REMOTE_MMUXD`.

## QUIC

1. Host: `mmux daemon quic-pair` → pairing blob / fingerprint. Listen: `mmux daemon serve --quic 0.0.0.0:7787`
   (or `daemon.toml [quic] listen`, or `$MMUX_QUIC_LISTEN`; kept across re-exec upgrades).
2. Mac: `mmux daemon quic-pair --client` → this machine's client fingerprint; on the host
   `mmux daemon quic-pair --authorize sha256:<hex> --label mac` (`--revoke` removes).
3. Config: `[connectors.q] kind = "quic"`, `fingerprint = "sha256:…"`, `addr = "{target}:7787"`; `[hosts.x] connect = "q"`.

## Bootstrap (remote install)

1. Probe: `uname -sm; ~/.local/bin/mmuxd --version` + sha256 + service manager.
2. Decide by `$MMUX_BOOTSTRAP`: `auto` (missing or older) · `hash` (sha differs) · `always` · `never`.
3. Pick `<dist>/<triple>/mmux`; its sha256 must equal the hash embedded at build time
   (`EMBEDDED_HASHES`, from `$MMUX_DIST_MANIFEST` / `$MMUX_DIST/SHA256SUMS` / `target/dist/SHA256SUMS` when the
   CLI/app was compiled). No embedded hash or a mismatch → refused.
4. Upload to `~/.local/bin/mmux.new`, verify remotely, `mv`, link `~/.local/bin/mmuxd -> mmux`, `mmuxd upgrade`.
5. Service: systemd `--user` `mmuxd.service` (+ linger hint) or launchd `dev.mmux.mmuxd`; none → the bridge starts
   the daemon on demand.

Dist dir: `$MMUX_DIST` → `mmux.app/Contents/Resources/dist` → `<workspace>/target/dist`.
`mmux host test <name>` exit codes: 0 ok · 2 config · 3 prepare · 4 exec/probe · 5 bootstrap · 6 stream/handshake.
