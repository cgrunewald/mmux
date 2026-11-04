//! Boa runtime: one `Context` (one realm) for all mods. h01 provides context construction and the module smoke;
//! h05 adds the View lifecycle, globals and the host-driven event loop.
//!
//! Boa realities every runtime bead must respect:
//! - `Context` is `!Send`: it lives on the single "herdr" thread (see `EngineHandle`).
//! - `ModuleLoader::load_imported_module` is an `async fn` on `Rc<Self>` taking `&RefCell<&mut Context>`.
//! - Promises only settle when the host drains the job queue: `Context::run_jobs()` (default `SimpleJobExecutor`).
//!   Module loading/evaluation and every `await` continuation run there.

use std::path::Path;
use std::rc::Rc;

use boa_engine::builtins::promise::PromiseState;
use boa_engine::{js_string, Context, JsError, JsValue};

use super::loader::MemLoader;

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
            let value = v
                .to_json(&mut ctx)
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
