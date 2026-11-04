//! JS semantics our mods rely on that Boa got wrong. Each case runs through `js::Runtime` (module code, strict,
//! View methods, host calls), plus one raw `boa_engine::Context` check (sloppy script code).
//!
//! `this` in an arrow nested in another arrow: Boa 0.22.0 gave `undefined`; fixed by the vendored boa_ast patch
//! (third_party/boa/PATCHES.md). Mods do `rows.map(r => div().on_click(() => this.x()))` everywhere.

use std::path::Path;

use boa_engine::{js_string, Context, JsValue, Source};
use mmux_herdr::js::runtime::Runtime;
use mmux_herdr::{Diag, Home};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, src: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

fn runtime(home: &TempDir) -> Runtime {
    let mut rt = Runtime::new(&Home::new(home.path())).expect("runtime builds");
    rt.set_watch_interval(0);
    let view = rt.view_class();
    rt.register_native_module("gpui-kit", move |_ctx| {
        Ok(vec![("View".to_string(), JsValue::from(view.clone()))])
    });
    rt
}

fn no_errors(rt: &Runtime) {
    let errs: Vec<Diag> = rt.diags().into_iter().filter(|d| d.is_error()).collect();
    assert!(errs.is_empty(), "unexpected diags: {errs:?}");
}

fn render_json(rt: &mut Runtime, copy: u64) -> serde_json::Value {
    let v = rt.render(copy).unwrap_or_else(|d| panic!("render: {d}"));
    let s = v
        .as_string()
        .unwrap_or_else(|| panic!("render returned {}", v.display()))
        .to_std_string_escaped();
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("{e}: {s}"))
}

/// Every case is `[name, got]`; all must equal 1 (or `true`).
const MOD: &str = r#"import { View } from "gpui-kit";

const top = [0].map(a => [0].map(b => this))[0][0];          // module code: `this` is undefined
const obj = { s: 1, r() { return (i => () => this.s)(0); } };

class Base { constructor() { this.s = 1; } }
class Derived extends Base {
  constructor() { super(); this.fromCtor = (i => () => this.s)(0)(); }
  field = (i => () => this.s)(0)();
  static t = 1;
  static { Derived.fromStatic = (i => () => this.t)(0)(); }
  get g() { return (i => () => this.s)(0)(); }
  *gen() { yield (i => () => this.s)(0)(); }
}

function plain() { return (i => () => this.s)(0)(); }
function args() { return (i => () => arguments[0])(0)(); }
function Ctor() { this.v = (i => () => new.target === Ctor)(0)(); }

export default class Sem extends View {
  constructor(props) { super(props); this.s = 1; this.hits = []; this.late = null; this.before = null; }

  init(props, cx) { this.load(); }

  async load() {
    this.before = (i => () => this.s)(0)();
    await null;
    this.late = [0].map(a => [0].map(b => this.s))[0][0];
  }

  hit(r) { this.hits.push(r); }

  handlers() { return [1, 2].map(r => () => this.hit(r)); }

  render(cx) {
    const d = new Derived();
    const cases = [
      ["single", (() => this.s)()],
      ["nested", (i => () => this.s)(0)()],
      ["nested_called_later", obj.r()()],
      ["triple", (() => () => () => this.s)()()()],
      ["map_in_map", [0].map(r => [0].map(c => this.s))[0][0]],
      ["captures_param_too", (i => () => this.s + i)(0)()],
      ["inner_regular_fn_own_this", (() => function () { return (() => () => this.s)()(); })().call({ s: 1 })],
      ["plain_fn_call", plain.call({ s: 1 })],
      ["arguments", args(1)],
      ["new_target", new Ctor().v],
      ["class_ctor_after_super", d.fromCtor],
      ["class_field", d.field],
      ["class_static_block", Derived.fromStatic],
      ["getter", d.g],
      ["generator", d.gen().next().value],
      ["async_before_await", this.before],
      ["async_after_await", this.late],
      ["module_top_level_undefined", top === undefined],
    ];
    return JSON.stringify(cases);
  }
}
"#;

#[test]
fn this_in_nested_arrows_through_runtime() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/sem/main.js", MOD);
    let mut rt = runtime(&home);
    let copy = rt.open("sem", serde_json::json!({})).expect("open");
    rt.pump();
    let cases = render_json(&mut rt, copy);
    let mut bad = Vec::new();
    for c in cases.as_array().unwrap() {
        let (name, got) = (c[0].as_str().unwrap(), &c[1]);
        if got != &serde_json::json!(1) && got != &serde_json::json!(true) {
            bad.push(format!("{name} = {got}"));
        }
    }
    assert!(bad.is_empty(), "wrong `this`: {bad:?}");
    no_errors(&rt);
}

/// The h08 pattern: handlers built by `rows.map(r => () => this.x(r))`, called later as host calls.
#[test]
fn handlers_built_in_map_keep_this_when_called_later() {
    let home = TempDir::new().unwrap();
    write(home.path(), "mods/sem/main.js", MOD);
    let mut rt = runtime(&home);
    let copy = rt.open("sem", serde_json::json!({})).expect("open");
    let view: JsValue = rt.view_object(copy).expect("view").into();
    let obj = view.as_object().unwrap().clone();
    let make = obj.get(js_string!("handlers"), rt.context()).unwrap();
    let handlers = rt.call(copy, &make, &view, &[]).expect("handlers()");
    let handlers = handlers.as_object().unwrap().clone();
    for i in [1u32, 0] {
        let h = handlers.get(i, rt.context()).unwrap();
        rt.call(copy, &h, &JsValue::undefined(), &[])
            .unwrap_or_else(|d| panic!("handler {i}: {d}"));
    }
    let hits = obj.get(js_string!("hits"), rt.context()).unwrap();
    let hits = hits.to_json(rt.context()).unwrap().unwrap();
    assert_eq!(hits, serde_json::json!([2, 1]));
    no_errors(&rt);
}

/// Sloppy script code in a plain Context (no Runtime): the original repro from h08.
#[test]
fn raw_boa_context_original_repro() {
    let mut ctx = Context::default();
    let eval = |ctx: &mut Context, src: &str| {
        ctx.eval(Source::from_bytes(src))
            .unwrap()
            .display()
            .to_string()
    };
    assert_eq!(
        eval(
            &mut ctx,
            "({s:1, r(){ return (i => () => this.s)(0) }}).r()()"
        ),
        "1"
    );
    assert_eq!(
        eval(
            &mut ctx,
            "(function(){ return (i => () => this.s)(0)() }).call({s:1})"
        ),
        "1"
    );
    assert_eq!(
        eval(&mut ctx, "globalThis.s = 2; (i => () => this.s)(0)()"),
        "2"
    );
}
