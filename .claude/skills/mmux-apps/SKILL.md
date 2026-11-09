---
name: mmux-apps
description: Build, install and operate mmux fleet apps (and plugins). Scaffolds with `mmux apps new` (incl. `--template cli-tool`), writes app.toml (roles, place, grants, [talk], [[commands]], [ui] status/panels, [config], secrets, agent_tools), uses the TS/Rust app SDK, walks consent (powerful grants), install/dev/status/logs/rollout/rollback/rm/revoke/secret, and tests on the fake fleet; reference apps gh-prs, fleet-health, beads-fleet. Use when someone says "build an app that…", "wrap <tool> as an mmux app", "show X in a panel/status item", "run a service on every machine", "add a palette command from an app", "install/upgrade/roll back an app", "write a plugin", or an app install fails/exits 7.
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
`apps/beads-fleet` (queue + workers driving Claude/Codex sessions with MCP tools).

## A. Pick a starting shape

| want | start |
| --- | --- |
| wrap a CLI (gh, kubectl, bd…) on the machine that has its login | `mmux apps new kctl --template cli-tool` |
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
2. `mmux apps status [gh-prs] [--node N] [--json]` · `mmux apps logs gh-prs/prs [--node N] [-f]`
3. Canary: `mmux apps rollout gh-prs --on atlas [<src>] [--yes]` · back: `mmux apps rollback gh-prs [<tree>]` (last 3 kept).
4. Secrets: `mmux apps secret set gh-prs GH_TOKEN < token.txt` (stdin only) + `grants = ["secrets:GH_TOKEN"]` + `[[secrets]] name = "GH_TOKEN", roles = ["prs"]`.
5. Withdraw one grant: `mmux apps revoke gh-prs pane.write --on atlas` (effective immediately). Remove: `mmux apps rm gh-prs`.
6. In the app: `apps open` (Apps tab: r restart, l logs, o panel, u rollback, x remove), `apps panel gh-prs/prs`.

Exit codes: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 5 timeout · 6 no instance · 7 consent declined · 8 verification failed.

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

## F. Test without real machines (fake fleet)

1. `scripts/fleet-demo.sh`: in-process topology (mac, omarchy, atlas, beads-hub, devbox-7) with beads-fleet installed; prints env (`MMUX_CONFIG`, `MMUX_SOCKET`, `MMUX_CTL=/nonexistent`, `XDG_*`) under `/tmp/mmf…`; Ctrl-C stops all.
2. In another terminal, export what it printed, then `mmux apps status --headless`, `mmux net status`, `mmux apps install ./myapp --yes --headless`.
3. Rust traces: `cargo test -p mmux-fakefleet --test traces`; app tests e.g. `apps/gh-prs/test/run.sh` (fake `gh` on PATH); full gate `harness/apps/check`.

## G. Plugins (small, per-machine extensions)

- `plugin.toml` (`plugins/examples/{hello-world,pr-status,bus-echo}`): `name`, `version`, `exec`, `activation` (`command:<id>.*`, `view:<id>.*`, `worktree:*`, `signal:<pattern>`), `permissions` (`pane.read|write|spawn`, `fs.read`, `git.read`, `net`, `bus.publish`), `[bus] serve`, `[[contributes.commands]] id/title`, `[[contributes.views]] id/title/location/kind` (tree|list|table|markdown|form).
- Install everywhere as a one-role app: `mmux apps install plugins/examples/hello-world` (role `main`, every machine). Or relay-push to some nodes: `mmux push <dir> --hosts a,b`.
- Run: palette `plugin hello-world.greet` (or `hello-world.greet` as a registered command); `plugin reload`.
- Bus-only scripts: `hook.toml` (see `mmux-network` skill references).

## Verify

1. `mmux apps status gh-prs` → `gh-prs/prs@<node>  running …`.
2. `mmux apps logs gh-prs/prs` shows the service's start line; `sup` lines show restarts/health.
3. Status item text appears in the Apps tab; `mmux commands --source app:gh-prs` lists `gh-prs.refresh`.
4. Headless request from JS: `mmux js 'return await mmux.machine().request({app:"gh-prs", role:"prs"}, "prs.summary", {})'`.

## Common errors

| Symptom | Fix |
| --- | --- |
| exit 7 `consent declined` | run on a tty and answer y, or add `--yes` |
| `PermissionDenied denied` (+ the line that would allow it) | add the `[talk]` line; panel/status need `"mac -> <role>"` |
| `grant_missing` / `grant_missing_on_target` | add the grant to the role, reinstall (consent again); check `apps revoke` |
| `NotFound no_instance` / `no handler` | role not placed (labels/`where`) / service not serving yet (≤ 5 s `starting`) |
| `crash_loop` (≥ 10 crashes in 10 min) | `mmux apps logs <app>/<role>`; fix; `apps restart` or install a new version |
| `old_daemon` | update the host's mmuxd: `mmux host test <host>` |
| unknown key in app.toml | manifest is strict per section: see references/manifest.md key lists |
| fleet secret error mentioning `MMUX_KEYS=keychain` | fleet secrets need the file store: unset `MMUX_KEYS`, set the secret again |
