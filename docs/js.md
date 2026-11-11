# JS key bindings

Bind a key to a few lines of JavaScript that drive mmux and your machines (CONTRACTS §19.5).
The snippet runs in one warm [Boa](https://boajs.dev) context in the app (the same engine the
herdr compatibility layer uses) with a global `mmux`: the mmux SDK, as you.

```toml
# config.toml
[js]
budget_ms = 2000            # CPU time one run may use (default 2000; waiting is free)
memory_mb = 256             # heap growth one run may cause (default 256, 16..=16384)

[mode.main.binding]
prefix-g = '''js 'await mmux.commands.run(["split right", "split down"])' '''
prefix-y = "js-file js/layout.js"           # under the config dir (~/.config/mmux/js/layout.js)

[[keys.command]]                            # the command text is the snippet itself
key = "prefix+shift+t"
type = "js"
command = 'const s = mmux.state(); mmux.notify("pane", s.pane ? s.pane.cwd : "none")'
```

```text
 key ─▶ js '<snippet>' ─▶ one warm context (globals survive runs; rebuilt on config reload)
          (async () => { <snippet> })()           await / return work at the top level
            mmux.commands.run(...)  ─▶ the app's commands (palette, keys: same names)
            mmux.machine(n).*       ─▶ machine n's daemon, as you (= the mmux CLI)
          budget: over [js] budget_ms CPU ─▶ stopped, toast · Esc ─▶ cancelled · error ─▶ toast
          heap: over [js] memory_mb ─▶ stopped, toast ("used more than 256 MiB of memory")
```

## Commands

| command | what |
| --- | --- |
| `js '<snippet>'` | run a snippet; quote it as one word (`'…'` keeps `"` and `;` inside) |
| `js-file <path>` | run a file under the config dir; absolute paths, `..` and symlinks out are refused |
| `js-cancel` | stop the running snippet; **Esc** runs it while one runs (`js.running` in `when`) |
| `mmux js '<snippet>'` · `mmux js -f <file>` | the same runtime headless (Linux too), `[--budget-ms N] [--json]` |

One snippet runs at a time; keys pressed meanwhile queue (up to 16).

## API (`mmux`)

| call | returns | notes |
| --- | --- | --- |
| `mmux.commands.run(cmd \| [cmds])` | `Promise<{ok, results: [{command, ok, error?}]}>` | runs in order, stops at the first failure |
| `mmux.commands.list(source?)` | `[{name, source, usage, args, …}]` | the registry (`mmux commands --json`); `source`: `builtin`, `user`, `app:<name>`, `plugin:<id>` |
| `mmux.machine(node?)` | machine API | `node` = a config.toml host name; none = this machine |
| `mmux.machines(sel)` | machine API, fan-out | `"*"` (every host), `"name"`, `[names]`, `{nodes: [...]}`; `.nodes` lists them; every call returns `[{node, ok, value} \| {node, ok: false, error: {code, message}}]`, unreachable machines included |
| `mmux.notify(title, body?)` | — | a toast (headless: stderr) |
| `mmux.state()` | `{focus, mode, workspace, tab, pane, hosts}` | read-only snapshot (app only) |
| `mmux.prompt(title, placeholder?)` | `Promise<string \| null>` | palette text input; Esc → `null` (app only) |
| `mmux.sleep(ms \| "2s")` | `Promise` | waiting is not CPU |
| `mmux.sh.run(cmd, {onOutput, timeout})` | `Promise<{code, stdout, stderr}>` | `$SHELL -lc`, cwd `$HOME`; `onOutput(text)` streams; Esc / the run ending kill its process group; waiting is not CPU (app only: §Limits 2) |
| `mmux.ui.sheet({title, message, buttons})` | `{id, update(opts), output(text), close(), wait()}` | the hook sheet ([hooks.md](hooks.md) §5); closed when the run ends (app only) |
| `mmux.ui.toast(text, {level})` | — | `info` \| `warn` \| `error` (app only) |
| `mmux.context` | `{host, pane, worktree, cwd}` | the focused pane when the key was pressed (+ `args` for registered commands) |
| `console.log/info/warn/error/debug` | — | debug log (length only; the text at trace); headless: stderr |

Machine API (the same on every machine, §18):

| call | daemon method |
| --- | --- |
| `.call(method, params, {timeout})` | any control-socket method (`agents.sessions.list`, `pane.spawn`, …) |
| `.request(to, topic, data, {timeout})` → reply | `bus.publish` request; `to` = `"mac"`, `"<node>"`, `{node}`, `{app, role}` |
| `.signal(to, topic, data, {durable, ttl})` → `{id, queued}` | `bus.publish` signal (`to` null = broadcast) |
| `.agents.list(filter)` / `.get(id)` / `.start(params)` | `agents.sessions.list` / `.get` / `agents.start` (§17) |
| `.agents.send(id, text)` / `.tag(id, set, remove)` / `.approve(id, p)` / `.deny(id, p)` / `.interrupt(id)` / `.stop(id)` / `.release(id)` | the §17.5 verbs (you write bare tag keys) |
| `.panes.list()` / `.spawn(params)` / `.write(pane, text)` / `.kill(pane)` | `session.list` / `pane.spawn` / `pane.write` / `pane.kill` |
| `.apps.status(app?)` / `.logs(app, role)` / `.restart(app, role?)` | `app.status` / `app.logs` / `app.restart` |

Errors are `Error`s with `.code`: `unreachable`, `denied`, `timeout`, `not_found`, `invalid`,
`busy`, `ui_only` (`state`/`prompt`/`sh`/`ui` headless), `no_ui` (`commands.run` headless with no app
running), `internal`. Calls time out after 30 s unless `{timeout}` says otherwise.

## Limits and sandbox

1. **Who**: a snippet acts as you, with the authority the `mmux` CLI has on your own machines.
   Bus requests to apps still follow their talk rules.
2. **Nothing else**: no files, network, timers or `import`: only `mmux`. Processes only through
   `mmux.sh.run`, and only in the app for your own config (key bindings, `js` / `js-file`,
   `[[hook]]`s). Apps and plugins can't run `js`, `js-file` or `hooks` (`ui.commands` refuses
   them), herdr mods have their own engine without `mmux.sh`, headless `mmux js` gets `ui_only`.
3. **CPU budget** (`[js] budget_ms`): time spent running JS, not waiting. Over it, the run stops
   ("over the … CPU budget" toast) and the context is rebuilt (globals reset). It is checked everywhere JS
   runs: the top level, callbacks of builtins (`map`, `sort`, getters, `replace(re, fn)` …), promise jobs
   after an `await`. `try` / `catch` / `finally` cannot catch the stop. A frame that loops 10 million times is
   also stopped (backstop).
4. **Memory** (`[js] memory_mb`): heap growth of one run. Over it (after a forced garbage collection), the
   run stops ("used more than … MiB of memory" toast) and the context is rebuilt. A collection that brings
   the run back under it (to L) puts the next one off until the heap reaches max(cap, 1.5 L): live data near
   the cap does not cost a full collection per step, and garbage may overshoot the cap by up to half of it
   in between. Native recursion that
   would overflow the stack (`flat(Infinity)` of a deep value, long Proxy / prototype chains) throws
   `RangeError: Maximum call stack size exceeded`.
5. **Esc** cancels at once, inside callbacks too; the context is rebuilt.
6. Logs never contain snippet text, `console.log` text or error messages above `trace`.

## Examples

**1. Pick an open pull request (gh-prs app) and open it**

```js
const r = await mmux.machine().request({app: "gh-prs", role: "prs"}, "prs.list", {state: "open"});
const rows = r.rows.filter((p) => p.url).slice(0, 9);
const pick = await mmux.prompt("Open PR (1-" + rows.length + ")", rows.map((p, i) => `${i + 1} #${p.number} ${p.title}`).join(" · "));
const p = rows[Number(pick) - 1];
if (p) await mmux.commands.run(`open-url ${p.url}`);
```

**2. Split and start a Claude session tagged with the branch**

```js
const s = mmux.state();
if (!s.pane) return mmux.notify("no focused pane");
await mmux.commands.run("split right");
const a = await mmux.machine(s.pane.host).agents.start({harness: "claude", cwd: s.pane.cwd, tags: {branch: s.pane.branch || "none"}});
mmux.notify("started", `${a.id} on ${s.pane.host}`);
```

**3. Cycle through agent sessions that need you, on every machine**

```js
const all = await mmux.machines("*").agents.list({state: "blocked"});
const waiting = all.filter((r) => r.ok).flatMap((r) => r.value.map((a) => ({node: r.node, pane: a.pane})));
if (!waiting.length) return mmux.notify("nobody needs you");
globalThis.cycle = ((globalThis.cycle ?? -1) + 1) % waiting.length;   // warm context: survives runs
const w = waiting[globalThis.cycle];
await mmux.commands.run(`focus pane ${w.node}/${w.pane}`);
```

**4. Tag the focused pane's agent session**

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

**5. What is ready on forge (beads-fleet, which imports `bd ready`)**

```js
const r = await mmux.machine("forge").request({app: "beads-fleet", role: "server"}, "beads.list", {}, {timeout: "10s"});
mmux.notify("beads", JSON.stringify(r.stats ?? r));
```

**6. Layout macro** (`js-file js/layout.js`)

```js
await mmux.commands.run(["tab new", "split right --host forge", "split down", "focus left"]);
```

Headless, the same snippets run with `mmux js` (`state`/`prompt` fail with `ui_only`):

```sh
mmux js 'return (await mmux.machines("*").agents.list({state: "blocked"})).map(r => [r.node, r.ok ? r.value.length : r.error.code])'
```
