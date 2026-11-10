//! herdr layout JSON: the parser, then (when it parses) the real load with the layout engine laying it out and
//! rendering a mod in it for 60 frames. Invariants: no panic / abort / hang; bad input is a `Diag`.
#![no_main]

use std::sync::Arc;

use libfuzzer_sys::fuzz_target;
use mmux_herdr::check::{load_check, CheckPlan};
use mmux_herdr::formats::layout;
use mmux_herdr::{Home, MonoMeasure};

const MOD: &str = "import { View } from \"gpui-kit\";\nexport default class M extends View { render() { return \"m\"; } }\n";

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if layout::parse("layouts/fz.json", text).is_err() {
        return;
    }
    let Ok(dir) = tempfile::tempdir() else { return };
    let _ = std::fs::create_dir_all(dir.path().join("layouts"));
    let _ = std::fs::create_dir_all(dir.path().join("mods/m"));
    let _ = std::fs::write(dir.path().join("mods/m/main.js"), MOD);
    let _ = std::fs::write(dir.path().join("layouts/fz.json"), text);
    let plan = CheckPlan { layouts: vec!["fz".into()], mods: vec![] };
    let r = load_check(&Home::new(dir.path()), &[], &plan, Arc::new(MonoMeasure));
    if let Some(d) = r.diags.iter().find(|d| d.msg.contains("crashed")) {
        panic!("herdr engine panicked on a layout: {}", d.msg);
    }
});
