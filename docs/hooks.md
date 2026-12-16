# Lifecycle hooks

Run things when mmux starts, when you come back to the Mac, or when a machine connects, and show
the run in a sheet: touch your security key, refresh a Kerberos ticket, unlock a vault.

```text
 Mac (SystemWatch)            core (Rust)                                          you
 ─────────────────            ───────────                                          ───
 launch ───────────────────►  startup ──┐
 system wake <slept s>  ───►            │  Presence: away ≥ idle_after?  one return = one resume
 system lock / unlock <s> ─►  resume ───┤  `when` true?   coalesce if already queued/running
 system active <idle s> ───►  wake ─────┤
                              unlock ───┤         ┌──────────── one sheet at a time ────────────┐
 host state changes ───────►  host-connect / -disconnect ──► queue (config order) ──► $SHELL -lc run │──► sheet: output, ✓ / ✕ Retry
                                        │                     └─ js / js_file (mmux.sh, mmux.ui)    │
 auto-connect ◄── gate ◄────────────────┘  blocks = "connect": held until the hook ends ───────────┘
```

## 1. The security-key example

```toml
# ~/.config/mmux/config.toml
[[hook]]
name = "security-key"
on = ["startup", "resume"]          # at launch, and when you come back after 2 h away
idle_after = "2h"
title = "Touch your security key"
message = "Tap the key when it blinks"
run = "ssh-add -K"                  # $SHELL -lc, cwd $HOME, your env; stdout+stderr shown live
timeout = "90s"
blocks = "connect"                  # remote machines wait for it at launch / after the return
then = ["say key loaded"]           # mmux commands after success
on_fail = ["say no key: ssh will ask"]

[[hook]]                            # only for some machines, right before each connects
name = "prod-ticket"
on = "host-connect"
when = "host =~ /^prod-/"
title = "Refreshing your ticket"
run = "kinit --renewable"
blocks = "connect"
```

1. Launch → the sheet "Touch your security key" opens, `ssh-add -K`'s output streams in.
2. Tap the key → ✓, the sheet closes by itself (0.7 s), `then` runs, held machines connect.
3. Fails (exit ≠ 0) → ✕ "Exited with status 1", the output stays, buttons **Skip** / **Retry**
   (Return = Retry, Esc = Skip). Retry reruns in the same sheet.
4. Skip / Cancel / timeout → `on_fail` runs, held machines connect anyway, and a toast
   "Touch your security key didn't finish: connecting anyway" offers **Retry**.

## 2. Keys (`[[hook]]`)

| key | value | default |
|---|---|---|
| `name` | `[a-z0-9_-]`, unique | slug of `title`, else `<event>-<n>` |
| `on` | `startup` · `resume` · `wake` · `unlock` · `host-connect` · `host-disconnect`, or a list | required |
| `idle_after` | duration (`"30m"`, `"2h"`, seconds): how long away before resume / wake / unlock fire | resume `1h`, wake / unlock `0` |
| `when` | when-expression; fields `event`, `away` (s), `host`, plus the usual (`workspace`, `focus`, …) | always |
| `title`, `message` | sheet / toast text | `Hook <name>` |
| `run` | shell command (`$SHELL -lc`, cwd `$HOME`, your env + `MMUX_HOOK`, `MMUX_HOOK_EVENT`, `MMUX_HOOK_HOST`) | one action needed |
| `js` | JS snippet (§5); `return false` = failure | — |
| `js_file` | JS file under the config dir (relative, no `..`) | — |
| `ui` | `sheet` · `toast` · `none` | `sheet` for `run`, `none` otherwise |
| `dismiss` | `on-success` (✓ then close) · `on-exit` (close on any exit; failure → error toast) · `manual` (a **Done** button) | `on-success` |
| `timeout` | duration, max `1h`; `0` = none. Kills the whole process group | `120s` |
| `blocks` | `"connect"` / `"none"` | `"none"` |
| `then` | list of mmux commands after success | — |
| `on_fail` | list of mmux commands after failure / cancel / timeout | — |

- `run`, `js`, `js_file` are mutually exclusive; a hook with only `then` is allowed.
- Errors (the hook is dropped, others load) carry file:line:col: bad event, bad duration, two
  actions, nothing to do, duplicate name, bad `when`, bad `then` / `on_fail` command, `blocks` on
  host-disconnect, absolute / `..` `js_file`. Unknown keys and `idle_after` on host events warn.

## 3. Events

| event | fires | `away` |
|---|---|---|
| `startup` | once per launch, before auto-connect | 0 |
| `resume` | you come back after ≥ `idle_after` away: idle (no input) then a key / mouse, a wake after a sleep that long, or an unlock after a lock that long. One return fires once (an unlock and the first key press after it are the same return). Wake while locked waits for the unlock. | seconds away |
| `wake` | each wake from sleep (≥ `idle_after`, default any) | seconds asleep |
| `unlock` | each screen unlock (≥ `idle_after`) | seconds locked |
| `host-connect` | a machine goes live; with `blocks = "connect"`: **before** it connects (see §4) | 0 |
| `host-disconnect` | a live machine drops, including the first transition to reconnecting | 0 |

- Order: hooks of one event run in config order; all hooks share **one queue**, so one sheet at
  a time (a "+N more" chip shows the queue).
- A hook already queued / running for the same event (and host) is **coalesced**, not re-run.
- Quit kills every running hook's process group (SIGTERM, then SIGKILL after 2 s).
- The Mac reports `system wake <s>`, `system lock`, `system unlock <s>`, `system active <idle s>`
  (HID idle ≥ 60 s ended); you can send them yourself (`mmux app 'system unlock 7200'`) to try a hook.

## 4. `blocks = "connect"`: what waits, what happens on failure

1. `startup` / `resume` / `wake` / `unlock` hooks with `blocks` hold **automatic** connects (launch
   auto-connect and its retries) of remote machines until they end. A click on a machine connects now.
2. `host-connect` hooks with `blocks` run **before** that machine connects — every connect,
   including manual retries and each redial after a dropped connection. Use a fast credential
   check before starting a sign-in flow. `when` picks the machines.
3. The local machine and fixture hosts are never held.
4. Failure, timeout, Skip or Cancel **release** the gate: machines connect anyway (ssh may then ask
   for the key itself), with a warning toast + **Retry**. A failed sheet waiting on Retry / Skip
   keeps the gate shut — you decide.

The app rejects connector steps with `interactive = true`. Those need the CLI's terminal.
For a command that can complete without terminal input, use a blocking hook with a visible
sheet. For a password or OTP prompt, use the script connector protocol.

**Migrating a 0.4 `interactive = true` step.** The config still loads, but `mmux config check`
and the app's config diagnostics warn at the step (file:line:col), and every host using that
connector shows the problem in its sidebar row (and fails to connect in the app). The warning
prints the hook to write, built from your connector, its `run` and its hosts. For

```toml
[hosts.devbox]
connect = "corp"

[connectors.corp]
before = [{ run = "corp-vpn up", interactive = true }]
```

remove the step from `before` and add

```toml
[[hook]]
name = "corp-before"
on = "host-connect"
blocks = "connect"
when = "host == 'devbox'"           # several hosts: "host in ['devbox', 'prod']"
title = "corp: corp-vpn up"
run = "corp-vpn up"
```

A successful connect gate or host-disconnect hook restarts shared command and script prepares
for its connecting or reconnecting hosts. Each prepare has a two-minute deadline, including time waiting for another host.
Use `then = ["host reconnect --all"]` to retry offline hosts and wake reconnecting hosts
without replacing live connections.

## 5. JS hooks and `mmux.sh` / `mmux.ui`

```toml
[[hook]]
name = "vault"
on = "resume"
title = "Unlocking the vault"
js = '''
const s = mmux.ui.sheet({ message: "Waiting for vault login…" });     // the hook's own sheet
const r = await mmux.sh.run("vault login -method=oidc", {
  timeout: 60_000,
  onOutput: (text) => s.output(text),       // live; also streams into the sheet by itself
});
if (r.code !== 0) { s.update({ message: r.stderr.trim() }); return false; }   // failure → Retry
'''
```

- `await mmux.sh.run(cmd, {onOutput, timeout})` → `{code, stdout, stderr}`: the login shell, cwd
  `$HOME`; Esc / the sheet's Cancel / the run ending kill it; waiting is not CPU (`[js] budget_ms`).
- `mmux.ui.sheet({title, message, buttons})` → `{id, update(opts), output(text), close(), wait()}`;
  `buttons`: `["Yes", {id: "no", label: "No", primary: true}]` (ids: lowercased labels);
  `await s.wait()` → the pressed id (Return = the primary; Esc = `cancel` / `skip` / `done` if
  there is one, else `"close"`). Sheets close when the run ends.
- `mmux.ui.toast(text, {level: "info"|"warn"|"error"})`.
- **Who can use them:** only your own config — hooks, key bindings, `js` / `js-file` in the palette,
  files under the config dir. Apps and plugins can never run `js`, `js-file` or `hooks …` through
  `ui.commands` (refused as `denied`); herdr mods run in their own engine without `mmux.sh`.
  Headless `mmux js` gets `ui_only` for `mmux.sh` and `mmux.ui`.

## 6. Commands and CLI

| | |
|---|---|
| `hooks run <name>` | run now (palette, key, `mmux app`) |
| `mmux hooks [list] [--json]` | every hook: events, action, ui, blocks, last result (config only when the app isn't running) |
| `mmux hooks log [--json]` | recent runs: when, hook, event, host, result, exit code, duration, attempts (app only; exit 4 without it) |
| `mmux hooks run <name> [--no-wait] [--headless]` | in the app (the sheet shows; waits; exits with the hook's code: 124 timeout, 130 cancelled); no app / `--headless`: runs `run` here, output to the terminal |

- **Output is never logged or saved**: it lives in memory for the sheet (last 200 lines,
  `Show` on a toast reopens it) and is gone at quit. The log has times, codes, durations only.
- The app log (`mmux_hooks` target) has `hook ran` with hook, event, result, code, ms; never output.

## 7. The older `[hooks]` lists (still work, unchanged)

```toml
[hooks]                         # mmux commands, no shell, no UI
after-startup = ["workspace 1", "say ready"]
on-focus-changed = ["…"]
on-worktree-created = ["…"]
```

Use `[hooks]` for quick command lists on UI events; `[[hook]]` for shell / JS work, sheets, the
Mac's sleep / lock / idle, machine events and gating connects. Both can be used together.

## 8. Not covered (yet)

- A PIN prompt on a tty (no tty in hooks): use a key with touch only, or `SSH_ASKPASS`.
- The run log is in memory (lost at quit).
