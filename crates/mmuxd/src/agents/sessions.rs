//! Agent sessions in the daemon (harness/apps/CONTRACTS.md §17.1–17.3, 17.5,
//! 17.6; bead f49): one record per coding-agent run in a pane, its tags, its
//! ordered events, and the `agents.*` methods that start, watch and steer it.
//!
//! ```text
//!  detection engine (agents/mod.rs agent_emit) ─ on_engine_change ─┐ (detected agents get a record;
//!  agents.start ─ harness adapter launch ─ pane.spawn ─────────────┤  sources osc/hook/heuristic)
//!  client INPUT frames (server.rs) ─ on_human_input ───────────────┤ human_input + mode human
//!  pane exit / removal (agents_pane_gone) ─ on_pane_gone ──────────┤ exited{code}
//!  250 ms agents tick ─ tick ──────────────────────────────────────┘ human idle → auto, prune exited
//!        │
//!        ▼  Inner (one lock; seq assigned + broadcast under it: every subscriber sees one order)
//!     Rec{record, ring of RING events} ── Note::Event / Note::Record ──► agents.events / agents.watch
//!        │                                └► control socket topics agent.event / agent.session
//!        └► Store: a writer thread, records as JSON in redb (<state_dir>/agents/sessions/state.redb)
//!
//!  callers: app socket (appsock::handle → app_call, grants from the method table)
//!           mmux.call on another node (remotecall → appsock::handle / open_stream_for)
//!           control socket (control_call: the local user)
//!           mmux.agents.<method> bus requests from the roster's control node (the user, remotely)
//! ```
//!
//! Control verbs (send, approve, deny, interrupt, stop, detach) from an app need the
//! caller to be the session's controller `{app, role, node}` (`not_controller`) and, while
//! a human has control under `yield = pause`, are refused (`Busy human_has_control`).
//! Users (control socket, the control node) always may.
//!
//! Never logged above trace: prompt text, tool arguments, tag values, pane bytes. Debug
//! lines carry ids, event kinds and lengths only.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, Weak,
    },
    time::Duration,
};

use async_trait::async_trait;
use mmux_fleet::{consent::grants_for, Grant};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agent_session::{
        self as asn, reason as why, AgentEvent, AgentSession, AgentSessionId, AttachParams, Controller, EventKind, EventSource, EventsParams, EventsResult, Exited, Mode, PermissionParams, ResolvedBy,
        SendParams, SessionChange, SessionFilter, SessionRef, StartParams, StartedBy, StartedByKind, TagParams, Yield,
    },
    agents::{AgentSource, AgentState, AgentStateEvent},
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
    ids::{PaneId, SessionId},
    methods::{Call, PaneKillParams, PaneSpawnParams, PaneSpawnResult},
    model::{PaneKind, PaneState, Size},
    relay::BusMsg,
    value::Value,
    Event,
};
use serde_json::{json, Value as Json};
use tokio::sync::{broadcast, mpsc, watch};

use super::harness::{self, Harness, LaunchOpts};
use crate::{
    apps::appsock::{AppIdent, AppSink},
    bus::BusSink,
    daemon::Daemon,
    outq::ConnOut,
    server::ConnCtx,
};

/// Subscribers' broadcast depth (a slower one ends with `lagged` and re-subscribes from its seq).
const NOTE_DEPTH: usize = 4096;
/// Engine changes of a pane nobody claimed yet, while an `agents.start` is in flight: kept this long.
const DEFER_MS: u64 = 10_000;
/// At most one `human_input` event per session per this window (keystrokes are many).
const HUMAN_EVENT_EVERY_MS: u64 = 1_000;
/// The bus sink source of the control node's `mmux.agents.*` calls.
pub const SINK_SOURCE: &str = "agent-sessions";

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn bad(m: impl Into<String>) -> RpcError { rpc(ErrorCode::InvalidParams, m) }

// ------------------------------------------------------------------ config

/// `[agents] keep_exited_ms`, `[agents] human_idle_ms` in daemon.toml (beside the detection table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionsConfig {
    pub keep_exited_ms: u64,
    pub human_idle_ms: u64,
    /// #23: `[agents] start_ready_ms`: the longest a start prompt waits for its harness's ready
    /// hook ([`harness::Harness::waits_for_started_hook`]) before it is typed anyway.
    pub start_ready_ms: u64,
    /// #23: `[agents] start_confirm_ms`: after a typed start prompt (and the ready hook), how long
    /// until no `prompt` from a hook means it was lost and it is typed again (once).
    pub start_confirm_ms: u64,
}

/// #23: defaults of [`SessionsConfig::start_ready_ms`] / [`SessionsConfig::start_confirm_ms`].
pub const START_READY_MS: u64 = 30_000;
pub const START_CONFIRM_MS: u64 = 5_000;

impl Default for SessionsConfig {
    fn default() -> Self { Self { keep_exited_ms: asn::KEEP_EXITED_MS, human_idle_ms: asn::HUMAN_IDLE_MS, start_ready_ms: START_READY_MS, start_confirm_ms: START_CONFIRM_MS } } // #23: start_*
}

impl SessionsConfig {
    /// The two keys of `[agents]` in daemon.toml text (defaults for anything missing or bad).
    pub fn from_toml(s: &str) -> Self {
        let mut c = Self::default();
        let Ok(t) = toml::from_str::<toml::Table>(s) else { return c };
        let Some(a) = t.get("agents").and_then(|a| a.as_table()) else { return c };
        let ms = |k: &str| a.get(k).and_then(|v| v.as_integer()).filter(|v| *v >= 0).map(|v| v as u64);
        if let Some(v) = ms("keep_exited_ms") {
            c.keep_exited_ms = v;
        }
        if let Some(v) = ms("human_idle_ms") {
            c.human_idle_ms = v;
        }
        if let Some(v) = ms("start_ready_ms") { c.start_ready_ms = v; } // #23
        if let Some(v) = ms("start_confirm_ms") { c.start_confirm_ms = v; } // #23
        c
    }
}

// ------------------------------------------------------------------ store

/// One queued store write: (generation, session id, record JSON or `None` = delete).
type Write = (u64, String, Option<Json>);

/// Records as JSON in redb (`mmux_appstate` local KV), written by one thread. The file is
/// opened per batch and closed after, so a daemon started on the same state dir (re-exec,
/// tests) can read and write it once this one is idle.
struct Store {
    dir: PathBuf,
    tx: Mutex<Option<std::sync::mpsc::Sender<Write>>>,
    gen: AtomicU64,
    done: watch::Receiver<u64>,
    done_tx: Mutex<Option<watch::Sender<u64>>>,
}

impl Store {
    fn new(dir: PathBuf) -> Store {
        let (done_tx, done) = watch::channel(0);
        Store { dir, tx: Mutex::new(None), gen: AtomicU64::new(0), done, done_tx: Mutex::new(Some(done_tx)) }
    }

    fn open(dir: &Path) -> Result<mmux_appstate::AppStore, String> {
        let mut last = String::new();
        for _ in 0..100 {
            match mmux_appstate::AppStore::open(dir) {
                Ok(s) => return Ok(s),
                Err(e) => last = e.to_string(), // another owner (a previous daemon image) is writing
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(last)
    }

    /// Every stored record.
    fn load(&self) -> Vec<AgentSession> {
        if !self.dir.join(mmux_appstate::STATE_FILE).exists() {
            return Vec::new(); // nothing stored yet: create nothing (the writer creates it on the first record)
        }
        let store = match Self::open(&self.dir) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(dir = %self.dir.display(), err = %e, "agent sessions: store unreadable; starting empty");
                return Vec::new();
            }
        };
        let kv = store.kv(mmux_appstate::KvScope::Local);
        let (mut out, mut after) = (Vec::new(), None::<String>);
        loop {
            let page = match kv.list("", after.as_deref(), 500) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(err = %e, "agent sessions: store list failed");
                    break;
                }
            };
            let Some(last) = page.last().map(|e| e.key.clone()) else { break };
            for e in page {
                match serde_json::from_value::<AgentSession>(e.value) {
                    Ok(s) if s.id.as_str() == e.key => out.push(s),
                    _ => tracing::warn!(key = %e.key, "agent sessions: unreadable record skipped"),
                }
            }
            after = Some(last);
        }
        out
    }

    /// Queue a write (`None` = delete) → its generation (for [`Store::flush`]).
    fn put(&self, id: &str, v: Option<Json>) -> u64 {
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        let mut tx = self.tx.lock().unwrap();
        if tx.is_none() {
            let (t, rx) = std::sync::mpsc::channel();
            let (dir, done) = (self.dir.clone(), self.done_tx.lock().unwrap().take());
            if let Some(done) = done {
                let spawned = std::thread::Builder::new().name("mmuxd-agent-sessions".into()).spawn(move || Self::writer(dir, rx, done));
                if let Err(e) = spawned {
                    tracing::warn!(err = %e, "agent sessions: store writer thread failed to start");
                    return gen;
                }
                *tx = Some(t);
            }
        }
        if let Some(t) = tx.as_ref() {
            let _ = t.send((gen, id.to_owned(), v));
        }
        gen
    }

    fn writer(dir: PathBuf, rx: std::sync::mpsc::Receiver<Write>, done: watch::Sender<u64>) {
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            while let Ok(x) = rx.try_recv() {
                batch.push(x);
            }
            let top = batch.iter().map(|b| b.0).max().unwrap_or(0);
            let mut last: Vec<(String, Option<Json>)> = Vec::new();
            for (_, k, v) in batch {
                last.retain(|(kk, _)| *kk != k);
                last.push((k, v));
            }
            match Self::open(&dir) {
                Ok(store) => {
                    let kv = store.kv(mmux_appstate::KvScope::Local);
                    for (k, v) in last {
                        let r = match v {
                            Some(v) => kv.put(&k, &v, None, crate::now_ms()).map(|_| ()),
                            None => kv.delete(&k, None).map(|_| ()),
                        };
                        if let Err(e) = r {
                            tracing::warn!(session = %k, err = %e, "agent sessions: store write failed");
                        }
                    }
                }
                Err(e) => tracing::warn!(dir = %dir.display(), err = %e, "agent sessions: store unopenable; writes dropped"),
            }
            done.send_replace(top);
        }
    }

    /// Wait (≤ 5 s) until generation `gen` is on disk.
    async fn flush(&self, gen: u64) {
        let mut rx = self.done.clone();
        let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|g| *g >= gen)).await;
    }
}

// ------------------------------------------------------------------ registry

/// A change subscribers see (in the one order the registry made them).
#[derive(Debug, Clone)]
enum Note {
    Event(AgentEvent),
    Record(Box<SessionChange>),
}

/// Between the two keys that answer "trust this folder?" (move to Yes, then Enter).
const TRUST_KEY_GAP_MS: u64 = 250;

/// How long a start prompt waits for the human while the agent is blocked before its first prompt.
const START_BLOCKED_WAIT_MS: u64 = 60 * 60 * 1000;

struct Rec {
    s: AgentSession,
    ring: VecDeque<AgentEvent>,
    /// The source that set the state last, and when (§17.4 priority).
    state_src: Option<(EventSource, u64)>,
    /// Last human keystroke (ms) and last `human_input` event (ms).
    human_ms: u64,
    human_ev_ms: u64,
    /// The pane was spawned for this session (`agents.start` / `resume`): the session lives as
    /// long as the pane, and `stop` kills it.
    spawned: bool,
    /// Per-session files (adapter launch files), removed with the record.
    runtime_dir: Option<PathBuf>,
    /// fu-agents: the session's own claude `--settings` file (rewritten when its pre-allowed tools
    /// change) and the tools (exposed names) it allows now.
    settings: Option<PathBuf>,
    allow: Vec<String>,
    /// #23: the start prompt, until it is typed (it waits for the harness's ready hook).
    start_prompt: Option<String>,
    /// #23: when the first hook-sourced `started` or `idle` came (ms): the harness is up.
    hook_ready_ms: Option<u64>,
}

impl Rec {
    fn new(s: AgentSession) -> Rec { Rec { s, ring: VecDeque::new(), state_src: None, human_ms: 0, human_ev_ms: 0, spawned: false, runtime_dir: None, settings: None, allow: Vec::new(), start_prompt: None, hook_ready_ms: None } } // fu-agents: settings, allow; #23: start_prompt, hook_ready_ms
}

#[derive(Default)]
struct Inner {
    loaded: bool,
    recs: HashMap<AgentSessionId, Rec>,
    /// The live session of each pane.
    by_pane: HashMap<PaneId, AgentSessionId>,
    /// `agents.start` calls between spawning a pane and claiming it.
    pending: usize,
    /// Engine changes of unclaimed panes while `pending > 0`: (first seen ms, changes).
    deferred: HashMap<PaneId, (u64, Vec<AgentStateEvent>)>,
}

/// The daemon's agent session registry (a field of [`super::Agents`]).
pub struct Sessions {
    inner: Mutex<Inner>,
    /// fu-agents: one [`Sessions::sync_allow`] at a time (compute + rewrite outside `inner`).
    allow_sync: Mutex<()>,
    notes: broadcast::Sender<Note>,
    store: OnceLock<Store>,
    conn: OnceLock<Arc<ConnCtx>>,
}

impl Default for Sessions {
    fn default() -> Self { Self { inner: Mutex::default(), allow_sync: Mutex::default(), notes: broadcast::channel(NOTE_DEPTH).0, store: OnceLock::new(), conn: OnceLock::new() } } // fu-agents: allow_sync
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Sessions").finish_non_exhaustive() }
}

/// Who calls a method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// The local user (control socket) or the fleet's control node.
    User,
    /// An app instance `{app, role, node}` (local app socket, or another node through `mmux.call`).
    App(Controller),
}

impl Caller {
    fn app(&self) -> Option<&Controller> {
        match self {
            Caller::App(c) => Some(c),
            Caller::User => None,
        }
    }
}

/// This node's name (the bus's once attached, else the host name).
fn node_name(d: &Daemon) -> String { Some(d.bus.node()).filter(|n| !n.is_empty()).unwrap_or_else(|| d.hostname.clone()) }

fn map_source(s: AgentSource) -> EventSource {
    match s {
        AgentSource::Hook => EventSource::Hook,
        AgentSource::Osc => EventSource::Osc,
        AgentSource::Screen | AgentSource::Process => EventSource::Heuristic,
    }
}

/// Is pane `id` there with its program running? (`None` = gone; `Some(code)` = exited.)
fn pane_status(d: &Daemon, id: PaneId) -> Result<(), Option<i32>> {
    let Some(h) = d.pane(id) else { return Err(None) };
    let i = h.info.lock().unwrap();
    match &i.pane.exit_status {
        Some(st) => Err(st.code),
        None if i.pane.state == PaneState::Exited => Err(None),
        None => Ok(()),
    }
}

impl Sessions {
    /// The live session whose agent runs in `pane`, if any (`mmux tool` from inside a pane).
    pub(crate) fn by_pane(&self, d: &Daemon, pane: PaneId) -> Option<AgentSessionId> { self.lock(d).by_pane.get(&pane).cloned() }

    /// The registry, loaded from the store on first use.
    fn lock(&self, d: &Daemon) -> MutexGuard<'_, Inner> {
        let mut g = self.inner.lock().unwrap();
        if !g.loaded {
            g.loaded = true;
            let store = self.store.get_or_init(|| Store::new(d.cfg.state_dir.join("agents").join("sessions")));
            let recs = store.load();
            let n = recs.len();
            for s in recs {
                if s.live() {
                    g.by_pane.insert(s.pane, s.id.clone());
                }
                let mut r = Rec::new(s);
                r.spawned = r.s.started_by.kind == StartedByKind::App;
                g.recs.insert(r.s.id.clone(), r);
            }
            if n > 0 {
                tracing::debug!(sessions = n, "agent sessions loaded");
            }
        }
        g
    }

    fn store(&self, d: &Daemon) -> &Store { self.store.get_or_init(|| Store::new(d.cfg.state_dir.join("agents").join("sessions"))) }

    /// Append one event to `id` (seq, ring, broadcast, control socket topic). Under the lock.
    fn emit(&self, d: &Daemon, g: &mut Inner, id: &AgentSessionId, source: EventSource, kind: EventKind) -> Option<AgentEvent> {
        let now = crate::now_ms();
        let r = g.recs.get_mut(id)?;
        r.s.seq += 1;
        r.s.updated_ms = now;
        let ev = AgentEvent { session: id.clone(), seq: r.s.seq, at: now, source, kind };
        r.ring.push_back(ev.clone());
        while r.ring.len() > asn::RING {
            r.ring.pop_front();
        }
        tracing::debug!(session = %id, seq = ev.seq, kind = ev.kind.name(), source = source.as_str(), "agent.event");
        let _ = self.notes.send(Note::Event(ev.clone()));
        if let Ok(data) = mmux_proto::value::to_value(&ev) {
            let _ = d.events.send(Event { topic: asn::TOPIC_EVENT.into(), data });
        }
        Some(ev)
    }

    /// The record of `id` changed: tell watchers, persist → the store generation.
    fn changed(&self, d: &Daemon, g: &mut Inner, id: &AgentSessionId) -> u64 {
        let Some(r) = g.recs.get_mut(id) else { return 0 };
        r.s.updated_ms = r.s.updated_ms.max(crate::now_ms());
        let ch = SessionChange { session: r.s.clone(), removed: false };
        let _ = self.notes.send(Note::Record(Box::new(ch.clone())));
        if let Ok(data) = mmux_proto::value::to_value(&ch) {
            let _ = d.events.send(Event { topic: asn::TOPIC_SESSION.into(), data });
        }
        self.store(d).put(id.as_str(), serde_json::to_value(&ch.session).ok())
    }

    fn new_record(d: &Daemon, pane: PaneId, address: String, harness: String, cwd: String, started_by: StartedBy) -> AgentSession {
        let now = crate::now_ms();
        AgentSession { id: AgentSessionId::new(), node: node_name(d), pane, address, harness, cwd, started_by, created_ms: now, updated_ms: now, ..Default::default() }
    }

    /// Register `s` as the live session of its pane and announce it (`started`).
    fn insert(&self, d: &Daemon, g: &mut Inner, r: Rec) -> AgentSessionId {
        let id = r.s.id.clone();
        let hs = r.s.harness_session.clone();
        tracing::info!(session = %id, pane = %r.s.pane, harness = %r.s.harness, started_by = r.s.started_by.kind.as_str(), app = r.s.started_by.app.as_deref().unwrap_or(""), spawned = r.spawned, "agent session started");
        g.by_pane.insert(r.s.pane, id.clone());
        g.recs.insert(id.clone(), r);
        self.emit(d, g, &id, EventSource::Daemon, EventKind::Started { harness_session: hs });
        self.changed(d, g, &id);
        id
    }

    /// One engine change for the session of its pane.
    fn apply_engine(&self, d: &Daemon, g: &mut Inner, ev: &AgentStateEvent) {
        let pane = ev.agent.pane;
        let id = match g.by_pane.get(&pane).cloned() {
            Some(id) => id,
            None if ev.gone => return,
            None => {
                let s = Self::new_record(d, pane, ev.agent.address.clone(), ev.agent.app.clone(), ev.agent.cwd.clone().unwrap_or_default(), StartedBy::default());
                self.insert(d, g, Rec::new(s))
            }
        };
        let now = crate::now_ms();
        let Some(r) = g.recs.get_mut(&id) else { return };
        if ev.gone {
            if !r.spawned {
                self.exit(d, g, &id, None); // the agent left a pane that stays (a shell)
            }
            return;
        }
        let mut dirty = false;
        if !ev.agent.address.is_empty() && r.s.address != ev.agent.address {
            r.s.address = ev.agent.address.clone();
            dirty = true;
        }
        if r.s.cwd.is_empty() {
            if let Some(c) = ev.agent.cwd.clone() {
                r.s.cwd = c;
                dirty = true;
            }
        }
        // a pane started as generic (or attached) that the engine recognises: name the harness
        if r.s.harness == "generic" && !ev.agent.app.is_empty() && r.s.started_by.kind != StartedByKind::App {
            r.s.harness = ev.agent.app.clone();
            dirty = true;
        }
        let src = map_source(ev.agent.source);
        if ev.agent.state != r.s.state {
            let outranked = r.state_src.is_some_and(|(last, at)| last.rank() > src.rank() && now.saturating_sub(at) < asn::PRIORITY_WINDOW_MS);
            if outranked {
                tracing::trace!(session = %id, "state from {} ignored: {} spoke within {} ms", src.as_str(), r.state_src.map(|s| s.0.as_str()).unwrap_or(""), asn::PRIORITY_WINDOW_MS);
            } else {
                tracing::debug!(session = %id, pane = %pane, from = r.s.state.as_str(), to = ev.agent.state.as_str(), source = src.as_str(), "agent session state");
                r.s.state = ev.agent.state;
                r.s.detail = (ev.agent.state == AgentState::Blocked).then(|| ev.agent.detail.clone()).flatten();
                r.state_src = Some((src, now));
                self.emit(d, g, &id, src, EventKind::State { state: ev.agent.state, detail: ev.agent.detail.clone() });
                dirty = true;
            }
        } else if let Some((last, _)) = r.state_src {
            if src.rank() >= last.rank() {
                r.state_src = Some((src, now)); // the same state, confirmed: the window restarts
            }
        }
        if dirty {
            self.changed(d, g, &id);
        }
    }

    /// The session's agent ended (`code` when the pane's program exited).
    fn exit(&self, d: &Daemon, g: &mut Inner, id: &AgentSessionId, code: Option<i32>) {
        let Some(r) = g.recs.get_mut(id) else { return };
        if r.s.exited.is_some() {
            return;
        }
        r.s.exited = Some(Exited { code });
        tracing::info!(session = %id, pane = %r.s.pane, harness = %r.s.harness, exit = code, dur_ms = crate::now_ms().saturating_sub(r.s.created_ms), "agent session exited");
        if let Some(dir) = r.runtime_dir.take() { if let Err(e) = std::fs::remove_dir_all(&dir) { tracing::debug!(session = %id, dir = %dir.display(), err = %e, "agent session: runtime dir cleanup failed"); } } // f50: launch files (hooks, MCP config) go with the agent (§17.4)
        let pane = r.s.pane;
        if g.by_pane.get(&pane) == Some(id) {
            g.by_pane.remove(&pane);
        }
        self.emit(d, g, id, EventSource::Daemon, EventKind::Exited { code });
        self.changed(d, g, id);
    }

    fn set_mode(&self, d: &Daemon, g: &mut Inner, id: &AgentSessionId, mode: Mode) {
        let Some(r) = g.recs.get_mut(id) else { return };
        if r.s.mode == mode {
            return;
        }
        tracing::debug!(session = %id, mode = ?mode, "agent session mode");
        r.s.mode = mode;
        self.emit(d, g, id, EventSource::Daemon, EventKind::Mode { mode });
        self.changed(d, g, id);
    }
}

// ------------------------------------------------------------------ daemon hooks

impl Daemon {
    /// Every emitted detection change (`agents::agent_emit`; engine + registry locks held).
    pub(crate) fn agent_sessions_on_change(&self, ev: &AgentStateEvent) {
        let ss = &self.agents.sessions;
        let mut g = ss.lock(self);
        if !g.by_pane.contains_key(&ev.agent.pane) && g.pending > 0 {
            let e = g.deferred.entry(ev.agent.pane).or_insert_with(|| (crate::now_ms(), Vec::new()));
            e.1.push(ev.clone()); // maybe the pane an agents.start is about to claim
            return;
        }
        ss.apply_engine(self, &mut g, ev);
    }

    /// Keyboard input from a human client into pane `id` (INPUT frames; not app `pane.write`).
    pub(crate) fn agent_sessions_human_input(&self, id: PaneId) {
        let ss = &self.agents.sessions;
        let mut g = ss.lock(self);
        let Some(sid) = g.by_pane.get(&id).cloned() else { return };
        let now = crate::now_ms();
        let Some(r) = g.recs.get_mut(&sid) else { return };
        r.human_ms = now;
        let event = now.saturating_sub(r.human_ev_ms) >= HUMAN_EVENT_EVERY_MS;
        if event {
            r.human_ev_ms = now;
            ss.emit(self, &mut g, &sid, EventSource::Daemon, EventKind::HumanInput {});
        }
        ss.set_mode(self, &mut g, &sid, Mode::Human);
    }

    /// Pane `id` exited or was removed.
    pub(crate) fn agent_sessions_pane_gone(&self, id: PaneId) {
        let ss = &self.agents.sessions;
        let code = pane_status(self, id).err().flatten();
        let mut g = ss.lock(self);
        g.deferred.remove(&id);
        if let Some(sid) = g.by_pane.get(&id).cloned() {
            ss.exit(self, &mut g, &sid, code);
        }
    }

    /// Every agents tick: panes gone without a note, human idle → auto, stale deferrals, prune.
    pub(crate) fn agent_sessions_tick(&self, now: u64) {
        let ss = &self.agents.sessions;
        let cfg = self.cfg.daemon.agent_sessions;
        if !ss.inner.lock().unwrap().loaded {
            return; // nothing used the registry yet (it loads on the first method call or detected agent)
        }
        let mut g = ss.lock(self);
        let live: Vec<(AgentSessionId, PaneId)> = g.by_pane.iter().map(|(p, s)| (s.clone(), *p)).collect();
        for (sid, pane) in live {
            if let Err(code) = pane_status(self, pane) {
                ss.exit(self, &mut g, &sid, code);
            }
        }
        let idle: Vec<AgentSessionId> = g
            .recs
            .values()
            .filter(|r| r.s.live() && r.s.mode == Mode::Human && now.saturating_sub(r.human_ms) >= cfg.human_idle_ms && !matches!(r.s.state, AgentState::Working | AgentState::Blocked))
            .map(|r| r.s.id.clone())
            .collect();
        for sid in idle {
            tracing::debug!(session = %sid, "agent session: human idle; control back to auto");
            ss.set_mode(self, &mut g, &sid, Mode::Auto);
        }
        let stale: Vec<PaneId> = g.deferred.iter().filter(|(_, (t, _))| now.saturating_sub(*t) >= DEFER_MS).map(|(p, _)| *p).collect();
        for p in stale {
            if let Some((_, evs)) = g.deferred.remove(&p) {
                for ev in evs {
                    ss.apply_engine(self, &mut g, &ev);
                }
            }
        }
        let old: Vec<AgentSessionId> = g.recs.values().filter(|r| !r.s.live() && now.saturating_sub(r.s.updated_ms) >= cfg.keep_exited_ms).map(|r| r.s.id.clone()).collect();
        for sid in old {
            let Some(r) = g.recs.remove(&sid) else { continue };
            tracing::debug!(session = %sid, "agent session pruned (exited)");
            if let Some(dir) = &r.runtime_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            let _ = ss.notes.send(Note::Record(Box::new(SessionChange { session: r.s.clone(), removed: true })));
            if let Ok(data) = mmux_proto::value::to_value(&SessionChange { session: r.s, removed: true }) {
                let _ = self.events.send(Event { topic: asn::TOPIC_SESSION.into(), data });
            }
            ss.store(self).put(sid.as_str(), None);
        }
    }

    /// For later beads (f50 hooks, f54 MCP): one event from `source` for the live session of `pane`.
    /// A `state` event also sets the record's state (§17.4 priority applies).
    pub fn agent_session_event(&self, pane: PaneId, source: EventSource, kind: EventKind) -> Option<AgentEvent> {
        let ss = &self.agents.sessions;
        let mut g = ss.lock(self);
        let sid = g.by_pane.get(&pane).cloned()?;
        if source == EventSource::Hook && matches!(kind, EventKind::Started { .. } | EventKind::State { state: AgentState::Idle, .. }) { // #23: SessionStart (or a hook's idle): the harness is up
            if let Some(r) = g.recs.get_mut(&sid) { r.hook_ready_ms.get_or_insert_with(crate::now_ms); }
        }
        if let EventKind::State { state, .. } = &kind {
            let now = crate::now_ms();
            let r = g.recs.get_mut(&sid)?;
            if r.state_src.is_some_and(|(last, at)| last.rank() > source.rank() && now.saturating_sub(at) < asn::PRIORITY_WINDOW_MS) {
                return None;
            }
            if r.s.state == *state && r.state_src.is_some_and(|(last, _)| last == source) { r.state_src = Some((source, now)); return None; } // f50: the same state confirmed (hooks repeat it): the window restarts, no event
            r.s.state = *state;
            r.s.detail = if let EventKind::State { state: AgentState::Blocked, detail } = &kind { detail.clone() } else { None };
            r.state_src = Some((source, now));
        }
        if let (EventKind::Started { harness_session: Some(h) }, Some(r)) = (&kind, g.recs.get_mut(&sid)) { r.s.harness_session = Some(h.clone()); } // f50: SessionStart / notify name the harness session (resume)
        let ev = ss.emit(self, &mut g, &sid, source, kind);
        ss.changed(self, &mut g, &sid);
        ev
    }
}

// ------------------------------------------------------------------ methods

/// Is `method` an agent session method (§17.5)?
pub fn is_method(method: &str) -> bool { asn::METHODS.contains(&method) }

/// The grant an app needs for `method` (CONTRACTS §17.5 / §17.8); `None` = not for apps
/// (`agents.release` is the user's).
pub fn grant_for(method: &str) -> Option<Grant> {
    Some(match method {
        "agents.start" | "agents.resume" => Grant::AgentsSpawn,
        "agents.attach" | "agents.detach" | "agents.send" | "agents.interrupt" | "agents.stop" => Grant::AgentsControl,
        "agents.approve" | "agents.deny" => Grant::AgentsApprove,
        "agents.sessions.list" | "agents.sessions.get" | "agents.events" | "agents.watch" => Grant::AgentsRead,
        "agents.tag" => Grant::AgentsTag,
        "agents.tools.add" | "agents.tools.remove" | "agents.context.set" => Grant::AgentsTools,
        _ => return None,
    })
}

fn params<T: serde::de::DeserializeOwned>(p: Json) -> Result<T, RpcError> {
    let p = if p.is_null() { json!({}) } else { p };
    serde_json::from_value(p).map_err(|e| bad(format!("params: {e}")))
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Json, RpcError> { serde_json::to_value(v).map_err(|e| rpc(ErrorCode::Internal, e.to_string())) }

fn not_found(id: &AgentSessionId) -> RpcError { rpc(ErrorCode::NotFound, format!("no agent session {id}")) }

/// The app's grants on this node (the method table checked the method's own grant already).
fn app_has(d: &Daemon, c: &Controller, g: &Grant) -> bool {
    let me = Some(d.bus.node()).filter(|n| !n.is_empty()).unwrap_or_else(|| c.node.clone());
    d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(&c.app).map(|cs| grants_for(cs, &me))).is_some_and(|gs| gs.contains(g))
}

/// May `caller` steer `r` now? (§17.5, §17.6)
fn may_control(r: &Rec, caller: &Caller) -> Result<(), RpcError> {
    if r.s.exited.is_some() {
        return Err(fleet_error(ErrorCode::NotFound, why::EXITED, format!("agent session {} has exited", r.s.id)));
    }
    let Caller::App(c) = caller else { return Ok(()) };
    if r.s.controller.as_ref() != Some(c) {
        let who = r.s.controller.as_ref().map(|c| format!("{}/{}@{}", c.app, c.role, c.node)).unwrap_or_else(|| "no app".into());
        return Err(fleet_error(ErrorCode::PermissionDenied, why::NOT_CONTROLLER, format!("{}/{}@{} does not control agent session {} ({who} does)", c.app, c.role, c.node, r.s.id)));
    }
    let human = r.s.mode == Mode::Paused || (r.s.mode == Mode::Human && r.s.yield_policy == Yield::Pause);
    if human {
        return Err(fleet_error(ErrorCode::Busy, why::HUMAN_HAS_CONTROL, format!("agent session {}: a human has control (mode {})", r.s.id, r.s.mode.as_str())));
    }
    Ok(())
}

/// Tag edits by `caller` → (stored set, stored removed). Apps write `<app>/<key>` only.
fn tag_edit(caller: &Caller, current: &BTreeMap<String, String>, set: &BTreeMap<String, String>, remove: &[String]) -> Result<(BTreeMap<String, String>, Vec<String>), RpcError> {
    let key = |k: &str| -> Result<String, RpcError> {
        let full = match caller {
            Caller::App(c) => asn::app_tag_key(&c.app, k),
            Caller::User => k.to_owned(),
        };
        if !asn::valid_tag_key(k) || !asn::valid_tag_key(&full) {
            return Err(fleet_error(ErrorCode::InvalidParams, why::BAD_TAG, format!("tag key {k:?}: [a-z0-9_.-/]{{1,{}}} (apps' keys get their `<app>/` prefix)", asn::MAX_TAG_KEY)));
        }
        Ok(full)
    };
    let mut out_set = BTreeMap::new();
    for (k, v) in set {
        if v.len() > asn::MAX_TAG_VALUE {
            return Err(fleet_error(ErrorCode::InvalidParams, why::BAD_TAG, format!("tag {k:?}: value over {} bytes", asn::MAX_TAG_VALUE)));
        }
        out_set.insert(key(k)?, v.clone());
    }
    let mut out_rm = Vec::new();
    for k in remove {
        let full = key(k)?;
        if current.contains_key(&full) && !out_set.contains_key(&full) {
            out_rm.push(full);
        }
    }
    let n = current.keys().filter(|k| !out_rm.contains(k)).chain(out_set.keys()).collect::<HashSet<_>>().len();
    if n > asn::MAX_TAGS {
        return Err(fleet_error(ErrorCode::InvalidParams, why::BAD_TAG, format!("more than {} tags on one session", asn::MAX_TAGS)));
    }
    Ok((out_set, out_rm))
}

fn adapter_of(r: &Rec) -> Arc<dyn Harness> { harness::adapter(&r.s.harness).unwrap_or_else(|| Arc::new(harness::Generic)) }

/// Releases an `agents.start` reservation however the start ends.
struct Pending<'a>(&'a Daemon);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let ss = &self.0.agents.sessions;
        let mut g = ss.lock(self.0);
        g.pending = g.pending.saturating_sub(1);
        if g.pending == 0 {
            let left: Vec<(PaneId, (u64, Vec<AgentStateEvent>))> = g.deferred.drain().collect();
            for (_, (_, evs)) in left {
                for ev in evs {
                    ss.apply_engine(self.0, &mut g, &ev);
                }
            }
        }
    }
}

impl Sessions {
    fn internal_conn(&self, d: &Daemon) -> Arc<ConnCtx> {
        self.conn
            .get_or_init(|| {
                let id = d.next_conn_id();
                Arc::new(ConnCtx::new(id, Arc::new(ConnOut::new(id).0), true))
            })
            .clone()
    }

    fn get(&self, d: &Daemon, id: &AgentSessionId) -> Result<AgentSession, RpcError> { self.lock(d).recs.get(id).map(|r| r.s.clone()).ok_or_else(|| not_found(id)) }

    fn list(&self, d: &Daemon, f: &SessionFilter) -> Vec<AgentSession> {
        let g = self.lock(d);
        let mut v: Vec<AgentSession> = g.recs.values().filter(|r| f.matches(&r.s)).map(|r| r.s.clone()).collect();
        v.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        v
    }

    /// Write `bytes` into the session's pane after the control check → (pane, record).
    fn write(&self, d: &Daemon, id: &AgentSessionId, caller: &Caller, bytes: impl FnOnce(&Rec) -> Result<Vec<u8>, RpcError>, then: Option<EventKind>) -> Result<PaneId, RpcError> {
        let mut g = self.lock(d);
        let r = g.recs.get(id).ok_or_else(|| not_found(id))?;
        may_control(r, caller)?;
        let pane = r.s.pane;
        let b = bytes(r)?;
        let h = d.pane(pane).ok_or_else(|| fleet_error(ErrorCode::NotFound, why::EXITED, format!("agent session {id}: its pane is gone")))?;
        if !h.try_input(b.into()) {
            return Err(rpc(ErrorCode::Busy, "pane input queue full"));
        }
        if let Some(k) = then {
            self.emit(d, &mut g, id, EventSource::Daemon, k);
            self.changed(d, &mut g, id);
        }
        Ok(pane)
    }

    /// #23: until `f` holds for session `id` (Some(true)), `within` passed (Some(false)), or the
    /// session exited or is gone (None).
    async fn until(&self, d: &Daemon, id: &AgentSessionId, within: std::time::Duration, f: impl Fn(&Rec) -> bool) -> Option<bool> {
        let end = tokio::time::Instant::now() + within;
        loop {
            {
                let g = self.lock(d);
                let r = g.recs.get(id).filter(|r| r.s.exited.is_none())?;
                if f(r) {
                    return Some(true);
                }
            }
            if tokio::time::Instant::now() >= end {
                return Some(false);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// #23: type `text` as a prompt into session `id`'s pane and emit its `prompt` (daemon,
    /// `delivery`) → its seq (None: the pane is gone or its input queue is full). Under the lock.
    fn type_prompt(&self, d: &Daemon, g: &mut Inner, id: &AgentSessionId, adapter: &dyn Harness, text: &str, delivery: &str) -> Option<u64> {
        let pane = g.recs.get(id)?.s.pane;
        if !d.pane(pane)?.try_input(adapter.send_prompt(text).into()) {
            return None;
        }
        let ev = self.emit(d, g, id, EventSource::Daemon, EventKind::Prompt { text_len: text.len() as u64, delivery: Some(delivery.to_owned()) });
        self.changed(d, g, id);
        ev.map(|e| e.seq)
    }

    /// #23: an `agents.send` to `id` while its start prompt still waits: type that first.
    fn flush_start_prompt(&self, d: &Daemon, id: &AgentSessionId, caller: &Caller) {
        let mut g = self.lock(d);
        let Some(r) = g.recs.get_mut(id) else { return };
        if may_control(r, caller).is_err() {
            return;
        }
        let Some(text) = r.start_prompt.take() else { return };
        let adapter = adapter_of(r);
        let seq = self.type_prompt(d, &mut g, id, &*adapter, &text, mmux_proto::agent_session::delivery::BEFORE_SEND);
        tracing::debug!(session = %id, typed = seq.is_some(), "start prompt: typed before a send");
    }

    /// #23: deliver the start prompt of a harness with a ready hook (Claude: SessionStart):
    ///
    /// ```text
    ///  wait ≤ start_ready_ms for started/idle from a hook ─┬─ came   → type (delivery hook)
    ///                                                      └─ didn't → type (delivery timeout)
    ///  then until a hook's `prompt` (or a hook/osc/mcp `working`) follows it:
    ///   ready hook seen (before or after the typing) + start_confirm_ms without one → type again
    ///   (delivery retry), once; a send / human input / exit in between, or no hook within
    ///   start_ready_ms + start_confirm_ms (hooks not installed) → leave it.
    /// ```
    async fn deliver_start_prompt(d: Arc<Daemon>, id: AgentSessionId, adapter: Arc<dyn Harness>) {
        use mmux_proto::agent_session::delivery;
        let ss = &d.agents.sessions;
        let cfg = d.cfg.daemon.agent_sessions;
        let ms = std::time::Duration::from_millis;
        let Some(mut ready) = ss.until(&d, &id, ms(cfg.start_ready_ms), |r| r.hook_ready_ms.is_some() || r.start_prompt.is_none()).await else { return };
        // a dialog before the prompt box (Claude Code's "trust this folder?", default "No, exit"): it waits
        // for the human, and so does the prompt; typed into the dialog, its Enter would answer it
        // (lock order: the engine before the registry, so never the engine inside `ss.lock`)
        let blocked = |d: &Daemon| {
            let rec = ss.lock(d).recs.get(&id).filter(|r| r.start_prompt.is_some()).map(|r| (r.s.state, r.s.pane));
            rec.is_some_and(|(st, pane)| st == AgentState::Blocked || d.agents.engine.lock().unwrap().screen_blocked(pane))
        };
        while !ready && blocked(&d) {
            tracing::info!(session = %id, "start prompt: the agent is blocked before its first prompt; waiting for the human");
            let end = tokio::time::Instant::now() + ms(START_BLOCKED_WAIT_MS);
            let hook = loop {
                let (live, hook, waiting) = {
                    let g = ss.lock(&d);
                    let r = g.recs.get(&id).filter(|r| r.s.exited.is_none());
                    (r.is_some(), r.is_some_and(|r| r.hook_ready_ms.is_some()), r.is_some_and(|r| r.start_prompt.is_some()))
                };
                if !live {
                    return;
                }
                if hook || !waiting || !blocked(&d) || tokio::time::Instant::now() >= end {
                    break hook;
                }
                tokio::time::sleep(ms(50)).await;
            };
            if hook || tokio::time::Instant::now() >= end {
                ready = hook;
                break;
            }
            // answered (no longer blocked) but no ready hook yet: give the harness its usual wait again
            let Some(r) = ss.until(&d, &id, ms(cfg.start_ready_ms), |r| r.hook_ready_ms.is_some() || r.start_prompt.is_none()).await else { return };
            ready = r;
        }
        let how = if ready { delivery::HOOK } else { delivery::TIMEOUT };
        let (text, seq) = {
            let mut g = ss.lock(&d);
            let Some(text) = g.recs.get_mut(&id).and_then(|r| r.start_prompt.take()) else { return }; // typed before a send already
            let seq = ss.type_prompt(&d, &mut g, &id, &*adapter, &text, how);
            (text, seq)
        };
        tracing::debug!(session = %id, delivery = how, typed = seq.is_some(), "start prompt typed");
        let Some(seq) = seq else { return };
        let typed_ms = crate::now_ms();
        let deadline = tokio::time::Instant::now() + ms(cfg.start_ready_ms.saturating_add(cfg.start_confirm_ms));
        loop {
            {
                let mut g = ss.lock(&d);
                let Some(r) = g.recs.get(&id).filter(|r| r.s.exited.is_none()) else { return };
                let mut later = r.ring.iter().filter(|e| e.seq > seq);
                let took = |e: &AgentEvent| (e.source == EventSource::Hook && matches!(e.kind, EventKind::Prompt { .. })) || (e.source != EventSource::Heuristic && e.source != EventSource::Daemon && matches!(e.kind, EventKind::State { state: AgentState::Working, .. }));
                let other = |e: &AgentEvent| e.source == EventSource::Daemon && matches!(e.kind, EventKind::Prompt { .. } | EventKind::HumanInput {});
                if let Some(e) = later.find(|e| took(e) || other(e)) {
                    let outcome = if took(e) { "confirmed" } else { "other input" };
                    tracing::debug!(session = %id, delivery = how, outcome, by = e.kind.name(), "start prompt done");
                    return;
                }
                if r.hook_ready_ms.is_some_and(|t| crate::now_ms().saturating_sub(t.max(typed_ms)) >= cfg.start_confirm_ms) {
                    let seq = ss.type_prompt(&d, &mut g, &id, &*adapter, &text, delivery::RETRY);
                    tracing::info!(session = %id, delivery = how, outcome = "retried", typed = seq.is_some(), "start prompt done"); // no prompt hook followed it
                    return;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::info!(session = %id, delivery = how, outcome = "unconfirmed", "start prompt done"); // no hook from the harness at all (not installed?)
                return;
            }
            tokio::time::sleep(ms(25)).await;
        }
    }

    /// Spawn a pane running `adapter`'s launch and register its session.
    #[allow(clippy::too_many_arguments)]
    async fn spawn(&self, d: &Arc<Daemon>, caller: &Caller, adapter: Arc<dyn Harness>, launch_for: impl FnOnce(&LaunchOpts) -> Result<harness::Launch, String>, mut opts: LaunchOpts, p: &StartParams, tags: BTreeMap<String, String>, harness_session: Option<String>) -> Result<AgentSession, RpcError> {
        let id = AgentSessionId::new();
        opts.session = id.clone();
        let dir = harness::session_dir(&d.cfg.socket, &id); // f50: short enough for its sockets (long HOME → a hashed dir)
        opts.daemon_socket = d.cfg.socket.clone(); // f50
        opts.node = node_name(d); // f65: harness errors name the node
        crate::paths::ensure_private_dir(&dir).map_err(|e| rpc(ErrorCode::Internal, format!("agent session dir: {e}")))?;
        opts.runtime_dir = dir.clone();
        let cleanup = |e: RpcError| {
            tracing::warn!(session = %id, harness = adapter.name(), err = %e, "agent session spawn failed");
            let _ = std::fs::remove_dir_all(&dir);
            e
        };
        let launch = launch_for(&opts).map_err(|e| cleanup(bad(format!("{}: {e}", adapter.name()))))?;
        for (path, body) in &launch.files {
            if !path.starts_with(&dir) {
                return Err(cleanup(rpc(ErrorCode::Internal, format!("{}: launch file outside the session dir", adapter.name()))));
            }
            write_private(path, body).map_err(|e| cleanup(rpc(ErrorCode::Internal, format!("agent session file: {e}"))))?;
        }
        let mut env: BTreeMap<String, String> = p.env.clone();
        env.extend(launch.env.clone());
        env.insert("MMUX_AGENT_SESSION".into(), id.to_string());
        if let Caller::App(c) = caller {
            env.insert("MMUX_APP".into(), c.app.clone()); // after the caller's env: it cannot pose as another app
        }
        let cwd = p.cwd.clone().filter(|c| !c.is_empty());
        let session = match p.session.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => s.parse::<SessionId>().map_err(|_| cleanup(bad(format!("`session`: not a session id: {s:?}"))))?,
            None => {
                let name = match (caller, p.session_name.as_deref().filter(|n| !n.is_empty())) {
                    (Caller::App(c), Some(n)) => format!("app:{}/{n}", c.app),
                    (Caller::App(c), None) => format!("app:{}", c.app),
                    (Caller::User, Some(n)) => n.to_owned(),
                    (Caller::User, None) => "agents".to_owned(),
                };
                match d.sessions().into_iter().find(|s| s.name == name && s.state == mmux_proto::model::SessionState::Live) {
                    Some(s) => s.id,
                    None => d.create_session(name, None, cwd.clone().unwrap_or_else(|| d.default_cwd())).id,
                }
            }
        };
        let argv_hint = adapter.argv_hint(&launch);
        let settings = launch.files.iter().map(|(p, _)| p.clone()).find(|p| p.file_name().is_some_and(|n| n == harness::claude::SETTINGS_FILE)); // fu-agents: rewritable
        // claim the pane before its first output can reach the engine
        let reservation = {
            self.lock(d).pending += 1;
            Pending(d)
        };
        let call = Call::PaneSpawn(PaneSpawnParams { session, kind: PaneKind::Command, argv: Some(launch.argv), cwd: cwd.clone(), env: Some(env), size: Size { cols: 120, rows: 40 }, private: false });
        let v = Box::pin(d.call(&self.internal_conn(d), call, &mut Vec::new())).await.map_err(cleanup)?; // boxed: d.call reaches this file again
        let r: PaneSpawnResult = mmux_proto::value::from_params(&v).map_err(|e| cleanup(e.to_rpc()))?;
        let pane = r.pane.id;
        let address = d.pane_address(pane, false);
        let started_by = match caller {
            Caller::App(c) => StartedBy { kind: StartedByKind::App, app: Some(c.app.clone()), role: Some(c.role.clone()) },
            Caller::User => StartedBy { kind: StartedByKind::Human, app: None, role: None },
        };
        let mut s = Sessions::new_record(d, pane, address, adapter.name().to_owned(), cwd.unwrap_or(r.pane.cwd.clone()), started_by);
        s.id = id.clone();
        s.argv_hint = argv_hint;
        s.harness_session = harness_session;
        s.controller = caller.app().cloned();
        s.yield_policy = p.yield_policy.unwrap_or_default();
        s.tags = tags;
        let mut rec = Rec::new(s);
        rec.spawned = true;
        rec.runtime_dir = Some(dir);
        rec.settings = settings; // fu-agents
        rec.allow = opts.allow_tools.clone(); // fu-agents: what the launch allowed
        let out = {
            let mut g = self.lock(d);
            let deferred = g.deferred.remove(&pane);
            self.insert(d, &mut g, rec);
            for ev in deferred.map(|(_, v)| v).unwrap_or_default() {
                self.apply_engine(d, &mut g, &ev);
            }
            if let Err(code) = pane_status(d, pane) {
                self.exit(d, &mut g, &id, code); // it already ended
            }
            g.recs.get(&id).map(|r| r.s.clone()).ok_or_else(|| not_found(&id))?
        };
        drop(reservation); // other panes' deferred changes: detected agents
        super::tools::session_started(d, &out); // f54: the session's MCP socket (bridges connect to it)
        super::tools::register_start(d, caller, &out, &p.tools); // f54 (f43: moved here from agents.start): the start's tools exist before the harness lists them and before the prompt waits for it
        tracing::debug!(session = %id, %pane, harness = adapter.name(), by = out.started_by.kind.as_str(), "agent session started");
        if let Some(text) = p.prompt.as_deref().filter(|t| !t.is_empty()).filter(|_| adapter.waits_for_started_hook()) { // #23 (f43): not before the TUI is up (its SessionStart hook), confirmed by its UserPromptSubmit hook
            if let Some(r) = self.lock(d).recs.get_mut(&id) { r.start_prompt = Some(text.to_owned()); }
            tokio::spawn(Self::deliver_start_prompt(d.clone(), id.clone(), adapter.clone()));
            let typed = self.until(d, &id, harness::READY_WAIT, |r| r.start_prompt.is_none()).await; // agents.start answers once it is typed, or after READY_WAIT (then it is typed later)
            tracing::debug!(session = %id, ?typed, "start prompt: agents.start answers");
        } else if let Some(text) = p.prompt.as_deref().filter(|t| !t.is_empty()) {
            let bytes = adapter.send_prompt(text);
            let n = text.len() as u64;
            if let Some(h) = d.pane(pane) {
                if h.try_input(bytes.into()) {
                    let mut g = self.lock(d);
                    self.emit(d, &mut g, &id, EventSource::Daemon, EventKind::Prompt { text_len: n, delivery: None });
                    self.changed(d, &mut g, &id);
                }
            }
        }
        Ok(out)
    }
}

impl Sessions {
    /// fu-agents: keep each live session's pre-allowed tools (§17.7) equal to what its controller
    /// may pre-allow now ([`super::tools::allow_for`]: the role's declared tools while its app holds
    /// `agents.approve`), for `only` or every session. A claude session's own `--settings` file is
    /// rewritten (atomically, 0600, hooks kept) and Claude Code applies settings file edits while it
    /// runs; nothing else is touched (never ~/.claude). Codex reads `-c` once at launch: there is no
    /// per-session file to rewrite, so its set is fixed at start / resume (the full declared set).
    pub(crate) fn sync_allow(&self, d: &Daemon, only: Option<&AgentSessionId>) {
        let _one = self.allow_sync.lock().unwrap();
        let todo: Vec<(AgentSessionId, Option<Controller>, PathBuf, Vec<String>)> = {
            let g = self.inner.lock().unwrap();
            g.recs
                .values()
                .filter(|r| r.s.live() && only.is_none_or(|id| *id == r.s.id))
                .filter_map(|r| Some((r.s.id.clone(), r.s.controller.clone(), r.settings.clone()?, r.allow.clone())))
                .collect()
        };
        for (id, controller, path, had) in todo {
            let want = super::tools::allow_for(d, controller.as_ref());
            if want == had {
                continue;
            }
            match rewrite_allow(&path, &harness::claude::allow_rules(&want)) {
                Ok(()) => {
                    tracing::debug!(session = %id, rules = want.len(), "agent session: pre-allowed tools rewritten");
                    if let Some(r) = self.inner.lock().unwrap().recs.get_mut(&id) {
                        r.allow = want;
                    }
                }
                Err(e) => tracing::warn!(session = %id, path = %path.display(), err = %e, "agent session: rewrite pre-allowed tools failed"),
            }
        }
    }
}

/// fu-agents: `permissions.allow` of the claude settings file at `path` := `allow` (Claude rules; the key goes when
/// empty); written to a temp file beside it and renamed over it (a reader never sees half a file).
fn rewrite_allow(path: &Path, allow: &[String]) -> std::io::Result<()> {
    let mut v: Json = serde_json::from_slice(&std::fs::read(path)?).map_err(std::io::Error::other)?;
    let Some(o) = v.as_object_mut() else { return Err(std::io::Error::other("not a JSON object")) };
    if allow.is_empty() {
        o.remove("permissions");
    } else {
        o.insert("permissions".into(), json!({ "allow": allow }));
    }
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, &serde_json::to_vec_pretty(&v).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if let Some(dir) = path.parent() {
        crate::paths::ensure_private_dir(dir)?;
    }
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(body)
}

/// Run one method for `caller` (grants already checked for apps by the method table).
pub async fn call(d: &Arc<Daemon>, caller: &Caller, method: &str, p: Json) -> Result<Json, RpcError> {
    let ss = &d.agents.sessions;
    match method {
        "agents.start" => {
            let p: StartParams = params(p)?;
            let adapter = harness::adapter(&p.harness).ok_or_else(|| bad(format!("unknown harness {:?} (have {})", p.harness, harness::names().join(", "))))?;
            if !p.tools.is_empty() {
                if let Caller::App(c) = caller {
                    if !app_has(d, c, &Grant::AgentsTools) {
                        return Err(fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, format!("{}/{} has no `agents.tools` grant", c.app, c.role)));
                    }
                }
                for t in &p.tools {
                    t.validate().map_err(bad)?;
                }
                if let Caller::App(c) = caller { super::tools::check_declared(d, c, &p.tools)?; } // f52: only the manifest's declared tools
            }
            let (tags, _) = tag_edit(caller, &BTreeMap::new(), &p.tags, &[])?;
            let opts = LaunchOpts { cwd: p.cwd.clone(), model: p.model.clone(), args: p.args.clone(), tools: p.tools.clone(), mmuxd: crate::handoff::exe().unwrap_or_default(), ..Default::default() }; // f50: the recorded binary (the `mmuxd` link; MMUX_HANDOFF_EXE in tests)
            let allow_tools = super::tools::allow_for(d, caller.app()); // f43: pre-allowed tools (declared + agents.approve), this session's launch only; fu-agents: also with no tools at start (added later)
            let opts = LaunchOpts { allow_tools, ..opts }; // f43
            let a = adapter.clone();
            let s = ss.spawn(d, caller, adapter, move |o| a.launch(o), opts, &p, tags, None).await?;
            // f43: the start's tools (§17.7) are registered inside spawn, before the start prompt
            to_json(&s)
        }
        "agents.resume" => {
            let r: SessionRef = params(p)?;
            let old = ss.get(d, &r.session)?;
            if old.live() {
                return Err(bad(format!("agent session {} is still running", old.id)));
            }
            let hs = old.harness_session.clone().ok_or_else(|| fleet_error(ErrorCode::InvalidParams, why::NOT_SUPPORTED, format!("agent session {} has no harness session to resume", old.id)))?;
            let adapter = harness::adapter(&old.harness).ok_or_else(|| fleet_error(ErrorCode::InvalidParams, why::NOT_SUPPORTED, format!("no adapter for harness {:?}", old.harness)))?;
            let probe = LaunchOpts::default();
            if adapter.resume(&hs, &probe).is_none() {
                return Err(fleet_error(ErrorCode::InvalidParams, why::NOT_SUPPORTED, format!("harness {} cannot resume", adapter.name())));
            }
            let sp = StartParams { harness: old.harness.clone(), cwd: Some(old.cwd.clone()).filter(|c| !c.is_empty()), yield_policy: Some(old.yield_policy), ..Default::default() };
            let opts = LaunchOpts { cwd: sp.cwd.clone(), mmuxd: crate::handoff::exe().unwrap_or_default(), allow_tools: super::tools::allow_for(d, caller.app()), ..Default::default() }; // f50: the recorded binary (the `mmuxd` link; MMUX_HANDOFF_EXE in tests); fu-agents: allow_tools (the resumer's, as at a start)
            let a = adapter.clone();
            let hs2 = hs.clone();
            let launch = move |o: &LaunchOpts| a.resume(&hs2, o).unwrap_or_else(|| Err("cannot resume".into()));
            let s = ss.spawn(d, caller, adapter, launch, opts, &sp, old.tags.clone(), Some(hs)).await?;
            to_json(&s)
        }
        "agents.attach" => {
            let p: AttachParams = params(p)?;
            let mut g = ss.lock(d);
            let id = match (&p.session, p.pane) {
                (Some(id), _) => id.clone(),
                (None, Some(pane)) => match g.by_pane.get(&pane).cloned() {
                    Some(id) => id,
                    None => {
                        pane_status(d, pane).map_err(|_| rpc(ErrorCode::NotFound, format!("no running pane {pane}")))?;
                        let (address, cwd) = {
                            let h = d.pane(pane).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {pane}")))?;
                            let i = h.info.lock().unwrap();
                            (d.pane_address(pane, i.pane.private), i.pane.osc7_cwd.clone().unwrap_or_else(|| i.pane.cwd.clone()))
                        };
                        let s = Sessions::new_record(d, pane, address, "generic".into(), cwd, StartedBy { kind: StartedByKind::Human, ..Default::default() });
                        ss.insert(d, &mut g, Rec::new(s))
                    }
                },
                (None, None) => return Err(bad("agents.attach needs `session` or `pane`")),
            };
            let r = g.recs.get_mut(&id).ok_or_else(|| not_found(&id))?;
            if r.s.exited.is_some() {
                return Err(fleet_error(ErrorCode::NotFound, why::EXITED, format!("agent session {id} has exited")));
            }
            if let Caller::App(c) = caller {
                if r.s.controller.as_ref().is_some_and(|have| have != c) {
                    return Err(fleet_error(ErrorCode::PermissionDenied, why::NOT_CONTROLLER, format!("agent session {id} is controlled by another app instance")));
                }
                r.s.controller = Some(c.clone());
            }
            if let Some(y) = p.yield_policy {
                r.s.yield_policy = y;
            }
            ss.changed(d, &mut g, &id);
            let out = to_json(&g.recs[&id].s);
            drop(g);
            ss.sync_allow(d, Some(&id)); // fu-agents: a new controller: its pre-allowed tools
            out
        }
        "agents.detach" => {
            let p: SessionRef = params(p)?;
            let mut g = ss.lock(d);
            let r = g.recs.get_mut(&p.session).ok_or_else(|| not_found(&p.session))?;
            if let Caller::App(c) = caller {
                if r.s.controller.as_ref() != Some(c) {
                    return Err(fleet_error(ErrorCode::PermissionDenied, why::NOT_CONTROLLER, format!("agent session {} is not controlled by {}/{}@{}", p.session, c.app, c.role, c.node)));
                }
            }
            if r.s.controller.take().is_some() {
                ss.changed(d, &mut g, &p.session);
            }
            drop(g);
            ss.sync_allow(d, Some(&p.session)); // fu-agents: no controller: nothing pre-allowed
            Ok(json!({}))
        }
        "agents.sessions.list" => {
            let f: SessionFilter = params(p)?;
            to_json(&ss.list(d, &f))
        }
        "agents.sessions.get" => {
            let r: SessionRef = params(p)?;
            to_json(&ss.get(d, &r.session)?)
        }
        "agents.events" => {
            // the non-streaming form (control socket, control node): the replay; live on topic agent.event
            let p: EventsParams = params(p)?;
            let g = ss.lock(d);
            let r = g.recs.get(&p.session).ok_or_else(|| not_found(&p.session))?;
            let events: Vec<AgentEvent> = r.ring.iter().filter(|e| e.seq > p.since_seq).cloned().collect();
            let gap = r.s.seq > p.since_seq && events.first().is_none_or(|e| e.seq > p.since_seq + 1);
            to_json(&EventsResult { events, seq: r.s.seq, gap })
        }
        "agents.watch" => {
            let f: SessionFilter = params(p)?;
            to_json(&json!({"sessions": ss.list(d, &f)}))
        }
        "agents.send" => {
            let p: SendParams = params(p)?;
            if p.text.len() > asn::MAX_SEND {
                return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("text is {} bytes (max {})", p.text.len(), asn::MAX_SEND)));
            }
            let n = p.text.len() as u64;
            ss.flush_start_prompt(d, &p.session, caller); // #23: the start prompt goes first
            let pane = ss.write(d, &p.session, caller, |r| Ok(adapter_of(r).send_prompt(&p.text)), Some(EventKind::Prompt { text_len: n, delivery: None }))?;
            d.agents_on_input(pane, &[]); // typed: done → idle, as pane.write
            Ok(json!({}))
        }
        "agents.approve" | "agents.deny" => {
            let p: PermissionParams = params(p)?;
            let allow = method == "agents.approve";
            let by = if caller.app().is_some() { ResolvedBy::App } else { ResolvedBy::Human };
            let decision = if allow { "allow" } else { "deny" };
            let id = p.id.clone();
            let resolved = Some(EventKind::PermissionResolved { id: p.id.clone(), decision: decision.into(), by });
            let unsupported = |a: &dyn Harness| fleet_error(ErrorCode::InvalidParams, why::NOT_SUPPORTED, format!("harness {} has no {decision} key", a.name()));
            if allow && id == crate::agents::fingerprint::TRUST_ID {
                // "trust this folder?" (before the first prompt): down to Yes, a beat, Enter
                let keys = { let g = ss.lock(d); g.recs.get(&p.session).map(|r| adapter_of(r)).map(|a| a.trust().ok_or_else(|| unsupported(&*a))) };
                let (to_yes, confirm) = keys.ok_or_else(|| not_found(&p.session))??;
                ss.write(d, &p.session, caller, |_| Ok(to_yes), None)?;
                tokio::time::sleep(std::time::Duration::from_millis(TRUST_KEY_GAP_MS)).await;
                ss.write(d, &p.session, caller, |_| Ok(confirm), resolved)?;
                return Ok(json!({}));
            }
            ss.write(
                d,
                &p.session,
                caller,
                |r| {
                    let a = adapter_of(r);
                    let b = if allow { a.approve(&id) } else { a.deny(&id) };
                    b.ok_or_else(|| unsupported(&*a))
                },
                resolved,
            )?;
            Ok(json!({}))
        }
        "agents.interrupt" => {
            let p: SessionRef = params(p)?;
            let pane = ss.write(d, &p.session, caller, |r| Ok(adapter_of(r).interrupt()), None)?;
            d.agents_on_input(pane, &[0x03]);
            Ok(json!({}))
        }
        "agents.stop" => {
            let p: SessionRef = params(p)?;
            let (pane, spawned) = {
                let g = ss.lock(d);
                let r = g.recs.get(&p.session).ok_or_else(|| not_found(&p.session))?;
                may_control(r, caller)?;
                (r.s.pane, r.spawned)
            };
            if spawned {
                Box::pin(d.call(&ss.internal_conn(d), Call::PaneKill(PaneKillParams { pane, signal: Some(libc::SIGTERM) }), &mut Vec::new())).await?;
            } else {
                // a hand-started agent in the user's own shell: end its turn, keep the shell
                ss.write(d, &p.session, caller, |r| Ok(adapter_of(r).interrupt()), None)?;
                d.agents_on_input(pane, &[0x03]);
            }
            Ok(json!({}))
        }
        "agents.tag" => {
            let p: TagParams = params(p)?;
            let gen = {
                let mut g = ss.lock(d);
                let r = g.recs.get_mut(&p.session).ok_or_else(|| not_found(&p.session))?;
                let (set, removed) = tag_edit(caller, &r.s.tags, &p.set, &p.remove)?;
                for k in &removed {
                    r.s.tags.remove(k);
                }
                r.s.tags.extend(set.clone());
                ss.emit(d, &mut g, &p.session, EventSource::Daemon, EventKind::Tagged { set, removed });
                ss.changed(d, &mut g, &p.session)
            };
            ss.store(d).flush(gen).await;
            to_json(&ss.get(d, &p.session)?)
        }
        "agents.release" => {
            if caller.app().is_some() {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, "agents.release is the user's (control socket / control node)"));
            }
            let p: SessionRef = params(p)?;
            let mut g = ss.lock(d);
            if !g.recs.contains_key(&p.session) {
                return Err(not_found(&p.session));
            }
            ss.set_mode(d, &mut g, &p.session, Mode::Auto);
            to_json(&g.recs[&p.session].s)
        }
        "agents.tools.add" | "agents.tools.remove" | "agents.tools.list" | "agents.tools.call" | "agents.context.set" | "agents.context.get" => super::tools::call(d, caller, method, p).await, // f54; list / call: `mmux tool`; context: the start-of-session hooks
        m => Err(rpc(ErrorCode::UnknownMethod, format!("{m} is not an agent session method"))),
    }
}

// ------------------------------------------------------------------ streams

/// `agents.events` / `agents.watch` as a stream of JSON events (app socket stream
/// socket, `mmux.call` subscriptions): the replay / snapshot, then live, in order.
pub fn open_stream(d: &Arc<Daemon>, method: &str, p: Json) -> Result<mpsc::Receiver<Json>, RpcError> {
    let ss = &d.agents.sessions;
    let (tx, rx) = mpsc::channel::<Json>(256);
    match method {
        "agents.events" => {
            let p: EventsParams = params(p)?;
            let (replay, last, ended, mut notes) = {
                let g = ss.lock(d);
                let r = g.recs.get(&p.session).ok_or_else(|| not_found(&p.session))?;
                let replay: Vec<AgentEvent> = r.ring.iter().filter(|e| e.seq > p.since_seq).cloned().collect();
                (replay, r.s.seq, r.s.exited.is_some(), ss.notes.subscribe()) // subscribed under the lock: nothing between
            };
            let id = p.session;
            tokio::spawn(async move {
                for e in replay {
                    if tx.send(serde_json::to_value(&e).unwrap_or(Json::Null)).await.is_err() {
                        return;
                    }
                }
                if ended {
                    return; // exited: nothing more will come
                }
                loop {
                    let n = tokio::select! {
                        n = notes.recv() => n,
                        _ = tx.closed() => return,
                    };
                    match n {
                        Ok(Note::Event(e)) if e.session == id && e.seq > last => {
                            let end = matches!(e.kind, EventKind::Exited { .. });
                            if tx.send(serde_json::to_value(&e).unwrap_or(Json::Null)).await.is_err() || end {
                                return;
                            }
                        }
                        Ok(Note::Record(c)) if c.removed && c.session.id == id => return,
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::debug!(session = %id, "agents.events subscriber lagged {n}; ending (resume with since_seq)");
                            let _ = tx.send(json!({"error": "lagged"})).await;
                            return;
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            });
        }
        "agents.watch" => {
            let f: SessionFilter = params(p)?;
            let (snap, mut notes) = {
                let g = ss.lock(d);
                let mut snap: Vec<AgentSession> = g.recs.values().filter(|r| f.matches(&r.s)).map(|r| r.s.clone()).collect();
                snap.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
                (snap, ss.notes.subscribe())
            };
            tokio::spawn(async move {
                let mut shown: HashSet<AgentSessionId> = HashSet::new();
                for s in snap {
                    shown.insert(s.id.clone());
                    if tx.send(serde_json::to_value(SessionChange { session: s, removed: false }).unwrap_or(Json::Null)).await.is_err() {
                        return;
                    }
                }
                loop {
                    let n = tokio::select! {
                        n = notes.recv() => n,
                        _ = tx.closed() => return,
                    };
                    match n {
                        // a record that matches, or matched and no longer does (the watcher sees it leave)
                        Ok(Note::Record(c)) if f.matches(&c.session) || shown.contains(&c.session.id) => {
                            if f.matches(&c.session) && !c.removed {
                                shown.insert(c.session.id.clone());
                            } else {
                                shown.remove(&c.session.id);
                            }
                            if tx.send(serde_json::to_value(&*c).unwrap_or(Json::Null)).await.is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let _ = tx.send(json!({"error": "lagged"})).await;
                            return;
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            });
        }
        m => return Err(rpc(ErrorCode::UnknownMethod, format!("{m} has no stream"))),
    }
    Ok(rx)
}

/// `open_stream` for an app caller (remotecall's stream methods; the grant is checked there).
pub(crate) fn open_stream_for(d: &Arc<Daemon>, _ident: &AppIdent, method: &str, p: &Json) -> Result<mpsc::Receiver<Json>, RpcError> { open_stream(d, method, p.clone()) }

// ------------------------------------------------------------------ entry points

/// The app's identity as a controller: the caller's node (another node through `mmux.call`).
fn app_caller(d: &Daemon, ident: &AppIdent) -> Caller {
    let node = if ident.node.is_empty() { node_name(d) } else { ident.node.clone() };
    Caller::App(Controller { app: ident.app.clone(), role: ident.role.clone(), node })
}

/// App socket (local, or a remote caller's sink): `agents.*` session methods.
pub(crate) async fn app_call(d: &Arc<Daemon>, sink: &Arc<AppSink>, method: &str, p: Json) -> Result<Json, RpcError> {
    let caller = app_caller(d, sink.ident());
    if asn::STREAM_METHODS.contains(&method) {
        let rx = open_stream(d, method, p)?;
        let (stream, path) = crate::apps::remotecall::stream_socket(d, rx).await?;
        return Ok(json!({"stream": stream, "path": path, "node": d.bus.node()}));
    }
    call(d, &caller, method, p).await
}

/// Control socket: `agents.*` session methods for the local user. `None` = not one of them.
pub async fn control_call(d: &Arc<Daemon>, conn: &Arc<ConnCtx>, c: &Call) -> Option<Result<Value, RpcError>> {
    let Call::Unknown { method, params } = c else { return None };
    if !is_method(method) {
        return None;
    }
    if conn.internal {
        // daemon-internal callers (plugins, app sinks) are not the user: apps use their socket
        return Some(Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method}: apps call it on their app socket"))));
    }
    Some(call(d, &Caller::User, method, mp_to_json(params)).await.map(|v| json_to_mp(&v)))
}

/// Serve `mmux.agents.<method>` bus requests from the roster's control node (the user,
/// managing another machine's sessions); apps use `mmux.call`. `[apps] enabled = false`: nothing.
pub fn serve_bus(d: &Arc<Daemon>) {
    if !d.apps.enabled() {
        return;
    }
    d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(ControlNodeSink { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
}

struct ControlNodeSink {
    daemon: Weak<Daemon>,
}

#[async_trait]
impl BusSink for ControlNodeSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { asn::METHODS.iter().map(|m| asn::bus_topic(m)).collect() }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::Internal, "daemon is shutting down"))?;
        let method = msg.topic.strip_prefix(asn::BUS_PREFIX).filter(|m| is_method(m)).ok_or_else(|| rpc(ErrorCode::UnknownMethod, format!("{} is not an agent session topic", msg.topic)))?;
        let deny = |w: String| {
            tracing::info!(req = %msg.id, peer = %msg.from, topic = %msg.topic, why = %w, "agent session topic refused");
            Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{}: {w}", msg.topic)))
        };
        if !msg.app.is_empty() {
            return deny(format!("apps use mmux.call (app {} on {})", msg.app, msg.from));
        }
        let roster = d.apps.fleetdocs.roster().map(|(_, r)| r);
        if !crate::apps::bundles::is_control(roster.as_ref(), &msg.from) {
            return deny(format!("only the fleet's control node may call it (from {:?})", msg.from));
        }
        let p = if matches!(msg.data, Value::Nil) { json!({}) } else { mp_to_json(&msg.data) };
        call(&d, &Caller::User, method, p).await.map(|v| json_to_mp(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(a: &str) -> Caller { Caller::App(Controller { app: a.into(), role: "r".into(), node: "n".into() }) }

    #[test]
    fn config_reads_agents_keys_beside_the_table() {
        assert_eq!(SessionsConfig::from_toml(""), SessionsConfig::default());
        let c = SessionsConfig::from_toml("[agents]\nheuristics = false\nkeep_exited_ms = 5\nhuman_idle_ms = 7\n");
        assert_eq!((c.keep_exited_ms, c.human_idle_ms), (5, 7));
        assert_eq!(SessionsConfig::from_toml("[agents]\nkeep_exited_ms = -1\n"), SessionsConfig::default());
        let c = SessionsConfig::from_toml("[agents]\nstart_ready_ms = 9\nstart_confirm_ms = 4\n"); // #23
        assert_eq!((c.start_ready_ms, c.start_confirm_ms), (9, 4));
    }

    #[test]
    fn app_tags_are_namespaced_and_users_may_remove_any() {
        let cur: BTreeMap<String, String> = [("team".into(), "x".into()), ("a1/k".into(), "1".into()), ("a2/k".into(), "2".into())].into();
        let (set, rm) = tag_edit(&app("a1"), &cur, &[("k".into(), "9".into())].into(), &["team".into(), "k2".into()]).unwrap();
        assert_eq!(set, [("a1/k".to_owned(), "9".to_owned())].into());
        assert!(rm.is_empty(), "an app removes only its own keys: {rm:?}");
        let (_, rm) = tag_edit(&app("a1"), &cur, &BTreeMap::new(), &["k".into()]).unwrap();
        assert_eq!(rm, ["a1/k"]);
        let (_, rm) = tag_edit(&Caller::User, &cur, &BTreeMap::new(), &["a2/k".into(), "team".into()]).unwrap();
        assert_eq!(rm, ["a2/k", "team"]);
        assert!(tag_edit(&app("a1"), &cur, &[("BAD".into(), "v".into())].into(), &[]).is_err());
        assert!(tag_edit(&Caller::User, &cur, &[("k".into(), "v".repeat(257))].into(), &[]).is_err());
        let many: BTreeMap<String, String> = (0..32).map(|i| (format!("k{i}"), String::new())).collect();
        assert!(tag_edit(&Caller::User, &BTreeMap::new(), &many, &[]).is_ok());
        assert!(tag_edit(&Caller::User, &cur, &many, &[]).is_err(), "over 32");
    }

    #[test]
    fn control_needs_the_controller_and_auto_mode() {
        let c = Controller { app: "a".into(), role: "r".into(), node: "n".into() };
        let mut r = Rec::new(AgentSession { id: AgentSessionId::new(), controller: Some(c.clone()), ..Default::default() });
        assert!(may_control(&r, &Caller::App(c.clone())).is_ok());
        assert!(may_control(&r, &Caller::User).is_ok());
        let other_node = Caller::App(Controller { node: "m".into(), ..c.clone() });
        assert_eq!(mmux_proto::fleet::reason_of(&may_control(&r, &other_node).unwrap_err()), Some(why::NOT_CONTROLLER));
        r.s.mode = Mode::Human;
        let e = may_control(&r, &Caller::App(c.clone())).unwrap_err();
        assert_eq!((e.code, mmux_proto::fleet::reason_of(&e)), (ErrorCode::Busy, Some(why::HUMAN_HAS_CONTROL)));
        assert!(may_control(&r, &Caller::User).is_ok(), "users always may");
        r.s.yield_policy = Yield::Continue;
        assert!(may_control(&r, &Caller::App(c.clone())).is_ok(), "yield = continue keeps control");
        r.s.exited = Some(Exited { code: Some(0) });
        assert_eq!(mmux_proto::fleet::reason_of(&may_control(&r, &Caller::User).unwrap_err()), Some(why::EXITED));
    }

    #[test]
    fn grants_follow_the_contract() {
        assert_eq!(grant_for("agents.start"), Some(Grant::AgentsSpawn));
        assert_eq!(grant_for("agents.send"), Some(Grant::AgentsControl));
        assert_eq!(grant_for("agents.approve"), Some(Grant::AgentsApprove));
        assert_eq!(grant_for("agents.watch"), Some(Grant::AgentsRead));
        assert_eq!(grant_for("agents.tag"), Some(Grant::AgentsTag));
        assert_eq!(grant_for("agents.tools.add"), Some(Grant::AgentsTools));
        assert_eq!(grant_for("agents.release"), None);
        assert!(asn::METHODS.iter().all(|m| is_method(m)));
    }
}
