# herdr home file formats (as mmux reads them)

Sources: `harness/INVENTORY.md` §1–2, `crates/mmux-herdr/src/formats/*`, `crates/mmux-herdr/src/derive.rs`,
`docs/herdr.md`, `docs/hc.md`. Validate everything with `mmux herdr check [--strict] [layout|mod-folder…]`.

```text
~/.config/mmux/herdr/          ($MMUX_HERDR_HOME)
├─ layouts/<name>.json         window tree
├─ themes/<name>.json          4 base colors + 16 ansi (+ token overrides)
├─ mods/<name>/{mod.json,main.js,…}   views (Boa JS + gpui-kit style builders)
├─ keys.json                   chords → herdr actions
├─ programs.json               program table (icons, agent apps)
├─ picks.json     last explicit layout/theme choice (CLI + app; newest wins)
├─ settings.json  ("theme", look keys)   shared.json ("layout", mod shared state)
└─ icons/ fonts/
```

## 1. Theme `themes/<name>.json`

Required: `background`, `foreground`, `selection`, `ansi` (exactly 16). Optional: `cursor`, `colors{token: color}`.
Colors `#rgb | #rrggbb | #rrggbbaa`.

Panel tokens (derived from the base colors, OKLab mixes; `colors{}` replaces by name):
`background canvas chrome surface popover raised hover selected border input foreground muted dim accent
accent_foreground solid solid_foreground selection working blocked done idle unknown ansi0..ansi15`.

Cascade: layout `colors` > theme `colors{}` > derived. Presets: `graphite ink moss` (dark), `paper` (light).
Theme names everywhere (CLI, engine, check): `themes/*.json` files + the presets; mmux's `dracula`/`nightfall`
become `themes/<name>.json` the first time `mmux herdr theme` / `herdr theme` picks them.
Mapping to mmux tokens (used when converting): chrome→side, surface→insp, popover→pop, border→line,
input→line2, hover, selected→sel, muted, dim→faint, accent→fn, done→ok, blocked→err, working→warn.

## 2. Layout `layouts/<name>.json`

Node `type`: `block | row | column | stack`. Any node:

| key | shape |
| --- | --- |
| `id` | unique string (commands target it: `layout.toggle:<id>`) |
| `children` | nodes (row/column/stack) |
| `size` | `{"px": n}` or `{"weight": n}`; `min`/`max` px; `hidden` bool |
| `background` | color/token, `{"gradient": [c1, c2], "angle": deg}`, `{"image": path, "fit": "cover"\|"contain"}` |
| `border` `{width,color}` · `radius` px · `shadow` sm/md/lg · `padding` n or `[v,h]` · `gap` px |
| `divider` | `{width, color, hover?, active?}` (row/column) · `resizable` (default true) · `window_drag` |
| `floating` | `[{id, content:{mod,props}, edge: top/right/bottom/left, align: start/center/end, peek?}]` |

Block `content`:
1. `{"mod": "<folder>", "props": {…}}`
2. `{"tab": "active", "pane": PaneStyle}`: the active tab's real mmux panes
3. `{"terminal": "t7"}` · 4. `{"agent": "focused"}`

PaneStyle: `gap radius background border{width,color} focus{width,color} focus_lone lone veil(0..1) corners
header{content:{mod,props?}, height, position: top|bottom, reveal: always|hover, program_background}`
(a header mod gets props `{pane, terminal}`).

Stack: `"active": "<child id>"`, optional `"header": "<mod>" | "tabs"`.

Root-only: `titlebar: "none"`, `traffic_lights: [x,y]`, `window_blur`, `title`, `preview`, `terminal_menu`,
`link_handlers`, `toast` (mod name), `options{…}`. Look keys (root): `theme` (name or `{light, dark}`), `colors`,
`font`, `font_size`, `font_weight`, `ui_font`, `terminal_padding [v,h]`, `terminal_opacity`,
`terminal_line_height`, `terminal_cell_width`, `terminal_scroll_speed`.

Pixel HQ root, for reference: `theme:"pixel-hq"`, `toast:"company-toast"`, `background:"#11111b"`, `padding:8`,
`gap:8`, `colors:{accent:#89b4fa, chrome:#181825, canvas:#11111b, background:#1e1e2e, …}`, `terminal_padding:[16,14]`.

## 3. Mod `mods/<name>/`

`mod.json`: `place` (`"none"` for layout/overlay mods), `size`, `title`, `focusable`,
`palette: [{title, command, args?, group?, words?}]`, `overlay: {kind: dialog|popup|window, frame?: "none",
width, height, at?, offset?}`, `link_handlers: [{kind: file|url, pattern}]`.
Files: `main.js` (default-export a `View` subclass with `render(cx)`), extra `*.js`, assets, optional
`keys.json` fragment (merged into the home keys on install).

Imports: `gpui-kit` (`View`, `div`, `image`, …), `gpui-base` (`h_flex`, `v_flex`), `herdr`:

| live data (re-render on change) | actions |
| --- | --- |
| `agents()` `{address,pane,space,status,app,program,…}` | `run(name, args)`: herdr commands mmux maps (docs/herdr.md §5) |
| `panes()`, `terminals()` (rows of `hc ls --json` + `labels`) | `exec(cmd, args, {cwd, on, timeout})`, `hc(args)` |
| `spaces()`, `machines()`, `focused()` | `notify({title, body, level, action})`, `openOverlay`, `closeOverlay` |
| `theme()` (token → color), `settings()`, `keys()` | `shared(k)` / `setShared(k, v)`, `nextCommand()` |

During `mmux herdr check`, `checking()` is true and `exec`/`hc` are not run.

Capabilities are gated (mod review, [mod-review.md](mod-review.md)): `exec`, `hc`, `fetch` and `writeTextFile`
run only for a mod of an approved bundle (or mmux's unchanged seeded mods). Blocked: `exec`/`hc` resolve
`{code: 126, stderr: "<why>"}`, `fetch`/`writeTextFile` reject. Writing your own mod into the home: run
`mmux herdr approve <mod>` once it uses any of them (and again after each edit), or test with `mmux herdr check`.
Use literal commands/argv where you can: `mmux herdr audit` shows them verbatim; a capability passed as a value
(`helper(exec)`) shows as `dynamic` and has to be read by hand.

## 4. keys.json

```json
{
  "global":   { "alt-1": "space.select:1", "ctrl-shift-b": "layout.toggle:sidebar" },
  "terminal": { "ctrl-v": "terminal.paste_image" },
  "layout:pixel-hq": { "ctrl-shift-m": "mod.open:company-music" },
  "mod:tmux-prefix": { "ctrl-b": "tmux-prefix.send-prefix" }
}
```

Specificity terminal > layout > global. Values: `"cmd"`, `"cmd:arg"`, `"send:<text>"`, `"<mod>.<command>"`,
`"terminal"`, or `{"command", "args"}`. Common action names (shipped keys.json): `agent.next/prev`,
`app.palette`, `app.zoom_in/out/reset`, `layout.toggle`, `layout.switch`, `mod.open`, `pane.go/split/swap/zoom/close`,
`space.new/next/prev/rename/select`, `tab.new/next/prev/close/rename/select`, `terminal.copy/paste/paste_image`.
mmux maps them to its own commands (`mmux keys` lists each command with its herdr action names).

## 5. programs.json

```json
{ "programs": { "claude": { "name": "Claude Code", "icon": "icons/claude.svg", "run": ["claude"],
                            "match": ["claude-code"], "tint": false, "tile": "#1c1d21", "color": "#ffffff" } } }
```

Also `shells: [...]`, `interpreters: [...]`. Merged field by field over the built-in table.

## 6. hc (labels, send, machines)

| Command | Does |
| --- | --- |
| `hc ls [--json] [--on <machine>]` | panes of one daemon |
| `hc get [<addr>] [--json]` | one pane (default `$HC_TERMINAL_ID`) |
| `hc label [<addr>] k=v… [k=]` | set/remove labels (all or nothing) |
| `hc send <addr> <text>` | type text, then Enter |
| `hc machine ls/add/rename/rm` | edit `[hosts.*]` in config.toml (textual, comments kept) |

Addresses: `t<n>` (this machine; every pane has `HC_TERMINAL_ID=t<n>`, `MMUX_HERDR=1`), `<machine>/t<n>`,
`local/t<n>`, or a 26-char pane id. Exit: 0 ok · 1 error · 2 usage.
