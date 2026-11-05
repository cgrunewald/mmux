# herdr layouts in mmux

mmux runs herdr-app layouts, themes and mods (Pixel HQ, herdr's own) as its window UI. Your terminals
stay mmux panes on every machine you connect to. herdr draws everything around them.

![Pixel HQ with two agents at work](img/app/herdr-office.png)

## 1. Turn it on

1. Install a layout: `mmux herdr add bnhan2710/pixel-hq` (a GitHub repo, git URL or folder).
   - A folder of a repo: `owner/repo/<folder>`, `https://github.com/owner/repo/tree/<ref>/<folder>`,
     a herdr.dev gallery page (`https://herdr.dev/layouts/<owner>/<name>/`), or `--path <folder>`.
   - A repo that keeps one layout per folder (herdrdev/herdr-layout-examples): `add <repo>` lists them
     (exit 2); `add <repo> --all` installs every one.
   - Or bring your herdr-app home over: `mmux herdr import` (reads `~/.config/herdr-app`; never writes there).
2. Pick it: `mmux herdr use pixel-hq`, or in the app run the command `herdr layout pixel-hq`.
3. Turn it off: `mmux herdr use off` (`herdr layout off`) brings mmux's own UI back.
4. Themes: `mmux herdr theme <name>` (`herdr theme <name>`).
5. Check before using: `mmux herdr check [layout|mod folder…]` (exit 1 on errors; `--strict`: warnings too).
   - Parses every file, then loads each layout headless over fake data (2 spaces, an agent): `init()` with
     `checking()` true, then 60 frames (timers, async results, re-renders). Mods no layout shows are opened once
     on their own. It runs on a temp copy of the home (writes nothing there); `exec` and `hc` are not run.

The home is `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`. `mmux herdr list` shows what's in it.

## 2. How it fits together

```text
 herdr home (layouts/ themes/ mods/ keys.json programs.json)
        │
        ▼
 ┌─ herdr engine (own thread: Boa JS + taffy) ─┐     hc label / hc send / OSC 7501
 │  mods ──cx.data──► snapshot ◄── Bridge ◄────┼──── mmux core ◄── mmuxd on each machine
 │  commands ──────► Bridge.run ──► mmux verbs │      (sessions, panes, labels)
 └──────────┬──────────────────────────────────┘
            │ display list (JSON, ≤ 1 frame late)
            ▼
 Swift HerdrCanvasView: paints it, places real mmux PaneViews in the pane slots,
 sends the slots' terminal areas back to core (PTY sizes, mouse)
```

| herdr | mmux |
| --- | --- |
| machine | host in `config.toml` (`hc machine ls`) |
| space | session (one tab per space) |
| terminal `t<n>` | pane (address from the daemon's pane labels) |
| agent | a pane that reports OSC 7501 `state=…;app=…` (or mmux's agent detection) |
| terminal labels | daemon pane labels (`hc label`); `herdr.name` = pane name |

## 3. Agents, HP and SP

1. An agent in a pane reports its state with OSC 7501: `printf '\e]7501;state=working;app=claude\a'`.
   - States: `working`, `blocked`, `idle`, `done`. `app=` picks the `programs.json` entry (icon, role).
2. Its numbers come from labels, set from anywhere (a statusline hook, a script):
   - `hc label agent.context=42 agent.quota=65 agent.model=Opus` (in the pane; else `hc label <addr> …`).
3. Pixel HQ shows each agent of the active space as a desk:
   - HP = `agent.context` %: green < 60, yellow 60–79, red ≥ 80.
   - SP = `agent.quota` % left (blue), only when the label is set.
   - `blocked` shows as NEEDS YOU; the status bar counts typing agents.
4. `hc send <addr> <text>` types into a pane (Enter after).

## 4. Keys and mouse

1. A terminal has the keyboard after you click it. herdr only takes the chords `keys.json` binds
   (`layout:<name>`, `global`, `terminal` sections) to a command mmux can run. Every other key goes to the
   terminal.
   - Example: `ctrl-shift-m` opens Pixel HQ's MusicBox while you type in a shell.
   - A mod that writes `keys.json` takes effect on the next key (the file is re-read when it changes).
2. A focused herdr input (e.g. "Find staff") takes all keys until you click a terminal.
3. Mouse in a pane: selection, double/triple click, mouse reporting (vim, tmux) and the wheel work as in
   mmux's own UI. A selection drag stays inside its pane.
4. `mmux ctl scroll` / `drag` / `keys` drive herdr the same way (UI tests use them).

## 5. Commands mmux runs

| herdr command | mmux |
| --- | --- |
| session new/select/rename/next/prev/close | session ops (close kills its panes, then the session) |
| tab new/close/rename/select/next/prev | same as sessions (one tab per space) |
| split, pane close/kill/rename, zoom, focus, swap | pane ops; rename sets the `herdr.name` label |
| focus agent next/prev, palette | agent cycling, mmux palette |
| terminal copy / select-all / paste | selection → clipboard, whole screen, pasteboard → pane (an image or files on the pasteboard upload first: [paste.md](paste.md)) |
| terminal paste-image | mmux's paste path ([paste.md](paste.md)): the pasteboard's image or files go to the focused pane's machine and their paths are typed; a `{terminal}` argument focuses that pane first |
| app zoom-in/out/reset | terminal font size ±1 pt / reset |
| app quit/hide/hide-others, window close/minimize/maximize | the macOS action |

No mmux equivalent yet (answers "not available in mmux", shown as a toast):
`session move`, `tab move`, `tab settle`, `pane pin`, `terminal search`, `app settings`.

In herdr layouts **Ctrl+V** is bound to `terminal.paste_image` (keys.json `ctrl-v`): with an image or file
on the pasteboard it pastes its path (uploaded to the pane's machine); otherwise the pane gets a plain ^V, so
vim's literal-next and the clipboard bridge's Ctrl+V gate still work. ⌘V (`terminal.paste`) and a drop on a
hosted pane take the same path for images and files; text stays a text paste.

## 6. Errors

- JS errors and bad files (a layout, theme or mod that doesn't parse) show as a toast:
  `herdr: <file>:<line>: <message> (+N more)`. At most one every 4 s, worst first.
- `mmux herdr check` prints all of them.
- `MMUX_DEBUG_HERDR=1` logs input, focus and hosted panes to stderr.

## 7. Limits

1. One tab per space: herdr tab moves/settling have no mmux model.
2. Pane pins aren't in mmux. Image paste is (`terminal paste-image`, Ctrl+V, ⌘V, drop: [paste.md](paste.md)).
3. Zoom changes the terminal font only, not herdr's own text.
4. Perf: a Pixel HQ frame with 3 live panes is p95 3.6 ms (release, headless; `tests/pixel_hq.rs`).
