//! Element tree → taffy → DisplayList; text, svg subset, motion. Owned by h07.
//!
//! Entry points (h08 events, h13 engine/FFI):
//! - [`Scene`]: `Scene::new(root)` / `replace(root)` per JS render; `frame(region, &mut RenderCx, &mut items)`
//!   every host frame → [`FrameInfo`] (`next_wake_ms` while motion runs).
//! - Hit testing: [`Scene::hit_test`], [`Scene::node`] ([`Node`]: `el` with handlers, `key`, `rect`, `clip`,
//!   `scroll`, `cursor`), [`Scene::scroll_target`], [`Scene::scroll_by`], [`Scene::cursor`], [`Scene::find`].
//! - Host seams: [`UiState`] (hover/active/focus/scroll, written by h08), [`RenderHost`] (implemented for
//!   `js::Runtime`: virtual-list ranges via `Runtime::call`, scroll handles), [`Assets`] (home-relative paths,
//!   svg cache), [`text::TextDefaults`] (theme foreground + font).
//! - [`svg::parse`] / [`svg::SvgCache`]; [`motion`] easing/loop/frames/spin math.

pub mod code;
pub mod display;
pub mod motion;
pub mod paint;
pub mod svg;
pub mod text;

pub use display::{
    render_once, Assets, FrameInfo, NoHost, Node, NodeId, RenderCx, RenderHost, Scene, ScrollBox,
    ScrollTarget, UiState,
};
pub use text::{TextDefaults, TextStyle};
