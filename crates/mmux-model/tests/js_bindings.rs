//! f64 (CONTRACTS §19.5): JS key bindings through the model — config (`js '…'`, `js-file`,
//! `[[keys.command]] type = "js"`, `[js] budget_ms`, the `esc` → `js-cancel` binding while
//! `js.running`) → key → `Effect::Js` → a real `mmux_js::Engine` whose host runs commands back
//! through `reduce` (the I/O layer's job, here a small hand-written one) → state assertions.
//!
//! ```text
//!  test thread ("the UI")             engine thread ("mmux-js")
//!   key_event ─▶ Effect::Js ─────────▶ engine.run
//!   reduce(...) stays responsive  ◀── host.start(CommandsRun) ─▶ reduce(Intent::Command) per command
//!   esc ─▶ Effect::Js(Cancel) ───────▶ engine.cancel                 running(b) ─▶ Intent::JsRunning
//! ```
//! Every wait is a condition wait with a ceiling; the spinning snippets have budgets, and the
//! test fails (not hangs) when a budget is not enforced.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mmux_js::{code, Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, RunId, Script};
use mmux_model::command::JsCmd;
use mmux_model::keys::*;
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_proto::ids::{HostId, PaneId};
use serde_json::{json, Value};

const MBP: HostId = HostId::from_u128(0x01);
const ATLAS: HostId = HostId::from_u128(0x0A);
const WAIT: Duration = Duration::from_secs(15);

struct Ui {
    s: Mutex<AppState>,
    next_pane: Mutex<u128>,
    engine: OnceLock<Engine>,
    gen: Mutex<u64>,
    prompts: Mutex<HashMap<u64, Reply>>,
    next_prompt: Mutex<u64>,
    done: Mutex<Vec<(RunId, Outcome)>>,
    cv: Condvar,
    cfg_dir: tempfile::TempDir,
}

/// The JS host over the model (what mmux-ffi's `js.rs` does over the app core).
struct UiHost(Arc<Ui>);

impl Ui {
    fn new(config: &str) -> Arc<Ui> {
        let cfg_dir = tempfile::Builder::new().prefix("mjb").tempdir().unwrap();
        let mut s = AppState::new();
        for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false)] {
            reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(3), local });
        }
        reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
        let fx = reduce(&mut s, Intent::ConfigLoaded { file: "config.toml".into(), text: config.into() });
        assert!(s.config_diagnostics.iter().all(|d| d.severity != mmux_model::config::Severity::Error), "{:?}", s.config_diagnostics);
        let ui = Arc::new(Ui {
            s: Mutex::new(s),
            next_pane: Mutex::new(100),
            engine: OnceLock::new(),
            gen: Mutex::new(0),
            prompts: Mutex::default(),
            next_prompt: Mutex::new(1),
            done: Mutex::default(),
            cv: Condvar::new(),
            cfg_dir,
        });
        ui.effects(fx);
        ui.cmd("tab new");
        ui
    }

    fn engine(self: &Arc<Self>) -> &Engine {
        let (gen, cfg) = {
            let s = self.s.lock().unwrap();
            (s.active.generation, EngineConfig { budget_ms: s.active.config.js.budget_ms, memory_mb: s.active.config.js.memory_mb, config_dir: Some(self.cfg_dir.path().to_path_buf()) })
        };
        let e = self.engine.get_or_init(|| {
            *self.gen.lock().unwrap() = gen;
            Engine::new(cfg.clone(), Arc::new(UiHost(self.clone())))
        });
        let mut g = self.gen.lock().unwrap();
        if *g != gen {
            *g = gen;
            e.reconfigure(cfg); // config reload: a fresh context for the next run
        }
        e
    }

    /// The I/O layer: answer spawns like a daemon, hand JS effects to the engine.
    fn effects(self: &Arc<Self>, fx: Vec<Effect>) {
        for e in fx {
            match e {
                Effect::SpawnPane { request, host_id, .. } => {
                    let p = {
                        let mut n = self.next_pane.lock().unwrap();
                        *n += 1;
                        PaneRef::new(host_id, PaneId::from_u128(*n))
                    };
                    let more = reduce(&mut self.s.lock().unwrap(), Intent::PaneSpawned { request, pane: p });
                    self.effects(more);
                }
                Effect::Js { cmd, context } => match cmd {
                    JsCmd::Run(src) => _ = self.engine().run(Script::Inline(src), context),
                    JsCmd::File(p) => _ = self.engine().run(Script::File(p), context),
                    JsCmd::Cancel => _ = self.engine().cancel(),
                    JsCmd::Answer { op, text } => {
                        if let Some(r) = self.prompts.lock().unwrap().remove(&op) {
                            r.send(Ok(if text.is_empty() { Value::Null } else { json!(text) }));
                        }
                    }
                },
                _ => {}
            }
        }
    }

    fn apply(self: &Arc<Self>, i: Intent) {
        let fx = reduce(&mut self.s.lock().unwrap(), i);
        self.effects(fx);
    }

    fn cmd(self: &Arc<Self>, c: &str) {
        self.apply(Intent::Command { text: c.into() });
    }

    /// The effects of pressing `spec` (not yet handed to the I/O layer).
    fn key_fx(&self, spec: &str) -> Vec<Effect> {
        let k = parse_key_spec(spec, Notation::Both).unwrap();
        let mut s = self.s.lock().unwrap();
        let mut fx = Vec::new();
        for item in &k.seq {
            let SeqItem::Chord(c) = item else { panic!("{spec}") };
            s.now_ms += 10;
            let now = s.now_ms;
            fx.extend(s.key_event(&KeyEvent::from_chord(*c), now).1);
        }
        fx
    }

    fn key(self: &Arc<Self>, spec: &str) {
        let fx = self.key_fx(spec);
        self.effects(fx);
    }

    fn panes(&self) -> usize {
        self.s.lock().unwrap().tab().map(|t| t.layout.leaves().len()).unwrap_or(0)
    }

    fn toasts(&self) -> Vec<String> {
        self.s.lock().unwrap().toasts.iter().map(|t| t.text.clone()).collect()
    }

    /// The next finished run (condition wait, ceiling [`WAIT`]).
    fn next_outcome(&self, after: usize) -> (Outcome, Duration) {
        let t = Instant::now();
        let mut d = self.done.lock().unwrap();
        while d.len() <= after {
            let (g, to) = self.cv.wait_timeout(d, WAIT.saturating_sub(t.elapsed())).unwrap();
            d = g;
            assert!(!to.timed_out() || d.len() > after, "no JS outcome within {WAIT:?}: a budget is not enforced");
        }
        (d[after].1.clone(), t.elapsed())
    }

    fn until(&self, what: &str, f: impl Fn(&AppState) -> bool) {
        let t = Instant::now();
        while !f(&self.s.lock().unwrap()) {
            assert!(t.elapsed() < WAIT, "{what}: not within {WAIT:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Host for UiHost {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        let s = self.0.s.lock().unwrap();
        match call {
            HostCall::CommandsList { .. } => Ok(serde_json::to_value(s.commands.list(None)).unwrap()),
            HostCall::State => Ok(json!({"focus": s.focus.name(), "pane": s.plugin_context(), "panes": s.tab().map(|t| t.layout.leaves().len())})),
            HostCall::Notify { title, body } => {
                drop(s);
                self.0.s.lock().unwrap().push_toast(format!("{title}{body}"), "info", None);
                Ok(Value::Null)
            }
            c => Err(HostError::new(code::INVALID, c.name())),
        }
    }

    fn start(&self, call: HostCall, reply: Reply) {
        match call {
            HostCall::CommandsRun { commands } => {
                let mut results = Vec::new();
                for c in commands {
                    let hw = self.0.s.lock().unwrap().toasts.iter().map(|t| t.id).max().unwrap_or(0);
                    self.0.cmd(&c);
                    let err = self.0.s.lock().unwrap().toasts.iter().find(|t| t.id > hw && t.level == "error").map(|t| t.text.clone());
                    results.push(json!({"command": c, "ok": err.is_none(), "error": err}));
                }
                reply.send(Ok(json!({"ok": results.iter().all(|r| r["ok"] == json!(true)), "results": results})));
            }
            HostCall::Prompt { title, placeholder } => {
                let op = {
                    let mut n = self.0.next_prompt.lock().unwrap();
                    *n += 1;
                    *n
                };
                self.0.prompts.lock().unwrap().insert(op, reply);
                self.0.s.lock().unwrap().open_prompt(&title, &format!("js-answer {op}"), &placeholder);
            }
            c => reply.send(Err(HostError::new(code::INVALID, c.name()))),
        }
    }

    fn finished(&self, run: RunId, outcome: &Outcome) {
        if let Some(m) = outcome.failure() {
            self.0.s.lock().unwrap().push_toast(format!("JS: {m}"), "error", None);
        }
        self.0.done.lock().unwrap().push((run, outcome.clone()));
        self.0.cv.notify_all();
    }

    fn running(&self, running: bool) {
        self.0.apply(Intent::JsRunning { running });
    }
}

const CONFIG: &str = r#"
[js]
budget_ms = 300

[mode.main.binding]
ctrl-j = '''js 'await mmux.commands.run(["split right", "split down"]); mmux.notify("js-done ", JSON.stringify(mmux.context.host))' '''
ctrl-l = "js 'while (true) {}'"
ctrl-f = "js-file js/macro.js"
ctrl-e = "js-file ../outside.js"
ctrl-p = '''js 'const b = await mmux.prompt("Branch?"); mmux.notify("branch ", String(b))' '''
ctrl-g = "js 'globalThis.n = (globalThis.n || 0) + 1; return n'"

[[keys.command]]
key = "ctrl-k"
type = "js"
command = 'const r = await mmux.commands.run("tab new"); mmux.notify("tab ", String(r.ok))'
"#;

#[test]
fn config_parses_js_bindings_budget_and_the_esc_binding() {
    let ui = Ui::new(CONFIG);
    let s = ui.s.lock().unwrap();
    assert_eq!(s.active.config.js.budget_ms, 300);
    let (c, d) = mmux_model::config::parse_config("c.toml", "[js]\nbudget_ms = 5\n");
    assert_eq!(c.unwrap().js.budget_ms, 2000, "out of range keeps the default");
    assert!(d.iter().any(|d| d.message.contains("js.budget_ms")), "{d:?}");
    assert_eq!(mmux_model::config::default_config().js.budget_ms, 2000);
    let km = &s.active.keymap;
    assert!(km.bindings.iter().any(|b| b.commands == vec![mmux_model::command::Command::Js(JsCmd::Cancel)] && b.when.is_some()), "esc → js-cancel while js.running");
    assert_eq!(mmux_model::command::parse("js-file js/a.js").unwrap().to_string(), "js-file js/a.js");
    assert_eq!(mmux_model::command::parse("js 'return 1'").unwrap(), mmux_model::command::Command::Js(JsCmd::Run("return 1".into())));
    assert!(mmux_model::command::parse("js return 1").is_err(), "an unquoted snippet is a usage error");
}

#[test]
fn a_key_runs_a_snippet_that_runs_commands() {
    let ui = Ui::new(CONFIG);
    assert_eq!(ui.panes(), 1);
    ui.key("ctrl-j");
    let (o, _) = ui.next_outcome(0);
    assert_eq!(o, Outcome::Ok(Value::Null));
    assert_eq!(ui.panes(), 3, "split right + split down ran");
    assert!(ui.toasts().contains(&"js-done \"mbp\"".to_string()), "{:?}", ui.toasts());
    // [[keys.command]] type = "js": the command text is the snippet
    let tabs = ui.s.lock().unwrap().workspace().unwrap().tabs.len();
    ui.key("ctrl-k");
    assert_eq!(ui.next_outcome(1).0, Outcome::Ok(Value::Null));
    assert_eq!(ui.s.lock().unwrap().workspace().unwrap().tabs.len(), tabs + 1);
    assert!(ui.toasts().contains(&"tab true".to_string()));
    // js-file under the config dir; a path that leaves it is refused (toast)
    std::fs::create_dir_all(ui.cfg_dir.path().join("js")).unwrap();
    std::fs::write(ui.cfg_dir.path().join("js/macro.js"), "await mmux.commands.run('split right'); return mmux.state().panes").unwrap();
    let n = ui.panes();
    ui.key("ctrl-f");
    assert_eq!(ui.next_outcome(2).0, Outcome::Ok(json!(n + 1)));
    ui.key("ctrl-e");
    let Outcome::Error(m) = ui.next_outcome(3).0 else { panic!() };
    assert!(m.contains("leaves the config dir"), "{m}");
    assert!(ui.toasts().iter().any(|t| t.starts_with("JS: js-file: `../outside.js` leaves the config dir")), "{:?}", ui.toasts());
}

/// The budget interrupt through a key: killed within budget + 200 ms; meanwhile the UI thread
/// keeps reducing (keys / commands answer at once); `js.running` goes true then false.
#[test]
fn a_spinning_snippet_is_killed_and_the_ui_stays_responsive() {
    let ui = Ui::new(CONFIG);
    // the budget is CPU time of the JS thread: on a busy machine it takes longer than 300 ms of wall time, so
    // "killed in time" is measured in CPU time too (Stopwatch: min(wall, process CPU))
    let t = mmux_testkit::Stopwatch::start();
    ui.key("ctrl-l");
    ui.until("js.running", |s| s.js_running);
    let mut worst = Duration::ZERO;
    for i in 0..20 {
        let r = Instant::now();
        ui.cmd(if i % 2 == 0 { "split right" } else { "focus left" });
        worst = worst.max(r.elapsed());
        if !ui.done.lock().unwrap().is_empty() {
            break;
        }
    }
    let (o, _) = ui.next_outcome(0);
    let took = t.elapsed();
    assert_eq!(o, Outcome::Killed { budget_ms: 300 });
    assert!(took < Duration::from_millis(500), "killed after {took:?} (budget 300 ms + 200 ms)");
    assert!(worst < mmux_testkit::scaled(Duration::from_millis(100)), "a UI command took {worst:?} while JS spun");
    ui.until("js.running cleared", |s| !s.js_running);
    assert!(ui.toasts().iter().any(|t| t.contains("over the 300 ms CPU budget")), "{:?}", ui.toasts());
}

#[test]
fn esc_cancels_a_running_snippet_and_is_free_otherwise() {
    let ui = Ui::new(&CONFIG.replace("budget_ms = 300", "budget_ms = 60000"));
    // esc with nothing running: not js-cancel
    let fx = ui.key_fx("esc");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Js { .. })), "{fx:?}");
    ui.key("ctrl-l");
    ui.until("js.running", |s| s.js_running);
    std::thread::sleep(Duration::from_millis(50));
    let t = mmux_testkit::Stopwatch::start(); // CPU time: a busy machine may not schedule the JS thread at once
    ui.key("esc");
    let (o, _) = ui.next_outcome(0);
    assert_eq!(o, Outcome::Cancelled);
    assert!(t.elapsed() < Duration::from_millis(200), "cancel took {:?}", t.elapsed());
    ui.until("js.running cleared", |s| !s.js_running);
}

#[test]
fn prompt_asks_in_the_palette() {
    let ui = Ui::new(CONFIG);
    ui.key("ctrl-p");
    ui.until("palette prompt", |s| s.palette.prompt.as_ref().is_some_and(|p| p.command.starts_with("js-answer ")));
    ui.apply(Intent::PaletteQuery { query: "feat/x".into() });
    ui.cmd("palette accept");
    assert_eq!(ui.next_outcome(0).0, Outcome::Ok(Value::Null));
    assert!(ui.toasts().contains(&"branch feat/x".to_string()), "{:?}", ui.toasts());
    assert!(!ui.s.lock().unwrap().palette.open);
    // esc closes the palette: the prompt resolves null
    ui.key("ctrl-p");
    ui.until("palette prompt", |s| s.palette.prompt.is_some());
    ui.cmd("palette close");
    assert_eq!(ui.next_outcome(1).0, Outcome::Ok(Value::Null));
    assert!(ui.toasts().contains(&"branch null".to_string()), "{:?}", ui.toasts());
}

#[test]
fn reload_rebuilds_the_warm_context() {
    let ui = Ui::new(CONFIG);
    ui.key("ctrl-g");
    assert_eq!(ui.next_outcome(0).0, Outcome::Ok(json!(1)));
    ui.key("ctrl-g");
    assert_eq!(ui.next_outcome(1).0, Outcome::Ok(json!(2)), "globals survive runs (warm context)");
    ui.apply(Intent::ConfigLoaded { file: "config.toml".into(), text: CONFIG.replace("budget_ms = 300", "budget_ms = 400") });
    ui.key("ctrl-g");
    assert_eq!(ui.next_outcome(2).0, Outcome::Ok(json!(1)), "rebuilt after the reload");
    assert_eq!(ui.engine().builds(), 2);
}
