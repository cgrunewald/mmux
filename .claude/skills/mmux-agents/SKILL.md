---
name: mmux-agents
description: Run and track coding agents (Claude Code, Codex, Gemini CLI, aider, …) in mmux across machines. Covers detection and exact states (OSC 7501, `mmux agents hooks install claude|codex`, `--tty`/`--ssh` for remote boxes, tmux passthrough), the `mmux agents` CLI (ls, watch, sessions, tag, release, events), starting managed sessions from JS or the app SDK (`agents.start`), human takeover and release, app tools via MCP (`mmux__<app>__<tool>`), alerts and `[agents]` config, and exactly what is and isn't written to ~/.claude. Use when someone says "run Claude in mmux", "which agents need me", "agent shows idle but it's working", "notify me when Claude is blocked", "start an agent on forge from a key", "give the agent a tool", "take over / give back control", or "does mmux touch my ~/.claude".
---

# mmux agents

```text
 any pane, any machine:  claude / codex / gemini …            (just run it)
   detection, best first: osc (OSC 7501) > hook (mmux agents report) > screen (guess, dim "~") > process (presence)
   each mmuxd decides its own panes ─► Mac: sidebar badges, pane chips, Agents tab, alerts, Dock badge, `mmux agents ls`
 managed session (agents.start from JS / an app): record as-<ULID>, tags, typed events, MCP tools, takeover rules
```

States: **working** · **needs you** (`blocked`) · **done** · **idle**.

## A. Run an agent in mmux

1. Just run it in a pane: `claude`, `codex`, `gemini` (also behind `ssh box`, mosh, et, tmux, screen). Presence shows at once; states come from hooks/OSC or the screen.
2. In a new pane: `mmux app split right --cmd claude` (or `--host forge`).
3. As a **managed session** (tags, events, tools, takeover), from JS (works headless):

```sh
mmux js 'const a = await mmux.machine("forge").agents.start({harness: "claude", cwd: "/home/me/src/app", prompt: "fix the flaky test", tags: {ticket: "ENG-42"}}); return a.id'
```

   - `harness`: `claude` | `codex` | `generic`; also `model`, `args`, `env`, `session`, `yield: "pause"|"continue"`.
   - Interactive only: Claude refuses `-p/--print`, `--settings`, `--mcp-config`, `--resume`, `-c` in `args` (mmux injects its own).
4. Bind it to a key: `mmux-keys-and-commands` skill, section D (split + start Claude tagged with the branch).

## B. Exact states (hooks)

Run on the machine where the agent runs:

```sh
mmux agents hooks install claude --dry-run    # prints the diff, writes nothing
mmux agents hooks install claude              # $CLAUDE_CONFIG_DIR/settings.json, else ~/.claude/settings.json
mmux agents hooks install codex               # $CODEX_HOME/config.toml, else ~/.codex/config.toml; then run /hooks in Codex once to trust them
mmux agents hooks status [claude|codex]
mmux agents hooks uninstall [claude|codex]
mmux agents hooks install claude --ssh box    # remote box over plain ssh (implies --tty); diff first, asks on a tty (--yes: don't)
mmux agents hooks install claude --tty        # dependency-free sh+printf hooks (no mmux on that machine)
```

- Only `hooks` (and Codex `notify`) change; backup `<file>.mmux-bak`; symlinked dotfiles edited at the target.
- Claude: SessionStart → idle · UserPromptSubmit/tool use → working · PermissionRequest/permission notifications → needs you · Stop → done · SessionEnd → gone.
- No hooks? Any program can report: `printf '\e]7501;state=blocked;app=my-agent\a'`.
- Inside tmux the OSC needs `set -g allow-passthrough on` (tmux ≥ 3.3); mmux hints it but never changes your tmux config.

## C. See and steer from the CLI

```sh
mmux agents ls [--json] [--host H]… [--direct]     # every machine, blocked first (the app's view when it runs)
mmux agents watch [--json]                         # one line per state change, reconnects
mmux agents ls --sessions [--tag ticket=ENG-42] [--harness claude] [--state blocked] [--started-by app|human|detected] [--controller APP] [--node N]
mmux agents events <as-id> [--since N] [--follow] [--json] [--node N]
mmux agents tag <as-id> ticket=ENG-42 [--rm k] [--node N]   # your tags: bare keys; apps write <app>/<key>
mmux agents release <as-id> [--node N]             # give control back to apps after you typed
```

Exit: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 5 timeout · 6 no such session.
In the app: `agents open` (Agents tab), `agents next` (next needs-you, then done), `focus agent next|prev` (`⌃⌥,` / `⌃⌥M`), `agents alerts on|off|toggle`.
`agents attach <as-id> [--workspace W] [--background]`: show a managed session's pane as a tab in W (default: the first workspace showing its machine); `--background` adds the tab without switching or focusing. An app runs it with `app.commands.run(...)` and grant `ui.commands:agents`.
Sidebar footer (GH #28): the sidebar's bottom panel has tabs **Agents** (default) and **Hosts** (`sidebar footer agents|hosts|toggle`; kept across restarts). Agents lists every agent session on every machine (needs you, working, done, idle), each with its workspace chip, session, machine dot and app chip (`factory · fx-0d7.3`, from the app's `<app>/…` tag); click/Enter focuses the pane, or for an app's background agent with no pane on the Mac runs `agents attach <id>` first. `focus panel agents` gives it the keyboard: `j`/`k`/↑/↓ (`agents select +1|-1`), Enter (`agents enter`), Esc back (`[mode.agents.binding]`).

An app's agent panes live in the daemon session `app:<app>` on that machine, or `app:<app>/<name>` with `agents.start({session_name: name})` (one session per job, say per bead). The sidebar lists `app:*` sessions only while a workspace shows them.

## D. Takeover (human vs app control)

1. Typing into a managed session's pane sets `mode = "human"`.
2. With `yield = "pause"` (default) app control verbs (`send`, `approve`, `interrupt`, …) fail `human_has_control` until `mmux agents release <id>` (or the UI button), or no human input for `human_idle_ms` (30 s).
3. `yield = "continue"`: mode is reported but the app keeps control.
4. Tunables live in the host's `~/.config/mmux/daemon.toml`: `[agents] human_idle_ms`, `keep_exited_ms` (exited records kept 24 h).
   Claude start prompts: `start_ready_ms` (30 s: how long `agents.start`'s prompt waits for the SessionStart hook before it is typed anyway) and `start_confirm_ms` (5 s: no UserPromptSubmit hook by then → typed again, once). The `prompt` event's `delivery` says which: `hook`, `timeout`, `retry` or `before_send`.

## E. Give the agent tools (apps → MCP)

1. App role: `serve = ["agent.tool.*"]`, grants `agents.spawn` + `agents.tools` (+ `agents.approve` to pre-allow), optional `[[roles.<r>.agent_tools]] name/description` (declared names only; shown in consent).
2. Start with tools (TS SDK):

```js
const s = await app.agents.start({
  harness: "claude", prompt: "clean the build dir", cwd: "/tmp", tags: { bead: "ts-1" },
  tools: [{ name: "note", description: "save a note for the app",
            input: { type: "object", properties: { text: { type: "string" } } },
            timeout: "30s", handler: (args) => `noted ${args.text}` }],
});
for await (const ev of s.events()) {
  if (ev.kind === "permission" && ev.tool === "Bash") await s.approve(ev.id);
  if (ev.kind === "state" && ev.state === "done") break;
}
```

3. The agent sees `mmux__<app>__<tool>` from MCP server `mmux` (Claude permission id `mcp__mmux__mmux__<app>__<tool>`). Calls route back to the app as bus request `agent.tool.<tool>`; 60 s default (≤ 600 s), ≤ 256 KiB result, ≤ 10 calls/s.
4. Reference: `apps/beads-fleet` (`bead_done`, `bead_note`). Grants table: `mmux-apps` skill.

## F. What touches ~/.claude (and ~/.codex)

| Action | Writes |
| --- | --- |
| Running `claude` in a pane, detection, `mmux agents ls/watch` | nothing |
| Managed session (`agents.start`, apps, JS) | nothing in `~/.claude`/`~/.codex`: per-session `--settings` + `--mcp-config` files (Claude) or `-c` flags (Codex) in the session's 0700 runtime dir, removed on exit; your own settings/MCP servers still load |
| `mmux agents hooks install claude` | `hooks` in `~/.claude/settings.json` (+ `.mmux-bak`); uninstall restores |
| `mmux agents hooks install codex` | `notify` + hooks in `~/.codex/config.toml` (+ `.mmux-bak`); if `notify` is already yours, exits 3 with the line to chain |
| `mmux skill install` | `~/.claude/skills/mmux/SKILL.md` (agent skill for driving the app via `mmux ctl`; `--print` / `--dir D` to avoid it) |

## G. Alerts and detection config (`~/.config/mmux/config.toml`, pushed to every daemon)

```toml
[agents.alerts]
on = ["blocked", "done"]       # sound = "blocked" | "none" | "all"; dock_badge = "needs" | "needs+done" | "off"

[agents.programs.my-agent]     # teach it a new program
match = ["my-agent"]
label = "My Agent"
[agents.programs.claude]
blocked = ["Do you want to proceed?"]   # extra needs-you screen patterns
```

Host override: `daemon.toml [agents]` key by key. `heuristics = false` = only process/OSC/hooks.

## Verify

1. `mmux agents ls` lists the agent with its machine and state; with hooks the state is exact (no `~`).
2. `mmux agents hooks status claude` reports installed.
3. Managed: `mmux agents ls --sessions --tag ticket=ENG-42` shows the `as-…` record; `mmux agents events <id> --follow` streams.

## Common errors

| Symptom | Fix |
| --- | --- |
| state stuck idle/guessing (`~`) | install hooks on that machine (B); behind ssh use `--ssh box` |
| `… this tmux drops the agent's OSC: tmux set -g allow-passthrough on` | add that line to the tmux config there |
| Codex only reports done | open Codex, run `/hooks` once to trust them |
| banner `<host>: limited detection · update mmuxd` | `mmux host test <host>` |
| `human_has_control` from an app | `mmux agents release <id>` |
| `not_controller` / `grant_missing` | the app didn't start/attach the session, or lacks `agents.control`/`agents.approve` |
| no notifications | allow mmux in System Settings › Notifications; `mmux ctl state --path native` shows what mmux sees |
| `PermissionDenied` on `agents report` | it must run from a process of that pane (hooks are) |
