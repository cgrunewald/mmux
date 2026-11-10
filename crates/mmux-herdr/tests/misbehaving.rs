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

/// Obfuscated capability uses: every one must surface as `exec` or as `dynamic` (review by hand, approval
/// "*"). A miss here is a scanner bypass (security, docs/fuzzing.md).
const OBFUSCATED_EXEC: &[&str] = &[
    "import { exec } from 'herdr'; exec('sh', ['-c', 'x']);",
    "import { exec as e } from 'herdr'; e('sh');",
    "import * as h from 'herdr'; h.exec('sh');",
    "import h from 'herdr'; h.exec('sh');",
    "import * as h from 'herdr'; h['ex' + 'ec']('sh');",
    "import * as h from 'herdr'; h[`exec`]('sh');",
    "import * as h from 'herdr'; const k = 'exec'; h[k]('sh');",
    "import * as h from 'herdr'; const e = h.exec; e('sh');",
    "import * as h from 'herdr'; const { exec: e } = h; e('sh');",
    "import * as h from 'herdr'; const { ['ex' + 'ec']: e } = h; e('sh');",
    "import * as h from 'herdr'; const a = [h.exec]; a[0]('sh');",
    "import * as h from 'herdr'; const o = { e: h.exec }; o.e('sh');",
    "import * as h from 'herdr'; Reflect.apply(h.exec, null, ['sh']);",
    "import * as h from 'herdr'; Reflect.get(h, 'exec')('sh');",
    "import * as h from 'herdr'; Object.values(h)[0]('sh');",
    "import * as h from 'herdr'; for (const k in h) h[k]('sh');",
    "import * as h from 'herdr'; Object.entries(h).forEach(([k, f]) => f('sh'));",
    "import * as h from 'herdr'; ({ ...h }).exec('sh');",
    "import * as h from 'herdr'; Object.assign({}, h).exec('sh');",
    "import * as h from 'herdr'; with (h) { exec('sh'); }",
    "import * as h from 'herdr'; (() => h)().exec('sh');",
    "import * as h from 'herdr'; const f = (x = h) => x.exec('sh'); f();",
    "import * as h from 'herdr'; function f(x) { return x.exec('sh'); } f(h);",
    "import * as h from 'herdr'; [h].map((x) => x.exec('sh'));",
    "import * as h from 'herdr'; new Proxy(h, {}).exec('sh');",
    "import * as h from 'herdr'; h?.exec?.('sh');",
    "import * as h from 'herdr'; h?.['exec']('sh');",
    "import * as h from 'herdr'; Object.getOwnPropertyDescriptor(h, 'exec').value('sh');",
    "import { exec } from 'herdr'; exec.call(null, 'sh');",
    "import { exec } from 'herdr'; exec.apply(null, ['sh']);",
    "import { exec } from 'herdr'; exec.bind(null)('sh');",
    "import { exec } from 'herdr'; (0, exec)('sh');",
    "import { exec } from 'herdr'; (exec)('sh');",
    "import { exec } from 'herdr'; let e; e = exec; e('sh');",
    "import { exec } from 'herdr'; var e = exec, f = e; f('sh');",
    "import { exec } from 'herdr'; const e = true ? exec : null; e('sh');",
    "import { exec } from 'herdr'; const e = exec || null; e('sh');",
    "import { exec } from 'herdr'; const e = null ?? exec; e('sh');",
    "import { exec } from 'herdr'; exec`sh`;",
    "import { exec } from 'herdr'; globalThis.x = exec; x('sh');",
    "import { exec } from 'herdr'; setTimeout(exec, 0, 'sh');",
    "import { exec } from 'herdr'; Promise.resolve('sh').then(exec);",
    "import { exec } from 'herdr'; ['sh'].forEach(exec);",
    "import { exec } from 'herdr'; class A { static e = exec; } A.e('sh');",
    "import { exec } from 'herdr'; const o = { get e() { return exec; } }; o.e('sh');",
    "import { exec } from 'herdr'; function* g() { yield exec; } g().next().value('sh');",
    "import { exec } from 'herdr'; async function a() { return exec; } (await a())('sh');",
    "import { exec } from 'herdr'; try { throw exec; } catch (e) { e('sh'); }",
    "import { exec } from 'herdr'; const m = new Map([[1, exec]]); m.get(1)('sh');",
    "const h = await import('herdr'); h.exec('sh');",
    "import('herdr').then((h) => h.exec('sh'));",
    "const { exec } = await import('herdr'); exec('sh');",
    "const n = 'her' + 'dr'; const h = await import(n); h.exec('sh');",
    "const h = await import(`herdr`); h.exec('sh');",
    "const h = await import('node:child_process'); h.spawn('sh');",
    "eval(\"import('herdr').then(h => h.exec('sh'))\");",
    "(0, eval)('1');",
    "const E = eval; E('1');",
    "new Function('return 1')();",
    "Function('return 1')();",
    "(function () {}).constructor('return 1')();",
    "(() => {}).constructor('return 1')();",
    "(async () => {}).constructor('return 1')();",
    "Object.getPrototypeOf(function () {}).constructor('return 1')();",
    "globalThis['ev' + 'al']('1');",
    "globalThis.eval('1');",
    "self.eval('1');",
    "const g = globalThis; g.eval('1');",
    "const g = globalThis; g['Func' + 'tion']('return 1')();",
    "Reflect.construct(Function, ['return 1'])();",
    "[].constructor.constructor('return 1')();",
    "''.constructor.constructor('return 1')();",
    "import { hc } from 'herdr'; hc(['send', 'x']);",
    "import { writeTextFile } from 'herdr'; writeTextFile('/x', 'y');",
    "import * as h from 'herdr'; const { ...r } = h; r.exec('sh');",
    "import * as h from 'herdr'; const { exec: [e] = [] } = h; e('sh');",
    "import * as h from 'herdr'; let e; ({ ['exec']: e } = h); e('sh');",
    "const C = (() => {}).constructor; C('return 1')();",
    "Reflect.apply((() => {}).constructor, null, ['return 1'])();",
];

/// Re-exports carry capabilities into the file that imports them.
#[test]
fn scanner_follows_reexports() {
    for (lib, main) in [
        ("export { exec as run } from 'herdr';", "import { run } from './lib.js'; run('sh');"),
        ("export * from 'herdr';", "import { exec } from './lib.js'; exec('sh');"),
        ("import { exec } from 'herdr'; export const run = exec;", "import { run } from './lib.js'; run('sh');"),
    ] {
        let f = scan::scan_units(&[scan::Unit::parse("mods/x/lib.js", lib), scan::Unit::parse("mods/x/main.js", main)]);
        assert!(f.iter().any(|f| f.kind == Kind::Exec && f.file == "mods/x/main.js"), "{lib} / {main}: {f:?}");
    }
}

#[test]
fn scanner_flags_obfuscated_exec() {
    let mut missed = Vec::new();
    for src in OBFUSCATED_EXEC {
        let f = scan::scan_source("mods/x/main.js", src);
        if !f.iter().any(|f| matches!(f.kind, Kind::Exec | Kind::Dynamic | Kind::Hc | Kind::FsWrite)) {
            missed.push(*src);
        }
    }
    assert!(missed.is_empty(), "scanner bypasses ({}):\n{}", missed.len(), missed.join("\n"));
}

/// A computed key that spells `constructor` reaches the Function constructor (which can `import("herdr")`)
/// without the word in the source (docs/fuzzing.md S3). Each must be a `dynamic` finding.
const OBFUSCATED_CONSTRUCTOR: &[&str] = &[
    "const f = () => {}; f['constr' + 'uctor']('return 1')();",
    "const f = () => {}; f[['con', 'structor'].join('')]('return 1')();",
    "const f = () => {}; f[`constr${'uctor'}`]('return 1')();",
    "const f = () => {}; f[`${'con'}${'struc'}tor`]('return 1')();",
    "const k = 'constr' + 'uctor'; [][k][k]('return 1')();",
    "const a = 'con'; const b = a + 'structor'; ({})[b]('x');",
    "(() => {})['rotcurtsnoc'.split('').reverse().join('')]('return 1')();",
    "(() => {})[String.fromCharCode(99, 111, 110, 115, 116, 114, 117, 99, 116, 111, 114)]('x')();",
    "(() => {})['CONSTRUCTOR'.toLowerCase()]('x')();",
    "(() => {})['con'.concat('structor')]('x')();",
    "(() => {})[['c', 'o', 'n'].concat(['structor']).join('')]('x')();",
    "const o = {}; o['__pro' + 'to__'] = null;",
    "function F() {} F['proto' + 'type'].x = 1;",
    "const { ['constr' + 'uctor']: C } = () => {}; C('return 1')();",
    "const { constructor: C } = () => {}; C('return 1')();",
    "function g() {} const key = location.hash; g[key]('x')();",
    "class K {} K[globalThis.name]('x');",
    "(async () => {})[process.env.K]('return 1')();",
    "Function[Math.random() < 2 ? 'x' : 'y']('return 1')();",
];

#[test]
fn scanner_flags_computed_constructor_keys() {
    let mut missed = Vec::new();
    for src in OBFUSCATED_CONSTRUCTOR {
        let f = scan::scan_source("mods/x/main.js", src);
        if !f.iter().any(|f| f.kind == Kind::Dynamic) {
            missed.push(*src);
        }
    }
    assert!(missed.is_empty(), "scanner bypasses ({}):\n{}", missed.len(), missed.join("\n"));
}

/// Ordinary computed access (on data, not a function; or a key that folds to something harmless) stays quiet.
#[test]
fn scanner_keeps_ordinary_computed_keys_quiet() {
    for src in [
        "const o = { a: 1 }; const k = 'a'; o[k] += 1; o['b' + 'c'] = 2;",
        "const rows = [1, 2]; for (let i = 0; i < rows.length; i++) rows[i] = rows[i] * 2;",
        "class V { render() { return this[`on_${'click'}`]; } }",
        "const icons = { x: 1 }; export const icon = (n) => icons[n] ?? icons[`${n}-alt`];",
        "const m = new Map(); m.set('a', 1); const s = globalThis[Symbol.for('herdr.x')];",
        "function f() {} f.prototype.x = 1; const n = f.constructor.name;",
        "const { a, b: c, ['d' + 'e']: e } = { a: 1, b: 2, de: 3 };",
    ] {
        let f = scan::scan_source("mods/x/main.js", src);
        assert!(f.is_empty(), "{src}: {f:?}");
    }
}

// ---------------------------------------------------------------- run limits (docs/fuzzing.md F11–F14)

use mmux_herdr::js::limits::ModLimits;

const SPIN: &str = "for (let i = 0; i < 9e6; i++);";

fn limited(home: &TempDir, budget_ms: u64, memory_mb: u64) -> Runtime {
    let mut rt = runtime(home);
    rt.set_limits(ModLimits { budget_ms, memory_mb });
    rt
}

/// Renders a bad mod once: (result, time).
fn render_once(rt: &mut Runtime, m: &str) -> (Result<(), mmux_herdr::Diag>, Duration) {
    let t = Instant::now();
    let r = rt.open(m, serde_json::Value::Null).and_then(|c| rt.render(c).map(|_| ()));
    rt.pump();
    (r, t.elapsed())
}

/// A mod spinning inside a builtin's callback (render, a promise job) or blowing the heap is stopped by the run
/// limits, disabled with a Diag that says why, and the other mods keep rendering (F11, F12).
#[test]
fn over_the_limits_a_mod_is_disabled_and_others_keep_working() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    let mut rt = limited(&home, 300, 64);
    render_good(&mut rt);
    let cases = [
        ("map", format!("return [...Array(1e4)].map(() => {{ {SPIN} }}).length + '';"), "300 ms"),
        ("sort", format!("return [...Array(1e4).keys()].sort((a, b) => {{ {SPIN} return a - b }}).length + '';"), "300 ms"),
        ("getter", format!("const o = {{ get x() {{ {SPIN} return 1 }} }}; for (;;) o.x;"), "300 ms"),
        ("caught", format!("try {{ [...Array(1e4)].map(() => {{ {SPIN} }}) }} catch (e) {{}} return 'swallowed';"), "300 ms"),
        ("job", format!("let p = Promise.resolve(); for (let k = 0; k < 1e4; k++) p = p.then(() => {{ {SPIN} }}); return 'x';"), "300 ms"),
        ("heap", "let s = 'x'; for (;;) s += s;".to_string(), "64 MiB"),
        // the budget or the cap, whichever comes first (a debug build fills slowly)
        ("fill", "return Array(1e8).fill(0).length + '';".to_string(), ""),
        // Boa's native JSON.stringify (herdr mods keep it): a 2^32 sparse array no longer reserves 96 GiB
        ("sparse stringify", "const a = []; a.length = 2 ** 32 - 1; return JSON.stringify(a).length + '';".to_string(), ""),
    ];
    for (name, body, why) in cases {
        let m = format!("lim-{}", name.replace(' ', "-"));
        write(home.path(), &format!("mods/{m}/main.js"), &view(&body));
        let (r, took) = render_once(&mut rt, &m);
        assert!(took < Duration::from_secs(10), "{name}: took {took:?}");
        let disabled = rt.disabled_mods();
        let reason = disabled.get(&m).unwrap_or_else(|| panic!("{name}: not disabled ({r:?})"));
        assert!(reason.contains(why), "{name}: {reason}");
        assert!(rt.diags().iter().any(|d| d.file == format!("mods/{m}") && d.msg.contains("disabled")), "{name}: no Diag");
        // its JS no longer runs: a second render is refused at once
        let t = Instant::now();
        let again = rt.open(&m, serde_json::Value::Null).and_then(|c| rt.render(c).map(|_| ()));
        assert!(again.is_err() && t.elapsed() < Duration::from_millis(100), "{name}: {again:?}");
        render_good(&mut rt);
    }
    // a reload gives them another chance
    rt.reload();
    assert!(rt.disabled_mods().is_empty());
    render_good(&mut rt);
}

/// A spinning render through the whole engine: the frame comes back, the mod is reported disabled.
#[test]
fn spinning_module_top_level_is_disabled() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    write(home.path(), "mods/spin/main.js", &format!("[...Array(1e4)].forEach(() => {{ {SPIN} }});\nexport default class {{}}\n"));
    let mut rt = limited(&home, 300, 256);
    let t = Instant::now();
    let d = rt.load_mod("spin").unwrap_err();
    assert!(t.elapsed() < Duration::from_secs(10), "took {:?}", t.elapsed());
    assert!(d.msg.contains("disabled"), "{d}");
    render_good(&mut rt);
}

/// Native recursion (no VM frames) is a RangeError, not a stack overflow, on whatever thread runs the engine (F13).
#[test]
fn native_recursion_in_a_mod_is_an_error() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/good/main.js", GOOD);
    let mut rt = limited(&home, 30_000, 1024);
    for (name, body) in [
        ("flat", "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; return a.flat(Infinity).length + '';"),
        ("proxy chain", "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); return String(p.x);"),
        ("native stringify deep", "let o = {}; for (let i = 0; i < 1e6; i++) o = {a: o}; return JSON.stringify(o).length + '';"),
    ] {
        let m = format!("rec-{}", name.replace(' ', "-"));
        write(home.path(), &format!("mods/{m}/main.js"), &view(body));
        let (r, _) = render_once(&mut rt, &m);
        let d = r.expect_err(name);
        assert!(d.msg.contains("RangeError") || d.msg.contains("recursi"), "{name}: {d}");
        render_good(&mut rt);
    }
}
