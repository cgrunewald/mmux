# mmux agents: user guide

mmux tracks every coding agent (Claude Code, Codex, Gemini CLI, aider, …) in
every pane on every connected machine and tells you which ones need you.
Design and bead board: `docs/agents.html`; seams: `harness/agents/CONTRACTS.md`.

## 1. The picture

```text
 atlas: mmuxd ── pty, process table, screen ─► engine ─► agent.state ─┐  (control connection)
 forge: mmuxd ── …                                                     ├─► app: AgentsModel
 mac:   mmuxd ── …                                                     ┘     │
                                                                             ├─ sidebar / pane chips / status item
        each daemon decides its own panes' states;                           ├─ Agents tab, notifications, dock badge
        the Mac only adds "seen" and alerts                                  └─ `mmux agents ls`, herdr's agent API
```

States: **working** · **needs you** (`blocked`) · **done** · **idle**.

## 2. What is detected, and how sure

| Source | How | Confidence | Gives |
| --- | --- | --- | --- |
| `osc` | the agent (or its hook) prints `ESC ] 7501 ; state=<s>:app=<app> BEL` | exact | state; wins over everything |
| `hook` | Claude Code / Codex hooks run `mmux agents report` (§4) | exact | state + detail (`permission: Bash`) |
| `screen` | output activity, then the last 8 screen lines after a quiet spell | a guess (drawn dimmer, `~`) | state |
| `process` | the pane's foreground program matches the table (also through ssh / tmux / screen, §2.1) | sure it's there | presence only (idle) |

Rules:

1. **Precedence**: `osc` > `hook` > `screen`. Once a tier has spoken for an
   agent, a lower one never overrides it (until the program is restarted).
2. **Screen heuristic**: ≥ 16 bytes of output in 2 s = working; quiet for
   `quiet_ms` (4 s) → the screen tail decides: a blocked pattern → needs you,
   an idle pattern after ≥ `min_work_ms` of work → done. No pattern: needs you
   → idle (the prompt went, `quiet_ms` after the last keys), working → idle (at once after a short draw of
   < `min_work_ms`, such as a launch; after 3 × `quiet_ms` of quiet after real
   work; never done). A trickle of output (< 256 B/s: Claude Code blinks the `●`
   of a tool waiting for permission) with a blocked pattern on screen is needs
   you, and so is any output under that prompt until a key is typed. Typing echo (output within 300 ms of input) is ignored.
3. **Typing** in a `done` pane turns it idle. **Esc or Ctrl-C** alone in a
   working / needs-you pane, then a quiet screen with no blocked pattern, turns
   it idle whatever the tier (agents report nothing when interrupted: Claude
   Code runs no `Stop` hook then); a report after the key wins.
4. **Gone**: the program left the pane for `gone_ms`, the pane closed, or a
   hook reported the session ended.

Built-in programs: aider, amp, antigravity (`agy`), claude, codex, copilot,
crush, cursor-agent, dsh-tui, gemini, goose, grok, hermes, kimi, kiro
(`kiro-cli`), omp, opencode, pi, pig, qoder (`qodercli`). Interpreter scripts
count by script name (`node …/claude` is `claude`), a trailing `.exe` is
dropped (npm's `claude-code/bin/claude.exe`), and a launcher in front
(`npx …` / `npm exec`, a Python or Node wrapper, `sh -c 'claude; exec $SHELL'`)
counts by the first matching program it started in its process group. Built-in screen patterns
are generic only, all ignoring case: `(y/n)`, `[Y/n]`, `Do you want to`, `Press Enter`, and `Allow `
at the start of a line (so prose that says "allow" isn't a prompt; a dialog frame such as Gemini
CLI's `│ Allow execution of [Shell]? │` doesn't count as the line's start or end).

### 2.1 Agents behind ssh, mosh, et, tmux and screen

The pane's program is then `ssh` or a tmux client, and the agent runs on another
machine or under the tmux server. Each path:

```text
 pane ── ssh box ──────────────► box: claude ── hook ── printf OSC 7501 ─┐
   │  (or mosh, et; tmux on box)                                          │ (through ssh's pty)
   ◄──────────────────────────────────────────────────────────────────────┘ mmuxd reads it: exact state
 pane ── ssh box claude …   → "claude on box": presence from the command line, state from the screen
 pane ── tmux client ── server: list-clients ─► active pane ─► claude   (presence; screen; OSC)
 pane ── screen ── SCREEN (its child) ─► windows ─► claude              (presence; screen)
```

1. **OSC through the terminal** (exact). OSC 7501 is read on every pane whatever
   its foreground program and keeps its precedence (`osc` wins). Bytes a remote
   agent's hook prints reach this pane's pty through ssh / mosh / et, so install
   the hooks *on the remote* (§4: `--ssh HOST`, or `--tty` there). The row says
   `ssh box` (detail) and carries `via: "box"`; it goes when the agent's
   SessionEnd hook says so (`ended=1`) or when ssh leaves the pane's front.
   - Inside tmux (`$TMUX` set) the hook wraps the sequence in tmux's DCS
     passthrough; tmux forwards it only with **`set -g allow-passthrough on`**
     in that tmux's config (tmux ≥ 3.3; off by default, the sequence is dropped).
   - Inside GNU screen (`$STY`) the hook wraps it in screen's DCS (no setting).
2. **The command line** (presence). `ssh [opts] host CMD…`, `mosh host -- CMD…`
   (also its `mosh-client`), `et -c CMD host`: when CMD starts a table program
   (`claude`, `cd x && exec codex resume`, `bash -lc 'claude'`), the pane shows
   it as `process`, idle, labelled `ssh box` (`via: "box"`, no local cwd).
   An interactive `ssh box` names nothing: only OSC finds the agent there.
3. **tmux in a pane** (presence). The pane's program is a tmux client: mmuxd asks
   that client's server (same user; the client's `-S` / `-L` socket or the
   default one in its `TMUX_TMPDIR`, with the client's own tmux binary, ≤ 500 ms)
   which pane the client shows, and scans that pane's process. Another window or
   a detached session is not seen; switching windows moves the row.
4. **GNU screen in a pane** (presence): the screen client that started the
   session has the `SCREEN` process as its child (setuid root on macOS, like
   the `login` each window runs under, so it is walked by pid, not by name);
   every window's processes are scanned and the first agent found wins.
5. **Screen heuristic on the outer pane**: once 2–4 found the agent, the pane is
   watched like any agent pane (what the outer terminal shows is the remote UI),
   so working / needs you come from §2 rule 2 unless OSC speaks.
6. **Seen twice** (the ssh target is itself a connected machine whose daemon
   lists the same app): the remote daemon's row is the one shown, counted and
   alerted; the ssh pane's row (`via` = that machine's name, case and domain
   ignored) is hidden until the remote one goes. Hooks avoid it at the source:
   `mmux agents report` talks to the remote's mmuxd when it runs in an mmux pane
   there and writes OSC only when it can't.

`pi`, `omp` and `crush` are also common names for personal scripts, so their built-in rules have
`screen = false`: a program by that name shows as present (idle), but only OSC 7501 or hooks set its
state; its output never makes it working or needs-you.

## 3. Config

`~/.config/mmux/config.toml` on the Mac (pushed to every daemon on connect);
`daemon.toml [agents]` on a host overrides it key by key (the host owner has
the last word).

```toml
[agents]
enabled = true
heuristics = true                 # false: only process / OSC / hooks

[agents.alerts]
enabled = true
on = ["blocked", "done"]          # done alerts only after working
sound = "blocked"                 # none | blocked | all
dock_badge = "needs"              # needs | needs+done | off
per_pane_ms = 1000                # back in the state it alerted for within this long of leaving it: flapping, no new alert
burst = 3                         # per minute; the rest become one summary
when_focused = false              # alert even for the focused pane of the active app
heuristic_confirm_ms = 5000       # screen-sourced states alert only once held this long

[agents.timing]                   # appear_ms gone_ms scan_ms active_window_ms quiet_ms min_work_ms coalesce_ms
quiet_ms = 4000

[agents.programs.claude]          # override or extend the table, field by field
blocked = ["Do you want to proceed?"]
[agents.programs.my-agent]
match = ["my-agent"]              # program names; `argv = ["-m my_agent"]` = substrings of the command line
label = "My Agent"
[agents.programs.goose]
enabled = false                   # remove a built-in
[agents.programs.pi]
screen = true                     # it really is the Pi agent: screen heuristic back on
[agents.programs.my-script]
match = ["my-script"]
screen = false                    # presence only; states only from OSC / hooks
```

Patterns are literal, case-sensitive substrings of the last 8 non-blank
screen lines; a leading `(?i)` ignores (ASCII) case, then a leading `^` /
trailing `$` anchors to a line's start / end (`"(?i)^allow "`). `screen`
unset inherits from the layer below (built-in: on, except `pi`, `omp`,
`crush`); any layer can set it either way.
Limits: 64 programs, 16 patterns per list, 128 B per pattern. Mistakes show as
config diagnostics with line and column, like the rest of config.toml.

## 4. Hooks (exact states for Claude Code and Codex)

Run on the machine where the agent runs (inside or outside mmux):

```sh
mmux agents hooks install claude     # $CLAUDE_CONFIG_DIR/settings.json, else ~/.claude/settings.json
mmux agents hooks install codex      # $CODEX_HOME/config.toml, else ~/.codex/config.toml
mmux agents hooks status  [claude|codex]
mmux agents hooks uninstall [claude|codex]
#   --dry-run on install/uninstall prints the diff and writes nothing
mmux agents hooks install claude --tty          # no mmux needed when the hook runs (§2.1)
mmux agents hooks install claude --ssh box      # --tty hooks on box, over plain ssh
#   --ssh: diff first; asks when stdin is a terminal (--yes: don't); works with status / uninstall
```

1. Only the `hooks` entries (and Codex `notify`) are touched; everything else in
   the file stays byte for byte. A backup is kept as `<file>.mmux-bak`;
   uninstall restores it when nothing else changed. A symlinked file (a
   dotfiles repo) is edited where the link points; the link stays.
2. The command is the absolute path of the `mmux` that installed it. It prints
   nothing on stdout and always exits 0, so it never slows or breaks the agent.
   In an mmux pane of the same machine it tells that mmuxd (`agent.report`,
   with detail). Otherwise (`$MMUX_PANE` unset, e.g. at the other end of ssh,
   or no daemon answered) it writes OSC 7501 to the agent's terminal: `/dev/tty`,
   else the tty of its nearest ancestor that has one (Claude Code runs hooks in
   their own session without a controlling terminal; Claude Code itself has
   one). tmux / screen wrapping as §2.1. `MMUX_AGENTS_TTY=0` turns that off.
3. **`--tty`**: dependency-free hooks, one per event, each a POSIX `sh` line
   (`printf '\033]7501;state=working:app=claude\007' >` the terminal as above,
   found with `ps`; tmux / screen DCS by `$TMUX` / `$STY`), ending in
   `#mmux-agents`. A remote box needs no mmux binary. No detail text (the
   command can't read the hook JSON): Claude Code's Notification gets two groups
   by `notification_type` matcher (`permission_prompt|elicitation_dialog|
   elicitation_url_dialog` → needs you, `idle_prompt` → idle); Codex `notify`
   becomes `sh -c '…'`. Installing one kind replaces the other.
   (Claude Code's own `terminalSequence` hook output can't carry it: it allows
   only OSC 0/1/2/9/99/777.)
4. **`--ssh HOST`**: `ssh HOST sh -s` reads the remote's `$CLAUDE_CONFIG_DIR` /
   `$CODEX_HOME` (else `~/.claude`, `~/.codex`) and files, the merge runs here
   with the rules of item 1, the diff is printed, then one more ssh writes them
   (backup once, through symlinks, temp file + rename). Only `ssh` and a POSIX
   `sh` on the remote. `MMUX_HOOKS_SSH` names another ssh program.
5. Claude Code: SessionStart → idle; UserPromptSubmit / tool use → working;
   PermissionRequest and permission/elicitation notifications → needs you;
   Stop → done; SessionEnd → gone.
6. Codex: `notify` (turn complete → done) plus its lifecycle hooks. Codex runs
   hooks only after you review and trust them: open Codex and run `/hooks`
   once after installing (the installer says so); until then only `notify`
   reports. Codex (0.174) also prints OSC 7501 itself (idle, working, blocked
   for approvals and its hook-trust dialog, done), which outranks its hooks.
   Codex runs hooks and `notify` from a shared app-server daemon that the first
   Codex started, so their `$MMUX_PANE` names that first pane; mmuxd sends such
   a report (from a process that doesn't descend from the named pane's program,
   for a pane that doesn't run Codex) to the one pane that runs Codex. If
   `notify` is already set to another program, mmux changes nothing and exits 3
   with the line to chain (`mmux agents report --from codex "$JSON"`).

## 5. In the app

1. **Sidebar**: a badge per session (`◆1 ●2 ✓1`); **pane headers**: a chip
   (`claude · needs you · 1m`, dimmer with `~` when it's a screen guess);
   **status bar**: `◆ 1 needs you · ● 2 working` (click = Agents tab).
2. **Agents tab** (`agents open`): every agent on every machine, needs-you
   first; filters all / needs / working / done / idle. ↑/↓ and Enter (or a
   click) focus the pane. `agents open` puts the keyboard there.
3. **Notifications**: `<label> needs you` / `<label> finished`, body
   `<session> · <machine> · <detail>`; click focuses the pane. None for the
   focused pane while mmux is the active app; screen guesses wait
   `heuristic_confirm_ms`. **Dock badge** = agents that need you.
   - mmux asks for permission once, at its first launch (a banner:
     Options › Allow). An alert that fires before you answer waits for it.
   - Notifications off (Don't Allow, or later in System Settings ›
     Notifications › mmux): the first alert that can't show puts a toast in
     the app saying so; the Dock badge is still drawn (macOS hides an app's own
     badge while it may not notify). `dock_badge = "off"` turns that off too.
   - Turning them on in System Settings works without restarting mmux.
   - `mmux ctl state --path native`: the permission mmux sees and the Dock
     badge it set.
4. Commands: `agents open`, `agents next` (next needs-you, then done),
   `agents alerts on|off|toggle`. `focus agent next` uses the same rows.
5. herdr layouts read the same rows (one model for both).

## 6. CLI

```sh
mmux agents ls [--json] [--host H]… [--direct]   # blocked first; the app's view when it runs, --direct asks each host
mmux agents json                                 # = ls --json
mmux agents watch [--json] [--host H]…           # one line per change, every machine, reconnects
mmux agents report --from claude|codex [--state S] [--ended] [--event E] [--detail D] [JSON]
```

`report` is what hooks call: it reads `$MMUX_PANE` / `$MMUXD_SOCKET`, takes
the hook JSON from stdin (Codex `notify`: the last argument) and never fails;
without a pane or a daemon it writes OSC 7501 to the terminal (§4 item 2).
Rows of agents behind ssh carry `"via": "<host>"` in `--json`; `ls --direct`
drops a `via` row when that machine lists the same app itself (§2.1 item 6).

## 7. Bus and relay

1. Every change is also a bus signal `agent.state` (data = the agent + `prev`
   + `gone`) on its own node: hooks and plugins there get it with no rule. At
   most 10 per second per node; working/idle flips coalesce, needs-you / done /
   gone never wait.
2. With a relay running, a **built-in rule** `* -> mac topic:agent.*,
   topic:notify.agent` copies them to the Mac's bus. Opt out in relay.toml:
   `builtin = { agents = false }` (docs/relay.md §2.5). The app does not need
   the rule: agent state reaches it on the control connection.
3. Example hook `plugins/examples/agent-notify`: sends `notify.agent` to the
   Mac when an agent on that node needs you. Push it to the **remote** nodes
   (`mmux push plugins/examples/agent-notify --hosts atlas,forge`): on the Mac's
   own node it also receives the other nodes' `agent.state` copies and would
   signal each one a second time.

## 8. Old daemons

| Daemon has | Agents tab shows |
| --- | --- |
| `agents` | everything above |
| labels only (older mmuxd) | OSC 7501 states + program-name matches (idle), banner `atlas: limited detection · update mmuxd` |
| neither | program names only, same banner |

An old daemon names a pane's program by its OS process name, so without OSC
only native binaries started from the pane's shell show (`node`/`python3`
agents such as Gemini CLI don't). Update with `mmux host test atlas` (installs
the current mmuxd).

## 9. Limits

1. Screen states are guesses: an agent that prints nothing while it thinks
   looks idle-then-working; a prompt that isn't in the patterns reads as working,
   then idle once quiet (no needs-you); Claude Code redraws its footer ~9 s after
   it starts (a ≤ 4 s screen "working"). Use hooks or OSC for exact states.
2. Behind ssh / tmux / screen (§2.1): an interactive `ssh box` with no hooks on
   box shows nothing (the command line names no agent); install the hooks there
   (`--ssh box`). tmux: only the pane the client shows, and OSC only with
   `allow-passthrough on`; a tmux *on this machine* in front of `ssh box` drops
   the remote OSC (the remote hook doesn't know about the outer tmux): the
   command line and the screen still work there. screen: only a session the
   client started (`screen -r` to an older one: not seen). `--tty` hooks need
   `ps` on the remote (procps / BSD ps; busybox `ps` lacks `-o tty`) when the
   hook has no `/dev/tty`. One agent per pane: tmux's other windows aren't listed.
3. Codex has no permission-request hook in `notify`; needs-you for Codex comes
   from its lifecycle hooks, OSC or the screen.
4. A resize (and the redraw it causes, ≤ 1 s) is not activity: the real CLIs on
   Linux redraw within 0–90 ms (Claude Code once at ~0.9 s). An `mmuxd
   upgrade` (re-exec) keeps every agent's state and source.
5. Detail text is cut to 256 B; `agent.report` is limited to 20 per second per
   pane. Pane output is never logged above `trace`. A report is accepted only
   from a process of that pane (hooks are children of the agent) or the app's
   own connection; a process of another pane forging `$MMUX_PANE` gets
   `PermissionDenied` (docs/paste.md §3 "Who may ask" has the exact rule).
6. Process detection needs macOS or Linux (`/proc`); elsewhere only OSC and
   hooks work.

## 10. Proof

`scripts/agents-demo.sh` runs the whole thing with real binaries and fake
agents (two daemons, a relay, `agents watch`); `harness/agents/check` is the
gate (build, clippy, tests, the demo, and the demo's negative control
`MMUX_AGENTS_NEGATIVE=flat`, which must fail at its precedence step).
`scripts/agents-real.sh` (check stage 8, `CHECK_REAL=1`) runs the real Claude
Code, Codex and Gemini CLI in mmuxd panes against a mock model API
(`scripts/agents-real/mockapi.py`) in a container with no network: every
state from idle to gone, with and without hooks, and the recorded states
through the app's alert policy (`crates/mmux-model/tests/agents_real.rs`).
