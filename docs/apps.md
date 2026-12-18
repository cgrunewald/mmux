# Fleet apps

A fleet app is a small program split into roles (a server, a worker, a reporter) that mmux
places on your machines, supervises, and connects over the bus. The Mac signs what runs where
and who may talk to whom; every machine checks those signatures. Every example below is copied
from a file a passing test installs or asserts; the test is named next to it.

```text
 app.toml ── mmux apps install ──► consent plan ─y─► bundles pushed ─► signed docs ─► services start
                                                        (roster, placement, policy, network)
 role:beads-fleet/server ── bus request ──► the node the placement names, over the network:
   devbox-7 ─ws→ beads-hub                       (hub fabric)
   omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   (two fabrics joined by the Mac)
```

1. [Write an app](#1-write-an-app)
2. [Roles and placement](#2-roles-and-placement)
3. [Who may talk: `[talk]`](#3-who-may-talk-talk)
4. [The network: network.toml, hubs, links, drivers](#4-the-network)
5. [Install and consent](#5-install-and-consent)
6. [State: KV and queues](#6-state-kv-and-queues)
7. [Secrets](#7-secrets)
8. [Panels, status items, commands](#8-panels-status-items-commands)
9. [CLI](#9-cli)
10. [Failure modes](#10-failure-modes)
11. [Reading `mmux net status`](#11-reading-mmux-net-status)
12. [Trying it: the fake fleet](#12-trying-it-the-fake-fleet)
13. [Agent sessions: `app.agents`](#13-agent-sessions-appagents)
14. [Wrapping a CLI tool (gh, kubectl, bd…)](#14-wrapping-a-cli-tool-gh-kubectl-bd) <!-- f61 -->
15. [Scheduled jobs](#15-scheduled-jobs)
16. [Blobs: files and media across the fleet](#16-blobs-files-and-media-across-the-fleet)

## 1. Write an app

An app is a directory with `app.toml` and the files its services run. `mmux apps new <name>
--ts|--rust` scaffolds one (`--template job` scaffolds a scheduled job, §15). A role runs either a
`service` (a long-lived process, supervised) or, with `schedule` + `run`, a one-shot job on a cron
schedule:

```toml
# crates/mmux-fakefleet/tests/schedules.rs (BACKUP, excerpt)
[roles.nightly]
place    = { every = true, where = ["label:devbox"] }
schedule = { cron = "0 3 * * *", tz = "UTC", jitter = "5m", catch_up = "once", overlap = "skip", timeout = "30m" }
run      = { exec = ["sh", "job.sh"] }
```
 The reference app is `apps/beads-fleet/`: one machine holds a queue
of beads, workers on other machines claim them and run each in an interactive agent session
(Claude Code or Codex, tagged with the bead) that finishes it through an injected MCP tool.
`crates/mmux-fakefleet/tests/traces.rs` installs it on every trace.

```toml
# apps/beads-fleet/app.toml (excerpt)
name = "beads-fleet"
version = "0.1.0"

[roles.server]                 # exactly one machine; prefers the beads hub, else any
place    = { count = 1, prefer = ["label:beads-hub"] }
service  = { exec = ["node", "server.mjs"], restart = "always", health = "req:beads.ping" }
serve    = ["beads.claim", "beads.renew", "beads.heartbeat", "beads.done", "beads.release", "beads.note", "beads.list", "beads.add", "beads.summary", "beads.ping"]
grants   = ["agents.read"]     # the board's agent sessions per bead (read on the worker machines)
queue    = "work"              # hosted here: leases, expiry, durable on disk
failover = "none"              # the queue does not migrate

[roles.worker]                 # every machine labelled `worker`
place   = { every = true, where = ["label:worker"] }
service = { exec = ["node", "worker.mjs"], restart = "on-failure", health = "req:beads.worker.ping" }
serve   = ["beads.worker.ping", "agent.tool.*"]   # agent.tool.*: the bead_done / bead_note handlers (§17.7)
grants  = ["agents.spawn", "agents.control", "agents.tools", "agents.read"]

[talk]
"worker -> server" = ["topic:beads.*"]
"worker -> mac"    = ["topic:beads.badge"]
"server -> mac"    = ["topic:beads.changed"]
"mac -> server"    = ["topic:beads.list", "topic:beads.add", "topic:beads.summary"]
```

The worker is the same code on a devbox and at home (trace `same_code_at_home` checks that the
bundle files and version are identical on both):

```js
// apps/beads-fleet/worker.mjs (test/design-diff.sh checks this loop against the file)
const server = { role: "server" };

app.loop(async () => {
  const bead = await app.request(server, "beads.claim",
    { worker: app.node, max: app.config.max_agents },
    { timeout: "30s", key: app.newKey() });   // idempotent
  if (!bead) return app.sleep("10s");

  const job = beadJob(app, server, bead);   // bead_done / bead_note tools, the lease check
  const lease = app.keepAlive(server, "beads.renew", { id: bead.id, lease: bead.lease }, "60s", job.lost);
  const out = await app.agents.start({
    harness: app.config.harness ?? "claude", prompt: job.prompt, cwd: bead.repo,
    tags: { bead: bead.id }, tools: job.tools, yield: "pause",   // interactive: a human can step in
  }).then(job.run, job.failed);   // until the agent calls bead_done, exits or gives up
  lease.stop();
  if (!out.done && !out.lost)
    await app.request(server, "beads.release", { id: bead.id, lease: bead.lease }, { durable: true });
});
```

SDKs: TypeScript (`sdk/app-ts`, vendored into an app as `vendor/mmux-app-sdk.mjs`) and Rust
(`crates/mmux-app-sdk`). A service gets `$MMUX_APP_SOCKET`; `app.ready()` says hello; `serve`
answers requests, `request` asks a role, `signal` notifies.

**Every message is an envelope** the daemons sign. What the server's daemon dispatched for a
claim in trace `devbox_claims_a_bead`:

| field | value | meaning |
| --- | --- | --- |
| `app` | `beads-fleet` | set by the sender's daemon from the socket identity, never from params |
| `from` | `devbox-7` | the sending machine; signed |
| `sig` | `ed25519:…` | by `from`'s machine key, checked by every hub and daemon |
| `key` | the claim's `app.newKey()` | idempotency: a retry with the same key gets the first answer |
| `route` | `["beads-hub"]` | the hubs and gateways it crossed (`["mac"]` at home, `["mac", "beads-hub"]` across) |
| `to` | `role:beads-fleet/server` | resolved by the hub against the signed placement |

## 2. Roles and placement

`place` picks machines from the roster (`mmux fleet enroll`): `count = N` or `every = true`,
filtered by `where` (`label:x`, `node:x`, `power:ac`) and ordered by `prefer`. With no preferred
machine the solver falls back to the others in name order (beads-fleet's server lands on `atlas`
when no machine carries `label:beads-hub`).

### Placement follows the roster (GH #13)

The controller solves placement again whenever the roster changes (`mmux fleet label`, `--rm` too;
`mmux fleet enroll`; a machine reachable again), not only at install:

- A machine that no longer matches a role's `where` loses that instance (the doc push stops it);
  the other machines are untouched.
- An `every` role starts on each machine that now matches: the controller pushes the installed
  bundle from its cache and activates it there. A machine the bundle cannot reach now is left out
  (a warning) and placed when it is reachable again or on the next `mmux apps install`.
- A `count` role whose holder no longer matches moves exactly as a control failover moves it:
  `epoch + 1`, fenced (`committed = false`, nothing routes to it) until every hub of the app's
  fabrics holds the new placement, then committed. A role with a failover in flight is left alone.
- `mmux apps install` of an unchanged bundle (`0 chunk(s) sent`) solves again and applies the
  difference too.

### Stopping a role: `mmux apps stop` / `start`

```text
mmux apps stop demo/worker --node forge   → stopped demo/worker on forge: it stays stopped (restarts, re-installs, failover) …
                                               demo/worker: stops on forge
mmux apps status demo                     → demo/worker@forge  stopped (held)  -  restarts 0  v 3f2a91c0
mmux apps start demo/worker --node forge  → started demo/worker on forge
                                               demo/worker: starts on forge
mmux apps stop demo/server                → the whole role, every machine; `apps start demo/server` undoes it
```

A stop is an operator hold kept in the signed placement (`held` in the app's placement:
role → machines, or `*` for the whole role), so it survives a daemon restart, a re-install of any
version, label changes and failover. `--json` prints the hold and what moved.

- `every` role, `--node N`: no instance on N; the other machines keep theirs; N stays out even when
  it matches. Without `--node`: no instance anywhere, including machines that match later.
- `count` role, `--node N`: N is no candidate any more, so the instance **moves** to another
  matching machine (fenced like a failover). With nowhere else to go the stop is refused
  (reason `no_candidate`, the error names the held machines), nothing changed: stop the whole role.
- `count` role without `--node`: the role is **paused**: no instance anywhere, and failover does not
  move it (there is no holder to fail over). This is the choice for "stop it now": pausing never
  starts the role on another machine behind your back.
- `start <app>/<role> --node N` lifts N's hold; `start <app>/<role>` lifts every hold of the role
  (a whole-role stop is lifted only this way).

`mmux apps status` shows a held instance as `stopped (held)` (`reason: "held"` in `--json`); a
held role with no instance left anywhere shows as `<app>/<role>@*  stopped (held)`. Held
instances are never `missing` and do not make the app `degraded`. A re-install keeps the holds
(plan warning `held`).

A stopped role keeps its consented grants (GH #21). An install while it is stopped plans the
consent over the machines it is held on too: the machines it would run on with its holds lifted
(what `apps start` places), plus each machine named by a `--node` hold. No instance starts there,
but the signed policy keeps the role's grants on them, so `apps start` starts it with the grants
it had and signs no new consent. A new version that adds a grant to the held role asks for it on
those machines as well (`added` lists them; nothing is granted silently).

Instance states: `starting → running`, `unhealthy`, `crash_loop`, `stopped`. A role that
declares `serve` is `starting` from spawn until its service registers its handlers (its first
`bus.serve`, any topic within the declaration), at most 5 s (`ready_wait_ms`; then `running`
with the log line `ready: no bus.serve within 5 s; running anyway`); `mmux apps install` returns only when all instances are `running`. A request in that
window gets `NotFound "no handler"` (test `ready.rs`: a server that serves 3 s after hello is
`starting` for those 3 s). A role with no `serve` is `running` at spawn.

Job roles (`schedule` + `run`, §15) are placed the same way (`every = true` = one schedule per
matching machine) but have no long-lived process. Their states: `scheduled` (waiting for the next
fire; counts as up, so `install` returns and the app is healthy), `running` (a run is going),
`failed` (the last run failed: exit ≠ 0, timeout, killed, over memory; the next fire still
happens). `stopped` once the job leaves the machine.

### Which PATH a role gets

A service, job run or `exec:` health check starts in the bundle dir with a cleared env (`HOME`,
`USER`, locale, `TMPDIR`, …, the manifest `env`, `MMUX_*`), and this `PATH`:

- **macOS:** mmuxd's own dir, then **your login shell's PATH**, then the daemon's own PATH
  entries not already in it. mmuxd runs `$SHELL -l -i -c 'printf … "$PATH"'` once per daemon
  (the first time a role starts there), in a clean env with no terminal, so `node`, `python`,
  `bun`… from mise, nvm, fnm, asdf or Homebrew resolve as in a terminal (zsh, bash and fish
  work). Only the marked PATH line is used (rc noise around it is ignored, relative entries
  dropped). A shell that fails, prints no PATH, or takes over 3 s is killed with everything it
  started, and roles get the daemon's PATH; `mmux logs` says why (`login-shell PATH capture
  failed`). The PATH is read once: after changing your rc, restart mmuxd (quit and reopen the app).
- **Linux:** mmuxd's dir, then the daemon's PATH (unchanged).

Overrides: set `MMUX_APPS_PATH=/a/bin:/b/bin` in mmuxd's environment to use that instead of the
login shell (any OS; empty = no login PATH at all). `PATH` in the manifest `env` is ignored (it is
reserved), so for one role name the program by absolute path (`exec = ["/opt/homebrew/bin/node",
"x.mjs"]`) or ship a wrapper script that sets `PATH` and `exec`s the real program.

A bare `exec[0]` that is on none of those entries is not started: the instance goes `failed` and
`mmux apps status` shows `exec: node not found on PATH` (no restarts, no `crash_loop`). Install
the program, then restart mmuxd (which also reads the login PATH again), the role's Restart
(`app.restart`), or `mmux apps rollout` a new version. A job run fails the same
way (`spawn node: exec: node not found on PATH`).

### Memory limit: `limits.memory_mb`

A service or job run over `limits.memory_mb` (default 1024) is SIGKILLed with its whole process
group (checked every 2 s): a service is restarted per its `restart` policy (cause `memory`), a job
run ends `failed`. The log line names what was measured: `memory 1298 MB (anonymous) over the
1024 MB limit (SIGKILL)`. The limit counts the group's **anonymous** memory (heap, stacks, private
copies of pages), summed over every process in the group, not its RSS:

- **Linux:** `RssAnon` from `/proc/<pid>/status`. `RssFile` and `RssShmem` are not counted
  (so neither is a file on a tmpfs, nor shared anonymous memory). Kernels before 4.5 have no
  `RssAnon`; there the whole RSS is used and the line says `(rss)`.
- **macOS:** `ri_phys_footprint` (`proc_pid_rusage`): dirty anonymous memory plus its
  compressed part, the Memory column of Activity Monitor; clean file-backed pages are not in it.

Memory-mapped files do not count: `git fetch` or `git worktree add` on a big repo mmaps its pack
files, and those pages are the file's, not the service's (GitHub #11; test mmuxd
`apps_supervisor` `memory_limit_counts_anonymous_memory_not_mmapped_files`).

## 3. Who may talk: `[talk]`

Each line `"<role> -> <role|mac>" = ["topic:<pattern>", …]` allows requests and signals from the
left role's instances to the right one. Built-in, always on: a role may use its own app's
`mmux.kv.**`, `mmux.queue.**`, `mmux.stream.**` and `mmux.role.holder`. Anything else is
refused at the hub with `denied` (another app: `app_scope`).

## 4. The network

Without a network doc every machine reaches the Mac relay (today's behaviour). With one, the
fleet has fabrics: a set of machines and one hub each.

```toml
# crates/mmux-fakefleet/tests/fixtures/design-network.toml (the traces' topology)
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
links = ["tailscale", "relay-mac"]
```

- **Hub**: `mmux hub run` on the `[[hub]].on` machine; the Mac relay is the hub of `hub = "mac"`.
- **Gateway**: a machine in two fabrics forwards between them (`route` gets its name).
- **`[[link]]` / `[machines.<n>] links`**: extra ways in, tried in order. omarchy reaches
  devboxes directly over tailscale and falls back to the Mac.
- **Resume**: a ws link that drops resumes its session; nothing in flight is lost or doubled.
  Trace `ws_drops_mid_claim` loses a claim's reply on the wire, cuts the link, and the worker
  still gets that one reply (~100 ms after the cut), with one lease and no retry.
- **Custom drivers**: a `[[driver]]` (any program speaking newline JSON on stdio, see
  `plugins/examples/link-tcp/`) carries frames over another transport. It runs only when an app's
  consent approved its sha256, declared in that app's `app.toml`:

  ```toml
  # what trace custom_link_driver adds to beads-fleet (consent) and to network.toml
  [[driver]]
  name   = "corp-proxy"
  exec   = ["./driver.mjs"]
  sha256 = "<shasum -a 256 driver.mjs>"
  ```

  ```toml
  [[link]]
  name   = "corp"
  driver = "corp-proxy"
  url    = "tcp://<ingress>:<port>"
  fabric = "devboxes"
  [machines.devbox-7]
  links = ["corp"]
  ```

  with `proxy = "http://<proxy>:<port>"` on the fabric for an HTTP CONNECT proxy. The driver only
  moves opaque frames: killed mid-bead, mmuxd restarts it and the session resumes inside the
  frames (`net.status`: `corp-proxy tcp://… via http://…`).
- `mmux net path omarchy beads-hub` prints the hops:
  `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops` (trace `home_worker_devbox_server`).

## 5. Install and consent

`mmux apps install <dir>` prints the consent plan per machine: roles, grants (`pane.spawn`,
`secrets:TOKEN`, …), `[talk]` lines, drivers, secrets. On a tty it asks `y/N`; `--yes` approves
(`approved with --yes: the plan above`); without either it exits `7` and changes nothing. A new
version with the same permissions installs without asking (`no new permissions`). `mmux apps
revoke <app> <grant> --on <node>` withdraws one grant. Bundles are content-addressed (`tree`);
`rollout --on a,b` canaries a version, `rollback` reactivates the previous one.

A job role's schedule is in the plan in plain words, per role, with how many machines match now
(`crates/mmux-fleet/tests/schedule.rs`):

```text
  scheduled job nightly: every day at 03:00 local on machines labelled devbox (3 now)
    runs ./backup.sh · up to 5m late per machine · stopped after 30m · missed while off: run once · still running: skip
```

The Mac's consent sheet shows the same two lines under `job` (element `sheet.consent.schedule:<role>`).

`mmux apps install <dir|git+…#sha> --set key=value` (repeatable) overrides an app's `[config]`
defaults at install time. Each key must be declared in `[config]`; the value is parsed as that
field's type (`int`, `float`, `bool` = `true`/`false`, `string`) and checked against its
`min`/`max`/`enum`; any mistake exits `2` and nothing is staged. The values go into the staged copy
of app.toml, never your source, so the tree sha and consent plan show them, and every instance
gets them as `MMUX_CONFIG_<NAME>` and in `app.hello`'s `config`. A later install without `--set`
goes back to the defaults (live settings, below, stay). `--set` works the same whether the running app's controller or the
headless one installs: through the app, the plan it shows (and the consent sheet, for `ctl apps
install <dir> --set k=v`) has the values and the tree they make, and the install is refused
(`consent_required`) if the bundle is no longer the tree that was approved.

| ![consent sheet](img/apps/consent.png) | ![Apps tab](img/apps/apps-view.png) |
|---|---|
| The consent sheet for an update: new grants and agent tools are marked `new` | The Apps tab: each app, its instances, Restart / Logs; old daemons get a banner |

### Settings: `mmux apps config`

`--set` bakes values into the bundle. To change them on a running app, app-wide or on one machine, without a
re-install, use live settings:

```text
mmux apps config cfgshow                     the table (--json: schema, values, value and source per machine)
cfgshow: 2 settings · runs on atlas, forge
KEY      TYPE               DEFAULT  ALL MACHINES  PER MACHINE  VALUE                  DESCRIPTION
mode     string: fast|safe  fast     -             forge=safe   atlas=fast forge=safe
workers  int 1–8            2        5             forge=7      atlas=5 forge=7        Parallel jobs (usually set per machine)

mmux apps config cfgshow workers=5           every machine
cfgshow: settings for every machine saved (placement v2)
  atlas: workers 2 → 5
  forge: workers 2 → 5
  services restart where their values changed; jobs use them from their next run
mmux apps config cfgshow workers=7 mode=safe --on forge     one machine (wins over the app-wide value there)
mmux apps config cfgshow --unset workers [--on forge]       back to the app-wide value / the bundle's
```

- **The value an instance on machine N gets** (`MMUX_CONFIG_<NAME>`, `app.hello`'s `config`): the manifest
  default ← install `--set` (both in the bundle) ← the app-wide value ← N's own value. Only keys `[config]`
  declares; each value is checked like `--set` (type, `min`/`max`, `enum`). Any bad key, value or machine exits
  `2` and nothing changes (one edit is all or nothing). Setting a value it already has changes nothing.
- **Any key can be set per machine.** `per_machine = true` in `[config]` is a hint: the table and the app's form
  say "usually set per machine".
- **Where they live:** in the signed placement, next to the `apps stop` holds (`config` and `config_on` of the
  app's entry), so they survive daemon and controller restarts, failover and re-installs. A new version that no
  longer declares a key, or whose type/`min`/`max`/`enum` no longer accepts a value, drops that override.
- **What restarts:** each mmuxd computes its instances' values from the doc it holds. A service whose values
  changed restarts with them (its log: `settings changed: mode fast → safe, workers 5 → 7; restarting`; values longer than
  80 chars are named, not shown); the others keep running. A scheduled job is not interrupted: its next run gets
  the new values (`settings changed: … (from the next run)`).
- **No consent.** Config is not a permission: `apps config` is authorized like `apps stop` (the fleet key; through
  the running app, ctl's `apps` approval group when `[ctl] require_approval` lists it).
- **Older mmuxd** (no `app-config` cap) ignores the settings: its instances keep the bundle's values, and
  `apps config` warns `forge: its mmuxd is too old for live settings and keeps the bundle values`.
- A machine the app does not run on now can be given a value (a warning says so): it applies when the app is
  placed there.

In the app, the Apps tab's **Settings** action (an app with `[config]`) opens a form generated from the schema:
a scope popup (All machines / each machine the app runs on), and per key its control (a number or text field,
asked for through the prompt; a switch for a bool; a popup for an `enum`), **Reset** when the value is set at that
scope, the description as help, and where the value comes from (default, set for all machines, set on this
machine). Edits go through core (`apps set|unset|scope <app> …`, element ids `insp.apps.settings:<app>`,
`insp.apps.settings.scope:<app>`, `insp.apps.setting:<app>/<key>`, `insp.apps.setting.reset:<app>/<key>`) to the
same controller call. Fixture: `crates/mmux-ffi/fixtures/apps-settings.json`. Tests: `mmux-fleet/tests/config.rs`,
`mmux-fakefleet/tests/app_config.rs`, `mmux-cli/tests/apps_cli.rs` (`apps_config_*`).

## 6. State: KV and queues

A role with `kv = true` gets a fleet KV (`kv.get|put|list`, revisions, `if_rev`); a role with
`queue = "work"` hosts that queue on its machine: `put`, `claim(n, lease)` → leases,
`heartbeat`, `ack`, `nack`, `stats`. A lease that is not renewed expires and the item is
claimable again (`attempt` + 1); an ack on a lost lease is refused with `lease_lost`. Other roles
reach the queue through the host role (`mmux.queue.work.*`).

## 7. Secrets

```toml
# crates/mmux-fakefleet/tests/fixtures/jobs-app/app.toml (excerpt)
[roles.server]
grants = ["secrets:TOKEN"]

[[secrets]]
name = "TOKEN"
roles = ["server"]
```

`mmux apps secret set jobs TOKEN` reads the value from stdin (never argv, never printed). A
service asks with `secret.get{name}`; its daemon asks the control node (`mmux.secret.get`), which
seals the value to that machine's key. Only granted roles get it (test
`secret_reaches_one_instance`: the server gets it, the worker gets `PermissionDenied`, no log
or relay event contains it).

- The control node is the roster machine marked `control`, whatever it is called (it need not
  be named `mac`).
- **Keychain mode is not supported for fleet secrets**: with `MMUX_KEYS=keychain` the values live
  in the Mac app's Keychain, which the control node's daemon cannot read; a service then gets
  `secret jobs/TOKEN: this fleet keeps its secrets in the Mac's Keychain (MMUX_KEYS=keychain), …;
  keep fleet secrets in the file store (unset MMUX_KEYS) and set them again`.

## 8. Panels, status items, commands

| ![beads-fleet board](img/apps/beads-board.png) | ![fleet-health panel](img/apps/fleet-health.png) |
|---|---|
| `apps/beads-fleet`: the board panel (ready · claimed · done, each bead's agent session) | `apps/fleet-health`: one row per machine; a machine that stopped reporting is marked Stale |

```toml
[ui]
status = { role = "server", command = "beads.summary", every = "10s" }   # "5 ready · 2 claimed · 14 done"
badges = "beads.badge"

[[ui.panel]]
id = "board"
kind = "web"
entry = "web/index.html"
title = "Beads"

[[ui.commands]]
title = "beads: add bead"
topic = "beads.add"
role  = "server"
```

The Mac app shows the status line in the Apps view, opens panels in a sandboxed web view (they
call `mmux.app.request(role, topic, data)`, which the Mac sends as `app.ui.request`), and adds
commands to the palette. Those requests come `from` `mac`, so `[talk]` needs `"mac -> server"`
lines for them. fleet-health's status item reads `5 up` on the design topology (test
`fleet_health_runs`).

### Status replies and attention

The `[ui] status` command's reply is one line of text: a string, or `{text}`. To say that
something needs the user, reply `{text, attention: true}`:

```js
app.serve("factory.summary", () => statusReply(`${need} need you · ${flight} in flight`, need > 0));
// → {"text": "2 need you · 3 in flight", "attention": true}   (need = 0: {"text": "0 need you · …"})
```

`statusReply` is in the TypeScript SDK; in Rust, reply
`StatusReply::new(text).attention(need > 0).into()`. With `attention: true` the status-bar item
carries `attention` (`mmux apps --json` → `status_items[].attention`), and each of the app's panels
open as a web pane gets a sidebar row marked like a waiting session: ◆ in the waiting colour, with
the status text as its attention line. herdr skins list the same rows as spaces (`kind: "web"`,
`status: "blocked"`, `attention`, `detail`). The next reply without `attention` (or a plain
string) clears the mark. An app that is failed, degraded or waiting for consent is marked with
that word first, whatever its reply says.

Panel requests reject with `code`, `message`, `origin` and an optional `reason`.
Check `origin` to distinguish a service response (`service`) from a routing failure
(`bus`) or local validation (`bridge`). For example, a service can return
`{code: "not_found", origin: "service", reason: "bd_missing", message: "…"}`.
Update the daemon hosting the service to receive the `service` marker. Replies
from older daemons default to `bus`. A target app name in standalone `mmux js`
does not grant the caller the panel’s permissions.

### Workspace context in a panel

A panel can see what the user is looking at in the window that shows it, e.g. to keep a todo
list per workspace or per worktree:

```js
const off = mmux.app.onContext((ctx) => render(ctx.workspace.id, ctx.worktree));  // now + every change
const ctx = await mmux.app.context();                                               // one read
off();                                                                              // stop listening
```

```text
{ workspace: { id, index, name },          // id: the workspace's key (today its slot, "1".."9" | "a".."z")
  pane:      { node, pane } | null,         // focused pane of its active tab; focusPane() takes it back
  worktree:  { node, path, branch? } | null, // that pane's git worktree on `node`
  panel:     { app, panel } }               // this panel (always its own app)
```

1. Source of truth: the Mac core (`mmux_model::apps::panel_context`); Swift only forwards it.
2. Changes (workspace switch, focus move, the pane's worktree or branch) are pushed only after the
   first `onContext`, only when the value changed, coalesced to at most one push per 150 ms.
3. Nothing else is in it: no cwd, command lines, env, titles or other apps' data.
4. The window: the focused one if it shows the panel (a tab or a web pane), else the first that does, else
   the focused one. In a web pane that has the focus, `pane` is the tab's last focused terminal.
5. Headless: `mmux ctl apps panel <app>/<panel> call '{"id":1,"op":"context"}'`.

### Panels as panes

A panel can also live in the pane layout, next to terminals, instead of the inspector:

```text
open app:beads-fleet/board --split right    # = web-pane open …; --split right|down|left|up (default right)
web-pane tile [right|down|left|up]          # the inspector's active panel tab → a pane
web-pane dock                               # the focused web pane → an inspector tab
web-pane reload                             # refresh the focused panel in place
```

From the shell, use `mmux app 'open app:beads-fleet/board --split right'`.
After installing a changed bundle, open panels refresh automatically.

The palette has an `Open <title> as a pane` row for every installed panel.

1. **One mount per tab.** A panel can be a pane in several tabs at once, also in one workspace (each
   session's tab can have its own), but only once per tab: opening a panel that already has a pane in
   the current tab focuses it; in another tab it mounts again. In a workspace it is an inspector tab or
   pane(s), not both: opening it as a pane closes its inspector tab, and `inspector open` on a panel that
   is a pane in the workspace focuses that pane (this tab's first). Every mount is its own web view;
   bridge replies go to the view that made the call.
2. **Part of its session.** A tab with terminals is owned by its last focused terminal's session. A
   panel mounted there belongs to that session: the sidebar lists it as a line nested under the session's
   row (no row of its own; focusing it marks the session's row), herdr skins list it in that space's
   `panels`, and `tab next|prev` steps over it with its session (the panel is not a step of its own; nor is it
   a number for `session select <n>` / `⌃S 1…9`; `session switch` lists it right after its session).
   `split` / `pane new` from the focused panel starts the terminal in that session on its machine. A
   panel in a tab without terminals is its own sidebar row (and herdr space, and step); a split from it
   starts a new session (named like `session new`: `shell`, `shell 2`, …), which then owns the tab.
3. **A pane like any other.** Split, move, swap, zoom, resize, `focus left|right|…`, `pane close` and
   `tab close` work on it; it has a centered panel title (with the app name for conflicting titles) and the focus line. It is
   saved and restored with the workspace (`web_panes` in the saved state; the layout keeps its shape).
4. **Same sandbox.** The pane shows the same `WebPanelView` as the inspector: the `mmux-app://` scheme
   handler, the content rules, a non-persistent store and the injected bridge. Bridge calls carry the
   panel id from the pane (`<app>/<panel>`), never from the page.
5. **Keys.** While the page has the keyboard, every key goes to mmux first: the prefix (`⌃S`) and global
   bindings work as in a terminal; any key no binding takes reaches the page. A click on an unfocused web
   pane focuses it; once focused, clicks and scrolling go to the page.
6. **Mac only.** Web panes are never sent to a machine: a session's saved layout has the tab's
   terminals only, herdr layouts skip them, and the phone client never sees them.
7. **Frames.** `requestAnimationFrame` runs while mmux shows the panel, also with the display asleep or
   in a headless session. A panel that isn't shown (another workspace or tab, docked, minimized) is
   throttled like any hidden page.
8. **Testing a panel.** `mmux ctl click X Y` on a web pane clicks the page (an unfocused pane is focused
   first); `mmux ctl keys` / `ctl type` on a focused web pane type into the page (bindings like `⌃S`
   still win). `mmux ctl apps panel <app>/<panel> eval '<js>' [--timeout 10s]` runs JS in the panel's
   shown page (an expression, or statements with `return`; promises are awaited) and prints the JSON
   result. eval needs every `[ctl] require_approval` group a driving command would (read, pointer,
   keys, type, run) and is logged to `ctl.log`.
   `mmux ctl apps panel <app>/<panel> call '<json>'` (the panel's bridge, as the panel) and the
   `mmux apps` / `mmux fleet` commands that change something (install, consent, restart, rollback,
   rm, rollout, stop, start, run, revoke, secret set, fleet enroll / label / network) are the `apps`
   group: with `[ctl] require_approval = ["apps"]` (or `"act"`) the first one asks you, and each is
   logged to `ctl.log` (never a secret's value). Off unless you list it, like every group; status,
   logs, plan and docs are `read`.

## 9. CLI

```text
mmux fleet enroll atlas forge gamma      → enrolled atlas  machine key sha256:…   roster v3: atlas, forge, gamma
mmux fleet network network.toml          → network v1 signed
mmux apps new demo --ts --role server --role worker
mmux apps install ./echo --yes           → installed echo 0.1.0
mmux install acme/gh-prs[@v1.2.0]        from GitHub: kept checkout, consent plan, sources.json (below)
mmux apps status [echo] [--json]         → echo/server@atlas running …
mmux apps logs echo/server [--on atlas] [-f]
mmux apps jobs [backup] [--json]         → backup/nightly@devbox-1  every day at 03:00 local  Dec 11 03:02 (in 17h) …
mmux apps run backup.nightly [--on devbox-1]  → backup.nightly@devbox-1: started run 01J…
mmux apps jobs backup --history [--role R] [--on N] [-n 20] [--json]   stored runs per machine (§15)
mmux apps jobs backup.nightly --log [<run-id>|last] [--on N]           one run's stored output (§15)
mmux apps new backup --template job      → app.toml (schedule + run), job.sh, README.md
mmux apps stop demo/worker [--node forge] · mmux apps start demo/worker [--node forge]   held in the placement (§2)
mmux apps config demo [k=v…] [--unset k] [--on forge] [--json]   live settings, no re-install (§5 "Settings")
mmux apps rollout echo --on atlas [--yes] · mmux apps rollback echo · mmux apps rm demo
mmux apps secret set echo TOKEN < value
mmux apps revoke echo pane.write --on atlas
mmux blobs put --app shots shot.png [--pin keep]   → sha256-9f2c…   (§16)
mmux blobs get --app shots sha256-9f2c… -o shot.png [--from atlas]
mmux blobs ls|stat|where|pin|unpin --app shots … · mmux blobs gc
mmux net status [--on a,b] [--json]
mmux net wait devbox-7 [--fabric devboxes] [--timeout 30s]   # exit 0 once its fabrics are attached
mmux net path omarchy beads-hub          → omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
```

Exit codes: `0` ok · `1` error · `2` usage · `3` denied · `4` unreachable · `5` timeout ·
`6` no instance · `7` consent declined · `8` verification failed. The CLI uses the running app's
controller when its ctl socket answers (`$MMUX_CTL`); `--headless` makes the CLI process the
controller (keys and secrets in `$XDG_CONFIG_HOME/mmux/fleet/`, state in `$XDG_DATA_HOME/mmux/fleet/`).

### Install from GitHub: `mmux install`

One command for apps, plugins and skins from GitHub, any git URL or a folder
(`crates/mmux-cli/src/sources/`, tests `crates/mmux-cli/tests/sources_cli.rs`):

```text
mmux install acme/gh-prs                 → newest v* tag (else the default branch) → consent plan → installed
mmux install acme/gh-prs@v1.2.0          a tag: pinned          @main: follows the branch     @<sha>: exact
mmux install acme/kit/apps/hello         a folder of the repo (= --path apps/hello)
mmux install https://github.com/acme/kit/tree/main/skins/calm    a GitHub tree link (ref + folder)
mmux install git@git.example.com:team/tool.git@v2   ·   mmux install ./my-app
mmux sources [--json] [--offline]        hello  app  acme/kit apps/hello@4f1c2ab (v1.0.0)  ·  update available: 4f1c2ab → 9e03d11 (v1.1.0)
mmux update hello | --all [--yes]        hello (app): 4f1c2ab → 9e03d11 (v1.1.0)  + git diff --shortstat + changed files
mmux search panel [--kind app]           acme/gh-prs  app  ★42  v1.2.0  PRs in a panel
```

1. **Ref → commit.** No `@ref`: the newest stable `vX.Y.Z` tag (semver order; `-rc` tags skipped), else the
   default branch. `@v1.2.0` pins that tag, `@main` follows that branch, `@<sha>` (7–40 hex) is exact.
2. **Kept checkout.** `$MMUX_SOURCES_DIR`, else `$XDG_DATA_HOME/mmux/sources` (`~/.local/share/mmux/sources`):
   `<host>/<owner>/<repo>/`, a real git clone, fetched again on every install / update and checked out
   detached at the resolved commit (`clean -ffdx`). git runs with your own config and credentials (gh, ssh
   agent: private repos work), never prompts (`GIT_TERMINAL_PROMPT=0`, ssh `BatchMode`), each command ≤ 300 s
   (`MMUX_GIT_TIMEOUT`).
3. **What it is.** `app.toml` → app, `plugin.toml` → plugin, herdr `layouts/ mods/ themes/ keys.json` (or
   subfolders laid out so) → skin. A repo-root `mmux.toml` lists several:
   `[[package]] path = "apps/hello"  kind = "app"` (kind `app | plugin | skin`). Several packages and no
   `--path` / `--all`: they are listed with the command for each, exit `2`.
4. **The existing pipelines, unchanged.** Apps and plugins: `mmux apps install <checkout>/<path>` (this Mac
   stages the bundle from the checkout; machines never need GitHub), the consent plan names
   `owner/repo@<short sha> (<tag>)`. Skins: the herdr audit, approval, then a **copy** into the herdr home
   (approvals are hashes of the installed files; never a symlink). `--yes` (= `--approve`) approves; no
   terminal and no `--yes`: exit `7` (app consent) or `3` (skin capabilities), nothing changed.
   `mmux apps install owner/repo…` is the same front door.
5. **`sources.json`** next to the checkouts, one entry per installed app / plugin / skin bundle:
   `{source, ref, sha, kind, installed_as, installed_at, tag | branch, path, url, checkout}`.
6. **Updates.** `mmux sources` fetches each checkout quietly and compares the ref's tip (no ref: the newest
   tag) with the installed commit; a tag pin says when a newer tag exists. `mmux update <name>|--all` shows
   old → new and the files changed, checks the new commit out and runs the same pipeline: an app with the
   same permissions installs without asking (`no new permissions`), new ones ask (no terminal and no `--yes`:
   exit `7`); a skin whose capability calls were all approved for the old commit updates without asking, a
   new call asks (exit `3`). Declined: the checkout goes back to the installed commit, `sources.json` is
   unchanged. A folder source is re-installed from the folder.

### Publishing

```text
mmux publish [<dir>] [--version X.Y.Z] [--dry-run]
```

1. Layout: one package at the repo root (`app.toml`, `plugin.toml` or a herdr bundle), or several in folders
   listed by a root `mmux.toml`. `.mmuxignore` keeps files out of an app bundle (§9.7.2 rules).
2. Checks: every manifest loads and validates; a skin passes `mmux herdr check`; the install audit is printed
   (grants per role, secrets; a skin's exec / hc / fetch / file writes); the tree is clean, the branch has an
   upstream and nothing is unpushed; tag `vX.Y.Z` exists neither here nor on the remote. Any failure: exit `1`.
3. Version: `--version` writes it into each `app.toml` / `plugin.toml` that differs, commits
   `release vX.Y.Z` and pushes; without it the manifests' (equal) version is used. Skins have no version
   field: pass `--version`.
4. Release: `git tag -a vX.Y.Z` → push the tag → `gh release create vX.Y.Z --generate-notes`. Without `gh`
   the tag is pushed and the command to make the release is printed. `--dry-run` runs every check and says
   what it would do; nothing is written, tagged or pushed.
5. Findable: add the topic `mmux-app`, `mmux-plugin` or `mmux-skin` (`gh repo edit --add-topic mmux-app`;
   publish prints it). `mmux search <words> [--kind …]` lists repos with those topics (stars, newest tag)
   through `gh api`, else GitHub's unauthenticated API.

## 10. Failure modes

| what happens | what you see | tested by |
| --- | --- | --- |
| the Mac is away | hub fabrics keep working: devbox claims flow through beads-hub | `mac_closed` |
| a machine has no path at all | a request waits in the detached link session or is retried by the SDK (`{durable: true}`: same key, ≤ its timeout); delivered once when a path returns | `mac_closed` |
| a link drops mid-request | the session resumes and replays; one reply, no duplicate | `ws_drops_mid_claim` |
| a link driver dies | mmuxd restarts it, redials, the session resumes | `custom_link_driver` |
| a machine forges `from` | refused by the hub: `PermissionDenied`, reason `bad_signature` | `forged_from_is_denied` |
| no `[talk]` line | `PermissionDenied` `denied`, with the line that would allow it | mmux-relay `router` / `e2e` tests |
| a role nobody hosts | `NotFound` `no_instance`; a service not yet serving: `no handler` | `ready.rs` |
| a worker dies holding a lease | the lease expires, the bead is claimed again (`attempt 2`); the late done gets `lease_lost` | apps/beads-fleet/test |
| a driver binary changed | it is not run: `driver_sha` | mmux-link `stdio` tests |
| no consent for a driver | the fabric stays down; `net.status` last error starts `consent_required` | (not covered by a test yet) |
| a scheduled job's machine slept / was off / mmuxd was down at fire time | `catch_up = "once"`: one run (`caught_up`, `missed 3 runs: the machine slept …`); `"skip"`: a skip is recorded | `schedules.rs` `catch_up_once_vs_skip_across_a_sleep`, mmuxd `state_survives_a_daemon_restart` |
| a job run is still going at the next fire | `overlap`: `skip` (recorded), `queue` (one waits), `kill` (stopped, started again) | mmuxd `apps::jobs::tests::overlap_*` |
| a job run hangs | stopped at `timeout` with its whole process group; result `timeout`, state `failed` | `timeout_kills_the_process_group` |
| a job failed hours ago | `mmux apps jobs <app> --history`, then `--log <run-id>`: the stored output survives restarts (newest 50 runs) | `stored_output_is_redacted_capped_and_rotated`, `scheduled_job_run_jobs_history_and_log` |
| a blob holder's copy is corrupt or truncated | the reader's hash check fails; the next holder is tried; the bad holder re-hashes and drops its copy; none good: `verify_failed` (exit 8) | `blobs.rs` `corrupt_holder_is_detected` |
| a blob put would pass the app's quota / the size cap | `InvalidParams` `quota` / `too_large`; nothing is stored | `blobs.rs` `put_here_get_there_scoped_and_capped` |
| a role's program is not on that machine's PATH (`node` from nvm on a Mac, …) | not started: `failed`, `exec: node not found on PATH` in `mmux apps status`; no crash loop. On a Mac the PATH is your login shell's (§2) | mmuxd `apps_login_path` |
| a job's `tz` is unknown on that machine | the job is `failed` with `unknown time zone …`; nothing runs there | (manifest check catches it at install) |
| a machine loses (or gets) the label a role needs | its instance stops (starts) without a re-install; other machines untouched; a count role moves fenced | fleetctl `role_stop.rs` `label_removed_stops_that_machine_only_and_label_back_restarts_it` |
| a worker misbehaves on one machine | `mmux apps stop <app>/<role> --node N`: stopped there, held across restarts and re-installs; `apps start` undoes it | fleetctl `role_stop.rs` `stop_on_one_node_survives_a_restart_and_a_reinstall_and_start_brings_it_back` |
| an install while a role is stopped | the role keeps its grants on its held machines; `apps start` starts it with them; a new grant is asked for there too | fleetctl `role_stop.rs` `install_while_a_role_is_stopped_keeps_its_grants_for_start`, `a_new_grant_on_a_held_role_is_asked_for_on_its_held_machines` |

All reasons: `no_instance`, `stale_placement`, `placement_frozen`, `no_route`, `loop`,
`unsigned`, `bad_signature`, `not_in_roster`, `fleet_mismatch`, `denied`, `app_scope`,
`grant_missing`, `conflict`, `lease_lost`, `crash_loop`, `bundle_sha`, `bundle_missing`,
`driver_sha`, `resume_lost`, `auth`, `old_daemon`, `consent_required`, `too_large`, `rate`, `quota`, `verify_failed` (blobs, §16).

Known gaps (f41):
- A `{durable: true}` *request* is not queued by the daemon, only retried by the SDK until its
  timeout (default 30 s); `net.status` counts durable *signals* only.
- A request already in a detached link session is not re-routed when another path comes up
  (trace 5: the Mac returns, the done still goes out over tailscale once that heals).

## 11. Reading `mmux net status`

One header per machine, then one line per fabric (`mmuxd::net::status_text`, asserted in
`crates/mmuxd/tests/net.rs`):

```text
omarchy · network v1 · 1 durable queued
  devboxes: hub beads-hub up 2m · rtt 3 ms
  home: hub mac unreachable 40s · 1 durable queued · links: tailscale down, relay-mac down
devbox · network v1 · 1 durable queued
  devboxes: hub beads-hub unreachable 5s · 1 durable queued · links: ws down · last error: …
```

- `up <age>` with `rtt`: the link is attached; `up (attaching)`: the link is up but the hub has
  not attached over it yet, so sends get `no_route` (`docs/relay.md` §11); `connecting`; `unreachable` with the links tried and
  the last error (token problems name the env var, never the token).
- `durable queued`: durable signals waiting for that fabric; they flush once, deduped, on reconnect.
- `--json` gives `NetStatus { node, fabrics: [{fabric, link, hub, state, since_ms, attached,
  attached_since_ms, rtt_ms, retry_in_ms, describe, queued, last_error}], queued, network_version }`.

## 12. Trying it: the fake fleet

`scripts/fleet-demo.sh` starts the design topology in-process (mac, omarchy, atlas on the Mac
relay; beads-hub's wss hub with devbox-7) with beads-fleet installed, prints every node's
`MMUX_SOCKET` and the env for the Mac's controller state (all under `/tmp/mmf…`), and holds until
Ctrl-C, which stops every process it started. From another terminal:

```sh
export PATH=…/debug:$PATH HOME=/tmp/mmf…/cli/home MMUX_CONFIG=/tmp/mmf…/cli/config.toml MMUX_SOCKET=/tmp/mmf…/mac/run/mmuxd.sock MMUX_CTL=/nonexistent XDG_CONFIG_HOME=… XDG_DATA_HOME=…   # printed by the demo
mmux net status              # atlas · network v1 · 0 durable queued / home: hub mac up 30s …
mmux net path omarchy beads-hub
mmux apps status --headless  # beads-fleet/server@beads-hub  running  29s  restarts 0  v 59f4831c …
```

Scheduled jobs in tests: `FakeFleet::fake_clock(wall_ms)` hands every node's scheduler one
injectable `FakeClock`; `clock.advance_to(t)` moves wall and monotonic time, `clock.suspend(ms)`
moves wall time only (the machine slept). Tests wait for `daemon(n).apps.jobs.looks()` to grow
(the scheduler saw the new time), never for a real interval (`tests/schedules.rs`).

The demo writes `config.toml` with one host per node, each connecting through `mmux daemon
bridge --socket <node socket>`, so the CLI never dials a real machine.

`cargo test -p mmux-fakefleet --test traces` runs the six traces; `harness/apps/check` runs the
whole gate (build, clippy, tests, traces, negative controls, app tests, SDK tests, licenses). The
negative controls (`MMUX_FLEET_NEGATIVE=no-roles|no-sig`) are compiled in only with the cargo
feature `negative-controls` of mmuxd and mmux-relay, which no Cargo.toml enables; a shipped daemon
or relay has no such switch.

## 13. Agent sessions: `app.agents`

An app starts, attaches to, lists, watches and tags coding-agent sessions (Claude Code, Codex,
a generic program) in daemon panes, reads their typed events, steers them, and gives the agent
MCP tools whose handlers run in the app (CONTRACTS §17). The same calls work on any machine
(§18): `app.agents` is this node, `app.machine("omarchy").agents` another, and
`app.machines("*").agents.sessions.list(filter)` fans out. The target node checks the grants.

```text
 app.agents.start({harness, prompt, tools}) ── agents.start ──► AgentSession (pane, record)
   tools: the SDK serves agent.tool.* first (the role needs serve = ["agent.tool.*"])
 agent calls mmux__<app>__<tool> ─► daemon ─► bus request agent.tool.<tool> ─► this app's handler
 session.events() ── typed events, in seq order; a dropped stream resumes from the last seq
 daemon restart ── the SDK adds the session's tools again; no app code
 a human types into the pane ── control verbs throw HumanHasControl until the user releases
```

| need | grant / app.toml |
| --- | --- |
| read records, events, watch | `agents.read` |
| `start` | `agents.spawn` |
| `attach`, `send`, `interrupt`, `stop`, `resume`, `detach` | `agents.control` |
| `approve`, `deny` | `agents.approve` |
| `tag` | `agents.tag` |
| `tools` | `agents.tools` and `serve = ["agent.tool.*"]` on the role |

Start a Claude session with a tool, approve its Bash prompt, and wait until it is done (adapted from
`sdk/app-ts/test/agents.test.mjs`, live test; fake-claude stands in for `claude`):

```js
const s = await app.agents.start({
  harness: "claude",
  prompt: "clean the build dir",
  cwd: "/tmp",
  tags: { bead: "ts-1" },                 // stored as <app>/bead
  tools: [{
    name: "note",                         // the agent sees mmux__<app>__note
    description: "save a note for the app",
    input: { type: "object", properties: { text: { type: "string" } } },
    timeout: "30s",                       // default 60 s, max 600 s
    handler: (args, call) => `noted ${args.text}`,   // a throw → an isError result
  }],
});
for await (const ev of s.events()) {      // started, prompt, permission, tool, state, …, exited
  if (ev.kind === "permission" && ev.tool === "Bash") await s.approve(ev.id);
  if (ev.kind === "state" && ev.state === "done") break;
}
const done = await s.waitDone({ timeout: "10m" });   // {agent, summary, session}
```

Attach to an agent someone started by hand, list and watch by tag, and get control back
after a human types (Rust, adapted from `crates/mmux-app-sdk/tests/agents.rs`):

```rust
let s = app.agents().attach(pane.as_str(), Some(YieldPolicy::Pause), vec![])?;
let mine = app.agents().sessions_list(&SessionFilter::tag("bead", "b-7"))?;
let mut w = app.agents().sessions_watch(&SessionFilter::tag("bead", "*"));   // snapshot, then changes
match s.send("from the app") {
    Err(AgentError::HumanHasControl(t)) => { t.retry_after_release(Some(Duration::from_secs(600)))?; }
    r => r?,
}
```

On another machine (the tool call comes back to this app on its own node):

```js
const s = await app.machine("omarchy").agents.start({ harness: "claude", prompt: "remote", tools });
const per = await app.machines("*").agents.sessions.list({ tags: { bead: "ts-r" } });   // [{node, ok, value}]
```

**Pre-allowed tools.** When the app holds `agents.approve`, every tool its role declares in
`[[roles.<r>.agent_tools]]` is pre-allowed in the sessions it controls, so the agent calls them
without a permission prompt; this includes tools added later with `tools.add` and sessions it
resumes. The rules live only in that session's own launch: Claude's per-session `--settings` file
(rewritten when the session's controller or the app's grants change, e.g. after `attach`, `detach`
or a revoke; Claude Code applies the edit while it runs) and Codex's `-c
mcp_servers.mmux.tools.<tool>.approval_mode="approve"` (read once at launch: a Codex session
someone else started and the app attached to keeps the prompts). `~/.claude` and `~/.codex` are
never written.

**Tools for agents started by hand.** An app that attaches to a session someone started
(`app.agents.attach(pane, {tools})`) gives it tools too, but that agent has no MCP bridge: it
calls them from its pane's shell. `mmux tool` lists what the agent in this pane (`$MMUX_PANE`)
was given; `mmux tool <name> '<json args>'` calls one (the full `mmux__<app>__<tool>` name or
just `<tool>`), with the same scoping, rate limit and routing as an MCP call, and prints the
result (exit 1 when the tool fails, 6 when the pane has no agent session or no such tool). The
daemon methods are `agents.tools.list` / `agents.tools.call {pane | session, name, args}`, for the
user only (control socket or the control node; never apps). `apps/projects` adopts the Claude
sessions you start on a project machine this way.

**Start context for agents started by hand.** An app tells every new agent session on its
machine what it should know: `app.call("agents.context.set", {text})` (grant `agents.tools`;
≤ 4000 characters; `""` clears; mmuxd drops it unless set again within 2 minutes, so a stopped
app's text never lingers). With `cwd` (an absolute dir), the entry is for sessions started in that
dir or below: an app holds one machine-wide entry plus one per dir (key: app + dir; at most 32;
`{text: "", cwd}` clears that one; the 4000 characters and the 2 minutes are per entry). The
SessionStart hooks of `mmux agents hooks install claude|codex` fetch the text for the session's
cwd (`agents.context.get {cwd}`, the user's only): per app, its entry with the longest dir holding
the cwd, else its machine-wide one; dirs compare as real paths; apps joined as before. They print
it as the session's start context (docs/agents.md §4). `apps/projects` uses it to tell an agent
which project it works on (on a machine with several, per project worktree; outside them, the list
of projects and their dirs) and how to reach the project tools with `mmux tool`.

Session handle: `events({since})`, `send`, `approve(id)`, `deny(id)`, `interrupt`, `stop`, `resume`,
`tag({set, remove})`, `tools.add/remove`, `waitFor(state | predicate, {timeout})`, `waitDone`,
`detach`, `refresh`. A blocked session's record carries `detail` (what it waits for, when known). Claude
Code's first-run "trust this folder?" dialog (a new dir, before any hook) reads blocked with `detail`
`trust folder`: the start prompt waits for it (typed into the dialog, its Enter would answer No and
the agent would exit), and `approve("trust")` answers Yes (`deny("trust")`: Esc, it exits). Trusting a
folder is the person's call: show it to them (`apps/projects` puts it in its "Needs you" inbox).
In Rust the same names are snake_case: `events(since)` returns an iterator,
`sessions_watch_with(filter, cb)` runs a callback, and `tools_add` / `tools_remove` manage tools.
Filters: a bare tag key is this app's own (`bead` → `<app>/bead`), a key with `/` is sent as is,
and `rawTags` holds a user's bare keys.

**Legacy:** `app.agents.list(pane)`, `app.agents.wait(pane, states)` and
`app.agents.waitDone(pane)` (Rust `agents_list` / `agents_wait` / `agents_wait_done`, or
`agents().list/wait/wait_done`) still work on panes the engine sees. New code should use the
session calls above.

<!-- f61 -->
## 14. Wrapping a CLI tool (gh, kubectl, bd…)

The rule: **run the tool inside a role, on the machine that has the tool and its credentials.**
The role runs it and serves the result on the bus; the Mac's panel and status item, and other
machines, ask the role. Nobody else needs the tool, its login or a token. `apps/gh-prs` is the
reference: pull requests from `gh` on the machine where `gh auth login` was run.

```toml
# apps/gh-prs/app.toml (excerpt)
[roles.prs]
place   = { count = 1, prefer = ["label:gh"] }   # mmux fleet label <machine> gh
service = { exec = ["node", "prs.mjs"], restart = "always" }
serve   = ["prs.list", "prs.summary"]

[talk]
"mac -> prs" = ["topic:prs.list", "topic:prs.summary"]

[ui]
status = { role = "prs", command = "prs.summary", every = "60s" }   # "4 open · 1 failing"
```

1. **argv arrays, never shell strings**: `execFile("gh", ["pr", "list", "-R", repo, "--json", …])`,
   not ``exec(`gh pr list -R ${repo}`)``.
2. **Validate before argv**: gh-prs takes only `^[\w.-]+/[\w.-]+$` without a leading `-`, so
   `a/b;rm -rf x` or `--help` is an `invalid_repo` row and gh never sees it.
3. **Bound it**: a timeout (killed), an output cap, a few runs at a time.
4. **Typed errors that say what to do and where**: `gh_missing`, `gh_auth` ("run `gh auth login`
   on ghbox"), `rate_limited` (with the reset time), `repo_not_found`, `timeout`; one bad repo is
   its own error row, the others still answer.
5. **Cache** per input for a few seconds, one run in flight per key: the status item, the panel
   and other machines share one run instead of hammering the service behind the tool.
6. **Credentials stay put**: the machine's own login, or a fleet secret (§7) handed to the tool's
   env (`GH_TOKEN`); never logged, never in a reply. Never log the tool's output.

Another role, on any machine, asks the same way the panel does: `app.request({ role: "prs" },
"prs.list", { repos: ["acme/web"] })` (§6.2; requests to roles are location-free). The fleet test
`apps/gh-prs/test/gh_prs.rs` checks all of the above with a fake `gh` first on PATH (the real one
never runs). `mmux apps new <name> --template cli-tool` scaffolds this shape for any tool: one
role, `lib.mjs` with `toolArgs`/`parse` to edit, a panel stub, and `node --test test/*.test.mjs` with a
fake tool on PATH (test `crates/mmux-cli/tests/scaffold_cli_tool.rs`).

## 15. Scheduled jobs

A role with `schedule` + `run` (instead of `service`) is a scheduled job: each machine it is
placed on runs `run.exec` once per fire, from that machine's own mmuxd (no Mac needed). Start with
`mmux apps new backup --template job`, or by hand:

```toml
# crates/mmux-fakefleet/tests/schedules.rs (BACKUP; tz there is "UTC")
[roles.backup]
place    = { every = true, where = ["label:devbox"] }
schedule = { cron = "0 3 * * *", tz = "local", jitter = "5m", catch_up = "once", overlap = "skip", timeout = "30m" }
run      = { exec = ["./backup.sh"] }
```

| key | meaning |
|---|---|
| `cron` | 5 fields `min hour day-of-month month day-of-week`: `*`, `1,15`, `1-5`, `*/15`, `9-17/2`, `jan`–`dec`, `sun`–`sat` (`7` = Sunday); day-of-month and day-of-week both set = either matches. Or `@hourly` `@daily` `@midnight` `@weekly` `@monthly` `@yearly` `@every 15m` (≥ 1m). |
| `tz` | `local` (default: the machine's zone) or an IANA name (`Europe/Berlin`). DST: a time skipped by spring-forward runs once, an hour later; a time repeated by fall-back runs once (the first). |
| `jitter` | each machine starts up to this late, by a fixed amount from hash(app, role, machine): the fleet does not stampede, and a machine's time does not wander. ≤ the schedule's shortest period. |
| `catch_up` | `once` (default): runs missed while the machine slept, was off or mmuxd was down run once when it is back. `skip`: they are recorded as skipped. |
| `overlap` | the previous run is still going at a fire: `skip` (default) records a skip, `queue` runs one more after it (at most one waits), `kill` stops it (SIGTERM, SIGKILL after 5 s) and starts again. |
| `timeout` | the run's whole process group is stopped after this (SIGTERM, then SIGKILL); result `timeout`. |
| `run` | `exec`, `env`, `limits` as a service: same cwd (the bundle), env (`MMUX_*`, `[config]`), secrets, grants and bus access (`MMUXD_SOCKET`, app socket) as a service of the role. Plus `MMUX_JOB_RUN` (run id), `MMUX_JOB_TRIGGER` (`scheduled` · `caught_up` · `manual` · `queued`) and `MMUX_JOB_SLOT_MS`. |

A role is `service` **or** `schedule` + `run`; both, either half alone, a bad cron or zone, a
jitter longer than the period, or a job with `serve`/`on`/`queue`/`kv`/`streams`/`exposes` is a
manifest error with its key path (`roles.backup.schedule.cron: …`; fixtures `job-*.toml` in
`crates/mmux-fleet/tests/fixtures/bad/`).

```text
 reconcile ─► Jobs::ensure ──► <state>/apps/<app>/jobs/<role>.json   last slot, last run, last skip, runs
 every ≤ 30 s (or at the next fire): slots in (last slot, now − jitter]
    one, on time ─────────────► run (scheduled)
    several, > 90 s late, or wall clock moved > 60 s more than monotonic (slept, clock set)
       catch_up once ─► one run (caught_up, "missed 3 runs: the machine slept …")
       catch_up skip ─► skipped (recorded)
 run ─► scheduled | running | failed (the last run failed)   on app.status / app.instance
```

- **Schedule state** lives in `<state>/apps/<app>/jobs/<role>.json` on each machine (written to
  a temp file, then renamed): the newest slot handled, when the scheduler last looked, the last
  run and the last skip, and the run count:

```json
{ "cron": "0 3 * * *", "tz": "local", "last_slot_ms": 1765332000000, "tick_ms": 1765335480000,
  "last": { "id": "01JF…", "slot_ms": 1765332000000, "started_ms": 1765332120000, "finished_ms": 1765332194000,
            "duration_ms": 74000, "exit": 0, "result": "ok", "trigger": "scheduled", "reason": null },
  "last_skip": null, "runs": 4, "queued": false, "removed_ms": null }
```

  `result`: `running` · `ok` · `failed` · `timeout` · `killed` (overlap = kill) · `interrupted`
  (mmuxd stopped or a new version) · `skipped`. `trigger`: `scheduled` · `caught_up` · `manual` · `queued`.
- **Run history and output are durable** on the machine that ran them, for debugging after the
  fact (they survive restarts, upgrades, handoffs and rollbacks; `apps rm` deletes them):

  | what | where (under `<state>/apps/<app>/jobs/`) | kept |
  |---|---|---|
  | history: one JSON line per run **and per skip**: `id`, `trigger` (why), `slot_ms`, `started_ms`, `finished_ms`, `duration_ms`, `exit` or `signal`, `result` (`timeout`/`killed` included), `reason`, `node`, `version`, `log` (file), `log_bytes`, `truncated` | `<role>.runs.jsonl` (appended; rotated through a temp file + rename) | newest 500 lines, ≤ 1 MB |
  | output: stdout + stderr interleaved as they came, plus the scheduler's lines; one line each, `<t_ms> out\|err\|sup <text>` | `<role>/runs/<run-id>.log` | ≤ 1 MB per run (first 512 KB + `… N bytes dropped …` + last 512 KB); newest 50 runs, ≤ 20 MB per job |

  Files are `0600`, directories `0700`. **Secrets are redacted**: every value the daemon handed
  the app (`secret.get`, persisted or not) is replaced by `***` in the stored output and in the
  live log before either is written (values shorter than 4 bytes are left alone). Secret values
  never reach the history. Retention is fixed for now (`jobruns::Retention`; configurable later).
- **Debug a failed job**:
  1. `mmux apps jobs backup`: which machine, the result (`failed (exit 2)`, `timeout`), and the
     `└` line (why it ran: caught up after a sleep, `apps run`, …).
  2. `mmux apps jobs backup --history --role nightly --on devbox-2 -n 50`: the runs before it
     (was it always failing, or since a version? the `version` column in `--json`).
  3. `mmux apps jobs backup.nightly --log` (the newest run) or `--log <run-id>`: its stored
     stdout/stderr, scheduler lines tagged `sup|`, stderr `err|`.
  4. Fix, `mmux apps rollout …`, then `mmux apps run backup.nightly --on devbox-2` and `--log` again.

```text
# crates/mmux-cli/tests/apps_cli.rs scheduled_job_run_jobs_history_and_log (times in the machine's zone)
$ mmux apps run nightly.backup
nightly.backup@atlas: started run 01M9EJEKSHDR6EJAS17Y4FYR2F
$ mmux apps jobs nightly --history -n 5
RUN                         JOB                   WHY       SLOT         STARTED      RESULT  TOOK  OUTPUT
01M9EJEKSHDR6EJAS17Y4FYR2F  nightly/backup@atlas  apps run  Dec 9 16:33  Dec 9 16:33  ok      5ms   283 B
  └ asked for (mmux apps run)
$ mmux apps jobs nightly.backup --log
run 01M9EJEKSHDR6EJAS17Y4FYR2F of nightly/backup@atlas: ok (manual) at Dec 9 16:33, exit 0, 5ms; version 6c27b360
  └ asked for (mmux apps run)
sup| run 01M9EJEKSHDR6EJAS17Y4FYR2F started pid 90991 (manual: asked for (mmux apps run); version 6c27b360)
backed up (manual)
err| warning: 1 file skipped
sup| run 01M9EJEKSHDR6EJAS17Y4FYR2F exited with code 0 after 5 ms: ok
```

  Wire: `app.job_runs {app, role?, limit}` → `{runs}` (bus `mmux.app.job_runs`); a run's output is
  `app.logs {app, role, run: "<id>"|"last"}` (the result carries the run's history record).
  `mmux apps logs` stays the live view (the daemon's ring: every run since it started).
- **State survives** a daemon restart, upgrade or handoff: the next mmuxd reads the job file and
  catches up what it missed ("mmuxd was not running"). A running run is ended (`interrupted`).
- **rollout / rollback** keep the schedule state, history and stored output (the new version's runs continue it); a new
  `cron` or `tz` starts from then. **Placement changes** move the job: the machine it leaves
  forgets it, the one it joins starts from then. **`apps rm`** and **Stop** remove it.
- **Status**: `scheduled` between runs (healthy: install waits for it), `running` during a run,
  `failed` when the last run failed (exit ≠ 0, timeout, killed, memory). `mmux apps status` and
  the Apps tab show them; `mmux apps jobs` shows the schedule, next and last run per machine:

```text
# crates/mmux-fleetctl/tests/jobs_table.rs
JOB                      SCHEDULE                NEXT                   LAST RUN               RESULT           TOOK
backup/nightly@devbox-1  every day at 03:00 UTC  Dec 11 03:02 (in 17h)  Dec 10 03:02 (6h ago)  ok               1m 14s
backup/nightly@devbox-2  every day at 03:00 UTC  Dec 11 03:04 (in 17h)  Dec 10 05:00 (5h ago)  failed (exit 2)  3s
  └ caught up run: missed 1 run: the machine slept or its clock jumped ahead (2h unaccounted)
backup/nightly@devbox-3  every day at 03:00 UTC  Dec 11 03:00 (in 17h)  never                  -                -
  └ skipped Dec 10 03:00: run 01H is still going (overlap = skip)
```

- **`mmux apps run backup.nightly [--on devbox-1]`** fires it now on its machines (`overlap`
  applies: `started`, `skipped`, `queued` or `restarted`); bus topic `mmux.app.run`.
- **`mmux apps logs backup/nightly`** (live, since mmuxd started; stored runs: `--log` below): every run's stdout/stderr, and the scheduler's lines
  (`run 01J… started pid 4242 (scheduled; version 5f2c9a1e)`, `missed 3 runs: …`, `timeout after 30 minutes: …`).
- **Consent** says each schedule in plain words: `scheduled job backup: every day at 03:00 local on
  machines labelled devbox (3 now)`, then `runs ./backup.sh · up to 5m late per machine · stopped
  after 30m · missed while off: run once · still running: skip` (test
  `crates/mmux-fleet/tests/schedule.rs`; the Mac's sheet shows the same rows).
- **Failure modes**: a run that exits ≠ 0, times out, is killed or goes over `limits.memory_mb` makes
  the instance `failed` (reason `last run failed (exit 2)`, `last run timeout: timed out after 30 minutes`)
  until a later run succeeds; the schedule keeps firing. A spawn error (missing program) is a
  `failed` run. A zone the machine does not know makes the job `failed` there without running. A
  wall-clock jump backwards fires nothing twice (slots at or before the last one handled are done).
- **Tests** move a fake clock instead of waiting: `FakeFleet::fake_clock(t)` gives every node's
  scheduler one `FakeClock` (`advance`, `advance_to`, `suspend` = the machine sleeps);
  `crates/mmux-fakefleet/tests/schedules.rs`, `crates/mmuxd/src/apps/jobs.rs` (overlap, timeout, restart,
  stored output redacted / capped / rotated), `crates/mmuxd/src/apps/jobruns.rs` (rotation, caps),
  `crates/mmux-cli/tests/apps_cli.rs` (`apps run`, `jobs`, `--history`, `--log`, rm).

## 16. Blobs: files and media across the fleet

Content-addressed storage for an app: a role puts bytes on its machine and gets back an id
(`sha256-<64 hex>`); any role of the same app, the CLI or a Mac panel reads it by that id from
anywhere in the fleet. Screenshots, recordings, build artifacts, model outputs: things too big
for a bus message (256 KiB) or a KV value.

```toml
# apps/shot-feed/app.toml (test: crates/mmux-fakefleet/tests/blobs.rs `shot_feed_example`)
[roles.cam]
place  = { every = true, where = ["label:cam"] }
service = { exec = ["node", "cam.mjs"], restart = "always" }
grants = ["blobs"]

[blobs]            # optional: overrides the defaults
quota_mb = 256     # per machine, this app's blobs (default 256; host ceiling [apps] blob_quota_ceiling_mb, 10 GB)
ttl      = "1d"    # unpinned blobs are deleted this long after last use (default 7d; ceiling blob_ttl_ceiling_ms, 30d)
```

```ts
const b = await app.blobs.put({ path: "/tmp/shot.png" });        // {id, size, type, …}; type from the name
await app.blobs.pin(b.id, "feed");                                // kept until unpinned (fetched here first)
await app.signal("mac", "shots.new", { id: b.id, node: app.node, ts: Date.now() });
const bytes = await app.blobs.getBytes(id);                      // on any machine: fetched, verified, cached
const { stream } = await app.blobs.get(id, { offset: 0, len: 1 << 20 }); // a range, streamed
app.blobs.url(id);                                                // mmux-app://shot-feed/_blob/sha256-…
```

Rust: `app.blobs().put(&bytes, BlobPutOpts::default())`, `put_path`, `put_reader`, `get_range`
(a `Read`), `get_bytes`, `stat`, `pin`, `unpin`, `list`, `where_`, `url`. In a panel:
`<img src="${mmux.app.blobs.url(id)}">`; `<video>` works too (Range requests, 206).

```text
 put  role ─blob.put─► mmuxd: one-shot unix socket (0600, same uid) ◄── bytes ── role
        stream → <data>/blobs/tmp/… (size cap, quota checked as it goes) → sha256 → rename to
        <data>/blobs/sha256/ab/<hex> (0600; dirs 0700) → ref "<app>/<hex>" in refs.redb
 get  role ─blob.get{id, offset, len, from?}─► mmuxd
        here?  ─yes─► one-shot socket serves the range
        no ─► holders: mmux.blob.stat (signed bus request, as the app) to the hint, the app's
              placement nodes and the control node, in parallel
           ─► mmux.blob.read chunks of 192 KiB, 4 in flight, from the first holder
           ─► sha256 must equal the id, else try the next holder (and tell the bad one to re-verify)
           ─► stored here as a cached ref (origin = holder), then served
 panel  mmux-app://<app>/_blob/<id> (+ Range) ─► the Mac's mmuxd `blobs.read` as <app> ─► same path
```

- **Where the index lives: nowhere.** A machine's own disk is the truth for what it holds;
  readers find holders by asking the app's machines (`blob.where` / `mmux blobs where` shows
  them). No index to go stale, nothing on the Mac that must be up; fleets are small.
- **Scope.** Per app: app B cannot read, stat or pin app A's blobs even with the same bytes
  (the store dedupes the file, not the ref). The daemon enforces it: the app socket knows the
  caller's app; holders accept `mmux.blob.*` only signed by a roster machine that runs a role
  of that app with the `blobs` grant (or the control node), and apps cannot send `mmux.blob.*`
  themselves.
- **Integrity.** Ids are verified end to end: at put (the hash of what arrived), at fetch (the
  hash of what was fetched, before it is kept or served), and a holder whose file has the
  wrong size refuses and drops it. Blob bytes are never logged.
- **Lifetime.** A ref is pinned (any label) or unpinned. Unpinned refs go `ttl` after their
  last use (put, get, read, pin); the GC runs every 10 min (`[apps] blob_gc_ms`; `mmux blobs gc` now)
  and deletes a file once no app refers to it. `apps rm` drops the app's refs.
- **Durability: one copy plus copies on read.** A blob lives where it was put and on every
  machine that read it (cached, unpinned, same ttl). Pin it where it must survive; if its
  only holder is gone, it is gone.
- **Limits.** One blob ≤ 2 GB (`[apps] blob_max_bytes`); a panel URL answers ≤ 64 MB without
  a Range header and ≤ 8 MB per ranged request; reads over 192 KiB are streamed, never held
  in memory. Over quota at put: `InvalidParams` `quota` (CLI exit 2); nothing is stored.

| method (app socket, grant `blobs`) | params → result |
|---|---|
| `blob.put` | `{type?, name?}` → `{upload, path}`; write the bytes to `path`, half-close, read one JSON line `{ok: ref}` or `{error}` |
| `blob.get` | `{id, offset?, len?, from?}` → `{path, id, size, type, name, offset, len}`; read `len` bytes from `path` |
| `blob.stat` / `blob.where` | `{id}` → ref (+ `local`, `holder`) / `{id, holders: [{node, size, pinned, cached}], unreachable}` |
| `blob.pin` / `blob.unpin` | `{id, label?}` (pin fetches first; unpin without a label drops every label) |
| `blob.list` | `{label?, after?, limit?}` → `{blobs, used, quota, ttl_ms, max_bytes}` (this machine) |

Control socket (CLI, Mac): `blobs.ls|stat|where|pin|unpin|gc|read|put.begin|put.chunk|put.end`
with `app`. Errors: `NotFound` (no holder), `PermissionDenied` `grant_missing`, `InvalidParams`
`quota` / `too_large`, `verify_failed` (every copy was bad).

Not yet: replicas / `pin_on` (keep N copies on chosen machines), sharing a blob between apps,
putting from a panel page (the bridge carries ≤ 256 KiB), and streaming a big panel media range
without first fetching the whole blob to the Mac.

