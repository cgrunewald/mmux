//! Parsed layout + window size → [`Frames`] via taffy (flexbox).
//!
//! Decisions (the docs leave these open; AG:182-656, INVENTORY §1.2 / §7.10):
//! - Sizes: `{px}` = flex basis px (shrinks only when px siblings overflow, never below `min`); `{weight}` and no
//!   size (= weight 1) share what px siblings, gaps and dividers leave. `min`/`max` clamp along the parent's axis.
//!   Every length (px, min, max, padding, gap, border, divider, pane header/gap) is multiplied by `Env::zoom`.
//! - A node's `border` takes layout space (content is inset by it, then by `padding`). With a `focus` border the
//!   inset is the wider of the two, so the content never moves when focus changes.
//! - `divider` sits in its own strip between visible children: spacing = `gap` + `divider.width`, line centred.
//!   A boundary is draggable unless the row/column says `resizable: false`; its hit strip is ≥ [`DIVIDER_HIT`] px.
//! - Hidden nodes are left out entirely (no gap). A stack lays out only its active child (saved click, else
//!   `active`, else the first child); a stack `header` takes a [`STACK_HEADER_H`] px strip above it.
//! - `titlebar: "none"` → traffic lights at `traffic_lights` (default [12, 16]); they occupy
//!   [`TRAFFIC_LIGHTS_SIZE`] from there. Without `traffic_lights` they are hidden until hovered
//!   (`crate::lights_hidden`). `window_drag` nodes' rects become drag regions.
//! - Pane frames (`{tab:"active", pane}`): framed when split, or `lone: true`. Unframed = the pane fills the
//!   block bare (no paint, no header). Framed: `background`, `radius`, `border` (`focus` replaces it while
//!   the pane has the keyboard, unless `focus_lone: false` and the tab has one pane or is zoomed), `gap` between
//!   panes, `header` (default [`PANE_HEADER_H`] px) inside the border at `top`/`bottom`; `reveal: "hover"` lays
//!   the header over the terminal (no resize) and marks it visible only on the hovered pane. `veil` dims every
//!   pane but the focused one with the theme `background` when split and not zoomed.
//! - `Slot::Pane` rect = the pane body (inside border, outside header); `padding` = `terminal_padding` `[v, h]`
//!   (the grid inset rect is [`PaneFrame::grid`]); `opacity` = `terminal_opacity`.
//! - Floating blocks: anchored 12 px inside their node at `edge`/`align` (saved spot wins), sized from
//!   `Env::floating_sizes` (the mod's content size; default 0×0) plus 5 px above and below. `peek` (left/right):
//!   only `peek` px show at the node edge until hovered. Frame paint: theme `background`, 1 px `border`, radius 8,
//!   `md` shadow.
//! - Not done here: `corners` cuts (container and pane), `program_background`, layout option `set` patches.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use taffy::prelude::{
    AvailableSpace, Dimension, Display, FlexDirection, LengthPercentage, LengthPercentageAuto,
    NodeId, Style, TaffyTree,
};

use super::builtin::is_builtin;
use super::tree::{node_at, node_key, LayoutState, PaneNode, PaneTree, SplitAxis};
use crate::formats::layout::{
    Align, Background, Border, Content, Edge, Fit, HeaderPosition, Layout, ModRef, Node, NodeKind,
    PaneStyle, Reveal, ShadowSize, Size,
};
use crate::formats::ColorRef;
use crate::{Corners, Diag, DisplayItem, Frame, ImageFit, Paint, Rect, Rgba, Shadow, Slot};

/// Minimum thickness of a divider's hit strip.
pub const DIVIDER_HIT: f32 = 6.0;
/// Height of a stack's header strip.
pub const STACK_HEADER_H: f32 = 30.0;
/// Pane header height when `header.height` is unset.
pub const PANE_HEADER_H: f32 = 30.0;
/// Traffic lights when `titlebar: "none"` and `traffic_lights` is unset.
pub const DEFAULT_TRAFFIC_LIGHTS: [f32; 2] = [12.0, 16.0];
/// Room the three macOS window buttons take from the traffic-light origin (w, h).
pub const TRAFFIC_LIGHTS_SIZE: (f32, f32) = (52.0, 14.0);
/// Floating blocks sit this far inside their node.
pub const FLOATING_INSET: f32 = 12.0;
/// Space the floating frame adds above and below its content.
pub const FLOATING_PAD_V: f32 = 5.0;

// ------------------------------------------------------------------------------------------------ inputs

/// Theme colors by token name (`chrome`, `border`, `accent`, …). h03 derives the full set; tests use a map.
pub trait Palette {
    fn color(&self, token: &str) -> Option<Rgba>;
}

impl<S: BuildHasher> Palette for HashMap<String, Rgba, S> {
    fn color(&self, token: &str) -> Option<Rgba> {
        self.get(token).copied()
    }
}

impl Palette for BTreeMap<String, Rgba> {
    fn color(&self, token: &str) -> Option<Rgba> {
        self.get(token).copied()
    }
}

/// Everything besides the layout and its clicks that one layout pass reads.
pub struct Env<'a> {
    pub width: f32,
    pub height: f32,
    /// settings.json `zoom`; px values in the layout are at zoom 1.
    pub zoom: f32,
    pub palette: &'a dyn Palette,
    /// The focused session's split tree (for `{tab: "active"}` blocks).
    pub panes: Option<&'a PaneTree>,
    /// Pane under the pointer (pane headers with `reveal: "hover"`).
    pub hovered_pane: Option<&'a str>,
    pub divider_hover: Option<&'a DividerRef>,
    pub divider_active: Option<&'a DividerRef>,
    /// Floating block content sizes (w, h) by floating key (see [`FloatingFrame::key`]).
    pub floating_sizes: Option<&'a BTreeMap<String, (f32, f32)>>,
    /// Floating block under the pointer (a `peek` drawer slides out).
    pub floating_hovered: Option<&'a str>,
    /// Home root: background image paths are relative to it.
    pub home_root: Option<&'a Path>,
    /// settings.json fallbacks when the layout's root look leaves these unset.
    pub terminal_padding: Option<[f32; 2]>,
    pub terminal_opacity: Option<f32>,
}

impl<'a> Env<'a> {
    pub fn new(width: f32, height: f32, palette: &'a dyn Palette) -> Self {
        Env {
            width,
            height,
            zoom: 1.0,
            palette,
            panes: None,
            hovered_pane: None,
            divider_hover: None,
            divider_active: None,
            floating_sizes: None,
            floating_hovered: None,
            home_root: None,
            terminal_padding: None,
            terminal_opacity: None,
        }
    }
    pub fn with_panes(mut self, panes: &'a PaneTree) -> Self {
        self.panes = Some(panes);
        self
    }
}

// ------------------------------------------------------------------------------------------------ outputs

/// A boundary between two visible children of a row/column (original child indexes).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DividerRef {
    pub container: Vec<usize>,
    pub before: usize,
    pub after: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeFrame {
    /// Child indexes from the root (root = `[]`).
    pub path: Vec<usize>,
    /// Saved-clicks key: `id`, else `@path`.
    pub key: String,
    pub id: Option<String>,
    pub kind: NodeKind,
    pub rect: Rect,
    /// Inside border and padding.
    pub content: Rect,
    /// Effective size (saved click, else the file's; `None` = weight 1), at zoom 1.
    pub size: Option<Size>,
    /// Effective limits in window points (zoom applied).
    pub min: Option<f32>,
    pub max: Option<f32>,
}

/// What a block's content rect holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlockContent {
    /// A JS mod: h07 renders it into `rect`.
    Mod {
        name: String,
        props: Map<String, Value>,
    },
    /// A built-in `mmux.*` block (`Slot::Native` emitted).
    Native { name: String },
    /// `{terminal: "t7"}` (`Slot::Pane` emitted with that address).
    Terminal { terminal: String },
    /// `{agent: "focused"}`: the app resolves which terminal.
    Agent { agent: String },
    /// `{tab: "active"}`: see `Frames::panes`.
    Tab,
    /// A stack's header strip: `mod_name: None` = the built-in `"tabs"` strip.
    StackHeader { mod_name: Option<String> },
    /// A block without content.
    Empty,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockFrame {
    pub path: Vec<usize>,
    pub id: Option<String>,
    pub rect: Rect,
    pub content: BlockContent,
    /// Insert the block's own display items before `items[z]` (keeps back-to-front order).
    pub z: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneHeaderFrame {
    pub rect: Rect,
    /// False for `reveal: "hover"` while the pointer is elsewhere.
    pub visible: bool,
    pub content: ModRef,
    pub position: HeaderPosition,
    pub reveal: Reveal,
    pub program_background: bool,
    pub z: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneFrame {
    pub pane: String,
    /// Path of the tab block.
    pub block: Vec<usize>,
    /// Outer frame (border box).
    pub rect: Rect,
    /// The terminal surface (`Slot::Pane` rect).
    pub body: Rect,
    /// `body` inset by `terminal_padding` [v, h].
    pub grid: Rect,
    pub header: Option<PaneHeaderFrame>,
    pub focused: bool,
    pub framed: bool,
    /// The line drawn: (width, color).
    pub border: Option<(f32, Rgba)>,
}

/// A draggable boundary inside the pane split tree (h13 maps drags to mmux resizes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneDivider {
    pub block: Vec<usize>,
    /// Child-index path of the split inside the pane tree.
    pub split: Vec<usize>,
    pub before: usize,
    pub axis: SplitAxis,
    pub hit: Rect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DividerFrame {
    pub at: DividerRef,
    /// The container's direction (`row` → a vertical line, dragged horizontally).
    pub axis: SplitAxis,
    pub line: Rect,
    pub hit: Rect,
    pub resizable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatingFrame {
    pub owner: Vec<usize>,
    /// `id`, else `<owner key>#<index>`; keys `Env::floating_sizes` and saved spots.
    pub key: String,
    pub id: Option<String>,
    pub content: ModRef,
    pub edge: Edge,
    pub align: Align,
    pub peek: Option<f32>,
    /// The frame (content + 5 px above and below).
    pub rect: Rect,
    /// Where the mod draws.
    pub content_rect: Rect,
    pub z: usize,
}

/// One layout pass. `items` hold box paint, dividers, pane frames and slots back-to-front; mod content goes in
/// at each `z`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Frames {
    pub window: Rect,
    pub nodes: Vec<NodeFrame>,
    pub blocks: Vec<BlockFrame>,
    pub panes: Vec<PaneFrame>,
    pub pane_dividers: Vec<PaneDivider>,
    pub dividers: Vec<DividerFrame>,
    pub floating: Vec<FloatingFrame>,
    pub drag_regions: Vec<Rect>,
    pub traffic_lights: Option<(f32, f32)>,
    /// Where the window buttons sit (leave room).
    pub traffic_lights_rect: Option<Rect>,
    /// The layout set `traffic_lights` itself (else the default spot, hidden until hovered).
    #[serde(default)]
    pub traffic_lights_placed: bool,
    pub items: Vec<DisplayItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diags: Vec<Diag>,
}

impl Frames {
    pub fn node(&self, id: &str) -> Option<&NodeFrame> {
        self.nodes.iter().find(|n| n.id.as_deref() == Some(id))
    }
    pub fn node_at(&self, path: &[usize]) -> Option<&NodeFrame> {
        self.nodes.iter().find(|n| n.path == path)
    }
    pub fn rect(&self, id: &str) -> Option<Rect> {
        self.node(id).map(|n| n.rect)
    }
    pub fn pane(&self, pane: &str) -> Option<&PaneFrame> {
        self.panes.iter().find(|p| p.pane == pane)
    }
    pub fn divider(&self, at: &DividerRef) -> Option<&DividerFrame> {
        self.dividers.iter().find(|d| &d.at == at)
    }
    /// The layout's part of a display frame (mod content not included).
    pub fn to_frame(&self) -> Frame {
        Frame {
            items: self.items.clone(),
            drag_regions: self.drag_regions.clone(),
            traffic_lights: self.traffic_lights,
            traffic_lights_hidden: crate::lights_hidden(self, None),
            ..Frame::default()
        }
    }
}

// ------------------------------------------------------------------------------------------------ compute

struct Ctx<'a> {
    layout: &'a Layout,
    state: &'a LayoutState,
    env: &'a Env<'a>,
    z: f32,
    warned: BTreeSet<String>,
    out: Frames,
}

/// A built taffy node with the layout node it came from.
struct Built {
    /// The flex item (outer box).
    id: NodeId,
    /// Holds border, padding and children (same as `id` unless the node has border or padding).
    inner: NodeId,
    path: Vec<usize>,
    header: Option<NodeId>,
    children: Vec<Built>,
}

fn lp(v: f32) -> LengthPercentage {
    LengthPercentage::length(v)
}
fn lpa(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::length(v)
}

fn axis_of(kind: NodeKind) -> SplitAxis {
    match kind {
        NodeKind::Row => SplitAxis::Row,
        _ => SplitAxis::Column,
    }
}

fn direction(axis: SplitAxis) -> FlexDirection {
    match axis {
        SplitAxis::Row => FlexDirection::Row,
        SplitAxis::Column => FlexDirection::Column,
    }
}

/// Lay out `layout` with its saved clicks for one window size.
pub fn compute(layout: &Layout, state: &LayoutState, env: &Env) -> Frames {
    let z = if env.zoom.is_finite() && env.zoom > 0.0 {
        env.zoom
    } else {
        1.0
    };
    let mut cx = Ctx {
        layout,
        state,
        env,
        z,
        warned: BTreeSet::new(),
        out: Frames {
            window: Rect::new(0.0, 0.0, env.width.max(0.0), env.height.max(0.0)),
            ..Frames::default()
        },
    };
    let mut tree: TaffyTree<()> = TaffyTree::new();
    let root = cx.build(&mut tree, &layout.root, &mut Vec::new(), None);
    let avail = taffy::geometry::Size {
        width: AvailableSpace::Definite(cx.out.window.w),
        height: AvailableSpace::Definite(cx.out.window.h),
    };
    tree.compute_layout(root.id, avail)
        .expect("taffy nodes are valid");
    let focus_inside = cx.panes_focused();
    cx.emit(&tree, &root, &layout.root, 0.0, 0.0, focus_inside);
    let floats = std::mem::take(&mut cx.out.floating);
    for f in floats {
        cx.emit_floating(f);
    }
    if layout.titlebar.as_deref() == Some("none") {
        let [x, y] = layout.traffic_lights.unwrap_or(DEFAULT_TRAFFIC_LIGHTS);
        cx.out.traffic_lights = Some((x, y));
        cx.out.traffic_lights_placed = layout.traffic_lights.is_some();
        cx.out.traffic_lights_rect = Some(Rect::new(
            x,
            y,
            TRAFFIC_LIGHTS_SIZE.0,
            TRAFFIC_LIGHTS_SIZE.1,
        ));
    }
    cx.out
}

impl Ctx<'_> {
    fn key(&self, node: &Node, path: &[usize]) -> String {
        node_key(node, path)
    }

    fn hidden(&self, node: &Node, path: &[usize]) -> bool {
        self.state
            .hidden
            .get(&self.key(node, path))
            .copied()
            .unwrap_or(node.hidden)
    }

    fn size(&self, node: &Node, path: &[usize]) -> Option<Size> {
        self.state
            .sizes
            .get(&self.key(node, path))
            .copied()
            .or(node.size)
    }

    /// Original indexes of the children laid out.
    fn shown_children(&self, node: &Node, path: &[usize]) -> Vec<usize> {
        let visible = |i: usize| {
            let mut p = path.to_vec();
            p.push(i);
            !self.hidden(&node.children[i], &p)
        };
        match node.kind {
            NodeKind::Block => Vec::new(),
            NodeKind::Stack => {
                let want = self
                    .state
                    .active
                    .get(&self.key(node, path))
                    .or(node.active.as_ref());
                let by_id = want.and_then(|w| {
                    node.children
                        .iter()
                        .position(|c| c.id.as_deref() == Some(w.as_str()))
                });
                by_id
                    .or_else(|| (0..node.children.len()).find(|&i| visible(i)))
                    .or(if node.children.is_empty() {
                        None
                    } else {
                        Some(0)
                    })
                    .into_iter()
                    .collect()
            }
            NodeKind::Row | NodeKind::Column => {
                (0..node.children.len()).filter(|&i| visible(i)).collect()
            }
        }
    }

    fn inset_width(&self, node: &Node) -> f32 {
        let w = |b: &Option<Border>| b.as_ref().map(|b| b.width.max(0.0)).unwrap_or(0.0);
        w(&node.border).max(w(&node.focus)) * self.z
    }

    fn spacing(&self, node: &Node) -> f32 {
        let gap = node.gap.unwrap_or(0.0).max(0.0);
        let div = node
            .divider
            .as_ref()
            .map(|d| d.width.max(0.0))
            .unwrap_or(0.0);
        (gap + div) * self.z
    }

    fn build(
        &mut self,
        tree: &mut TaffyTree<()>,
        node: &Node,
        path: &mut Vec<usize>,
        parent: Option<SplitAxis>,
    ) -> Built {
        let z = self.z;
        let mut s = Style {
            display: Display::Flex,
            flex_direction: direction(axis_of(node.kind)),
            ..Style::default()
        };
        s.min_size = taffy::geometry::Size {
            width: lpa(0.0),
            height: lpa(0.0),
        };
        let [pv, ph] = node.padding.unwrap_or([0.0, 0.0]);
        s.padding = taffy::geometry::Rect {
            left: lp(ph * z),
            right: lp(ph * z),
            top: lp(pv * z),
            bottom: lp(pv * z),
        };
        let bw = self.inset_width(node);
        s.border = taffy::geometry::Rect {
            left: lp(bw),
            right: lp(bw),
            top: lp(bw),
            bottom: lp(bw),
        };
        if matches!(node.kind, NodeKind::Row | NodeKind::Column) {
            let g = self.spacing(node);
            s.gap = taffy::geometry::Size {
                width: lp(g),
                height: lp(g),
            };
        }
        if path.is_empty() {
            s.size = taffy::geometry::Size {
                width: Dimension::length(self.out.window.w),
                height: Dimension::length(self.out.window.h),
            };
        }
        match parent {
            Some(axis) => {
                match self.size(node, path) {
                    Some(Size::Px(p)) => {
                        s.flex_basis = Dimension::length(p.max(0.0) * z);
                        s.flex_grow = 0.0;
                        s.flex_shrink = 1.0;
                    }
                    Some(Size::Weight(w)) => {
                        s.flex_basis = Dimension::length(0.0);
                        s.flex_grow = w.max(0.0);
                        s.flex_shrink = 1.0;
                    }
                    None => {
                        s.flex_basis = Dimension::length(0.0);
                        s.flex_grow = 1.0;
                        s.flex_shrink = 1.0;
                    }
                }
                let main_min = node.min.map(|m| lpa(m.max(0.0) * z));
                let main_max = node.max.map(|m| lpa(m.max(0.0) * z));
                match axis {
                    SplitAxis::Row => {
                        if let Some(m) = main_min {
                            s.min_size.width = m;
                        }
                        if let Some(m) = main_max {
                            s.max_size.width = m;
                        }
                    }
                    SplitAxis::Column => {
                        if let Some(m) = main_min {
                            s.min_size.height = m;
                        }
                        if let Some(m) = main_max {
                            s.max_size.height = m;
                        }
                    }
                }
            }
            None if !path.is_empty() => {
                // a stack's shown child fills the stack
                s.flex_basis = Dimension::length(0.0);
                s.flex_grow = 1.0;
            }
            None => {}
        }

        let shown = self.shown_children(node, path);
        let mut kids = Vec::new();
        let mut ids = Vec::new();
        let header = if node.kind == NodeKind::Stack && node.header.is_some() {
            let h = tree
                .new_leaf(Style {
                    flex_basis: Dimension::length(STACK_HEADER_H * z),
                    flex_shrink: 0.0,
                    ..Style::default()
                })
                .expect("taffy leaf");
            ids.push(h);
            Some(h)
        } else {
            None
        };
        let child_axis = match node.kind {
            NodeKind::Row => Some(SplitAxis::Row),
            NodeKind::Column => Some(SplitAxis::Column),
            _ => None,
        };
        for i in shown {
            path.push(i);
            let b = self.build(tree, &node.children[i], path, child_axis);
            path.pop();
            ids.push(b.id);
            kids.push(b);
        }
        // Border and padding live on an inner box so a weight's share is exact: flexbox floors an item's base
        // size at its own border + padding, which would skew `{weight}` splits.
        let boxed = bw > 0.0 || pv > 0.0 || ph > 0.0;
        let (id, inner) = if boxed && !path.is_empty() {
            let outer = Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                flex_basis: s.flex_basis,
                flex_grow: s.flex_grow,
                flex_shrink: s.flex_shrink,
                min_size: s.min_size,
                max_size: s.max_size,
                ..Style::default()
            };
            let inner_style = Style {
                flex_basis: Dimension::length(0.0),
                flex_grow: 1.0,
                flex_shrink: 1.0,
                min_size: taffy::geometry::Size {
                    width: lpa(0.0),
                    height: lpa(0.0),
                },
                max_size: taffy::geometry::Size {
                    width: LengthPercentageAuto::auto(),
                    height: LengthPercentageAuto::auto(),
                },
                ..s
            };
            let inner = tree
                .new_with_children(inner_style, &ids)
                .expect("taffy node");
            let id = tree.new_with_children(outer, &[inner]).expect("taffy node");
            (id, inner)
        } else {
            let id = tree.new_with_children(s, &ids).expect("taffy node");
            (id, id)
        };
        Built {
            id,
            inner,
            path: path.clone(),
            header,
            children: kids,
        }
    }

    fn panes_focused(&self) -> bool {
        self.env.panes.is_some_and(|p| p.focused.is_some())
    }

    // -------------------------------------------------------------------------------------------- colors

    fn color(&mut self, c: &ColorRef) -> Option<Rgba> {
        match c {
            ColorRef::Hex(rgba) => Some(*rgba),
            ColorRef::Token(t) => self.token(t),
        }
    }

    /// Layout `colors` override the theme's token (one level: a layout color may name a theme token).
    fn token(&mut self, t: &str) -> Option<Rgba> {
        let found = match self.layout.look().color(t) {
            Some(ColorRef::Hex(rgba)) => Some(*rgba),
            Some(ColorRef::Token(t2)) => self.env.palette.color(t2),
            None => self.env.palette.color(t),
        };
        if found.is_none() && self.warned.insert(t.to_string()) {
            self.out.diags.push(Diag::warn(
                "layout",
                format!("unknown color {t:?}: not painted"),
            ));
        }
        found
    }

    fn border(&mut self, b: &Option<Border>) -> Option<(f32, Rgba)> {
        let b = b.as_ref()?;
        if b.width <= 0.0 {
            return None;
        }
        let c = self.color(&b.color)?;
        Some((b.width * self.z, c))
    }

    fn shadow(&self, s: Option<ShadowSize>) -> Option<Shadow> {
        let (dy, blur) = match s? {
            ShadowSize::Sm => (1.0, 3.0),
            ShadowSize::Md => (4.0, 10.0),
            ShadowSize::Lg => (10.0, 28.0),
        };
        Some(Shadow {
            dx: 0.0,
            dy: dy * self.z,
            blur: blur * self.z,
            spread: 0.0,
            color: Rgba(0, 0, 0, 0x55),
        })
    }

    // -------------------------------------------------------------------------------------------- emit

    fn emit(
        &mut self,
        tree: &TaffyTree<()>,
        b: &Built,
        node: &Node,
        ox: f32,
        oy: f32,
        focus_inside: bool,
    ) {
        let l = tree.layout(b.id).expect("laid out");
        let rect = Rect::new(
            ox + l.location.x,
            oy + l.location.y,
            l.size.width,
            l.size.height,
        );
        let (bx, l) = if b.inner == b.id {
            (rect, l)
        } else {
            let il = tree.layout(b.inner).expect("laid out");
            (
                Rect::new(
                    rect.x + il.location.x,
                    rect.y + il.location.y,
                    il.size.width,
                    il.size.height,
                ),
                il,
            )
        };
        let content = Rect::new(
            bx.x + l.border.left + l.padding.left,
            bx.y + l.border.top + l.padding.top,
            (bx.w - l.border.left - l.border.right - l.padding.left - l.padding.right).max(0.0),
            (bx.h - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom).max(0.0),
        );
        let path = b.path.clone();
        self.out.nodes.push(NodeFrame {
            path: path.clone(),
            key: self.key(node, &path),
            id: node.id.clone(),
            kind: node.kind,
            rect,
            content,
            size: self.size(node, &path),
            min: node.min.map(|m| m * self.z),
            max: node.max.map(|m| m * self.z),
        });
        if node.window_drag {
            self.out.drag_regions.push(rect);
        }

        // box paint
        let has_tab = contains_tab(node);
        let border_src = if focus_inside && has_tab && node.focus.is_some() {
            node.focus.clone()
        } else {
            node.border.clone()
        };
        let border = self.border(&border_src);
        let radius = Corners::all(node.radius.unwrap_or(0.0).max(0.0) * self.z);
        let shadow = self.shadow(node.shadow);
        let mut fill = None;
        match &node.background {
            Some(Background::Color(c)) => fill = self.color(c).map(Paint::Solid),
            Some(Background::Gradient { colors, angle }) => {
                let cs: Vec<Rgba> = colors.iter().filter_map(|c| self.color(c)).collect();
                if cs.len() >= 2 {
                    let n = (cs.len() - 1) as f32;
                    fill = Some(Paint::Linear {
                        angle_deg: *angle,
                        stops: cs
                            .iter()
                            .enumerate()
                            .map(|(i, c)| (i as f32 / n, *c))
                            .collect(),
                    });
                }
            }
            Some(Background::Image { path, fit }) => {
                let p = match self.env.home_root {
                    Some(root) => root.join(path),
                    None => path.into(),
                };
                if shadow.is_some() {
                    self.out.items.push(DisplayItem::Rect {
                        rect: bx,
                        fill: None,
                        radius,
                        border: None,
                        shadow,
                        opacity: 1.0,
                    });
                }
                self.out.items.push(DisplayItem::Image {
                    rect: bx,
                    path: p,
                    fit: match fit {
                        Fit::Cover => ImageFit::Cover,
                        Fit::Contain => ImageFit::Contain,
                    },
                    radius,
                    opacity: 1.0,
                    grayscale: false,
                });
            }
            None => {}
        }
        let image = matches!(node.background, Some(Background::Image { .. }));
        if fill.is_some() || border.is_some() || (shadow.is_some() && !image) {
            self.out.items.push(DisplayItem::Rect {
                rect: bx,
                fill,
                radius,
                border,
                shadow: if image { None } else { shadow },
                opacity: 1.0,
            });
        }

        // content
        if node.kind == NodeKind::Block {
            self.emit_block(node, &path, content);
        }
        if let Some(h) = b.header {
            let hl = tree.layout(h).expect("laid out");
            let hr = Rect::new(
                bx.x + hl.location.x,
                bx.y + hl.location.y,
                hl.size.width,
                hl.size.height,
            );
            let mod_name = node.header.clone().filter(|h| h != "tabs");
            let z = self.out.items.len();
            self.out.blocks.push(BlockFrame {
                path: path.clone(),
                id: node.id.clone(),
                rect: hr,
                content: BlockContent::StackHeader { mod_name },
                z,
            });
        }
        for c in &b.children {
            let i = *c.path.last().expect("child path");
            self.emit(tree, c, &node.children[i], bx.x, bx.y, focus_inside);
        }
        if matches!(node.kind, NodeKind::Row | NodeKind::Column) {
            self.emit_dividers(node, &path, b);
        }
        for (i, f) in node.floating.iter().enumerate() {
            let key =
                f.id.clone()
                    .unwrap_or_else(|| format!("{}#{i}", self.key(node, &path)));
            let spot = self.state.floating.get(&key).copied();
            self.out.floating.push(FloatingFrame {
                owner: path.clone(),
                key,
                id: f.id.clone(),
                content: f.content.clone(),
                edge: spot.map(|s| s.edge).unwrap_or(f.edge),
                align: spot.map(|s| s.align).unwrap_or(f.align),
                peek: f.peek,
                rect,
                content_rect: rect,
                z: 0,
            });
        }
    }

    fn emit_block(&mut self, node: &Node, path: &[usize], content: Rect) {
        let z = self.out.items.len();
        let bc = match &node.content {
            Some(Content::Mod(m)) if is_builtin(&m.name) => {
                self.out.items.push(DisplayItem::Slot {
                    rect: content,
                    slot: Slot::Native {
                        name: m.name.clone(),
                    },
                });
                BlockContent::Native {
                    name: m.name.clone(),
                }
            }
            Some(Content::Mod(m)) => BlockContent::Mod {
                name: m.name.clone(),
                props: m.props.clone(),
            },
            Some(Content::Terminal(t)) => {
                let (pad, opacity) = self.terminal_look();
                self.out.items.push(DisplayItem::Slot {
                    rect: content,
                    slot: Slot::Pane {
                        pane: t.clone(),
                        padding: pad,
                        opacity,
                    },
                });
                BlockContent::Terminal {
                    terminal: t.clone(),
                }
            }
            Some(Content::Agent(a)) => BlockContent::Agent { agent: a.clone() },
            Some(Content::Tab { pane, .. }) => {
                let style = pane.as_deref().cloned().unwrap_or_default();
                self.emit_panes(&style, path, content);
                BlockContent::Tab
            }
            None => BlockContent::Empty,
        };
        self.out.blocks.push(BlockFrame {
            path: path.to_vec(),
            id: node.id.clone(),
            rect: content,
            content: bc,
            z,
        });
    }

    /// (terminal_padding [v, h] in points, terminal_opacity).
    fn terminal_look(&self) -> ([f32; 2], f32) {
        let look = self.layout.look();
        let [v, h] = look
            .terminal_padding
            .or(self.env.terminal_padding)
            .unwrap_or([0.0, 0.0]);
        let o = look
            .terminal_opacity
            .or(self.env.terminal_opacity)
            .unwrap_or(1.0);
        ([v * self.z, h * self.z], o)
    }

    fn emit_dividers(&mut self, node: &Node, path: &[usize], b: &Built) {
        let axis = axis_of(node.kind);
        let resizable = node.resizable != Some(false);
        let gap = node.gap.unwrap_or(0.0).max(0.0) * self.z;
        let width = node
            .divider
            .as_ref()
            .map(|d| d.width.max(0.0))
            .unwrap_or(0.0)
            * self.z;
        let rects: Vec<(usize, Rect)> = b
            .children
            .iter()
            .filter_map(|c| {
                let i = *c.path.last()?;
                Some((i, self.out.node_at(&c.path)?.rect))
            })
            .collect();
        for w in rects.windows(2) {
            let ((ia, ra), (ib, rb)) = (w[0], w[1]);
            let at = DividerRef {
                container: path.to_vec(),
                before: ia,
                after: ib,
            };
            let (line, hit) = match axis {
                SplitAxis::Row => {
                    let x = ra.right() + gap / 2.0;
                    let mid = (ra.right() + rb.x) / 2.0;
                    let hw = width.max(DIVIDER_HIT);
                    (
                        Rect::new(x, ra.y.min(rb.y), width, ra.h.max(rb.h)),
                        Rect::new(mid - hw / 2.0, ra.y.min(rb.y), hw, ra.h.max(rb.h)),
                    )
                }
                SplitAxis::Column => {
                    let y = ra.bottom() + gap / 2.0;
                    let mid = (ra.bottom() + rb.y) / 2.0;
                    let hh = width.max(DIVIDER_HIT);
                    (
                        Rect::new(ra.x.min(rb.x), y, ra.w.max(rb.w), width),
                        Rect::new(ra.x.min(rb.x), mid - hh / 2.0, ra.w.max(rb.w), hh),
                    )
                }
            };
            if let Some(d) = &node.divider {
                let active = self.env.divider_active == Some(&at);
                let hover = self.env.divider_hover == Some(&at);
                let c = if resizable && active {
                    d.active.as_ref().or(d.hover.as_ref()).unwrap_or(&d.color)
                } else if resizable && hover {
                    d.hover.as_ref().unwrap_or(&d.color)
                } else {
                    &d.color
                };
                let c = c.clone();
                if width > 0.0 {
                    if let Some(rgba) = self.color(&c).filter(|c| c.3 > 0) {
                        self.out.items.push(DisplayItem::Rect {
                            rect: line,
                            fill: Some(Paint::Solid(rgba)),
                            radius: Corners::ZERO,
                            border: None,
                            shadow: None,
                            opacity: 1.0,
                        });
                    }
                }
            }
            self.out.dividers.push(DividerFrame {
                at,
                axis,
                line,
                hit,
                resizable,
            });
        }
    }

    // -------------------------------------------------------------------------------------------- panes

    fn emit_panes(&mut self, style: &PaneStyle, block: &[usize], area: Rect) {
        let Some(tree) = self.env.panes else { return };
        let Some(root) = tree.root.as_ref() else {
            return;
        };
        let zoomed = tree
            .zoomed
            .as_deref()
            .filter(|z| root.leaves().contains(z))
            .map(str::to_string);
        let shown: PaneNode = match &zoomed {
            Some(p) => PaneNode::leaf(p.clone()),
            None => root.clone(),
        };
        let count = shown.leaves().len();
        if count == 0 {
            return;
        }
        let framed = count > 1 || style.lone;
        let z = self.z;
        let gap = if framed {
            style.gap.unwrap_or(0.0).max(0.0) * z
        } else {
            0.0
        };

        // split tree → taffy
        let mut t: TaffyTree<()> = TaffyTree::new();
        let mut leaves: Vec<(String, NodeId, Vec<NodeId>)> = Vec::new(); // pane, leaf, ancestors (root first)
        let mut splits: Vec<(Vec<usize>, SplitAxis, Vec<NodeId>)> = Vec::new();
        let root_id = build_panes(
            &mut t,
            &shown,
            gap,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut leaves,
            &mut splits,
        );
        t.set_style(
            root_id,
            Style {
                size: taffy::geometry::Size {
                    width: Dimension::length(area.w),
                    height: Dimension::length(area.h),
                },
                ..t.style(root_id).expect("style").clone()
            },
        )
        .expect("style");
        t.compute_layout(
            root_id,
            taffy::geometry::Size {
                width: AvailableSpace::Definite(area.w),
                height: AvailableSpace::Definite(area.h),
            },
        )
        .expect("taffy panes");
        let abs = |id: NodeId, chain: &[NodeId]| -> Rect {
            let (mut x, mut y) = (area.x, area.y);
            for a in chain.iter().chain(std::iter::once(&id)) {
                let l = t.layout(*a).expect("laid out");
                x += l.location.x;
                y += l.location.y;
            }
            let l = t.layout(id).expect("laid out");
            Rect::new(x, y, l.size.width, l.size.height)
        };

        // pane dividers (the gap between children of each split)
        let lone_or_zoomed = count == 1 || zoomed.is_some();
        for (split, axis, kids) in &splits {
            for (i, w) in kids.windows(2).enumerate() {
                let chain = chain_of(&t, root_id, w[0]);
                let ra = abs(w[0], &chain);
                let rb = abs(w[1], &chain);
                let hit = match axis {
                    SplitAxis::Row => {
                        let mid = (ra.right() + rb.x) / 2.0;
                        let hw = (rb.x - ra.right()).max(DIVIDER_HIT);
                        Rect::new(mid - hw / 2.0, ra.y, hw, ra.h)
                    }
                    SplitAxis::Column => {
                        let mid = (ra.bottom() + rb.y) / 2.0;
                        let hh = (rb.y - ra.bottom()).max(DIVIDER_HIT);
                        Rect::new(ra.x, mid - hh / 2.0, ra.w, hh)
                    }
                };
                self.out.pane_dividers.push(PaneDivider {
                    block: block.to_vec(),
                    split: split.clone(),
                    before: i,
                    axis: *axis,
                    hit,
                });
            }
        }

        let (tpad, opacity) = self.terminal_look();
        let veil = style
            .veil
            .filter(|v| *v > 0.0 && count > 1 && zoomed.is_none())
            .map(|v| v.min(1.0));
        let veil_color = if veil.is_some() {
            self.token("background")
        } else {
            None
        };
        let bg = match &style.background {
            Some(c) if framed => self.color(c),
            _ => None,
        };
        let rest = if framed {
            self.border(&style.border)
        } else {
            None
        };
        let focus = if framed {
            self.border(&style.focus)
        } else {
            None
        };
        let inset = if framed {
            let w = |b: &Option<Border>| b.as_ref().map(|b| b.width.max(0.0)).unwrap_or(0.0);
            w(&style.border).max(w(&style.focus)) * z
        } else {
            0.0
        };
        let radius = Corners::all(if framed {
            style.radius.unwrap_or(0.0).max(0.0) * z
        } else {
            0.0
        });

        for (pane, leaf, chain) in leaves {
            let rect = abs(leaf, &chain);
            let focused = tree.focused.as_deref() == Some(pane.as_str());
            let border = if focused && focus.is_some() && (style.focus_lone || !lone_or_zoomed) {
                focus
            } else {
                rest
            };
            let inner = rect.inset(inset);
            let mut body = inner;
            let header = match (&style.header, framed) {
                (Some(h), true) => {
                    let hh = h.height.unwrap_or(PANE_HEADER_H).max(0.0).min(inner.h / z) * z;
                    let hrect = match h.position {
                        HeaderPosition::Top => Rect::new(inner.x, inner.y, inner.w, hh),
                        HeaderPosition::Bottom => {
                            Rect::new(inner.x, inner.bottom() - hh, inner.w, hh)
                        }
                    };
                    let visible = match h.reveal {
                        Reveal::Always => {
                            body = match h.position {
                                HeaderPosition::Top => {
                                    Rect::new(inner.x, inner.y + hh, inner.w, inner.h - hh)
                                }
                                HeaderPosition::Bottom => {
                                    Rect::new(inner.x, inner.y, inner.w, inner.h - hh)
                                }
                            };
                            true
                        }
                        Reveal::Hover => self.env.hovered_pane == Some(pane.as_str()),
                    };
                    Some((h, hrect, visible))
                }
                _ => None,
            };
            if bg.is_some() || border.is_some() {
                self.out.items.push(DisplayItem::Rect {
                    rect,
                    fill: bg.map(Paint::Solid),
                    radius,
                    border,
                    shadow: None,
                    opacity: 1.0,
                });
            }
            self.out.items.push(DisplayItem::Slot {
                rect: body,
                slot: Slot::Pane {
                    pane: pane.clone(),
                    padding: tpad,
                    opacity,
                },
            });
            if let (Some(v), Some(c), false) = (veil, veil_color, focused) {
                self.out.items.push(DisplayItem::Rect {
                    rect: body,
                    fill: Some(Paint::Solid(Rgba(c.0, c.1, c.2, 255).with_alpha_mul(v))),
                    radius: Corners::ZERO,
                    border: None,
                    shadow: None,
                    opacity: 1.0,
                });
            }
            let header = header.map(|(h, hrect, visible)| PaneHeaderFrame {
                rect: hrect,
                visible,
                content: h.content.clone(),
                position: h.position,
                reveal: h.reveal,
                program_background: h.program_background,
                z: self.out.items.len(),
            });
            let grid = Rect::new(
                body.x + tpad[1],
                body.y + tpad[0],
                (body.w - 2.0 * tpad[1]).max(0.0),
                (body.h - 2.0 * tpad[0]).max(0.0),
            );
            self.out.panes.push(PaneFrame {
                pane,
                block: block.to_vec(),
                rect,
                body,
                grid,
                header,
                focused,
                framed,
                border,
            });
        }
    }

    // -------------------------------------------------------------------------------------------- floating

    fn emit_floating(&mut self, mut f: FloatingFrame) {
        let node = f.rect;
        let anchor = node.inset(FLOATING_INSET * self.z);
        let (cw, ch) = self
            .env
            .floating_sizes
            .and_then(|m| m.get(&f.key).copied())
            .unwrap_or((0.0, 0.0));
        let pad = FLOATING_PAD_V * self.z;
        let (fw, fh) = (cw.max(0.0), ch.max(0.0) + 2.0 * pad);
        let along = |start: f32, len: f32, size: f32| match f.align {
            Align::Start => start,
            Align::Center => start + (len - size) / 2.0,
            Align::End => start + len - size,
        };
        let (mut x, y) = match f.edge {
            Edge::Left => (anchor.x, along(anchor.y, anchor.h, fh)),
            Edge::Right => (anchor.right() - fw, along(anchor.y, anchor.h, fh)),
            Edge::Top => (along(anchor.x, anchor.w, fw), anchor.y),
            Edge::Bottom => (along(anchor.x, anchor.w, fw), anchor.bottom() - fh),
        };
        let hovered = self.env.floating_hovered == Some(f.key.as_str());
        if let (Some(peek), false) = (f.peek, hovered) {
            let peek = peek.max(0.0) * self.z;
            match f.edge {
                Edge::Left => x = node.x - (fw - peek).max(0.0),
                Edge::Right => x = node.right() - peek.min(fw),
                _ => {}
            }
        }
        f.rect = Rect::new(x, y, fw, fh);
        f.content_rect = Rect::new(x, y + pad, fw, ch.max(0.0));
        // "It sizes to its content (render nothing to hide it)" (AG:615): no content, no frame.
        if cw <= 0.0 || ch <= 0.0 {
            f.z = self.out.items.len();
            self.out.floating.push(f);
            return;
        }
        let fill = self.token("background").map(Paint::Solid);
        let border = self.token("border").map(|c| (self.z, c));
        self.out.items.push(DisplayItem::Rect {
            rect: f.rect,
            fill,
            radius: Corners::all(8.0 * self.z),
            border,
            shadow: self.shadow(Some(ShadowSize::Md)),
            opacity: 1.0,
        });
        f.z = self.out.items.len();
        self.out.floating.push(f);
    }
}

fn contains_tab(node: &Node) -> bool {
    matches!(node.content, Some(Content::Tab { .. })) || node.children.iter().any(contains_tab)
}

/// Taffy ancestors (root first, excluding `id`) of `id`.
fn chain_of(t: &TaffyTree<()>, root: NodeId, id: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut cur = t.parent(id);
    while let Some(p) = cur {
        chain.push(p);
        if p == root {
            break;
        }
        cur = t.parent(p);
    }
    chain.reverse();
    chain
}

fn build_panes(
    t: &mut TaffyTree<()>,
    node: &PaneNode,
    gap: f32,
    path: &mut Vec<usize>,
    ancestors: &mut Vec<NodeId>,
    leaves: &mut Vec<(String, NodeId, Vec<NodeId>)>,
    splits: &mut Vec<(Vec<usize>, SplitAxis, Vec<NodeId>)>,
) -> NodeId {
    let item = |grow: f32| Style {
        display: Display::Flex,
        flex_basis: Dimension::length(0.0),
        flex_grow: grow,
        flex_shrink: 1.0,
        min_size: taffy::geometry::Size {
            width: lpa(0.0),
            height: lpa(0.0),
        },
        ..Style::default()
    };
    match node {
        PaneNode::Leaf { pane } => {
            let id = t.new_leaf(item(1.0)).expect("taffy leaf");
            leaves.push((pane.clone(), id, ancestors.clone()));
            id
        }
        PaneNode::Split {
            axis,
            ratios,
            children,
        } => {
            let id = t
                .new_leaf(Style {
                    flex_direction: direction(*axis),
                    gap: taffy::geometry::Size {
                        width: lp(gap),
                        height: lp(gap),
                    },
                    ..item(1.0)
                })
                .expect("taffy node");
            let sum: f32 = (0..children.len())
                .map(|i| ratio(ratios, i))
                .sum::<f32>()
                .max(f32::EPSILON);
            ancestors.push(id);
            let mut kids = Vec::new();
            for (i, c) in children.iter().enumerate() {
                path.push(i);
                let k = build_panes(t, c, gap, path, ancestors, leaves, splits);
                path.pop();
                let mut s = t.style(k).expect("style").clone();
                s.flex_grow = ratio(ratios, i) / sum;
                t.set_style(k, s).expect("style");
                kids.push(k);
            }
            ancestors.pop();
            t.set_children(id, &kids).expect("children");
            splits.push((path.clone(), *axis, kids));
            id
        }
    }
}

fn ratio(ratios: &[f32], i: usize) -> f32 {
    match ratios.get(i) {
        Some(r) if r.is_finite() && *r > 0.0 => *r,
        _ => 1.0,
    }
}

// ------------------------------------------------------------------------------------------------ clicks

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("no layout pass yet")]
    NoFrames,
    #[error("no such divider")]
    UnknownDivider,
    #[error("this row/column is not resizable")]
    NotResizable,
    #[error("no node {0:?}")]
    UnknownNode(String),
    #[error("{0:?} is not a stack")]
    NotAStack(String),
    #[error("stack {stack:?} has no child {child:?}")]
    UnknownChild { stack: String, child: String },
    #[error("saving layout clicks: {0}")]
    Io(#[from] std::io::Error),
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}
fn round4(v: f32) -> f32 {
    (v * 10_000.0).round() / 10_000.0
}

/// Drag a row/column boundary by `delta` points (+ = toward the end). Writes the new sizes of the two
/// neighbours into `state.sizes` (px stays px, two weights trade weight; a weight next to px leaves the px side
/// to change) and returns the delta actually applied after `min`/`max` clamping.
pub fn drag_divider(
    state: &mut LayoutState,
    frames: &Frames,
    at: &DividerRef,
    delta: f32,
    zoom: f32,
) -> Result<f32, LayoutError> {
    let d = frames.divider(at).ok_or(LayoutError::UnknownDivider)?;
    if !d.resizable {
        return Err(LayoutError::NotResizable);
    }
    let z = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let child = |i: usize| {
        let mut p = at.container.clone();
        p.push(i);
        frames.node_at(&p).ok_or(LayoutError::UnknownDivider)
    };
    let (a, b) = (child(at.before)?, child(at.after)?);
    let len = |r: &Rect| match d.axis {
        SplitAxis::Row => r.w,
        SplitAxis::Column => r.h,
    };
    let (la, lb) = (len(&a.rect), len(&b.rect));
    let lo = (a.min.unwrap_or(0.0) - la).max(lb - b.max.unwrap_or(f32::INFINITY));
    let hi = (a.max.unwrap_or(f32::INFINITY) - la).min(lb - b.min.unwrap_or(0.0));
    let applied = if lo > hi { 0.0 } else { delta.clamp(lo, hi) };
    let weight = |s: Option<Size>| match s {
        Some(Size::Px(_)) => None,
        Some(Size::Weight(w)) => Some(w),
        None => Some(1.0),
    };
    match (weight(a.size), weight(b.size)) {
        (Some(wa), Some(wb)) => {
            let total = la + lb;
            if total > 0.0 {
                let w = wa + wb;
                state.sizes.insert(
                    a.key.clone(),
                    Size::Weight(round4(w * (la + applied) / total)),
                );
                state.sizes.insert(
                    b.key.clone(),
                    Size::Weight(round4(w * (lb - applied) / total)),
                );
            }
        }
        (wa, wb) => {
            if wa.is_none() {
                state
                    .sizes
                    .insert(a.key.clone(), Size::Px(round2((la + applied) / z)));
            }
            if wb.is_none() {
                state
                    .sizes
                    .insert(b.key.clone(), Size::Px(round2((lb - applied) / z)));
            }
        }
    }
    Ok(applied)
}

/// Owns one layout, its clicks and the last pass. Every click is saved at once when a home is set.
pub struct LayoutEngine {
    pub name: String,
    pub layout: Layout,
    state: LayoutState,
    home: Option<crate::Home>,
    last: Option<Frames>,
    zoom: f32,
    diags: Vec<Diag>,
}

impl LayoutEngine {
    /// Loads `<home>/layouts/.state/<name>.json` when `home` is given.
    pub fn new(name: &str, layout: Layout, home: Option<crate::Home>) -> Self {
        let (state, diag) = match &home {
            Some(h) => LayoutState::load(h, name),
            None => (LayoutState::fresh(), None),
        };
        LayoutEngine {
            name: name.to_string(),
            layout,
            state,
            home,
            last: None,
            zoom: 1.0,
            diags: diag.into_iter().collect(),
        }
    }

    pub fn state(&self) -> &LayoutState {
        &self.state
    }
    pub fn last(&self) -> Option<&Frames> {
        self.last.as_ref()
    }
    /// Load problems (corrupt state file, failed saves).
    pub fn diags(&self) -> &[Diag] {
        &self.diags
    }

    pub fn frames(&mut self, env: &Env) -> &Frames {
        self.zoom = env.zoom;
        let f = compute(&self.layout, &self.state, env);
        self.last.insert(f)
    }

    fn save(&mut self) -> Result<(), LayoutError> {
        if let Some(h) = &self.home {
            self.state.save(h, &self.name)?;
        }
        Ok(())
    }

    /// See [`drag_divider`]; needs a previous [`LayoutEngine::frames`]. Saves.
    pub fn drag_divider(&mut self, at: &DividerRef, delta: f32) -> Result<f32, LayoutError> {
        let frames = self.last.as_ref().ok_or(LayoutError::NoFrames)?;
        let applied = drag_divider(&mut self.state, frames, at, delta, self.zoom)?;
        self.save()?;
        Ok(applied)
    }

    /// `layout.select {stack, child}`. Saves.
    pub fn select(&mut self, stack: &str, child: &str) -> Result<(), LayoutError> {
        let path = super::tree::path_of(&self.layout.root, stack)
            .ok_or_else(|| LayoutError::UnknownNode(stack.to_string()))?;
        let node = node_at(&self.layout.root, &path).expect("path_of found it");
        if node.kind != NodeKind::Stack {
            return Err(LayoutError::NotAStack(stack.to_string()));
        }
        if !node.children.iter().any(|c| c.id.as_deref() == Some(child)) {
            return Err(LayoutError::UnknownChild {
                stack: stack.to_string(),
                child: child.to_string(),
            });
        }
        self.state
            .active
            .insert(node_key(node, &path), child.to_string());
        self.save()
    }

    /// `layout.show/hide/toggle {id}`: `Some(hidden)` sets, `None` toggles. Returns the new hidden value. Saves.
    pub fn set_hidden(&mut self, id: &str, hidden: Option<bool>) -> Result<bool, LayoutError> {
        let path = super::tree::path_of(&self.layout.root, id)
            .ok_or_else(|| LayoutError::UnknownNode(id.to_string()))?;
        let node = node_at(&self.layout.root, &path).expect("path_of found it");
        let key = node_key(node, &path);
        let now = self.state.hidden.get(&key).copied().unwrap_or(node.hidden);
        let next = hidden.unwrap_or(!now);
        self.state.hidden.insert(key, next);
        self.save()?;
        Ok(next)
    }

    /// A floating block's new spot after a drag. Saves.
    pub fn set_spot(&mut self, key: &str, spot: super::tree::Spot) -> Result<(), LayoutError> {
        self.state.floating.insert(key.to_string(), spot);
        self.save()
    }

    /// Forget every click (`layout.reset`). Saves.
    pub fn reset(&mut self) -> Result<(), LayoutError> {
        self.state = LayoutState::fresh();
        self.save()
    }
}
