//! Hit testing + pointer/key/scroll/focus/drag dispatch into JS (h08).
//!
//! [`Events`] turns host [`Input`]s into calls of the handlers mods registered with `on_click`, `on_mouse_*`,
//! `on_hover`, `on_scroll_wheel`, `on_key_down`, `on_drop`, `on_action`, … (GK:736-848), and edits focused
//! `Input` elements. It owns the [`UiState`] the renderer reads (hover / active / focus / scroll offsets).
//!
//! Entry points (h12 overlays, h13 `Engine::input`):
//! - [`Events::dispatch`]`(rt, layers, drag_regions, input)` → [`Outcome`] (`effects` such as
//!   [`Effect::StartWindowDrag`], `redraw`, `cursor`, `hit_layer`, `handled`). `layers` are the laid-out
//!   [`Scene`]s back to front ([`Layer::modal`] stops pointer input from reaching the layers below).
//! - [`Events::after_frame`] after every `Scene::frame`: `on_size_change` (initial size and every change).
//! - [`Events::dispatch_action`]: `window.dispatch_action(name)` / menu items → `on_action` handlers.
//! - [`Events::sync_focus`]: after JS ran outside a dispatch (timers, init), fires `InputState` `focus`/`blur`
//!   and copies the focused handle into [`UiState::focused`].
//! - Handlers that change view state call `cx.notify()`; the caller re-renders the dirty copies
//!   (`Runtime::take_dirty`) and hands the new trees to `Scene::replace`. All state here is keyed by
//!   [`Node::key`], so it survives re-renders.
//!
//! Decisions (behavior the docs leave open, decided here):
//! - Pointer events go to the topmost layer whose hit test is non-empty; they bubble innermost → root
//!   within that layer. `cx.stop_propagation()` ends the walk after the handler that called it.
//! - `on_click` fires on a left mouse up that lands inside an element that also got the down (GPUI), inner
//!   first; elements with `disabled(true)` get no click.
//! - Virtual lists (GK `on_item_click` / `on_item_secondary_click`): a click on a row, or a right-button press
//!   over one, also reaches the list's item handler right after the row's own handlers, told the row's
//!   `get_key(index)` (the press also gets the event, located against the row); the walk then goes on to the
//!   list and its ancestors. herdr-app throws on `on_click` inside an item renderer; mmux lets it run.
//! - Window drag: a left press inside a `window_drag` rect whose `on_mouse_down` walk was *not* stopped arms a
//!   drag; the first move with the button held emits [`Effect::StartWindowDrag`] (and cancels the click), so a
//!   plain click on a button inside a drag bar still clicks (AGENTS.md "window_drag").
//! - A press focuses the innermost `track_focus` element or `Input` under it; a press on nothing focusable
//!   leaves focus alone.
//! - Keys walk the focus path (the focused element and its ancestors). If no `on_key_down` stopped them, a
//!   focused `Input` edits; then `cx.bind_keys` chords dispatch their action along the same path.
//! - Scroll: per node, inner first: its `on_scroll_wheel` handlers, then, if it is a scroll area that can still
//!   move that way, it scrolls and the walk stops. `delta` is GPUI's (positive y = toward the top); wheel
//!   lines are [`LINE_PX`] px.
//! - Input editing: printable `chars` (no ctrl/cmd), backspace/delete (alt = word, cmd = to the edge),
//!   left/right/home/end (+shift extends, alt = word, cmd = edge), cmd-a, cmd-c/cmd-x (to the clipboard queue),
//!   enter = `submit {secondary, shift}` (Editor: enter inserts a newline, cmd/ctrl-enter submits), and the
//!   synthetic key `"paste"` whose `chars` is the pasted text (empty → `paste_other`). Other keys (escape,
//!   tab, up/down, …) are not consumed.
//! - Open state (GK:909, 1155): a controlled `Popover` (one given `open(...)`), `Select` or `Combobox` with
//!   `on_open_change` is told `!open` on a press on it outside its content slot (its `mouse_button`, default
//!   left), `false` on a press outside it while open, and `false` on Escape while open (Escape is then
//!   consumed). A `HoverCard` accepts the handler and never calls it, as in herdr-app.

use std::collections::{HashMap, HashSet};

use boa_engine::{js_string, JsObject, JsValue};
use serde_json::{json, Value};

use crate::js::Runtime;
use crate::kit::builders::{kit_state, splice_utf16};
use crate::kit::element::{
    popover_open, ElementKind, EventKind, Handler, InputStateData, SLOT_ATTR,
};
use crate::kit::parse::MouseButton;
use crate::render::{Node, NodeId, Scene, UiState};
use crate::types::{CursorKind, Rect};

pub use crate::types::{Effect, Input, Mods};

/// Points per wheel line (`Input::Scroll { lines: true }`).
pub const LINE_PX: f32 = 20.0;

/// One laid-out view in the window, back to front.
pub struct Layer<'a> {
    pub scene: &'a mut Scene,
    /// Pointer input that misses this layer does not reach the layers below (modal overlays, h12).
    pub modal: bool,
}

impl<'a> Layer<'a> {
    pub fn new(scene: &'a mut Scene) -> Self {
        Layer {
            scene,
            modal: false,
        }
    }
    pub fn modal(scene: &'a mut Scene) -> Self {
        Layer { scene, modal: true }
    }
}

/// What one [`Events::dispatch`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// Things only the app can do ([`Effect::StartWindowDrag`]).
    pub effects: Vec<Effect>,
    /// Hover / active / focus / scroll changed: draw a new frame (JS re-renders come from `take_dirty`).
    pub redraw: bool,
    /// Cursor for the pointer's position.
    pub cursor: CursorKind,
    /// Index (into `layers`) of the layer the pointer hit; `None` = nothing (h12: outside-click dismiss).
    pub hit_layer: Option<usize>,
    /// A handler ran, an input edited, or a scroll area moved.
    pub handled: bool,
}

#[derive(Debug, Clone)]
struct Press {
    layer: usize,
    button: u8,
    clicks: u8,
    mods: Mods,
    /// Keys of the hit chain at the down, inner first.
    chain: Vec<String>,
    /// Armed window drag (left press in a drag region, not stopped).
    drag: bool,
}

/// Event dispatcher + the interaction state the renderer reads.
#[derive(Debug, Default)]
pub struct Events {
    /// Read by `Scene::frame` (pass `&mut events.ui` in `RenderCx`).
    pub ui: UiState,
    pointer: Option<(f32, f32)>,
    press: Option<Press>,
    mods: Mods,
    /// Keys with `on_hover` currently told "true".
    hover_told: HashSet<String>,
    sizes: HashMap<String, (f32, f32)>,
    /// Last focus seen (for InputState focus/blur).
    focus_seen: Option<u64>,
    cursor: CursorKind,
}

fn button_name(code: u8) -> &'static str {
    match code {
        1 => "right",
        2 => "middle",
        3 => "back",
        4 => "forward",
        _ => "left",
    }
}

fn button_of(code: u8) -> MouseButton {
    match code {
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        _ => MouseButton::Left,
    }
}

/// GPUI `Modifiers` JSON.
pub fn modifiers_json(m: &Mods) -> Value {
    json!({ "shift": m.shift, "control": m.ctrl, "alt": m.alt, "platform": m.cmd, "function": m.function })
}

/// The chord as a binding spells it: `ctrl-alt-shift-cmd-fn-<key>`.
pub fn keystroke(key: &str, m: &Mods) -> String {
    let mut s = String::new();
    for (on, name) in [
        (m.ctrl, "ctrl-"),
        (m.alt, "alt-"),
        (m.shift, "shift-"),
        (m.cmd, "cmd-"),
        (m.function, "fn-"),
    ] {
        if on {
            s.push_str(name);
        }
    }
    s.push_str(key);
    s
}

/// Parses one chord (`"cmd-shift-s"`, `"ctrl-k"`) into (mods, key). Sequences are not chords: `None`.
fn parse_chord(s: &str) -> Option<(Mods, String)> {
    let s = s.trim();
    if s.is_empty() || s.contains(' ') {
        return None;
    }
    let mut m = Mods::default();
    let mut parts: Vec<&str> = s.split('-').collect();
    // "cmd--" = cmd + minus
    let key = if s.ends_with("--") {
        parts.truncate(parts.len().saturating_sub(2));
        "-".to_string()
    } else {
        parts.pop()?.to_string()
    };
    for p in parts {
        match p {
            "ctrl" | "control" => m.ctrl = true,
            "alt" | "option" => m.alt = true,
            "shift" => m.shift = true,
            "cmd" | "platform" | "super" | "win" => m.cmd = true,
            "fn" | "function" => m.function = true,
            _ => return None,
        }
    }
    Some((m, key.to_lowercase()))
}

/// Matches a `key_context` predicate (`"Editor"`, `"Pane && !modal"`, `a || b`) against the context names on
/// the focus path. Unparsable → false.
fn context_matches(pred: &str, names: &HashSet<String>) -> bool {
    pred.split("||").any(|conj| {
        conj.split("&&").all(|t| {
            let t = t.trim().trim_matches(|c| c == '(' || c == ')').trim();
            match t.strip_prefix('!') {
                Some(n) => !names.contains(n.trim()),
                None => !t.is_empty() && names.contains(t),
            }
        })
    })
}

fn bounds_json(r: &Rect) -> Value {
    json!({ "x": r.x, "y": r.y, "width": r.w, "height": r.h })
}

fn pos_json(x: f32, y: f32) -> Value {
    json!({ "x": x, "y": y })
}

/// Event JSON for `node` with element-relative fields added.
fn located(base: &Value, n: &Node, x: f32, y: f32) -> Value {
    let mut v = base.clone();
    if let Value::Object(o) = &mut v {
        o.insert(
            "local_position".into(),
            pos_json(x - n.rect.x, y - n.rect.y),
        );
        o.insert("bounds".into(), bounds_json(&n.rect));
    }
    v
}

fn chain_of(scene: &Scene, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = Some(id);
    while let Some(c) = cur {
        out.push(c);
        cur = scene.node(c).and_then(|n| n.parent);
    }
    out
}

fn input_focus_id(n: &Node) -> Option<u64> {
    let o = n.el.input.as_ref()?;
    let d = o.downcast_ref::<InputStateData>()?;
    (!d.released).then_some(d.focus_id)
}

fn focus_id_of(n: &Node) -> Option<u64> {
    n.el.focus_handle.or_else(|| input_focus_id(n))
}

fn is_disabled(n: &Node) -> bool {
    matches!(n.el.attr("disabled"), Some("true"))
}

/// Matching handlers of one node, cloned out of the scene so JS can run while the scene is borrowed elsewhere.
fn handlers_of(
    n: &Node,
    kind: EventKind,
    button: Option<MouseButton>,
    action: Option<&str>,
) -> Vec<Handler> {
    n.el.handlers
        .get(kind)
        .filter(|h| button.is_none() || h.button.is_none() || h.button == button)
        .filter(|h| action.is_none() || h.action.as_deref() == action)
        .cloned()
        .collect()
}

/// A root whose open state the script controls through `on_open_change`, and whether it is open now.
fn open_root(n: &Node) -> Option<bool> {
    if !n.el.handlers.has(EventKind::OpenChange) {
        return None;
    }
    match n.el.attr("component") {
        Some("Popover") if n.el.attr("open").is_some() => Some(popover_open(&n.el)),
        Some("Select" | "Combobox") => Some(n.el.attr("open") == Some("true")),
        _ => None,
    }
}

/// Every drawn open-state root: (layer, node, open).
fn open_roots(layers: &[Layer]) -> Vec<(usize, NodeId, bool)> {
    let mut out = Vec::new();
    for (li, l) in layers.iter().enumerate().rev() {
        for id in l.scene.drawn() {
            if let Some(open) = l.scene.node(id).and_then(open_root) {
                out.push((li, id, open));
            }
        }
    }
    out
}

/// Calls a root's `on_open_change(open, cx)` handlers.
fn open_change(rt: &mut Runtime, n: &Node, open: bool) {
    for h in handlers_of(n, EventKind::OpenChange, None, None) {
        call(rt, n.el.copy, &h, JsValue::from(open));
    }
    rt.take_stop_propagation();
}

/// Calls `f(arg, cx)` for `copy`. Returns whether the handler stopped propagation.
fn call(rt: &mut Runtime, copy: u64, h: &Handler, arg: JsValue) -> bool {
    let f = JsValue::from(h.f.clone());
    let _ = rt.call(copy, &f, &JsValue::undefined(), &[arg]); // errors are filed as Diags by the runtime
    rt.take_stop_propagation()
}

fn to_js(rt: &mut Runtime, v: &Value) -> JsValue {
    JsValue::from_json(v, rt.context()).unwrap_or_default()
}

/// The list-level handler a row event also reaches: a click → `on_item_click`, a right press →
/// `on_item_secondary_click` (gpui-kit.d.ts: one handler for the whole virtual list, told the row's key).
fn item_kind(kind: EventKind, button: Option<MouseButton>) -> Option<EventKind> {
    match (kind, button) {
        (EventKind::Click, _) => Some(EventKind::ItemClick),
        (EventKind::MouseDown, Some(MouseButton::Right)) => Some(EventKind::ItemSecondaryClick),
        _ => None,
    }
}

/// `get_key(index)` of a virtual list (its stable row key), else the index as a string.
fn item_key(rt: &mut Runtime, list: &Node, index: usize) -> String {
    let fallback = index.to_string();
    let Some(f) = list
        .el
        .virtual_list
        .as_ref()
        .and_then(|v| v.get_key.clone())
    else {
        return fallback;
    };
    let f = JsValue::from(f);
    // `index` as a JS number: an integer, so `String(i)` and template strings read "3", not "3.0"
    let i = JsValue::from(index as u32);
    match rt.call(list.el.copy, &f, &JsValue::undefined(), &[i]) {
        Ok(v) => v
            .to_string(rt.context())
            .map(|s| s.to_std_string_escaped())
            .unwrap_or(fallback),
        Err(_) => fallback, // filed as a Diag by the runtime
    }
}

/// Walks `chain` (inner first) calling `kind` handlers with `arg(node)`. Returns (ran, stopped).
///
/// A virtual list's row passes the event on to the list's item handlers ([`item_kind`]) right after its own,
/// as `(key, cx)` for a click and `(key, event, cx)` for a right press (`event` located against the row), so
/// the elements around the list still get it after, in bubble order.
fn bubble(
    rt: &mut Runtime,
    scene: &Scene,
    chain: &[NodeId],
    kind: EventKind,
    button: Option<MouseButton>,
    action: Option<&str>,
    mut arg: impl FnMut(&Node) -> Value,
) -> (bool, bool) {
    let mut ran = false;
    let item = item_kind(kind, button);
    for id in chain {
        let Some(n) = scene.node(*id) else { continue };
        let hs = handlers_of(n, kind, button, action);
        if !hs.is_empty() {
            let copy = n.el.copy;
            let v = arg(n);
            for h in &hs {
                ran = true;
                let a = to_js(rt, &v);
                if call(rt, copy, h, a) {
                    return (true, true);
                }
            }
        }
        let Some(item) = item else { continue };
        let Some((list_id, index)) = scene.vl_item(*id) else {
            continue;
        };
        let Some(list) = scene.node(list_id) else {
            continue;
        };
        let hs = handlers_of(list, item, None, None);
        if hs.is_empty() {
            continue;
        }
        let key = item_key(rt, list, index);
        let ev = (item == EventKind::ItemSecondaryClick).then(|| arg(n));
        for h in &hs {
            ran = true;
            let mut args = vec![JsValue::from(js_string!(key.as_str()))];
            if let Some(ev) = &ev {
                args.push(to_js(rt, ev));
            }
            let f = JsValue::from(h.f.clone());
            let _ = rt.call(list.el.copy, &f, &JsValue::undefined(), &args);
            if rt.take_stop_propagation() {
                return (true, true);
            }
        }
    }
    (ran, false)
}

/// Passive window-wide handlers (`on_window_mouse_move` / `on_window_mouse_up`) on every drawn node.
fn broadcast(
    rt: &mut Runtime,
    layers: &[Layer],
    kind: EventKind,
    button: Option<MouseButton>,
    base: &Value,
    x: f32,
    y: f32,
) -> bool {
    let mut ran = false;
    for l in layers.iter().rev() {
        for id in l.scene.drawn() {
            let Some(n) = l.scene.node(id) else { continue };
            let hs = handlers_of(n, kind, button, None);
            if hs.is_empty() {
                continue;
            }
            let v = located(base, n, x, y);
            for h in &hs {
                ran = true;
                let a = to_js(rt, &v);
                call(rt, n.el.copy, h, a);
            }
        }
    }
    rt.take_stop_propagation();
    ran
}

impl Events {
    pub fn new() -> Self {
        Events::default()
    }

    /// Topmost layer hit at (x, y) and its chain (inner first).
    fn hit(layers: &[Layer], x: f32, y: f32) -> Option<(usize, Vec<NodeId>)> {
        for (i, l) in layers.iter().enumerate().rev() {
            let chain = l.scene.hit_test(x, y);
            if !chain.is_empty() {
                return Some((i, chain));
            }
            if l.modal {
                return None;
            }
        }
        None
    }

    /// Dispatches one host input. See the module docs for the rules.
    pub fn dispatch(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        drag_regions: &[Rect],
        input: &Input,
    ) -> Outcome {
        rt.take_stop_propagation();
        let mut out = Outcome {
            cursor: self.cursor,
            ..Outcome::default()
        };
        match input {
            Input::MouseMove { x, y, mods } => {
                self.modifiers(rt, layers, mods, &mut out);
                self.mouse_move(rt, layers, *x, *y, mods, &mut out);
            }
            Input::MouseDown {
                x,
                y,
                button,
                clicks,
                mods,
            } => {
                self.modifiers(rt, layers, mods, &mut out);
                self.mouse_down(
                    rt,
                    layers,
                    drag_regions,
                    (*x, *y),
                    *button,
                    *clicks,
                    mods,
                    &mut out,
                );
            }
            Input::MouseUp { x, y, button, mods } => {
                self.modifiers(rt, layers, mods, &mut out);
                self.mouse_up(rt, layers, *x, *y, *button, mods, &mut out);
            }
            Input::Scroll {
                x,
                y,
                dx,
                dy,
                lines,
                phase,
            } => self.scroll(rt, layers, *x, *y, (*dx, *dy), *lines, *phase, &mut out),
            Input::Key {
                key,
                chars,
                mods,
                held,
            } => {
                self.modifiers(rt, layers, mods, &mut out);
                self.key(rt, layers, key, chars.as_deref(), mods, *held, &mut out);
            }
            Input::Drop { x, y, paths } => {
                if let Some((li, chain)) = Self::hit(layers, *x, *y) {
                    out.hit_layer = Some(li);
                    let v = json!({ "paths": paths });
                    let (ran, _) = bubble(
                        rt,
                        layers[li].scene,
                        &chain,
                        EventKind::Drop,
                        None,
                        None,
                        |_| v.clone(),
                    );
                    out.handled |= ran;
                }
            }
            Input::WindowActive(false) => {
                // The pointer state is unknown until the next move: drop hover.
                self.set_hover(rt, layers, None, &mut out);
                self.press = None;
                if self.ui.active.take().is_some() {
                    out.redraw = true;
                }
            }
            Input::WindowActive(true) | Input::Resize { .. } | Input::Tick { .. } => {}
        }
        self.sync_focus(rt, layers, &mut out);
        out.cursor = self.cursor;
        out
    }

    // -------------------------------------------------------------------------------------------- pointer

    fn mouse_move(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        x: f32,
        y: f32,
        mods: &Mods,
        out: &mut Outcome,
    ) {
        self.pointer = Some((x, y));
        let hit = Self::hit(layers, x, y);
        out.hit_layer = hit.as_ref().map(|h| h.0);
        // An armed window drag starts on the first move with the button held.
        if let Some(p) = &mut self.press {
            if p.drag {
                p.drag = false;
                p.chain.clear(); // a drag is not a click
                out.effects.push(Effect::StartWindowDrag);
                if self.ui.active.take().is_some() {
                    out.redraw = true;
                }
            }
        }
        self.set_hover(rt, layers, hit.as_ref(), out);
        let mut base = json!({ "position": pos_json(x, y), "modifiers": modifiers_json(mods) });
        if let Some(p) = &self.press {
            if p.button <= 2 {
                base["pressed_button"] = json!(button_name(p.button));
            }
        }
        if let Some((li, chain)) = &hit {
            let (ran, _) = bubble(
                rt,
                layers[*li].scene,
                chain,
                EventKind::MouseMove,
                None,
                None,
                |n| located(&base, n, x, y),
            );
            out.handled |= ran;
            self.cursor = layers[*li].scene.cursor(chain);
        } else {
            self.cursor = CursorKind::Arrow;
        }
        out.handled |= broadcast(rt, layers, EventKind::WindowMouseMove, None, &base, x, y);
    }

    /// Recomputes hover from a hit (whole chain of the hit layer) and tells `on_hover` handlers.
    fn set_hover(
        &mut self,
        rt: &mut Runtime,
        layers: &[Layer],
        hit: Option<&(usize, Vec<NodeId>)>,
        out: &mut Outcome,
    ) {
        let new: HashSet<String> = match hit {
            Some((li, chain)) => chain
                .iter()
                .filter_map(|id| layers[*li].scene.node(*id).map(|n| n.key.clone()))
                .collect(),
            None => HashSet::new(),
        };
        if new != self.ui.hovered {
            out.redraw = true;
            self.ui.hovered = new;
        }
        // on_hover: leaves (inner first doesn't matter), then enters, innermost first.
        let left: Vec<String> = self
            .hover_told
            .iter()
            .filter(|k| !self.ui.hovered.contains(*k))
            .cloned()
            .collect();
        for k in left {
            self.hover_told.remove(&k);
            if let Some((l, id)) = find_key(layers, &k) {
                let n = layers[l].scene.node(id).expect("found");
                for h in handlers_of(n, EventKind::Hover, None, None) {
                    out.handled = true;
                    call(rt, n.el.copy, &h, JsValue::from(false));
                }
            }
        }
        if let Some((li, chain)) = hit {
            let scene = &layers[*li].scene;
            for id in chain {
                let Some(n) = scene.node(*id) else { continue };
                if self.hover_told.contains(&n.key) || !n.el.handlers.has(EventKind::Hover) {
                    continue;
                }
                self.hover_told.insert(n.key.clone());
                for h in handlers_of(n, EventKind::Hover, None, None) {
                    out.handled = true;
                    call(rt, n.el.copy, &h, JsValue::from(true));
                }
            }
        }
        rt.take_stop_propagation();
    }

    #[allow(clippy::too_many_arguments)]
    fn mouse_down(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        drag_regions: &[Rect],
        (x, y): (f32, f32),
        button: u8,
        clicks: u8,
        mods: &Mods,
        out: &mut Outcome,
    ) {
        self.pointer = Some((x, y));
        let hit = Self::hit(layers, x, y);
        out.hit_layer = hit.as_ref().map(|h| h.0);
        let base = json!({
            "button": button_name(button), "click_count": clicks.max(1),
            "position": pos_json(x, y), "modifiers": modifiers_json(mods),
        });
        // Capture phase: on_mouse_down_out on every drawn node the press is outside of.
        let inside: HashSet<(usize, NodeId)> = hit
            .as_ref()
            .map(|(li, c)| c.iter().map(|id| (*li, *id)).collect())
            .unwrap_or_default();
        // Open-state roots: a press on one (not in its content) toggles it; a press outside an open one closes it.
        for (li, id, open) in open_roots(layers) {
            let scene = &*layers[li].scene;
            let Some(n) = scene.node(id) else { continue };
            let next = if inside.contains(&(li, id)) {
                let chain = hit.as_ref().map(|(_, c)| c.as_slice()).unwrap_or_default();
                let in_content = chain
                    .iter()
                    .take_while(|c| **c != id)
                    .filter_map(|c| scene.node(*c))
                    .any(|c| c.el.attr(SLOT_ATTR) == Some("content"));
                let opens_with = MouseButton::parse(n.el.attr("mouse_button").unwrap_or("left"));
                if in_content || opens_with != Some(button_of(button)) {
                    continue;
                }
                !open
            } else if open {
                false
            } else {
                continue;
            };
            out.handled = true;
            out.redraw = true;
            open_change(rt, n, next);
        }
        for (li, l) in layers.iter().enumerate().rev() {
            for id in l.scene.drawn() {
                if inside.contains(&(li, id)) {
                    continue;
                }
                let Some(n) = l.scene.node(id) else { continue };
                let hs = handlers_of(n, EventKind::MouseDownOut, None, None);
                if hs.is_empty() {
                    continue;
                }
                let v = located(&base, n, x, y);
                for h in &hs {
                    out.handled = true;
                    let a = to_js(rt, &v);
                    call(rt, n.el.copy, h, a);
                }
            }
        }
        rt.take_stop_propagation();
        let Some((li, chain)) = hit else {
            self.press = None;
            return;
        };
        let scene = &*layers[li].scene;
        // Focus moves to the innermost focusable element under the press.
        if let Some(fid) = chain
            .iter()
            .find_map(|id| scene.node(*id).and_then(focus_id_of))
        {
            set_focus(rt, Some(fid));
        }
        let (ran, stopped) = bubble(
            rt,
            scene,
            &chain,
            EventKind::MouseDown,
            Some(button_of(button)),
            None,
            |n| located(&base, n, x, y),
        );
        out.handled |= ran;
        // Active: innermost element with an .active() style or a click handler.
        let active = chain.iter().find_map(|id| {
            let n = scene.node(*id)?;
            (n.el.active.is_some() || n.el.handlers.has(EventKind::Click)).then(|| n.key.clone())
        });
        if button == 0 && active.is_some() && self.ui.active != active {
            self.ui.active = active;
            out.redraw = true;
        }
        let drag = button == 0 && !stopped && drag_regions.iter().any(|r| r.contains(x, y));
        self.press = Some(Press {
            layer: li,
            button,
            clicks: clicks.max(1),
            mods: *mods,
            chain: chain
                .iter()
                .filter_map(|id| scene.node(*id).map(|n| n.key.clone()))
                .collect(),
            drag,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn mouse_up(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        x: f32,
        y: f32,
        button: u8,
        mods: &Mods,
        out: &mut Outcome,
    ) {
        self.pointer = Some((x, y));
        let press = self.press.take().filter(|p| p.button == button);
        let clicks = press.as_ref().map_or(1, |p| p.clicks);
        let base = json!({
            "button": button_name(button), "click_count": clicks,
            "position": pos_json(x, y), "modifiers": modifiers_json(mods),
        });
        let hit = Self::hit(layers, x, y);
        out.hit_layer = hit.as_ref().map(|h| h.0);
        if let Some((li, chain)) = &hit {
            let (ran, _) = bubble(
                rt,
                layers[*li].scene,
                chain,
                EventKind::MouseUp,
                Some(button_of(button)),
                None,
                |n| located(&base, n, x, y),
            );
            out.handled |= ran;
        }
        out.handled |= broadcast(
            rt,
            layers,
            EventKind::WindowMouseUp,
            Some(button_of(button)),
            &base,
            x,
            y,
        );
        if button == 0 && self.ui.active.take().is_some() {
            out.redraw = true;
        }
        // Click: left up inside an element that got the down, inner first.
        let (Some(p), Some((li, chain))) = (press, hit) else {
            return;
        };
        if button != 0 || p.layer != li {
            return;
        }
        let scene = &*layers[li].scene;
        let up: Vec<NodeId> = chain
            .iter()
            .copied()
            .filter(|id| {
                scene
                    .node(*id)
                    .is_some_and(|n| p.chain.contains(&n.key) && !is_disabled(n))
            })
            .collect();
        let v = json!({
            "click_count": p.clicks, "modifiers": modifiers_json(&p.mods),
            "position": pos_json(x, y), "button": "left",
        });
        let (ran, _) = bubble(rt, scene, &up, EventKind::Click, None, None, |_| v.clone());
        out.handled |= ran;
    }

    #[allow(clippy::too_many_arguments)]
    fn scroll(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        x: f32,
        y: f32,
        (dx, dy): (f32, f32),
        lines: bool,
        phase: u8,
        out: &mut Outcome,
    ) {
        let Some((li, chain)) = Self::hit(layers, x, y) else {
            return;
        };
        out.hit_layer = Some(li);
        let (px, py) = if lines {
            (dx * LINE_PX, dy * LINE_PX)
        } else {
            (dx, dy)
        };
        let mut base = json!({
            "delta": pos_json(px, py),
            "touch_phase": match phase { 1 => "started", 3 => "ended", 4 => "cancelled", _ => "moved" },
            "position": pos_json(x, y), "modifiers": modifiers_json(&self.mods),
        });
        if lines {
            base["delta_lines"] = pos_json(dx, dy);
        }
        let scene = &mut *layers[li].scene;
        for id in chain {
            let (hs, copy, v) = {
                let Some(n) = scene.node(id) else { continue };
                (
                    handlers_of(n, EventKind::ScrollWheel, None, None),
                    n.el.copy,
                    located(&base, n, x, y),
                )
            };
            for h in &hs {
                out.handled = true;
                let a = to_js(rt, &v);
                if call(rt, copy, h, a) {
                    return;
                }
            }
            // GPUI delta: positive = content moves down (toward the top); scroll offsets grow toward the end.
            if scene.scroll_target(&[id], -px, -py).is_some()
                && scene.scroll_by(id, -px, -py, &mut self.ui)
            {
                out.handled = true;
                out.redraw = true;
                return;
            }
        }
    }

    // -------------------------------------------------------------------------------------------- keys

    fn modifiers(&mut self, rt: &mut Runtime, layers: &[Layer], mods: &Mods, out: &mut Outcome) {
        if *mods == self.mods {
            return;
        }
        self.mods = *mods;
        let v = json!({ "modifiers": modifiers_json(mods), "capslock": { "on": false } });
        if let Some((li, chain)) = focus_path(rt, layers) {
            let (ran, _) = bubble(
                rt,
                layers[li].scene,
                &chain,
                EventKind::ModifiersChanged,
                None,
                None,
                |_| v.clone(),
            );
            out.handled |= ran;
        }
        rt.take_stop_propagation();
    }

    #[allow(clippy::too_many_arguments)]
    fn key(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        key: &str,
        chars: Option<&str>,
        mods: &Mods,
        held: bool,
        out: &mut Outcome,
    ) {
        let key = key.to_lowercase();
        // Escape closes every open open-state root first.
        if key == "escape" {
            let open: Vec<_> = open_roots(layers).into_iter().filter(|r| r.2).collect();
            if !open.is_empty() {
                for (li, id, _) in open {
                    if let Some(n) = layers[li].scene.node(id) {
                        open_change(rt, n, false);
                    }
                }
                out.handled = true;
                out.redraw = true;
                return;
            }
        }
        let path = focus_path(rt, layers);
        let mut ev = json!({
            "key": key, "keystroke": keystroke(&key, mods), "modifiers": modifiers_json(mods), "is_held": held,
        });
        if let Some(c) = chars.filter(|c| !c.is_empty() && !c.chars().any(char::is_control)) {
            ev["key_char"] = json!(c);
        }
        if let Some((li, chain)) = &path {
            let scene = &*layers[*li].scene;
            let (ran, stopped) = bubble(rt, scene, chain, EventKind::KeyDown, None, None, |_| {
                ev.clone()
            });
            out.handled |= ran;
            if stopped {
                return;
            }
            // A focused Input edits.
            if let Some(n) = chain.first().and_then(|id| scene.node(*id)) {
                if n.el.kind == ElementKind::Input {
                    if let Some(obj) = n.el.input.clone() {
                        if edit_input(rt, &obj, n.el.copy, &key, chars, mods) {
                            out.handled = true;
                            out.redraw = true;
                            return;
                        }
                    }
                }
            }
        }
        // Key bindings → actions along the focus path.
        let names: HashSet<String> = path
            .as_ref()
            .map(|(li, chain)| {
                chain
                    .iter()
                    .filter_map(|id| layers[*li].scene.node(*id))
                    .filter_map(|n| n.el.attr("key_context").map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let bindings = crate::kit::key_bindings(rt.context());
        let action = bindings.iter().rev().find_map(|b| {
            let (bm, bk) = parse_chord(&b.keystroke)?;
            let ctx_ok = b
                .context
                .as_deref()
                .is_none_or(|c| context_matches(c, &names));
            (bm == *mods && bk == key && ctx_ok).then(|| b.action.clone())
        });
        if let Some(a) = action {
            out.handled |= self.action_on(rt, layers, path, &a);
        }
    }

    /// `window.dispatch_action(name)`: along the focus path, else to every drawn `on_action(name)` (topmost
    /// layer first) until one stops it. Returns whether a handler ran.
    pub fn dispatch_action(
        &mut self,
        rt: &mut Runtime,
        layers: &mut [Layer],
        action: &str,
    ) -> bool {
        rt.take_stop_propagation();
        let path = focus_path(rt, layers);
        let ran = self.action_on(rt, layers, path, action);
        let mut out = Outcome::default();
        self.sync_focus(rt, layers, &mut out);
        ran
    }

    fn action_on(
        &mut self,
        rt: &mut Runtime,
        layers: &[Layer],
        path: Option<(usize, Vec<NodeId>)>,
        action: &str,
    ) -> bool {
        let v = json!({ "action": action });
        if let Some((li, chain)) = path {
            return bubble(
                rt,
                layers[li].scene,
                &chain,
                EventKind::Action,
                None,
                Some(action),
                |_| v.clone(),
            )
            .0;
        }
        let mut ran = false;
        for l in layers.iter().rev() {
            let ids = l.scene.drawn();
            let (r, stopped) = bubble(
                rt,
                l.scene,
                &ids,
                EventKind::Action,
                None,
                Some(action),
                |_| v.clone(),
            );
            ran |= r;
            if stopped {
                break;
            }
        }
        rt.take_stop_propagation();
        ran
    }

    // -------------------------------------------------------------------------------------------- focus / size

    /// Fires `InputState` `blur`/`focus` when the focused handle changed since last seen (by a press, a key
    /// handler or any JS), and mirrors it into [`UiState::focused`].
    pub fn sync_focus(&mut self, rt: &mut Runtime, layers: &[Layer], out: &mut Outcome) {
        // Handlers may move focus again; settle in a few rounds.
        for _ in 0..4 {
            let now = rt.focused_handle();
            if now == self.focus_seen {
                break;
            }
            let was = std::mem::replace(&mut self.focus_seen, now);
            out.redraw = true;
            for (fid, ev) in [(was, "blur"), (now, "focus")] {
                let Some(fid) = fid else { continue };
                if let Some((copy, obj)) = find_input(layers, fid) {
                    out.handled |= fire_input(rt, &obj, copy, ev, json!({}));
                }
            }
        }
        if self.ui.focused != self.focus_seen {
            self.ui.focused = self.focus_seen;
            out.redraw = true;
        }
    }

    /// Call after every `Scene::frame`: fires `on_size_change({width, height})` for elements laid out for the
    /// first time or resized. Returns whether a handler ran (they usually `cx.notify()`).
    pub fn after_frame(&mut self, rt: &mut Runtime, scenes: &[&Scene]) -> bool {
        let mut seen = HashSet::new();
        let mut ran = false;
        for s in scenes {
            for id in s.drawn() {
                let Some(n) = s.node(id) else { continue };
                let hs = handlers_of(n, EventKind::SizeChange, None, None);
                if hs.is_empty() {
                    continue;
                }
                seen.insert(n.key.clone());
                let size = (n.rect.w, n.rect.h);
                if self.sizes.get(&n.key) == Some(&size) {
                    continue;
                }
                self.sizes.insert(n.key.clone(), size);
                let v = json!({ "width": size.0, "height": size.1 });
                for h in &hs {
                    ran = true;
                    let a = to_js(rt, &v);
                    call(rt, n.el.copy, h, a);
                }
            }
        }
        self.sizes.retain(|k, _| seen.contains(k));
        rt.take_stop_propagation();
        ran
    }

    /// The pointer position last seen.
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer
    }
}

fn set_focus(rt: &mut Runtime, fid: Option<u64>) {
    let h = crate::js::host::host(rt.context());
    h.borrow_mut().focused = fid;
}

fn find_key(layers: &[Layer], key: &str) -> Option<(usize, NodeId)> {
    layers
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, l)| l.scene.find(key).map(|id| (i, id)))
}

/// The drawn node that holds the focused handle (topmost layer first), with its ancestors.
fn focus_path(rt: &Runtime, layers: &[Layer]) -> Option<(usize, Vec<NodeId>)> {
    let fid = rt.focused_handle()?;
    for (i, l) in layers.iter().enumerate().rev() {
        for id in l.scene.drawn() {
            if l.scene.node(id).and_then(focus_id_of) == Some(fid) {
                return Some((i, chain_of(l.scene, id)));
            }
        }
    }
    None
}

fn find_input(layers: &[Layer], fid: u64) -> Option<(u64, JsObject)> {
    for l in layers.iter().rev() {
        for id in l.scene.drawn() {
            let Some(n) = l.scene.node(id) else { continue };
            if input_focus_id(n) == Some(fid) {
                return Some((n.el.copy, n.el.input.clone()?));
            }
        }
    }
    None
}

/// Calls the state's `on(event)` handlers with `payload`. Returns whether any ran.
fn fire_input(rt: &mut Runtime, obj: &JsObject, copy: u64, event: &str, payload: Value) -> bool {
    let hs: Vec<_> = match obj.downcast_ref::<InputStateData>() {
        Some(d) => d.handlers(event).map(|h| h.f.clone()).collect(),
        None => return false,
    };
    for f in &hs {
        let a = to_js(rt, &payload);
        let _ = rt.call(copy, &JsValue::from(f.clone()), &JsValue::undefined(), &[a]);
    }
    rt.take_stop_propagation();
    !hs.is_empty()
}

// ------------------------------------------------------------------------------------------------ input editing

fn u16_at(chars: &[char], ci: usize) -> usize {
    chars[..ci.min(chars.len())]
        .iter()
        .map(|c| c.len_utf16())
        .sum()
}

fn char_at(chars: &[char], u: usize) -> usize {
    let mut acc = 0;
    for (i, c) in chars.iter().enumerate() {
        if acc >= u {
            return i;
        }
        acc += c.len_utf16();
    }
    chars.len()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && !is_word(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word(chars[i - 1]) {
        i -= 1;
    }
    i
}

fn word_right(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && !is_word(chars[i]) {
        i += 1;
    }
    while i < chars.len() && is_word(chars[i]) {
        i += 1;
    }
    i
}

enum Edit {
    None,
    Moved,
    Changed,
    Submit(Value),
    PasteOther,
}

/// Applies one key to a focused `Input`'s state (see module docs). Returns whether the key was consumed.
pub fn edit_input(
    rt: &mut Runtime,
    obj: &JsObject,
    copy: u64,
    key: &str,
    chars: Option<&str>,
    m: &Mods,
) -> bool {
    let mut clip = None;
    let edit = {
        let Some(mut d) = obj.downcast_mut::<InputStateData>() else {
            return false;
        };
        if d.released {
            return false;
        }
        apply_key(&mut d, key, chars, m, &mut clip)
    };
    if let (Some(text), Some(k)) = (clip, kit_state(rt.context())) {
        k.borrow_mut().clipboard.push(text);
    }
    match edit {
        Edit::None => false,
        Edit::Moved => true,
        Edit::Changed => {
            fire_input(rt, obj, copy, "change", json!({}));
            true
        }
        Edit::Submit(v) => {
            fire_input(rt, obj, copy, "submit", v);
            true
        }
        Edit::PasteOther => {
            fire_input(rt, obj, copy, "paste_other", json!({}));
            true
        }
    }
}

/// Selection is kept as (anchor, caret) in UTF-16 units (`selection.1` is the caret, as h07 draws it).
fn apply_key(
    d: &mut InputStateData,
    key: &str,
    typed: Option<&str>,
    m: &Mods,
    clip: &mut Option<String>,
) -> Edit {
    let chars: Vec<char> = d.value.chars().collect();
    let len = chars.len();
    let mut anchor = char_at(&chars, d.selection.0);
    let mut caret = char_at(&chars, d.selection.1);
    let (lo, hi) = (anchor.min(caret), anchor.max(caret));
    let set = |d: &mut InputStateData, chars: &[char], a: usize, c: usize| {
        d.selection = (u16_at(chars, a), u16_at(chars, c));
    };
    let splice = |d: &mut InputStateData, a: usize, b: usize, text: &str| {
        let (v, caret) = splice_utf16(&d.value, u16_at(&chars, a), u16_at(&chars, b), text);
        d.value = v;
        d.selection = (caret, caret);
        Edit::Changed
    };
    match key {
        "left" | "right" | "home" | "end" => {
            let fwd = key == "right" || key == "end";
            let edge = m.cmd || key == "home" || key == "end";
            caret = if !m.shift && lo != hi && !edge && !m.alt {
                if fwd {
                    hi
                } else {
                    lo
                }
            } else if edge {
                if fwd {
                    len
                } else {
                    0
                }
            } else if m.alt {
                if fwd {
                    word_right(&chars, caret)
                } else {
                    word_left(&chars, caret)
                }
            } else if fwd {
                (caret + 1).min(len)
            } else {
                caret.saturating_sub(1)
            };
            if !m.shift {
                anchor = caret;
            }
            set(d, &chars, anchor, caret);
            Edit::Moved
        }
        "backspace" | "delete" => {
            if lo != hi {
                return splice(d, lo, hi, "");
            }
            let fwd = key == "delete";
            let (a, b) = match (fwd, m.cmd, m.alt) {
                (false, true, _) => (0, caret),
                (false, _, true) => (word_left(&chars, caret), caret),
                (false, _, _) => (caret.saturating_sub(1), caret),
                (true, true, _) => (caret, len),
                (true, _, true) => (caret, word_right(&chars, caret)),
                (true, _, _) => (caret, (caret + 1).min(len)),
            };
            if a == b {
                return Edit::Moved;
            }
            splice(d, a, b, "")
        }
        "a" if m.cmd => {
            set(d, &chars, 0, len);
            Edit::Moved
        }
        "c" | "x" if m.cmd => {
            if lo != hi && !d.masked {
                let text: String = chars[lo..hi].iter().collect();
                *clip = Some(text);
            }
            if key == "x" && lo != hi {
                return splice(d, lo, hi, "");
            }
            Edit::Moved
        }
        "paste" => match typed {
            Some(t) if !t.is_empty() => {
                let t = if d.editor {
                    t.to_string()
                } else {
                    t.replace(['\r', '\n'], " ")
                };
                splice(d, lo, hi, &t)
            }
            _ => Edit::PasteOther,
        },
        "enter" => {
            if d.editor && !m.cmd && !m.ctrl {
                return splice(d, lo, hi, "\n");
            }
            Edit::Submit(json!({ "secondary": m.cmd || m.ctrl, "shift": m.shift }))
        }
        _ => {
            if m.cmd || m.ctrl {
                return Edit::None;
            }
            match typed {
                Some(t) if !t.is_empty() && !t.chars().any(char::is_control) => {
                    splice(d, lo, hi, t)
                }
                _ => Edit::None,
            }
        }
    }
}
