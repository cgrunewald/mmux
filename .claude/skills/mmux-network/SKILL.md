---
name: mmux-network
description: Add and connect machines in mmux. Covers config.toml host entries (`[hosts.X]`, ssh config, password ssh, OTP/VPN/Kerberos connectors, QUIC by default over Tailscale with ssh fallback (`transport`, `quic_bind`, `mmux quic pair-token|authorize`, `mmux host unpair`), auto_connect, `[[hook]] blocks = "connect"` gates), the remote mmuxd bootstrap and its embedded binary hashes, the fleet (`mmux fleet enroll/label/network/docs`, `mmux net status/path`, hubs), the Mac relay (`relay.toml`, `mmux relay run` headless, bridges, push), and troubleshooting with `mmux host test`. Use when someone says "add my server", "connect to <host>", "it asks for a password/OTP", "host is offline/reconnecting/failed", "update mmuxd on a host", "label a machine", "set up a hub", "relay/bridge a port", "touch my key before connecting", or "why can't machine A reach B".
---

# mmux network: machines, connectors, fleet, relay

```text
 Mac app / mmux CLI ──connector (ssh | command | script | quic | local)──► host: ~/.local/bin/mmuxd bridge
     │   ssh hosts: transport = "auto" (default): QUIC udp/7787 over Tailscale once provisioned over ssh, else the ssh bridge
     │                    first connect: probe → upload mmux (sha256-checked) → mmuxd upgrade → service → quic-provision
     ├─ relay (deny by default, relay.toml)    signals / requests / TCP bridges, hub-and-spoke via the Mac
     └─ fleet (signed roster + labels + network.toml)   apps' roles placed by label, hubs/gateways
```

Config: `$MMUX_CONFIG`, else `~/.config/mmux/config.toml`. Reference tables:
[references/connectors.md](references/connectors.md) (every host/connector key, script protocol, QUIC, bootstrap),
[references/fleet-relay.md](references/fleet-relay.md) (fleet, network.toml, relay.toml, hooks).

## A. Add a machine

1. Plain ssh (uses `~/.ssh/config`, agent, ProxyJump, ControlMaster):

```toml
[hosts.atlas]                 # name: sidebar label, `mmux ls atlas`, `atlas/t3`
target = "me@atlas.example.com"   # default: the name itself (so a ~/.ssh/config Host alias is enough)
color  = "#ff8fb1"            # optional machine color
# ssh_args = ["-F", "/path/ssh_config"]   # extra ssh options
# auto_connect = false        # don't connect at launch; sidebar says "click to connect"
# default_session = "main"    # env = { FOO = "bar" }  shell = "/bin/zsh"
```

   - Or from a shell: `hc machine add me@atlas.example.com --name atlas` (appends `[hosts.atlas]`, keeps comments).
   - Names `hc` accepts: `[a-z0-9][a-z0-9_.-]{0,31}`, not `local`.
2. Check it parsed: `mmux hosts` → `atlas  ssh  me@atlas.example.com` (offline; no connect).
3. Connect: `mmux host test atlas` (5 steps: config → prepare → exec probe → bootstrap → stream + handshake).
   - It **installs/upgrades mmuxd** on the host; `--no-install` only reports.
4. Use it: `mmux new atlas` (session, attached; `C-\ d` detaches), `mmux ls atlas`, `mmux attach atlas:<session>`; in the app the host appears in the sidebar (`mmux app reload-config` if it was already open).

## B. Password ssh, OTP, VPN, bastions

1. **Password / keyboard-interactive ssh**: nothing to configure. mmux runs ssh with its own askpass; the connect sheet asks once per connect (one ControlMaster, `ControlPersist 10m`, under `/tmp/mmux-<uid>/`) and can remember it in the Keychain (`connect remember on`). `MMUX_SSH_ASKPASS=0` = plain ssh.
2. **VPN + Kerberos + bastion, CLI only** (`command` connector; `{target}`, `{remote_mmuxd}`, `{cmd}`, `{host.<key>}` templates):

```toml
[hosts.prod-box]
connect = "corp"
target  = "prod-box-17.internal"

[connectors.corp]
kind   = "command"
before = [
  { run = "corp-vpn status || corp-vpn up", interactive = true },
  { run = "klist -s || kinit",              interactive = true },
]
stream = "corp-ssh --bastion bastion.corp {target} -- {remote_mmuxd} bridge"
exec   = "corp-ssh --bastion bastion.corp {target} -- {cmd}"
upload = "corp-scp {src} {target}:{dst}"
reauth_on   = ["exit:255", "stderr~=(?i)token expired|kerberos"]
session_ttl = "10h"
```

The Mac app rejects `interactive = true`. Sign in separately and use noninteractive checks, or configure the prompt protocol below.

3. **OTP / MFA / SSO URL** (`script` connector): `[connectors.vault-mfa] kind = "script"`, `path = "~/.config/mmux/connectors/vault-mfa"`. The script is called `<path> stream|exec|prepare`, gets the host table as JSON on fd 3, asks the user via JSON lines on fd 4 (`{"prompt":"Okta verification code","secret":true,"id":"otp"}`) and reads answers on fd 5. Exit 75 = retry, 77 = reauth. Full protocol: references/connectors.md.
4. **QUIC is the default** for ssh hosts (`transport = "auto"`), **over Tailscale**: the first connect pairs over
   ssh (pins this Mac's cert, sets `[quic] listen = "tailnet:7787"` without restarting the daemon, learns the host's
   Tailscale IP), later streams go over QUIC to that IP (roams across Wi-Fi), and anything but a pin mismatch falls
   back to ssh silently (no Tailscale on either side, corporate UDP blocks).
   - Per host: `transport = "ssh"` (opt out) · `"quic"` (no fallback) · `quic_port`, `quic_addr`, `quic_timeout`, `quic_retry`.
   - No Tailscale on a host: `quic_bind = "0.0.0.0:7787"` (listens on every interface: exposed; see the reference).
   - Pair a phone (QR): `mmux quic pair-token --label iphone --host atlas`; or `mmux quic authorize sha256:<fp> --label iphone --all-hosts`; `mmux quic clients`, `mmux quic revoke <fp|label>`.
   - `mmux host unpair <host>`: revoke this Mac there and forget the pin. Manual `kind = "quic"` connectors still work.
   - Details + security of the listener: references/connectors.md "QUIC".
5. **Phone** (iOS/Android app on `mmux-client`): Tailscale on the phone and hosts; Mac "Pair a phone…" (palette/app menu) or `mmux pair --qr [--host H | --all-hosts] --label iPhone` shows one QR with a one-time token per host; the phone scans it and is paired (revoke: `mmux quic revoke <fp|label>`). Architecture, errors ("is Tailscale connected on this phone?"), Ghostty recipe: docs/mobile.md.

## C. Auto-connect and reconnect

```toml
[ui]
auto_connect = true            # connect configured hosts at launch, retry failed ones (default)
auto_connect_retry = "1m"      # first retry (doubles); seconds or "30s"/"1m"
auto_connect_max   = "15m"     # retry cap
```

- States: `connecting → connected`, `reconnecting` (live drop; sessions resume with snapshot + missed output), `disconnected`, `failed`.
- Retry now: `mmux app host reconnect atlas` (palette: `host reconnect atlas`).

### Hooks that gate connects (security key, Kerberos; docs/hooks.md)

```toml
[[hook]]                       # at launch and after 2 h away: remote auto-connects wait for it
name = "security-key"
on = ["startup", "resume"]
idle_after = "2h"
title = "Touch your security key"
run = "ssh-add -K"
blocks = "connect"

[[hook]]                       # before each matching machine connects (clicks too), once per launch / return
name = "prod-ticket"
on = "host-connect"
when = "host =~ /^prod-/"
run = "kinit --renewable"
blocks = "connect"
```

- Held: remote machines' automatic connects (startup / resume / wake / unlock hooks) or every connect of a `when`-matched machine (host-connect hooks). Local is never held.
- Failure / timeout / Skip / Cancel: the gate opens, machines connect anyway, toast "… didn't finish: connecting anyway" + Retry. A failed sheet awaiting Retry / Skip keeps it shut.
- `mmux hooks list` (blocks shown), `mmux hooks log` (results); `host-connect` / `host-disconnect` hooks without `blocks` just run after the change.

## D. The remote daemon (bootstrap, hashes, upgrades)

1. First connect probes `uname -sm; ~/.local/bin/mmuxd --version` + its sha256.
2. Installs only a binary whose sha256 is **compiled into the app** (from `scripts/dist.sh`'s `SHA256SUMS`); `$MMUX_DIST` files are never trusted on their own.
3. Uploads `~/.local/bin/mmux.new` → verify → `mv` → `~/.local/bin/mmuxd` link → `mmuxd upgrade` (re-exec: same pid, live panes survive) → registers `mmuxd.service` (systemd --user) or `dev.mmux.mmuxd` (launchd).
4. Policy `$MMUX_BOOTSTRAP` = `auto` (missing/older, default) · `hash` (sha differs; dev) · `always` · `never`.
5. Dist dir: `$MMUX_DIST`, else `mmux.app/Contents/Resources/dist`, else `<repo>/target/dist`. Targets: Linux x86_64/aarch64 (static musl), macOS arm64/x86_64.
6. Old daemon (banner `atlas: limited detection · update mmuxd`): `mmux host test atlas`.

## E. Fleet: labels and placement (for apps)

1. Enroll (pins the fleet key, signs the roster): `mmux fleet enroll atlas forge`. A host answers `fleet_mismatch` (exit 8; the old fleet key was lost) → `mmux fleet enroll <host> --replace-key [--yes]` (references/fleet-relay.md, "Recovering from fleet_mismatch").
2. Label: `mmux fleet label forge gh` (`--rm` removes). Apps place roles with `where`/`prefer = ["label:gh"]`.
3. Inspect: `mmux fleet docs [--json]` (roster, policy, placement, network).
4. Network (optional; default = every machine reaches the Mac relay): write `network.toml`, then `mmux fleet network network.toml` (validates with file:line:col, signs, pushes).
5. Diagnose: `mmux logs --node <machine> --since 10m --level warn` (that machine's daemon, app and CLI logs; `--all-nodes -f` for the whole fleet; `mmux logs level debug --node <machine>` for detail; `mmux logs bundle --node <machine>` for a report; docs/logging.md §8), `mmux net status [--on a,b] [--json]`, `mmux net path omarchy beads-hub`. Wait until a node routes: `mmux net wait devbox-7 [--fabric devboxes] [--timeout 30s]` (exit 0 = attached, 4 = not in time).
6. Hub on a machine: `mmux hub run --fabric devboxes --listen wss://0.0.0.0:8443/bus --self-signed <dir>`.
- `--headless` = never use the running app's controller (keys `$XDG_CONFIG_HOME/mmux/fleet/`, state `$XDG_DATA_HOME/mmux/fleet/`).

## F. Relay: signals, requests, port bridges via the Mac

1. Allow (deny by default; file `~/.config/mmux/relay.toml`, re-read every second): `mmux relay allow 'forge -> atlas topic:deploy.**'`.
2. Bridge a port: `mmux relay allow 'atlas -> forge port:5432'` then `mmux bridge add atlas:5432 forge:5432` (atlas `127.0.0.1:5432` → forge `127.0.0.1:5432`).
3. Test: `mmux relay check forge atlas deploy.done` (exit 0 allowed / 3 denied + the allow line), `mmux relay list`.
4. Headless relay on a Mac (no app): `mmux relay run [--hosts a,b]` in the foreground. Run only one: the app and a headless relay steal nodes from each other ("last relay wins").
5. Send / listen on any node: `mmux signal deploy.done '{"sha":"abc"}' --to atlas` · `mmux listen 'notify.*' --json`.

## Verify

1. `mmux hosts` lists the host with the right connector/target and its transport (`auto quic <addr>` or `auto ssh (why)`).
2. `mmux host test <name>` prints `welcome: proto … · mmuxd <version> …` then `<name>: all checks passed`, exit 0.
3. `mmux ls <name>` prints sessions (or `<name>: no sessions`).
4. Fleet: `mmux fleet docs` shows the machine in the roster with its labels; `mmux net status` shows `up`.

## Common errors

| Symptom | Cause → fix |
| --- | --- |
| `host test` exit 2 `[hosts.X]: connect = "c": no [connectors.c] …` | add the connector or fix `connect` |
| exit 3 (prepare) | a `before` step/script failed; run it by hand |
| exit 4 (exec/probe) | ssh can't reach/auth: `ssh -T <target> true`, check `ssh_args` |
| exit 5 `refusing to install …: no sha256 for <triple> embedded` / `does not match the embedded` | build mismatch: run `scripts/dist.sh`, rebuild the app/CLI; or install a released app |
| exit 6 (stream/handshake) | `~/.local/bin/mmuxd bridge` fails on the host; check `remote_mmuxd`, fish/odd shells are wrapped in `sh -c` |
| Hosts sit at `connecting…` at launch / after a break | a `blocks = "connect"` hook is waiting (its sheet is up): touch the key, or Skip → they connect anyway |
| Host keeps `reconnecting` | network/VPN: `host reconnect <name>`; `reauth_on` rules decide Retry vs Reauth |
| `mmux signal` exit 3 / 4 / 5 / 6 | no rule (run the printed `mmux relay allow …`) / no relay attached / handler timeout / nobody serves the topic |
| Bridge `denied: …` | add the `port:` rule; `topic:` rules never grant ports |
| `fleet` exit 8 | the machine pins another fleet's key |
| `QUIC pin mismatch: <host> presented sha256:…` (host failed) | the daemon's QUIC identity changed (reinstall) or UDP is intercepted; never re-paired automatically. Check the host, then `mmux host unpair <host>` and reconnect (or `transport = "ssh"`) |
| `mmux hosts` says `ssh (no tailscale on <host>)` / `(no tailscale on this Mac)` | QUIC runs over Tailscale: install/start Tailscale on that side (the host's daemon picks the address up by itself; the next connect re-learns it), or set `quic_bind` for a host without it |
| `mmux hosts` says `ssh (fallback: QUIC timed out …)` | UDP to the host is blocked on this network (corporate, hotel); nothing to fix. QUIC returns on a network change / after `quic_retry`; open UDP 7787 for QUIC there |
| `ssh (QUIC not set up: …)` | provisioning failed: old mmuxd (`mmux host test <h>` updates it), host has `[quic] provision = false`, or the daemon could not bind the port (`quic_port`) |
| `mmux net status` says `up (attaching)`; sends exit 4 / `no_route` | the link is up but the hub has not re-attached over the new session yet (normally tens of ms after a redial); script around it with `mmux net wait <node>`; if it stays, the hub cannot drive the node: check the hub's log (docs/relay.md §11) |
| Agent state from a host missing in the Mac's bus | relay built-in `* -> mac topic:agent.*` was turned off (`builtin = { agents = false }`) |
