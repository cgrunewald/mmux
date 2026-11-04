//! Host-clock timers behind `cx.timer.after/every` and `cx.sleep`. The host drives time: `Runtime::tick(now_ms)`
//! fires every timer due at `now_ms` in (due, creation order). JS keeps the callbacks (keyed by timer id); this
//! queue only knows schedules, owners and builds, so no GC object lives here.
//!
//! `every(ms)` is measured from the end of the previous call: after firing, the timer is due at `now + ms`.
//! Intervals are clamped to ≥ 1 ms so a zero interval cannot spin inside one tick.

use std::collections::{BTreeSet, HashMap};

/// A view copy id; `0` = no owner (`opts.owner === null`, module top level).
pub type CopyId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub id: u64,
    pub due_ms: u64,
    pub ms: u64,
    pub repeat: bool,
    /// Owning copy (`0` = outlives every view); closing the copy drops its timers.
    pub owner: CopyId,
    /// Script build that created it; a reload drops every timer of an older build.
    pub build: u64,
    seq: u64,
}

#[derive(Debug, Default)]
pub struct TimerQueue {
    next_id: u64,
    next_seq: u64,
    by_id: HashMap<u64, Timer>,
    order: BTreeSet<(u64, u64, u64)>, // (due, seq, id)
}

impl TimerQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedules a timer due at `now + max(ms, 1)` (repeat) or `now + ms` (one-shot). Returns its id (≥ 1).
    pub fn add(&mut self, now_ms: u64, ms: u64, repeat: bool, owner: CopyId, build: u64) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let ms = if repeat { ms.max(1) } else { ms };
        self.insert(Timer {
            id,
            due_ms: now_ms.saturating_add(ms),
            ms,
            repeat,
            owner,
            build,
            seq: 0,
        });
        id
    }

    fn insert(&mut self, mut t: Timer) {
        self.next_seq += 1;
        t.seq = self.next_seq;
        self.order.insert((t.due_ms, t.seq, t.id));
        self.by_id.insert(t.id, t);
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        match self.by_id.remove(&id) {
            Some(t) => {
                self.order.remove(&(t.due_ms, t.seq, t.id));
                true
            }
            None => false,
        }
    }

    pub fn is_live(&self, id: u64) -> bool {
        self.by_id.contains_key(&id)
    }

    pub fn get(&self, id: u64) -> Option<&Timer> {
        self.by_id.get(&id)
    }

    /// The earliest timer due at or before `now_ms`, removed from the queue. Re-arm repeats with [`Self::rearm`].
    pub fn pop_due(&mut self, now_ms: u64) -> Option<Timer> {
        let &(due, seq, id) = self.order.iter().next()?;
        if due > now_ms {
            return None;
        }
        self.order.remove(&(due, seq, id));
        self.by_id.remove(&id)
    }

    /// Puts a fired repeating timer back, due `ms` after `now_ms` (the end of its call).
    pub fn rearm(&mut self, mut t: Timer, now_ms: u64) {
        t.due_ms = now_ms.saturating_add(t.ms);
        self.insert(t);
    }

    /// Earliest due time of any live timer.
    pub fn next_due(&self) -> Option<u64> {
        self.order.iter().next().map(|&(due, _, _)| due)
    }

    /// Removes every timer matching `pred`; returns their ids.
    pub fn remove_where(&mut self, pred: impl Fn(&Timer) -> bool) -> Vec<u64> {
        let ids: Vec<u64> = self
            .by_id
            .values()
            .filter(|t| pred(t))
            .map(|t| t.id)
            .collect();
        for id in &ids {
            self.cancel(*id);
        }
        ids
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}
