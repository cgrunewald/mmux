//! Host state shared by the runtime and its native functions. Lives in the Boa context's host data as
//! [`HostRef`] (`Rc<RefCell<HostState>>`), so any native function (including ones h06/h09 register) can reach it
//! with [`host`]. Rule: never hold a borrow while calling back into JS.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{
    js_error, js_string, Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue,
    NativeFunction,
};

use super::fs as jsfs;
use super::net::{FetchReq, Net};
use super::storage::{self, Kind, StorageStore};
use super::timers::{CopyId, TimerQueue};
use crate::{Diag, Level};

/// Who is running: the view copy (`0` = none) and the mod whose code it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub copy: CopyId,
    pub module: Option<Rc<str>>,
}

/// Per-copy facts the host needs without touching JS.
#[derive(Debug, Clone)]
pub struct CopyMeta {
    pub mod_name: Rc<str>,
    pub props: serde_json::Value,
    pub scope: String,
    pub alive: bool,
}

/// One `console.*` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: Level,
    pub msg: String,
    pub module: Option<String>,
}

pub struct HostState {
    pub home: PathBuf,
    pub now_ms: u64,
    pub build: u64,
    /// Id of the host call now running (`0` = none). A sync `Context` is valid only while this equals its id.
    pub call_id: u64,
    pub next_call: u64,
    pub origin: Origin,
    pub in_render: bool,
    pub timers: TimerQueue,
    pub copies: HashMap<CopyId, CopyMeta>,
    pub dirty: BTreeSet<CopyId>,
    pub diags: Vec<Diag>,
    pub logs: Vec<LogLine>,
    pub storage: StorageStore,
    pub net: Net,
    pub next_focus: u64,
    pub focused: Option<u64>,
    pub stop_propagation: bool,
    pub env: Vec<(String, String)>,
    /// The window's drawable size in logical px (`window.viewport_size()`), set by the engine on resize.
    pub viewport: (f32, f32),
    /// Mods stopped by the run limits (over `mod_budget_ms` / `mod_memory_mb`) → why. Their JS no longer runs
    /// (renders, handlers, timers, queued jobs) until the next reload.
    pub disabled: std::collections::BTreeMap<String, String>,
}

pub type HostRef = Rc<RefCell<HostState>>;

impl HostState {
    pub fn new(home: &Path) -> Self {
        HostState {
            home: home.to_path_buf(),
            now_ms: 0,
            build: 1,
            call_id: 0,
            next_call: 0,
            origin: Origin::default(),
            in_render: false,
            timers: TimerQueue::new(),
            copies: HashMap::new(),
            dirty: BTreeSet::new(),
            diags: Vec::new(),
            logs: Vec::new(),
            storage: StorageStore::new(home.join(".state").join("storage")),
            net: Net::new(),
            next_focus: 0,
            focused: None,
            stop_propagation: false,
            env: std::env::vars().collect(),
            viewport: (0.0, 0.0),
            disabled: Default::default(),
        }
    }

    /// The storage scope of the running code: its copy's, else its mod's with `null` props.
    pub fn storage_scope(&self) -> String {
        if let Some(c) = self.copies.get(&self.origin.copy) {
            return c.scope.clone();
        }
        match &self.origin.module {
            Some(m) => storage::scope(m, &serde_json::Value::Null),
            None => "_global".into(),
        }
    }

    pub fn alive(&self, copy: CopyId) -> bool {
        copy == 0 || self.copies.get(&copy).is_some_and(|c| c.alive)
    }
}

/// The host state of `ctx`. Panics if the context was not built by `Runtime`.
pub fn host(ctx: &Context) -> HostRef {
    ctx.get_data::<HostRef>()
        .expect("context built by js::runtime::Runtime")
        .clone()
}

pub fn try_host(ctx: &Context) -> Option<HostRef> {
    ctx.get_data::<HostRef>().cloned()
}

pub fn origin(ctx: &Context) -> Origin {
    try_host(ctx)
        .and_then(|h| h.try_borrow().ok().map(|h| h.origin.clone()))
        .unwrap_or_default()
}

pub fn set_origin(ctx: &Context, o: Origin) {
    if let Some(h) = try_host(ctx) {
        h.borrow_mut().origin = o;
    }
}

pub fn push_diag(ctx: &Context, d: Diag) {
    match try_host(ctx) {
        Some(h) => h.borrow_mut().diags.push(d),
        None => tracing::warn!("{d}"),
    }
}

/// Reports a JS error as a `Diag` (file:line from its stack). Errors marked stale by a dead `AsyncContext`
/// (`e.mmuxStale === true`) are dropped: that is how old tasks end after a reload or close.
pub fn report_error(ctx: &mut Context, err: &JsError) {
    if let Some(d) = diag_from_error(ctx, err) {
        push_diag(ctx, d);
    }
}

/// `None` for stale-context errors (expected task deaths).
pub fn diag_from_error(ctx: &mut Context, err: &JsError) -> Option<Diag> {
    let home = try_host(ctx).map(|h| h.borrow().home.clone());
    let value = err.clone().into_opaque(ctx).unwrap_or_default();
    diag_from_value(ctx, &value, home.as_deref(), &err.to_string())
}

fn str_prop(ctx: &mut Context, o: &JsObject, k: &str) -> Option<String> {
    let v = o.get(JsString::from(k), ctx).ok()?;
    if v.is_undefined() || v.is_null() {
        return None;
    }
    v.to_string(ctx).ok().map(|s| s.to_std_string_escaped())
}

/// Builds a Diag from a thrown value. `fallback` (e.g. the Rust `Display` of the error, which carries Boa's
/// backtrace) is searched for a location when the value has none.
pub fn diag_from_value(
    ctx: &mut Context,
    value: &JsValue,
    home: Option<&Path>,
    fallback: &str,
) -> Option<Diag> {
    let mut msg = value.display().to_string();
    let mut stack = String::new();
    if let Some(o) = value.as_object() {
        if o.get(js_string!("mmuxStale"), ctx)
            .map(|v| v.to_boolean())
            .unwrap_or(false)
        {
            return None;
        }
        let name = str_prop(ctx, &o, "name");
        let message = str_prop(ctx, &o, "message");
        if name.is_some() || message.is_some() {
            msg = match (name, message) {
                (Some(n), Some(m)) if !m.is_empty() => format!("{n}: {m}"),
                (Some(n), _) => n,
                (None, Some(m)) => m,
                (None, None) => unreachable!(),
            };
        }
        stack = str_prop(ctx, &o, "stack").unwrap_or_default();
    }
    let loc = find_location(&stack)
        .or_else(|| find_location(fallback))
        .or_else(|| find_location(&msg));
    let (file, line) = match loc {
        Some((f, l)) => (display_path(&f, home), Some(l)),
        None => ("herdr".to_string(), None),
    };
    // Strip a trailing " at path:line:col" Boa appends to messages, keep the text.
    let mut d = Diag::error(file, msg.lines().next().unwrap_or("").trim().to_string());
    d.line = line;
    Some(d)
}

fn display_path(p: &str, home: Option<&Path>) -> String {
    if let Some(h) = home {
        if let Ok(r) = Path::new(p).strip_prefix(h) {
            return r.display().to_string();
        }
        if let Ok(hc) = std::fs::canonicalize(h) {
            if let Ok(r) = Path::new(p).strip_prefix(hc) {
                return r.display().to_string();
            }
        }
    }
    p.to_string()
}

/// First `<file>.js:<line>[:<col>]` (or `.mjs`) in `text` whose file is a real path (not the prelude or a
/// native module).
pub fn find_location(text: &str) -> Option<(String, u32)> {
    for (i, _) in text.match_indices(".js:") {
        let end = i + 3;
        let start = text[..end]
            .rfind(|c: char| c.is_whitespace() || c == '(' || c == '@' || c == '"' || c == '\'')
            .map(|s| s + 1)
            .unwrap_or(0);
        let file = &text[start..end];
        if file.starts_with("native:") || file.starts_with("mmux:") || file.is_empty() {
            continue;
        }
        let digits: String = text[end + 1..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(line) = digits.parse::<u32>() {
            return Some((file.to_string(), line));
        }
    }
    None
}

// ---------- native functions on the private `host` object handed to the prelude ----------

fn arg(args: &[JsValue], i: usize) -> JsValue {
    args.get(i).cloned().unwrap_or_default()
}

fn arg_u64(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<u64> {
    let n = arg(args, i).to_number(ctx)?;
    Ok(if n.is_finite() && n > 0.0 {
        n as u64
    } else {
        0
    })
}

fn arg_str(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<String> {
    Ok(arg(args, i).to_string(ctx)?.to_std_string_escaped())
}

fn type_err(msg: impl Into<String>) -> JsError {
    JsNativeError::typ().with_message(msg.into()).into()
}

fn kind(args: &[JsValue], ctx: &mut Context) -> JsResult<Kind> {
    Ok(if arg_str(args, 0, ctx)? == "session" {
        Kind::Session
    } else {
        Kind::Local
    })
}

fn h_now(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().now_ms as f64))
}
fn h_call(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().call_id as f64))
}
fn h_build(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().build as f64))
}
fn h_copy(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().origin.copy as f64))
}
fn h_alive(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let c = arg_u64(args, 0, ctx)?;
    Ok(JsValue::from(host(ctx).borrow().alive(c)))
}
fn h_in_render(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().in_render))
}
fn h_timer_add(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let owner = arg_u64(args, 0, ctx)?;
    let ms = arg_u64(args, 1, ctx)?;
    let repeat = arg(args, 2).to_boolean();
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let (now, build) = (h.now_ms, h.build);
    Ok(JsValue::from(
        h.timers.add(now, ms, repeat, owner, build) as f64
    ))
}
fn h_timer_cancel(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_u64(args, 0, ctx)?;
    Ok(JsValue::from(host(ctx).borrow_mut().timers.cancel(id)))
}
fn h_notify(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let c = arg_u64(args, 0, ctx)?;
    if c != 0 {
        host(ctx).borrow_mut().dirty.insert(c);
    }
    Ok(JsValue::undefined())
}
fn h_stop(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    host(ctx).borrow_mut().stop_propagation = arg(args, 0).to_boolean();
    Ok(JsValue::undefined())
}
fn h_focus_new(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let h = host(ctx);
    let mut h = h.borrow_mut();
    h.next_focus += 1;
    Ok(JsValue::from(h.next_focus as f64))
}
fn h_focus_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_u64(args, 0, ctx)?;
    host(ctx).borrow_mut().focused = Some(id);
    Ok(JsValue::undefined())
}
fn h_focus_get(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(host(ctx).borrow().focused.unwrap_or(0) as f64))
}
fn h_focus_release(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_u64(args, 0, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    if h.focused == Some(id) {
        h.focused = None;
    }
    Ok(JsValue::from(true))
}
fn h_log(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let level = match arg_str(args, 0, ctx)?.as_str() {
        "error" => Level::Error,
        "warn" => Level::Warn,
        _ => Level::Info,
    };
    let msg = arg_str(args, 1, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let module = h.origin.module.as_deref().map(str::to_string);
    match level {
        Level::Error => tracing::error!(target: "herdr::console", "{msg}"),
        Level::Warn => tracing::warn!(target: "herdr::console", "{msg}"),
        Level::Info => tracing::info!(target: "herdr::console", "{msg}"),
    }
    if level != Level::Info {
        let file = module
            .clone()
            .map(|m| format!("mods/{m}"))
            .unwrap_or_else(|| "console".into());
        h.diags.push(Diag::new(level, file, msg.clone()));
    }
    h.logs.push(LogLine { level, msg, module });
    Ok(JsValue::undefined())
}
fn h_report(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = arg(args, 0);
    let home = host(ctx).borrow().home.clone();
    if let Some(d) = diag_from_value(ctx, &v, Some(&home), "") {
        push_diag(ctx, d);
    }
    Ok(JsValue::undefined())
}
fn h_st_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = kind(args, ctx)?;
    let key = arg_str(args, 1, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let scope = h.storage_scope();
    Ok(match h.storage.get(k, &scope, &key) {
        Some(v) => JsValue::from(JsString::from(v.as_str())),
        None => JsValue::null(),
    })
}
fn h_st_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = kind(args, ctx)?;
    let key = arg_str(args, 1, ctx)?;
    let val = arg_str(args, 2, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let scope = h.storage_scope();
    h.storage
        .set(k, &scope, &key, &val)
        .map_err(|e| js_error!(Error: "localStorage write failed: {}", e))?;
    Ok(JsValue::undefined())
}
fn h_st_remove(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = kind(args, ctx)?;
    let key = arg_str(args, 1, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let scope = h.storage_scope();
    h.storage
        .remove(k, &scope, &key)
        .map_err(|e| js_error!(Error: "localStorage write failed: {}", e))?;
    Ok(JsValue::undefined())
}
fn h_st_clear(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = kind(args, ctx)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let scope = h.storage_scope();
    h.storage
        .clear(k, &scope)
        .map_err(|e| js_error!(Error: "localStorage write failed: {}", e))?;
    Ok(JsValue::undefined())
}
fn h_st_keys(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = kind(args, ctx)?;
    let keys = {
        let h = host(ctx);
        let mut h = h.borrow_mut();
        let scope = h.storage_scope();
        h.storage.keys(k, &scope)
    };
    JsValue::from_json(&serde_json::Value::from(keys), ctx)
}
fn h_fetch_start(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = arg_str(args, 0, ctx)?;
    let method = arg_str(args, 1, ctx)?.to_ascii_uppercase();
    let headers_json = arg_str(args, 2, ctx)?;
    let body = match arg(args, 3) {
        v if v.is_undefined() || v.is_null() => None,
        v => Some(v.to_string(ctx)?.to_std_string_escaped().into_bytes()),
    };
    let headers: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&headers_json).unwrap_or_default();
    let req = FetchReq {
        url,
        method,
        headers: headers
            .into_iter()
            .map(|(k, v)| {
                let v = match v {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                (k, v)
            })
            .collect(),
        body,
    };
    req.validate().map_err(type_err)?;
    // mod-audit: only approved bundles may reach the network
    crate::audit::gate::check(ctx, crate::audit::Kind::Fetch).map_err(type_err)?;
    let h = host(ctx);
    let mut h = h.borrow_mut();
    let origin = h.origin.copy;
    Ok(JsValue::from(h.net.start(req, origin) as f64))
}
fn h_fs_readdir(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = arg_str(args, 0, ctx)?;
    let home = host(ctx).borrow().home.clone();
    let list = jsfs::readdir(&home, &p).map_err(|e| js_error!(Error: "{}", e))?;
    let json: Vec<serde_json::Value> = list
        .into_iter()
        .map(|(name, dir)| serde_json::json!({"name": name, "dir": dir}))
        .collect();
    JsValue::from_json(&serde_json::Value::from(json), ctx)
}
fn h_fs_read(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = arg_str(args, 0, ctx)?;
    let utf8 = arg(args, 1).to_boolean();
    let home = host(ctx).borrow().home.clone();
    let bytes = jsfs::read_file(&home, &p).map_err(|e| js_error!(Error: "{}", e))?;
    if utf8 {
        Ok(JsValue::from(JsString::from(
            String::from_utf8_lossy(&bytes).as_ref(),
        )))
    } else {
        let arr: Vec<serde_json::Value> = bytes.into_iter().map(serde_json::Value::from).collect();
        JsValue::from_json(&serde_json::Value::from(arr), ctx)
    }
}
fn h_fs_exists(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = arg_str(args, 0, ctx)?;
    let home = host(ctx).borrow().home.clone();
    Ok(JsValue::from(jsfs::exists(&home, &p)))
}
fn h_fs_stat(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let p = arg_str(args, 0, ctx)?;
    let home = host(ctx).borrow().home.clone();
    let s = jsfs::stat(&home, &p).map_err(|e| js_error!(Error: "{}", e))?;
    JsValue::from_json(
        &serde_json::json!({"size": s.size, "mtimeMs": s.mtime_ms, "dir": s.is_dir, "file": s.is_file}),
        ctx,
    )
}
/// Bytes from a JS string (UTF-8) or an array of byte values (the prelude passes `Array.from(uint8array)`).
fn arg_bytes(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<Vec<u8>> {
    let v = arg(args, i);
    if let Some(s) = v.as_string() {
        return Ok(s.to_std_string_escaped().into_bytes());
    }
    match mmux_js::json::to_json(&v, ctx)? {
        Some(serde_json::Value::Array(a)) => Ok(a
            .iter()
            .map(|b| b.as_f64().unwrap_or(0.0) as i64 as u8)
            .collect()),
        _ => Err(js_error!(TypeError: "expected a string or bytes")),
    }
}
fn bytes_value(bytes: &[u8], ctx: &mut Context) -> JsResult<JsValue> {
    let arr: Vec<serde_json::Value> = bytes.iter().map(|b| serde_json::Value::from(*b)).collect();
    JsValue::from_json(&serde_json::Value::from(arr), ctx)
}
fn h_fs_write(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    crate::audit::gate::check(ctx, crate::audit::Kind::FsWrite).map_err(|e| js_error!(Error: "{}", e))?; // mod-audit
    let p = arg_str(args, 0, ctx)?;
    let bytes = arg_bytes(args, 1, ctx)?;
    let home = host(ctx).borrow().home.clone();
    jsfs::write_file(&home, &p, &bytes).map_err(|e| js_error!(Error: "{}", e))?;
    Ok(JsValue::undefined())
}
fn h_fs_mkdir(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    crate::audit::gate::check(ctx, crate::audit::Kind::FsWrite).map_err(|e| js_error!(Error: "{}", e))?; // mod-audit
    let p = arg_str(args, 0, ctx)?;
    let recursive = arg(args, 1).to_boolean();
    let home = host(ctx).borrow().home.clone();
    jsfs::mkdir(&home, &p, recursive).map_err(|e| js_error!(Error: "{}", e))?;
    Ok(JsValue::undefined())
}
fn h_fs_unlink(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    crate::audit::gate::check(ctx, crate::audit::Kind::FsWrite).map_err(|e| js_error!(Error: "{}", e))?; // mod-audit
    let p = arg_str(args, 0, ctx)?;
    let home = host(ctx).borrow().home.clone();
    jsfs::unlink(&home, &p).map_err(|e| js_error!(Error: "{}", e))?;
    Ok(JsValue::undefined())
}
fn h_fs_rmdir(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    crate::audit::gate::check(ctx, crate::audit::Kind::FsWrite).map_err(|e| js_error!(Error: "{}", e))?; // mod-audit
    let p = arg_str(args, 0, ctx)?;
    let home = host(ctx).borrow().home.clone();
    jsfs::rmdir(&home, &p).map_err(|e| js_error!(Error: "{}", e))?;
    Ok(JsValue::undefined())
}
/// `crypto.createHash(alg)…digest()`: the digest of `bytes` (sha224/256/384/512).
fn h_hash(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    use sha2::Digest;
    let alg = arg_str(args, 0, ctx)?.to_ascii_lowercase().replace('-', "");
    let bytes = arg_bytes(args, 1, ctx)?;
    let out: Vec<u8> = match alg.as_str() {
        "sha224" => sha2::Sha224::digest(&bytes).to_vec(),
        "sha256" => sha2::Sha256::digest(&bytes).to_vec(),
        "sha384" => sha2::Sha384::digest(&bytes).to_vec(),
        "sha512" => sha2::Sha512::digest(&bytes).to_vec(),
        _ => {
            return Err(
                js_error!(Error: "crypto: digest method not supported: {:?} (sha224, sha256, sha384, sha512)", alg),
            )
        }
    };
    bytes_value(&out, ctx)
}
/// `n` bytes from the OS random source (`/dev/urandom`).
fn h_random(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    use std::io::Read as _;
    let n = arg(args, 0).to_number(ctx)?;
    if !n.is_finite() || !(0.0..=65536.0).contains(&n) {
        return Err(js_error!(RangeError: "crypto: size must be 0..65536, got {}", n));
    }
    let mut buf = vec![0u8; n as usize];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| js_error!(Error: "crypto: no random source: {}", e))?;
    bytes_value(&buf, ctx)
}
fn h_env(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let env: serde_json::Map<String, serde_json::Value> = host(ctx)
        .borrow()
        .env
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::from(v.as_str())))
        .collect();
    JsValue::from_json(&serde_json::Value::Object(env), ctx)
}

/// The private object the prelude closes over. Not reachable from mods.
pub fn host_object(ctx: &mut Context) -> JsObject {
    type F = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;
    let fns: &[(&str, F, usize)] = &[
        ("now", h_now, 0),
        ("call", h_call, 0),
        ("build", h_build, 0),
        ("copy", h_copy, 0),
        ("alive", h_alive, 1),
        ("in_render", h_in_render, 0),
        ("timer_add", h_timer_add, 3),
        ("timer_cancel", h_timer_cancel, 1),
        ("notify", h_notify, 1),
        ("stop", h_stop, 1),
        ("focus_new", h_focus_new, 0),
        ("focus_set", h_focus_set, 1),
        ("focus_get", h_focus_get, 0),
        ("focus_release", h_focus_release, 1),
        ("log", h_log, 2),
        ("report", h_report, 1),
        ("st_get", h_st_get, 2),
        ("st_set", h_st_set, 3),
        ("st_remove", h_st_remove, 2),
        ("st_clear", h_st_clear, 1),
        ("st_keys", h_st_keys, 1),
        ("fetch_start", h_fetch_start, 4),
        ("fs_readdir", h_fs_readdir, 1),
        ("fs_read", h_fs_read, 2),
        ("fs_exists", h_fs_exists, 1),
        ("fs_stat", h_fs_stat, 1),
        ("fs_write", h_fs_write, 2),
        ("fs_mkdir", h_fs_mkdir, 2),
        ("fs_unlink", h_fs_unlink, 1),
        ("fs_rmdir", h_fs_rmdir, 1),
        ("hash", h_hash, 2),
        ("random", h_random, 1),
        ("env", h_env, 0),
    ];
    let mut init = ObjectInitializer::new(ctx);
    for (name, f, len) in fns {
        init.function(NativeFunction::from_fn_ptr(*f), JsString::from(*name), *len);
    }
    init.property(
        js_string!("platform"),
        JsString::from(std::env::consts::OS),
        Attribute::all(),
    );
    init.property(
        js_string!("arch"),
        JsString::from(std::env::consts::ARCH),
        Attribute::all(),
    );
    init.build()
}
