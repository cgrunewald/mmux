//! The pure agent state machine (CONTRACTS §4, a03): presence, source
//! precedence (`Osc > Hook > Screen`), debounce and coalescing. No clock and no
//! I/O: every input carries `now_ms`.
//!
//! ```text
//! Process (table match) ─ held appear_ms (confirmed by a later scan) ─▶ idle
//! Osc / Report ─ create at once, state by tier (Osc 3 > Hook 2 > Screen 1)
//! Screen (heuristics on, the app's rule has screen on, no higher tier spoke):
//!   ≥ 16 B in active_window_ms, not echo (≤ 300 ms after input) ─▶ working
//!   quiet ≥ quiet_ms ─▶ screen_match(tail): blocked │ idle → done iff worked ≥ min_work_ms │
//!     known UI ready (fingerprint: prompt box, no working indicator) → done iff worked ≥
//!     min_work_ms and no interrupt, else idle │
//!     no match: blocked → idle (the prompt went) │ working → idle (worked < min_work_ms: a
//!     draw, at once; else once quiet ≥ QUIET_IDLE × quiet_ms)
//!   active but a known UI ready (or a UI-found agent's UI gone), not working: a redraw, nothing
//! Seen (its UI on a probed pane's screen) ─▶ idle, source screen, anchored to the program in
//!   front; gone when a quiet screen lacks the UI for FP_LOST × quiet_ms with no typing
//! Input: done ─▶ idle (any tier)        pid change: tiers reset, state idle
//! Interrupt (Esc / Ctrl-C alone) while working or blocked, then a quiet screen with no blocked
//!   pattern and no report since ─▶ idle (any tier: agents report nothing when interrupted)
//! Process gone gone_ms (after having matched) │ ended report │ pane died ─▶ gone
//!   (fu-agents: a program in front whose ancestors hold the agent's pid / anchor is the agent's
//!   own job, not the agent leaving)
//! Emission: ≤ 1 change per pane per coalesce_ms (latest wins, tick flushes),
//!           except into blocked / done and gone: at once.
//! ```

use std::collections::BTreeMap;

use super::fingerprint;
use mmux_proto::{
    agents::{AgentSource, AgentState, AgentTable, ProgramRule},
    agents_match::screen_match,
    ids::PaneId,
};

/// Output within this long after input is echo, not agent activity.
pub const ECHO_MS: u64 = 300;
/// Bytes in the active window that make output "active".
pub const ACTIVE_BYTES: u64 = 16;
/// A screen-sourced `working` that worked ≥ `min_work_ms` and whose screen
/// then stays quiet this many `quiet_ms` with no pattern on it is idle.
pub const QUIET_IDLE: u64 = 3;
/// An interrupt that no quiet screen confirmed within this long is dropped.
pub const INTERRUPT_MS: u64 = 30_000;
/// A UI-found agent ([`Obs::Seen`]) goes when a quiet screen hasn't shown its
/// UI for this many `quiet_ms` (at least `gone_ms`) and nobody typed meanwhile:
/// a menu under the prompt box can push the box out of the tail for a while.
pub const FP_LOST: u64 = 3;
/// The screen's input time may trail the interrupt's `now_ms` by this much
/// (the pane actor stamps it when it writes the bytes).
const INTERRUPT_SKEW_MS: u64 = 500;

/// One observation about a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obs {
    /// The pane's foreground program: its table app (`None` = no match) and pid.
    /// fu-agents: `parents` = its ancestors, nearest first, up to the pane's root: when the
    /// agent's process (or its anchor) is one of them, the program in front is the agent's own
    /// child (a job it gave the terminal to), and the agent has not left.
    Process { app: Option<String>, pid: Option<u32>, parents: Vec<u32> },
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
    /// The user pressed Esc or Ctrl-C alone (sent right after its `Input`).
    Interrupt,
    /// The screen shows `app`'s UI (`fingerprint::identify`, a pane with ssh /
    /// tmux / screen in front and no agent): presence, source screen.
    Seen { app: String },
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
    /// First scan without a match, while `matched` (or with another program than `anchor` in front).
    unmatched_since: Option<u64>,
    /// The foreground pid of the last process scan (`None`: the shell, or no scan yet).
    fg: Option<u32>,
    /// An agent created by Osc / Report while an unmatched program was in front
    /// (`ssh host`, a tmux client): that program's pid. The agent goes when it
    /// leaves the front, like a matched agent (an ssh session that ends takes its
    /// remote agent with it).
    anchor: Option<u32>,
    /// When Screen-sourced work started.
    work_start: Option<u64>,
    /// Last non-echo output and the screen tail (from `Obs::Screen`).
    last_output_ms: Option<u64>,
    tail: Vec<String>,
    /// `tail` was sampled in the quiet after this output (`last_output_ms`):
    /// only such a tail may say "nothing on screen" (a tick can run first).
    tail_quiet: Option<u64>,
    /// The last keys typed into the pane (an answer to a screen prompt redraws inside the
    /// echo window: the screen's blocked → idle waits `quiet_ms` after it).
    last_input_ms: u64,
    /// The last screen note was active (a burst that just began isn't a trickle).
    was_active: bool,
    /// `now_ms` of an Esc / Ctrl-C while working or blocked, until a quiet
    /// screen or a report settles it.
    interrupted: Option<u64>,
    /// The agent that just left (for the `gone` change).
    gone: Option<Agent>,
    /// Found by its UI on the screen ([`Obs::Seen`]): it goes once its UI has been
    /// off a quiet screen for [`FP_LOST_MS`]-ish (or its anchor leaves).
    fp: bool,
    /// Since when a quiet screen hasn't shown the UI (`fp` agents).
    fp_lost: Option<u64>,
    /// Last output or OSC seen on the pane, whatever the tier (most recently active, for reports).
    active_ms: u64,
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
        self.tail_quiet = None;
        self.was_active = false;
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
        *self = Pane { emitted: self.emitted, last_emit: self.last_emit, fg: self.fg, ..Pane::default() };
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

    /// The agent's screen shows a blocking prompt now (its rule's `blocked` patterns), quiet or not:
    /// a start prompt must not be typed into it (its Enter would answer it).
    pub fn screen_blocked(&self, pane: PaneId) -> bool {
        self.panes.get(&pane).is_some_and(|p| p.agent.is_some() && screen_match(&rule(&self.table, p.agent.as_ref()), &p.tail) == Some(AgentState::Blocked))
    }

    /// Panes whose foreground program is `app` by the process scan (the agent
    /// is really there, not only reported; also while it waits out `appear_ms`).
    pub fn running(&self, app: &str) -> Vec<PaneId> {
        let runs = |p: &Pane| (p.matched && p.agent.as_ref().is_some_and(|a| a.app == app)) || p.cand.as_ref().is_some_and(|c| c.0 == app);
        self.panes.iter().filter(|(_, p)| runs(p)).map(|(id, _)| *id).collect()
    }

    /// Last output or OSC seen on `pane` (0 = none): the most recently active of several.
    pub fn last_active(&self, pane: PaneId) -> u64 { self.panes.get(&pane).map_or(0, |p| p.active_ms) }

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
            Obs::Process { app, pid, parents } => {
                if !enabled {
                    return None;
                }
                p.fg = pid;
                let behind = |x: Option<u32>| x.is_some_and(|x| parents.contains(&x)); // fu-agents: x is an ancestor of the front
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
                        // fu-agents: the agent's own child in front (a job of the agent): still there
                        let own_child = behind(p.agent.as_ref().and_then(|a| a.pid)) || behind(p.anchor);
                        let away = (p.matched || p.anchor.is_some_and(|a| pid != Some(a))) && !own_child;
                        if !away {
                            p.unmatched_since = None;
                        } else {
                            let since = *p.unmatched_since.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= t.gone_ms {
                                p.leave();
                            }
                        }
                    }
                }
            }
            Obs::Seen { app } => {
                if !enabled || !heuristics || p.agent.is_some() {
                    return None;
                }
                let fg = p.fg;
                p.create(app, None, AgentState::Idle, AgentSource::Screen, now_ms);
                p.anchor = fg;
                p.fp = true;
            }
            Obs::Osc { state, app } => {
                p.active_ms = now_ms;
                ensure(p, app, now_ms);
                if p.speak(state, AgentSource::Osc, now_ms) {
                    p.interrupted = None;
                }
            }
            Obs::Report { ended: true, .. } => p.leave(),
            Obs::Report { state, app, detail, .. } => {
                ensure(p, app, now_ms);
                match state {
                    Some(s) => {
                        if p.speak(s, AgentSource::Hook, now_ms) {
                            p.agent.as_mut().expect("agent").detail = detail;
                            p.interrupted = None;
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
                p.active_ms = p.active_ms.max(last_output_ms);
                if !enabled || !heuristics || p.agent.is_none() {
                    return None;
                }
                if p.top > rank(AgentSource::Screen) {
                    // a higher tier owns the state; the screen only settles an interrupt
                    if let Some(at) = p.interrupted {
                        let after = last_input_ms.saturating_add(INTERRUPT_SKEW_MS) >= at;
                        let still = now_ms.saturating_sub(last_output_ms) >= t.quiet_ms;
                        if after && still && !tail.is_empty() {
                            p.interrupted = None;
                            if screen_match(&rule(&self.table, p.agent.as_ref()), &tail) != Some(AgentState::Blocked) {
                                let a = p.agent.as_mut().expect("agent");
                                if matches!(a.state, AgentState::Working | AgentState::Blocked) {
                                    a.state = AgentState::Idle;
                                    a.at = now_ms;
                                    a.detail = Some("interrupted".into());
                                }
                            }
                        }
                    }
                    return commit(pane, p, t.coalesce_ms, now_ms);
                }
                if !rule(&self.table, p.agent.as_ref()).screen_on() {
                    return None;
                }
                p.last_input_ms = p.last_input_ms.max(last_input_ms);
                let echo = last_input_ms != 0 && last_output_ms >= last_input_ms && last_output_ms - last_input_ms <= ECHO_MS;
                if !echo && last_output_ms != 0 {
                    p.last_output_ms = Some(p.last_output_ms.map_or(last_output_ms, |o| o.max(last_output_ms)));
                }
                p.tail = tail;
                let active = !echo && output_bytes >= ACTIVE_BYTES && now_ms.saturating_sub(last_output_ms) <= t.active_window_ms;
                let steady = std::mem::replace(&mut p.was_active, active);
                p.tail_quiet = if active { None } else { p.last_output_ms };
                let r = rule(&self.table, p.agent.as_ref());
                let on_screen = screen_match(&r, &p.tail);
                let prompt = active && on_screen == Some(AgentState::Blocked);
                let trickle = steady && crate::agents::screen::trickle(output_bytes, t.active_window_ms);
                let (app, state) = p.agent.as_ref().map(|a| (a.app.clone(), a.state)).expect("agent");
                let fpo = fingerprint::on(&app, &r);
                // blocked on screen, the prompt still there, no key since: a redraw, not an answer
                let unanswered = p.agent.as_ref().is_some_and(|a| a.state == AgentState::Blocked && a.source == AgentSource::Screen && p.last_input_ms < a.at);
                // a known UI drawing its prompt box with no working indicator (Claude Code's
                // footer ~9 s after launch, a clock) while idle or done: not work (after an
                // answered prompt it is: the turn goes on, maybe too fast to see a spinner)
                // (a UI-found agent: output without its UI on screen isn't its work either; it
                // has left, or a full-screen view is up)
                let redraw = active
                    && fpo
                    && on_screen != Some(AgentState::Blocked)
                    && matches!(state, AgentState::Idle | AgentState::Done)
                    && (fingerprint::ready(&app, &p.tail) || (p.fp && !fingerprint::shows(&app, &p.tail)));
                if p.fp {
                    let lost = !active && on_screen != Some(AgentState::Blocked) && state != AgentState::Blocked && !fingerprint::shows(&app, &p.tail);
                    if !lost {
                        p.fp_lost = None;
                    } else if p.tail_quiet.is_some() {
                        p.fp_lost.get_or_insert(now_ms);
                    }
                }
                if redraw {
                } else if prompt && (trickle || unanswered) {
                    // a prompt on screen and only a trickle of output (a blinking glyph): blocked
                    if p.speak(AgentState::Blocked, AgentSource::Screen, now_ms) {
                        asks(p);
                    }
                } else if active {
                    let was = p.agent.as_ref().map(|a| a.state);
                    // the turn's work goes on after an answered prompt: its start stays
                    if p.speak(AgentState::Working, AgentSource::Screen, now_ms) && !matches!(was, Some(AgentState::Working | AgentState::Blocked)) {
                        p.work_start = Some(now_ms);
                    }
                } else {
                    quiet(p, rule(&self.table, p.agent.as_ref()), t.quiet_ms, t.min_work_ms, now_ms);
                }
            }
            Obs::Input => {
                p.last_input_ms = now_ms;
                if let Some(a) = p.agent.as_mut() {
                    if a.state == AgentState::Done {
                        a.state = AgentState::Idle;
                        a.at = now_ms;
                    }
                }
            }
            Obs::Interrupt => {
                if p.agent.as_ref().is_some_and(|a| matches!(a.state, AgentState::Working | AgentState::Blocked)) {
                    p.interrupted = Some(now_ms);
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
            if p.interrupted.is_some_and(|at| now_ms.saturating_sub(at) >= INTERRUPT_MS) {
                p.interrupted = None;
            }
            // a UI-found agent whose UI left the screen (it exited on the other end of ssh)
            if let Some(since) = p.fp_lost.filter(|_| p.fp && p.agent.is_some()) {
                let hold = t.gone_ms.max(t.quiet_ms.saturating_mul(FP_LOST));
                if now_ms.saturating_sub(since) >= hold && now_ms.saturating_sub(p.last_input_ms) >= hold {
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
        // `fg` too: an OSC that comes later anchors to the program in front (ssh, a tmux client)
        self.panes.retain(|_, p| p.agent.is_some() || p.cand.is_some() || p.emitted.is_some() || p.fg.is_some());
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
            p.anchor = p.fg;
        }
    }
}

/// Quiet ≥ `quiet_ms` since the last output: read the screen tail.
/// Blocked from the screen: `detail` = what it asks when a key answers it ([`fingerprint::asks`]).
fn asks(p: &mut Pane) {
    let tail = p.tail.clone();
    if let Some(a) = p.agent.as_mut() {
        if let Some(q) = fingerprint::asks(&a.app, &tail) {
            a.detail = Some(q.to_owned());
        }
    }
}

fn quiet(p: &mut Pane, rule: std::borrow::Cow<'_, ProgramRule>, quiet_ms: u64, min_work_ms: u64, now_ms: u64) {
    let Some(last) = p.last_output_ms else { return };
    if now_ms.saturating_sub(last) < quiet_ms {
        return;
    }
    let Some((state, app)) = p.agent.as_ref().map(|a| (a.state, a.app.clone())) else { return };
    let sampled = p.tail_quiet == Some(last);
    let fp_ready = fingerprint::on(&app, &rule) && fingerprint::ready(&app, &p.tail);
    match screen_match(&rule, &p.tail) {
        Some(AgentState::Blocked) if p.speak(AgentState::Blocked, AgentSource::Screen, now_ms) => asks(p),
        Some(AgentState::Blocked) => {}
        Some(AgentState::Idle) if state == AgentState::Working => {
            let worked = p.work_start.map_or(0, |s| last.saturating_sub(s));
            let to = if worked >= min_work_ms { AgentState::Done } else { AgentState::Idle };
            if p.speak(to, AgentSource::Screen, now_ms) {
                p.work_start = None;
            }
        }
        // a known UI with its prompt box back and no working indicator after real work: the
        // turn is over (done; idle after a short draw or an Esc / Ctrl-C)
        None if state == AgentState::Working && sampled && fp_ready => {
            let worked = p.work_start.map_or(0, |s| last.saturating_sub(s));
            let to = if worked >= min_work_ms && p.interrupted.is_none() { AgentState::Done } else { AgentState::Idle };
            if p.speak(to, AgentSource::Screen, now_ms) {
                p.work_start = None;
                p.interrupted = None;
            }
        }
        // the prompt that made it blocked is gone (answered, cancelled) and nothing else shows
        None | Some(AgentState::Idle) if state == AgentState::Blocked && sampled && now_ms.saturating_sub(p.last_input_ms) >= quiet_ms => {
            // no fall-through when it does not speak: the arm is chosen by the screen alone
            let spoke = p.speak(AgentState::Idle, AgentSource::Screen, now_ms);
            if spoke {
                p.interrupted = None;
            }
        }
        // quiet with nothing recognisable on screen: not working (a setup screen, a prompt
        // that isn't in the patterns, a launch's first draw); never `done`, nothing says it
        // finished. A short burst (< min_work_ms: a draw) at once, real work after QUIET_IDLE.
        None if state == AgentState::Working && sampled => {
            let worked = p.work_start.map_or(0, |s| last.saturating_sub(s));
            let hold = if worked < min_work_ms { quiet_ms } else { quiet_ms.saturating_mul(QUIET_IDLE) };
            if now_ms.saturating_sub(last) >= hold && p.speak(AgentState::Idle, AgentSource::Screen, now_ms) {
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
        *p = Pane { last_emit: Some(now_ms), fg: p.fg, ..Pane::default() };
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
