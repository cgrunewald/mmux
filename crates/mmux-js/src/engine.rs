//! The engine thread: owns the (`!Send`) Boa context, runs one snippet at a time (later ones wait
//! in a queue), settles host replies, enforces the CPU budget and cancel.
//!
//! CPU accounting = CPU time of this thread while it executes JS ([`thread_cpu`]: a busy machine does not count; the budgeted top-level evaluation + every job pump);
//! time waiting on the host (a machine call, a palette prompt, `mmux.sleep`) is free. Each JS segment gets
//! the rest of the budget as its deadline in the [`Limiter`]; the vendored Boa interrupt enforces it (and
//! Esc, and the heap cap) at every loop back edge / JS call / builtin loop, inside callbacks too.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::task::{Context as TaskCx, Poll, Waker};
use std::time::{Duration, Instant};

use boa_engine::builtins::promise::PromiseState;
use boa_engine::{Context, JsError, JsValue, NativeFunction, Script as BoaScript, Source};
use serde_json::Value;

use crate::limits::{thread_cpu, Limiter, Stop};
use crate::natives::{self, Exec, JsState, StateRef};
use crate::{EngineConfig, Host, HostError, Outcome, RunId, Script, LOOP_BACKSTOP, MAX_QUEUED, MAX_SOURCE_BYTES};

const PRELUDE: &str = include_str!("prelude.js");
/// VM "cycles" between two budget / cancel checks of the top-level evaluation (Boa's own unit).
const YIELD_EVERY: u32 = 512;
/// Longest wait on the message channel before re-checking cancel.
const WAIT_SLICE: Duration = Duration::from_millis(25);
/// A run whose promise can no longer settle.
pub const NEVER_SETTLES: &str = "the snippet awaits a promise nothing will settle (or a loop after an `await` hit the loop-iteration limit)";

pub(crate) enum Msg {
    Run { id: RunId, script: Script, context: Value, done: Option<mpsc::Sender<Outcome>> },
    Reply { op: u64, result: Result<Value, HostError> },
    /// A progress value for op's listener (the call stays open).
    Event { op: u64, value: Value },
    Reconfigure(EngineConfig),
    /// Wake the loop (cancel flag set).
    Poke,
    Shutdown,
}

struct Shared {
    /// The executing run (0 = idle).
    current: AtomicU64,
    /// Cancel this run id.
    cancel: AtomicU64,
    shutdown: AtomicBool,
    /// Contexts built so far.
    builds: AtomicU64,
    /// Runs submitted and not yet started (refused past [`MAX_QUEUED`] at submit, even while a run spins).
    waiting: AtomicU64,
    /// The context's interrupt flag ([`Limiter::flag`]): a cancel sets it so the JS stops at its next check point.
    interrupt: std::sync::Mutex<Option<Arc<AtomicBool>>>,
}

impl Shared {
    fn interrupt(&self) {
        if let Some(f) = self.interrupt.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f.store(true, Ordering::SeqCst);
        }
    }
}

/// Handle to the engine thread. Cheap to share (`Arc<Engine>`); every method returns at once.
pub struct Engine {
    tx: mpsc::Sender<Msg>,
    host: Arc<dyn Host>,
    shared: Arc<Shared>,
    next: AtomicU64,
}

impl Engine {
    /// Spawn the engine thread. The context is built lazily, on the first run.
    pub fn new(cfg: EngineConfig, host: Arc<dyn Host>) -> Engine {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared { current: AtomicU64::new(0), cancel: AtomicU64::new(0), shutdown: AtomicBool::new(false), builds: AtomicU64::new(0), waiting: AtomicU64::new(0), interrupt: Default::default() });
        let (sh, tx2, host2) = (shared.clone(), tx.clone(), host.clone());
        let spawned = std::thread::Builder::new().name("mmux-js".into()).stack_size(crate::STACK_BYTES).spawn(move || {
            let mut w = Worker { cfg, host: host2, shared: sh, tx: tx2, js: None, queue: VecDeque::new(), next_cfg: None };
            w.main(rx);
        });
        if let Err(e) = spawned {
            tracing::error!(target: "mmux_js", "could not start the JS thread: {e}");
        }
        Engine { tx, host, shared, next: AtomicU64::new(1) }
    }

    /// Queue `script`; the outcome goes to [`Host::finished`].
    pub fn run(&self, script: Script, context: Value) -> RunId {
        self.submit(script, context, None)
    }

    /// Run and wait for the outcome (CLI, tests). `None` = no outcome within `timeout`.
    pub fn run_wait(&self, script: Script, context: Value, timeout: Duration) -> Option<Outcome> {
        let (tx, rx) = mpsc::channel();
        self.submit(script, context, Some(tx));
        rx.recv_timeout(timeout).ok()
    }

    /// Queue `script`; its outcome also arrives on the returned channel (a hook waits on it).
    pub fn run_notify(&self, script: Script, context: Value) -> (RunId, mpsc::Receiver<Outcome>) {
        let (tx, rx) = mpsc::channel();
        (self.submit(script, context, Some(tx)), rx)
    }

    /// Cancel run `id` if it is the one executing (a queued one: false).
    pub fn cancel_run(&self, id: RunId) -> bool {
        if self.shared.current.load(Ordering::SeqCst) != id {
            return false;
        }
        self.shared.cancel.store(id, Ordering::SeqCst);
        self.shared.interrupt();
        let _ = self.tx.send(Msg::Poke);
        true
    }

    fn submit(&self, script: Script, context: Value, done: Option<mpsc::Sender<Outcome>>) -> RunId {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        if self.shared.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_QUEUED as u64 {
            // the JS thread may be spinning in a budgeted top level and not reading: refuse here
            self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
            tracing::warn!(target: "mmux_js", run = id, queued = MAX_QUEUED, "js run refused: queue full");
            let o = busy();
            self.host.finished(id, &o);
            if let Some(d) = done {
                let _ = d.send(o);
            }
            return id;
        }
        if self.tx.send(Msg::Run { id, script, context, done: done.clone() }).is_err() {
            self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
            tracing::warn!(target: "mmux_js", run = id, "js run refused: the JS engine is not running");
            if let Some(d) = done {
                let _ = d.send(Outcome::Error("the JS engine is not running".into()));
            }
        }
        id
    }

    /// Cancel the running snippet (Esc / `js cancel`). Queued runs still run. False when idle.
    pub fn cancel(&self) -> bool {
        let cur = self.shared.current.load(Ordering::SeqCst);
        if cur == 0 {
            return false;
        }
        self.shared.cancel.store(cur, Ordering::SeqCst);
        self.shared.interrupt();
        let _ = self.tx.send(Msg::Poke);
        true
    }

    /// New settings (config reload): the context is dropped and rebuilt for the next run.
    pub fn reconfigure(&self, cfg: EngineConfig) {
        let _ = self.tx.send(Msg::Reconfigure(cfg));
    }

    /// A snippet is executing (or waiting on the host).
    pub fn is_running(&self) -> bool {
        self.shared.current.load(Ordering::SeqCst) != 0
    }

    /// How many contexts were built (1 after the first run; +1 per reload / kill / cancel).
    pub fn builds(&self) -> u64 {
        self.shared.builds.load(Ordering::SeqCst)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        let cur = self.shared.current.load(Ordering::SeqCst);
        self.shared.cancel.store(cur, Ordering::SeqCst);
        self.shared.interrupt();
        let _ = self.tx.send(Msg::Shutdown);
    }
}

struct Js {
    st: StateRef,
    exec: Rc<Exec>,
    lim: Limiter,
    // last: dropped after every rooted value above
    ctx: Context,
}

struct Worker {
    cfg: EngineConfig,
    host: Arc<dyn Host>,
    shared: Arc<Shared>,
    tx: mpsc::Sender<Msg>,
    js: Option<Js>,
    queue: VecDeque<Msg>,
    /// Reconfigure received mid-run: applied when it ends.
    next_cfg: Option<EngineConfig>,
}

enum Top {
    Done(Result<JsValue, JsError>),
    Abandoned(Outcome),
}

fn noop_cx() -> TaskCx<'static> {
    TaskCx::from_waker(Waker::noop())
}

impl Worker {
    fn main(&mut self, rx: mpsc::Receiver<Msg>) {
        loop {
            if self.shared.shutdown.load(Ordering::SeqCst) {
                return;
            }
            let msg = match self.queue.pop_front() {
                Some(m) => m,
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => return,
                },
            };
            match msg {
                Msg::Run { id, script, context, done } => {
                    self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
                    if !self.run(id, script, context, done, &rx) {
                        return;
                    }
                }
                Msg::Reconfigure(c) => {
                    self.cfg = c;
                    self.js = None;
                }
                Msg::Reply { .. } | Msg::Event { .. } | Msg::Poke => {} // late answer of a finished run
                Msg::Shutdown => return,
            }
        }
    }

    fn cancelled(&self, id: RunId) -> bool {
        self.shared.cancel.load(Ordering::SeqCst) == id || self.shared.shutdown.load(Ordering::SeqCst)
    }

    fn build(&mut self) -> Result<(), String> {
        let exec = Rc::new(Exec::default());
        let mut ctx = Context::builder().job_executor(exec.clone()).build().map_err(|e| format!("JS context: {e}"))?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(LOOP_BACKSTOP);
        let sh = self.shared.clone();
        let lim = Limiter::install(&mut ctx, move || {
            let cur = sh.current.load(Ordering::Relaxed);
            (cur != 0 && sh.cancel.load(Ordering::Relaxed) == cur) || sh.shutdown.load(Ordering::Relaxed)
        });
        let st: StateRef = Rc::new(RefCell::new(JsState {
            host: self.host.clone(),
            tx: self.tx.clone(),
            run: 0,
            context: Value::Null,
            ops: Default::default(),
            sleeps: Vec::new(),
            next_op: 0,
            listeners: Default::default(),
        }));
        ctx.insert_data(st.clone());
        ctx.eval(Source::from_bytes(crate::BUILTINS_JS.as_bytes()).with_path(Path::new("mmux:builtins.js"))).map_err(|e| format!("mmux builtins: {e}"))?;
        let f = ctx
            .eval(Source::from_bytes(PRELUDE.as_bytes()).with_path(Path::new("mmux:prelude.js")))
            .map_err(|e| format!("mmux prelude: {e}"))?;
        let f = f.as_callable().ok_or("mmux prelude is not a function")?;
        let h = NativeFunction::from_fn_ptr(natives::host_fn).to_js_function(ctx.realm());
        let l = NativeFunction::from_fn_ptr(natives::log_fn).to_js_function(ctx.realm());
        f.call(&JsValue::undefined(), &[h.into(), l.into()], &mut ctx).map_err(|e| format!("mmux prelude: {e}"))?;
        *self.shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()) = Some(lim.flag());
        self.js = Some(Js { st, exec, lim, ctx });
        let n = self.shared.builds.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::debug!(target: "mmux_js", builds = n, "JS context built");
        Ok(())
    }

    fn source(&self, script: &Script) -> Result<(String, String), String> {
        let (text, name) = match script {
            Script::Inline(s) => (s.clone(), "mmux:snippet".to_string()),
            Script::File(p) => {
                let dir = self.cfg.config_dir.as_deref().ok_or("js-file: no config dir")?;
                let full = crate::resolve_js_file(dir, p)?;
                let meta = std::fs::metadata(&full).map_err(|e| format!("js-file: {e}"))?;
                if meta.len() as usize > MAX_SOURCE_BYTES {
                    return Err(format!("js-file: larger than {} KiB", MAX_SOURCE_BYTES / 1024));
                }
                let text = std::fs::read_to_string(&full).map_err(|e| format!("js-file: {e}"))?;
                (text, format!("mmux:{p}"))
            }
        };
        if text.len() > MAX_SOURCE_BYTES {
            return Err(format!("snippet larger than {} KiB", MAX_SOURCE_BYTES / 1024));
        }
        crate::nesting::check(&text)?;
        Ok((text, name))
    }

    /// One run, start to end. False = shut down.
    fn run(&mut self, id: RunId, script: Script, context: Value, done: Option<mpsc::Sender<Outcome>>, rx: &mpsc::Receiver<Msg>) -> bool {
        self.shared.current.store(id, Ordering::SeqCst);
        self.host.running(true);
        let started = Instant::now();
        tracing::debug!(target: "mmux_js", run = id, kind = script.kind(), "js run started");
        let (outcome, cpu) = self.exec(id, &script, context, rx);
        if let Some(js) = &self.js {
            js.st.borrow_mut().drop_run(id);
        }
        if matches!(outcome, Outcome::Killed { .. } | Outcome::Cancelled | Outcome::OutOfMemory { .. }) {
            // interrupted mid-instruction or with jobs in flight: never reuse that realm
            self.js = None;
        }
        if let Some(c) = self.next_cfg.take() {
            self.cfg = c;
            self.js = None;
        }
        self.shared.current.store(0, Ordering::SeqCst);
        tracing::debug!(target: "mmux_js", run = id, outcome = outcome.kind(), cpu_ms = cpu.as_millis() as u64, wall_ms = started.elapsed().as_millis() as u64, "js run ended");
        let dur_ms = started.elapsed().as_millis() as u64;
        match &outcome {
            // budget kill: the script ran past [js] budget_ms (no script text: it may hold secrets)
            Outcome::Killed { budget_ms } => tracing::warn!(target: "mmux_js", run = id, kind = script.kind(), dur_ms, budget_ms = *budget_ms, cpu_ms = cpu.as_millis() as u64, "js run killed: over the CPU budget"),
            Outcome::OutOfMemory { memory_mb } => tracing::warn!(target: "mmux_js", run = id, kind = script.kind(), dur_ms, memory_mb = *memory_mb, "js run killed: over the heap cap"),
            // the error text quotes the snippet, so it stays at trace (tests/logs.rs)
            Outcome::Error(_) => tracing::warn!(target: "mmux_js", run = id, kind = script.kind(), dur_ms, "js run failed (error text at trace)"),
            _ => {}
        }
        if let Some(m) = outcome.failure() {
            tracing::trace!(target: "mmux_js", run = id, message = m.as_str(), "js run failure");
        }
        self.host.running(false);
        self.host.finished(id, &outcome);
        if let Some(d) = done {
            let _ = d.send(outcome);
        }
        !self.shared.shutdown.load(Ordering::SeqCst)
    }

    /// [`Self::exec_inner`] under the run limits: a stop the interrupt decided wins over what the run reported
    /// (an uncatchable stop can surface as an error, or be swallowed by an `await` continuation).
    fn exec(&mut self, id: RunId, script: &Script, context: Value, rx: &mpsc::Receiver<Msg>) -> (Outcome, Duration) {
        if self.js.is_none() {
            if let Err(e) = self.build() {
                tracing::error!(target: "mmux_js", run = id, err = %e, "JS context build failed");
                return (Outcome::Error(e), Duration::ZERO);
            }
        }
        let mem = (self.cfg.memory_mb as usize).saturating_mul(1024 * 1024);
        let began = self.js.as_ref().is_some_and(|js| js.lim.begin(mem));
        let (outcome, cpu) = self.exec_inner(id, script, context, rx);
        // the context may have been rebuilt (or dropped) mid-run: end whichever limiter is there now
        let stop = match (&self.js, began) {
            (Some(js), true) => js.lim.end(),
            _ => None,
        };
        let outcome = match stop {
            Some(Stop::Cancelled) => Outcome::Cancelled,
            Some(Stop::Budget) => Outcome::Killed { budget_ms: self.cfg.budget_ms },
            Some(Stop::Memory) => Outcome::OutOfMemory { memory_mb: self.cfg.memory_mb },
            None => outcome,
        };
        (outcome, cpu)
    }

    /// Opens a JS segment: the interrupt's deadline is the rest of the budget.
    fn segment(&self, cpu: Duration) {
        if let Some(js) = &self.js {
            let rest = Duration::from_millis(self.cfg.budget_ms).saturating_sub(cpu);
            js.lim.set_cpu_deadline(Some(thread_cpu() + rest));
        }
    }

    fn segment_end(&self) {
        if let Some(js) = &self.js {
            js.lim.set_cpu_deadline(None);
        }
    }

    fn exec_inner(&mut self, id: RunId, script: &Script, context: Value, rx: &mpsc::Receiver<Msg>) -> (Outcome, Duration) {
        let mut cpu = Duration::ZERO;
        let (src, name) = match self.source(script) {
            Ok(s) => s,
            Err(e) => return (Outcome::Error(e), cpu),
        };
        let budget_ms = self.cfg.budget_ms;
        let budget = Duration::from_millis(budget_ms);
        let killed = Outcome::Killed { budget_ms };
        {
            let js = self.js.as_ref().expect("built");
            let mut st = js.st.borrow_mut();
            st.run = id;
            st.context = context;
        }

        // 1. the top level, budgeted: Boa yields every YIELD_EVERY cycles; CPU + cancel are checked
        //    at each yield and the evaluation is abandoned (dropped) when either trips.
        let wrapped = format!("(async () => {{{src}\n}})()");
        let t0 = thread_cpu();
        self.segment(cpu);
        let top = {
            let js = self.js.as_mut().expect("built");
            let parsed = BoaScript::parse(Source::from_bytes(wrapped.as_bytes()).with_path(Path::new(&name)), None, &mut js.ctx);
            match parsed {
                Err(e) => Top::Done(Err(e)),
                Ok(script) => {
                    let mut fut = pin!(script.evaluate_async_with_budget(&mut js.ctx, YIELD_EVERY));
                    let mut cx = noop_cx();
                    loop {
                        if let Poll::Ready(r) = fut.as_mut().poll(&mut cx) {
                            break Top::Done(r);
                        }
                        if self.shared.cancel.load(Ordering::SeqCst) == id || self.shared.shutdown.load(Ordering::SeqCst) {
                            break Top::Abandoned(Outcome::Cancelled);
                        }
                        if thread_cpu().saturating_sub(t0) > budget {
                            break Top::Abandoned(killed.clone()); // the budget interrupt
                        }
                    }
                }
            }
        };
        self.segment_end();
        cpu += thread_cpu().saturating_sub(t0);
        let promise = match top {
            Top::Abandoned(o) => return (o, cpu),
            Top::Done(Err(e)) => {
                let js = self.js.as_mut().expect("built");
                return (Outcome::Error(err_text(e, &mut js.ctx)), cpu);
            }
            Top::Done(Ok(v)) => match v.as_promise() {
                Some(p) => p,
                None => return (Outcome::Error("internal: the snippet wrapper returned no promise".into()), cpu),
            },
        };

        // 2. promise jobs + host replies until the snippet's promise settles
        loop {
            let t = thread_cpu();
            self.segment(cpu);
            let fatal = {
                let js = self.js.as_mut().expect("built");
                let _ = js.ctx.run_jobs();
                js.exec.take_fatal()
            };
            self.segment_end();
            cpu += thread_cpu().saturating_sub(t);
            if self.js.as_ref().is_some_and(|js| js.lim.stopped().is_some()) {
                return (Outcome::Cancelled, cpu); // the interrupt stopped a job: `exec` reports why
            }
            if let Some(e) = fatal {
                let js = self.js.as_mut().expect("built");
                js.exec.clear();
                let msg = err_text(e, &mut js.ctx);
                self.js = None; // a limit error unwound mid-job
                return (Outcome::Error(msg), cpu);
            }
            if self.cancelled(id) {
                return (Outcome::Cancelled, cpu);
            }
            if cpu > budget {
                return (killed, cpu); // the budget interrupt (job pumps)
            }
            let js = self.js.as_mut().expect("built");
            if js.exec.pending() > 0 {
                continue;
            }
            match promise.state() {
                PromiseState::Fulfilled(v) => {
                    let out = match crate::json::to_json(&v, &mut js.ctx) {
                        Ok(v) => v.unwrap_or(Value::Null),
                        Err(e) => return (Outcome::Error(err_text(e, &mut js.ctx)), cpu),
                    };
                    return (Outcome::Ok(out), cpu);
                }
                PromiseState::Rejected(e) => {
                    return (Outcome::Error(err_text(JsError::from_opaque(e), &mut js.ctx)), cpu);
                }
                PromiseState::Pending => {}
            }
            let (open, next_sleep) = {
                let st = js.st.borrow();
                (st.open_ops(id), st.sleeps.iter().map(|(t, _)| *t).min())
            };
            if open == 0 {
                // Boa swallows an uncatchable limit error inside an `await` continuation and leaves
                // the async function pending: same symptom, and that realm is not reused.
                self.js = None;
                return (Outcome::Error(NEVER_SETTLES.into()), cpu);
            }
            let wait = next_sleep.map(|t| t.saturating_duration_since(Instant::now()).min(WAIT_SLICE)).unwrap_or(WAIT_SLICE);
            match rx.recv_timeout(wait) {
                Ok(Msg::Reply { op, result }) => {
                    // resolving can run JS (a thenable's `then` getter): its time is CPU
                    let t = thread_cpu();
                    self.segment(cpu);
                    self.settle(op, result);
                    self.segment_end();
                    cpu += thread_cpu().saturating_sub(t);
                }
                Ok(Msg::Event { op, value }) => {
                    // the listener runs JS: its time is CPU
                    let t = thread_cpu();
                    self.segment(cpu);
                    self.event(op, value);
                    self.segment_end();
                    cpu += thread_cpu().saturating_sub(t);
                }
                Ok(m @ Msg::Run { .. }) => self.enqueue(m),
                Ok(Msg::Reconfigure(c)) => self.next_cfg = Some(c),
                Ok(Msg::Poke) => {}
                Ok(Msg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.shared.shutdown.store(true, Ordering::SeqCst);
                    return (Outcome::Cancelled, cpu);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.fire_sleeps();
        }
    }

    fn enqueue(&mut self, m: Msg) {
        if self.queue.len() >= MAX_QUEUED {
            if let Msg::Run { id, done, .. } = m {
                self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
                tracing::warn!(target: "mmux_js", run = id, queued = MAX_QUEUED, "js run refused: queue full");
                let o = busy();
                self.host.finished(id, &o);
                if let Some(d) = done {
                    let _ = d.send(o);
                }
            }
            return;
        }
        self.queue.push_back(m);
    }

    /// Call op's listener with `value` (a throw in it is ignored: the call goes on).
    fn event(&mut self, op: u64, value: Value) {
        let Some(js) = self.js.as_mut() else { return };
        let Some(f) = js.st.borrow().listeners.get(&op).cloned() else { return };
        let v = JsValue::from_json(&value, &mut js.ctx).unwrap_or_default();
        if let Err(e) = f.call(&JsValue::undefined(), &[v], &mut js.ctx) {
            tracing::trace!(target: "mmux_js", op, "listener threw: {e}");
        }
    }

    fn settle(&mut self, op: u64, result: Result<Value, HostError>) {
        let Some(js) = self.js.as_mut() else { return };
        js.st.borrow_mut().listeners.remove(&op);
        let Some((_, res)) = js.st.borrow_mut().ops.remove(&op) else { return };
        let ctx = &mut js.ctx;
        let _ = match result {
            Ok(v) => {
                let v = JsValue::from_json(&v, ctx).unwrap_or_default();
                res.resolve.call(&JsValue::undefined(), &[v], ctx)
            }
            Err(e) => {
                let err = natives::host_error(e, ctx);
                res.reject.call(&JsValue::undefined(), &[err], ctx)
            }
        };
    }

    fn fire_sleeps(&mut self) {
        let now = Instant::now();
        let due: Vec<u64> = {
            let Some(js) = self.js.as_ref() else { return };
            let mut st = js.st.borrow_mut();
            let (due, keep): (Vec<_>, Vec<_>) = st.sleeps.drain(..).partition(|(t, _)| *t <= now);
            st.sleeps = keep;
            due.into_iter().map(|(_, op)| op).collect()
        };
        for op in due {
            self.settle(op, Ok(Value::Null));
        }
    }
}

fn busy() -> Outcome {
    Outcome::Error(format!("busy: {MAX_QUEUED} snippets already wait (Esc cancels the running one)"))
}

/// `Name: message` for a thrown value (Error objects, host errors with `.code`, anything else).
fn err_text(e: JsError, ctx: &mut Context) -> String {
    if let Some(v) = e.as_opaque() {
        if let Some(o) = v.as_object() {
            let get = |k: &str, ctx: &mut Context| o.get(boa_engine::JsString::from(k), ctx).ok().and_then(|v| v.as_string().map(|s| s.to_std_string_escaped()));
            let code = get("code", ctx);
            if let Some(m) = get("message", ctx) {
                let name = get("name", ctx).unwrap_or_else(|| "Error".into());
                return match code {
                    Some(c) => format!("{name}: {m} ({c})"),
                    None => format!("{name}: {m}"),
                };
            }
        }
        return v.display().to_string();
    }
    match e.try_native(ctx) {
        Ok(n) => n.to_string(),
        Err(_) => e.to_string(),
    }
}
