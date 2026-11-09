# User manual checklist (f43)

These checks need your own account: real Claude Code / Codex logins, your `gh` login, your real
fleet (omarchy over ssh), your Keychain, and your own config. The harness workers were not allowed
to touch any of them, so none of this was run for you. Each check lists the steps, what you
should see, and what to send back if you see something else.

Before you start: install the new build (`/Applications/mmux.app` + `~/.local/bin/mmux`) and
restart `mmuxd` on every machine you use (`mmux host test <name>` should say the daemon is
current).

## 1. Claude Code: approve, deny, interrupt inside an agent session

The keys come from the TUI labels (Claude: approve `1`, deny `Esc`, interrupt `Esc`). They were
tested only against `fake-claude`, never against the real CLI.

1. On the Mac, open any pane in a throwaway folder (`mkdir -p /tmp/mmux-check && cd /tmp/mmux-check`).
2. Start a session from that pane:
   `mmux js 'const s = await mmux.machine().agents.start({harness: "claude", cwd: "/tmp/mmux-check", prompt: "Create a file named hello.txt containing hi"}); return s.id'`
   Note the printed `as-…` id.
3. Watch it: `mmux agents events <id> --follow` in a second pane.
4. When Claude asks for permission to write the file, approve it from a third pane:
   `mmux js 'const e = (await mmux.machine().call("agents.sessions.get", {session: "<id>"})); return e.state'`
   (should say `blocked`), then
   `mmux js 'await mmux.machine().agents.approve("<id>", "")'`.
5. Run it again with a new prompt (`agents.send(id, "Now delete hello.txt")`) and this time
   `agents.deny(id, "")`.
6. Send a long task (`agents.send(id, "Count to 500 slowly, one number per line")`) and
   `agents.interrupt(id)` while it runs. Then `agents.stop(id)`.

Expected:
- 2: the session pane opens and the prompt is typed into Claude's input box **after** Claude's
  TUI is ready (not lost, not typed into the shell before Claude starts).
- 4: `hello.txt` exists; events show `permission` then `permission_resolved {decision: approve, by: app}`.
- 5: the deletion is refused; Claude says it was denied; the file is still there.
- 6: the counting stops; the session goes back to `idle`; `stop` ends it (`exited`).

Send back if different: the step number, the last 30 lines of `mmux agents events <id>`, a
screenshot of the Claude pane, and `claude --version`.

## 2. Codex: the same three keys

Codex keys: approve `y`, deny `Esc`, interrupt `Esc`.

1. Repeat check 1 with `harness: "codex"`.

Expected: the same results as check 1. Codex does not send per-tool hooks, so `tool` /
`permission` events come from the screen heuristic (`source: heuristic`).

Send back if different: the step number, the events, a screenshot, and `codex --version`.

## 3. Tool permission prompts for an app's agent tools (beads-fleet)

Apps that hold `agents.approve` get every tool their role declares pre-allowed in that session's
own `--settings` file (never in `~/.claude`), also tools added after the start and resumed
sessions. Check that real Claude does not ask about them.

1. `mmux apps install apps/beads-fleet` (from this repo). The consent sheet must list, on each
   worker machine, `agents.tools` with `bead_done` and `bead_note` under it.
2. Add a tiny bead (`mmux js 'await mmux.machine().request({app:"beads-fleet", role:"server"}, "beads.add", {title:"say hi", prompt:"Reply hi, then call bead_done with summary hi"})'`).

Expected: a worker starts a Claude session for the bead; Claude calls `mmux__beads-fleet__bead_done`
without a permission prompt; the bead moves to Done on the board panel.

3. Repeat with a Codex worker (`harness = "codex"` in the bead, or label a codex-only machine).
   mmux passes `-c mcp_servers.mmux.tools.<tool>.approval_mode="approve"` for that one session;
   the Codex docs do not say exactly what `approve` does, so this is the check that it means
   "no prompt".

4. Live rewrite (real Claude must pick up the edited settings file). From an app that holds
   `agents.approve` and declares a tool: start a Claude session (no tools), `detach` it (mmux
   removes the rules from that session's `claude-settings.json`), `attach` it again and
   `tools.add` the tool (mmux writes the rules back while Claude runs), then ask Claude to call it.
   Expected: no permission prompt. The tests only prove a stand-in re-reads the file, not that
   Claude Code applies `--settings` edits without a restart; a prompt here means it does not.
5. Resume: from the same app, stop a Claude session that called a tool, `agents.resume` it, and
   have it call the tool again. Expected: no permission prompt.

Send back if different: whether Claude/Codex showed a permission prompt and its exact text, the
worker log (`mmux apps logs beads-fleet/worker@<node>`), and `claude --version` / `codex --version`.
Also check that `~/.claude/settings.json` and `~/.codex/config.toml` did not change (the allow
rule lives only in that session's own settings).

## 4. gh-prs with your real `gh` login

1. On the machine where `gh auth status` is green: `mmux fleet label <that machine> gh`.
2. `mmux apps install apps/gh-prs --set repos="<owner>/<repo>"` (one repo you can read).
3. Open the Apps tab, then the gh-prs panel; also check the status bar item.
4. In the palette run `gh-prs.refresh`. Click one PR row.

Expected: the status item says `N open` (or `N open · M failing`); the panel lists the repo's
open PRs; refresh updates within a few seconds; clicking a row opens the PR in your browser
(that is the `ui.commands:open-url` grant the consent sheet marked powerful).

Send back if different: the panel's error line (e.g. `gh_auth: run gh auth login on …`), the
status item text, and `mmux apps logs gh-prs/prs@<machine>`.

## 5. A real fleet: the Mac + omarchy over ssh

1. Make sure omarchy is reachable as before (`mmux host test omarchy`).
2. `mmux fleet label omarchy worker`, then `mmux apps install apps/fleet-health`.
3. Approve the consent sheet. Open the Apps tab and the fleet-health panel.
4. On omarchy, stop its reporter for a minute: `mmux apps restart fleet-health reporter@omarchy`
   is not enough, so instead disconnect omarchy's network for ~90 s (or `systemctl --user stop mmuxd` there).

Expected: 3: Apps shows `fleet-health` with `reporter@mac`, `reporter@omarchy` and the board,
all `running`; the panel lists both machines with load, memory and disk. 4: within about a
minute the panel marks omarchy stale, the status item says `1 up · 1 stale`, and you get one
notification `omarchy stopped reporting`; when omarchy is back it goes green with no second
notification.

Send back if different: a screenshot of the Apps tab, `mmux net status`, `mmux apps status`,
and `mmux apps logs fleet-health/board@<node>`.

## 6. Keychain prompts after the ad-hoc-signed install

The app is ad-hoc signed, so each new build is a new code identity to the Keychain.

1. Quit mmux. Run `MMUX_KEYCHAIN_TEST=1 /Applications/mmux.app/Contents/MacOS/mmux --keychain-selftest`.
   It writes, reads, overwrites and deletes one item under the test service
   `dev.mmux.keychain-selftest` in your login keychain (nothing under `mmux.fleet`).
2. If you keep the fleet key in the Keychain (`MMUX_KEYS=keychain` in the app's environment):
   start mmux and install or restart any app.

Expected: 1: every step prints `ok`; at most one macOS dialog "mmux wants to use your
confidential information…" — choose **Always Allow** and it does not come back for this build.
2: at most one dialog for `mmux.fleet`; after Always Allow, no more prompts until the next install.

Send back if different: the selftest output, how many dialogs appeared and their exact text, and
whether "Always Allow" stuck.

## 7. JS bindings in your own config

1. Add to `~/.config/mmux/config.toml`:
   ```toml
   [mode.main.binding]
   prefix-g = '''js 'const b = await mmux.prompt("Branch to check out?"); if (b) mmux.notify("branch", b)' '''
   prefix-y = '''js 'await mmux.sleep(30000); mmux.notify("done")' '''
   ```
2. Reload the config (or restart mmux). Press `prefix g`, type `main`, Enter.
3. Press `prefix y`, then Esc within 30 s.
4. Press `prefix g` and Esc in the prompt.

Expected: 2: the palette opens titled "Branch to check out?"; after Enter a toast `branch main`.
3: a toast `JS snippet cancelled`; mmux stays responsive. 4: no toast (the prompt returned null).

Send back if different: the step, what you saw (a screenshot of the toast/palette), and
`mmux js 'return 1+1'` output (should print `2`).
