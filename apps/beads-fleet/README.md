# beads-fleet

The design's worked example (`harness/apps/design.html`, "Worked example: one beads server,
many workers"): one machine keeps a queue of beads; a worker on every other machine claims a
bead, runs an agent for it in a new pane, and reports back. The Mac shows a board.

```text
 worker (every label:worker machine)                      server (label:beads-hub, else any)
   beads.claim {key} ───── role:server ─────────────────►  queue.claim (lease held by msg.from)
   pane: sh -c "$agent_cmd"   ($BEAD = prompt)              ◄─ {id, prompt, repo, attempt}
   keepAlive beads.renew every 60 s ────────────────────►  queue.heartbeat
   agents.waitDone(pane)  (OSC 7501 / hooks)
   beads.done {id, summary} ────────────────────────────►  queue.ack {node, summary}
                                                            beads.changed ─► mac (board panel)
```

Nothing names a host, port or protocol: a devbox's claim goes daemon → WebSocket → hub → server;
a home machine's goes daemon → Mac → server (`network.toml` decides, not the app).

## Files

| file | what |
| --- | --- |
| `app.toml` | roles `server` (queue `work`, `failover = "none"`) and `worker` (`count = every`, grants `pane.spawn`, `agents.read`); talk rules; `[ui]` status, board panel, `beads: add bead` command, pane badges |
| `server.mjs` | thin wrapper over the app queue: `beads.claim / renew (= heartbeat) / done / add / list / summary / ping`; `import_bd = true` imports `bd ready --json` when `bd` is on PATH (by bead id: idempotent). No state of its own: a restarted server finds every lease in the queue |
| `worker.mjs` | the design's worker code as written (from `const server` on; `test/design-diff.sh` checks it) |
| `lib.mjs` | the server handlers (over any queue), board rows, `bd` import, and `adapt(app)`: the design's literal `panes.spawn(["claude", bead.prompt])` runs `config.agent_cmd` (`sh -c`, `$BEAD` = prompt, `$BEAD_ID`), posts the pane badge (`bd-12`), and copies the SDK's log lines (`loop: …` errors) to stdout so `mmux apps logs` shows them |
| `web/` | the board panel: Ready / Claimed / Done, live on `beads.changed` |
| `vendor/mmux-app-sdk.mjs` | `sdk/app-ts/dist/index.js` (f32), sha256 `5f80e21ed1b9294f7de5b8cdf1673bd6a802769534768428753decb6e4d9edbb` (f47: + `AppOpts.backoff` / `app.backoffMs`; f51: one file with `app.machine`/`machines` (§18) and `app.agents` sessions (§17)) |

Config (`[config]` defaults): `max_agents` 2, `agent_cmd` `claude -p "$BEAD"`, `lease` `5m`,
`import_bd` false.

Exactly once: a bead is leased to one node at a time; `beads.renew` / `beads.done` are accepted
only from the node holding the lease. A worker that goes quiet past its lease loses the bead (it
goes back to ready, attempt + 1) and its late `beads.done` is refused with `lease_lost`, so a bead
completes once even when it ran twice. Retries of one request carry one key (the bus dedupes).

## Install

Labels decide placement: `mmux fleet label beads-hub beads-hub`, `mmux fleet label <box> worker`.

```sh
mmux apps install ./apps/beads-fleet                                  # from a folder
mmux apps install 'git+https://example.com/you/beads-fleet.git#<40-hex sha>'   # sha-pinned git (the app at the repo root)
mmux apps status beads-fleet
```

The consent sheet lists `pane.spawn` + `agents.read` on every worker machine and the talk rules.

## Test

```sh
apps/beads-fleet/test/run.sh              # node --test, design-diff, the fleet tests (temp HOME/XDG)
node --test apps/beads-fleet/test/*.test.mjs
apps/beads-fleet/test/design-diff.sh
```

`test/beads_fleet.rs` runs the app on `mmux-fakefleet`'s design topology (mac, omarchy, atlas,
beads-hub, devbox-7) with a test agent (`test/agent.sh`, OSC 7501) and a 3 s lease: 20 beads by
three workers each run and done once; a worker killed mid-bead; the server killed (queue intact);
the Mac down (devbox-7 and omarchy keep pulling through the hub); the devboxes hub unreachable
with the server at home (home keeps working); a worker's links cut mid-job (reclaimed, the late
done refused). The test crate lives outside the workspace and builds into the workspace `target/`.
