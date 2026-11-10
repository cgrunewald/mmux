//! h05 runtime: Boa host, module loader, View lifecycle, timers, storage, net.
//! Every test uses a temp app home (never the real ~/.config).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use boa_engine::{js_string, JsValue, NativeFunction};
use mmux_herdr::js::runtime::{current_copy, Runtime};
use mmux_herdr::{Diag, Home};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

/// Registers the two natives the test mods import: `gpui-kit` (View) and a fake `herdr` exporting `window()`
/// and `copyId()` (which reports `current_copy`, also from inside `await` continuations).
fn natives(rt: &mut Runtime) {
    let view = rt.view_class();
    rt.register_native_module("gpui-kit", move |_ctx| {
        Ok(vec![("View".to_string(), JsValue::from(view.clone()))])
    });
    rt.register_native_module("herdr", |ctx| {
        let window =
            NativeFunction::from_fn_ptr(|_, _, _| Ok(JsValue::from(js_string!("herdr-window"))))
                .to_js_function(ctx.realm());
        let copy_id = NativeFunction::from_fn_ptr(|_, _, ctx| {
            Ok(JsValue::from(current_copy(ctx).unwrap_or(0) as f64))
        })
        .to_js_function(ctx.realm());
        Ok(vec![
            ("window".to_string(), window.into()),
            ("copyId".to_string(), copy_id.into()),
        ])
    });
}

fn runtime(home: &TempDir) -> Runtime {
    let mut rt = Runtime::new(&Home::new(home.path())).expect("runtime builds");
    rt.set_watch_interval(0);
    natives(&mut rt);
    rt
}

fn logs(rt: &mut Runtime) -> Vec<String> {
    rt.take_logs().into_iter().map(|l| l.msg).collect()
}

fn render_str(rt: &mut Runtime, copy: u64) -> String {
    let v = rt.render(copy).unwrap_or_else(|d| panic!("render: {d}"));
    v.as_string()
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_else(|| format!("{}", v.display()))
}

fn no_errors(rt: &Runtime) {
    let errs: Vec<Diag> = rt.diags().into_iter().filter(|d| d.is_error()).collect();
    assert!(errs.is_empty(), "unexpected diags: {errs:?}");
}

#[test]
fn module_graph_with_relative_imports() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(
        r,
        "mods/shared.js",
        "export const greet = (n) => `hi ${n}`;\nconsole.log('shared top level');\n",
    );
    write(
        r,
        "mods/graph/lib/util.js",
        "import { greet } from '../../shared.js';\nexport const label = (n) => greet(n).toUpperCase();\n",
    );
    write(
        r,
        "mods/graph/main.js",
        r#"import { View } from "gpui-kit";
import { label } from "./lib/util.js";
import { greet } from "../shared.js";
export default class Graph extends View {
  constructor(props) { super(props); this.name = props?.name ?? "anon"; }
  render(cx) { return `${label(this.name)}|${greet("x")}`; }
}
"#,
    );
    let mut rt = runtime(&home);
    let a = rt
        .open("graph", serde_json::json!({"name": "ada"}))
        .unwrap();
    let b = rt
        .open("graph", serde_json::json!({"name": "bob"}))
        .unwrap();
    assert_eq!(render_str(&mut rt, a), "HI ADA|hi x");
    assert_eq!(render_str(&mut rt, b), "HI BOB|hi x");
    // shared.js imported twice (two specifiers, one file) and by two copies: top level ran once.
    assert_eq!(logs(&mut rt), vec!["shared top level"]);
    no_errors(&rt);

    // Imports outside the home and unknown bare names are refused with a diag.
    write(
        r,
        "mods/escape/main.js",
        "import x from '../../../../etc/passwd.js';\nexport default class {}\n",
    );
    let d = rt.load_mod("escape").unwrap_err();
    assert!(d.msg.contains("leaves the app home"), "{d}");
    write(
        r,
        "mods/unknown/main.js",
        "import x from 'left-pad';\nexport default class {}\n",
    );
    let d = rt.load_mod("unknown").unwrap_err();
    assert!(d.msg.contains("unknown module"), "{d}");
}

/// `files` and `changes` (both first-party) share a cache on `globalThis`: one realm per bundle, and mmux's
/// seeded mods are one bundle (js/realms.rs). Other bundles do not see it (tests/realms.rs).
#[test]
fn global_this_is_shared_within_a_bundle() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(
        r,
        "mods/files/main.js",
        r#"import { View } from "gpui-kit";
const cache = (globalThis[Symbol.for("herdr.repoStatus.v2")] ??= new Map());
export default class Files extends View {
  init(props, cx) { cache.set("repo", "dirty"); }
  render() { return String(cache.size); }
}
"#,
    );
    write(
        r,
        "mods/changes/main.js",
        r#"import { View } from "gpui-kit";
const cache = (globalThis[Symbol.for("herdr.repoStatus.v2")] ??= new Map());
export default class Changes extends View {
  render() { return cache.get("repo") ?? "none"; }
}
"#,
    );
    let mut rt = runtime(&home);
    let f = rt.open("files", serde_json::Value::Null).unwrap();
    let c = rt.open("changes", serde_json::Value::Null).unwrap();
    assert_eq!(render_str(&mut rt, f), "1");
    assert_eq!(render_str(&mut rt, c), "dirty");
    no_errors(&rt);
}

#[test]
fn first_party_realm_lists_every_seeded_mod() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("defaults/mods");
    let mut seeded: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    seeded.sort();
    assert_eq!(seeded, mmux_herdr::js::realms::FIRST_PARTY_MODS);
}

#[test]
fn globals_match_herdr() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(
        r,
        "mods/glob/main.js",
        r#"import { View } from "gpui-kit";
import { window } from "herdr";
const globalWindow = globalThis.window;
export default class G extends View {
  render() {
    return JSON.stringify({
      setTimeout: typeof setTimeout, setInterval: typeof setInterval, raf: typeof requestAnimationFrame,
      home: process.env.HOME, imported: window(), globalLs: globalWindow.localStorage === localStorage,
      fetch: typeof fetch,
    });
  }
}
"#,
    );
    let mut rt = runtime(&home);
    let c = rt.open("glob", serde_json::Value::Null).unwrap();
    let v: serde_json::Value = serde_json::from_str(&render_str(&mut rt, c)).unwrap();
    assert_eq!(v["setTimeout"], "undefined");
    assert_eq!(v["setInterval"], "undefined");
    assert_eq!(v["raf"], "undefined");
    assert_eq!(v["home"], std::env::var("HOME").unwrap_or_default());
    assert_eq!(v["imported"], "herdr-window");
    assert_eq!(v["globalLs"], true);
    assert_eq!(v["fetch"], "function");
    no_errors(&rt);
}

const TIMERS: &str = r#"import { View } from "gpui-kit";
export default class T extends View {
  init(props, cx) {
    let n = 0;
    cx.timer.after(30, () => console.log("after30"));
    cx.timer.after(10, () => console.log("after10"));
    const every = cx.timer.every(20, (cx) => {
      n += 1;
      console.log(`every${n}`);
      if (n === 3) every.cancel();
    });
    this.every = every;
    const doomed = cx.timer.after(15, () => console.log("doomed"));
    doomed.cancel();
    this.doomed = doomed;
    cx.spawn(async (cx) => {
      console.log("spawn start");
      await cx.sleep(25);
      console.log("slept25");
      cx.notify();
    });
  }
  render() { return `${this.every.is_done()} ${this.doomed.is_done()}`; }
}
"#;

#[test]
fn timers_fire_in_order_and_cancel() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/t/main.js", TIMERS);
    let mut rt = runtime(&home);
    let c = rt.open("t", serde_json::Value::Null).unwrap();
    assert_eq!(logs(&mut rt), vec!["spawn start"]);
    assert_eq!(rt.next_wake_ms(), Some(10));
    rt.take_dirty();
    for now in [5, 10, 20, 25, 30, 40, 60, 100, 200] {
        rt.tick(now);
    }
    assert_eq!(
        logs(&mut rt),
        vec!["after10", "every1", "slept25", "after30", "every2", "every3"]
    );
    assert_eq!(
        rt.take_dirty(),
        vec![c],
        "cx.notify from the spawned task marks the copy dirty"
    );
    assert_eq!(render_str(&mut rt, c), "true true");
    assert_eq!(rt.timer_count(), 0);
    assert_eq!(rt.next_wake_ms(), None);
    no_errors(&rt);
}

#[test]
fn every_measures_from_end_of_previous_call() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/e/main.js",
        r#"import { View } from "gpui-kit";
export default class E extends View {
  init(props, cx) { cx.timer.every(100, () => console.log("tick")); }
  render() { return ""; }
}
"#,
    );
    let mut rt = runtime(&home);
    rt.open("e", serde_json::Value::Null).unwrap();
    rt.tick(250); // late host: fires once (no stacking), next due 350
    assert_eq!(logs(&mut rt).len(), 1);
    assert_eq!(rt.next_wake_ms(), Some(350));
    rt.tick(349);
    assert!(logs(&mut rt).is_empty());
    rt.tick(350);
    assert_eq!(logs(&mut rt).len(), 1);
}

#[test]
fn stale_context_throws() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/s/main.js",
        r#"import { View } from "gpui-kit";
export default class S extends View {
  render(cx) {
    this.kept = cx;
    try { cx.notify(); } catch (e) { console.log("render-notify: " + e.message); }
    return "ok";
  }
  later(cx) {
    try { this.kept.notify(); console.log("kept cx worked"); } catch (e) { console.log("kept: " + e.message); }
    cx.notify();
    console.log("fresh cx ok");
  }
}
"#,
    );
    let mut rt = runtime(&home);
    let c = rt.open("s", serde_json::Value::Null).unwrap();
    rt.take_dirty();
    assert_eq!(render_str(&mut rt, c), "ok");
    let l = logs(&mut rt);
    assert!(
        l[0].starts_with("render-notify: cx.notify() during render"),
        "{l:?}"
    );

    // An event handler call later: the cx kept from render is stale, the fresh one works.
    let handler = rt
        .context()
        .eval(boa_engine::Source::from_bytes(
            "(function (cx) { return this.later(cx); })",
        ))
        .unwrap();
    let view = JsValue::from(rt.view_object(c).unwrap());
    rt.call(c, &handler, &view, &[]).unwrap();
    let l = logs(&mut rt);
    assert!(l[0].starts_with("kept: stale Context"), "{l:?}");
    assert_eq!(l[1], "fresh cx ok");
    assert_eq!(rt.take_dirty(), vec![c]);
}

#[test]
fn async_context_dies_with_its_view() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/c/main.js",
        r#"import { View } from "gpui-kit";
export default class C extends View {
  init(props, cx) {
    cx.spawn(async (cx) => {
      for (;;) { await cx.sleep(10); console.log("loop"); }
    });
    cx.timer.every(10, () => console.log("every"), { owner: null });
  }
  async close(cx) { await cx.sleep(5); console.log("closed"); }
  render() { return ""; }
}
"#,
    );
    let mut rt = runtime(&home);
    let c = rt.open("c", serde_json::Value::Null).unwrap();
    rt.tick(10);
    assert_eq!(logs(&mut rt), vec!["loop", "every"]);
    rt.close(c).unwrap();
    assert_eq!(logs(&mut rt), vec!["closed"]);
    let now = rt.now_ms();
    rt.tick(now + 100);
    // The owned loop died with the view; the owner:null timer outlives it.
    assert_eq!(logs(&mut rt), vec!["every"]);
    no_errors(&rt);
}

#[test]
fn close_budget_is_250ms() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/slow/main.js",
        r#"import { View } from "gpui-kit";
export default class Slow extends View {
  close(cx) { return new Promise(() => {}); }
  render() { return ""; }
}
"#,
    );
    let mut rt = runtime(&home);
    let c = rt.open("slow", serde_json::Value::Null).unwrap();
    let t = Instant::now();
    let d = rt.close(c).unwrap_err();
    let el = t.elapsed();
    assert!(
        el >= Duration::from_millis(250) && el < Duration::from_millis(1000),
        "{el:?}"
    );
    assert!(d.msg.contains("250 ms"), "{d}");
    assert!(rt.copies().is_empty());
}

const RELOAD_V1: &str = r#"import { View } from "gpui-kit";
export default class R extends View {
  init(props, cx) {
    cx.timer.every(10, () => console.log("v1 timer"));
    cx.spawn(async (cx) => { for (;;) { await cx.sleep(10); console.log("v1 loop"); } });
  }
  render() { return "v1"; }
}
"#;

const RELOAD_V2: &str = r#"import { View } from "gpui-kit";
export default class R extends View {
  init(props, cx) { cx.timer.every(10, () => console.log("v2 timer")); }
  render() { return "v2 " + JSON.stringify(arguments.length); }
}
"#;

#[test]
fn reload_kills_old_timers_and_reinits_copies() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/r/main.js", RELOAD_V1);
    let mut rt = runtime(&home);
    rt.set_watch_interval(50);
    let c = rt.open("r", serde_json::json!({"k": 1})).unwrap();
    assert_eq!(render_str(&mut rt, c), "v1");
    rt.tick(10);
    let l = logs(&mut rt);
    assert!(
        l.contains(&"v1 timer".to_string()) && l.contains(&"v1 loop".to_string()),
        "{l:?}"
    );

    // Save a new version (different length so the fingerprint changes even within one mtime tick).
    std::thread::sleep(Duration::from_millis(20));
    write(home.path(), "mods/r/main.js", RELOAD_V2);
    let build = rt.build();
    rt.tick(60); // watcher poll → reload
    assert_eq!(rt.build(), build + 1);
    assert!(rt.take_dirty().contains(&c));
    assert_eq!(render_str(&mut rt, c), "v2 1");
    logs(&mut rt);
    for now in [70, 80, 90, 100] {
        rt.tick(now);
    }
    let l = logs(&mut rt);
    assert!(
        l.iter().all(|m| m == "v2 timer"),
        "old timers/tasks still running: {l:?}"
    );
    assert_eq!(l.len(), 4, "{l:?}");
    no_errors(&rt);
}

#[test]
fn local_storage_persists_across_restarts() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/ls/main.js",
        r#"import { View } from "gpui-kit";
export default class L extends View {
  init(props, cx) {
    this.before = localStorage.getItem("count");
    localStorage.setItem("count", String(Number(this.before ?? 0) + 1));
    sessionStorage.setItem("s", "1");
    this.sessionBefore = sessionStorage.getItem("s");
    cx.spawn(async (cx) => { await cx.sleep(1); localStorage.setItem("async", "yes"); });
  }
  render() {
    return JSON.stringify({ before: this.before, now: localStorage.getItem("count"), len: localStorage.length,
      async: localStorage.getItem("async"), key0: localStorage.key(0) });
  }
}
"#,
    );
    {
        let mut rt = runtime(&home);
        let a = rt.open("ls", serde_json::json!({"p": 1})).unwrap();
        rt.tick(5);
        let v: serde_json::Value = serde_json::from_str(&render_str(&mut rt, a)).unwrap();
        assert_eq!(v["before"], serde_json::Value::Null);
        assert_eq!(v["now"], "1");
        assert_eq!(
            v["async"], "yes",
            "await continuation kept its copy's storage scope"
        );
        // Same mod + props share live values.
        let b = rt.open("ls", serde_json::json!({"p": 1})).unwrap();
        let v: serde_json::Value = serde_json::from_str(&render_str(&mut rt, b)).unwrap();
        assert_eq!(v["before"], "1");
        assert_eq!(v["len"], 2);
        assert_eq!(v["key0"], "async");
        no_errors(&rt);
    }
    // New runtime (engine restart), same home.
    let mut rt = runtime(&home);
    let a = rt.open("ls", serde_json::json!({"p": 1})).unwrap();
    let v: serde_json::Value = serde_json::from_str(&render_str(&mut rt, a)).unwrap();
    assert_eq!(v["before"], "2");
    assert_eq!(v["now"], "3");
    // Other props: a separate store.
    let o = rt.open("ls", serde_json::json!({"p": 2})).unwrap();
    let v: serde_json::Value = serde_json::from_str(&render_str(&mut rt, o)).unwrap();
    assert_eq!(v["before"], serde_json::Value::Null);
    let files = std::fs::read_dir(home.path().join(".state/storage"))
        .unwrap()
        .count();
    assert_eq!(files, 2);
}

/// One-shot HTTP/1.1 server on 127.0.0.1 (std listener; tokio here is sync-only).
fn serve(
    responses: Vec<(&'static str, &'static str)>,
) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let mut reqs = Vec::new();
        for (status, body) in responses {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= i + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            reqs.push(String::from_utf8_lossy(&buf).into_owned());
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).unwrap();
        }
        reqs
    });
    (port, h)
}

fn run_until(rt: &mut Runtime, mut done: impl FnMut(&mut Runtime) -> bool) {
    let start = Instant::now();
    let mut now = rt.now_ms();
    while !done(rt) {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(5));
        now += 5;
        rt.tick(now);
    }
}

#[test]
fn fetch_against_local_tcp_fixture() {
    let (port, server) = serve(vec![
        ("200 OK", r#"{"tag":"v1.2.3"}"#),
        ("404 Not Found", r#"{"err":"nope"}"#),
    ]);
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/f/main.js",
        &format!(
            r#"import {{ View }} from "gpui-kit";
import {{ copyId }} from "herdr";
export default class F extends View {{
  init(props, cx) {{
    cx.spawn(async (cx) => {{
      const r = await fetch("http://127.0.0.1:{port}/latest", {{ headers: {{ "X-Test": "1" }} }});
      const j = await r.json();
      console.log(`a ${{r.status}} ${{r.ok}} ${{j.tag}} copy=${{copyId()}}`);
      const r2 = await fetch("http://127.0.0.1:{port}/missing", {{ method: "POST", body: "hello" }});
      console.log(`b ${{r2.status}} ${{r2.ok}} ${{await r2.text()}}`);
      try {{ await fetch("http://127.0.0.1:1/refused"); }} catch (e) {{ console.log("c " + e.name); }}
      try {{ await fetch("file:///etc/passwd"); }} catch (e) {{ console.log("d " + e.name); }}
      try {{ await fetch("http://127.0.0.1:{port}/", {{ headers: {{ Host: "evil" }} }}); }} catch (e) {{ console.log("e " + e.name); }}
      cx.notify();
    }});
  }}
  render() {{ return ""; }}
}}
"#
        ),
    );
    let mut rt = runtime(&home);
    let c = rt.open("f", serde_json::Value::Null).unwrap();
    let mut got = Vec::new();
    run_until(&mut rt, |rt| {
        got.extend(logs(rt));
        got.len() >= 5
    });
    assert_eq!(got[0], format!("a 200 true v1.2.3 copy={c}"));
    assert_eq!(got[1], r#"b 404 false {"err":"nope"}"#);
    assert_eq!(got[2], "c TypeError");
    assert_eq!(got[3], "d TypeError");
    assert_eq!(got[4], "e TypeError");
    let reqs = server.join().unwrap();
    assert!(reqs[0].starts_with("GET /latest HTTP/1.1"), "{}", reqs[0]);
    assert!(reqs[0].to_ascii_lowercase().contains("x-test: 1"));
    assert!(reqs[1].starts_with("POST /missing HTTP/1.1"));
    assert!(reqs[1].ends_with("hello"), "{}", reqs[1]);
    no_errors(&rt);
}

#[test]
fn js_exception_reports_the_right_line() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(
        r,
        "mods/boom/main.js",
        "import { View } from \"gpui-kit\";\n\
         export default class Boom extends View {\n\
         \x20 init(props, cx) {\n\
         \x20   cx.timer.after(5, () => {\n\
         \x20     null.nope;\n\
         \x20   });\n\
         \x20 }\n\
         \x20 render(cx) {\n\
         \x20   const x = 1;\n\
         \x20   throw new Error(\"render failed\");\n\
         \x20 }\n\
         }\n",
    );
    write(
        r,
        "mods/syntax/main.js",
        "export default class X {}\nconst a = 1;\nconst b = ;\n",
    );
    // Boa 0.22 gives an undeclared-global ReferenceError the enclosing function's position, so the nested-file
    // case uses a property access on undefined (positioned exactly).
    write(
        r,
        "mods/thrower/helper.js",
        "export function f() {\n  const o = {};\n  return o.missing.deep;\n}\n",
    );
    write(
        r,
        "mods/thrower/main.js",
        "import { f } from './helper.js';\nf();\nexport default class {}\n",
    );
    let mut rt = runtime(&home);
    let c = rt.open("boom", serde_json::Value::Null).unwrap();
    let d = rt.render(c).unwrap_err();
    assert_eq!(
        (d.file.as_str(), d.line),
        ("mods/boom/main.js", Some(10)),
        "{d}"
    );
    assert!(d.msg.contains("render failed"), "{d}");

    rt.take_diags();
    rt.tick(5);
    let d = rt.take_diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        (d[0].file.as_str(), d[0].line),
        ("mods/boom/main.js", Some(5)),
        "{}",
        d[0]
    );
    assert!(d[0].msg.starts_with("TypeError"), "{}", d[0]);

    let d = rt.load_mod("syntax").unwrap_err();
    assert_eq!(
        (d.file.as_str(), d.line),
        ("mods/syntax/main.js", Some(3)),
        "{d}"
    );

    let d = rt.load_mod("thrower").unwrap_err();
    assert_eq!(
        (d.file.as_str(), d.line),
        ("mods/thrower/helper.js", Some(3)),
        "{d}"
    );
    assert!(d.msg.starts_with("TypeError"), "{d}");
}

#[test]
fn fs_promises_is_home_scoped() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(r, "pond-figures/a.gif", "GIF");
    write(r, "pond-figures/b/x.txt", "x");
    write(
        r,
        "mods/fsm/main.js",
        r#"import { View } from "gpui-kit";
import * as fs from "fs/promises";
import { readFile, exists } from "fs/promises";
export default class Fs extends View {
  init(props, cx) {
    const home = props.home;
    cx.spawn(async (cx) => {
      const names = await fs.readdir(`${home}/pond-figures`);
      const typed = await fs.readdir("pond-figures", { withFileTypes: true });
      const text = await readFile("pond-figures/b/x.txt", "utf8");
      const bytes = await readFile(`${home}/pond-figures/a.gif`);
      const st = await fs.stat("pond-figures/a.gif");
      const out = [names.join(","), typed.map((d) => d.name + (d.isDirectory() ? "/" : "")).join(","), text,
        bytes.length + ":" + bytes[0], st.size + ":" + st.isFile(), await exists("pond-figures/nope"),
        await exists("mods/fsm/main.js")];
      try { await fs.readFile("/etc/hosts", "utf8"); out.push("escaped!"); } catch (e) { out.push("denied"); }
      try { await fs.readdir("../"); out.push("escaped!"); } catch (e) { out.push("denied"); }
      console.log(out.join("|"));
    });
  }
  render() { return ""; }
}
"#,
    );
    let mut rt = runtime(&home);
    rt.open("fsm", serde_json::json!({"home": r.display().to_string()}))
        .unwrap();
    rt.tick(1);
    assert_eq!(
        logs(&mut rt),
        vec!["a.gif,b|a.gif,b/|x|3:71|3:true|false|true|denied|denied"]
    );
    no_errors(&rt);
}

#[test]
fn job_queue_settles_await_chains() {
    let home = TempDir::new().unwrap();
    write(
        home.path(),
        "mods/j/main.js",
        r#"import { View } from "gpui-kit";
export default class J extends View {
  init(props, cx) {
    this.v = "pending";
    cx.spawn(async (cx) => {
      const a = await Promise.resolve(20);
      const b = await new Promise((r) => r(22));
      this.v = String(a + b);
      cx.notify();
    });
  }
  render() { return this.v; }
}
"#,
    );
    let mut rt = runtime(&home);
    let c = rt.open("j", serde_json::Value::Null).unwrap();
    // The host call that ran init pumps the job queue before returning.
    assert_eq!(render_str(&mut rt, c), "42");
    assert_eq!(rt.pending_jobs(), 0);
    no_errors(&rt);
}

/// Regression (found by `mmux herdr check`): a throw without a location in it (`view has no render()`, a parse
/// error Boa reports with no position) was filed as `herdr: error: …`, naming no mod. It is filed under the mod.
#[test]
fn locationless_errors_name_their_mod() {
    let home = TempDir::new().unwrap();
    let r = home.path();
    write(r, "mods/norender/main.js", "export default class {}\n");
    write(
        r,
        "mods/cut/main.js",
        "import { View } from \"gpui-kit\";\nfunction f() {\n  return 1;\n",
    );
    let mut rt = runtime(&home);
    let c = rt.open("norender", serde_json::Value::Null).unwrap();
    let d = rt.render(c).unwrap_err();
    assert_eq!(
        d.to_string(),
        "mods/norender: error: TypeError: view has no render()"
    );
    let d = rt.load_mod("cut").unwrap_err();
    assert_eq!(d.file, "mods/cut", "{d}");
    assert!(d.msg.contains("SyntaxError"), "{d}");
    assert!(
        rt.diags().iter().all(|d| d.file != "herdr"),
        "{:?}",
        rt.diags()
    );
}
