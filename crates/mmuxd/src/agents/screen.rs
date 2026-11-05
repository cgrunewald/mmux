//! Per-pane output activity and screen-tail features for the heuristic
//! source (CONTRACTS §4, a06). The pane actor keeps one [`Activity`] and sends
//! `PaneNote::AgentScreen` when it changes.

/// Output/input activity of one pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// Daemon epoch ms of the last output byte.
    pub last_output_ms: u64,
    /// Daemon epoch ms of the last input byte (the user typed).
    pub last_input_ms: u64,
}

impl Activity {
    /// `n` bytes of output at `now`.
    pub fn on_output(&mut self, n: usize, now: u64) {
        // stub: a06
        let _ = (n, now);
    }

    /// Input written to the pane at `now`.
    pub fn on_input(&mut self, now: u64) {
        // stub: a06
        let _ = now;
    }

    /// ≥ 16 output bytes within `window_ms` before `now` (echo after input excluded).
    pub fn active(&self, now: u64, window_ms: u64) -> bool {
        // stub: a06
        let _ = (now, window_ms);
        false
    }
}
