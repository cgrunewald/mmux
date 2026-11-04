# herdr-app compatibility inventory for mmux

Target: run **Pixel HQ** (bnhan2710/pixel-hq@main, MIT) and herdr-app's shipped defaults (herdrdev/herdr-app@master, Apache-2.0) on a clean-room host.
Sources read: docs, `.d.ts`, JSON, and mod/layout JavaScript only. No herdr-app Rust (`crates/`, `src/`) was read.
Local copies of everything cited: `hsrc/` next to this file (`app/` = herdr-app, `px/` = pixel-hq, `ex/` = herdr-layout-examples).

Abbreviations:
- **AG** = `defaults/AGENTS.md` (line numbers from the 1511-line copy `herdr-AGENTS.md`)
- **HD** = `defaults/herdr.d.ts` (identical to `api/herdr.d.ts`)
- **GK** = `api/gpui-kit.d.ts` ("gpui-shell 0.7.1"; line numbers cited as `GK:L`)
- **CM** = `docs/commands.md` (generated table of every command and its args)
- Corpora in counts:
  1. **PX**: `px/mods/**/*.js` (16 files; excludes `opencode-status.js`, an OpenCode plugin, not a mod)
  2. **P0D**: shipped mods Pixel HQ reaches: `files`, `changes` (layout blocks), `menu`, `new-menu`, `machine-add`, `picker` (opened by PX), `worktree` (opened by menu/new-menu), `prompt`, `confirm` (opened by the host when a command lacks a name or needs a confirmation)
  3. **DEF**: every other `defaults/mods/**/*.js`
  4. **FRAME**: `defaults/frame/**` (the app's own Welcome / Palette / Settings / What's new / Feedback screens)
  5. **EX**: herdrdev/herdr-layout-examples
- Tiers: **P0** = Pixel HQ needs it (PX or P0D); **P1** = shipped default mods add it; **P2** = rest (frame screens, examples, unused).

---

## 1. File formats

All files live under the app home (`~/.config/herdr-app` or `$HERDR_APP_HOME`; HD `appHome()`). Invalid files: keep last good version, write reason to `<name>.error` (AG:55-57).

### 1.1 Theme: `themes/<name>.json` (AG:484-490)

```jsonc
{
  "background": "#rrggbb",   // terminal bg (required)
  "foreground": "#rrggbb",   // terminal fg (required)
  "selection":  "#rrggbb",   // (required)
  "cursor":     "#rrggbb",   // optional
  "ansi": ["#..", ... 16],   // exactly 16 (required)
  "colors": { "<token>": "#rrggbb", ... }  // optional panel-token overrides
}
```

- Panel tokens are **derived** from the 4 base colors + ansi; `colors` overrides by name. The derivation algorithm is NOT documented (see §7).
- Built-in presets: `graphite`, `ink`, `moss` (dark), `paper` (light) (AG:475). Shipped files: `atom-one-dark.json`, `win98.json`.
- A theme named like a layout (`themes/win98.json`) belongs to that layout (AG:488-490).
- Pixel HQ `themes/pixel-hq.json`: Catppuccin Mocha; bg `#1e1e2e`, fg `#cdd6f4`, selection `#585b70`, cursor `#89b4fa`, 16 ansi, no `colors`.
- `win98.json` `colors` uses tokens: background, foreground, surface, popover, raised, hover, border, input, muted, dim, accent, accent_foreground, **ring**, working, blocked, done, idle, unknown.

**Theme token set** (what `theme()` returns; AG:1406-1411, HD:370-375):
`background canvas chrome surface popover raised hover selected border input foreground muted dim accent accent_foreground solid solid_foreground selection working blocked done idle unknown ansi0..ansi15`
- Also seen in layout `colors` (not in the list): `terminal_foreground` (terminals.json, ex code/threads), `ring` (win98 theme).
- PX token reads (`t.<x>` counts): dim 122, foreground 89, muted 62, hover 49, blocked 30, border 24, accent 24, raised 20, chrome 19, surface 14, input 13, background 12, ansi1 12, ansi2 11, selected 10, popover 10, solid 9, solid_foreground 6, done 6, working 4, ansi3..6, idle, unknown.

### 1.2 Layout: `layouts/<name>.json` (AG:182-656)

Tree of nodes. Node `type`: `block` | `row` | `column` | `stack` (AG:261-271).

#### Keys on any node
| key | shape | source | notes |
|---|---|---|---|
| `id` | string, unique | AG:274 | commands target it (`layout.show {id}`) |
| `type` | `block`\|`row`\|`column`\|`stack` | AG:261 | |
| `children` | node[] | | row/column/stack |
| `size` | `{ "px": n }` \| `{ "weight": n }` | AG:274 | weight = share of what px siblings leave; px at zoom 1 |
| `min` / `max` | px | AG:275 | |
| `hidden` | bool | AG:275 | toggled by `layout.toggle/show/hide` |
| `background` | color \| `{ "gradient": [c1, c2], "angle": deg }` \| `{ "image": "path", "fit": "cover"\|"contain" }` | AG:276-278 | gradient used by ex/threads (`["#1d3b8f","#0e0e10"], angle 160`) |
| `border` | `{ "width": n, "color": c }` | AG:278 | PX sidebar/tabs/status: `1px #313244` |
| `radius` | px | AG:279 | |
| `shadow` | `"sm"`\|`"md"`\|`"lg"` | AG:279 | |
| `focus` | `{ "border": {...} }` | AG:279-280 | when focused pane is inside |
| `corners` | `{ "radii": [tl,tr,br,bl], "outside": color }` | AG:281-298 | row/column/stack; capped 13px; long list of disable rules |
| `padding` | `n` \| `[vertical, horizontal]` | AG:301 | |
| `gap` | px | AG:302 | row/column |
| `divider` | `{ "width", "color", "hover"?, "active"? }` | AG:302-306 | row/column |
| `resizable` | bool, default true | AG:303 | per row/column, not inherited |
| `movable` | bool, default true, **inherited** | AG:307-314 | pane drag grip |
| `floating` | floating-block[] | AG:315, 607-631 | |
| `window_drag` | bool | AG:316-318 | drag moves window, dbl-click maximizes; mod opts out with `cx.stop_propagation()` on mouse down |
| look keys (cascade; only root honored today, AG:530) | see 1.2.4 | AG:462-530 | |

#### Block `content` variants (AG:263-268)
1. `{ "mod": "<folder>", "props": {...} }`
2. `{ "terminal": "t7" }` (one core terminal)
3. `{ "agent": "focused" }` (the agent chosen by agent.focus/select/next/prev, else focused pane's agent, else first in nav order)
4. `{ "tab": "active", "pane": PaneStyle }` (the shown tab's split tree)

**PaneStyle** (`content.pane`, AG:532-605):
| key | shape | notes |
|---|---|---|
| `gap` | px | between panes |
| `radius` | px | |
| `background` | color | |
| `border` | `{width, color}` | |
| `focus` | `{width, color}` | replaces border while pane has keyboard (NB: flat `{width,color}`, not `{border:{}}`) |
| `focus_lone` | bool (default true) | false: keep regular border when 1 pane or zoomed |
| `lone` | bool (default false) | frame a tab's only pane too |
| `veil` | 0..1 | fade non-selected panes with theme `background` |
| `corners` | `{radii, outside}` | needs opaque solid tab-block bg matching `outside` |
| `header` | `{ "content": {mod, props?}, "height": px, "position": "top"\|"bottom", "reveal": "always"\|"hover", "program_background": bool }` | one mod copy per pane, props `{pane, terminal}` |

Pixel HQ `main` block: `pane: { header: {content:{mod:"company-pane"}, reveal:"always", height:40, position:"top"}, background:"#1e1e2e", border:{1,#313244}, focus:{1,#89b4fa}, radius:0, gap:8, lone:true }`. (RECIPE says radius 14; the JSON says 0. JSON wins.)

#### Stack (AG:270-271)
- `"active": "<child id>"` (one child shown), optional `"header"`: a mod name or `"tabs"` (plain built-in strip). Switched by `layout.select {stack, child}`. Pixel HQ: `panel-body` stack of `files`/`changes`, no header.

#### Floating blocks (AG:607-631)
`{ "id", "content": {mod, props}, "edge": "top"|"right"|"bottom"|"left", "align": "start"|"center"|"end", "peek"?: px }`
- 12px inset; sizes to content; draggable, springs to nearest edge/third, spot persisted; host draws frame (theme bg, border, radius, shadow, accent border while dragged, 5px above/below); mod reads `placement()`.
- Used by win98 (clippy) and ex/threads. Not Pixel HQ.

#### Root-only keys
| key | shape | source | Pixel HQ |
|---|---|---|---|
| `titlebar` | `"none"` | AG:319 | `"none"` |
| `traffic_lights` | `[x, y]` px | AG:320-321 | `[12, 16]` |
| `window_blur` | bool | AG:326-330 | |
| `title` | string (Settings name) | AG:331 | |
| `preview` | path (svg/png) | AG:332-335 | `layouts/pixel-hq.svg` |
| `terminal_menu` | mod name (default `menu`) | AG:336-339 | unset, so shipped `menu` is P0 |
| `link_handlers` | mod name[] | AG:340-342 | |
| `toast` | mod name (default `toast`) | AG:343-349 | `company-toast` |
| `options` | `{ key: {kind:"switch"\|"choice", label, description?, default, choices?:[{value,label}], set?: {value: {nodeId: patch}}} }` | AG:378-460 | main.json only |
| `cloned_from` | `{name, version}` | AG:240 | written by `layout.clone` |

#### Look keys (cascade: layout > settings.json; theme picker overrides both; AG:462-530)
`theme` (name or `{light, dark}`), `colors` ({token: color}), `font`, `font_size`, `font_weight` (100..900, default 500), `font_weight_bold` (default 700), `ui_font`, `terminal_padding` (`[v, h]` px), `terminal_opacity` (0..1), `terminal_line_height` (0.8..2), `terminal_cell_width` (0.8..2), `terminal_scroll_speed` (0.1..5).
- Pixel HQ root: `theme:"pixel-hq"`, `toast`, `background:"#11111b"`, `padding:8`, `gap:8`, `divider:{0,#00000000}`, `colors:{accent #89b4fa, chrome #181825, canvas #11111b, background #1e1e2e, surface #262637, raised #313244, border #ffffff14, hover #ffffff10, selected #ffffff14}`, `terminal_padding:[16,14]`, `terminal_opacity:1`.
- Font defaults: JetBrains Mono 14 / Geist (AG:510). Shipped fonts: JetBrains Mono, Geist Mono, Geist (AG:513).

#### Keys actually used across all 11 layouts (main, terminals, win98, pixel-hq, 7 examples)
`id type children size{px,weight} min max hidden background(+gradient) border radius padding gap divider{width,color,hover,active} resizable window_drag active floating{id,content,edge,align} corners content{mod,props,tab,pane{gap,radius,background,border,focus,focus_lone,lone,veil,corners,header{content,height,position,reveal,program_background}}}` and root `theme colors font font_size ui_font terminal_padding terminal_opacity titlebar traffic_lights preview toast options`.
Not used by any shipped/example layout: `shadow`, `focus` (node-level), `movable`, `window_blur`, `title`, `terminal_menu`, `link_handlers`, `peek`, content `{terminal}`/`{agent}`, stack `header`, background `{image}`.

#### State beside layouts
- Clicks (sizes, hidden, stack child, floating spots, theme picks, pane header/border look) persist in `layouts/.state/` (AG:254-256). Format undocumented; mmux may use its own.

### 1.3 `mod.json` (AG:1113-1171, plus examples)
| key | shape | source |
|---|---|---|
| `place` | `"right"\|"left"\|"top"\|"bottom"\|"none"` | AG:1119 (all shipped/PX mods use `"none"`) |
| `size` | px | AG:1119 |
| `title` | string | used by PX + defaults (e.g. "Engineering floor"); meaning undocumented (likely display name) |
| `focusable` | bool | AG:1123 |
| `palette` | `[{title, command, args?, group?, words?}]` | AG:1129-1136 |
| `overlay` | `{ kind?: "dialog"\|"popup"\|"window", frame?: "none", width?: px\|≤1 share, height?, at?: "top"\|..., offset?: px }` | defaults for `mod.open`/`openOverlay`; `at:"top"`+`offset` only by example (picker: `{kind:"popup",at:"top",offset:40,width:640,height:0.8}`) |
| `link_handlers` | `[{kind:"file"\|"url", pattern: rust-regex}]` | AG:1175-1187 |

Pixel HQ overlays: `company-hotkeys` `{dialog, frame none, 720x600}`, `company-music` `{dialog, none, 560x580}`, `company-switcher` `{dialog, none, 600x380}`, `company-toast` `{frame:"none"}`.

Mod folder files: `main.js` (view), `link.js` (exports `handleLink`), `mod.json`, extra `*.js` modules, `*.svg`/png assets, optional `fonts/*.ttf|otf`, optional `keys.json` fragment (AG:1115-1121, 515-517, 679).

### 1.4 `settings.json` keys (AG:933-1066)
- Look-affecting: `zoom` (0.5..3), `theme` (name or `{light,dark}`), `colors`, `appearance` (`light`|`dark`), `font`, `font_size`, `font_weight`, `font_weight_bold`, `ui_font`, `font_ligatures`, `terminal_line_height`, `terminal_cell_width`, `terminal_scroll_speed`, `minimum_contrast` (1..21), `pane_scrollbars`, `terminal_rtl`, `layouts.<layout>.<option>` (layout options choices).
- Other: `sounds {enabled, done, blocked}`, `core`, `wsl`, `worktrees {directory}`, `option_as_alt`, `clipboard_write`, `copy_on_select`, `telemetry`.
- `settings()` in mods = merged look + zoom + sounds (+ `dark`, `wsl`). Fields read by P0 code: `zoom`, `font_family`, `font_size`, `wsl`. Exact key list of `settings()` is NOT enumerated in HD (`Record<string, unknown>`).

### 1.5 `programs.json` (AG:1068-1111; shipped `defaults/programs.json`, 124 entries)
```jsonc
{ "shells": ["zsh", ...], "interpreters": ["node", "python3", ...],
  "programs": { "<key>": { "name", "icon": "icons/x.svg", "tint": bool, "tile": "#..", "color": "#..", "match": [..], "run": [argv] } } }
```
- Merged field-by-field over the built-in table. Feeds `Program` on panes/agents/terminals and `knownAgents()`. Icons ship in `icons/` (`svg(program.icon)` in PX).

### 1.6 `keys.json` (AG:712-763; shipped `keys.json`, `keys.macos.json`)
- Sections: `global`, `terminal`, `layout:<name>`, `mod:<name>`; specificity terminal > layout > global.
- Action strings: `"cmd"`, `"cmd:firstArgValue"`, `"send:<text>"`, `"<mod>.<command>"` (to that mod's `nextCommand()`), `"terminal"` (pass key through), or object `{command, args}`.
- Key syntax: `ctrl-shift-t`, `cmd-alt-]` (GPUI keystroke spelling).
- ex/tmux-prefix ships a `keys.json` fragment: `{"global":{"ctrl-b":"mod.open:tmux-prefix"},"mod:tmux-prefix":{"ctrl-b":"tmux-prefix.send-prefix"}}`.

### 1.7 Other files (AG:78-96)
`view.json`, `shared.json` (mod shared state, atomic, latest wins), `data/`, `seen.json`, `installed.json`, `window.json`, `windows.json`, `layouts/.state/`, `AGENTS.local.md`, `icons/`, `frame/`. Pixel HQ also writes its own `pond-agents.json`, `pond-figures/` under app home.

---

## 2. The `herdr` module (HD, verbatim signatures; doc comments trimmed)

### 2.1 Live data (mods re-render when these change, AG:1265-1267)
```ts
export function machines(): { name: string | null; layout: "loading" | "ready" | "unavailable" }[];
export function spaces(): SpaceInfo[];             // SpaceInfo {id,index,name,named,folder,machine,branch,active,status,tabs:TabInfo[]}
export function agents(): AgentInfo[];             // {address,pane,space,space_name,tab,tab_index,tab_name,status,since,app,program,title,pane_name,seq,pinned,focused}
export function panes(): PaneInfo[];               // {pane,terminal,mod?,tab,title,name,cwd,branch,status,app,program,focused,zoomed,movable,scroll?,program_background}
export function terminals(): (Record<string, any> & TerminalSelectionState)[]; // `hc ls --json` rows + status, report, program, selection
export function terminalRows(terminal: string, from: number, count: number): { total: number; rows: { cells: { text: string; wide: boolean }[]; wrapped: boolean }[] } | null;
export function focused(): ({ space: string; tab: string; pane: string | null; terminal: string | null; shown: string | null; agent: string | null; cwd: string | null } & TerminalSelectionState) | null;
export function layout(): unknown;                 // the layout tree as written + saved clicks
export function layoutOptions(): Record<string, boolean | string>;
export function layouts(): string[];
export function commands(): { name: string; args: { name: string; required: boolean }[]; about: string }[];
export function window(): { platform: "linux" | "macos" | "windows"; titlebar: "system" | "none"; buttons: boolean; maximized: boolean; fullscreen: boolean; active: boolean; visible: boolean } | null;
export function placement(): { edge: "top" | "right" | "bottom" | "left"; align: "start" | "center" | "end"; vertical: boolean; hovered: boolean; dragging: boolean } | null;
export function theme(): Record<string, string>;
export function themes(): { name: string; light: boolean; colors: Record<string, string> }[];
export function fonts(): string[];
export function settings(): Record<string, unknown>;
export function keys(): { section: string; keys: string; action: string }[];
export function updates(): { app: { version: string; ready: string | null; updates: boolean }; notes: {...}[]; core: { version: string | null; managed: string | null; ready: string | null; updating: boolean; error: string | null }; checked: number | null; checks: boolean; checking: boolean };
export function telemetry(): { enabled; setting; off_because; sends; endpoint; draft; queued; last_sent } | null;
```
Types (verbatim from HD): `type Status = "working" | "blocked" | "done" | "idle"`; `interface Program { key: string; name: string; icon: string | null; tint: boolean; tile: string | null; color: string | null; shell: boolean; agent: boolean }`; `interface TabInfo { id; index; name; named; active; status: Status | null; panes: number; zoomed; settled; settled_at: number | null; changed_at: number | null; working_since: number | null }`; `interface PaneScroll { total; offset; len; from_bottom }`; `interface TerminalCell { row; col }`; `TerminalSelectionState { selection: {start: TerminalCell; end: TerminalCell} | null }`.

`terminals()` fields read by P0 code: `address`, `state` (`"live"`), `name`, `status`, `program`, `parent`, `machine`, **`labels`** (arbitrary core labels: `agent.context`, `agent.quota`, `agent.model`, `agent.effort`, `agent.threads`, `agent.jobs`, `claude.*`, `codex.*`, `agy.*`, `herdr.pinned`). Pixel HQ's HP/SP vitals depend on labels written by its own scripts via `hc label`.

### 2.2 State
```ts
export function props(): any;                       // this copy's props (layout/overlay); overlay mods get props().overlay
export function shared(key: string): unknown;       // persisted in shared.json; readable by all mods
export function setShared(key: string, value: unknown): null; // re-renders every mod
export function nextCommand(): Promise<string>;     // "<mod>.<command>" deliveries, "focus" for focusable mods
export function setAgentOrder(addresses: string[]): null;
// globals (GK): localStorage / sessionStorage: Storage (per mod+props, AG:1270-1271, 1489)
```
Shared keys used by P0: `pixel-hq.music`, `pixel-hq.updating`, `pixel-hq.names`, `pixel-hq.new-version`, `pixel-hq.updated`, `pixel-hq.today`, `pixel-hq.musicbox.hidden`, `pixel-hq.dismissed-version`, `space.colors`, `sidebar.width`, `sidebar.collapsed`, `agents.sort`, `workspace.panels`, plus `shared("layout")` = current layout name (AG:185).

### 2.3 Actions / machine / files / UI
```ts
export function run(name: string, args?: Record<string, unknown>): null;
export function exec(command: string, args?: string[], options?: { cwd?: string; on?: string | null; timeout?: number }): Promise<ExecResult>; // {code, stdout, stderr}; 8 MiB; timeout default 30000, cap 600000
export function hc(args: string[]): Promise<ExecResult>;
export function home(): string;
export function appHome(): string;
export function checking(): boolean;
export function readTextFile(path: string, options?: { on?: string | null }): Promise<string | null>; // ≤1 MiB
export function writeTextFile(path: string, text: string, expected: string | null): Promise<null>;  // CAS write, atomic
export function watchFolder(path: string): FolderWatch;  // Promise<string[]> & { cancel(): void }
export function knownAgents(options?: { on?: string | null }): Promise<(Program & { run: string[]; installed: boolean })[]>;
export function pickFolder(options?: { prompt?: string }): Promise<string | null>;
export function pickFiles(options?: { prompt?: string; multiple?: boolean }): Promise<string[] | null>;
export function playSound(sound: string): null;
export function openOverlay(spec: OverlaySpec): string;
  // OverlaySpec { mod?; props?; layout?; kind?: "dialog"|"popup"|"window"; modal?; frame?: "none"; key?; keep?; width?; height?; at?: "pointer" | {x, y} }
export function closeOverlay(id: string): null;
export function notify(n: { title: string; body?: string; level?: "info" | "success" | "warning" | "error"; timeout?: number; icon?: string; action?: { name: string; args?: Record<string, unknown> } }): string;
export function setWindowTitle(title: string | null): null;
export function setBadge(text: string | null): null;
export function presentUpdateNotes(versions: string[]): null;
// frame-only: feedbackPreview, feedbackPasteImage, feedbackPickImages, feedbackAttachImages, feedbackClearImages, sendFeedback
// link.js: export type HandleLink = (click: LinkClick) => "handled" | "pass" | Promise<"handled" | "pass">;
```
Undocumented imports seen: `unavailableLayoutOptions` (frame/settings only). `window as win` / `window as appWindow` are aliases of `window`.

Host-driven mod contracts (props the host passes):
| mod role | props | source |
|---|---|---|
| pane header | `{pane, terminal}` | AG:574-575 |
| terminal menu (`menu`) | `{tab: "pane", target: {pane, terminal}, overlay}`; PX also opens it with `{tab:"space", target:{id}}` / `{tab:"tab", target:{id, space}}` | AG:356-357, HD:517-520 |
| toast | `{title, body, level, icon, action, timeout, overlay}` (+ `fit` read by shipped toast) | AG:343-349 |
| prompt (host asks for a missing name) | `{title, hint, value, command:{name,args}, overlay}`; runs `run(command.name, {...args, name})` | prompt/main.js |
| confirm | `{title, detail, command:{name,args}, overlay}` | confirm/main.js |
| worktree | `{space, folder?, action:"new"\|"open"\|"remove"}` or `{branch, tab?, argv?}` | AG:1161-1170 |
| any overlay | `props().overlay` = id | HD:473 |

### 2.4 `run()` command names
Full table with args, usage counts and tiers is §3b (from CM). Also:
- `"<mod>.<command>"` → that mod's `nextCommand()` (PX: `company-agents.update`, `company-agents.changelog`, `hire`, ...).
- keys.json-only pseudo-actions: `send:<text>`, `terminal`.
- `herdr-app do` returns `{space, tab, terminal}` / `{pane, terminal}` / `{error}` (AG:930-931); `run()` in mods returns `null`.
- Commands missing a required name "ask the person" (host opens `prompt`/`confirm`), AG:916-918.

---

## 3. Usage matrix

Format `calls/files`: call sites (regex `name(` in files importing it from "herdr") / files importing it.

### 3a. herdr exports (call sites / importing files)

| export | PX | P0D | DEF | FRAME | EX | tier |
|---|---|---|---|---|---|---|
| `agents` | 13/4 | 1/1 | 11/8 | 0/0 | 10/7 | **P0** |
| `appHome` | 33/9 | 1/1 | 0/0 | 5/3 | 0/0 | **P0** |
| `checking` | 5/3 | 0/0 | 3/3 | 0/0 | 0/0 | **P0** |
| `closeOverlay` | 21/6 | 13/7 | 20/10 | 7/5 | 2/2 | **P0** |
| `commands` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `exec` | 49/6 | 17/5 | 13/5 | 1/1 | 22/7 | **P0** |
| `feedbackAttachImages` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `feedbackClearImages` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `feedbackPasteImage` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `feedbackPickImages` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `feedbackPreview` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `focused` | 5/2 | 2/2 | 2/2 | 0/0 | 4/4 | **P0** |
| `fonts` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `hc` | 8/2 | 3/2 | 6/4 | 3/2 | 2/2 | **P0** |
| `home` | 1/1 | 4/2 | 7/7 | 0/0 | 1/1 | **P0** |
| `keys` | 3/2 | 2/2 | 4/4 | 2/2 | 0/0 | **P0** |
| `knownAgents` | 1/2 | 1/1 | 0/0 | 0/0 | 0/0 | **P0** |
| `layout` | 8/6 | 0/0 | 13/11 | 3/2 | 3/3 | **P0** |
| `layoutOptions` | 0/0 | 0/0 | 4/4 | 1/1 | 0/0 | **P1** |
| `layouts` | 0/0 | 0/0 | 1/1 | 2/2 | 0/0 | **P1** |
| `machines` | 4/1 | 0/0 | 7/3 | 0/0 | 0/0 | **P0** |
| `nextCommand` | 2/2 | 0/0 | 1/1 | 0/0 | 1/1 | **P0** |
| `notify` | 6/2 | 0/0 | 0/0 | 1/1 | 0/0 | **P0** |
| `openOverlay` | 13/4 | 3/3 | 21/12 | 1/1 | 3/2 | **P0** |
| `panes` | 13/5 | 10/5 | 18/14 | 0/0 | 11/9 | **P0** |
| `pickFiles` | 0/0 | 0/0 | 0/0 | 0/0 | 0/0 | **P2** |
| `pickFolder` | 0/0 | 0/0 | 0/0 | 0/0 | 0/0 | **P2** |
| `placement` | 0/0 | 0/0 | 1/1 | 0/0 | 0/0 | **P1** |
| `playSound` | 0/0 | 0/0 | 1/1 | 2/1 | 0/0 | **P1** |
| `presentUpdateNotes` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `props` | 37/8 | 33/9 | 32/15 | 11/5 | 15/9 | **P0** |
| `readTextFile` | 16/8 | 5/4 | 0/0 | 4/2 | 3/3 | **P0** |
| `run` | 62/11 | 14/6 | 114/24 | 21/3 | 29/12 | **P0** |
| `sendFeedback` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `setAgentOrder` | 1/1 | 0/0 | 2/2 | 0/0 | 5/5 | **P0** |
| `setBadge` | 1/1 | 0/0 | 0/0 | 0/0 | 0/0 | **P0** |
| `setShared` | 53/8 | 2/2 | 42/15 | 3/1 | 7/4 | **P0** |
| `setWindowTitle` | 0/0 | 0/0 | 0/0 | 0/0 | 0/0 | **P2** |
| `settings` | 9/4 | 5/3 | 10/5 | 8/5 | 2/2 | **P0** |
| `shared` | 71/9 | 3/2 | 62/17 | 8/3 | 13/4 | **P0** |
| `spaces` | 26/6 | 11/6 | 29/14 | 2/1 | 31/11 | **P0** |
| `telemetry` | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `terminalRows` | 0/0 | 0/0 | 0/0 | 0/0 | 0/0 | **P2** |
| `terminals` | 5/1 | 3/3 | 7/4 | 0/0 | 1/1 | **P0** |
| `theme` | 11/10 | 11/9 | 14/13 | 5/5 | 5/5 | **P0** |
| `themes` | 0/0 | 0/0 | 0/0 | 2/2 | 0/0 | **P2** |
| `unavailableLayoutOptions` (undocumented: not in herdr.d.ts) | 0/0 | 0/0 | 0/0 | 1/1 | 0/0 | **P2** |
| `updates` | 1/1 | 0/0 | 3/3 | 6/2 | 0/0 | **P0** |
| `watchFolder` | 1/1 | 2/2 | 4/2 | 0/0 | 0/0 | **P0** |
| `window` | 29/8 | 9/4 | 22/13 | 4/2 | 0/0 | **P0** |
| `writeTextFile` | 7/7 | 0/0 | 0/0 | 2/2 | 0/0 | **P0** |

### 3b. Commands

Counts are literal `run("x", …)` sites plus `{command|name: "x"}` objects (notify actions, palette entries, prompt props). `menu` = item of the shipped `menu` mod (P0: Pixel HQ opens it). `key` = bound in shipped `keys.macos.json`.

| command | args (`?` optional; docs/commands.md) | PX | P0D | DEF | FRAME | EX | menu | key | tier |
|---|---|---|---|---|---|---|---|---|---|
| `space.new` | `{name?, folder?, tab?, argv?, task?, machine?, focus?}` | 3 | 4 | 12 | 1 | 1 | y | y | **P0** |
| `space.close` | `{id?, confirmed?}` | 0 | 1 | 0 | 0 | 0 | y |  | **P0** |
| `space.rename` | `{id?, name?}` | 0 | 0 | 2 | 0 | 0 | y | y | **P0** |
| `space.move` | `{id, index}` | 2 | 0 | 4 | 0 | 0 |  |  | **P0** |
| `tab.new` | `{name?, space?, folder?, argv?, task?, mod?, props?, focus?}` | 2 | 3 | 5 | 0 | 1 | y | y | **P0** |
| `tab.close` | `{id?, confirmed?}` | 1 | 1 | 2 | 0 | 0 | y | y | **P0** |
| `tab.rename` | `{id?, name?}` | 1 | 0 | 4 | 0 | 0 | y | y | **P0** |
| `tab.move` | `{id?, index?, by?}` | 1 | 0 | 2 | 0 | 0 |  |  | **P0** |
| `pane.split` | `{direction, pane?, argv?, mod?, props?}` | 0 | 0 | 0 | 0 | 1 | y | y | **P0** |
| `pane.close` | `{pane?}` | 0 | 0 | 1 | 0 | 0 | y | y | **P0** |
| `terminal.open` | `{argv?, folder?, place?, name?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.keep` | `{terminal, place?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.park` | `{terminal}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.right_click` | `{to, terminal?}` | 0 | 0 | 0 | 0 | 0 | y |  | **P0** |
| `terminal.pin` | `{terminal, pinned}` | 2 | 0 | 3 | 0 | 0 |  |  | **P0** |
| `terminal.kill` | `{terminal}` | 0 | 0 | 1 | 0 | 0 |  |  | **P1** |
| `space.select` | `{index?, id?}` | 6 | 1 | 7 | 0 | 1 |  | y | **P0** |
| `space.next` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `space.prev` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `tab.select` | `{index?, id?}` | 2 | 1 | 4 | 0 | 1 |  | y | **P0** |
| `tab.settle` | `{id?}` | 0 | 0 | 3 | 0 | 1 |  |  | **P1** |
| `tab.unsettle` | `{id?}` | 0 | 0 | 0 | 0 | 1 |  |  | **P2** |
| `tab.next` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0** (PX: dynamic `run(e.delta.y>0?"tab.prev":"tab.next")` in company-tabs wheel) |
| `tab.prev` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0** (PX: dynamic `run(e.delta.y>0?"tab.prev":"tab.next")` in company-tabs wheel) |
| `pane.zoom` | `{pane?}` | 0 | 0 | 3 | 0 | 1 | y | y | **P0** |
| `pane.rename` | `{pane?, name?}` | 0 | 0 | 0 | 0 | 0 | y |  | **P0** |
| `pane.focus` | `{pane?, terminal?}` | 8 | 0 | 9 | 0 | 1 |  |  | **P0** |
| `pane.go` | `{direction}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `pane.resize` | `{direction, pane?, px?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `pane.swap` | `{direction?, pane?, target?}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `terminal.peek` | `{terminal}` | 1 | 0 | 1 | 0 | 0 |  |  | **P0** |
| `terminal.show` | `{terminal?, pane?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.select_all` | `{terminal?}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `terminal.select` | `{terminal?, at?, to?, mode?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.adjust_selection` | `{terminal?, direction}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.clear_selection` | `{terminal?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.copy` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `terminal.scroll` | `{lines?, pages?, to?, terminal?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.send_key` | `{keys, terminal?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `terminal.paste` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `terminal.paste_image` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `terminal.search` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `agent.focus` | `{terminal}` | 3 | 0 | 3 | 0 | 6 |  |  | **P0** |
| `agent.next` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `agent.prev` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `agent.select` | `{index}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `layout.switch` | `{name?}` | 0 | 0 | 2 | 2 | 1 |  | y | **P0-keys** |
| `layout.clone` | `{name, as?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `mod.clone` | `{name, as?}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `layout.set` | `{layout}` | 0 | 0 | 2 | 0 | 0 |  |  | **P1** |
| `layout.toggle` | `{id}` | 0 | 0 | 0 | 0 | 2 |  | y | **P0-keys** |
| `layout.show` | `{id}` | 2 | 0 | 7 | 1 | 1 |  |  | **P0** |
| `layout.hide` | `{id}` | 2 | 0 | 7 | 1 | 0 |  |  | **P0** |
| `layout.resize` | `{id, px?, weight?}` | 3 | 0 | 5 | 0 | 0 |  |  | **P0** |
| `layout.select` | `{stack, child}` | 2 | 0 | 3 | 1 | 2 |  |  | **P0** |
| `layout.reset` | `{name?}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `mod.open` | `{name}` | 9 | 0 | 3 | 3 | 2 |  | y | **P0** |
| `overlay.close` | `{id?}` | 1 | 0 | 0 | 0 | 0 |  |  | **P0** |
| `app.help` | `{}` | 0 | 0 | 1 | 0 | 1 | y | y | **P0** |
| `app.welcome` | `{}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `app.whats_new` | `{}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `app.feedback` | `{message?, from?}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `app.palette` | `{}` | 1 | 0 | 3 | 0 | 0 |  | y | **P0** |
| `app.settings` | `{section?}` | 2 | 0 | 5 | 0 | 1 |  | y | **P0** |
| `app.check_updates` | `{}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `app.update_core` | `{}` | 0 | 0 | 0 | 2 | 0 |  |  | **P2** |
| `app.reset` | `{}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `app.theme` | `{name}` | 0 | 0 | 0 | 2 | 0 | y |  | **P0** |
| `app.zoom_in` | `{}` | 0 | 0 | 0 | 1 | 0 |  | y | **P0-keys** |
| `app.zoom_out` | `{}` | 0 | 0 | 0 | 1 | 0 |  | y | **P0-keys** |
| `app.zoom_reset` | `{}` | 0 | 0 | 0 | 1 | 0 |  | y | **P0-keys** |
| `app.update` | `{}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `app.restart` | `{}` | 0 | 0 | 0 | 1 | 0 |  |  | **P2** |
| `app.quit` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `app.hide` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `app.hide_others` | `{}` | 0 | 0 | 0 | 0 | 0 |  | y | **P0-keys** |
| `app.show_all` | `{}` | 0 | 0 | 0 | 0 | 0 |  |  | **P2** |
| `window.close` | `{}` | 1 | 0 | 3 | 0 | 1 |  |  | **P0** |
| `window.minimize` | `{}` | 1 | 0 | 2 | 0 | 1 |  | y | **P0** |
| `window.maximize` | `{}` | 1 | 0 | 2 | 0 | 1 |  |  | **P0** |
| `company-agents.changelog` | `(mod command, via nextCommand)` | 1 | 0 | 0 | 0 | 0 |  |  | **P0** |
| `company-agents.update` | `(mod command, via nextCommand)` | 3 | 0 | 0 | 0 | 0 |  |  | **P0** |

### 3c. P0 summary (what Pixel HQ + the shipped mods it reaches need)
1. **herdr exports (31)**: agents, appHome, checking, closeOverlay, exec, focused, hc, home, keys, knownAgents, layout, machines, nextCommand, notify, openOverlay, panes, props, readTextFile, run, setAgentOrder, setBadge, setShared, settings, shared, spaces, terminals, theme, updates, watchFolder, window, writeTextFile.
2. **P1 adds (defaults only)**: layoutOptions, layouts, placement, playSound (+ the `appWindow` alias).
3. **P2**: commands, fonts, themes, telemetry, presentUpdateNotes, feedback*, sendFeedback, pickFiles, pickFolder, setWindowTitle, terminalRows, unavailableLayoutOptions.
4. **Commands**: 34 P0 + 19 P0-keys (needed for default keybindings) + 3 P1 + 24 P2; see table.
5. **Dynamic `run()` sites** (command from a variable, not counted above): PX `company-pane` (button table), `company-toast` (`p.action.name`), `company-tabs` (tab.prev/next on wheel); DEF `menu` (item table, listed in the `menu` column), `pane`, `sheet-pane`, `terminals-bar`, `terminals-pane`, `sheet-tabs` (layout.show/hide, tab.prev/next), `peek` (pane.focus / terminal.keep), `prompt`/`confirm`/`toast`/`win98` (props-driven).

---

## 4. gpui-kit surface actually used

### 4.1 Module exports imported (references in importing files)
| module | name | PX | P0D | DEF | FRAME | EX | declaration |
|---|---|---|---|---|---|---|---|
| gpui-kit | `View` | 10 | 9 | 15 | 5 | 15 | `export abstract class View` (GK:557) |
| gpui-kit | `div` | 502 | 101 | 281 | 146 | 230 | `export function div(): NativeElement;` (GK:20323) |
| gpui-kit | `svg` | 30 | 12 | 66 | 14 | 28 | `export function svg(path: string): NativeElement;` tinted by text color (GK:20333) |
| gpui-kit | `image` | 5 | 1 | 26 | 8 | 9 | `export function image(path: string): NativeElement;` full color; SVG/PNG/JPEG/GIF/WebP (GK:20342) |
| gpui-kit | `Background` | 0 | 0 | 2 | 0 | 0 | `Background.linear_gradient(angle, from, to)`, `.checkerboard(color, size)` (GK:20449) |
| gpui-kit | `PathBuilder` | 0 | 0 | 1 | 0 | 0 | `move_to/line_to/fill/build` + `window.paint_path(path, bg)` (GK:20429, 20534) |
| gpui-base | `h_flex` | 163 | 34 | 144 | 55 | 102 | `export function h_flex(): NativeElement;` (GK:20749) |
| gpui-base | `v_flex` | 82 | 23 | 70 | 54 | 44 | `export function v_flex(): NativeElement;` (GK:20751) |
| gpui-base | `InputState` | 9 | 5 | 1 | 4 | 0 | `new: (options?: { placeholder?: string; value?: string }) => InputState` (GK:21503) |
| gpui-base | `Input` | 8 | 6 | 1 | 4 | 0 | `{ new: (state: InputState) => NativeElement }` (GK:21508) |
| gpui-base | `TextView` | 1 | 1 | 0 | 0 | 0 | `{ html(id, html): TextViewElement; markdown(id, markdown): TextViewElement }` (GK:20799) |
| gpui-base | `ScrollHandle` | 1 | 0 | 5 | 0 | 0 | `{ new: () => ScrollHandle }`; `scroll_to_item(i)`, `offset()`, `content_size()`, `viewport_size()` (GK:21406-21417) |
| gpui-base | `Scrollbar` | 0 | 3 | 1 | 3 | 0 | `{ new(id); horizontal(id); vertical(id) }` (GK:21302) |
| gpui-base | `v_virtual_list` | 0 | 1 | 0 | 0 | 0 | `(id, item_count, item_sizes: number \| number[], get_key, render: (range, cx) => Element[]) => NativeElement` (GK:21368) |
| gpui-base | `EditorState` / `Editor` | 0 | 1 | 0 | 0 | 2 | HERDR addition: `EditorState.new({language, value, font_family, font_size, line_numbers, folding, readonly, soft_wrap, tab_size, hard_tabs, syntax})`, `Editor.new(state)` (GK:21577-21634) |
| gpui-base | `Button` | 0 | 0 | 1 | 0 | 0 | `ComponentType` `{ new: (id) => NativeElement }` (GK:20754) |
| gpui-base | `Popup`, `Textarea`/`TextareaState` | 0 | 0 | 0 | 1-2 | 0 | frame only |

`InputState` methods used: `new`, `on("change"|"submit"|"focus"|"blur", (e, cx) => …)`, `value()`, `set_value(s)`, `focus()`, `blur()`, `replace(text)`, `set_selected_range({start,end})`, `release()` (GK:21461-21502).

### 4.2 Builder / context methods (call counts; regex `\.name(` over all code, matched to GK declarations)
`~` marks names that collide with JS builtins or mod-local helpers, so counts over-estimate. P0 = PX + P0D columns.

#### Context / tasks / timers

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `notify` | 148 | 44 | 101 | 48 | 36 | Context | `notify(target?: Entity): void;` (L302) |
| `stop_propagation` | 45 | 7 | 52 | 22 | 8 | Context | `stop_propagation(): void;` (L323) |
| `spawn` | 30 | 18 | 16 | 12 | 14 | Context | `spawn(body: (cx: AsyncContext) => unknown, opts?: import("gpui-shell").TaskOptions): Task;` (L387) |
| `every` ~cx.timer.every + Array.every | 21 | 3 | 19 | 3 | 10 | Timer | `every(ms: number, handler: (cx: AsyncContext) => void, opts?: import("gpui-shell").TaskOptions): Task;` (L20677) |
| `after` | 14 | 4 | 9 | 3 | 1 | Timer | `after(ms: number, handler: (cx: AsyncContext) => void, opts?: import("gpui-shell").TaskOptions): Task;` (L20672) |
| `focus_handle` | 3 | 8 | 4 | 5 | 5 | Context | `focus_handle(): FocusHandle;` (L365) |
| `write_to_clipboard` | 4 | 2 | 3 | 2 | 0 | Context | `write_to_clipboard(text: string): void;` (L351) |
| `sleep` | 3 | 5 | 0 | 0 | 0 | Context | `sleep(ms?: number): Promise<void>;` (L390) |
| `bind_keys` | 2 | 0 | 1 | 0 | 0 | Context | `bind_keys(bindings: KeyBinding[]): number;` (L314) |

#### Storage (localStorage)

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `setItem` | 22 | 0 | 14 | 1 | 2 | Storage | `setItem(key: string, value: string): void;` (L20647) |
| `getItem` | 16 | 0 | 12 | 1 | 2 | Storage | `getItem(key: string): string \| null;` (L20645) |
| `removeItem` | 6 | 0 | 2 | 0 | 0 | Storage | `removeItem(key: string): void;` (L20649) |
| `clear` | 3 | 0 | 2 | 0 | 0 | Storage | `clear(): void;` (L20651) |
| `flush` | 2 | 0 | 0 | 0 | 0 | Storage | `flush(): Promise<void>;` (L20661) |

#### Events

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `on_click` | 101 | 20 | 84 | 28 | 27 | NativeElement | `on_click(handler: (event: ClickEvent, cx: Context) => void): Self;` (L736) |
| `hover` | 79 | 17 | 60 | 24 | 17 | NativeElement | `hover(declare: (el: NativeElement) => NativeElement \| void): Self;` (L1316) |
| `cursor_pointer` | 84 | 18 | 31 | 27 | 19 | NativeElement | `cursor_pointer(): Self;` (L2936) |
| `tooltip` | 53 | 0 | 35 | 4 | 0 | NativeElement | `tooltip(text: string): Self;` (L989) |
| `on_mouse_down` | 24 | 1 | 40 | 14 | 3 | NativeElement | `on_mouse_down(button: MouseButton, handler: (event: MouseButtonEvent, cx: Context) => void, ): Self;` (L787) |
| `on_key_down` | 5 | 9 | 5 | 5 | 5 | NativeElement | `on_key_down(handler: (event: KeyEvent, cx: Context) => void): Self;` (L771) |
| `track_focus` | 4 | 9 | 5 | 5 | 5 | NativeElement | `track_focus(handle: FocusHandle): Self;` (L1067) |
| `on_mouse_up` | 7 | 0 | 10 | 0 | 0 | NativeElement | `on_mouse_up(button: MouseButton, handler: (event: MouseButtonEvent, cx: Context) => void, ): Self;` (L792) |
| `on_size_change` | 3 | 1 | 7 | 2 | 0 | NativeElement | `on_size_change(handler: (size: { width: number; height: number }, cx: Context) => void): Self;` (L748) |
| `on_hover` | 3 | 0 | 6 | 0 | 1 | NativeElement | `on_hover(handler: (hovered: boolean, cx: Context) => void): Self;` (L750) |
| `on_mouse_move` | 4 | 0 | 6 | 0 | 0 | NativeElement | `on_mouse_move(handler: (event: MouseMoveEvent, cx: Context) => void): Self;` (L738) |
| `cursor_text` | 2 | 1 | 0 | 0 | 3 | NativeElement | `cursor_text(): Self;` (L2954) |
| `on_scroll_wheel` | 1 | 1 | 2 | 2 | 0 | NativeElement | `on_scroll_wheel(handler: (event: ScrollWheelEvent, cx: Context) => void): Self;` (L829) |
| `track_scroll` | 1 | 0 | 5 | 0 | 0 | NativeElement | `track_scroll(handle: import("gpui-base").VirtualListScrollHandle \| import("gpui-base").ScrollHandle): Self;` (L1083) |
| `accessibility_label` | 0 | 0 | 4 | 2 | 0 | NativeElement | `accessibility_label(description: string): Self;` (L1023) |
| `cursor_grab` | 1 | 0 | 0 | 3 | 0 | NativeElement | `cursor_grab(): Self;` (L2882) |
| `on_window_mouse_move` | 1 | 0 | 2 | 0 | 0 | NativeElement | `on_window_mouse_move(handler: (event: MouseMoveEvent, cx: Context) => void): Self;` (L745) |
| `on_mouse_down_out` | 0 | 0 | 2 | 1 | 0 | NativeElement | `on_mouse_down_out(handler: (event: MouseButtonEvent, cx: Context) => void): Self;` (L812) |
| `on_drop` | 1 | 0 | 0 | 1 | 0 | NativeElement | `on_drop(handler: (event: { paths: string[] }, cx: Context) => void): Self;` (L820) |
| `cursor_grabbing` | 2 | 0 | 0 | 0 | 0 | NativeElement | `cursor_grabbing(): Self;` (L2888) |
| `on_action` | 0 | 0 | 1 | 1 | 0 | NativeElement | `on_action(action: string, handler: (event: ActionEvent, cx: Context) => void): Self;` (L848) |
| `on_modifiers_changed` | 1 | 0 | 0 | 0 | 0 | NativeElement | `on_modifiers_changed(handler: (event: ModifiersChangedEvent, cx: Context) => void, ): Self;` (L775) |
| `on_key_up` | 1 | 0 | 0 | 0 | 0 | NativeElement | `on_key_up(handler: (event: KeyEvent, cx: Context) => void): Self;` (L773) |
| `on_window_mouse_up` | 1 | 0 | 0 | 0 | 0 | NativeElement | `on_window_mouse_up(button: MouseButton, handler: (event: MouseButtonEvent, cx: Context) => void, ): Self;` (L800) |
| `key_context` | 0 | 0 | 1 | 0 | 0 | NativeElement | `key_context(context: string): Self;` (L858) |
| `aria_selected` | 0 | 0 | 0 | 1 | 0 | NativeElement | `aria_selected(value: boolean): Self;` (L1041) |

#### Motion

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `loop` | 51 | 0 | 5 | 0 | 4 | NativeElement | `loop(property: import("gpui-shell").MotionProperty, policy: import("gpui-shell").LoopPolicy): Self;` (L1261) |
| `spin` | 1 | 2 | 6 | 2 | 0 | NativeElement | `spin(ms: number): Self;` (L1266) |
| `frames` | 2 | 1 | 1 | 0 | 0 | NativeElement | `frames(list: string[], ms: number): Self;` (L1256) |
| `transition` | 3 | 0 | 0 | 0 | 1 | NativeElement | `transition(property: import("gpui-shell").MotionProperty, policy: number \| import("gpui-shell").TransitionPolicy): Self;` (L1248) |

#### Position

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `absolute` | 197 | 6 | 29 | 5 | 13 | NativeElement | `absolute(): Self;` (L1494) |
| `top` | 188 | 2 | 21 | 2 | 11 | NativeElement | `top(value: Length): Self;` (L1482) |
| `left` | 192 | 1 | 19 | 1 | 8 | NativeElement | `left(value: Length): Self;` (L1408) |
| `relative` | 88 | 3 | 37 | 5 | 5 | NativeElement | `relative(): Self;` (L17397) |
| `right` | 43 | 1 | 14 | 2 | 4 | NativeElement | `right(value: Length): Self;` (L1454) |
| `bottom` | 39 | 1 | 10 | 1 | 1 | NativeElement | `bottom(value: Length): Self;` (L1386) |
| `inset_0` | 0 | 4 | 0 | 3 | 0 | NativeElement | `inset_0(): Self;` (L5309) |
| `inset` | 0 | 0 | 0 | 0 | 1 | NativeElement | `inset(value: Length): Self;` (L1406) |

#### Layout / flex

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `child` | 1078 | 249 | 731 | 403 | 575 | NativeElement | `child(child: Element \| Entity \| string \| number \| boolean): Self;` (L635) |
| `when` | 216 | 60 | 216 | 53 | 72 | NativeElement | `when(condition: unknown, branch: (el: Self) => Self): Self;` (L729) |
| `gap` | 163 | 30 | 124 | 91 | 102 | NativeElement | `gap(value: DefiniteLength): Self;` (L1398) |
| `items_center` | 187 | 31 | 136 | 45 | 95 | NativeElement | `items_center(): Self;` (L5873) |
| `flex_none` | 105 | 22 | 175 | 24 | 26 | NativeElement | `flex_none(): Self;` (L3029) |
| `id` | 102 | 39 | 114 | 47 | 34 | DockPanel,DockTab,ItemRange,NativeElemen | `id(name: string): Self;` (L1129) |
| `flex_1` | 52 | 27 | 66 | 26 | 70 | NativeElement | `flex_1(): Self;` (L2987) |
| `children` | 132 | 8 | 49 | 19 | 30 | NativeElement | `children(children: Iterable<Element \| Entity \| string \| number \| boolean>): Self;` (L637) |
| `justify_center` | 42 | 2 | 57 | 10 | 15 | NativeElement | `justify_center(): Self;` (L5913) |
| `size_full` | 27 | 8 | 39 | 6 | 35 | NativeElement | `size_full(): Self;` (L18795) |
| `flex` | 37 | 5 | 37 | 13 | 13 | NativeElement | `flex(): Self;` (L2981) |
| `justify_between` | 26 | 1 | 7 | 2 | 10 | NativeElement | `justify_between(): Self;` (L5907) |
| `flex_wrap` | 8 | 0 | 2 | 11 | 1 | NativeElement | `flex_wrap(): Self;` (L3065) |
| `justify_end` | 1 | 4 | 8 | 4 | 0 | NativeElement | `justify_end(): Self;` (L5919) |
| `items_start` | 0 | 0 | 9 | 4 | 1 | NativeElement | `items_start(): Self;` (L5885) |
| `flex_shrink` | 1 | 1 | 2 | 1 | 4 | NativeElement | `flex_shrink(value: number): Self;` (L1392) |
| `flex_col` | 0 | 0 | 8 | 1 | 0 | NativeElement | `flex_col(): Self;` (L2999) |
| `items_end` | 0 | 0 | 4 | 2 | 0 | NativeElement | `items_end(): Self;` (L5879) |
| `flex_shrink_0` | 5 | 0 | 0 | 0 | 0 | NativeElement | `flex_shrink_0(): Self;` (L3053) |
| `self_start` | 1 | 0 | 2 | 0 | 0 | NativeElement | `self_start(): Self;` (L18471) |
| `flex_initial` | 0 | 0 | 3 | 0 | 0 | NativeElement | `flex_initial(): Self;` (L3023) |
| `self_end` | 0 | 0 | 3 | 0 | 0 | NativeElement | `self_end(): Self;` (L18453) |
| `flex_grow` | 0 | 0 | 0 | 3 | 0 | NativeElement | `flex_grow(value: number): Self;` (L1390) |
| `flex_basis` | 0 | 0 | 0 | 3 | 0 | NativeElement | `flex_basis(value: Length): Self;` (L1388) |
| `flex_auto` | 0 | 0 | 2 | 0 | 0 | NativeElement | `flex_auto(): Self;` (L2993) |
| `justify_around` | 1 | 0 | 0 | 0 | 0 | NativeElement | `justify_around(): Self;` (L5899) |
| `items_stretch` | 0 | 0 | 1 | 0 | 0 | NativeElement | `items_stretch(): Self;` (L5891) |
| `flex_row` | 0 | 0 | 0 | 1 | 0 | NativeElement | `flex_row(): Self;` (L3041) |
| `self_center` | 0 | 0 | 0 | 1 | 0 | NativeElement | `self_center(): Self;` (L18447) |

#### Sizing

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `h` | 261 | 28 | 133 | 50 | 53 | NativeElement | `h(value: Length): Self;` (L1404) |
| `w` | 199 | 7 | 85 | 33 | 24 | NativeElement | `w(value: Length): Self;` (L1484) |
| `size` | 63 | 14 | 95 | 16 | 45 | DockPanelOptions,DockRegion,NativeElemen | `size(value: Length): Self;` (L1474) |
| `min_w` | 36 | 10 | 44 | 15 | 10 | NativeElement | `min_w(value: Length): Self;` (L1426) |
| `w_full` | 41 | 8 | 15 | 32 | 6 | NativeElement | `w_full(): Self;` (L20031) |
| `min_h` | 20 | 18 | 20 | 11 | 12 | NativeElement | `min_h(value: Length): Self;` (L1422) |
| `h_full` | 11 | 3 | 13 | 3 | 14 | NativeElement | `h_full(): Self;` (L5021) |
| `max_w` | 10 | 1 | 15 | 2 | 1 | NativeElement | `max_w(value: Length): Self;` (L1418) |
| `max_w_full` | 0 | 0 | 0 | 8 | 0 | NativeElement | `max_w_full(): Self;` (L8397) |
| `max_h` | 1 | 3 | 0 | 0 | 0 | NativeElement | `max_h(value: Length): Self;` (L1414) |
| `min_h_full` | 0 | 0 | 0 | 1 | 0 | NativeElement | `min_h_full(): Self;` (L9489) |

#### Spacing

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `px` | 136 | 37 | 74 | 50 | 78 | NativeElement | `px(value: DefiniteLength): Self;` (L1450) |
| `py` | 52 | 10 | 9 | 33 | 21 | NativeElement | `py(value: DefiniteLength): Self;` (L1452) |
| `p` | 26 | 18 | 34 | 30 | 10 | NativeElement | `p(value: DefiniteLength): Self;` (L1440) |
| `pl` | 17 | 1 | 26 | 5 | 7 | NativeElement | `pl(value: DefiniteLength): Self;` (L1444) |
| `pt` | 12 | 9 | 13 | 7 | 11 | NativeElement | `pt(value: DefiniteLength): Self;` (L1448) |
| `pb` | 21 | 7 | 11 | 7 | 5 | NativeElement | `pb(value: DefiniteLength): Self;` (L1442) |
| `pr` | 9 | 1 | 16 | 3 | 3 | NativeElement | `pr(value: DefiniteLength): Self;` (L1446) |
| `mx` | 5 | 6 | 7 | 1 | 12 | NativeElement | `mx(value: Length): Self;` (L1434) |
| `mt` | 7 | 2 | 9 | 4 | 8 | NativeElement | `mt(value: Length): Self;` (L1432) |
| `mb` | 2 | 3 | 0 | 3 | 5 | NativeElement | `mb(value: Length): Self;` (L1420) |
| `mr` | 2 | 0 | 4 | 0 | 1 | NativeElement | `mr(value: Length): Self;` (L1430) |
| `my` | 0 | 2 | 1 | 0 | 3 | NativeElement | `my(value: Length): Self;` (L1436) |
| `ml` | 1 | 0 | 1 | 0 | 2 | NativeElement | `ml(value: Length): Self;` (L1428) |
| `m` | 0 | 0 | 0 | 0 | 1 | NativeElement | `m(value: Length): Self;` (L1412) |

#### Color / bg / border / radius / shadow

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `bg` | 279 | 52 | 157 | 85 | 107 | NativeElement | `bg(value: Color): Self;` (L1368) |
| `rounded` | 27 | 32 | 83 | 74 | 56 | NativeElement | `rounded(value: AbsoluteLength): Self;` (L1456) |
| `border_color` | 114 | 20 | 38 | 53 | 40 | NativeElement | `border_color(value: Color): Self;` (L1374) |
| `border_1` | 73 | 13 | 7 | 39 | 10 | NativeElement | `border_1(): Self;` (L1518) |
| `border_b` | 15 | 3 | 8 | 6 | 11 | NativeElement | `border_b(value: AbsoluteLength): Self;` (L1372) |
| `border` | 11 | 2 | 8 | 0 | 9 | NativeElement | `border(value: AbsoluteLength): Self;` (L1370) |
| `border_t` | 8 | 2 | 9 | 4 | 6 | NativeElement | `border_t(value: AbsoluteLength): Self;` (L1380) |
| `opacity` | 10 | 4 | 6 | 4 | 2 | Background,NativeElement | `opacity(value: number): Self;` (L1438) |
| `border_l` | 1 | 0 | 6 | 0 | 2 | NativeElement | `border_l(value: AbsoluteLength): Self;` (L1376) |
| `border_r` | 1 | 0 | 5 | 2 | 1 | NativeElement | `border_r(value: AbsoluteLength): Self;` (L1378) |
| `rounded_t` | 5 | 0 | 1 | 2 | 0 | NativeElement | `rounded_t(value: AbsoluteLength): Self;` (L1468) |
| `rounded_full` | 0 | 0 | 6 | 0 | 0 | NativeElement | `rounded_full(): Self;` (L18123) |
| `border_2` | 1 | 0 | 1 | 1 | 0 | NativeElement | `border_2(): Self;` (L1548) |
| `border_dashed` | 2 | 0 | 0 | 0 | 0 | NativeElement | `border_dashed(): Self;` (L1712) |
| `rounded_bl` | 0 | 0 | 2 | 0 | 0 | NativeElement | `rounded_bl(value: AbsoluteLength): Self;` (L1460) |
| `rounded_b` | 0 | 0 | 0 | 1 | 0 | NativeElement | `rounded_b(value: AbsoluteLength): Self;` (L1458) |
| `shadow_md` | 0 | 0 | 0 | 1 | 0 | NativeElement | `shadow_md(): Self;` (L18501) |
| `shadow_sm` | 0 | 0 | 0 | 1 | 0 | NativeElement | `shadow_sm(): Self;` (L18513) |

#### Text / font

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `text_color` | 310 | 107 | 206 | 130 | 171 | NativeElement | `text_color(value: Color): Self;` (L1478) |
| `text_size` | 254 | 80 | 83 | 101 | 125 | NativeElement | `text_size(value: AbsoluteLength): Self;` (L1480) |
| `font_family` | 122 | 2 | 3 | 3 | 6 | NativeElement | `font_family(value: string): Self;` (L1394) |
| `font_bold` | 114 | 1 | 3 | 0 | 0 | NativeElement | `font_bold(): Self;` (L3075) |
| `truncate` | 40 | 10 | 40 | 4 | 23 | NativeElement | `truncate(): Self;` (L19741) |
| `font_semibold` | 10 | 12 | 9 | 22 | 22 | NativeElement | `font_semibold(): Self;` (L3087) |
| `font_medium` | 3 | 8 | 9 | 9 | 2 | NativeElement | `font_medium(): Self;` (L3083) |
| `font_weight` | 0 | 0 | 12 | 0 | 12 | NativeElement | `font_weight(value: number): Self;` (L1396) |
| `text_right` | 1 | 2 | 1 | 0 | 0 | NativeElement | `text_right(): Self;` (L19171) |
| `text_center` | 1 | 0 | 2 | 1 | 0 | NativeElement | `text_center(): Self;` (L19091) |
| `whitespace_nowrap` | 1 | 0 | 1 | 1 | 0 | NativeElement | `whitespace_nowrap(): Self;` (L20319) |
| `underline` | 0 | 0 | 3 | 0 | 0 | NativeElement | `underline(): Self;` (L19747) |
| `line_to` | 0 | 0 | 3 | 0 | 0 | PathBuilder | `line_to(x: import("gpui-shell").PathCoordinate, y: import("gpui-shell").PathCoordinate): PathBuilder;` (L20431) |

#### Overflow / scroll

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `overflow_hidden` | 9 | 3 | 3 | 9 | 8 | NativeElement | `overflow_hidden(): Self;` (L13599) |
| `overflow_y_scrollbar` | 12 | 3 | 6 | 3 | 6 | NativeElement | `overflow_y_scrollbar(): Self;` (L1141) |
| `scroll_to_item` | 3 | 0 | 10 | 0 | 0 | ScrollHandle,VirtualListScrollHandle | `scroll_to_item(index: number): void;` (L21411) |
| `mode` | 2 | 0 | 5 | 3 | 0 | NativeElement | `mode(value: import("gpui-base").ScrollbarMode): Self;` (L1146) |
| `overflow_y_scroll` | 0 | 4 | 3 | 3 | 0 | NativeElement | `overflow_y_scroll(): Self;` (L1135) |
| `overflow_x_scrollbar` | 1 | 1 | 1 | 0 | 0 | NativeElement | `overflow_x_scrollbar(): Self;` (L1139) |
| `viewport_from_layout` | 0 | 1 | 1 | 0 | 0 | NativeElement | `viewport_from_layout(): Self;` (L1158) |
| `overflow_x_scroll` | 0 | 0 | 1 | 0 | 0 | NativeElement | `overflow_x_scroll(): Self;` (L1133) |

#### Text inputs / views / paths

| method | PX | P0D | DEF | FRAME | EX | declared on | signature (gpui-kit.d.ts line) |
|---|---|---|---|---|---|---|---|
| `map` ~Array.map dominates; NativeElement.map exists | 151 | 34 | 127 | 44 | 50 | NativeElement | `map<Self extends Element, T>(this: Self, transform: (element: Self) => T): T;` (L622) |
| `replace` ~mostly String.replace; InputState.replace | 35 | 23 | 33 | 13 | 5 | EditorState,InputState,TextareaState | `replace(text: string): void;` (L21469) |
| `focus` ~FocusHandle/InputState.focus() | 12 | 15 | 6 | 21 | 6 | EditorState,FocusHandle,InputState,Nativ | `focus(declare: (el: NativeElement) => NativeElement \| void): Self;` (L1320) |
| `new` ~Component/State .new() | 18 | 13 | 8 | 12 | 4 | ComponentType,Context,DatePicker,DockAre | `new(Class: ViewClass, props?: import("gpui-shell").Props): Entity;` (L378) |
| `on` ~InputState.on(event) | 16 | 18 | 1 | 10 | 0 | CalendarStateHandle,Capslock,DockArea,Ed | `on: boolean;` (L431) |
| `value` ~InputState.value() | 9 | 5 | 1 | 6 | 0 | CalendarStateHandle,EditorState,InputSta | `value(percent: number): Self;` (L1011) |
| `refresh` ~mostly mod-local | 0 | 11 | 0 | 0 | 9 | Window | `refresh(): void;` (L20604) |
| `cancel` ~Task.cancel / FolderWatch.cancel | 5 | 4 | 10 | 0 | 0 | Task | `cancel(): void;` (L20666) |
| `set_value` | 12 | 4 | 0 | 2 | 0 | CalendarStateHandle,EditorState,InputSta | `set_value(next: CalendarDate): void;` (L20995) |
| `is_done` | 0 | 6 | 0 | 0 | 0 | Task | `is_done(): boolean;` (L20667) |
| `vertical` ~Scrollbar.vertical(id) | 0 | 3 | 0 | 3 | 0 | Scrollbar | `vertical: (id: string \| number) => NativeElement;` (L21308) |
| `release` ~state .release() | 0 | 1 | 3 | 0 | 1 | CalendarStateHandle,DockArea,EditorState | `release(): boolean;` (L600) |
| `set_selected_range` | 1 | 1 | 0 | 1 | 0 | EditorState,InputState,TextareaState | `set_selected_range(range: InputRange): void;` (L21466) |
| `paint_path` | 0 | 0 | 2 | 0 | 0 | Window | `paint_path(path: Path, background: Background \| Color): NativeElement;` (L20534) |
| `markdown` | 1 | 0 | 0 | 0 | 0 | TextView | `markdown(id: string, markdown: string): TextViewElement;` (L20801) |
| `raw_html` | 1 | 0 | 0 | 0 | 0 | TextViewElement | `raw_html(value?: boolean): this;` (L20797) |
| `scrollable` | 1 | 0 | 0 | 0 | 0 | TextViewElement | `scrollable(value?: boolean): this;` (L20791) |
| `html` | 0 | 1 | 0 | 0 | 0 | TextView | `html(id: string, html: string): TextViewElement;` (L20800) |
| `selectable` | 0 | 1 | 0 | 0 | 0 | TextViewElement | `selectable(value?: boolean): this;` (L20790) |
| `fill` | 0 | 0 | 1 | 0 | 0 | PathBuilder | `fill(): PathBuilder;` (L20441) |
| `move_to` | 0 | 0 | 1 | 0 | 0 | PathBuilder | `move_to(x: import("gpui-shell").PathCoordinate, y: import("gpui-shell").PathCoordinate): PathBuilder;` (L20430) |
| `build` | 0 | 0 | 1 | 0 | 0 | PathBuilder | `build(): Path;` (L20438) |
| `linear_gradient` | 0 | 0 | 1 | 0 | 0 | Background | `linear_gradient(angle: number, from: Color \| BackgroundStop, to: Color \| BackgroundStop): Background;` (L20452) |
| `checkerboard` | 0 | 0 | 1 | 0 | 0 | Background | `checkerboard(color: Color, size: number): Background;` (L20454) |
| `horizontal` ~Scrollbar.horizontal(id) | 0 | 0 | 1 | 0 | 0 | Scrollbar | `horizontal: (id: string \| number) => NativeElement;` (L21306) |

### 4.3 View contract, re-render, animation
1. **View** (GK:557-578): `export default class X extends View`. Declared members:
   - `constructor(props?)`
   - `init?(props, cx: AsyncContext): void`: runs once; make timers, tasks and focus handles here
   - `update?(props)`: nested retained views only
   - `close?(cx): void | Promise<void>`: root only; 250 ms budget (AG:1281-1291)
   - `abstract render(cx: Context): Element | Entity | string`
   - Never store an element across renders. Each element is consumed once.
2. **`this.h`** is a convention, not API: `this.h = cx.focus_handle()` in init, then `.track_focus(this.h).on_key_down(...)` and `this.h.focus()` (AG:1317-1318).
3. **cx lifetime**:
   - A `Context` is valid for one host call only. Using one later throws a stale-context error.
   - `AsyncContext` comes from `init`, `cx.spawn` and `cx.timer`. It can be held across `await`. It throws once the script build reloads (GK:285-414).
   - `cx.notify()` throws if called during render.
4. **What triggers `render`**:
   - (a) `cx.notify()`
   - (b) a source reload
   - (c) a theme change (GK:563-566)
   - (d) herdr live-data changes: spaces, agents, terminals, focus, theme, shared state, layoutOptions. Mods must not poll these (AG:1265-1267). `setShared` re-renders every mod.
   - `panes().scroll` only refreshes on end/history/alt-screen transitions (HD:212-216).
   - mmux therefore needs dependency tracking, or a coarse "any herdr data changed → re-render every live copy" rule (see §7).
5. **Timers and tasks**:
   - `cx.timer.every(ms, cb)` measures each interval from the end of the previous call.
   - `cx.timer.after(ms, cb)`, `cx.spawn(async cx => …)`, `cx.sleep(ms)`.
   - Each returns a `Task {cancel(), is_done()}`.
   - Timers keep running while a copy is hidden.
   - PX uses 20 timers, with intervals from 6 ms to 60 s.
6. **Native motion** (GK:1247-1266; `gpui-shell` types GK:22169-22193). Render is never called for these:
   - `.transition(property, number | {duration, delay?, easing?})` animates later changes to a target value.
   - `.spring(property, {response?, damping?, epsilon?})`
   - `.loop(property, {from, to, period? (default 1000, ≥100), easing? (default ease-in-out)})` swings there and back forever at about 30 fps, only while drawn.
   - `.frames(string[], ms ≥16)` cycles the element's text. All views share one clock.
   - `.spin(ms ≥100)` rotates an svg.
   - `MotionProperty = "opacity" | "width" | "height" | "left" | "top"`; `MotionEasing = "linear" | "ease-in" | "ease-out" | "ease-in-out"`.
   - PX: **51 `.loop()`** (opacity, top, height; periods computed per element), 3 `.transition("left"|"top", …)`, 2 `.frames`, 1 `.spin(900)`. Pixel HQ's office animates entirely through `.loop` on hundreds of absolutely positioned 1–4 px `div` rectangles.
7. **Style values** (GK:1366-1430):
   - `Color` is `#rgb`, `#rrggbb` or `#rrggbbaa` only. Theme token names are not accepted; mods pass `theme().x`.
   - `Length = number | "Npx" | "Nrem" | "N%" | "auto"`; `DefiniteLength` has no "auto"; `AbsoluteLength` is px or rem.
   - Styles that take no argument (`absolute`, `flex_1`, `border_1`, `rounded_full`, …) come from a 3148-name table generated from GPUI. mmux only needs the names in the used set above.
8. **Events**:
   - Signatures: `on_click(e:{click_count, modifiers})`; `on_mouse_down|up(button, (MouseButtonEvent, cx))`; `on_mouse_move`; `on_window_mouse_move|up` (window-wide); `on_hover(bool)`; `on_scroll_wheel({delta, delta_lines?, touch_phase, …})`; `on_key_down({key, keystroke, key_char?, modifiers, is_held?})`; `on_size_change({width, height})`; `on_drop({paths})`; `on_mouse_down_out`.
   - Every interactive element needs `.id()`.
   - `cx.stop_propagation()` is used 45× in PX. It keeps clicks off `window_drag` parents and off parent rows.

---

## 5. Module / import model

1. **Specifiers imported**:
   - `"herdr"` (73 files), `"gpui-kit"` (73), `"gpui-base"` (67)
   - relative ES modules: `./duck.js`, `./scene.js`, `./figures.js`, `./animate.js`, `./editor.js`, `./crew.js`, `./updater.js` (PX); `./kit.js`, `./spaces.js`, `./agents.js`, `./menus.js`, `./sidebar.js`, `./release-notes.js`, … (defaults)
   - `"fs/promises"` (PX `figures.js` uses `readdir`; frame palette uses `exists`, `readdir`, `readFile`)
   - GK also declares `gpui`, `gpui-component`, `gpui-shell`, `gpui-fps`, `buffer`, `path`, `url`, `crypto`, `zlib`, `console`, `process`, `os`, `net`, `websocket` (GK:20681-22342). None of these are imported by P0 code.
   - `node:fs` and `node:child_process` appear only in `opencode-status.js`, which runs inside OpenCode, not herdr.
2. **Module semantics**:
   - ES modules with named and default exports.
   - Module top level runs once per source version and is **shared by every copy** of the mod (AG:1268-1271).
   - The shipped `files` and `changes` mods share a cache through `globalThis[Symbol.for("herdr.repoStatus.v2")] ??= new Map()`. This implies **one JS realm shared across different mods**.
   - Hot reload on save (AG:1138-1145).
3. **ES features used**: classes (no `static`, no `#private`), async/await, arrow functions, template literals, spread and destructuring, `?.` (≈400 sites in PX), `??`, `??=`, `||=`, optional `catch {}`, labeled loops, `Map`/`Set`, `Array.prototype.at`, `flatMap`, `padStart`, `replaceAll`, `Promise.all`. No generators, no `for await`, no top-level await (forbidden, AG:1275), no BigInt, no regex lookbehind.
4. **Globals assumed**:
   - `console`, `JSON`, `Math` (148× in PX), `Date`/`Date.now` (43×), `Promise`, `Object.entries|fromEntries|hasOwn`, `Number.isFinite`, `RegExp`
   - `localStorage` (45× in PX: getItem, setItem, removeItem, clear, flush)
   - `fetch` (PX updater hits the GitHub API: `fetch(url, {headers})`, then `.json()` / `.text()`)
   - **`process.env.HOME`, `.USERPROFILE`, `.AGY_HOME`** (PX main.js:134-135). GK's `process` declares no `env` (see §7).
   - `Date#toLocaleTimeString([], {hour:"2-digit", …})`, which needs Intl-capable date formatting.
   - `globalThis`, `Symbol.for` (defaults).
5. **Not available**: no `setTimeout`/`setInterval`/`requestAnimationFrame`, no DOM/HTML/CSS, no Node APIs beyond the shims above (AG:39-41, 1275). The global `window` (GK's Window object: dialogs, `localStorage`, measurements) is **shadowed** when a mod imports `window` from "herdr". Both must coexist.
6. **Startup contract**: `main.js` default-exports a View; `link.js` exports `handleLink`; `herdr-app check` runs `init` for real and sets `checking() === true` (AG:1210-1224).

---

## 6. Asset model

1. **Path base**: `svg(path)` and `image(path)` resolve against the **app home**, not the module file (AG:1152-1155; GK:20326-20331).
   - Example: `image("mods/company-brand/logo.png")`, `svg("mods/company-tabs/win-min.svg")`.
   - `svg` is a tint mask that follows the text color. `image` keeps full color.
   - P0 references: 26 distinct literal svg/image paths plus templated `mods/<mod>/${name}.svg`.
   - Data-driven paths: `svg(program.icon)` / `image(program.icon)` (e.g. `icons/claude.svg` from programs.json, so mmux must ship `icons/`), `image(spec.image)` (user figures in `pond-figures/…`, relative to app home), `image(p.icon)` (toast).
2. **Animated images**: Pixel HQ figures rely on `image()` **playing GIF and animated WebP natively** (figures.js:12-14, animate.js:12). Animated SVG draws as a still.
3. **Hot reload**: saving an asset under `mods/` updates every mod showing it, including images that were missing at first load (AG:1154-1155).
4. **Fonts**: `.ttf`/`.otf` files in any `mods/<name>/fonts/` or the home's `fonts/` load at start and on look change (AG:515-518; win98 ships 3). Shipped families: JetBrains Mono, Geist Mono, Geist. PX calls `font_family(MONO)` 112×, where `MONO` resolves to `"JetBrains Mono"` or `settings().font_family`.
5. **Other paths**:
   - Layout `preview`, `background.image`, and `programs.json` `icon` are home-relative.
   - `playSound(file)` takes an absolute path or one relative to app home.
   - `readTextFile`/`writeTextFile` take absolute paths. PX builds them as `${appHome()}/…`.

---

## 7. Hardest compatibility problems

1. **Reproducing the GPUI element model**: about 200 distinct builder methods are in use, with GPUI/Tailwind flex semantics (`h_flex`, `flex_1`, `min_w(0)`, `truncate`, `absolute` + `left/top`, `overflow_y_scrollbar`, `hover(s=>…)`, `tooltip`).
   - Evidence: §4 tables; PX alone builds about 500 `div()`s.
   - Pixel HQ's office (`scene.js`, `duck.js`) is **hundreds of absolutely positioned 1–4 px rects** per frame.
   - So mmux needs a fast retained layout engine (a Taffy-like flexbox) and a cheap rect renderer. A naive SwiftUI view tree per rect will be slow.
2. **Native motion without re-render**: 51 `.loop()` calls plus `.transition`, `.frames` and `.spin` must animate on the host clock and only while drawn. `.loop("top"|"height")` changes layout geometry, not just paint.
   - Evidence: GK:1247-1266; PX RECIPE says "only native .loop() and .spin(), no timers".
3. **Reactive invalidation of herdr data**: render must re-run when spaces, agents, terminals, focus, theme, shared or layoutOptions change (AG:1265-1267), with `scroll` deliberately coarse.
   - Undetermined: whether herdr tracks reads per view or re-renders every copy. A safe first cut is to re-render all copies on any change. Pixel HQ is heavy (`company-agents/main.js` is 132 KB), so diffing or coalescing matters.
4. **`hc` (herdr-core) coupling**:
   - P0 calls `hc(["machine","ls|add|rename","--json"])`, `hc(["label", addr, "k=v"])`, `hc(["get", addr, "--json"])`, `hc(["send", addr, "/compact"])`.
   - Pixel HQ's statusline and vitals scripts (`claude-statusline.sh`, `codex-vitals.py`, `hermes-status`, `opencode-status.js`) call the `hc` CLI themselves to write `agent.*` labels.
   - `terminals()[].labels` must reflect those labels live.
   - mmux needs either an `hc`-compatible CLI shim over its own daemon (terminal labels, addresses `t7` / `machine/t7`, `--json` shapes from `hc ls --json`) or must patch those scripts.
   - The exact `hc ls --json` / `hc get --json` schemas are not in the docs.
5. **Agent status protocol**: agents are terminals whose program reports status via **OSC 7501** (`working`/`blocked`/`idle`/`done`, plus `app`) (AG:160-163). The `done`→`idle` "seen" logic uses `herdr.seen=<turn>` labels and the core's `turn` counter (docs/labels.md). mmux's terminal emulator must parse OSC 7501. Its payload grammar is not documented in the sources read.
6. **Theme derivation**: themes give 4 colors + ansi, and herdr *derives* about 23 panel tokens (`chrome`, `canvas`, `raised`, `dim`, `muted`, `working`, `solid`, …) (AG:484-486). The algorithm is undocumented. Pixel HQ masks most of it via layout `colors`, but `dim`, `muted`, `blocked`, `input`, `popover`, `solid`, `ansi*` still come from derivation. Built-in preset values (graphite/ink/moss/paper) are also not in the sources.
7. **Host-owned dialogs and toasts**:
   - Commands missing a name or confirmation open the shipped `prompt`/`confirm` mods with props `{title, hint, value, command}` / `{title, detail, command}`. This mapping is inferred from mod code; which commands trigger which, and the titles used, are undetermined.
   - Toast `timeout` handling: neither toast mod closes itself on `timeout`, so the host must. The default duration is unknown.
8. **One JS realm with per-copy isolation**:
   - Module scope is shared across copies.
   - `globalThis` is shared across *different* mods (files/changes cache).
   - `localStorage` is keyed by mod+props.
   - Reload must kill old tasks at their next `cx` use.
   - The global `window` object coexists with the imported `window()`.
   - `process.env` is used by PX but not declared in GK's `process`.
9. **Overlay system**:
   - Overlay kinds: dialog, popup and window. Options: `frame:"none"`, share-of-window sizes (≤1), `at` (pointer / `{x,y}` / mod.json `"top"` + `offset`), `modal`, and `key`/`keep` persistence.
   - Pixel HQ opens `company-agents` itself as frameless popups and dialogs with computed sizes.
   - `at:"top"`/`offset` appear only in mod.json examples, not in the d.ts.
10. **Layout engine extras**:
    - `corners` (with many disable rules), pane frames with header mods per pane, `reveal:"hover"` overlay headers, `veil`, `program_background` (needs the terminal's dominant background color), `terminal_padding` fill heuristics (80%/70% rules), `traffic_lights` positioning with `titlebar:"none"`, `window_drag` regions.
    - Pixel HQ needs `window_drag`, `titlebar:none`, `traffic_lights`, pane header/border/focus/gap/lone, stack, hidden, min/max, padding/gap, and px/weight sizes. It does not need corners, veil or floating.
11. **`exec` semantics**: it must run in the user's *login-shell environment* (PATH from the login shell), support `on: machine` remote execution, and enforce timeouts and the 8 MiB cap.
    - PX runs `sh`, `python3`, `git`, `osascript`, `powershell`, `magick`, `img2webp` and headless Chrome (svg→webp).
12. **`cx.bind_keys`**: PX calls it with `{keystroke:"ctrl-shift-m", action:"mod.open:company-music"}`. Whether herdr routes a GPUI action string to an app command is undocumented; PX guards it with `typeof cx.bind_keys === "function"`.

**Could not determine** (none of these appear in the docs or d.ts):
1. OSC 7501 grammar
2. theme derivation and preset palettes
3. `hc --json` schemas
4. `layouts/.state/` format
5. mod.json `title` semantics
6. the full key set of `settings()`
7. how `nextCommand` buffers when no listener is waiting
8. the toast default timeout
9. which commands trigger `prompt`/`confirm`
10. whether render invalidation is per-read or global
11. how `.loop` interacts with flex layout when animating `top`/`height` on non-absolute elements
