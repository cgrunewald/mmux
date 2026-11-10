//! Relay bus hooks (`hook.toml` bundles, mmuxd `hooks.rs`): the manifest parser, bundle path checks and the
//! reply parser for a hook process's stdout. Invariant: never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmuxd::hooks::{parse_reply, safe_rel_path, HookManifest};

fuzz_target!(|data: &[u8]| {
    let _ = parse_reply(data);
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = safe_rel_path(text);
    let _ = HookManifest::parse(text);
});
