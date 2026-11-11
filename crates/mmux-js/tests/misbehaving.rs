//! Misbehaving snippets (docs/fuzzing.md): a curated hostile corpus + properties, run on every `cargo test`.
//!
//! Invariants checked for every case:
//! 1. the process neither panics nor aborts (a stack overflow would kill the test binary);
//! 2. the run ends within the CPU budget plus slack ([`HANG`] is the hard ceiling);
//! 3. the failure is an [`Outcome`] the host can toast (`Error` / `Killed`), never silence;
//! 4. the engine keeps working: the next snippet runs and sees a sane `mmux` global.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_js::{code, Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, Script};
use proptest::prelude::*;
use serde_json::{json, Value};

const HANG: Duration = Duration::from_secs(20);
const BUDGET_MS: u64 = 300;

/// A host that answers everything at once (async calls echo), and counts console bytes.
#[derive(Default)]
struct Echo {
    console_bytes: Mutex<usize>,
    calls: Mutex<usize>,
}

impl Host for Echo {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        *self.calls.lock().unwrap() += 1;
        match call {
            HostCall::Nodes { .. } => Ok(json!(["a", "b"])),
            HostCall::CommandsList { .. } => Ok(json!([])),
            HostCall::State => Err(HostError::ui_only("mmux.state()")),
            _ => Ok(Value::Null),
        }
    }
    fn start(&self, call: HostCall, reply: Reply) {
        *self.calls.lock().unwrap() += 1;
        match call {
            HostCall::Prompt { .. } => drop(reply), // dropped unanswered: rejects `internal`
            HostCall::Call { method, .. } if method == "never" => std::mem::forget(reply), // never answered
            c => reply.send(Ok(json!({"call": c.name()}))),
        }
    }
    fn console(&self, _level: &str, text: &str) {
        *self.console_bytes.lock().unwrap() += text.len();
    }
}

fn engine() -> (Engine, Arc<Echo>) {
    let h = Arc::new(Echo::default());
    (Engine::new(EngineConfig { budget_ms: BUDGET_MS, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None }, h.clone()), h)
}

/// Run `src`; the outcome and the work it took ([`mmux_testkit::Stopwatch`]: wall clock stretched by a loaded
/// machine does not count; a runaway snippet still does, and [`HANG`] is the hard wall-clock ceiling).
fn run(e: &Engine, src: &str) -> (Outcome, Duration) {
    let t = mmux_testkit::Stopwatch::start();
    let o = e.run_wait(Script::Inline(src.into()), json!({"pane": "p1"}), HANG).unwrap_or_else(|| panic!("hung: {}", short(src)));
    (o, t.elapsed())
}

fn short(s: &str) -> String {
    s.chars().take(80).collect()
}

/// The engine still answers and its `mmux` global is the real one.
fn still_works(e: &Engine) {
    let (o, _) = run(e, "return [1 + 1, typeof mmux.notify, typeof mmux.machine, Object.isFrozen(mmux)]");
    assert_eq!(o, Outcome::Ok(json!([2, "function", "function", true])), "engine broken after a hostile run");
}

fn failed(o: &Outcome) -> bool {
    matches!(o, Outcome::Error(_) | Outcome::Killed { .. })
}

/// (name, snippet, expectation): `fail` = must end as Error/Killed, `any` = any outcome is fine.
const CORPUS: &[(&str, &str, &str)] = &[
    ("infinite loop", "for(;;){}", "fail"),
    ("infinite while after await", "await 0; while(true){}", "fail"),
    ("deep recursion", "function f(){ return f() } return f()", "fail"),
    ("mutual recursion", "const a=()=>b(), b=()=>a(); return a()", "fail"),
    ("recursion through getters", "const o={get x(){return this.x}}; return o.x", "fail"),
    ("recursion through toString", "const o={toString(){return ''+o}}; return ''+o", "any"),
    ("microtask flood", "for(;;){ await null }", "fail"),
    ("promise chain flood", "let p=Promise.resolve(); for(let i=0;i<1e6;i++) p=p.then(()=>0); await p; for(;;){}", "fail"),
    ("unsettled promise", "await new Promise(()=>{})", "fail"),
    ("dropped host reply", "await mmux.prompt('x')", "fail"),
    ("throw a string", "throw 'boom'", "fail"),
    ("throw an object", "throw {toString(){ throw new Error('nested') }}", "fail"),
    ("throw null", "throw null", "fail"),
    ("throw in a host callback", "await mmux.sh.run('x', {onOutput(){ throw new Error('cb') }}); throw 1", "fail"),
    ("reject with a cyclic value", "const o={}; o.o=o; await Promise.reject(o)", "fail"),
    ("return a cyclic value", "const o={}; o.o=o; return o", "fail"),
    ("return a deep value", "let o={}; for(let i=0;i<200000;i++) o={a:o}; return o", "fail"),
    ("return a deep array", "let o=[]; for(let i=0;i<200000;i++) o=[o]; return o", "fail"),
    ("return a huge sparse array", "const a=[]; a.length=2**32-1; return a", "fail"),
    ("deep value into a native", "let o={}; for(let i=0;i<200000;i++) o={a:o}; mmux.notify('t'); return mmux.machine().call('m', o)", "fail"),
    ("huge sparse array into a native", "const a=[]; a.length=2**32-1; return mmux.machines(a)", "fail"),
    // fuzz/regressions/js_eval/sparse-join: Boa's join reserved 64 GiB up front and aborted
    ("huge sparse array as a string argument", "const a=[]; a.length=2**32-1; return mmux.sleep(a)", "fail"),
    ("huge sparse array joined", "const a=[]; a.length=2**32-1; return String(a).length", "fail"),
    ("deeply nested array to string", "let o=[]; for(let i=0;i<100000;i++) o=[o]; return String(o).length", "fail"),
    // fuzz/regressions/js_eval/sparse-stringify: Boa's JSON.stringify reserved 96 GiB up front and aborted
    // fuzz/regressions/js_eval/repeat-2-28: Boa's repeat asked for 6 GiB for a 2^28-char result and aborted
    ("huge repeat", "return String.prototype.repeat.call(' ', 268470528).length", "fail"),
    ("huge padStart", "return 'x'.padStart(1e9).length", "fail"),
    ("huge padEnd", "return 'x'.padEnd(2**30, 'ab').length", "fail"),
    ("huge sparse array stringified", "const a=[]; a.length=2**32-1; return JSON.stringify(a).length", "fail"),
    // fuzz/regressions/js_eval/sparse-stringify-after-await: after an `await` (job pump, no budget) the walk
    // over 2^32 holes ran until the loop limit; now refused up front
    ("huge sparse array stringified after await", "await mmux.notify([]); const a=[]; a.length=2**32-1; return JSON.stringify(a, new Map(), '.appl', 0)", "fail"),
    ("deeply nested object stringified", "let o={}; for(let i=0;i<100000;i++) o={a:o}; return JSON.stringify(o).length", "fail"),
    // Boa's CreateListFromArrayLike reserved 64 GiB up front for a 2^32 length (vendored patch: grows as it goes)
    ("apply with a huge array-like", "return Math.max.apply(null, {length: 2**32 - 1})", "fail"),
    ("padStart with a huge length", "return String.prototype.padStart.call('x', 2**32 - 1, 'ab').length", "fail"),
    ("cyclic args into a native", "const o={}; o.o=o; return mmux.machine().call('m', o)", "fail"),
    ("bigint into a native", "return mmux.machine().call('m', {n: 10n})", "fail"),
    ("symbol into a native", "return mmux.machine().call('m', {n: Symbol('x')})", "fail"),
    ("wrong types into natives", "mmux.notify(); mmux.notify(null, {}); mmux.ui.toast(); return mmux.commands.run(42)", "fail"),
    ("NaN and negative durations", "await mmux.sleep(NaN); await mmux.sleep(-5); await mmux.sleep(-Infinity); return mmux.sleep('-3s')", "fail"),
    ("Infinity sleep is capped, budget free while sleeping", "mmux.sleep(Infinity); return 1", "any"),
    ("huge timeout", "return mmux.machine().call('m', {}, {timeout: 1e308})", "any"),
    ("unknown host call", "return mmux.machine('x').call('')", "fail"),
    ("re-entrant API from a getter", "const p={get method(){ return mmux.commands.list() }}; return mmux.machine().call(p)", "fail"),
    ("re-entrant API in toString", "return mmux.notify({toString(){ mmux.notify('inner'); return 'outer' }})", "any"),
    ("poison mmux (frozen)", "'use strict'; mmux.notify = () => 1", "fail"),
    ("delete mmux", "'use strict'; delete globalThis.mmux", "fail"),
    ("redefine mmux", "Object.defineProperty(globalThis, 'mmux', {value: 1})", "fail"),
    ("poison Object.prototype", "Object.prototype.toJSON = () => { throw 1 }; Object.prototype.then = (r) => r(1); return {a: 1}", "poisons"),
    ("poison Array.prototype", "Array.prototype.map = () => { throw new Error('poisoned') }; Array.prototype[Symbol.iterator] = function*(){ for(;;) yield 1 }; return [1, 2]", "poisons"),
    ("poison Promise", "Promise.prototype.then = function(){ for(;;){} }; return mmux.machine().call('m')", "poisons"),
    ("poison JSON", "JSON.stringify = () => { throw 1 }; console.log({a: 1}); return 1", "poisons"),
    ("poison Function.prototype.call", "Function.prototype.call = null; Function.prototype.apply = null; return mmux.machine().call('m')", "poisons"),
    ("console flood", "for (let i = 0; i < 1e9; i++) console.log('x'.repeat(1000))", "fail"),
    ("big string doubling is stopped", "let s = 'x'; for (let i = 0; i < 20; i++) s += s; return s.length", "any"),
    ("repeat is bounded by the loop backstop", "return 'x'.repeat(2**28).length", "fail"),
    ("invalid surrogates and controls", "return '\\ud800\\udfff\\u0000\\u001b[2J\\uffff' + String.fromCharCode(0xd800)", "any"),
    ("invalid utf-8 lookalikes in source", "return '\u{FFFD}\u{0}\u{1b}]52;c;AAAA\u{7}'", "any"),
    ("syntax error", "return )(", "fail"),
    ("deep parens", "", "deep:("),
    ("deep brackets", "", "deep:["),
    ("deep braces", "", "deep:{"),
    ("deep unary", "", "deep:!"),
    ("deep arrows", "", "deep:a=>"),
    ("deep ternary", "", "deep:1?1:"),
    ("deep template", "", "deep:`${"),
    ("eval", "return eval('1+1')", "any"),
    ("Function constructor", "return Function('return 1')()", "any"),
    ("import()", "return await import('fs')", "fail"),
    ("WeakRef / FinalizationRegistry", "new FinalizationRegistry(() => {}).register({}, 1); return typeof WeakRef", "any"),
    ("generator that never ends", "function* g(){ for(;;) yield 1 } for (const _ of g()) {}", "fail"),
    ("labelled continue spin", "a: for(;;){ continue a }", "fail"),
    ("regex catastrophic backtracking (bounded)", "return /^(a+)+$/.test('a'.repeat(22) + 'b')", "any"),
    ("sort with a throwing comparator", "return [3,1,2].sort(() => { throw new Error('cmp') })", "fail"),
    ("sort with an inconsistent comparator", "return Array.from({length: 1000}, (_, i) => i).sort(() => Math.random() - 0.5).length", "any"),
    ("typed array sort with a random comparator", "const a = new Float64Array(1000).map((_, i) => i); return a.sort(() => Math.random() - 0.5).length", "any"),
    ("toSorted with a random comparator", "return Array.from({length: 1000}, (_, i) => i).toSorted(() => Math.random() - 0.5).length", "any"),
    ("default sort with random toString", "return Array.from({length: 500}, () => ({toString: () => String(Math.random())})).sort().length", "any"),
    ("sort of a huge sparse array-like", "return Array.prototype.sort.call({length: 2**53 - 1})", "fail"),
    ("Proxy traps that throw", "const p = new Proxy({}, {get(){ throw 1 }, ownKeys(){ throw 2 }}); return mmux.machine().call('m', p)", "any"),
    ("return a Proxy", "return new Proxy({a: 1}, {ownKeys(){ for(;;){} }})", "any"),
    ("context is read-only", "'use strict'; mmux.context.pane = 'x'; return mmux.context.pane", "any"),
];

fn deep(pattern: &str, n: usize) -> String {
    let close = match pattern {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        "`${" => "}`",
        _ => "",
    };
    let body = match pattern {
        "{" => format!("{}{}", "{".repeat(n), "}".repeat(n)),
        _ => format!("return {}1{}", pattern.repeat(n), close.repeat(n)),
    };
    body
}

#[test]
fn hostile_corpus() {
    let (e, _h) = engine();
    for (name, src, expect) in CORPUS {
        let src = match expect.strip_prefix("deep:") {
            Some(p) => deep(p, 50_000),
            None => src.to_string(),
        };
        let (o, took) = run(&e, &src);
        // CPU budget + waiting on the 25 ms slices + rebuilding the context
        assert!(took < mmux_testkit::scaled(Duration::from_millis(BUDGET_MS * 10 + 2000)), "{name}: took {took:?}");
        if *expect == "poisons" {
            // globals survive runs by design (one warm context): a snippet that patches built-ins changes
            // later runs until the context is rebuilt (config reload, a killed or cancelled run)
            e.reconfigure(EngineConfig { budget_ms: BUDGET_MS, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None });
        } else if *expect != "any" {
            assert!(failed(&o), "{name}: expected a failure, got {o:?}");
            assert!(o.toast().is_some_and(|t| !t.is_empty()), "{name}: no toast text");
        }
        still_works(&e);
    }
}

#[test]
fn nesting_just_under_the_limit_still_runs() {
    let (e, _h) = engine();
    let (o, _) = run(&e, &deep("(", 100));
    assert_eq!(o, Outcome::Ok(json!(1)));
    let (o, _) = run(&e, &deep("[", 100));
    assert!(matches!(o, Outcome::Ok(_)), "{o:?}");
}

/// Every JS file in the repo (mods, apps, SDKs, plugins) passes the nesting guard with room to spare: the guard
/// refuses only pathological code.
#[test]
fn repo_javascript_passes_the_nesting_guard() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut stack = vec![root.clone()];
    let (mut n, mut worst) = (0, (0u32, String::new()));
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if !matches!(name.as_str(), "target" | "node_modules" | ".git" | "vendor" | ".build" | "fuzz") {
                    stack.push(p);
                }
            } else if name.ends_with(".js") || name.ends_with(".mjs") {
                let Ok(src) = std::fs::read_to_string(&p) else { continue };
                n += 1;
                let c = mmux_js::nesting::cost(&src);
                if c > worst.0 {
                    worst = (c, p.display().to_string());
                }
            }
        }
    }
    assert!(n > 50, "found only {n} js files");
    assert!(worst.0 * 2 < mmux_js::nesting::MAX_COST, "{} costs {} (limit {})", worst.1, worst.0, mmux_js::nesting::MAX_COST);
}

#[test]
fn queue_overflow_is_refused_not_dropped() {
    let (e, _h) = engine();
    let (tx, rx) = std::sync::mpsc::channel();
    let ids: Vec<_> = (0..40)
        .map(|_| {
            let (id, r) = e.run_notify(Script::Inline("for(;;){}".into()), Value::Null);
            tx.send(r).unwrap();
            id
        })
        .collect();
    drop(tx);
    let outs: Vec<Outcome> = rx.iter().map(|r| r.recv_timeout(Duration::from_secs(60)).expect("every queued run ends")).collect();
    assert_eq!(outs.len(), ids.len());
    assert!(outs.iter().any(|o| matches!(o, Outcome::Error(m) if m.starts_with("busy"))), "no busy refusal");
    assert!(outs.iter().all(failed));
    still_works(&e);
}

#[test]
fn cancel_storm_and_drop_mid_run() {
    let (e, _h) = engine();
    for _ in 0..20 {
        let (id, rx) = e.run_notify(Script::Inline("for(;;){}".into()), Value::Null);
        e.cancel_run(id);
        e.cancel();
        let o = rx.recv_timeout(HANG).expect("cancelled run ends");
        assert!(failed(&o) || o == Outcome::Cancelled, "{o:?}");
    }
    still_works(&e);
    // dropping the engine while a run spins must not hang or panic
    let (e2, _) = engine();
    let _ = e2.run(Script::Inline("for(;;){}".into()), Value::Null);
    std::thread::sleep(Duration::from_millis(50));
    drop(e2);
}

#[test]
fn js_file_hostile_paths() {
    let dir = tempfile::tempdir().unwrap();
    let h = Arc::new(Echo::default());
    let e = Engine::new(EngineConfig { budget_ms: BUDGET_MS, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: Some(dir.path().to_path_buf()) }, h);
    std::fs::write(dir.path().join("big.js"), "x".repeat(mmux_js::MAX_SOURCE_BYTES + 1)).unwrap();
    std::fs::write(dir.path().join("bad.js"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    std::fs::write(dir.path().join("deep.js"), deep("(", 10_000)).unwrap();
    for p in ["", "/etc/passwd", "../x.js", "big.js", "bad.js", "deep.js", "missing.js", ".", "a\0b.js", &"a/".repeat(5000)] {
        let o = e.run_wait(Script::File(p.into()), Value::Null, HANG).expect("ends");
        assert!(matches!(o, Outcome::Error(_)), "{p:?}: {o:?}");
    }
}

/// A host call nobody answers waits (waiting is not CPU; the host owns call timeouts), but Esc still ends it
/// and the next run works.
#[test]
fn never_answered_call_is_cancellable() {
    let (e, _h) = engine();
    let (id, rx) = e.run_notify(Script::Inline("await mmux.machine().call('never')".into()), Value::Null);
    std::thread::sleep(Duration::from_millis(200));
    assert!(e.is_running());
    assert!(e.cancel_run(id));
    assert_eq!(rx.recv_timeout(HANG).expect("ends"), Outcome::Cancelled);
    still_works(&e);
}

/// The JS sort (finding F3) keeps the spec's results.
#[test]
fn sort_semantics() {
    let (e, _h) = engine();
    let cases = [
        ("return [3, 1, 10, 2].sort()", json!([1, 10, 2, 3])),
        ("return [3, 1, 10, 2].sort((a, b) => a - b)", json!([1, 2, 3, 10])),
        ("return [3, undefined, 1, , 2].sort()", json!([1, 2, 3, null, null])),
        ("const a = [3, undefined, 1, , 2]; a.sort(); return [a.length, 3 in a, 4 in a]", json!([5, true, false])),
        ("return [{k: 1, i: 0}, {k: 0, i: 1}, {k: 1, i: 2}, {k: 0, i: 3}].sort((a, b) => a.k - b.k).map(x => x.i)", json!([1, 3, 0, 2])),
        ("return [2, 1].sort(() => NaN)", json!([2, 1])),
        ("return Array.from(new Float64Array([3, NaN, -0, 0, -1]).sort()).map(x => Object.is(x, -0) ? '-0' : String(x))", json!(["-1", "-0", "0", "3", "NaN"])),
        ("return Array.from(new Int8Array([3, 1, 2]).sort((a, b) => b - a))", json!([3, 2, 1])),
        ("const a = [3, 1, 2]; const b = a.toSorted(); return [a, b]", json!([[3, 1, 2], [1, 2, 3]])),
        ("const a = new Uint8Array([3, 1, 2]); const b = a.toSorted(); return [Array.from(a), Array.from(b), b instanceof Uint8Array]", json!([[3, 1, 2], [1, 2, 3], true])),
        ("return Array.prototype.sort.call({0: 'b', 1: 'a', length: 2})", json!({"0": "a", "1": "b", "length": 2})),
        ("try { [1].sort(1) } catch (e) { return e instanceof TypeError }", json!(true)),
        ("return [Array.prototype.sort.name, Array.prototype.sort.length, Object.keys(Array.prototype).length]", json!(["sort", 1, 0])),
        ("const a = [1, null, undefined, , 'x']; return [a.join(), a.join(undefined), [1, 2].join(null), String([1, [2, 3]])]", json!(["1,,,,x", "1,,,,x", "1null2", "1,2,3"])),
        ("const a = [1, 2]; a.push(a); return [String(a), [].join(), Array.prototype.join.call({length: 2, 0: 'a'}, '-')]", json!(["1,2,", "", "a-"])),
        ("return [Array(5000).fill('ab').join('').length, Array.prototype.join.name, Array.prototype.join.length]", json!([10000, "join", 1])),
        ("const r = []; for (const f of [() => 'ab'.repeat(-1), () => 'ab'.repeat(Infinity), () => ''.repeat(Infinity), () => String.prototype.repeat.call(null, 1)]) { try { f(); r.push('ok') } catch (e) { r.push(e.constructor.name) } } return [...r, 'ab'.repeat(3), ''.repeat(1e9), 'ab'.repeat(2.7), 'ab'.repeat(NaN), 'x'.padStart(4, 'ab'), 'x'.padEnd(3), 'x'.padStart(1e9, ''), String.prototype.repeat.name, String.prototype.padStart.length]",
            json!(["RangeError", "RangeError", "RangeError", "TypeError", "ababab", "", "abab", "", "abax", "x  ", "x", "repeat", 1])),
        ("return JSON.stringify({a: [1, 'x', null, undefined, () => 1, NaN, -0, new Number(3), new String('s'), new Boolean(false)], b: undefined, d: new Date(0), n: {}}, null, 2)",
            json!("{\n  \"a\": [\n    1,\n    \"x\",\n    null,\n    null,\n    null,\n    null,\n    0,\n    3,\n    \"s\",\n    false\n  ],\n  \"d\": \"1970-01-01T00:00:00.000Z\",\n  \"n\": {}\n}")),
        ("return [JSON.stringify({a: 1, b: [1, {c: 2}]}, ['a', 'b', 'c']), JSON.stringify({a: 1, b: 2}, (k, v) => k === 'a' ? undefined : v), JSON.stringify([[]], null, '--'), JSON.stringify({toJSON(k) { return 'k=' + k }}), JSON.stringify([new Map(), {x: Symbol()}]), JSON.stringify('q\"\\n'), typeof JSON.stringify(undefined)]",
            json!(["{\"a\":1,\"b\":[1,{\"c\":2}]}", "{\"b\":2}", "[\n--[]\n]", "\"k=\"", "[{},{}]", r#""q\"\n""#, "undefined"])),
        ("const a = {}; a.a = a; const r = []; try { JSON.stringify(a) } catch (e) { r.push(e instanceof TypeError) } try { JSON.stringify(1n) } catch (e) { r.push(e instanceof TypeError) } return [...r, JSON.stringify.name, JSON.stringify.length]", json!([true, true, "stringify", 3])),
    ];
    for (src, want) in cases {
        assert_eq!(run(&e, src).0, Outcome::Ok(want), "{src}");
    }
}

#[test]
fn host_errors_reach_js_with_codes() {
    let (e, _h) = engine();
    let (o, _) = run(&e, "try { mmux.state() } catch (err) { return err.code }");
    assert_eq!(o, Outcome::Ok(json!(code::UI_ONLY)));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, .. ProptestConfig::default() })]

    /// Arbitrary text as a snippet: any outcome, but bounded and the engine survives.
    #[test]
    fn arbitrary_source_never_breaks_the_engine(src in "(\\PC|[(){}\\[\\]`$;,!?=>'\"/*\\\\]){0,200}") {
        let (e, _h) = engine();
        let (_o, took) = run(&e, &src);
        prop_assert!(took < mmux_testkit::scaled(Duration::from_secs(10)));
        still_works(&e);
    }

    /// Hostile-ish fragments glued together (the generator the fuzzer's dictionary is built from).
    #[test]
    fn spliced_fragments_never_break_the_engine(parts in proptest::collection::vec(prop::sample::select(FRAGMENTS), 0..24)) {
        let (e, _h) = engine();
        let (_o, _) = run(&e, &parts.concat());
        still_works(&e);
    }

    /// Any JSON-ish argument shape into every native.
    #[test]
    fn natives_take_any_arguments(kind in prop::sample::select(NATIVES), arg in arb_js_value()) {
        let (e, _h) = engine();
        let src = format!("return {kind}({arg})");
        if kind == "mmux.sleep" {
            // waiting is free by design (up to MAX_SLEEP_MS, e.g. `mmux.sleep(2**53+1)`): Esc must end it
            let (id, rx) = e.run_notify(Script::Inline(src), Value::Null);
            if rx.recv_timeout(mmux_testkit::scaled(Duration::from_secs(2))).is_err() {
                e.cancel_run(id);
                prop_assert!(rx.recv_timeout(mmux_testkit::scaled(Duration::from_secs(2))).is_ok(), "sleep not cancelled");
            }
        } else {
            let (_o, took) = run(&e, &src);
            prop_assert!(took < mmux_testkit::scaled(Duration::from_secs(10)));
        }
        still_works(&e);
    }
}

const FRAGMENTS: &[&str] = &[
    "(", ")", "{", "}", "[", "]", ";", ",", "await ", "return ", "mmux.", "notify(", "machine(", ").call(", "sleep(",
    "'x'", "1e308", "NaN", "-1", "null", "undefined", "for(;;)", "while(0)", "=>", "function(){", "throw ", "new ",
    "Proxy(", "Symbol()", "10n", "this", "globalThis.", "Object.prototype.", "=", "x", "`${", "}`", "/re/", "//", "\n",
];

const NATIVES: &[&str] = &[
    "mmux.notify", "mmux.sleep", "mmux.prompt", "mmux.state", "mmux.machine", "mmux.machines", "mmux.commands.run",
    "mmux.commands.list", "mmux.machine().call", "mmux.machine().request", "mmux.machine().signal",
    "mmux.machine().agents.send", "mmux.machine().panes.write", "mmux.machine().apps.logs", "mmux.sh.run",
    "mmux.ui.sheet", "mmux.ui.toast", "console.log",
];

fn arb_js_value() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        Just("undefined".to_string()),
        Just("null".to_string()),
        Just("NaN".to_string()),
        Just("-Infinity".to_string()),
        Just("-0".to_string()),
        Just("2**53+1".to_string()),
        Just("10n".to_string()),
        Just("Symbol('s')".to_string()),
        Just("(()=>{ throw 1 })".to_string()),
        Just("{ get x(){ throw 1 } }".to_string()),
        Just("{ toString(){ throw 1 } }".to_string()),
        Just("(o => (o.o = o, o))({})".to_string()),
        Just("new Proxy({}, {})".to_string()),
        any::<i64>().prop_map(|n| n.to_string()),
        any::<f64>().prop_map(|f| format!("{f:?}").replace("inf", "Infinity")),
        "\\PC{0,20}".prop_map(|s| format!("{s:?}")),
    ];
    leaf.prop_recursive(4, 32, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(|v| format!("[{}]", v.join(","))),
            proptest::collection::vec(("[a-z]{1,4}", inner), 0..4)
                .prop_map(|v| format!("({{{}}})", v.into_iter().map(|(k, x)| format!("{k}: {x}")).collect::<Vec<_>>().join(","))),
        ]
    })
}

// ---------------------------------------------------------------- interrupt, heap cap, native stack (F12–F15)

/// A loop of 9M iterations: under the per-frame loop backstop, so only the interrupt can stop a run of many.
const SPIN: &str = "for (let i = 0; i < 9e6; i++);";

/// JS that a builtin calls (not the budgeted top level): before the interrupt these ran ~1 s per call, with the
/// budget and Esc ignored, for hours (docs/fuzzing.md F12).
fn callback_spins() -> Vec<(&'static str, String)> {
    vec![
        ("map", format!("[...Array(1e4)].map(() => {{ {SPIN} }})")),
        ("forEach", format!("Array(1e4).fill(0).forEach(() => {{ {SPIN} }})")),
        ("sort comparator", format!("[...Array(1e4).keys()].sort((a, b) => {{ {SPIN} return a - b }})")),
        ("Function.prototype.call", format!("const f = function () {{ {SPIN} }}; Array.from({{length: 1e4}}, () => f.call(null))")),
        ("Function.prototype.apply", format!("const f = function () {{ {SPIN} }}; [...Array(1e4)].forEach(() => Reflect.apply(f, null, []))")),
        ("getter", format!("const o = {{ get x() {{ {SPIN} return 1 }} }}; for (;;) o.x")),
        ("setter", format!("const o = {{ set x(v) {{ {SPIN} }} }}; for (;;) o.x = 1")),
        ("promise jobs", format!("let p = Promise.resolve(); for (let k = 0; k < 1e4; k++) p = p.then(() => {{ {SPIN} }}); await p")),
        ("JSON reviver", format!("JSON.parse('[' + Array(1e4).fill(0) + ']', (k, v) => {{ {SPIN} return v }})")),
        ("replace callback", format!("'a'.repeat(1e4).replace(/a/g, () => {{ {SPIN} return 'b' }})")),
        ("toString in a native", format!("const o = {{ toString() {{ {SPIN} return 'x' }} }}; for (;;) String(o)")),
    ]
}

/// The CPU budget stops JS anywhere, and a script cannot catch the stop.
#[test]
fn budget_kills_inside_callbacks() {
    let (e, _h) = engine();
    let mut cases = callback_spins();
    // try / catch / finally do not see the stop (an uncatchable engine error), around the builtin or inside it
    cases.push(("try/catch around", format!("try {{ [...Array(1e4)].map(() => {{ {SPIN} }}) }} catch (e) {{}} finally {{ return 'swallowed' }}")));
    cases.push(("try/catch inside", format!("return [...Array(1e4)].map(() => {{ try {{ {SPIN} }} catch (e) {{ return 'swallowed' }} }}).length")));
    cases.push(("catch then spin again", format!("for (;;) {{ try {{ [1].map(() => {{ {SPIN} }}) }} catch (e) {{}} }}")));
    for (name, src) in cases {
        let (o, took) = run(&e, &src);
        assert_eq!(o, Outcome::Killed { budget_ms: BUDGET_MS }, "{name}");
        assert!(took < mmux_testkit::scaled(Duration::from_millis(BUDGET_MS + 1500)), "{name}: took {took:?}");
        still_works(&e);
    }
}

/// Esc stops JS running inside a builtin's callback promptly (a generous budget: only the cancel can end it).
#[test]
fn esc_stops_a_callback_loop() {
    let h = Arc::new(Echo::default());
    let e = Engine::new(EngineConfig::with_budget(600_000), h);
    for (name, src) in callback_spins().into_iter().take(3) {
        let (id, rx) = e.run_notify(Script::Inline(src), Value::Null);
        std::thread::sleep(Duration::from_millis(300));
        assert!(e.is_running(), "{name}");
        let t = mmux_testkit::Stopwatch::start();
        assert!(e.cancel_run(id));
        let o = rx.recv_timeout(HANG).unwrap_or_else(|_| panic!("{name}: cancel ignored"));
        let took = t.elapsed();
        assert_eq!(o, Outcome::Cancelled, "{name}");
        assert!(took < mmux_testkit::scaled(Duration::from_millis(250)), "{name}: stopped {took:?} after Esc");
        still_works(&e);
    }
}

/// A builtin whose single steps are slow (each level of an indented `JSON.stringify` copies the whole text
/// below it: few check points, seconds between them) still stops on time: the watchdog / Esc set the interrupt
/// flag, which is read at the very next check point (fuzz: js_eval/stringify-deep-indent).
const SLOW_STEPS: &str = "let o = {}; for (let i = 0; i < 5000; i++) o = {a: o}; return JSON.stringify(o, null, 10).length";

#[test]
fn slow_native_steps_stop_on_time() {
    let (e, _h) = engine();
    let (o, took) = run(&e, SLOW_STEPS);
    assert_eq!(o, Outcome::Killed { budget_ms: BUDGET_MS });
    assert!(took < mmux_testkit::scaled(Duration::from_millis(BUDGET_MS + 1000)), "budget: took {took:?}");
    still_works(&e);
    let e = Engine::new(EngineConfig { budget_ms: 600_000, memory_mb: 4096, config_dir: None }, Arc::new(Echo::default()));
    let (id, rx) = e.run_notify(Script::Inline(SLOW_STEPS.into()), Value::Null);
    std::thread::sleep(Duration::from_millis(300));
    assert!(e.is_running());
    let t = mmux_testkit::Stopwatch::start();
    assert!(e.cancel_run(id));
    let o = rx.recv_timeout(HANG).expect("cancel ignored");
    assert_eq!(o, Outcome::Cancelled);
    assert!(t.elapsed() < mmux_testkit::scaled(Duration::from_millis(500)), "stopped {:?} after Esc", t.elapsed());
    still_works(&e);
}

/// The heap cap stops runaway allocation with a clear outcome (F13); the next run works.
#[test]
fn heap_cap_stops_runaway_allocation() {
    assert!(mmux_js::heap::installed(), "the metered allocator is the global allocator of every mmux-js binary");
    let h = Arc::new(Echo::default());
    // a long budget: the cap, not the clock, must be what stops these. A small cap: reaching it is the work
    // (Array(1e8).fill reaches 64 MiB after millions of element writes: ~16 s of a debug build on a CI runner)
    let e = Engine::new(EngineConfig { budget_ms: 60_000, memory_mb: 16, config_dir: None }, h);
    for (name, src) in [
        ("string doubling", "let s = 'x'; for (;;) s += s"),
        ("Array(1e8).fill", "return Array(1e8).fill(0).length"),
        ("typed array held", "const a = new Uint8Array(2 ** 28); for (let i = 0; i < 1e6; i++); return a.length"),
        ("array of strings", "const a = []; for (;;) a.push('x'.repeat(2 ** 20) + a.length)"),
        ("Map growth", "const m = new Map(); for (let i = 0; ; i++) m.set(i, {i})"),
        ("in a callback", "[...Array(1e3)].map(() => 'y'.repeat(2 ** 22) + Math.random())"),
        ("caught and retried", "const k = []; for (;;) { try { k.push(new Float64Array(2 ** 20)) } catch (e) {} }"),
    ] {
        let t = mmux_testkit::Stopwatch::start();
        let (o, _) = run(&e, src);
        assert_eq!(o, Outcome::OutOfMemory { memory_mb: 16 }, "{name}");
        assert!(o.toast().unwrap().contains("16 MiB"), "{name}: {:?}", o.toast());
        assert!(t.elapsed() < mmux_testkit::scaled(Duration::from_secs(15)), "{name}: took {:?}", t.elapsed());
        still_works(&e);
    }
    // garbage is not a leak: a forced collection runs before a run is called out of memory (320 MiB of buffers
    // under the 16 MiB cap; typed arrays, not `Array(1e5).fill`: 4·10⁷ element writes are ~30 s of a debug build)
    let (o, _) = run(&e, "let n = 0; for (let i = 0; i < 400; i++) n += new Float64Array(1e5).length; return n");
    assert_eq!(o, Outcome::Ok(json!(40_000_000)));
}

/// Native recursion that pushes no VM frame ends as a RangeError instead of overflowing the stack (F14).
#[test]
fn native_recursion_is_a_range_error() {
    // building a 10^6-deep value takes a while in a debug build: the budget must not be what stops these
    let e = Engine::new(EngineConfig::with_budget(30_000), Arc::new(Echo::default()));
    for (name, src) in [
        ("flat(Infinity)", "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; return a.flat(Infinity).length"),
        ("Proxy chain get", "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); return p.x"),
        ("Proxy chain has", "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); return 'x' in p"),
        ("Proxy chain keys", "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); return Object.keys(p)"),
        ("Proxy get-trap chain", "let p = {}; for (let i = 0; i < 1e4; i++) { const t = p; p = new Proxy({}, {get: (o, k) => t[k]}) } return p.x"),
        ("prototype chain", "let o = {}; for (let i = 0; i < 1e6; i++) o = Object.create(o); return o.x"),
        ("toString chain", "let o = {}; for (let i = 0; i < 1e4; i++) { const p = o; o = {toString() { return String(p) }} } return String(o)"),
        ("valueOf chain", "let o = 1; for (let i = 0; i < 1e4; i++) { const p = o; o = {valueOf() { return +p }} } return +o"),
        ("JSON.stringify deep", "let o = {}; for (let i = 0; i < 1e6; i++) o = {a: o}; return JSON.stringify(o).length"),
    ] {
        let (o, took) = run(&e, src);
        assert!(failed(&o), "{name}: {o:?}");
        assert!(took < HANG, "{name}: took {took:?}");
        still_works(&e);
    }
    // a script can catch the RangeError and go on
    let (o, _) = run(&e, "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; try { a.flat(Infinity) } catch (e) { return e instanceof RangeError }");
    assert_eq!(o, Outcome::Ok(json!(true)));
}
