# {{name}}

One role (`{{role}}`) that wraps a command-line tool, made by `mmux apps new {{name}} --template
cli-tool`. The rule: run the tool inside the role, on the machine that has the tool and its
credentials; everything else (the Mac's panel and status item, other machines) asks the role
over the bus. The full reference is `apps/gh-prs` (pull requests from `gh`).

```text
 {{role}} (count = 1, prefer label:{{name}}) ── execFile(bin, ["list", "--json", target]) ── cache
   ▲ {{name}}.summary every 60 s     the Mac's status item
   ▲ {{name}}.list                   the Mac's panel (web/), any role on any machine
```

| file | what |
| --- | --- |
| `app.toml` | the role, `[talk] "mac -> {{role}}"`, `[ui]`, `[config]` (`bin`, `targets`, `cache_s`, `timeout_s`) |
| `service.mjs` | serves `{{name}}.list` / `{{name}}.summary` |
| `lib.mjs` | **edit `toolArgs` and `parse`** for your tool; validation, execFile, typed errors, cache |
| `web/` | the panel stub |
| `test/lib.test.mjs` | `node --test test/*.test.mjs`: a fake tool on PATH, never the real one |

Rules the template keeps (and your edits should too):

1. `execFile(bin, argv)`: an argv array, never a shell string (`exec`, `sh -c`).
2. Validate every value before it reaches argv (`validTarget`): no leading `-`, no shell characters.
3. A timeout (killed with SIGKILL), an output cap, and typed errors whose message says what to do
   and on which machine.
4. A cache per target, shared by every asker, so polling does not hammer the tool's service.
5. Never log the tool's output or tokens; credentials stay on the role's machine (its own login,
   or a fleet secret via `app.secrets.get`).

```sh
mmux fleet label <machine> {{name}}
node --test test/*.test.mjs
mmux apps dev .
```
