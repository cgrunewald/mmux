//! mmux WASM plugin interface (task H4).
//!
//! The WIT world lives in `wit/plugin.wit`; the wasmtime host
//! (`mmux-plugin-host`, feature `wasm`) generates its bindings from it, and
//! guest plugins generate theirs with `wit-bindgen` (see `guest-example/`).

/// The WIT source of the `mmux:plugin/plugin` world.
pub const WIT: &str = include_str!("../wit/plugin.wit");

/// Absolute path of the `wit/` directory (for bindgen in other crates/tools).
pub const WIT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/wit");

/// Absolute path of the example guest plugin crate (built to `wasm32-wasip2`).
pub const GUEST_EXAMPLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/guest-example");

/// World name guests target.
pub const WORLD: &str = "mmux:plugin/plugin@0.1.0";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wit_declares_world_and_exports() {
        assert!(WIT.contains("package mmux:plugin@0.1.0;"));
        for f in ["initialize", "on-event", "command", "render-view", "call: func"] {
            assert!(WIT.contains(f), "{f}");
        }
        assert!(std::path::Path::new(WIT_DIR).join("plugin.wit").is_file());
        assert!(std::path::Path::new(GUEST_EXAMPLE_DIR).join("Cargo.toml").is_file());
    }
}
