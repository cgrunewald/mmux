//! The retained element tree JS builds each render (CONTRACTS "Element model").
//!
//! A JS element object (from `div()`, `h_flex()`, `svg()`, …) is a Boa object whose native data is an
//! [`ElemData`] holding `Option<Element>`. Builder methods mutate that `Element`; `.child(el)` *moves* the
//! child's `Element` out (the JS object is then consumed: using it again throws, GK:557/635). The render
//! result is turned into an owned tree with [`take_root`].
//!
//! Event handlers are Boa [`JsFunction`]s stored in [`Handlers`]. An owned `Element` (outside the GC heap)
//! keeps its functions alive as roots; inside `ElemData` they are traced. Call one with
//! `Runtime::call(el.copy, &JsValue::from(h.f.clone()), &JsValue::undefined(), &[event])` — the runtime
//! appends the fresh sync `cx` as the last argument, matching `(event, cx) => …`.

use std::collections::BTreeMap;

use boa_engine::object::builtins::{JsArray, JsFunction};
use boa_engine::{
    js_error, js_string, Context, Finalize, JsData, JsObject, JsResult, JsValue, Trace,
};

use crate::js::CopyId;
use crate::kit::parse::{Easing, Length, MouseButton};
use crate::kit::style::{
    Align, Display, FlexDirection, Justify, Position, Refinement, Sides, Style, StyleOp,
};

/// What an element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementKind {
    /// `div()`, `h_flex()`, `v_flex()`, components, scrollbars, virtual lists.
    Div,
    /// A string child: `text` holds it; style is inherited from the parent.
    Text,
    /// `image(path)`: full color; `src` is home-relative (or absolute).
    Image,
    /// `svg(path)`: a tint mask following the text color; `src` is home-relative.
    Svg,
    /// `Input.new(state)` / `Editor.new(state)`: `input` holds the state object ([`InputStateData`]).
    Input,
}

/// Events an element can listen for (GK:736-848).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    Click,
    MouseDown,
    MouseUp,
    MouseMove,
    WindowMouseMove,
    WindowMouseUp,
    MouseDownOut,
    Hover,
    ScrollWheel,
    KeyDown,
    KeyUp,
    ModifiersChanged,
    SizeChange,
    Drop,
    Action,
    /// `on_open_change((open, cx) => …)` on a `Popover`, `Select` or `Combobox` (GK:909).
    OpenChange,
    /// `on_item_click((key, cx) => …)` on a virtual list: a row was clicked; `key` = `get_key(index)`.
    ItemClick,
    /// `on_item_secondary_click((key, event, cx) => …)` on a virtual list: right-button press over a row.
    ItemSecondaryClick,
}

impl EventKind {
    /// The builder name that registers it (`on_click`, …).
    pub fn method(self) -> &'static str {
        match self {
            EventKind::Click => "on_click",
            EventKind::MouseDown => "on_mouse_down",
            EventKind::MouseUp => "on_mouse_up",
            EventKind::MouseMove => "on_mouse_move",
            EventKind::WindowMouseMove => "on_window_mouse_move",
            EventKind::WindowMouseUp => "on_window_mouse_up",
            EventKind::MouseDownOut => "on_mouse_down_out",
            EventKind::Hover => "on_hover",
            EventKind::ScrollWheel => "on_scroll_wheel",
            EventKind::KeyDown => "on_key_down",
            EventKind::KeyUp => "on_key_up",
            EventKind::ModifiersChanged => "on_modifiers_changed",
            EventKind::SizeChange => "on_size_change",
            EventKind::Drop => "on_drop",
            EventKind::Action => "on_action",
            EventKind::OpenChange => "on_open_change",
            EventKind::ItemClick => "on_item_click",
            EventKind::ItemSecondaryClick => "on_item_secondary_click",
        }
    }
}

/// One registered handler. `f` is called as `f(event, cx)`.
#[derive(Debug, Clone, Trace, Finalize)]
pub struct Handler {
    #[unsafe_ignore_trace]
    pub event: EventKind,
    /// For `on_mouse_down/up`, `on_window_mouse_up`.
    #[unsafe_ignore_trace]
    pub button: Option<MouseButton>,
    /// For `on_action`.
    #[unsafe_ignore_trace]
    pub action: Option<String>,
    pub f: JsFunction,
}

/// Handlers in registration order (several per event are allowed and all run, in order).
#[derive(Debug, Clone, Default, Trace, Finalize)]
pub struct Handlers {
    pub list: Vec<Handler>,
}

impl Handlers {
    pub fn get(&self, event: EventKind) -> impl Iterator<Item = &Handler> {
        self.list.iter().filter(move |h| h.event == event)
    }
    pub fn has(&self, event: EventKind) -> bool {
        self.get(event).next().is_some()
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Animatable properties (gpui-shell `MotionProperty`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionProp {
    Opacity,
    Width,
    Height,
    Left,
    Top,
}

impl MotionProp {
    pub fn parse(s: &str) -> Option<MotionProp> {
        Some(match s {
            "opacity" => MotionProp::Opacity,
            "width" => MotionProp::Width,
            "height" => MotionProp::Height,
            "left" => MotionProp::Left,
            "top" => MotionProp::Top,
            _ => return None,
        })
    }
}

/// A native motion recorded on an element; h07 animates it on the host clock without calling render.
#[derive(Debug, Clone, PartialEq)]
pub enum Motion {
    /// Animates later changes of `prop` to its new target.
    Transition {
        prop: MotionProp,
        duration_ms: f32,
        delay_ms: f32,
        easing: Easing,
    },
    Spring {
        prop: MotionProp,
        response_ms: f32,
        damping: f32,
        epsilon: f32,
    },
    /// Swings `from` → `to` → `from` every `period_ms` (≥ 100, default 1000), forever, while drawn.
    Loop {
        prop: MotionProp,
        from: f32,
        to: f32,
        period_ms: f32,
        easing: Easing,
    },
    /// Cycles the element's text through `list`, `ms` (≥ 16) per frame.
    Frames { list: Vec<String>, ms: f32 },
    /// Rotates an svg once per `ms` (≥ 100).
    Spin { ms: f32 },
}

/// `v_virtual_list` / `h_virtual_list`: items are produced lazily by h07 for the visible range, by calling
/// `render` through `Runtime::call(copy, render, undefined, [range])` and [`take_children`] on the result.
#[derive(Debug, Clone, Trace, Finalize)]
pub struct VirtualList {
    #[unsafe_ignore_trace]
    pub horizontal: bool,
    #[unsafe_ignore_trace]
    pub count: usize,
    /// One size for every item, or one per item.
    #[unsafe_ignore_trace]
    pub sizes: Vec<f32>,
    pub get_key: Option<JsFunction>,
    pub render: JsFunction,
}

/// One node of the retained tree.
#[derive(Debug, Clone, Trace, Finalize)]
pub struct Element {
    #[unsafe_ignore_trace]
    pub kind: ElementKind,
    /// View copy whose render built it (`0` = none): handlers run as host calls for this copy.
    #[unsafe_ignore_trace]
    pub copy: CopyId,
    /// Scoped id `"<copy>/<id>"` (hover/active/focus state and hit-testing key on it).
    #[unsafe_ignore_trace]
    pub id: Option<String>,
    #[unsafe_ignore_trace]
    pub style: Style,
    #[unsafe_ignore_trace]
    pub hover: Option<Box<Refinement>>,
    #[unsafe_ignore_trace]
    pub active: Option<Box<Refinement>>,
    /// `.focus(s => …)`: applied while the element's tracked focus handle is focused.
    #[unsafe_ignore_trace]
    pub focus_style: Option<Box<Refinement>>,
    pub children: Vec<Element>,
    /// `Text` elements: the string.
    #[unsafe_ignore_trace]
    pub text: Option<String>,
    /// `Image` / `Svg`: the path as written.
    #[unsafe_ignore_trace]
    pub src: Option<String>,
    pub handlers: Handlers,
    #[unsafe_ignore_trace]
    pub motion: Vec<Motion>,
    #[unsafe_ignore_trace]
    pub tooltip: Option<String>,
    /// `track_focus(handle)`: the focus handle id (`host.focused` compares to it).
    #[unsafe_ignore_trace]
    pub focus_handle: Option<u64>,
    /// `track_scroll(handle)`: the `ScrollHandle` object (h07/h08 update its offset).
    pub scroll_handle: Option<JsObject>,
    /// `Input` elements: the `InputState`/`EditorState` object.
    pub input: Option<JsObject>,
    pub virtual_list: Option<Box<VirtualList>>,
    /// Non-style facts: `key_context`, `accessibility_label`, `role`, `aria_selected`, `disabled`, `selected`,
    /// `scrollbar` (`x|y|both`), `viewport_from_layout`, `selectable`, `editor`, `markup`, … (values stringified).
    #[unsafe_ignore_trace]
    pub attrs: BTreeMap<String, String>,
}

impl Element {
    pub fn new(kind: ElementKind, copy: CopyId) -> Self {
        Element {
            kind,
            copy,
            id: None,
            style: Style::default(),
            hover: None,
            active: None,
            focus_style: None,
            children: Vec::new(),
            text: None,
            src: None,
            handlers: Handlers::default(),
            motion: Vec::new(),
            tooltip: None,
            focus_handle: None,
            scroll_handle: None,
            input: None,
            virtual_list: None,
            attrs: BTreeMap::new(),
        }
    }

    pub fn text(s: impl Into<String>, copy: CopyId) -> Self {
        let mut e = Element::new(ElementKind::Text, copy);
        e.text = Some(s.into());
        e
    }

    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.get(k).map(String::as_str)
    }

    /// Base style with hover/active/focus refinements applied for the given state.
    pub fn effective_style(&self, hovered: bool, active: bool, focused: bool) -> Style {
        let mut s = self.style.clone();
        if hovered {
            if let Some(r) = &self.hover {
                r.apply_to(&mut s);
            }
        }
        if active {
            if let Some(r) = &self.active {
                r.apply_to(&mut s);
            }
        }
        if focused {
            if let Some(r) = &self.focus_style {
                r.apply_to(&mut s);
            }
        }
        s
    }

    /// Depth-first visit (self first).
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Element)) {
        f(self);
        for c in &self.children {
            c.walk(f);
        }
    }

    /// Number of nodes in the subtree.
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(Element::count).sum::<usize>()
    }
}

/// Native data of a JS element object.
#[derive(Trace, Finalize, JsData)]
pub struct ElemData {
    /// `None` once consumed (used as a child / returned from render and taken).
    pub el: Option<Element>,
    /// `Some` for the temporary element handed to `hover(s => …)` etc.: style ops are recorded here too.
    #[unsafe_ignore_trace]
    pub record: Option<Vec<StyleOp>>,
}

impl ElemData {
    pub fn new(el: Element) -> Self {
        ElemData {
            el: Some(el),
            record: None,
        }
    }
}

/// Handler on an `InputState` / `EditorState` (`on("change" | "submit" | "focus" | "blur" | "paste_other")`).
#[derive(Debug, Clone, Trace, Finalize)]
pub struct InputHandler {
    #[unsafe_ignore_trace]
    pub event: String,
    pub f: JsFunction,
}

/// Native data of an `InputState` / `EditorState` object. h08 edits `value`/`selection` on key input and
/// calls the matching `handlers` (`(event, cx)`); h07 draws `value` (or `placeholder` when empty).
#[derive(Debug, Clone, Trace, Finalize, JsData)]
pub struct InputStateData {
    #[unsafe_ignore_trace]
    pub value: String,
    #[unsafe_ignore_trace]
    pub placeholder: String,
    /// Selection in UTF-16 code units (`{start, end}`, JS string indices).
    #[unsafe_ignore_trace]
    pub selection: (usize, usize),
    /// Focus handle id (`host.focused == Some(focus_id)` ⇔ focused).
    #[unsafe_ignore_trace]
    pub focus_id: u64,
    #[unsafe_ignore_trace]
    pub editor: bool,
    #[unsafe_ignore_trace]
    pub released: bool,
    #[unsafe_ignore_trace]
    pub masked: bool,
    /// Extra options (`EditorState.new({...})`, `set_step`, `set_min`, …) as JSON.
    #[unsafe_ignore_trace]
    pub options: serde_json::Map<String, serde_json::Value>,
    pub handlers: Vec<InputHandler>,
}

impl InputStateData {
    pub fn handlers(&self, event: &str) -> impl Iterator<Item = &InputHandler> {
        let event = event.to_string();
        self.handlers.iter().filter(move |h| h.event == event)
    }
}

fn consumed() -> boa_engine::JsError {
    js_error!(TypeError: "element was already used: an element is consumed when it is added as a child or returned from render (build a new one each render)")
}

/// Takes the `Element` out of a JS element object (consuming it). `Ok(None)` if `obj` is not an element.
pub fn take_from_object(obj: &JsObject) -> JsResult<Option<Element>> {
    let Some(mut d) = obj.downcast_mut::<ElemData>() else {
        return Ok(None);
    };
    match d.el.take() {
        Some(mut e) => {
            finish_slots(&mut e);
            Ok(Some(e))
        }
        None => Err(consumed()),
    }
}

// ------------------------------------------------------------------------------------------------ anchored surfaces

/// Attr marking the wrapper that holds a surface's `content(...)` slot (GK:624).
pub const SLOT_ATTR: &str = "slot";
/// Attr on a `HoverCard`'s content wrapper: the key whose hover shows it (the card's own).
pub const HOVER_KEY_ATTR: &str = "hover_key";

/// The anchored surfaces whose `content(...)` is a slot drawn beside the trigger, not a child (GK:624-650).
pub fn is_surface(el: &Element) -> bool {
    matches!(
        el.attr("component"),
        Some("Popup" | "Popover" | "HoverCard")
    )
}

/// The `Anchor` values (GK:265), mirroring `gpui::Anchor`.
pub const ANCHORS: &[&str] = &[
    "top_left",
    "top_right",
    "bottom_left",
    "bottom_right",
    "top_center",
    "bottom_center",
    "left_center",
    "right_center",
];

/// Whether a `Popover` is showing: `open(...)` when the script controls it, else `default_open(...)` (GK:1155).
pub fn popover_open(el: &Element) -> bool {
    match el.attr("open") {
        Some(v) => v == "true",
        None => el.attr("default_open") == Some("true"),
    }
}

/// Places a surface's content slot when the surface is consumed (its builder calls are all in by then):
/// the content wrapper is pinned by the surface's `anchor` corner to the trigger (`Popover`/`Popup` default
/// `top_left`, `HoverCard` `top_center`, GK:1177) and taken out of the flow. A closed `Popover` drops it (content
/// is only materialized while open); a `HoverCard` shows it only while the card is hovered. mmux draws the
/// surface in its parent's paint order (no separate layer) and does not clamp it into the window.
fn finish_slots(el: &mut Element) {
    if !is_surface(el) {
        return;
    }
    let Some(i) = el
        .children
        .iter()
        .position(|c| c.attr(SLOT_ATTR) == Some("content"))
    else {
        return;
    };
    let component = el.attr("component").unwrap_or_default().to_string();
    if component == "Popover" && !popover_open(el) {
        el.children.remove(i);
        return;
    }
    let default = if component == "HoverCard" {
        "top_center"
    } else {
        "top_left"
    };
    let anchor = el.attr("anchor").unwrap_or(default).to_string();
    let hover_key = el.id.clone();
    // The surface is the positioning parent of its content.
    if el.style.position != Position::Absolute {
        el.style.apply(&StyleOp::Position(Position::Relative));
    }
    let w = &mut el.children[i];
    let full = Length::Percent(100.0);
    let mut ops = vec![
        StyleOp::Position(Position::Absolute),
        StyleOp::Display(Display::Flex),
    ];
    let (v, h) = anchor.split_once('_').unwrap_or(("top", "left"));
    match v {
        "top" | "bottom" => {
            ops.push(StyleOp::Inset(
                if v == "top" { Sides::T } else { Sides::B },
                full,
            ));
            ops.push(StyleOp::FlexDirection(FlexDirection::Row));
            ops.push(StyleOp::AlignItems(if v == "top" {
                Align::Start
            } else {
                Align::End
            }));
            match h {
                "right" => ops.push(StyleOp::Inset(Sides::R, Length::ZERO)),
                "center" => {
                    ops.push(StyleOp::Inset(Sides::X, Length::ZERO));
                    ops.push(StyleOp::Justify(Justify::Center));
                }
                _ => ops.push(StyleOp::Inset(Sides::L, Length::ZERO)),
            }
        }
        // left_center: the content's left edge on the trigger's right edge; right_center: the mirror.
        side => {
            ops.push(StyleOp::Inset(
                if side == "left" { Sides::L } else { Sides::R },
                full,
            ));
            ops.push(StyleOp::Inset(Sides::Y, Length::ZERO));
            ops.push(StyleOp::FlexDirection(FlexDirection::Column));
            ops.push(StyleOp::Justify(Justify::Center));
            ops.push(StyleOp::AlignItems(if side == "left" {
                Align::Start
            } else {
                Align::End
            }));
        }
    }
    if component == "HoverCard" {
        ops.push(StyleOp::Display(Display::None));
        w.hover
            .get_or_insert_with(|| Box::new(Refinement::default()))
            .ops
            .push(StyleOp::Display(Display::Flex));
        if let Some(k) = hover_key {
            w.attrs.insert(HOVER_KEY_ATTR.into(), k);
        }
    }
    for op in &ops {
        w.style.apply(op);
    }
}

/// Converts one child value into elements, appending to `out`:
/// element → moved in; string / number → `Text`; array or other iterable → each item; `null`, `undefined`,
/// booleans → nothing (`cond && el` idiom).
pub fn take_children(
    v: &JsValue,
    copy: CopyId,
    out: &mut Vec<Element>,
    ctx: &mut Context,
) -> JsResult<()> {
    if v.is_undefined() || v.is_null() || v.as_boolean().is_some() {
        return Ok(());
    }
    if let Some(s) = v.as_string() {
        out.push(Element::text(s.to_std_string_escaped(), copy));
        return Ok(());
    }
    if v.is_number() || v.is_bigint() {
        let s = v.to_string(ctx)?.to_std_string_escaped();
        out.push(Element::text(s, copy));
        return Ok(());
    }
    let Some(obj) = v.as_object() else {
        return Ok(());
    };
    if let Some(e) = take_from_object(&obj)? {
        out.push(e);
        return Ok(());
    }
    if obj.downcast_ref::<InputStateData>().is_some() {
        return Err(js_error!(TypeError: "an InputState is not an element: use Input.new(state)"));
    }
    // An entity from `cx.new(...)` (GK:375, 616): its view renders here, as part of this render.
    let render = obj.get(js_string!("__mmux_render"), ctx)?;
    if let Some(f) = render.as_callable() {
        let v = f.call(&JsValue::from(obj.clone()), &[], ctx)?;
        return take_children(&v, copy, out, ctx);
    }
    let arr = if obj.is_array() {
        JsArray::from_object(obj.clone())?
    } else {
        // Any other iterable (Map values, Set, generator…): Array.from(v).
        let array_ctor = ctx.intrinsics().constructors().array().constructor();
        let from = array_ctor.get(js_string!("from"), ctx)?;
        let Some(from) = from.as_callable() else {
            return Ok(());
        };
        let r = from.call(&array_ctor.into(), std::slice::from_ref(v), ctx)?;
        match r.as_object() {
            Some(o) if o.is_array() => JsArray::from_object(o.clone())?,
            _ => return Ok(()),
        }
    };
    let len = arr.length(ctx)?;
    for i in 0..len {
        let item = arr.get(i, ctx)?;
        take_children(&item, copy, out, ctx)?;
    }
    Ok(())
}

/// Turns a render result into the root element: an element (consumed), or a string (a `Text` root).
/// Anything else is an error naming what came back.
pub fn take_root(v: &JsValue, copy: CopyId, ctx: &mut Context) -> JsResult<Element> {
    if let Some(s) = v.as_string() {
        return Ok(Element::text(s.to_std_string_escaped(), copy));
    }
    if v.is_number() {
        return Ok(Element::text(
            v.to_string(ctx)?.to_std_string_escaped(),
            copy,
        ));
    }
    if let Some(obj) = v.as_object() {
        if let Some(e) = take_from_object(&obj)? {
            return Ok(e);
        }
        // A render may return an entity (GK:368).
        let render = obj.get(js_string!("__mmux_render"), ctx)?;
        if let Some(f) = render.as_callable() {
            let r = f.call(&JsValue::from(obj.clone()), &[], ctx)?;
            return take_root(&r, copy, ctx);
        }
    }
    let what = crate::kit::parse::describe(v, ctx)?;
    Err(js_error!(TypeError: "render() must return an element or a string, got {}", what))
}
