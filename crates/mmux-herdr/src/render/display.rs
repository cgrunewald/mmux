//! Element tree → taffy → DisplayList. Core display types live in `crate::types` (h01) and are re-exported.
//!
//! A [`Scene`] is the retained, laid-out form of one view copy's element tree:
//!
//! 1. [`Scene::new`] / [`Scene::replace`] flatten the owned [`Element`] tree into an arena of [`Node`]s (each
//!    node keeps its `Element` with `children` moved out; [`Node::children`] has the ids) and one taffy node each.
//! 2. [`Scene::frame`] runs every host frame:
//!    - *prepare*: effective style (hover/active/focus refinements, motion values) for dynamic nodes,
//!      inherited text styles into text leaves, `.frames` text; changed taffy styles are pushed (taffy then
//!      re-lays out only the dirty chain, so `.loop("top")` re-runs layout for that subtree only);
//!    - *layout*: taffy with text leaves measured through [`TextMeasure`];
//!    - *scroll*: `scroll_to_item`/`scroll_to_bottom` requests, then virtual lists render their visible range
//!      through [`RenderHost::virtual_items`] (JS `render(range)` via `Runtime::call`) and lay out again;
//!    - *paint*: window rects, clips, scroll offsets → [`DisplayItem`]s, back to front.
//! 3. h08 hit-tests the result: [`Scene::hit_test`] → node chain; [`Node::el`] has the handlers;
//!    [`Scene::scroll_by`] moves a scroll area; hover/active/focus/scroll state lives in [`UiState`] (keyed by
//!    [`Node::key`]) and feeds the next frame.
//!
//! Node keys: the element's scoped id (`"<copy>/<id>"`) when it has one, else `"<copy>#<index path>"`
//! (virtual-list items: `"<list key>[<item index>]"`). Hover, active, scroll offsets and transitions key on it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use boa_engine::{js_string, JsObject, JsValue};
use taffy::prelude::{AvailableSpace, NodeId as TNode, Size as TSize, TaffyTree};

use crate::kit::element::{
    take_children, Element, ElementKind, InputStateData, Motion, MotionProp,
};
use crate::kit::parse::Length;
use crate::kit::style::{Display, Overflow, Position, Style};
use crate::render::motion::{self, MotionState};
use crate::render::paint;
use crate::render::svg::{SvgCache, SvgPaths};
use crate::render::text::{self, TextDefaults, TextStyle};
pub use crate::types::{
    Corners, DisplayItem, Frame, ImageFit, Paint, Rect, Rgba, Shadow, Slot, TextAlign,
};
use crate::types::{CursorKind, Diag, TextMeasure};

/// Index of a node in a [`Scene`].
pub type NodeId = usize;

// ------------------------------------------------------------------------------------------------ host seams

/// Interaction state the event layer (h08) owns and the renderer reads. Keys are [`Node::key`]s.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    /// Every node under the pointer (the whole hit chain), for `.hover(…)` styles and scrollbar reveal.
    pub hovered: HashSet<String>,
    /// The node being pressed, for `.active(…)` styles.
    pub active: Option<String>,
    /// The focused focus-handle id (`Runtime::focused_handle`), for `.focus(…)` styles and input carets.
    pub focused: Option<u64>,
    /// Scroll offsets (x, y) ≥ 0, clamped by the renderer every frame.
    pub scroll: HashMap<String, (f32, f32)>,
}

/// A pending `scroll_to_item` / `scroll_to_bottom` request read from a scroll handle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollTarget {
    Item { index: usize, center: bool },
    Bottom,
}

/// What the renderer needs from the JS side. [`crate::js::Runtime`] implements it; [`NoHost`] for tests.
pub trait RenderHost {
    /// Elements for `range` of a virtual list (`list.virtual_list` is `Some`).
    fn virtual_items(&mut self, list: &Element, range: Range<usize>) -> Vec<Element>;
    /// Takes (consumes) a handle's pending scroll request.
    fn take_scroll_target(&mut self, handle: &JsObject) -> Option<ScrollTarget>;
    /// Publishes the laid-out scroll position to a handle (`offset()`, `content_size()`, `viewport_size()`).
    fn sync_scroll(&mut self, handle: &JsObject, scroll: &ScrollBox);
}

/// A host with no JS: virtual lists render nothing, handles are ignored.
pub struct NoHost;

impl RenderHost for NoHost {
    fn virtual_items(&mut self, _: &Element, _: Range<usize>) -> Vec<Element> {
        Vec::new()
    }
    fn take_scroll_target(&mut self, _: &JsObject) -> Option<ScrollTarget> {
        None
    }
    fn sync_scroll(&mut self, _: &JsObject, _: &ScrollBox) {}
}

impl RenderHost for crate::js::Runtime {
    fn virtual_items(&mut self, list: &Element, range: Range<usize>) -> Vec<Element> {
        let Some(vl) = &list.virtual_list else {
            return Vec::new();
        };
        let r = serde_json::json!({ "start": range.start, "end": range.end });
        let Ok(arg) = JsValue::from_json(&r, self.context()) else {
            return Vec::new();
        };
        let f = JsValue::from(vl.render.clone());
        let Ok(v) = self.call(list.copy, &f, &JsValue::undefined(), &[arg]) else {
            return Vec::new(); // the runtime filed the Diag
        };
        let mut out = Vec::new();
        if let Err(e) = take_children(&v, list.copy, &mut out, self.context()) {
            tracing::warn!("virtual list items: {e}");
        }
        out
    }

    fn take_scroll_target(&mut self, handle: &JsObject) -> Option<ScrollTarget> {
        let ctx = self.context();
        let t = handle.get(js_string!("_target"), ctx).ok()?;
        let o = t.as_object()?;
        let _ = handle.set(js_string!("_target"), JsValue::null(), false, ctx);
        if o.get(js_string!("bottom"), ctx).ok()?.to_boolean() {
            return Some(ScrollTarget::Bottom);
        }
        let index = o.get(js_string!("index"), ctx).ok()?.to_number(ctx).ok()?;
        let center = o
            .get(js_string!("strategy"), ctx)
            .ok()
            .and_then(|s| s.as_string().map(|s| s.to_std_string_escaped() == "center"))
            .unwrap_or(false);
        Some(ScrollTarget::Item {
            index: if index.is_finite() && index > 0.0 {
                index as usize
            } else {
                0
            },
            center,
        })
    }

    fn sync_scroll(&mut self, handle: &JsObject, s: &ScrollBox) {
        let ctx = self.context();
        let mut put = |k: &str, v: serde_json::Value| {
            if let Ok(js) = JsValue::from_json(&v, ctx) {
                let _ = handle.set(boa_engine::JsString::from(k), js, false, ctx);
            }
        };
        put(
            "_offset",
            serde_json::json!({ "x": s.offset.0, "y": s.offset.1 }),
        );
        put(
            "_content",
            serde_json::json!({ "width": s.content.0, "height": s.content.1 }),
        );
        put(
            "_viewport",
            serde_json::json!({ "width": s.viewport.w, "height": s.viewport.h }),
        );
    }
}

/// Asset resolution + parsed-svg cache + asset diagnostics (each missing/bad file reported once).
pub struct Assets {
    /// App home: `svg(path)` / `image(path)` resolve against it (INVENTORY §6.1).
    pub home_root: PathBuf,
    pub svgs: SvgCache,
    diags: Vec<Diag>,
    reported: HashSet<PathBuf>,
}

impl Assets {
    pub fn new(home_root: impl Into<PathBuf>) -> Self {
        Assets {
            home_root: home_root.into(),
            svgs: SvgCache::new(),
            diags: Vec::new(),
            reported: HashSet::new(),
        }
    }
    /// Absolute path for an element `src` (absolute stays, else home-relative).
    pub fn resolve(&self, src: &str) -> PathBuf {
        let p = PathBuf::from(src);
        if p.is_absolute() {
            p
        } else {
            self.home_root.join(p)
        }
    }
    pub fn svg(&mut self, src: &str) -> Option<Arc<SvgPaths>> {
        let p = self.resolve(src);
        match self.svgs.get(&p) {
            Ok(s) => Some(s),
            Err(msg) => {
                if self.reported.insert(p) {
                    self.diags.push(Diag::warn(src, format!("svg: {msg}")));
                }
                None
            }
        }
    }
    pub fn take_diags(&mut self) -> Vec<Diag> {
        std::mem::take(&mut self.diags)
    }
}

/// Everything one [`Scene::frame`] needs from the host.
pub struct RenderCx<'a> {
    pub measure: &'a dyn TextMeasure,
    pub assets: &'a mut Assets,
    pub ui: &'a mut UiState,
    pub host: &'a mut dyn RenderHost,
    pub text: &'a TextDefaults,
    /// The shared motion clock.
    pub now_ms: u64,
}

// ------------------------------------------------------------------------------------------------ nodes

/// Laid-out scroll state of a scroll area (overflow `scroll` on some axis, or a virtual list).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollBox {
    /// Current offset (x, y), clamped to `0..=content - viewport`.
    pub offset: (f32, f32),
    /// Scrollable extent incl. padding, ≥ the viewport.
    pub content: (f32, f32),
    /// The padding box in window coordinates.
    pub viewport: Rect,
    /// Which axes scroll.
    pub axes: (bool, bool),
}

impl ScrollBox {
    pub fn max_offset(&self) -> (f32, f32) {
        (
            (self.content.0 - self.viewport.w).max(0.0),
            (self.content.1 - self.viewport.h).max(0.0),
        )
    }
}

/// Taffy node context for measured leaves.
#[derive(Debug, Clone)]
enum Leaf {
    Text { text: String, ts: Box<TextStyle> },
    Svg { w: f32, h: f32 },
}

/// One laid-out node.
pub struct Node {
    /// The element (its `children` were moved into the arena: see [`Node::children`]).
    pub el: Element,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    /// Stable key: scoped id, else `"<copy>#<path>"`.
    pub key: String,
    /// Border box in window coordinates (after scroll offsets and motion), from the last frame.
    pub rect: Rect,
    /// The clip in effect from ancestors (`None` = unclipped), from the last frame.
    pub clip: Option<Rect>,
    /// False when the node (or an ancestor) is `display: none` or it was not reached last frame.
    pub drawn: bool,
    /// Set on scroll areas and virtual lists.
    pub scroll: Option<ScrollBox>,
    /// Effective cursor style (with hover/active refinements) from the last frame.
    pub cursor: Option<CursorKind>,
    tn: TNode,
    /// has hover/active/focus refinements or layout motion: style recomputed every frame
    dynamic: bool,
    eff: Option<Box<Style>>,
    last_taffy: Option<Box<taffy::Style>>,
    /// text color in effect (svg tint, scrollbar thumbs, carets)
    fg: Rgba,
    /// opacity from motion (multiplies style opacity)
    m_opacity: f32,
    spin: Option<f32>,
    svg: SvgState,
    /// virtual list: materialized range
    vl_range: Option<Range<usize>>,
    /// `.frames` text leaf
    frames_leaf: Option<NodeId>,
    /// is a synthetic or text leaf with a measure context
    measured: bool,
    /// text of an Input leaf (value or placeholder), placeholder flag
    input_text: Option<(String, bool)>,
}

#[derive(Debug, Clone)]
enum SvgState {
    NotSvg,
    Unloaded,
    Loaded(Arc<SvgPaths>),
    Missing,
}

impl Node {
    /// The style used last frame (base + refinements + motion).
    pub fn style(&self) -> &Style {
        self.eff.as_deref().unwrap_or(&self.el.style)
    }
}

/// Result of one [`Scene::frame`] (the items go into the caller's vec).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameInfo {
    /// Milliseconds until motion needs another frame; `None` = still.
    pub next_wake_ms: Option<u64>,
    /// Layout passes run this frame (1 normally; 2 when a virtual list materialized items).
    pub layouts: u32,
}

fn definite(r: Rect) -> TSize<AvailableSpace> {
    TSize {
        width: AvailableSpace::Definite(r.w),
        height: AvailableSpace::Definite(r.h),
    }
}

/// An element `src` naming an SVG file (`.svg`, any case, before any `?query`/`#frag`).
pub fn is_svg_src(src: &str) -> bool {
    let path = src.split(['?', '#']).next().unwrap_or(src);
    path.to_ascii_lowercase().ends_with(".svg")
}

// ------------------------------------------------------------------------------------------------ scene

/// The retained, laid-out tree of one view copy.
pub struct Scene {
    nodes: Vec<Option<Node>>,
    free: Vec<NodeId>,
    root: Option<NodeId>,
    tree: TaffyTree<Leaf>,
    keys: HashMap<String, NodeId>,
    motion: MotionState,
    region: Rect,
}

fn has_layout_motion(el: &Element) -> bool {
    el.motion
        .iter()
        .any(|m| motion::motion_prop(m).is_some_and(motion::affects_layout))
}

fn has_text_fields(s: &Style) -> bool {
    s.text_color.is_some()
        || s.text_bg.is_some()
        || s.text_size.is_some()
        || s.font_family.is_some()
        || s.font_weight.is_some()
        || s.italic.is_some()
        || s.line_height.is_some()
        || s.text_align.is_some()
        || s.truncate
        || s.nowrap.is_some()
        || s.underline.is_some()
}

/// Taffy style for a node: the element's layout style, plus leaf tweaks (truncating text may shrink to 0).
fn taffy_style(el: &Element, s: &Style, truncating: bool) -> taffy::Style {
    let mut t = s.to_taffy();
    if el.kind == ElementKind::Text && truncating {
        t.overflow = taffy::Point {
            x: taffy::Overflow::Hidden,
            y: taffy::Overflow::Hidden,
        };
    }
    t
}

impl Default for Scene {
    fn default() -> Self {
        Scene {
            nodes: Vec::new(),
            free: Vec::new(),
            root: None,
            tree: TaffyTree::new(),
            keys: HashMap::new(),
            motion: MotionState::new(),
            region: Rect::ZERO,
        }
    }
}

impl Scene {
    pub fn new(root: Element) -> Self {
        let mut s = Scene::default();
        s.replace(root);
        s
    }

    /// Swaps in a new render result. Motion state (transitions/springs in flight) carries over by node key.
    pub fn replace(&mut self, root: Element) {
        self.nodes.clear();
        self.free.clear();
        self.keys.clear();
        self.tree.clear();
        let key = match &root.id {
            Some(id) => id.clone(),
            None => format!("{}#", root.copy),
        };
        let r = self.add(root, None, key);
        self.root = Some(r);
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id).and_then(Option::as_ref)
    }
    fn n(&self, id: NodeId) -> &Node {
        self.nodes[id].as_ref().expect("live node")
    }
    fn nm(&mut self, id: NodeId) -> &mut Node {
        self.nodes[id].as_mut().expect("live node")
    }
    /// Node by key ([`Node::key`]).
    pub fn find(&self, key: &str) -> Option<NodeId> {
        self.keys.get(key).copied()
    }
    /// Live node count.
    pub fn len(&self) -> usize {
        self.nodes.len() - self.free.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The region the last frame laid out into.
    pub fn region(&self) -> Rect {
        self.region
    }

    fn alloc(&mut self, n: Node) -> NodeId {
        if let Some(i) = self.free.pop() {
            self.nodes[i] = Some(n);
            i
        } else {
            self.nodes.push(Some(n));
            self.nodes.len() - 1
        }
    }

    /// Adds `el` and its subtree; returns its id. `key` is used when the element has no id.
    fn add(&mut self, mut el: Element, parent: Option<NodeId>, key: String) -> NodeId {
        let key = el.id.clone().unwrap_or(key);
        let mut kids = std::mem::take(&mut el.children);
        // `.frames(list)`: the element's text becomes one synthetic leaf cycling through `list`.
        let frames = el.motion.iter().find_map(|m| match m {
            Motion::Frames { list, .. } => Some(list.first().cloned().unwrap_or_default()),
            _ => None,
        });
        if let Some(first) = &frames {
            kids.retain(|k| k.kind != ElementKind::Text);
            kids.insert(0, Element::text(first.clone(), el.copy));
        }
        let dynamic = el.hover.is_some()
            || el.active.is_some()
            || el.focus_style.is_some()
            || has_layout_motion(&el);
        let leaf_ctx = match el.kind {
            ElementKind::Text | ElementKind::Input => Some(Leaf::Text {
                text: String::new(),
                ts: Box::new(TextStyle::root(&TextDefaults::default())),
            }),
            ElementKind::Svg => Some(Leaf::Svg { w: 0.0, h: 0.0 }),
            _ => None,
        };
        let measured = leaf_ctx.is_some();
        let ts = taffy_style(&el, &el.style, false);
        let tn = match leaf_ctx {
            Some(c) => self.tree.new_leaf_with_context(ts, c),
            None => self.tree.new_leaf(ts),
        }
        .expect("taffy node");
        let input_text = (el.kind == ElementKind::Input).then(|| (String::new(), false));
        let svg = if el.kind == ElementKind::Svg {
            SvgState::Unloaded
        } else {
            SvgState::NotSvg
        };
        let id = self.alloc(Node {
            el,
            parent,
            children: Vec::new(),
            key: key.clone(),
            rect: Rect::ZERO,
            clip: None,
            drawn: false,
            scroll: None,
            cursor: None,
            tn,
            dynamic,
            eff: None,
            last_taffy: None,
            fg: Rgba::WHITE,
            m_opacity: 1.0,
            spin: None,
            svg,
            vl_range: None,
            frames_leaf: None,
            measured,
            input_text,
        });
        self.keys.entry(key.clone()).or_insert(id);
        let mut child_ids = Vec::with_capacity(kids.len());
        let mut tns = Vec::with_capacity(kids.len());
        for (i, k) in kids.into_iter().enumerate() {
            let ck = format!("{key}.{i}");
            let c = self.add(k, Some(id), ck);
            child_ids.push(c);
            tns.push(self.n(c).tn);
        }
        if frames.is_some() {
            self.nm(id).frames_leaf = child_ids.first().copied();
        }
        self.tree.set_children(tn, &tns).expect("taffy children");
        self.nm(id).children = child_ids;
        id
    }

    /// Removes `id`'s subtree (taffy nodes too).
    fn remove_subtree(&mut self, id: NodeId) {
        let Some(n) = self.nodes[id].take() else {
            return;
        };
        let _ = self.tree.remove(n.tn);
        if self.keys.get(&n.key) == Some(&id) {
            self.keys.remove(&n.key);
        }
        self.free.push(id);
        for c in n.children {
            self.remove_subtree(c);
        }
    }

    // -------------------------------------------------------------------------------------------- frame

    /// Lays out and paints into `out` for the window `region` (the view's block rect).
    pub fn frame(
        &mut self,
        region: Rect,
        cx: &mut RenderCx<'_>,
        out: &mut Vec<DisplayItem>,
    ) -> FrameInfo {
        let mut info = FrameInfo::default();
        let Some(root) = self.root else {
            return info;
        };
        self.region = region;
        let now = cx.now_ms as f64;
        self.motion.begin_frame();
        let root_ts = TextStyle::root(cx.text);
        self.prepare(root, &root_ts, false, cx, now, &mut info.next_wake_ms);
        self.motion.end_frame();
        self.layout(root, definite(region), cx.measure);
        info.layouts = 1;
        // scroll requests + virtual lists need the layout; materializing items needs a second pass.
        let changed = self.scroll_pass(root, cx, &root_ts, now, &mut info.next_wake_ms);
        if changed {
            self.layout(root, definite(region), cx.measure);
            info.layouts += 1;
        }
        self.paint(root, region.x, region.y, None, 1.0, None, cx, out);
        info
    }

    /// The size the content takes when nothing constrains it (max-content; a floating block sizes to this),
    /// at most `max`. A root that draws nothing (`div()`, `display: none`) is 0 × 0.
    pub fn natural_size(&mut self, max: (f32, f32), cx: &mut RenderCx<'_>) -> (f32, f32) {
        let Some(root) = self.root else {
            return (0.0, 0.0);
        };
        let mut wake = None;
        self.motion.begin_frame();
        let root_ts = TextStyle::root(cx.text);
        self.prepare(root, &root_ts, false, cx, cx.now_ms as f64, &mut wake);
        self.motion.end_frame();
        if self.n(root).style().display == Display::None {
            return (0.0, 0.0);
        }
        let avail = TSize {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        };
        self.layout(root, avail, cx.measure);
        let size = self
            .tree
            .layout(self.n(root).tn)
            .map(|l| l.size)
            .unwrap_or_default();
        (size.width.clamp(0.0, max.0), size.height.clamp(0.0, max.1))
    }

    fn layout(&mut self, root: NodeId, avail: TSize<AvailableSpace>, m: &dyn TextMeasure) {
        let tn = self.n(root).tn;
        let _ = self
            .tree
            .compute_layout_with_measure(tn, avail, |inputs, _id, ctx, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known, avail| measure_leaf(known, avail, ctx.map(|c| &*c), m),
                )
            });
    }

    /// Pre-layout pass: effective styles, motion, text styles into leaves. `truncating` = an ancestor truncates.
    fn prepare(
        &mut self,
        id: NodeId,
        parent_ts: &TextStyle,
        truncating: bool,
        cx: &mut RenderCx<'_>,
        now: f64,
        wake: &mut Option<u64>,
    ) {
        let (dynamic, key) = {
            let n = self.n(id);
            (n.dynamic, n.key.clone())
        };
        // ---- effective style
        if dynamic {
            let n = self.n(id);
            // A HoverCard's content shows while the card (its trigger or the content itself) is hovered.
            let hover_key =
                n.el.attr(crate::kit::element::HOVER_KEY_ATTR)
                    .unwrap_or(&key);
            let hovered = cx.ui.hovered.contains(hover_key);
            let active = cx.ui.active.as_deref() == Some(key.as_str());
            let focused = n.el.focus_handle.is_some() && n.el.focus_handle == cx.ui.focused;
            let mut s = n.el.effective_style(hovered, active, focused);
            if s.display != Display::None {
                let motions = n.el.motion.clone();
                self.apply_layout_motion(&key, &motions, &mut s, now, wake);
            }
            self.nm(id).eff = Some(Box::new(s));
        }
        // ---- display: none → nothing below is drawn or animated
        if self.n(id).style().display == Display::None {
            if dynamic {
                let n = self.n(id);
                let t = taffy_style(&n.el, n.style(), truncating);
                if n.last_taffy.as_deref() != Some(&t) {
                    let tn = n.tn;
                    let _ = self.tree.set_style(tn, t.clone());
                    self.nm(id).last_taffy = Some(Box::new(t));
                }
            }
            self.nm(id).drawn = false;
            return;
        }
        // ---- paint-only motion
        let (m_opacity, spin, frames) = {
            let n = self.n(id);
            let base_opacity = n.style().opacity;
            let mut op = 1.0f32;
            let mut spin = None;
            let mut frames = None;
            for m in &n.el.motion {
                match m {
                    Motion::Loop {
                        prop: MotionProp::Opacity,
                        from,
                        to,
                        period_ms,
                        easing,
                    } => {
                        // the loop value replaces the style opacity
                        let v = motion::loop_value(*from, *to, *period_ms, *easing, now);
                        op = if base_opacity > 0.0 {
                            v.clamp(0.0, 1.0) / base_opacity
                        } else {
                            0.0
                        };
                        motion::wake(wake, motion::LOOP_FRAME_MS);
                    }
                    Motion::Spin { ms } => {
                        spin = Some(motion::spin_deg(*ms, now));
                        motion::wake(wake, motion::LOOP_FRAME_MS);
                    }
                    Motion::Frames { list, ms } if !list.is_empty() => {
                        let i = motion::frames_index(list.len(), *ms, now);
                        frames = Some(list[i].clone());
                        motion::wake(wake, motion::frames_wake(*ms, now));
                    }
                    _ => {}
                }
            }
            (op, spin, frames)
        };
        let mut trans_opacity = None;
        {
            let n = self.n(id);
            let target = n.style().opacity;
            let ms: Vec<Motion> =
                n.el.motion
                    .iter()
                    .filter(|m| {
                        matches!(
                            m,
                            Motion::Transition {
                                prop: MotionProp::Opacity,
                                ..
                            } | Motion::Spring {
                                prop: MotionProp::Opacity,
                                ..
                            }
                        )
                    })
                    .cloned()
                    .collect();
            for m in ms {
                let (v, moving) = self.stateful(&key, &m, target, now);
                if moving {
                    motion::wake(wake, motion::TWEEN_FRAME_MS);
                }
                trans_opacity = Some(if target > 0.0 { v / target } else { v });
            }
        }
        {
            let n = self.nm(id);
            n.m_opacity = m_opacity * trans_opacity.unwrap_or(1.0);
            n.spin = spin;
        }
        if let (Some(text), Some(leaf)) = (frames, self.n(id).frames_leaf) {
            let ln = self.nm(leaf);
            ln.el.text = Some(text);
        }
        // ---- text style
        let style = self.n(id).style();
        let own_ts;
        let ts: &TextStyle = if has_text_fields(style) {
            own_ts = parent_ts.inherit(style);
            &own_ts
        } else {
            parent_ts
        };
        let truncating = truncating || style.truncate;
        // ---- taffy style for dynamic nodes / truncating text leaves
        let kind = self.n(id).el.kind;
        if dynamic || (kind == ElementKind::Text && truncating) {
            let n = self.n(id);
            let t = taffy_style(&n.el, n.style(), truncating);
            if n.last_taffy.as_deref() != Some(&t) {
                let tn = n.tn;
                let _ = self.tree.set_style(tn, t.clone());
                self.nm(id).last_taffy = Some(Box::new(t));
            }
        }
        self.nm(id).fg = ts.color;
        // ---- leaves
        if self.n(id).measured {
            self.update_leaf(id, ts, cx);
        }
        let kids = self.n(id).children.clone();
        for c in kids {
            self.prepare(c, ts, truncating, cx, now, wake);
        }
    }

    /// Value of a transition/spring motion for `target`.
    fn stateful(&mut self, key: &str, m: &Motion, target: f32, now: f64) -> (f32, bool) {
        match m {
            Motion::Transition {
                prop,
                duration_ms,
                delay_ms,
                easing,
            } => self
                .motion
                .transition(key, *prop, target, *duration_ms, *delay_ms, *easing, now),
            Motion::Spring {
                prop,
                response_ms,
                damping,
                epsilon,
            } => self
                .motion
                .spring(key, *prop, target, *response_ms, *damping, *epsilon, now),
            _ => (target, false),
        }
    }

    /// Applies left/top/width/height motion values onto `s`.
    fn apply_layout_motion(
        &mut self,
        key: &str,
        motions: &[Motion],
        s: &mut Style,
        now: f64,
        wake: &mut Option<u64>,
    ) {
        fn get(s: &Style, p: MotionProp) -> Option<f32> {
            match p {
                MotionProp::Left => s.inset.left.px(),
                MotionProp::Top => s.inset.top.px(),
                MotionProp::Width => s.width.px(),
                MotionProp::Height => s.height.px(),
                MotionProp::Opacity => None,
            }
        }
        fn set(s: &mut Style, p: MotionProp, v: f32) {
            match p {
                MotionProp::Left => s.inset.left = Length::Px(v),
                MotionProp::Top => s.inset.top = Length::Px(v),
                MotionProp::Width => s.width = Length::Px(v.max(0.0)),
                MotionProp::Height => s.height = Length::Px(v.max(0.0)),
                MotionProp::Opacity => {}
            }
        }
        for m in motions {
            let Some(p) = motion::motion_prop(m).filter(|p| motion::affects_layout(*p)) else {
                continue;
            };
            match m {
                Motion::Loop {
                    from,
                    to,
                    period_ms,
                    easing,
                    ..
                } => {
                    set(
                        s,
                        p,
                        motion::loop_value(*from, *to, *period_ms, *easing, now),
                    );
                    motion::wake(wake, motion::LOOP_FRAME_MS);
                }
                _ => {
                    // transitions/springs animate toward the style's own px value
                    if let Some(target) = get(s, p) {
                        let (v, moving) = self.stateful(key, m, target, now);
                        if moving {
                            motion::wake(wake, motion::TWEEN_FRAME_MS);
                        }
                        set(s, p, v);
                    }
                }
            }
        }
    }

    fn update_leaf(&mut self, id: NodeId, ts: &TextStyle, cx: &mut RenderCx<'_>) {
        let n = self.n(id);
        let tn = n.tn;
        match n.el.kind {
            ElementKind::Text | ElementKind::Input => {
                let text = if n.el.kind == ElementKind::Input {
                    let (t, ph) = input_display(&n.el);
                    self.nm(id).input_text = Some((t.clone(), ph));
                    t
                } else {
                    n.el.text.clone().unwrap_or_default()
                };
                let changed = match self.tree.get_node_context(tn) {
                    Some(Leaf::Text { text: t, ts: s }) => *t != text || **s != *ts,
                    _ => true,
                };
                if changed {
                    let _ = self.tree.set_node_context(
                        tn,
                        Some(Leaf::Text {
                            text,
                            ts: Box::new(ts.clone()),
                        }),
                    );
                }
            }
            ElementKind::Svg => {
                if matches!(n.svg, SvgState::Unloaded) {
                    let src = n.el.src.clone().unwrap_or_default();
                    let st = match cx.assets.svg(&src) {
                        Some(p) => {
                            let (w, h) = p.intrinsic();
                            let _ = self.tree.set_node_context(tn, Some(Leaf::Svg { w, h }));
                            SvgState::Loaded(p)
                        }
                        None => SvgState::Missing,
                    };
                    self.nm(id).svg = st;
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------------------------------------- scroll

    /// Scroll requests and virtual-list materialization. Returns true when the tree changed (re-layout).
    fn scroll_pass(
        &mut self,
        id: NodeId,
        cx: &mut RenderCx<'_>,
        parent_ts: &TextStyle,
        now: f64,
        wake: &mut Option<u64>,
    ) -> bool {
        let n = self.n(id);
        let style = n.style();
        if style.display == Display::None {
            return false;
        }
        let own_ts;
        let ts: &TextStyle = if has_text_fields(style) {
            own_ts = parent_ts.inherit(style);
            &own_ts
        } else {
            parent_ts
        };
        let truncating = ts.truncate;
        let mut changed = false;
        let is_vl = n.el.virtual_list.is_some();
        let scrolls =
            is_vl || style.overflow_x == Overflow::Scroll || style.overflow_y == Overflow::Scroll;
        if scrolls {
            let key = n.key.clone();
            // pending scroll_to_* request
            if let Some(h) = n.el.scroll_handle.clone() {
                if let Some(t) = cx.host.take_scroll_target(&h) {
                    let off = self.target_offset(id, t);
                    if let Some(off) = off {
                        cx.ui.scroll.insert(key.clone(), off);
                    }
                }
            }
            if is_vl {
                changed |= self.materialize(id, cx, ts, truncating, now, wake);
            }
        }
        let kids = self.n(id).children.clone();
        for c in kids {
            changed |= self.scroll_pass(c, cx, ts, now, wake);
        }
        changed
    }

    /// Item extents of a virtual list: (start offsets, total).
    fn vl_offsets(el: &Element) -> (Vec<f32>, f32) {
        let Some(vl) = &el.virtual_list else {
            return (Vec::new(), 0.0);
        };
        let mut offs = Vec::with_capacity(vl.count);
        let mut acc = 0.0;
        for i in 0..vl.count {
            offs.push(acc);
            let s = if vl.sizes.len() == 1 {
                vl.sizes[0]
            } else {
                vl.sizes.get(i).copied().unwrap_or(0.0)
            };
            acc += s.max(0.0);
        }
        (offs, acc)
    }

    fn padding_box_size(&self, id: NodeId) -> (f32, f32) {
        let l = self.tree.layout(self.n(id).tn).expect("laid out");
        (
            (l.size.width - l.border.left - l.border.right).max(0.0),
            (l.size.height - l.border.top - l.border.bottom).max(0.0),
        )
    }

    /// Offset that satisfies a scroll request, from the current layout.
    fn target_offset(&self, id: NodeId, t: ScrollTarget) -> Option<(f32, f32)> {
        let n = self.n(id);
        let (vw, vh) = self.padding_box_size(id);
        let (content, _) = self.content_size(id);
        let cur = n.scroll.map(|s| s.offset).unwrap_or((0.0, 0.0));
        let horizontal = n.el.virtual_list.as_ref().is_some_and(|v| v.horizontal)
            || (n.style().overflow_x == Overflow::Scroll
                && n.style().overflow_y != Overflow::Scroll);
        let (vp, c) = if horizontal {
            (vw, content.0)
        } else {
            (vh, content.1)
        };
        let max = (c - vp).max(0.0);
        let along = |v: f32| -> (f32, f32) {
            let v = v.clamp(0.0, max);
            if horizontal {
                (v, cur.1)
            } else {
                (cur.0, v)
            }
        };
        match t {
            ScrollTarget::Bottom => Some(along(max)),
            ScrollTarget::Item { index, center } => {
                let (start, size) = if n.el.virtual_list.is_some() {
                    let (offs, total) = Self::vl_offsets(&n.el);
                    let s = *offs.get(index)?;
                    let e = offs.get(index + 1).copied().unwrap_or(total);
                    (s, e - s)
                } else {
                    let c = *n.children.get(index)?;
                    let l = self.tree.layout(self.n(c).tn).ok()?;
                    let pl = self.tree.layout(n.tn).ok()?;
                    if horizontal {
                        (l.location.x - pl.border.left, l.size.width)
                    } else {
                        (l.location.y - pl.border.top, l.size.height)
                    }
                };
                let curv = if horizontal { cur.0 } else { cur.1 };
                let v = if center {
                    start + size / 2.0 - vp / 2.0
                } else if n.el.virtual_list.is_some() || start < curv {
                    start
                } else if start + size > curv + vp {
                    start + size - vp
                } else {
                    curv
                };
                Some(along(v))
            }
        }
    }

    /// (content size incl. padding, ≥ viewport) and the padding box size of a node, from the current layout.
    fn content_size(&self, id: NodeId) -> ((f32, f32), (f32, f32)) {
        let n = self.n(id);
        let (vw, vh) = self.padding_box_size(id);
        if let Some(vl) = &n.el.virtual_list {
            let (_, total) = Self::vl_offsets(&n.el);
            return if vl.horizontal {
                ((total.max(vw), vh), (vw, vh))
            } else {
                ((vw, total.max(vh)), (vw, vh))
            };
        }
        let pl = self.tree.layout(n.tn).expect("laid out");
        let (mut w, mut h) = (0.0f32, 0.0f32);
        for c in &n.children {
            let cn = self.n(*c);
            if cn.style().display == Display::None {
                continue;
            }
            let l = self.tree.layout(cn.tn).expect("laid out");
            w = w.max(l.location.x - pl.border.left + l.size.width + l.margin.right);
            h = h.max(l.location.y - pl.border.top + l.size.height + l.margin.bottom);
        }
        w += pl.padding.right;
        h += pl.padding.bottom;
        ((w.max(vw), h.max(vh)), (vw, vh))
    }

    /// Renders a virtual list's visible range if it changed. Returns true when items changed.
    fn materialize(
        &mut self,
        id: NodeId,
        cx: &mut RenderCx<'_>,
        ts: &TextStyle,
        truncating: bool,
        now: f64,
        wake: &mut Option<u64>,
    ) -> bool {
        let (key, horizontal, count) = {
            let n = self.n(id);
            let vl = n.el.virtual_list.as_ref().expect("virtual list");
            (n.key.clone(), vl.horizontal, vl.count)
        };
        let (offs, total) = Self::vl_offsets(&self.n(id).el);
        let (vw, vh) = self.padding_box_size(id);
        let vp = if horizontal { vw } else { vh };
        let off = cx.ui.scroll.get(&key).copied().unwrap_or((0.0, 0.0));
        let o = if horizontal { off.0 } else { off.1 };
        let o = o.clamp(0.0, (total - vp).max(0.0));
        let start = offs
            .partition_point(|s| *s <= o)
            .saturating_sub(1)
            .min(count);
        let mut end = start;
        while end < count && offs[end] < o + vp {
            end += 1;
        }
        // an empty viewport (not laid out yet) still shows the first item so the list gets a cross size
        if end == start && start < count && vp <= 0.0 {
            end = start + 1;
        }
        let range = start..end;
        if self.n(id).vl_range.as_ref() == Some(&range) {
            return false;
        }
        for c in std::mem::take(&mut self.nm(id).children) {
            self.remove_subtree(c);
        }
        let items = {
            let n = self.n(id);
            cx.host.virtual_items(&n.el, range.clone())
        };
        let mut ids = Vec::new();
        let mut tns = Vec::new();
        for (j, mut item) in items.into_iter().enumerate() {
            let i = range.start + j;
            if i >= count {
                break;
            }
            let size = offs.get(i + 1).copied().unwrap_or(total) - offs[i];
            // place the item on the list's axis; it fills the cross axis
            item.style.position = Position::Absolute;
            if horizontal {
                item.style.inset.left = Length::Px(offs[i]);
                item.style.inset.top = Length::ZERO;
                item.style.inset.bottom = Length::ZERO;
                item.style.width = Length::Px(size);
            } else {
                item.style.inset.top = Length::Px(offs[i]);
                item.style.inset.left = Length::ZERO;
                item.style.inset.right = Length::ZERO;
                item.style.height = Length::Px(size);
            }
            let c = self.add(item, Some(id), format!("{key}[{i}]"));
            ids.push(c);
            tns.push(self.n(c).tn);
        }
        let tn = self.n(id).tn;
        let _ = self.tree.set_children(tn, &tns);
        self.nm(id).children = ids.clone();
        self.nm(id).vl_range = Some(range);
        for c in ids {
            self.prepare(c, ts, truncating, cx, now, wake);
        }
        true
    }

    // -------------------------------------------------------------------------------------------- paint

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        id: NodeId,
        ox: f32,
        oy: f32,
        clip: Option<Rect>,
        opacity: f32,
        spin: Option<f32>,
        cx: &mut RenderCx<'_>,
        out: &mut Vec<DisplayItem>,
    ) {
        let (rect, style_display) = {
            let n = self.n(id);
            let l = self.tree.layout(n.tn).expect("laid out");
            (
                Rect::new(
                    ox + l.location.x,
                    oy + l.location.y,
                    l.size.width,
                    l.size.height,
                ),
                n.style().display,
            )
        };
        if style_display == Display::None {
            self.mark_undrawn(id);
            return;
        }
        let visible = |r: &Rect| clip.is_none_or(|c| c.intersect(r).is_some());
        let (opacity, spin, cursor) = {
            let n = self.n(id);
            let s = n.style();
            (opacity * s.opacity * n.m_opacity, n.spin.or(spin), s.cursor)
        };
        {
            let n = self.nm(id);
            n.rect = rect;
            n.clip = clip;
            n.drawn = true;
            n.cursor = cursor;
        }
        let show = opacity > 0.0 && visible(&rect);
        let n = self.n(id);
        let style = n.style();
        if show {
            paint::paint_box(out, rect, style, opacity);
        }
        // ---- clip + scroll
        let clip_spec = paint::clip_for(&rect, style);
        let scrolls = n.el.virtual_list.is_some()
            || style.overflow_x == Overflow::Scroll
            || style.overflow_y == Overflow::Scroll;
        let mut sb = None;
        if scrolls {
            let (content, (vw, vh)) = self.content_size(id);
            let style = n.style();
            let axes = match &n.el.virtual_list {
                Some(vl) => (vl.horizontal, !vl.horizontal),
                None => (
                    style.overflow_x == Overflow::Scroll,
                    style.overflow_y == Overflow::Scroll,
                ),
            };
            let req = cx.ui.scroll.get(&n.key).copied().unwrap_or((0.0, 0.0));
            let max = ((content.0 - vw).max(0.0), (content.1 - vh).max(0.0));
            let offset = (
                if axes.0 { req.0.clamp(0.0, max.0) } else { 0.0 },
                if axes.1 { req.1.clamp(0.0, max.1) } else { 0.0 },
            );
            let viewport = paint::inner_rect(&rect, &style.border_widths);
            sb = Some(ScrollBox {
                offset,
                content,
                viewport: Rect::new(viewport.x, viewport.y, vw, vh),
                axes,
            });
        }
        let key = n.key.clone();
        let handle = n.el.scroll_handle.clone();
        if let Some(s) = sb {
            if s.offset != (0.0, 0.0) || cx.ui.scroll.contains_key(&key) {
                cx.ui.scroll.insert(key.clone(), s.offset);
            }
            if let Some(h) = &handle {
                cx.host.sync_scroll(h, &s);
            }
        }
        self.nm(id).scroll = sb;
        let mut child_clip = clip;
        if let Some((cr, radius)) = clip_spec {
            out.push(DisplayItem::PushClip { rect: cr, radius });
            child_clip = Some(match clip {
                Some(c) => c.intersect(&cr).unwrap_or(Rect::new(cr.x, cr.y, 0.0, 0.0)),
                None => cr,
            });
        }
        // ---- content
        if show {
            self.paint_content(id, rect, opacity, spin, cx, out);
        }
        // ---- children
        let (sx, sy) = sb.map(|s| s.offset).unwrap_or((0.0, 0.0));
        let kids = self.n(id).children.clone();
        for c in kids {
            self.paint(
                c,
                rect.x - sx,
                rect.y - sy,
                child_clip,
                opacity,
                spin,
                cx,
                out,
            );
        }
        // ---- scrollbar thumbs (over the content, inside the clip)
        if let Some(s) = sb {
            let n = self.n(id);
            let st = n.style();
            let mode = st.scrollbar_mode.unwrap_or_default();
            let wants = |axis_bar: bool| {
                axis_bar
                    && (mode == crate::kit::style::ScrollbarMode::Always
                        || cx.ui.hovered.contains(&key))
            };
            if wants(st.scrollbar_y) && s.axes.1 {
                if let Some(t) = paint::thumb(&s.viewport, true, s.content.1, s.offset.1) {
                    out.push(paint::thumb_item(t, n.fg, opacity));
                }
            }
            if wants(st.scrollbar_x) && s.axes.0 {
                if let Some(t) = paint::thumb(&s.viewport, false, s.content.0, s.offset.0) {
                    out.push(paint::thumb_item(t, n.fg, opacity));
                }
            }
        }
        if clip_spec.is_some() {
            out.push(DisplayItem::PopClip);
        }
    }

    fn mark_undrawn(&mut self, id: NodeId) {
        let kids = {
            let n = self.nm(id);
            n.drawn = false;
            n.children.clone()
        };
        for c in kids {
            self.mark_undrawn(c);
        }
    }

    fn paint_content(
        &self,
        id: NodeId,
        rect: Rect,
        opacity: f32,
        spin: Option<f32>,
        cx: &mut RenderCx<'_>,
        out: &mut Vec<DisplayItem>,
    ) {
        let n = self.n(id);
        match n.el.kind {
            ElementKind::Text | ElementKind::Input => {
                let Some(Leaf::Text { text, ts }) = self.tree.get_node_context(n.tn) else {
                    return;
                };
                if n.el.attr("editor") == Some("true") {
                    let data = n.el.input.as_ref().and_then(|o| {
                        o.downcast_ref::<InputStateData>()
                            .map(|d| (d.value.clone(), d.options.clone()))
                    });
                    if let Some((value, options)) = data {
                        super::code::editor_items(
                            out, cx.measure, rect, &value, &ts.font, ts.color, &options, opacity,
                        );
                        return;
                    }
                }
                let placeholder = n.input_text.as_ref().is_some_and(|(_, p)| *p);
                let mut ts2;
                let ts: &TextStyle = if placeholder {
                    ts2 = (**ts).clone();
                    ts2.color = ts2.color.with_alpha_mul(0.5);
                    &ts2
                } else {
                    ts
                };
                text_items(out, rect, text, ts, opacity, cx.measure);
                if n.el.kind == ElementKind::Input {
                    input_extras(out, n, rect, ts, opacity, cx);
                }
            }
            ElementKind::Svg => {
                if let SvgState::Loaded(p) = &n.svg {
                    out.push(DisplayItem::Svg {
                        rect,
                        paths: p.clone(),
                        tint: Some(n.fg),
                        rotate_deg: spin.unwrap_or(0.0),
                        opacity,
                    });
                }
            }
            ElementKind::Image => {
                let src = n.el.src.clone().unwrap_or_default();
                // `image("x.svg")`: the host's image decoder (ImageIO) has no SVG, so draw it with the svg
                // subset in its own colors (no tint), fitted like `svg()` (xMidYMid meet).
                if is_svg_src(&src) {
                    if let Some(p) = cx.assets.svg(&src) {
                        out.push(DisplayItem::Svg {
                            rect,
                            paths: p,
                            tint: None,
                            rotate_deg: spin.unwrap_or(0.0),
                            opacity,
                        });
                    }
                    return;
                }
                let fit = match n.el.attr("object_fit").unwrap_or("") {
                    "cover" => ImageFit::Cover,
                    "fill" => ImageFit::Fill,
                    "scale_down" | "scale-down" => ImageFit::ScaleDown,
                    "none" => ImageFit::None,
                    _ => ImageFit::Contain,
                };
                out.push(DisplayItem::Image {
                    rect,
                    path: cx.assets.resolve(&src),
                    fit,
                    radius: paint::clamp_radius(n.style().radius, &rect),
                    opacity,
                    grayscale: n.el.attr("grayscale") == Some("true"),
                });
            }
            ElementKind::Div => {}
        }
    }

    // -------------------------------------------------------------------------------------------- queries (h08)

    /// The node chain under (x, y), innermost (topmost painted) first, up to the root. Empty = nothing hit.
    /// Respects clips and `display: none`; later siblings win (paint order).
    pub fn hit_test(&self, x: f32, y: f32) -> Vec<NodeId> {
        let Some(root) = self.root else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(hit) = self.hit(root, x, y) {
            let mut cur = Some(hit);
            while let Some(c) = cur {
                out.push(c);
                cur = self.n(c).parent;
            }
        }
        out
    }

    fn hit(&self, id: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let n = self.n(id);
        if !n.drawn {
            return None;
        }
        for c in n.children.iter().rev() {
            if let Some(h) = self.hit(*c, x, y) {
                return Some(h);
            }
        }
        let in_clip = n.clip.is_none_or(|c| c.contains(x, y));
        (in_clip && n.rect.contains(x, y)).then_some(id)
    }

    /// A virtual list's row: (the list, the row's item index), when `id` is a materialized item of one.
    pub fn vl_item(&self, id: NodeId) -> Option<(NodeId, usize)> {
        let list = self.node(id)?.parent?;
        let l = self.node(list)?;
        l.el.virtual_list.as_ref()?;
        let range = l.vl_range.as_ref()?;
        let pos = l.children.iter().position(|c| *c == id)?;
        Some((list, range.start + pos))
    }

    /// Nearest scroll area in `chain` (from [`Self::hit_test`]) that can still move by (dx, dy).
    pub fn scroll_target(&self, chain: &[NodeId], dx: f32, dy: f32) -> Option<NodeId> {
        chain.iter().copied().find(|id| {
            let Some(s) = self.n(*id).scroll else {
                return false;
            };
            let (mx, my) = s.max_offset();
            let can_x =
                s.axes.0 && ((dx > 0.0 && s.offset.0 < mx) || (dx < 0.0 && s.offset.0 > 0.0));
            let can_y =
                s.axes.1 && ((dy > 0.0 && s.offset.1 < my) || (dy < 0.0 && s.offset.1 > 0.0));
            can_x || can_y
        })
    }

    /// Scrolls node `id` by (dx, dy) content px (positive = toward the end). Returns true if it moved.
    /// Takes effect on the next frame (virtual lists render their new range then).
    pub fn scroll_by(&mut self, id: NodeId, dx: f32, dy: f32, ui: &mut UiState) -> bool {
        let Some(n) = self.node(id) else {
            return false;
        };
        let Some(s) = n.scroll else {
            return false;
        };
        let (mx, my) = s.max_offset();
        let nx = if s.axes.0 {
            (s.offset.0 + dx).clamp(0.0, mx)
        } else {
            s.offset.0
        };
        let ny = if s.axes.1 {
            (s.offset.1 + dy).clamp(0.0, my)
        } else {
            s.offset.1
        };
        if (nx, ny) == s.offset {
            return false;
        }
        ui.scroll.insert(n.key.clone(), (nx, ny));
        let n = self.nm(id);
        if let Some(sc) = &mut n.scroll {
            sc.offset = (nx, ny);
        }
        true
    }

    /// Effective cursor for a hit chain: the innermost node that sets one.
    pub fn cursor(&self, chain: &[NodeId]) -> CursorKind {
        chain
            .iter()
            .find_map(|id| self.n(*id).cursor)
            .unwrap_or_default()
    }

    /// Ids of every drawn node in paint order (pre-order).
    pub fn drawn(&self) -> Vec<NodeId> {
        let mut v = Vec::new();
        if let Some(r) = self.root {
            self.collect(r, &mut v);
        }
        v
    }

    fn collect(&self, id: NodeId, v: &mut Vec<NodeId>) {
        let n = self.n(id);
        if !n.drawn {
            return;
        }
        v.push(id);
        for c in &n.children {
            self.collect(*c, v);
        }
    }
}

// ------------------------------------------------------------------------------------------------ leaves

fn measure_leaf(
    known: TSize<Option<f32>>,
    avail: TSize<AvailableSpace>,
    ctx: Option<&Leaf>,
    m: &dyn TextMeasure,
) -> TSize<f32> {
    if let TSize {
        width: Some(width),
        height: Some(height),
    } = known
    {
        return TSize { width, height };
    }
    match ctx {
        None => TSize::ZERO,
        Some(Leaf::Svg { w, h }) => {
            let (w, h) = (*w, *h);
            match (known.width, known.height) {
                (Some(kw), None) if w > 0.0 => TSize {
                    width: kw,
                    height: kw * h / w,
                },
                (None, Some(kh)) if h > 0.0 => TSize {
                    width: kh * w / h,
                    height: kh,
                },
                _ => TSize {
                    width: known.width.unwrap_or(w),
                    height: known.height.unwrap_or(h),
                },
            }
        }
        Some(Leaf::Text { text, ts }) => {
            let max_w = known.width.or(match avail.width {
                AvailableSpace::Definite(w) => Some(w),
                AvailableSpace::MinContent => Some(text::min_content(m, text, ts)),
                AvailableSpace::MaxContent => None,
            });
            let (w, h) = text::measure(m, text, ts, max_w);
            let w = match (known.width, ts.single_line(), max_w) {
                (Some(k), _, _) => k,
                (None, false, Some(mw)) => w.min(mw.max(0.0)),
                _ => w,
            };
            TSize {
                width: w,
                height: known.height.unwrap_or(h),
            }
        }
    }
}

/// Text (value or placeholder) an input shows, and whether it is the placeholder.
fn input_display(el: &Element) -> (String, bool) {
    let Some(obj) = &el.input else {
        return (String::new(), false);
    };
    let Some(d) = obj.downcast_ref::<InputStateData>() else {
        return (String::new(), false);
    };
    let (mut text, ph) = if d.value.is_empty() {
        (d.placeholder.clone(), true)
    } else if d.masked {
        ("•".repeat(d.value.chars().count()), false)
    } else {
        (d.value.clone(), false)
    };
    // A textarea is at least `rows` lines tall (`set_rows`, `rows`, `set_auto_grow`'s minimum, GK:21412): pad the
    // measured text with empty lines.
    if d.options.contains_key("textarea") {
        let rows = ["set_auto_grow", "set_rows", "rows"]
            .iter()
            .find_map(|k| d.options.get(*k).and_then(serde_json::Value::as_f64))
            .unwrap_or(1.0)
            .clamp(1.0, 200.0) as usize;
        let lines = text.split('\n').count();
        if lines < rows {
            text.push_str(&"\n".repeat(rows - lines));
        }
    }
    (text, ph)
}

/// Text item (+ text background and underline rects) for a text leaf.
fn text_items(
    out: &mut Vec<DisplayItem>,
    rect: Rect,
    text: &str,
    ts: &TextStyle,
    opacity: f32,
    m: &dyn TextMeasure,
) {
    if text.is_empty() {
        return;
    }
    let shown = if ts.truncate {
        text::ellipsize(m, text, &ts.font, rect.w)
    } else {
        text.to_string()
    };
    let nat = text::natural_line(m, &ts.font);
    let line = ts.line_px(nat);
    if ts.bg.is_some() || ts.underline {
        let (tw, _) = text::measure(m, &shown, ts, Some(rect.w));
        let tw = tw.min(rect.w);
        let x = match ts.align {
            TextAlign::Left => rect.x,
            TextAlign::Center => rect.x + (rect.w - tw) / 2.0,
            TextAlign::Right => rect.right() - tw,
        };
        if let Some(bg) = ts.bg {
            out.push(DisplayItem::Rect {
                rect: Rect::new(x, rect.y, tw, rect.h),
                fill: Some(Paint::Solid(bg)),
                radius: Corners::ZERO,
                border: None,
                shadow: None,
                opacity,
            });
        }
        if ts.underline {
            out.push(DisplayItem::Rect {
                rect: Rect::new(x, rect.y + line - 1.0, tw, 1.0),
                fill: Some(Paint::Solid(ts.color)),
                radius: Corners::ZERO,
                border: None,
                shadow: None,
                opacity,
            });
        }
    }
    out.push(DisplayItem::Text {
        rect,
        text: shown,
        font: ts.font.clone(),
        color: ts.color,
        align: ts.align,
        truncate: ts.truncate,
        line_height: line,
        opacity,
    });
}

/// Selection highlight and caret of a focused input (single line).
fn input_extras(
    out: &mut Vec<DisplayItem>,
    n: &Node,
    rect: Rect,
    ts: &TextStyle,
    opacity: f32,
    cx: &RenderCx<'_>,
) {
    let Some(obj) = &n.el.input else { return };
    let Some(d) = obj.downcast_ref::<InputStateData>() else {
        return;
    };
    if cx.ui.focused != Some(d.focus_id) {
        return;
    }
    let shown: String = if d.masked {
        "•".repeat(d.value.chars().count())
    } else {
        d.value.clone()
    };
    let x_at = |u16_idx: usize| -> f32 {
        // UTF-16 index → char prefix
        let mut acc = 0usize;
        let mut prefix = String::new();
        for ch in shown.chars() {
            if acc >= u16_idx {
                break;
            }
            acc += ch.len_utf16();
            prefix.push(ch);
        }
        cx.measure.measure(&prefix, &ts.font, None).0
    };
    let nat = text::natural_line(cx.measure, &ts.font);
    let h = ts.line_px(nat).min(rect.h.max(nat));
    let (a, b) = (
        d.selection.0.min(d.selection.1),
        d.selection.0.max(d.selection.1),
    );
    if a != b {
        let (xa, xb) = (x_at(a), x_at(b));
        out.push(DisplayItem::Rect {
            rect: Rect::new(rect.x + xa, rect.y, xb - xa, h),
            fill: Some(Paint::Solid(ts.color.with_alpha_mul(0.25))),
            radius: Corners::ZERO,
            border: None,
            shadow: None,
            opacity,
        });
    }
    let xc = x_at(d.selection.1);
    out.push(DisplayItem::Rect {
        rect: Rect::new(rect.x + xc, rect.y, 1.0, h),
        fill: Some(Paint::Solid(ts.color)),
        radius: Corners::ZERO,
        border: None,
        shadow: None,
        opacity,
    });
}

// ------------------------------------------------------------------------------------------------ one-shot

/// Lays out and paints one element tree once (no JS host, no hover). Handy for tests and previews.
pub fn render_once(
    root: Element,
    region: Rect,
    measure: &dyn TextMeasure,
    assets: &mut Assets,
    text: &TextDefaults,
    now_ms: u64,
) -> (Vec<DisplayItem>, Scene, FrameInfo) {
    let mut scene = Scene::new(root);
    let mut ui = UiState::default();
    let mut host = NoHost;
    let mut out = Vec::new();
    let info = {
        let mut cx = RenderCx {
            measure,
            assets,
            ui: &mut ui,
            host: &mut host,
            text,
            now_ms,
        };
        scene.frame(region, &mut cx, &mut out)
    };
    (out, scene, info)
}
