//! The web panel bridge's enforcement point (harness/apps/CONTRACTS.md §12.2).
//!
//! ```text
//!  WKScriptMessageHandler "mmuxApp" {id, op, args} ─► mmux_app_panel_call(panel, json)   (Swift, f36)
//!  ctl `apps panel <app>/<panel> call <json>` ─────────────────────────┐   (the same JSON; test hook)
//!                                                                      ▼
//!  PanelBridge::call(host, panel, json)
//!     size ≤ 256 KiB (invalid) ─► rate ≤ 100 calls / s per panel (busy) ─► op:
//!     request     [role, topic, data?, {timeout?, key?}?] ─► role of THIS panel's app that declares
//!                 topic in `serve` or `[ui]` (else denied, nothing sent) ─► PanelHost::request
//!                 = app.ui.request on the Mac's daemon (app = the panel's app, from = mac)
//!     subscribe   [pattern] ─► ≤ 64 per panel (busy) ─► {sub}; matching signals of this app to the Mac
//!                 ─► `{"panel", "event": {"sub", "msg": {topic, from, data}}}` (apps.rs)
//!     unsubscribe [sub] · status [] ─► {instances} · notify [title, body]
//!     focusPane   [{node, pane}] ─► only nodes running this app · openExpose [name] ─► URL opened
//!     context     [{watch?}] ─► PanelHost::context = {workspace, pane, worktree, panel} of the window
//!                 showing the panel; watch: true ─► changes pushed (apps.rs, ≥ 150 ms apart, deduped)
//!                 ─► `{"panel", "event": {"context": {..}}}` · watch: false stops them
//!  ─► {id, ok, value}; errors value = {code: denied|timeout|not_found|relay_down|invalid|busy|internal, message, origin, reason?}
//! ```
//!
//! The page never names the app: whatever `app` the message carries is ignored and the
//! panel's own app (from the tab `app:<app>/<panel>`) is used for every check and request.
//! Panel files: [`safe_path`] (relative, no `..`, no absolute, ≤ 16 levels).
//!
//! `ctl apps panel <app>/<panel> eval '<js>'` (GH #8; gated in ctl.rs like every ctl driving group):
//!
//! ```text
//!  ctl.rs panel_eval ─► eval_begin(panel) = (id "ctl-eval:<n>:<nonce>", rx) ─► Out::AppPanelReply
//!     {"panel", "eval": {id, js}} ─► WebPanel.swift: the panel's visible page, callAsyncJavaScript
//!     (page world; an expression or a function body, awaited, JSON.stringify'd)
//!  ◄─ mmux_app_panel_call(panel, {op: "ctl.evalResult", args: {eval: id, ok, json | error}})
//!     ─► PanelBridge::call ─► eval_finish: only the panel the eval was sent to resolves it
//!     (Swift refuses the op from the page; the id carries a per-process random nonce)
//! ```

use std::collections::{BTreeMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mmux_proto::error::{ErrorCode, RpcError};
use mmux_proto::fleet::panel_err;
use mmux_proto::relay::{pattern_valid, topic_matches, topic_valid};
use serde_json::{json, Value};

/// Max bridge message (bytes).
pub const MAX_MESSAGE: usize = 256 * 1024;
/// Calls per second per panel.
pub const MAX_CALLS_PER_SEC: u32 = 100;
/// Subscriptions per panel.
pub const MAX_SUBSCRIPTIONS: usize = 64;
/// Default (and max) request timeout.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// Panel file path depth.
pub const MAX_PATH_DEPTH: usize = 16;
/// The bridge op Swift answers a ctl eval with (never accepted from a page: WebPanel.swift).
pub const EVAL_OP: &str = "ctl.evalResult";
/// Max eval source (bytes).
pub const MAX_EVAL_SOURCE: usize = 64 * 1024;
/// Max eval result (bytes of JSON; under [`MAX_MESSAGE`] with the envelope).
pub const MAX_EVAL_RESULT: usize = 200 * 1024;
/// Default and max time an eval may take (ms).
pub const EVAL_TIMEOUT_MS: u64 = 10_000;
pub const MAX_EVAL_TIMEOUT_MS: u64 = 60_000;

/// What an eval resolves to: the page's value, or the error text.
pub type EvalResult = Result<Value, String>;

struct PendingEval {
    panel: String,
    tx: tokio::sync::oneshot::Sender<EvalResult>,
}

static EVALS: Mutex<BTreeMap<String, PendingEval>> = Mutex::new(BTreeMap::new());
static EVAL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Starts an eval on `panel`: its id (sequence + a random nonce, so a page can't guess another
/// eval's id) and the receiver [`eval_finish`] resolves.
pub fn eval_begin(panel: &Panel) -> (String, tokio::sync::oneshot::Receiver<EvalResult>) {
    let nonce = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let id = format!("ctl-eval:{}:{nonce:016x}", EVAL_SEQ.fetch_add(1, Ordering::SeqCst));
    let (tx, rx) = tokio::sync::oneshot::channel();
    EVALS.lock().unwrap().insert(id.clone(), PendingEval { panel: panel.id(), tx });
    (id, rx)
}

/// Drops a pending eval (timed out / caller gone).
pub fn eval_cancel(id: &str) {
    EVALS.lock().unwrap().remove(id);
}

/// Evals still waiting for their page.
pub fn evals_pending() -> usize {
    EVALS.lock().unwrap().len()
}

/// The `app_panel_reply` JSON that asks Swift to run `js` in `panel`'s page.
pub fn eval_request(panel: &Panel, id: &str, js: &str) -> String {
    json!({"panel": panel.id(), "eval": {"id": id, "js": js}}).to_string()
}

/// Swift's answer `{eval: id, ok, json | error}` from `panel`. Only the panel the eval was sent to
/// may resolve it; anything else is `not_found` and the eval keeps waiting.
pub fn eval_finish(panel: &Panel, args: &Value) -> Result<Value, PanelErr> {
    let id = args.get("eval").and_then(Value::as_str).ok_or_else(|| PanelErr::new(panel_err::INVALID, "evalResult({eval, ok, json | error})"))?;
    let p = {
        let mut evals = EVALS.lock().unwrap();
        match evals.get(id) {
            Some(p) if p.panel == panel.id() => evals.remove(id),
            _ => None,
        }
    };
    let p = p.ok_or_else(|| PanelErr::new(panel_err::NOT_FOUND, "no such eval for this panel"))?;
    let r = if args.get("ok").and_then(Value::as_bool) == Some(true) {
        match args.get("json") {
            Some(Value::String(s)) if s.len() > MAX_EVAL_RESULT => Err(format!("result is {} bytes (max {MAX_EVAL_RESULT})", s.len())),
            Some(Value::String(s)) => serde_json::from_str(s).map_err(|e| format!("result is not JSON: {e}")),
            None | Some(Value::Null) => Ok(Value::Null),
            Some(v) => Ok(v.clone()),
        }
    } else {
        Err(args.get("error").and_then(Value::as_str).unwrap_or("the page did not run it").to_owned())
    };
    let _ = p.tx.send(r);
    Ok(Value::Null)
}

/// A panel the Mac opened: `app` from the tab (`app:<app>/<panel>`), never from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    pub app: String,
    pub panel: String,
}

impl Panel {
    /// `"<app>/<panel>"`.
    pub fn parse(id: &str) -> Option<Panel> {
        let (app, panel) = id.split_once('/')?;
        (!app.is_empty() && !panel.is_empty()).then(|| Panel { app: app.to_owned(), panel: panel.to_owned() })
    }

    pub fn id(&self) -> String {
        format!("{}/{}", self.app, self.panel)
    }
}

/// A bridge error (`value` of a failed reply).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelErr {
    pub code: &'static str,
    pub message: String,
    pub origin: &'static str,
    pub reason: Option<String>,
}

impl PanelErr {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), origin: "bridge", reason: None }
    }

    pub fn json(&self) -> Value {
        let mut value = json!({"code": self.code, "message": self.message, "origin": self.origin});
        if let Some(reason) = &self.reason {
            value["reason"] = json!(reason);
        }
        value
    }
}

/// An `RpcError` from the bus → the bridge's error codes.
pub fn rpc_err(e: &RpcError) -> PanelErr {
    let code = match e.code {
        ErrorCode::PermissionDenied => panel_err::DENIED,
        ErrorCode::Timeout => panel_err::TIMEOUT,
        ErrorCode::NotFound => panel_err::NOT_FOUND,
        ErrorCode::RelayDown => panel_err::RELAY_DOWN,
        ErrorCode::InvalidParams => panel_err::INVALID,
        ErrorCode::Busy => panel_err::BUSY,
        _ => panel_err::INTERNAL,
    };
    let msg = match mmux_proto::fleet::reason_of(e) {
        Some(r) => format!("{} ({r})", e.message),
        None => e.message.clone(),
    };
    PanelErr {
        code,
        message: msg,
        origin: if mmux_proto::fleet::is_service_error(e) { "service" } else { "bus" },
        reason: mmux_proto::fleet::reason_of(e).map(str::to_owned),
    }
}

/// What an app declares a panel may ask: per role, the `serve` patterns; plus the `[ui]`
/// requests (`status`, `commands`) as `(role, topic)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppDecl {
    pub roles: BTreeMap<String, Vec<String>>,
    pub ui: Vec<(Option<String>, String)>,
}

impl AppDecl {
    /// From a manifest.
    pub fn of(m: &mmux_fleet::AppManifest) -> AppDecl {
        let roles = m.roles.iter().map(|(r, d)| (r.clone(), d.serve.clone())).collect();
        let mut ui: Vec<(Option<String>, String)> = m.ui.commands.iter().map(|c| (c.role.clone(), c.topic.clone())).collect();
        if let Some(s) = &m.ui.status {
            ui.push((s.role.clone(), s.command.clone()));
        }
        AppDecl { roles, ui }
    }

    /// Whether a panel of this app may send `topic` to `role`.
    pub fn allows(&self, role: &str, topic: &str) -> bool {
        let Some(serve) = self.roles.get(role) else { return false };
        serve.iter().any(|p| topic_matches(p, topic)) || self.ui.iter().any(|(r, t)| t == topic && r.as_deref().is_none_or(|r| r == role))
    }
}

/// The Mac side a bridge acts on (apps.rs: live controller + daemon, or the fixture).
#[async_trait::async_trait]
pub trait PanelHost: Send + Sync {
    /// The app's declarations (None = not installed).
    fn decl(&self, app: &str) -> Option<AppDecl>;
    /// `app.ui.request` as `app` (from = mac).
    async fn request(&self, app: &str, role: &str, topic: &str, data: Value, timeout_ms: u64, key: &str) -> Result<Value, PanelErr>;
    /// `{instances: [...]}` of `app`.
    fn status(&self, app: &str) -> Value;
    /// Focus `pane` on `node` (the caller checked the node runs the app).
    fn focus_pane(&self, node: &str, pane: &str) -> Result<(), PanelErr>;
    /// Nodes running `app`.
    fn nodes(&self, app: &str) -> Vec<String>;
    /// Open the app's exposed port `name` in the Mac browser; the URL.
    async fn open_expose(&self, app: &str, name: &str) -> Result<String, PanelErr>;
    fn notify(&self, app: &str, title: &str, body: &str);
    /// What the user is looking at in the window showing `panel` (`mmux_model::apps::panel_context`).
    fn context(&self, panel: &Panel) -> Value {
        json!({"workspace": null, "pane": null, "worktree": null, "panel": {"app": panel.app, "panel": panel.panel}})
    }
    /// f63: `mmux.app.commands.run`: commands in this UI as `app` (grant `ui.commands` on this
    /// node, checked by the host). Default: refused.
    async fn run_commands(&self, app: &str, _commands: Vec<String>, _context: Value) -> Result<Value, PanelErr> {
        Err(PanelErr::new(panel_err::DENIED, format!("{app}: commands can't run from this panel host"))) // f63
    }
}

/// Per-panel bridge state (rate window, subscriptions, context watch).
#[derive(Debug, Default)]
pub struct PanelBridge {
    calls: Mutex<VecDeque<Instant>>,
    subs: Mutex<BTreeMap<u64, String>>,
    next_sub: Mutex<u64>,
    /// `context [{watch: true}]`: Some(last context the page has) — pushes only when it differs.
    context: Mutex<Option<Value>>,
}

fn str_arg(args: &Value, i: usize, key: &str) -> Option<String> {
    match args {
        Value::Array(a) => a.get(i).and_then(Value::as_str).map(str::to_owned),
        Value::Object(o) => o.get(key).and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

fn arg(args: &Value, i: usize, key: &str) -> Option<Value> {
    match args {
        Value::Array(a) => a.get(i).cloned(),
        Value::Object(o) => o.get(key).cloned(),
        _ => None,
    }
}

impl PanelBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take one call from the rate window (≤ [`MAX_CALLS_PER_SEC`] in any second).
    fn take(&self, now: Instant) -> bool {
        let mut q = self.calls.lock().unwrap();
        while q.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1)) {
            q.pop_front();
        }
        if q.len() >= MAX_CALLS_PER_SEC as usize {
            return false;
        }
        q.push_back(now);
        true
    }

    /// Subscription ids whose pattern matches `topic`.
    pub fn matching(&self, topic: &str) -> Vec<u64> {
        self.subs.lock().unwrap().iter().filter(|(_, p)| topic_matches(p, topic)).map(|(id, _)| *id).collect()
    }

    pub fn subscriptions(&self) -> usize {
        self.subs.lock().unwrap().len()
    }

    /// The page asked for context changes (`context [{watch: true}]`).
    pub fn watching_context(&self) -> bool {
        self.context.lock().unwrap().is_some()
    }

    /// A context push: `true` (and remembered) when the page watches and `ctx` differs from the
    /// last one it got; `false` otherwise (nothing to send).
    pub fn context_changed(&self, ctx: &Value) -> bool {
        let mut c = self.context.lock().unwrap();
        match c.as_mut() {
            Some(last) if last != ctx => {
                *last = ctx.clone();
                true
            }
            _ => false,
        }
    }

    /// Handle one bridge message (`{id, op, args}` JSON) from `panel`; returns the reply
    /// `{id, ok, value}`.
    pub async fn call(&self, host: &dyn PanelHost, panel: &Panel, json: &str) -> Value {
        let msg: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let r = if json.len() > MAX_MESSAGE {
            Err(PanelErr::new(panel_err::INVALID, format!("message is {} bytes (max {MAX_MESSAGE}) (too_large)", json.len())))
        } else if !msg.is_object() {
            Err(PanelErr::new(panel_err::INVALID, "not a JSON object {id, op, args}"))
        } else if !self.take(Instant::now()) {
            Err(PanelErr::new(panel_err::BUSY, format!("more than {MAX_CALLS_PER_SEC} calls a second (rate)")))
        } else {
            self.op(host, panel, &msg).await
        };
        match r {
            Ok(v) => json!({"id": id, "ok": true, "value": v}),
            Err(e) => json!({"id": id, "ok": false, "value": e.json()}),
        }
    }

    async fn op(&self, host: &dyn PanelHost, panel: &Panel, msg: &Value) -> Result<Value, PanelErr> {
        // `msg.app` / `args.app` are ignored on purpose: the panel's app is the only identity.
        let app = panel.app.as_str();
        let op = msg.get("op").and_then(Value::as_str).unwrap_or_default();
        let args = msg.get("args").cloned().unwrap_or(Value::Array(Vec::new()));
        if op == EVAL_OP {
            return eval_finish(panel, &args); // GH #8: Swift's answer to a ctl eval (module doc)
        }
        let decl =host.decl(app).ok_or_else(|| PanelErr::new(panel_err::NOT_FOUND, format!("app {app} is not installed")))?;
        match op {
            "request" => {
                let role = str_arg(&args, 0, "role").ok_or_else(|| PanelErr::new(panel_err::INVALID, "request(role, topic, data, opts)"))?;
                let topic = str_arg(&args, 1, "topic").ok_or_else(|| PanelErr::new(panel_err::INVALID, "request(role, topic, data, opts)"))?;
                if !topic_valid(&topic) {
                    return Err(PanelErr::new(panel_err::INVALID, format!("invalid topic {topic:?}")));
                }
                if !decl.allows(&role, &topic) {
                    return Err(PanelErr::new(panel_err::DENIED, format!("{app} does not declare {topic} on role {role} (serve or [ui])")));
                }
                let data = arg(&args, 2, "data").unwrap_or(Value::Null);
                let opts = arg(&args, 3, "opts").unwrap_or(Value::Null);
                let timeout = opts.get("timeout").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_MS).clamp(1, MAX_TIMEOUT_MS);
                let key = opts.get("key").and_then(Value::as_str).unwrap_or_default().to_owned();
                if !key.is_empty() && !mmux_proto::fleet::key_valid(&key) {
                    return Err(PanelErr::new(panel_err::INVALID, "invalid key (1..=64 bytes of [A-Za-z0-9._:-])"));
                }
                host.request(app, &role, &topic, data, timeout, &key).await
            }
            "subscribe" => {
                let pattern = str_arg(&args, 0, "pattern").ok_or_else(|| PanelErr::new(panel_err::INVALID, "subscribe(pattern)"))?;
                if !pattern_valid(&pattern) {
                    return Err(PanelErr::new(panel_err::INVALID, format!("invalid pattern {pattern:?}")));
                }
                let mut subs = self.subs.lock().unwrap();
                if subs.len() >= MAX_SUBSCRIPTIONS {
                    return Err(PanelErr::new(panel_err::BUSY, format!("more than {MAX_SUBSCRIPTIONS} subscriptions")));
                }
                let mut n = self.next_sub.lock().unwrap();
                *n += 1;
                subs.insert(*n, pattern);
                Ok(json!({"sub": *n}))
            }
            "unsubscribe" => {
                let sub = arg(&args, 0, "sub").and_then(|v| v.as_u64()).ok_or_else(|| PanelErr::new(panel_err::INVALID, "unsubscribe(sub)"))?;
                Ok(json!({"removed": self.subs.lock().unwrap().remove(&sub).is_some()}))
            }
            "status" => Ok(host.status(app)),
            "focusPane" => {
                let target = arg(&args, 0, "target").unwrap_or(Value::Null);
                let node = target.get("node").and_then(Value::as_str).unwrap_or_default();
                let pane = match target.get("pane") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                };
                if node.is_empty() || pane.is_empty() {
                    return Err(PanelErr::new(panel_err::INVALID, "focusPane({node, pane})"));
                }
                if !host.nodes(app).iter().any(|n| n == node) {
                    return Err(PanelErr::new(panel_err::DENIED, format!("{app} does not run on {node}")));
                }
                host.focus_pane(node, &pane)?;
                Ok(Value::Null)
            }
            "openExpose" => {
                let name = str_arg(&args, 0, "name").ok_or_else(|| PanelErr::new(panel_err::INVALID, "openExpose(name)"))?;
                Ok(json!({"url": host.open_expose(app, &name).await?}))
            }
            "context" => {
                let ctx = host.context(panel);
                match arg(&args, 0, "opts").and_then(|o| o.get("watch").cloned()) {
                    Some(Value::Bool(true)) => *self.context.lock().unwrap() = Some(ctx.clone()),
                    Some(Value::Bool(false)) => *self.context.lock().unwrap() = None,
                    None | Some(Value::Null) => {
                        if let Some(last) = self.context.lock().unwrap().as_mut() {
                            *last = ctx.clone(); // the page has this one now
                        }
                    }
                    Some(_) => return Err(PanelErr::new(panel_err::INVALID, "context({watch?: boolean})")),
                }
                Ok(ctx)
            }
            "notify" => {
                let title = str_arg(&args, 0, "title").unwrap_or_default();
                let body = str_arg(&args, 1, "body").unwrap_or_default();
                host.notify(app, &mmux_model::apps::clip(&title, 120), &mmux_model::apps::clip(&body, 400));
                Ok(Value::Null)
            }
            "commands.run" => {
                // f63: [commands: string | [string], context?]
                let cmds = match arg(&args, 0, "commands") {
                    Some(Value::String(c)) => vec![c],
                    Some(Value::Array(a)) if a.iter().all(Value::is_string) => a.into_iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
                    _ => return Err(PanelErr::new(panel_err::INVALID, "commands.run(commands: string | string[], context?)")),
                };
                host.run_commands(app, cmds, arg(&args, 1, "context").unwrap_or(Value::Null)).await
            }
            other => Err(PanelErr::new(panel_err::INVALID, format!("unknown op {other:?}"))),
        }
    }
}

/// A panel file path inside a bundle dir: relative, no `..`, no root/prefix, ≤ 16 levels,
/// not empty. Returns the joined path (the caller still refuses symlinks leaving `root`).
pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.split(['?', '#']).next().unwrap_or_default();
    if rel.is_empty() || rel.len() > 256 || rel.contains('\0') || rel.contains('\\') {
        return Err(format!("bad panel path {rel:?}"));
    }
    let p = Path::new(rel);
    let mut depth = 0;
    for c in p.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            _ => return Err(format!("panel path {rel:?} must be relative without `..`")),
        }
    }
    if depth == 0 || depth > MAX_PATH_DEPTH {
        return Err(format!("bad panel path {rel:?}"));
    }
    Ok(root.join(p))
}

/// Read a panel file: [`safe_path`], then the canonical file must stay under the
/// canonical root (no symlink out) and be a regular file ≤ 16 MiB.
pub fn read_panel_file(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let p = safe_path(root, rel)?;
    let root = root.canonicalize().map_err(|e| format!("panel files: {e}"))?;
    let real = p.canonicalize().map_err(|_| format!("{rel}: not found"))?;
    if !real.starts_with(&root) {
        return Err(format!("{rel}: outside the bundle"));
    }
    let md = std::fs::metadata(&real).map_err(|e| format!("{rel}: {e}"))?;
    if !md.is_file() || md.len() > 16 << 20 {
        return Err(format!("{rel}: not a file"));
    }
    std::fs::read(&real).map_err(|e| format!("{rel}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn panel_error_origin_survives_identical_code_and_reason() {
        let bus = mmux_proto::fleet::fleet_error(ErrorCode::NotFound, "no_instance", "gone");
        let service = mmux_proto::fleet::service_error(ErrorCode::NotFound, Some("no_instance"), "gone".into());
        for (e, origin) in [(bus, "bus"), (service, "service")] {
            assert_eq!(rpc_err(&e).json(), json!({"code":"not_found","message":"gone (no_instance)","origin":origin,"reason":"no_instance"}));
        }
    }

    #[derive(Default)]
    struct Host {
        sent: AtomicUsize,
        last_app: Mutex<String>,
        ws: Mutex<String>,
    }

    #[async_trait::async_trait]
    impl PanelHost for Host {
        fn decl(&self, app: &str) -> Option<AppDecl> {
            let mut roles = BTreeMap::new();
            roles.insert("server".to_owned(), vec![format!("{app}.*")]);
            Some(AppDecl { roles, ui: vec![(Some("server".into()), "summary".into())] })
        }
        async fn request(&self, app: &str, _role: &str, _topic: &str, data: Value, _t: u64, _k: &str) -> Result<Value, PanelErr> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            *self.last_app.lock().unwrap() = app.to_owned();
            Ok(data)
        }
        fn status(&self, _app: &str) -> Value {
            json!({"instances": []})
        }
        fn focus_pane(&self, _node: &str, _pane: &str) -> Result<(), PanelErr> {
            Ok(())
        }
        fn nodes(&self, _app: &str) -> Vec<String> {
            vec!["atlas".into()]
        }
        async fn open_expose(&self, _app: &str, _name: &str) -> Result<String, PanelErr> {
            Err(PanelErr::new(panel_err::NOT_FOUND, "none"))
        }
        fn notify(&self, _app: &str, _title: &str, _body: &str) {}
        fn context(&self, p: &Panel) -> Value {
            json!({"workspace": {"id": *self.ws.lock().unwrap()}, "pane": null, "worktree": null, "panel": {"app": p.app, "panel": p.panel}})
        }
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    #[test]
    fn requests_are_the_panels_app_and_declared_only() {
        rt().block_on(async {
            let (b, h) = (PanelBridge::new(), Host::default());
            let p = Panel { app: "beads".into(), panel: "board".into() };
            let r = b.call(&h, &p, r#"{"id":1,"op":"request","app":"other","args":["server","beads.list",{"n":1}]}"#).await;
            assert_eq!(r["ok"], true, "{r}");
            assert_eq!(*h.last_app.lock().unwrap(), "beads");
            let r = b.call(&h, &p, r#"{"id":2,"op":"request","args":["server","other.list",{}]}"#).await;
            assert_eq!((r["ok"].clone(), r["value"]["code"].clone()), (json!(false), json!("denied")), "{r}");
            let r = b.call(&h, &p, r#"{"id":3,"op":"request","args":["server","summary",{}]}"#).await;
            assert_eq!(r["ok"], true, "[ui] status topic: {r}");
            let r = b.call(&h, &p, r#"{"id":4,"op":"request","args":["worker","beads.list",{}]}"#).await;
            assert_eq!(r["value"]["code"], "denied", "undeclared role: {r}");
            assert_eq!(h.sent.load(Ordering::SeqCst), 2);
            let big = format!(r#"{{"id":5,"op":"request","args":["server","beads.x","{}"]}}"#, "x".repeat(MAX_MESSAGE));
            assert_eq!(b.call(&h, &p, &big).await["value"]["code"], "invalid");
            assert_eq!(b.call(&h, &p, r#"{"id":6,"op":"focusPane","args":[{"node":"forge","pane":"p1"}]}"#).await["value"]["code"], "denied");
            assert_eq!(b.call(&h, &p, r#"{"id":7,"op":"focusPane","args":[{"node":"atlas","pane":"p1"}]}"#).await["ok"], true);
        });
    }

    #[test]
    fn rate_and_subscription_limits() {
        rt().block_on(async {
            let (b, h) = (PanelBridge::new(), Host::default());
            let p = Panel { app: "beads".into(), panel: "board".into() };
            let mut busy = 0;
            for n in 0..150 {
                let r = b.call(&h, &p, &format!(r#"{{"id":{n},"op":"status"}}"#)).await;
                if r["value"]["code"] == "busy" {
                    busy += 1;
                }
            }
            assert_eq!(busy, 50);
            let b = PanelBridge::new();
            for n in 0..MAX_SUBSCRIPTIONS {
                assert_eq!(b.call(&h, &p, &format!(r#"{{"id":{n},"op":"subscribe","args":["beads.*"]}}"#)).await["ok"], true);
            }
            assert_eq!(b.call(&h, &p, r#"{"id":99,"op":"subscribe","args":["beads.*"]}"#).await["value"]["code"], "busy");
            assert_eq!(b.matching("beads.done").len(), MAX_SUBSCRIPTIONS);
            assert!(b.matching("other.done").is_empty());
        });
    }

    #[test]
    fn context_is_the_panels_and_pushes_only_changes_while_watched() {
        rt().block_on(async {
            let (b, h) = (PanelBridge::new(), Host::default());
            *h.ws.lock().unwrap() = "1".into();
            let p = Panel { app: "todo".into(), panel: "list".into() };
            let r = b.call(&h, &p, r#"{"id":1,"op":"context","app":"other"}"#).await;
            assert_eq!(r["ok"], true, "{r}");
            assert_eq!(r["value"]["panel"], json!({"app": "todo", "panel": "list"}), "the page never names the app: {r}");
            assert!(!b.watching_context(), "a plain read does not watch");
            assert!(!b.context_changed(&json!({"x": 1})), "nothing pushed unless watched");
            let r = b.call(&h, &p, r#"{"id":2,"op":"context","args":[{"watch":true}]}"#).await;
            assert_eq!(r["value"]["workspace"]["id"], "1");
            assert!(b.watching_context());
            assert!(!b.context_changed(&r["value"]), "the page already has it");
            *h.ws.lock().unwrap() = "2".into();
            let now = h.context(&p);
            assert!(b.context_changed(&now));
            assert!(!b.context_changed(&now), "deduped");
            assert_eq!(b.call(&h, &p, r#"{"id":3,"op":"context","args":[{"watch":"yes"}]}"#).await["value"]["code"], "invalid");
            b.call(&h, &p, r#"{"id":4,"op":"context","args":[{"watch":false}]}"#).await;
            assert!(!b.watching_context());
            *h.ws.lock().unwrap() = "3".into();
            assert!(!b.context_changed(&h.context(&p)));
        });
    }

    #[test]
    fn panel_paths() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("web")).unwrap();
        std::fs::write(d.path().join("web/index.html"), "<p>hi</p>").unwrap();
        std::fs::write(d.path().parent().unwrap().join("outside.txt"), "no").ok();
        assert_eq!(read_panel_file(d.path(), "web/index.html").unwrap(), b"<p>hi</p>");
        assert_eq!(read_panel_file(d.path(), "./web/index.html?v=1").unwrap(), b"<p>hi</p>");
        for bad in ["../outside.txt", "web/../../outside.txt", "/etc/passwd", "", "web\\x", "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q"] {
            assert!(read_panel_file(d.path(), bad).is_err(), "{bad}");
        }
        std::os::unix::fs::symlink("/etc/hosts", d.path().join("web/link")).unwrap();
        assert!(read_panel_file(d.path(), "web/link").is_err(), "symlink out of the bundle");
    }
}
