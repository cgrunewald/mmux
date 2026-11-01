//! R-AUTOCONNECT: slow automatic retries for hosts that gave up (§7).
//!
//! [`super::HostConn`] already retries a dropped stream forever (Retry class,
//! 0.25 s → 10 s). This covers what it gives up on: a first connect that
//! failed, or a Fatal / exhausted-Reauth host (agent locked at launch, VPN not
//! up yet, host key fixed later). Those retry on a slow schedule, plus right
//! away on system wake or a network change, and never hammer:
//!
//! ```text
//! failed(h)        first: due = now + base        (1 min)
//! attempt fails    delay = min(2·delay, cap)      (2, 4, 8, 15, 15 … min)
//! nudge (wake/net) due = now, unless h was tried < min_gap ago
//! connected(h)     forget h (the next failure starts at base again)
//! ```
//!
//! Pure: every call takes `now`, so tests drive it with a fake clock. The app
//! decides which hosts qualify (auto_connect, no interactive steps) and skips
//! hosts whose connect sheet waits for the user ([`AutoRetry::take_due`]).

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Default first delay and cap.
pub const BASE: Duration = Duration::from_secs(60);
pub const CAP: Duration = Duration::from_secs(15 * 60);
/// A nudge never retries a host tried less than this long ago.
pub const MIN_GAP: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// Next scheduled attempt (None = an attempt is in flight).
    due: Option<Instant>,
    /// Delay used for the next schedule after a failed attempt.
    delay: Duration,
    last_try: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct AutoRetry {
    pub base: Duration,
    pub cap: Duration,
    pub min_gap: Duration,
    hosts: BTreeMap<String, Entry>,
    /// Attempts started per host (tests, `state`).
    pub attempts: BTreeMap<String, u32>,
}

impl Default for AutoRetry {
    fn default() -> Self { Self::new(BASE, CAP) }
}

impl AutoRetry {
    pub fn new(base: Duration, cap: Duration) -> Self {
        let base = base.max(Duration::from_millis(100));
        Self { base, cap: cap.max(base), min_gap: MIN_GAP.min(base), hosts: BTreeMap::new(), attempts: BTreeMap::new() }
    }

    /// New first delay / cap (config reload); scheduled attempts keep their time.
    pub fn set_cadence(&mut self, base: Duration, cap: Duration) {
        let n = Self::new(base, cap);
        (self.base, self.cap, self.min_gap) = (n.base, n.cap, n.min_gap);
        for e in self.hosts.values_mut() {
            e.delay = e.delay.clamp(self.base, self.cap);
        }
    }

    /// `host` is Failed / Disconnected (a connect, or one of our attempts, failed).
    /// Schedules the next attempt; repeated reports while already scheduled are
    /// ignored (a host does not move closer by failing again).
    pub fn failed(&mut self, host: &str, now: Instant) {
        match self.hosts.get_mut(host) {
            None => {
                self.hosts.insert(host.into(), Entry { due: Some(now + self.base), delay: self.base, last_try: None });
            }
            Some(e) if e.due.is_none() => {
                // our attempt failed: back off
                e.delay = (e.delay * 2).min(self.cap);
                e.due = Some(now + e.delay);
            }
            Some(_) => {}
        }
    }

    /// Connected (or the user connected it): forget the host; backoff resets.
    pub fn connected(&mut self, host: &str) { self.hosts.remove(host); }

    /// No longer eligible (auto_connect off, needs input, removed).
    pub fn forget(&mut self, host: &str) { self.hosts.remove(host); }

    /// System wake / network change: everything scheduled is due now, except
    /// hosts tried within `min_gap` (no storms from flapping networks).
    /// Returns how many hosts became due.
    pub fn nudge(&mut self, now: Instant) -> usize {
        let mut n = 0;
        for e in self.hosts.values_mut() {
            let Some(due) = e.due else { continue };
            if e.last_try.is_some_and(|t| now.saturating_duration_since(t) < self.min_gap) {
                continue;
            }
            if due > now {
                e.due = Some(now);
            }
            n += 1;
        }
        n
    }

    /// Hosts whose attempt is due. Each is marked in flight (the caller reports
    /// the outcome with [`Self::failed`] / [`Self::connected`]). `skip(host)`
    /// = true (connect sheet waiting for the user): postponed by its delay,
    /// without counting as an attempt.
    pub fn take_due(&mut self, now: Instant, mut skip: impl FnMut(&str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        for (h, e) in self.hosts.iter_mut() {
            if e.due.is_none_or(|d| d > now) {
                continue;
            }
            if skip(h) {
                e.due = Some(now + e.delay);
                continue;
            }
            e.due = None;
            e.last_try = Some(now);
            *self.attempts.entry(h.clone()).or_default() += 1;
            out.push(h.clone());
        }
        out
    }

    /// Earliest scheduled attempt.
    pub fn next_due(&self) -> Option<Instant> { self.hosts.values().filter_map(|e| e.due).min() }

    /// Time until `host`'s next attempt (None: not scheduled / in flight).
    pub fn retry_in(&self, host: &str, now: Instant) -> Option<Duration> {
        self.hosts.get(host)?.due.map(|d| d.saturating_duration_since(now))
    }

    pub fn tracked(&self, host: &str) -> bool { self.hosts.contains_key(host) }

    pub fn hosts(&self) -> impl Iterator<Item = &str> { self.hosts.keys().map(String::as_str) }
}

/// Sidebar label for a scheduled retry: `retrying in 4m`, `retrying in 30s`,
/// `retrying…` (due / in flight). Coarse on purpose: minutes above one minute
/// (rounded up), 10 s steps below, so the row changes rarely.
pub fn retry_label(left: Option<Duration>) -> String {
    let Some(d) = left.filter(|d| !d.is_zero()) else { return "retrying…".into() };
    let secs = d.as_secs_f64().ceil() as u64;
    match secs {
        60.. => format!("retrying in {}m", secs.div_ceil(60)),
        10.. => format!("retrying in {}s", secs.div_ceil(10) * 10),
        _ => format!("retrying in {secs}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Duration = Duration::from_secs(60);

    /// Failed → first retry after 1 min, then 2, 4, 8, 15, 15 min; reset on success.
    #[test]
    fn slow_cadence_doubles_to_cap_and_resets() {
        let t0 = Instant::now();
        let mut r = AutoRetry::default();
        r.failed("atlas", t0);
        assert_eq!(r.retry_in("atlas", t0), Some(M));
        assert!(r.take_due(t0 + M - Duration::from_secs(1), |_| false).is_empty(), "not before 1 min");
        let mut now = t0 + M;
        let mut gaps = Vec::new();
        let mut last = t0;
        for _ in 0..7 {
            // advance to the due time on the fake clock
            now = r.next_due().unwrap();
            assert_eq!(r.take_due(now, |_| false), vec!["atlas".to_string()]);
            gaps.push((now - last).as_secs() / 60);
            last = now;
            assert_eq!(r.next_due(), None, "in flight: nothing scheduled");
            r.failed("atlas", now);
        }
        assert_eq!(gaps, [1, 2, 4, 8, 15, 15, 15]);
        assert_eq!(r.attempts["atlas"], 7);
        r.connected("atlas");
        assert!(!r.tracked("atlas"));
        r.failed("atlas", now);
        assert_eq!(r.retry_in("atlas", now), Some(M), "backoff reset after success");
    }

    /// Repeated Failed reports while scheduled don't pull the attempt closer.
    #[test]
    fn duplicate_failed_is_ignored() {
        let t0 = Instant::now();
        let mut r = AutoRetry::default();
        r.failed("a", t0);
        r.failed("a", t0 + Duration::from_secs(30));
        assert_eq!(r.next_due(), Some(t0 + M));
    }

    /// Wake / network change: retry immediately, but never twice within min_gap.
    #[test]
    fn wake_and_network_retry_immediately_without_hammering() {
        let t0 = Instant::now();
        let mut r = AutoRetry::default();
        r.failed("atlas", t0);
        r.failed("forge", t0);
        let w = t0 + Duration::from_secs(3);
        assert_eq!(r.nudge(w), 2);
        assert_eq!(r.take_due(w, |_| false), vec!["atlas".to_string(), "forge".to_string()]);
        r.failed("atlas", w + Duration::from_secs(1));
        r.failed("forge", w + Duration::from_secs(1));
        // a flapping network right after: within min_gap → no new attempt
        let n = w + Duration::from_secs(2);
        assert_eq!(r.nudge(n), 0);
        assert!(r.take_due(n, |_| false).is_empty());
        // later network change: due again
        let n2 = w + MIN_GAP + Duration::from_secs(1);
        assert_eq!(r.nudge(n2), 2);
        assert_eq!(r.take_due(n2, |_| false).len(), 2);
        // a nudge doesn't reset the backoff
        r.failed("atlas", n2);
        assert_eq!(r.retry_in("atlas", n2), Some(4 * M));
    }

    /// A host whose connect sheet waits for the user is skipped (postponed, not attempted).
    #[test]
    fn interactive_sheet_is_skipped() {
        let t0 = Instant::now();
        let mut r = AutoRetry::default();
        r.failed("prod-box", t0);
        r.failed("atlas", t0);
        let due = r.take_due(t0 + M, |h| h == "prod-box");
        assert_eq!(due, vec!["atlas".to_string()]);
        assert_eq!(r.attempts.get("prod-box"), None);
        assert_eq!(r.retry_in("prod-box", t0 + M), Some(M));
        r.nudge(t0 + M + Duration::from_secs(10));
        assert!(r.take_due(t0 + M + Duration::from_secs(10), |h| h == "prod-box").is_empty());
    }

    #[test]
    fn labels_are_coarse() {
        assert_eq!(retry_label(Some(Duration::from_secs(4 * 60))), "retrying in 4m");
        assert_eq!(retry_label(Some(Duration::from_secs(3 * 60 + 1))), "retrying in 4m");
        assert_eq!(retry_label(Some(Duration::from_secs(60))), "retrying in 1m");
        assert_eq!(retry_label(Some(Duration::from_secs(41))), "retrying in 50s");
        assert_eq!(retry_label(Some(Duration::from_millis(4500))), "retrying in 5s");
        assert_eq!(retry_label(Some(Duration::from_millis(59_990))), "retrying in 1m");
        assert_eq!(retry_label(Some(Duration::ZERO)), "retrying…");
        assert_eq!(retry_label(None), "retrying…");
    }

    #[test]
    fn short_test_cadence() {
        let t0 = Instant::now();
        let mut r = AutoRetry::new(Duration::from_secs(2), Duration::from_secs(8));
        assert_eq!(r.min_gap, Duration::from_secs(2));
        r.failed("a", t0);
        let mut now = t0;
        let mut gaps = Vec::new();
        for _ in 0..4 {
            let d = r.next_due().unwrap();
            gaps.push((d - now).as_secs());
            now = d;
            r.take_due(now, |_| false);
            r.failed("a", now);
        }
        assert_eq!(gaps, [2, 4, 8, 8]);
    }
}
