//! `herdr` module exports (h09): the Boa native functions behind `import { … } from "herdr"`, and the per-frame
//! [`poll`] that settles their async work. State is [`super::ApiState`] in the context's host data.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use boa_engine::object::builtins::JsPromise;
use boa_engine::object::ObjectInitializer;
use boa_engine::{
    js_string, Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue,
    NativeFunction,
};
use serde_json::{json, Value};
use tokio::sync::oneshot::error::TryRecvError;

use super::data::{self, ExecReq};
use super::shared::{self, scan_tree};
use super::{
    commands, ApiRef, OpKind, PendingOp, Settle, Waiter, Watch, HC_TIMEOUT_MS, MAX_WATCHES,
    WATCH_POLL_MS,
};
use crate::js::host;
use crate::js::runtime::{copy_props, current_copy, current_mod};
use crate::js::{CopyId, Runtime};
use crate::types::{Diag, Effect};

type F = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

/// Every export: (name, function, length).
const EXPORTS: &[(&str, F, usize)] = &[
    // live data
    ("machines", machines, 0),
    ("spaces", spaces, 0),
    ("agents", agents, 0),
    ("panes", panes, 0),
    ("terminals", terminals, 0),
    ("terminalRows", stub_null, 3),
    ("focused", focused, 0),
    ("layout", layout, 0),
    ("layoutOptions", layout_options, 0),
    ("layouts", layouts, 0),
    ("commands", commands_fn, 0),
    ("window", window, 0),
    ("placement", placement, 0),
    ("theme", theme, 0),
    ("themes", themes, 0),
    ("fonts", stub_array, 0),
    ("settings", settings, 0),
    ("keys", keys, 0),
    ("updates", updates, 0),
    ("telemetry", stub_null, 0),
    // state
    ("props", props, 0),
    ("shared", shared_fn, 1),
    ("setShared", set_shared, 2),
    ("nextCommand", next_command, 0),
    ("setAgentOrder", set_agent_order, 1),
    // actions / machine / files / UI
    ("run", run, 2),
    ("exec", exec, 3),
    ("hc", hc, 1),
    ("home", home, 0),
    ("appHome", app_home, 0),
    ("checking", checking, 0),
    ("readTextFile", read_text_file, 2),
    ("writeTextFile", write_text_file, 3),
    ("watchFolder", watch_folder, 1),
    ("knownAgents", known_agents, 1),
    ("pickFolder", stub_promise_null, 1),
    ("pickFiles", stub_promise_null, 1),
    ("playSound", play_sound, 1),
    ("openOverlay", open_overlay, 1),
    ("closeOverlay", close_overlay, 1),
    ("notify", notify, 1),
    ("setWindowTitle", set_window_title, 1),
    ("setBadge", set_badge, 1),
    ("presentUpdateNotes", stub_null, 1),
    // frame-only / undocumented (P2 stubs)
    ("feedbackPreview", feedback_preview, 3),
    ("feedbackPasteImage", stub_null, 0),
    ("feedbackPickImages", stub_promise_array, 0),
    ("feedbackAttachImages", stub_array, 1),
    ("feedbackClearImages", stub_null, 0),
    ("sendFeedback", stub_promise_null, 2),
    ("unavailableLayoutOptions", stub_array, 0),
];

/// Names the module exports (tests check every P0/P1 export is here).
pub fn export_names() -> Vec<&'static str> {
    EXPORTS.iter().map(|(n, _, _)| *n).collect()
}

/// The `register_native_module` builder.
pub fn build_exports(ctx: &mut Context) -> JsResult<Vec<(String, JsValue)>> {
    let mut out = Vec::with_capacity(EXPORTS.len() + 1);
    let mut ns = ObjectInitializer::new(ctx);
    for (name, f, len) in EXPORTS {
        ns.function(NativeFunction::from_fn_ptr(*f), JsString::from(*name), *len);
    }
    let ns = ns.build();
    for (name, _, _) in EXPORTS {
        out.push((name.to_string(), ns.get(JsString::from(*name), ctx)?));
    }
    out.push(("default".into(), ns.into()));
    Ok(out)
}

// ---------------------------------------------------------------------------------------------- helpers

fn api(ctx: &Context) -> ApiRef {
    ctx.get_data::<ApiRef>()
        .expect("herdr module used without HerdrApi::install")
        .clone()
}

fn arg(args: &[JsValue], i: usize) -> JsValue {
    args.get(i).cloned().unwrap_or_default()
}

fn opt_str(v: &JsValue) -> Option<String> {
    v.as_string().map(|s| s.to_std_string_escaped())
}

fn req_str(args: &[JsValue], i: usize, what: &str) -> JsResult<String> {
    opt_str(&arg(args, i)).ok_or_else(|| {
        JsNativeError::typ()
            .with_message(format!("{what} must be a string"))
            .into()
    })
}

fn to_json(v: &JsValue, ctx: &mut Context) -> JsResult<Option<Value>> {
    if v.is_undefined() {
        return Ok(None);
    }
    mmux_js::json::to_json(v, ctx)
}

fn json(v: &Value, ctx: &mut Context) -> JsResult<JsValue> {
    JsValue::from_json(v, ctx)
}

fn from_file(ctx: &Context) -> String {
    match current_mod(ctx) {
        Some(m) => format!("mods/{m}"),
        None => "herdr".into(),
    }
}

fn error_obj(msg: &str, ctx: &mut Context) -> JsValue {
    JsNativeError::error()
        .with_message(msg.to_string())
        .into_opaque(ctx)
        .into()
}

fn now_ms(ctx: &Context) -> u64 {
    host::try_host(ctx).map(|h| h.borrow().now_ms).unwrap_or(0)
}

fn resolved(v: &Value, ctx: &mut Context) -> JsResult<JsValue> {
    let v = json(v, ctx)?;
    Ok(JsPromise::resolve(v, ctx)?.into())
}

/// mod-audit: a blocked `exec`/`hc` resolves like a command that could not run (126), so mods that check
/// `code` keep working.
fn denied(why: &str, ctx: &mut Context) -> JsResult<JsValue> {
    resolved(&json!({"code": 126, "stdout": "", "stderr": why}), ctx)
}

fn rejected(msg: &str, ctx: &mut Context) -> JsResult<JsValue> {
    let e = JsError::from_native(JsNativeError::error().with_message(msg.to_string()));
    Ok(JsPromise::reject(e, ctx)?.into())
}

/// `on` option (`string | null | undefined`); `""` = this computer.
fn on_option(opts: &JsValue, ctx: &mut Context) -> JsResult<Option<String>> {
    let Some(o) = opts.as_object() else {
        return Ok(None);
    };
    Ok(opt_str(&o.get(js_string!("on"), ctx)?).filter(|s| !s.is_empty()))
}

// ---------------------------------------------------------------------------------------------- live data

fn snap_list(
    ctx: &mut Context,
    pick: impl FnOnce(&crate::types::DataSnapshot) -> Value,
) -> JsResult<JsValue> {
    let snap = api(ctx).borrow_mut().snapshot();
    json(&pick(&snap), ctx)
}

fn machines(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| {
        if s.machines.is_empty() {
            json!([{"name": null, "layout": "ready"}])
        } else {
            Value::Array(s.machines.clone())
        }
    })
}
fn spaces(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| Value::Array(s.spaces.clone()))
}
fn agents(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| Value::Array(s.agents.clone()))
}
fn panes(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| Value::Array(s.panes.clone()))
}
fn terminals(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| Value::Array(s.terminals.clone()))
}
fn focused(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| s.focused.clone().unwrap_or(Value::Null))
}
fn window(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| s.window.clone())
}
fn updates(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    snap_list(ctx, |s| {
        if s.updates.is_null() {
            data::default_updates()
        } else {
            s.updates.clone()
        }
    })
}

fn layout(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = api(ctx).borrow().layout.clone();
    json(&v, ctx)
}

fn layout_options(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let a = api(ctx);
    let v = {
        let mut s = a.borrow_mut();
        let settings = s.settings_file();
        data::layout_options(s.layout_name.as_deref(), &s.layout, &settings)
    };
    json(&v, ctx)
}

fn layouts(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let mut v = api(ctx).borrow_mut().layouts();
    // a turned-off skin's layouts are not offered (skins)
    let hidden = crate::js::runtime::skins_hidden(ctx);
    v.retain(|l| hidden.layout(l).is_none());
    json(&Value::from(v), ctx)
}

fn commands_fn(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    json(&commands::commands_json(), ctx)
}

fn placement(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let copy = current_copy(ctx).unwrap_or(0);
    let v = api(ctx)
        .borrow()
        .placements
        .get(&copy)
        .cloned()
        .unwrap_or(Value::Null);
    json(&v, ctx)
}

fn theme(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = api(ctx).borrow().theme.clone();
    json(&v, ctx)
}

fn themes(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = api(ctx).borrow().themes.clone();
    json(&v, ctx)
}

fn settings(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let a = api(ctx);
    let v = {
        let mut s = a.borrow_mut();
        let file = s.settings_file();
        let snap = s.snapshot();
        Value::Object(data::settings_json(&file, &s.layout, &snap.settings))
    };
    json(&v, ctx)
}

fn keys(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = api(ctx).borrow_mut().keys_rows();
    json(&Value::Array(v), ctx)
}

// ---------------------------------------------------------------------------------------------- state

fn props(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = current_copy(ctx)
        .and_then(|c| copy_props(ctx, c))
        .unwrap_or(Value::Null);
    json(&v, ctx)
}

fn shared_fn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = req_str(args, 0, "shared(key)")?;
    let v = {
        let a = api(ctx);
        let s = a.borrow();
        match (&*key, &s.layout_name) {
            ("layout", Some(n)) => Some(Value::from(n.as_str())),
            _ => s.shared.get(&key).cloned(),
        }
    };
    match v {
        Some(v) => json(&v, ctx),
        None => Ok(JsValue::undefined()),
    }
}

fn set_shared(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = req_str(args, 0, "setShared(key)")?;
    let value = to_json(&arg(args, 1), ctx)?;
    let a = api(ctx);
    let res = {
        let mut s = a.borrow_mut();
        let r = s.shared.set(&key, value);
        if let Ok(true) = r {
            s.invalidate = true;
        }
        r
    };
    if let Err(e) = res {
        host::push_diag(
            ctx,
            Diag::warn(
                from_file(ctx),
                format!("setShared({key:?}): cannot save shared.json: {e}"),
            ),
        );
    }
    Ok(JsValue::null())
}

fn next_command(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(module) = current_mod(ctx) else {
        return rejected("nextCommand() outside a mod", ctx);
    };
    let a = api(ctx);
    let queued = a
        .borrow_mut()
        .mod_queues
        .get_mut(&module)
        .and_then(|q| q.pop_front());
    if let Some(c) = queued {
        return resolved(&Value::from(c), ctx);
    }
    let (p, resolvers) = JsPromise::new_pending(ctx);
    a.borrow_mut().waiters.push(Waiter {
        copy: current_copy(ctx).unwrap_or(0),
        module,
        resolvers,
    });
    Ok(p.into())
}

fn set_agent_order(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let list = to_json(&arg(args, 0), ctx)?;
    let order: Vec<String> = list
        .as_ref()
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    api(ctx).borrow_mut().agent_order = order;
    Ok(JsValue::null())
}

// ---------------------------------------------------------------------------------------------- actions

fn run(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = req_str(args, 0, "run(name)")?;
    let a_json = to_json(&arg(args, 1), ctx)?.unwrap_or(Value::Null);
    let from = from_file(ctx);
    let d = api(ctx).borrow_mut().dispatch(&name, &a_json, &from);
    if let Some(d) = d {
        host::push_diag(ctx, d);
    }
    Ok(JsValue::null())
}

fn start_op(
    ctx: &mut Context,
    rx: tokio::sync::oneshot::Receiver<crate::types::ExecResult>,
    timeout_ms: u64,
    kind: OpKind,
) -> JsResult<JsValue> {
    let (p, resolvers) = JsPromise::new_pending(ctx);
    let now = now_ms(ctx);
    let copy = current_copy(ctx).unwrap_or(0);
    api(ctx).borrow_mut().pending.push(PendingOp {
        copy,
        rx,
        deadline_ms: now.saturating_add(timeout_ms),
        timeout_ms,
        kind,
        resolvers,
    });
    Ok(p.into())
}

fn exec(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let command = req_str(args, 0, "exec(command)")?;
    if let Err(why) = crate::audit::gate::check(ctx, crate::audit::Kind::Exec) {
        return denied(&why, ctx); // mod-audit
    }
    let argv: Vec<String> = match to_json(&arg(args, 1), ctx)? {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .into_iter()
            .map(|v| match v {
                Value::String(s) => Ok(s),
                other => Ok(other.to_string()),
            })
            .collect::<JsResult<_>>()?,
        Some(_) => {
            return Err(JsNativeError::typ()
                .with_message("exec(command, args): args must be an array of strings")
                .into())
        }
    };
    let opts = arg(args, 2);
    let on = on_option(&opts, ctx)?;
    let (cwd, timeout) = match opts.as_object() {
        Some(o) => {
            let cwd = opt_str(&o.get(js_string!("cwd"), ctx)?);
            let t = o.get(js_string!("timeout"), ctx)?;
            let t = if t.is_undefined() || t.is_null() {
                None
            } else {
                Some(t.to_number(ctx)?)
            };
            (cwd, t)
        }
        None => (None, None),
    };
    let timeout_ms = data::exec_timeout(timeout);
    let req = ExecReq {
        command,
        args: argv,
        cwd,
        on,
        timeout_ms,
    };
    let rx = api(ctx).borrow().data.clone().exec(req);
    start_op(ctx, rx, timeout_ms, OpKind::Exec)
}

fn hc(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let list = to_json(&arg(args, 0), ctx)?;
    let Some(Value::Array(list)) = list else {
        return Err(JsNativeError::typ()
            .with_message("hc(args): args must be an array of strings")
            .into());
    };
    let argv: Vec<String> = list
        .into_iter()
        .map(|v| match v {
            Value::String(s) => s,
            other => other.to_string(),
        })
        .collect();
    if let Err(why) = crate::audit::gate::check(ctx, crate::audit::Kind::Hc) {
        return denied(&why, ctx); // mod-audit
    }
    let rx = api(ctx).borrow().data.clone().hc(argv);
    start_op(ctx, rx, HC_TIMEOUT_MS, OpKind::Exec)
}

fn home(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = api(ctx).borrow().user_home.clone();
    Ok(JsString::from(p.to_string_lossy().as_ref()).into())
}

fn app_home(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = api(ctx).borrow().home.root().to_path_buf();
    Ok(JsString::from(p.to_string_lossy().as_ref()).into())
}

fn checking(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(api(ctx).borrow().checking.into())
}

fn path_arg(args: &[JsValue], i: usize, what: &str, ctx: &Context) -> JsResult<PathBuf> {
    let p = req_str(args, i, what)?;
    let home = api(ctx).borrow().user_home.clone();
    Ok(data::expand_path(&p, &home))
}

fn read_text_file(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = path_arg(args, 0, "readTextFile(path)", ctx)?;
    if let Some(on) = on_option(&arg(args, 1), ctx)? {
        let req = ExecReq {
            command: "cat".into(),
            args: vec![path.to_string_lossy().into_owned()],
            cwd: None,
            on: Some(on),
            timeout_ms: data::EXEC_DEFAULT_TIMEOUT_MS,
        };
        let rx = api(ctx).borrow().data.clone().exec(req);
        return start_op(ctx, rx, data::EXEC_DEFAULT_TIMEOUT_MS, OpKind::ReadRemote);
    }
    match shared::read_text(&path) {
        Ok(Some(t)) => resolved(&Value::from(t), ctx),
        Ok(None) => resolved(&Value::Null, ctx),
        Err(e) => rejected(&e, ctx),
    }
}

fn write_text_file(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = path_arg(args, 0, "writeTextFile(path)", ctx)?;
    let text = req_str(args, 1, "writeTextFile(path, text)")?;
    let expected = arg(args, 2);
    let expected = if expected.is_null() || expected.is_undefined() {
        None
    } else {
        Some(req_str(args, 2, "writeTextFile(path, text, expected)")?)
    };
    if let Err(why) = crate::audit::gate::check(ctx, crate::audit::Kind::FsWrite) {
        return rejected(&why, ctx); // mod-audit
    }
    match shared::write_text_cas(&path, &text, expected.as_deref()) {
        Ok(()) => resolved(&Value::Null, ctx),
        Err(e) => rejected(&e, ctx),
    }
}

fn watch_folder(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let root = path_arg(args, 0, "watchFolder(path)", ctx)?;
    let Some((state, truncated)) = scan_tree(&root) else {
        return rejected(
            &format!("watchFolder: {} is not a folder", root.display()),
            ctx,
        );
    };
    let (p, resolvers) = JsPromise::new_pending(ctx);
    let a = api(ctx);
    let id = {
        let mut s = a.borrow_mut();
        s.next_id += 1;
        let id = s.next_id;
        while s.watches.len() >= MAX_WATCHES {
            let old = s.watches.remove(0);
            s.ready
                .push((old.copy, old.resolvers, Settle::Resolve(json!([]))));
        }
        s.watches.push(Watch {
            id,
            copy: current_copy(ctx).unwrap_or(0),
            root,
            state,
            truncated,
            resolvers,
        });
        id
    };
    let cancel = NativeFunction::from_copy_closure(move |_, _, ctx| {
        let w = {
            let a = api(ctx);
            let mut s = a.borrow_mut();
            s.watches
                .iter()
                .position(|w| w.id == id)
                .map(|i| s.watches.remove(i))
        };
        if let Some(w) = w {
            let empty = json(&json!([]), ctx)?;
            w.resolvers
                .resolve
                .call(&JsValue::undefined(), &[empty], ctx)?;
        }
        Ok(JsValue::undefined())
    })
    .to_js_function(ctx.realm());
    let po: JsObject = p.into();
    po.set(js_string!("cancel"), cancel, false, ctx)?;
    Ok(po.into())
}

fn known_agents(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let machine = on_option(&arg(args, 0), ctx)?;
    let now = now_ms(ctx);
    let a = api(ctx);
    let (cached, rows) = {
        let mut s = a.borrow_mut();
        let cached = s
            .known_agents
            .get(&machine)
            .filter(|(t, _)| now.saturating_sub(*t) < data::KNOWN_AGENTS_TTL_MS)
            .map(|(_, v)| v.clone());
        (cached, data::startable_programs(&s.programs()))
    };
    if let Some(v) = cached {
        return resolved(&v, ctx);
    }
    if rows.is_empty() {
        return resolved(&json!([]), ctx);
    }
    let cmds: Vec<String> = rows
        .iter()
        .filter_map(|(_, _, r)| r.first().cloned())
        .collect();
    let req = ExecReq {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), data::which_script(&cmds)],
        cwd: None,
        on: machine.clone(),
        timeout_ms: data::EXEC_DEFAULT_TIMEOUT_MS,
    };
    let rx = a.borrow().data.clone().exec(req);
    start_op(
        ctx,
        rx,
        data::EXEC_DEFAULT_TIMEOUT_MS,
        OpKind::KnownAgents { machine, rows },
    )
}

fn play_sound(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sound = req_str(args, 0, "playSound(sound)")?;
    let a = api(ctx);
    let mut s = a.borrow_mut();
    let path = match sound.as_str() {
        "done" | "blocked" => {
            let file = s.settings_file();
            file.get("sounds")
                .and_then(|v| v.get(&sound))
                .and_then(Value::as_str)
                .map(|p| s.home.root().join(p))
                .unwrap_or_else(|| PathBuf::from(&sound))
        }
        p if Path::new(p).is_absolute() => PathBuf::from(p),
        p => s.home.root().join(p),
    };
    s.effects.push(Effect::PlaySound(path));
    Ok(JsValue::null())
}

fn open_overlay(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let spec = to_json(&arg(args, 0), ctx)?.unwrap_or(Value::Null);
    if !spec.is_object() || (spec.get("mod").is_none() && spec.get("layout").is_none()) {
        return Err(JsNativeError::typ()
            .with_message("openOverlay(spec): spec needs `mod` or `layout`")
            .into());
    }
    let opener = current_mod(ctx);
    let a = api(ctx);
    let id = {
        let mut s = a.borrow_mut();
        let id = s.next_id("overlay");
        s.ui.push(super::UiRequest::OpenOverlay {
            id: id.clone(),
            spec,
            opener,
        });
        id
    };
    Ok(JsString::from(id.as_str()).into())
}

fn close_overlay(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    // Mods call closeOverlay(props().overlay) even when not opened as one: ignore non-strings.
    if let Some(id) = opt_str(&arg(args, 0)) {
        api(ctx)
            .borrow_mut()
            .ui
            .push(super::UiRequest::CloseOverlay { id });
    }
    Ok(JsValue::null())
}

fn notify(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let note = to_json(&arg(args, 0), ctx)?.unwrap_or(Value::Null);
    if note.get("title").and_then(Value::as_str).is_none() {
        return Err(JsNativeError::typ()
            .with_message("notify(n): n.title must be a string")
            .into());
    }
    let a = api(ctx);
    let id = {
        let mut s = a.borrow_mut();
        let id = s.next_id("notify");
        s.ui.push(super::UiRequest::Notify {
            id: id.clone(),
            note,
        });
        id
    };
    Ok(JsString::from(id.as_str()).into())
}

fn set_window_title(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = opt_str(&arg(args, 0));
    api(ctx).borrow_mut().effects.push(Effect::SetTitle(t));
    Ok(JsValue::null())
}

fn set_badge(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = opt_str(&arg(args, 0)).filter(|s| !s.is_empty());
    api(ctx).borrow_mut().effects.push(Effect::SetBadge(t));
    Ok(JsValue::null())
}

// ---------------------------------------------------------------------------------------------- P2 stubs

fn stub_null(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::null())
}
fn stub_array(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    json(&json!([]), ctx)
}
fn stub_promise_null(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    resolved(&Value::Null, ctx)
}
fn stub_promise_array(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    resolved(&json!([]), ctx)
}
fn feedback_preview(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    json(&json!({"body": null, "available": false}), ctx)
}

// ---------------------------------------------------------------------------------------------- poll

fn settle(
    rt: &mut Runtime,
    copy: CopyId,
    f: boa_engine::builtins::promise::ResolvingFunctions,
    s: Settle,
) {
    let alive = copy == 0 || rt.copies().contains(&copy);
    if !alive {
        return; // closing a copy cancels its pending calls
    }
    let _ = rt.host_call(copy, false, |ctx, _| {
        match s {
            Settle::Resolve(v) => {
                let v = JsValue::from_json(&v, ctx)?;
                f.resolve.call(&JsValue::undefined(), &[v], ctx)?;
            }
            Settle::Reject(m) => {
                let e = error_obj(&m, ctx);
                f.reject.call(&JsValue::undefined(), &[e], ctx)?;
            }
        }
        Ok(())
    });
}

/// See [`super::HerdrApi::poll`].
pub fn poll(state: &ApiRef, rt: &mut Runtime) {
    let now = rt.now_ms();
    let live: std::collections::HashSet<CopyId> = rt.copies().into_iter().collect();
    let alive = |c: CopyId| c == 0 || live.contains(&c);

    // 1. async calls
    let mut done: Vec<(
        CopyId,
        boa_engine::builtins::promise::ResolvingFunctions,
        Settle,
    )> = Vec::new();
    {
        let mut s = state.borrow_mut();
        let ops = std::mem::take(&mut s.pending);
        for mut op in ops {
            if !alive(op.copy) {
                continue;
            }
            let outcome = match op.rx.try_recv() {
                Ok(r) => Some(Ok(r)),
                Err(TryRecvError::Closed) => Some(Err(
                    "could not start (the bridge dropped the call)".to_string(),
                )),
                Err(TryRecvError::Empty) if now >= op.deadline_ms => {
                    Some(Err(format!("timed out after {} ms", op.timeout_ms)))
                }
                Err(TryRecvError::Empty) => None,
            };
            let Some(outcome) = outcome else {
                s.pending.push(op);
                continue;
            };
            let settle = match (outcome, &op.kind) {
                (Err(e), _) => Settle::Reject(e),
                (Ok(r), OpKind::Exec) => Settle::Resolve(data::exec_result_json(r)),
                (Ok(r), OpKind::ReadRemote) => {
                    if r.code != 0 {
                        Settle::Resolve(Value::Null)
                    } else if r.stdout.len() as u64 > shared::READ_CAP {
                        Settle::Reject("larger than 1 MiB".into())
                    } else {
                        Settle::Resolve(Value::from(r.stdout))
                    }
                }
                (Ok(r), OpKind::KnownAgents { machine, rows }) => {
                    if r.code != 0 {
                        Settle::Reject(format!(
                            "knownAgents: check failed ({}): {}",
                            r.code,
                            r.stderr.trim()
                        ))
                    } else {
                        let v = data::known_agents_json(rows, &r.stdout);
                        s.known_agents.insert(machine.clone(), (now, v.clone()));
                        Settle::Resolve(v)
                    }
                }
            };
            done.push((op.copy, op.resolvers, settle));
        }
        // 2. mod-command deliveries and released watches
        done.append(&mut s.ready);
        s.waiters.retain(|w| alive(w.copy));
    }

    // 3. watched folders + the home's files, every WATCH_POLL_MS
    let due = {
        let s = state.borrow();
        s.last_watch_ms
            .is_none_or(|t| now.saturating_sub(t) >= WATCH_POLL_MS)
    };
    if due {
        let mut s = state.borrow_mut();
        s.last_watch_ms = Some(now);
        let watches = std::mem::take(&mut s.watches);
        for mut w in watches {
            if !alive(w.copy) {
                continue;
            }
            let changed = match scan_tree(&w.root) {
                None => vec![w.root.clone()],
                Some((new, truncated)) => {
                    let mut d = shared::diff_trees(&w.root, &w.state, &new);
                    if (truncated || w.truncated) && !d.is_empty() {
                        d = vec![w.root.clone()];
                    }
                    w.state = new;
                    w.truncated = truncated;
                    d
                }
            };
            if changed.is_empty() {
                s.watches.push(w);
            } else {
                let paths: Vec<Value> = changed
                    .iter()
                    .map(|p| Value::from(p.to_string_lossy().into_owned()))
                    .collect();
                done.push((w.copy, w.resolvers, Settle::Resolve(Value::Array(paths))));
            }
        }
        let fp = s.file_fingerprint();
        if s.files.fp.as_ref() != Some(&fp) {
            let first = s.files.fp.is_none();
            s.files = super::FileCache {
                fp: Some(fp),
                ..Default::default()
            };
            s.known_agents.clear();
            if !first {
                s.invalidate = true;
            }
        }
    }

    for (copy, f, st) in done {
        settle(rt, copy, f, st);
    }

    // 4. live data, then one coalesced invalidation
    let invalidate = {
        let mut s = state.borrow_mut();
        if s.data_dirty || !s.have_snap {
            let snap = s.data.snapshot();
            if !s.have_snap || snap.generation != s.snap.generation {
                s.invalidate |= s.have_snap;
                s.snap = Rc::new(snap);
            }
            s.have_snap = true;
            s.data_dirty = false;
        }
        std::mem::take(&mut s.invalidate)
    };
    if invalidate {
        rt.invalidate_all();
    }
}
