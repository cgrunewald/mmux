//! The two native functions the prelude closes over (`host(kind, args)`, `log(level, text)`), the
//! per-context state they reach through the context's host data, and the job executor.
//!
//! Pattern = mmux-herdr `api/herdr_mod.rs`: `NativeFunction::from_fn_ptr`, state in
//! `ctx.get_data::<Rc<RefCell<_>>>()`, async results as `JsPromise::new_pending` whose resolvers
//! are settled later by the engine loop.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use boa_engine::builtins::promise::ResolvingFunctions;
use boa_engine::job::{GenericJob, Job, JobExecutor, NativeAsyncJob, PromiseJob};
use boa_engine::object::builtins::JsPromise;
use boa_engine::{js_string, Context, JsError, JsNativeError, JsResult, JsString, JsValue};
use serde_json::Value;

use crate::engine::Msg;
use crate::{Host, HostCall, HostError, Reply, RunId, CALL_TIMEOUT_MS};

/// Jobs one pump runs before the engine checks CPU / cancel again (`for (;;) await 0` can't hang it).
pub const MAX_JOBS_PER_PUMP: usize = 10_000;
/// Longest `mmux.sleep`.
pub const MAX_SLEEP_MS: u64 = 600_000;

pub(crate) struct JsState {
    pub host: Arc<dyn Host>,
    pub tx: mpsc::Sender<Msg>,
    /// The run whose code is executing (ops are tagged with it).
    pub run: RunId,
    /// `mmux.context` of the current run.
    pub context: Value,
    pub ops: HashMap<u64, (RunId, ResolvingFunctions)>,
    pub sleeps: Vec<(Instant, u64)>,
    pub next_op: u64,
    /// Progress listeners (`mmux.sh.run`'s `onOutput`) by op.
    pub listeners: HashMap<u64, boa_engine::JsObject>,
}

pub(crate) type StateRef = Rc<RefCell<JsState>>;

impl JsState {
    fn alloc(&mut self, res: ResolvingFunctions) -> u64 {
        self.next_op += 1;
        let op = self.next_op;
        self.ops.insert(op, (self.run, res));
        op
    }

    /// Ops (calls + sleeps) still open for `run`.
    pub fn open_ops(&self, run: RunId) -> usize {
        self.ops.values().filter(|(r, _)| *r == run).count()
    }

    /// Forget everything `run` was waiting for (late replies are ignored).
    pub fn drop_run(&mut self, run: RunId) {
        self.ops.retain(|_, (r, _)| *r != run);
        let ops = &self.ops;
        self.sleeps.retain(|(_, op)| ops.contains_key(op));
        self.listeners.retain(|op, _| ops.contains_key(op));
    }
}

pub(crate) fn state(ctx: &Context) -> StateRef {
    ctx.get_data::<StateRef>().expect("mmux-js state installed at build").clone()
}

fn arg(args: &[JsValue], i: usize) -> JsValue {
    args.get(i).cloned().unwrap_or_default()
}

fn js_str(v: &JsValue) -> Option<String> {
    v.as_string().map(|s| s.to_std_string_escaped())
}

fn type_err(m: impl Into<String>) -> JsError {
    JsNativeError::typ().with_message(m.into()).into()
}

/// A host error as a JS `Error` with `.code`.
pub(crate) fn host_error(e: HostError, ctx: &mut Context) -> JsValue {
    let obj = JsNativeError::error().with_message(e.message).into_opaque(ctx);
    let _ = obj.set(js_string!("code"), JsValue::from(JsString::from(e.code.as_str())), false, ctx);
    obj.into()
}

/// JS has one number type: `2000` can arrive as `2000.0`. Whole numbers become JSON integers so
/// the daemons' typed params (`timeout_ms: u64`, …) accept them.
pub(crate) fn int_floats(v: &mut Value) {
    match v {
        Value::Number(n) if !(n.is_i64() || n.is_u64()) => {
            if let Some(f) = n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0) {
                *v = Value::from(f as i64);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(int_floats),
        Value::Object(o) => o.values_mut().for_each(int_floats),
        _ => {}
    }
}

fn s(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).map(str::to_string)
}

fn parse_call(kind: &str, a: &Value) -> JsResult<HostCall> {
    Ok(match kind {
        "commands.run" => {
            let commands = match a.get("commands") {
                Some(Value::String(c)) => vec![c.clone()],
                Some(Value::Array(v)) => v
                    .iter()
                    .map(|c| c.as_str().map(str::to_string).ok_or_else(|| type_err("mmux.commands.run: commands must be strings")))
                    .collect::<JsResult<_>>()?,
                _ => return Err(type_err("mmux.commands.run(commands): a command string or an array of them")),
            };
            if commands.is_empty() {
                return Err(type_err("mmux.commands.run: no commands"));
            }
            HostCall::CommandsRun { commands }
        }
        "commands.list" => HostCall::CommandsList { source: s(a, "source") },
        "call" => HostCall::Call {
            node: s(a, "node"),
            method: s(a, "method").filter(|m| !m.is_empty()).ok_or_else(|| type_err("call(method, params): method must be a string"))?,
            params: a.get("params").cloned().filter(|p| !p.is_null()).unwrap_or_else(|| Value::Object(Default::default())),
            timeout_ms: a.get("timeout_ms").and_then(Value::as_u64).filter(|t| *t > 0).unwrap_or(CALL_TIMEOUT_MS),
        },
        "nodes" => HostCall::Nodes { selector: a.get("selector").cloned().unwrap_or(Value::Null) },
        "notify" => HostCall::Notify {
            title: s(a, "title").ok_or_else(|| type_err("mmux.notify(title, body?): title must be a string"))?,
            body: s(a, "body").unwrap_or_default(),
        },
        "state" => HostCall::State,
        "prompt" => HostCall::Prompt {
            title: s(a, "title").ok_or_else(|| type_err("mmux.prompt(title, placeholder?): title must be a string"))?,
            placeholder: s(a, "placeholder").unwrap_or_default(),
        },
        "sh.run" => HostCall::ShRun {
            cmd: s(a, "cmd").filter(|c| !c.trim().is_empty()).ok_or_else(|| type_err("mmux.sh.run(cmd, opts?): cmd must be a non-empty string"))?,
            timeout_ms: a.get("timeout_ms").and_then(Value::as_u64).unwrap_or(0),
            stream: a.get("stream").and_then(Value::as_bool).unwrap_or(false),
        },
        "ui.sheet" => HostCall::UiSheet { opts: a.get("opts").cloned().unwrap_or(Value::Null) },
        "ui.sheet.op" => HostCall::UiSheetOp {
            id: a.get("id").and_then(Value::as_u64).ok_or_else(|| type_err("sheet handle: bad id"))?,
            op: s(a, "op").unwrap_or_default(),
            opts: a.get("opts").cloned().unwrap_or(Value::Null),
        },
        "ui.sheet.wait" => HostCall::UiSheetWait { id: a.get("id").and_then(Value::as_u64).ok_or_else(|| type_err("sheet handle: bad id"))? },
        "ui.toast" => HostCall::UiToast {
            text: s(a, "text").ok_or_else(|| type_err("mmux.ui.toast(text, opts?): text must be a string"))?,
            level: s(a, "level").unwrap_or_else(|| "info".into()),
        },
        k => return Err(type_err(format!("mmux: unknown host call `{k}`"))),
    })
}

fn is_async(c: &HostCall) -> bool {
    matches!(c, HostCall::CommandsRun { .. } | HostCall::Call { .. } | HostCall::Prompt { .. } | HostCall::ShRun { .. } | HostCall::UiSheetWait { .. })
}

/// `host(kind, args)`: every SDK call of the prelude.
pub(crate) fn host_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let kind = js_str(&arg(args, 0)).unwrap_or_default();
    let mut a = match arg(args, 1) {
        v if v.is_undefined() => Value::Null,
        v => crate::json::to_json(&v, ctx)?.unwrap_or(Value::Null),
    };
    int_floats(&mut a);
    let st = state(ctx);
    match kind.as_str() {
        "context" => {
            let c = st.borrow().context.clone();
            JsValue::from_json(&c, ctx)
        }
        "sleep" => {
            let ms = a.get("ms").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, MAX_SLEEP_MS as f64) as u64;
            let (p, res) = JsPromise::new_pending(ctx);
            let mut s = st.borrow_mut();
            let op = s.alloc(res);
            s.sleeps.push((Instant::now() + Duration::from_millis(ms), op));
            Ok(p.into())
        }
        _ => {
            let call = parse_call(&kind, &a)?;
            tracing::trace!(target: "mmux_js", call = call.name(), "host call");
            if is_async(&call) {
                let (p, res) = JsPromise::new_pending(ctx);
                let listener = arg(args, 2).as_object().filter(|o| o.is_callable());
                let (op, run, host, tx) = {
                    let mut s = st.borrow_mut();
                    let op = s.alloc(res);
                    if let Some(l) = listener {
                        s.listeners.insert(op, l);
                    }
                    (op, s.run, s.host.clone(), s.tx.clone())
                };
                host.start(call, Reply { op, run, tx: Some(tx) });
                Ok(p.into())
            } else {
                let (host, run) = {
                    let b = st.borrow();
                    (b.host.clone(), b.run)
                };
                match host.sync_of(run, call) {
                    Ok(v) => JsValue::from_json(&v, ctx),
                    Err(e) => Err(JsError::from_opaque(host_error(e, ctx))),
                }
            }
        }
    }
}

/// `log(level, text)`: console.* — the length at debug, the text only at trace.
pub(crate) fn log_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let level = js_str(&arg(args, 0)).unwrap_or_else(|| "log".into());
    let text = js_str(&arg(args, 1)).unwrap_or_default();
    tracing::debug!(target: "mmux_js", level = level.as_str(), bytes = text.len(), "console");
    tracing::trace!(target: "mmux_js", level = level.as_str(), text = text.as_str(), "console");
    let (host, run) = {
        let st = state(ctx);
        let b = st.borrow();
        (b.host.clone(), b.run)
    };
    host.console_of(run, &level, &text);
    Ok(JsValue::undefined())
}

enum Queued {
    Promise(PromiseJob),
    Generic(GenericJob),
    /// Only from `import()`: the default loader refuses at once, so polling settles it.
    Async(NativeAsyncJob),
}

/// Polls an async job that never really waits (no loader I/O here); gives up after a bound.
fn poll_ready<F: std::future::Future<Output = JsResult<JsValue>>>(f: F) -> JsResult<JsValue> {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    for _ in 0..1000 {
        if let std::task::Poll::Ready(r) = f.as_mut().poll(&mut cx) {
            return r;
        }
    }
    Ok(JsValue::undefined())
}

/// FIFO microtask queue; a pump runs at most [`MAX_JOBS_PER_PUMP`] jobs. A job that fails (only
/// uncatchable engine errors: limits) is kept as `fatal` and ends the pump.
#[derive(Default)]
pub(crate) struct Exec {
    queue: RefCell<VecDeque<Queued>>,
    fatal: RefCell<Option<JsError>>,
}

impl Exec {
    pub fn pending(&self) -> usize {
        self.queue.borrow().len()
    }
    pub fn clear(&self) {
        self.queue.borrow_mut().clear();
    }
    pub fn take_fatal(&self) -> Option<JsError> {
        self.fatal.borrow_mut().take()
    }
}

impl JobExecutor for Exec {
    fn enqueue_job(self: Rc<Self>, job: Job, _: &mut Context) {
        let q = match job {
            Job::PromiseJob(p) => Queued::Promise(p),
            Job::GenericJob(g) => Queued::Generic(g),
            Job::AsyncJob(a) => Queued::Async(a),
            // no timers, no finalization registries in this sandbox
            _ => return,
        };
        self.queue.borrow_mut().push_back(q);
    }

    fn run_jobs(self: Rc<Self>, ctx: &mut Context) -> JsResult<()> {
        for _ in 0..MAX_JOBS_PER_PUMP {
            let Some(job) = self.queue.borrow_mut().pop_front() else { break };
            let r = match job {
                Queued::Promise(j) => j.call(ctx),
                Queued::Generic(j) => j.call(ctx),
                Queued::Async(j) => {
                    let cell = RefCell::new(&mut *ctx);
                    poll_ready(j.call(&cell))
                }
            };
            if let Err(e) = r {
                *self.fatal.borrow_mut() = Some(e);
                break;
            }
        }
        Ok(())
    }
}
