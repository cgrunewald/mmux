//! The `gpui-kit` / `gpui-base` native modules: element factories, every builder method in INVENTORY §4 with
//! a P0/P1 count (plus their FRAME/EX siblings), InputState/EditorState, and the Context additions.
//!
//! Method lookup: the element prototype holds one native function per name in [`METHODS`]. A name it lacks
//! falls through to a Proxy fallback (installed by `glue.js`) that returns a no-op returning `this` and files
//! one `Diag` warning per name, so a mod calling a P2 method never crashes.
//!
//! Style methods lower to [`StyleOp`]s: [`zero_arg_ops`] (the no-argument table, the names used by the corpus
//! in `harness/ref/methods.tsv`) and [`arg_style`] (methods taking a length, color or number).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use boa_engine::object::builtins::{JsArray, JsFunction};
use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{
    js_error, js_string, Context, Finalize, JsError, JsObject, JsResult, JsString, JsValue,
    NativeFunction, Source, Trace,
};

use crate::js::runtime::{check_cx, current_copy, current_mod, Runtime};
use crate::js::{host, CopyId};
use crate::kit::element::{
    is_surface, take_children, ElemData, Element, ElementKind, EventKind, Handler, InputHandler,
    InputStateData, Motion, MotionProp, VirtualList, ANCHORS, SLOT_ATTR,
};
use crate::kit::parse::{self, Easing, LenKind, Length, MouseButton, ParseError};
use crate::kit::style::{
    Align, Axes, CornerSet, Display, FlexDirection, Justify, LineHeight, Overflow, Position,
    Refinement, ScrollbarMode, Sides, StyleOp, RADIUS_FULL,
};
use crate::{CursorKind, Diag, Paint, Rgba, Shadow, TextAlign};

const GLUE: &str = include_str!("glue.js");

// ------------------------------------------------------------------------------------------------ kit state

/// `cx.bind_keys([...])` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBinding {
    pub keystroke: String,
    pub action: String,
    pub context: Option<String>,
    pub copy: CopyId,
}

/// Per-realm kit state (host data of the Boa context). Holds no JS values.
#[derive(Debug, Default)]
pub struct KitState {
    /// Unknown element methods seen (one Diag each).
    pub unknown: BTreeSet<String>,
    warned: BTreeSet<String>,
    /// `cx.write_to_clipboard(text)` requests, oldest first (the app drains them).
    pub clipboard: Vec<String>,
    /// `cx.bind_keys(...)` registrations.
    pub key_bindings: Vec<KeyBinding>,
}

pub type KitRef = Rc<RefCell<KitState>>;

pub fn kit_state(ctx: &Context) -> Option<KitRef> {
    ctx.get_data::<KitRef>().cloned()
}

/// Unknown element method names seen so far (sorted).
pub fn unknown_methods(ctx: &Context) -> Vec<String> {
    kit_state(ctx)
        .map(|k| k.borrow().unknown.iter().cloned().collect())
        .unwrap_or_default()
}

/// Drains `cx.write_to_clipboard` requests.
pub fn take_clipboard(ctx: &Context) -> Vec<String> {
    kit_state(ctx)
        .map(|k| std::mem::take(&mut k.borrow_mut().clipboard))
        .unwrap_or_default()
}

pub fn key_bindings(ctx: &Context) -> Vec<KeyBinding> {
    kit_state(ctx)
        .map(|k| k.borrow().key_bindings.clone())
        .unwrap_or_default()
}

fn mod_file(ctx: &Context) -> String {
    current_mod(ctx)
        .map(|m| format!("mods/{m}"))
        .unwrap_or_else(|| "gpui-kit".to_string())
}

fn warn_once(ctx: &Context, key: String, msg: String) {
    let Some(k) = kit_state(ctx) else { return };
    if k.borrow_mut().warned.insert(key) {
        host::push_diag(ctx, Diag::warn(mod_file(ctx), msg));
    }
}

fn copy_of(ctx: &Context) -> CopyId {
    current_copy(ctx).unwrap_or(0)
}

// ------------------------------------------------------------------------------------------------ registration

/// Registers `gpui-kit` and `gpui-base`, adds `write_to_clipboard` / `bind_keys` to the Context prototype and
/// `paint_path` & co. to the global `window`. Call once per [`Runtime`], before loading mods.
pub fn register(rt: &mut Runtime) -> Result<(), Diag> {
    let view = rt.view_class();
    let cx_proto = rt.cx_prototype();
    let ctx = rt.context();
    ctx.insert_data::<KitRef>(Rc::new(RefCell::new(KitState::default())));

    let elem_proto = element_prototype(ctx);
    let input_proto = input_prototype(ctx);
    // shared by every mod realm: hardened at the host lockdown (js/realms.rs)
    crate::js::realms::add_root(elem_proto.clone(), ctx)
        .and_then(|()| crate::js::realms::add_root(input_proto.clone(), ctx))
        .map_err(|e| Diag::error("mmux:kit/glue.js", e.to_string()))?;
    let protos = Protos {
        elem: elem_proto.clone(),
        input: input_proto,
    };
    let natives = natives_object(ctx, &protos, &cx_proto);

    let exports = (|| -> JsResult<JsObject> {
        let f = ctx.eval(
            Source::from_bytes(GLUE.as_bytes()).with_path(std::path::Path::new("mmux:kit/glue.js")),
        )?;
        let f = f
            .as_callable()
            .ok_or_else(|| js_error!(TypeError: "kit glue is not a function"))?;
        let r = f.call(&JsValue::undefined(), &[natives.into()], ctx)?;
        r.as_object()
            .ok_or_else(|| js_error!(TypeError: "kit glue returned no exports"))
    })()
    .map_err(|e| Diag::error("mmux:kit/glue.js", e.to_string()))?;

    let get_obj = |name: &str, ctx: &mut Context| -> Result<JsObject, Diag> {
        exports
            .get(JsString::from(name), ctx)
            .ok()
            .and_then(|v| v.as_object())
            .ok_or_else(|| Diag::error("mmux:kit/glue.js", format!("no {name} exports")))
    };
    let kit = get_obj("kit", ctx)?;
    let base = get_obj("base", ctx)?;

    rt.register_native_module("gpui-kit", move |ctx| {
        let mut out = vec![("View".to_string(), JsValue::from(view.clone()))];
        out.extend(own_props(&kit, ctx)?);
        Ok(out)
    });
    rt.register_native_module("gpui-base", move |ctx| own_props(&base, ctx));
    Ok(())
}

fn own_props(o: &JsObject, ctx: &mut Context) -> JsResult<Vec<(String, JsValue)>> {
    let keys = o.own_property_keys(ctx)?;
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let name = k.to_string();
        let v = o.get(k, ctx)?;
        out.push((name, v));
    }
    Ok(out)
}

#[derive(Clone, Trace, Finalize)]
struct Protos {
    elem: JsObject,
    input: JsObject,
}

fn element_prototype(ctx: &mut Context) -> JsObject {
    let mut init = ObjectInitializer::new(ctx);
    for &name in METHODS {
        let f =
            NativeFunction::from_copy_closure(move |this, args, ctx| method(name, this, args, ctx));
        init.function(f, JsString::from(name), 0);
    }
    init.build()
}

fn input_prototype(ctx: &mut Context) -> JsObject {
    let mut init = ObjectInitializer::new(ctx);
    for &name in INPUT_METHODS {
        let f = NativeFunction::from_copy_closure(move |this, args, ctx| {
            input_method(name, this, args, ctx)
        });
        init.function(f, JsString::from(name), 0);
    }
    init.build()
}

type Factory = fn(&JsValue, &[JsValue], &Protos, &mut Context) -> JsResult<JsValue>;

fn natives_object(ctx: &mut Context, protos: &Protos, cx_proto: &JsObject) -> JsObject {
    let factories: &[(&str, Factory)] = &[
        ("div", f_div),
        ("h_flex", f_h_flex),
        ("v_flex", f_v_flex),
        ("svg", f_svg),
        ("image", f_image),
        ("input_state", f_input_state),
        ("editor_state", f_editor_state),
        ("input", f_input),
        ("editor", f_editor),
        ("scrollbar", f_scrollbar),
        ("text_view", f_text_view),
        ("component", f_component),
        ("popup", f_popup),
        ("textarea_state", f_textarea_state),
        ("textarea", f_textarea),
        ("vlist", f_vlist),
        ("paint", f_paint),
    ];
    type Plain = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;
    let plain: &[(&str, Plain)] = &[
        ("unknown", n_unknown),
        ("clipboard", n_clipboard),
        ("bind_keys", n_bind_keys),
        ("viewport", n_viewport),
    ];
    let mut init = ObjectInitializer::new(ctx);
    for (name, f) in factories {
        let f = *f;
        let nf = NativeFunction::from_copy_closure_with_captures(
            move |this, args, p: &Protos, ctx| f(this, args, p, ctx),
            protos.clone(),
        );
        init.function(nf, JsString::from(*name), 0);
    }
    for (name, f) in plain {
        init.function(NativeFunction::from_fn_ptr(*f), JsString::from(*name), 0);
    }
    init.property(js_string!("proto"), protos.elem.clone(), Attribute::all());
    init.property(js_string!("cxProto"), cx_proto.clone(), Attribute::all());
    init.build()
}

// ------------------------------------------------------------------------------------------------ helpers

fn new_element(proto: &JsObject, el: Element) -> JsValue {
    JsObject::from_proto_and_data(proto.clone(), ElemData::new(el)).into()
}

fn arg(args: &[JsValue], i: usize) -> JsValue {
    args.get(i).cloned().unwrap_or_default()
}

fn arg_string(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<String> {
    let v = arg(args, i);
    if v.is_undefined() || v.is_null() {
        return Ok(String::new());
    }
    Ok(v.to_string(ctx)?.to_std_string_escaped())
}

fn type_err(name: &str, e: ParseError) -> JsError {
    js_error!(TypeError: ".{}(): {}", name, e)
}

fn callable(name: &str, v: &JsValue) -> JsResult<JsFunction> {
    v.as_function()
        .ok_or_else(|| js_error!(TypeError: ".{}(): expected a function", name))
}

fn prop(o: &JsObject, k: &str, ctx: &mut Context) -> JsResult<JsValue> {
    o.get(JsString::from(k), ctx)
}

fn prop_num(o: &JsObject, k: &str, ctx: &mut Context) -> JsResult<Option<f32>> {
    let v = prop(o, k, ctx)?;
    if v.is_undefined() || v.is_null() {
        return Ok(None);
    }
    Ok(Some(parse::num(v.to_number(ctx)?)))
}

fn prop_str(o: &JsObject, k: &str, ctx: &mut Context) -> JsResult<Option<String>> {
    let v = prop(o, k, ctx)?;
    if v.is_undefined() || v.is_null() {
        return Ok(None);
    }
    Ok(Some(v.to_string(ctx)?.to_std_string_escaped()))
}

fn elem_object(name: &str, this: &JsValue) -> JsResult<JsObject> {
    this.as_object().filter(|o| o.is::<ElemData>()).ok_or_else(
        || js_error!(TypeError: ".{}() called on something that is not an element", name),
    )
}

fn consumed() -> JsError {
    js_error!(TypeError: "element was already used: an element is consumed when it is added as a child or returned from render (build a new one each render)")
}

/// Runs `f` on the element inside `obj` (throws if consumed).
fn with_el<R>(obj: &JsObject, f: impl FnOnce(&mut Element) -> R) -> JsResult<R> {
    let mut d = obj.downcast_mut::<ElemData>().ok_or_else(consumed)?;
    let el = d.el.as_mut().ok_or_else(consumed)?;
    Ok(f(el))
}

fn apply_ops(obj: &JsObject, ops: Vec<StyleOp>) -> JsResult<()> {
    let mut d = obj.downcast_mut::<ElemData>().ok_or_else(consumed)?;
    let el = d.el.as_mut().ok_or_else(consumed)?;
    for op in &ops {
        el.style.apply(op);
    }
    if let Some(rec) = d.record.as_mut() {
        rec.extend(ops);
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------ method table

/// Every builder method on the element prototype.
pub const METHODS: &[&str] = &[
    // structure
    "child",
    "children",
    "when",
    "map",
    "id",
    "hover",
    "active",
    "focus",
    "tooltip",
    "track_focus",
    "track_scroll",
    "content",
    "footer",
    "header",
    "panel",
    "trigger",
    "input",
    // events
    "on_click",
    "on_mouse_down",
    "on_mouse_up",
    "on_mouse_move",
    "on_window_mouse_move",
    "on_window_mouse_up",
    "on_mouse_down_out",
    "on_hover",
    "on_scroll_wheel",
    "on_key_down",
    "on_key_up",
    "on_modifiers_changed",
    "on_size_change",
    "on_drop",
    "on_action",
    "on_open_change",
    "on_item_click",
    "on_item_secondary_click",
    // attributes
    "key_context",
    "accessibility_label",
    "role",
    "aria_selected",
    "aria_level",
    "disabled",
    "selected",
    "checked",
    "pressed",
    "value",
    "open",
    "default_open",
    "anchor",
    "open_delay",
    "close_delay",
    "start",
    "href",
    "tab_index",
    "tab_stop",
    "keep_mounted",
    "drag_paths",
    "selectable",
    "scrollable",
    "raw_html",
    "viewport_from_layout",
    "scroll_size",
    // motion
    "transition",
    "spring",
    "loop",
    "frames",
    "spin",
    // style with an argument
    "w",
    "h",
    "size",
    "min_w",
    "min_h",
    "min_size",
    "max_w",
    "max_h",
    "max_size",
    "top",
    "left",
    "right",
    "bottom",
    "inset",
    "m",
    "mt",
    "mb",
    "ml",
    "mr",
    "mx",
    "my",
    "flex_basis",
    "gap",
    "gap_x",
    "gap_y",
    "p",
    "pt",
    "pb",
    "pl",
    "pr",
    "px",
    "py",
    "border",
    "border_t",
    "border_b",
    "border_l",
    "border_r",
    "border_x",
    "border_y",
    "rounded",
    "rounded_t",
    "rounded_b",
    "rounded_l",
    "rounded_r",
    "rounded_tl",
    "rounded_tr",
    "rounded_bl",
    "rounded_br",
    "text_size",
    "bg",
    "border_color",
    "text_color",
    "text_bg",
    "opacity",
    "flex_grow",
    "flex_shrink",
    "font_weight",
    "font_family",
    "line_height",
    "mode",
    // style without an argument
    "flex",
    "block",
    "hidden",
    "h_flex",
    "v_flex",
    "flex_row",
    "flex_col",
    "flex_row_reverse",
    "flex_col_reverse",
    "flex_wrap",
    "flex_nowrap",
    "flex_1",
    "flex_auto",
    "flex_initial",
    "flex_none",
    "flex_grow_1",
    "flex_shrink_0",
    "flex_shrink_1",
    "items_start",
    "items_end",
    "items_center",
    "items_baseline",
    "items_stretch",
    "self_start",
    "self_end",
    "self_center",
    "self_baseline",
    "self_stretch",
    "justify_start",
    "justify_end",
    "justify_center",
    "justify_between",
    "justify_around",
    "justify_evenly",
    "absolute",
    "relative",
    "inset_0",
    "top_0",
    "left_0",
    "right_0",
    "bottom_0",
    "size_full",
    "w_full",
    "h_full",
    "min_w_full",
    "min_h_full",
    "max_w_full",
    "max_h_full",
    "size_auto",
    "w_auto",
    "h_auto",
    "w_0",
    "h_0",
    "min_w_0",
    "min_h_0",
    "overflow_hidden",
    "overflow_x_hidden",
    "overflow_y_hidden",
    "overflow_scroll",
    "overflow_x_scroll",
    "overflow_y_scroll",
    "overflow_scrollbar",
    "overflow_x_scrollbar",
    "overflow_y_scrollbar",
    "border_0",
    "border_1",
    "border_2",
    "border_3",
    "border_4",
    "border_8",
    "border_t_1",
    "border_b_1",
    "border_l_1",
    "border_r_1",
    "border_dashed",
    "rounded_none",
    "rounded_xs",
    "rounded_sm",
    "rounded_md",
    "rounded_lg",
    "rounded_xl",
    "rounded_full",
    "cursor_default",
    "cursor_pointer",
    "cursor_text",
    "cursor_grab",
    "cursor_grabbing",
    "cursor_col_resize",
    "cursor_row_resize",
    "cursor_ew_resize",
    "cursor_ns_resize",
    "cursor_crosshair",
    "cursor_not_allowed",
    "font_thin",
    "font_light",
    "font_normal",
    "font_medium",
    "font_semibold",
    "font_bold",
    "font_extrabold",
    "font_black",
    "italic",
    "not_italic",
    "truncate",
    "whitespace_nowrap",
    "whitespace_normal",
    "underline",
    "no_underline",
    "text_left",
    "text_center",
    "text_right",
    "text_xs",
    "text_sm",
    "text_base",
    "text_lg",
    "text_xl",
    "shadow_none",
    "shadow_xs",
    "shadow_sm",
    "shadow",
    "shadow_md",
    "shadow_lg",
    "aspect_square",
    "invisible",
    "visible",
];

/// The no-argument style table (GPUI/Tailwind meanings; values from the GK doc comments).
pub fn zero_arg_ops(name: &str) -> Option<Vec<StyleOp>> {
    use StyleOp as S;
    let full = Length::FULL;
    let flex = |g: f32, s: f32, b: Length| vec![S::FlexGrow(g), S::FlexShrink(s), S::FlexBasis(b)];
    let shadow = |list: &[(f32, f32, f32, f32, u8)]| {
        S::Shadows(
            list.iter()
                .map(|&(dy, blur, spread, _dx, a)| Shadow {
                    dx: 0.0,
                    dy,
                    blur,
                    spread,
                    color: Rgba(0, 0, 0, a),
                })
                .collect(),
        )
    };
    Some(match name {
        "flex" => vec![S::Display(Display::Flex)],
        "block" => vec![S::Display(Display::Block)],
        "hidden" => vec![S::Display(Display::None)],
        "h_flex" => vec![
            S::Display(Display::Flex),
            S::FlexDirection(FlexDirection::Row),
            S::AlignItems(Align::Center),
        ],
        "v_flex" => vec![
            S::Display(Display::Flex),
            S::FlexDirection(FlexDirection::Column),
        ],
        "flex_row" => vec![S::FlexDirection(FlexDirection::Row)],
        "flex_col" => vec![S::FlexDirection(FlexDirection::Column)],
        "flex_row_reverse" => vec![S::FlexDirection(FlexDirection::RowReverse)],
        "flex_col_reverse" => vec![S::FlexDirection(FlexDirection::ColumnReverse)],
        "flex_wrap" => vec![S::FlexWrap(true)],
        "flex_nowrap" => vec![S::FlexWrap(false)],
        "flex_1" => flex(1.0, 1.0, Length::Percent(0.0)),
        "flex_auto" => flex(1.0, 1.0, Length::Auto),
        "flex_initial" => flex(0.0, 1.0, Length::Auto),
        "flex_none" => vec![S::FlexGrow(0.0), S::FlexShrink(0.0)],
        "flex_grow_1" => vec![S::FlexGrow(1.0)],
        "flex_shrink_0" => vec![S::FlexShrink(0.0)],
        "flex_shrink_1" => vec![S::FlexShrink(1.0)],
        "items_start" => vec![S::AlignItems(Align::Start)],
        "items_end" => vec![S::AlignItems(Align::End)],
        "items_center" => vec![S::AlignItems(Align::Center)],
        "items_baseline" => vec![S::AlignItems(Align::Baseline)],
        "items_stretch" => vec![S::AlignItems(Align::Stretch)],
        "self_start" => vec![S::AlignSelf(Align::Start)],
        "self_end" => vec![S::AlignSelf(Align::End)],
        "self_center" => vec![S::AlignSelf(Align::Center)],
        "self_baseline" => vec![S::AlignSelf(Align::Baseline)],
        "self_stretch" => vec![S::AlignSelf(Align::Stretch)],
        "justify_start" => vec![S::Justify(Justify::Start)],
        "justify_end" => vec![S::Justify(Justify::End)],
        "justify_center" => vec![S::Justify(Justify::Center)],
        "justify_between" => vec![S::Justify(Justify::Between)],
        "justify_around" => vec![S::Justify(Justify::Around)],
        "justify_evenly" => vec![S::Justify(Justify::Evenly)],
        "absolute" => vec![S::Position(Position::Absolute)],
        "relative" => vec![S::Position(Position::Relative)],
        "inset_0" => vec![S::Inset(Sides::ALL, Length::ZERO)],
        "top_0" => vec![S::Inset(Sides::T, Length::ZERO)],
        "left_0" => vec![S::Inset(Sides::L, Length::ZERO)],
        "right_0" => vec![S::Inset(Sides::R, Length::ZERO)],
        "bottom_0" => vec![S::Inset(Sides::B, Length::ZERO)],
        "size_full" => vec![S::Width(full), S::Height(full)],
        "w_full" => vec![S::Width(full)],
        "h_full" => vec![S::Height(full)],
        "min_w_full" => vec![S::MinWidth(full)],
        "min_h_full" => vec![S::MinHeight(full)],
        "max_w_full" => vec![S::MaxWidth(full)],
        "max_h_full" => vec![S::MaxHeight(full)],
        "size_auto" => vec![S::Width(Length::Auto), S::Height(Length::Auto)],
        "w_auto" => vec![S::Width(Length::Auto)],
        "h_auto" => vec![S::Height(Length::Auto)],
        "w_0" => vec![S::Width(Length::ZERO)],
        "h_0" => vec![S::Height(Length::ZERO)],
        "min_w_0" => vec![S::MinWidth(Length::ZERO)],
        "min_h_0" => vec![S::MinHeight(Length::ZERO)],
        "overflow_hidden" => vec![S::Overflow(Axes::BOTH, Overflow::Hidden)],
        "overflow_x_hidden" => vec![S::Overflow(Axes::X, Overflow::Hidden)],
        "overflow_y_hidden" => vec![S::Overflow(Axes::Y, Overflow::Hidden)],
        "overflow_scroll" => vec![S::Overflow(Axes::BOTH, Overflow::Scroll)],
        "overflow_x_scroll" => vec![S::Overflow(Axes::X, Overflow::Scroll)],
        "overflow_y_scroll" => vec![S::Overflow(Axes::Y, Overflow::Scroll)],
        "overflow_scrollbar" => vec![
            S::Overflow(Axes::BOTH, Overflow::Scroll),
            S::Scrollbar(Axes::BOTH),
        ],
        "overflow_x_scrollbar" => vec![
            S::Overflow(Axes::X, Overflow::Scroll),
            S::Scrollbar(Axes::X),
        ],
        "overflow_y_scrollbar" => vec![
            S::Overflow(Axes::Y, Overflow::Scroll),
            S::Scrollbar(Axes::Y),
        ],
        "border_0" => vec![S::BorderWidth(Sides::ALL, 0.0)],
        "border_1" => vec![S::BorderWidth(Sides::ALL, 1.0)],
        "border_2" => vec![S::BorderWidth(Sides::ALL, 2.0)],
        "border_3" => vec![S::BorderWidth(Sides::ALL, 3.0)],
        "border_4" => vec![S::BorderWidth(Sides::ALL, 4.0)],
        "border_8" => vec![S::BorderWidth(Sides::ALL, 8.0)],
        "border_t_1" => vec![S::BorderWidth(Sides::T, 1.0)],
        "border_b_1" => vec![S::BorderWidth(Sides::B, 1.0)],
        "border_l_1" => vec![S::BorderWidth(Sides::L, 1.0)],
        "border_r_1" => vec![S::BorderWidth(Sides::R, 1.0)],
        "border_dashed" => vec![S::BorderDashed(true)],
        "rounded_none" => vec![S::Radius(CornerSet::ALL, 0.0)],
        "rounded_xs" => vec![S::Radius(CornerSet::ALL, 1.0)],
        "rounded_sm" => vec![S::Radius(CornerSet::ALL, 2.0)],
        "rounded_md" => vec![S::Radius(CornerSet::ALL, 6.0)],
        "rounded_lg" => vec![S::Radius(CornerSet::ALL, 8.0)],
        "rounded_xl" => vec![S::Radius(CornerSet::ALL, 12.0)],
        "rounded_full" => vec![S::Radius(CornerSet::ALL, RADIUS_FULL)],
        "cursor_default" => vec![S::Cursor(CursorKind::Arrow)],
        "cursor_pointer" => vec![S::Cursor(CursorKind::Pointer)],
        "cursor_text" => vec![S::Cursor(CursorKind::Text)],
        "cursor_grab" => vec![S::Cursor(CursorKind::Grab)],
        "cursor_grabbing" => vec![S::Cursor(CursorKind::Grabbing)],
        "cursor_col_resize" | "cursor_ew_resize" => vec![S::Cursor(CursorKind::ResizeCol)],
        "cursor_row_resize" | "cursor_ns_resize" => vec![S::Cursor(CursorKind::ResizeRow)],
        "cursor_crosshair" => vec![S::Cursor(CursorKind::Crosshair)],
        "cursor_not_allowed" => vec![S::Cursor(CursorKind::NotAllowed)],
        "font_thin" => vec![S::FontWeight(100)],
        "font_light" => vec![S::FontWeight(300)],
        "font_normal" => vec![S::FontWeight(400)],
        "font_medium" => vec![S::FontWeight(500)],
        "font_semibold" => vec![S::FontWeight(600)],
        "font_bold" => vec![S::FontWeight(700)],
        "font_extrabold" => vec![S::FontWeight(800)],
        "font_black" => vec![S::FontWeight(900)],
        "italic" => vec![S::Italic(true)],
        "not_italic" => vec![S::Italic(false)],
        "truncate" => vec![S::Truncate],
        "whitespace_nowrap" => vec![S::NoWrap(true)],
        "whitespace_normal" => vec![S::NoWrap(false)],
        "underline" => vec![S::Underline(true)],
        "no_underline" => vec![S::Underline(false)],
        "text_left" => vec![S::TextAlign(TextAlign::Left)],
        "text_center" => vec![S::TextAlign(TextAlign::Center)],
        "text_right" => vec![S::TextAlign(TextAlign::Right)],
        "text_xs" => vec![S::TextSize(12.0)],
        "text_sm" => vec![S::TextSize(14.0)],
        "text_base" => vec![S::TextSize(16.0)],
        "text_lg" => vec![S::TextSize(18.0)],
        "text_xl" => vec![S::TextSize(20.0)],
        "shadow_none" => vec![S::Shadows(Vec::new())],
        // Tailwind's shadow-xs (GK:18473 links its docs): 0 1px 2px 0 rgb(0 0 0 / 0.05).
        "shadow_xs" => vec![shadow(&[(1.0, 2.0, 0.0, 0.0, 13)])],
        "shadow_sm" => vec![shadow(&[(1.0, 2.0, 0.0, 0.0, 13)])],
        "shadow" => vec![shadow(&[
            (1.0, 3.0, 0.0, 0.0, 26),
            (1.0, 2.0, -1.0, 0.0, 26),
        ])],
        "shadow_md" => vec![shadow(&[
            (4.0, 6.0, -1.0, 0.0, 26),
            (2.0, 4.0, -2.0, 0.0, 26),
        ])],
        "shadow_lg" => vec![shadow(&[
            (10.0, 15.0, -3.0, 0.0, 26),
            (4.0, 6.0, -4.0, 0.0, 26),
        ])],
        "aspect_square" => vec![S::AspectRatio(1.0)],
        "invisible" => vec![S::Opacity(0.0)],
        "visible" => vec![S::Opacity(1.0)],
        _ => return None,
    })
}

/// A style method taking one argument.
#[derive(Clone, Copy)]
pub enum ArgStyle {
    Len(LenKind, fn(Length) -> Vec<StyleOp>),
    /// px or rem → px
    Abs(fn(f32) -> Vec<StyleOp>),
    Color(fn(Rgba) -> Vec<StyleOp>),
    Num(fn(f32) -> Vec<StyleOp>),
    FontFamily,
    LineHeight,
    ScrollbarMode,
}

pub fn arg_style(name: &str) -> Option<ArgStyle> {
    use ArgStyle::{Abs, Color, Len, Num};
    use LenKind::{Definite as D, Length as L};
    use StyleOp as S;
    Some(match name {
        "w" => Len(L, |l| vec![S::Width(l)]),
        "h" => Len(L, |l| vec![S::Height(l)]),
        "size" => Len(L, |l| vec![S::Width(l), S::Height(l)]),
        "min_w" => Len(L, |l| vec![S::MinWidth(l)]),
        "min_h" => Len(L, |l| vec![S::MinHeight(l)]),
        "min_size" => Len(L, |l| vec![S::MinWidth(l), S::MinHeight(l)]),
        "max_w" => Len(L, |l| vec![S::MaxWidth(l)]),
        "max_h" => Len(L, |l| vec![S::MaxHeight(l)]),
        "max_size" => Len(L, |l| vec![S::MaxWidth(l), S::MaxHeight(l)]),
        "top" => Len(L, |l| vec![S::Inset(Sides::T, l)]),
        "right" => Len(L, |l| vec![S::Inset(Sides::R, l)]),
        "bottom" => Len(L, |l| vec![S::Inset(Sides::B, l)]),
        "left" => Len(L, |l| vec![S::Inset(Sides::L, l)]),
        "inset" => Len(L, |l| vec![S::Inset(Sides::ALL, l)]),
        "m" => Len(L, |l| vec![S::Margin(Sides::ALL, l)]),
        "mt" => Len(L, |l| vec![S::Margin(Sides::T, l)]),
        "mr" => Len(L, |l| vec![S::Margin(Sides::R, l)]),
        "mb" => Len(L, |l| vec![S::Margin(Sides::B, l)]),
        "ml" => Len(L, |l| vec![S::Margin(Sides::L, l)]),
        "mx" => Len(L, |l| vec![S::Margin(Sides::X, l)]),
        "my" => Len(L, |l| vec![S::Margin(Sides::Y, l)]),
        "flex_basis" => Len(L, |l| vec![S::FlexBasis(l)]),
        "gap" => Len(D, |l| vec![S::Gap(Axes::BOTH, l)]),
        "gap_x" => Len(D, |l| vec![S::Gap(Axes::X, l)]),
        "gap_y" => Len(D, |l| vec![S::Gap(Axes::Y, l)]),
        "p" => Len(D, |l| vec![S::Padding(Sides::ALL, l)]),
        "pt" => Len(D, |l| vec![S::Padding(Sides::T, l)]),
        "pr" => Len(D, |l| vec![S::Padding(Sides::R, l)]),
        "pb" => Len(D, |l| vec![S::Padding(Sides::B, l)]),
        "pl" => Len(D, |l| vec![S::Padding(Sides::L, l)]),
        "px" => Len(D, |l| vec![S::Padding(Sides::X, l)]),
        "py" => Len(D, |l| vec![S::Padding(Sides::Y, l)]),
        "border" => Abs(|w| vec![S::BorderWidth(Sides::ALL, w)]),
        "border_t" => Abs(|w| vec![S::BorderWidth(Sides::T, w)]),
        "border_r" => Abs(|w| vec![S::BorderWidth(Sides::R, w)]),
        "border_b" => Abs(|w| vec![S::BorderWidth(Sides::B, w)]),
        "border_l" => Abs(|w| vec![S::BorderWidth(Sides::L, w)]),
        "border_x" => Abs(|w| vec![S::BorderWidth(Sides::X, w)]),
        "border_y" => Abs(|w| vec![S::BorderWidth(Sides::Y, w)]),
        "rounded" => Abs(|r| vec![S::Radius(CornerSet::ALL, r)]),
        "rounded_t" => Abs(|r| vec![S::Radius(CornerSet::TOP, r)]),
        "rounded_b" => Abs(|r| vec![S::Radius(CornerSet::BOTTOM, r)]),
        "rounded_l" => Abs(|r| vec![S::Radius(CornerSet::LEFT, r)]),
        "rounded_r" => Abs(|r| vec![S::Radius(CornerSet::RIGHT, r)]),
        "rounded_tl" => Abs(|r| vec![S::Radius(CornerSet::TL, r)]),
        "rounded_tr" => Abs(|r| vec![S::Radius(CornerSet::TR, r)]),
        "rounded_bl" => Abs(|r| vec![S::Radius(CornerSet::BL, r)]),
        "rounded_br" => Abs(|r| vec![S::Radius(CornerSet::BR, r)]),
        "text_size" => Abs(|s| vec![S::TextSize(s)]),
        "bg" => Color(|c| vec![S::Background(Paint::Solid(c))]),
        "border_color" => Color(|c| vec![S::BorderColor(c)]),
        "text_color" => Color(|c| vec![S::TextColor(c)]),
        "text_bg" => Color(|c| vec![S::TextBg(c)]),
        "opacity" => Num(|o| vec![S::Opacity(o)]),
        "flex_grow" => Num(|g| vec![S::FlexGrow(g)]),
        "flex_shrink" => Num(|s| vec![S::FlexShrink(s)]),
        "font_weight" => Num(|w| vec![S::FontWeight(w.round().clamp(1.0, 1000.0) as u16)]),
        "font_family" => ArgStyle::FontFamily,
        "line_height" => ArgStyle::LineHeight,
        "mode" => ArgStyle::ScrollbarMode,
        _ => return None,
    })
}

/// Lowers a style method call to ops. `Ok(None)` = not a style method.
pub fn style_ops(
    name: &str,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<Option<Vec<StyleOp>>> {
    if let Some(ops) = zero_arg_ops(name) {
        return Ok(Some(ops));
    }
    let Some(kind) = arg_style(name) else {
        return Ok(None);
    };
    let a = arg(args, 0);
    if a.is_undefined() || a.is_null() {
        let what = if a.is_null() { "null" } else { "undefined" };
        warn_once(
            ctx,
            format!("{name}({what})"),
            format!("gpui-kit: .{name}({what}) ignored"),
        );
        return Ok(Some(Vec::new()));
    }
    let ops = match kind {
        ArgStyle::Len(k, f) => f(parse::length_js(&a, k, ctx)?.map_err(|e| type_err(name, e))?),
        ArgStyle::Abs(f) => f(parse::abs_px_js(&a, ctx)?.map_err(|e| type_err(name, e))?),
        ArgStyle::Color(f) => f(parse::color_js(&a, ctx)?.map_err(|e| type_err(name, e))?),
        ArgStyle::Num(f) => f(parse::number_js(&a, ctx)?.map_err(|e| type_err(name, e))?),
        ArgStyle::FontFamily => vec![StyleOp::FontFamily(
            a.to_string(ctx)?.to_std_string_escaped(),
        )],
        ArgStyle::LineHeight => {
            if let Some(n) = a.as_number() {
                vec![StyleOp::LineHeight(LineHeight::Mul(parse::num(n)))]
            } else {
                match parse::length_js(&a, LenKind::Definite, ctx)?
                    .map_err(|e| type_err(name, e))?
                {
                    Length::Px(v) => vec![StyleOp::LineHeight(LineHeight::Px(v))],
                    Length::Percent(p) => vec![StyleOp::LineHeight(LineHeight::Mul(p / 100.0))],
                    Length::Auto => Vec::new(),
                }
            }
        }
        ArgStyle::ScrollbarMode => {
            let s = a.to_string(ctx)?.to_std_string_escaped();
            let m = match s.as_str() {
                "scrolling" => ScrollbarMode::Scrolling,
                "hover" => ScrollbarMode::Hover,
                "always" => ScrollbarMode::Always,
                _ => {
                    return Err(
                        js_error!(TypeError: ".mode(): expected \"scrolling\", \"hover\" or \"always\", got {:?}", s),
                    )
                }
            };
            vec![StyleOp::ScrollbarMode(m)]
        }
    };
    Ok(Some(ops))
}

// ------------------------------------------------------------------------------------------------ dispatch

fn method(
    name: &'static str,
    this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let obj = elem_object(name, this)?;
    with_el(&obj, |_| ())?;
    if let Some(ops) = style_ops(name, args, ctx)? {
        apply_ops(&obj, ops)?;
        return Ok(this.clone());
    }
    special(name, &obj, this, args, ctx)
}

fn event_kind(name: &str) -> Option<EventKind> {
    Some(match name {
        "on_click" => EventKind::Click,
        "on_mouse_down" => EventKind::MouseDown,
        "on_mouse_up" => EventKind::MouseUp,
        "on_mouse_move" => EventKind::MouseMove,
        "on_window_mouse_move" => EventKind::WindowMouseMove,
        "on_window_mouse_up" => EventKind::WindowMouseUp,
        "on_mouse_down_out" => EventKind::MouseDownOut,
        "on_hover" => EventKind::Hover,
        "on_scroll_wheel" => EventKind::ScrollWheel,
        "on_key_down" => EventKind::KeyDown,
        "on_key_up" => EventKind::KeyUp,
        "on_modifiers_changed" => EventKind::ModifiersChanged,
        "on_size_change" => EventKind::SizeChange,
        "on_drop" => EventKind::Drop,
        "on_action" => EventKind::Action,
        "on_open_change" => EventKind::OpenChange,
        "on_item_click" => EventKind::ItemClick,
        "on_item_secondary_click" => EventKind::ItemSecondaryClick,
        _ => return None,
    })
}

fn special(
    name: &'static str,
    obj: &JsObject,
    this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let copy = with_el(obj, |e| e.copy)?;
    if let Some(ev) = event_kind(name) {
        let (button, action, fi) = match ev {
            EventKind::MouseDown | EventKind::MouseUp | EventKind::WindowMouseUp => {
                let b = arg_string(args, 0, ctx)?;
                let b = MouseButton::parse(&b).ok_or_else(
                    || js_error!(TypeError: ".{}(): unknown mouse button {:?}", name, b),
                )?;
                (Some(b), None, 1)
            }
            EventKind::Action => (None, Some(arg_string(args, 0, ctx)?), 1),
            _ => (None, None, 0),
        };
        let f = callable(name, &arg(args, fi))?;
        with_el(obj, |e| {
            e.handlers.list.push(Handler {
                event: ev,
                button,
                action,
                f,
            });
        })?;
        return Ok(this.clone());
    }
    match name {
        "content" if with_el(obj, |e| is_surface(e))? => {
            // A slot, not a child (GK:624): one wrapper, placed when the surface is consumed (`finish_slots`).
            let mut kids = Vec::new();
            take_children(&arg(args, 0), copy, &mut kids, ctx)?;
            let mut slot = Element::new(ElementKind::Div, copy);
            slot.attrs.insert(SLOT_ATTR.into(), "content".into());
            slot.children = kids;
            with_el(obj, |e| {
                e.children.retain(|c| c.attr(SLOT_ATTR) != Some("content"));
                e.children.push(slot);
            })?;
        }
        "anchor" => {
            let a = arg_string(args, 0, ctx)?;
            if !ANCHORS.contains(&a.as_str()) {
                return Err(
                    js_error!(TypeError: ".anchor(): unknown anchor {:?} (one of {})", a, ANCHORS.join(", ")),
                );
            }
            with_el(obj, |e| e.attrs.insert(name.to_string(), a))?;
        }
        "open_delay" | "close_delay" => {
            let ms = arg(args, 0).to_number(ctx)?;
            if !ms.is_finite() || ms < 0.0 {
                return Err(
                    js_error!(TypeError: ".{}(): expected milliseconds ≥ 0, got {}", name, ms),
                );
            }
            with_el(obj, |e| e.attrs.insert(name.to_string(), ms.to_string()))?;
        }
        "child" | "content" | "footer" | "header" | "panel" | "trigger" | "input" => {
            let mut kids = Vec::new();
            take_children(&arg(args, 0), copy, &mut kids, ctx)?;
            with_el(obj, |e| e.children.extend(kids))?;
        }
        "children" => {
            let v = arg(args, 0);
            let mut kids = Vec::new();
            if v.is_object() && v.as_object().is_some_and(|o| o.is::<ElemData>()) {
                return Err(
                    js_error!(TypeError: ".children(): expected an array or iterable of elements"),
                );
            }
            take_children(&v, copy, &mut kids, ctx)?;
            with_el(obj, |e| e.children.extend(kids))?;
        }
        "when" => {
            if arg(args, 0).to_boolean() {
                let f = callable(name, &arg(args, 1))?;
                let r = f.call(&JsValue::undefined(), std::slice::from_ref(this), ctx)?;
                return Ok(if r.is_undefined() { this.clone() } else { r });
            }
        }
        "map" => {
            let f = callable(name, &arg(args, 0))?;
            return f.call(&JsValue::undefined(), std::slice::from_ref(this), ctx);
        }
        "id" => {
            let id = arg_string(args, 0, ctx)?;
            with_el(obj, |e| e.id = Some(format!("{}/{}", e.copy, id)))?;
        }
        "hover" | "active" | "focus" => {
            let f = callable(name, &arg(args, 0))?;
            let temp = JsObject::from_proto_and_data(
                obj.prototype(),
                ElemData {
                    el: Some(Element::new(ElementKind::Div, copy)),
                    record: Some(Vec::new()),
                },
            );
            f.call(&JsValue::undefined(), &[temp.clone().into()], ctx)?;
            let ops = temp
                .downcast_mut::<ElemData>()
                .and_then(|mut d| d.record.take())
                .unwrap_or_default();
            with_el(obj, |e| {
                let slot = match name {
                    "hover" => &mut e.hover,
                    "active" => &mut e.active,
                    _ => &mut e.focus_style,
                };
                slot.get_or_insert_with(|| Box::new(Refinement::default()))
                    .ops
                    .extend(ops);
            })?;
        }
        "tooltip" => {
            let t = arg_string(args, 0, ctx)?;
            with_el(obj, |e| e.tooltip = Some(t))?;
        }
        "track_focus" => {
            let h = arg(args, 0);
            let id = match h.as_object() {
                Some(o) => prop_num(&o, "__id", ctx)?,
                None => None,
            }
            .ok_or_else(|| js_error!(TypeError: ".track_focus(): expected a focus handle from cx.focus_handle()"))?;
            with_el(obj, |e| e.focus_handle = Some(id as u64))?;
        }
        "track_scroll" => {
            let h = arg(args, 0)
                .as_object()
                .ok_or_else(|| js_error!(TypeError: ".track_scroll(): expected a ScrollHandle"))?;
            with_el(obj, |e| e.scroll_handle = Some(h))?;
        }
        "transition" | "spring" | "loop" | "frames" | "spin" => {
            let m = motion(name, args, ctx)?;
            with_el(obj, |e| e.motion.push(m))?;
        }
        "viewport_from_layout" => {
            with_el(obj, |e| e.attrs.insert(name.to_string(), "true".into()))?;
        }
        "drag_paths" | "scroll_size" => {
            let v = if args.is_empty() {
                String::new()
            } else {
                let arr = JsArray::from_iter(args.iter().cloned(), ctx);
                mmux_js::json::to_json(&JsValue::from(arr), ctx)?
                    .map(|j| j.to_string())
                    .unwrap_or_default()
            };
            with_el(obj, |e| e.attrs.insert(name.to_string(), v))?;
        }
        _ => {
            // Plain attributes: `key_context(s)`, `disabled(b)`, `selectable(b?)`, … (stringified; no arg = "true").
            let v = arg(args, 0);
            let s = if v.is_undefined() {
                "true".to_string()
            } else {
                v.to_string(ctx)?.to_std_string_escaped()
            };
            with_el(obj, |e| e.attrs.insert(name.to_string(), s))?;
        }
    }
    Ok(this.clone())
}

fn motion_prop(name: &str, v: &JsValue, ctx: &mut Context) -> JsResult<MotionProp> {
    let s = v.to_string(ctx)?.to_std_string_escaped();
    MotionProp::parse(&s).ok_or_else(|| {
        js_error!(TypeError: ".{}(): unknown motion property {:?} (opacity, width, height, left, top)", name, s)
    })
}

fn easing(name: &str, s: Option<String>) -> JsResult<Easing> {
    match s {
        None => Ok(Easing::default()),
        Some(s) => Easing::parse(&s)
            .ok_or_else(|| js_error!(TypeError: ".{}(): unknown easing {:?}", name, s)),
    }
}

fn motion(name: &str, args: &[JsValue], ctx: &mut Context) -> JsResult<Motion> {
    let num0 =
        |v: &JsValue, ctx: &mut Context| -> JsResult<f32> { Ok(parse::num(v.to_number(ctx)?)) };
    Ok(match name {
        "transition" => {
            let prop = motion_prop(name, &arg(args, 0), ctx)?;
            let p = arg(args, 1);
            match p.as_object() {
                Some(o) => Motion::Transition {
                    prop,
                    duration_ms: prop_num(&o, "duration", ctx)?.unwrap_or(0.0).max(0.0),
                    delay_ms: prop_num(&o, "delay", ctx)?.unwrap_or(0.0).max(0.0),
                    easing: easing(name, prop_str(&o, "easing", ctx)?)?,
                },
                None => Motion::Transition {
                    prop,
                    duration_ms: num0(&p, ctx)?.max(0.0),
                    delay_ms: 0.0,
                    easing: Easing::default(),
                },
            }
        }
        "spring" => {
            let prop = motion_prop(name, &arg(args, 0), ctx)?;
            let (mut response_ms, mut damping, mut epsilon) = (400.0, 1.0, 0.01);
            if let Some(o) = arg(args, 1).as_object() {
                response_ms = prop_num(&o, "response", ctx)?
                    .unwrap_or(response_ms)
                    .max(1.0);
                damping = prop_num(&o, "damping", ctx)?.unwrap_or(damping).max(0.0);
                epsilon = prop_num(&o, "epsilon", ctx)?.unwrap_or(epsilon).max(0.0);
            }
            Motion::Spring {
                prop,
                response_ms,
                damping,
                epsilon,
            }
        }
        "loop" => {
            let prop = motion_prop(name, &arg(args, 0), ctx)?;
            let o = arg(args, 1).as_object().ok_or_else(
                || js_error!(TypeError: ".loop(): expected {{from, to, period?, easing?}}"),
            )?;
            Motion::Loop {
                prop,
                from: prop_num(&o, "from", ctx)?.unwrap_or(0.0),
                to: prop_num(&o, "to", ctx)?.unwrap_or(0.0),
                period_ms: prop_num(&o, "period", ctx)?.unwrap_or(1000.0).max(100.0),
                easing: easing(name, prop_str(&o, "easing", ctx)?)?,
            }
        }
        "frames" => {
            let mut list = Vec::new();
            if let Some(o) = arg(args, 0).as_object().filter(|o| o.is_array()) {
                let a = JsArray::from_object(o)?;
                for i in 0..a.length(ctx)? {
                    list.push(a.get(i, ctx)?.to_string(ctx)?.to_std_string_escaped());
                }
            } else {
                return Err(js_error!(TypeError: ".frames(): expected an array of strings"));
            }
            Motion::Frames {
                list,
                ms: num0(&arg(args, 1), ctx)?.max(16.0),
            }
        }
        _ => Motion::Spin {
            ms: num0(&arg(args, 0), ctx)?.max(100.0),
        },
    })
}

// ------------------------------------------------------------------------------------------------ factories

fn f_div(_: &JsValue, _: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    Ok(new_element(
        &p.elem,
        Element::new(ElementKind::Div, copy_of(ctx)),
    ))
}

fn flex_el(p: &Protos, ctx: &Context, name: &str) -> JsValue {
    let mut el = Element::new(ElementKind::Div, copy_of(ctx));
    for op in zero_arg_ops(name).unwrap_or_default() {
        el.style.apply(&op);
    }
    new_element(&p.elem, el)
}

fn f_h_flex(_: &JsValue, _: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    Ok(flex_el(p, ctx, "h_flex"))
}

fn f_v_flex(_: &JsValue, _: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    Ok(flex_el(p, ctx, "v_flex"))
}

fn asset(kind: ElementKind, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let mut el = Element::new(kind, copy_of(ctx));
    el.src = Some(arg_string(args, 0, ctx)?);
    Ok(new_element(&p.elem, el))
}

fn f_svg(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    asset(ElementKind::Svg, args, p, ctx)
}

fn f_image(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    asset(ElementKind::Image, args, p, ctx)
}

fn new_state(args: &[JsValue], editor: bool, p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let opts = arg(args, 0).as_object();
    let (mut value, mut placeholder) = (String::new(), String::new());
    let mut options = serde_json::Map::new();
    if let Some(o) = &opts {
        value = prop_str(o, "value", ctx)?.unwrap_or_default();
        placeholder = prop_str(o, "placeholder", ctx)?.unwrap_or_default();
        if editor {
            if let Some(serde_json::Value::Object(m)) = mmux_js::json::to_json(&JsValue::from(o.clone()), ctx)? {
                options = m;
            }
            options.remove("value");
        }
    }
    let focus_id = {
        let h = host::host(ctx);
        let mut h = h.borrow_mut();
        h.next_focus += 1;
        h.next_focus
    };
    let len = value.encode_utf16().count();
    let data = InputStateData {
        value,
        placeholder,
        selection: (len, len),
        focus_id,
        editor,
        released: false,
        masked: false,
        options,
        handlers: Vec::new(),
    };
    Ok(JsObject::from_proto_and_data(p.input.clone(), data).into())
}

fn f_input_state(
    _: &JsValue,
    args: &[JsValue],
    p: &Protos,
    ctx: &mut Context,
) -> JsResult<JsValue> {
    new_state(args, false, p, ctx)
}

fn f_editor_state(
    _: &JsValue,
    args: &[JsValue],
    p: &Protos,
    ctx: &mut Context,
) -> JsResult<JsValue> {
    new_state(args, true, p, ctx)
}

fn input_el(args: &[JsValue], editor: bool, p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let what = if editor { "Editor" } else { "Input" };
    let state = arg(args, 0)
        .as_object()
        .filter(|o| o.is::<InputStateData>())
        .ok_or_else(|| js_error!(TypeError: "{}.new(state): expected a state from {}State.new()", what, what))?;
    let mut el = Element::new(ElementKind::Input, copy_of(ctx));
    el.input = Some(state);
    if editor {
        el.attrs.insert("editor".into(), "true".into());
    }
    Ok(new_element(&p.elem, el))
}

fn f_input(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    input_el(args, false, p, ctx)
}

fn f_editor(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    input_el(args, true, p, ctx)
}

fn div_with_id(id: String, ctx: &Context) -> Element {
    let mut el = Element::new(ElementKind::Div, copy_of(ctx));
    el.id = Some(format!("{}/{}", el.copy, id));
    el
}

/// `scrollbar(id, "x" | "y" | "both")`
fn f_scrollbar(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_string(args, 0, ctx)?;
    let axis = arg_string(args, 1, ctx)?;
    let mut el = div_with_id(id, ctx);
    el.attrs.insert("scrollbar".into(), axis);
    Ok(new_element(&p.elem, el))
}

/// `text_view(id, text, "html" | "markdown")`: a div holding the plain text (markup is not rendered yet).
fn f_text_view(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_string(args, 0, ctx)?;
    let src = arg_string(args, 1, ctx)?;
    let kind = arg_string(args, 2, ctx)?;
    let mut el = div_with_id(id, ctx);
    let text = if kind == "html" {
        strip_html(&src)
    } else {
        src.clone()
    };
    el.children.push(Element::text(text, el.copy));
    el.attrs.insert("markup".into(), kind);
    el.attrs.insert("source".into(), src);
    Ok(new_element(&p.elem, el))
}

/// Tags removed, the five XML entities and `&nbsp;` decoded.
pub fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&")
}

/// `component(name, id)`: an unstyled gpui-base component (`Button.new(id)`, …) is a div with an id.
fn f_component(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let name = arg_string(args, 0, ctx)?;
    let id = arg_string(args, 1, ctx)?;
    let mut el = div_with_id(id, ctx);
    el.attrs.insert("component".into(), name);
    Ok(new_element(&p.elem, el))
}

/// `Popup.new(id, trigger)` (GK:21106): the bare anchored surface. The trigger is a constructor argument (its
/// bounds anchor the content); the `content(...)` slot shows while filled.
fn f_popup(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_string(args, 0, ctx)?;
    let mut el = div_with_id(id, ctx);
    el.attrs.insert("component".into(), "Popup".into());
    let t = arg(args, 1);
    if !t.as_object().is_some_and(|o| o.is::<ElemData>()) {
        return Err(js_error!(TypeError: "Popup.new(id, trigger): the trigger must be an element"));
    }
    take_children(&t, el.copy, &mut el.children, ctx)?;
    Ok(new_element(&p.elem, el))
}

/// `TextareaState.new({placeholder, value, rows})` (GK:21422): retained multi-line text (Enter inserts a line;
/// Cmd/Ctrl+Enter submits), drawn as plain text, at least `rows` lines tall.
fn f_textarea_state(
    _: &JsValue,
    args: &[JsValue],
    p: &Protos,
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let v = new_state(args, true, p, ctx)?;
    if let Some(o) = v.as_object() {
        if let Some(mut d) = o.downcast_mut::<InputStateData>() {
            d.options
                .insert("textarea".into(), serde_json::Value::Bool(true));
        }
    }
    Ok(v)
}

/// `Textarea.new(state)` (GK:21427): the frame around a `TextareaState`.
fn f_textarea(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let state = arg(args, 0)
        .as_object()
        .filter(|o| {
            o.downcast_ref::<InputStateData>()
                .is_some_and(|d| d.options.contains_key("textarea"))
        })
        .ok_or_else(|| js_error!(TypeError: "Textarea.new(state): expected a state from TextareaState.new()"))?;
    let mut el = Element::new(ElementKind::Input, copy_of(ctx));
    el.input = Some(state);
    Ok(new_element(&p.elem, el))
}

/// `window.viewport_size()` (GK:20494): the drawable area in logical pixels (the engine's last resize).
fn n_viewport(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (w, h) = host::host(ctx).borrow().viewport;
    let o = ObjectInitializer::new(ctx)
        .property(js_string!("width"), f64::from(w), Attribute::all())
        .property(js_string!("height"), f64::from(h), Attribute::all())
        .build();
    Ok(o.into())
}

/// `vlist(id, count, sizes, get_key, render, horizontal)`
fn f_vlist(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_string(args, 0, ctx)?;
    let count = arg(args, 1).to_number(ctx)?;
    let count = if count.is_finite() && count > 0.0 {
        count as usize
    } else {
        0
    };
    let sizes_v = arg(args, 2);
    let mut sizes = Vec::new();
    if let Some(o) = sizes_v.as_object().filter(|o| o.is_array()) {
        let a = JsArray::from_object(o)?;
        for i in 0..a.length(ctx)? {
            sizes.push(parse::num(a.get(i, ctx)?.to_number(ctx)?));
        }
    } else {
        sizes.push(parse::num(sizes_v.to_number(ctx)?));
    }
    let get_key = arg(args, 3).as_function();
    let render = callable("v_virtual_list", &arg(args, 4))?;
    let horizontal = arg(args, 5).to_boolean();
    let mut el = div_with_id(id, ctx);
    el.style.apply(&StyleOp::Display(Display::Flex));
    el.style.apply(&StyleOp::FlexDirection(if horizontal {
        FlexDirection::Row
    } else {
        FlexDirection::Column
    }));
    el.virtual_list = Some(Box::new(VirtualList {
        horizontal,
        count,
        sizes,
        get_key,
        render,
    }));
    Ok(new_element(&p.elem, el))
}

/// `window.paint_path(path, background)`: a div filled with the background. The path geometry is recorded
/// (`attrs.path` = JSON of the commands) but h07 fills the box (the corpus only paints full rectangles).
fn f_paint(_: &JsValue, args: &[JsValue], p: &Protos, ctx: &mut Context) -> JsResult<JsValue> {
    let mut el = Element::new(ElementKind::Div, copy_of(ctx));
    if let Some(j) = mmux_js::json::to_json(&arg(args, 0), ctx).ok().flatten() {
        el.attrs.insert("path".into(), j.to_string());
    }
    let paint = background(&arg(args, 1), ctx)?;
    el.style.apply(&StyleOp::Background(paint));
    Ok(new_element(&p.elem, el))
}

/// A `Background` (from glue.js: `{__bg: "solid"|"linear"|"pattern"|"checker", …, alpha}`) or a color.
fn background(v: &JsValue, ctx: &mut Context) -> JsResult<Paint> {
    if v.is_string() {
        return Ok(Paint::Solid(
            parse::color_js(v, ctx)?.map_err(|e| type_err("paint_path", e))?,
        ));
    }
    let o = v
        .as_object()
        .ok_or_else(|| js_error!(TypeError: "paint_path(): expected a Background or a color"))?;
    let kind = prop_str(&o, "__bg", ctx)?.unwrap_or_default();
    let alpha = prop_num(&o, "alpha", ctx)?.unwrap_or(1.0).clamp(0.0, 1.0);
    let color = |v: &JsValue, ctx: &mut Context| -> JsResult<Rgba> {
        Ok(parse::color_js(v, ctx)?
            .map_err(|e| type_err("Background", e))?
            .with_alpha_mul(alpha))
    };
    Ok(match kind.as_str() {
        "linear" => {
            let angle_deg = prop_num(&o, "angle", ctx)?.unwrap_or(0.0);
            let mut stops = Vec::new();
            for (k, default) in [("from", 0.0), ("to", 1.0)] {
                let s = prop(&o, k, ctx)?;
                if let Some(so) = s.as_object().filter(|so| !so.is_callable()) {
                    let c = color(&prop(&so, "color", ctx)?, ctx)?;
                    let pct = prop_num(&so, "pct", ctx)?
                        .map(|p| p / 100.0)
                        .unwrap_or(default);
                    stops.push((pct, c));
                } else {
                    stops.push((default, color(&s, ctx)?));
                }
            }
            Paint::Linear { angle_deg, stops }
        }
        _ => Paint::Solid(color(&prop(&o, "color", ctx)?, ctx)?),
    })
}

// ------------------------------------------------------------------------------------------------ plain natives

fn n_unknown(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = arg_string(args, 0, ctx)?;
    if let Some(k) = kit_state(ctx) {
        let new = k.borrow_mut().unknown.insert(name.clone());
        if new {
            host::push_diag(
                ctx,
                Diag::warn(
                    mod_file(ctx),
                    format!("gpui-kit: unknown element method .{name}() ignored"),
                ),
            );
        }
    }
    Ok(JsValue::undefined())
}

fn n_clipboard(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = arg_string(args, 0, ctx)?;
    if let Some(k) = kit_state(ctx) {
        k.borrow_mut().clipboard.push(t);
    }
    Ok(JsValue::undefined())
}

/// `bind_keys(cx, list)` (cx validated here): returns how many bindings were added.
fn n_bind_keys(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let copy = check_cx(&arg(args, 0), ctx)?;
    let list = arg(args, 1)
        .as_object()
        .filter(|o| o.is_array())
        .ok_or_else(|| js_error!(TypeError: "cx.bind_keys(): expected an array of {{keystroke, action, context?}}"))?;
    let a = JsArray::from_object(list)?;
    let mut added = Vec::new();
    for i in 0..a.length(ctx)? {
        let Some(o) = a.get(i, ctx)?.as_object() else {
            continue;
        };
        let (Some(keystroke), Some(action)) = (
            prop_str(&o, "keystroke", ctx)?,
            prop_str(&o, "action", ctx)?,
        ) else {
            return Err(
                js_error!(TypeError: "cx.bind_keys(): each binding needs keystroke and action"),
            );
        };
        let context = prop_str(&o, "context", ctx)?;
        added.push(KeyBinding {
            keystroke,
            action,
            context,
            copy,
        });
    }
    let n = added.len();
    if let Some(k) = kit_state(ctx) {
        k.borrow_mut().key_bindings.extend(added);
    }
    Ok(JsValue::from(n as f64))
}

// ------------------------------------------------------------------------------------------------ InputState

pub const INPUT_METHODS: &[&str] = &[
    "value",
    "set_value",
    "replace",
    "on",
    "focus",
    "blur",
    "is_focused",
    "release",
    "set_selected_range",
    "selected_range",
    "content",
    "tokens",
    "replace_with_token",
    "replace_range_with_token",
    "set_step",
    "set_min",
    "set_max",
    "set_masked",
    "set_loading",
    "set_tab_size",
    "set_soft_wrap",
    "set_rows",
    "set_auto_grow",
];

const INPUT_EVENTS: &[&str] = &["change", "submit", "focus", "blur", "paste_other"];

/// Splices `text` into `value` over the UTF-16 range `[s, e)`; returns the new value and caret.
pub fn splice_utf16(value: &str, s: usize, e: usize, text: &str) -> (String, usize) {
    let mut u: Vec<u16> = value.encode_utf16().collect();
    let s = s.min(u.len());
    let e = e.clamp(s, u.len());
    let ins: Vec<u16> = text.encode_utf16().collect();
    let caret = s + ins.len();
    u.splice(s..e, ins);
    (String::from_utf16_lossy(&u), caret)
}

fn input_method(
    name: &'static str,
    this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let obj = this
        .as_object()
        .filter(|o| o.is::<InputStateData>())
        .ok_or_else(
            || js_error!(TypeError: "{}() called on something that is not an InputState", name),
        )?;
    let st = || obj.downcast_mut::<InputStateData>().expect("checked above");
    match name {
        "value" => return Ok(JsString::from(st().value.as_str()).into()),
        "content" => {
            let v = st().value.clone();
            let tokens = JsArray::new(ctx)?;
            let o = ObjectInitializer::new(ctx)
                .property(
                    js_string!("text"),
                    JsString::from(v.as_str()),
                    Attribute::all(),
                )
                .property(js_string!("tokens"), tokens, Attribute::all())
                .build();
            return Ok(o.into());
        }
        "tokens" => return Ok(JsArray::new(ctx)?.into()),
        "set_value" => {
            let v = arg(args, 0);
            let text = match v.as_object() {
                Some(o) if !v.is_string() => prop_str(&o, "text", ctx)?.unwrap_or_default(),
                _ => arg_string(args, 0, ctx)?,
            };
            let mut s = st();
            let len = text.encode_utf16().count();
            s.value = text;
            s.selection = (len, len);
        }
        "replace" => {
            let text = arg_string(args, 0, ctx)?;
            let mut s = st();
            let (a, b) = s.selection;
            let (v, caret) = splice_utf16(&s.value, a.min(b), a.max(b), &text);
            s.value = v;
            s.selection = (caret, caret);
        }
        "on" => {
            let ev = arg_string(args, 0, ctx)?;
            if !INPUT_EVENTS.contains(&ev.as_str()) {
                return Err(js_error!(TypeError: "InputState.on(): unknown event {:?}", ev));
            }
            let f = callable("on", &arg(args, 1))?;
            st().handlers.push(InputHandler { event: ev, f });
            return Ok(JsValue::from(true));
        }
        "focus" => {
            let id = st().focus_id;
            host::host(ctx).borrow_mut().focused = Some(id);
        }
        "blur" => {
            let id = st().focus_id;
            let h = host::host(ctx);
            let mut h = h.borrow_mut();
            if h.focused == Some(id) {
                h.focused = None;
            }
        }
        "is_focused" => {
            let id = st().focus_id;
            return Ok(JsValue::from(host::host(ctx).borrow().focused == Some(id)));
        }
        "release" => {
            let id = {
                let mut s = st();
                s.released = true;
                s.focus_id
            };
            let h = host::host(ctx);
            let mut h = h.borrow_mut();
            if h.focused == Some(id) {
                h.focused = None;
            }
            return Ok(JsValue::from(true));
        }
        "set_selected_range" => {
            let r = arg(args, 0).as_object().ok_or_else(
                || js_error!(TypeError: "set_selected_range(): expected {{start, end}}"),
            )?;
            let a = prop_num(&r, "start", ctx)?.unwrap_or(0.0).max(0.0) as usize;
            let b = prop_num(&r, "end", ctx)?.unwrap_or(0.0).max(0.0) as usize;
            let mut s = st();
            let len = s.value.encode_utf16().count();
            s.selection = (a.min(len), b.min(len));
        }
        "selected_range" => {
            let (a, b) = st().selection;
            let o = ObjectInitializer::new(ctx)
                .property(js_string!("start"), a as f64, Attribute::all())
                .property(js_string!("end"), b as f64, Attribute::all())
                .build();
            return Ok(o.into());
        }
        "set_masked" => {
            let m = arg(args, 0).to_boolean();
            st().masked = m;
        }
        _ => {
            // set_step / set_min / set_max / set_loading / set_tab_size / set_soft_wrap / token edits: recorded.
            let v = mmux_js::json::to_json(&arg(args, 0), ctx)
                .ok()
                .flatten()
                .unwrap_or(serde_json::Value::Null);
            st().options.insert(name.to_string(), v);
        }
    }
    Ok(JsValue::undefined())
}
