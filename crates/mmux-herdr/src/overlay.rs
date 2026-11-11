//! Overlays, toasts and host prompt/confirm (h12).
//!
//! [`Overlays`] turns the `herdr` module's UI queue ([`UiRequest`], h09) into mod copies drawn above the layout:
//! `openOverlay` / `closeOverlay`, `notify` toasts, `NeedsInput` asks (the vendored `prompt` / `confirm` mods),
//! and the `mod.open` / `overlay.close` commands.
//!
//! Per frame (h13 `Engine`), after `rt.tick(now)` + `api.poll(&mut rt)`:
//! 1. `let rest = overlays.apply(&mut rt, api.take_ui(), events.pointer(), now)`: opens/closes; `rest` = UI
//!    commands this layer does not own (`terminal.peek`, `terminal.right_click`, `app.help`).
//! 2. `overlays.tick(&mut rt, now)`: closes toasts whose timeout ran out.
//! 3. `let dirty = rt.take_dirty(); overlays.rerender(&mut rt, &dirty)` (plus the layout's own copies).
//! 4. Draw the layout, then `overlays.frame(&mut render_cx, &mut items)` (backdrops, frames, scenes back to
//!    front; returns the next motion wake). `overlays.next_wake_ms(now)` = the next toast timeout.
//! 5. Input: `overlays.dispatch(&mut events, &mut rt, base_layers, drag_regions, &input)` instead of calling
//!    `Events::dispatch` directly: it handles click-beside dismissal and Esc, then dispatches to the layout's
//!    layers followed by [`Overlays::layers`]. Call `apply` again afterwards (handlers queue `closeOverlay`).
//! 6. [`Overlays::set_window`] on resize, [`Overlays::set_toast_mod`] from the layout root's `toast`,
//!    [`Overlays::set_look`] from the theme ([`FrameLook::from_tokens`]); [`Overlays::take_diags`].
//!
//! Decisions (behavior the docs leave open, decided here):
//! - Z order: windows, then dialogs and popups (in open order), then toasts on top.
//! - Dialog: centered, dims the window, blocks pointer input to everything below. A click beside a dialog
//!   closes it unless `modal: true`; the click itself is used up. Popup: at `at` (default the pointer, else
//!   mod.json `at: "top"` + `offset` = centered horizontally, `offset` px from the top; mod.json `at: {x, y}`
//!   = that point, for every kind); also blocks input
//!   below; a press beside it closes it (and any popup above it) and is used up unless it lands on another
//!   overlay. Window: drawn like a dialog (centered, or `at` = its top left) but without dimming, closing on
//!   a click beside it, or Esc; it does not block input below; the one pressed last is on top. A separate
//!   native window (and dragging) is a later Effect.
//! - Sizes: spec, then the mod's `mod.json` `overlay`, then defaults (dialog/window 480 × content, popup
//!   220 × content, the terminal-menu default). A number ≤ 1 is a share of the window. Without a height
//!   the overlay is as tall as its content, at most the window minus [`MARGIN`] on each side (dialogs: 80%).
//!   Overlays stay inside the window.
//! - `key`: opening a key that is open replaces it in its place (old copy closed). A closed window's spot is
//!   remembered per key for the next open. `keep`: [`Overlays::kept`] lists the specs h13 persists.
//! - Esc: with a dialog or popup open, the key goes only to the top one; if no handler there ran, the host
//!   closes it. The shipped mods close themselves on Esc, so either way it closes once.
//! - Toasts: the layout's `toast` mod (unknown → warning once, shipped `toast`), props
//!   `{...note, timeout, overlay}`, [`TOAST_W`] × [`TOAST_H`] (or its mod.json overlay size), stacked
//!   bottom-right, newest lowest, at most [`MAX_TOASTS`] (oldest closed). The host closes each after
//!   `timeout` ms (default [`TOAST_TIMEOUT_MS`]; `timeout ≤ 0` = until clicked). The toast mod runs `action`.
//! - Asks: `prompt` / `confirm` open as dialogs ([`ASK_W`] wide; confirm [`CONFIRM_H`] tall, prompt sized to
//!   content) with `{...props, overlay}`; the mods run the command themselves.
//! - `layout` overlays (blocks instead of a mod) are not supported yet: a warning, nothing opens.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::api::commands::{AskKind, NeedsInput};
use crate::api::UiRequest;
use crate::events::{Events, Layer, Outcome};
use crate::formats::modjson::{Dim, OverlayAt, OverlayKind};
use crate::js::{CopyId, Runtime};
use crate::kit::element::take_root;
use crate::render::{RenderCx, Scene};
use crate::types::{Corners, Diag, DisplayItem, Input, Paint, Rect, Rgba, Shadow};
use crate::Home;

/// Host-closed toasts disappear after this long unless `notify` gave a `timeout`.
pub const TOAST_TIMEOUT_MS: u64 = 5000;
pub const TOAST_W: f32 = 360.0;
pub const TOAST_H: f32 = 64.0;
/// Toasts sit this far from the window's bottom-right corner, this far apart.
pub const TOAST_INSET: f32 = 12.0;
pub const TOAST_GAP: f32 = 8.0;
pub const MAX_TOASTS: usize = 4;
pub const DIALOG_W: f32 = 480.0;
pub const POPUP_W: f32 = 220.0;
pub const ASK_W: f32 = 440.0;
pub const CONFIRM_H: f32 = 180.0;
/// Overlays keep this far from the window's edges.
pub const MARGIN: f32 = 8.0;

/// What an overlay is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dialog,
    Popup,
    Window,
    Toast,
}

impl Kind {
    fn rank(self) -> u8 {
        match self {
            Kind::Window => 0,
            Kind::Dialog | Kind::Popup => 1,
            Kind::Toast => 2,
        }
    }
    /// Esc / `overlay.close` without an id close the top one of these.
    fn dismissable(self) -> bool {
        matches!(self, Kind::Dialog | Kind::Popup)
    }
}

/// Where an overlay goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    Center,
    /// Top left at this window point (pointer / `at: {x, y}` / a replaced key's spot).
    Point(f32, f32),
    /// Centered horizontally, this far from the top (mod.json `at: "top"` + `offset`).
    Top(f32),
}

/// The host-drawn frame around overlays (not drawn for `frame: "none"`), and the dialog backdrop.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameLook {
    pub bg: Rgba,
    pub border: Rgba,
    pub radius: f32,
    pub shadow: Option<Shadow>,
    pub backdrop: Rgba,
}

impl Default for FrameLook {
    fn default() -> Self {
        FrameLook {
            bg: Rgba(0x26, 0x26, 0x37, 0xff),
            border: Rgba(0xff, 0xff, 0xff, 0x14),
            radius: 10.0,
            shadow: Some(Shadow {
                dx: 0.0,
                dy: 8.0,
                blur: 24.0,
                spread: 0.0,
                color: Rgba(0, 0, 0, 0x66),
            }),
            backdrop: Rgba(0, 0, 0, 0x59),
        }
    }
}

impl FrameLook {
    /// From `theme()` tokens: `popover` (else `raised`) fill, `border`. Missing or bad tokens keep defaults.
    pub fn from_tokens(tokens: &Value) -> Self {
        let mut l = FrameLook::default();
        let tok = |k: &str| {
            tokens
                .get(k)
                .and_then(Value::as_str)
                .and_then(|s| Rgba::parse(s).ok())
        };
        if let Some(c) = tok("popover").or_else(|| tok("raised")) {
            l.bg = c;
        }
        if let Some(c) = tok("border") {
            l.border = c;
        }
        l
    }
}

/// One open overlay.
pub struct Overlay {
    /// The id the opener got (`props().overlay`).
    pub id: String,
    /// Later ids that reopened this one's key (closing any of them closes it).
    pub aliases: Vec<String>,
    pub mod_name: String,
    pub copy: CopyId,
    pub kind: Kind,
    /// A click beside it does not close it.
    pub modal: bool,
    /// Host frame drawn (`frame` not `"none"`).
    pub framed: bool,
    pub key: Option<String>,
    pub keep: bool,
    pub place: Place,
    pub width: Option<Dim>,
    pub height: Option<Dim>,
    /// Where it was drawn last frame (window points).
    pub rect: Rect,
    pub scene: Option<Scene>,
    /// Toasts: closes at this host time.
    pub deadline_ms: Option<u64>,
    pub opener: Option<String>,
    /// Opened by `mod.open` (a second `mod.open` of the same mod closes it).
    pub toggled: bool,
    /// The spec as given (for `keep`).
    pub spec: Value,
    z: u64,
}

impl Overlay {
    fn answers(&self, id: &str) -> bool {
        self.id == id || self.aliases.iter().any(|a| a == id)
    }
}

/// Every overlay of the window. See the module docs.
pub struct Overlays {
    home: Home,
    list: Vec<Overlay>,
    window: (f32, f32),
    toast_mod: Option<String>,
    look: FrameLook,
    spots: HashMap<String, (f32, f32)>,
    z: u64,
    next: u64,
    warned: HashSet<String>,
    diags: Vec<Diag>,
}

fn dim_of(v: Option<&Value>) -> Option<Dim> {
    let n = v?.as_f64()? as f32;
    if n.is_nan() || n <= 0.0 {
        None
    } else if n <= 1.0 {
        Some(Dim::Share(n))
    } else {
        Some(Dim::Px(n))
    }
}

fn resolve(d: Option<Dim>, total: f32) -> Option<f32> {
    d.map(|d| match d {
        Dim::Px(p) => p,
        Dim::Share(s) => s * total,
    })
}

fn props_with(props: Option<&Value>, id: &str) -> Value {
    let mut m = match props {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    m.insert("overlay".into(), Value::from(id));
    Value::Object(m)
}

impl Overlays {
    pub fn new(home: Home) -> Self {
        Overlays {
            home,
            list: Vec::new(),
            window: (800.0, 600.0),
            toast_mod: None,
            look: FrameLook::default(),
            spots: HashMap::new(),
            z: 0,
            next: 0,
            warned: HashSet::new(),
            diags: Vec::new(),
        }
    }

    pub fn set_window(&mut self, w: f32, h: f32) {
        self.window = (w, h);
    }

    /// The layout root's `toast` (None = the shipped `toast`).
    pub fn set_toast_mod(&mut self, name: Option<String>) {
        self.toast_mod = name;
    }

    pub fn set_look(&mut self, look: FrameLook) {
        self.look = look;
    }

    pub fn take_diags(&mut self) -> Vec<Diag> {
        std::mem::take(&mut self.diags)
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Open overlays back to front.
    pub fn list(&self) -> Vec<&Overlay> {
        let mut v: Vec<&Overlay> = self.list.iter().collect();
        v.sort_by_key(|o| (o.kind.rank(), o.z));
        v
    }

    pub fn get(&self, id: &str) -> Option<&Overlay> {
        self.list.iter().find(|o| o.answers(id))
    }

    /// Whether `copy` is one of the overlays' views.
    pub fn owns(&self, copy: CopyId) -> bool {
        self.list.iter().any(|o| o.copy == copy)
    }

    /// The top dialog or popup (Esc, `overlay.close` without an id).
    pub fn top_dismissable(&self) -> Option<&Overlay> {
        self.list().into_iter().rev().find(|o| o.kind.dismissable())
    }

    /// Specs of open overlays with `key` + `keep`, for h13 to reopen on the next start.
    pub fn kept(&self) -> Vec<Value> {
        self.list()
            .into_iter()
            .filter(|o| o.keep && o.key.is_some())
            .map(|o| o.spec.clone())
            .collect()
    }

    fn bump_z(&mut self) -> u64 {
        self.z += 1;
        self.z
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-{}", self.next)
    }

    fn warn_once(&mut self, key: String, d: Diag) {
        if self.warned.insert(key) {
            self.diags.push(d);
        }
    }

    // -------------------------------------------------------------------------------------------- requests

    /// Applies the `herdr` module's UI queue in order. Returns the requests this layer does not handle.
    pub fn apply(
        &mut self,
        rt: &mut Runtime,
        reqs: Vec<UiRequest>,
        pointer: Option<(f32, f32)>,
        now_ms: u64,
    ) -> Vec<UiRequest> {
        let mut rest = Vec::new();
        for r in reqs {
            match r {
                UiRequest::OpenOverlay { id, spec, opener } => {
                    if let Err(d) = self.open(rt, &id, &spec, opener, pointer) {
                        self.diags.push(d);
                    }
                }
                UiRequest::CloseOverlay { id } => {
                    self.close(rt, &id);
                }
                UiRequest::Notify { id, note } => {
                    if let Err(d) = self.notify(rt, &id, &note, now_ms) {
                        self.diags.push(d);
                    }
                }
                UiRequest::Ask(ask) => {
                    if let Err(d) = self.ask(rt, &ask) {
                        self.diags.push(d);
                    }
                }
                UiRequest::Command { name, args } if name == "mod.open" => {
                    if let Some(m) = args.get("name").and_then(Value::as_str) {
                        if let Err(d) = self.toggle_mod(rt, m, pointer) {
                            self.diags.push(d);
                        }
                    }
                }
                UiRequest::Command { name, args } if name == "overlay.close" => {
                    match args.get("id").and_then(Value::as_str) {
                        Some(id) => self.close(rt, id),
                        None => self.close_top(rt),
                    };
                }
                other => rest.push(other),
            }
        }
        rest
    }

    /// `openOverlay(spec)` with the id the mod already got.
    pub fn open(
        &mut self,
        rt: &mut Runtime,
        id: &str,
        spec: &Value,
        opener: Option<String>,
        pointer: Option<(f32, f32)>,
    ) -> Result<(), Diag> {
        let Some(mod_name) = spec.get("mod").and_then(Value::as_str) else {
            return Err(Diag::warn(
                opener
                    .map(|m| format!("mods/{m}"))
                    .unwrap_or_else(|| "overlay".into()),
                "openOverlay: `layout` overlays are not supported yet",
            ));
        };
        let mj = self
            .home
            .load_mod_json(mod_name)
            .ok()
            .and_then(|p| p.value.overlay)
            .unwrap_or_default();
        let kind = match spec.get("kind").and_then(Value::as_str) {
            Some("popup") => Kind::Popup,
            Some("window") => Kind::Window,
            Some("dialog") => Kind::Dialog,
            _ => match mj.kind {
                Some(OverlayKind::Popup) => Kind::Popup,
                Some(OverlayKind::Window) => Kind::Window,
                _ => Kind::Dialog,
            },
        };
        let framed = match spec.get("frame").and_then(Value::as_str) {
            Some(f) => f != "none",
            None => mj.frame.as_deref() != Some("none"),
        };
        let width = dim_of(spec.get("width")).or(mj.width);
        let height = dim_of(spec.get("height")).or(mj.height);
        let at = spec.get("at");
        let mut place = match at {
            Some(Value::String(s)) if s == "pointer" => pointer
                .map(|(x, y)| Place::Point(x, y))
                .unwrap_or(Place::Center),
            Some(Value::Object(o)) => match (
                o.get("x").and_then(Value::as_f64),
                o.get("y").and_then(Value::as_f64),
            ) {
                (Some(x), Some(y)) => Place::Point(x as f32, y as f32),
                _ => Place::Center,
            },
            _ => match &mj.at {
                Some(OverlayAt::Point { x, y }) => Place::Point(*x, *y),
                Some(a) if a.name() == Some("top") => Place::Top(mj.offset.unwrap_or(0.0)),
                _ if kind == Kind::Popup => pointer
                    .map(|(x, y)| Place::Point(x, y))
                    .unwrap_or(Place::Center),
                _ => Place::Center,
            },
        };
        let key = spec.get("key").and_then(Value::as_str).map(str::to_string);
        let keep = spec.get("keep").and_then(Value::as_bool).unwrap_or(false);
        let modal = spec.get("modal").and_then(Value::as_bool).unwrap_or(false);
        let mut aliases = Vec::new();
        let mut id = id.to_string();
        if let Some(k) = &key {
            if let Some(i) = self.list.iter().position(|o| o.key.as_deref() == Some(k)) {
                // Same key: the new one replaces the open one, in its place.
                let old = self.list.remove(i);
                if at.is_none() {
                    place = Place::Point(old.rect.x, old.rect.y);
                }
                aliases = old.aliases;
                aliases.push(std::mem::replace(&mut id, old.id));
                aliases.retain(|a| *a != id);
                let _ = rt.close(old.copy);
            } else if let (Some(&(x, y)), None) = (self.spots.get(k), at) {
                place = Place::Point(x, y);
            }
        }
        let props = props_with(spec.get("props"), &id);
        let copy = rt.open(mod_name, props)?;
        let z = self.bump_z();
        self.list.push(Overlay {
            id,
            aliases,
            mod_name: mod_name.to_string(),
            copy,
            kind,
            modal,
            framed,
            key,
            keep,
            place,
            width,
            height,
            rect: Rect::ZERO,
            scene: None,
            deadline_ms: None,
            opener,
            toggled: false,
            spec: spec.clone(),
            z,
        });
        Ok(())
    }

    /// `notify(note)` → a toast with id `id`.
    pub fn notify(
        &mut self,
        rt: &mut Runtime,
        id: &str,
        note: &Value,
        now_ms: u64,
    ) -> Result<(), Diag> {
        let mut name = "toast".to_string();
        if let Some(m) = self.toast_mod.clone() {
            if self.home.mod_dir(&m).join("main.js").is_file() {
                name = m;
            } else {
                self.warn_once(
                    format!("toast:{m}"),
                    Diag::warn(
                        format!("layouts ({m})"),
                        format!("toast mod {m:?} not found; using the shipped toast"),
                    ),
                );
            }
        }
        let timeout = note.get("timeout").and_then(Value::as_f64);
        let deadline = match timeout {
            Some(t) if t <= 0.0 => None,
            Some(t) => Some(now_ms + t as u64),
            None => Some(now_ms + TOAST_TIMEOUT_MS),
        };
        let mut props = props_with(Some(note), id);
        if timeout.is_none() {
            props["timeout"] = Value::from(TOAST_TIMEOUT_MS);
        }
        let mj = self
            .home
            .load_mod_json(&name)
            .ok()
            .and_then(|p| p.value.overlay)
            .unwrap_or_default();
        let framed = mj.frame.as_deref() != Some("none");
        let copy = rt.open(&name, props)?;
        let z = self.bump_z();
        self.list.push(Overlay {
            id: id.to_string(),
            aliases: Vec::new(),
            mod_name: name,
            copy,
            kind: Kind::Toast,
            modal: false,
            framed,
            key: None,
            keep: false,
            place: Place::Center,
            width: mj.width.or(Some(Dim::Px(TOAST_W))),
            height: mj.height.or(Some(Dim::Px(TOAST_H))),
            rect: Rect::ZERO,
            scene: None,
            deadline_ms: deadline,
            opener: None,
            toggled: false,
            spec: note.clone(),
            z,
        });
        // Oldest toasts beyond the cap go.
        let mut toasts: Vec<(u64, String)> = self
            .list
            .iter()
            .filter(|o| o.kind == Kind::Toast)
            .map(|o| (o.z, o.id.clone()))
            .collect();
        toasts.sort();
        while toasts.len() > MAX_TOASTS {
            let (_, old) = toasts.remove(0);
            self.close(rt, &old);
        }
        Ok(())
    }

    /// A command needs the person: open `prompt` / `confirm` as a dialog.
    pub fn ask(&mut self, rt: &mut Runtime, ask: &NeedsInput) -> Result<(), Diag> {
        let id = self.fresh_id("ask");
        let mut spec = serde_json::json!({
            "mod": ask.mod_name, "kind": "dialog", "width": ASK_W, "props": ask.props,
        });
        if ask.kind == AskKind::Confirm {
            spec["height"] = Value::from(CONFIRM_H);
        }
        self.open(rt, &id, &spec, None, None)
    }

    /// `mod.open {name}`: opens the mod as its mod.json overlay; again closes it.
    pub fn toggle_mod(
        &mut self,
        rt: &mut Runtime,
        name: &str,
        pointer: Option<(f32, f32)>,
    ) -> Result<(), Diag> {
        if let Some(o) = self.list.iter().find(|o| o.toggled && o.mod_name == name) {
            let id = o.id.clone();
            self.close(rt, &id);
            return Ok(());
        }
        let id = self.fresh_id("mod");
        self.open(rt, &id, &serde_json::json!({ "mod": name }), None, pointer)?;
        if let Some(o) = self.list.last_mut() {
            o.toggled = true;
        }
        Ok(())
    }

    /// Closes the overlay `id` answers to. `false` = no such overlay (already closed).
    pub fn close(&mut self, rt: &mut Runtime, id: &str) -> bool {
        let Some(i) = self.list.iter().position(|o| o.answers(id)) else {
            return false;
        };
        let o = self.list.remove(i);
        if let (Some(k), Kind::Window) = (&o.key, o.kind) {
            self.spots.insert(k.clone(), (o.rect.x, o.rect.y));
        }
        if let Err(d) = rt.close(o.copy) {
            self.diags.push(d);
        }
        true
    }

    /// Closes the top dialog or popup.
    pub fn close_top(&mut self, rt: &mut Runtime) -> bool {
        match self.top_dismissable().map(|o| o.id.clone()) {
            Some(id) => self.close(rt, &id),
            None => false,
        }
    }

    /// Closes every overlay (layout switch, reload).
    pub fn close_all(&mut self, rt: &mut Runtime) {
        let ids: Vec<String> = self.list.iter().map(|o| o.id.clone()).collect();
        for id in ids {
            self.close(rt, &id);
        }
    }

    // -------------------------------------------------------------------------------------------- time

    /// Closes toasts whose timeout ran out. Returns whether any closed.
    pub fn tick(&mut self, rt: &mut Runtime, now_ms: u64) -> bool {
        let due: Vec<String> = self
            .list
            .iter()
            .filter(|o| o.deadline_ms.is_some_and(|d| d <= now_ms))
            .map(|o| o.id.clone())
            .collect();
        for id in &due {
            self.close(rt, id);
        }
        !due.is_empty()
    }

    /// Milliseconds until the next toast closes.
    pub fn next_wake_ms(&self, now_ms: u64) -> Option<u64> {
        self.list
            .iter()
            .filter_map(|o| o.deadline_ms)
            .map(|d| d.saturating_sub(now_ms))
            .min()
    }

    // -------------------------------------------------------------------------------------------- render

    /// Renders overlays that are new or whose copy is in `dirty` (from `rt.take_dirty()`; other copies are
    /// ignored). An overlay whose render fails closes, with a diag.
    pub fn rerender(&mut self, rt: &mut Runtime, dirty: &[CopyId]) {
        let mut failed = Vec::new();
        for o in &mut self.list {
            if o.scene.is_some() && !dirty.contains(&o.copy) {
                continue;
            }
            let root = rt.render(o.copy).and_then(|v| {
                // reading the tree can run the mod's getters: under the run limits too
                let (copy, name) = (o.copy, o.mod_name.clone());
                rt.guarded(copy, |ctx| {
                    take_root(&v, copy, ctx).map_err(|e| Diag::error(format!("mods/{name}/main.js"), e.to_string()))
                })
            });
            match root {
                Ok(el) => match &mut o.scene {
                    Some(s) => s.replace(el),
                    None => o.scene = Some(Scene::new(el)),
                },
                Err(d) => {
                    self.diags.push(d);
                    failed.push(o.id.clone());
                }
            }
        }
        for id in failed {
            self.close(rt, &id);
        }
    }

    fn max_h(&self, kind: Kind) -> f32 {
        let h = self.window.1 - 2.0 * MARGIN;
        match kind {
            Kind::Dialog => h.min(self.window.1 * 0.8),
            _ => h,
        }
        .max(1.0)
    }

    fn width_of(&self, o: &Overlay) -> f32 {
        let (ww, _) = self.window;
        let def = match o.kind {
            Kind::Popup => POPUP_W,
            Kind::Toast => TOAST_W,
            _ => DIALOG_W,
        };
        resolve(o.width, ww)
            .unwrap_or(def)
            .min(ww - 2.0 * MARGIN)
            .max(1.0)
    }

    fn place_rect(&self, place: Place, w: f32, h: f32) -> Rect {
        let (ww, wh) = self.window;
        let (x, y) = match place {
            Place::Center => ((ww - w) / 2.0, (wh - h) / 2.0),
            Place::Top(off) => ((ww - w) / 2.0, off),
            Place::Point(x, y) => (x, y),
        };
        let x = x.min(ww - MARGIN - w).max(MARGIN.min(ww - w).max(0.0));
        let y = y.min(wh - MARGIN - h).max(MARGIN.min(wh - h).max(0.0));
        Rect::new(x.round(), y.round(), w, h)
    }

    /// Lays out and paints every overlay, back to front: dialog backdrop, host frame (unless `frame: "none"`),
    /// then the view clipped to its rect. Returns the soonest motion wake.
    pub fn frame(&mut self, cx: &mut RenderCx<'_>, out: &mut Vec<DisplayItem>) -> Option<u64> {
        let (ww, wh) = self.window;
        let mut order: Vec<usize> = (0..self.list.len()).collect();
        order.sort_by_key(|&i| (self.list[i].kind.rank(), self.list[i].z));
        // Toast stack: newest lowest.
        let mut toast_y = wh - TOAST_INSET;
        let mut toast_rects = HashMap::new();
        for &i in order.iter().rev() {
            let o = &self.list[i];
            if o.kind != Kind::Toast {
                continue;
            }
            let w = self.width_of(o);
            let h = resolve(o.height, wh).unwrap_or(TOAST_H);
            toast_y -= h;
            toast_rects.insert(i, Rect::new(ww - TOAST_INSET - w, toast_y, w, h));
            toast_y -= TOAST_GAP;
        }
        let mut wake: Option<u64> = None;
        let mut scratch = Vec::new();
        for &i in &order {
            let w = self.width_of(&self.list[i]);
            let kind = self.list[i].kind;
            let rect = match toast_rects.get(&i) {
                Some(r) => *r,
                None => {
                    let h = match resolve(self.list[i].height, wh) {
                        Some(h) => h.min(wh - 2.0 * MARGIN).max(1.0),
                        None => {
                            // As tall as the content: lay out once at the most it may take.
                            let max = self.max_h(kind);
                            let o = &mut self.list[i];
                            match &mut o.scene {
                                Some(s) => {
                                    scratch.clear();
                                    s.frame(Rect::new(0.0, 0.0, w, max), cx, &mut scratch);
                                    s.root()
                                        .and_then(|r| s.node(r))
                                        .map(|n| n.rect.h)
                                        .unwrap_or(0.0)
                                        .clamp(1.0, max)
                                }
                                None => max,
                            }
                        }
                    };
                    self.place_rect(self.list[i].place, w, h)
                }
            };
            let look = self.look.clone();
            let o = &mut self.list[i];
            o.rect = rect;
            let Some(scene) = &mut o.scene else { continue };
            if kind == Kind::Dialog {
                out.push(DisplayItem::Rect {
                    rect: Rect::new(0.0, 0.0, ww, wh),
                    fill: Some(Paint::Solid(look.backdrop)),
                    radius: Corners::ZERO,
                    border: None,
                    shadow: None,
                    opacity: 1.0,
                });
            }
            let radius = if o.framed {
                Corners::all(look.radius)
            } else {
                Corners::ZERO
            };
            if o.framed {
                out.push(DisplayItem::Rect {
                    rect,
                    fill: Some(Paint::Solid(look.bg)),
                    radius,
                    border: Some((1.0, look.border)),
                    shadow: look.shadow,
                    opacity: 1.0,
                });
            }
            out.push(DisplayItem::PushClip { rect, radius });
            let info = scene.frame(rect, cx, out);
            out.push(DisplayItem::PopClip);
            if let Some(n) = info.next_wake_ms {
                wake = Some(wake.map_or(n, |w| w.min(n)));
            }
        }
        wake
    }

    /// The overlays' laid-out scenes as event layers, back to front: dialogs and popups block pointer input
    /// to what is below them ([`Layer::modal`]); windows and toasts do not.
    pub fn layers(&mut self) -> Vec<Layer<'_>> {
        let mut v: Vec<&mut Overlay> = self.list.iter_mut().collect();
        v.sort_by_key(|o| (o.kind.rank(), o.z));
        v.into_iter()
            .filter_map(|o| {
                let blocks = o.kind.dismissable();
                o.scene.as_mut().map(|s| {
                    if blocks {
                        Layer::modal(s)
                    } else {
                        Layer::new(s)
                    }
                })
            })
            .collect()
    }

    // -------------------------------------------------------------------------------------------- input

    /// A press at (x, y): which dialogs/popups it closes, whether it is used up, the window it hit.
    fn press_beside(&self, x: f32, y: f32) -> (Vec<String>, bool, Option<String>) {
        let mut close = Vec::new();
        for o in self.list().into_iter().rev() {
            if o.scene.is_some() && o.rect.contains(x, y) {
                let win = (o.kind == Kind::Window).then(|| o.id.clone());
                return (close, false, win);
            }
            match o.kind {
                Kind::Toast | Kind::Window => {}
                Kind::Popup => close.push(o.id.clone()),
                Kind::Dialog => {
                    if !o.modal {
                        close.push(o.id.clone());
                    }
                    // A dialog blocks everything below it.
                    return (close, true, None);
                }
            }
        }
        let used = !close.is_empty();
        (close, used, None)
    }

    /// Dispatches one input with the overlays above `base` (the layout's layers, back to front). Handles
    /// click-beside dismissal, window raising, Esc and resize first; see the module docs.
    pub fn dispatch<'a>(
        &'a mut self,
        ev: &mut Events,
        rt: &mut Runtime,
        mut base: Vec<Layer<'a>>,
        drag_regions: &[Rect],
        input: &Input,
    ) -> Outcome {
        match input {
            Input::Resize { w, h, .. } => self.set_window(*w, *h),
            Input::MouseDown { x, y, .. } => {
                let (close, used, win) = self.press_beside(*x, *y);
                for id in &close {
                    self.close(rt, id);
                }
                if let Some(id) = win {
                    let z = self.bump_z();
                    if let Some(o) = self.list.iter_mut().find(|o| o.id == id) {
                        o.z = z;
                    }
                }
                if used {
                    return Outcome {
                        redraw: !close.is_empty(),
                        handled: true,
                        ..Outcome::default()
                    };
                }
            }
            Input::Key { key, .. } if key.eq_ignore_ascii_case("escape") => {
                if let Some(id) = self.top_dismissable().map(|o| o.id.clone()) {
                    let mut out = match self
                        .list
                        .iter_mut()
                        .find(|o| o.id == id)
                        .and_then(|o| o.scene.as_mut())
                    {
                        Some(s) => ev.dispatch(rt, &mut [Layer::modal(s)], &[], input),
                        None => Outcome::default(),
                    };
                    if !out.handled {
                        self.close(rt, &id);
                        out.handled = true;
                        out.redraw = true;
                    }
                    return out;
                }
            }
            _ => {}
        }
        base.extend(self.layers());
        ev.dispatch(rt, &mut base, drag_regions, input)
    }
}
