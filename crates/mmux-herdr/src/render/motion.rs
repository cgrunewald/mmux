//! `.loop/.transition/.spring/.frames/.spin` on the host clock (INVENTORY §4.3.6). Render is never called.
//!
//! Decisions (the docs leave these open):
//! - **One clock** for every view: values are functions of the `now_ms` the host passes to a frame. `.loop`,
//!   `.frames` and `.spin` phase from clock 0, so two elements with the same policy move in step.
//! - `.loop` period = one full swing **there and back**: `from` at t=0, `to` at t=period/2, `from` at t=period.
//!   Each half is eased with the policy's easing (CSS cubic-bezier curves).
//! - `.frames(list, ms)`: index = ⌊t/ms⌋ mod len. `.spin(ms)`: one turn per `ms`, clockwise.
//! - `.transition`: the first value an element shows is not animated; a later change of the property's
//!   target animates from the value currently shown (so a retarget mid-flight is smooth).
//! - `.spring`: a damped harmonic oscillator (`response` = undamped period, `damping` = ratio), stepped at
//!   ≤ 4 ms; settles when both distance and speed fall under `epsilon`.
//! - Wake-ups: loops and spins ask for ~30 fps (33 ms); frames ask for their next index change;
//!   transitions/springs in flight ask for 16 ms. Nothing drawn with motion → `None`.

use std::collections::HashMap;

use crate::kit::element::{Motion, MotionProp};
use crate::kit::parse::Easing;

/// Frame interval for loops and spins (~30 fps).
pub const LOOP_FRAME_MS: u64 = 33;
/// Frame interval while a transition or spring is moving.
pub const TWEEN_FRAME_MS: u64 = 16;

/// A CSS cubic-bezier timing curve `(x1, y1, x2, y2)`.
fn bezier(e: Easing) -> Option<(f32, f32, f32, f32)> {
    match e {
        Easing::Linear => None,
        Easing::EaseIn => Some((0.42, 0.0, 1.0, 1.0)),
        Easing::EaseOut => Some((0.0, 0.0, 0.58, 1.0)),
        Easing::EaseInOut => Some((0.42, 0.0, 0.58, 1.0)),
    }
}

/// Eased progress for `t` in 0..=1 (clamped).
pub fn ease(e: Easing, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let Some((x1, y1, x2, y2)) = bezier(e) else {
        return t;
    };
    let curve = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // Solve x(s) = t by bisection (monotone in s for these curves), then return y(s).
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut s = t;
    for _ in 0..40 {
        let x = curve(x1, x2, s);
        if (x - t).abs() < 1e-6 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) / 2.0;
    }
    curve(y1, y2, s)
}

/// `.loop` value at clock time `t_ms`.
pub fn loop_value(from: f32, to: f32, period_ms: f32, easing: Easing, t_ms: f64) -> f32 {
    let period = period_ms.max(1.0) as f64;
    let phase = (t_ms.rem_euclid(period) / period) as f32; // 0..1
    let half = if phase < 0.5 {
        phase * 2.0
    } else {
        2.0 - phase * 2.0
    };
    from + (to - from) * ease(easing, half)
}

/// `.frames` index at clock time `t_ms`.
pub fn frames_index(len: usize, ms: f32, t_ms: f64) -> usize {
    if len == 0 {
        return 0;
    }
    ((t_ms / ms.max(1.0) as f64).floor() as u64 % len as u64) as usize
}

/// `.spin` angle in degrees (0..360) at clock time `t_ms`.
pub fn spin_deg(ms: f32, t_ms: f64) -> f32 {
    let p = ms.max(1.0) as f64;
    (t_ms.rem_euclid(p) / p * 360.0) as f32
}

/// The property a [`Motion`] drives, if any (`frames`/`spin` drive text/rotation).
pub fn motion_prop(m: &Motion) -> Option<MotionProp> {
    match m {
        Motion::Transition { prop, .. }
        | Motion::Spring { prop, .. }
        | Motion::Loop { prop, .. } => Some(*prop),
        Motion::Frames { .. } | Motion::Spin { .. } => None,
    }
}

/// True for props that change geometry (re-run taffy for that node).
pub fn affects_layout(p: MotionProp) -> bool {
    !matches!(p, MotionProp::Opacity)
}

#[derive(Debug, Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start_ms: f64,
    duration_ms: f32,
    delay_ms: f32,
    easing: Easing,
}

impl Tween {
    fn value(&self, now: f64) -> f32 {
        let t = now - self.start_ms - self.delay_ms as f64;
        if t <= 0.0 {
            return self.from;
        }
        if self.duration_ms <= 0.0 || t >= self.duration_ms as f64 {
            return self.to;
        }
        let p = (t / self.duration_ms as f64) as f32;
        self.from + (self.to - self.from) * ease(self.easing, p)
    }
    fn done(&self, now: f64) -> bool {
        now - self.start_ms >= (self.delay_ms + self.duration_ms) as f64
    }
}

#[derive(Debug, Clone, Copy)]
struct Spring {
    x: f32,
    v: f32,
    target: f32,
    last_ms: f64,
    settled: bool,
}

/// Per-scene state of the stateful motions (transitions, springs), keyed by (element key, prop).
#[derive(Debug, Default)]
pub struct MotionState {
    tweens: HashMap<(String, u8), (f32, Option<Tween>)>,
    springs: HashMap<(String, u8), Spring>,
    seen: std::collections::HashSet<(String, u8)>,
}

fn pk(p: MotionProp) -> u8 {
    p as u8
}

impl MotionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a frame: entries not touched by [`Self::transition`]/[`Self::spring`] before [`Self::end_frame`]
    /// are dropped (their element is no longer drawn).
    pub fn begin_frame(&mut self) {
        self.seen.clear();
    }

    pub fn end_frame(&mut self) {
        let seen = &self.seen;
        self.tweens.retain(|k, _| seen.contains(k));
        self.springs.retain(|k, _| seen.contains(k));
    }

    /// Value to show for a `.transition`ed prop whose current target is `target`. Returns (value, moving).
    #[allow(clippy::too_many_arguments)]
    pub fn transition(
        &mut self,
        key: &str,
        prop: MotionProp,
        target: f32,
        duration_ms: f32,
        delay_ms: f32,
        easing: Easing,
        now_ms: f64,
    ) -> (f32, bool) {
        let k = (key.to_string(), pk(prop));
        self.seen.insert(k.clone());
        let e = self.tweens.entry(k).or_insert((target, None));
        if (e.0 - target).abs() > f32::EPSILON {
            let shown = e.1.map(|t| t.value(now_ms)).unwrap_or(e.0);
            e.0 = target;
            e.1 = Some(Tween {
                from: shown,
                to: target,
                start_ms: now_ms,
                duration_ms,
                delay_ms,
                easing,
            });
        }
        match e.1 {
            Some(t) if !t.done(now_ms) => (t.value(now_ms), true),
            _ => {
                e.1 = None;
                (target, false)
            }
        }
    }

    /// Value to show for a `.spring` prop whose current target is `target`. Returns (value, moving).
    #[allow(clippy::too_many_arguments)]
    pub fn spring(
        &mut self,
        key: &str,
        prop: MotionProp,
        target: f32,
        response_ms: f32,
        damping: f32,
        epsilon: f32,
        now_ms: f64,
    ) -> (f32, bool) {
        let k = (key.to_string(), pk(prop));
        self.seen.insert(k.clone());
        let s = self.springs.entry(k).or_insert(Spring {
            x: target,
            v: 0.0,
            target,
            last_ms: now_ms,
            settled: true,
        });
        if (s.target - target).abs() > f32::EPSILON {
            s.target = target;
            s.settled = false;
        }
        if s.settled {
            s.last_ms = now_ms;
            return (s.x, false);
        }
        let omega = std::f32::consts::TAU / (response_ms.max(1.0) / 1000.0);
        let k_ = omega * omega;
        let c = 2.0 * damping * omega;
        let mut dt_total = ((now_ms - s.last_ms).max(0.0) / 1000.0) as f32;
        dt_total = dt_total.min(0.25); // a long stall must not explode the integrator
        while dt_total > 0.0 {
            let dt = dt_total.min(0.004);
            let a = -k_ * (s.x - s.target) - c * s.v;
            s.v += a * dt;
            s.x += s.v * dt;
            dt_total -= dt;
        }
        s.last_ms = now_ms;
        let eps = epsilon.max(1e-4);
        if (s.x - s.target).abs() < eps && s.v.abs() < eps {
            s.x = s.target;
            s.v = 0.0;
            s.settled = true;
        }
        (s.x, !s.settled)
    }
}

/// Folds a wake request into the frame's `next_wake_ms` (smallest wins).
pub fn wake(acc: &mut Option<u64>, ms: u64) {
    *acc = Some(acc.map_or(ms, |a| a.min(ms)));
}

/// Milliseconds until the `.frames` index changes.
pub fn frames_wake(ms: f32, t_ms: f64) -> u64 {
    let ms = ms.max(1.0) as f64;
    let next = ((t_ms / ms).floor() + 1.0) * ms;
    ((next - t_ms).ceil() as u64).max(1)
}
