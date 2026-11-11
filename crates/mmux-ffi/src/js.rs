//! f64 (harness/apps/CONTRACTS.md §19.5): the UI process's JS engine — one warm Boa context
//! (`mmux_js::Engine`, its own thread) for `js` / `js-file` / `[[keys.command]] type = "js"` /
//! registered `Handler::Js` commands.
//!
//! ```text
//!  key ─▶ model: Effect::Js { Run | File, context } ─▶ engine.run (queued; never blocks the core)
//!  JS thread ─▶ UiHost:
//!     commands.run  ─▶ Intent::Commands one by one (app_commands::run_checked: error toast = failed)
//!     commands.list ─▶ AppState.commands (the registry)        state ─▶ read-only snapshot
//!     machine(n).*  ─▶ that config host's HostConn.call_raw (the user, as `mmux` CLI)
//!     notify        ─▶ toast                                   prompt ─▶ palette (`js-answer <op>`)
//!  running(b) ─▶ Intent::JsRunning (the default `esc` → `js-cancel` binding)
//!  finished   ─▶ error toast (+ debug log without snippet text, in mmux-js)
//!  config reload (generation changed) ─▶ engine.reconfigure: the context is rebuilt for the next run
//! ```

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use mmux_js::{code, Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, RunId, Script};
use mmux_model::command::{self, JsCmd};
use mmux_model::expr::{Context as _, Value as EVal};
use mmux_model::store::{AppState, Intent, StateCtx};
use mmux_proto::error::ErrorCode;
use serde_json::{json, Value};

use crate::core::Inner;

/// `Inner.js`: the engine, created on the first run.
#[derive(Default)]
pub struct JsSlot(Mutex<Option<Arc<JsRt>>>);

pub struct JsRt {
    engine: Engine,
    /// Config generation the engine was configured for.
    gen: AtomicU64,
    prompts: Arc<Mutex<HashMap<u64, Reply>>>,
}

fn config_of(i: &Inner, s: &AppState) -> EngineConfig {
    EngineConfig { budget_ms: s.active.config.js.budget_ms, memory_mb: s.active.config.js.memory_mb, config_dir: i.config_path.parent().map(|p| p.to_path_buf()) }
}

/// The engine (created on first use; reconfigured when the config generation changed).
fn rt(i: &Arc<Inner>) -> Arc<JsRt> {
    let (gen, cfg) = {
        let s = i.st.lock().unwrap();
        (s.app.active.generation, config_of(i, &s.app))
    };
    let mut slot = i.js.0.lock().unwrap();
    if let Some(r) = slot.as_ref() {
        if r.gen.swap(gen, Ordering::SeqCst) != gen {
            r.engine.reconfigure(cfg);
        }
        return r.clone();
    }
    let prompts: Arc<Mutex<HashMap<u64, Reply>>> = Arc::default();
    let host = Arc::new(UiHost { me: Arc::downgrade(i), prompts: prompts.clone(), next_prompt: AtomicU64::new(1) });
    let r = Arc::new(JsRt { engine: Engine::new(cfg, host), gen: AtomicU64::new(gen), prompts });
    *slot = Some(r.clone());
    r
}

/// The running engine, if one was ever started.
pub fn engine(i: &Arc<Inner>) -> Option<Arc<JsRt>> {
    i.js.0.lock().unwrap().clone()
}

impl JsRt {
    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

/// Contexts the core's engine built so far (None before the first run). Tests: reload → rebuild.
pub fn engine_builds(core: &crate::Core) -> Option<u64> {
    engine(&core.inner).map(|r| r.engine.builds())
}

/// `Effect::Js`.
pub fn handle(i: &Arc<Inner>, cmd: JsCmd, context: Value) {
    match cmd {
        JsCmd::Run(src) => start(i, Script::Inline(src), context),
        JsCmd::File(p) => start(i, Script::File(p), context),
        JsCmd::Cancel => {
            if !engine(i).is_some_and(|r| r.engine.cancel()) {
                i.toast_pub("no JS snippet is running".into(), "info");
            }
        }
        JsCmd::Answer { op, text } => {
            let reply = engine(i).and_then(|r| r.prompts.lock().unwrap().remove(&op));
            if let Some(reply) = reply {
                reply.send(Ok(if text.is_empty() { Value::Null } else { Value::String(text) }));
            }
        }
    }
}

/// `Effect::RunRegistered` with `Handler::Js { source }`: the source runs with the command's args.
pub fn run_registered(i: &Arc<Inner>, name: String, source: String, args: Vec<String>, context: Value) {
    let mut ctx = context;
    if let Value::Object(m) = &mut ctx {
        m.insert("args".into(), json!(args));
        m.insert("command".into(), json!(name));
    }
    start(i, Script::Inline(source), ctx);
}

/// A hook's `js` / `js_file` (docs/hooks.md): queued like any snippet; the outcome comes back on the
/// channel (the hook reports it, not the usual toast).
pub fn run_for_hook(i: &Arc<Inner>, script: Script, context: Value) -> (RunId, std::sync::mpsc::Receiver<Outcome>) {
    let kind = script.kind();
    let (run, rx) = rt(i).engine.run_notify(script, context);
    i.emit_event(json!({"type": "js_run", "run": run, "kind": kind, "hook": true}));
    (run, rx)
}

fn start(i: &Arc<Inner>, script: Script, context: Value) {
    let kind = script.kind();
    let run = rt(i).engine.run(script, context);
    i.emit_event(json!({"type": "js_run", "run": run, "kind": kind}));
}

struct UiHost {
    me: Weak<Inner>,
    prompts: Arc<Mutex<HashMap<u64, Reply>>>,
    next_prompt: AtomicU64,
}

fn gone() -> HostError {
    HostError::new(code::INTERNAL, "the app is shutting down")
}

fn eval_json(v: EVal) -> Value {
    match v {
        EVal::Null => Value::Null,
        EVal::Bool(b) => json!(b),
        EVal::Num(n) if n.fract() == 0.0 => json!(n as i64),
        EVal::Num(n) => json!(n),
        EVal::Str(s) => json!(s),
        EVal::List(l) => Value::Array(l.into_iter().map(eval_json).collect()),
    }
}

/// `mmux.state()`: what `when` expressions see, read-only.
pub fn snapshot(s: &AppState) -> Value {
    let cx = StateCtx { s, ext: None };
    let get = |root: &str, field: Option<&str>| eval_json(cx.resolve(root, None, &field.map(|f| vec![f.to_string()]).unwrap_or_default()));
    let pane = ["id", "host", "title", "cwd", "branch", "worktree", "program", "kind", "status"];
    json!({
        "focus": get("focus", None),
        "mode": get("mode", None),
        "workspace": {"index": get("workspace", None), "name": get("workspace", Some("name"))},
        "tab": {"name": get("tab", Some("name")), "count": get("tab", Some("count")), "panes": get("tab", Some("panes"))},
        "pane": if s.focused_pane().is_some() { Value::Object(pane.iter().map(|f| (f.to_string(), get("pane", Some(f)))).collect()) } else { Value::Null },
        "hosts": s.hosts.values().map(|h| json!({"name": h.name, "connected": h.state == mmux_model::store::ConnState::Connected, "local": h.local})).collect::<Vec<_>>(),
    })
}

fn host_names(i: &Inner) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = i.hosts.lock().unwrap().values().map(|h| (h.name.clone(), h.local)).collect();
    v.sort();
    v
}

fn conn_err(e: mmux_core::conn::ConnError) -> HostError {
    use mmux_core::conn::ConnError as C;
    match e {
        C::Rpc(r) | C::Incompatible(r) => {
            let c = match r.code {
                ErrorCode::PermissionDenied => code::DENIED,
                ErrorCode::NotFound | ErrorCode::UnknownMethod => code::NOT_FOUND,
                ErrorCode::InvalidParams => code::INVALID,
                ErrorCode::Timeout => code::TIMEOUT,
                ErrorCode::RelayDown => code::UNREACHABLE,
                ErrorCode::Busy => code::BUSY,
                _ => code::INTERNAL,
            };
            HostError::new(c, r.message)
        }
        C::Closed(w) => HostError::new(code::UNREACHABLE, format!("connection closed: {w}")),
        C::Timeout(w) => HostError::new(code::TIMEOUT, format!("timed out waiting for {w}")),
        e => HostError::new(code::INTERNAL, e.to_string()),
    }
}

impl Host for UiHost {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        let i = self.me.upgrade().ok_or_else(gone)?;
        match call {
            HostCall::CommandsList { source } => {
                let src = match source.as_deref().map(str::parse::<mmux_model::registry::Source>) {
                    Some(Err(e)) => return Err(HostError::new(code::INVALID, e)),
                    Some(Ok(s)) => Some(s),
                    None => None,
                };
                let specs = i.st.lock().unwrap().app.commands.list(src.as_ref());
                serde_json::to_value(specs).map_err(|e| HostError::new(code::INTERNAL, e.to_string()))
            }
            HostCall::Nodes { selector } => {
                let all: Vec<String> = host_names(&i).into_iter().map(|(n, _)| n).collect();
                let pick = |v: &[Value]| v.iter().map(|n| n.as_str().map(str::to_string).ok_or_else(|| HostError::new(code::INVALID, "machine names are strings"))).collect::<Result<Vec<_>, _>>();
                match &selector {
                    Value::Null => Ok(json!(all)),
                    Value::String(s) if s == "*" => Ok(json!(all)),
                    Value::String(s) => Ok(json!([s])),
                    Value::Array(v) => Ok(json!(pick(v)?)),
                    Value::Object(o) if o.get("nodes").and_then(Value::as_array).is_some() => Ok(json!(pick(o["nodes"].as_array().unwrap())?)),
                    _ => Err(HostError::new(code::INVALID, "machines(selector): \"*\", a name, [names] or {nodes: [...]} ({label} / {role} need an app: use the app SDK)")),
                }
            }
            HostCall::Notify { title, body } => {
                let text = if body.is_empty() { title } else { format!("{title}: {body}") };
                i.toast_pub(text, "info");
                Ok(Value::Null)
            }
            HostCall::State => Ok(snapshot(&i.st.lock().unwrap().app)),
            // docs/hooks.md: the hook sheet and toasts
            HostCall::UiSheet { .. } => Err(HostError::new(code::INTERNAL, "ui.sheet needs its run")),
            HostCall::UiSheetOp { id, op, opts } => crate::hooks::ui_sheet_op(&i, id, &op, &opts).map(|_| Value::Null).map_err(|e| HostError::new(code::INVALID, e)),
            HostCall::UiToast { text, level } => {
                let lv = if matches!(level.as_str(), "info" | "warn" | "error") { level } else { "info".into() };
                i.toast_pub(text, &lv);
                Ok(Value::Null)
            }
            c => Err(HostError::new(code::INVALID, format!("{} is async", c.name()))),
        }
    }

    fn start(&self, call: HostCall, reply: Reply) {
        let Some(i) = self.me.upgrade() else { return reply.send(Err(gone())) };
        match call {
            HostCall::CommandsRun { commands } => {
                let mut parsed = Vec::new();
                for c in &commands {
                    match command::parse_chain(c) {
                        Ok(v) => parsed.extend(v),
                        Err(e) => return reply.send(Err(HostError::new(code::INVALID, format!("`{c}`: {}", e.message)))),
                    }
                }
                let w = Arc::downgrade(&i);
                i.spawn(async move {
                    let Some(i) = w.upgrade() else { return reply.send(Err(gone())) };
                    let results = crate::app_commands::run_checked(&i, parsed).await;
                    reply.send(Ok(json!({"ok": results.iter().all(|r| r.ok), "results": results})));
                });
            }
            HostCall::Call { node, method, params, timeout_ms } => {
                let hosts: Vec<Arc<crate::core::HostHandle>> = i.hosts.lock().unwrap().values().cloned().collect();
                let h = match &node {
                    None => hosts.iter().find(|h| h.local).or(hosts.first()).cloned(),
                    Some(n) => hosts.iter().find(|h| &h.name == n).cloned(),
                };
                let Some(h) = h else {
                    return reply.send(Err(HostError::new(code::NOT_FOUND, format!("no machine `{}` (hosts in config.toml)", node.unwrap_or_else(|| "local".into())))));
                };
                i.spawn(async move {
                    let p = mmux_proto::value::to_value(&params).unwrap_or(mmux_proto::Value::Nil);
                    let r = match tokio::time::timeout(Duration::from_millis(timeout_ms), h.conn.call_raw(&method, p)).await {
                        Err(_) => Err(HostError::new(code::TIMEOUT, format!("{}: no answer in {timeout_ms} ms", h.name))),
                        Ok(Err(e)) => Err(conn_err(e)),
                        Ok(Ok(v)) => Ok(mmux_proto::value::from_value::<Value>(&v).unwrap_or(Value::Null)),
                    };
                    reply.send(r);
                });
            }
            HostCall::Prompt { title, placeholder } => {
                let op = self.next_prompt.fetch_add(1, Ordering::SeqCst);
                // one prompt at a time: an older unanswered one gets null
                let old: Vec<Reply> = self.prompts.lock().unwrap().drain().map(|(_, r)| r).collect();
                for r in old {
                    r.send(Ok(Value::Null));
                }
                self.prompts.lock().unwrap().insert(op, reply);
                let ph = if placeholder.is_empty() { title.clone() } else { placeholder };
                i.mutate(move |s| s.open_prompt(&title, &format!("js-answer {op}"), &ph));
            }
            // docs/hooks.md: the user's login shell (this engine runs only the user's own config)
            HostCall::ShRun { cmd, timeout_ms, stream } => {
                let run = reply.run();
                let progress = stream.then(|| reply.progress_sender());
                crate::hooks::sh_run(&i, run, cmd, timeout_ms, progress, reply);
            }
            HostCall::UiSheetWait { id } => crate::hooks::ui_sheet_wait(&i, id, reply),
            c => reply.send(Err(HostError::new(code::INVALID, format!("{} is not async", c.name())))),
        }
    }

    fn sync_of(&self, run: RunId, call: HostCall) -> Result<Value, HostError> {
        match call {
            HostCall::UiSheet { opts } => {
                let i = self.me.upgrade().ok_or_else(gone)?;
                Ok(json!(crate::hooks::ui_sheet(&i, run, &opts)))
            }
            c => self.sync(c),
        }
    }

    fn console_of(&self, run: RunId, _level: &str, text: &str) {
        if let Some(i) = self.me.upgrade() {
            crate::hooks::console(&i, run, text);
        }
    }

    fn finished(&self, run: RunId, outcome: &Outcome) {
        let Some(i) = self.me.upgrade() else { return };
        i.emit_event(json!({"type": "js_done", "run": run, "outcome": outcome.kind()}));
        crate::hooks::js_finished(&i, run); // its mmux.sh.run processes stop, its sheets close
        if crate::hooks::is_hook_run(&i, run) {
            return; // the hook reports it (sheet / toast)
        }
        match outcome {
            Outcome::Ok(_) => {}
            Outcome::Cancelled => i.toast_pub("JS snippet cancelled".into(), "info"),
            o => { // fu-ui: plain words in the toast; the engine's detail in the log
                tracing::debug!(run = ?run, "js: {}", o.failure().unwrap_or_default()); // fu-ui
                i.toast_pub(o.toast().unwrap_or_default(), "error") // fu-ui
            } // fu-ui
        }
    }

    fn running(&self, running: bool) {
        if let Some(i) = self.me.upgrade() {
            i.apply(Intent::JsRunning { running });
        }
    }
}
