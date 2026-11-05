# herdr compatibility: contracts

Goal: mmux runs herdr-app **themes**, **layouts** and **JS mods** unchanged. The acceptance target is Pixel HQ
(`harness/ref/px`, MIT) plus the herdr-app default mods it reaches (`harness/ref/app/defaults/mods`, Apache-2.0).

`harness/INVENTORY.md` is the API inventory: every format key, `herdr` export, command, gpui-kit method with call
counts and tier (P0 = Pixel HQ needs it). Read the sections your bead touches. `harness/ref/` holds the reference
copies (gitignored): `app/` = herdr-app docs, `defaults/` mods + `AGENTS.md` + `herdr.d.ts`, `api/gpui-kit.d.ts`;
`px/` = Pixel HQ; `ex/` = herdr-layout-examples.

## Clean-room rule (hard)

- Allowed to read: herdr-app **docs, `.d.ts`, JSON, mod/layout JavaScript, READMEs** (all under `harness/ref/`), Pixel HQ.
- **Never read herdr-app's or herdr's Rust/implementation source** (`crates/`, `src/`, `~/scratch/herdr`), not even to "check".
  Behavior the docs leave open (theme derivation, `hc --json` shapes, toast timeout…) is **decided here**, not copied.
- No copyleft deps (`THIRD_PARTY.md`, `deny.toml`). New deps only through the orchestrator.

## Decisions (settled with the user)

1. Engine: **Boa** (`boa_engine` 0.22, MIT/Unlicense) for JS, **taffy** 0.16 (MIT) for flexbox. One JS realm for all mods.
2. Model map: **herdr space = mmux session**. Each session exposes exactly one herdr tab (its pane layout). Workspace is
   exposed as `space.workspace` (extra field). `machine` = the session's host name (`null` = local Mac).
3. **`hc` shim + OSC 7501 + pane labels** live in mmuxd so Pixel HQ's scripts run unchanged on any host.
4. **Layout owns the window** when a herdr layout is active. mmux native panels become named built-in blocks.
   No herdr layout selected → today's mmux UI, untouched.
5. Home: `~/.config/mmux/herdr/` (env `MMUX_HERDR_HOME` overrides; tests always set it), laid out exactly like
   herdr-app's home. `mmux herdr import` copies from `~/.config/herdr-app/` once; `mmux herdr add <git-url|owner/repo>`.
6. SVG: our own **SVG subset** parser in Rust (path/rect/circle/ellipse/line/polyline/polygon/g, fill/stroke/opacity,
   transforms, viewBox). No resvg/usvg (MPL). Raster images + animated GIF/WebP are decoded by **macOS (ImageIO)** in Swift.
7. Text measurement is a host callback: CoreText in the app, a fixed-advance measurer in tests.
8. `fetch` = spawn `/usr/bin/curl` (no HTTP crate). `exec` = login-shell env, `on: <machine>` via mmuxd `resource.exec`.
9. Fonts: not bundled (OFL isn't on the allow list). Missing families fall back: mono → `SF Mono`/`Menlo`, sans → system.

## Crate layout

New crate `crates/mmux-herdr` (lib). Module = file; each bead owns the files listed in its spec.

```
src/lib.rs            re-exports; Engine / EngineHandle            (h01)
src/home.rs           Home: paths, listing, import, add            (h02)
src/formats/{theme,layout,modjson,settings,keys,programs}.rs        (h02)
src/derive.rs         theme → 23 tokens; herdr theme ⇄ mmux Theme   (h03)
src/layout/{tree,engine,builtin}.rs   layout JSON → taffy → Frames  (h04)
src/js/{runtime,loader,storage,timers,net}.rs  Boa host             (h05)
src/kit/{element,style,builders,parse}.rs     gpui-kit element tree (h06)
src/render/{display,paint,text,svg,motion}.rs element tree → DisplayList (h07)
src/events.rs         hit-test + dispatch                           (h08)
src/api/{data,herdr_mod,commands,shared}.rs   the "herdr" module    (h09)
src/overlay.rs        overlays, toasts, prompt/confirm               (h12)
tests/…               per bead
```

## Core types (h01 writes these signatures; later beads fill bodies)

```rust
// geometry / paint
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);          // parse "#rgb|#rrggbb|#rrggbbaa"
pub enum Paint { Solid(Rgba), Linear { angle_deg: f32, stops: Vec<(f32, Rgba)> } }
pub struct Corners { pub tl: f32, pub tr: f32, pub br: f32, pub bl: f32 }
pub struct FontSpec { pub family: String, pub size: f32, pub weight: u16, pub italic: bool }

// what the app draws, in window points, back-to-front
pub enum DisplayItem {
    Rect   { rect: Rect, fill: Option<Paint>, radius: Corners, border: Option<(f32 /*w*/, Rgba)>, shadow: Option<Shadow>, opacity: f32 },
    Text   { rect: Rect, text: String, font: FontSpec, color: Rgba, align: TextAlign, truncate: bool, line_height: f32, opacity: f32 },
    Image  { rect: Rect, path: PathBuf, fit: ImageFit, radius: Corners, opacity: f32, grayscale: bool },
    Svg    { rect: Rect, paths: Arc<SvgPaths>, tint: Option<Rgba>, rotate_deg: f32, opacity: f32 },
    PushClip { rect: Rect, radius: Corners }, PopClip,
    /// a live mmux surface the app composites here: a terminal pane, or a native mmux panel
    Slot   { rect: Rect, slot: Slot },
}
pub enum Slot { Pane { pane: String /*mmux pane id*/, padding: f32, opacity: f32 }, Native { name: String } }
pub struct Frame { pub items: Vec<DisplayItem>, pub drag_regions: Vec<Rect>, pub cursor: CursorKind,
                   pub traffic_lights: Option<(f32, f32)>, pub next_wake_ms: Option<u64> /*motion/timers*/ }

pub trait TextMeasure: Send + Sync { fn measure(&self, text: &str, font: &FontSpec, max_w: Option<f32>) -> (f32, f32); }
pub struct MonoMeasure; // tests: advance = 0.6*size per char, height = 1.25*size

// mmux ↔ herdr data bridge, implemented by mmux-ffi (h13) and by test fakes
pub trait HerdrData: Send + Sync {
    fn snapshot(&self) -> DataSnapshot;                     // cheap clone of the current live data
    fn run(&self, cmd: &str, args: serde_json::Value) -> Result<serde_json::Value, String>;
    fn exec(&self, req: ExecReq) -> oneshot::Receiver<ExecResult>;   // tokio oneshot
    fn hc(&self, args: Vec<String>) -> oneshot::Receiver<ExecResult>;
}
pub struct DataSnapshot {   // serde shapes = herdr.d.ts (INVENTORY §2.1); generation bumps on any change
    pub generation: u64, pub machines: Vec<Value>, pub spaces: Vec<Value>, pub agents: Vec<Value>,
    pub panes: Vec<Value>, pub terminals: Vec<Value>, pub focused: Option<Value>, pub keys: Vec<Value>,
    pub settings: Map<String, Value>, pub window: Value, pub updates: Value,
}

pub enum Input {
    Resize { w: f32, h: f32, scale: f32 },
    MouseMove { x: f32, y: f32, mods: Mods }, MouseDown { x, y, button: u8, clicks: u8, mods }, MouseUp { … },
    Scroll { x, y, dx: f32, dy: f32, lines: bool, phase: u8 }, Key { key: String, chars: Option<String>, mods, held: bool },
    Drop { x, y, paths: Vec<String> }, WindowActive(bool), Tick { now_ms: u64 },
}
pub enum Effect {           // things only the app can do
    PlaySound(PathBuf), SetBadge(Option<String>), SetTitle(Option<String>), OpenUrl(String),
    FocusPane(String), PickFolder { req: u64, prompt: Option<String> }, PickFiles { req: u64, multiple: bool },
    StartWindowDrag, Log { level: u8, msg: String },
}

pub struct Engine { … }     // !Send (owns the Boa context); lives on one "herdr" thread
impl Engine {
    pub fn new(home: Home, data: Arc<dyn HerdrData>, measure: Arc<dyn TextMeasure>) -> Self;
    pub fn set_layout(&mut self, name: Option<&str>) -> Result<(), Vec<Diag>>;   // None = herdr off
    pub fn set_theme(&mut self, name: &str) -> Result<(), Vec<Diag>>;
    pub fn input(&mut self, ev: Input) -> Vec<Effect>;
    pub fn data_changed(&mut self);                     // coalesced: re-render at next frame()
    pub fn frame(&mut self, now_ms: u64) -> Frame;
    pub fn diags(&self) -> Vec<Diag>;                   // JS errors, bad files; shown as toasts by the app
}
pub struct EngineHandle;    // Send: spawns the thread, sends Engine calls over a channel, frame() is sync w/ 50 ms timeout
pub struct Diag { pub file: String, pub line: Option<u32>, pub msg: String, pub level: Level }
```

## Element model (h06 → h07/h08)

- `kit::Element` is a retained node built by JS each render: `{ kind: Div|Text|Image|Svg|Input, id: Option<String>,
  style: Style, hover: Option<Box<Style>>, active: Option<Box<Style>>, children, text, handlers: Handlers, motion: Vec<Motion> }`.
- `Style` holds layout (→ `taffy::Style`) and paint fields. One struct; builders set fields; `parse.rs` parses `Length`
  (`number|"Npx"|"Nrem"|"N%"|"auto"`, rem = 16 px) and `Color`.
- `Handlers` hold Boa `JsFunction`s keyed by event name. Elements are **consumed once** per render (GK:557).
- Element ids are scoped per view copy: `<copy_id>/<id>`. Hover/active/focus state is keyed by the scoped id and survives re-renders.
- `.loop/.transition/.spring/.frames/.spin` record `Motion` entries; h07 animates them on the host clock **without** calling render.
  `left/top/width/height` motion re-runs taffy for that subtree only.

## The herdr module (h09)

- Every export in INVENTORY §2 P0 + P1. P2 exports exist and return a documented stub (`null`/`[]`).
- Live data reads go through the current `DataSnapshot`. Invalidation is **coarse**: any `generation` change or
  `setShared` → every live copy re-renders, coalesced to ≤ 1 render per copy per frame.
- `run(name, args)` → command table in `api/commands.rs` mapping herdr names → mmux commands (`HerdrData::run`).
  Unmapped → `Diag` warning once per name, returns `null`. `"<mod>.<cmd>"` → that mod's `nextCommand()` queue (cap 64, drop oldest).
- `shared`/`setShared` persist to `<home>/shared.json` (atomic write). `localStorage` = per (mod, props-hash) JSON file under
  `<home>/.state/storage/`. `readTextFile` ≤ 1 MiB; `writeTextFile` compare-and-swap, atomic.
- `exec`: 8 MiB cap, default timeout 30 s, max 600 s, env from the user's login shell (captured once).
- Mapping of mmux → herdr shapes (in `HerdrData::snapshot` of h13):
  - space `{id: session_id, index, name, named, folder: cwd, machine: host|null, branch, active, status, tabs:[one tab], workspace}`
  - tab `{id: "<session>:t", index: 0, name, named:false, active:true, status, panes, zoomed, settled, …}`
  - pane/terminal `address` = `t<pane-index>` for local, `<machine>/t<n>` remote; `labels` from mmuxd pane labels.
  - status: OSC 7501 `state` if the pane reported one, else mmux `Status` (Running→working, Waiting→blocked, Done→done, Idle→idle).

## Built-in blocks (h04)

A layout block whose `content.mod` names one of these renders a `Slot::Native` (the app draws mmux's own view there):
`mmux.sidebar`, `mmux.inspector`, `mmux.status`, `mmux.palette`. herdr's shipped mods (`files`, `changes`, `spaces`, `tabs`,
`picker`, `menu`, …) are **real JS mods** vendored from herdr-app defaults (Apache-2.0, h15), not native blocks.
`{tab:"active", pane:{…}}` blocks lay out the focused session's panes (mmux split tree) as `Slot::Pane`s with herdr pane frames.

## Daemon side (h10, h11)

- `mmux-proto`: methods `pane.label.set {pane, set: {k: v|null}}`, `pane.label.get {pane}`; `PaneInfo.labels: BTreeMap<String,String>`
  (serde default); event `pane.labels`. Limits: 64 labels/pane, key `[a-z0-9_.-]{1,64}`, value ≤ 1 KiB.
- OSC 7501 in `crates/mmuxd/src/osc.rs`: `ESC ] 7501 ; k=v(:k=v)* (BEL|ST)`; keys `state` (`working|blocked|idle|done`),
  `app`. New `Mark::AgentStatus { state, app }` → pane `agent_status` field + event. Unknown keys ignored.
- Every pane's env gets `HC_TERMINAL_ID=<address>` and `HERDR=1`-style marker `MMUX_HERDR=1`.
- `hc` shim = a second binary in `mmux-cli` (`src/bin/hc.rs`), installed beside `mmux`. Subset: `ls [--json]`, `get <addr> [--json]`,
  `label <addr> k=v… [k=]`, `send <addr> <text>`, `machine ls|add|rename [--json]`. JSON shapes are ours, documented in
  `docs/hc.md` (fields Pixel HQ reads: INVENTORY §2.1 `terminals()`).

## FFI + Swift (h13, h14)

- `mmux-ffi`: `mmux_herdr_start(home)`, `_set_layout`, `_set_theme`, `_input(json)`, `_frame(now_ms) -> json` (DisplayList as
  compact JSON; images/svg by path or `svg_id` + one-time `svg` table), text-measure callback registered from Swift.
- Swift `HerdrCanvasView` (AppKit, draws the DisplayList with CoreGraphics/CoreText/ImageIO, hosts `PaneView`s at `Slot::Pane`
  rects and native views at `Slot::Native`), shown instead of `RootView`'s chrome when a layout is active.
- Palette commands: `herdr layout <name>`, `herdr layout off`, `herdr theme <name>`, `herdr reload`.

## Testing rules

- Headless first: every bead proves itself with `cargo test -p mmux-herdr --test <file>` using `MonoMeasure` and a fake
  `HerdrData`. Golden display lists are JSON under `crates/mmux-herdr/tests/golden/`.
- Pixel HQ fixture: `crates/mmux-herdr/tests/fixtures/` gets a copy of `harness/ref/px` and the vendored defaults (h15 owns it).
- GUI only via `scripts/vm-run.sh`. Never launch the app on the host. Never touch the real `~/.config/mmux` or `~/.config/herdr-app`.
- Clippy clean: `cargo clippy -p mmux-herdr --all-targets -- -D warnings` (plus any crate you touch).

## Changes since the plan (from closed beads)

- h01: core types live in `src/types.rs` (re-exported from lib.rs); changes to them go through the orchestrator.
  JSON: `Paint::Solid` = `{"solid":[r,g,b,a]}`; `DisplayItem` tagged `t`, `Slot` tagged `kind` (snake_case); `Input`/`Effect` = `{t, v}`.
  Added `Mods{shift,ctrl,alt,cmd,function}`, `ExecReq{command,args,cwd,on,timeout_ms}`, `ExecResult{code,stdout,stderr}`,
  `Shadow{dx,dy,blur,spread,color}`, `CursorKind`, `TextAlign`, `ImageFit`, `Level`. `EngineHandle::frame()` → `Option<Frame>`.
- Boa: `Context` is !Send (engine thread "herdr"); loader hook is async with `&RefCell<&mut Context>`; promises settle only
  on `ctx.run_jobs()`, the default executor has no timers (h05 installs its own). `js/loader.rs` has `MemLoader`. Crate `rust-version = "1.91"`.
