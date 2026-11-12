# Hosts and connectors: every key

Sources: `crates/mmux-core/src/connector/{config,ssh,script,quic,auto,transport}.rs`, `crates/mmuxd/src/quic.rs`, `crates/mmux-model/src/config.rs`
(`parse_host`, `[ui]`), `crates/mmux-core/src/bootstrap/mod.rs`, README "Quick start".

## `[hosts.<name>]`

| key | default | meaning |
| --- | --- | --- |
| `connect` | `"ssh"` | `ssh`, `local`, or a `[connectors.<x>]` name |
| `target` | the host name | what the connector dials (`user@host`, an ssh alias, an id) |
| `user` | — | user for the connector |
| `ssh_args` | `[]` | extra ssh options (after the connector's `args`) |
| `remote_mmuxd` | `~/.local/bin/mmuxd` | daemon path on the host |
| `transport` | `"auto"` | ssh hosts: `auto` (QUIC once provisioned, ssh fallback) · `quic` (no ssh fallback for the stream) · `ssh` (opt out, never provisions) |
| `quic_port` | `7787` | UDP port provisioning enables on the host (a `[quic] listen` already in its daemon.toml wins) |
| `quic_addr` | the host's Tailscale IP | dial this instead (`{target}`, `{host.<key>}` expand), e.g. a MagicDNS name |
| `quic_bind` | unset (Tailscale only) | escape hatch for hosts without Tailscale: the host listens here (`"0.0.0.0:7787"` = every interface, exposed to the LAN/internet) and the Mac dials `<ssh HostName>:<port>` |
| `quic_timeout` | `"1500ms"` | QUIC handshake budget before falling back to ssh (`"2s"`, or integer ms) |
| `quic_retry` | `"10m"` | after QUIC failed on a network, try it there again after this long |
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

`interactive = true` requires the CLI terminal. The app rejects it with a configuration error. Use the script connector for prompts. Prepare has a two-minute timeout, including waiting for other hosts.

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

## QUIC (default for ssh hosts, over Tailscale)

```text
first connect:  ssh probe/install → ssh: mmuxd quic-provision --authorize <this Mac> --label <mac>
                  host: pins the cert (~/.config/mmux/quic/authorized_clients), daemon.toml [quic] listen = "tailnet:7787",
                        SIGHUP → the running daemon binds its Tailscale address(es) (older daemon: re-exec handoff);
                        sessions untouched; reports its Tailscale IPs (+ MagicDNS name if the tailscale CLI is there)
                  Mac:  daemon fingerprint + port + tailnet IPs → $XDG_DATA_HOME/mmux/transport.json (not config.toml)
every connect:  host has no Tailscale address → ssh ("no tailscale on <host>"); asked again on the next connect
                this Mac has none            → ssh ("no tailscale on this Mac")
                QUIC <tailnet IP>:7787 within quic_timeout ─ ok ─► stream (Wi-Fi change = migration, no reconnect)
                  └ UDP blocked / port closed / timeout → ssh bridge now; remembered per host + network (log line);
                    the address is re-learned over ssh on the next connect
                  └ pin mismatch → Fatal error "QUIC pin mismatch": never re-paired silently (`mmux host unpair <host>`)
                  └ daemon refused our cert (revoked) → ssh now, provision again over ssh
```

1. Nothing to configure. `mmux hosts` / `mmux host test <h>` / `mmux net status` show `quic <addr>` or `ssh (why)`;
   the app's sidebar row says `connected · quic|ssh`. Log lines (`tracing`): fields `host`, `transport`, `err`.
2. Tailscale is the network boundary, pinning is the auth. The host binds only addresses in 100.64.0.0/10 and
   fd7a:115c:a1e0::/48, found by scanning its interfaces (no `tailscale` CLI needed), and rescans every 5 s:
   a tailnet that comes up later, changes address or goes away is followed, the daemon never exits over it.
   Corporate networks that block UDP (e.g. Stripe offices/VPN, which may also block Tailscale's direct paths):
   automatic ssh fallback; only the label changes.
   QUIC is tried again on a network change or after `quic_retry`. A live ssh session is not switched to QUIC
   mid-flight; the next reconnect is.
3. Opt out: `transport = "ssh"` (per host). Host side: `daemon.toml [quic] provision = false` keeps the listener off.
4. Pair a phone with a QR code: `mmux quic pair-token --label iphone --host atlas [--ttl 10m]` prints a one-time
   `mmux://pair?…` link (daemon fingerprint, tailnet addresses, token). The phone connects over QUIC with its own
   cert and sends `pair.claim {token, label}`; the host pins it and the same connection carries on. Tokens: 32
   random bytes, stored hashed (0600), single use, expire; unpaired certs are admitted only while a token is live
   and may call nothing but `pair.claim`; 5 failed claims/min per source IP, then that source is dropped.
   By fingerprint instead: `mmux quic authorize sha256:<fp> --label iphone --host atlas` (or `--all-hosts`).
   `mmux quic clients [--host H]` (label, fp, paired, last seen), `mmux quic revoke <fp|label> --host H`.
   Rust: `mmux_core::connector::transport::{create_pair_token, authorize_client, revoke_client, list_clients}`
   (over the host's connector, i.e. ssh); wire types `mmux_quic::pairing`.
5. `mmux host unpair <host>`: revoke this Mac's cert there + forget the pin (next connect provisions again).
   A client that still has ssh access re-authorizes itself on its next connect: revoke ssh access to lock it out.
6. Security: by default only the tailnet can reach the listener. Both sides pin certificates (TLS 1.3 mTLS,
   ALPN `mmux/1`, no CA, no 0-RTT); a client without a pinned cert never reaches the protocol; nothing listens on
   TCP. `quic_bind = "0.0.0.0:7787"` (hosts without Tailscale) exposes UDP 7787 on every interface: anyone who can
   reach it can run the server half of a TLS handshake (learns a self-signed `mmux` cert is there, costs CPU) and,
   while a pairing token is live, try to claim it. Firewall it to your networks.
7. Host side by hand: `mmux daemon quic-provision [--authorize fp --label L] [--revoke fp|label] [--list]
   [--no-listen] [--port P] [--bind ADDR] [--pair-token --label L --ttl SECS]` prints one JSON line.
   daemon.toml `[quic] listen`: `"tailnet:7787"` (Tailscale addresses, followed) or an explicit `addr:port`.
8. Upgrading from the first QUIC release (it provisioned `listen = "[::]:7787"`, every interface): the next ssh
   connect rewrites that to `"tailnet:<same port>"` and the running daemon re-binds (no restart); a host without
   Tailscale then has no listener until it joins a tailnet (or set `quic_bind`). A hand-set `0.0.0.0:…` is kept. Manual connectors still work: `[connectors.q] kind = "quic"`,
   `fingerprint = "sha256:…"`, `addr = "{target}:7787"` (pair with `mmux daemon quic-pair [--client|--authorize]`).

### Phones (mmux-client)

- Pairing: `mmux pair --qr [--host H]… [--all-hosts] [--label iPhone] [--ttl 10m] [--json]` or the app's "Pair a phone…" sheet. Per host the QR carries name, tailnet addresses (MagicDNS first), daemon fingerprint, a one-time token (10 min) and its expiry; never a key.
- The phone dials over Tailscale (the app's VPN), pins the daemon, presents its own cert, sends `pair.claim{token,label}`; the daemon authorizes it and the connection continues.
- Errors on the phone: `Unreachable` ("is Tailscale connected on this phone?"), `Claim` (token invalid/expired/used/rate limited: Regenerate), `Auth` (pin mismatch, revoked).
- Revoke/list: `mmux quic revoke <fp|label>`, `mmux quic clients`. Details: docs/mobile.md.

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
