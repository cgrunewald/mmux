//! The pure agent state machine (CONTRACTS §4, a03): presence, source
//! precedence (`Osc > Hook > Screen`), debounce and coalescing. No clock and no
//! I/O: every input carries `now_ms`.
//!
//! ```text
//! Process (table match) ─ held appear_ms (confirmed by a later scan) ─▶ idle
//! Osc / Report ─ create at once, state by tier (Osc 3 > Hook 2 > Screen 1)
//! Screen (heuristics on, the app's rule has screen on, no higher tier spoke):
//!   ≥ 16 B in active_window_ms, not echo (≤ 300 ms after input) ─▶ working
//!   quiet ≥ quiet_ms ─▶ screen_match(tail): blocked │ idle → done iff worked ≥ min_work_ms │ stay
//! Input: done ─▶ idle (any tier)        pid change: tiers reset, state idle
//! Process gone gone_ms (after having matched) │ ended report │ pane died ─▶ gone
//! Emission: ≤ 1 change per pane per coalesce_ms (latest wins, tick flushes),
//!           except into blocked / done and gone: at once.
//! ```

use std::collections::BTreeMap;

use mmux_proto::{
    agents::{AgentSource, AgentState, AgentTable, ProgramRule},
    agents_match::screen_match,
    ids::PaneId,
};

/// Output within this long after input is echo, not agent activity.
pub const ECHO_MS: u64 = 300;
/// Bytes in the active window that make output "active".
pub const ACTIVE_BYTES: u64 = 16;

/// One observation about a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obs {
    /// The pane's foreground program: its table app (`None` = no match) and pid.
    Process { app: Option<String>, pid: Option<u32> },
    /// OSC 7501 from the pane's output.
    Osc { state: AgentState, app: Option<String> },
    /// `agent.report` (hooks, `mmux agents report`).
    Report { state: Option<AgentState>, ended: bool, app: Option<String>, detail: Option<String> },
    /// Output activity and the last non-blank screen lines. `output_bytes` =
    /// bytes written in the last `active_window_ms`; times are the same clock
    /// as `now_ms` (`0` = never).
    Screen { output_bytes: u64, last_output_ms: u64, last_input_ms: u64, tail: Vec<String> },
    /// The user typed into the pane.
    Input,
}

/// An agent the engine tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub app: String,
    pub state: AgentState,
    pub source: AgentSource,
    /// `now_ms` of the last state change.
    pub at: u64,
    pub pid: Option<u32>,
    pub detail: Option<String>,
}

/// One change to emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub pane: PaneId,
    /// The agent after the change (before it, when `gone`).
    pub agent: Agent,
    /// The state last emitted for this pane (`None` = the agent just appeared).
    pub prev: Option<AgentState>,
    pub gone: bool,
}

/// State precedence: a lower rank never overrides a higher one that spoke.
fn rank(s: AgentSource) -> u8 {
    // Negative control, test-only (scripts/agents-demo.sh): MMUX_AGENTS_NEGATIVE=flat makes Osc, Hook and Screen equal (latest wins).
    static FLAT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if s != AgentSource::Process && *FLAT.get_or_init(|| std::env::var("MMUX_AGENTS_NEGATIVE").is_ok_and(|v| v == "flat")) { return 1; }
    match s {
        AgentSource::Osc => 3,
        AgentSource::Hook => 2,
        AgentSource::Screen => 1,
        AgentSource::Process => 0,
    }
}

/// Everything the engine keeps for one pane.
#[derive(Debug, Default)]
struct Pane {
    agent: Option<Agent>,
    /// Highest tier that spoke during this agent's life.
    top: u8,
    /// A matching program waiting out `appear_ms`: (app, pid, first seen).
    cand: Option<(String, Option<u32>, u64)>,
    /// The agent has matched a foreground program (so it goes when that leaves).
    matched: bool,
    /// First scan without a match, while `matched`.
    unmatched_since: Option<u64>,
    /// When Screen-sourced work started.
    work_start: Option<u64>,
    /// Last non-echo output and the screen tail (from `Obs::Screen`).
    last_output_ms: Option<u64>,
    tail: Vec<String>,
    /// The agent that just left (for the `gone` change).
    gone: Option<Agent>,
    /// Last emitted state (`None` = nothing emitted yet) and when.
    emitted: Option<AgentState>,
    last_emit: Option<u64>,
}

impl Pane {
    /// `state` from `source`, if its tier is not below the highest that spoke.
    fn speak(&mut self, state: AgentState, source: AgentSource, now_ms: u64) -> bool {
        let r = rank(source);
        let Some(a) = self.agent.as_mut() else { return false };
        if r < self.top {
            return false;
        }
        self.top = r;
        if a.state != state {
            a.state = state;
            a.at = now_ms;
        }
        a.source = source;
        true
    }

    /// A new process in the pane: tiers reset, back to idle.
    fn reset(&mut self, app: String, pid: Option<u32>, now_ms: u64) {
        self.top = 0;
        self.work_start = None;
        self.last_output_ms = None;
        self.tail.clear();
        if let Some(a) = self.agent.as_mut() {
            if a.state != AgentState::Idle {
                a.state = AgentState::Idle;
                a.at = now_ms;
            }
            a.app = app;
            a.pid = pid;
            a.source = AgentSource::Process;
            a.detail = None;
        }
    }

    /// The agent leaves the pane.
    fn leave(&mut self) {
        if let Some(a) = self.agent.take() {
            self.gone = Some(a);
        }
    }

    fn create(&mut self, app: String, pid: Option<u32>, state: AgentState, source: AgentSource, now_ms: u64) {
        *self = Pane { emitted: self.emitted, last_emit: self.last_emit, ..Pane::default() };
        self.agent = Some(Agent { app, state, source, at: now_ms, pid, detail: None });
    }
}

/// The state machine for every pane of one daemon.
#[derive(Debug, Default)]
pub struct Engine {
    table: AgentTable,
    panes: BTreeMap<PaneId, Pane>,
}

impl Engine {
    pub fn new(table: AgentTable) -> Self { Self { table, panes: BTreeMap::new() } }

    pub fn table(&self) -> &AgentTable { &self.table }

    /// A new merged table (`agent.configure`, daemon.toml).
    pub fn set_table(&mut self, table: AgentTable) { self.table = table; }

    /// The agent's current state (emission may still be coalescing).
    pub fn get(&self, pane: PaneId) -> Option<&Agent> { self.panes.get(&pane)?.agent.as_ref() }

    /// Every agent, by pane.
    pub fn agents(&self) -> impl Iterator<Item = (PaneId, &Agent)> {
        self.panes.iter().filter_map(|(p, s)| Some((*p, s.agent.as_ref()?)))
    }

    /// Every agent with the highest tier that spoke for it and whether a
    /// foreground program matched it: what a re-exec upgrade carries over.
    pub fn handoff(&self) -> Vec<(PaneId, Agent, AgentSource, bool)> {
        let src = |r: u8| match r {
            3 => AgentSource::Osc,
            2 => AgentSource::Hook,
            1 => AgentSource::Screen,
            _ => AgentSource::Process,
        };
        self.panes.iter().filter_map(|(id, p)| Some((*id, p.agent.clone()?, src(p.top), p.matched))).collect()
    }

    /// Take over an agent from the image before a re-exec upgrade: same state,
    /// same tier, already emitted (clients reconnect and list it).
    pub fn adopt(&mut self, pane: PaneId, agent: Agent, top: AgentSource, matched: bool, now_ms: u64) {
        let emitted = Some(agent.state);
        self.panes.insert(pane, Pane { agent: Some(agent), top: rank(top), matched, emitted, last_emit: Some(now_ms), ..Pane::default() });
    }

    /// Feed one observation; returns the change to emit now, if any.
    pub fn observe(&mut self, pane: PaneId, obs: Obs, now_ms: u64) -> Option<Change> {
        let t = self.table.timing;
        let heuristics = self.table.heuristics;
        let enabled = self.table.enabled;
        let p = self.panes.entry(pane).or_default();
        match obs {
            Obs::Process { app, pid } => {
                if !enabled {
                    return None;
                }
                match (p.agent.is_some(), app) {
                    (false, None) => p.cand = None,
                    (false, Some(app)) => match &p.cand {
                        Some((a, cp, since)) if *a == app && *cp == pid => {
                            // Held appear_ms, confirmed by this scan.
                            if now_ms.saturating_sub(*since) >= t.appear_ms {
                                p.create(app, pid, AgentState::Idle, AgentSource::Process, now_ms);
                                p.matched = true;
                            }
                        }
                        _ => p.cand = Some((app, pid, now_ms)),
                    },
                    (true, Some(app)) => {
                        p.unmatched_since = None;
                        let a = p.agent.as_mut().expect("agent");
                        let new_process = (a.pid.is_some() && a.pid != pid) || (p.matched && a.app != app);
                        if new_process {
                            p.reset(app, pid, now_ms);
                        } else {
                            a.pid = pid;
                            a.app = app;
                        }
                        p.matched = true;
                    }
                    (true, None) => {
                        if p.matched {
                            let since = *p.unmatched_since.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= t.gone_ms {
                                p.leave();
                            }
                        }
                    }
                }
            }
            Obs::Osc { state, app } => {
                ensure(p, app, now_ms);
                p.speak(state, AgentSource::Osc, now_ms);
            }
            Obs::Report { ended: true, .. } => p.leave(),
            Obs::Report { state, app, detail, .. } => {
                ensure(p, app, now_ms);
                match state {
                    Some(s) => {
                        if p.speak(s, AgentSource::Hook, now_ms) {
                            p.agent.as_mut().expect("agent").detail = detail;
                        }
                    }
                    None => {
                        if detail.is_some() {
                            p.agent.as_mut().expect("agent").detail = detail;
                        }
                    }
                }
            }
            Obs::Screen { output_bytes, last_output_ms, last_input_ms, tail } => {
                if !enabled || !heuristics || p.agent.is_none() || p.top > rank(AgentSource::Screen) || !rule(&self.table, p.agent.as_ref()).screen_on() {
                    return None;
                }
                let echo = last_input_ms != 0 && last_output_ms >= last_input_ms && last_output_ms - last_input_ms <= ECHO_MS;
                if !echo && last_output_ms != 0 {
                    p.last_output_ms = Some(p.last_output_ms.map_or(last_output_ms, |o| o.max(last_output_ms)));
                }
                p.tail = tail;
                let active = !echo && output_bytes >= ACTIVE_BYTES && now_ms.saturating_sub(last_output_ms) <= t.active_window_ms;
                if active {
                    let was = p.agent.as_ref().map(|a| a.state);
                    if p.speak(AgentState::Working, AgentSource::Screen, now_ms) && was != Some(AgentState::Working) {
                        p.work_start = Some(now_ms);
                    }
                } else {
                    quiet(p, rule(&self.table, p.agent.as_ref()), t.quiet_ms, t.min_work_ms, now_ms);
                }
            }
            Obs::Input => {
                if let Some(a) = p.agent.as_mut() {
                    if a.state == AgentState::Done {
                        a.state = AgentState::Idle;
                        a.at = now_ms;
                    }
                }
            }
        }
        commit(pane, p, t.coalesce_ms, now_ms)
    }

    /// Timers: gone debounce, quiet → screen tail, coalesced emission.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Change> {
        let t = self.table.timing;
        let heuristics = self.table.enabled && self.table.heuristics;
        let mut out = Vec::new();
        for (pane, p) in self.panes.iter_mut() {
            if let Some(since) = p.unmatched_since {
                if p.agent.is_some() && now_ms.saturating_sub(since) >= t.gone_ms {
                    p.leave();
                }
            }
            if heuristics && p.agent.is_some() && p.top <= rank(AgentSource::Screen) {
                let r = rule(&self.table, p.agent.as_ref());
                if r.screen_on() {
                    quiet(p, r, t.quiet_ms, t.min_work_ms, now_ms);
                }
            }
            out.extend(commit(*pane, p, t.coalesce_ms, now_ms));
        }
        self.panes.retain(|_, p| p.agent.is_some() || p.cand.is_some() || p.emitted.is_some());
        out
    }

    /// The pane is gone: its agent goes too (at once).
    pub fn remove(&mut self, pane: PaneId) -> Option<Change> {
        let p = self.panes.remove(&pane)?;
        let agent = p.agent?;
        let prev = p.emitted?;
        Some(Change { pane, agent, prev: Some(prev), gone: true })
    }
}

/// The table rule for `agent`'s app (no patterns when the app is not in the table).
fn rule<'a>(table: &'a AgentTable, agent: Option<&Agent>) -> std::borrow::Cow<'a, ProgramRule> {
    match agent.and_then(|a| table.programs.get(&a.app)) {
        Some(r) => std::borrow::Cow::Borrowed(r),
        None => std::borrow::Cow::Owned(ProgramRule::default()),
    }
}

/// Create the agent for an explicit report (Osc / Report) if there is none.
fn ensure(p: &mut Pane, app: Option<String>, now_ms: u64) {
    match p.agent.as_mut() {
        Some(a) => {
            if let Some(app) = app {
                a.app = app;
            }
        }
        None => {
            let app = app.or_else(|| p.cand.as_ref().map(|c| c.0.clone())).unwrap_or_else(|| "agent".to_owned());
            p.create(app, None, AgentState::Idle, AgentSource::Process, now_ms);
        }
    }
}

/// Quiet ≥ `quiet_ms` since the last output: read the screen tail.
fn quiet(p: &mut Pane, rule: std::borrow::Cow<'_, ProgramRule>, quiet_ms: u64, min_work_ms: u64, now_ms: u64) {
    let Some(last) = p.last_output_ms else { return };
    if now_ms.saturating_sub(last) < quiet_ms {
        return;
    }
    let Some(state) = p.agent.as_ref().map(|a| a.state) else { return };
    match screen_match(&rule, &p.tail) {
        Some(AgentState::Blocked) => {
            p.speak(AgentState::Blocked, AgentSource::Screen, now_ms);
        }
        Some(AgentState::Idle) if state == AgentState::Working => {
            let worked = p.work_start.map_or(0, |s| last.saturating_sub(s));
            let to = if worked >= min_work_ms { AgentState::Done } else { AgentState::Idle };
            if p.speak(to, AgentSource::Screen, now_ms) {
                p.work_start = None;
            }
        }
        _ => {}
    }
}

/// Emit what changed since the last emission, under the coalescing rule.
fn commit(pane: PaneId, p: &mut Pane, coalesce_ms: u64, now_ms: u64) -> Option<Change> {
    let Some(agent) = p.agent.as_ref() else {
        // Gone: at once (only if the agent was ever emitted); the pane starts over.
        let left = p.gone.take()?;
        let prev = p.emitted;
        *p = Pane { last_emit: Some(now_ms), ..Pane::default() };
        return Some(Change { pane, agent: left, prev: Some(prev?), gone: true });
    };
    if p.emitted == Some(agent.state) {
        return None;
    }
    let urgent = matches!(agent.state, AgentState::Blocked | AgentState::Done);
    let due = p.last_emit.is_none_or(|t| now_ms.saturating_sub(t) >= coalesce_ms);
    if p.emitted.is_some() && !urgent && !due {
        return None; // pending: a later tick flushes the latest state
    }
    let prev = p.emitted.replace(agent.state);
    p.last_emit = Some(now_ms);
    Some(Change { pane, agent: agent.clone(), prev, gone: false })
}
