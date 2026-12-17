# beads-fleet

The design's worked example (`harness/apps/design.html`, "Worked example: one beads server,
many workers"), on agent sessions (f53): one machine keeps a queue of beads; a worker on every
other machine claims a bead and runs it in an interactive, steerable agent session (Claude Code
or Codex) tagged with the bead; the agent finishes the bead by calling an injected MCP tool. A
person can type into any of those sessions at any time. The Mac shows a board.

```text
 worker (every label:worker machine)                         server (label:beads-hub, else any)
   beads.claim {key} ──────── role:server ───────────────►  queue.claim (lease held by msg.from)
                                                             ◄─ {id, prompt, repo, harness?, lease}
   keepAlive beads.renew {id, lease} every 60 s ─────────►  queue.heartbeat (that lease only)
   agents.start {harness: config.harness ?? "claude", prompt, cwd: repo,
                 tags {bead: id}, tools [bead_done, bead_note], yield: "pause"}   (interactive, no -p)
     agent ── mmux__beads-fleet__bead_done {summary} ── MCP bridge ── agent.tool.bead_done ──►
     worker: the lease check (this claim's own session, lease held) ── beads.done {id, lease, session}
                                                             ─► queue.ack {node, session, summary}
   turn ended without bead_done ── agents.send (nudge; ≤ config.nudges)
   a human types into the pane ── mode human: nudges wait for the release, the lease is kept,
                                   bead_timeout stops counting
   agent exits / gives up / bead_timeout ── beads.release {id, lease} ─►  queue.nack (ready now)
                                                             beads.changed ─► mac (board panel)
   server: beads.list / summary ── app.machines({role: "worker"}).agents.sessions.list({tags: {bead: "*"}})
```

Nothing names a host, port or protocol: a devbox's claim goes daemon → WebSocket → hub → server;
a home machine's goes daemon → Mac → server (`network.toml` decides, not the app).

## Files

| file | what |
| --- | --- |
| `app.toml` | roles `server` (queue `work`, `failover = "none"`, grant `agents.read` for the board's sessions) and `worker` (`every`, grants `agents.spawn`, `agents.control`, `agents.tools`, `agents.read`; serves `agent.tool.*` and its health `beads.worker.ping`); talk rules; `[ui]` status, board panel, `beads: add bead` command, pane badges |
| `server.mjs` | thin wrapper over the app queue: `beads.claim / renew (= heartbeat) / done / release / note / add / list / summary / ping`; renew, done, release and note need the claim's own lease; list and summary add each bead's agent sessions (by tag, from every worker machine); `import_bd = true` imports `bd ready --json` when `bd` is on PATH (by bead id: idempotent). No state of its own (notes of claimed beads live in memory until done) |
| `worker.mjs` | the worker loop of `docs/apps.md` §1 as written (from `const server` on; `test/design-diff.sh` checks it) |
| `lib.mjs` | the server handlers (over any queue), board rows, `bd` import; `beadJob`: the `bead_done` / `bead_note` tools and **the lease check** (a call counts only from the session started for this claim while its lease is held; an orphan session of a restarted worker is refused and stopped), nudges, `bead_timeout` paused while a human has the session; `adapt(app)`: the bead's own harness, a scripted `config.agent_cmd` as a `generic` session, the pane badge (`bd-12`), `[config]` timers, SDK log lines to stdout |
| `web/` | the board panel: Ready / Claimed / Done, live on `beads.changed`; each card lists its agent sessions (harness · node · state, "human has it") and the last note |
| `vendor/mmux-app-sdk.mjs` | `sdk/app-ts/dist/index.js` (f32), sha256 `bba4334a288fdc69bfcf43c10fa9f169ee1fcfb234245d8b5fe2d4d2fb77a957` (f47: + `AppOpts.backoff` / `app.backoffMs`; f51: one file with `app.machine`/`machines` (§18) and `app.agents` sessions (§17); f63: + `app.commands` (§19.3)) |

Config (`[config]` defaults): `harness` `claude` (or `codex`; `beads.add {harness}` per bead),
`lease` `5m`, `renew` `60s`, `idle` `10s`, `retry_max` `5s`, `bead_timeout` `2h`, `nudges` 2, `nudge_after` `3m` (a turn that ends without `bead_done` is nudged only after this much quiet; a turn the agent starts itself, e.g. when a background task finishes, cancels it and resets the count),
`max_agents` 2, `import_bd` false, `agent_cmd` `claude -p "$BEAD"` (only a changed value is
used: a scripted agent run as a `generic` session, done when it says done over OSC 7501 or
exits 0; the reference fleet tests and the real e2e use this).

Exactly once: a bead is leased to one node at a time; `beads.renew` / `beads.done` /
`beads.release` are accepted only from the node holding the lease, with that claim's lease. A
worker that goes quiet past its lease loses the bead (ready again, attempt + 1) and its late
`beads.done` is refused with `lease_lost`; an agent session whose worker died (the pane lives on)
can no longer finish anything: its `bead_done` reaches the restarted worker, which refuses it and
stops the session. A bead completes once even when it ran twice. Retries of one request carry one
key (the bus dedupes).

## Install

Labels decide placement: `mmux fleet label beads-hub beads-hub`, `mmux fleet label <box> worker`.

```sh
mmux apps install ./apps/beads-fleet                                  # from a folder
mmux apps install 'git+https://example.com/you/beads-fleet.git#<40-hex sha>'   # sha-pinned git (the app at the repo root)
mmux apps status beads-fleet
```

The consent sheet lists `agents.spawn`, `agents.control`, `agents.tools` and `agents.read` on
every worker machine, `agents.read` on the server's, and the talk rules.

## Test

```sh
apps/beads-fleet/test/run.sh              # node --test, design-diff, the fleet tests (temp HOME/XDG)
node --test apps/beads-fleet/test/*.test.mjs
apps/beads-fleet/test/design-diff.sh
```

`crates/mmux-fakefleet/tests/agent_fleet.rs` (f53, also run by `run.sh`): 6 beads on 3 nodes,
fake-claude and fake-codex mixed, each session tagged, each bead done through the MCP tool
exactly once by its own session; a human keystroke pauses one (lease kept past `bead_timeout`)
while the others finish, release → it completes; an agent killed mid-bead → reclaimed, new
session, `mmux agents ls --tag beads-fleet/bead=<id>` finds both; a worker killed mid-bead → its
orphan session's `bead_done` is refused. `scripts/agent-smoke.sh` is the OPT-IN real smoke (one
real `claude` + one real `codex` session; uses your accounts; `MMUX_AGENT_SMOKE=1`; never in CI).

`test/beads_fleet.rs` runs the app on `mmux-fakefleet`'s design topology (mac, omarchy, atlas,
beads-hub, devbox-7) with a test agent (`test/agent.sh`, OSC 7501) and a 3 s lease: 20 beads by
three workers each run and done once; a worker killed mid-bead; the server killed (queue intact);
the Mac down (devbox-7 and omarchy keep pulling through the hub); the devboxes hub unreachable
with the server at home (home keeps working); a worker's links cut mid-job (reclaimed, the late
done refused). The test crate lives outside the workspace and builds into the workspace `target/`.
