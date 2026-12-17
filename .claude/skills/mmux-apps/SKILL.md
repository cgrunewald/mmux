---
name: mmux-apps
description: Build, install and operate mmux fleet apps (and plugins). Scaffolds with `mmux apps new` (incl. `--template cli-tool`, `--template job`), writes app.toml (roles, place, grants, [talk], [[commands]], [ui] status/panels, [config], secrets, agent_tools, scheduled jobs: schedule + run, [blobs]), uses the TS/Rust app SDK, walks consent (powerful grants), install/dev/status/logs/stop/start/config/rollout/rollback/rm/revoke/secret, installs from GitHub with `mmux install owner/repo` (`mmux sources`, `mmux update`), publishes with `mmux publish`, finds apps with `mmux search`, and tests on the fake fleet; reference apps gh-prs, fleet-health, beads-fleet. Use when someone says "build an app that…", "wrap <tool> as an mmux app", "show X in a panel/status item", "run a service on every machine", "run X nightly on my devboxes" / "schedule a cron job on machines", "add a palette command from an app", "share screenshots/files/media between machines" (fleet blobs), "install/upgrade/roll back an app", "stop a role on one machine", "change an app's settings (per machine)", "install an app from GitHub", "update my apps", "publish/release my app", "write a plugin", or an app install fails/exits 7.
---

# mmux fleet apps

An app = a directory with `app.toml` + the files its services run. mmux places each **role** on machines
(by label), supervises it, connects roles over the signed bus, and adds panels/status/commands to the Mac.

```text
 app.toml ── mmux apps install ──► consent plan (y/N) ──► bundles pushed ──► signed roster/placement/policy ──► services start
 role:gh-prs/prs on the machine labelled gh  ◄── bus request prs.list ── Mac panel / status item / other roles
```

Full manifest + SDK + plugin reference: [references/manifest.md](references/manifest.md).
Reference apps (read them, copy their shape): `apps/gh-prs` (wrap a CLI), `apps/fleet-health` (every machine reports, one board),
`apps/beads-fleet` (queue + workers driving Claude/Codex sessions with MCP tools), `apps/projects` (human-in-the-loop
projects as markdown files; a machine works on as many as its `slots` (per machine settings), each in its own git worktree; agents journal into theirs; panels as workspace panes).

## A. Pick a starting shape

| want | start |
| --- | --- |
| wrap a CLI (gh, kubectl, bd…) on the machine that has its login | `mmux apps new kctl --template cli-tool` |
| run something on a schedule (nightly backup, hourly sync) on some machines | `mmux apps new backup --template job` (section H) |
| a server + workers | `mmux apps new demo --ts --role server --role worker` |
| Rust service | `mmux apps new demo --rust --role server` |
| react to bus signals / add an inspector view | a plugin (section G) |

Scaffold writes only into a missing/empty dir (`--dir D` to choose). Names: `[a-z][a-z0-9-]{0,31}`.
TS services need Node ≥ 22.18 (types stripped); the SDK is vendored at `vendor/mmux-app-sdk.mjs` (no npm install).

## B. Build a CLI-wrapping app (the gh-prs recipe)

1. `mmux apps new kctl --template cli-tool` → `app.toml`, `service.mjs`, `lib.mjs` (`toolArgs`/`parse`), `web/` panel stub, `test/lib.test.mjs`.
2. Edit `[config] bin/targets` in app.toml, `toolArgs`/`parse` in lib.mjs.
3. Rules (from `docs/apps.md` §14): argv arrays via `execFile` (never shell strings); validate input before argv; timeout + output cap; typed errors that say what to do and where (`gh_auth`: "run `gh auth login` on ghbox"); cache per input, one run in flight per key; credentials stay on that machine (or a fleet secret → env), never logged.
4. Unit test: `node --test kctl/test/` (fake tool on PATH).
5. Place it: `mmux fleet label <machine> kctl` (role has `prefer = ["label:kctl"]`; `prefer` is a preference, `where` is a filter).
6. Run with live re-push: `mmux apps dev kctl --on <machine>` (auto-approves, redeploys on save ≤ 1/s, streams logs; Ctrl-C leaves it installed).

Minimal manifest (gh-prs, trimmed):

```toml
name = "gh-prs"
version = "0.1.0"

[roles.prs]
place   = { count = 1, prefer = ["label:gh"] }
service = { exec = ["node", "prs.mjs"], restart = "always", limits = { memory_mb = 256 } }
serve   = ["prs.list", "prs.summary", "prs.refresh"]
grants  = ["ui.commands:open-url"]          # panel rows open PRs; powerful, asked on the Mac

[talk]
"mac -> prs" = ["topic:prs.list", "topic:prs.summary", "topic:prs.refresh"]

[ui]
status = { role = "prs", command = "prs.summary", every = "60s" }   # "4 open · 1 failing"

[[ui.panel]]
id = "prs"
kind = "web"
entry = "web/index.html"
title = "Pull requests"

[[commands]]                                 # → palette/keys/`mmux commands` as gh-prs.refresh
name = "refresh"
title = "Refresh pull requests"
role = "prs"
topic = "prs.refresh"

[config]
repos = { type = "string", default = "", description = "owner/name, comma or space separated" }
```

Service (TS):

```js
import { App } from "./vendor/mmux-app-sdk.mjs";
const app = new App();
await app.ready();                                   // hello: app.node, app.role, app.config, app.grants
await app.serve("prs.summary", async (m) => "4 open · 1 failing");
await app.run();                                     // or app.loop(async () => { …; await app.sleep("30s"); })
```

Panel JS (sandboxed web view, no network): `await mmux.app.request("prs", "prs.list", {})`,
`mmux.app.commands.run("open-url https://…")` (needs the grant), `mmux.app.subscribe(pattern, cb)`, `mmux.app.theme`.
Panel/status requests arrive `from = mac`, so each needs a `"mac -> <role>"` talk line.

## C. Install, consent, operate

1. `mmux apps install ./gh-prs` → prints the plan per machine (roles, grants, talk, drivers, secrets), asks `y/N` on a tty.
   - `--yes` approves; no tty and no `--yes` → **exit 7**, nothing changes. Same/fewer permissions on upgrade → `no new permissions`, no prompt.
   - Powerful grants start **unticked** in the app's consent sheet: `agents.approve`, `agents.tools`, `pane.write`, `ui.commands[:<cmd>]`, `secrets:*`.
   - Override config at install: `--set repos="acme/web acme/api"` (repeatable, type-checked; needs `--headless` today).
   - From git: `mmux apps install 'git+https://…#<sha>'`.
   - From GitHub, updatable: `mmux install owner/repo[/path][@ref]` (also `https://github.com/o/r/tree/<ref>/<path>`,
     any git URL, a folder; `mmux apps install owner/repo` is the same). No `@ref` = newest `v*` tag, else the default
     branch; `@v1.2.0` pins, `@main` follows, `@<sha>` exact. Keeps a git checkout in `~/.local/share/mmux/sources/`
     (`$MMUX_SOURCES_DIR`), records `sources.json`, same consent plan (names `owner/repo@<sha> (<tag>)`).
     Repo root `mmux.toml` with several `[[package]] path, kind` → lists them, exit 2: pick `--path <p>` or `--all`.
   - `mmux sources` (update available?) · `mmux update <app>|--all [--yes]` (old → new sha + files changed; same
     permissions: no prompt; new ones: y/N, no tty → exit 7, nothing changes).
2. `mmux apps status [gh-prs] [--node N] [--json]` · `mmux apps logs gh-prs/prs [--node N] [-f]` · mmux's own logs on that machine (daemon placing/supervising it): `mmux logs mmuxd --node N --grep gh-prs`
2b. Stop one role on one machine (misbehaving worker): `mmux apps stop gh-prs/prs --node atlas` (no `--node`: the whole
   role, everywhere; a count role is paused, never moved) · undo: `mmux apps start gh-prs/prs [--node atlas]`. Held in
   the signed placement: survives restarts, re-installs, failover; status shows `stopped (held)`. A `count` role stopped
   with `--node` moves to another match (refused if none). Placement follows labels: `mmux fleet label <m> <l> [--rm]`
   starts/stops instances at once, no re-install needed (docs/apps.md §2).
2c. Settings, live (no re-install, no consent): `mmux apps config gh-prs` (table: key, type, default, all machines,
   per machine, value per machine; `--json`) · `mmux apps config gh-prs repos="acme/web" [--on atlas]` · `--unset repos
   [--on atlas]`. Checked like `--set` (bad key/value → exit 2, nothing changes); kept in the signed placement (survives
   restarts and re-installs; a new version drops overrides it no longer accepts). Only instances whose values change
   restart; jobs take them at their next run; `mmux apps logs` shows `settings changed: k a → b`. In the app: Apps tab →
   Settings (scope All machines / a machine, Reset per field). docs/apps.md "Settings".
3. Canary: `mmux apps rollout gh-prs --on atlas [<src>] [--yes]` · back: `mmux apps rollback gh-prs [<tree>]` (last 3 kept).
4. Secrets: `mmux apps secret set gh-prs GH_TOKEN < token.txt` (stdin only) + `grants = ["secrets:GH_TOKEN"]` + `[[secrets]] name = "GH_TOKEN", roles = ["prs"]`.
5. Withdraw one grant: `mmux apps revoke gh-prs pane.write --on atlas` (effective immediately). Remove: `mmux apps rm gh-prs`.
6. In the app: `apps open` (Apps tab: r restart, l logs, o panel, u rollback, x remove), `apps panel gh-prs/prs`.
7. A panel as a pane next to terminals from the shell with `mmux app open app:gh-prs/prs --split right` (palette: `Open <title> as a pane`);
   `web-pane tile` (inspector tab → pane) · `web-pane dock` (pane → tab). One mount per tab (in a session's tab it is part of that session); ⌃S works while the
   page has the keyboard (docs/apps.md §8 "Panels as panes").

Exit codes: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 5 timeout · 6 no instance · 7 consent declined · 8 verification failed.

### Publish an app / plugin / skin

1. Repo layout: the package at the root, or several in folders listed by a root `mmux.toml`
   (`[[package]] path = "apps/x"  kind = "app|plugin|skin"`).
2. `mmux publish --dry-run` → validates manifests (skins: `mmux herdr check`), prints the audit (grants per role,
   secrets, skin calls), needs a clean, pushed tree and an unused tag. Exit 1 on any problem.
3. `mmux publish --version 1.2.0` → writes the version into app.toml/plugin.toml (commit `release v1.2.0` + push),
   tags `v1.2.0`, pushes it, `gh release create` (no gh: prints how). Skins need `--version`.
4. Add the topic so `mmux search` finds it: `gh repo edit --add-topic mmux-app` (or `mmux-plugin`, `mmux-skin`).
5. Find others: `mmux search <words> [--kind app|skin|plugin]`.

## D. Commands and key bindings from apps

- `[[commands]] name, title, description?, role, topic, args?, when?` registers `<app>.<name>`; running it = bus request to `role`/`topic` with the parsed args.
- Bind: `[mode.main.binding] prefix-shift-p = "gh-prs.refresh"`; list: `mmux commands --source app:gh-prs` (app must be running).
- An app running UI commands needs grant `ui.commands` (or allowlist `ui.commands:<name>`); never `install-cli`, `exec-and-forget`, consent answers.

## E. Agent tools (apps that drive Claude/Codex)

Declare tools so consent shows them and they can be pre-allowed (needs `agents.approve` too):

```toml
[roles.worker]
serve  = ["beads.worker.ping", "agent.tool.*"]
grants = ["agents.spawn", "agents.control", "agents.tools", "agents.read"]

[[roles.worker.agent_tools]]
name        = "bead_done"
description = "Call this once the bead is finished."
```

Then `app.agents.start({harness: "claude", prompt, cwd, tags, tools: [{name, description, input, handler}]})`; the agent sees `mmux__<app>__<tool>`. Details: `mmux-agents` skill.
Agents someone started by hand: `app.agents.attach(pane, {yield: "pause", tools})` gives them the tools; they have no MCP
bridge, so they call them from their shell with `mmux tool [<name> '<json>']` (`apps/projects` does this). Tell them so at start:
`app.call("agents.context.set", {text, cwd?})` (≤ 4000 chars per entry, refresh < 2 min; `cwd`: only for sessions started in that dir or below, the longest match wins, else the app's machine-wide entry; ≤ 32 per app); the SessionStart hooks of `mmux agents hooks install claude|codex` print it as context.

## F. Test without real machines (fake fleet)

1. `scripts/fleet-demo.sh`: in-process topology (mac, omarchy, atlas, beads-hub, devbox-7) with beads-fleet installed; prints env (`MMUX_CONFIG`, `MMUX_SOCKET`, `MMUX_CTL=/nonexistent`, `XDG_*`) under `/tmp/mmf…`; Ctrl-C stops all.
2. In another terminal, export what it printed, then `mmux apps status --headless`, `mmux net status`, `mmux apps install ./myapp --yes --headless`.
3. Rust traces: `cargo test -p mmux-fakefleet --test traces`; app tests e.g. `apps/gh-prs/test/run.sh` (fake `gh` on PATH); full gate `harness/apps/check`.

## G. Plugins (small, per-machine extensions)

- `plugin.toml` (`plugins/examples/{hello-world,pr-status,bus-echo}`): `name`, `version`, `exec`, `activation` (`command:<id>.*`, `view:<id>.*`, `worktree:*`, `signal:<pattern>`), `permissions` (`pane.read|write|spawn`, `fs.read`, `git.read`, `net`, `bus.publish`), `[bus] serve`, `[[contributes.commands]] id/title`, `[[contributes.views]] id/title/location/kind` (tree|list|table|markdown|form).
- Install everywhere as a one-role app: `mmux apps install plugins/examples/hello-world` (role `main`, every machine). Or relay-push to some nodes: `mmux push <dir> --hosts a,b`.
- Run: palette `plugin hello-world.greet` (or `hello-world.greet` as a registered command); `plugin reload`.
- Bus-only scripts: `hook.toml` (see `mmux-network` skill references).

## H. Scheduled jobs ("run X nightly on my devboxes")

A role with `schedule` + `run` instead of `service`: each placed machine's mmuxd runs it once per fire (docs/apps.md §15).

1. `mmux apps new backup --template job` → `app.toml` + `job.sh` (role `nightly`, `place = { every = true, where = ["label:backup"] }`).
2. Edit it to the ask, e.g. nightly on the devboxes:

```toml
[roles.backup]
place    = { every = true, where = ["label:devbox"] }
schedule = { cron = "0 3 * * *", tz = "local", jitter = "5m", catch_up = "once", overlap = "skip", timeout = "30m" }
run      = { exec = ["./backup.sh"] }
```

   - `cron`: 5 fields (ranges `1-5`, steps `*/15`, lists, `jan`/`mon` names) or `@hourly` `@daily` `@weekly` `@monthly` `@every 15m`.
   - `tz`: `local` or IANA (`America/Denver`); DST gap → runs once an hour later, fold → once.
   - `jitter` ≤ the period, fixed per machine. `catch_up`: `once` | `skip` (missed while asleep/off/mmuxd down).
   - `overlap`: `skip` | `queue` (one waits) | `kill` (stop, start again). `timeout` kills the whole process group.
   - `run` = same env/cwd/secrets/grants/bus as a service; plus `MMUX_JOB_TRIGGER` (`scheduled|caught_up|manual|queued`), `MMUX_JOB_RUN`, `MMUX_JOB_SLOT_MS`.
   - Not allowed: `service` with `schedule`; `serve`/`on`/`queue`/`kv`/`streams`/`exposes` on a job.
3. `mmux fleet label <machine> devbox` for each machine; `mmux apps install ./backup` → consent says `every day at 03:00 local on machines labelled devbox (3 now)`.
4. Operate:
   - `mmux apps jobs [backup] [--json]`: per machine schedule, next run, last run, result, time taken (+ why a run was skipped or caught up).
   - `mmux apps run backup.backup [--on devbox-1]`: fire now (`overlap` applies).
   - `mmux apps logs backup/backup`: live output since mmuxd started.
   - `mmux apps jobs backup --history [--role R] [--on N] [-n 20]`: stored runs and skips per machine (why, slot, result, exit/signal, time, output size).
   - `mmux apps jobs backup.backup --log [<run-id>|last]`: one run's stored stdout/stderr (secrets as `***`).
   - Stored on each machine under `<state>/apps/<app>/jobs/`: `<role>.runs.jsonl` (500 runs / 1 MB), `<role>/runs/<id>.log` (1 MB per run, head + tail; 50 runs / 20 MB); kept across restarts and rollbacks, deleted by `apps rm`.
   - Debug a failure: `apps jobs` (which machine, result) → `--history` (since when) → `--log <id>` → fix, `rollout`, `apps run --on <machine>`.
   - States: `scheduled` (healthy, between runs) · `running` · `failed` (last run failed; next fire still happens).
5. Test: `FakeFleet::fake_clock(t)` then `clock.advance_to(slot)` / `clock.suspend(ms)` (simulated sleep); see `crates/mmux-fakefleet/tests/schedules.rs`.

## I. Blobs: files and media across machines

Grant `blobs` + optional `[blobs] quota_mb / ttl`; `app.blobs.put` → `sha256-…` id; send the id in a signal; any
role/the CLI/a panel reads it (`getBytes`, `get` ranges, `<img src=mmux.app.blobs.url(id)>`). The reading machine
fetches it from a holder, verifies the hash, caches it. Pin what must survive; unpinned blobs go after the ttl.
Example: `apps/shot-feed`. CLI: `mmux blobs put|get|ls|stat|where|pin|unpin|gc --app <app>`. Details: docs/apps.md §16.

## Verify

1. `mmux apps status gh-prs` → `gh-prs/prs@<node>  running …`.
2. `mmux apps logs gh-prs/prs` shows the service's start line; `sup` lines show restarts/health.
3. Status item text appears in the Apps tab; `mmux commands --source app:gh-prs` lists `gh-prs.refresh`.
4. Run `mmux app apps panel gh-prs/prs` with the Mac app open. Verify that the panel loads PRs or its empty state and the status item shows a summary. The panel and status item issue app-scoped requests. A standalone `mmux js` request naming the target app still runs as a non-app caller and cannot use its `mac -> prs` rule.

## Common errors

| Symptom | Fix |
| --- | --- |
| exit 7 `consent declined` | run on a tty and answer y, or add `--yes` |
| `PermissionDenied denied` (+ the line that would allow it) | add the `[talk]` line; panel/status need `"mac -> <role>"` |
| `grant_missing` / `grant_missing_on_target` | add the grant to the role, reinstall (consent again); check `apps revoke` |
| `NotFound no_instance` / `no handler` | role not placed (labels/`where`) / service not serving yet (≤ 5 s `starting`) |
| `crash_loop` (≥ 10 crashes in 10 min) | `mmux apps logs <app>/<role>`; fix; `apps restart` or install a new version |
| `old_daemon` | update the host's mmuxd: `mmux host test <host>` |
| `quota` / `too_large` on a blob put | raise `[blobs] quota_mb` (≤ host ceiling), unpin old blobs, `mmux blobs gc` |
| `verify_failed` on a blob get | every holder's copy was bad (dropped); put it again |
| unknown key in app.toml | manifest is strict per section: see references/manifest.md key lists |
| fleet secret error mentioning `MMUX_KEYS=keychain` | fleet secrets need the file store: unset `MMUX_KEYS`, set the secret again |
