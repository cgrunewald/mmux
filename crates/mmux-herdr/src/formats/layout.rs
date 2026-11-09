//! `layouts/<name>.json` (INVENTORY §1.2, AG:182-656): a node tree (`block`/`row`/`column`/`stack`), paint and
//! sizing keys, block content, floating blocks, root-only keys, layout options and the cascading look keys.
//!
//! Decisions where the docs are open (h04 reads these):
//! - `type` is required; `id` is optional but must be unique when given (duplicates are errors).
//! - Gradient `angle` defaults to 180 (top → bottom); a gradient needs ≥ 2 colors. Image `fit` defaults to `cover`.
//! - `content` needs exactly one of `mod`/`terminal`/`agent`/`tab`. `tab` other than `"active"` and `agent` other
//!   than `"focused"` are kept with a warning. Content on a non-block, or children on a block, is warned and ignored.
//! - Stack `active` naming no child: warning (h04 shows the first child).
//! - Floating `edge` defaults to `bottom`, `align` to `center`.
//! - Pane header `position` defaults to `top`, `reveal` to `always`; `height` stays `None` when unset.
//! - Root-only keys on another node are warned and ignored. Look keys are read on every node (AG: "these go on any
//!   node"); today only the root's apply.
//! - Options follow AG:378-460 exactly (key regex, labels, 2..6 distinct choices, default must match). `set`
//!   patches are validated (declared value, known unique node id, allowed field, field value parses; `null` clears)
//!   and kept as JSON for h04 to apply.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json::{Member, J};
use super::{object_value, parse_doc, ColorRef, Ctx, Obj, ParseResult, ThemeRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Block,
    Row,
    Column,
    Stack,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    /// px at zoom 1.
    Px(f32),
    /// Share of what px siblings leave.
    Weight(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    #[default]
    Cover,
    Contain,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Background {
    Color(ColorRef),
    /// `angle` in degrees, CSS convention (0 = to top, 90 = to right, 180 = to bottom).
    Gradient {
        colors: Vec<ColorRef>,
        angle: f32,
    },
    /// Path relative to the home folder.
    Image {
        path: String,
        fit: Fit,
    },
}

pub const DEFAULT_GRADIENT_ANGLE: f32 = 180.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Border {
    pub width: f32,
    pub color: ColorRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowSize {
    Sm,
    Md,
    Lg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Divider {
    pub width: f32,
    pub color: ColorRef,
    pub hover: Option<ColorRef>,
    /// While dragging; h04 falls back to `hover`.
    pub active: Option<ColorRef>,
}

/// `corners`: `radii` = [tl, tr, br, bl] px, `outside` = the opaque color behind the cut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CornerCut {
    pub radii: [f32; 4],
    pub outside: ColorRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModRef {
    /// Mod folder name.
    pub name: String,
    pub props: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderPosition {
    #[default]
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reveal {
    #[default]
    Always,
    Hover,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneHeader {
    pub content: ModRef,
    pub height: Option<f32>,
    pub position: HeaderPosition,
    pub reveal: Reveal,
    pub program_background: bool,
    pub extra: Map<String, Value>,
}

/// `content.pane` of a `{tab: "active"}` block (AG:532-605).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneStyle {
    pub gap: Option<f32>,
    pub radius: Option<f32>,
    pub background: Option<ColorRef>,
    pub border: Option<Border>,
    /// Replaces the border while the pane has the keyboard (flat `{width, color}`).
    pub focus: Option<Border>,
    /// Default true.
    pub focus_lone: bool,
    /// Default false.
    pub lone: bool,
    /// 0..1.
    pub veil: Option<f32>,
    pub corners: Option<CornerCut>,
    pub header: Option<PaneHeader>,
    pub extra: Map<String, Value>,
}

impl Default for PaneStyle {
    fn default() -> Self {
        PaneStyle {
            gap: None,
            radius: None,
            background: None,
            border: None,
            focus: None,
            focus_lone: true,
            lone: false,
            veil: None,
            corners: None,
            header: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Mod(ModRef),
    /// `{ "terminal": "t7" }`.
    Terminal(String),
    /// `{ "agent": "focused" }`.
    Agent(String),
    /// `{ "tab": "active", "pane"?: {...} }`.
    Tab {
        tab: String,
        /// Boxed: `PaneStyle` is large.
        pane: Option<Box<PaneStyle>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Floating {
    pub id: Option<String>,
    pub content: ModRef,
    pub edge: Edge,
    pub align: Align,
    /// Drawer: px that show until hovered (side edges only).
    pub peek: Option<f32>,
    pub extra: Map<String, Value>,
    pub line: u32,
}

/// The cascading look keys (AG:462-530). Also read from settings.json.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Look {
    pub theme: Option<ThemeRef>,
    /// Theme color overrides in file order.
    pub colors: Vec<(String, ColorRef)>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    /// 100..900.
    pub font_weight: Option<u16>,
    pub font_weight_bold: Option<u16>,
    pub ui_font: Option<String>,
    /// [vertical, horizontal] px.
    pub terminal_padding: Option<[f32; 2]>,
    /// 0..1.
    pub terminal_opacity: Option<f32>,
    /// 0.8..2.
    pub terminal_line_height: Option<f32>,
    /// 0.8..2.
    pub terminal_cell_width: Option<f32>,
    /// 0.1..5.
    pub terminal_scroll_speed: Option<f32>,
}

/// Look keys, in the order [`Look::take_from`] reads them.
pub const LOOK_KEYS: &[&str] = &[
    "theme",
    "colors",
    "font",
    "font_size",
    "font_weight",
    "font_weight_bold",
    "ui_font",
    "terminal_padding",
    "terminal_opacity",
    "terminal_line_height",
    "terminal_cell_width",
    "terminal_scroll_speed",
];

impl Look {
    /// Reads (and marks used) every look key present in `o`.
    pub(crate) fn take_from(ctx: &mut Ctx, o: &mut Obj) -> Look {
        let mut l = Look::default();
        for key in LOOK_KEYS {
            if let Some(j) = o.take(key) {
                l.set(ctx, key, j);
            }
        }
        l
    }

    fn set(&mut self, ctx: &mut Ctx, key: &str, j: &J) {
        let weight =
            |ctx: &mut Ctx, j: &J| ctx.clamped(key, j, 100.0, 900.0).map(|w| w.round() as u16);
        match key {
            "theme" => self.theme = ctx.theme_ref(key, j),
            "colors" => self.colors = ctx.color_map(key, j).unwrap_or_default(),
            "font" => self.font = ctx.nonempty_str(key, j),
            "font_size" => self.font_size = positive(ctx, key, j),
            "font_weight" => self.font_weight = weight(ctx, j),
            "font_weight_bold" => self.font_weight_bold = weight(ctx, j),
            "ui_font" => self.ui_font = ctx.nonempty_str(key, j),
            "terminal_padding" => self.terminal_padding = ctx.pad(key, j),
            "terminal_opacity" => self.terminal_opacity = ctx.clamped(key, j, 0.0, 1.0),
            "terminal_line_height" => self.terminal_line_height = ctx.clamped(key, j, 0.8, 2.0),
            "terminal_cell_width" => self.terminal_cell_width = ctx.clamped(key, j, 0.8, 2.0),
            "terminal_scroll_speed" => self.terminal_scroll_speed = ctx.clamped(key, j, 0.1, 5.0),
            _ => unreachable!("not a look key: {key}"),
        }
    }

    pub fn color(&self, token: &str) -> Option<&ColorRef> {
        self.colors.iter().find(|(k, _)| k == token).map(|(_, c)| c)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: Option<String>,
    pub kind: NodeKind,
    pub children: Vec<Node>,
    pub size: Option<Size>,
    pub min: Option<f32>,
    pub max: Option<f32>,
    pub hidden: bool,
    pub background: Option<Background>,
    pub border: Option<Border>,
    pub radius: Option<f32>,
    pub shadow: Option<ShadowSize>,
    /// `focus.border`: drawn while the focused pane is inside.
    pub focus: Option<Border>,
    pub corners: Option<CornerCut>,
    /// [vertical, horizontal] px.
    pub padding: Option<[f32; 2]>,
    pub gap: Option<f32>,
    pub divider: Option<Divider>,
    /// row/column; `None` = default true. Not inherited.
    pub resizable: Option<bool>,
    /// `None` = inherit (default true).
    pub movable: Option<bool>,
    pub floating: Vec<Floating>,
    pub window_drag: bool,
    /// stack: the shown child's id.
    pub active: Option<String>,
    /// stack: a header mod name or `"tabs"`.
    pub header: Option<String>,
    pub content: Option<Content>,
    pub look: Look,
    pub extra: Map<String, Value>,
    /// Line of the node's `{`.
    pub line: u32,
}

impl Node {
    fn new(kind: NodeKind, line: u32) -> Node {
        Node {
            id: None,
            kind,
            children: Vec::new(),
            size: None,
            min: None,
            max: None,
            hidden: false,
            background: None,
            border: None,
            radius: None,
            shadow: None,
            focus: None,
            corners: None,
            padding: None,
            gap: None,
            divider: None,
            resizable: None,
            movable: None,
            floating: Vec::new(),
            window_drag: false,
            active: None,
            header: None,
            content: None,
            look: Look::default(),
            extra: Map::new(),
            line,
        }
    }

    /// Depth-first search by id (this node included).
    pub fn find(&self, id: &str) -> Option<&Node> {
        if self.id.as_deref() == Some(id) {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(id))
    }

    /// Every node, depth-first, pre-order.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        f(self);
        for c in &self.children {
            c.walk(f);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    Switch {
        default: bool,
    },
    Choice {
        default: String,
        choices: Vec<OptionChoice>,
    },
}

/// One `set` entry: for option value `value`, patch these node ids (in file order).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionSet {
    /// `on`/`off` for a switch, a declared value for a choice.
    pub value: String,
    pub patches: Vec<(String, Map<String, Value>)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutOption {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: OptionKind,
    pub set: Vec<OptionSet>,
    pub extra: Map<String, Value>,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClonedFrom {
    pub name: String,
    pub version: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// The tree; the root's `look` is the layout's look.
    pub root: Node,
    /// `"none"` hides the system title bar; other values are kept as given (warned).
    pub titlebar: Option<String>,
    pub traffic_lights: Option<[f32; 2]>,
    pub window_blur: bool,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub terminal_menu: Option<String>,
    pub link_handlers: Vec<String>,
    pub toast: Option<String>,
    /// File order (Settings shows them in this order).
    pub options: Vec<LayoutOption>,
    pub cloned_from: Option<ClonedFrom>,
}

impl Layout {
    pub fn look(&self) -> &Look {
        &self.root.look
    }
    pub fn find(&self, id: &str) -> Option<&Node> {
        self.root.find(id)
    }
    pub fn option(&self, key: &str) -> Option<&LayoutOption> {
        self.options.iter().find(|o| o.key == key)
    }
}

const ROOT_ONLY: &[&str] = &[
    "titlebar",
    "traffic_lights",
    "window_blur",
    "title",
    "preview",
    "terminal_menu",
    "link_handlers",
    "toast",
    "options",
    "cloned_from",
];

pub fn parse(file: &str, text: &str) -> ParseResult<Layout> {
    parse_doc(file, text, |ctx, doc| {
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut root_obj = ctx.obj("layout", doc, "node")?;
        root_obj.meta();
        let mut l = Layout {
            root: Node::new(NodeKind::Block, doc.line),
            titlebar: None,
            traffic_lights: None,
            window_blur: false,
            title: None,
            preview: None,
            terminal_menu: None,
            link_handlers: Vec::new(),
            toast: None,
            options: Vec::new(),
            cloned_from: None,
        };
        if let Some(j) = root_obj.take("titlebar") {
            l.titlebar = ctx.str("titlebar", j);
            if l.titlebar.as_deref().is_some_and(|t| t != "none") {
                ctx.warn(
                    j.line,
                    "\"titlebar\": only \"none\" is known (kept, ignored)",
                );
            }
        }
        l.traffic_lights = root_obj
            .take("traffic_lights")
            .and_then(|j| pair_any(ctx, "traffic_lights", j));
        l.window_blur = root_obj
            .take("window_blur")
            .and_then(|j| ctx.bool("window_blur", j))
            .unwrap_or(false);
        l.title = root_obj.take("title").and_then(|j| ctx.str("title", j));
        l.preview = root_obj
            .take("preview")
            .and_then(|j| ctx.nonempty_str("preview", j));
        l.terminal_menu = root_obj
            .take("terminal_menu")
            .and_then(|j| ctx.nonempty_str("terminal_menu", j));
        l.link_handlers = root_obj
            .take("link_handlers")
            .and_then(|j| ctx.str_list("link_handlers", j))
            .unwrap_or_default();
        l.toast = root_obj
            .take("toast")
            .and_then(|j| ctx.nonempty_str("toast", j));
        if let Some(j) = root_obj.take("cloned_from") {
            if let Some(mut o) = ctx.obj("cloned_from", j, "cloned_from") {
                if !o.has("name") {
                    ctx.error(j.line, "\"cloned_from\" needs \"name\"");
                }
                let name = o.take("name").and_then(|v| ctx.str("name", v));
                let version = o.take("version").map(J::to_value);
                o.finish(ctx);
                l.cloned_from = name.map(|name| ClonedFrom { name, version });
            }
        }
        let options_j = root_obj.take("options");
        let root = node(ctx, doc, root_obj, true, &mut ids)?;
        l.root = root;
        if let Some(j) = options_j {
            l.options = options(ctx, j, &l.root, &ids);
        }
        Some(l)
    })
}

/// `[x, y]` (any numbers).
fn pair_any(ctx: &mut Ctx, key: &str, j: &J) -> Option<[f32; 2]> {
    match j.as_array() {
        Some([a, b]) => Some([ctx.num(key, a)?, ctx.num(key, b)?]),
        _ => {
            ctx.expect(key, j, "[x, y]");
            None
        }
    }
}

fn positive(ctx: &mut Ctx, key: &str, j: &J) -> Option<f32> {
    let n = ctx.num(key, j)?;
    if n <= 0.0 {
        ctx.error(j.line, format!("{key:?}: must be > 0, got {n}"));
        return None;
    }
    Some(n)
}

fn node(
    ctx: &mut Ctx,
    j: &J,
    mut o: Obj,
    is_root: bool,
    ids: &mut HashMap<String, u32>,
) -> Option<Node> {
    let kind = match o.take("type") {
        None => {
            ctx.error(j.line, "node needs \"type\" (block, row, column or stack)");
            None
        }
        Some(t) => match ctx.choice("type", t, &["block", "row", "column", "stack"]) {
            Some("block") => Some(NodeKind::Block),
            Some("row") => Some(NodeKind::Row),
            Some("column") => Some(NodeKind::Column),
            Some("stack") => Some(NodeKind::Stack),
            _ => None,
        },
    };
    let mut n = Node::new(kind.unwrap_or(NodeKind::Block), j.line);
    if let Some(v) = o.take("id") {
        if let Some(id) = ctx.nonempty_str("id", v) {
            if let Some(first) = ids.get(&id) {
                ctx.error(
                    v.line,
                    format!("duplicate node id {id:?} (first on line {first})"),
                );
            } else {
                ids.insert(id.clone(), v.line);
            }
            n.id = Some(id);
        }
    }
    for key in NODE_FIELDS {
        if let Some(v) = o.take(key) {
            node_field(ctx, &mut n, key, v);
        }
    }
    n.movable = o.take("movable").and_then(|v| ctx.bool("movable", v));
    n.window_drag = o
        .take("window_drag")
        .and_then(|v| ctx.bool("window_drag", v))
        .unwrap_or(false);
    n.active = o.take("active").and_then(|v| ctx.nonempty_str("active", v));
    n.header = o.take("header").and_then(|v| ctx.nonempty_str("header", v));
    n.look = Look::take_from(ctx, &mut o);
    if let Some(v) = o.take("floating") {
        match v.as_array() {
            Some(items) => {
                n.floating = items.iter().filter_map(|f| floating(ctx, f, ids)).collect()
            }
            None => ctx.expect("floating", v, "an array of floating blocks"),
        }
    }
    let content_j = o.take("content");
    let children_j = o.take("children");
    if !is_root {
        for key in ROOT_ONLY {
            if o.has(key) {
                let line = o.key_line(key);
                o.take(key);
                ctx.warn(
                    line,
                    format!("{key:?} only counts on the root node (ignored)"),
                );
            }
        }
    }
    n.extra = o.finish(ctx);

    if let Some(v) = content_j {
        if n.kind == NodeKind::Block {
            n.content = content(ctx, v);
        } else {
            ctx.warn(v.line, "\"content\" only counts on a block (ignored)");
        }
    }
    if let Some(v) = children_j {
        match v.as_array() {
            Some(items) => {
                let kids: Vec<Node> = items
                    .iter()
                    .filter_map(|c| {
                        let co = ctx.obj("children", c, "node")?;
                        node(ctx, c, co, false, ids)
                    })
                    .collect();
                if n.kind == NodeKind::Block {
                    ctx.warn(v.line, "a block has no children (ignored)");
                } else {
                    n.children = kids;
                }
            }
            None => ctx.expect("children", v, "an array of nodes"),
        }
    }
    if n.kind == NodeKind::Stack {
        if let Some(a) = &n.active {
            if !n.children.iter().any(|c| c.id.as_deref() == Some(a)) {
                let line = n.line;
                ctx.warn(
                    line,
                    format!("stack \"active\": no child has id {a:?} (the first child shows)"),
                );
            }
        }
    }
    if let (Some(lo), Some(hi)) = (n.min, n.max) {
        if lo > hi {
            ctx.warn(n.line, format!("\"min\" {lo} is larger than \"max\" {hi}"));
        }
    }
    kind?;
    Some(n)
}

/// Node keys handled by [`node_field`]; option patches may set these (plus the look metrics).
const NODE_FIELDS: &[&str] = &[
    "size",
    "min",
    "max",
    "hidden",
    "background",
    "border",
    "radius",
    "shadow",
    "focus",
    "corners",
    "padding",
    "gap",
    "divider",
    "resizable",
];

fn node_field(ctx: &mut Ctx, n: &mut Node, key: &str, v: &J) {
    match key {
        "size" => n.size = size(ctx, v),
        "min" => n.min = ctx.px(key, v),
        "max" => n.max = ctx.px(key, v),
        "hidden" => n.hidden = ctx.bool(key, v).unwrap_or(false),
        "background" => n.background = background(ctx, v),
        "border" => n.border = border(ctx, key, v),
        "radius" => n.radius = ctx.px(key, v),
        "shadow" => {
            n.shadow = match ctx.choice(key, v, &["sm", "md", "lg"]) {
                Some("sm") => Some(ShadowSize::Sm),
                Some("md") => Some(ShadowSize::Md),
                Some("lg") => Some(ShadowSize::Lg),
                _ => None,
            }
        }
        "focus" => {
            if let Some(mut o) = ctx.obj(key, v, "focus") {
                n.focus = o.take("border").and_then(|b| border(ctx, "border", b));
                o.finish(ctx);
            }
        }
        "corners" => n.corners = corners(ctx, v),
        "padding" => n.padding = ctx.pad(key, v),
        "gap" => n.gap = ctx.px(key, v),
        "divider" => n.divider = divider(ctx, v),
        "resizable" => n.resizable = ctx.bool(key, v),
        _ => unreachable!("not a node field: {key}"),
    }
}

fn size(ctx: &mut Ctx, j: &J) -> Option<Size> {
    let mut o = ctx.obj("size", j, "size")?;
    let px = o.take("px");
    let weight = o.take("weight");
    o.finish(ctx);
    match (px, weight) {
        (Some(p), None) => ctx.px("px", p).map(Size::Px),
        (None, Some(w)) => positive(ctx, "weight", w).map(Size::Weight),
        _ => {
            ctx.error(
                j.line,
                "\"size\": give exactly one of {\"px\": n} or {\"weight\": n}",
            );
            None
        }
    }
}

fn background(ctx: &mut Ctx, j: &J) -> Option<Background> {
    if j.as_str().is_some() {
        return ctx.color_ref("background", j).map(Background::Color);
    }
    if j.members().is_none() {
        ctx.expect(
            "background",
            j,
            "a color, {\"gradient\", \"angle\"} or {\"image\", \"fit\"}",
        );
        return None;
    }
    let mut o = ctx.obj("background", j, "background")?;
    let out = if let Some(g) = o.take("gradient") {
        let angle = o.take("angle").and_then(|a| ctx.num("angle", a));
        let colors = match g.as_array() {
            Some(items) if items.len() >= 2 => {
                let cs: Vec<Option<ColorRef>> =
                    items.iter().map(|c| ctx.color_ref("gradient", c)).collect();
                cs.into_iter().collect::<Option<Vec<_>>>()
            }
            Some(items) => {
                ctx.error(
                    g.line,
                    format!("\"gradient\": needs at least 2 colors, got {}", items.len()),
                );
                None
            }
            None => {
                ctx.expect("gradient", g, "an array of colors");
                None
            }
        };
        colors.map(|colors| Background::Gradient {
            colors,
            angle: angle.unwrap_or(DEFAULT_GRADIENT_ANGLE),
        })
    } else if let Some(i) = o.take("image") {
        let path = ctx.nonempty_str("image", i);
        let fit = match o.take("fit") {
            Some(f) => match ctx.choice("fit", f, &["cover", "contain"]) {
                Some("contain") => Some(Fit::Contain),
                Some(_) => Some(Fit::Cover),
                None => None,
            },
            None => Some(Fit::Cover),
        };
        match (path, fit) {
            (Some(path), Some(fit)) => Some(Background::Image { path, fit }),
            _ => None,
        }
    } else {
        ctx.error(
            j.line,
            "\"background\" object needs \"gradient\" or \"image\"",
        );
        None
    };
    o.finish(ctx);
    out
}

fn border(ctx: &mut Ctx, key: &str, j: &J) -> Option<Border> {
    let mut o = ctx.obj(key, j, "border")?;
    let width = o.take("width").and_then(|v| ctx.px("width", v));
    let color = o.take("color").and_then(|v| ctx.color_ref("color", v));
    if !o.has("width") || !o.has("color") {
        ctx.error(j.line, format!("{key:?} needs \"width\" and \"color\""));
    }
    o.finish(ctx);
    Some(Border {
        width: width?,
        color: color?,
    })
}

fn divider(ctx: &mut Ctx, j: &J) -> Option<Divider> {
    let mut o = ctx.obj("divider", j, "divider")?;
    let width = o.take("width").and_then(|v| ctx.px("width", v));
    let color = o.take("color").and_then(|v| ctx.color_ref("color", v));
    let hover = o.take("hover").and_then(|v| ctx.color_ref("hover", v));
    let active = o.take("active").and_then(|v| ctx.color_ref("active", v));
    if !o.has("width") || !o.has("color") {
        ctx.error(j.line, "\"divider\" needs \"width\" and \"color\"");
    }
    o.finish(ctx);
    Some(Divider {
        width: width?,
        color: color?,
        hover,
        active,
    })
}

fn corners(ctx: &mut Ctx, j: &J) -> Option<CornerCut> {
    let mut o = ctx.obj("corners", j, "corners")?;
    let radii = match o.take("radii") {
        Some(r) => match r.as_array() {
            Some([a, b, c, d]) => {
                let v = [
                    ctx.px("radii", a),
                    ctx.px("radii", b),
                    ctx.px("radii", c),
                    ctx.px("radii", d),
                ];
                match v {
                    [Some(a), Some(b), Some(c), Some(d)] => Some([a, b, c, d]),
                    _ => None,
                }
            }
            _ => {
                ctx.expect("radii", r, "[tl, tr, br, bl] (four numbers)");
                None
            }
        },
        None => {
            ctx.error(j.line, "\"corners\" needs \"radii\"");
            None
        }
    };
    let outside = match o.take("outside") {
        Some(c) => ctx.color_ref("outside", c),
        None => {
            ctx.error(
                j.line,
                "\"corners\" needs \"outside\" (the color behind the cut)",
            );
            None
        }
    };
    o.finish(ctx);
    Some(CornerCut {
        radii: radii?,
        outside: outside?,
    })
}

fn mod_ref(ctx: &mut Ctx, o: &mut Obj, line: u32) -> Option<ModRef> {
    let name = match o.take("mod") {
        Some(m) => ctx.nonempty_str("mod", m),
        None => {
            ctx.error(line, "needs \"mod\"");
            None
        }
    };
    let props = match o.take("props") {
        Some(p) => object_value(ctx, "props", p),
        None => Some(Map::new()),
    };
    Some(ModRef {
        name: name?,
        props: props?,
    })
}

fn content(ctx: &mut Ctx, j: &J) -> Option<Content> {
    let mut o = ctx.obj("content", j, "content")?;
    let which: Vec<&str> = ["mod", "terminal", "agent", "tab"]
        .into_iter()
        .filter(|k| o.has(k))
        .collect();
    if which.len() != 1 {
        ctx.error(
            j.line,
            format!(
                "\"content\" needs exactly one of \"mod\", \"terminal\", \"agent\", \"tab\" (got {})",
                if which.is_empty() { "none".to_string() } else { which.join(", ") }
            ),
        );
        o.finish(ctx);
        return None;
    }
    let out = match which[0] {
        "mod" => mod_ref(ctx, &mut o, j.line).map(Content::Mod),
        "terminal" => o
            .take("terminal")
            .and_then(|v| ctx.nonempty_str("terminal", v))
            .map(Content::Terminal),
        "agent" => {
            let v = o.take("agent").expect("present");
            let a = ctx.nonempty_str("agent", v);
            if a.as_deref().is_some_and(|a| a != "focused") {
                ctx.warn(v.line, "\"agent\": only \"focused\" is known");
            }
            a.map(Content::Agent)
        }
        _ => {
            let v = o.take("tab").expect("present");
            let tab = ctx.nonempty_str("tab", v);
            if tab.as_deref().is_some_and(|t| t != "active") {
                ctx.warn(v.line, "\"tab\": only \"active\" is known");
            }
            let pane = o.take("pane").and_then(|p| pane_style(ctx, p));
            tab.map(|tab| Content::Tab {
                tab,
                pane: pane.map(Box::new),
            })
        }
    };
    o.finish(ctx);
    out
}

const PANE_FIELDS: &[&str] = &[
    "gap",
    "radius",
    "background",
    "border",
    "focus",
    "focus_lone",
    "lone",
    "veil",
    "corners",
];

fn pane_field(ctx: &mut Ctx, p: &mut PaneStyle, key: &str, v: &J) {
    match key {
        "gap" => p.gap = ctx.px(key, v),
        "radius" => p.radius = ctx.px(key, v),
        "background" => p.background = ctx.color_ref(key, v),
        "border" => p.border = border(ctx, key, v),
        "focus" => p.focus = border(ctx, key, v),
        "focus_lone" => p.focus_lone = ctx.bool(key, v).unwrap_or(true),
        "lone" => p.lone = ctx.bool(key, v).unwrap_or(false),
        "veil" => {
            p.veil = ctx.num(key, v).and_then(|x| {
                if (0.0..=1.0).contains(&x) {
                    Some(x)
                } else {
                    ctx.error(v.line, format!("\"veil\": must be 0..1, got {x}"));
                    None
                }
            })
        }
        "corners" => p.corners = corners(ctx, v),
        _ => unreachable!("not a pane field: {key}"),
    }
}

fn pane_style(ctx: &mut Ctx, j: &J) -> Option<PaneStyle> {
    let mut o = ctx.obj("pane", j, "pane")?;
    let mut p = PaneStyle::default();
    for key in PANE_FIELDS {
        if let Some(v) = o.take(key) {
            pane_field(ctx, &mut p, key, v);
        }
    }
    p.header = o.take("header").and_then(|h| pane_header(ctx, h));
    p.extra = o.finish(ctx);
    Some(p)
}

const HEADER_LOOK: &[&str] = &["height", "position", "reveal", "program_background"];

fn header_field(ctx: &mut Ctx, h: &mut PaneHeader, key: &str, v: &J) {
    match key {
        "height" => h.height = ctx.px(key, v),
        "position" => {
            h.position = match ctx.choice(key, v, &["top", "bottom"]) {
                Some("bottom") => HeaderPosition::Bottom,
                _ => HeaderPosition::Top,
            }
        }
        "reveal" => {
            h.reveal = match ctx.choice(key, v, &["always", "hover"]) {
                Some("hover") => Reveal::Hover,
                _ => Reveal::Always,
            }
        }
        "program_background" => h.program_background = ctx.bool(key, v).unwrap_or(false),
        _ => unreachable!("not a header field: {key}"),
    }
}

fn pane_header(ctx: &mut Ctx, j: &J) -> Option<PaneHeader> {
    let mut o = ctx.obj("header", j, "pane header")?;
    let content = match o.take("content") {
        Some(c) => ctx.obj("content", c, "header content").and_then(|mut co| {
            let r = mod_ref(ctx, &mut co, c.line);
            co.finish(ctx);
            r
        }),
        None => {
            ctx.error(j.line, "pane \"header\" needs \"content\": {\"mod\": ...}");
            None
        }
    };
    let mut h = PaneHeader {
        content: ModRef {
            name: String::new(),
            props: Map::new(),
        },
        height: None,
        position: HeaderPosition::Top,
        reveal: Reveal::Always,
        program_background: false,
        extra: Map::new(),
    };
    for key in HEADER_LOOK {
        if let Some(v) = o.take(key) {
            header_field(ctx, &mut h, key, v);
        }
    }
    h.extra = o.finish(ctx);
    h.content = content?;
    Some(h)
}

fn floating(ctx: &mut Ctx, j: &J, ids: &mut HashMap<String, u32>) -> Option<Floating> {
    let mut o = ctx.obj("floating", j, "floating block")?;
    let id = o.take("id").and_then(|v| ctx.nonempty_str("id", v));
    if let (Some(id), Some(v)) = (&id, j.get("id")) {
        if let Some(first) = ids.get(id) {
            ctx.error(
                v.line,
                format!("duplicate node id {id:?} (first on line {first})"),
            );
        } else {
            ids.insert(id.clone(), v.line);
        }
    }
    let content = match o.take("content") {
        Some(c) => ctx
            .obj("content", c, "floating content")
            .and_then(|mut co| {
                let r = mod_ref(ctx, &mut co, c.line);
                co.finish(ctx);
                r
            }),
        None => {
            ctx.error(j.line, "floating block needs \"content\": {\"mod\": ...}");
            None
        }
    };
    let edge = match o.take("edge") {
        Some(v) => match ctx.choice("edge", v, &["top", "right", "bottom", "left"]) {
            Some("top") => Some(Edge::Top),
            Some("right") => Some(Edge::Right),
            Some("left") => Some(Edge::Left),
            Some(_) => Some(Edge::Bottom),
            None => None,
        },
        None => Some(Edge::Bottom),
    };
    let align = match o.take("align") {
        Some(v) => match ctx.choice("align", v, &["start", "center", "end"]) {
            Some("start") => Some(Align::Start),
            Some("end") => Some(Align::End),
            Some(_) => Some(Align::Center),
            None => None,
        },
        None => Some(Align::Center),
    };
    let peek = o.take("peek").and_then(|v| ctx.px("peek", v));
    if peek.is_some() && matches!(edge, Some(Edge::Top | Edge::Bottom)) {
        ctx.warn(
            o.key_line("peek"),
            "\"peek\" only works on the left and right edges (ignored)",
        );
    }
    let extra = o.finish(ctx);
    Some(Floating {
        id,
        content: content?,
        edge: edge?,
        align: align?,
        peek,
        extra,
        line: j.line,
    })
}

// ---------------------------------------------------------------- options

fn option_key_ok(k: &str) -> bool {
    let mut b = k.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == b'_')
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        && k != "__proto__"
}

fn options(ctx: &mut Ctx, j: &J, root: &Node, ids: &HashMap<String, u32>) -> Vec<LayoutOption> {
    let Some(members) = j.members() else {
        ctx.expect("options", j, "an object of options");
        return Vec::new();
    };
    let mut out: Vec<LayoutOption> = Vec::new();
    for m in members {
        if !option_key_ok(&m.key) {
            ctx.error(
                m.line,
                format!(
                    "option key {:?} must match ^[a-z_][a-z0-9_]*$ (and not be __proto__)",
                    m.key
                ),
            );
            continue;
        }
        if let Some(opt) = option(ctx, m, root, ids) {
            out.retain(|o| o.key != opt.key);
            out.push(opt);
        }
    }
    out
}

fn option(
    ctx: &mut Ctx,
    m: &Member,
    root: &Node,
    ids: &HashMap<String, u32>,
) -> Option<LayoutOption> {
    let j = &m.value;
    let mut o = ctx.obj(&m.key, j, "option")?;
    let kind_s = match o.take("kind") {
        Some(k) => ctx.str("kind", k)?,
        None => {
            ctx.error(j.line, format!("option {:?} needs \"kind\"", m.key));
            return None;
        }
    };
    if kind_s != "switch" && kind_s != "choice" {
        ctx.warn(
            o.key_line("kind"),
            format!("option {:?}: unknown kind {kind_s:?} (skipped)", m.key),
        );
        return None;
    }
    let label = match o.take("label") {
        Some(l) => ctx.nonempty_str("label", l),
        None => {
            ctx.error(
                j.line,
                format!("option {:?} needs a nonempty \"label\"", m.key),
            );
            None
        }
    };
    let description = o
        .take("description")
        .and_then(|d| ctx.str("description", d));
    let default_j = o.take("default");
    let kind = if kind_s == "switch" {
        match default_j {
            Some(d) => ctx
                .bool("default", d)
                .map(|default| OptionKind::Switch { default }),
            None => {
                ctx.error(
                    j.line,
                    format!("option {:?} needs a boolean \"default\"", m.key),
                );
                None
            }
        }
    } else {
        choice_kind(ctx, &m.key, j, &mut o, default_j)
    };
    let set_j = o.take("set");
    let extra = o.finish(ctx);
    let kind = kind?;
    let set = match set_j {
        Some(s) => option_set(ctx, &m.key, s, &kind, root, ids),
        None => Vec::new(),
    };
    Some(LayoutOption {
        key: m.key.clone(),
        label: label?,
        description,
        kind,
        set,
        extra,
        line: m.line,
    })
}

fn choice_kind(
    ctx: &mut Ctx,
    key: &str,
    j: &J,
    o: &mut Obj,
    default_j: Option<&J>,
) -> Option<OptionKind> {
    let Some(cj) = o.take("choices") else {
        ctx.error(j.line, format!("option {key:?} needs \"choices\""));
        return None;
    };
    let Some(items) = cj.as_array() else {
        ctx.expect("choices", cj, "an array of {value, label}");
        return None;
    };
    let mut choices: Vec<OptionChoice> = Vec::new();
    let mut ok = true;
    for item in items {
        let Some(mut co) = ctx.obj("choices", item, "choice") else {
            ok = false;
            continue;
        };
        let value = match co.take("value") {
            Some(v) => ctx.nonempty_str("value", v),
            None => {
                ctx.error(item.line, "choice needs a nonempty string \"value\"");
                None
            }
        };
        let label = match co.take("label") {
            Some(v) => ctx.nonempty_str("label", v),
            None => {
                ctx.error(item.line, "choice needs a nonempty \"label\"");
                None
            }
        };
        co.finish(ctx);
        match (value, label) {
            (Some(value), Some(label)) => {
                if choices.iter().any(|c| c.value == value) {
                    ctx.error(
                        item.line,
                        format!("option {key:?}: duplicate choice value {value:?}"),
                    );
                    ok = false;
                } else {
                    choices.push(OptionChoice { value, label });
                }
            }
            _ => ok = false,
        }
    }
    if ok && !(2..=6).contains(&choices.len()) {
        ctx.error(
            cj.line,
            format!(
                "option {key:?}: needs 2 to 6 choices, got {}",
                choices.len()
            ),
        );
        ok = false;
    }
    let default = match default_j {
        Some(d) => ctx.str("default", d),
        None => {
            ctx.error(j.line, format!("option {key:?} needs a \"default\""));
            None
        }
    }?;
    if ok && !choices.iter().any(|c| c.value == default) {
        let line = default_j.map_or(j.line, |d| d.line);
        ctx.error(
            line,
            format!("option {key:?}: default {default:?} is not one of its choices"),
        );
        ok = false;
    }
    ok.then_some(OptionKind::Choice { default, choices })
}

fn option_set(
    ctx: &mut Ctx,
    key: &str,
    j: &J,
    kind: &OptionKind,
    root: &Node,
    ids: &HashMap<String, u32>,
) -> Vec<OptionSet> {
    let Some(values) = j.members() else {
        ctx.expect("set", j, "an object of {value: {node id: patch}}");
        return Vec::new();
    };
    let declared: Vec<String> = match kind {
        OptionKind::Switch { .. } => vec!["on".into(), "off".into()],
        OptionKind::Choice { choices, .. } => choices.iter().map(|c| c.value.clone()).collect(),
    };
    let mut out: Vec<OptionSet> = Vec::new();
    for vm in values {
        if !declared.contains(&vm.key) {
            ctx.error(
                vm.line,
                format!(
                    "option {key:?}: \"set\" value {:?} is not declared ({})",
                    vm.key,
                    declared.join(", ")
                ),
            );
            continue;
        }
        let Some(nodes) = vm.value.members() else {
            ctx.expect(&vm.key, &vm.value, "an object of {node id: patch}");
            continue;
        };
        let mut patches = Vec::new();
        for nm in nodes {
            if !ids.contains_key(&nm.key) {
                ctx.error(
                    nm.line,
                    format!("option {key:?}: unknown node id {:?}", nm.key),
                );
                continue;
            }
            let target = root.find(&nm.key);
            if let Some(p) = patch(ctx, key, nm, target) {
                patches.push((nm.key.clone(), p));
            }
        }
        out.retain(|s| s.value != vm.key);
        out.push(OptionSet {
            value: vm.key.clone(),
            patches,
        });
    }
    out
}

const PATCH_LOOK: &[&str] = &[
    "font",
    "font_size",
    "font_weight",
    "font_weight_bold",
    "ui_font",
    "terminal_padding",
    "terminal_opacity",
    "terminal_line_height",
    "terminal_cell_width",
    "terminal_scroll_speed",
];

/// Validates one node patch; returns it as JSON.
fn patch(
    ctx: &mut Ctx,
    opt: &str,
    nm: &Member,
    target: Option<&Node>,
) -> Option<Map<String, Value>> {
    let Some(fields) = nm.value.members() else {
        ctx.expect(&nm.key, &nm.value, "an object of fields");
        return None;
    };
    let mut scratch = Node::new(NodeKind::Block, nm.line);
    let mut ok = true;
    for f in fields {
        let k = f.key.as_str();
        if f.value.is_null() {
            if k == "content" || !(NODE_FIELDS.contains(&k) || PATCH_LOOK.contains(&k)) {
                ctx.error(f.line, format!("option {opt:?}: {k:?} cannot be cleared"));
                ok = false;
            }
            continue;
        }
        if NODE_FIELDS.contains(&k) {
            node_field(ctx, &mut scratch, k, &f.value);
        } else if PATCH_LOOK.contains(&k) {
            scratch.look.set(ctx, k, &f.value);
        } else if k == "content" {
            ok &= pane_patch(ctx, opt, &nm.key, &f.value, target);
        } else {
            let why = match k {
                "theme" | "colors" => "theme changes",
                "type" | "id" | "children" | "floating" | "active" => "structure changes",
                _ => "unknown field",
            };
            ctx.error(
                f.line,
                format!("option {opt:?}: {k:?} cannot be set by an option ({why})"),
            );
            ok = false;
        }
    }
    ok.then(|| match nm.value.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    })
}

/// `content` in a patch: only `{ "pane": { look fields, header: { look fields } } }` of an existing tab block.
fn pane_patch(ctx: &mut Ctx, opt: &str, id: &str, j: &J, target: Option<&Node>) -> bool {
    let is_tab = matches!(
        target.and_then(|n| n.content.as_ref()),
        Some(Content::Tab { pane: Some(_), .. })
    );
    let only_pane = j
        .members()
        .is_some_and(|m| m.iter().all(|f| f.key == "pane"));
    if !is_tab || !only_pane {
        ctx.error(
            j.line,
            format!("option {opt:?}: node {id:?}: only the look of an existing tab block's \"content.pane\" can change"),
        );
        return false;
    }
    let mut ok = true;
    for pj in j.members().into_iter().flatten().map(|m| &m.value) {
        let Some(fields) = pj.members() else {
            ctx.expect("pane", pj, "an object");
            return false;
        };
        let mut scratch = PaneStyle::default();
        for f in fields {
            let k = f.key.as_str();
            if PANE_FIELDS.contains(&k) {
                if !f.value.is_null() {
                    pane_field(ctx, &mut scratch, k, &f.value);
                }
            } else if k == "header" {
                let has_header = match target.and_then(|n| n.content.as_ref()) {
                    Some(Content::Tab { pane: Some(p), .. }) => p.header.is_some(),
                    _ => false,
                };
                let Some(hf) = f.value.members().filter(|_| has_header) else {
                    ctx.error(
                        f.line,
                        format!("option {opt:?}: only an existing pane header's look can change"),
                    );
                    ok = false;
                    continue;
                };
                let mut h = PaneHeader {
                    content: ModRef {
                        name: String::new(),
                        props: Map::new(),
                    },
                    height: None,
                    position: HeaderPosition::Top,
                    reveal: Reveal::Always,
                    program_background: false,
                    extra: Map::new(),
                };
                for x in hf {
                    if HEADER_LOOK.contains(&x.key.as_str()) {
                        if !x.value.is_null() {
                            header_field(ctx, &mut h, &x.key, &x.value);
                        }
                    } else {
                        ctx.error(
                            x.line,
                            format!(
                                "option {opt:?}: pane header {:?} cannot be set by an option",
                                x.key
                            ),
                        );
                        ok = false;
                    }
                }
            } else {
                ctx.error(
                    f.line,
                    format!("option {opt:?}: pane {k:?} cannot be set by an option"),
                );
                ok = false;
            }
        }
    }
    ok
}
