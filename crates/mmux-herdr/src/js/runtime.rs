//! Boa runtime: one `Context`; a frozen host realm plus one realm per bundle ([`super::realms`]).
//!
//! [`Runtime`] (h05) is the JS host: module graph ([`super::loader::ModLoader`]), View lifecycle per copy,
//! host-driven event loop (timers + promise jobs + fetch completions), globals, storage, hot reload.
//! [`new_context`] / [`eval_module_smoke`] are h01's smoke path (kept for `Engine` until h13 adopts `Runtime`).
//!
//! Boa realities every runtime bead must respect:
//! - `Context` is `!Send`: it lives on the single "herdr" thread (see `EngineHandle`).
//! - `ModuleLoader::load_imported_module` is an `async fn` on `Rc<Self>` taking `&RefCell<&mut Context>`.
//! - Promises only settle when the host drains the job queue (`Context::run_jobs()`); `Runtime` installs
//!   [`super::executor::HostExecutor`] and pumps after every host call and in `tick`.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use boa_engine::builtins::promise::PromiseState;
use boa_engine::object::builtins::JsArray;
use boa_engine::{
    js_string, Context, JsError, JsObject, JsResult, JsString, JsValue, Module, Source,
};

use super::executor::HostExecutor;
use super::host::{self, CopyMeta, HostRef, HostState, LogLine, Origin};
use super::limits::{self as run_limits, Guard, ModLimits};
use super::loader::{MemLoader, ModLoader, NativeModuleBuilder};
use super::storage;
pub use super::timers::CopyId;
use crate::{Diag, Home};

/// Iterations one JS frame may loop before Boa throws an uncatchable limit error (same as mmux-js).
pub const LOOP_BACKSTOP: u64 = mmux_js::LOOP_BACKSTOP;

/// Builds the shared JS context with `loader` as its module loader.
pub fn new_context(loader: Rc<MemLoader>) -> Result<Context, String> {
    Context::builder()
        .module_loader(loader)
        .build()
        .map_err(|e| e.to_string())
}

/// What `eval_module_smoke` observed.
#[derive(Debug, Clone, PartialEq)]
pub struct SmokeReport {
    /// The async call's promise was still pending before the host ran the job queue.
    pub pending_before_jobs: bool,
    /// The promise's fulfilled value.
    pub value: serde_json::Value,
}

const SMOKE_HELPER: &str = r#"
export const twice = (n) => n * 2;
export default class Base { constructor(n) { this.n = n; } get() { return this.n; } }
"#;

const SMOKE_MAIN: &str = r#"
import Base, { twice } from "./helper.js";

class Counter extends Base {
  inc() { this.n += 1; return this; }
}

const cfg = { a: { b: null } };

export async function run() {
  let fallback;
  fallback ??= 20;                                      // 20
  const deep = cfg.a?.b?.c ?? 1;                        // 1
  const missing = cfg.x?.y;                             // undefined
  const doubled = await Promise.resolve(twice(fallback)); // 40, resolved through the job queue
  const c = new Counter(0).inc();
  return { answer: doubled + deep + c.get(), missing: missing === undefined };
}
"#;

fn js_err(ctx: &mut Context, e: JsError) -> String {
    match e.try_native(ctx) {
        Ok(n) => n.to_string(),
        Err(_) => e.to_string(),
    }
}

/// Evaluates a two-file ES module graph (relative import, `class`/`extends`, `?.`, `??`, `??=`, async/await) and
/// returns the value its async export resolves to: `{answer: 42, missing: true}`.
pub fn eval_module_smoke() -> Result<SmokeReport, String> {
    let loader = Rc::new(MemLoader::new());
    loader.insert("/smoke/helper.js", SMOKE_HELPER);
    loader.insert("/smoke/main.js", SMOKE_MAIN);
    let mut ctx = new_context(loader.clone())?;

    let module = loader
        .load(Path::new("/smoke/main.js"), &mut ctx)
        .map_err(|e| js_err(&mut ctx, e))?;
    let evaluated = module.load_link_evaluate(&mut ctx);
    ctx.run_jobs().map_err(|e| js_err(&mut ctx, e))?;
    match evaluated.state() {
        PromiseState::Fulfilled(_) => {}
        PromiseState::Rejected(e) => {
            return Err(format!("module evaluation failed: {}", e.display()))
        }
        PromiseState::Pending => {
            return Err("module evaluation still pending after run_jobs".into())
        }
    }

    let ns = module.namespace(&mut ctx);
    let run = ns
        .get(js_string!("run"), &mut ctx)
        .map_err(|e| js_err(&mut ctx, e))?;
    let run = run.as_callable().ok_or("export `run` is not callable")?;
    let ret = run
        .call(&JsValue::undefined(), &[], &mut ctx)
        .map_err(|e| js_err(&mut ctx, e))?;
    let promise = ret.as_promise().ok_or("`run()` did not return a promise")?;

    let pending_before_jobs = matches!(promise.state(), PromiseState::Pending);
    ctx.run_jobs().map_err(|e| js_err(&mut ctx, e))?;
    match promise.state() {
        PromiseState::Fulfilled(v) => {
            let value = mmux_js::json::to_json(&v, &mut ctx)
                .map_err(|e| js_err(&mut ctx, e))?
                .unwrap_or(serde_json::Value::Null);
            Ok(SmokeReport {
                pending_before_jobs,
                value,
            })
        }
        PromiseState::Rejected(e) => Err(format!("run() rejected: {}", e.display())),
        PromiseState::Pending => Err("run() still pending after run_jobs".into()),
    }
}

// =====================================================================================================
// Runtime (h05)
// =====================================================================================================

const PRELUDE: &str = include_str!("prelude.js");

/// `close(cx)` budget (AG: cleanup has at most 250 ms, then unfinished tasks are cancelled).
pub const CLOSE_BUDGET: Duration = Duration::from_millis(250);
/// Default poll interval of the hot-reload watcher, in host milliseconds.
pub const WATCH_INTERVAL_MS: u64 = 500;
/// Upper bound on timer callbacks fired by one `tick`.
pub const MAX_TIMERS_PER_TICK: usize = 10_000;

struct ModRec {
    entry: PathBuf,
    /// `None` when the last load failed.
    default: Option<JsValue>,
}

struct CopyRec {
    mod_name: String,
    props: serde_json::Value,
    /// `None` when construction failed (after a bad reload).
    view: Option<JsObject>,
}

/// The engine's view of turned-off skins (context data, so the `herdr` module's `layouts()` filters too).
pub type SkinsRef = Rc<RefCell<crate::skins::Watch>>;

/// What turned-off skins hide (empty without a runtime's watch, e.g. a bare check context).
pub fn skins_hidden(ctx: &Context) -> crate::skins::Hidden {
    ctx.get_data::<SkinsRef>()
        .map(|s| s.borrow_mut().hidden().clone())
        .unwrap_or_default()
}

/// The JS host. `!Send`; one per engine thread. See the module docs and `register_native_module`.
pub struct Runtime {
    host: HostRef,
    loader: Rc<ModLoader>,
    executor: Rc<HostExecutor>,
    /// Run limits of every entry into a mod's JS ([`super::limits`]).
    guard: Rc<Guard>,
    rt: JsObject,
    mods: BTreeMap<String, ModRec>,
    copies: BTreeMap<CopyId, CopyRec>,
    next_copy: CopyId,
    watch_interval_ms: u64,
    last_watch_ms: u64,
    /// Skins turned off (`.state/skins.json`): their mods do not open ([`Self::open`]).
    skins: SkinsRef,
    // Last: dropped after every rooted JS value above.
    ctx: Context,
}

fn get(o: &JsObject, k: &str, ctx: &mut Context) -> JsResult<JsValue> {
    o.get(JsString::from(k), ctx)
}

fn call_rt(rt: &JsObject, name: &str, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let f = get(rt, name, ctx)?;
    let f = f
        .as_callable()
        .ok_or_else(|| boa_engine::js_error!(TypeError: "rt.{} missing", name))?;
    f.call(&JsValue::from(rt.clone()), args, ctx)
}

impl Runtime {
    /// A fresh realm over `home` with the prelude installed and `fs/promises` registered.
    pub fn new(home: &Home) -> Result<Self, Diag> {
        let root = home.root().to_path_buf();
        let loader = Rc::new(ModLoader::new(&root));
        let executor = Rc::new(HostExecutor::new());
        let mut ctx = Context::builder()
            .module_loader(loader.clone())
            .job_executor(executor.clone())
            .build()
            .map_err(|e| Diag::error("herdr", format!("boa context: {e}")))?;
        // backstop for a mod that spins (`while (true) {}` in render or a handler): an uncatchable error after this
        // many iterations of one frame, instead of wedging the engine thread for good (docs/fuzzing.md, F5)
        ctx.runtime_limits_mut()
            .set_loop_iteration_limit(LOOP_BACKSTOP);
        // CPU budget + heap cap per entry, native stack guard (docs/fuzzing.md F11-F14)
        let guard = Rc::new(Guard::install(&mut ctx));
        executor.set_guard(guard.clone());
        let host: HostRef = Rc::new(RefCell::new(HostState::new(&root)));
        ctx.insert_data(host.clone());
        ctx.eval(Source::from_bytes(mmux_js::BUILTINS_JS.as_bytes()).with_path(Path::new("mmux:builtins.js")))
            .map_err(|e| Diag::error("mmux:builtins.js", e.to_string()))?;
        super::realms::install(&mut ctx).map_err(|e| Diag::error("mmux:lockdown.js", e.to_string()))?;
        let skins: SkinsRef = Rc::new(RefCell::new(crate::skins::Watch::new(&root)));
        ctx.insert_data(skins.clone());
        let hobj = host::host_object(&mut ctx);
        let rt = (|| -> JsResult<JsObject> {
            let f = ctx.eval(
                Source::from_bytes(PRELUDE.as_bytes()).with_path(Path::new("mmux:prelude.js")),
            )?;
            let f = f
                .as_callable()
                .ok_or_else(|| boa_engine::js_error!(TypeError: "prelude is not a function"))?;
            let rt = f.call(&JsValue::undefined(), &[hobj.into()], &mut ctx)?;
            rt.as_object()
                .ok_or_else(|| boa_engine::js_error!(TypeError: "prelude returned no rt"))
        })()
        .map_err(|e| Diag::error("mmux:prelude.js", e.to_string()))?;
        // shared with every mod realm: frozen at the lockdown before the first mod runs
        for key in ["View", "CxProto", "fs", "buffer", "crypto"] {
            if let Some(o) = get(&rt, key, &mut ctx).ok().and_then(|v| v.as_object()) {
                super::realms::add_root(o, &mut ctx)
                    .map_err(|e| Diag::error("mmux:lockdown.js", e.to_string()))?;
            }
        }

        // Node-style built-ins herdr-app provides (GK:22057-22138): each exports its names plus a default object.
        for (module, key, names) in [
            (
                "fs/promises",
                "fs",
                &[
                    "readdir",
                    "readFile",
                    "exists",
                    "stat",
                    "writeFile",
                    "mkdir",
                    "unlink",
                    "rmdir",
                ][..],
            ),
            ("buffer", "buffer", &["Buffer"][..]),
            (
                "crypto",
                "crypto",
                &["createHash", "randomBytes", "randomUUID", "webcrypto"][..],
            ),
        ] {
            let obj = get(&rt, key, &mut ctx)
                .ok()
                .and_then(|v| v.as_object())
                .ok_or_else(|| Diag::error("mmux:prelude.js", format!("no {key} object")))?;
            let builder: NativeModuleBuilder = Rc::new(move |ctx: &mut Context| {
                let mut out = vec![("default".to_string(), JsValue::from(obj.clone()))];
                for k in names {
                    out.push((k.to_string(), get(&obj, k, ctx)?));
                }
                Ok(out)
            });
            loader.register(module, builder);
        }

        Ok(Runtime {
            host,
            loader,
            executor,
            guard,
            rt,
            mods: BTreeMap::new(),
            copies: BTreeMap::new(),
            next_copy: 0,
            watch_interval_ms: WATCH_INTERVAL_MS,
            last_watch_ms: 0,
            skins,
            ctx,
        })
    }

    // ---------------------------------------------------------------- extension points

    /// Registers a synthetic ES module importable by bare name (`import { x } from "<name>"`).
    ///
    /// `builder(ctx)` runs once, on the first import, and returns `(export name, value)` pairs (`"default"` =
    /// default export). The module is then cached for the life of the runtime, across hot reloads; registering
    /// the same name again replaces it for later imports. Exported functions are ordinary Boa native functions:
    /// inside them, [`current_copy`] / [`copy_props`] / [`copy_mod`] say which view copy is running (also inside
    /// `await` continuations), [`host::host`] reaches the host state, and [`host::report_error`] files a Diag.
    /// h06 registers `gpui-kit` (re-exporting [`Self::view_class`] as `View`) and `gpui-base`; h09 registers `herdr`.
    pub fn register_native_module(
        &mut self,
        name: &str,
        builder: impl Fn(&mut Context) -> JsResult<Vec<(String, JsValue)>> + 'static,
    ) {
        self.loader.register(name, Rc::new(builder));
    }

    /// The base `View` class mods extend (`gpui-kit` must export this exact object as `View`).
    pub fn view_class(&mut self) -> JsObject {
        get(&self.rt, "View", &mut self.ctx)
            .ok()
            .and_then(|v| v.as_object())
            .expect("prelude defines View")
    }

    /// Prototype shared by every `Context`/`AsyncContext`. Later beads may define more methods on it
    /// (`theme`, `open_url`, `bind_keys`, `new`, clipboard…); inside one, call [`check_cx`] on `this` first.
    pub fn cx_prototype(&mut self) -> JsObject {
        get(&self.rt, "CxProto", &mut self.ctx)
            .ok()
            .and_then(|v| v.as_object())
            .expect("prelude defines CxProto")
    }

    /// The context, in the host realm (frozen once a mod loaded). Do not run JS through it directly without [`Self::host_call`] if the code may use a cx.
    pub fn context(&mut self) -> &mut Context {
        &mut self.ctx
    }

    /// Evaluates a script in the realm mod `name` runs in (its bundle's; created if needed). For tests and
    /// diagnostics: a mod's globals live in its own realm, not in [`Self::context`]'s host realm.
    pub fn eval_in_mod(&mut self, name: &str, src: &str) -> JsResult<JsValue> {
        let key = super::realms::key_for(&self.home(), name);
        let Some(realm) = super::realms::realm_for(&key, &mut self.ctx)? else {
            return self.ctx.eval(Source::from_bytes(src.as_bytes()));
        };
        let saved = self.ctx.enter_realm(realm);
        let r = self.ctx.eval(Source::from_bytes(src.as_bytes()));
        self.ctx.enter_realm(saved);
        r
    }

    pub fn loader(&self) -> &Rc<ModLoader> {
        &self.loader
    }

    pub fn home(&self) -> PathBuf {
        self.host.borrow().home.clone()
    }

    /// Hot-reload poll interval in host ms; `0` disables the watcher (explicit [`Self::reload`] still works).
    pub fn set_watch_interval(&mut self, ms: u64) {
        self.watch_interval_ms = ms;
    }

    /// The window's drawable size `window.viewport_size()` reports (logical px).
    pub fn set_viewport(&mut self, w: f32, h: f32) {
        self.host.borrow_mut().viewport = (w, h);
    }

    /// CPU budget and heap cap of one entry into a mod's JS (settings.json `mod_budget_ms` / `mod_memory_mb`).
    pub fn set_limits(&mut self, l: ModLimits) {
        self.guard.set_limits(l);
    }

    pub fn limits(&self) -> ModLimits {
        self.guard.limits()
    }

    /// Mods disabled by the run limits → why (until the next reload).
    pub fn disabled_mods(&self) -> BTreeMap<String, String> {
        self.host.borrow().disabled.clone()
    }

    /// Runs `f` (Rust code that may call into `copy`'s JS, e.g. reading the element tree it returned) as one entry
    /// under the run limits. A stop disables the mod and becomes the error.
    pub fn guarded<R>(&mut self, copy: CopyId, f: impl FnOnce(&mut Context) -> Result<R, Diag>) -> Result<R, Diag> {
        let module = self.host.borrow().copies.get(&copy).map(|c| c.mod_name.clone());
        if let Some(why) = run_limits::disabled(&self.ctx, module.as_deref()) {
            return Err(Diag::error(format!("mods/{}", module.as_deref().unwrap_or("?")), why));
        }
        self.guard.enter();
        let r = f(&mut self.ctx);
        match self.guard.leave() {
            Some(stop) => Err(run_limits::disable(&self.ctx, module.as_deref(), self.guard.reason(stop))),
            None => r,
        }
    }

    /// `fetch` fails at once instead of reaching the network (tests; the app reads `MMUX_HERDR_OFFLINE`).
    pub fn set_offline(&mut self, offline: bool) {
        self.host.borrow_mut().net.offline = offline;
    }

    // ---------------------------------------------------------------- host calls

    /// Runs `f` as one host call on behalf of `copy` (`0` = none): a fresh call id (sync `Context`s from earlier
    /// calls turn stale), the copy as origin, `in_render` as given. Pumps the job queue afterwards. Errors become
    /// Diags (also filed in [`Self::diags`]).
    pub fn host_call<R>(
        &mut self,
        copy: CopyId,
        render: bool,
        f: impl FnOnce(&mut Context, &JsObject) -> JsResult<R>,
    ) -> Result<R, Diag> {
        let module = self.host.borrow().copies.get(&copy).map(|c| c.mod_name.clone());
        if let Some(why) = run_limits::disabled(&self.ctx, module.as_deref()) {
            // a disabled mod's JS does not run (the Diag was filed when it was disabled)
            return Err(Diag::error(format!("mods/{}", module.as_deref().unwrap_or("?")), why));
        }
        let (saved, module) = {
            let mut h = self.host.borrow_mut();
            let module = h.copies.get(&copy).map(|c| c.mod_name.clone());
            h.next_call += 1;
            let saved = (h.call_id, h.origin.clone(), h.in_render);
            h.call_id = h.next_call;
            h.origin = Origin {
                copy,
                module: module.clone(),
            };
            h.in_render = render;
            (saved, module)
        };
        self.guard.enter();
        let r = f(&mut self.ctx, &self.rt);
        let stop = self.guard.leave();
        {
            let mut h = self.host.borrow_mut();
            (h.call_id, h.origin, h.in_render) = saved;
        }
        let r = match stop {
            Some(stop) => Err(run_limits::disable(&self.ctx, module.as_deref(), self.guard.reason(stop))),
            None => r.map_err(|e| self.file_error_in(&e, module.as_deref())),
        };
        self.pump();
        r
    }

    fn file_error(&mut self, e: &JsError) -> Diag {
        let module = self.host.borrow().origin.module.clone();
        self.file_error_in(e, module.as_deref())
    }

    /// An error thrown on behalf of mod `module`: a throw with no location in it (e.g. `view has no render()`,
    /// a parse error Boa reports without a position) is filed under the mod's folder, not under "herdr".
    fn file_error_in(&mut self, e: &JsError, module: Option<&str>) -> Diag {
        if self.guard.stopping() {
            // the run limits stopped this entry: the "disabled" Diag says why when it unwinds
            return Diag::error(format!("mods/{}", module.unwrap_or("?")), "stopped by the run limits");
        }
        let mut d = host::diag_from_error(&mut self.ctx, e)
            .unwrap_or_else(|| Diag::warn("herdr", "stale context"));
        attribute(&mut d, module);
        self.host.borrow_mut().diags.push(d.clone());
        d
    }

    /// Drains the promise job queue (await continuations, module evaluation).
    pub fn pump(&mut self) {
        let _ = self.ctx.run_jobs();
    }

    pub fn pending_jobs(&self) -> usize {
        self.executor.pending()
    }

    // ---------------------------------------------------------------- mods

    /// Loads (or returns the already loaded) mod `<home>/mods/<name>/main.js`: parses its module graph, runs
    /// module top level once. Errors carry file:line.
    pub fn load_mod(&mut self, name: &str) -> Result<(), Diag> {
        if self.mods.get(name).is_some_and(|m| m.default.is_some()) {
            return Ok(());
        }
        let entry = self.home().join("mods").join(name).join("main.js");
        self.load_entry(name, &entry)
    }

    /// Like [`Self::load_mod`] with an explicit entry file (must be inside the home), e.g. shipped `frame/` mods.
    pub fn load_entry(&mut self, name: &str, entry: &Path) -> Result<(), Diag> {
        let entry = super::fs::normalize(entry);
        if let Some(why) = run_limits::disabled(&self.ctx, Some(name)) {
            return Err(Diag::error(format!("mods/{name}"), why));
        }
        // the module's top level (and the jobs it queues) is one entry under the run limits
        self.guard.enter();
        let r = self.eval_entry(name, &entry);
        let r = match self.guard.leave() {
            Some(stop) => Err(run_limits::disable(&self.ctx, Some(name), self.guard.reason(stop))),
            // a job of the module's evaluation was stopped (and disabled the mod)
            None => match run_limits::disabled(&self.ctx, Some(name)) {
                Some(why) => Err(Diag::error(format!("mods/{name}"), why)),
                None => r,
            },
        };
        let default = r.as_ref().ok().cloned();
        self.mods
            .insert(name.to_string(), ModRec { entry, default });
        r.map(|_| ())
    }

    fn eval_entry(&mut self, name: &str, entry: &Path) -> Result<JsValue, Diag> {
        let saved = self.host.borrow().origin.clone();
        host::set_origin(
            &self.ctx,
            Origin {
                copy: 0,
                module: Some(Rc::from(name)),
            },
        );
        let r = (|| {
            // the mod's realm (its bundle's); creating the first one locks the host realm down
            let key = super::realms::key_for(&self.home(), name);
            let realm = super::realms::realm_for(&key, &mut self.ctx)
                .map_err(|e| self.file_error(&e))?
                .unwrap_or_else(|| self.ctx.realm().clone());
            let module: Module = self
                .loader
                .load_file_in(entry, realm, &mut self.ctx)
                .map_err(|e| self.file_error(&e))?;
            let p = module.load_link_evaluate(&mut self.ctx);
            self.pump();
            match p.state() {
                boa_engine::builtins::promise::PromiseState::Fulfilled(_) => {}
                boa_engine::builtins::promise::PromiseState::Rejected(_) if self.guard.stopping() => {
                    return Err(Diag::error(format!("mods/{name}"), "stopped by the run limits"));
                }
                boa_engine::builtins::promise::PromiseState::Rejected(e) => {
                    let home = self.home();
                    let mut d = host::diag_from_value(&mut self.ctx, &e, Some(&home), "")
                        .unwrap_or_else(|| Diag::error(entry.display().to_string(), "load failed"));
                    attribute(&mut d, Some(name));
                    self.host.borrow_mut().diags.push(d.clone());
                    return Err(d);
                }
                boa_engine::builtins::promise::PromiseState::Pending
                    if run_limits::disabled(&self.ctx, Some(name)).is_some() =>
                {
                    return Err(Diag::error(format!("mods/{name}"), "stopped by the run limits"));
                }
                boa_engine::builtins::promise::PromiseState::Pending => {
                    let d = Diag::error(
                        entry.display().to_string(),
                        "module evaluation did not finish (top-level await is not supported)",
                    );
                    self.host.borrow_mut().diags.push(d.clone());
                    return Err(d);
                }
            }
            let ns = module.namespace(&mut self.ctx);
            ns.get(js_string!("default"), &mut self.ctx)
                .map_err(|e| self.file_error(&e))
        })();
        host::set_origin(&self.ctx, saved);
        r
    }

    /// The default export of a loaded mod.
    pub fn mod_default(&self, name: &str) -> Option<JsValue> {
        self.mods.get(name).and_then(|m| m.default.clone())
    }

    /// What turned-off skins hide right now (re-read when `.state/skins.json` or the approvals changed).
    pub fn skins_hidden(&self) -> crate::skins::Hidden {
        self.skins.borrow_mut().hidden().clone()
    }

    pub fn loaded_mods(&self) -> Vec<String> {
        self.mods.keys().cloned().collect()
    }

    // ---------------------------------------------------------------- View lifecycle

    /// Opens one copy of `mod_name` with `props`: loads the mod if needed, `new Default(props)`, then
    /// `init(props, asyncCx)`. The new copy starts dirty (needs a first render).
    pub fn open(&mut self, mod_name: &str, props: serde_json::Value) -> Result<CopyId, Diag> {
        if let Some(skin) = self.skins.borrow_mut().hidden().module(mod_name) {
            return Err(Diag::info(
                format!("mods/{mod_name}"),
                crate::skins::off_message(&format!("mod {mod_name}"), skin),
            ));
        }
        self.load_mod(mod_name)?;
        self.next_copy += 1;
        let copy = self.next_copy;
        self.host.borrow_mut().copies.insert(
            copy,
            CopyMeta {
                mod_name: Rc::from(mod_name),
                scope: storage::scope(mod_name, &props),
                props: props.clone(),
                alive: true,
            },
        );
        self.copies.insert(
            copy,
            CopyRec {
                mod_name: mod_name.to_string(),
                props,
                view: None,
            },
        );
        match self.construct(copy) {
            Ok(()) => Ok(copy),
            Err(d) => {
                self.forget_copy(copy);
                Err(d)
            }
        }
    }

    fn construct(&mut self, copy: CopyId) -> Result<(), Diag> {
        let (mod_name, props) = {
            let c = &self.copies[&copy];
            (c.mod_name.clone(), c.props.clone())
        };
        let class = self
            .mod_default(&mod_name)
            .ok_or_else(|| Diag::error(format!("mods/{mod_name}"), "mod failed to load"))?;
        let view = self.host_call(copy, false, |ctx, rt| {
            let p = JsValue::from_json(&props, ctx)?;
            let v = call_rt(
                rt,
                "construct",
                &[class, p.clone(), JsValue::from(copy as f64)],
                ctx,
            )?;
            call_rt(rt, "init", &[v.clone(), p, JsValue::from(copy as f64)], ctx)?;
            Ok(v.as_object())
        })?;
        if let Some(c) = self.copies.get_mut(&copy) {
            c.view = view;
        }
        self.host.borrow_mut().dirty.insert(copy);
        Ok(())
    }

    /// Calls `render(cx)` (cx valid for this call only; `cx.notify()` throws). Clears the copy's dirty flag.
    /// Returns whatever render returned (h06 turns it into an element tree).
    pub fn render(&mut self, copy: CopyId) -> Result<JsValue, Diag> {
        let view = self.view(copy)?;
        self.host.borrow_mut().dirty.remove(&copy);
        self.host_call(copy, true, |ctx, rt| {
            call_rt(
                rt,
                "render",
                &[view.into(), JsValue::from(copy as f64)],
                ctx,
            )
        })
    }

    /// Calls `f(...args, cx)` with `this = this_arg` as a host call for `copy` (event handlers: h08).
    pub fn call(
        &mut self,
        copy: CopyId,
        f: &JsValue,
        this_arg: &JsValue,
        args: &[JsValue],
    ) -> Result<JsValue, Diag> {
        let f = f.clone();
        let this_arg = this_arg.clone();
        let args = args.to_vec();
        self.host_call(copy, false, |ctx, rt| {
            let arr = JsArray::from_iter(args, ctx);
            call_rt(
                rt,
                "call",
                &[f, this_arg, arr.into(), JsValue::from(copy as f64)],
                ctx,
            )
        })
    }

    /// The copy's View instance (`None` if unknown or its construction failed).
    pub fn view_object(&self, copy: CopyId) -> Option<JsObject> {
        self.copies.get(&copy).and_then(|c| c.view.clone())
    }

    fn view(&self, copy: CopyId) -> Result<JsObject, Diag> {
        let c = self
            .copies
            .get(&copy)
            .ok_or_else(|| Diag::error("herdr", format!("no view copy {copy}")))?;
        c.view
            .clone()
            .ok_or_else(|| Diag::error(format!("mods/{}", c.mod_name), "view failed to initialize"))
    }

    /// Final `close(cx)` call, awaited for at most [`CLOSE_BUDGET`] (wall clock; host time advances with it so
    /// `cx.sleep` inside close works). Then the copy's timers and tasks die and its `AsyncContext`s go stale.
    pub fn close(&mut self, copy: CopyId) -> Result<(), Diag> {
        if !self.copies.contains_key(&copy) {
            return Ok(());
        }
        let mut result = Ok(());
        if let Ok(view) = self.view(copy) {
            match self.host_call(copy, false, |ctx, rt| {
                call_rt(rt, "close", &[view.into(), JsValue::from(copy as f64)], ctx)
            }) {
                Err(d) => result = Err(d),
                Ok(ret) => {
                    if let Some(p) = ret.as_promise() {
                        let start = Instant::now();
                        let base = self.now_ms();
                        use boa_engine::builtins::promise::PromiseState as S;
                        loop {
                            match p.state() {
                                S::Fulfilled(_) => break,
                                S::Rejected(e) => {
                                    let home = self.home();
                                    if let Some(d) =
                                        host::diag_from_value(&mut self.ctx, &e, Some(&home), "")
                                    {
                                        self.host.borrow_mut().diags.push(d.clone());
                                        result = Err(d);
                                    }
                                    break;
                                }
                                S::Pending => {}
                            }
                            let el = start.elapsed();
                            if el >= CLOSE_BUDGET {
                                let d = Diag::warn(
                                    format!("mods/{}", self.copies[&copy].mod_name),
                                    "close() exceeded 250 ms; unfinished tasks were cancelled",
                                );
                                self.host.borrow_mut().diags.push(d.clone());
                                result = Err(d);
                                break;
                            }
                            // Advance at most to the next due timer, then re-check the promise: a slow
                            // runner's wall-clock jump must not fire timers due after close() resolved.
                            let target = base + el.as_millis() as u64;
                            let next = self.host.borrow().timers.next_due();
                            let to = next.map_or(target, |d| d.max(self.now_ms()).min(target));
                            self.step(to);
                            if to == target {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                    }
                }
            }
        }
        self.forget_copy(copy);
        result
    }

    fn forget_copy(&mut self, copy: CopyId) {
        self.copies.remove(&copy);
        let ids = {
            let mut h = self.host.borrow_mut();
            h.copies.remove(&copy);
            h.dirty.remove(&copy);
            h.timers.remove_where(|t| t.owner == copy)
        };
        self.forget_timers(ids);
    }

    fn forget_timers(&mut self, ids: Vec<u64>) {
        if ids.is_empty() {
            return;
        }
        let arr: Vec<JsValue> = ids.into_iter().map(|i| JsValue::from(i as f64)).collect();
        let rt = self.rt.clone();
        let arr = JsArray::from_iter(arr, &mut self.ctx);
        let _ = call_rt(&rt, "forget", &[arr.into()], &mut self.ctx);
    }

    pub fn copies(&self) -> Vec<CopyId> {
        self.copies.keys().copied().collect()
    }

    pub fn copy_mod(&self, copy: CopyId) -> Option<&str> {
        self.copies.get(&copy).map(|c| c.mod_name.as_str())
    }

    /// Copies that asked for a render (`cx.notify()`, open, reload, [`Self::invalidate_all`]), in id order.
    pub fn take_dirty(&mut self) -> Vec<CopyId> {
        std::mem::take(&mut self.host.borrow_mut().dirty)
            .into_iter()
            .collect()
    }

    pub fn is_dirty(&self, copy: CopyId) -> bool {
        self.host.borrow().dirty.contains(&copy)
    }

    /// Marks every live copy dirty (coarse herdr data invalidation, theme change, `setShared`).
    pub fn invalidate_all(&mut self) {
        let ids: Vec<CopyId> = self.copies.keys().copied().collect();
        self.host.borrow_mut().dirty.extend(ids);
    }

    // ---------------------------------------------------------------- event loop

    pub fn now_ms(&self) -> u64 {
        self.host.borrow().now_ms
    }

    /// Advances host time to `now_ms` (never backwards) and runs: the hot-reload watcher (every
    /// `watch_interval` ms), finished fetches, every timer due by `now_ms` in (due, creation) order with the
    /// job queue drained after each, then the job queue.
    pub fn tick(&mut self, now_ms: u64) {
        let now = now_ms.max(self.now_ms());
        if self.watch_interval_ms > 0
            && now.saturating_sub(self.last_watch_ms) >= self.watch_interval_ms
        {
            self.last_watch_ms = now;
            self.check_reload();
        }
        self.step(now);
    }

    fn step(&mut self, now: u64) {
        {
            let mut h = self.host.borrow_mut();
            h.now_ms = h.now_ms.max(now);
        }
        self.poll_net();
        self.run_timers();
        self.pump();
    }

    fn poll_net(&mut self) {
        let done = self.host.borrow_mut().net.poll();
        for (id, origin, res) in done {
            let (ok, payload) = match res {
                Ok(r) => (
                    true,
                    serde_json::json!({"status": r.status, "url": r.url, "body": r.body}),
                ),
                Err(e) => (false, serde_json::Value::from(e)),
            };
            let copy = if self.host.borrow().alive(origin) {
                origin
            } else {
                0
            };
            let _ = self.host_call(copy, false, |ctx, rt| {
                let p = JsValue::from_json(&payload, ctx)?;
                call_rt(
                    rt,
                    "fetchDone",
                    &[JsValue::from(id as f64), JsValue::from(ok), p],
                    ctx,
                )
            });
        }
    }

    fn run_timers(&mut self) {
        let now = self.now_ms();
        for _ in 0..MAX_TIMERS_PER_TICK {
            let Some(t) = self.host.borrow_mut().timers.pop_due(now) else {
                return;
            };
            let id = t.id;
            let still = self
                .host_call(t.owner, false, |ctx, rt| {
                    call_rt(rt, "fire", &[JsValue::from(id as f64)], ctx).map(|v| v.to_boolean())
                })
                .unwrap_or(false);
            let mut h = self.host.borrow_mut();
            if still && t.repeat && t.build == h.build && h.alive(t.owner) {
                h.timers.rearm(t, now);
            }
        }
        self.host.borrow_mut().diags.push(Diag::warn(
            "herdr",
            format!("more than {MAX_TIMERS_PER_TICK} timers in one tick"),
        ));
    }

    /// When the host should call [`Self::tick`] next (host ms): the earliest timer, soon if a fetch is in flight,
    /// and the next watcher poll. `None` = nothing scheduled.
    pub fn next_wake_ms(&self) -> Option<u64> {
        let h = self.host.borrow();
        let mut wake = h.timers.next_due();
        let mut min = |t: u64| wake = Some(wake.map_or(t, |w| w.min(t)));
        if h.net.in_flight() > 0 {
            min(h.now_ms + 16);
        }
        if self.watch_interval_ms > 0 && !self.mods.is_empty() {
            min(self.last_watch_ms + self.watch_interval_ms);
        }
        wake
    }

    // ---------------------------------------------------------------- hot reload

    /// Watcher poll: reloads when any loaded module file changed on disk. Returns whether it reloaded.
    pub fn check_reload(&mut self) -> bool {
        if self.loader.files_changed() {
            self.reload();
            true
        } else {
            false
        }
    }

    /// New build: every timer of the old build dies now, old `AsyncContext`s throw at next use (so old task loops
    /// end), the module graph is re-read and re-evaluated, and every live copy is re-constructed with its props,
    /// re-`init`ed and marked dirty. Returns the reload's diags.
    pub fn reload(&mut self) -> Vec<Diag> {
        let before = self.host.borrow().diags.len();
        // a reload gives mods disabled by the run limits another chance
        self.host.borrow_mut().disabled.clear();
        let ids = {
            let mut h = self.host.borrow_mut();
            h.build += 1;
            let build = h.build;
            h.timers.remove_where(|t| t.build < build)
        };
        self.forget_timers(ids);
        self.loader.clear_files();
        let mods: Vec<(String, PathBuf)> = self
            .mods
            .iter()
            .map(|(k, m)| (k.clone(), m.entry.clone()))
            .collect();
        for (name, entry) in mods {
            let _ = self.load_entry(&name, &entry);
        }
        let copies: Vec<CopyId> = self.copies.keys().copied().collect();
        for copy in copies {
            if let Some(c) = self.copies.get_mut(&copy) {
                c.view = None;
            }
            let _ = self.construct(copy);
            self.host.borrow_mut().dirty.insert(copy);
        }
        self.host.borrow().diags[before..].to_vec()
    }

    pub fn build(&self) -> u64 {
        self.host.borrow().build
    }

    // ---------------------------------------------------------------- diagnostics / state

    pub fn diags(&self) -> Vec<Diag> {
        self.host.borrow().diags.clone()
    }

    pub fn take_diags(&mut self) -> Vec<Diag> {
        std::mem::take(&mut self.host.borrow_mut().diags)
    }

    /// `console.*` output since the last call.
    pub fn take_logs(&mut self) -> Vec<LogLine> {
        std::mem::take(&mut self.host.borrow_mut().logs)
    }

    /// Focus handle id last `focus()`ed (h08 maps it to the element that `track_focus`es it).
    pub fn focused_handle(&self) -> Option<u64> {
        self.host.borrow().focused
    }

    /// Whether a handler called `cx.stop_propagation()` since the last call (h08 resets per dispatch step).
    pub fn take_stop_propagation(&mut self) -> bool {
        std::mem::take(&mut self.host.borrow_mut().stop_propagation)
    }

    /// Pending timers (all copies).
    pub fn timer_count(&self) -> usize {
        self.host.borrow().timers.len()
    }
}

/// A diag with no location (file "herdr", no line) raised for mod `module` → `mods/<module>`.
fn attribute(d: &mut Diag, module: Option<&str>) {
    if let (Some(m), true) = (module, d.file == "herdr" && d.line.is_none()) {
        d.file = format!("mods/{m}");
    }
}

/// Copy whose code is running in `ctx` (host call or `await` continuation), if any.
pub fn current_copy(ctx: &Context) -> Option<CopyId> {
    let c = host::origin(ctx).copy;
    (c != 0).then_some(c)
}

/// Mod whose code is running (copy's mod, or the mod being evaluated).
pub fn current_mod(ctx: &Context) -> Option<String> {
    host::origin(ctx).module.map(|m| m.to_string())
}

/// `props` the copy was opened with.
pub fn copy_props(ctx: &Context, copy: CopyId) -> Option<serde_json::Value> {
    host::try_host(ctx)?
        .borrow()
        .copies
        .get(&copy)
        .map(|c| c.props.clone())
}

pub fn copy_mod(ctx: &Context, copy: CopyId) -> Option<String> {
    host::try_host(ctx)?
        .borrow()
        .copies
        .get(&copy)
        .map(|c| c.mod_name.to_string())
}

/// Marks `copy` dirty from native code (e.g. h09 `setShared` → all copies: iterate [`live_copies`]).
pub fn mark_dirty(ctx: &Context, copy: CopyId) {
    if let Some(h) = host::try_host(ctx) {
        h.borrow_mut().dirty.insert(copy);
    }
}

pub fn live_copies(ctx: &Context) -> Vec<CopyId> {
    host::try_host(ctx)
        .map(|h| h.borrow().copies.keys().copied().collect())
        .unwrap_or_default()
}

/// Validates a `cx` passed to native code (`this` of a method added to [`Runtime::cx_prototype`], or an
/// argument). Throws the same stale-context error as the built-in methods. Returns the cx's owner copy.
pub fn check_cx(cx: &JsValue, ctx: &mut Context) -> JsResult<CopyId> {
    let proto = cx
        .as_object()
        .ok_or_else(|| boa_engine::js_error!(TypeError: "not a Context"))?;
    // `notify` performs the check; reuse it through a cheap probe: CxProto.spawn is too heavy, so call the
    // hidden checker exposed as `__check` on the prototype.
    let f = proto.get(js_string!("__check"), ctx)?;
    let f = f
        .as_callable()
        .ok_or_else(|| boa_engine::js_error!(TypeError: "not a Context"))?;
    let v = f.call(cx, &[], ctx)?;
    Ok(v.to_number(ctx).map(|n| n as u64).unwrap_or(0))
}
