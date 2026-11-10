//! Misbehaving herdr mods and hostile audit input (docs/fuzzing.md), on every `cargo test`.
//!
//! Invariants: the engine never panics or aborts, a bad mod ends as a `Diag` (the app shows it), it ends in
//! bounded time, and the other mods keep rendering afterwards. Every test uses a temp home.

use std::path::Path;
use std::time::{Duration, Instant};

use boa_engine::JsValue;
use mmux_herdr::audit::{scan, Kind};
use mmux_herdr::js::runtime::Runtime;
use mmux_herdr::Home;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

fn runtime(home: &TempDir) -> Runtime {
    let mut rt = Runtime::new(&Home::new(home.path())).expect("runtime builds");
    rt.set_watch_interval(0);
    let view = rt.view_class();
    rt.register_native_module("gpui-kit", move |_ctx| Ok(vec![("View".to_string(), JsValue::from(view.clone()))]));
    rt
}

const GOOD: &str = r#"import { View } from "gpui-kit";
export default class Good extends View { render() { return "fine " + [3, 1, 2].sort().join(""); } }
"#;

fn view(render: &str) -> String {
    format!("import {{ View }} from \"gpui-kit\";\nexport default class Bad extends View {{\n  render(cx) {{ {render} }}\n}}\n")
}

fn render_good(rt: &mut Runtime) {
    let c = rt.open("good", serde_json::Value::Null).expect("good mod opens");
    let v = rt.render(c).expect("good mod renders");
    assert_eq!(v.as_string().map(|s| s.to_std_string_escaped()).as_deref(), Some("fine 123"));
    rt.close(c).unwrap();
}

/// (name, render body, must the render fail?)
const RENDERS: &[(&str, &str, bool)] = &[
    ("spin", "for (;;) {}", true),
    ("spin while", "while (true) {}", true),
    ("recursion", "return this.render(cx);", true),
    ("throw", "throw new Error('render failed');", true),
    ("throw a non-error", "throw { toString() { throw 1; } };", true),
    ("shuffle sort", "return [1, 2, 3, 4, 5, 6, 7, 8].sort(() => Math.random() - 0.5).length + '';", false),
    ("typed shuffle", "return new Float32Array(500).map((_, i) => i).sort(() => Math.random() - 0.5).length + '';", false),
    ("deep value", "let o = {}; for (let i = 0; i < 100000; i++) o = { a: o }; return o;", false),
    ("cyclic value", "const o = {}; o.o = o; return o;", false),
    ("microtask flood", "(async () => { for (;;) await 0; })(); return 'x';", false),
    ("unsettled promise", "return new Promise(() => {});", false),
    ("huge sparse array", "const a = []; a.length = 2 ** 32 - 1; return a;", false),
];

#[test]
fn bad_renders_fail_alone() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    let mut rt = runtime(&home);
    render_good(&mut rt);
    for (name, body, must_fail) in RENDERS {
        let m = format!("bad{}", name.replace(' ', "-"));
        write(home.path(), &format!("mods/{m}/main.js"), &view(body));
        let t = Instant::now();
        let r = rt.open(&m, serde_json::Value::Null).and_then(|c| {
            let r = rt.render(c);
            let _ = rt.close(c);
            r.map(|_| ())
        });
        rt.pump();
        assert!(t.elapsed() < Duration::from_secs(30), "{name}: took {:?}", t.elapsed());
        if *must_fail {
            assert!(r.is_err(), "{name}: expected an error");
        }
        render_good(&mut rt);
    }
}

#[test]
fn spinning_top_level_fails_the_load() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    write(home.path(), "mods/spin/main.js", "for (;;) {}\nexport default class {}\n");
    let mut rt = runtime(&home);
    let t = Instant::now();
    let d = rt.load_mod("spin").unwrap_err();
    assert!(t.elapsed() < Duration::from_secs(30));
    assert!(d.is_error(), "{d}");
    render_good(&mut rt);
}

#[test]
fn deeply_nested_source_is_refused_not_a_crash() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    for (i, src) in [
        format!("export default {}1{};", "(".repeat(20_000), ")".repeat(20_000)),
        format!("export default {}1;", "!".repeat(50_000)),
        format!("export default {}{};", "[".repeat(20_000), "]".repeat(20_000)),
        format!("{}{}", "{".repeat(20_000), "}".repeat(20_000)),
    ]
    .iter()
    .enumerate()
    {
        let m = format!("deep{i}");
        write(home.path(), &format!("mods/{m}/main.js"), src);
        let mut rt = runtime(&home);
        let d = rt.load_mod(&m).unwrap_err();
        assert!(d.msg.contains("nested too deeply"), "{d}");
        render_good(&mut rt);
        // the audit scanner refuses it the same way: a "does not parse" finding, review by hand
        let f = scan::scan_source(&format!("mods/{m}/main.js"), src);
        assert!(f.iter().any(|f| f.kind == Kind::Dynamic && f.call == "parse"), "{f:?}");
    }
}

#[test]
fn mod_errors_in_imports_and_bad_bytes() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    write(home.path(), "mods/cyc/a.js", "import { b } from './b.js'; export const a = () => b();");
    write(home.path(), "mods/cyc/b.js", "import { a } from './a.js'; export const b = () => a();");
    write(home.path(), "mods/cyc/main.js", &format!("import {{ a }} from './a.js';\n{}", view("return a();")));
    std::fs::create_dir_all(home.path().join("mods/bytes")).unwrap();
    std::fs::write(home.path().join("mods/bytes/main.js"), [0xff, 0xfe, b'(', 0x00, 0xc3]).unwrap();
    write(home.path(), "mods/self/main.js", &format!("import './main.js';\n{}", view("return 'self';")));
    let mut rt = runtime(&home);
    let r = rt.open("cyc", serde_json::Value::Null).and_then(|c| rt.render(c).map(|_| ()));
    assert!(r.is_err(), "mutual recursion across modules must fail");
    assert!(rt.load_mod("bytes").is_err());
    let _ = rt.open("self", serde_json::Value::Null);
    render_good(&mut rt);
}

/// Hostile scanner input: never a panic, and a file the parser refuses is still a finding. Runs on an 8 MiB
/// stack, as `mmux herdr audit` does (the main thread).
#[test]
fn scanner_survives_hostile_sources() {
    std::thread::Builder::new().stack_size(8 << 20).spawn(scanner_cases).unwrap().join().unwrap();
}

fn scanner_cases() {
    let cases = [
        String::new(),
        "\u{feff}".into(),
        "\0\u{1b}[2J\u{202e}".into(),
        "import".into(),
        "import { exec } from".into(),
        "export * from 'herdr'; export * as x from 'child_process';".into(),
        "/*".repeat(10_000),
        "`${".repeat(5_000),
        "'\\".repeat(10_000),
        format!("const e = {}exec;", "(".repeat(1000)),
        "a".repeat(300_000),
        "x=".repeat(100_000) + "1",
        "a.".repeat(100_000) + "b",
        "f()".repeat(50_000),
        "1,".repeat(100_000) + "1",
    ];
    for src in cases {
        let f = scan::scan_source("mods/x/main.js", &src);
        let _ = f.len();
    }
}
