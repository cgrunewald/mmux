---
name: mmux-skins
description: Change how mmux looks. Installs, switches, turns on/off and removes herdr layouts, themes and mods (Pixel HQ and others) with `mmux herdr add/use/theme/check/import/enable/disable/rm/restore`, writes your own layout, theme, mod, keys.json or programs.json, wires agent states (OSC 7501) and HP/SP labels (`hc label`), and sets or overrides mmux's own built-in themes (graphite, paper, dracula, nightfall) in config.toml. Use when someone says "make mmux look like X", "install Pixel HQ", "update my skins", "publish my layout", "turn Pixel HQ off/on", "uninstall/remove a skin", "change the theme", "dark/light mode", "custom colors", "write a herdr layout/mod", "skin mmux", or "show my agents' context/quota".
---

# mmux skins: herdr layouts, themes, mods + mmux's own themes

Two independent looks. Pick the right one first:

```text
 mmux window
 ├─ herdr layout ON  (mmux herdr use <name>)   herdr draws all chrome; panes stay real mmux panes
 │    look = layouts/<name>.json + themes/<name>.json + mods/*   (home: ~/.config/mmux/herdr)
 └─ herdr layout OFF (mmux herdr use off)       mmux's own UI
      look = config.toml [theme]  (~/.config/mmux/config.toml)
```

- herdr home = `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`. config = `$MMUX_CONFIG`, else `~/.config/mmux/config.toml`.
- Full file formats (layout keys, theme tokens, mod.json, keys.json, herdr JS API): [references/herdr-formats.md](references/herdr-formats.md).

## A. Install a shared layout (e.g. Pixel HQ)

Layouts and mods are **third-party code**: once approved, a mod's `exec` runs any command with your login
environment, `hc send` types into your panes, `fetch` reaches the network, `writeTextFile` writes your files.
Review before install; the app runs these calls only for approved bundles ([references/mod-review.md](references/mod-review.md)).
A mod that spins, recurses, throws or nests too deeply fails alone with a diag; the others keep rendering
([docs/fuzzing.md](../../../docs/fuzzing.md) lists what is and is not bounded).

```text
 audit (read-only, temp clone) ──► read the listed calls via their links ──► add (asks) / add --approve ──► use
```

1. Audit first: `mmux herdr audit bnhan2710/pixel-hq` (same source forms as `add`; `--json` for scripts).
   - Lists every `exec` / `hc` / `fetch` / file write: `kind  file:line:col  command argv | URL | path`, then a
     GitHub link pinned to the commit (`…/blob/<sha>/<path>#L<line>`). `dynamic` = not statically known
     (computed access, a capability passed as a value, `eval`): open that link and read it.
   - Never runs anything: clones to a temp folder, parses, deletes. Exit 0 = no capability use, 3 = some found.
   - Show the person the summary line and the `dynamic` rows; don't approve on their behalf without asking.
2. Install: `mmux herdr add bnhan2710/pixel-hq`
   - It prints the same audit and asks `Approve and install …? [y/N]`. Without a terminal (an agent's shell)
     it refuses (exit 3, nothing installed) unless `--approve` (alias `--yes`): pass it only after the person
     reviewed the list and said yes.
   - Other sources: `owner/repo/<folder>`, `https://github.com/owner/repo/tree/<ref>/<folder>`,
     `https://herdr.dev/layouts/<owner>/<name>/`, a git URL, a local folder, or `--path <folder>`.
   - Repo with one layout per folder (e.g. `herdrdev/herdr-layout-examples`): plain `add` lists them and exits 2; `--all` installs all.
   - `--force` replaces files and key bindings that differ from yours (default: keeps yours, prints `key kept …`).
   - Name clash with a layout you have: `--as <new-name>` (renames layout, preview, same-named theme, `layout:` keys).
   - A repo with exactly one layout folder installs it directly (no `--path`).
   - Updatable instead: `mmux install bnhan2710/pixel-hq[@ref]` (same sources, same audit + `--approve`/`--yes`,
     copies files in) keeps a git checkout (`~/.local/share/mmux/sources/`) pinned to the newest `v*` tag (else the
     default branch) and records it in `sources.json`. `mmux sources` shows updates; `mmux update <skin>` re-audits:
     same calls as approved → no prompt, a new call → asks (no terminal: exit 3, nothing changes).
   - Publishing your own: `mmux publish --version 1.0.0 [--dry-run]` (runs `herdr check` + the audit, tags, release),
     then `gh repo edit --add-topic mmux-skin`; others find it with `mmux search <words> --kind skin`.
3. Validate: `mmux herdr check pixel-hq` (exit 1 on errors; `--strict` fails on warnings). Runs headless on a temp copy, writes nothing. Also
   prints each capability use as `info:` with its approval status (never changes the exit code).
4. Switch: `mmux herdr use pixel-hq` (switches a running app too, else applies at its next start), or the
   palette `herdr layout pixel-hq` / `mmux app herdr layout pixel-hq`.
5. Back to mmux's own UI: `mmux herdr use off` (or `herdr layout off`).
6. Bring a herdr-app setup over: `mmux herdr import` (reads `$HERDR_APP_HOME` or `~/.config/herdr-app`, never writes there; `--from DIR`, `--force`).
   Same review as `add`: it lists the mods' calls and asks; without a terminal it refuses unless `--approve`.
7. Approvals: `mmux herdr audit --installed` (status of every bundle; exit 3 = something needs review),
   `mmux herdr approve <name>` (re-review after an update or edit), `mmux herdr revoke <name>`.
   - Updating a bundle (`add --force`, its own updater, a hand edit) changes its hash → its calls are blocked
     (toast names the exact `mmux herdr audit <name>` and `mmux herdr approve <name>`) until re-approved.
   - Bundles installed before mod review existed were grandfathered once at their hash (one-time notice).

Precedence: the most recent explicit choice wins, CLI or app. Both record it in `<home>/picks.json`; the CLI also tells a running app over its ctl socket. A picked theme overrides the layout's own `"theme"`. Full rule: docs/herdr.md "Which layout and theme open".

## A2. Turn a skin off / on / remove it

A skin = an installed bundle (layout + the mods/themes it owns; the grouping `audit --installed` shows).
Full flow, edge cases and exit codes: [references/skins.md](references/skins.md).

```text
 ● on ──disable──► ○ off (layout hidden, mods don't load; approval kept) ──enable [--use]──► ● on
   └──rm──► .trash/<skin>-<UTC>/ ──restore──► ● on (approval record back)      trash --empty = gone
```

1. See: `mmux herdr list` (`●` on, `○` off, `*` showing, approval status; `--json` for scripts).
2. Off: `mmux herdr disable pixel-hq` (palette `herdr disable pixel-hq`). If it was showing → mmux's own UI.
3. On: `mmux herdr enable pixel-hq` (doesn't show it) or `enable pixel-hq --use` (shows it). `toggle` flips.
4. Remove: `mmux herdr rm pixel-hq` lists what goes / stays and asks. Agent shell (no TTY): show the person the
   list, then `rm pixel-hq --yes` only after their yes. `--purge` = no trash. Shared mods/themes and mmux's own
   seeded mods stay (reported). `mmux` (seeded layout) can be disabled, not removed.
5. Undo: `mmux herdr restore pixel-hq`; `mmux herdr trash` lists, `trash --empty --yes` deletes for good.
- Off ≠ revoke: approvals untouched. `<skin>` also takes a layout/mod name (bare name = layout; `mods/<n>` = mod).
- A running app follows the CLI live (ctl socket), like `use`.

## B. Pick or write a herdr theme

1. List: `mmux herdr list` (`*` = in use). Note: every `mmux herdr` verb except `check`/`import` first seeds the shipped defaults into the home (never overwrites).
2. Switch: `mmux herdr theme <name>` (live if the app runs, else next start) or palette `herdr theme <name>`.
3. Write `~/.config/mmux/herdr/themes/sunset.json` (4 base colors + exactly 16 ansi; panel tokens are derived, `colors` overrides by name):

```json
{
  "background": "#1d1a2b", "foreground": "#f2e9e4", "selection": "#4a4e69", "cursor": "#f4a261",
  "ansi": ["#22223b","#e76f51","#2a9d8f","#e9c46a","#457b9d","#b5838d","#8ecae6","#c9ada7",
           "#4a4e69","#f4a261","#52b69a","#ffd166","#6fa8dc","#e5989b","#a8dadc","#f2e9e4"],
  "colors": { "accent": "#f4a261", "chrome": "#16131f" }
}
```

4. `mmux herdr check` → `0 error(s)`, then `mmux app herdr theme sunset`.
- Names (one set for CLI, engine, check): `themes/*.json` + engine presets `graphite`, `ink`, `moss`, `paper` + mmux's `dracula`, `nightfall` (engine presets too: no file is written, and a layout's root `"theme": "dracula"` loads as is). A theme named like a layout (`themes/pixel-hq.json`) belongs to that layout; a layout's root `"theme"` key picks it.

## C. Write your own layout + mod

1. `layouts/<name>.json`: a tree of `row|column|block|stack` nodes. Minimal (checked with `mmux herdr check`):

```json
{
  "id": "root", "type": "column", "titlebar": "none", "traffic_lights": [12, 16],
  "theme": "sunset", "background": "canvas", "padding": 8, "gap": 8,
  "children": [
    { "id": "main", "type": "block", "radius": 10, "background": "background",
      "content": { "tab": "active",
        "pane": { "gap": 6, "radius": 8, "border": { "width": 1, "color": "border" },
                  "focus": { "width": 1, "color": "accent" } } } },
    { "id": "status", "type": "block", "size": { "px": 26 }, "content": { "mod": "hello-status" } }
  ]
}
```

2. `mods/hello-status/mod.json` = `{ "place": "none", "title": "Agent counts" }`; `mods/hello-status/main.js`:

```js
import { View } from "gpui-kit";
import { h_flex } from "gpui-base";
import { agents, theme } from "herdr";

export default class HelloStatus extends View {
  render(cx) {
    const t = theme(), a = agents();
    const n = (s) => a.filter((x) => x.status === s).length;
    return h_flex().size_full().px(12).gap(16).items_center().bg(t.chrome)
      .text_size(12).text_color(t.muted)
      .child(`${n("blocked")} need you`).child(`${n("working")} working`).child(`${n("done")} done`);
  }
}
```

3. Start from the shipped ones: `layouts/mmux.json` and `mods/*` in the home (seeded from `crates/mmux-herdr/defaults/`).
4. `mmux herdr check <layout>` / `mmux herdr check <mod-folder>`; then `mmux app herdr layout <name>`; after edits `mmux app herdr reload`.

## D. Keys and programs (herdr layouts)

- `keys.json` sections: `global`, `terminal`, `layout:<name>`, `mod:<name>` (terminal > layout > global). Key syntax `ctrl-shift-m`. Action: `"agent.next"`, `"cmd:arg"` (`"space.select:2"`, `"mod.open:hello-status"`), `"send:<text>"`, `"<mod>.<command>"`, `"terminal"` (pass through).

```json
{ "layout:focus": { "ctrl-shift-a": "agent.next", "ctrl-shift-m": "mod.open:hello-status" } }
```

- Re-read on change (next keypress). Every other key goes to the focused terminal. Ctrl+V = `terminal.paste_image`.
- `programs.json`: `{"programs": {"<key>": {"name","icon":"icons/x.svg","tint","tile","color","match":[…],"run":[argv]}}}`, merged field by field over the built-in table; `app=` in OSC 7501 picks the entry.

## E. Agent states and HP/SP (Pixel HQ desks)

1. State, from inside the pane (any machine, through ssh too): `printf '\e]7501;state=working;app=claude\a'` (states `working|blocked|idle|done`).
2. Numbers via labels: `hc label agent.context=42 agent.quota=65 agent.model=Opus` (in the pane; elsewhere `hc label <machine>/t3 …`; `k=` removes).
   - HP = `agent.context` % (green < 60, yellow 60–79, red ≥ 80); SP = `agent.quota` % left; `blocked` shows NEEDS YOU.
   - `hc` is a separate binary: `scripts/install.sh` copies it only when an `hc` sits next to the `mmux` it installs (source builds). Check `command -v hc`.
3. Exact states for Claude Code / Codex without editing anything: see the `mmux-agents` skill (`mmux agents hooks install`).

## F. mmux's own UI theme (layout off)

```toml
# ~/.config/mmux/config.toml
[theme]
name = "dracula"                  # graphite (default) | dracula | nightfall | paper | a file | a herdr theme name
# name = "themes/sunset.toml"     # mmux theme file (TOML) or herdr theme (.json); relative = config folder, ~ ok
# ghostty = "Night Owl"           # Ghostty theme: name (<config>/themes, ~/.config/ghostty/themes, Ghostty.app) or path
# auto = { light = "paper", dark = "graphite" }   # follow macOS appearance (needs both)

[theme.colors]                    # override interface tokens; unknown token = config error
fn = "#8be9fd"                    # term side insp line line2 fg muted faint hover sel add del
warn = "#ffb86c"                  # addfg delfg ok err warn kw fn text pop

[theme.status]                    # running | waiting | done | idle
waiting = "#ff5555"

[hosts.atlas]
color = "#ff8fb1"                 # pin a machine's color (else next palette slot)
```

Apply: `mmux app reload-config` (or `⌃S ⇧R`). Colors: `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()`.
- `name` lookup: built-in → path (has `/`, `~`, `.`, or ends `.toml`/`.json`) → `<config>/themes/<n>.toml|.json` → herdr home `themes/<n>.json` → herdr preset (`ink`, `moss`). A herdr JSON theme is named after its file.
- Mmux theme file (TOML): `name`, `appearance`, `inherits` (a built-in), `background`, `foreground`, `cursor`, `selection_bg`, `selection_fg`, `ansi = [16]`, `machine = [..]`, `[colors] <token> = "#hex"`.
- Editing the theme file reloads it. A broken one is a config error (toast `… sunset.toml 3:14 … Kept the last good config.`); the last good theme stays.

## Verify

1. `mmux herdr check` → `check: 0 error(s), 0 warning(s) (…)`.
2. `mmux herdr list` shows `* <layout>` and `* <theme>`.
3. In the app: the layout draws; JS/file errors toast as `herdr: <file>:<line>: <message>`.
4. Agent desk: run the printf in a pane, the desk/status flips within a frame.

## Common errors

| Symptom | Fix |
| --- | --- |
| `layouts/<n>.json has errors; not switching` | run `mmux herdr check <n>`, fix file:line |
| `layout X is part of skin Y, which is off` | `mmux herdr enable Y` (or `enable Y --use`) |
| `not removed (no terminal to ask on)` (exit 3) | show the person the rm list; after their yes: `rm <skin> --yes` |
| `… already in the home; move them away first` (restore) | a file of that name came back since; move it, then `restore` |
| `no theme "<n>" (have: …)` | name must be a themes/*.json, an engine preset or an mmux built-in (`mmux herdr list`) |
| `herdr: the engine is not running` toast | turn a layout on first: `herdr layout <name>` |
| `N file(s) differ from yours; nothing copied` | re-run `add`/`import` with `--force` |
| `not installed (no terminal to ask on …)` (exit 3) | show the person the audit; after their yes: `add … --approve` |
| `exec blocked for mod "x": …` toast, a layout panel stays empty | `mmux herdr audit <name>`, review, `mmux herdr approve <name>` |
| A key does nothing in a layout | not in keys.json → goes to the terminal; or a focused herdr input has all keys until you click a terminal |
| Not available in mmux toast | `session move`, `tab move/settle`, `pane pin`, `terminal search`, `app settings` have no mmux equivalent |
| Debug input/focus | launch with `MMUX_DEBUG_HERDR=1` |
