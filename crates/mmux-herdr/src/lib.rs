//! herdr-app compatibility for mmux: themes, layouts and JS mods rendered to a display list.
//!
//! `Engine` owns the Boa runtime (`!Send`) and lives on one "herdr" thread; `EngineHandle` is the `Send` front
//! the app talks to. Core types are in [`types`] (CONTRACTS "Core types") and re-exported here.
//!
//! One [`Engine::frame`] (h13 assembly of h03–h12):
//! 1. `rt.tick(now)`; the bridge's data change → `api.data_changed()`; `api.poll` (async results, mod commands,
//!    coalesced invalidation); layout commands (`layout.show/hide/toggle/resize/select/set`) → the layout engine;
//!    the UI queue → [`overlay::Overlays::apply`]; toast timeouts; effects (`api.take_effects`, the kit
//!    clipboard) are queued for [`Engine::take_effects`].
//! 2. Layout pass ([`layout::LayoutEngine::frames`]) with the focused session's split tree (the active space's
//!    tab carries it as the extra field `tree`, a [`layout::PaneTree`] in JSON).
//! 3. One view copy per mod block, visible pane header (props `{...header props, pane}`), floating block and
//!    stack-header mod, keyed by place; copies whose place is gone are closed. Dirty copies re-render.
//! 4. Paint: the layout's items with each view's items inserted at its `z`, then overlays; then
//!    `Events::after_frame` (`on_size_change`).
//!
//! Input goes through [`overlay::Overlays::dispatch`] over the views (back to front). A press on a resizable
//! layout divider drags it instead. Unhandled keys look up `keys.json` (`layout:<name>`, then `global`).
//! A double click on a `window_drag` region that no handler took → [`Effect::Maximize`].

pub mod api;
pub mod audit; // mod-audit
pub mod check;
pub mod derive;
pub mod events;
pub mod formats;
pub mod home;
pub mod js;
pub mod kit;
pub mod layout;
pub mod overlay;
pub mod render;
pub mod skins; // skins on/off, rm/restore
pub mod types;

use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Map, Value};

use api::{HerdrApi, UiRequest};
use events::{Events, Layer};
use formats::keys::{Action, Chord, KeyMods, KeysFile, Scope};
use formats::layout::{Layout, Size};
use formats::settings::{Appearance as SettingsAppearance, Settings};
use formats::ThemeRef;
use js::{CopyId, Runtime};
use kit::element::take_root;
use layout::{
    BlockContent, DividerRef, Env, Frames, LayoutEngine, LayoutState, PaneTree, SplitAxis,
};
use overlay::{FrameLook, Overlays};
use render::{Assets, RenderCx, RenderHost, Scene, TextDefaults};

pub use home::Home;
pub use render::svg::{PathCmd, SvgPath, SvgPaths};
pub use types::*;

/// How long `EngineHandle::frame` waits for the herdr thread before giving up on this frame.
pub const FRAME_TIMEOUT: Duration = Duration::from_millis(50);
/// Theme used when neither the layout nor settings.json names one.
pub const DEFAULT_THEME: &str = "graphite";
/// At most this many diagnostics are kept (oldest dropped).
pub const MAX_DIAGS: usize = 256;

/// Room around the window buttons' spot that reveals them when the layout did not place them.
pub const TRAFFIC_LIGHTS_REVEAL: f32 = 12.0;

/// `titlebar: "none"` without `traffic_lights`: the layout says nothing about where the macOS window buttons go,
/// so it left them no room (the gallery layouts draw a logo or title there). Decided here: they stay hidden
/// until the pointer is over their spot (default [12, 16]) or the [`TRAFFIC_LIGHTS_REVEAL`] px around it, the way
/// a full-screen window shows its title bar. A layout that sets `traffic_lights` gets them shown there always.
pub fn lights_hidden(frames: &layout::Frames, pointer: Option<(f32, f32)>) -> bool {
    let Some(r) = frames.traffic_lights_rect.filter(|_| !frames.traffic_lights_placed) else {
        return false;
    };
    let zone = Rect::new(0.0, 0.0, r.right() + TRAFFIC_LIGHTS_REVEAL, r.bottom() + TRAFFIC_LIGHTS_REVEAL);
    !pointer.is_some_and(|(x, y)| zone.contains(x, y))
}

/// One view copy placed by the layout.
struct View {
    /// `b:<block path>`, `h:<pane>`, `f:<floating key>`, `s:<stack path>`.
    key: String,
    mod_name: String,
    props: Value,
    copy: CopyId,
    scene: Option<Scene>,
    region: Rect,
    /// Insert before the layout's `items[z]`.
    z: usize,
    order: usize,
    visible: bool,
}

/// Where a view should be this frame.
struct Want {
    key: String,
    mod_name: String,
    props: Value,
    region: Rect,
    z: usize,
    visible: bool,
}

/// A divider being dragged: which, along which axis, the pointer coordinate last applied.
struct Drag {
    at: DividerRef,
    axis: SplitAxis,
    last: f32,
}

/// The herdr engine. `!Send` (owns the Boa runtime); lives on one thread.
pub struct Engine {
    home: Home,
    data: Arc<dyn HerdrData>,
    measure: Arc<dyn TextMeasure>,
    rt: Runtime,
    api: HerdrApi,
    events: Events,
    overlays: Overlays,
    assets: Assets,
    text: TextDefaults,
    layout: Option<LayoutEngine>,
    keys: KeysFile,
    /// keys.json / keys.macos.json (len, mtime) when `keys` was read: a mod or the user editing them takes
    /// effect on the next key (h16).
    keys_fp: Vec<Option<(u64, Option<std::time::SystemTime>)>>,
    settings: Settings,
    theme_override: Option<String>,
    theme: Option<String>,
    palette: BTreeMap<String, Rgba>,
    window: (f32, f32, f32),
    views: Vec<View>,
    failed: HashSet<String>,
    frames: Option<Frames>,
    panes: PaneTree,
    data_dirty: bool,
    now: u64,
    effects: Vec<Effect>,
    diags: Vec<Diag>,
    seen: HashSet<Diag>,
    fresh: Vec<Diag>,
    cursor: CursorKind,
    drag: Option<Drag>,
    hovered_pane: Option<String>,
    /// Last pointer position (`MouseMove`); reveals window buttons the layout did not place.
    pointer: Option<(f32, f32)>,
    next_order: usize,
    frames_drawn: u64,
}

impl Engine {
    pub fn new(home: Home, data: Arc<dyn HerdrData>, measure: Arc<dyn TextMeasure>) -> Self {
        let mut rt = Runtime::new(&home).expect("herdr runtime builds");
        let mut diags = Vec::new();
        if let Err(d) = kit::register(&mut rt) {
            diags.push(d);
        }
        let api = HerdrApi::install(&mut rt, home.clone(), data.clone());
        let mut e = Engine {
            assets: Assets::new(home.root()),
            overlays: Overlays::new(home.clone()),
            home,
            data,
            measure,
            rt,
            api,
            events: Events::new(),
            text: TextDefaults {
                color: Rgba(0xdf, 0xe2, 0xea, 255),
                size: 13.0,
                family: "system".into(),
            },
            layout: None,
            keys: KeysFile::default(),
            keys_fp: Vec::new(),
            settings: Settings::default(),
            theme_override: None,
            theme: None,
            palette: BTreeMap::new(),
            window: (0.0, 0.0, 1.0),
            views: Vec::new(),
            failed: HashSet::new(),
            frames: None,
            panes: PaneTree::default(),
            data_dirty: true,
            now: 0,
            effects: Vec::new(),
            diags: Vec::new(),
            seen: HashSet::new(),
            fresh: Vec::new(),
            cursor: CursorKind::Arrow,
            drag: None,
            hovered_pane: None,
            pointer: None,
            next_order: 0,
            frames_drawn: 0,
        };
        e.note_all(diags);
        e
    }

    pub fn home(&self) -> &Home {
        &self.home
    }
    pub fn data(&self) -> &Arc<dyn HerdrData> {
        &self.data
    }
    pub fn measure(&self) -> &Arc<dyn TextMeasure> {
        &self.measure
    }
    /// The shared JS context (one realm for all mods).
    pub fn js(&mut self) -> &mut boa_engine::Context {
        self.rt.context()
    }
    pub fn runtime(&mut self) -> &mut Runtime {
        &mut self.rt
    }
    pub fn api(&self) -> &HerdrApi {
        &self.api
    }
    pub fn overlays(&self) -> &Overlays {
        &self.overlays
    }
    pub fn layout_name(&self) -> Option<&str> {
        self.layout.as_ref().map(|l| l.name.as_str())
    }
    pub fn theme_name(&self) -> Option<&str> {
        self.theme.as_deref()
    }
    /// The resolved theme tokens (`theme()` in JS).
    pub fn palette(&self) -> &BTreeMap<String, Rgba> {
        &self.palette
    }
    /// The last layout pass.
    pub fn frames(&self) -> Option<&Frames> {
        self.frames.as_ref()
    }
    /// Frames drawn so far.
    pub fn frame_count(&self) -> u64 {
        self.frames_drawn
    }
    /// `(mod, copy)` of every view the layout placed.
    pub fn views(&self) -> Vec<(String, CopyId)> {
        self.views
            .iter()
            .map(|v| (v.mod_name.clone(), v.copy))
            .collect()
    }

    /// Window rect of the element with id `id` drawn by a view (or overlay) of mod `mod_name` last frame.
    pub fn element_rect(&self, mod_name: &str, id: &str) -> Option<Rect> {
        let find = |scene: &Scene, copy: CopyId| {
            let n = scene.node(scene.find(&format!("{copy}/{id}"))?)?;
            n.drawn.then_some(n.rect)
        };
        let views = self
            .views
            .iter()
            .filter(|v| v.mod_name == mod_name && v.visible)
            .filter_map(|v| find(v.scene.as_ref()?, v.copy));
        let ovs = self
            .overlays
            .list()
            .into_iter()
            .filter(|o| o.mod_name == mod_name)
            .filter_map(|o| find(o.scene.as_ref()?, o.copy));
        views.chain(ovs).next()
    }

    // -------------------------------------------------------------------------------------------- diags

    fn note(&mut self, d: Diag) {
        if self.seen.insert(d.clone()) {
            // each distinct diag once (deduped by `seen`): the trail for a mod/layout/theme that failed
            match d.level {
                Level::Error => tracing::warn!(target: "mmux_herdr", file = %d.file, line = ?d.line, msg = %d.msg, "herdr diag (error)"),
                Level::Warn => tracing::warn!(target: "mmux_herdr", file = %d.file, line = ?d.line, msg = %d.msg, "herdr diag"),
                Level::Info => tracing::debug!(target: "mmux_herdr", file = %d.file, line = ?d.line, msg = %d.msg, "herdr diag"),
            }
            self.diags.push(d.clone());
            self.fresh.push(d);
            if self.diags.len() > MAX_DIAGS {
                self.diags.remove(0);
            }
        }
    }

    fn note_all(&mut self, ds: impl IntoIterator<Item = Diag>) {
        for d in ds {
            self.note(d);
        }
    }

    fn collect_diags(&mut self) {
        let mut ds = self.rt.take_diags();
        ds.extend(self.api.take_diags());
        ds.extend(self.overlays.take_diags());
        ds.extend(self.assets.take_diags());
        self.note_all(ds);
    }

    /// JS errors and bad files (deduplicated), shown as toasts by the app.
    pub fn diags(&self) -> Vec<Diag> {
        self.diags.clone()
    }

    /// Diagnostics not taken before (each one once).
    pub fn take_new_diags(&mut self) -> Vec<Diag> {
        std::mem::take(&mut self.fresh)
    }

    /// The focus handle holding keyboard focus (an `Input` or `track_focus` element), if any. The app sends
    /// keys to herdr while this is set (and the user has not clicked a terminal since it was set).
    pub fn focused_handle(&self) -> Option<u64> {
        self.events.ui.focused
    }

    /// Effects queued outside `input` (badge, title, sound, clipboard from timers or renders).
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    // -------------------------------------------------------------------------------------------- layout

    fn close_views(&mut self) {
        for v in std::mem::take(&mut self.views) {
            let _ = self.rt.close(v.copy);
        }
        self.overlays.close_all(&mut self.rt);
        self.failed.clear();
        self.frames = None;
        self.drag = None;
    }

    /// `None` = herdr off (mmux's own UI).
    pub fn set_layout(&mut self, name: Option<&str>) -> Result<(), Vec<Diag>> {
        let Some(name) = name else {
            self.close_views();
            self.layout = None;
            self.api.set_layout(None, Value::Null);
            return Ok(());
        };
        // a turned-off skin's layout does not load (skins)
        if let Some(skin) = self.rt.skins_hidden().layout(name) {
            return Err(vec![Diag::error(
                format!("layouts/{name}.json"),
                skins::off_message(&format!("layout {name}"), skin),
            )]);
        }
        tracing::info!(target: "mmux_herdr", layout = name, "herdr layout load");
        let parsed = match self.home.load_layout(name) {
            Ok(p) => p,
            Err(ds) => {
                tracing::warn!(target: "mmux_herdr", layout = name, diags = ds.len(), "herdr layout failed to parse");
                self.note_all(ds.clone());
                return Err(ds);
            }
        };
        let raw = std::fs::read_to_string(self.home.layout_path(name))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        self.note_all(parsed.warnings);
        self.install_layout(name, parsed.value, raw)
    }

    /// `layout.set {layout}`: a layout tree given inline (not saved; clicks persist under `name`).
    pub fn set_layout_tree(&mut self, name: &str, tree: &Value) -> Result<(), Vec<Diag>> {
        let text = tree.to_string();
        let parsed = formats::layout::parse(&format!("layouts/{name}.json"), &text)?;
        self.note_all(parsed.warnings);
        self.install_layout(name, parsed.value, tree.clone())
    }

    fn install_layout(&mut self, name: &str, l: Layout, raw: Value) -> Result<(), Vec<Diag>> {
        self.close_views();
        match self.home.load_settings() {
            Ok(p) => {
                self.note_all(p.warnings);
                self.settings = p.value;
            }
            Err(ds) => self.note_all(ds),
        }
        self.rt
            .set_limits(js::limits::ModLimits::from_settings(&self.settings));
        self.load_keys();
        self.overlays.set_toast_mod(l.toast.clone());
        let le = LayoutEngine::new(name, l, Some(self.home.clone()));
        self.note_all(le.diags().to_vec());
        self.layout = Some(le);
        self.api.set_layout(Some(name.to_string()), raw);
        if let Some(ui) = self.settings.look.ui_font.clone() {
            self.text.family = ui;
        }
        if let Some(s) = self.settings.look.font_size {
            self.text.size = s;
        }
        if let Err(ds) = self.apply_theme() {
            self.note_all(ds);
        }
        Ok(())
    }

    fn theme_ref_name(&self, r: &ThemeRef) -> String {
        match r {
            ThemeRef::Name(n) => n.clone(),
            ThemeRef::ByAppearance { light, dark } => {
                if self.settings.appearance == Some(SettingsAppearance::Light) {
                    light.clone()
                } else {
                    dark.clone()
                }
            }
        }
    }

    /// Theme by name: `<home>/themes/<name>.json`, else a built-in preset.
    fn load_theme_file(&self, name: &str) -> Result<formats::theme::ThemeFile, Vec<Diag>> {
        match self.home.load_theme(name) {
            Ok(p) => Ok(p.value),
            Err(ds) => match derive::preset(name) {
                Some(t) => Ok(t),
                None if !self.home.theme_path(name).exists() => Err(vec![Diag::error(
                    format!("themes/{name}.json"),
                    format!("no theme named {name:?} (no file, not a preset)"),
                )]),
                None => Err(ds),
            },
        }
    }

    fn apply_theme(&mut self) -> Result<(), Vec<Diag>> {
        let name = self
            .theme_override
            .clone()
            .or_else(|| {
                self.layout
                    .as_ref()
                    .and_then(|l| l.layout.look().theme.as_ref())
                    .map(|r| self.theme_ref_name(r))
            })
            .or_else(|| {
                self.settings
                    .look
                    .theme
                    .as_ref()
                    .map(|r| self.theme_ref_name(r))
            })
            .unwrap_or_else(|| DEFAULT_THEME.to_string());
        let (file, mut errs) = match self.load_theme_file(&name) {
            Ok(f) => (f, Vec::new()),
            Err(ds) => (derive::preset(DEFAULT_THEME).expect("default preset"), ds),
        };
        let settings_colors = self.settings.look.colors.clone();
        let layout_colors = self
            .layout
            .as_ref()
            .map(|l| l.layout.look().colors.clone())
            .unwrap_or_default();
        let label = self
            .layout
            .as_ref()
            .map(|l| format!("layouts/{}.json", l.name))
            .unwrap_or_else(|| "settings.json".into());
        let (pal, ds) = derive::resolve(&file, &[&settings_colors, &layout_colors], &label);
        self.note_all(ds);
        let json = pal.to_json();
        self.overlays.set_look(FrameLook::from_tokens(&json));
        if let Some(fg) = pal.get("foreground") {
            self.text.color = fg;
        }
        self.api.set_theme_tokens(
            pal.tokens
                .iter()
                .map(|(k, v)| (k.clone(), v.to_hex()))
                .collect(),
        );
        self.palette = pal.tokens;
        if errs.is_empty() {
            self.theme = Some(name);
            Ok(())
        } else {
            self.theme = Some(DEFAULT_THEME.to_string());
            Err(std::mem::take(&mut errs))
        }
    }

    /// `herdr theme <name>`: overrides the layout's/settings' theme until the next call.
    pub fn set_theme(&mut self, name: &str) -> Result<(), Vec<Diag>> {
        // a turned-off skin's theme is not offered (skins)
        if let Some(skin) = self.rt.skins_hidden().theme(name) {
            return Err(vec![Diag::error(
                format!("themes/{name}.json"),
                skins::off_message(&format!("theme {name}"), skin),
            )]);
        }
        let prev = self.theme_override.replace(name.to_string());
        match self.apply_theme() {
            Ok(()) => {
                tracing::info!(target: "mmux_herdr", theme = name, "herdr theme set");
                Ok(())
            }
            Err(ds) => {
                tracing::warn!(target: "mmux_herdr", theme = name, diags = ds.len(), "herdr theme failed; keeping the previous one");
                self.theme_override = prev;
                if let Err(e) = self.apply_theme() {
                    tracing::warn!(target: "mmux_herdr", diags = e.len(), "herdr theme: restoring the previous theme failed too");
                }
                Err(ds)
            }
        }
    }

    /// The picked theme (`set_theme`) when a turned-off skin hides it: dropped, so the layout's own theme (then
    /// settings, then graphite) applies again. Returns whether it was dropped.
    pub fn drop_hidden_theme(&mut self) -> bool {
        let hidden = self.rt.skins_hidden();
        if self.theme_override.as_deref().is_none_or(|t| hidden.theme(t).is_none()) {
            return false;
        }
        self.theme_override = None;
        if let Err(ds) = self.apply_theme() {
            self.note_all(ds);
        }
        true
    }

    /// `herdr reload`: re-reads mods (every copy re-inits), the layout, settings, keys and theme.
    pub fn reload(&mut self) -> Result<(), Vec<Diag>> {
        let started = std::time::Instant::now();
        let ds = self.rt.reload();
        tracing::info!(target: "mmux_herdr", diags = ds.len(), dur_ms = started.elapsed().as_millis() as u64, "herdr reload");
        self.note_all(ds);
        match self.layout_name().map(str::to_string) {
            Some(n) => self.set_layout(Some(&n)),
            None => Ok(()),
        }
    }

    fn layout_command(&mut self, name: &str, args: &Value) {
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
        if name == "layout.set" {
            let r = match args.get("layout") {
                Some(Value::String(n)) => self.set_layout(Some(n)),
                Some(t @ Value::Object(_)) => self.set_layout_tree("inline", t),
                _ => Err(vec![Diag::warn("herdr", "layout.set: missing layout")]),
            };
            if let Err(ds) = r {
                self.note_all(ds);
            }
            return;
        }
        let Some(le) = self.layout.as_mut() else {
            return;
        };
        let r = match name {
            "layout.toggle" => s("id").map(|id| le.set_hidden(&id, None).map(|_| ())),
            "layout.show" => s("id").map(|id| le.set_hidden(&id, Some(false)).map(|_| ())),
            "layout.hide" => s("id").map(|id| le.set_hidden(&id, Some(true)).map(|_| ())),
            "layout.select" => match (s("stack"), s("child")) {
                (Some(st), Some(c)) => Some(le.select(&st, &c)),
                _ => None,
            },
            "layout.resize" => {
                if let Some(id) = s("id") {
                    self.resize_node(&id, args);
                }
                None
            }
            _ => None,
        };
        if let Some(Err(e)) = r {
            self.note(Diag::warn("herdr", format!("{name}: {e}")));
        }
    }

    /// `layout.resize {id, px|weight}`: writes the node's saved size and reloads the clicks.
    fn resize_node(&mut self, id: &str, args: &Value) {
        let Some(le) = self.layout.as_ref() else {
            return;
        };
        let size = match (
            args.get("px").and_then(Value::as_f64),
            args.get("weight").and_then(Value::as_f64),
        ) {
            (Some(px), _) => Size::Px(px as f32),
            (None, Some(w)) => Size::Weight(w as f32),
            _ => return,
        };
        let root = &le.layout.root;
        let Some(path) = layout::tree::path_of(root, id) else {
            self.note(Diag::warn(
                "herdr",
                format!("layout.resize: no node {id:?}"),
            ));
            return;
        };
        let node = layout::tree::node_at(root, &path).expect("path_of found it");
        let key = layout::node_key(node, &path);
        let mut state = le.state().clone();
        if state.sizes.get(&key) == Some(&size) {
            return;
        }
        state.sizes.insert(key, size);
        let (name, l) = (le.name.clone(), le.layout.clone());
        if let Err(e) = state.save(&self.home, &name) {
            self.note(Diag::warn("herdr", format!("layout.resize: {e}")));
            return;
        }
        self.layout = Some(LayoutEngine::new(&name, l, Some(self.home.clone())));
    }

    // -------------------------------------------------------------------------------------------- data

    /// Coalesced: re-read the snapshot (and re-render on a generation change) at the next `frame()`.
    pub fn data_changed(&mut self) {
        self.data_dirty = true;
    }

    fn refresh_panes(&mut self) {
        let snap = self.data.snapshot();
        let active = snap
            .spaces
            .iter()
            .find(|s| s.get("active").and_then(Value::as_bool) == Some(true));
        let tree = active
            .and_then(|s| {
                s.get("tabs")?
                    .as_array()?
                    .iter()
                    .find(|t| t.get("active") == Some(&Value::Bool(true)))
                    .cloned()
            })
            .and_then(|t| t.get("tree").cloned())
            .and_then(|t| serde_json::from_value::<PaneTree>(t).ok());
        self.panes = tree.unwrap_or_default();
    }

    // -------------------------------------------------------------------------------------------- frame

    /// Runs JS work due by `now` and drains every queue (see module docs, step 1).
    fn pump(&mut self, now: u64) {
        self.now = self.now.max(now);
        if self.data_dirty {
            self.data_dirty = false;
            self.api.data_changed();
            self.refresh_panes();
        }
        self.rt.tick(self.now);
        self.api.poll(&mut self.rt);
        for (name, args) in self.api.take_engine_commands() {
            self.layout_command(&name, &args);
        }
        self.apply_ui();
        self.overlays.tick(&mut self.rt, self.now);
        self.drain_effects();
    }

    fn apply_ui(&mut self) {
        let ui = self.api.take_ui();
        if ui.is_empty() {
            return;
        }
        let rest = self
            .overlays
            .apply(&mut self.rt, ui, self.events.pointer(), self.now);
        for r in rest {
            if let UiRequest::Command { name, args } = r {
                self.effects.push(Effect::Log {
                    level: 1,
                    msg: format!("herdr: {name} {args} is not supported yet"),
                });
            }
        }
    }

    fn drain_effects(&mut self) {
        self.effects.extend(self.api.take_effects());
        for text in kit::take_clipboard(self.rt.context()) {
            self.effects.push(Effect::Clipboard(text));
        }
    }

    fn wants(&self, frames: &Frames) -> Vec<Want> {
        let obj = |m: &Map<String, Value>| Value::Object(m.clone());
        let mut out = Vec::new();
        for b in &frames.blocks {
            let (prefix, name, props) = match &b.content {
                BlockContent::Mod { name, props } => ("b", name.clone(), obj(props)),
                BlockContent::StackHeader {
                    mod_name: Some(name),
                } => ("s", name.clone(), Value::Object(Map::new())),
                _ => continue,
            };
            out.push(Want {
                key: format!("{prefix}:{}", layout::path_key(&b.path)),
                mod_name: name,
                props,
                region: b.rect,
                z: b.z,
                visible: true,
            });
        }
        for p in &frames.panes {
            let Some(h) = &p.header else { continue };
            let mut props = h.content.props.clone();
            props.insert("pane".into(), Value::from(p.pane.clone()));
            out.push(Want {
                key: format!("h:{}", p.pane),
                mod_name: h.content.name.clone(),
                props: Value::Object(props),
                region: h.rect,
                z: h.z,
                visible: h.visible,
            });
        }
        for f in &frames.floating {
            out.push(Want {
                key: format!("f:{}", f.key),
                mod_name: f.content.name.clone(),
                props: obj(&f.content.props),
                region: f.content_rect,
                z: f.z,
                visible: true,
            });
        }
        out
    }

    /// Opens/closes view copies so there is one per place the layout shows a mod.
    fn sync_views(&mut self, frames: &Frames) {
        let wants = self.wants(frames);
        let keep: HashSet<&str> = wants.iter().map(|w| w.key.as_str()).collect();
        let mut gone = Vec::new();
        self.views.retain(|v| {
            let ok = keep.contains(v.key.as_str());
            if !ok {
                gone.push(v.copy);
            }
            ok
        });
        for c in gone {
            let _ = self.rt.close(c);
        }
        for w in wants {
            if let Some(v) = self.views.iter_mut().find(|v| v.key == w.key) {
                if v.mod_name == w.mod_name && v.props == w.props {
                    v.region = w.region;
                    v.z = w.z;
                    v.visible = w.visible;
                    continue;
                }
                let old = v.copy;
                self.views.retain(|v| v.key != w.key);
                let _ = self.rt.close(old);
            }
            let fail_key = format!("{}|{}|{}", w.key, w.mod_name, w.props);
            if self.failed.contains(&fail_key) {
                continue;
            }
            match self.rt.open(&w.mod_name, w.props.clone()) {
                Ok(copy) => {
                    self.next_order += 1;
                    self.views.push(View {
                        key: w.key,
                        mod_name: w.mod_name,
                        props: w.props,
                        copy,
                        scene: None,
                        region: w.region,
                        z: w.z,
                        order: self.next_order,
                        visible: w.visible,
                    });
                }
                Err(d) => {
                    self.failed.insert(fail_key);
                    self.note(d);
                }
            }
        }
        self.views.sort_by_key(|v| (v.z, v.order));
    }

    fn render_views(&mut self, dirty: &[CopyId]) {
        for i in 0..self.views.len() {
            let copy = self.views[i].copy;
            if self.views[i].scene.is_some() && !dirty.contains(&copy) {
                continue;
            }
            let name = self.views[i].mod_name.clone();
            let root = self.rt.render(copy).and_then(|v| {
                // reading the tree can run the mod's getters: under the run limits too
                self.rt.guarded(copy, |ctx| {
                    take_root(&v, copy, ctx).map_err(|e| {
                        Diag::error(format!("mods/{name}/main.js"), e.to_string())
                    })
                })
            });
            match root {
                Ok(el) => match &mut self.views[i].scene {
                    Some(s) => s.replace(el),
                    None => self.views[i].scene = Some(Scene::new(el)),
                },
                Err(d) => self.note(d),
            }
        }
    }

    /// Draws one frame at host time `now_ms` (see module docs).
    pub fn frame(&mut self, now_ms: u64) -> Frame {
        if self.layout.is_none() {
            self.now = self.now.max(now_ms);
            return Frame::default();
        }
        self.pump(now_ms);
        let (w, h, _) = self.window;
        self.overlays.set_window(w, h);
        // Floating blocks size to their content (as last rendered; 0 × 0 = the mod draws nothing: no frame).
        let mut floating: BTreeMap<String, (f32, f32)> = BTreeMap::new();
        {
            let mut cx = RenderCx {
                measure: &*self.measure,
                assets: &mut self.assets,
                ui: &mut self.events.ui,
                host: &mut self.rt as &mut dyn RenderHost,
                text: &self.text,
                now_ms: self.now,
            };
            for v in &mut self.views {
                let Some(k) = v.key.strip_prefix("f:") else {
                    continue;
                };
                let size = v
                    .scene
                    .as_mut()
                    .map_or((0.0, 0.0), |s| s.natural_size((w, h), &mut cx));
                floating.insert(k.to_string(), size);
            }
        }
        let frames = {
            let le = self.layout.as_mut().expect("layout checked");
            let mut env = Env::new(w, h, &self.palette).with_panes(&self.panes);
            env.zoom = self.settings.zoom.unwrap_or(1.0);
            env.hovered_pane = self.hovered_pane.as_deref();
            env.divider_active = self.drag.as_ref().map(|d| &d.at);
            env.floating_sizes = Some(&floating);
            env.home_root = Some(self.home.root());
            env.terminal_padding = self.settings.look.terminal_padding;
            env.terminal_opacity = self.settings.look.terminal_opacity;
            le.frames(&env).clone()
        };
        self.note_all(frames.diags.clone());
        self.sync_views(&frames);
        let dirty = self.rt.take_dirty();
        self.render_views(&dirty);
        self.overlays.rerender(&mut self.rt, &dirty);

        let mut items = Vec::with_capacity(frames.items.len() + 64);
        let mut wake: Option<u64> = None;
        let mut min_wake = |w: Option<u64>| {
            if let Some(w) = w {
                wake = Some(wake.map_or(w, |c: u64| c.min(w)));
            }
        };
        {
            let mut cx = RenderCx {
                measure: &*self.measure,
                assets: &mut self.assets,
                ui: &mut self.events.ui,
                host: &mut self.rt as &mut dyn RenderHost,
                text: &self.text,
                now_ms: self.now,
            };
            let mut vi = 0;
            let n = frames.items.len();
            for (i, item) in frames
                .items
                .iter()
                .enumerate()
                .chain(std::iter::once((n, &DisplayItem::PopClip)))
            {
                while vi < self.views.len() && self.views[vi].z <= i {
                    let v = &mut self.views[vi];
                    if v.visible {
                        if let Some(s) = v.scene.as_mut() {
                            min_wake(s.frame(v.region, &mut cx, &mut items).next_wake_ms);
                        }
                    }
                    vi += 1;
                }
                if i < n {
                    items.push(item.clone());
                }
            }
            min_wake(self.overlays.frame(&mut cx, &mut items));
        }
        let scenes: Vec<&Scene> = self
            .views
            .iter()
            .filter(|v| v.visible)
            .filter_map(|v| v.scene.as_ref())
            .chain(
                self.overlays
                    .list()
                    .into_iter()
                    .filter_map(|o| o.scene.as_ref()),
            )
            .collect();
        let resized = self.events.after_frame(&mut self.rt, &scenes);
        let now = self.now;
        min_wake(
            self.overlays
                .next_wake_ms(now)
                .map(|t| t.saturating_sub(now)),
        );
        min_wake(self.rt.next_wake_ms().map(|t| t.saturating_sub(now)));
        if self.api.pending_ops() > 0 {
            min_wake(Some(16));
        }
        let pending = self.views.iter().any(|v| self.rt.is_dirty(v.copy))
            || self
                .overlays
                .list()
                .iter()
                .any(|o| self.rt.is_dirty(o.copy));
        if resized || pending {
            min_wake(Some(0));
        }
        self.drain_effects();
        self.collect_diags();
        self.frames_drawn += 1;
        let out = Frame {
            items,
            drag_regions: frames.drag_regions.clone(),
            cursor: self.cursor,
            traffic_lights: frames.traffic_lights,
            traffic_lights_hidden: lights_hidden(&frames, self.pointer),
            next_wake_ms: wake,
        };
        self.frames = Some(frames);
        out
    }

    // -------------------------------------------------------------------------------------------- input

    fn divider_at(&self, x: f32, y: f32) -> Option<(DividerRef, SplitAxis)> {
        self.frames
            .as_ref()?
            .dividers
            .iter()
            .find(|d| d.resizable && d.hit.contains(x, y))
            .map(|d| (d.at.clone(), d.axis))
    }

    fn pointer_on_view(&self, x: f32, y: f32) -> bool {
        self.views
            .iter()
            .filter(|v| v.visible)
            .filter_map(|v| v.scene.as_ref())
            .any(|s| !s.hit_test(x, y).is_empty())
    }

    /// Window input; returns what only the app can do.
    pub fn input(&mut self, ev: Input) -> Vec<Effect> {
        let mut fx = Vec::new();
        match &ev {
            Input::Resize { w, h, scale } => {
                self.window = (*w, *h, *scale);
                self.overlays.set_window(*w, *h);
                self.rt.set_viewport(*w, *h);
                return fx;
            }
            Input::Tick { now_ms } => {
                self.pump(*now_ms);
                return self.take_effects();
            }
            Input::WindowActive(_) => return fx,
            _ => {}
        }
        if self.layout.is_none() {
            return fx;
        }
        // layout dividers
        match &ev {
            Input::MouseDown {
                x, y, button: 0, ..
            } if self.overlays.is_empty() => {
                if let Some((at, axis)) = self.divider_at(*x, *y) {
                    if !self.pointer_on_view(*x, *y) {
                        let last = if axis == SplitAxis::Row { *x } else { *y };
                        self.drag = Some(Drag { at, axis, last });
                        return fx;
                    }
                }
            }
            Input::MouseMove { x, y, .. } if self.drag.is_some() => {
                let d = self.drag.as_mut().expect("checked");
                let pos = if d.axis == SplitAxis::Row { *x } else { *y };
                let delta = pos - d.last;
                if let Some(le) = self.layout.as_mut() {
                    if let Ok(applied) = le.drag_divider(&d.at, delta) {
                        d.last += applied;
                    }
                }
                self.cursor = if d.axis == SplitAxis::Row {
                    CursorKind::ResizeCol
                } else {
                    CursorKind::ResizeRow
                };
                return fx;
            }
            Input::MouseUp { .. } if self.drag.is_some() => {
                self.drag = None;
                return fx;
            }
            _ => {}
        }
        if let Input::MouseMove { x, y, .. } = &ev {
            self.pointer = Some((*x, *y));
            self.hovered_pane = self.frames.as_ref().and_then(|f| {
                f.panes
                    .iter()
                    .find(|p| p.rect.contains(*x, *y))
                    .map(|p| p.pane.clone())
            });
        }
        let drag_regions = self
            .frames
            .as_ref()
            .map(|f| f.drag_regions.clone())
            .unwrap_or_default();
        let out = {
            let base: Vec<Layer> = self
                .views
                .iter_mut()
                .filter(|v| v.visible)
                .filter_map(|v| v.scene.as_mut().map(Layer::new))
                .collect();
            self.overlays
                .dispatch(&mut self.events, &mut self.rt, base, &drag_regions, &ev)
        };
        self.cursor = out.cursor;
        if let (Input::MouseMove { x, y, .. }, false) = (&ev, out.handled) {
            if self.divider_at(*x, *y).is_some() && !self.pointer_on_view(*x, *y) {
                self.cursor = match self.divider_at(*x, *y).map(|d| d.1) {
                    Some(SplitAxis::Row) => CursorKind::ResizeCol,
                    _ => CursorKind::ResizeRow,
                };
            }
        }
        fx.extend(out.effects);
        let mut handled = out.handled;
        if let Input::Key {
            key,
            mods,
            held: false,
            ..
        } = &ev
        {
            if !handled {
                handled = self.run_key(key, mods);
            }
        }
        if let Input::MouseDown {
            x,
            y,
            clicks: 2,
            button: 0,
            ..
        } = &ev
        {
            if !handled && drag_regions.iter().any(|r| r.contains(*x, *y)) {
                fx.push(Effect::Maximize);
            }
        }
        self.api.poll(&mut self.rt);
        self.apply_ui();
        self.drain_effects();
        fx.extend(self.take_effects());
        self.collect_diags();
        fx
    }

    fn keys_fingerprint(&self) -> Vec<Option<(u64, Option<std::time::SystemTime>)>> {
        ["keys.json", "keys.macos.json"]
            .iter()
            .map(|f| {
                std::fs::metadata(self.home.root().join(f))
                    .ok()
                    .map(|m| (m.len(), m.modified().ok()))
            })
            .collect()
    }

    fn load_keys(&mut self) {
        self.keys_fp = self.keys_fingerprint();
        match self.home.load_keys(cfg!(target_os = "macos")) {
            Ok(p) => {
                self.note_all(p.warnings);
                self.keys = p.value;
            }
            Err(ds) => self.note_all(ds),
        }
    }

    /// Re-reads the keys files when they changed on disk.
    fn refresh_keys(&mut self) {
        if self.layout.is_some() && self.keys_fingerprint() != self.keys_fp {
            self.load_keys();
        }
    }

    /// The scopes keys.json is consulted in, first match wins: `layout:<name>`, `global`, and `terminal`
    /// when a terminal has the keyboard.
    fn key_scopes(&self, terminal: bool) -> Vec<Scope> {
        let mut scopes = Vec::new();
        if let Some(n) = self.layout_name() {
            scopes.push(Scope::Layout(n.to_string()));
        }
        scopes.push(Scope::Global);
        if terminal {
            scopes.push(Scope::Terminal);
        }
        scopes
    }

    /// Every chord keys.json binds to a herdr command in the scopes that apply while a terminal has the
    /// keyboard (`layout:<name>`, `global`, `terminal`), as `mods-key` with mods in `ctrl-alt-shift-cmd-fn`
    /// order, plus the command it runs. The app sends exactly these chords to herdr while a terminal is focused;
    /// every other key goes to the terminal (h16). Multi-chord sequences are left out (not dispatched).
    pub fn bound_chords(&mut self) -> Vec<(String, String)> {
        self.refresh_keys();
        let mut out: Vec<(String, String)> = Vec::new();
        for scope in self.key_scopes(true) {
            let Some(sec) = self.keys.section(&scope) else { continue };
            for b in &sec.bindings {
                let [c] = b.chords.as_slice() else { continue };
                let name = match &b.action {
                    Action::Command { name, .. } | Action::CommandArgs { name, .. } => name.clone(),
                    _ => continue,
                };
                let chord = chord_name(c);
                if !out.iter().any(|(k, _)| *k == chord) {
                    out.push((chord, name));
                }
            }
        }
        out
    }

    /// keys.json: `layout:<name>` then `global` (then `terminal`, for a key the app routed here while a
    /// terminal had the keyboard). True when a command ran.
    fn run_key(&mut self, key: &str, mods: &Mods) -> bool {
        self.refresh_keys();
        let chord = Chord {
            mods: KeyMods {
                ctrl: mods.ctrl,
                alt: mods.alt,
                shift: mods.shift,
                cmd: mods.cmd,
                function: mods.function,
            },
            key: key.to_ascii_lowercase(),
        };
        let scopes = self.key_scopes(true);
        let action = scopes
            .iter()
            .find_map(|s| self.keys.lookup(s, std::slice::from_ref(&chord)))
            .cloned();
        match action {
            Some(a @ (Action::Command { .. } | Action::CommandArgs { .. })) => {
                self.api.run_action(&a)
            }
            _ => false,
        }
    }
}

/// `ctrl-alt-shift-cmd-fn-key`, the order `bound_chords` reports.
pub fn chord_name(c: &Chord) -> String {
    let m = &c.mods;
    let mut s = String::new();
    for (on, n) in [
        (m.ctrl, "ctrl-"),
        (m.alt, "alt-"),
        (m.shift, "shift-"),
        (m.cmd, "cmd-"),
        (m.function, "fn-"),
    ] {
        if on {
            s.push_str(n);
        }
    }
    s.push_str(&c.key.to_ascii_lowercase());
    s
}

type Job = Box<dyn FnOnce(&mut Engine) + Send>;

/// `Send` front for an `Engine` on its own "herdr" thread. Calls are closures run in order on that thread.
/// Dropping the handle stops and joins the thread.
pub struct EngineHandle {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn spawn(
        home: Home,
        data: Arc<dyn HerdrData>,
        measure: Arc<dyn TextMeasure>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("herdr".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let started = std::time::Instant::now();
                let mut engine = Engine::new(home, data, measure);
                tracing::info!(target: "mmux_herdr", dur_ms = started.elapsed().as_millis() as u64, "herdr engine started");
                while let Ok(job) = rx.recv() {
                    job(&mut engine);
                }
                // close every copy (mods' close handlers) before the runtime goes
                engine.close_views();
                tracing::info!(target: "mmux_herdr", "herdr engine stopped");
            })
            .inspect_err(|e| tracing::error!(target: "mmux_herdr", err = %e, "herdr engine thread failed to spawn"))?;
        Ok(EngineHandle {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    /// Runs `f` on the engine thread. `timeout: None` waits forever. `None` result = thread gone or timed out
    /// (a late reply is dropped).
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Engine) -> R + Send + 'static,
        timeout: Option<Duration>,
    ) -> Option<R> {
        let (rtx, rrx) = mpsc::sync_channel(1);
        self.tx
            .as_ref()?
            .send(Box::new(move |e| {
                let _ = rtx.send(f(e));
            }))
            .ok()?;
        match timeout {
            Some(t) => rrx
                .recv_timeout(t)
                .inspect_err(|e| tracing::warn!(target: "mmux_herdr", dur_ms = t.as_millis() as u64, err = %e, "herdr engine call got no reply"))
                .ok(),
            None => rrx.recv().ok(),
        }
    }

    /// Fire and forget.
    pub fn post(&self, f: impl FnOnce(&mut Engine) + Send + 'static) {
        if let Some(tx) = &self.tx {
            if tx.send(Box::new(f)).is_err() {
                tracing::debug!(target: "mmux_herdr", "herdr post: the engine thread is gone");
            }
        }
    }

    pub fn set_layout(&self, name: Option<String>) -> Result<(), Vec<Diag>> {
        self.call(move |e| e.set_layout(name.as_deref()), None)
            .unwrap_or_else(|| Err(vec![stopped()]))
    }

    pub fn set_theme(&self, name: String) -> Result<(), Vec<Diag>> {
        self.call(move |e| e.set_theme(&name), None)
            .unwrap_or_else(|| Err(vec![stopped()]))
    }

    pub fn reload(&self) -> Result<(), Vec<Diag>> {
        self.call(Engine::reload, None)
            .unwrap_or_else(|| Err(vec![stopped()]))
    }

    pub fn input(&self, ev: Input) -> Vec<Effect> {
        self.call(move |e| e.input(ev), None).unwrap_or_default()
    }

    pub fn data_changed(&self) {
        self.post(Engine::data_changed);
    }

    /// Sync with a [`FRAME_TIMEOUT`] wait; `None` = the engine missed this frame.
    pub fn frame(&self, now_ms: u64) -> Option<Frame> {
        self.call(move |e| e.frame(now_ms), Some(FRAME_TIMEOUT))
    }

    pub fn diags(&self) -> Vec<Diag> {
        self.call(|e| e.diags(), None)
            .unwrap_or_else(|| vec![stopped()])
    }
}

fn stopped() -> Diag {
    Diag::error("herdr", "engine thread stopped")
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Saved layout clicks of `name` (for tests and the CLI).
pub fn layout_state(home: &Home, name: &str) -> LayoutState {
    LayoutState::load(home, name).0
}
