# The `mmux` JS API (key bindings and `mmux js`)

Sources: `docs/js.md`, `harness/apps/CONTRACTS.md` §18–19.5, `crates/mmux-js`. Engine: Boa, one warm context.

## Globals

| call | returns | notes |
| --- | --- | --- |
| `mmux.commands.run(cmd \| [cmds])` | `Promise<{ok, results: [{command, ok, error?}]}>` | in order, stops at first failure; headless needs the app (`no_ui`) |
| `mmux.commands.list(source?)` | `[{name, source, usage, args, …}]` | `builtin`, `user`, `app:<name>`, `plugin:<id>` |
| `mmux.machine(node?)` | machine API | `node` = config.toml host name; none = this machine |
| `mmux.machines(sel)` | fan-out machine API | `"*"`, `"name"`, `[names]`, `{nodes: [...]}`; `.nodes`; every call → `[{node, ok, value} \| {node, ok: false, error: {code, message}}]` |
| `mmux.notify(title, body?)` | — | toast (headless: stderr) |
| `mmux.state()` | `{focus, mode, workspace, tab, pane, hosts}` | app only (`ui_only`) |
| `mmux.prompt(title, placeholder?)` | `Promise<string \| null>` | palette input; Esc → null; app only |
| `mmux.sleep(ms \| "2s")` | `Promise` | waiting costs no budget |
| `mmux.sh.run(cmd, {onOutput, timeout})` | `Promise<{code, stdout, stderr}>` | `$SHELL -lc`, cwd `$HOME`; `onOutput(text)` live; Esc / run end kills it; waiting is free. Your config only (keys, `js`, hooks): never apps, plugins, herdr mods, headless `mmux js` (`ui_only`) |
| `mmux.ui.sheet({title, message, buttons})` | `{id, update(opts), output(text), close(), wait()}` | `buttons: ["Yes", {id, label, primary}]`; `await wait()` → pressed id; closes when the run ends; app only |
| `mmux.ui.toast(text, {level})` | — | `info` \| `warn` \| `error`; app only |
| `mmux.context` | `{host, pane, worktree, cwd}` (+ `args` for registered commands) | focused pane at keypress |
| `console.log/info/warn/error/debug` | — | debug log (length only above trace); headless: stderr |

## Machine API (same on every machine)

| call | daemon method |
| --- | --- |
| `.call(method, params, {timeout})` | any control-socket method (`agents.sessions.list`, `pane.spawn`, …) |
| `.request(to, topic, data, {timeout})` | bus request; `to` = `"mac"`, `"<node>"`, `{node}`, `{app, role}` |
| `.signal(to, topic, data, {durable, ttl})` → `{id, queued}` | bus signal (`to` null = broadcast) |
| `.agents.list(filter)` / `.get(id)` / `.start(params)` | `agents.sessions.list` / `.get` / `agents.start` |
| `.agents.send(id, text)` / `.tag(id, set, remove)` / `.approve(id, p)` / `.deny(id, p)` / `.interrupt(id)` / `.stop(id)` / `.release(id)` | session control (bare tag keys) |
| `.panes.list()` / `.spawn(params)` / `.write(pane, text)` / `.kill(pane)` | `session.list` / `pane.spawn` / `pane.write` / `pane.kill` |
| `.apps.status(app?)` / `.logs(app, role)` / `.restart(app, role?)` | `app.status` / `app.logs` / `app.restart` |

`agents.start` params: `{harness: "claude"|"codex"|"generic", prompt?, cwd?, env?, model?, args?, session?, tags?, yield?: "pause"|"continue"}`.
Filters: `{tags: {k: v | "*"}, harness?, state?, node?, started_by?, controller_app?}` (AND).

Errors: `Error` with `.code` ∈ `unreachable denied timeout not_found invalid busy ui_only no_ui internal`.
Default call timeout 30 s.

## Limits

1. Acts as you, with the `mmux` CLI's authority on your machines; apps' `[talk]` still applies to bus requests.
2. No files, processes, network, timers, `import`.
3. `[js] budget_ms` CPU (default 2000, 10..=600000); over → stopped, context rebuilt, toast.
4. Callbacks and code after `await` run between budget checks; a frame looping 10M times is stopped.
5. Esc (`js-cancel`) cancels; context rebuilt. One run at a time, ≤ 16 queued keys.
6. Snippet text, console text and error messages never logged above trace.

## More examples (docs/js.md)

Cycle through agents that need you, on every machine:

```js
const all = await mmux.machines("*").agents.list({state: "blocked"});
const waiting = all.filter((r) => r.ok).flatMap((r) => r.value.map((a) => ({node: r.node, pane: a.pane})));
if (!waiting.length) return mmux.notify("nobody needs you");
globalThis.cycle = ((globalThis.cycle ?? -1) + 1) % waiting.length;
const w = waiting[globalThis.cycle];
await mmux.commands.run(`focus pane ${w.node}/${w.pane}`);
```

Tag the focused pane's agent session:

```js
const s = mmux.state();
const m = mmux.machine(s.pane.host);
const [a] = (await m.agents.list({})).filter((x) => x.pane === s.pane.id.split("/").pop());
if (!a) return mmux.notify("no agent session in this pane");
const tag = await mmux.prompt("Tag (key=value)");
if (!tag) return;
const [k, v] = tag.split("=");
await m.agents.tag(a.id, {[k]: v ?? "yes"});
```

Ask an app on another machine (beads-fleet on forge):

```js
const r = await mmux.machine("forge").request({app: "beads-fleet", role: "server"}, "beads.list", {}, {timeout: "10s"});
mmux.notify("beads", JSON.stringify(r.stats ?? r));
```

Layout macro (`js-file js/layout.js`):

```js
await mmux.commands.run(["tab new", "split right --host forge", "split down", "focus left"]);
```
