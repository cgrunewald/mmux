//! herdr keys.json + chord/action strings: never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_herdr::formats::keys;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = keys::parse("keys.json", text);
    let _ = keys::parse_chords(text);
    let _ = keys::Chord::parse(text);
    let _ = keys::Action::parse_str(text);
    let _ = keys::Scope::parse(text);
});
