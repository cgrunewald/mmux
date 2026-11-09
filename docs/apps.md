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

## 1. Write an app

An app is a directory with `app.toml` and the files its services run. `mmux apps new <name>
--ts|--rust` scaffolds one. The reference app is `apps/beads-fleet/`: one machine holds a queue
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

Instance states: `starting → running`, `unhealthy`, `crash_loop`, `stopped`. A role that
declares `serve` is `starting` from spawn until its service registers its handlers (its first
`bus.serve`, any topic within the declaration), at most 5 s (`ready_wait_ms`; then `running`
with the log line `ready: no bus.serve within 5 s; running anyway`); `mmux apps install` returns only when all instances are `running`. A request in that
window gets `NotFound "no handler"` (test `ready.rs`: a server that serves 3 s after hello is
`starting` for those 3 s). A role with no `serve` is `running` at spawn.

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

`mmux apps install <dir|git+…#sha> --set key=value` (repeatable) overrides an app's `[config]`
defaults at install time. Each key must be declared in `[config]`; the value is parsed as that
field's type (`int`, `float`, `bool` = `true`/`false`, `string`) and checked against its
`min`/`max`/`enum`; any mistake exits `2` and nothing is staged. The values go into the staged copy
of app.toml, never your source, so the tree sha and consent plan show them, and every instance
gets them as `MMUX_CONFIG_<NAME>` and in `app.hello`'s `config`. A later install without `--set`
goes back to the defaults. `--set` works the same whether the running app's controller or the
headless one installs: through the app, the plan it shows (and the consent sheet, for `ctl apps
install <dir> --set k=v`) has the values and the tree they make, and the install is refused
(`consent_required`) if the bundle is no longer the tree that was approved.

| ![consent sheet](img/apps/consent.png) | ![Apps tab](img/apps/apps-view.png) |
|---|---|
| The consent sheet for an update: new grants and agent tools are marked `new` | The Apps tab: each app, its instances, Restart / Logs; old daemons get a banner |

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

## 9. CLI

```text
mmux fleet enroll atlas forge gamma      → enrolled atlas  machine key sha256:…   roster v3: atlas, forge, gamma
mmux fleet network network.toml          → network v1 signed
mmux apps new demo --ts --role server --role worker
mmux apps install ./echo --yes           → installed echo 0.1.0
mmux apps status [echo] [--json]         → echo/server@atlas running …
mmux apps logs echo/server [--on atlas] [-f]
mmux apps rollout echo --on atlas [--yes] · mmux apps rollback echo · mmux apps rm demo
mmux apps secret set echo TOKEN < value
mmux apps revoke echo pane.write --on atlas
mmux net status [--on a,b] [--json]
mmux net wait devbox-7 [--fabric devboxes] [--timeout 30s]   # exit 0 once its fabrics are attached
mmux net path omarchy beads-hub          → omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
```

Exit codes: `0` ok · `1` error · `2` usage · `3` denied · `4` unreachable · `5` timeout ·
`6` no instance · `7` consent declined · `8` verification failed. The CLI uses the running app's
controller when its ctl socket answers (`$MMUX_CTL`); `--headless` makes the CLI process the
controller (keys and secrets in `$XDG_CONFIG_HOME/mmux/fleet/`, state in `$XDG_DATA_HOME/mmux/fleet/`).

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

All reasons: `no_instance`, `stale_placement`, `placement_frozen`, `no_route`, `loop`,
`unsigned`, `bad_signature`, `not_in_roster`, `fleet_mismatch`, `denied`, `app_scope`,
`grant_missing`, `conflict`, `lease_lost`, `crash_loop`, `bundle_sha`, `bundle_missing`,
`driver_sha`, `resume_lost`, `auth`, `old_daemon`, `consent_required`, `too_large`, `rate`.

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

Session handle: `events({since})`, `send`, `approve(id)`, `deny(id)`, `interrupt`, `stop`, `resume`,
`tag({set, remove})`, `tools.add/remove`, `waitFor(state | predicate, {timeout})`, `waitDone`,
`detach`, `refresh`. In Rust the same names are snake_case: `events(since)` returns an iterator,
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
