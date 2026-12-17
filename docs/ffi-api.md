# mmux FFI API (Swift ⇄ Rust) — v1

Contract between the Swift app (view layer only, §11) and `crates/mmux-ffi` (everything else).
Stable: additive changes only; breaking changes bump `MMUX_FFI_VERSION`.

## 0. Binding technology — hand-written C ABI (not UniFFI)

| Option | License (crates.io, checked 2026-11-30) | Verdict |
|---|---|---|
| `uniffi` 0.33 | **MPL-2.0** | ✗ file-level copyleft; THIRD_PARTY.md forbids MPL |
| `swift-bridge` 0.1.59 | Apache-2.0/MIT | allowed, but weak for Rust→Swift callbacks from background threads |
| hand-written `extern "C"` + header + Swift wrapper | ours (MIT) | ✓ **chosen**: zero deps, full control of threading + memory |

Layers:

```
Swift app ──► MmuxCore (Swift package, typed API)          crates/mmux-ffi/swift/Sources/MmuxCore/*.swift
                 └─► MmuxCoreFFI (C module, xcframework)   crates/mmux-ffi/include/mmux_core.h
                        └─► libmmux_ffi.a (Rust: Core)      crates/mmux-ffi/src/{capi,core,...}.rs
```

Big nested values cross as **JSON** (serde ⇄ Codable); hot small ones (key/mouse events) as C structs.

## 1. Build / package

```
scripts/build-xcframework.sh                 # release, aarch64-apple-darwin
PROFILE=debug VERIFY=1 scripts/build-xcframework.sh   # + swift build + swift test
```

Output = a SwiftPM package at `app/Frameworks/` (add as a local package, product `MmuxCore`):

```
app/Frameworks/Package.swift
app/Frameworks/MmuxCore.xcframework/macos-arm64/libmmux_ffi.a
app/Frameworks/MmuxCore.xcframework/macos-arm64/Headers/{mmux_core.h,module.modulemap}   (module MmuxCoreFFI)
app/Frameworks/Sources/MmuxCore/{MmuxCore,Types,ViewModel}.swift
app/Frameworks/Tests/MmuxCoreTests/SmokeTests.swift
```

Links: `c++`, `iconv`, `CoreFoundation`, `Security` (declared in Package.swift). Swift code: `import MmuxCore`.

## 2. Swift API (the one object)

```swift
let core = try MmuxCore(configDir: "~/.config/mmux", dataDir: "~/Library/Application Support/mmux",
                        mode: .live /* .offline | .fixture(path:) */, observer: self,
                        ctlSocket: nil /* default <dataDir>/ctl.sock */, ctl: true, callbackQueue: .main)
```

| Method | C function | Notes |
|---|---|---|
| `init(configDir:dataDir:mode:observer:ctlSocket:ctl:callbackQueue:)` | `mmux_core_new` | emits first `onState` (full). `.live` = local daemon + `[hosts.*]`; `.offline` = live minus host connections (UI dev); `.fixture(path:)` = in-process fake hosts (`crates/mmux-ffi/fixtures/three-hosts.json` reproduces docs/mocks.html) |
| `dispatch(_ Intent) throws` | `mmux_core_dispatch` | typed `Intent` enum or `.raw(json)` (any `mmux_model::Intent`) |
| `command(_ String)` | `mmux_core_command` | command language (§13), `;` chains |
| `keyEvent(_ KeyEvent) -> KeyResult` | `mmux_core_key_event` | every keyDown (and keyUp when needed). See §4 |
| `mouseEvent(_ MouseEvent)` | `mmux_core_mouse_event` | every down/up/move/drag/scroll in a window |
| `paste(_ text, pane: PaneRef?)` | `mmux_core_paste` | nil = focused pane; bracketed if enabled |
| `viewport(window:w:h:cellW:cellH:scale:)` | `mmux_core_viewport` | on window create/resize/font/scale change. Creates the window if new |
| `frames(window:_ [ElementFrame])` | `mmux_core_frames` | after each layout pass: element id → rect (points) |
| `requestFullFrame(pane:)` | `mmux_core_request_full_frame` | after (re)creating a pane view; nil = all |
| `viewModel() -> ViewModel?` | `mmux_core_view_json` | pull (normally use onState) |
| `stateJSON(path:)` / `treeJSON(window:)` | `mmux_core_state_json` / `_tree_json` | debugging, same as ctl `state` / `tree` |
| `ctlSocketPath` | `mmux_core_ctl_socket_path` | export as `MMUX_CTL` to *local* panes only (core does this) |
| `schemeFetch(_ url) -> SchemeResponse` | `mmux_core_scheme_fetch` | **blocking**; call off-main from `WKURLSchemeHandler` |
| `ctlReply(_ id, _ CtlUiResult)` | `mmux_core_ctl_reply` | answer to `onCtlRequest`, any thread |
| `shutdown()` | `mmux_core_shutdown` | on `applicationWillTerminate`; flushes journal. `deinit` frees |

### Observer

```swift
protocol CoreObserver: AnyObject {           // called on callbackQueue (main by default)
  func onState(_ diff: StateDiff)            // merge with ViewModelStore → ViewModel
  func onPaneFrame(_ frame: PaneFrame)       // draw changed rows of one pane
  func onCtlRequest(id: UInt64, _ r: CtlUiRequest)   // synthesize input / render a shot, then core.ctlReply(id, …)
  func onToast(_ t: ToastView)               // also present in ViewModel.toasts; this is the "new toast" edge
  func onOpenURL(_ url: URL)                 // NSWorkspace.shared.open
}
```

Threading: C callbacks fire on Rust threads; the wrapper decodes there and hops to `callbackQueue`.
Re-entrancy is safe (observers may call back into the core). After `shutdown()` returns no callbacks fire.

## 3. Records (JSON shapes; Swift types in `Types.swift` / `ViewModel.swift`)

### StateDiff (`onState`)

```json
{"seq": 12, "full": false, "changed": {"status": {...}, "windows": [...]}}
```
`changed` keys are `ViewModel` fields; `full=true` replaces everything. `ViewModelStore.apply(diff)` keeps the merged `ViewModel`.

### ViewModel (source of truth: `crates/mmux-model/src/view.rs`)

```
ViewModel { windows:[WindowView], sidebar:SidebarView, status:StatusView, which_key:WhichKeyView?,
            palette:PaletteView?, inspector:InspectorView, toasts:[ToastView], driving:DrivingView?,
            connect:ConnectView?, theme:Theme, host_colors:{host_name:"#rrggbb"}, focus:String, mode:String,
            terminal:TerminalSettings }                                                   // wave 7 (Y3)
WindowView { id, workspace, tabs:[TabView{id,name,index,active}], panes:[PaneView], handles:[HandleView],
             sidebar_rect?, inspector_rect?, status_rect, tabs_rect, pane_area }          // RectF in points
             // C1: tabs_rect.h = 0 with a single tab (no strip). C2: sidebar_rect is full window height;
             // status_rect spans the content side only (x = sidebar edge).
PaneView   { id:"pane:<host>/<pane>", pane:{host_id,pane_id}, rect, header_rect, term_rect, cols, rows,
             // C3: header_rect is 26pt; term_rect is inset 14pt left/right and 6pt under the header and
             // cols/rows (= PTY size) are what fits in it — draw the grid at term_rect, add no padding
             focused, dimmed (draw ~60%), zoomed, focus_line:Color?, header:{machine,machine_color,cwd,branch?,title,path,right?,
             diagnostics?:{error,warn,info,hint}}, exited,
             hint? }                                       // GH #29: pane hints (⌃S q) on: "1".."9", draw big over the pane
             // nvim.buffer/cursor/diagnostics (mmux.nvim, typed daemon events): editor header path = "nvim · <file>"
             // (+ " ●" when modified); header.diagnostics = badge counts for the open buffer, absent when clean
HandleView { path:[Int], boundary, axis:"h"|"v", rect }   // drag → Intent.dragSplit (or just send mouse events)
SidebarView{ visible, right, workspaces:[{id,index,name,active,panes,color?}],
             sessions:[SessionRow],                       // flat; draw `groups` instead
             groups:[{id:"sidebar.ws:<i>",index,name,active,key:"⌃⌥1"?,color?,sessions:[SessionRow]}],  // UX-1 #12
             hosts:[{id,name,color,state,latency?,label,off}],    // UX-1 #13: spec order; label "local"|"18 ms"|"corp · signed out"; off=dim
             foot:SidebarFoot }                           // GH #28: the tabbed footer (absent: draw `hosts` alone)
SidebarFoot { tab:"agents"|"hosts",                       // persisted with the workspaces; `sidebar footer agents|hosts|toggle`
             tabs:[{id:"sidebar.foot.tab:agents|hosts",tab,label,count:"◆1 ●3"|"11",count_state?:AgentState,active}],
             agents:[AgentRowView],                       // the inspector Agents tab's rows, every state, no tag filter, ordered like
                                                          // `focus agent next` (blocked, working, done, idle); id "sidebar.foot.agent:<host>/<pane>"
             empty?:"No agents running", selected?:<row id>, focused,   // focused: `focus panel agents` (keys [mode.agents.binding])
             height? }                                    // dragged height (pt); the core lays it out: sidebar_scroll.footer_top / host_offset
             // metrics: tab strip 26, agent row 38 (body pad 4 top + 4 bottom), empty line 30; hosts as before (pad 10 + 8).
             // Divider: a 6 pt strip at footer_top ("sidebar.foot.divider"): press/drag/release are plain mouse events (core drags it;
             // a double click fits the rows again). Row click = `agents enter <key>` (focus the pane, or `agents attach` a managed
             // session no workspace shows). AgentRowView gains (GH #28): title (task title | session | label),
             // workspace?:{index,name,color?,key?} (the Mac workspace showing the pane), attach?:<session id>, app_chip?:"factory · fx-0d7.3".
SessionRow { id,glyph,status,status_color?,pulse,name,branch?,
             host_dots:[{name,color}],                     // UX-1 #14: machines of the session's panes, in sidebar order
             active, detail,                               // 2nd line: "feat/keymap · needs input" | "feat/proto" | "~/.config"
             attention?, workspace?,                       // attention: "needs input" (waiting) or explicit text
             key_hint? }                                   // GH #29: prefix pending: the key selecting the row ("1"), a chip
StatusView { mode?, mode_label,
             // hints right after the bare prefix = the mock's short set: [{key:"h j k l",title:"focus"},
             //   {c,tab},{\,split},{o,open},{r,resize}] (UX-1 C8); key with spaces = one chip per key
             // driving: "claude is driving · opening design.html from forge esc to stop" (C10; " esc " = key cap)                            // UX-1 #16 left: mode name, always set ("main")
             pending?, hints:[{key,title}], keys_to?, driving?, say?,
             machine:{name,color}?, branch?, ahead?, behind?,
             context? }                                    // right: "● " in machine.color + "atlas · feat/fanout · ↑2"
WhichKeyView { sequence, groups:[{title, entries:[{key,title}]}] }
PaletteView { query, selected, items:[{id,kind,title,subtitle,binding?,host?,score,color?,
              icon,                                         // C7: "⫿" split right, "⊟" split down, "" for panes (draw machine dot)
              search?,                                      // raw command (matched, not shown)
              action:{type:"run"|"focus_pane"|"worktree"|"choose_host",...},
              section,section_start,key_chips:[String],matches:[Int],
              workspace?,workspace_color?,agents? }],      // GH #29: kind session|web rows: workspace chip, agents badge
              mode }                                        // commands | prompt | confirm | sessions (GH #29: `session switch`)
             // C7 subtitles are human: "on atlas", "choose a machine", panes "forge · mmux · splice-bench"
PickerView { id:"picker", query, placeholder, selected,     // C6: ⌃S o / inspector "+"; null when closed
             hosts:[{id:"<name>",name,color,active}],       // element ids picker.host:<name> (click toggles filter)
             items:[{id:"picker.item:<i>",icon,title,path,kind,host,uri}] }   // icons ◧ page ≡ file ± diff ↻ url
             // intents: picker_query{query}, picker_move{delta}, picker_host{host?}, picker_accept, picker_close   // UX-1 #17: rows arrive grouped, each section once
InspectorView { visible, tabs:[{id,title,kind,host,color,pinned,follow,active,uri}], content:InspectorContent? }
InspectorContent (tag "type") =                            // body of the active tab
  {type:"diff", header:"atlas · feat/fanout", machine:{name,color}, files_count, added, deleted,
   summary:"2 files · +14 −3", stage_all_id:"insp.diff.stage_all", staged,
   files:[{id:"insp.diff.file:<path>", path, status, added, deleted, binary,
           hunks:[{id:"insp.diff.hunk:<h>", hunk, header:"@@ -132,13 +132,21 @@ impl Subscriber",
                   stage_id:"insp.diff.stage:<h>",
                   lines:[{kind:"ctx"|"add"|"del", no:Int? /*new-side; null for del*/, text}]}]}]}   // UX-1 #10
  // wave 7 (G8) additive diff fields:
  //   DiffView  + layout:"unified"|"split", cursor:"hunk:<id>"|"file:<path>"?, unstage_all_id:"insp.diff.unstage_all"
  //   file      + old_path?, selected, stage_id:"insp.diff.file_stage:<path>", discard_id:"insp.diff.file_discard:<path>"
  //   hunk      + old_start, new_start, selected, discard_id:"insp.diff.discard:<h>", unstage_id:"insp.diff.unstage:<h>",
  //               rows:[SplitRow]   // only when layout=="split": aligned side by side
  //   line      + old_no:Int?       // old-side gutter number (null for add)
  //   SplitRow { left:{no?,kind:"ctx"|"del",text}?, right:{no?,kind:"ctx"|"add",text}? }   // null side = blank filler cell
  //   staged==true → draw "Unstage all" (unstage_all_id) + per-hunk unstage_id instead of stage/discard.
  // Clicks (send the element id as MouseEvent.element, or ctl click --el): insp.diff.hunk:<h> = open in nvim (N3);
  //   insp.diff.file:<path> single = select, double (click_count 2) = open file in nvim; stage/unstage/discard ids = act.
  | {type:"text",header,mime,text} | {type:"page",header,url} | {type:"plugin",header,view,model:PluginViewModel?}
  | {type:"loading",header} | {type:"error",header,message}
  // diff colors: theme.ui tokens add/del (row tint), addfg/delfg (+N/−N, markers), line/line2, muted (gutter numbers)
PluginViewModel { plugin, view, title?, toolbar:[action id], actions:[{id:"plugin.act:<n>",command,args,title}],   // X4
  body: {kind:"tree"|"list", rows:[{id:"plugin.item:<id>",label,description?,icon?,badge?,depth,expanded,has_children,action?}]}
      | {kind:"table", columns:[{id,title,align:"left"|"center"|"right"}], rows:[{id:"plugin.row:<id>",cells:[String],action?}]}
      | {kind:"markdown", text} | {kind:"form", fields:[{id:"plugin.field:<k>",key,label,input:"text"|"number"|"checkbox"|"select",
          value,placeholder?,multiline,min?,max?,options:[{value,label}],required}], submit:action id?}
      | {kind:"invalid", message} }
  // tree rows are flattened pre-order; collapsed subtrees are omitted. Clicking a row / toolbar button: send its element
  // id (core runs the row's action) or Intent.pluginAction(n). Form submit: Intent {"intent":"plugin_action","action":n,"values":{key:value}}.
TerminalSettings { font_family:[String], font_size?, cursor_style?:"block"|"bar"|"underline"|"block_hollow", cursor_blink?,   // Y3
                   window_padding_x?, window_padding_y?, background_opacity?, font_thicken?, adjust_cell_height?,
                   options:{ghostty-key:value}, ghostty_config?:path }   // Ghostty config passthrough; [font] overrides
ToastView { id, text, level:"info"|"warn"|"error" }   // onToast also delivers level "notify" (id 0) = post a macOS notification
DrivingView { agent, pointer:[x,y]?, ripple }            // ghost pointer + ripple on click
ConnectView { id, host, color, via?:"via corp connector · prod-box-17.internal",      // C9
              steps:[{name,state:"done|active|pending|failed",detail?:"corp-vpn"}], prompt?, secret }
Theme { name, appearance, ui:{token:Color}, machine:[Color], ansi:[16 Color], background, foreground, cursor?, selection_bg?, selection_fg? }
Color = "#rrggbb" | "#rrggbbaa"
```

### Intent (`dispatch`) — `mmux_model::Intent`, tag `"intent"`

Typed Swift helpers: `command, focusPane, focusArea, dragSplit, paletteOpen/Query/Move/Accept/Close, toastDismiss,
inspectorSelect/Close, connectSubmit/Cancel, appearance(dark:), userInput, raw(json)`.
Example JSON: `{"intent":"command","text":"split right --host forge"}`, `{"intent":"palette_query","query":"spl"}`.
Wave 7 intents Swift may send: `{"intent":"plugin_action","action":n,"values":{…}?}` (X4 form submit / action),
`{"intent":"selection","pane":{host_id,pane_id}?,"text":"…"?}` (Z8: the user's current selection; null/empty text clears;
delivered with ⌃S a messages), commands `inspector select hunk:<id>|file:<path>|next|prev`, `inspector layout unified|split|toggle`,
`inspector follow`, `git stage|unstage|discard hunk|file`, `git stage|unstage all`.
`{"intent":"text_field_focus","id":"plugin.field:title"}` / `{"intent":"text_field_focus","id":null}`: a native text
field (plugin form, any non-palette field) gained / lost keyboard focus. While set (readstate `text_field`), `keyEvent`
returns `ignored` for keys without ⌃/⌘ (and no pending prefix) so Swift delivers them to the field; ⌃/⌘ chords
still run bindings. ctl `keys`/`type` then go to Swift as a `keys` UI request (synthetic NSEvents into the field).
Swift never sends host/pane/connection intents (`host_update`, `host_meta`, `resource_loaded`, …); core produces those itself.

### KeyEvent → KeyResult

```c
MmuxKeyEvent { uint16 keycode /*kVK_*/; char* chars /*charactersIgnoringModifiers*/; char* text /*characters*/;
               uint8 mods /*ctrl=1 alt=2 shift=4 cmd=8*/; bool is_repeat, is_release, synthetic; }
```
| KeyResult | meaning | Swift does |
|---|---|---|
| `consumed` (0) | binding ran / sequence cancelled | nothing |
| `passthrough` (1) | **Rust encoded it** (libghostty-vt, pane modes) and sent it to the focused pane | nothing (do not call interpretKeyEvents) |
| `pending` (2) | prefix pending | nothing (which-key arrives via onState) |
| `ignored` (3) | no target | may beep |

Native text inputs (palette field, connect-sheet OTP, prompt sheets) are Swift controls: their text goes via
`Intent.paletteQuery` / `connectSubmit`; keys that are not text editing (↑ ↓ ⏎ esc) still go to `keyEvent`
(core handles them while `focus == "palette"`: esc closes, ⏎ accepts, ↑/↓ move; esc on `sheet` cancels).
Any real (non-synthetic) key or mouse event stops a driving agent.

### MouseEvent

```c
MmuxMouseEvent { uint64 window; double x,y /*points, top-left*/; int32 kind /*down=0 up move drag scroll*/;
                 int32 button /*none=0 left right middle*/; uint8 mods; uint8 click_count; double dx,dy;
                 bool precise, synthetic; char* element /*optional hint*/; }
```
Core hit-tests the element tree: click in a pane focuses it (and encodes a mouse report if the app enabled
mouse tracking); drag on a split handle resizes; scroll in a pane → mouse wheel report or scrollback; clicks on
tabs / sidebar rows / inspector tabs / palette rows run the matching action. Swift may also handle chrome clicks
itself via typed intents — both are fine, but always forward the raw event so driving-stop + ctl `hit` work.

### PaneFrame (`onPaneFrame`) — D16

```json
{"pane":"01JD…/01JD…","seq":7,"cols":120,"rows":40,"full":false,
 "default_fg":"#d8dae5","default_bg":"#191b24",
 "cursor":{"x":4,"y":10,"visible":true,"blinking":false,"style":"block","color":null,"wide":false},
 "styles":[{"flags":0,"u":0},{"fg":"#ff6b6b","flags":1,"u":0}],
 "lines":[{"y":10,"runs":[{"x":0,"w":6,"t":"$ cargo","s":0},{"x":6,"w":4,"t":"你好","s":1,"wide":true}]}],
 "title":"cargo test","bells":0,
 "selection":{"start":[2,0],"end":[11,0]},"mouse_reporting":false}
```
- `lines` = changed rows only (all rows when `full`). Rows not listed are unchanged. Runs cover the whole row
  (blank cells are spaces); a run's graphemes each take 1 cell, or 2 when `wide`.
- `styles` is per frame; `s` indexes it. `fg`/`bg` absent = default colour. `flags`: bold 1, faint 2, italic 4,
  strike 8, overline 16, inverse 32, invisible 64, blink 128. `u`: underline 0 none 1 single 2 double 3 curly 4 dotted 5 dashed; `ul` underline colour.
- Rate: ≤120 Hz per pane; dirty rows between emissions are coalesced (union). `seq` gaps are normal.
- Draw it into `PaneView.term_rect` (cell size = viewport cell_w/cell_h).
- `default_fg`/`default_bg` are the app theme's terminal colours (`text` on `term` tokens; UX-1 C5), not
  libghostty-vt's built-in dark defaults. A theme change re-sends every pane as a `full` frame.
- `selection` (optional): core-owned text selection from mouse drags (forward raw mouse events; no local drag
  selection). `[x,y]` viewport cells, `start` before `end` in reading order, inclusive; absent = none. Draw it as
  a highlight. Copy: `mmux_core_selection_text(core, pane_ref)` (NULL = none). A plain click clears it.
- `mouse_reporting`: the pane's program has mouse tracking on, so drags go to it; shift+drag still selects.

### mmux:// scheme

`schemeFetch("mmux://<host>/<abs-or-~-path>")` → `{status, mime, body}`. Served by the daemon over a FETCH
channel (`resource.open{page}` on the page; one channel per page directory, reused for its assets; multi-part bodies
reassembled). 404 = missing, 403 = escapes the page directory, 502 = host not connected, 504 = timeout.
An inspector `page` tab's content is `{type:"page", url:"mmux://<host>/<path>"}`: load it in the WKWebView.
Fixture mode serves fixture `resources[].html` at its `url` (forge design.html) with 200 text/html; plugin tabs come
from `resources[].view` (workspace 2: todo tree + "add todo" form).

## 4. ctl UI requests (`onCtlRequest` → `ctlReply`)

`mmux ctl` runs in Rust (socket `<dataDir>/ctl.sock`, 0600, peer uid checked). Only pointer + shot (and raw keys
for native text fields) need Swift:

| `CtlUiRequest` | Swift does | reply |
|---|---|---|
| `click(window,x,y,button,count,mods)` | build NSEvents (down+up, clickCount) at x,y, send through `window.sendEvent` | `.success` |
| `move(window,x,y)` | mouseMoved / hover | `.success` |
| `drag(window,x,y,toX,toY,mods)` | down, a few dragged steps, up | `.success` |
| `scroll(window,x,y,dx,dy)` | scrollWheel event | `.success` |
| `keys(window,events:[KeyEvent])` | keyDown/Up into the first responder (native text field) | `.success` |
| `shot(window,out,scale,crop?,marks)` | render window (offscreen ok, no Screen Recording) at `scale`, crop (points), draw each mark label `[label]` at its rect, write PNG to `out` | `CtlUiResult(ok:true,path:out,w:px,h:px)` |
| `approve(window,agent,what)` | `[ctl] require_approval`: alert "claude wants to use pointer" (once per group per run). `what` ∈ pointer, keys, type, send-keys, run, shot, notify, read (F7: every ctl command belongs to one; `act` in config = all but read) | `.success` = allow, `.failure` = refuse |

Events synthesized for ctl must reach the core with `synthetic = true` (so they don't stop the driving agent).
The core computes `hit` and `state_after` itself and shows the ghost pointer (`ViewModel.driving`).
Errors: `CtlUiResult.failure("…")`. Unanswered requests time out after 10 s.

### ctl wire protocol (for `mmux-ctl` / agents; Swift doesn't need it)

JSON lines on the socket. `{"id":1,"cmd":"click","args":{"el":"insp.tab:doc"},"agent":"claude"}` →
`{"id":1,"ok":true,"result":{"hit":"insp.tab:doc","rect":{..},"point":[x,y],"state_after":{focus,mode,workspace,tab,pane,palette_open,pending_prefix,inspector_tab,driving}}}`
or `{"id":1,"ok":false,"error":"…"}`. `events` with `follow:true` streams `{"id":1,"event":{"type":…}}` lines.
Commands (all of §14): `state{path?} tree{window?,visible?} find{query} panes read-pane{pane,lines?,scrollback?}
events{follow?,topics?} run{command} keys{keys} type{text} send-keys{pane,keys} click/hover/move{x,y|el,right?,double?,mods?}
drag{x,y,to_x,to_y|el,to_el} scroll{x,y|el,dx,dy} shot{out,window?,el?,pane?,scale?,marks?} wait{for,timeout_ms?}
wait-message{name?,timeout_ms?} say{text} notify{text} help` (+ `message{text}` = what ⌃S a delivers). `call` is
client-side (raw request from stdin). CLI: `mmux-ctl [--socket P] [--agent NAME] <cmd> …` (`$MMUX_CTL` default).
Event types: `state, focus, toast, notify, pane_focused, pane_exited, pane_closed, host, connector, config_reloaded,
git_changed, command_finished, resource_open, prompt_text, message, agent_waiting, agent_stopped, input_dropped`,
wave 7: `resource_loaded, git{op,…}, nvim_open, plugin_result, worktree_created, layout_put, layout_adopted, session_attached`.
CLI: `mmux <command…>` (K3) sends `run{command}` to the app socket; `mmux skill install [--dir D] [--print]` (Z8).

## 5. Files the core owns (dataDir)

`ctl.sock`, `ctl.log` (action log), `journal/app.json` (+ `app.log`; windows, workspaces, tabs, inspector tabs; restored on start).
Config: `<configDir>/config.toml` or `$MMUX_CONFIG`; watched (250 ms poll), hot-reloaded, last good kept on error (diagnostics → toasts).
Host ids: the app keys hosts by a stable id derived from the host *name* (FNV-1a → ULID), known before connecting and
stable across runs (journal restore); the daemon's own host_id is not used as a key.

## 6. C memory rules (only relevant if bypassing the Swift wrapper)

Strings in: borrowed for the call. Strings out: free with `mmux_string_free`. `MmuxBytes` out: `mmux_bytes_free`.
Callback strings: borrowed during the callback. `observer.release(ctx)` is called exactly once (also when
`mmux_core_new` fails). Status codes: `0` ok, `-1` invalid arg, `-2` shut down, `-3` not found, `-4` internal.

## 7. Final fix round — Swift ⇄ Rust coordination (2026-11-30)

Swift-side requests (Rust owns these; Swift already renders the result once present, additive only):

| # | Finding | Root cause (Rust side) | Request |
|---|---|---|---|
| S→R1 | visual #2 diff-split: no old-side line numbers | `fixture.rs` builds `DiffLine{old_no: None}` for every fixture line (`-|…` rows have no number) | compute `old_no` from the hunk header's `-old_start` (ctx + del advance it) so `SplitRow.left.no` / `line.old_no` are set |
| S→R2 | visual #3 stray hollow cursor after `140:9` on nvim's statusline | fixture nvim screen ends on the statusline, so the VT cursor sits there; Swift draws core's cursor | end the nvim fixture output with `ESC[<row>;<col>H` (buffer line 140, col 9) |
| S→R3 | visual #12 / QA: `fanout.rs:1` clipped instead of wrapped | `three-hosts.json` shell panes (atlas `test`, forge `bench`) start with `ESC[?7l` → `clip_nowrap` crops at cols | drop `ESC[?7l` from shell panes (keep it for nvim) so text wraps at the PTY cols |
| S→R4 | exited/dead actions (decision) | Rust landed `PaneView.actions: [KeyHint{key,title}]` (keys live, no ids) — Swift decodes it as-is (`id` optional) and draws it as one dim line at the pane bottom, not in the header (the header has no room without truncating the path, which the decision forbids); please update the view.rs doc comment. Original request: | `PaneView.actions: [{id, key, title}]?` e.g. `[{id:"pane.restart:<host>/<pane>",key:"⏎",title:"restart"},{id:"pane.close:<host>/<pane>",key:"⌃S x",title:"close"}]` for exited/dead panes; `click_element` runs them. Swift draws them as one dim hint line at the pane bottom (element ids reported in `frames`) and hides the cursor when `exited` or `conn=="dead"`. Note `mouse_event` returns early for any point inside a pane rect — check `m.element` for `pane.restart:`/`pane.close:` before the pane branch, or clicks on the hint never reach `click_element` |
| S→R5 | QA B3c `plugin.act:0` "no frame" | — | none: Swift now reports the form submit under its action id (`plugin.act:<n>`) and sends the mouse with element hint `plugin.form.submit` so core does not run the action a second time without values |
| S→R6 | visual #10 plugin-invalid | `PluginBody::Invalid{message}` text is developer-facing | optional: `PluginBody::Invalid` + `detail?` / `supported?:[String]`; Swift renders "<plugin> can't show this view" + muted message + text actions `Open plugin.toml · Reload` (ids `plugin.open_manifest`, `plugin.reload`) — please make `click_element` handle those two ids |

Swift-only (no core change): header state as plain text (no pill), pane-header baseline, split diff (wrap, both gutters),
page tab edge to edge, text actions instead of outlined buttons, inspector tab overflow, popover clamping at small sizes,
plugin form persistence / ⏎ submit / Tab between fields.
Swift also dims the pane-header machine dot when `conn` is `stale|reconnecting|dead` (same 45% as the sidebar's `off`);
if core starts sending a dimmed `header.machine_color` instead, tell Swift and it drops its own dim (one source).
Swift sends `palette_close` / `picker_close` on a click outside the popover (QA m6).

### 7.1 Rust → Swift (final fix round, additive; Rust landed these)

Replies to S→R1…R6:

| # | Status | What core sends now |
|---|---|---|
| S→R1 | done | fixture `DiffLine.old_no` from the hunk header + explicit new numbers (elided excerpts keep a running old−new offset) |
| S→R2 | done | nvim fixture screen ends with `ESC[7;15H` (buffer 140:9) |
| S→R3 | done | `test` / `bench` shell panes no longer start with `ESC[?7l` (nvim keeps it) |
| S→R4 | done | `PaneView.actions: [PaneAction{id,key,title}]`, ids `pane.restart:<host>/<pane>` / `pane.close:<host>/<pane>`; `click_element` runs them; `mouse_event` checks the hit id before the pane branch. Exited screens: `content_alpha` 0.6. ⏎ on a focused exited/dead pane restarts it in the same slot (same host/kind/cwd); other keys are swallowed |
| S→R5 | — | nothing needed |
| S→R6 | done | `click_element("plugin.reload")` reopens the active plugin tab; `plugin.open_manifest` opens `~/.local/share/mmux/plugins/<id>/plugin.toml` on the plugin's host as a file tab |

New / changed fields (all `#[serde(default)]`, older Swift ignores them):

1. **Host state, one source (V7).** `MachineDot.color` and `PaneHeader.machine_color`, `focus_line`, status `machine` are already dimmed (mixed 55% toward `term`) when the host isn't connected; `MachineDot.off: bool` added. `HostRow.color` and `host_colors` stay full (the row dims itself via `off`). **Swift: drop your own header-dot dim.** The connect sheet's host label (`connecting…`) is no longer `off` (V24).
2. **Machine palettes (V8).** Built-in `machine` colors changed so none shares a hue (±20°) with ok/err/warn/addfg/delfg (graphite `#8fb8ff #f59261 #6fd3e0 #e58fff …`, dracula `#bd93f9 #ffa86c #8be9fd #ff79c6 …`, nightfall `#c9a8ff #c3e06f #7fe0e0 #ff8fd6 …`, paper `#3d6fd9 #c03f0c #1b8a8f #b8409a …`). Swift copies in `Theme.swift` / test JSON are Swift's to refresh; core always sends the colors in the view model.
3. **Terminal palette (V1).** Each theme's 16 ANSI colors are loaded into the emulator; frame `styles[].fg/bg` already carry them (paper's 16 are ≥ 4.5:1 on `#fbfbfa`). A theme change re-sends full frames. Nothing for Swift.
4. **Palette dialogs (B2, M10).** `PaletteView.mode`: `commands` | `prompt` | `confirm`; `PaletteView.placeholder?` (prompt mode, e.g. `New name for tab 1`). Prompt: the input is the answer, one row shows `Rename tab “x”`, ⏎ runs it. Confirm: rows `[⚠ Close tab “1” and its 3 panes, Cancel]`. Rename tab / session, worktree branch and commit message use this instead of the `prompt_text` event (no longer emitted for them).
5. **Empty states (M11, m9).** `WindowView.empty?: {title, detail, hints:[KeyHint]}` when the workspace has no panes (draw centred in `pane_area`); `InspectorView.empty?` when no inspector tab is open.
6. **Status (m8, m14).** `StatusView.zoomed: bool` (+ an `unzoom` hint); idle main mode now always has hints (`⌘K commands`, `⌃S keys`).
7. **Connect sheet (m3).** `ConnectView.digits?: 6` (accept exactly N digits) and `error?: "Enter the 6-digit code (digits only)"` after a bad submit (sheet stays). Fixture connector steps now take 450 ms each.
8. **Geometry (V12).** `term_rect` / cols / rows honour Ghostty `window-padding-x/y`. **Swift: drop `padOverride`** and draw at `term_rect`. ui-test can set padding with `@intent {"intent":"ghostty_config","path":"g","text":"window-padding-x = 20\nwindow-padding-y = 10\n"}` instead of the `@vm terminal` overlay.
9. **Toasts (M14).** Toasts expire in core (info 4 s, warn 6 s, error 8 s) via `ToastDismiss`; identical toasts replace each other (new id); the config-error toast clears on the next valid config. Swift needs no timer.
10. **Element tree (M7).** While the picker is open: `picker.input`, `picker.host:<name>`, `picker.item:<i>` (Swift's existing frame ids match).
11. **Focus (m13).** A focused `plugin.*` text field makes `focus == "plugin:<id>"`; blur → `pane`.
12. **Palette keys (M13, m6).** In the palette, the prefix chord appends `⌃S ` to the query (key lookup) instead of arming the prefix; ⌘K toggles it closed; any other global chord closes the palette, then runs. A left click outside palette/picker closes it in core too.
13. **ctl (M3–M6, m10, m11, approvals).**
    1. `click/drag --el` press a point that hit-tests to the element (not its centre when covered).
    2. Pointer commands clear the ghost pointer / "is driving" 1.2 s after the command (`AgentIdle`, no `StopAgent`); hover/move/scroll never set "opening …"; `say` expires (6 s, `ttl_ms`).
    3. `run` answers `ok:false` with the error text when the command raises an error toast.
    4. `state_after` waits (≤ 2 s) for pending pane spawns; `type` reports `hit` = text field id / `pane:<host>/<id>` / focus area, computed before dispatch.
    5. Pane refs: `host/<prefix>`, a bare host with one (visible) pane, `focused`, or a fixture pane key (`test`).
    6. `mmux-ctl` piped: one line per reply — compact result JSON, or `{"ok":false,"error":…}` (exit 1).
    7. Test-only (fixture mode): `{"cmd":"approve","args":{"group":"pointer|keys|…|act"}}` pre-approves a `[ctl] require_approval` group.
14. **R→S1 (Swift, frames).** j-inspector (VM, 2026-11-30): after `Stage all` the header shows `Unstage all` (core sends `unstage_all_id: "insp.diff.unstage_all"`, `staged: true`), but `click --el insp.diff.unstage_all` → "no element": the header action's frame is still reported under the old id. Please report the header action frame under `sub.action_id`.

### 7.2 Swift → Rust (after the core freeze)

| # | Status | Request |
|---|---|---|
| S→R7 | done (core, round 2) | R→S1 follow-up: Swift reports the staged header action frame as `insp.diff.unstage_all` (`FinalFixTests.testUnstageAllFrameIsReported`), but ctl resolves `--el` through core's element tree, and `crates/mmux-model/src/element.rs:128` only adds `d.stage_all_id`. When `d.staged`, push `Element::new(&d.unstage_all_id, "button", "Unstage all …").at(f(&d.unstage_all_id, None))` instead. Until then j-inspector step 12 answers `no element insp.diff.unstage_all`. |

### 7.2 Rust → Swift, round 2 (additive)

| # | What core does now | Swift |
|---|---|---|
| S→R7 | done: element tree has `insp.diff.unstage_all` when staged; empty ids are skipped | — |
| V8 | machine palettes replaced (4 per theme, hue ≥ 40° from ok/warn/err/delfg and each other, ΔE2000 ≥ 30 vs those): graphite `#2dbcfb #c011ac #0f7e87 #1563e3`, dracula `#92dbfe #d614cd #028884 #0f74f7`, nightfall `#4fb9fe #fc18bc #117e84 #4854f9`, paper `#189cc7 #d943ed #022c59 #293701` | refresh `Theme.swift` copies / test JSON (core always sends colors) |
| N2 | `ConnectView.color` = the host's full color; new `ConnectView.on_color` (≥ 4.5:1 on `color`) for the Verify label; `connecting` hosts are never `off` (header, dots, status) | draw Verify text in `on_color` |
| m2/N11 | clean diff: `summary: "No changes"`, `stage_all_id: ""`, `unstage_all_id: ""` | when `stage_all_id` is empty, show `summary` and no action (today Swift builds "0 files +0 −0 Stage all" from the counts) |
| N1 (QA) | `mouse_event` Left Down whose hit/element is `palette.item:<n>` / `picker.item:<n>` / `picker.host:<h>` runs the row (click_element); any other hit inside `palette*`/`picker*` is swallowed — never reaches the pane | send the element hint (or rely on the frame) as now |
| N4 | single hunk click → `nvim.open` but focus stays `inspector:diff` (s/u/d act on the diff); double-click → focus moves to the nvim pane | pass `click_count` |
| N3 | in prompt / confirm mode the prefix chord closes the dialog and arms the prefix (never typed as text) | — |
| N12 | `⌃S X` on a tab with > 1 pane opens the palette confirm (`mode:"confirm"`) | — |
| N16 | `reload-config` always toasts (`Reloaded config.toml` / `config.toml unchanged`; errors keep the config toast) | — |
| m12 | config toast message is one line | — |
| N6 visual | unchanged: `old_no` is set on `-` rows for split view | unified view: draw `new_no` only (blank on `-` rows) |

Swift (round 2): all rows above handled: `on_color` drawn (fallback: best-contrast ink), empty `stage_all_id` → core summary and no action, `Theme.swift` palettes refreshed, unified `-` rows blank, element hint + `click_count` sent as before.

### 7.3 Rust → Swift, round 3: machine palettes (replaces the §7.2 V8 row)

Slot order in every theme: 0 blue (local Mac) · 1 amber/orange (atlas) · 2 green (forge; paper: teal) · 3 rose (prod-box) · 4 violet · 5 teal/cyan.

| theme | machine (6 slots) | other token change |
|---|---|---|
| graphite | `#14abeb #b87750 #73a440 #cd5ea9 #9c95f9 #12968c` | — |
| dracula | `#26aaf1 #da892b #7ba22f #e448a5 #a396e8 #01aea1` | — |
| nightfall | `#1a8bdd #aa7e46 #74972f #dd5885 #b091e9 #009690` | — |
| paper | `#055987 #9b4004 #0594a3 #d95ba7 #6c4776 #897cdb` | `warn` `#a86f00` → `#7f6b00` (ochre, 5.1:1) |

Rule (crates/mmux-model/tests/theme.rs `machine_colors_never_collide_with_meaning_colors`): ΔE2000 ≥ 20 from ok/warn/err/addfg/delfg, amber ≥ 25 from warn, ≥ 20 between slots, C* ≥ 30, L*/C* bounds, ≥ 3:1 on term/insp/side. Swift: sync `Theme.swift` and test JSON.

## 8. herdr layouts (h13 engine, h14 canvas)

One herdr engine per core (`crates/mmux-ffi/src/herdr.rs`, thread "herdr"). Swift: `MmuxCore.herdr*` in
`swift/Sources/MmuxCore/Herdr.swift`; the app starts it at launch (`app/Sources/mmux/HerdrBridge.swift`) and installs
`HerdrCanvasView` (MmuxUI), which stays hidden until a frame carries a `layout`.

| C | Swift | Notes |
|---|---|---|
| `mmux_herdr_start(core, options_json, measure, ctx, &err)` | `herdrStart(options:measure:)` | options `{home, layout, theme, clock_ms, seed}`; home default `$MMUX_HERDR_HOME`, else `<config>/herdr` (app) |
| `mmux_herdr_stop` | `herdrStop()` | joins the engine thread |
| `mmux_herdr_set_layout(core, name\|NULL\|"off", &err)` | `herdrSetLayout(_:)` | also the palette command `herdr layout <name>\|off` |
| `mmux_herdr_set_theme`, `mmux_herdr_reload` | `herdrSetTheme(_:)`, `herdrReload()` | `herdr theme <name>`, `herdr reload` |
| (command only) | `herdr enable\|disable\|toggle <skin>`, `herdr skins` | skins on/off (`<home>/.state/skins.json`); the model gets `Intent::HerdrSkins` for the palette rows (docs/herdr.md §9) |
| `mmux_herdr_input(core, json) → effects` | `herdrInput(_:)` | blocks until the engine ran it: call off main |
| `mmux_herdr_frame(core, now_ms) → frame` | `herdrFrame(nowMs:)` | ≤ 50 ms wait, NULL = missed (late frame's effects/diags come next call) |
| `mmux_herdr_state` | `herdrState()` | `{running, home, layout, theme, diags}` |
| `mmux_herdr_resend_svgs` | `herdrResendSvgs()` | next frame re-sends every svg's paths |

Return codes: `0` ok, `-1` bad argument / engine error (`err_out` set), `-2` shut down, `-3` engine not running, `-4`
internal. Measure callback `MmuxHerdrMeasureFn(ctx, text, family, size, weight, italic, max_w /* <0 none */, &w, &h)`
runs on the herdr thread; the app's is `HerdrText.measure` (CoreText, same line breaking as drawing).

Frame JSON `{layout, items, svgs, drag_regions, cursor, traffic_lights, next_wake_ms, effects, diags, focus}`:
- `items`: `DisplayItem` serde (`t`: `rect|text|image|svg|push_clip|pop_clip|slot`), back to front, window points.
  `svg` items carry `svg_id`; that id's `SvgPaths` arrive once in `svgs` (cache them). `slot.kind`: `pane`
  (`pane` = `<host>/<pane>`, `padding` = `[vertical, horizontal]`) or `native` (`mmux.sidebar|inspector|status|palette`).
- `effects`: `{t, v}`: `play_sound, set_badge, set_title, open_url, focus_pane, pick_folder, pick_files,
  start_window_drag, log, clipboard, maximize`. `diags`: new `{file, line, msg, level}` since the last frame.
- `focus`: the herdr focus handle holding the keyboard (null = none). While set (and the user has not clicked a
  terminal since), the canvas sends keys to herdr and reports `text_field_focus("herdr.input")` so ctl keys
  reach Swift too; otherwise keys go to core → the focused pane.

Input JSON `{t, v}`: `resize{w,h,scale}`, `mouse_move{x,y,mods}`, `mouse_down{x,y,button 0|1|2,clicks,mods}`,
`mouse_up`, `scroll{x,y,dx,dy,lines,phase}`, `key{key (GPUI name), chars, mods, held}` (⌘V = key `paste` with the
clipboard text in `chars`), `drop{x,y,paths}`, `window_active`. `mods = {shift,ctrl,alt,cmd,function}`.

Canvas (Swift) rules: z order = display order (a transparent layer view per run of items between slots, so
overlays sit above panes); `Slot::Pane` hosts a `PaneView` (no mmux header / focus line; grid inset by padding);
`Slot::Native` reparents RootView's sidebar / inspector / status into the slot (palette stays a root popover);
next frame at `next_wake_ms`, else a 250 ms poll; animated GIF/WebP/APNG frames advance on a timer only while
the window is visible; UI tests (`MMUX_HERDR_CLOCK_MS`) freeze both.
