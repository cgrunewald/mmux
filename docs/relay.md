# mmux relay: user guide

Machines that can't reach each other exchange **signals**, **requests** and
**TCP streams** through your Mac. Design and wire details: `docs/relay.html`;
seams: `harness/CONTRACTS.md`.

## 1. The picture

```text
                       ┌──────────── Mac ─────────────┐
                       │  relay (app, or `mmux relay`) │
                       │  relay.toml: allow / bridge / │
                       │              push             │
                       └──┬──────────┬──────────┬──────┘
             dials out ─► │ ssh/QUIC │          │ unix socket
                          ▼          ▼          ▼
                     atlas:mmuxd  forge:mmuxd  mac:mmuxd (the Mac's own node)
                     hooks, plugins, `mmux signal`/`listen`, 127.0.0.1 listeners
```

1. **Outbound only.** The Mac dials every node; nothing on the Mac listens on
   a network interface. Bridge listeners on nodes bind `127.0.0.1` only.
2. **Hub and spoke.** Nodes never talk to each other. Every message and
   every bridged byte goes node → Mac → node.
3. **Deny by default.** No rule in `relay.toml`, no delivery. A node may always
   signal itself.

## 2. relay.toml

Path: `$MMUX_RELAY_CONFIG`, else `$XDG_CONFIG_HOME/mmux/relay.toml`, else
`~/.config/mmux/relay.toml`. A missing file = deny everything. The relay
re-reads it every second.

```toml
allow = [
  "forge -> atlas topic:deploy.**",   # forge may signal/request deploy.* on atlas
  "atlas -> forge port:5432",         # bridges from atlas may reach forge:5432
  "* -> mac topic:notify.*",          # any node may notify the Mac
]

[[bridge]]
id = "pg"              # optional; default "<from>-<port>-<to>-<port>"
from = "atlas:5432"    # listen on atlas 127.0.0.1:5432
to = "forge:5432"      # connect to forge 127.0.0.1:5432

[push]
atlas = ["~/mmux-hooks/db"]   # bundle dirs (hook.toml or plugin.toml) installed on atlas
```

1. **Rule:** `<src> -> <dst> <cap>[, <cap>...]`
   - node: a name (`[a-z0-9][a-z0-9._-]*`), `mac` (the Mac's own node) or `*`
     (any node, the Mac included). `mac` means the Mac's own node everywhere:
     in rules, in bridge `from` / `to` (`to = "mac:8080"`) and in
     `mmux signal --to mac`.
   - cap: `topic:<pattern>` | `port:<n>` | `port:*`. Topic caps never grant
     ports and vice versa. Edges are directed.
2. **Topic patterns:** dotted segments of `[a-z0-9_-]`; `*` = exactly one
   segment; a final `**` = one or more.
   - `deploy.*` matches `deploy.done`, not `deploy.a.b`.
   - `deploy.**` matches both, not `deploy`.
3. **Bridge** needs `<from> -> <to> port:<to-port>`; without it the bridge is
   down with `denied: mmux relay allow '…'`.
4. **Any error rejects the whole file**: the previous config stays active and
   the relay reports `relay.toml:<line>: <message>`.
5. **Built-in rule** (on with no file too): `* -> mac topic:agent.*,
   topic:notify.agent`, so every node's agent signals (`agent.state`, the
   agent-notify example's `notify.agent`) reach the Mac's bus. It is not in
   `allow`; `mmux relay list` shows it marked `(built-in)` and `mmux relay
   check atlas mac agent.state` allows it. Opt out with a top-level key
   (rules only allow, so there is no deny line to write):

   ```toml
   builtin = { agents = false }   # or [builtin] agents = false
   ```

   With it off, those topics need an ordinary `allow` rule again. Agent state
   in the app does not depend on this rule (it travels on the control
   connection); only hooks/plugins listening on the Mac's bus do.

## 3. CLI

### On any node (talks to `$MMUXD_SOCKET`)

```text
mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]
mmux listen <pattern>... [--once] [--json]     # JSON lines: {"id","topic","from","kind","data"}
```

1. No `--to` = broadcast to every node the policy allows (signals only).
   `--to mac` = the Mac's own node, whatever the relay names it.
2. `--wait` sends a **request**: one handler replies; the reply JSON is printed.
3. Exit codes: `0` ok · `2` usage · `3` denied · `4` relay down · `5` timeout ·
   `6` no handler.

```sh
mmux signal deploy.done '{"sha":"abc"}' --to atlas         # on forge
mmux signal db.migrate '{}' --to atlas --wait              # → {"migrated":true}
mmux listen 'notify.*' --json                              # on the Mac
mmux signal notify.migrated '{"node":"atlas"}' --to mac    # on atlas → the Mac
```

### On the Mac

```text
mmux relay [run] [--hosts a,b] [--config PATH] [--json]   # headless relay, foreground
mmux relay allow '<rule>' | deny '<rule>' | list | check <from> <to> <topic|port:N>
mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | rm <id> | list
mmux push <dir> --hosts a,b | push rm <dir> --hosts a,b
```

1. `relay run`: connects to the `config.toml` hosts (`--hosts` limits them)
   plus the local daemon (node `local`; address it as `mac`); one line per
   event.
2. `allow` / `deny` / `bridge` / `push` edit `relay.toml` in place: comments
   kept, a broken file is never rewritten, writes are atomic, new files `0600`.
3. `check` exits `0` allowed / `3` denied and prints the allow command.
4. `push` validates the bundle and adds its absolute path under `[push]`;
   `push rm` drops it (bundles already installed stay on the host).

## 4. Hooks (`hook.toml`)

A hook is a directory pushed to a node; it runs once per matching message.

```toml
name = "db"
on = ["deploy.**"]         # signal patterns: run per message
serve = ["db.migrate"]     # request patterns: stdout is the reply
run = ["/bin/sh", "run.sh"]  # bundle-relative argv allowed
timeout_ms = 10000         # ≤ 60000
```

```sh
#!/bin/sh
# run.sh: stdin = data as JSON; env MMUX_BUS_ID/TOPIC/FROM/KIND/HOPS, MMUX_NODE
case "$MMUX_BUS_TOPIC" in
  db.migrate)  echo '{"migrated": true}' ;;                 # the reply
  deploy.done) mmux signal notify.migrated --to mac ;;      # mmux is on PATH
esac
```

1. cwd = the bundle dir; stdout ≤ 256 KiB (JSON if it parses, else a string).
2. Exit ≠ 0 → error reply with the last 2 KiB of stderr. Timeout kills the
   process group.
3. ≤ 4 concurrent runs per hook, ≤ 64 queued, then `Busy`.
4. Install: list the dir under `[push] <node>` (`mmux push <dir> --hosts
   <node>`); the relay installs it on every (re)connect.

## 5. Plugins on the bus

`plugin.toml`:

```toml
name = "bus-echo"
exec = ["node", "dist/main.mjs"]
activation = ["signal:deploy.**"]   # started by the first matching signal
permissions = ["bus.publish"]       # needed to publish

[bus]
serve = ["echo.**"]                 # request patterns this plugin answers
```

TypeScript (`@mmux/plugin-sdk`, see `plugins/examples/bus-echo`):

```ts
import { Plugin, type BusMsg } from "@mmux/plugin-sdk";

new Plugin()
  .serve("echo.**", (m: BusMsg) => m.data)               // reply = request data
  .onSignal("deploy.**", async (m: BusMsg, p: Plugin) => {
    await p.publish("echo.seen", { id: m.id }, { to: m.from });
  })
  .run();
```

Rust (`mmux-plugin-sdk`):

```rust
use mmux_plugin_sdk::{Plugin, PublishOpts};

fn main() {
    Plugin::new()
        .serve("echo.**", |_ctx, m| Ok(m.data))
        .on_signal("deploy.**", |ctx, m| {
            let opts = PublishOpts { to: Some(m.from.clone()), ..Default::default() };
            let _ = ctx.publish("echo.seen", m.data, opts);
        })
        .run()
        .unwrap();
}
```

Several handlers may match a request: the most specific pattern (most literal
segments, then most segments) answers.

## 6. Durable delivery

1. Opt-in per signal: `--durable` (SDK: `durable: true`), TTL `--ttl`
   (default 1 h).
2. The sending daemon keeps the message on disk until the relay acks it,
   including while no relay is attached (`mmux signal` prints queued, exit 0).
3. The relay acks only after every allowed target accepted it; an offline
   target means no ack, and the origin redelivers every 30 s while attached.
4. Receivers dedupe by message id (last 4096), so a redelivery runs a hook
   once.
5. Non-durable signals with no relay fail at once: exit `4` (relay down).

## 7. Hops and loop protection

1. **No echo, only for copies already handled locally**: a signal whose
   `local_done` flag is set is never delivered back to the node it came from
   (durable: acked). Only the daemon's own `agent.state` copy toward `mac` sets
   it: the origin dispatched that copy to its hooks and listeners first, so on
   the Mac's own daemon (node named by hostname) the relayed copy would be a
   second one. Every other signal addressed back to its origin is delivered
   like any other: `mmux signal X --to mac` run on the Mac reaches the Mac's
   own listeners exactly once, and so does the agent-notify example for the
   Mac's own agents. The flag is omitted on the wire when false, so older
   peers are unaffected. Requests are never skipped: `--to mac --wait` from
   the Mac is served.
2. Every delivery increments `hops`; hooks and plugins that publish while
   handling a message carry its count forward (`MMUX_BUS_HOPS`, the SDKs do it).
3. The relay drops a message past 4 hops (`Routed ok:false, dropped: more than
   4 hops`), so two hooks that republish to each other stop on their own.

## 8. Bridges

```text
 client ─► atlas 127.0.0.1:5432 ══ PORTFWD ══► Mac (splice) ══ PORTFWD ══► forge ─► 127.0.0.1:5432
```

1. Up = listening on `from` ∧ `to` connected ∧ allowed ∧ not killed. The
   inspector / `relay run` show `BridgeUp` / `BridgeDown <reason>`.
2. Flow control both ways: at most one 512 KiB window held on the Mac per
   direction.
3. No half-close: a client's EOF ends both directions (read the reply before
   you shut down writing).
4. ≤ 256 live connections per listener; more are accepted and closed.
5. Kill from the inspector (`relay kill-bridge <id>`): live connections close;
   the bridge stays down until `relay.toml` changes or the relay restarts.

## 9. Security model

1. **Deny by default**: every topic edge and every bridge port needs a rule
   (one built-in, §2.5, which `builtin = { agents = false }` removes).
2. **`from` is the relay's**: a message's sender is the connection it arrived
   on; whatever the node claimed is overwritten. A rule `forge -> atlas` can't
   be used by atlas pretending to be forge.
3. **Outbound only**: the Mac opens no ports; node listeners are loopback-only.
4. **Pushed code is sha256-pinned**: the relay installs only bundles listed
   under `[push]` for that host; the daemon verifies the sha256 of the files it
   received, refuses `..`/absolute paths and bundles over 768 KiB. Same sha =
   no-op.
5. Only the attached relay connection may `relay.listen` or install bundles.
6. Bus `data` is user data: never logged above `trace`.

## 10. Troubleshooting

Logs first: `mmux logs --since 10m --level warn` (every process on this machine; `mmux logs level debug` turns detail up without a restart); another machine's with `--node forge`, the whole fleet's with `--all-nodes`. See [logging.md](logging.md).

| Symptom | Cause → fix |
| --- | --- |
| `mmux signal` exit 3 | No rule. The relay prints / toasts the exact `mmux relay allow '…'`; run it. |
| exit 4 | No relay attached to this node (Mac app closed, `mmux relay` not running, or host not connected). Use `--durable` to queue. |
| exit 5 | The request's handler took longer than `--timeout`. |
| exit 6 | No hook/plugin on the target serves that topic (`hook.list`, check `serve`). |
| Node keeps detaching | **Last relay wins**: the app and a headless `mmux relay` both attached the same daemon and take it from each other. Run one. |
| `relay.toml:<n>: …` in the feed | The file didn't parse; the previous rules still apply. Fix line `n`. |
| Bridge `denied: …` | Add the `port:` rule it prints (`topic:` rules don't grant ports). |
| Bridge `listen on atlas:5432: …` | Port busy on atlas; free it or change `from`. |
| Hook never runs | Not in `[push]` for that host, `on` doesn't match, or the topic edge is denied. `mmux relay check <from> <to> <topic>`. |
| Hook loop stops after 4 runs | Hop limit (§7): working as intended. |
| Relay traffic to a machine is slower on some networks | Its connection fell back from QUIC to ssh: `mmux hosts` / `mmux net status` show `ssh (fallback: …)` (UDP blocked, e.g. a corporate network: nothing to fix, QUIC is retried on the next network change or after `quic_retry`) or `ssh (no tailscale on …)` (QUIC runs over Tailscale: bring Tailscale up on that side, or set `quic_bind` for a host without it). |
| `mmux net status` shows `up (attaching)`, sends get `no_route` | The fabric's link is up but its hub has not re-attached over the new session yet (§11). Normally gone in tens of ms; scripts: `mmux net wait <node>` before sending. Stuck: the hub cannot drive the node (check the hub's log). |

## 11. Fabric links: `up` vs `attached`

With a signed network doc, a node reaches some fabrics through a hub it dials
(`[[fabric]] link = "ws"` or a `[[link]]` driver). Two things must hold before
a message leaves on such a fabric:

```text
 node ══ link session ══► hub         state: connecting → up        (transport + session handshake)
 node ◄── hub's HostConn ── hub       attached: false → true        (the hub opens its connection over
                     relay.attach{fabric}                             that session and attaches)
```

1. **`state`** (`net.status` / topic `net.link`): `connecting` · `up` · `stale`
   (no pong within the stale window) · `down` · `closed`. It describes the link only.
2. **`attached`** (`true`/`false`, plus `attached_since_ms`): the bus holds the
   hub's attachment for the fabric **over the link's current session** and the
   link is `up`. This is exactly the router's set of usable fabrics: a send
   routes over a fabric only while it is `attached`.
3. **The window.** After a (re)dial the link reads `up` first; the hub's
   connection for the node moves onto the new session after its reconnect
   backoff (20 ms ± 20 %) and re-attaches. Until then sends to nodes behind that
   fabric fail with the retryable `no_route` (SDK calls retry; `--durable`
   messages queue). An attachment made over an earlier session (plan replaced,
   resume lost) does not count. A resumed session keeps its attachment.
4. **Seeing it.** `mmux net status` prints `up (attaching)` in the window;
   `--json` carries `attached`. `net.link` fires when `attached` changes.
   Daemons from before this field send no `attached` key (read it as unknown;
   `up` is all they can say).
5. **Waiting for it.** `mmux net wait <node> [--fabric f,g] [--timeout 30s]
   [--json]` exits `0` once every fabric of the node (or each `--fabric`) is
   attached, so a send right after routes; `4` (with what is still missing) if
   not within the timeout. Fabrics on the Mac relay (`relay-mac`) and a hub on
   the node itself are attached exactly when `up`.

