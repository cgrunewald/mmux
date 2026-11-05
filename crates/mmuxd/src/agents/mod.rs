//! Agent tracking in the daemon (CONTRACTS §3–§5): every coding agent in
//! this daemon's panes, from four sources, as `agent.list` / `agent.report` /
//! `agent.configure` and the `agent.state` event + bus signal.
//!
//! ```text
//! OSC 7501 ─▶ labels::on_agent_status ─▶ agents_on_osc ─┐
//! agent.report (hooks, CLI) ───────────────────────────┤
//! nested::detect (every scan_ms: procscan, ssh/tmux/screen) ─▶ Obs::Process ─┼─▶ Engine ─▶ Change ─▶ agent.state event
//! PaneNote::AgentScreen ─▶ agents_on_screen ────────────┤                    └▶ bus::publish_state
//! pane.write / INPUT frames ─▶ agents_on_input ─────────┘
//! 250 ms task ─▶ agents_tick ─▶ Engine::tick  (+ panes that exited / closed ─▶ gone)
//! pane exit / removal ─▶ agents_pane_gone ─▶ Engine::remove ─▶ gone at once
//! ```
//!
//! Screen watching: a pane is watched (`PaneHandle::agent_watch(Some)`, so its
//! actor sends `PaneNote::AgentScreen`) exactly while the engine has an agent
//! there: on the first emitted change of any source, off on `gone`, retimed on
//! `agent.configure`, and re-sent to the new actors after a handoff adopt.
//!
//! Layout: [`engine`] (a03), [`procscan`] (a04), [`screen`] (a06), [`bus`] (a15);
//! this file is the registry and glue (a02).
//!
//! The engine decides; this file only feeds it and turns every [`engine::Change`]
//! into an [`Entry`] (what `agent.list` shows) and one `agent.state` event with
//! the next `seq`. Lock order: `engine` → `inner` → (labels, panes). Nothing
//! that holds the label or pane locks calls in here.

pub mod bus;
pub mod engine;
pub mod nested;
pub mod procscan;
pub mod screen;

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

use mmux_proto::{
    agents::{
        self, AgentCall, AgentConfigureParams, AgentConfigureResult, AgentInfo, AgentListResult, AgentReportParams, AgentSource, AgentState,
        AgentStateEvent, AgentTable,
    },
    agents_match,
    error::{ErrorCode, RpcError},
    ids::{PaneId, SessionId},
    methods::Call,
    model::PaneState,
    value::Value,
    Event,
};

use self::{
    engine::{Change, Engine, Obs},
    screen::Watch,
};
use crate::{
    daemon::{ok, rpc},
    labels::parse_address,
    server::ConnCtx,
    Daemon,
};

/// One agent in a re-exec upgrade's handoff manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Handed {
    pub pane: PaneId,
    pub app: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// Highest tier that spoke for it (a lower one may not override it).
    pub top: AgentSource,
    pub at: u64,
    pub pid: Option<u32>,
    pub detail: Option<String>,
    /// A foreground program matched it (it goes when that program leaves).
    pub matched: bool,
}

/// What `agent.list` shows for one pane: the last emitted change.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub app: String,
    pub label: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// Daemon epoch ms of the last state change.
    pub at: u64,
    /// `seq` of the change that produced this entry.
    pub seq: u64,
    pub pid: Option<u32>,
    pub cwd: Option<String>,
    pub detail: Option<String>,
    /// Kept so a gone event still names the pane after its labels are forgotten.
    pub address: String,
    pub session: SessionId,
    /// The remote host (`ssh box claude`, OSC through `ssh box`): [`AgentInfo::via`].
    pub via: Option<String>,
}

#[derive(Debug, Default)]
struct Inner {
    entries: HashMap<PaneId, Entry>,
    /// `agent.report` times in the last second, per pane.
    reports: HashMap<PaneId, VecDeque<u64>>,
    /// The table the app pushed (`agent.configure`).
    pushed: Option<AgentTable>,
    /// Last process scan.
    scanned_at: u64,
    /// Foreground cwd from the last scan, per pane.
    fg_cwd: HashMap<PaneId, String>,
    /// What the last scan saw the pane's program run through (`nested::Found`):
    /// remote host and `tmux › ssh box`, per pane (absent: a plain local program).
    fg_via: HashMap<PaneId, (Option<String>, Option<String>)>,
    /// Panes whose actor was told to watch (`PaneHandle::agent_watch`), with what.
    watched: HashMap<PaneId, Watch>,
}

/// The daemon's agent registry.
#[derive(Debug, Default)]
pub struct Agents {
    pub engine: Mutex<engine::Engine>,
    /// Per-daemon, monotonic: bumps on every emitted change ([`agents::AgentInfo::seq`]).
    pub seq: AtomicU64,
    /// `daemon.toml [agents]`: overrides the table the app pushes (key by key).
    pub local: Option<AgentTable>,
    inner: Mutex<Inner>,
}

/// The effective table: built-ins < the app's push < `daemon.toml` (CONTRACTS §13.1).
pub fn effective_table(pushed: Option<&AgentTable>, local: Option<&AgentTable>) -> AgentTable {
    let mut t = agents_match::default_table();
    if let Some(p) = pushed {
        t = agents_match::merge(&t, p);
    }
    if let Some(l) = local {
        t = agents_match::merge(&t, l);
    }
    t
}

/// Longest timing value accepted from a table (1 h).
const MAX_TIMING_MS: u64 = 3_600_000;

/// Limits of a pushed table (CONTRACTS §3): programs and patterns via
/// [`agents_match::validate`], plus timing bounds; a bad table → `InvalidParams`.
pub fn validate_table(t: &AgentTable) -> Result<(), RpcError> {
    agents_match::validate(t).map_err(|e| rpc(ErrorCode::InvalidParams, format!("agents: {e}")))?;
    if let Some((app, _)) = t.programs.iter().find(|(_, r)| r.label.as_ref().is_some_and(|l| l.len() > agents::MAX_PATTERN)) {
        return Err(rpc(ErrorCode::InvalidParams, format!("agents: programs.{app}.label: max {} bytes", agents::MAX_PATTERN)));
    }
    let tm = &t.timing;
    let all = [
        ("appear_ms", tm.appear_ms),
        ("gone_ms", tm.gone_ms),
        ("scan_ms", tm.scan_ms),
        ("active_window_ms", tm.active_window_ms),
        ("quiet_ms", tm.quiet_ms),
        ("min_work_ms", tm.min_work_ms),
        ("coalesce_ms", tm.coalesce_ms),
    ];
    if let Some((k, v)) = all.iter().find(|(_, v)| *v > MAX_TIMING_MS) {
        return Err(rpc(ErrorCode::InvalidParams, format!("agents.timing.{k} = {v}: max {MAX_TIMING_MS}")));
    }
    if tm.scan_ms < 100 {
        return Err(rpc(ErrorCode::InvalidParams, format!("agents.timing.scan_ms = {}: min 100", tm.scan_ms)));
    }
    Ok(())
}

/// `s` cut to `max` bytes at a char boundary.
fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

impl Agents {
    /// `local` = `daemon.toml [agents]`.
    pub fn new(local: Option<AgentTable>) -> Self {
        let table = effective_table(None, local.as_ref());
        Self { engine: Mutex::new(Engine::new(table)), seq: AtomicU64::new(0), local, inner: Mutex::new(Inner::default()) }
    }

    /// One `agent.report` from `pane` at `now`: false = over [`agents::REPORT_RATE`] in the last second.
    fn take_report(&self, pane: PaneId, now: u64) -> bool {
        let mut g = self.inner.lock().unwrap();
        let q = g.reports.entry(pane).or_default();
        while q.front().is_some_and(|t| now.saturating_sub(*t) >= 1000) {
            q.pop_front();
        }
        if q.len() >= agents::REPORT_RATE as usize {
            return false;
        }
        q.push_back(now);
        true
    }
}

impl Entry {
    fn info(&self, pane: PaneId, now: u64) -> AgentInfo {
        AgentInfo {
            pane,
            address: self.address.clone(),
            session: self.session,
            app: self.app.clone(),
            label: self.label.clone(),
            state: self.state,
            source: self.source,
            at: self.at,
            age_ms: now.saturating_sub(self.at),
            pid: self.pid,
            cwd: self.cwd.clone(),
            detail: self.detail.clone(),
            seq: self.seq,
            via: self.via.clone(),
        }
    }
}

impl Daemon {
    /// A pane that is there and whose program has not exited.
    fn agent_pane_live(&self, id: PaneId) -> bool {
        self.pane(id).is_some_and(|h| {
            let i = h.info.lock().unwrap();
            i.pane.exit_status.is_none() && i.pane.state != PaneState::Exited
        })
    }

    /// Pane by id, or by `address` (`t<n>` or a pane id) when given.
    fn agent_resolve(&self, pane: PaneId, address: Option<&str>) -> Result<PaneId, RpcError> {
        let id = match address {
            Some(a) => match a.parse::<PaneId>() {
                Ok(id) => id,
                Err(_) => {
                    if parse_address(a).is_none() {
                        return Err(rpc(ErrorCode::InvalidParams, format!("bad pane address {a:?} (want t<n>)")));
                    }
                    let ids: Vec<(PaneId, bool)> = self.panes.lock().unwrap().values().map(|h| (h.id, h.info.lock().unwrap().pane.private)).collect();
                    ids.into_iter().find(|(id, private)| self.pane_address(*id, *private) == a).map(|(id, _)| id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {a}")))?
                }
            },
            None => pane,
        };
        if self.agent_pane_live(id) {
            Ok(id)
        } else {
            Err(rpc(ErrorCode::NotFound, format!("no pane {id}")))
        }
    }

    /// Feed one observation (engine lock held through the emit, so `seq` follows engine order).
    fn agent_observe(&self, pane: PaneId, obs: Obs) -> Option<AgentInfo> {
        let now = crate::now_ms();
        let mut eng = self.agents.engine.lock().unwrap();
        let change = eng.observe(pane, obs, now)?;
        let ev = self.agent_emit(&eng, change, now);
        drop(eng);
        bus::publish_state(self, &ev);
        Some(ev.agent)
    }

    /// Record `c` (bump `seq`, update the entry) and send `agent.state`. Called with the engine locked.
    fn agent_emit(&self, eng: &Engine, c: Change, now: u64) -> AgentStateEvent {
        let live = self.pane(c.pane);
        let (session, cwd_pane, private) = match &live {
            Some(h) => {
                let i = h.info.lock().unwrap();
                (h.session, Some(i.pane.osc7_cwd.clone().unwrap_or_else(|| i.pane.cwd.clone())), i.pane.private)
            }
            None => (SessionId::default(), None, false),
        };
        let label = eng.table().programs.get(&c.agent.app).and_then(|r| r.label.clone()).unwrap_or_else(|| c.agent.app.clone());
        let mut g = self.agents.inner.lock().unwrap();
        let seq = self.agents.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let old = g.entries.get(&c.pane).cloned();
        let address = match (&live, &old) {
            (Some(_), _) => self.pane_address(c.pane, private),
            (None, Some(o)) => o.address.clone(),
            (None, None) => String::new(),
        };
        let (via, note) = match g.fg_via.get(&c.pane) {
            Some((v, n)) => (v.clone(), n.clone()),
            None => (old.as_ref().and_then(|o| o.via.clone()).filter(|_| c.gone), None),
        };
        // a remote agent's cwd is on the other machine: the pane's local one would mislead
        let cwd = if via.is_some() { None } else { g.fg_cwd.get(&c.pane).cloned().or(cwd_pane).or_else(|| old.as_ref().and_then(|o| o.cwd.clone())) };
        let e = Entry {
            app: c.agent.app.clone(),
            label,
            state: c.agent.state,
            source: c.agent.source,
            at: c.agent.at,
            seq,
            pid: c.agent.pid,
            cwd,
            detail: c.agent.detail.clone().or(note).map(|d| cut(d, agents::MAX_DETAIL)),
            address,
            session: if live.is_some() { session } else { old.map(|o| o.session).unwrap_or_default() },
            via,
        };
        let ev = AgentStateEvent { agent: e.info(c.pane, now), prev: c.prev, gone: c.gone };
        if c.gone {
            g.entries.remove(&c.pane);
            if g.watched.remove(&c.pane).is_some() {
                if let Some(h) = &live {
                    h.agent_watch(None);
                }
            }
        } else {
            g.entries.insert(c.pane, e);
            let w = Watch::from(&eng.table().timing);
            if g.watched.get(&c.pane) != Some(&w) {
                if let Some(h) = &live {
                    if h.agent_watch(Some(w)) {
                        g.watched.insert(c.pane, w);
                    }
                }
            }
        }
        tracing::debug!(pane = %c.pane, seq, gone = c.gone, "agent.state {} {} ({})", ev.agent.app, ev.agent.state.as_str(), ev.agent.source.as_str());
        if let Ok(event) = Event::typed::<agents::t::AgentStateChanged>(&ev) {
            let _ = self.events.send(event);
        }
        ev
    }

    fn agent_list(&self) -> AgentListResult {
        let now = crate::now_ms();
        let g = self.agents.inner.lock().unwrap();
        let mut agents: Vec<AgentInfo> = g.entries.iter().map(|(p, e)| e.info(*p, now)).collect();
        // read with the entries: `agent_emit` bumps seq and updates entries under this lock,
        // and clients drop events with seq <= rev as already in this list
        let rev = self.agents.seq.load(Ordering::SeqCst);
        drop(g);
        agents.retain(|a| self.agent_pane_live(a.pane));
        agents.sort_by_key(|a| (parse_address(&a.address), a.pane));
        AgentListResult { agents, rev }
    }

    /// `conn` must be a process of the pane, or the app's connection ([`crate::peer::Others::App`], §14).
    fn agent_report(&self, conn: &ConnCtx, p: AgentReportParams) -> Result<AgentInfo, RpcError> {
        let id = self.agent_resolve(p.pane, p.address.as_deref())?;
        self.check_caller(conn, id, "agent.report", crate::peer::Others::App)?;
        let id = self.agent_report_pane(conn, id, &p);
        if !self.agents.take_report(id, crate::now_ms()) {
            return Err(rpc(ErrorCode::Busy, format!("more than {} agent reports a second from this pane", agents::REPORT_RATE)));
        }
        if p.state.is_none() && !p.ended {
            return Err(rpc(ErrorCode::InvalidParams, "agent.report needs a state or ended = true"));
        }
        let detail = p.detail.or(p.event).filter(|d| !d.is_empty()).map(|d| cut(d, agents::MAX_DETAIL));
        let app = p.app.filter(|a| !a.is_empty());
        if let Some(info) = self.agent_observe(id, Obs::Report { state: p.state, ended: p.ended, app, detail }) {
            return Ok(info);
        }
        // nothing changed (or coalesced): what the pane shows now
        let now = crate::now_ms();
        let g = self.agents.inner.lock().unwrap();
        Ok(match g.entries.get(&id) {
            Some(e) => e.info(id, now),
            None => {
                drop(g);
                let (session, private) = self.pane(id).map(|h| (h.session, h.info.lock().unwrap().pane.private)).unwrap_or_default();
                AgentInfo { pane: id, address: self.pane_address(id, private), session, ..Default::default() }
            }
        })
    }

    /// The pane a report from `conn` is really about. A hook carries the
    /// environment of whoever started the process that runs it: Codex runs its
    /// hooks and `notify` from a shared app-server daemon that the first Codex
    /// started (reparented, still in that pane's session), so `$MMUX_PANE` names
    /// that first pane, long after Codex left it. A report (no explicit address)
    /// from a process that doesn't descend from the named pane's program, for a
    /// pane that doesn't run the app, goes to the one pane that does (with none
    /// or several, to the pane it names, as before).
    fn agent_report_pane(&self, conn: &ConnCtx, id: PaneId, p: &AgentReportParams) -> PaneId {
        let (Some(app), None, Some(peer)) = (p.app.as_deref().filter(|a| !a.is_empty()), &p.address, conn.peer) else { return id };
        let running = self.agents.engine.lock().unwrap().running(app);
        let [only] = running[..] else { return id };
        if only == id {
            return id;
        }
        // the agent's own hook descends from the pane's program; Codex's app-server was
        // reparented (it may still be in the first pane's session, so not `of_pane`)
        let root = self.pane(id).and_then(|h| h.info.lock().unwrap().pane.pid);
        if root.is_some_and(|r| crate::peer::descends_from(peer.pid, r as i32)) {
            return id;
        }
        tracing::debug!(from = %id, to = %only, "agent.report from outside the panes: {app} runs in the other pane");
        only
    }

    fn agent_configure(&self, p: AgentConfigureParams) -> Result<AgentConfigureResult, RpcError> {
        validate_table(&p.table)?;
        let pushed = agents_match::try_merge(&agents_match::default_table(), &p.table).map_err(|e| rpc(ErrorCode::InvalidParams, format!("agents: {e}")))?;
        let table = match &self.agents.local {
            Some(l) => agents_match::merge(&pushed, l),
            None => pushed,
        };
        let apps = table.programs.keys().cloned().collect();
        let w = Watch::from(&table.timing);
        let mut eng = self.agents.engine.lock().unwrap();
        eng.set_table(table);
        let mut g = self.agents.inner.lock().unwrap();
        g.pushed = Some(p.table);
        // retime every watched pane
        let stale: Vec<PaneId> = g.watched.iter().filter(|(_, v)| **v != w).map(|(p, _)| *p).collect();
        for p in stale {
            match self.pane(p) {
                Some(h) if h.agent_watch(Some(w)) => g.watched.insert(p, w),
                _ => g.watched.remove(&p),
            };
        }
        drop(g);
        drop(eng);
        Ok(AgentConfigureResult { apps })
    }

    /// `agent.*` requests; `None` = not an agent method.
    pub(crate) fn agent_call(&self, conn: &ConnCtx, call: &Call) -> Option<Result<Value, RpcError>> {
        let c = match agents::decode(call)? {
            Ok(c) => c,
            Err(e) => return Some(Err(e.to_rpc())),
        };
        Some(match c {
            AgentCall::List => ok(&self.agent_list()),
            AgentCall::Configure(p) => self.agent_configure(p).and_then(|r| ok(&r)),
            AgentCall::Report(p) => self.agent_report(conn, p).and_then(|r| ok(&r)),
        })
    }

    /// OSC 7501 from pane `id` (called by `labels::on_agent_status`).
    pub fn agents_on_osc(&self, id: PaneId, state: AgentState, app: Option<String>) {
        if !self.agent_pane_live(id) {
            return;
        }
        self.agent_observe(id, Obs::Osc { state, app });
    }

    /// OSC 7501 `ended=1` from pane `id`: the agent's session ended (its hook,
    /// through ssh or tmux). Like an `ended` report: the agent goes at once.
    pub fn agents_on_osc_end(&self, id: PaneId, app: Option<String>) {
        if !self.agent_pane_live(id) || self.agents.engine.lock().unwrap().get(id).is_none() {
            return;
        }
        self.agent_observe(id, Obs::Report { state: None, ended: true, app, detail: None });
    }

    /// Output activity + screen tail of pane `pane` (`PaneNote::AgentScreen`);
    /// `output_bytes` = non-echo output bytes in the last `active_window_ms`.
    pub fn agents_on_screen(&self, pane: PaneId, output_bytes: u64, last_output_ms: u64, last_input_ms: u64, tail: Vec<String>) {
        if !self.agents.engine.lock().unwrap().table().heuristics || !self.agent_pane_live(pane) {
            return;
        }
        self.agent_observe(pane, Obs::Screen { output_bytes, last_output_ms, last_input_ms, tail });
    }

    /// The user typed (or pasted) `bytes` into pane `id` (`done` → `idle`; Esc or
    /// Ctrl-C alone is also an interrupt): `pane.write` and client INPUT frames.
    /// A pane without an agent costs one lookup.
    pub fn agents_on_input(&self, id: PaneId, bytes: &[u8]) {
        if self.agents.engine.lock().unwrap().get(id).is_none() {
            return;
        }
        self.agent_observe(id, Obs::Input);
        if matches!(bytes, [0x1b] | [0x03]) {
            self.agent_observe(id, Obs::Interrupt);
        }
    }

    /// Pane `id` exited or was removed: its agent goes now (not on the next tick).
    pub fn agents_pane_gone(&self, id: PaneId) {
        let now = crate::now_ms();
        let mut eng = self.agents.engine.lock().unwrap();
        let ev = eng.remove(id).map(|c| self.agent_emit(&eng, c, now));
        self.agents.inner.lock().unwrap().watched.remove(&id);
        drop(eng);
        if let Some(ev) = ev {
            bus::publish_state(self, &ev);
        }
    }

    /// Agents to carry over a re-exec upgrade (handoff manifest).
    pub fn agents_handoff(&self) -> Vec<Handed> {
        let eng = self.agents.engine.lock().unwrap();
        eng.handoff()
            .into_iter()
            .map(|(pane, a, top, matched)| Handed { pane, app: a.app, state: a.state, source: a.source, top, at: a.at, pid: a.pid, detail: a.detail, matched })
            .collect()
    }

    /// The new image after a re-exec upgrade: take over the old image's agents
    /// (panes that came over only). `agent.list` shows them; nothing is re-alerted.
    pub fn agents_adopt(&self, handed: Vec<Handed>) {
        let now = crate::now_ms();
        let mut eng = self.agents.engine.lock().unwrap();
        for h in handed {
            if !self.agent_pane_live(h.pane) {
                continue;
            }
            let agent = engine::Agent { app: h.app, state: h.state, source: h.source, at: h.at, pid: h.pid, detail: h.detail };
            eng.adopt(h.pane, agent.clone(), h.top, h.matched, now);
            self.agent_emit(&eng, Change { pane: h.pane, agent, prev: None, gone: false }, now);
        }
    }

    /// After a handoff adopt the pane actors are new and watch nothing:
    /// re-send the watch to every pane the engine has an agent on.
    pub fn agents_rewatch(&self) {
        let eng = self.agents.engine.lock().unwrap();
        let w = Watch::from(&eng.table().timing);
        let mut g = self.agents.inner.lock().unwrap();
        g.watched.clear();
        for (p, _) in eng.agents() {
            if self.pane(p).is_some_and(|h| h.agent_watch(Some(w))) {
                g.watched.insert(p, w);
            }
        }
    }

    /// Every 250 ms: process scan when due, engine timers, emit changes;
    /// agents of panes that exited or closed go.
    pub fn agents_tick(&self, now_ms: u64) {
        let (enabled, scan_ms) = {
            let e = self.agents.engine.lock().unwrap();
            (e.table().enabled, e.table().timing.scan_ms.max(100))
        };
        let due = {
            let mut g = self.agents.inner.lock().unwrap();
            let due = now_ms.saturating_sub(g.scanned_at) >= scan_ms;
            if due {
                g.scanned_at = now_ms;
            }
            due
        };
        let mut out = Vec::new();
        if due && enabled {
            // scan outside every lock: procscan reads the OS process table
            let roots: Vec<(PaneId, u32)> = self
                .panes
                .lock()
                .unwrap()
                .values()
                .filter_map(|h| {
                    let i = h.info.lock().unwrap();
                    (i.pane.exit_status.is_none() && i.pane.state == PaneState::Running).then_some((h.id, i.pane.pid?))
                })
                .collect();
            let table = self.agents.engine.lock().unwrap().table().clone();
            let scans: Vec<(PaneId, Option<nested::Found>)> = roots.into_iter().map(|(id, pid)| (id, nested::detect(&table, pid))).collect();
            {
                let mut g = self.agents.inner.lock().unwrap();
                for (id, fg) in &scans {
                    match fg.as_ref().and_then(|f| f.fg.cwd.clone()) {
                        Some(c) => g.fg_cwd.insert(*id, c),
                        None => g.fg_cwd.remove(id),
                    };
                    match fg.as_ref().filter(|f| f.via.is_some() || !f.path.is_empty()) {
                        Some(f) => g.fg_via.insert(*id, (f.via.clone(), f.note())),
                        None => g.fg_via.remove(id),
                    };
                }
            }
            let mut eng = self.agents.engine.lock().unwrap();
            for (id, fg) in scans {
                let obs = match fg {
                    Some(f) => Obs::Process { app: f.app, pid: Some(f.fg.pid) },
                    None => Obs::Process { app: None, pid: None },
                };
                if let Some(c) = eng.observe(id, obs, now_ms) {
                    out.push(self.agent_emit(&eng, c, now_ms));
                }
            }
        }
        {
            let mut eng = self.agents.engine.lock().unwrap();
            for c in eng.tick(now_ms) {
                out.push(self.agent_emit(&eng, c, now_ms));
            }
            let dead: Vec<PaneId> = eng.agents().map(|(p, _)| p).filter(|p| !self.agent_pane_live(*p)).collect();
            for p in dead {
                if let Some(c) = eng.remove(p) {
                    out.push(self.agent_emit(&eng, c, now_ms));
                }
            }
        }
        {
            // registry state of panes that are gone for good
            let mut g = self.agents.inner.lock().unwrap();
            let Inner { entries, reports, fg_cwd, fg_via, watched, .. } = &mut *g;
            let known: Vec<PaneId> = reports.keys().chain(fg_cwd.keys()).chain(fg_via.keys()).chain(entries.keys()).chain(watched.keys()).copied().collect();
            for p in known {
                if self.pane(p).is_none() {
                    entries.remove(&p);
                    reports.remove(&p);
                    fg_cwd.remove(&p);
                    fg_via.remove(&p);
                    watched.remove(&p);
                }
            }
        }
        for ev in &out {
            bus::publish_state(self, ev);
        }
    }
}

#[cfg(test)]
mod tests {
    use mmux_proto::agents::ProgramRule;

    use super::*;

    #[test]
    fn report_rate_is_per_pane_and_sliding() {
        let a = Agents::new(None);
        let (p, q) = (PaneId::new(), PaneId::new());
        for i in 0..agents::REPORT_RATE as u64 {
            assert!(a.take_report(p, 10_000 + i), "report {i}");
        }
        assert!(!a.take_report(p, 10_500), "21st within a second");
        assert!(a.take_report(q, 10_500), "other pane has its own budget");
        assert!(a.take_report(p, 11_000), "oldest left the window");
        assert!(!a.take_report(p, 11_000));
    }

    #[test]
    fn table_limits() {
        let mut t = AgentTable::default();
        assert!(validate_table(&t).is_ok());
        t.programs.insert("x".into(), ProgramRule { blocked: vec!["y".into(); agents::MAX_PATTERNS + 1], ..Default::default() });
        assert_eq!(validate_table(&t).unwrap_err().code, ErrorCode::InvalidParams);
        t.programs.insert("x".into(), ProgramRule { idle: vec!["y".repeat(agents::MAX_PATTERN + 1)], ..Default::default() });
        assert_eq!(validate_table(&t).unwrap_err().code, ErrorCode::InvalidParams);
        t.programs.clear();
        for i in 0..=agents::MAX_PROGRAMS {
            t.programs.insert(format!("p{i}"), ProgramRule::default());
        }
        assert_eq!(validate_table(&t).unwrap_err().code, ErrorCode::InvalidParams);
        let mut t = AgentTable::default();
        t.timing.scan_ms = 0;
        assert_eq!(validate_table(&t).unwrap_err().code, ErrorCode::InvalidParams);
    }

    #[test]
    fn detail_cut_at_char_boundary() {
        assert_eq!(cut("é".repeat(200), agents::MAX_DETAIL).len(), agents::MAX_DETAIL);
        assert_eq!(cut(format!("{}é", "a".repeat(255)), agents::MAX_DETAIL), "a".repeat(255));
    }
}
