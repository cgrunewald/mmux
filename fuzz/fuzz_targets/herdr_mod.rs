//! A herdr mod's JS through the real engine (`mmux herdr check`'s load: module graph, `init`, 60 frames of
//! render, timers, async) over fake data. Invariants: no panic / abort (a panic caught by the check is
//! reported here as a crash), the load ends (the loop backstop stops spinning code).
#![no_main]

#[path = "common.rs"]
mod common;

use std::sync::Arc;

use arbitrary::Arbitrary;
use common::{Arg, FRAGMENTS};
use libfuzzer_sys::fuzz_target;
use mmux_herdr::check::{load_check, CheckPlan};
use mmux_herdr::{Home, MonoMeasure};

#[derive(Arbitrary, Debug)]
enum Piece {
    Raw(String),
    Frag(u8),
    Value(Arg),
    Kit(u8, Vec<Arg>),
}

const KIT: &[&str] = &[
    "div()", "text", "cx.notify", "cx.timer.after", "cx.spawn", "cx.sleep", "this.setState", "JSON.stringify",
    "cx.storage.set", "cx.storage.get", "console.log", "[].sort", "Object.freeze",
];

#[derive(Arbitrary, Debug)]
struct Input {
    /// Module top level.
    top: Vec<Piece>,
    /// Body of `render(cx)`.
    render: Vec<Piece>,
    /// Body of `init(props, cx)`.
    init: Vec<Piece>,
    /// A helper module imported by main.
    helper: Option<String>,
}

fn text(ps: &[Piece]) -> String {
    let mut s = String::new();
    for p in ps.iter().take(48) {
        match p {
            Piece::Raw(r) => s.push_str(r),
            Piece::Frag(i) => s.push_str(FRAGMENTS[*i as usize % FRAGMENTS.len()]),
            Piece::Value(a) => s.push_str(&a.js(0)),
            Piece::Kit(k, args) => {
                let a: Vec<String> = args.iter().take(3).map(|a| a.js(0)).collect();
                s.push_str(&format!(";{}({});", KIT[*k as usize % KIT.len()], a.join(",")));
            }
        }
    }
    s
}

fuzz_target!(|inp: Input| {
    let Ok(dir) = tempfile::tempdir() else { return };
    let m = dir.path().join("mods/fz");
    let _ = std::fs::create_dir_all(&m);
    let helper = inp.helper.as_deref().unwrap_or("export const h = 1;");
    let _ = std::fs::write(m.join("helper.js"), helper);
    let main = format!(
        "import {{ View, div, text }} from \"gpui-kit\";\nimport * as H from \"./helper.js\";\n{}\nexport default class Fz extends View {{\n  init(props, cx) {{ {} }}\n  render(cx) {{ {} }}\n}}\n",
        text(&inp.top),
        text(&inp.init),
        text(&inp.render)
    );
    let _ = std::fs::write(m.join("main.js"), main);
    let plan = CheckPlan { layouts: vec![], mods: vec!["fz".into()] };
    let r = load_check(&Home::new(dir.path()), &[], &plan, Arc::new(MonoMeasure));
    if let Some(d) = r.diags.iter().find(|d| d.msg.contains("crashed")) {
        panic!("herdr engine panicked: {}", d.msg);
    }
});
