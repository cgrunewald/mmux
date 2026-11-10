//! f64 engine proofs (CONTRACTS §19.5) against a hand-written fake host: Promise/await over async
//! host calls, §18 fan-out with an unreachable machine, the CPU budget (top level + job pumps +
//! the loop backstop), cancel, js-file confinement, rebuild on reconfigure, the sandbox.
//!
//! Every run goes through `run_wait` with a ceiling ([`HANG`]), so a broken budget makes the test
//! fail (with "hung") instead of hanging the suite.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mmux_js::{code, Engine, NEVER_SETTLES, EngineConfig, Host, HostCall, HostError, Outcome, Reply, Script};
use serde_json::{json, Value};

/// Test-level ceiling for one run: a run that has not ended by then is a failure, never a hang.
const HANG: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<HostCall>>,
    prompts: Mutex<Vec<Reply>>,
    notes: Mutex<Vec<(String, String)>>,
    console: Mutex<Vec<String>>,
}

impl Host for Fake {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        self.calls.lock().unwrap().push(call.clone());
        match call {
            HostCall::CommandsList { .. } => Ok(json!([{"name": "split", "source": "builtin"}, {"name": "me.hi", "source": "user"}])),
            HostCall::Nodes { selector } if selector == json!("*") => Ok(json!(["a", "b", "gone"])),
            HostCall::Nodes { selector } => Ok(selector.get("nodes").cloned().unwrap_or(selector)),
            HostCall::Notify { title, body } => {
                self.notes.lock().unwrap().push((title, body));
                Ok(Value::Null)
            }
            HostCall::State => Err(HostError::ui_only("mmux.state()")),
            c => Err(HostError::new(code::INVALID, format!("not sync: {}", c.name()))),
        }
    }

    fn start(&self, call: HostCall, reply: Reply) {
        self.calls.lock().unwrap().push(call.clone());
        match call {
            HostCall::CommandsRun { commands } => reply.send(Ok(json!({"ok": true, "results": commands.iter().map(|c| json!({"command": c, "ok": true})).collect::<Vec<_>>()}))),
            HostCall::Call { node, .. } if node.as_deref() == Some("gone") => reply.send(Err(HostError::new(code::UNREACHABLE, "gone: connection refused"))),
            HostCall::Call { node, method, params, .. } => {
                // answered later, from another thread (a real machine call)
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(30));
                    let v = match method.as_str() {
                        "agents.sessions.list" => json!([{"id": format!("as-{}", node.clone().unwrap_or("local".into())), "node": node, "filter": params}]),
                        "bus.publish" => json!({"id": "m1", "queued": false, "reply": {"echo": params["data"].clone()}}),
                        _ => json!({"method": method, "node": node}),
                    };
                    reply.send(Ok(v));
                });
            }
            HostCall::Prompt { .. } => self.prompts.lock().unwrap().push(reply),
            c => reply.send(Err(HostError::new(code::INVALID, format!("not async: {}", c.name())))),
        }
    }

    fn console(&self, _level: &str, text: &str) {
        self.console.lock().unwrap().push(text.to_string());
    }
}

fn engine(budget_ms: u64, dir: Option<&std::path::Path>) -> (Engine, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let e = Engine::new(EngineConfig { budget_ms, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: dir.map(|d| d.to_path_buf()) }, fake.clone());
    (e, fake)
}

fn run(e: &Engine, src: &str) -> Outcome {
    e.run_wait(Script::Inline(src.into()), json!({"pane": "p1"}), HANG).expect("run hung past the test ceiling")
}

#[test]
fn await_host_calls_and_commands() {
    let (e, fake) = engine(2000, None);
    let o = run(
        &e,
        r#"
        const s = await mmux.machine("b").agents.list({tags: {team: "x"}});
        const r = await mmux.commands.run(["split right", "focus left"]);
        const one = await mmux.commands.run("zoom");
        const reply = await mmux.machine("b").request({app: "gh-prs", role: "prs"}, "ping", {n: 1}, {timeout: "2s"});
        mmux.notify("done", "body");
        console.log("seen", {n: s.length});
        return {sessions: s, ok: r.ok, n: r.results.length, one: one.results[0].command, reply, list: mmux.commands.list().length, ctx: mmux.context};
        "#,
    );
    let Outcome::Ok(v) = o else { panic!("{o:?}") };
    assert_eq!(v["sessions"][0]["id"], "as-b");
    assert_eq!(v["sessions"][0]["filter"], json!({"tags": {"team": "x"}}));
    assert_eq!((v["ok"].clone(), v["n"].clone(), v["one"].clone()), (json!(true), json!(2), json!("zoom")));
    assert_eq!(v["reply"], json!({"echo": {"n": 1}}));
    assert_eq!(v["list"], 2);
    assert_eq!(v["ctx"], json!({"pane": "p1"}));
    assert_eq!(fake.notes.lock().unwrap().as_slice(), &[("done".to_string(), "body".to_string())]);
    assert_eq!(fake.console.lock().unwrap().as_slice(), &["seen {\"n\":1}".to_string()]);
    let calls = fake.calls.lock().unwrap();
    assert!(calls.contains(&HostCall::CommandsRun { commands: vec!["split right".into(), "focus left".into()] }), "{calls:?}");
    let publish = calls.iter().find_map(|c| match c {
        HostCall::Call { method, params, timeout_ms, .. } if method == "bus.publish" => Some((params.clone(), *timeout_ms)),
        _ => None,
    });
    let (p, t) = publish.expect("bus.publish call");
    assert_eq!((p["kind"].clone(), p["topic"].clone(), p["to"].clone(), p["timeout_ms"].clone(), t), (json!("request"), json!("ping"), json!("role:gh-prs/prs"), json!(2000), 7000));
}

#[test]
fn machines_fan_out_reports_the_unreachable_one() {
    let (e, _) = engine(2000, None);
    let Outcome::Ok(v) = run(&e, r#"const m = mmux.machines("*"); return {nodes: m.nodes, r: await m.agents.list()};"#) else { panic!() };
    assert_eq!(v["nodes"], json!(["a", "b", "gone"]));
    let r = v["r"].as_array().unwrap();
    assert_eq!(r.len(), 3, "{v}");
    assert_eq!((r[0]["node"].clone(), r[0]["ok"].clone()), (json!("a"), json!(true)));
    assert_eq!(r[1]["value"][0]["id"], "as-b");
    assert_eq!((r[2]["node"].clone(), r[2]["ok"].clone(), r[2]["error"]["code"].clone()), (json!("gone"), json!(false), json!("unreachable")));
}

#[test]
fn errors_carry_code_and_message() {
    let (e, _) = engine(2000, None);
    assert_eq!(run(&e, "try { mmux.state() } catch (x) { return [x.code, x.message] }"), Outcome::Ok(json!(["ui_only", "mmux.state() needs the mmux app (not available in `mmux js`)"])));
    assert_eq!(run(&e, r#"await mmux.machine("gone").call("x")"#), Outcome::Error("Error: gone: connection refused (unreachable)".into()));
    assert_eq!(run(&e, "throw new TypeError('nope')"), Outcome::Error("TypeError: nope".into()));
    let Outcome::Error(m) = run(&e, "this is not js") else { panic!() };
    assert!(m.contains("SyntaxError") || m.to_lowercase().contains("syntax"), "{m}");
    assert_eq!(run(&e, "await new Promise(() => {})"), Outcome::Error(NEVER_SETTLES.into()));
    assert_eq!(run(&e, "return 6 * 7"), Outcome::Ok(json!(42)));
}

/// The budget interrupt: a spinning top level is stopped within budget + 200 ms, the context is
/// rebuilt, and the next run works.
#[test]
fn infinite_loop_is_killed_within_budget() {
    let (e, _) = engine(300, None);
    assert_eq!(run(&e, "globalThis.warm = 1; return 1"), Outcome::Ok(json!(1)));
    assert_eq!(e.builds(), 1);
    let t = mmux_testkit::Stopwatch::start(); // work, not wall clock a loaded machine stretches
    let o = run(&e, "let i = 0; while (true) { i++ }");
    let took = t.elapsed();
    assert_eq!(o, Outcome::Killed { budget_ms: 300 });
    assert!(took < mmux_testkit::scaled(Duration::from_millis(500)), "killed after {took:?} (budget 300 ms + 200 ms)");
    assert!(!e.is_running());
    assert_eq!(run(&e, "return typeof globalThis.warm"), Outcome::Ok(json!("undefined")), "a killed context is rebuilt");
    assert_eq!(e.builds(), 2);
}

/// After an `await`, code runs as promise jobs: an endless chain of awaits is CPU-accounted per
/// pump and killed too.
#[test]
fn endless_await_chain_is_killed() {
    let (e, _) = engine(300, None);
    let t = mmux_testkit::Stopwatch::start();
    let o = run(&e, "await null; for (;;) { await 0 }");
    assert_eq!(o, Outcome::Killed { budget_ms: 300 });
    assert!(t.elapsed() < mmux_testkit::scaled(Duration::from_millis(800)), "{:?}", t.elapsed());
    assert_eq!(run(&e, "return 2"), Outcome::Ok(json!(2)));
}

/// A tight loop in an await continuation is outside the budgeted evaluator: the loop-iteration
/// backstop (an uncatchable Boa limit) ends it.
#[test]
fn loop_after_await_hits_the_backstop() {
    let (e, _) = engine(60_000, None);
    let t = Instant::now();
    let o = run(&e, "await null; try { while (true) {} } catch (x) { return 'caught' }");
    // a top-level loop that ends just under the backstop is fine
    assert_eq!(run(&e, "let i = 0; while (i < 1000000) i++; return i"), Outcome::Ok(json!(1000000)));
    // Boa swallows the limit error inside the await continuation; the run ends, never hangs
    assert_eq!(o, Outcome::Error(NEVER_SETTLES.into()));
    assert!(t.elapsed() < Duration::from_secs(10), "backstop after {:?}", t.elapsed());
    eprintln!("backstop after {:?}", t.elapsed());
    assert_eq!(run(&e, "return 3"), Outcome::Ok(json!(3)));
}

#[test]
fn cancel_stops_a_spinning_or_waiting_snippet() {
    let (e, fake) = engine(60_000, None);
    let e = Arc::new(e);
    // spinning
    let e2 = e.clone();
    let h = std::thread::spawn(move || e2.run_wait(Script::Inline("while (true) {}".into()), Value::Null, HANG));
    let t = Instant::now();
    while !e.is_running() {
        assert!(t.elapsed() < HANG);
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(50));
    let c = mmux_testkit::Stopwatch::start();
    assert!(e.cancel());
    assert_eq!(h.join().unwrap(), Some(Outcome::Cancelled));
    assert!(c.elapsed() < mmux_testkit::scaled(Duration::from_millis(200)), "cancel took {:?}", c.elapsed());
    // waiting on a palette prompt
    let e2 = e.clone();
    let h = std::thread::spawn(move || e2.run_wait(Script::Inline("return await mmux.prompt('Branch?')".into()), Value::Null, HANG));
    let t = Instant::now();
    while fake.prompts.lock().unwrap().is_empty() {
        assert!(t.elapsed() < HANG);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(e.cancel());
    assert_eq!(h.join().unwrap(), Some(Outcome::Cancelled));
    assert!(!e.cancel(), "idle: nothing to cancel");
    // an answered prompt
    let e2 = e.clone();
    let h = std::thread::spawn(move || e2.run_wait(Script::Inline("return 'got ' + await mmux.prompt('Branch?')".into()), Value::Null, HANG));
    let t = Instant::now();
    while fake.prompts.lock().unwrap().len() < 2 {
        assert!(t.elapsed() < HANG);
        std::thread::sleep(Duration::from_millis(5));
    }
    fake.prompts.lock().unwrap().pop().unwrap().send(Ok(json!("main")));
    assert_eq!(h.join().unwrap(), Some(Outcome::Ok(json!("got main"))));
}

#[test]
fn js_file_is_confined_to_the_config_dir() {
    let root = tempfile::Builder::new().prefix("mjs").tempdir().unwrap();
    let cfg = root.path().join("cfg");
    std::fs::create_dir_all(cfg.join("js")).unwrap();
    std::fs::write(cfg.join("js/ok.js"), "return mmux.context.pane + '!'").unwrap();
    std::fs::write(root.path().join("outside.js"), "return 'escaped'").unwrap();
    std::os::unix::fs::symlink(root.path().join("outside.js"), cfg.join("js/link.js")).unwrap();
    let (e, _) = engine(2000, Some(&cfg));
    let f = |p: &str| e.run_wait(Script::File(p.into()), json!({"pane": "p9"}), HANG).unwrap();
    assert_eq!(f("js/ok.js"), Outcome::Ok(json!("p9!")));
    assert_eq!(f("./js/ok.js"), Outcome::Ok(json!("p9!")));
    for (p, want) in [("../outside.js", "`..` is not allowed"), ("js/../../outside.js", "`..` is not allowed"), (root.path().join("outside.js").to_str().unwrap(), "is absolute"), ("js/link.js", "(symlink)"), ("js/missing.js", "js-file: `js/missing.js`"), ("js", "is not a file")] {
        let o = f(p);
        let Outcome::Error(m) = &o else { panic!("{p}: {o:?}") };
        assert!(m.contains(want), "{p}: {m}");
    }
    let (none, _) = engine(2000, None);
    assert_eq!(none.run_wait(Script::File("js/ok.js".into()), Value::Null, HANG), Some(Outcome::Error("js-file: no config dir".into())));
}

#[test]
fn warm_context_survives_runs_and_reconfigure_rebuilds_it() {
    let (e, _) = engine(2000, None);
    let bump = "globalThis.n = (globalThis.n || 0) + 1; return n";
    assert_eq!(run(&e, bump), Outcome::Ok(json!(1)));
    assert_eq!(run(&e, bump), Outcome::Ok(json!(2)));
    assert_eq!(e.builds(), 1);
    e.reconfigure(EngineConfig { budget_ms: 1500, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None });
    assert_eq!(run(&e, bump), Outcome::Ok(json!(1)), "reload rebuilds the context");
    assert_eq!(e.builds(), 2);
}

#[test]
fn sandbox_has_no_fs_process_network_or_timers() {
    let (e, _) = engine(2000, None);
    let o = run(
        &e,
        r#"
        const t = [typeof require, typeof process, typeof fetch, typeof XMLHttpRequest, typeof setTimeout, typeof Deno, typeof Bun, typeof WebSocket];
        let imp;
        try { await import("fs"); imp = "imported"; } catch (x) { imp = "refused"; }
        let frozen;
        try { mmux.commands = null; globalThis.mmux = null; } catch (x) {}
        frozen = mmux && mmux.commands ? "frozen" : "writable";
        return {t, imp, frozen};
        "#,
    );
    assert_eq!(o, Outcome::Ok(json!({"t": vec!["undefined"; 8], "imp": "refused", "frozen": "frozen"})));
}

#[test]
fn snippets_queue_behind_a_running_one_and_sleep_is_free() {
    let (e, _) = engine(200, None);
    let e = Arc::new(e);
    // 600 ms of sleeping in a 200 ms CPU budget: waiting is not CPU
    let e2 = e.clone();
    let a = std::thread::spawn(move || e2.run_wait(Script::Inline("await mmux.sleep(300); await mmux.sleep('300ms'); return 'a'".into()), Value::Null, HANG));
    let t = Instant::now();
    while !e.is_running() {
        assert!(t.elapsed() < HANG);
        std::thread::yield_now();
    }
    let b = e.run_wait(Script::Inline("return 'b'".into()), Value::Null, HANG);
    assert_eq!(a.join().unwrap(), Some(Outcome::Ok(json!("a"))));
    assert_eq!(b, Some(Outcome::Ok(json!("b"))));
}
