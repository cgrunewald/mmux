//! Layout JSON → taffy → frames; pane frames; built-in `mmux.*` blocks. Owned by h04.
//!
//! - [`engine::compute`]: `(Layout, LayoutState, Env)` → [`engine::Frames`] (node rects, block content rects,
//!   pane frames, dividers, floating blocks, drag regions, traffic lights, box paint as `DisplayItem`s).
//! - [`engine::LayoutEngine`]: one layout + its saved clicks (`<home>/layouts/.state/<name>.json`): divider drags,
//!   stack select, show/hide/toggle, floating spots.
//! - [`tree::PaneTree`]: the focused session's split tree, filled by h13 from mmux's model.

pub mod builtin;
pub mod engine;
pub mod tree;

pub use engine::{
    compute, drag_divider, BlockContent, BlockFrame, DividerFrame, DividerRef, Env, FloatingFrame,
    Frames, LayoutEngine, LayoutError, NodeFrame, Palette, PaneDivider, PaneFrame, PaneHeaderFrame,
};
pub use tree::{node_key, path_key, LayoutState, PaneNode, PaneTree, SplitAxis, Spot};
