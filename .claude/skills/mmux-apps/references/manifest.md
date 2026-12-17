# app.toml, SDK and plugin.toml reference

Sources: `crates/mmux-fleet/src/{manifest,types,commands}.rs`, `harness/apps/CONTRACTS.md` §7–9, §17, §19,
`docs/apps.md`, `apps/*/app.toml`, `sdk/app-ts/dist/index.d.ts`. Unknown keys are errors (per-section key lists below).

## Top level

`name` (`[a-z][a-z0-9-]{0,31}`), `version`, `description`, `[roles.<r>]`, `[talk]`, `[network]`, `[ui]`,
`[config]`, `[[secrets]]`, `[[driver]]`, `[[commands]]`, `[blobs]`.

## `[roles.<r>]`

| key | shape |
| --- | --- |
| `place` | `{count = N}` or `{every = true}`, `where = [selectors]` (filter), `prefer = [selectors]` (order); solved again on every label / enroll change (no re-install); `mmux apps stop <app>/<role> [--node N]` holds it off |
| `service` | `{exec = [argv], restart = "always"\|"on-failure"\|"never", health, env = {}, limits = {memory_mb, cpu_secs, nofile}, runtime = "process"\|"plugin"\|"wasm"}` |
| `serve` | request topic patterns this role answers (`agent.tool.*` for agent tools) |
| `on` | signal patterns it listens to |
| `queue` | `"work"`: hosts that queue (leases, durable) · `kv = true`: hosts the app's fleet KV |
| `grants` | see Grants |
| `exposes` | `{ ui = 8080 }` named ports · `streams = [names]` |
| `failover` | `"control"` (default) \| `"app"` \| `"none"` (default for queue/KV roles) · `failover_after = "120s"` |
| `[[roles.<r>.agent_tools]]` | `name` (`[a-z0-9_]{1,48}`), `description`: declared tools; the daemon refuses others |
| `schedule` | scheduled job (with `run`, instead of `service`): `{cron = "0 3 * * *" \| "@hourly" \| "@every 15m", tz = "local" \| IANA, jitter = "5m" (≤ period), catch_up = "once"\|"skip", overlap = "skip"\|"queue"\|"kill", timeout = "30m"}` |
| `run` | the job's one-shot process: `{exec = [argv], env = {}, limits = {…}}`; same env/cwd/secrets/grants/bus as a service; + `MMUX_JOB_RUN`, `MMUX_JOB_TRIGGER`, `MMUX_JOB_SLOT_MS` |

Selectors: `label:x os:linux|macos arch:arm64|x86_64 fabric:<f> node:<n> role:<r> gpu power:ac mem>=<GiB>`, `!` negates.
Health: `none` · `req:<topic>` (every 10 s) · `tcp:<port>` · `exec:[argv]` · `push` (`app.healthOk()` ≤ 30 s apart).
A role has `service` XOR (`schedule` + `run`); a job role cannot have `serve`, `on`, `queue`, `kv`, `streams`, `exposes`.
Job states: `scheduled` · `running` · `failed` (last run). Durable per job (`<state>/apps/<app>/jobs/`): `<role>.json` (schedule state),
`<role>.runs.jsonl` (history), `<role>/runs/<id>.log` (output, secrets redacted). CLI: `apps jobs [--history|--log]`, `apps run`.
Restart backoff 1 s → 60 s; ≥ 10 crashes / 10 min → `crash_loop`. Defaults: 1024 MB, nofile 4096.
Instance env: `MMUX_APP MMUX_ROLE MMUX_NODE MMUX_APP_VERSION MMUX_APP_SOCKET MMUX_APP_STATE MMUXD_SOCKET`,
`MMUX_CONFIG_<NAME>`; cwd = bundle dir; secrets never in env.

## `[talk]`

`"<role> -> <role|mac>" = ["topic:<pattern>", …]`. Built-in: own app's `mmux.kv.**`, `mmux.queue.**`,
`mmux.stream.**`, `mmux.role.holder`. Panels/status/commands come `from = mac`.

## `[network]`

`needs = ["request" | "signal" | "durable" | "stream"]` (fabrics a role may be placed on must support them).

## `[ui]`

```toml
[ui]
status = { role = "server", command = "beads.summary", every = "10s" }
badges = "beads.badge"
# notifications = …

[[ui.panel]]
id = "board"         # kind = "web" needs entry
kind = "web"
entry = "web/index.html"
title = "Beads"
# where = …
```

`[[ui.commands]] title, topic, role` is the older alias of `[[commands]]`.

## `[[commands]]`

`name` (→ `<app>.<name>`), `title`, `description?`, `role`, `topic`, `when?`,
`args = [{name, type = "string"|"int"|"dir"|"ref"|"enum", values?, required?, rest?, description?}]`.

## `[config]`

`<name> = { type = "int"|"float"|"bool"|"string", default, min?, max?, enum?, per_machine?, description }`.
Service gets `app.config.<name>` and `MMUX_CONFIG_<NAME>`. Install-time override: `--set k=v` (validated; part of the bundle).
Live, without a re-install: `mmux apps config <app> k=v [--on <machine>]` / `--unset k` (same checks; kept in the
signed placement; only instances whose values change restart; jobs take them at their next run). Effective value on
machine N: default ← `--set` ← app-wide ← N's own. `per_machine = true` is a hint, not a restriction: the Apps tab's
Settings form and `apps config` mark the key "usually set per machine"; every key can be set per machine.
`description` is the form's help text.

## `[blobs]` (docs/apps.md §16)

`quota_mb` (per machine, 1..=1048576, default 256; host ceiling 10240), `ttl` (unpinned kept after last use, `1m`..`365d`,
default `7d`; host ceiling 30d). Needs a role with grant `blobs`. Consent shows `blobs: up to N MB per machine · …`.

## `[[secrets]]`, `[[driver]]`

`[[secrets]] name, roles = [..], persist?` + role grant `secrets:<NAME>`; value via `mmux apps secret set <app> <NAME>` (stdin).
`[[driver]] name, exec = [argv], sha256` (custom link driver; consent approves its hash).

## Grants

| grant | lets the app |
| --- | --- |
| `pane.spawn` / `pane.read` / `pane.write`* | start / read / type into panes |
| `agents.read` | list sessions, events, watch |
| `agents.spawn` | `agents.start`, `resume` |
| `agents.control` | attach, send, interrupt, stop, detach |
| `agents.approve`* | approve/deny permission prompts; pre-allow its tools |
| `agents.tag` | tag sessions (`<app>/<key>`) |
| `agents.tools`* | inject MCP tools (+ `serve = ["agent.tool.*"]`) |
| `fs.read`, `net`, `kv`, `queue`, `stream` | as named |
| `blobs` | `app.blobs.*`: put/get this app's content-addressed blobs anywhere in the fleet |
| `secrets:<NAME>`* | read that fleet secret |
| `ui.commands`* / `ui.commands:<cmd>`* | run (allowlisted) commands in the Mac app |

`*` = powerful: unticked by default in the consent sheet. Grants are per machine; checked at the target node.

## TS SDK (`vendor/mmux-app-sdk.mjs`, `@mmux/app-sdk`)

```js
import { App, RpcError } from "./vendor/mmux-app-sdk.mjs";
const app = new App();
await app.ready();                       // app.app, app.node, app.role, app.config, app.grants
await app.serve("x.get", async (m) => ({ got: m.data, from: m.from }));   // throw RpcError.of("invalid_params", "…")
await app.on("x.changed", (m) => {});
const r = await app.request({ role: "server" }, "x.get", { id: 1 }, { timeout: "30s", key: app.newKey(), durable: true });
await app.signal("mac", "x.badge", { n: 3 });            // target: {role} | {node} | "mac" | null (broadcast)
const ka = app.keepAlive({ role: "server" }, "x.renew", { id }, "60s", onLost); ka.stop();
await app.kv.put("k", v); await app.fleetKv.get("k");    // queue: app.queue("work").put/claim/ack/nack/stats
await app.secrets.get("GH_TOKEN"); await app.panes.spawn(["htop"]);
await app.machine("omarchy").agents.sessions.list({ tags: { bead: "*" } });
await app.machines("*").status();                         // [{node, ok, value | error}]
await app.commands.run("open-url https://…");             // needs ui.commands on the Mac
const b = await app.blobs.put({ path: "shot.png" });     // {id: "sha256-…", size, type}; grant blobs
await app.blobs.pin(b.id, "keep"); const bytes = await app.blobs.getBytes(id);   // fetched from its holder, verified
await app.blobs.get(id, { offset, len });                // {info, stream}; .stat .unpin .list .where .url(id)
await app.loop(async () => { …; await app.sleep("10s"); }); // or await app.run();
```

Rust: `crates/mmux-app-sdk` (same names, snake_case). Requests retry `RelayDown`/`Timeout`/`Busy` with the same key
until `timeout` (default 30 s). Limits per instance: 200 req/s, 256 in-flight inbound.

## Web panel bridge (`mmux.app`)

`name`, `panel`, `theme` (CSS vars; `mmux:theme` event), `request(role, topic, data, {timeout, key})`,
`subscribe(pattern, cb)`, `status()`, `focusPane({node, pane})`, `openExpose(name)`, `notify(title, body)`,
`commands.run(cmd)`, `blobs.url(id)` (`<img>`/`<video>` src; Range OK), `context()` → `{workspace: {id, index, name}, pane: {node, pane} | null,
worktree: {node, path, branch?} | null, panel: {app, panel}}` (the window showing the panel),
`onContext(cb)` → unsubscribe (cb now + on each workspace / focus / worktree change, ≥ 150 ms apart;
key per-workspace data by `workspace.id`). Served from `mmux-app://<app>/`; CSP blocks every other origin (`connect-src 'none'`).
100 calls/s, 64 subscriptions, ≤ 256 KiB per message.
The same panel runs in an inspector tab or as a web pane in the layout (`open app:<app>/<panel> --split right`,
`web-pane tile|dock`): same sandbox and bridge, and the page can't tell which. Size the layout for narrow and
short frames (a pane can be ~12 columns wide); `mmux:theme` fires in both.

## plugin.toml

```toml
name = "pr-status"
version = "0.1.0"
exec = ["node", "dist/main.mjs"]
activation = ["worktree:*", "command:pr-status.*", "view:pr-status.*"]   # also "signal:<pattern>"
permissions = ["git.read", "net"]          # pane.read pane.write pane.spawn fs.read git.read net bus.publish

[bus]
serve = ["echo.**"]

[[contributes.commands]]
id = "pr-status.refresh"                   # registered as pr-status.refresh (bare ids get "<name>.")
title = "Refresh PR status"

[[contributes.views]]
id = "pr-status.panel"
title = "Pull request"
location = "sidebar.worktree"
kind = "tree"                              # tree | list | table | markdown | form
```

SDKs: TS `@mmux/plugin-sdk` (`new Plugin().serve(…).onSignal(…).run()`), Rust `mmux-plugin-sdk`.
A plugin dir installs as a one-role app (`mmux apps install <dir>`, role `main`, every machine, no `[config]`),
or relay-pushed per node (`mmux push <dir> --hosts a,b`). On a daemon: `<data_dir>/plugins/<name>/`
(`~/.local/share/mmux/plugins`).
