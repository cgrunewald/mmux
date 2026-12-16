# Fleet, network.toml, relay.toml, hooks

Sources: `docs/apps.md` §2, §4, §9–11; `docs/relay.md`; `harness/apps/CONTRACTS.md` §9.2–9.8;
`crates/mmux-cli/src/{fleet,net,hub,relay}.rs`.

## Fleet CLI

```text
mmux fleet enroll <host>…              pin the fleet key on each host (config.toml names), signed roster v+1
mmux fleet enroll <host>… --replace-key [--yes]   a host answers fleet_mismatch: see below
mmux fleet label <host> <label>… [--rm]
mmux fleet network <network.toml>      validate (file:line:col), sign, push
mmux fleet docs [--json]               roster, policy, placement, network held by this controller
mmux net status [--on a,b] [--json]    per machine: fabric, hub, up/connecting/unreachable, rtt, durable queued
mmux net path <a> <b> [--json]         e.g. omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
mmux hub run --fabric F --listen wss://HOST:PORT/bus [--tls-cert F --tls-key F | --self-signed DIR]
             [--node NAME] [--socket PATH] [--config relay.toml] [--tokens FILE]   (ws:// = loopback only)
```

Exit: 0 ok · 1 error · 2 usage/invalid · 3 denied · 4 unreachable · 8 verification failed (another fleet's key).
The CLI uses the running app's controller when its ctl socket answers; `--headless` makes the CLI the controller.

### Recovering from fleet_mismatch: `--replace-key`

`mmux fleet enroll <host>… --replace-key [--yes]`. Use it when a machine answers
fleet_mismatch: it trusts a fleet key this controller doesn't have, usually because the old
key was lost (app reinstalled, `~/.config/mmux/fleet/fleet.key` deleted). Each host drops the
fleet key it has pinned, every doc signed by it (roster, policy, placement, network), its
machine key and the app instances those docs placed there. It then enrolls under this
controller's key, without restarting mmuxd. If this controller's own docs were signed by the
lost key, they are dropped too (installed apps must be reinstalled; `labels.toml` stays). It
asks for confirmation on a terminal; without one, pass `--yes`. Only the app, tools outside
mmux panes, and the Mac's own connection may do this; panes, plugins and bus messages cannot.
Replace every machine of the old fleet, then reinstall your apps.

With the app running, the CLI sends this to the app's controller; the app's relay then drops
the docs it held for the old key and routes by the new fleet at once (no app restart). The
Mac's own daemon is replaced only when you name it (`mmux fleet enroll <this-mac> atlas
--replace-key`); otherwise it joins with a plain enroll, which fails with fleet_mismatch
while it still pins the old key.

Placement selectors (app.toml `where` / `prefer`): `label:x`, `os:linux|macos`, `arch:arm64|x86_64`,
`fabric:<name>`, `node:<name>`, `role:<r>`, `gpu`, `power:ac`, `mem>=<GiB>`; `!` negates.

## network.toml (control node only; distributed signed)

```toml
[[fabric]]
name      = "devboxes"
machines  = ["label:devbox"]
link      = "ws"
hub       = "wss://mmux-hub.dev.internal/bus"
auth      = { kind = "token", env = "DEVBOX_IDENTITY_TOKEN" }
heartbeat = "1s"
resume    = true

[[hub]]
fabric = "devboxes"
on     = "beads-hub"
listen = "wss://0.0.0.0:8443/bus"
tls    = "self-signed"

[[fabric]]
name     = "home"
machines = ["omarchy", "atlas"]
link     = "relay-mac"
hub      = "mac"

[[gateway]]
on      = "mac"
fabrics = ["home", "devboxes"]

[[link]]
name   = "tailscale"
driver = "ws"
url    = "wss://beads-hub.ts.net:8443/bus"
fabric = "devboxes"

[machines.omarchy]
links = ["tailscale", "relay-mac"]   # tried in order
```

Rules: unique names; each fabric exactly one hub; a `[[hub]]` per non-`mac` hub; token env `[A-Z_][A-Z0-9_]*`;
custom `[[driver]]` needs `sha256` and an app's consent. A bad file never replaces the active doc.
Without a network doc every machine reaches the Mac relay.

Reading `mmux net status`:

```text
omarchy · network v1 · 1 durable queued
  devboxes: hub beads-hub up 2m · rtt 3 ms
  home: hub mac unreachable 40s · 1 durable queued · links: tailscale down, relay-mac down
```

## relay.toml (`$MMUX_RELAY_CONFIG` → `$XDG_CONFIG_HOME/mmux/relay.toml` → `~/.config/mmux/relay.toml`)

```toml
allow = [
  "forge -> atlas topic:deploy.**",
  "atlas -> forge port:5432",
  "* -> mac topic:notify.*",
]
# builtin = { agents = false }   # drop the built-in "* -> mac topic:agent.*, topic:notify.agent"

[[bridge]]
id   = "pg"
from = "atlas:5432"     # listens on atlas 127.0.0.1:5432
to   = "forge:5432"     # connects forge 127.0.0.1:5432

[push]
atlas = ["~/mmux-hooks/db"]      # hook.toml / plugin.toml bundles installed on every (re)connect
```

- Node: a name, `mac` (the Mac's own node), `*`. Caps: `topic:<pattern>` (`*` one segment, final `**` one or more), `port:<n>`, `port:*`.
- Any error rejects the whole file (previous rules stay; message `relay.toml:<line>: …`).
- CLI edits in place: `mmux relay allow|deny '<rule>'`, `mmux bridge add|rm|list`, `mmux push <dir> --hosts a,b` / `push rm`.
- Every form takes `--config PATH`.

## Hooks (`hook.toml`, pushed to a node)

```toml
name = "db"
on = ["deploy.**"]          # run per matching signal
serve = ["db.migrate"]      # request patterns: stdout is the reply
run = ["/bin/sh", "run.sh"] # bundle-relative argv
timeout_ms = 10000          # ≤ 60000
```

stdin = data JSON; env `MMUX_BUS_ID/TOPIC/FROM/KIND/HOPS`, `MMUX_NODE`; `mmux` is on PATH. ≤ 4 concurrent runs,
stdout ≤ 256 KiB, bundles ≤ 768 KiB, sha256-pinned. Messages drop after 4 hops.
Example: `plugins/examples/agent-notify` (push it to remote nodes only).
