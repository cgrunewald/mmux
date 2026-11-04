//! SVG subset (CONTRACTS decision 6). h01 fixes the `SvgPaths` shape the display list carries; h07 writes the parser.

use serde::{Deserialize, Serialize};

use crate::types::{Rect, Rgba};

/// A parsed SVG: every shape flattened to absolute-coordinate path commands in viewBox space.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SvgPaths {
    pub view_box: Rect,
    pub paths: Vec<SvgPath>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SvgPath {
    pub cmds: Vec<PathCmd>,
    /// `None` = no fill. With a display-item tint, the tint replaces every color (svg is a mask).
    pub fill: Option<Rgba>,
    /// `even-odd` fill rule when true, else non-zero.
    pub even_odd: bool,
    /// (width, color)
    pub stroke: Option<(f32, Rgba)>,
    pub opacity: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}
