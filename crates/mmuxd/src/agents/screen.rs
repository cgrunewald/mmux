//! Per-pane output activity and screen-tail features for the heuristic
//! source (CONTRACTS §4, a06). The pane actor keeps one [`Watcher`] for each
//! pane the registry marks as an agent (`PaneHandle::agent_watch`) and sends
//! `PaneNote::AgentScreen` from its tick; unwatched panes have no watcher, so
//! they pay nothing (no text extraction, no notes).
//!
//! ```text
//! output n bytes ─▶ Activity::on_output (echo ≤ 300 ms after input ignored)
//! PaneCmd::Input ─▶ Activity::on_input
//! actor tick ─▶ Watcher::poll(now, sample)
//!   not quiet: active (≥ 16 B in active_window_ms) and ≥ active_window_ms
//!              since the last activity note ─▶ note{active, tail} (the engine
//!              checks it for a prompt: a blinking glyph isn't work, a redraw
//!              under a prompt isn't an answer)
//!   quiet ≥ quiet_ms: first time ─▶ sample last SCREEN_LINES non-blank lines
//!              ─▶ note{!active, tail}; then at most every 2 s, only after new
//!              input, and only if the tail or input time changed
//! ```
//!
//! Screen text is never logged (CONTRACTS §1 rule 8).

use std::collections::VecDeque;

use mmux_proto::agents::{AgentTiming, SCREEN_LINES};

/// Output within this long after input is echo and is ignored.
pub const ECHO_MS: u64 = 300;
/// Output within this long after a resize is the program redrawing for the
/// new size (SIGWINCH; TUIs may debounce it), not work, and is ignored.
pub const RESIZE_MS: u64 = 1000;
/// Bytes within the active window that make a pane active.
pub const ACTIVE_BYTES: u64 = 16;
/// Output slower than this (bytes per second) is a trickle, not work. At a
/// permission prompt the real CLIs write ≤ 110 B/s (Claude Code 2.1 blinks the
/// waiting tool's `●`: 23–84 B/s, once ~110; Codex 0.174: 52 B/s; Gemini CLI
/// 0.72: 0); working, ≥ 199 B/s (Claude Code's spinner 199–209 B/s in a 100×30
/// pane, 400–900 elsewhere; Codex 1091–2199; Gemini 9588–11186). Measured in 1 s
/// windows by scripts/agents-real/rates.py; between the two, with room both ways.
pub const LOW_RATE_BPS: u64 = 160;
/// While quiet, the screen is re-sampled at most this often.
pub const QUIET_RESAMPLE_MS: u64 = 2000;
/// Output is counted in buckets of this many ms (bounds memory).
const BUCKET_MS: u64 = 100;
/// Buckets older than this are dropped whatever the window.
const KEEP_MS: u64 = 60_000;

/// Output/input activity of one pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// Daemon epoch ms of the last (non-echo) output byte; 0 = none seen.
    pub last_output_ms: u64,
    /// Daemon epoch ms of the last input byte (the user typed); 0 = none seen.
    pub last_input_ms: u64,
    /// (bucket start ms, bytes) of recent non-echo output, oldest first.
    window: VecDeque<(u64, u64)>,
    /// Daemon epoch ms of the last resize; 0 = none.
    last_resize_ms: u64,
}

impl Activity {
    /// `n` bytes of output at `now`.
    pub fn on_output(&mut self, n: usize, now: u64) {
        if n == 0
            || (self.last_input_ms != 0 && now.saturating_sub(self.last_input_ms) < ECHO_MS)
            || (self.last_resize_ms != 0 && now.saturating_sub(self.last_resize_ms) < RESIZE_MS)
        {
            return;
        }
        self.last_output_ms = now;
        let b = now - now % BUCKET_MS;
        match self.window.back_mut() {
            Some((t, c)) if *t == b => *c += n as u64,
            _ => self.window.push_back((b, n as u64)),
        }
        while self.window.front().is_some_and(|(t, _)| t + KEEP_MS < now) {
            self.window.pop_front();
        }
    }

    /// Input written to the pane at `now`.
    pub fn on_input(&mut self, now: u64) { self.last_input_ms = now; }

    /// The pane was resized at `now`: the redraw that follows is not activity.
    pub fn on_resize(&mut self, now: u64) { self.last_resize_ms = now; }

    /// Non-echo output bytes within `window_ms` before `now` (bucket granularity).
    pub fn bytes_in(&self, now: u64, window_ms: u64) -> u64 {
        let from = now.saturating_sub(window_ms);
        self.window.iter().rev().take_while(|(t, _)| t + BUCKET_MS > from).map(|(_, c)| c).sum()
    }

    /// ≥ 16 output bytes within `window_ms` before `now` (echo after input excluded).
    pub fn active(&self, now: u64, window_ms: u64) -> bool { self.bytes_in(now, window_ms) >= ACTIVE_BYTES }
}

/// What the registry asks of a watched pane (from [`AgentTiming`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watch {
    /// At most one activity note per this window; also the "active" window.
    pub active_window_ms: u64,
    /// Output silence after which the screen tail is sampled.
    pub quiet_ms: u64,
}

impl From<&AgentTiming> for Watch {
    fn from(t: &AgentTiming) -> Self { Self { active_window_ms: t.active_window_ms.max(1), quiet_ms: t.quiet_ms } }
}

impl Default for Watch {
    fn default() -> Self { Self::from(&AgentTiming::default()) }
}

/// One `PaneNote::AgentScreen` worth of data (the actor adds the pane id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenNote {
    pub active: bool,
    /// Non-echo output bytes in the last `active_window_ms` (engine `Obs::Screen.output_bytes`).
    pub output_bytes: u64,
    pub last_output_ms: u64,
    pub last_input_ms: u64,
    /// Last [`SCREEN_LINES`] non-blank screen lines, oldest first; empty on activity notes.
    pub tail: Vec<String>,
}

#[derive(Debug, Clone)]
struct Quiet {
    sampled_at: u64,
    input_ms: u64,
    tail: Vec<String>,
}

/// Activity + rate limiting for one watched pane.
#[derive(Debug, Clone)]
pub struct Watcher {
    pub watch: Watch,
    pub activity: Activity,
    /// Quiet is measured from max(last output, watch start).
    since: u64,
    last_active_note: Option<u64>,
    quiet: Option<Quiet>,
}

impl Watcher {
    /// Start watching at `now`; `last_output_ms`/`last_input_ms` seed the activity (0 = unknown).
    pub fn new(watch: Watch, now: u64, last_output_ms: u64, last_input_ms: u64) -> Self {
        let activity = Activity { last_output_ms, last_input_ms, ..Default::default() };
        Self { watch, activity, since: now, last_active_note: None, quiet: None }
    }

    /// Called on the actor tick. `sample` reads the visible screen text; it
    /// runs only when a screen note may be due.
    pub fn poll(&mut self, now: u64, sample: impl FnOnce() -> String) -> Option<ScreenNote> {
        let a = &self.activity;
        let quiet_from = a.last_output_ms.max(self.since);
        if now.saturating_sub(quiet_from) < self.watch.quiet_ms {
            self.quiet = None;
            let w = self.watch.active_window_ms;
            if a.active(now, w) && self.last_active_note.is_none_or(|t| now.saturating_sub(t) >= w) {
                self.last_active_note = Some(now);
                return Some(self.note(true, tail_lines(&sample(), SCREEN_LINES), now));
            }
            return None;
        }
        if let Some(q) = &self.quiet {
            if q.input_ms == a.last_input_ms || now.saturating_sub(q.sampled_at) < QUIET_RESAMPLE_MS {
                return None;
            }
        }
        let tail = tail_lines(&sample(), SCREEN_LINES);
        let input_ms = a.last_input_ms;
        let changed = self.quiet.as_ref().is_none_or(|q| q.tail != tail || q.input_ms != input_ms);
        self.quiet = Some(Quiet { sampled_at: now, input_ms, tail: tail.clone() });
        changed.then(|| self.note(false, tail, now))
    }

    /// Epoch ms of the next time [`Watcher::poll`] may send something that
    /// does not depend on new output (the actor ticks anyway while output flows).
    pub fn next_due(&self) -> Option<u64> {
        match &self.quiet {
            None => Some(self.activity.last_output_ms.max(self.since) + self.watch.quiet_ms),
            Some(q) if q.input_ms != self.activity.last_input_ms => Some(q.sampled_at + QUIET_RESAMPLE_MS),
            Some(_) => None,
        }
    }

    fn note(&self, active: bool, tail: Vec<String>, now: u64) -> ScreenNote {
        let output_bytes = self.activity.bytes_in(now, self.watch.active_window_ms);
        ScreenNote { active, output_bytes, last_output_ms: self.activity.last_output_ms, last_input_ms: self.activity.last_input_ms, tail }
    }
}

/// `bytes` written in `window_ms` are a trickle (below [`LOW_RATE_BPS`]).
pub fn trickle(bytes: u64, window_ms: u64) -> bool { bytes.saturating_mul(1000) < LOW_RATE_BPS.saturating_mul(window_ms) }

/// The last `n` non-blank lines of `text` (trailing whitespace trimmed), oldest first.
pub fn tail_lines(text: &str, n: usize) -> Vec<String> {
    let mut v: Vec<String> =
        text.lines().rev().map(str::trim_end).filter(|l| !l.trim().is_empty()).take(n).map(str::to_owned).collect();
    v.reverse();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Watch = Watch { active_window_ms: 1000, quiet_ms: 1500 };

    #[test]
    fn echo_after_input_is_ignored() {
        let mut a = Activity::default();
        a.on_input(10_000);
        a.on_output(100, 10_100);
        assert!(!a.active(10_100, 1000));
        assert_eq!(a.last_output_ms, 0);
        a.on_output(100, 10_400);
        assert!(a.active(10_400, 1000));
        assert_eq!(a.last_output_ms, 10_400);
    }

    #[test]
    fn redraw_after_resize_is_ignored() {
        let mut a = Activity::default();
        a.on_resize(20_000);
        a.on_output(4000, 20_050);
        a.on_output(4000, 20_999);
        assert!(!a.active(20_999, 1000));
        assert_eq!(a.last_output_ms, 0);
        a.on_output(100, 21_000);
        assert!(a.active(21_000, 1000), "output after the redraw window counts");
    }

    #[test]
    fn active_needs_16_bytes_in_window() {
        let mut a = Activity::default();
        a.on_output(15, 5_000);
        assert!(!a.active(5_000, 1000));
        a.on_output(1, 5_050);
        assert!(a.active(5_050, 1000));
        assert!(!a.active(6_200, 1000), "old bytes leave the window");
    }

    #[test]
    fn activity_notes_limited_per_window_and_quiet_samples_once() {
        let mut w = Watcher::new(W, 1_000, 0, 0);
        let mut active = 0;
        let mut samples = 0;
        for t in (1_000..4_000).step_by(100) {
            w.activity.on_output(40, t);
            // one sample per activity note (≤ 1 per window), not per poll
            if let Some(n) = w.poll(t, || "⠋ Thinking".into()) {
                assert!(n.active && n.tail == ["⠋ Thinking"] && n.output_bytes >= ACTIVE_BYTES);
                active += 1;
            }
        }
        assert_eq!(active, 3);
        let mut screen = Vec::new();
        for t in (4_000..12_000).step_by(100) {
            if let Some(n) = w.poll(t, || {
                samples += 1;
                "x\n\n  \nDo you want to proceed? (y/n)\n".into()
            }) {
                if n.active {
                    active += 1; // the 3.9 s output is still inside the 4.0 s window
                } else {
                    screen.push((t, n));
                }
            }
        }
        assert_eq!(active, 4);
        assert_eq!(samples, 2, "one for the last activity note, one in the quiet: no resampling while quiet and no input");
        assert_eq!(screen.len(), 1);
        assert_eq!(screen[0].0, 3_900 + 1_500);
        assert_eq!(screen[0].1.tail, vec!["x".to_string(), "Do you want to proceed? (y/n)".into()]);
        assert_eq!(w.next_due(), None, "an idle watched pane needs no wakeups");
        // input while quiet: resample after ≤ 2 s, note only because input changed
        w.activity.on_input(12_000);
        assert_eq!(w.next_due(), Some(5_400 + QUIET_RESAMPLE_MS));
        let n = w.poll(12_000, || "x\nDo you want to proceed? (y/n) y".into()).unwrap();
        assert_eq!(n.last_input_ms, 12_000);
        assert_eq!(n.tail.last().unwrap(), "Do you want to proceed? (y/n) y");
    }

    /// Activity notes carry the screen tail (Claude Code blinks the `●` of a tool waiting for
    /// permission: the engine needs to see the prompt under it).
    #[test]
    fn activity_notes_carry_the_tail() {
        let mut w = Watcher::new(W, 1_000, 0, 0);
        let mut notes = Vec::new();
        for t in (1_000..5_000).step_by(600) {
            w.activity.on_output(64, t);
            notes.extend(w.poll(t, || "Do you want to proceed?\n ❯ 1. Yes".into()));
        }
        assert!(notes.len() >= 2 && notes.iter().all(|n| n.active && n.tail.last().is_some_and(|l| l == " ❯ 1. Yes")), "{notes:?}");
    }

    #[test]
    fn tail_keeps_last_non_blank_lines() {
        let t: String = (0..20).map(|i| format!("line {i}\n\n")).collect();
        let v = tail_lines(&t, SCREEN_LINES);
        assert_eq!(v.len(), SCREEN_LINES);
        assert_eq!(v.first().unwrap(), "line 12");
        assert_eq!(v.last().unwrap(), "line 19");
    }
}
