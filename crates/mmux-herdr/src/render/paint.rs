//! Element paint → DisplayItems: box (shadow, background/gradient, border, radius), clips, scrollbar thumbs.
//!
//! Decisions:
//! - A uniform border (same width on every side) rides on the background `Rect` item. Per-side borders
//!   (`border_b(1)` …) become thin filled `Rect`s drawn after the background, so a one-sided rule is exact.
//! - Corner radii clamp to half the shorter side (`rounded_full` = 9999 → a pill / circle).
//! - The first shadow rides on the background item; extra shadows are fill-less `Rect`s drawn before it.
//! - Borders with no `border_color` are not drawn (they still take layout space).
//! - Overflow clip = the padding box (inside the borders), with radii reduced by the border width. As in CSS,
//!   overflow on one axis clips both (`visible` beside `scroll`/`hidden` computes to clipped).

use crate::kit::style::{Edges, Overflow, Style};
use crate::types::{Corners, DisplayItem, Paint, Rect, Rgba};

/// Corner radii clamped to the rect (each ≤ half the shorter side, never negative).
pub fn clamp_radius(r: Corners, rect: &Rect) -> Corners {
    let m = (rect.w.min(rect.h) / 2.0).max(0.0);
    let c = |v: f32| v.clamp(0.0, m);
    Corners {
        tl: c(r.tl),
        tr: c(r.tr),
        br: c(r.br),
        bl: c(r.bl),
    }
}

fn shrink(r: Corners, by: f32) -> Corners {
    Corners {
        tl: (r.tl - by).max(0.0),
        tr: (r.tr - by).max(0.0),
        br: (r.br - by).max(0.0),
        bl: (r.bl - by).max(0.0),
    }
}

/// The padding box (border box minus border widths).
pub fn inner_rect(rect: &Rect, b: &Edges<f32>) -> Rect {
    Rect::new(
        rect.x + b.left,
        rect.y + b.top,
        (rect.w - b.left - b.right).max(0.0),
        (rect.h - b.top - b.bottom).max(0.0),
    )
}

fn visible(p: &Paint) -> bool {
    match p {
        Paint::Solid(c) => c.3 > 0,
        Paint::Linear { stops, .. } => stops.iter().any(|(_, c)| c.3 > 0),
    }
}

/// Appends the box items of one element (shadows, background, borders). `opacity` is the accumulated one.
pub fn paint_box(out: &mut Vec<DisplayItem>, rect: Rect, s: &Style, opacity: f32) {
    if rect.w <= 0.0 && rect.h <= 0.0 {
        return;
    }
    let radius = clamp_radius(s.radius, &rect);
    let fill = s.background.clone().filter(visible);
    let b = s.border_widths;
    let any_border = b.top > 0.0 || b.right > 0.0 || b.bottom > 0.0 || b.left > 0.0;
    let border_color = s.border_color.filter(|c| c.3 > 0 && any_border);
    let uniform = b.top == b.right && b.right == b.bottom && b.bottom == b.left;
    let mut shadows = s.shadows.iter().filter(|sh| sh.color.3 > 0);
    let first_shadow = shadows.next().copied();
    for extra in shadows {
        out.push(DisplayItem::Rect {
            rect,
            fill: None,
            radius,
            border: None,
            shadow: Some(*extra),
            opacity,
        });
    }
    let border_on_rect = match border_color {
        Some(c) if uniform => Some((b.top, c)),
        _ => None,
    };
    if fill.is_some() || border_on_rect.is_some() || first_shadow.is_some() {
        out.push(DisplayItem::Rect {
            rect,
            fill,
            radius,
            border: border_on_rect,
            shadow: first_shadow,
            opacity,
        });
    }
    if let (Some(c), false) = (border_color, uniform) {
        let side = |out: &mut Vec<DisplayItem>, r: Rect| {
            if !r.is_empty() {
                out.push(DisplayItem::Rect {
                    rect: r,
                    fill: Some(Paint::Solid(c)),
                    radius: Corners::ZERO,
                    border: None,
                    shadow: None,
                    opacity,
                });
            }
        };
        side(out, Rect::new(rect.x, rect.y, rect.w, b.top));
        side(
            out,
            Rect::new(rect.x, rect.bottom() - b.bottom, rect.w, b.bottom),
        );
        side(
            out,
            Rect::new(rect.x, rect.y + b.top, b.left, rect.h - b.top - b.bottom),
        );
        side(
            out,
            Rect::new(
                rect.right() - b.right,
                rect.y + b.top,
                b.right,
                rect.h - b.top - b.bottom,
            ),
        );
    }
}

/// The clip an element with non-visible overflow establishes, or `None` (overflow visible on both axes).
/// As in CSS, `visible` on one axis computes to clipped when the other axis is not visible.
pub fn clip_for(rect: &Rect, s: &Style) -> Option<(Rect, Corners)> {
    if s.overflow_x == Overflow::Visible && s.overflow_y == Overflow::Visible {
        return None;
    }
    let inner = inner_rect(rect, &s.border_widths);
    let bw = s.border_widths.top.max(s.border_widths.left);
    Some((inner, shrink(clamp_radius(s.radius, rect), bw)))
}

/// Scrollbar thumb width and its inset from the edge.
pub const THUMB: f32 = 6.0;
pub const THUMB_INSET: f32 = 2.0;
pub const THUMB_MIN: f32 = 20.0;

/// Thumb rect along one axis. `viewport` = padding box; `content`/`offset` along that axis.
pub fn thumb(viewport: &Rect, vertical: bool, content: f32, offset: f32) -> Option<Rect> {
    let vp = if vertical { viewport.h } else { viewport.w };
    if content <= vp + 0.5 || vp <= 0.0 {
        return None;
    }
    let len = (vp * vp / content).max(THUMB_MIN).min(vp);
    let max_off = (content - vp).max(1.0);
    let pos = (vp - len) * (offset / max_off).clamp(0.0, 1.0);
    Some(if vertical {
        Rect::new(
            viewport.right() - THUMB - THUMB_INSET,
            viewport.y + pos,
            THUMB,
            len,
        )
    } else {
        Rect::new(
            viewport.x + pos,
            viewport.bottom() - THUMB - THUMB_INSET,
            len,
            THUMB,
        )
    })
}

/// A scrollbar thumb item in `fg` at low alpha.
pub fn thumb_item(r: Rect, fg: Rgba, opacity: f32) -> DisplayItem {
    DisplayItem::Rect {
        rect: r,
        fill: Some(Paint::Solid(fg.with_alpha_mul(0.35))),
        radius: Corners::all(THUMB / 2.0),
        border: None,
        shadow: None,
        opacity,
    }
}
