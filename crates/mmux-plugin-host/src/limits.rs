//! Plugin → host request limits (docs/fuzzing.md F12): per running plugin, an in-flight cap and a token
//! bucket. Every JSON-RPC request or notification a plugin sends (`bus.publish`, `notify`, `pane.write`, …)
//! takes one token and one in-flight slot until the host has answered it.
//!
//! ```text
//!  plugin frame ─► admit ─ ok ─► spawn plugin_call (slot held by the guard until it answers)
//!                     └─ over ─► `Busy` to the plugin (a notification is dropped); one warn per window;
//!                                over the limit for `abuse_after` without a 1 s break ─► Abusive: the host
//!                                stops and disables the plugin ("plugin X stopped: too many requests")
//! ```
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Effective limits of one plugin (host defaults, `[limits]` in plugin.toml within the host's ceilings).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestLimits {
    /// Tokens per second.
    pub rate: f64,
    /// Bucket size (a burst after a quiet period).
    pub burst: f64,
    /// Requests the host may be working on for this plugin at once.
    pub max_in_flight: usize,
    /// Over the limit this long (no break of [`CALM`] or more) → the plugin is stopped.
    pub abuse_after: Duration,
}

/// A gap without rejections this long ends an over-limit episode.
pub const CALM: Duration = Duration::from_secs(1);

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    Rate,
    InFlight,
}

/// What [`Limiter::admit`] decided.
pub enum Admit {
    /// Go ahead; drop the guard when the request is answered.
    Ok(InFlight),
    Busy {
        over: Over,
        /// Log a warning now (the first rejection of a window).
        warn: Option<Warn>,
        /// Over the limit for `abuse_after`: stop the plugin.
        abusive: bool,
    },
}

/// Counts for the warning: rejections since the last warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Warn {
    pub rejected: u64,
}

/// Request counters of a running plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestStats {
    pub accepted: u64,
    pub rejected_rate: u64,
    pub rejected_in_flight: u64,
    pub in_flight: usize,
}

pub struct Limiter {
    limits: RequestLimits,
    in_flight: Arc<AtomicUsize>,
    st: Mutex<State>,
}

struct State {
    tokens: f64,
    last: Instant,
    /// Start of the current over-limit episode.
    over_since: Option<Instant>,
    last_reject: Option<Instant>,
    warned_at: Option<Instant>,
    since_warn: u64,
    stats: RequestStats,
}

/// Holds one in-flight slot.
pub struct InFlight(Arc<AtomicUsize>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Limiter {
    pub fn new(limits: RequestLimits, now: Instant) -> Limiter {
        Limiter {
            limits,
            in_flight: Arc::new(AtomicUsize::new(0)),
            st: Mutex::new(State {
                tokens: limits.burst,
                last: now,
                over_since: None,
                last_reject: None,
                warned_at: None,
                since_warn: 0,
                stats: RequestStats::default(),
            }),
        }
    }

    pub fn limits(&self) -> RequestLimits {
        self.limits
    }

    /// One request arriving at `now`.
    pub fn admit(&self, now: Instant) -> Admit {
        let l = self.limits;
        let mut st = self.st.lock().unwrap();
        let dt = now.saturating_duration_since(st.last).as_secs_f64();
        st.last = st.last.max(now);
        st.tokens = (st.tokens + dt * l.rate).min(l.burst);
        let calm = |st: &State| st.last_reject.is_none_or(|t| now.saturating_duration_since(t) >= CALM);
        let over = if self.in_flight.load(Ordering::SeqCst) >= l.max_in_flight {
            Some(Over::InFlight)
        } else if st.tokens < 1.0 {
            Some(Over::Rate)
        } else {
            None
        };
        let Some(over) = over else {
            st.tokens -= 1.0;
            if calm(&st) {
                st.over_since = None;
            }
            st.stats.accepted += 1;
            self.in_flight.fetch_add(1, Ordering::SeqCst);
            return Admit::Ok(InFlight(self.in_flight.clone()));
        };
        match over {
            Over::Rate => st.stats.rejected_rate += 1,
            Over::InFlight => st.stats.rejected_in_flight += 1,
        }
        if calm(&st) {
            st.over_since = Some(now);
        }
        st.last_reject = Some(now);
        st.since_warn += 1;
        // one warning per `abuse_after` window (the first rejection of an episode warns at once)
        let warn = match st.warned_at {
            Some(t) if now.saturating_duration_since(t) < l.abuse_after => None,
            _ => {
                st.warned_at = Some(now);
                let w = Warn { rejected: st.since_warn };
                st.since_warn = 0;
                Some(w)
            }
        };
        let abusive = st.over_since.is_some_and(|t| now.saturating_duration_since(t) >= l.abuse_after);
        Admit::Busy { over, warn, abusive }
    }

    pub fn stats(&self) -> RequestStats {
        let mut s = self.st.lock().unwrap().stats;
        s.in_flight = self.in_flight.load(Ordering::SeqCst);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: RequestLimits = RequestLimits { rate: 10.0, burst: 20.0, max_in_flight: 4, abuse_after: Duration::from_secs(10) };

    fn ok(a: Admit) -> InFlight {
        match a {
            Admit::Ok(g) => g,
            Admit::Busy { over, .. } => panic!("refused: {over:?}"),
        }
    }

    #[test]
    fn burst_then_rate() {
        let t0 = Instant::now();
        let l = Limiter::new(RequestLimits { max_in_flight: 1000, ..L }, t0);
        let mut held = Vec::new();
        for _ in 0..20 {
            held.push(ok(l.admit(t0)));
        }
        assert!(matches!(l.admit(t0), Admit::Busy { over: Over::Rate, .. }));
        // 10/s: after 0.5 s, 5 more
        let t = t0 + Duration::from_millis(500);
        for _ in 0..5 {
            held.push(ok(l.admit(t)));
        }
        assert!(matches!(l.admit(t), Admit::Busy { over: Over::Rate, .. }));
        let s = l.stats();
        assert_eq!((s.accepted, s.rejected_rate, s.in_flight), (25, 2, 25));
    }

    #[test]
    fn in_flight_cap_frees_on_drop() {
        let t0 = Instant::now();
        let l = Limiter::new(L, t0);
        let g: Vec<_> = (0..4).map(|_| ok(l.admit(t0))).collect();
        assert!(matches!(l.admit(t0), Admit::Busy { over: Over::InFlight, .. }));
        drop(g);
        let _g = ok(l.admit(t0));
        assert_eq!(l.stats().rejected_in_flight, 1);
    }

    #[test]
    fn one_warning_per_window_and_abuse_after_a_sustained_episode() {
        let t0 = Instant::now();
        let l = Limiter::new(RequestLimits { rate: 1.0, burst: 1.0, max_in_flight: 1000, abuse_after: Duration::from_secs(10) }, t0);
        let _g = ok(l.admit(t0));
        let mut warns = 0;
        let mut abusive_at = None;
        // 100 requests per second for 12 s: one gets through per second, the rest are refused
        for ms in (0..12_000).step_by(10) {
            let now = t0 + Duration::from_millis(ms);
            if let Admit::Busy { warn, abusive, .. } = l.admit(now) {
                warns += usize::from(warn.is_some());
                if abusive && abusive_at.is_none() {
                    abusive_at = Some(ms);
                }
            }
        }
        assert_eq!(warns, 2, "t=0 and t=10 s");
        let at = abusive_at.expect("abusive");
        assert!((10_000..10_100).contains(&at), "{at}");
    }

    #[test]
    fn a_calm_second_ends_the_episode() {
        let t0 = Instant::now();
        let l = Limiter::new(RequestLimits { rate: 1.0, burst: 1.0, max_in_flight: 1000, abuse_after: Duration::from_secs(10) }, t0);
        // 6 s over the limit, 2 s quiet, 6 s over again: never 10 s in one episode
        for (from, to) in [(0, 6_000), (8_000, 14_000)] {
            for ms in (from..to).step_by(10) {
                if let Admit::Busy { abusive, .. } = l.admit(t0 + Duration::from_millis(ms)) {
                    assert!(!abusive, "abusive at {ms}");
                }
            }
        }
    }
}
