//! Built-in blocks (`mmux.sidebar`, `mmux.inspector`, `mmux.status`, `mmux.palette`): a layout block whose
//! `content.mod` names one of these gets a `Slot::Native` (the app draws mmux's own view there) instead of a JS mod.

/// Names a layout block's `content.mod` may use to get a native mmux view.
pub const BUILTIN_BLOCKS: [&str; 4] = [
    "mmux.sidebar",
    "mmux.inspector",
    "mmux.status",
    "mmux.palette",
];

/// True when `name` is a built-in mmux block (not a JS mod folder).
pub fn is_builtin(name: &str) -> bool {
    BUILTIN_BLOCKS.contains(&name)
}
