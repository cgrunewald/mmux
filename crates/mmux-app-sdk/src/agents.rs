//! Agent sessions from an app (CONTRACTS §17; bead f51): start, attach, list, watch and tag
//! coding-agent sessions (Claude Code, Codex, a generic program) in daemon panes, read their typed
//! events, steer them, and give the agent MCP tools whose handlers run in this process. The same
//! surface as the TS SDK's `app.agents`. Every call works on any machine (§18): [`App::agents`] is
//! this node, [`Machine::agents`] another one, [`Machines::agents_sessions_list`] fans out.
//!
//! ```text
//!  app.agents().start(StartOpts::new("claude").prompt(..).tool(t)) ── agents.start ──► AgentSession
//!     tools: bus.serve("agent.tool.*") first (the role must declare it; else a clear InvalidParams)
//!  agent calls mmux__<app>__<name> ── MCP bridge ── bus request agent.tool.<name> {session, args}
//!     ──► this process: the handler (Err / panic → isError; per-tool timeout) ──► the reply
//!  session.events(since) ── agents.events{session, since_seq} ──► one-shot NDJSON socket
//!     EOF / lagged / daemon restart ──► reopen with since_seq = the last seq seen (no gap, no dup)
//!  app socket reconnect (daemon restart) ──► agents.tools.add again for every session with tools
//!  control verb while a human types ──► AgentError::HumanHasControl(t); t.retry_after_release(..)
//! ```
//!
//! Payload text (prompts, tool arguments and results) is never logged by the SDK.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, ErrorKind as IoKind},
    os::unix::net::UnixStream,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app::{lock, sleep_unless, App, InboundMsg, BACKOFF_MAX, BACKOFF_MIN, CALL_TIMEOUT},
    client::Client,
    error::{AppError, ErrorCode},
    remote::{Machine, Machines, NodeResult, RemoteError},
};

/// Tools are served on `agent.tool.<name>`; the role's `serve` must allow this pattern.
pub const TOOL_PATTERN: &str = "agent.tool.*";
const TOOL_TOPIC: &str = "agent.tool.";
/// A tool handler's limit without its own `timeout` (the daemon's default too).
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest per-tool timeout.
pub const TOOL_TIMEOUT_MAX: Duration = Duration::from_secs(600);
/// `data.reason` of a control verb refused while a human has control (§17.6).
pub const HUMAN_HAS_CONTROL: &str = "human_has_control";
/// `data.reason` of a tools registration from a role without `serve = ["agent.tool.*"]`.
pub const SERVE_MISSING: &str = "serve_missing";

// ------------------------------------------------------------------ records and events

/// The app instance steering a session (§18.4: the node is part of it).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Controller {
    pub app: String,
    pub role: String,
    pub node: String,
}

/// Who started a session: `kind` = `app` | `human` | `detected`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StartedBy {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Exited {
    pub code: Option<i32>,
}

/// §17.6: what app control does while a human types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum YieldPolicy {
    /// App control verbs are refused until the user releases control or the human goes idle.
    #[default]
    Pause,
    /// The mode is reported; the app keeps control.
    Continue,
}

/// One agent session record (§17.1). Tag keys are stored keys: an app's are `<app>/<key>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRecord {
    /// `as-<ULID>`.
    pub id: String,
    pub node: String,
    pub pane: String,
    pub address: String,
    /// `claude`, `codex`, `generic`, or a detected app.
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    pub cwd: String,
    pub argv_hint: String,
    pub started_by: StartedBy,
    pub controller: Option<Controller>,
    /// `auto` | `paused` | `human`.
    pub mode: String,
    /// `working` | `blocked` | `idle` | `done`.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exited: Option<Exited>,
    pub tags: BTreeMap<String, String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// The last event seq.
    pub seq: u64,
    #[serde(rename = "yield", skip_serializing_if = "Option::is_none")]
    pub yield_policy: Option<YieldPolicy>,
}

impl SessionRecord {
    pub fn live(&self) -> bool { self.exited.is_none() }

    /// `app`'s own tags, the `<app>/` prefix removed.
    pub fn own_tags(&self, app: &str) -> BTreeMap<String, String> {
        let pre = format!("{app}/");
        self.tags.iter().filter_map(|(k, v)| k.strip_prefix(&pre).map(|k| (k.to_owned(), v.clone()))).collect()
    }

    /// An event's effect on the record (state, mode, exit, tags, seq).
    pub fn apply(&mut self, ev: &AgentEvent) {
        self.seq = self.seq.max(ev.seq);
        match &ev.kind {
            EventKind::State { state, .. } => self.state = state.clone(),
            EventKind::Mode { mode } => self.mode = mode.clone(),
            EventKind::Exited { code } => self.exited = Some(Exited { code: *code }),
            EventKind::Tagged { set, removed } => {
                for k in removed {
                    self.tags.remove(k);
                }
                self.tags.extend(set.clone());
            }
            EventKind::Started { harness_session: Some(h) } => self.harness_session = Some(h.clone()),
            _ => {}
        }
    }
}

/// What happened (§17.3). Lengths, never text. Kinds a newer daemon adds decode as `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    Started {
        #[serde(default)]
        harness_session: Option<String>,
    },
    Prompt {
        #[serde(default)]
        text_len: u64,
    },
    Tool {
        #[serde(default)]
        name: String,
        /// `pre` | `post`.
        #[serde(default)]
        phase: String,
        #[serde(default)]
        ok: Option<bool>,
        #[serde(default)]
        ms: Option<u64>,
    },
    Permission {
        #[serde(default)]
        id: String,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        detail: String,
    },
    PermissionResolved {
        #[serde(default)]
        id: String,
        #[serde(default)]
        decision: String,
        #[serde(default)]
        by: String,
    },
    Message {
        #[serde(default)]
        role: String,
        #[serde(default)]
        len: u64,
    },
    State {
        #[serde(default)]
        state: String,
        #[serde(default)]
        detail: Option<String>,
    },
    HumanInput {},
    Mode {
        #[serde(default)]
        mode: String,
    },
    Tagged {
        #[serde(default)]
        set: BTreeMap<String, String>,
        #[serde(default)]
        removed: Vec<String>,
    },
    Exited {
        #[serde(default)]
        code: Option<i32>,
    },
    #[serde(other)]
    Unknown,
}

impl EventKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Prompt { .. } => "prompt",
            Self::Tool { .. } => "tool",
            Self::Permission { .. } => "permission",
            Self::PermissionResolved { .. } => "permission_resolved",
            Self::Message { .. } => "message",
            Self::State { .. } => "state",
            Self::HumanInput {} => "human_input",
            Self::Mode { .. } => "mode",
            Self::Tagged { .. } => "tagged",
            Self::Exited { .. } => "exited",
            Self::Unknown => "unknown",
        }
    }
}

/// One `agent.event`: `{session, seq, at, source, kind, ...}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub session: String,
    /// Per session, from 1, no gaps.
    pub seq: u64,
    /// Daemon epoch ms.
    #[serde(default)]
    pub at: u64,
    /// `hook` | `mcp` | `osc` | `heuristic` | `daemon`.
    #[serde(default)]
    pub source: String,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// One `agents.watch` item: a record created, changed, or dropped (`removed`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionChange {
    pub session: SessionRecord,
    pub removed: bool,
}

/// `sessions_list` / `watch` filter (§17.2, AND across fields). `tags`: a key without `/` is this
/// app's own (`bead` → `<app>/bead`), a key with `/` a stored key as is; `"*"` = any value.
/// `raw_tags`: stored keys as given (a user's bare `team`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionFilter {
    pub tags: BTreeMap<String, String>,
    pub raw_tags: BTreeMap<String, String>,
    pub harness: Option<String>,
    pub state: Option<String>,
    pub node: Option<String>,
    pub started_by: Option<String>,
    pub controller_app: Option<String>,
}

impl SessionFilter {
    /// Sessions with this app's tag `key` = `value` (`"*"` = any).
    pub fn tag(key: &str, value: &str) -> SessionFilter { SessionFilter::default().and_tag(key, value) }

    pub fn and_tag(mut self, key: &str, value: &str) -> SessionFilter {
        self.tags.insert(key.to_owned(), value.to_owned());
        self
    }

    /// The wire filter (`app` = this app's name, for its own tag keys).
    pub fn to_wire(&self, app: &str) -> Value {
        let mut tags: BTreeMap<String, String> = self.tags.iter().map(|(k, v)| (if k.contains('/') { k.clone() } else { format!("{app}/{k}") }, v.clone())).collect();
        tags.extend(self.raw_tags.clone());
        let mut v = json!({});
        if !tags.is_empty() {
            v["tags"] = json!(tags);
        }
        for (k, f) in [("harness", &self.harness), ("state", &self.state), ("node", &self.node), ("started_by", &self.started_by), ("controller_app", &self.controller_app)] {
            if let Some(f) = f {
                v[k] = json!(f);
            }
        }
        v
    }
}

// ------------------------------------------------------------------ errors

/// An agents call failed. `HumanHasControl` carries a [`Takeover`] that can run the call again
/// once the user releases control.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AgentError {
    #[error("{0}")]
    HumanHasControl(Box<Takeover>),
    #[error("{0}")]
    App(AppError),
}

impl AgentError {
    /// The wire error (`code`, `reason`, `message`).
    pub fn app_error(&self) -> &AppError {
        match self {
            AgentError::HumanHasControl(t) => &t.error,
            AgentError::App(e) => e,
        }
    }

    pub fn code(&self) -> ErrorCode { self.app_error().code }

    pub fn has_reason(&self, r: &str) -> bool { self.app_error().has_reason(r) }
}

impl From<AppError> for AgentError {
    fn from(e: AppError) -> Self { AgentError::App(e) }
}

impl From<RemoteError> for AgentError {
    fn from(e: RemoteError) -> Self { AgentError::App(e.into()) }
}

impl From<AgentError> for AppError {
    fn from(e: AgentError) -> Self {
        match e {
            AgentError::HumanHasControl(t) => t.error,
            AgentError::App(e) => e,
        }
    }
}

type Retry = Arc<dyn Fn() -> Result<Value, AgentError> + Send + Sync>;

/// `Busy human_has_control`: a human typed into the pane (§17.6).
#[derive(Clone, thiserror::Error)]
#[error("{error}")]
pub struct Takeover {
    pub session: AgentSession,
    pub error: AppError,
    retry: Retry,
}

impl std::fmt::Debug for Takeover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Takeover").field("session", &self.session.id()).field("error", &self.error).finish_non_exhaustive() }
}

impl Takeover {
    /// Wait until the user releases control (or the human goes idle; `None` = no limit), then run
    /// the same call again → its result.
    pub fn retry_after_release(&self, timeout: Option<Duration>) -> Result<Value, AgentError> {
        self.session.wait_for(|r, _| r.mode == "auto" || r.exited.is_some() || (r.mode == "human" && r.yield_policy == Some(YieldPolicy::Continue)), timeout)?;
        (self.retry)()
    }
}

// ------------------------------------------------------------------ the node calls go to

/// Where an [`Agents`] runs its calls: this node (the app socket) or another (`remote.call`).
#[derive(Clone)]
enum Port {
    Local(App),
    Node(App, Machine),
}

impl Port {
    fn app(&self) -> &App {
        match self {
            Port::Local(a) | Port::Node(a, _) => a,
        }
    }

    /// The node, `None` = this one.
    fn node(&self) -> Option<&str> {
        match self {
            Port::Local(_) => None,
            Port::Node(_, m) => Some(m.node()),
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, AgentError> { self.call_within(method, params, None) }

    fn call_within(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, AgentError> {
        match self {
            Port::Local(a) => Ok(a.inner.call(method, params, timeout.unwrap_or(CALL_TIMEOUT))?),
            Port::Node(_, m) => {
                let m = match timeout {
                    Some(t) => m.clone().with_timeout(t),
                    None => m.clone(),
                };
                Ok(m.call(method, params)?)
            }
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(what: &str, v: Value) -> Result<T, AgentError> { serde_json::from_value(v).map_err(|e| AgentError::App(AppError::bad_reply(what, e))) }

// ------------------------------------------------------------------ tools

/// What a tool handler gets besides the arguments.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// The agent session that called it.
    pub session: String,
    /// The tool's name (without the `mmux__<app>__` prefix).
    pub tool: String,
    /// The node the call came from (the session's).
    pub from: String,
    pub msg: InboundMsg,
}

type ToolHandler = Arc<dyn Fn(Value, &ToolCall) -> Result<Value, AppError> + Send + Sync>;

/// A tool the agent sees as `mmux__<app>__<name>` (§17.7); its handler runs in this process. The
/// reply: a string → text; an object → text + structuredContent; `{content, isError}` as given. An
/// `Err`, a panic, or running past `timeout` (default 60 s, ≤ 600 s) → an `isError` result.
#[derive(Clone)]
pub struct Tool {
    /// `[a-z0-9_]{1,48}`.
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub input: Value,
    pub timeout: Option<Duration>,
    handler: ToolHandler,
}

impl std::fmt::Debug for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Tool").field("name", &self.name).field("timeout", &self.timeout).finish_non_exhaustive() }
}

impl Tool {
    pub fn new<F>(name: &str, description: &str, handler: F) -> Tool
    where
        F: Fn(Value, &ToolCall) -> Result<Value, AppError> + Send + Sync + 'static,
    {
        Tool { name: name.to_owned(), description: description.to_owned(), input: json!({"type": "object"}), timeout: None, handler: Arc::new(handler) }
    }

    pub fn input(mut self, schema: Value) -> Tool {
        self.input = schema;
        self
    }

    pub fn timeout(mut self, t: Duration) -> Tool {
        self.timeout = Some(t.min(TOOL_TIMEOUT_MAX));
        self
    }

    fn decl(&self) -> Value {
        let mut d = json!({"name": self.name, "description": self.description, "input_schema": self.input});
        if let Some(t) = self.timeout {
            d["timeout_ms"] = json!(t.as_millis() as u64);
        }
        d
    }
}

struct SessionTools {
    /// `None` = this node.
    node: Option<String>,
    tools: BTreeMap<String, Tool>,
}

/// The app's tool handlers by session (a field of the app; outlives reconnects).
#[derive(Default)]
pub(crate) struct Registry {
    sessions: Mutex<HashMap<String, SessionTools>>,
    /// Tools of `agents.start` calls in flight (the agent may call before the start returns).
    pending: Mutex<Vec<(u64, Vec<Tool>)>>,
    next: AtomicU64,
    serving: AtomicBool,
}

impl Registry {
    fn add(&self, session: &str, node: Option<&str>, tools: &[Tool]) {
        let mut g = lock(&self.sessions);
        let e = g.entry(session.to_owned()).or_insert_with(|| SessionTools { node: node.map(str::to_owned), tools: BTreeMap::new() });
        for t in tools {
            e.tools.insert(t.name.clone(), t.clone());
        }
    }

    fn remove(&self, session: &str, names: Option<&[String]>) {
        let mut g = lock(&self.sessions);
        match names {
            None => {
                g.remove(session);
            }
            Some(ns) => {
                if let Some(e) = g.get_mut(session) {
                    for n in ns {
                        e.tools.remove(n);
                    }
                    if e.tools.is_empty() {
                        g.remove(session);
                    }
                }
            }
        }
    }

    fn find(&self, session: &str, name: &str) -> Option<Tool> {
        let g = lock(&self.sessions);
        if let Some(t) = g.get(session).and_then(|e| e.tools.get(name)) {
            return Some(t.clone());
        }
        if let Some(t) = lock(&self.pending).iter().flat_map(|(_, ts)| ts.iter()).find(|t| t.name == name) {
            return Some(t.clone());
        }
        g.values().find_map(|e| e.tools.get(name).cloned())
    }

    /// One `agent.tool.<name>` request.
    fn dispatch(&self, msg: InboundMsg) -> Result<Value, AppError> {
        let name = msg.topic.strip_prefix(TOOL_TOPIC).unwrap_or(&msg.topic).to_owned();
        let session = msg.data.get("session").and_then(Value::as_str).unwrap_or_default().to_owned();
        let args = msg.data.get("args").cloned().unwrap_or_else(|| json!({}));
        let tool = self.find(&session, &name).ok_or_else(|| AppError::new(ErrorCode::NotFound, format!("no handler for agent tool {name}")))?;
        let limit = tool.timeout.unwrap_or(TOOL_TIMEOUT).min(TOOL_TIMEOUT_MAX);
        let call = ToolCall { session, tool: name.clone(), from: msg.from.clone(), msg };
        let (tx, rx) = mpsc::channel();
        let h = tool.handler.clone();
        thread::Builder::new()
            .name(format!("mmux-agent-tool-{name}"))
            .spawn(move || {
                let r = catch_unwind(AssertUnwindSafe(|| h(args, &call))).unwrap_or_else(|_| Err(AppError::new(ErrorCode::Internal, format!("agent tool {} panicked", call.tool))));
                let _ = tx.send(r);
            })
            .map_err(|e| AppError::new(ErrorCode::Internal, e.to_string()))?;
        match rx.recv_timeout(limit) {
            Ok(r) => r,
            Err(_) => Err(AppError::new(ErrorCode::Timeout, format!("agent tool {name}: no result within {} ms", limit.as_millis()))),
        }
    }

    /// `bus.serve("agent.tool.*")` once; a role without it in `serve` gets a clear error.
    fn ensure_serving(self: &Arc<Self>, app: &App) -> Result<(), AgentError> {
        if self.serving.load(Ordering::SeqCst) {
            return Ok(());
        }
        let reg = self.clone();
        match app.serve(TOOL_PATTERN, move |m| reg.dispatch(m)) {
            Ok(()) => {
                self.serving.store(true, Ordering::SeqCst);
                Ok(())
            }
            Err(e) if e.code == ErrorCode::InvalidParams => Err(AgentError::App(
                AppError::new(ErrorCode::InvalidParams, format!("role {} of app {} must declare serve = [\"{TOOL_PATTERN}\"] in app.toml to give agents tools (CONTRACTS §17.7): {}", app.role(), app.app(), e.message)).with_reason(SERVE_MISSING),
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// `agents.tools.add` for `session` again on `client` (after a reconnect or a stream reopen).
    /// A session that is gone, exited or no longer ours is forgotten.
    fn re_add(&self, client: &Client, session: &str) {
        let (node, decls) = {
            let g = lock(&self.sessions);
            let Some(e) = g.get(session) else { return };
            (e.node.clone(), e.tools.values().map(Tool::decl).collect::<Vec<_>>())
        };
        if decls.is_empty() {
            return;
        }
        let p = json!({"session": session, "tools": decls});
        let r = match &node {
            None => client.call_timeout("agents.tools.add", p, CALL_TIMEOUT),
            Some(n) => client.call_timeout("remote.call", json!({"node": n, "method": "agents.tools.add", "params": p, "timeout_ms": CALL_TIMEOUT.as_millis() as u64}), CALL_TIMEOUT + Duration::from_secs(2)),
        };
        if let Err(e) = r {
            if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) {
                self.remove(session, None);
            }
        }
    }
}

/// The app socket came back after a daemon restart (`app.rs` reattach): the daemon's tool tables
/// are empty, so every session's tools are added again (on a thread; the pump goes on).
pub(crate) fn reconnected(reg: &Arc<Registry>, client: &'static Client) {
    if lock(&reg.sessions).is_empty() {
        return;
    }
    let reg = reg.clone();
    let _ = thread::Builder::new().name("mmux-agent-tools-readd".into()).spawn(move || {
        let ids: Vec<String> = lock(&reg.sessions).keys().cloned().collect();
        for id in ids {
            reg.re_add(client, &id);
        }
    });
}

// ------------------------------------------------------------------ start / attach options

/// `agents.start` (§17.5). `StartOpts::new("claude").prompt("…").tag("bead", "7").tool(t)`.
#[derive(Debug, Clone, Default)]
pub struct StartOpts {
    /// `claude` | `codex` | `generic` (argv in `args`).
    pub harness: String,
    pub prompt: Option<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub model: Option<String>,
    /// `generic`: the argv; others: extra flags.
    pub args: Vec<String>,
    /// The mmux Session to put the pane in (default: the app's own).
    pub session: Option<String>,
    /// This app's tags (stored as `<app>/<key>`).
    pub tags: BTreeMap<String, String>,
    pub tools: Vec<Tool>,
    pub yield_policy: Option<YieldPolicy>,
}

impl StartOpts {
    pub fn new(harness: &str) -> StartOpts { StartOpts { harness: harness.to_owned(), ..Default::default() } }

    pub fn prompt(mut self, p: &str) -> Self {
        self.prompt = Some(p.to_owned());
        self
    }

    pub fn cwd(mut self, c: &str) -> Self {
        self.cwd = Some(c.to_owned());
        self
    }

    pub fn model(mut self, m: &str) -> Self {
        self.model = Some(m.to_owned());
        self
    }

    pub fn args<S: AsRef<str>>(mut self, a: &[S]) -> Self {
        self.args = a.iter().map(|s| s.as_ref().to_owned()).collect();
        self
    }

    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.insert(k.to_owned(), v.to_owned());
        self
    }

    pub fn tag(mut self, k: &str, v: &str) -> Self {
        self.tags.insert(k.to_owned(), v.to_owned());
        self
    }

    pub fn tool(mut self, t: Tool) -> Self {
        self.tools.push(t);
        self
    }

    pub fn yield_policy(mut self, y: YieldPolicy) -> Self {
        self.yield_policy = Some(y);
        self
    }

    fn to_wire(&self) -> Value {
        let mut p = json!({"harness": self.harness});
        if let Some(v) = &self.prompt {
            p["prompt"] = json!(v);
        }
        if let Some(v) = &self.cwd {
            p["cwd"] = json!(v);
        }
        if !self.env.is_empty() {
            p["env"] = json!(self.env);
        }
        if let Some(v) = &self.model {
            p["model"] = json!(v);
        }
        if !self.args.is_empty() {
            p["args"] = json!(self.args);
        }
        if let Some(v) = &self.session {
            p["session"] = json!(v);
        }
        if !self.tags.is_empty() {
            p["tags"] = json!(self.tags);
        }
        if !self.tools.is_empty() {
            p["tools"] = Value::Array(self.tools.iter().map(Tool::decl).collect());
        }
        if let Some(y) = self.yield_policy {
            p["yield"] = json!(y);
        }
        p
    }
}

/// What `attach` takes: a session id (`as-…`) or a pane id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachTarget {
    Session(String),
    Pane(String),
}

impl From<&str> for AttachTarget {
    /// `as-…` → a session, else a pane.
    fn from(s: &str) -> Self {
        if s.starts_with("as-") {
            AttachTarget::Session(s.to_owned())
        } else {
            AttachTarget::Pane(s.to_owned())
        }
    }
}

// ------------------------------------------------------------------ the API

/// Agent sessions on one node (`app.agents()`, `app.machine(n).agents()`), plus the older
/// per-pane calls (`list`, `wait`, `wait_done`: legacy, f16).
#[derive(Clone)]
pub struct Agents {
    port: Port,
}

impl std::fmt::Debug for Agents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Agents").field("node", &self.port.node()).finish_non_exhaustive() }
}

impl App {
    /// Agent sessions on this node (§17); [`Machine::agents`] for another node.
    pub fn agents(&self) -> Agents { Agents { port: Port::Local(self.clone()) } }
}

impl Machine {
    /// Agent sessions on this machine's node (§17, §18).
    pub fn agents(&self) -> Agents { Agents { port: Port::Node(self.app_handle().clone(), self.clone()) } }
}

impl Machines {
    /// `agents.sessions.list` on every node → one result per node (records as JSON).
    pub fn agents_sessions_list(&self, filter: &SessionFilter) -> Vec<NodeResult> {
        let f = filter.clone();
        self.each(move |m| m.agents().sessions_list(&f).map(|v| serde_json::to_value(v).unwrap_or(Value::Null)).map_err(|e| RemoteError::classify(m.node(), e.into())))
    }
}

impl Agents {
    fn reg(&self) -> &Arc<Registry> { &self.port.app().inner.agent_tools }

    /// The node (`None` = this one).
    pub fn node(&self) -> Option<&str> { self.port.node() }

    /// Start an interactive agent session this app controls (grant `agents.spawn`; with tools also
    /// `agents.tools` and the role's `serve = ["agent.tool.*"]`, checked before anything starts).
    pub fn start(&self, opts: StartOpts) -> Result<AgentSession, AgentError> {
        let reg = self.reg().clone();
        if !opts.tools.is_empty() {
            reg.ensure_serving(self.port.app())?;
        }
        let ticket = reg.next.fetch_add(1, Ordering::SeqCst);
        if !opts.tools.is_empty() {
            lock(&reg.pending).push((ticket, opts.tools.clone()));
        }
        let r = self.port.call("agents.start", opts.to_wire());
        lock(&reg.pending).retain(|(t, _)| *t != ticket);
        let rec: SessionRecord = parse("agents.start", r?)?;
        if !opts.tools.is_empty() {
            reg.add(&rec.id, self.port.node(), &opts.tools);
        }
        Ok(AgentSession::new(self.clone(), rec))
    }

    /// Control a running session or the agent in a pane (grant `agents.control`), optionally with
    /// a yield policy and tools.
    pub fn attach(&self, target: impl Into<AttachTarget>, yield_policy: Option<YieldPolicy>, tools: Vec<Tool>) -> Result<AgentSession, AgentError> {
        let mut p = match target.into() {
            AttachTarget::Session(s) => json!({"session": s}),
            AttachTarget::Pane(p) => json!({"pane": p}),
        };
        if let Some(y) = yield_policy {
            p["yield"] = json!(y);
        }
        let s = AgentSession::new(self.clone(), parse("agents.attach", self.port.call("agents.attach", p)?)?);
        if !tools.is_empty() {
            s.tools_add(tools)?;
        }
        Ok(s)
    }

    /// A handle without attaching (read it; control verbs need this app to control it).
    pub fn session(&self, id: &str) -> AgentSession { AgentSession::new(self.clone(), SessionRecord { id: id.to_owned(), ..Default::default() }) }

    /// Records matching `filter` (grant `agents.read`).
    pub fn sessions_list(&self, filter: &SessionFilter) -> Result<Vec<SessionRecord>, AgentError> { parse("agents.sessions.list", self.port.call("agents.sessions.list", filter.to_wire(self.port.app().app()))?) }

    pub fn sessions_get(&self, id: &str) -> Result<SessionRecord, AgentError> { parse("agents.sessions.get", self.port.call("agents.sessions.get", json!({"session": id}))?) }

    /// The matching records, then every change, as an iterator (reopens after a daemon restart:
    /// the snapshot comes again).
    pub fn sessions_watch(&self, filter: &SessionFilter) -> SessionWatch { SessionWatch { stream: Lines::new(self.port.clone(), "agents.watch", filter.to_wire(self.port.app().app())) } }

    /// `sessions_watch` on a thread, calling `cb` for every change until [`WatchHandle::stop`].
    pub fn sessions_watch_with<F>(&self, filter: &SessionFilter, cb: F) -> WatchHandle
    where
        F: Fn(SessionChange) + Send + 'static,
    {
        let mut w = self.sessions_watch(filter);
        let stop = w.stream.stop.clone();
        let t = thread::Builder::new().name("mmux-agents-watch".into()).spawn(move || {
            for c in w.by_ref() {
                match c {
                    Ok(c) => cb(c),
                    Err(_) => return,
                }
            }
        });
        WatchHandle { stop, thread: t.ok() }
    }

    /// Legacy (f16): agents the engine sees on this node (or in `pane`). Prefer [`Agents::sessions_list`].
    pub fn list(&self, pane: Option<&str>) -> Result<Vec<Value>, AgentError> {
        match &self.port {
            Port::Local(a) => Ok(a.agents_list(pane)?),
            Port::Node(_, m) => Ok(m.agents_list(pane)?),
        }
    }

    /// Legacy (f16): until the pane's agent is in one of `states`.
    pub fn wait(&self, pane: &str, states: &[&str], timeout: Option<Duration>) -> Result<Value, AgentError> {
        match &self.port {
            Port::Local(a) => Ok(a.agents_wait(pane, states, timeout)?),
            Port::Node(_, m) => Ok(m.agents_wait(pane, states, timeout.unwrap_or(Duration::from_secs(3600)))?),
        }
    }

    /// Legacy (f16): until the pane's agent is done. Prefer [`AgentSession::wait_done`].
    pub fn wait_done(&self, pane: &str, timeout: Option<Duration>) -> Result<Value, AgentError> { self.wait(pane, &["done"], timeout) }
}

/// A running [`Agents::sessions_watch_with`].
pub struct WatchHandle {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl WatchHandle {
    /// Stop watching (the callback is not called again once this returns).
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) { self.stop.store(true, Ordering::SeqCst); }
}

// ------------------------------------------------------------------ one session

/// `wait_done` → today's `AgentDone` shape (`agent`, `summary`) plus the record.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionDone {
    /// The pane's `AgentInfo` (or one made from the record once the pane is gone).
    pub agent: Value,
    /// The agent's last detail line.
    pub summary: String,
    pub session: SessionRecord,
}

/// A handle on one agent session. Cheap to clone.
#[derive(Clone)]
pub struct AgentSession {
    agents: Agents,
    record: Arc<Mutex<SessionRecord>>,
}

impl std::fmt::Debug for AgentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("AgentSession").field("id", &self.id()).field("node", &self.agents.node()).finish_non_exhaustive() }
}

impl AgentSession {
    fn new(agents: Agents, rec: SessionRecord) -> AgentSession { AgentSession { agents, record: Arc::new(Mutex::new(rec)) } }

    pub fn id(&self) -> String { lock(&self.record).id.clone() }

    /// The last record seen (updated by calls, `refresh`, `wait_for`).
    pub fn record(&self) -> SessionRecord { lock(&self.record).clone() }

    pub fn pane(&self) -> String { lock(&self.record).pane.clone() }

    /// The node the session runs on.
    pub fn node(&self) -> String {
        let n = lock(&self.record).node.clone();
        if !n.is_empty() {
            return n;
        }
        self.agents.node().map(str::to_owned).unwrap_or_else(|| self.agents.port.app().node().to_owned())
    }

    /// This app's own tags (the `<app>/` prefix removed).
    pub fn own_tags(&self) -> BTreeMap<String, String> { lock(&self.record).own_tags(self.agents.port.app().app()) }

    fn set(&self, r: SessionRecord) -> SessionRecord {
        *lock(&self.record) = r.clone();
        r
    }

    /// `agents.sessions.get`.
    pub fn refresh(&self) -> Result<SessionRecord, AgentError> { Ok(self.set(self.agents.sessions_get(&self.id())?)) }

    /// A control verb; `Busy human_has_control` → [`AgentError::HumanHasControl`].
    fn control(&self, method: &'static str, extra: Value) -> Result<Value, AgentError> {
        let mut p = json!({"session": self.id()});
        if let (Some(m), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        let port = self.agents.port.clone();
        let run: Retry = Arc::new(move || port.call(method, p.clone()));
        match run() {
            Err(AgentError::App(e)) if e.has_reason(HUMAN_HAS_CONTROL) => Err(AgentError::HumanHasControl(Box::new(Takeover { session: self.clone(), error: e, retry: run }))),
            r => r,
        }
    }

    /// Type `text` into the agent as a prompt.
    pub fn send(&self, text: &str) -> Result<(), AgentError> { self.control("agents.send", json!({"text": text})).map(|_| ()) }

    /// Approve the permission prompt `id` (from a `permission` event); grant `agents.approve`.
    pub fn approve(&self, id: &str) -> Result<(), AgentError> { self.control("agents.approve", json!({"id": id})).map(|_| ()) }

    pub fn deny(&self, id: &str) -> Result<(), AgentError> { self.control("agents.deny", json!({"id": id})).map(|_| ()) }

    /// End the agent's current turn.
    pub fn interrupt(&self) -> Result<(), AgentError> { self.control("agents.interrupt", json!({})).map(|_| ()) }

    /// Stop the agent (a pane the session spawned is killed).
    pub fn stop(&self) -> Result<(), AgentError> { self.control("agents.stop", json!({})).map(|_| ()) }

    /// Resume an exited session with its harness session id → the new session (tools carried over).
    pub fn resume(&self) -> Result<AgentSession, AgentError> {
        let rec: SessionRecord = parse("agents.resume", self.control("agents.resume", json!({}))?)?;
        let next = AgentSession::new(self.agents.clone(), rec);
        let old: Vec<Tool> = lock(&self.agents.reg().sessions).get(&self.id()).map(|e| e.tools.values().cloned().collect()).unwrap_or_default();
        if !old.is_empty() {
            next.tools_add(old)?;
            self.agents.reg().remove(&self.id(), None);
        }
        Ok(next)
    }

    /// Set / remove this app's tags (stored as `<app>/<key>`) → the record.
    pub fn tag(&self, set: &[(&str, &str)], remove: &[&str]) -> Result<SessionRecord, AgentError> {
        let set: BTreeMap<&str, &str> = set.iter().copied().collect();
        let v = self.agents.port.call("agents.tag", json!({"session": self.id(), "set": set, "remove": remove}))?;
        Ok(self.set(parse("agents.tag", v)?))
    }

    /// Stop controlling the session; this app's tools in it go away.
    pub fn detach(&self) -> Result<(), AgentError> {
        self.agents.port.call("agents.detach", json!({"session": self.id()}))?;
        self.agents.reg().remove(&self.id(), None);
        Ok(())
    }

    /// Tools the agent can call, handled in this process (grant `agents.tools`; the role serves
    /// `agent.tool.*`).
    pub fn tools_add(&self, tools: Vec<Tool>) -> Result<(), AgentError> {
        let reg = self.agents.reg().clone();
        reg.ensure_serving(self.agents.port.app())?;
        let id = self.id();
        reg.add(&id, self.agents.node(), &tools);
        let decls: Vec<Value> = tools.iter().map(Tool::decl).collect();
        if let Err(e) = self.agents.port.call("agents.tools.add", json!({"session": id, "tools": decls})) {
            reg.remove(&id, Some(&tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>()));
            return Err(e);
        }
        Ok(())
    }

    pub fn tools_remove(&self, names: &[&str]) -> Result<(), AgentError> {
        self.agents.port.call("agents.tools.remove", json!({"session": self.id(), "names": names}))?;
        self.agents.reg().remove(&self.id(), Some(&names.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        Ok(())
    }

    /// Events with seq > `since` (0: the ring's replay, then live), in order. A dropped stream
    /// (EOF, `lagged`, daemon restart) reopens from the last seq seen: nothing missed or repeated.
    pub fn events(&self, since: u64) -> EventStream {
        let stream = Lines::new(self.agents.port.clone(), "agents.events", json!({"session": self.id(), "since_seq": since}));
        EventStream { stream, session: self.clone(), last: since, gaps: 0, ended: false }
    }

    /// Until `cond(record, event)` holds (checked on the record now, then after every event) →
    /// the record. `timeout: None` = no limit.
    pub fn wait_for<F>(&self, cond: F, timeout: Option<Duration>) -> Result<SessionRecord, AgentError>
    where
        F: Fn(&SessionRecord, Option<&AgentEvent>) -> bool,
    {
        let mut rec = self.refresh()?;
        if cond(&rec, None) {
            return Ok(rec);
        }
        let mut ev = self.events(rec.seq);
        let end = timeout.map(|t| Instant::now() + t);
        loop {
            let e = ev.next_until(end).ok_or_else(|| AgentError::App(AppError::new(ErrorCode::NotFound, format!("agent session {}: events ended", rec.id)).with_reason("exited")))??;
            rec.apply(&e);
            if cond(&rec, Some(&e)) {
                ev.close();
                return Ok(self.set(rec));
            }
        }
    }

    /// Until the session is in `state` (`done` also matches an exited session).
    pub fn wait_for_state(&self, state: &str, timeout: Option<Duration>) -> Result<SessionRecord, AgentError> { self.wait_for(|r, _| r.state == state || (state == "done" && r.exited.is_some()), timeout) }

    /// Until the agent finishes its turn (a `state: done` after the last prompt) or exits → today's
    /// `AgentDone` shape plus the record.
    pub fn wait_done(&self, timeout: Option<Duration>) -> Result<SessionDone, AgentError> {
        let rec0 = self.refresh()?;
        let mut rec = rec0.clone();
        let (mut done, mut detail) = (rec0.seq == 0 && (rec0.state == "done" || rec0.exited.is_some()), String::new());
        if !done {
            let mut ev = self.events(0);
            let end = timeout.map(|t| Instant::now() + t);
            loop {
                let e = ev.next_until(end).ok_or_else(|| AgentError::App(AppError::new(ErrorCode::NotFound, format!("agent session {}: events ended before done", rec.id)).with_reason("exited")))??;
                rec.apply(&e);
                match &e.kind {
                    EventKind::Prompt { .. } => done = false,
                    EventKind::State { state, detail: d } if state == "done" => {
                        done = true;
                        if let Some(d) = d {
                            detail = d.clone();
                        }
                    }
                    EventKind::Exited { .. } => done = true,
                    _ => {}
                }
                if done && e.seq >= rec0.seq {
                    ev.close();
                    break;
                }
            }
        }
        let agent = self.agents.port.call("agents.list", json!({"pane": rec.pane})).ok().and_then(|v| v.get("agents").and_then(Value::as_array).and_then(|a| a.first().cloned()));
        let agent = agent.unwrap_or_else(|| json!({"pane": rec.pane, "address": rec.address, "app": rec.harness, "label": rec.harness, "state": rec.state, "detail": if detail.is_empty() { Value::Null } else { json!(detail) }, "cwd": rec.cwd}));
        let summary = agent.get("detail").and_then(Value::as_str).map(str::to_owned).unwrap_or(detail);
        Ok(SessionDone { agent, summary, session: self.set(rec) })
    }
}

// ------------------------------------------------------------------ streams

/// One reopening NDJSON subscription (`agents.events` / `agents.watch` → `{path}`).
struct Lines {
    port: Port,
    method: &'static str,
    params: Value,
    conn: Option<(BufReader<UnixStream>, UnixStream)>,
    buf: Vec<u8>,
    opened: u64,
    stop: Arc<AtomicBool>,
}

enum Line {
    Item(Value),
    /// EOF or `{"error": "lagged"}`: the subscription ended; reopen.
    End,
}

impl Lines {
    fn new(port: Port, method: &'static str, params: Value) -> Lines { Lines { port, method, params, conn: None, buf: Vec::new(), opened: 0, stop: Arc::new(AtomicBool::new(false)) } }

    fn stopped(&self) -> bool { self.stop.load(Ordering::SeqCst) || self.port.app().is_stopped() }

    /// Open (with retries on relay_down / timeout / busy until `end`).
    fn open(&mut self, end: Option<Instant>) -> Result<(), AgentError> {
        let mut backoff = BACKOFF_MIN;
        loop {
            let err = match self.port.call(self.method, self.params.clone()) {
                Ok(v) => match v.get("path").and_then(Value::as_str) {
                    Some(p) => match UnixStream::connect(p) {
                        Ok(s) => {
                            let r = BufReader::new(s.try_clone().map_err(|e| AgentError::App(AppError::new(ErrorCode::Internal, e.to_string())))?);
                            self.conn = Some((r, s));
                            self.buf.clear();
                            self.opened += 1;
                            return Ok(());
                        }
                        Err(e) => AppError::new(ErrorCode::RelayDown, format!("stream socket: {e}")),
                    },
                    None => return Err(AgentError::App(AppError::bad_reply(self.method, &v))),
                },
                Err(e) => e.app_error().clone(),
            };
            if !err.is_retryable() || self.stopped() {
                return Err(err.into());
            }
            let left = end.map_or(backoff, |e| e.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(err.into());
            }
            if !sleep_unless(backoff.min(left), || self.stopped()) {
                return Err(err.into());
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }

    /// The next line before `end` (`Err(Timeout)` after it).
    fn read(&mut self, end: Option<Instant>) -> Result<Line, AgentError> {
        let (stop, app) = (self.stop.clone(), self.port.app().clone());
        let stopped = || stop.load(Ordering::SeqCst) || app.is_stopped();
        let Some((r, s)) = self.conn.as_mut() else { return Ok(Line::End) };
        loop {
            let t = match end {
                Some(e) => {
                    let left = e.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(AppError::new(ErrorCode::Timeout, format!("{}: nothing in time", self.method)).into());
                    }
                    Some(left.min(Duration::from_millis(250)))
                }
                None => Some(Duration::from_millis(250)),
            };
            let _ = s.set_read_timeout(t);
            match r.read_until(b'\n', &mut self.buf) {
                Ok(0) => {
                    self.conn = None;
                    return Ok(Line::End);
                }
                Ok(_) if self.buf.ends_with(b"\n") => {
                    let line = std::mem::take(&mut self.buf);
                    let text = String::from_utf8_lossy(&line);
                    if text.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(text.trim()) {
                        Ok(v) if v.get("error").is_some() => {
                            self.drop_conn();
                            return Ok(Line::End);
                        }
                        Ok(v) => return Ok(Line::Item(v)),
                        Err(_) => continue,
                    }
                }
                Ok(_) => continue, // a partial last line: more comes (or EOF)
                Err(e) if matches!(e.kind(), IoKind::WouldBlock | IoKind::TimedOut | IoKind::Interrupted) => {
                    if stopped() {
                        self.drop_conn();
                        return Ok(Line::End);
                    }
                }
                Err(_) => {
                    self.conn = None;
                    return Ok(Line::End);
                }
            }
        }
    }

    fn drop_conn(&mut self) {
        if let Some((_, s)) = self.conn.take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        self.buf.clear();
    }
}

/// Events of one session ([`AgentSession::events`]): an iterator that ends after `exited` (or
/// when the session is gone); `Err` only for a failure that cannot be retried.
pub struct EventStream {
    stream: Lines,
    session: AgentSession,
    last: u64,
    gaps: u64,
    ended: bool,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("EventStream").field("session", &self.session.id()).field("last", &self.last).finish_non_exhaustive() }
}

impl EventStream {
    /// The last seq delivered (the resume point).
    pub fn last_seq(&self) -> u64 { self.last }

    /// Times the stream reopened (EOF, lagged, daemon restart).
    pub fn reconnects(&self) -> u64 { self.stream.opened.saturating_sub(1) }

    /// Times the daemon's ring no longer held the next seq (older events dropped).
    pub fn gaps(&self) -> u64 { self.gaps }

    /// Stop: `next` returns `None`.
    pub fn close(&mut self) {
        self.ended = true;
        self.stream.drop_conn();
    }

    /// Drop the connection as a daemon restart would (tests): the next `next` reopens from `last_seq`.
    pub fn drop_connection(&mut self) { self.stream.drop_conn(); }

    /// The next event before `end` (`None` = no limit): `Some(Err(Timeout))` after it.
    pub fn next_until(&mut self, end: Option<Instant>) -> Option<Result<AgentEvent, AgentError>> {
        loop {
            if self.ended || self.stream.stopped() {
                return None;
            }
            if self.stream.conn.is_none() {
                let reopen = self.stream.opened > 0;
                self.stream.params["since_seq"] = json!(self.last);
                if let Err(e) = self.stream.open(end) {
                    if e.code() == ErrorCode::NotFound {
                        self.ended = true;
                        return None;
                    }
                    return Some(Err(e));
                }
                if reopen {
                    // the node may have restarted: its tool table is empty
                    let app = self.session.agents.port.app();
                    app.inner.agent_tools.re_add(app.inner.client(), &self.session.id());
                }
            }
            match self.stream.read(end) {
                Err(e) => return Some(Err(e)),
                Ok(Line::Item(v)) => {
                    let ev: AgentEvent = match serde_json::from_value(v) {
                        Ok(ev) => ev,
                        Err(_) => continue,
                    };
                    if ev.seq > self.last + 1 {
                        self.gaps += 1;
                    }
                    self.last = ev.seq;
                    if matches!(ev.kind, EventKind::Exited { .. }) {
                        self.ended = true;
                        self.stream.drop_conn();
                    }
                    return Some(Ok(ev));
                }
                Ok(Line::End) => {
                    // a session that ended earlier (nothing more comes), or a dropped stream: reopen
                    match self.session.refresh() {
                        Ok(r) if r.exited.is_some() && r.seq <= self.last => {
                            self.ended = true;
                            return None;
                        }
                        Err(e) if e.code() == ErrorCode::NotFound => {
                            self.ended = true;
                            return None;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

impl Iterator for EventStream {
    type Item = Result<AgentEvent, AgentError>;

    fn next(&mut self) -> Option<Self::Item> { self.next_until(None) }
}

impl Drop for EventStream {
    fn drop(&mut self) { self.stream.drop_conn(); }
}

/// [`Agents::sessions_watch`]: the snapshot, then every change.
pub struct SessionWatch {
    stream: Lines,
}

impl SessionWatch {
    /// The next change before `end` (`Some(Err(Timeout))` after it).
    pub fn next_until(&mut self, end: Option<Instant>) -> Option<Result<SessionChange, AgentError>> {
        loop {
            if self.stream.stopped() {
                return None;
            }
            if self.stream.conn.is_none() {
                if let Err(e) = self.stream.open(end) {
                    return Some(Err(e));
                }
            }
            match self.stream.read(end) {
                Err(e) => return Some(Err(e)),
                Ok(Line::Item(v)) => {
                    if let Ok(c) = serde_json::from_value::<SessionChange>(v) {
                        return Some(Ok(c));
                    }
                }
                Ok(Line::End) => {}
            }
        }
    }

    pub fn close(&mut self) {
        self.stream.stop.store(true, Ordering::SeqCst);
        self.stream.drop_conn();
    }
}

impl Iterator for SessionWatch {
    type Item = Result<SessionChange, AgentError>;

    fn next(&mut self) -> Option<Self::Item> { self.next_until(None) }
}

impl Drop for SessionWatch {
    fn drop(&mut self) { self.stream.drop_conn(); }
}
