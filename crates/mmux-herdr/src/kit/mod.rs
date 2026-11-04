//! gpui-kit / gpui-base native modules → retained element tree + Style. Owned by h06.
//!
//! - [`register`] installs the `gpui-kit` and `gpui-base` modules on a [`crate::js::Runtime`].
//! - [`element::Element`] is the retained node; [`element::take_root`] turns a render result into one.
//! - [`style::Style`] holds layout (→ taffy via `to_taffy`) and paint/text fields; [`style::StyleOp`] is
//!   what every style method lowers to; hover/active/focus keep a [`style::Refinement`] (ops to replay).
//! - [`parse`] parses `Length` / `Color` arguments.

pub mod builders;
pub mod element;
pub mod parse;
pub mod style;

pub use builders::{
    key_bindings, register, take_clipboard, unknown_methods, KeyBinding, KitState, METHODS,
};
pub use element::{
    take_children, take_root, ElemData, Element, ElementKind, EventKind, Handler, Handlers,
    InputHandler, InputStateData, Motion, MotionProp, VirtualList,
};
pub use parse::{Easing, LenKind, Length, MouseButton};
pub use style::{Refinement, Style, StyleOp};
