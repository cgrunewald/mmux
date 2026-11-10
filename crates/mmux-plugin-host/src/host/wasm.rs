//! WASM plugins (task H4): a wasmtime component-model host for the
//! `mmux:plugin/plugin` world (`crates/mmux-plugin-wit/wit/plugin.wit`).
//!
//! A WASM plugin is the sandboxed twin of a process plugin and reuses all of
//! its host machinery: the same [`Running`] state (bounded event queue,
//! lagging, pending requests, crash accounting), the same `initialize`
//! handshake, and the same permission gate (`plugin_call` → `policy.rs`).
//! Only the transport differs: instead of stdin/stdout, one OS thread per
//! plugin owns the wasmtime `Store` and drains the out queue, calling the
//! guest's exports; guest→host calls (`host.call`) run `plugin_call` on the
//! daemon's tokio runtime and block the guest until answered.
//!
//! Sandbox:
//! * WASI with no env, no args, no stdin, stdout discarded, stderr captured
//!   (last line goes into crash reports).
//! * Filesystem: none, unless `fs.read` is granted; then each worktree root is
//!   pre-opened **read-only** at its host path.
//! * Network: TCP/UDP/DNS all denied, unless `net` is granted.
//! * CPU: epoch interruption. A global ticker bumps the engine epoch every
//!   [`TICK`]; each export call gets a wall-clock deadline (`rpc_timeout`),
//!   and a guest past it (or killed by the host) traps. A trapped instance is
//!   poisoned, so the plugin exits and counts as a crash.
//! * Memory: a `ResourceLimiter` caps linear memory at `[limits] memory_mb`
//!   (host default `memory_limit_bytes`); growing past it traps.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mmux_plugin_sdk::jsonrpc::{self, JsonRpcError, Message};
use mmux_plugin_sdk::protocol::method;
use mmux_plugin_sdk::Permission;
use mmux_proto::{ErrorCode, RpcError};
use serde_json::Value as Json;
use tokio::sync::mpsc;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, ResourceLimiter, Store, UpdateDeadline};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use super::{rpc, Out, PluginHost, Running, Slot};
use crate::manifest::Manifest;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../mmux-plugin-wit/wit",
        world: "plugin",
    });
}

use bindings::mmux::plugin::types::RpcError as WitError;
use bindings::{mmux, Plugin};

/// Engine epoch tick. Deadlines and kills are noticed within one tick.
pub const TICK: Duration = Duration::from_millis(10);
/// Max guest wasm stack.
const MAX_WASM_STACK: usize = 1 << 20;
/// Captured guest stderr.
const STDERR_CAP: usize = 64 * 1024;

/// The process-wide engine (component model + epoch interruption) and its
/// epoch ticker thread.
fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut c = Config::new();
        c.wasm_component_model(true);
        c.epoch_interruption(true);
        c.max_wasm_stack(MAX_WASM_STACK);
        let e = Engine::new(&c).expect("wasmtime engine");
        let weak = e.weak();
        std::thread::Builder::new()
            .name("mmux-wasm-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(TICK);
                match weak.upgrade() {
                    Some(e) => e.increment_epoch(),
                    None => break,
                }
            })
            .expect("spawn epoch ticker");
        e
    })
}

/// Compile (or reuse) a component. Keyed by content so reinstalling the same
/// bytes at a new path doesn't recompile.
fn load_component(path: &Path) -> Result<Component, String> {
    static CACHE: OnceLock<Mutex<HashMap<(u64, usize), Component>>> = OnceLock::new();
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    let key = (h.finish(), bytes.len());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(c) = cache.lock().unwrap().get(&key) {
        return Ok(c.clone());
    }
    let c = Component::new(engine(), &bytes).map_err(|e| format!("compile {}: {e:#}", path.display()))?;
    cache.lock().unwrap().insert(key, c.clone());
    Ok(c)
}

/// Memory/table caps. Records when the memory cap was hit so the crash
/// reason can say so.
struct Limiter {
    memory_cap: usize,
    hit: Arc<AtomicBool>,
}

impl ResourceLimiter for Limiter {
    fn memory_growing(&mut self, _current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.memory_cap {
            self.hit.store(true, Ordering::SeqCst);
            return Err(wasmtime::format_err!("memory limit exceeded ({} MiB)", self.memory_cap >> 20));
        }
        Ok(true)
    }
    fn table_growing(&mut self, _current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        Ok(desired <= 1_000_000)
    }
    fn instances(&self) -> usize { 64 }
    fn tables(&self) -> usize { 64 }
    fn memories(&self) -> usize { 16 }
}

/// Store data.
struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limiter: Limiter,
    host: PluginHost,
    running: Arc<Running>,
    rt: tokio::runtime::Handle,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> { WasiCtxView { ctx: &mut self.wasi, table: &mut self.table } }
}

impl mmux::plugin::types::Host for State {}

impl mmux::plugin::host::Host for State {
    /// Guest → host: the same permission-gated path as a process plugin's
    /// JSON-RPC request.
    fn call(&mut self, method: String, params: String) -> Result<String, WitError> {
        let params: Json = if params.trim().is_empty() {
            Json::Null
        } else {
            serde_json::from_str(&params)
                .map_err(|e| WitError { code: jsonrpc::INVALID_PARAMS, message: format!("params are not JSON: {e}") })?
        };
        let (host, r) = (self.host.clone(), self.running.clone());
        let slot = {
            let _in_rt = self.rt.enter(); // admit may spawn the abuse stop
            host.admit(&r, &method).map_err(|e| WitError { code: e.code, message: e.message })?
        };
        let out = self.rt.block_on(async move { host.plugin_call(&r, &method, params).await });
        drop(slot);
        match out {
            Ok(v) => Ok(v.to_string()),
            Err(e) => Err(WitError { code: e.code, message: e.message }),
        }
    }

    fn log(&mut self, line: String) {
        tracing::debug!(plugin = %self.running.plugin, "wasm log: {line}");
        if !line.trim().is_empty() {
            *self.running.last_stderr.lock().unwrap() = Some(line);
        }
    }
}

/// Why the current call must stop (shared with the epoch callback).
#[derive(Default)]
struct Guard {
    deadline: Mutex<Option<Instant>>,
    timed_out: AtomicBool,
}

/// Build the WASI context: nothing but clocks/random unless granted.
fn wasi_ctx(grants: &BTreeSet<Permission>, roots: &[std::path::PathBuf], stderr: MemoryOutputPipe) -> Result<WasiCtx, String> {
    let mut b = WasiCtxBuilder::new();
    b.stderr(stderr);
    if grants.contains(&Permission::FsRead) {
        for r in roots {
            let guest = r.to_string_lossy().into_owned();
            b.preopened_dir(r, &guest, FsPerms::ReadOnly).map_err(|e| format!("pre-open {}: {e:#}", r.display()))?;
        }
    }
    if grants.contains(&Permission::Net) {
        b.inherit_network().allow_ip_name_lookup(true).allow_tcp(true).allow_udp(true);
    } else {
        b.allow_tcp(false).allow_udp(false).allow_ip_name_lookup(false);
    }
    Ok(b.build())
}

/// Start a WASM plugin: compile, then hand a fresh [`Running`] to a worker
/// thread that instantiates the component and serves the out queue.
pub(super) async fn start(
    host: &PluginHost,
    s: &Arc<Slot>,
    m: &Manifest,
    dir: &Path,
    grants: &BTreeSet<Permission>,
) -> Result<Arc<Running>, RpcError> {
    let cfg = &host.inner.cfg;
    let path = dir.join(&m.exec[0]);
    let component = tokio::task::spawn_blocking(move || load_component(&path))
        .await
        .map_err(|e| rpc(ErrorCode::Internal, e.to_string()))?
        .map_err(|e| rpc(ErrorCode::Internal, format!("plugin `{}`: {e}", m.name)))?;
    let roots = host.inner.roots.read().unwrap().clone();
    let stderr = MemoryOutputPipe::new(STDERR_CAP);
    let wasi = wasi_ctx(grants, &roots, stderr.clone()).map_err(|e| rpc(ErrorCode::Internal, e))?;
    let memory_cap = m.limits.memory_mb.map(|mb| mb * 1024 * 1024).unwrap_or(cfg.memory_limit_bytes) as usize;
    let kill = Arc::new(AtomicBool::new(false));
    let (r, out_rx, exit_tx) = host.new_running(m, grants, 0, None, Some(kill.clone()));

    let mem_hit = Arc::new(AtomicBool::new(false));
    let state = State {
        wasi,
        table: ResourceTable::new(),
        limiter: Limiter { memory_cap, hit: mem_hit.clone() },
        host: host.clone(),
        running: r.clone(),
        rt: tokio::runtime::Handle::current(),
    };
    let worker = Worker { r: r.clone(), kill, mem_hit, guard: Arc::default(), call_timeout: cfg.rpc_timeout, stderr };
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name(format!("mmux-wasm-{}", m.name))
        .spawn(move || {
            worker.run(component, state, out_rx);
            let _ = done_tx.send(());
        })
        .map_err(|e| rpc(ErrorCode::Internal, format!("spawn wasm worker: {e}")))?;

    // exit watcher: same bookkeeping as a process exit.
    let (h, rr, slot) = (host.clone(), r.clone(), s.clone());
    tokio::spawn(async move {
        let _ = done_rx.await;
        rr.exited.store(true, Ordering::SeqCst);
        rr.fail_pending();
        let _ = exit_tx.send(true);
        h.on_exit(&slot, &rr, None).await;
    });
    Ok(r)
}

struct Worker {
    r: Arc<Running>,
    kill: Arc<AtomicBool>,
    mem_hit: Arc<AtomicBool>,
    guard: Arc<Guard>,
    call_timeout: Duration,
    stderr: MemoryOutputPipe,
}

impl Worker {
    fn run(self, component: Component, state: State, mut out_rx: mpsc::UnboundedReceiver<Out>) {
        let engine = engine();
        let mut store = Store::new(engine, state);
        store.limiter(|s| &mut s.limiter);
        let (kill, guard) = (self.kill.clone(), self.guard.clone());
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(move |_| {
            if kill.load(Ordering::SeqCst) {
                return Ok(UpdateDeadline::Interrupt);
            }
            if guard.deadline.lock().unwrap().is_some_and(|d| Instant::now() >= d) {
                guard.timed_out.store(true, Ordering::SeqCst);
                return Ok(UpdateDeadline::Interrupt);
            }
            Ok(UpdateDeadline::Continue(1))
        });

        let mut linker: Linker<State> = Linker::new(engine);
        let linked = wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .and_then(|_| Plugin::add_to_linker::<State, HasSelf<State>>(&mut linker, |s| s));
        if let Err(e) = linked {
            return self.fail(format!("link: {e:#}"));
        }
        // Instantiation runs guest start code: deadline it too.
        *self.guard.deadline.lock().unwrap() = Some(Instant::now() + self.call_timeout);
        let plugin = Plugin::instantiate(&mut store, &component, &linker);
        *self.guard.deadline.lock().unwrap() = None;
        let plugin = match plugin {
            Ok(p) => p,
            Err(e) => return self.fail(self.trap_reason("instantiate", &e)),
        };

        while let Some(o) = out_rx.blocking_recv() {
            if self.kill.load(Ordering::SeqCst) {
                break;
            }
            let (bytes, is_event) = match o {
                Out::Msg(b) => (b, false),
                Out::Event(b) => (b, true),
                Out::Wake => continue,
            };
            let keep_going = match Message::from_slice(&bytes) {
                Ok(msg) => self.handle(&plugin, &mut store, msg),
                Err(e) => {
                    tracing::warn!("plugin {}: undecodable host message: {e}", self.r.plugin);
                    true
                }
            };
            if is_event {
                self.r.event_done();
            }
            if !keep_going {
                break;
            }
        }
        self.keep_stderr();
    }

    /// Run one host→plugin message. `false` = stop the instance.
    fn handle(&self, plugin: &Plugin, store: &mut Store<State>, msg: Message) -> bool {
        let (id, m, params) = match msg {
            Message::Request { id, method, params } => (Some(id), method, params),
            Message::Notification { method, params } => (None, method, params),
            Message::Response { .. } => return true, // guests never get requests answered this way
        };
        if m == method::SHUTDOWN {
            if let Some(id) = id {
                self.r.resolve(&id, Ok(Json::Null));
            }
            return false;
        }
        let text = params.to_string();
        *self.guard.deadline.lock().unwrap() = Some(Instant::now() + self.call_timeout);
        let out: wasmtime::Result<Result<Json, JsonRpcError>> = match m.as_str() {
            method::INITIALIZE => plugin.call_initialize(&mut *store, &text).map(parse_result),
            method::COMMAND => plugin.call_command(&mut *store, &text).map(parse_result),
            method::VIEW_RENDER => plugin.call_render_view(&mut *store, &text).map(parse_result),
            method::EVENT => {
                let topic = params.get("topic").and_then(Json::as_str).unwrap_or_default().to_owned();
                let data = params.get("data").cloned().unwrap_or(Json::Null).to_string();
                plugin.call_on_event(&mut *store, &topic, &data).map(|()| Ok(Json::Null))
            }
            other => Ok(Err(JsonRpcError::method_not_found(other))),
        };
        *self.guard.deadline.lock().unwrap() = None;
        match out {
            Ok(res) => {
                if let Some(id) = id {
                    self.r.resolve(&id, res);
                }
                true
            }
            Err(e) => {
                // A trapped instance is poisoned: stop it (counted as a crash).
                let what = match params.get("id").and_then(Json::as_str) {
                    Some(target) if m == method::COMMAND || m == method::VIEW_RENDER => format!("{m} {target}"),
                    _ => m.clone(),
                };
                let why = self.trap_reason(&what, &e);
                self.fail(why.clone());
                if let Some(id) = id {
                    self.r.resolve(&id, Err(JsonRpcError::internal(format!("plugin `{}` {why}", self.r.plugin))));
                }
                false
            }
        }
    }

    fn trap_reason(&self, what: &str, e: &wasmtime::Error) -> String {
        if self.mem_hit.load(Ordering::SeqCst) {
            format!("memory limit exceeded during `{what}`")
        } else if self.guard.timed_out.load(Ordering::SeqCst) {
            format!("interrupted: `{what}` ran past its {:?} deadline (epoch)", self.call_timeout)
        } else if self.kill.load(Ordering::SeqCst) {
            format!("interrupted: killed by the host during `{what}`")
        } else {
            format!("trapped in `{what}`: {}", first_line(&format!("{e:#}")))
        }
    }

    /// The instance is unusable: record why and stop taking new work at once
    /// (the next call activates a fresh instance instead of queueing here).
    fn fail(&self, why: String) {
        tracing::warn!("wasm plugin {}: {why}", self.r.plugin);
        self.r.kill_reason.lock().unwrap().get_or_insert(why);
        self.r.exited.store(true, Ordering::SeqCst);
        self.keep_stderr();
    }

    /// Last non-empty stderr line (e.g. a guest panic message) for crash reports.
    fn keep_stderr(&self) {
        let buf = self.stderr.contents();
        let text = String::from_utf8_lossy(&buf);
        if let Some(l) = text.lines().rev().find(|l| !l.trim().is_empty()) {
            *self.r.last_stderr.lock().unwrap() = Some(l.to_owned());
        }
    }
}

fn first_line(s: &str) -> &str { s.lines().next().unwrap_or(s) }

fn parse_result(r: Result<String, WitError>) -> Result<Json, JsonRpcError> {
    match r {
        Ok(s) if s.trim().is_empty() => Ok(Json::Null),
        Ok(s) => serde_json::from_str(&s).map_err(|e| JsonRpcError::invalid_params(format!("plugin returned non-JSON: {e}"))),
        Err(e) => Err(JsonRpcError::new(e.code, e.message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_result_maps_errors() {
        assert_eq!(parse_result(Ok("".into())).unwrap(), Json::Null);
        assert_eq!(parse_result(Ok("{\"a\":1}".into())).unwrap(), json!({"a": 1}));
        assert_eq!(parse_result(Ok("nope".into())).unwrap_err().code, jsonrpc::INVALID_PARAMS);
        let e = parse_result(Err(WitError { code: jsonrpc::PERMISSION_DENIED, message: "x".into() })).unwrap_err();
        assert_eq!(e.code, jsonrpc::PERMISSION_DENIED);
    }
}
