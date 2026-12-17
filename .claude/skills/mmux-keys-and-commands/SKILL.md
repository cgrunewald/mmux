---
name: mmux-keys-and-commands
description: Bind keys and script mmux. Covers the command registry (`mmux commands`, `mmux keys`, `mmux app <command>`), config.toml key bindings (prefix, which-key, herdr-style action names, `[mode.*.binding]`, `[[keys.command]]`, `[[keys.when]]` with when-expressions, passthrough, unbinding, `[hooks]`, lifecycle `[[hook]]` with sheets / `mmux hooks`), the palette, JS bindings (`js '<snippet>'`, `js-file`, `type = "js"`), headless `mmux js`, the `mmux` JS API (commands, machines, agents, panes, apps, prompt, notify), its CPU budget and Esc cancel, and app/plugin commands (`gh-prs.refresh`). Use when someone says "bind a key to…", "change the prefix", "make ⌃S x do Y", "a macro that splits and starts…", "run JS in mmux", "what commands exist", "add a palette command", "run ssh-add when I come back", "touch my security key at startup", or "keys don't reach tmux/vim".
---

# mmux keys, commands and JS

Everything the user can do is a **command** (same language in keys, palette, `mmux app …`, `mmux ctl run`, apps, JS).

```text
 key ─► keymap (config.toml + defaults) ─► command string(s) ─► builtin | <app>.<cmd> | <plugin>.<cmd> | js '…'
                                                    ▲ palette ⌘K   ▲ mmux app <cmd>   ▲ mmux.commands.run (JS)   ▲ apps (ui.commands)
```

Config: `$MMUX_CONFIG`, else `~/.config/mmux/config.toml`; reload `mmux app reload-config` or `⌃S ⇧R`.
JS API reference: [references/js-api.md](references/js-api.md).

## A. Discover

1. Every command + its bindings (defaults + your config, works offline): `mmux keys` (also shows herdr action names: `actions: close_pane, …`).
2. The registry with typed args: `mmux commands [--json] [--source builtin|app:<name>|plugin:<id>|user|all]` (app/plugin commands only while the app runs).
3. Run one in the running app: `mmux app split right --host forge` · chain with `';'`: `mmux app tab new ';' split right`.

## B. Bind keys (config.toml)

```toml
[keys]
prefix = "ctrl+s"              # default; ⌃S then a key
prefix_timeout_ms = 1500
which_key_delay_ms = 400       # hint popup after the prefix
# herdr-form action names (see `mmux keys` "actions:"); a list replaces the defaults; "none" unbinds
close_pane     = ["prefix+x"]  # drops the default cmd+w
toggle_sidebar = "none"

[mode.main.binding]            # aerospace-form keys: "-" joins modifiers
prefix-shift-f = ["split right --host forge", "focus left"]   # list = run in order
prefix-shift-p = "gh-prs.refresh"                             # an app command

[[keys.command]]               # one binding with a description (shown in which-key/palette)
key = "prefix+shift+n"
command = "notify hello"
description = "Say hello"
# type = "shell" → `exec-and-forget <cmd>` (runs on the Mac, no pane); type = "js" → see D
# when = "pane.host == 'forge'"   mode = "main"
```

- Session keys (defaults, GH #29): `⌃S 1…9` = `session select <n>` (the workspace's Nth sidebar row; numbers show on the rows while `⌃S` is pending), `⌘P` / `⌃S s` = `session switch` (palette over every session and app panel, most recent first), ``⌃S ` `` = `session back-and-forth`, `⌃S q` = `focus pane hints` (then a number). Action names: `select_session` (range), `switch_session`, `last_session`, `focus_pane_hints`. `⌘K` also finds sessions and panels by name.
- Key spelling: `ctrl alt shift cmd` + key names (`h`, `1..9` range, `semicolon`, `comma`, `period`, `backtick`, `minus`, `equal`, `backslash`, `bracketleft`, `tab`, `enter`, `esc`, `left`…). Sequences: `"prefix+w n"`.
- `[keys] key_notation = "both"|"herdr"|"aerospace"`, `layout = "qwerty"|"keycode"|"char"`.
- To run a program in a pane use `split right --cmd htop` (not `type = "shell"`).

## C. Context, modes, passthrough, hooks

```toml
[[keys.when]]                  # keys only in some context
label = "on-forge"
when = "pane.host == 'forge'"
binding = { "prefix+shift+b" = "split down --cmd btop" }

[[keys.when]]                  # let a TUI have the keys (⌘ chords still reach mmux)
label = "lazygit"
when = "pane.program == 'lazygit'"
passthrough = "all-but-cmd"    # or "all", or a list of keys

[mode.git]                     # a custom key mode; enter it with `mode git`
fallthrough = true             # unbound keys fall through to main (default false; repeat defaults true)
[mode.git.binding]
s = "git stage hunk"
esc = "mode main"

[hooks]                        # after-startup | on-focus-changed | on-worktree-created
after-startup = ["workspace 1", "say ready"]
```

- `[hooks]` = mmux command lists only. Shell / JS work, sheets, sleep / lock / idle, machine events: `[[hook]]` (§G).

- when-expressions: `== != =~ !~ in < <= > >= && || !`, strings `'x'`, regex `/x/i`, lists `['a','b']`. Fields: `focus`, `pane.kind|program|title|host|worktree|alt_screen|cwd|branch`, `mode`, `workspace`, `js.running`.
- Built-in rule `nested-mux`: in `herdr|tmux|zellij|screen` panes every non-⌘ key passes through.
- Palette/picker/sheet/Apps-tab keys are modes too: `[mode.palette.binding]`, `[mode.picker.binding]`, `[mode.sheet.binding]`, `[mode.consent.binding]`, `[mode.apps.binding]`, and the sidebar's Agents list `[mode.agents.binding]` (after `focus panel agents`; defaults `j`/`down` = `agents select +1`, `k`/`up` = `agents select -1`, `enter` = `agents enter`, `esc` = `focus panel pane`; unbound plain keys are swallowed, chords go on). `when` sees `focus == 'agents'` there.
- `sidebar footer agents|hosts|toggle`: the sidebar footer's tab (persisted).

## D. JS bindings

```toml
[js]
budget_ms = 2000               # CPU per run (10..=600000); waiting on machines/prompt is free

[mode.main.binding]
prefix-g = '''js 'await mmux.commands.run(["split right", "split down"])' '''
prefix-y = "js-file js/layout.js"        # ~/.config/mmux/js/layout.js (no abs paths, no "..", no symlinks out)

[[keys.command]]                          # the command text IS the snippet
key = "prefix+shift+t"
type = "js"
command = 'const s = mmux.state(); mmux.notify("pane", s.pane ? s.pane.cwd : "none")'
```

- Snippet runs as `(async () => { <snippet> })()`: top-level `await` and `return` work.
- One warm context: `globalThis.x` survives runs; rebuilt on config reload, over-budget, Esc.
- One run at a time; ≤ 16 keypresses queue. **Esc** = `js-cancel` while `js.running`.
- Limits (bad snippets fail alone with a toast, [docs/fuzzing.md](../../../docs/fuzzing.md)): source nested deeper than ~128 brackets is refused; return values / API arguments deeper than 128 levels or over 1M values error; `sort` is a JS merge sort (any comparator is fine); one loop may run 10M iterations. The CPU budget is checked between VM steps, so a single huge builtin (`new Array(1e9).fill(0)`) and memory are not bounded: don't.
- Sandbox: no files, network, timers, `import`; only `mmux`. Processes only via `mmux.sh.run` (your config in the app only: never apps / plugins / herdr mods / headless `mmux js`). Acts as you (= the `mmux` CLI's authority); bus requests to apps still obey their `[talk]`.

Macro: split, then start Claude in the new pane's cwd tagged with the branch:

```js
const s = mmux.state();
if (!s.pane) return mmux.notify("no focused pane");
await mmux.commands.run("split right");
const a = await mmux.machine(s.pane.host).agents.start({harness: "claude", cwd: s.pane.cwd, tags: {branch: s.pane.branch || "none"}});
mmux.notify("started", `${a.id} on ${s.pane.host}`);
```

Pick an open PR from the gh-prs app and open it:

```js
const r = await mmux.machine().request({app: "gh-prs", role: "prs"}, "prs.list", {state: "open"});
const rows = r.rows.filter((p) => p.url).slice(0, 9);
const pick = await mmux.prompt("Open PR (1-" + rows.length + ")", rows.map((p, i) => `${i + 1} #${p.number} ${p.title}`).join(" · "));
const p = rows[Number(pick) - 1];
if (p) await mmux.commands.run(`open-url ${p.url}`);
```

## E. Headless JS (`mmux js`)

```sh
mmux js 'return 1+1'                                   # → 2
mmux js --json 'return {a: 1}'                         # → {"a":1}
mmux js 'return (await mmux.machines("*").agents.list({state: "blocked"})).map(r => [r.node, r.ok ? r.value.length : r.error.code])'
mmux js -f ./snippet.js [--budget-ms 5000]
```

Headless: `mmux.state()`/`mmux.prompt()` throw `ui_only`; `mmux.commands.run` throws `no_ui` unless the app runs; works on Linux.

## F. App and plugin commands

- Apps: `[[commands]] name/title/role/topic` in app.toml → `<app>.<name>` (e.g. `gh-prs.refresh`); plugins: `[[contributes.commands]]` → `<plugin>.<id>`. See the `mmux-apps` skill.
- Bind like any command; arguments follow the name: `gh-prs.refresh a b`.
- Unknown names toast an error. `source = user` exists in the registry but nothing registers user commands yet: use `[[keys.command]]` (+ `description`) for your own.

## G. Lifecycle hooks (`[[hook]]`, docs/hooks.md)

```toml
[[hook]]
name = "security-key"
on = ["startup", "resume"]     # + wake | unlock | host-connect | host-disconnect
idle_after = "2h"              # resume: away at least this long (idle, sleep or lock; one return fires once)
title = "Touch your security key"
message = "Tap the key when it blinks"
run = "ssh-add -K"             # $SHELL -lc, cwd $HOME; live output in a sheet (or js = '…' / js_file = "x.js")
timeout = "90s"                # kills the process group; 0 = none (default 120s)
blocks = "connect"             # remote auto-connects wait; failure → connect anyway + Retry toast
then = ["say key loaded"]      # on_fail = [...]; ui = sheet|toast|none; dismiss = on-success|on-exit|manual
# when = "host =~ /^prod-/"    # host-connect + blocks: runs before each matching machine connects
```

- Sheet: ✓ auto-closes; ✕ → Skip / **Retry** (Return = Retry, Esc = Skip / Cancel). One sheet at a time, config order, a running hook is coalesced.
- JS: `await mmux.sh.run(cmd, {onOutput, timeout})` → `{code, stdout, stderr}`; `mmux.ui.sheet({title, message, buttons})` → `{update, output, close, wait}`; `mmux.ui.toast(text, {level})`. `return false` fails the hook.
- Commands: `hooks run <name>`; CLI `mmux hooks [list|log|run <name>]` (`--json`, `--headless`). Output is never logged.
- Try one: `mmux app 'system unlock 7200'` (= back after 2 h locked) or `mmux hooks run security-key`.

## Verify

1. `mmux keys | grep -A3 '^js '` (or your command) shows `ctrl+s g → js '…'` under the right command.
2. `mmux js '<snippet without state/prompt>'` runs headless, exit 0.
3. In the app: `mmux app reload-config`; a config error toasts `<message> — config.toml:<line>. Kept the last good config.`
4. Press the key; which-key (after the prefix, `which_key_delay_ms`) lists it.

## Common errors

| Symptom | Fix |
| --- | --- |
| `type \`x\`: use shell\|mmux\|js` | fix `[[keys.command]] type` |
| `[[keys.command]] needs \`key\`` / `needs \`command\`` | add the missing field |
| `unknown key \`…\` in [[keys.when]]` | allowed: `when`, `label`, `mode`, `passthrough`, `binding` |
| `js.budget_ms must be 10..=600000` | adjust `[js] budget_ms` |
| toast `stopped: over the N ms CPU budget ([js] budget_ms)` | heavy loop: raise budget or move work to an app; context resets |
| JS `Error` with `.code` `unreachable`/`denied`/`timeout`/`not_found`/`busy` | machine offline / talk rule or grant / slow handler / no such app/session / rate |
| `ui_only` / `no_ui` | the call needs the app (state, prompt, commands.run) |
| `mmux: no running mmux app at … (is the app open? set $MMUX_CTL)` | `mmux app …` needs the app; outside mmux panes it uses `~/Library/Application Support/mmux/ctl.sock` |
| `mmux: unknown command \`…\`` from `mmux app` | pass words separately (`mmux app herdr layout x`), not one quoted string |
| key does nothing inside tmux/vim/herdr | nested-mux passthrough: use a ⌘ chord or a `[[keys.when]]` binding |
| `unknown hook event` / `hook: run, js and js_file are mutually exclusive` / `duplicate hook name` | fix the `[[hook]]` at the reported line (that hook is skipped, others load) |
| hook sheet never shows on resume | `idle_after` not reached (default 1h); `mmux hooks log`; `ui = "none"` hides it |
| `mmux.sh` missing / `hooks` refused in an app | by design: only your config runs shell (apps, plugins, herdr mods never) |
| `js-file` refused | path must be under the config dir, relative, no symlink escape |
