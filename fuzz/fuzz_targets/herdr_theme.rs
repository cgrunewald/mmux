//! herdr theme / settings / mod.json files: parsers must turn any bytes into a value or `Diag`s.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_herdr::formats::{json, modjson, settings, theme, ColorRef};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(t) = theme::parse("themes/fz.json", text) {
        for k in ["border", "accent", "fg", "bg", "x"] {
            let _ = t.value.color(k);
        }
    }
    let _ = settings::parse("settings.json", text);
    let _ = modjson::parse("mods/fz/mod.json", text);
    if let Ok(j) = json::parse(text) {
        let _ = j.to_value();
    }
    let _ = ColorRef::parse(text);
});
