//! herdr programs.json: never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_herdr::formats::programs;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = programs::parse("programs.json", text);
});
