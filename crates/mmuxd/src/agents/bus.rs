//! `agent.state` on the bus (CONTRACTS §5, a15): every emitted change as a bus
//! signal, dispatched locally (hooks, plugins, `mmux listen`) as conn
//! [`crate::bus::AGENT_CONN`], and toward the Mac when a relay is attached.
//!
//! ```text
//! agents::agent_emit ─▶ publish_state(d, ev) ─▶ Limiter::offer (≤ RATE/s per daemon)
//!                                                 ├─ urgent (blocked/done/gone) ─▶ send now (drops older pending for the pane)
//!                                                 ├─ slot free, nothing queued ──▶ send now
//!                                                 └─ else: pending (latest per pane, FIFO) ─▶ pump task sends at the next slot
//! send(ev) ─▶ BusMsg{topic "agent.state", data = AgentStateEvent JSON}
//!               ├─ Bus::dispatch_local  (always: this node's hooks / plugins / bus.listen)
//!               └─ relay attached ─▶ pump task ─▶ Bus::publish(AGENT_CONN, to "mac", local_done)  (in order)
//!                    local_done: the relay never echoes this copy back to its origin
//!                    the relay delivers only with a rule `* -> mac topic:agent.*` (deny by default)
//! ```
//!
//! The control-protocol `agent.state` event (what the app shows) does not go
//! through here and is never rate limited (CONTRACTS §13.2).
//!
//! Per-daemon state lives in a process-wide table keyed by the daemon's
//! [`Bus`] (weakly held), so tests with several daemons in one process each
//! get their own budget.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use mmux_proto::{
    agents::{AgentState, AgentStateEvent},
    ids::PaneId,
    relay::{BusKind, BusMsg, BusPublishParams},
    value::to_value,
};
use tokio::sync::mpsc;

use crate::{
    bus::{Bus, AGENT_CONN},
    Daemon,
};

/// Bus topic of every agent change.
pub const TOPIC: &str = "agent.state";
/// Node the bus copy is addressed to (the relay resolves it to the Mac's own node).
pub const TO_MAC: &str = "mac";
/// Bus signals per second per daemon (urgent ones are never held back but count).
pub const RATE: u64 = 10;
/// Minimum spacing of non-urgent signals.
pub const GAP_MS: u64 = 1000 / RATE;

/// Transitions into `blocked` / `done` and `gone` are never coalesced or delayed.
pub fn urgent(ev: &AgentStateEvent) -> bool { ev.gone || matches!(ev.agent.state, AgentState::Blocked | AgentState::Done) }

/// The per-daemon budget (pure; time passed in): at most one non-urgent
/// signal per [`GAP_MS`]; the rest wait, latest per pane, oldest pane first.
#[derive(Debug, Default)]
pub struct Limiter {
    /// When the last signal went out.
    last: Option<u64>,
    pending: VecDeque<(PaneId, AgentStateEvent)>,
}

impl Limiter {
    fn free(&self, now: u64) -> bool { self.last.is_none_or(|l| now.saturating_sub(l) >= GAP_MS) }

    /// One emitted change at `now`: `Some` = send it now, `None` = held.
    pub fn offer(&mut self, ev: AgentStateEvent, now: u64) -> Option<AgentStateEvent> {
        let pane = ev.agent.pane;
        if urgent(&ev) {
            // newer than anything held for this pane
            self.pending.retain(|(p, _)| *p != pane);
            self.last = Some(now);
            return Some(ev);
        }
        if self.pending.is_empty() && self.free(now) {
            self.last = Some(now);
            return Some(ev);
        }
        match self.pending.iter_mut().find(|(p, _)| *p == pane) {
            Some(slot) => slot.1 = ev,
            None => self.pending.push_back((pane, ev)),
        }
        None
    }

    /// When the next held change may go (`None`: nothing held).
    pub fn next_due(&self) -> Option<u64> {
        if self.pending.is_empty() {
            None
        } else {
            Some(self.last.map_or(0, |l| l + GAP_MS))
        }
    }

    /// The next held change, if its slot has come.
    pub fn poll(&mut self, now: u64) -> Option<AgentStateEvent> {
        if self.pending.is_empty() || !self.free(now) {
            return None;
        }
        self.last = Some(now);
        self.pending.pop_front().map(|(_, ev)| ev)
    }

    /// Changes waiting for a slot.
    pub fn held(&self) -> usize { self.pending.len() }
}

/// What the pump task does next.
enum Cmd {
    /// Publish this toward the relay (in arrival order).
    Relay(BusPublishParams),
    /// Something was held: recompute the next due time.
    Wake,
}

/// One daemon's bus state.
struct Slot {
    bus: Weak<Bus>,
    lim: Mutex<Limiter>,
    tx: mpsc::UnboundedSender<Cmd>,
}

/// Every daemon in this process (tests run several), keyed by its bus.
static SLOTS: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());

/// `bus`'s slot; the first call starts its pump task on the current runtime.
fn slot(bus: &Arc<Bus>) -> Arc<Slot> {
    let mut all = SLOTS.lock().unwrap();
    all.retain(|s| s.bus.strong_count() > 0);
    let key = Arc::downgrade(bus);
    if let Some(s) = all.iter().find(|s| s.bus.ptr_eq(&key)) {
        return s.clone();
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let s = Arc::new(Slot { bus: key, lim: Mutex::new(Limiter::default()), tx });
    tokio::spawn(pump(Arc::downgrade(&s), rx));
    all.push(s.clone());
    s
}

/// Publish one emitted change (called after the engine lock is released).
/// Outside a tokio runtime there is no bus to deliver to: dropped.
pub fn publish_state(d: &Daemon, ev: &AgentStateEvent) {
    if tokio::runtime::Handle::try_current().is_err() {
        tracing::debug!(pane = %ev.agent.pane, "agent.state: no runtime; bus copy dropped");
        return;
    }
    let s = slot(&d.bus);
    let send = s.lim.lock().unwrap().offer(ev.clone(), crate::now_ms());
    match send {
        Some(ev) => send_now(&d.bus, &s, &ev),
        None => {
            let _ = s.tx.send(Cmd::Wake);
        }
    }
}

/// Local dispatch now; the relay copy through the pump (keeps order).
fn send_now(bus: &Bus, s: &Slot, ev: &AgentStateEvent) {
    let data = match to_value(ev) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(pane = %ev.agent.pane, err = %e, "agent.state: encode failed");
            return;
        }
    };
    let node = bus.node();
    let msg = BusMsg {
        id: ulid::Ulid::new().to_string(),
        topic: TOPIC.into(),
        kind: BusKind::Signal,
        from: node.clone(),
        to: None,
        data: data.clone(),
        sent_ms: crate::now_ms(),
        ..Default::default()
    };
    let handlers = bus.dispatch_local(msg);
    tracing::trace!(pane = %ev.agent.pane, seq = ev.agent.seq, handlers, "agent.state on the bus");
    // `to: "mac"` from the node named `mac` would short-circuit back here.
    if bus.relay_conn().is_some() && !node.is_empty() && node != TO_MAC {
        // `local_done`: dispatched above, so the relay must not echo it back when
        // this node is the Mac's own (named by hostname, resolved from `mac`).
        let p = BusPublishParams { topic: TOPIC.into(), kind: BusKind::Signal, to: Some(TO_MAC.into()), data, local_done: true, ..Default::default() };
        let _ = s.tx.send(Cmd::Relay(p));
    }
}

/// Per-daemon task: relay copies in order, and held changes when their slot comes.
async fn pump(slot: Weak<Slot>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    loop {
        let due = match slot.upgrade() {
            Some(s) => s.lim.lock().unwrap().next_due(),
            None => return,
        };
        let cmd = match due {
            None => rx.recv().await,
            Some(t) => {
                let wait = Duration::from_millis(t.saturating_sub(crate::now_ms()));
                match tokio::time::timeout(wait, rx.recv()).await {
                    Ok(c) => c,
                    Err(_) => {
                        // a slot came: send the oldest held change
                        let Some(s) = slot.upgrade() else { return };
                        let Some(bus) = s.bus.upgrade() else { return };
                        let ev = s.lim.lock().unwrap().poll(crate::now_ms());
                        if let Some(ev) = ev {
                            send_now(&bus, &s, &ev);
                        }
                        continue;
                    }
                }
            }
        };
        match cmd {
            None => return,
            Some(Cmd::Wake) => {}
            Some(Cmd::Relay(p)) => {
                let Some(bus) = slot.upgrade().and_then(|s| s.bus.upgrade()) else { return };
                if let Err(e) = bus.publish(AGENT_CONN, p).await {
                    tracing::debug!(to = TO_MAC, err = %e, "agent.state: publish failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mmux_proto::agents::AgentInfo;

    use super::*;

    fn ev(pane: PaneId, state: AgentState, seq: u64) -> AgentStateEvent {
        AgentStateEvent { agent: AgentInfo { pane, state, seq, ..Default::default() }, prev: None, gone: false }
    }

    /// Drive `evs` (at their times) and every due poll; returns what went out, with times.
    fn run(evs: Vec<(u64, AgentStateEvent)>, until: u64) -> Vec<(u64, AgentStateEvent)> {
        let mut l = Limiter::default();
        let mut out = Vec::new();
        let mut evs = evs.into_iter().peekable();
        for now in 0..=until {
            while let Some(e) = l.next_due().filter(|t| *t <= now).and_then(|_| l.poll(now)) {
                out.push((now, e));
            }
            while let Some((_, e)) = evs.next_if(|(t, _)| *t == now) {
                if let Some(e) = l.offer(e, now) {
                    out.push((now, e));
                }
            }
        }
        out
    }

    #[test]
    fn a_hundred_flips_in_a_second_are_at_most_ten_and_blocked_always_goes() {
        let p = PaneId::new();
        let mut evs: Vec<(u64, AgentStateEvent)> =
            (0..100u64).map(|i| (i * 10, ev(p, if i % 2 == 0 { AgentState::Working } else { AgentState::Idle }, i + 1))).collect();
        evs.push((995, ev(p, AgentState::Blocked, 101)));
        let out = run(evs, 3000);
        let flips: Vec<u64> = out.iter().filter(|(_, e)| !urgent(e)).map(|(t, _)| *t).collect();
        assert!(flips.len() <= RATE as usize, "{} flips went out: {flips:?}", flips.len());
        // never two non-urgent signals closer than GAP_MS
        assert!(flips.windows(2).all(|w| w[1] - w[0] >= GAP_MS), "{flips:?}");
        let last = out.last().unwrap();
        assert_eq!((last.0, last.1.agent.state, last.1.agent.seq), (995, AgentState::Blocked, 101), "blocked goes at once and is the last word");
    }

    #[test]
    fn held_changes_coalesce_per_pane_and_flush_oldest_pane_first() {
        let (p, q) = (PaneId::new(), PaneId::new());
        let evs = vec![
            (0, ev(p, AgentState::Working, 1)),
            (1, ev(q, AgentState::Working, 2)),
            (2, ev(p, AgentState::Idle, 3)),
            (3, ev(q, AgentState::Idle, 4)),
            (4, ev(p, AgentState::Working, 5)),
        ];
        let out: Vec<(u64, u64)> = run(evs, 1000).into_iter().map(|(t, e)| (t, e.agent.seq)).collect();
        // q (held first) then p's latest; seq 3 and 2 were replaced
        assert_eq!(out, vec![(0, 1), (100, 4), (200, 5)]);
    }

    #[test]
    fn urgent_drops_older_held_changes_of_its_pane_only() {
        let (p, q) = (PaneId::new(), PaneId::new());
        let mut gone = ev(q, AgentState::Idle, 4);
        gone.gone = true;
        let evs = vec![
            (0, ev(p, AgentState::Working, 1)),
            (1, ev(p, AgentState::Idle, 2)),
            (2, ev(q, AgentState::Working, 3)),
            (3, gone),
            (4, ev(p, AgentState::Done, 5)),
        ];
        let out: Vec<(u64, u64)> = run(evs, 1000).into_iter().map(|(t, e)| (t, e.agent.seq)).collect();
        assert_eq!(out, vec![(0, 1), (3, 4), (4, 5)], "held p/q changes superseded by their urgent ones");
    }
}
