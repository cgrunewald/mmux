//! `Style`: one struct with layout (→ [`taffy::Style`] via [`Style::to_taffy`]) and paint/text fields.
//!
//! Builders never poke fields directly: every gpui-kit style method becomes one or more [`StyleOp`]s, and
//! [`Style::apply`] is the single place that maps an op onto fields. That is what lets `hover(s => …)`,
//! `active(…)` and `focus(…)` record a [`Refinement`] (the ops in order) that h07 replays on top of the base
//! style while the element is hovered / pressed / focused: only the fields the closure touched change.
//!
//! Text fields are `Option`: `None` = inherit from the parent (GPUI text styles cascade). h07 resolves them.

use crate::kit::parse::Length;
use crate::{CursorKind, Paint, Rgba, Shadow, TextAlign};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    /// GPUI's default for `div()`.
    #[default]
    Block,
    Flex,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Relative,
    Absolute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    Column,
    RowReverse,
    ColumnReverse,
}

/// Cross-axis alignment (`items_*`, `self_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    End,
    Center,
    Baseline,
    Stretch,
}

/// Main-axis distribution (`justify_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Justify {
    Start,
    End,
    Center,
    Between,
    Around,
    Evenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

/// `line_height`: a bare number is a multiplier of the font size, a string a length (GK:1410).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Mul(f32),
    Px(f32),
}

/// `Scrollbar.mode(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarMode {
    #[default]
    Scrolling,
    Hover,
    Always,
}

/// Per-side values, CSS order.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl<T: Copy> Edges<T> {
    pub const fn all(v: T) -> Self {
        Edges {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
    fn set(&mut self, sides: Sides, v: T) {
        if sides.0 & Sides::T.0 != 0 {
            self.top = v;
        }
        if sides.0 & Sides::R.0 != 0 {
            self.right = v;
        }
        if sides.0 & Sides::B.0 != 0 {
            self.bottom = v;
        }
        if sides.0 & Sides::L.0 != 0 {
            self.left = v;
        }
    }
}

/// A set of sides (bit mask).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sides(pub u8);

impl Sides {
    pub const T: Sides = Sides(1);
    pub const R: Sides = Sides(2);
    pub const B: Sides = Sides(4);
    pub const L: Sides = Sides(8);
    pub const X: Sides = Sides(2 | 8);
    pub const Y: Sides = Sides(1 | 4);
    pub const ALL: Sides = Sides(15);
}

/// A set of corners (bit mask).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CornerSet(pub u8);

impl CornerSet {
    pub const TL: CornerSet = CornerSet(1);
    pub const TR: CornerSet = CornerSet(2);
    pub const BR: CornerSet = CornerSet(4);
    pub const BL: CornerSet = CornerSet(8);
    pub const TOP: CornerSet = CornerSet(1 | 2);
    pub const BOTTOM: CornerSet = CornerSet(4 | 8);
    pub const LEFT: CornerSet = CornerSet(1 | 8);
    pub const RIGHT: CornerSet = CornerSet(2 | 4);
    pub const ALL: CornerSet = CornerSet(15);
}

/// Axis set for gap / overflow / scrollbars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Axes {
    pub x: bool,
    pub y: bool,
}

impl Axes {
    pub const X: Axes = Axes { x: true, y: false };
    pub const Y: Axes = Axes { x: false, y: true };
    pub const BOTH: Axes = Axes { x: true, y: true };
}

/// `rounded_full` radius (GPUI: 9999px).
pub const RADIUS_FULL: f32 = 9999.0;

/// Everything an element's styling methods can set.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    // ---- layout
    pub display: Display,
    pub position: Position,
    /// top/right/bottom/left offsets; `Auto` = unset.
    pub inset: Edges<Length>,
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub min_height: Length,
    pub max_width: Length,
    pub max_height: Length,
    pub margin: Edges<Length>,
    pub padding: Edges<Length>,
    /// Border widths in px.
    pub border_widths: Edges<f32>,
    pub flex_direction: FlexDirection,
    pub flex_wrap: bool,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    pub align_items: Option<Align>,
    pub align_self: Option<Align>,
    pub justify_content: Option<Justify>,
    /// (column gap = x, row gap = y)
    pub gap_x: Length,
    pub gap_y: Length,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub aspect_ratio: Option<f32>,
    // ---- paint
    pub background: Option<Paint>,
    pub border_color: Option<Rgba>,
    pub border_dashed: bool,
    pub radius: crate::Corners,
    pub shadows: Vec<Shadow>,
    pub opacity: f32,
    pub cursor: Option<CursorKind>,
    /// `*_scrollbar` variants draw a scrollbar on that axis.
    pub scrollbar_x: bool,
    pub scrollbar_y: bool,
    pub scrollbar_mode: Option<ScrollbarMode>,
    // ---- text (None = inherit)
    pub text_color: Option<Rgba>,
    pub text_bg: Option<Rgba>,
    pub text_size: Option<f32>,
    pub font_family: Option<String>,
    pub font_weight: Option<u16>,
    pub italic: Option<bool>,
    pub line_height: Option<LineHeight>,
    pub text_align: Option<TextAlign>,
    /// Single line, ellipsis on overflow (`truncate()`).
    pub truncate: bool,
    pub nowrap: Option<bool>,
    pub underline: Option<bool>,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            display: Display::Block,
            position: Position::Relative,
            inset: Edges::all(Length::Auto),
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            margin: Edges::all(Length::ZERO),
            padding: Edges::all(Length::ZERO),
            border_widths: Edges::all(0.0),
            flex_direction: FlexDirection::Row,
            flex_wrap: false,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            align_items: None,
            align_self: None,
            justify_content: None,
            gap_x: Length::ZERO,
            gap_y: Length::ZERO,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            aspect_ratio: None,
            background: None,
            border_color: None,
            border_dashed: false,
            radius: crate::Corners::ZERO,
            shadows: Vec::new(),
            opacity: 1.0,
            cursor: None,
            scrollbar_x: false,
            scrollbar_y: false,
            scrollbar_mode: None,
            text_color: None,
            text_bg: None,
            text_size: None,
            font_family: None,
            font_weight: None,
            italic: None,
            line_height: None,
            text_align: None,
            truncate: false,
            nowrap: None,
            underline: None,
        }
    }
}

/// One style change. Every gpui-kit style method lowers to a fixed sequence of these.
#[derive(Debug, Clone, PartialEq)]
pub enum StyleOp {
    Display(Display),
    Position(Position),
    Inset(Sides, Length),
    Width(Length),
    Height(Length),
    MinWidth(Length),
    MinHeight(Length),
    MaxWidth(Length),
    MaxHeight(Length),
    Margin(Sides, Length),
    Padding(Sides, Length),
    BorderWidth(Sides, f32),
    BorderColor(Rgba),
    BorderDashed(bool),
    Radius(CornerSet, f32),
    FlexDirection(FlexDirection),
    FlexWrap(bool),
    FlexGrow(f32),
    FlexShrink(f32),
    FlexBasis(Length),
    AlignItems(Align),
    AlignSelf(Align),
    Justify(Justify),
    Gap(Axes, Length),
    Overflow(Axes, Overflow),
    Scrollbar(Axes),
    ScrollbarMode(ScrollbarMode),
    AspectRatio(f32),
    Background(Paint),
    Opacity(f32),
    Shadows(Vec<Shadow>),
    Cursor(CursorKind),
    TextColor(Rgba),
    TextBg(Rgba),
    TextSize(f32),
    FontFamily(String),
    FontWeight(u16),
    Italic(bool),
    LineHeight(LineHeight),
    TextAlign(TextAlign),
    Truncate,
    NoWrap(bool),
    Underline(bool),
}

impl Style {
    /// Applies one op. The only place ops touch fields.
    pub fn apply(&mut self, op: &StyleOp) {
        match op {
            StyleOp::Display(d) => self.display = *d,
            StyleOp::Position(p) => self.position = *p,
            StyleOp::Inset(s, l) => self.inset.set(*s, *l),
            StyleOp::Width(l) => self.width = *l,
            StyleOp::Height(l) => self.height = *l,
            StyleOp::MinWidth(l) => self.min_width = *l,
            StyleOp::MinHeight(l) => self.min_height = *l,
            StyleOp::MaxWidth(l) => self.max_width = *l,
            StyleOp::MaxHeight(l) => self.max_height = *l,
            StyleOp::Margin(s, l) => self.margin.set(*s, *l),
            StyleOp::Padding(s, l) => self.padding.set(*s, *l),
            StyleOp::BorderWidth(s, w) => self.border_widths.set(*s, *w),
            StyleOp::BorderColor(c) => self.border_color = Some(*c),
            StyleOp::BorderDashed(b) => self.border_dashed = *b,
            StyleOp::Radius(c, r) => {
                let r = *r;
                if c.0 & CornerSet::TL.0 != 0 {
                    self.radius.tl = r;
                }
                if c.0 & CornerSet::TR.0 != 0 {
                    self.radius.tr = r;
                }
                if c.0 & CornerSet::BR.0 != 0 {
                    self.radius.br = r;
                }
                if c.0 & CornerSet::BL.0 != 0 {
                    self.radius.bl = r;
                }
            }
            StyleOp::FlexDirection(d) => self.flex_direction = *d,
            StyleOp::FlexWrap(w) => self.flex_wrap = *w,
            StyleOp::FlexGrow(g) => self.flex_grow = *g,
            StyleOp::FlexShrink(s) => self.flex_shrink = *s,
            StyleOp::FlexBasis(l) => self.flex_basis = *l,
            StyleOp::AlignItems(a) => self.align_items = Some(*a),
            StyleOp::AlignSelf(a) => self.align_self = Some(*a),
            StyleOp::Justify(j) => self.justify_content = Some(*j),
            StyleOp::Gap(a, l) => {
                if a.x {
                    self.gap_x = *l;
                }
                if a.y {
                    self.gap_y = *l;
                }
            }
            StyleOp::Overflow(a, o) => {
                if a.x {
                    self.overflow_x = *o;
                }
                if a.y {
                    self.overflow_y = *o;
                }
            }
            StyleOp::Scrollbar(a) => {
                if a.x {
                    self.scrollbar_x = true;
                }
                if a.y {
                    self.scrollbar_y = true;
                }
            }
            StyleOp::ScrollbarMode(m) => self.scrollbar_mode = Some(*m),
            StyleOp::AspectRatio(r) => self.aspect_ratio = Some(*r),
            StyleOp::Background(p) => self.background = Some(p.clone()),
            StyleOp::Opacity(o) => self.opacity = o.clamp(0.0, 1.0),
            StyleOp::Shadows(s) => self.shadows = s.clone(),
            StyleOp::Cursor(c) => self.cursor = Some(*c),
            StyleOp::TextColor(c) => self.text_color = Some(*c),
            StyleOp::TextBg(c) => self.text_bg = Some(*c),
            StyleOp::TextSize(s) => self.text_size = Some(*s),
            StyleOp::FontFamily(f) => self.font_family = Some(f.clone()),
            StyleOp::FontWeight(w) => self.font_weight = Some(*w),
            StyleOp::Italic(i) => self.italic = Some(*i),
            StyleOp::LineHeight(l) => self.line_height = Some(*l),
            StyleOp::TextAlign(a) => self.text_align = Some(*a),
            StyleOp::Truncate => {
                self.truncate = true;
                self.nowrap = Some(true);
                self.overflow_x = Overflow::Hidden;
                self.overflow_y = Overflow::Hidden;
            }
            StyleOp::NoWrap(n) => self.nowrap = Some(*n),
            StyleOp::Underline(u) => self.underline = Some(*u),
        }
    }

    pub fn applied(mut self, ops: &[StyleOp]) -> Self {
        for op in ops {
            self.apply(op);
        }
        self
    }

    /// The layout half as a taffy style (h07 feeds this to taffy; text leaves get a measure function there).
    pub fn to_taffy(&self) -> taffy::Style {
        use taffy::{AlignContent, AlignItems};
        let align = |a: Align| match a {
            Align::Start => AlignItems::FLEX_START,
            Align::End => AlignItems::FLEX_END,
            Align::Center => AlignItems::CENTER,
            Align::Baseline => AlignItems::BASELINE,
            Align::Stretch => AlignItems::STRETCH,
        };
        let overflow = |o: Overflow| match o {
            Overflow::Visible => taffy::Overflow::Visible,
            Overflow::Hidden => taffy::Overflow::Hidden,
            Overflow::Scroll => taffy::Overflow::Scroll,
        };
        let rect = |e: &Edges<Length>, f: fn(Length) -> taffy::LengthPercentageAuto| taffy::Rect {
            left: f(e.left),
            right: f(e.right),
            top: f(e.top),
            bottom: f(e.bottom),
        };
        taffy::Style {
            display: match self.display {
                Display::Block => taffy::Display::Block,
                Display::Flex => taffy::Display::Flex,
                Display::None => taffy::Display::None,
            },
            position: match self.position {
                Position::Relative => taffy::Position::Relative,
                Position::Absolute => taffy::Position::Absolute,
            },
            inset: rect(&self.inset, Length::to_lpa),
            size: taffy::Size {
                width: self.width.to_dimension(),
                height: self.height.to_dimension(),
            },
            min_size: taffy::Size {
                width: self.min_width.to_lpa(),
                height: self.min_height.to_lpa(),
            },
            max_size: taffy::Size {
                width: self.max_width.to_lpa(),
                height: self.max_height.to_lpa(),
            },
            aspect_ratio: self.aspect_ratio,
            margin: rect(&self.margin, Length::to_lpa),
            padding: taffy::Rect {
                left: self.padding.left.to_lp(),
                right: self.padding.right.to_lp(),
                top: self.padding.top.to_lp(),
                bottom: self.padding.bottom.to_lp(),
            },
            border: taffy::Rect {
                left: taffy::LengthPercentage::length(self.border_widths.left),
                right: taffy::LengthPercentage::length(self.border_widths.right),
                top: taffy::LengthPercentage::length(self.border_widths.top),
                bottom: taffy::LengthPercentage::length(self.border_widths.bottom),
            },
            align_items: self.align_items.map(align).unwrap_or(AlignItems::NORMAL),
            align_self: self.align_self.map(align),
            justify_content: match self.justify_content {
                None => AlignContent::NORMAL,
                Some(Justify::Start) => AlignContent::FLEX_START,
                Some(Justify::End) => AlignContent::FLEX_END,
                Some(Justify::Center) => AlignContent::CENTER,
                Some(Justify::Between) => AlignContent::SPACE_BETWEEN,
                Some(Justify::Around) => AlignContent::SPACE_AROUND,
                Some(Justify::Evenly) => AlignContent::SPACE_EVENLY,
            },
            gap: taffy::Size {
                width: self.gap_x.to_lp(),
                height: self.gap_y.to_lp(),
            },
            flex_direction: match self.flex_direction {
                FlexDirection::Row => taffy::FlexDirection::Row,
                FlexDirection::Column => taffy::FlexDirection::Column,
                FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
                FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
            },
            flex_wrap: if self.flex_wrap {
                taffy::FlexWrap::Wrap
            } else {
                taffy::FlexWrap::NoWrap
            },
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            flex_basis: self.flex_basis.to_dimension(),
            overflow: taffy::Point {
                x: overflow(self.overflow_x),
                y: overflow(self.overflow_y),
            },
            scrollbar_width: 0.0,
            ..taffy::Style::default()
        }
    }
}

/// A recorded style declaration (`hover(s => …)`, `active(…)`, `focus(…)`): the ops in call order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Refinement {
    pub ops: Vec<StyleOp>,
}

impl Refinement {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
    /// Replays the ops on top of `base`.
    pub fn apply_to(&self, base: &mut Style) {
        for op in &self.ops {
            base.apply(op);
        }
    }
}
