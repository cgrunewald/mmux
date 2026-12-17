//! Injected MCP tools (harness/apps/CONTRACTS.md §17.5 `agents.tools.*`, §17.7; bead f54):
//! the per-session tool tables, their scoping, and how one `tools/call` reaches the app
//! instance that registered the tool.
//!
//! ```text
//!  agents.start{tools} / agents.tools.add ──► Entry{tools: mmux__<app>__<name> → (decl, owner)}
//!      (owner = the caller {app, role, node}; it must be the session's controller)
//!                                               │ version (watch) ──► every live bridge connection
//!                                               │                     notifications/tools/list_changed
//!  agent ─ stdio ─ `mmuxd mcp-bridge` ─ mcp.sock ─ mcp.rs ─ list() / call_tool()
//!                                                               │ visible(owner, record)? rate? (10/s)
//!                                                               ▼
//!      bus request {to: role:<app>/<role>, app, topic: agent.tool.<name>, data: {session, args}}
//!      local short-circuit or the hub (talk rules + the implicit agent -> <role> rule, talk.rs)
//!                                                               ▼
//!      reply ≤ 256 KiB → result; handler error / timeout / oversize → isError
//!      events: tool{source: mcp, name, phase: pre|post, ok, ms}
//! ```
//!
//! Scoping ([`visible`]): a tool is visible in a session only while the app instance that
//! registered it controls the session and its app still holds `agents.tools` on this node.
//! Detach, a new controller, the app's removal (no consent / grant revoked) and the
//! session's exit prune the table (a daemon-wide watcher on `agent.session` changes plus a
//! 1 s sweep) and tell live bridges `list_changed`; exit closes the session's socket.
//!
//! Tool arguments and results are never logged above trace: debug lines carry the session,
//! the tool name, ok and ms only.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};

use mmux_fleet::{consent::grants_for, Grant};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agent_session::{reason as why, AgentSession, AgentSessionId, Controller, EventKind, EventSource, SessionChange, ToolDecl, ToolPhase, ToolsAddParams, ToolsRemoveParams, TOPIC_SESSION},
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, ROLE_PREFIX},
    relay::{BusKind, BusPublishParams},
};
use serde_json::{json, Value as Json};
use tokio::sync::watch;

use super::{mcp, sessions::Caller};
use crate::{bus::AppOrigin, daemon::Daemon};

/// Tools are shown to the harness as `mmux__<app>__<name>`.
pub const NAME_PREFIX: &str = "mmux__";
/// A call is the bus request `agent.tool.<name>` to the registering role.
pub const TOPIC_PREFIX: &str = "agent.tool.";
/// Largest tool result (bytes of its JSON).
pub const MAX_RESULT: usize = 256 * 1024;
/// Tool calls per second per session (a burst of this many, refilled continuously).
pub const CALLS_PER_SEC: u32 = 10;
/// Handler timeout without a per-tool `timeout_ms`.
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// Longest per-tool `timeout_ms`.
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// Tools per session (all registrants).
pub const MAX_TOOLS: usize = 64;
/// How often tables are re-checked against records and grants (policy changes have no event).
const SWEEP_MS: u64 = 1_000;

/// `mmux__<app>__<name>`.
pub fn exposed_name(app: &str, name: &str) -> String { format!("{NAME_PREFIX}{app}__{name}") }

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn bad(m: impl Into<String>) -> RpcError { rpc(ErrorCode::InvalidParams, m) }

/// THE session scoping (§17.7): `owner`'s tool is visible in `rec` only while `owner` is the
/// session's controller (app, role and node) and the session runs; `granted` = the app still
/// holds `agents.tools` here.
fn visible(owner: &Controller, rec: &AgentSession, granted: bool) -> bool { rec.live() && granted && rec.controller.as_ref() == Some(owner) }

/// Does `app` hold `agents.tools` on this node now (consent present, not revoked)?
fn granted(d: &Daemon, app: &str) -> bool { holds(d, app, &Grant::AgentsTools) } // fu-agents: any grant (holds)

/// fu-agents: does `app` hold `g` on this node now (consent present, not revoked)?
fn holds(d: &Daemon, app: &str, g: &Grant) -> bool {
    let me = d.bus.node();
    d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(app).map(|cs| grants_for(cs, &me))).is_some_and(|gs| gs.contains(g))
}

#[derive(Debug, Clone)]
struct Tool {
    decl: ToolDecl,
    owner: Controller,
}

/// A token bucket: [`CALLS_PER_SEC`] burst, refilled continuously.
#[derive(Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn new() -> Bucket { Bucket { tokens: f64::from(CALLS_PER_SEC), at: Instant::now() } }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let cap = f64::from(CALLS_PER_SEC);
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * cap).min(cap);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// One session's table, its MCP socket and the version live bridges watch.
struct Entry {
    tools: BTreeMap<String, Tool>,
    version: watch::Sender<u64>,
    bucket: Bucket,
    socket: Option<mcp::Listener>,
}

impl Entry {
    fn new() -> Entry { Entry { tools: BTreeMap::new(), version: watch::channel(0).0, bucket: Bucket::new(), socket: None } }

    fn bump(&self) { self.version.send_modify(|v| *v += 1); }
}

/// The daemon's tool tables (a field of [`super::Agents`]).
#[derive(Default)]
pub struct Tools {
    inner: Mutex<HashMap<AgentSessionId, Entry>>,
    watcher: OnceLock<()>,
    conn: OnceLock<u64>,
    /// Start-of-session context per (app, dir) (`agents.context.set`; dir "" = machine-wide, else a
    /// canonical dir): (text, set at ms).
    context: Mutex<BTreeMap<(String, String), (String, u64)>>,
}

/// Longest start context one app may set (characters). Claude Code takes 10 000 per hook output,
/// Codex about 2 500 tokens: all apps together are cut at [`MAX_CONTEXT_TOTAL`].
pub const MAX_CONTEXT: usize = 4_000;
/// The joined start context a hook prints.
pub const MAX_CONTEXT_TOTAL: usize = 8_000;
/// Start contexts one app may hold (its machine-wide one + one per dir).
pub const MAX_CONTEXTS_PER_APP: usize = 32;
/// An app's start context goes away unless it sets it again within this long (a stopped or removed
/// app's text never lingers; a running app refreshes it).
pub const CONTEXT_TTL_MS: u64 = 120_000;

impl std::fmt::Debug for Tools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Tools").finish_non_exhaustive() }
}

/// What a `tools/call` came to.
#[derive(Debug, Clone, PartialEq)]
pub enum CallOutcome {
    /// The handler's reply (JSON, ≤ [`MAX_RESULT`]).
    Ok(Json),
    /// An MCP `isError` result with this text (handler error, timeout, oversize, rate).
    ToolError(String),
    /// No such tool visible in this session (JSON-RPC `-32602`).
    Unknown,
}

/// The session record (any caller may read it here: this is the daemon itself).
async fn record(d: &Arc<Daemon>, id: &AgentSessionId) -> Option<AgentSession> {
    // boxed: sessions::call reaches this file again (agents.tools.*)
    let v = Box::pin(super::sessions::call(d, &Caller::User, "agents.sessions.get", json!({"session": id}))).await.ok()?;
    serde_json::from_value(v).ok()
}

/// The session's MCP socket: `<daemon runtime dir>/agents/<id>/mcp.sock`.
pub fn socket_path(d: &Daemon, id: &AgentSessionId) -> PathBuf { mcp::socket_path(&d.cfg.socket, id) }

impl Tools {
    fn conn_id(&self, d: &Daemon) -> u64 { *self.conn.get_or_init(|| d.next_conn_id()) }

    /// The table's version for a bridge connection (`None` = no such session here).
    pub(crate) fn subscribe(&self, id: &AgentSessionId) -> Option<watch::Receiver<u64>> { self.inner.lock().unwrap().get(id).map(|e| e.version.subscribe()) }

    /// Open the session's MCP socket (once) and start the watcher (once per daemon).
    fn ensure_socket(&self, d: &Arc<Daemon>, id: &AgentSessionId) {
        self.watch(d);
        let mut g = self.inner.lock().unwrap();
        let e = g.entry(id.clone()).or_insert_with(Entry::new);
        if e.socket.is_some() {
            return;
        }
        let path = socket_path(d, id);
        match mcp::listen(d, id, &path) {
            Ok(l) => e.socket = Some(l),
            Err(err) => tracing::warn!(session = %id, path = %path.display(), err = %err, "agent tools: MCP socket bind failed"),
        }
    }

    /// Re-check `rec`'s table: prune what is no longer visible (bump), or end it (exited /
    /// removed: the entry, its socket and its bridges go).
    fn refresh(&self, d: &Daemon, rec: &AgentSession, removed: bool) {
        let mut g = self.inner.lock().unwrap();
        if removed || !rec.live() {
            if g.remove(&rec.id).is_some() {
                tracing::debug!(session = %rec.id, "agent tools: session ended; table and MCP socket closed");
            }
            return;
        }
        let Some(e) = g.get_mut(&rec.id) else { return };
        let mut grants: HashMap<String, bool> = HashMap::new();
        let before = e.tools.len();
        e.tools.retain(|_, t| {
            let ok = *grants.entry(t.owner.app.clone()).or_insert_with(|| granted(d, &t.owner.app));
            visible(&t.owner, rec, ok)
        });
        if e.tools.len() != before {
            tracing::debug!(session = %rec.id, removed = before - e.tools.len(), "agent tools: pruned (controller or grant changed)");
            e.bump();
        }
    }

    /// One daemon-wide task: `agent.session` changes and a periodic sweep keep tables scoped.
    fn watch(&self, d: &Arc<Daemon>) {
        if self.watcher.set(()).is_err() {
            return;
        }
        let weak: Weak<Daemon> = Arc::downgrade(d);
        let mut events = d.events.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(SWEEP_MS));
            loop {
                let ev = tokio::select! {
                    e = events.recv() => Some(e),
                    _ = tick.tick() => None,
                };
                let Some(d) = weak.upgrade() else { return };
                match ev {
                    Some(Ok(e)) if e.topic == TOPIC_SESSION => {
                        if let Ok(ch) = mmux_proto::value::from_value::<SessionChange>(&e.data) {
                            if d.agents.tools.inner.lock().unwrap().contains_key(&ch.session.id) {
                                d.agents.tools.refresh(&d, &ch.session, ch.removed);
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return,
                    Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) | None => {
                        d.agents.tools.sweep(&d).await;
                        d.agents.sessions.sync_allow(&d, None); // fu-agents: grants / bundles change without an event
                    }
                }
            }
        });
    }

    /// Re-check every table against its record.
    async fn sweep(&self, d: &Arc<Daemon>) {
        let ids: Vec<AgentSessionId> = self.inner.lock().unwrap().keys().cloned().collect();
        for id in ids {
            match record(d, &id).await {
                Some(rec) => self.refresh(d, &rec, false),
                None => {
                    self.inner.lock().unwrap().remove(&id);
                }
            }
        }
    }

    /// Insert `tools` for `owner` (validated already); live bridges hear of a change.
    fn insert(&self, id: &AgentSessionId, owner: &Controller, tools: &[ToolDecl]) -> Result<(), RpcError> {
        let mut g = self.inner.lock().unwrap();
        let e = g.entry(id.clone()).or_insert_with(Entry::new);
        let mut next = e.tools.clone();
        for t in tools {
            next.insert(exposed_name(&owner.app, &t.name), Tool { decl: t.clone(), owner: owner.clone() });
        }
        if next.len() > MAX_TOOLS {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("more than {MAX_TOOLS} tools in agent session {id}")));
        }
        let changed = next.len() != e.tools.len() || next.iter().any(|(k, t)| e.tools.get(k).is_none_or(|o| o.decl != t.decl || o.owner != t.owner));
        e.tools = next;
        if changed {
            e.bump();
        }
        Ok(())
    }

    /// The tools a bridge of `id` may see now (`tools/list` entries, by name).
    pub(crate) async fn list(&self, d: &Arc<Daemon>, id: &AgentSessionId) -> Vec<Json> {
        let Some(rec) = record(d, id).await else { return Vec::new() };
        self.refresh(d, &rec, false);
        let g = self.inner.lock().unwrap();
        let Some(e) = g.get(id) else { return Vec::new() };
        e.tools
            .iter()
            .filter(|(_, t)| visible(&t.owner, &rec, true))
            .map(|(name, t)| json!({"name": name, "description": t.decl.description, "inputSchema": serde_json::to_value(&t.decl.input_schema).unwrap_or_else(|_| json!({"type": "object"}))}))
            .collect()
    }

    /// One `tools/call` from a bridge of `id`: scope, rate, route, cap, events.
    pub(crate) async fn call_tool(&self, d: &Arc<Daemon>, id: &AgentSessionId, name: &str, args: Json) -> CallOutcome {
        let Some(rec) = record(d, id).await else { return CallOutcome::Unknown };
        self.refresh(d, &rec, false);
        let tool = {
            let mut g = self.inner.lock().unwrap();
            let Some(e) = g.get_mut(id) else { return CallOutcome::Unknown };
            let Some(t) = e.tools.get(name).filter(|t| visible(&t.owner, &rec, true)).cloned() else { return CallOutcome::Unknown };
            if !e.bucket.take() {
                tracing::debug!(session = %id, tool = name, "agent tools: rate limited ({CALLS_PER_SEC}/s)");
                return CallOutcome::ToolError(format!("rate limited: at most {CALLS_PER_SEC} tool calls per second per session (reason {})", reason::RATE));
            }
            t
        };
        let timeout_ms = tool.decl.timeout_ms.filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS);
        d.agent_session_event(rec.pane, EventSource::Mcp, EventKind::Tool { name: name.to_owned(), phase: ToolPhase::Pre, ok: None, ms: None });
        // the post event goes out however this ends (a cancelled call drops this future)
        let mut post = Post { d: d.clone(), pane: rec.pane, name: name.to_owned(), started: Instant::now(), ok: None };
        let origin = AppOrigin { app: tool.owner.app.clone(), role: tool.owner.role.clone(), node: d.bus.node(), conn: self.conn_id(d) };
        let params = BusPublishParams {
            topic: format!("{TOPIC_PREFIX}{}", tool.decl.name),
            kind: BusKind::Request,
            to: Some(format!("{ROLE_PREFIX}{}/{}", tool.owner.app, tool.owner.role)),
            data: json_to_mp(&json!({"session": id, "args": args})),
            timeout_ms,
            ..Default::default()
        };
        let r = tokio::time::timeout(Duration::from_millis(timeout_ms + 2_000), d.bus.publish_app(origin, params)).await;
        let out = match r {
            Err(_) => CallOutcome::ToolError(format!("{name}: no reply within {timeout_ms} ms")),
            Ok(Err(e)) => {
                let why = mmux_proto::fleet::reason_of(&e).map(|r| format!(" (reason {r})")).unwrap_or_default();
                let what = if e.code == ErrorCode::Timeout { format!("{name}: no reply within {timeout_ms} ms: ") } else { format!("{name} failed: ") };
                CallOutcome::ToolError(format!("{what}{}{why}", e.message))
            }
            Ok(Ok(p)) => {
                let v = p.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null);
                let n = serde_json::to_vec(&v).map(|b| b.len()).unwrap_or(usize::MAX);
                if n > MAX_RESULT {
                    CallOutcome::ToolError(format!("{name}: result is {n} bytes (max {MAX_RESULT}; reason {})", reason::TOO_LARGE))
                } else {
                    CallOutcome::Ok(v)
                }
            }
        };
        post.ok = Some(matches!(out, CallOutcome::Ok(_)));
        tracing::debug!(session = %id, tool = name, ok = post.ok, ms = post.started.elapsed().as_millis() as u64, "agent tool call");
        out
    }
}

/// Emits `tool{phase: post, ok, ms}` when the call ends (cancelled = `ok: false`).
struct Post {
    d: Arc<Daemon>,
    pane: mmux_proto::ids::PaneId,
    name: String,
    started: Instant,
    ok: Option<bool>,
}

impl Drop for Post {
    fn drop(&mut self) {
        let ms = self.started.elapsed().as_millis() as u64;
        self.d.agent_session_event(self.pane, EventSource::Mcp, EventKind::Tool { name: std::mem::take(&mut self.name), phase: ToolPhase::Post, ok: Some(self.ok.unwrap_or(false)), ms: Some(ms) });
    }
}

// ------------------------------------------------------------------ hooks + methods

/// A spawned session (agents.start / resume): open its MCP socket now, so a harness's bridge
/// finds it at launch.
pub(crate) fn session_started(d: &Arc<Daemon>, s: &AgentSession) {
    if s.live() {
        d.agents.tools.ensure_socket(d, &s.id);
    }
}

/// f52: when the app's manifest declares `[[roles.<r>.agent_tools]]` for the caller's role, only // f52
/// those names register (any other → `PermissionDenied` reason `denied`). A role that declares // f52
/// none (older manifests) keeps registering any valid tool; so does an app with no bundle here. // f52
pub(crate) fn check_declared(d: &Daemon, c: &Controller, tools: &[ToolDecl]) -> Result<(), RpcError> { // f52
    let Some(dir) = d.apps.bundles.active_dir(&c.app) else { return Ok(()) }; // f52
    let Ok(m) = crate::apps::compat::load_any(&dir) else { return Ok(()) }; // f52
    let declared = m.roles.get(&c.role).map(|r| r.agent_tools.as_slice()).unwrap_or_default(); // f52
    if declared.is_empty() { // f52
        return Ok(()); // f52
    } // f52
    match tools.iter().find(|t| !declared.iter().any(|x| x.name == t.name)) { // f52
        Some(t) => Err(fleet_error(ErrorCode::PermissionDenied, mmux_proto::fleet::reason::DENIED, format!("{}/{}: tool `{}` is not in the role's [[agent_tools]] ({})", c.app, c.role, t.name, declared.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", ")))), // f52
        None => Ok(()), // f52
    } // f52
} // f52

/// f43: the tools the harness may call without asking (§17.7 "pre-allowing the app's tools ... // f43
/// needs `agents.approve`"): only with `approve` (the app holds `agents.approve` here) and only // f43
/// tools the role declares in `[[agent_tools]]` (a role that declares none pre-allows nothing). // f43
/// fu-agents: every declared tool, not only those the start passed: a tool registered later // fu-agents
/// (`agents.tools.add`) or in a resumed session is allowed too (it can only register if declared, // fu-agents
/// f52). Exposed names (`mmux__<app>__<tool>`), sorted. // fu-agents
pub fn allow_list(app: &str, declared: &[String], approve: bool) -> Vec<String> { // fu-agents: no `tools`
    if !approve { // f43
        return Vec::new(); // f43
    } // f43
    let mut v: Vec<String> = declared.iter().map(|t| exposed_name(app, t)).collect(); // fu-agents
    v.sort(); // fu-agents
    v.dedup(); // fu-agents
    v // fu-agents
} // f43

/// fu-agents: what a session controlled by `c` pre-allows now: its role's declared tools while its // fu-agents
/// app holds `agents.approve` on this node (no controller: nothing). // fu-agents
pub(crate) fn allow_for(d: &Daemon, c: Option<&Controller>) -> Vec<String> { // fu-agents
    let Some(c) = c else { return Vec::new() }; // fu-agents
    allow_list(&c.app, &declared_names(d, c), holds(d, &c.app, &Grant::AgentsApprove)) // fu-agents
} // fu-agents

/// f43: the tool names `c`'s role declares in its active bundle here (none: no bundle / none declared). // f43
pub(crate) fn declared_names(d: &Daemon, c: &Controller) -> Vec<String> { // f43
    let Some(dir) = d.apps.bundles.active_dir(&c.app) else { return Vec::new() }; // f43
    let Ok(m) = crate::apps::compat::load_any(&dir) else { return Vec::new() }; // f43
    m.roles.get(&c.role).map(|r| r.agent_tools.iter().map(|t| t.name.clone()).collect()).unwrap_or_default() // f43
} // f43

/// `agents.start{tools}` (validated and granted by the start): the starter's tools.
pub(crate) fn register_start(d: &Arc<Daemon>, caller: &Caller, s: &AgentSession, tools: &[ToolDecl]) {
    let Caller::App(c) = caller else { return };
    if tools.is_empty() {
        return;
    }
    if let Err(e) = d.agents.tools.insert(&s.id, c, tools) {
        tracing::debug!(session = %s.id, err = %e, "agent tools at start rejected");
    }
}

/// `agents.tools.add{session, tools}` / `agents.tools.remove{session, names}` (grant checked
/// by the method table for apps).
pub async fn call(d: &Arc<Daemon>, caller: &Caller, method: &str, p: Json) -> Result<Json, RpcError> {
    let p = if p.is_null() { json!({}) } else { p };
    let tools = &d.agents.tools;
    match method {
        "agents.tools.add" => {
            let p: ToolsAddParams = serde_json::from_value(p).map_err(|e| bad(format!("params: {e}")))?;
            let Caller::App(c) = caller else { return Err(bad("agents.tools.add: tools belong to an app instance (it serves agent.tool.<name>); users have no handler")) };
            for t in &p.tools {
                t.validate().map_err(bad)?;
            }
            check_declared(d, c, &p.tools)?; // f52: only the manifest's declared tools
            let rec = record(d, &p.session).await.ok_or_else(|| rpc(ErrorCode::NotFound, format!("no agent session {}", p.session)))?;
            if !rec.live() {
                return Err(fleet_error(ErrorCode::NotFound, why::EXITED, format!("agent session {} has exited", rec.id)));
            }
            if !visible(c, &rec, true) {
                return Err(fleet_error(ErrorCode::PermissionDenied, why::NOT_CONTROLLER, format!("{}/{}@{} does not control agent session {}: tools exist only in sessions their app started or attached", c.app, c.role, c.node, rec.id)));
            }
            tools.insert(&rec.id, c, &p.tools)?;
            tools.ensure_socket(d, &rec.id);
            d.agents.sessions.sync_allow(d, Some(&rec.id)); // fu-agents: the session's pre-allowed tools follow its app now
            tracing::debug!(session = %rec.id, app = %c.app, n = p.tools.len(), "agent tools added");
            Ok(json!({}))
        }
        "agents.tools.remove" => {
            let p: ToolsRemoveParams = serde_json::from_value(p).map_err(|e| bad(format!("params: {e}")))?;
            let rec = record(d, &p.session).await.ok_or_else(|| rpc(ErrorCode::NotFound, format!("no agent session {}", p.session)))?;
            let mut g = tools.inner.lock().unwrap();
            let Some(e) = g.get_mut(&rec.id) else { return Ok(json!({})) };
            let before = e.tools.len();
            e.tools.retain(|exposed, t| {
                let named = p.names.iter().any(|n| *n == t.decl.name || n == exposed);
                let mine = match caller {
                    Caller::App(c) => t.owner == *c,
                    Caller::User => true, // users may remove any
                };
                !(named && mine)
            });
            if e.tools.len() != before {
                e.bump();
                tracing::debug!(session = %rec.id, removed = before - e.tools.len(), "agent tools removed");
            }
            Ok(json!({}))
        }
        // `mmux tool` (users only): the tools of the agent session in a pane, and calling one. An agent
        // someone started by hand has no MCP bridge; an app that attached to it gave it tools, and the
        // agent reaches them through its shell. Same scoping, rate and routing as an MCP call.
        "agents.tools.list" | "agents.tools.call" => {
            if matches!(caller, Caller::App(_)) {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method} is the user's (`mmux tool`); apps serve agent.tool.<name>")));
            }
            let p: PaneToolsParams = serde_json::from_value(p).map_err(|e| bad(format!("params: {e}")))?;
            let id = match (p.session, p.pane) {
                (Some(id), _) => id,
                (None, Some(pane)) => d.agents.sessions.by_pane(d, pane).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no agent session in pane {pane}: `mmux tool` works inside an agent's pane")))?,
                (None, None) => return Err(bad(format!("{method} needs `session` or `pane`"))),
            };
            let list = tools.list(d, &id).await;
            if method == "agents.tools.list" {
                return Ok(json!({"session": id, "tools": list}));
            }
            let want = p.name.filter(|n| !n.is_empty()).ok_or_else(|| bad("agents.tools.call needs `name`"))?;
            // the full name (mmux__<app>__<tool>) or the tool's own when only one app has it
            let names: Vec<&str> = list.iter().filter_map(|t| t["name"].as_str()).collect();
            let hits: Vec<&str> = names.iter().copied().filter(|n| *n == want || n.ends_with(&format!("__{want}"))).collect();
            let name = match hits.as_slice() {
                [one] => one.to_string(),
                [] => return Err(rpc(ErrorCode::NotFound, format!("no tool {want} in agent session {id} (it has: {})", if names.is_empty() { "none".to_owned() } else { names.join(", ") }))),
                many => return Err(bad(format!("{want} is ambiguous: {}", many.join(", ")))),
            };
            match tools.call_tool(d, &id, &name, p.args.unwrap_or_else(|| json!({}))).await {
                CallOutcome::Ok(v) => Ok(json!({"session": id, "tool": name, "ok": true, "result": v})),
                CallOutcome::ToolError(e) => Ok(json!({"session": id, "tool": name, "ok": false, "error": e})),
                CallOutcome::Unknown => Err(rpc(ErrorCode::NotFound, format!("no tool {name} in agent session {id}"))),
            }
        }
        // Start-of-session context: an app says what a new agent on this machine should know
        // (`agents.context.set {text}`, "" clears); the hooks `mmux agents hooks install` puts in
        // fetch it on SessionStart (`agents.context.get`, the user's) and hand it to the agent.
        "agents.context.set" => {
            let Caller::App(c) = caller else { return Err(bad("agents.context.set: the context belongs to an app (users write their own CLAUDE.md / AGENTS.md)")) };
            let text = p.get("text").and_then(Json::as_str).ok_or_else(|| bad("agents.context.set needs `text`"))?.trim().to_owned();
            if text.chars().count() > MAX_CONTEXT {
                return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("start context: at most {MAX_CONTEXT} characters")));
            }
            // `cwd`: the entry is for sessions started in that dir or below (an app working in
            // several dirs, e.g. a git worktree per project); none: machine-wide
            let dir = match p.get("cwd") {
                None | Some(Json::Null) => String::new(),
                Some(Json::String(s)) if s.starts_with('/') => context_dir(s),
                Some(_) => return Err(bad("agents.context.set: `cwd` is an absolute path")),
            };
            let now = crate::now_ms();
            let mut g = tools.context.lock().unwrap();
            g.retain(|_, (_, at)| now.saturating_sub(*at) < CONTEXT_TTL_MS);
            let key = (c.app.clone(), dir);
            if text.is_empty() {
                g.remove(&key);
            } else {
                if !g.contains_key(&key) && g.keys().filter(|(a, _)| *a == c.app).count() >= MAX_CONTEXTS_PER_APP {
                    return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("start context: at most {MAX_CONTEXTS_PER_APP} per app (text \"\" clears one)")));
                }
                g.insert(key, (text, now));
            }
            Ok(json!({}))
        }
        "agents.context.get" => {
            if matches!(caller, Caller::App(_)) {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, "agents.context.get is the user's (the agent hooks)"));
            }
            let cwd = p.get("cwd").and_then(Json::as_str).filter(|s| s.starts_with('/')).map(context_dir);
            Ok(json!({"text": tools.start_context(d, cwd.as_deref())}))
        }
        m => Err(rpc(ErrorCode::UnknownMethod, format!("{m} is not an agent tools method"))),
    }
}

impl Tools {
    /// Every app's start context on this node for a session started in `cwd`, joined (apps that
    /// still hold `agents.tools` here and refreshed within [`CONTEXT_TTL_MS`]), cut at
    /// [`MAX_CONTEXT_TOTAL`]; "" = none. Per app: its entry with the longest dir holding `cwd`, else
    /// its machine-wide one.
    pub(crate) fn start_context(&self, d: &Daemon, cwd: Option<&str>) -> String {
        let now = crate::now_ms();
        let mut g = self.context.lock().unwrap();
        g.retain(|_, (_, at)| now.saturating_sub(*at) < CONTEXT_TTL_MS);
        let mut out = String::new();
        for (app, text) in pick_contexts(g.iter().map(|((app, dir), (text, _))| (app.as_str(), dir.as_str(), text.as_str())), cwd) {
            if !granted(d, app) {
                continue;
            }
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(text);
        }
        if out.chars().count() > MAX_CONTEXT_TOTAL {
            out = out.chars().take(MAX_CONTEXT_TOTAL).collect();
        }
        out
    }
}

/// A context dir as it is compared: canonical when it exists (`/tmp` and `/private/tmp` are one
/// dir on macOS), no trailing `/`.
fn context_dir(p: &str) -> String {
    let c = std::fs::canonicalize(p).ok().and_then(|c| c.to_str().map(str::to_owned)).unwrap_or_else(|| p.to_owned());
    match c.trim_end_matches('/') {
        "" => "/".to_owned(),
        t => t.to_owned(),
    }
}

/// `dir` is `cwd` or one of its parents.
fn holds_dir(dir: &str, cwd: &str) -> bool { dir == "/" || cwd == dir || cwd.strip_prefix(dir).is_some_and(|r| r.starts_with('/')) }

/// Per app (in app order), the text for a session in `cwd`: its entry whose dir holds `cwd` with
/// the longest dir, else its machine-wide one (dir ""). Entries: `(app, dir, text)`.
fn pick_contexts<'a>(entries: impl Iterator<Item = (&'a str, &'a str, &'a str)>, cwd: Option<&str>) -> Vec<(&'a str, &'a str)> {
    let mut best: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    for (app, dir, text) in entries {
        let rank = match cwd {
            _ if dir.is_empty() => 0,
            Some(c) if holds_dir(dir, c) => 1 + dir.len(),
            _ => continue,
        };
        if best.get(app).is_none_or(|(r, _)| rank > *r) {
            best.insert(app, (rank, text));
        }
    }
    best.into_iter().map(|(a, (_, t))| (a, t)).collect()
}

/// `agents.tools.list` / `agents.tools.call` params (`mmux tool`).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PaneToolsParams {
    session: Option<AgentSessionId>,
    pane: Option<mmux_proto::ids::PaneId>,
    name: Option<String>,
    args: Option<Json>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_context_per_dir_longest_prefix_else_machine_wide() {
        let e = [("a", "", "a: machine"), ("a", "/w/alpha", "a: alpha"), ("a", "/w/alpha/sub", "a: sub"), ("a", "/w/beta", "a: beta"), ("b", "/w/alpha", "b: alpha")];
        let pick = |cwd: Option<&str>| pick_contexts(e.iter().copied(), cwd);
        assert_eq!(pick(None), [("a", "a: machine")]);
        assert_eq!(pick(Some("/w/alpha")), [("a", "a: alpha"), ("b", "b: alpha")]);
        assert_eq!(pick(Some("/w/alpha/sub/x")), [("a", "a: sub"), ("b", "b: alpha")]);
        assert_eq!(pick(Some("/w/alphabet")), [("a", "a: machine")], "a prefix of the name is not a parent dir");
        assert_eq!(pick(Some("/w/beta")), [("a", "a: beta")]);
        assert!(holds_dir("/", "/x") && !holds_dir("/w/a", "/w"));
    }

    fn ctl(app: &str, node: &str) -> Controller { Controller { app: app.into(), role: "r".into(), node: node.into() } }

    #[test]
    fn scoping_is_the_controller_node_included_and_the_grant() {
        let a = ctl("a", "n1");
        let rec = AgentSession { id: AgentSessionId::new(), controller: Some(a.clone()), ..Default::default() };
        assert!(visible(&a, &rec, true));
        assert!(!visible(&a, &rec, false), "grant revoked / app removed");
        assert!(!visible(&ctl("b", "n1"), &rec, true), "another app");
        assert!(!visible(&ctl("a", "n2"), &rec, true), "same app, another node");
        assert!(!visible(&a, &AgentSession { controller: None, ..rec.clone() }, true), "detached");
        assert!(!visible(&a, &AgentSession { exited: Some(Default::default()), ..rec }, true), "exited");
    }

    #[test]
    fn bucket_allows_a_burst_of_ten() {
        let mut b = Bucket::new();
        assert_eq!((0..15).filter(|_| b.take()).count(), 10);
        b.at -= Duration::from_millis(250);
        assert!(b.take() && b.take(), "refilled ~2.5 tokens");
    }

    #[test]
    fn f43_pre_allow_needs_the_grant_and_the_declaration() { // f43
        let declared = ["bead_note".to_owned(), "bead_done".to_owned()]; // fu-agents: what the start passed no longer matters
        assert_eq!(allow_list("bf", &declared, true), ["mmux__bf__bead_done", "mmux__bf__bead_note"], "every declared tool"); // fu-agents
        assert!(allow_list("bf", &declared, false).is_empty(), "no agents.approve: nothing"); // fu-agents
        assert!(allow_list("bf", &[], true).is_empty(), "nothing declared: nothing"); // fu-agents
    } // f43

    #[test]
    fn names_are_namespaced() {
        assert_eq!(exposed_name("beads", "claim"), "mmux__beads__claim");
    }
}
