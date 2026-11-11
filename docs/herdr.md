# herdr layouts in mmux

mmux runs herdr-app layouts, themes and mods (Pixel HQ, herdr's own) as its window UI. Your terminals
stay mmux panes on every machine you connect to. herdr draws everything around them.

![Pixel HQ with two agents at work](img/app/herdr-office.png)

## 1. Turn it on

1. Review, then install a layout: `mmux herdr audit bnhan2710/pixel-hq`, then `mmux herdr add bnhan2710/pixel-hq`
   (a GitHub repo, git URL or folder). Layouts and mods are third-party code: `add` lists every command, URL and
   file write the code makes and asks before installing ([§8](#8-mod-review-third-party-code)).
   - A folder of a repo: `owner/repo/<folder>`, `https://github.com/owner/repo/tree/<ref>/<folder>`,
     a herdr.dev gallery page (`https://herdr.dev/layouts/<owner>/<name>/`), or `--path <folder>`.
   - A repo that keeps one layout per folder (herdrdev/herdr-layout-examples): `add <repo>` lists them
     (exit 2); `add <repo> --all` installs every one.
   - Or bring your herdr-app home over: `mmux herdr import` (reads `~/.config/herdr-app`; never writes there).
   - `--as <name>` installs the layout under another name (its preview, same-named theme and `layout:<name>`
     keys follow): for a layout whose name you already have.
   - A repo with exactly one layout folder installs it without `--path`.
   - To keep it updatable: `mmux install owner/repo[/folder][@ref]` takes the same sources, keeps a git checkout
     (`~/.local/share/mmux/sources/github.com/<owner>/<repo>`), pins the newest `v*` tag (else the default
     branch), runs the same audit and approval and copies the files in. `mmux sources` shows updates,
     `mmux update <skin>` installs them without asking when every capability call was already approved
     (a new one asks; no terminal: exit 3). See [apps.md §9](apps.md#install-from-github-mmux-install).
2. Pick it: `mmux herdr use pixel-hq`, or in the app run the command `herdr layout pixel-hq`.
3. Turn it off: `mmux herdr use off` (`herdr layout off`) brings mmux's own UI back. To take a skin out of the
   pickers (its mods stop too) or remove it: `mmux herdr disable|enable|rm <skin>` ([§9](#9-skins-on-off-removed)).
4. Themes: `mmux herdr theme <name>` (`herdr theme <name>`). Names: a `themes/<name>.json` in the home, or an
   engine preset: `graphite`, `ink`, `moss`, `paper` and mmux's own `dracula`, `nightfall` (built from mmux's
   theme data; no file is written). A layout's `"theme"` takes the same names. `mmux herdr list` shows them all.
5. Check before using: `mmux herdr check [layout|mod folder…]` (exit 1 on errors; `--strict`: warnings too).
   - Parses every file, then loads each layout headless over fake data (2 spaces, an agent): `init()` with
     `checking()` true, then 60 frames (timers, async results, re-renders). Each layout gets a fresh engine. Mods
     no layout shows are opened once on their own. It runs on a temp copy of the home (writes nothing there);
     `exec` and `hc` are not run. A crash while loading is an error line (`the check crashed: …`), not an abort.
   - A name is the layout even when a mod has the same name; check that mod with `mods/<name>`.
   - The picked theme (`picks.json`, `settings.json`) must be one the engine can load.
   - It also prints each capability use (`exec`, `hc`, `fetch`, file writes) as `info:` with the bundle's approval
     status. Info never changes the exit code.

### Which layout and theme open (precedence)

The most recent explicit choice wins, whoever made it:

1. `mmux herdr use <layout|off>` / `mmux herdr theme <name>` and the app's `herdr layout|theme` (palette, keys,
   `mmux app herdr …`) all record the choice in `<home>/picks.json`.
2. A running app takes a CLI choice at once (the CLI runs the same `herdr layout|theme` command over the
   app's ctl socket); otherwise the app opens with it at its next start.
3. At start: `$MMUX_HERDR_LAYOUT` (UI tests) > `picks.json` > (homes from before `picks.json`) the app's old
   `herdr.json` > `shared.json` `layout`.
4. A picked theme overrides the layout's own `"theme"` (herdr's theme picker rule); with no pick, the layout's
   theme, then `settings.json` `theme`, then graphite.
5. A skin that is off never opens ([§9](#9-skins-on-off-removed)): `use`/`herdr layout` refuse it, and turning off
   the showing one is `use off` (its picked theme is dropped too).

The home is `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`. `mmux herdr list` shows what's in it.

### Mod run limits

Every entry into a mod's JS (module load, `render`, a handler, a timer, a fetch callback, a promise job) gets a
CPU budget and a heap cap, enforced inside callbacks of builtins too (docs/fuzzing.md F12–F15). A mod over
either is **disabled** until the next reload (an error toast says why); the other mods keep rendering.

```json
// <home>/settings.json (mmux keys; herdr-app ignores them)
{ "mod_budget_ms": 1000, "mod_memory_mb": 256 }
```

`mod_budget_ms`: 50..=60000 (default 1000; debug builds 10000), CPU time of the JS thread: a busy machine does not count. `mod_memory_mb`: 16..=16384 (default 256).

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

## 7. What mods can use

mmux follows herdr-app's `gpui-kit.d.ts` (gpui-shell 0.7.1). Beyond the elements and the `herdr` module:

1. Built-in mods seeded into the home: herdr-app's `workspace-chrome`, `spaces`, `tabs`, `workspace-status`,
   `pane`, `files`, `changes`, `menu`, `new-menu`, `picker`, `prompt`, `confirm`, `toast`, `machine-add`,
   `worktree`. A mod folder you already have under one of these names stays yours (nothing is added to it).
2. Modules: `fs/promises`, `buffer` (`Buffer.from/alloc`, `toString` utf8/hex/base64/latin1), `crypto`
   (`createHash` sha224/256/384/512, `randomBytes`, `randomUUID`, `webcrypto.getRandomValues`).
3. `fs/promises` reads and writes (`writeFile`, `mkdir`, `unlink`, `rmdir`) only inside the herdr home
   (`appHome()`), like herdr-app. `..`, absolute paths elsewhere and symlinks that lead out are refused (`EACCES`).
4. Nested views: `cx.new(View, props)` from `init`, a handler or a task (not `render`); mount with
   `.child(entity)`; `entity.set_props(p)` runs the child's `update(p)`; `entity.release()`. The child shares
   its parent view's timers and re-renders with it.
5. `globalThis.window.viewport_size()`: the window's size in points.
6. gpui-base `Popup.new(id, trigger)`, `TextareaState`/`Textarea` (Enter adds a line, Cmd/Ctrl+Enter submits).
7. Anchored surfaces (`Popup`, `Popover`, `HoverCard`): `.content(...)` hangs off the trigger at `.anchor(...)`
   (`top_left` default; `HoverCard` `top_center`) without taking room in the layout.
   - `Popover` with `.open(...)` + `.on_open_change(...)`: a press on the trigger asks to toggle; a press outside
     or Escape asks to close. `Select`/`Combobox` the same.
   - `HoverCard`: the content shows while the trigger or card is hovered; `open_delay`/`close_delay` are
     accepted but mmux shows and hides at once. Its `on_open_change` never fires (herdr-app's doesn't either).
   - Limits: the content is painted in its parent's order (a later sibling can cover it) and is not kept
     inside the window.
8. Virtual lists (`v_virtual_list`, `h_virtual_list`): `.on_item_click((key, cx) => …)` on a row click and
   `.on_item_secondary_click((key, event, cx) => …)` on a right-button press over a row. `key` is the list's
   `get_key(index)` for that row; `event` is located against the row. Both run after the row's own handlers,
   then the event bubbles on past the list.
9. mod.json `overlay.at`: `"top"` (with `offset`) or a window point `{ "x": n, "y": n }`, like `openOverlay`'s.
10. `"version"` and `"$schema"` at the top of a layout or a mod.json are metadata (no unknown-key warning).

## 8. Limits

1. One tab per space: herdr tab moves/settling have no mmux model.
2. Pane pins aren't in mmux. Image paste is (`terminal paste-image`, Ctrl+V, ⌘V, drop: [paste.md](paste.md)).
3. Zoom changes the terminal font only, not herdr's own text.
4. Perf: a Pixel HQ frame with 3 live panes is p95 3.6 ms (release, headless; `tests/pixel_hq.rs`).

## 8. Mod review (third-party code)

Layouts, themes and mods are other people's code, and a mod is JavaScript the app runs. mmux shows what that code
can do before it is installed, and runs those calls only for bundles a person approved.

```text
 source (repo / folder)                       herdr home
   │  mmux herdr audit  (temp clone, parse,     │  .state/approvals.json
   │  never run)                                │    bundle → {mod → sha256, kinds, url, commit, status}
   ▼                                            ▲
 findings: kind file:line:col argv|URL|path ────┤ add: asks (no terminal: refuse unless --approve)
   + link (GitHub blob @ commit / file://)      │ approve / revoke
                                                │
 mod code ─ exec/hc/fetch/writeTextFile ─► gate: calling mod → bundle → every mod's hash ok? kind approved?
                                                  yes → run    no → blocked + toast "… mmux herdr audit <name>"
```

### What a mod can do once approved

| capability | how | reach |
| --- | --- | --- |
| `exec` | `exec(cmd, args, {cwd})` | any program, with your **login-shell environment** (PATH, tokens and keys in env), your user's file access |
| `hc` | `hc(args)` | every pane on every connected machine: `hc send <addr> <text>` types into a shell, labels, machines |
| `fetch` | `fetch(url)` | any URL: can send out whatever the mod read (it can read any file of yours with `readTextFile`) |
| file writes | `writeTextFile(path, …)`; `fs/promises` `writeFile`/`mkdir`/`unlink`/`rmdir` | any file you can write: shell rc files, its own code, other mods (`fs/promises` stays inside the app home) |

So approving a bundle is like running its install script: approve what you would run.

### What the gate does

1. **Audit before install.** `mmux herdr audit <source|folder|name> [--json]` parses every JS file a bundle would
   load (imports followed, Boa's parser) and lists each `exec`, `hc`, `fetch` and file write with file:line:col,
   the literal command + argv / URL / path when it is in the code (`${…}` = computed at run time), and a link: a
   GitHub blob URL pinned to the commit for GitHub sources, `file://` for local files. Aliases are followed
   (`const e = exec`, `import * as h`, `h["exec"]`, destructuring, `.call`, re-exports between files of the bundle).
   Forms it cannot resolve are listed as `dynamic — review by hand`: a capability passed or stored as a value
   (`helper(exec)`, shown with where it goes), computed member access, `eval`, `Function`, `import(expr)`, `with`, a
   file that does not parse. A remote source is cloned to a temp folder, read and deleted; nothing in it runs.
   Exit `0` = none found, `3` = found (gate CI/scripts on it), `1` = error.
2. **Approval at install.** `mmux herdr add` and `mmux herdr import` print the audit and ask. Without a terminal
   they refuse (exit 3, nothing copied) unless `--approve` / `--yes`; they never approve on their own. The
   approval records, per bundle (named after its one layout, or `--as <name>`): the sha256 of each of its mods
   (every file in `mods/<mod>/`, including scripts it may `exec` such as `player.py`, plus JS it imports from
   elsewhere in the home), the kinds found, the source URL and the commit cloned. A `dynamic` row means the
   audit cannot see every call, so approving such a bundle allows **all** kinds (`*`); the prompt says so in bold.
3. **Enforcement.** Each call is attributed to the mod whose code made it (the view copy's mod, the mod being
   evaluated, or the copy a timer / `await` continuation belongs to). It runs only when that mod's bundle is
   approved or grandfathered, every mod of the bundle still hashes as approved, and the kind was approved.
   Otherwise `exec`/`hc` resolve `{code: 126, stderr: <why>}` and `fetch`/`writeTextFile` reject, and a toast
   names the mod, the bundle and the exact commands, `mmux herdr audit <name>` then `mmux herdr approve <name>`
   (once a minute per bundle). The store is re-read when
   it changes, so `mmux herdr approve` takes effect without a restart.
4. **Changes need re-review.** `add --force` of a new version, a bundle's own self-updater, or a hand edit changes
   the hash: its calls are blocked until `mmux herdr approve <name>` (which prints the new audit first).
   `mmux herdr revoke <name>` blocks a bundle again. `mmux herdr audit --installed` shows every bundle's status
   (`first-party`, `approved`, `grandfathered`, `changed`, `pending`, `revoked`, `unapproved`; exit 3 when
   something needs review).
5. **First-party.** mmux's seeded mods (`crates/mmux-herdr/defaults/`) run without approval while they are
   byte-identical to the copy embedded in the binary, or to a copy verified that way before (seeding never
   overwrites, so an upgrade that changes a default keeps the old one working). An edited default is
   third-party.

### Upgrading: existing installs keep working

The first time an mmux with mod review runs (the app's engine start, or any `mmux herdr` command but `check`),
every mod already in the home that is not an unchanged default is **grandfathered**: recorded at its current
hash, all kinds allowed, grouped by the layout that names it (e.g. `pixel-hq` with its `company-*` mods). One
notice names the ones that can run something (bundles with no exec/hc/fetch/writes are recorded, not listed):
the app shows a short info toast (`Mod review is on. 1 installed skin can run commands — still allowed: pixel-hq.
Review them: mmux herdr audit --installed`, at most 3 names then `+N more`); the CLI and the engine log print
the full list with counts. It happens once per home; anything added later goes through `add`/`import`, and any
change to a grandfathered bundle needs `approve` like any other. A store of `{"quiet": true}` grandfathers the
same way without the notice (the UI test fixture homes, which stand for setups migrated earlier).

### Isolation between bundles

Each bundle's mods run in a JS realm of their own: mmux's seeded mods share one, every bundle in
`.state/approvals.json` gets one, and any other mod its own. A mod that patches `Array.prototype.map`, `JSON` or
`Object.prototype`, or sets `globalThis.x` / `window.x`, changes only its own bundle. What all realms share (the
`herdr`, `gpui-kit` and `gpui-base` exports, elements, the Context, `console`, `fetch`, storage, and the built-ins
behind them) is frozen before the first mod runs: changing it throws in a module (`TypeError`) and does nothing
in sloppy code. A file imported from another bundle's folder runs as a separate copy in the importer's realm.

### What it does not protect against

- Code you approved. The gate decides whether a bundle may run commands, not which commands: approved code can
  build any argv at run time (`dynamic` and `${…}` parts are where to look).
- Reads: a mod can still read your files and its own data, show UI and run herdr commands (`run`: close panes,
  switch sessions) without approval. Its top-level code and `init()` run either way; only the gated calls are
  blocked.
- Anything with write access to the home: the store is a file there (a process that can write it can also edit
  the mods). Mod review is about reviewing code you download, not a sandbox against local malware.

## 9. Skins: on, off, removed

A **skin** is an installed bundle, the same grouping mod review uses ([§8](#8-mod-review-third-party-code)): what one
`add`/`import` installed (its layouts, mods, themes, plus `themes/<layout>.json`), or a grandfathered layout with the
mods it names. A layout no bundle lists is a skin of its own (mmux's seeded `mmux` is one: first-party).

```text
 mmux herdr disable pixel-hq ──► <home>/.state/skins.json {"disabled": {"pixel-hq": {"at": …}}}
        │                          (next to approvals.json; merge-on-write under a lock; approvals untouched)
        ├─► running app (ctl: herdr disable pixel-hq): was showing → mmux's own UI; palette rows updated
        └─► engine: layout refused, its own mods never open, layouts() leaves it out
 mmux herdr enable pixel-hq [--use] ──► on again (approval as before while its files hash the same)
 mmux herdr rm pixel-hq ──► its own files → <home>/.trash/pixel-hq-<UTC>/ ──► mmux herdr restore pixel-hq
```

| command | does |
| --- | --- |
| `mmux herdr list [--json]` | `●` on / `○` off, `*` showing, approval status (`first-party`, `approved`, `grandfathered`, `changed`, `pending`, `revoked`, `layout only`); off layouts/themes/mods marked `(off: skin X)` |
| `mmux herdr disable <skin>` | layouts hidden (`use`, palette, herdr `layouts()`), its mods do not load, its themes not offered. A mod or theme an **enabled** skin also uses keeps working there. Showing → `use off` (fallback is always mmux's own UI, never a guessed other layout); a theme pick it hid is dropped |
| `mmux herdr enable <skin> [--use]` | back on; never shows it by itself (`--use` = `use <its layout>`) |
| `mmux herdr toggle <skin>` | flips |
| `mmux herdr rm <skin> [--yes] [--purge]` (alias `uninstall`) | lists what goes and what stays, asks (no terminal: refuses, exit 3, unless `--yes`), moves its own files to `<home>/.trash/<skin>-<YYYYMMDDTHHMMSSZ>/` (`--purge`: deletes). Drops its approval record, on/off entry and a pick that points at it (→ `use off`) |
| `mmux herdr restore <skin>` | the latest trashed copy back; refuses if any of its paths exists now |
| `mmux herdr trash [--empty [--yes]]` | lists / deletes the trash |

1. `<skin>`: a skin name, or a layout / mod / theme of one. A bare name is the layout when there is one (`check`'s
   rule); `mods/<name>` is the mod's skin, `themes/<name>` the theme's.
2. Off ≠ revoked. Off is about what loads; approval is about what loaded code may run. Re-enabling needs no
   re-approval while the files are unchanged; `revoke` and `approve` still work on a skin that is off.
3. `rm` never removes:
   - files another installed skin (on or off) uses: a mod its layout names, its JS names (`"name"`) or imports from,
     a theme its layout names. Kept mods move to that skin's approval record at the hash they were approved at
     (only when the removed skin's record allowed them).
   - mmux's seeded mods (first-party) and the `mmux` layout (`rm mmux` refuses; `disable mmux` works).
4. What `rm` moves: `layouts/<l>.*` (JSON + previews), `layouts/.state/<l>.json` (saved sizes), `mods/<m>/`,
   `.state/storage/<m>-*.json` (its localStorage), `themes/<t>.json`, with a `skin.json` manifest (files, kept, the
   approval record, on/off). Its `layout:<l>` sections in `keys.json` / `keys.macos.json` come out too (atomic edit,
   every other byte as it was) and go in the manifest's `keys`; `--purge` drops them.
5. `restore` puts the approval record back as it was (status, hashes, kinds) when no bundle of that name exists:
   the gate still checks every mod's hash, so restored bytes run as before; anything edited since needs
   `mmux herdr approve <skin>`. Mods another skin took over meanwhile stay with it. Its key sections go back at the
   end of their file, as written (`key section back: …`); a section of that name written since is yours and stays
   (`key section not put back: …`).
6. Live: the CLI tells a running app (`herdr enable|disable <skin>`, `herdr skins` after `rm`/`restore`) over its ctl
   socket, like `use`. Without an app, the next start reads the same files. The engine also re-reads
   `.state/skins.json` by itself (size/mtime) at its next layout or mod open.
7. In the app: palette `herdr enable|disable|toggle <skin>`. The palette lists each installed skin: on →
   `herdr layout <its layout>` and `herdr disable <skin>`; off → only `herdr enable <skin>` (the layout row comes
   back once enabled).
8. Upgrades: no `skins.json` = every skin on (existing homes keep showing what they showed). `check` checks every
   skin, on or off, and skips `.trash/`.
