//! Run limits both engines (mmux-js, herdr mods) enforce through the vendored Boa interrupt
//! (third_party/boa/PATCHES.md §2): CPU budget, cancel (Esc), heap cap, native stack guard.
//!
//! ```text
//!  host ── Limiter::install(ctx, cancel) ─► ctx.set_interrupt(flag, CHECK_EVERY, poll)
//!                                          ctx.set_native_stack_floor(thread stack low + headroom)
//!  run / entry:  begin(memory) ─ set_cpu_deadline(thread CPU) … JS … ─ end() → Option<Stop>
//!  Boa, at every loop back edge / JS call / builtin loop:   flag set? or every CHECK_EVERY points:
//!        poll ─► cancel()? → Cancelled · thread CPU past the deadline? → Budget · heap over the cap after a GC? → Memory
//!              └─ a stop is sticky (uncatchable `RuntimeLimitError::Interrupted` until `end`)
//!  the budget is CPU time of the JS thread ([`thread_cpu`]), not wall time: a busy machine (time spent waiting
//!  for a core) does not count against a script. The flag is also set from outside: by the watchdog thread when
//!  the wall time the deadline needs at the earliest has passed (it re-arms if the CPU deadline is not reached), by the heap meter, by the
//!  host (`Limiter::flag`, e.g. Esc), so a native step that is slow between check points (a huge string
//!  copy in `JSON.stringify`) is stopped at the next point, not 1024 points later
//! ```

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use boa_engine::Context;

use crate::heap::Meter;

/// Check points (loop back edges, JS calls, builtin loop steps) between two polls: a poll is a clock read and
/// an atomic load, a check point a decrement.
pub const CHECK_EVERY: u32 = 1024;

/// Why a run was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Budget,
    Memory,
}

struct State {
    /// Thread CPU time ([`thread_cpu`]) at which the budget runs out.
    deadline: Cell<Option<Duration>>,
    flag: Arc<AtomicBool>,
    id: u64,
    cancel: Box<dyn Fn() -> bool>,
    stop: Cell<Option<Stop>>,
    meter: RefCell<Option<Meter>>,
    depth: Cell<u32>,
}

impl State {
    fn poll(&self, flagged: bool) -> bool {
        if self.stop.get().is_some() {
            return true;
        }
        if flagged && self.meter.borrow().as_ref().is_some_and(Meter::over) {
            // garbage counts until the collector runs: collect before calling it a leak
            boa_gc::force_collect();
            if self.meter.borrow().as_ref().is_some_and(Meter::over) {
                self.stop.set(Some(Stop::Memory));
                return true;
            }
            // back under the cap: the next forced collection only after more growth ([`Meter::rearm`])
            if let Some(m) = self.meter.borrow().as_ref() {
                m.rearm();
            }
        }
        if (self.cancel)() {
            self.stop.set(Some(Stop::Cancelled));
            return true;
        }
        if let Some(d) = self.deadline.get() {
            let now = thread_cpu();
            if now >= d {
                self.stop.set(Some(Stop::Budget));
                return true;
            }
            if flagged {
                // the watchdog fired on wall time while this thread waited for a core: not over yet, re-arm
                watchdog().arm(self.id, Some(Instant::now() + (d - now)), &self.flag);
            }
        }
        false
    }
}

/// The limits of one context. Dropping it does not remove the interrupt (rebuild or `clear_interrupt`).
pub struct Limiter {
    flag: Arc<AtomicBool>,
    st: Rc<State>,
    id: u64,
}

/// One thread for the whole process: sets a limiter's flag when its deadline passes.
struct Watchdog {
    armed: Mutex<HashMap<u64, (Instant, Arc<AtomicBool>)>>,
    wake: Condvar,
}

fn watchdog() -> &'static Watchdog {
    static W: OnceLock<&'static Watchdog> = OnceLock::new();
    W.get_or_init(|| {
        let w: &'static Watchdog = Box::leak(Box::new(Watchdog { armed: Mutex::new(HashMap::new()), wake: Condvar::new() }));
        let spawned = std::thread::Builder::new().name("mmux-js-watchdog".into()).spawn(move || {
            let mut armed = w.armed.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let now = Instant::now();
                armed.retain(|_, (d, f)| {
                    let due = *d <= now;
                    if due {
                        f.store(true, Ordering::Relaxed);
                    }
                    !due
                });
                armed = match armed.values().map(|(d, _)| *d).min() {
                    Some(d) => w.wake.wait_timeout(armed, d - now).unwrap_or_else(|e| e.into_inner()).0,
                    None => w.wake.wait(armed).unwrap_or_else(|e| e.into_inner()),
                };
            }
        });
        // no thread: deadlines are still enforced by the poll every CHECK_EVERY points
        if let Err(e) = spawned {
            tracing::warn!(target: "mmux_js", "js watchdog thread: {e}");
        }
        w
    })
}

impl Watchdog {
    fn arm(&self, id: u64, d: Option<Instant>, flag: &Arc<AtomicBool>) {
        let mut armed = self.armed.lock().unwrap_or_else(|e| e.into_inner());
        match d {
            Some(d) => {
                let earliest = armed.values().all(|(e, _)| d < *e);
                armed.insert(id, (d, flag.clone()));
                if earliest {
                    self.wake.notify_one();
                }
            }
            None => {
                armed.remove(&id);
            }
        }
    }
}

impl Limiter {
    /// Installs the interrupt and the native stack guard on `ctx` (call on the thread that runs it).
    /// `cancel` is polled (cheap: an atomic load).
    pub fn install(ctx: &mut Context, cancel: impl Fn() -> bool + 'static) -> Limiter {
        let flag = Arc::new(AtomicBool::new(false));
        static IDS: AtomicU64 = AtomicU64::new(1);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let st = Rc::new(State {
            deadline: Cell::new(None),
            flag: flag.clone(),
            id,
            cancel: Box::new(cancel),
            stop: Cell::new(None),
            meter: RefCell::new(None),
            depth: Cell::new(0),
        });
        let s2 = st.clone();
        ctx.set_interrupt(flag.clone(), CHECK_EVERY, move |flagged| s2.poll(flagged));
        ctx.set_native_stack_floor(stack_floor());
        Limiter { flag, st, id }
    }

    /// The interrupt flag: setting it (from any thread) makes the running JS poll at its next check point,
    /// e.g. right after a cancel request.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }

    /// Starts a run (or an entry into JS): meters the heap up to `memory_bytes` of growth. Nested calls only
    /// count depth (the outer one's limits apply). True for the outermost.
    pub fn begin(&self, memory_bytes: usize) -> bool {
        let d = self.st.depth.get();
        self.st.depth.set(d + 1);
        if d > 0 {
            return false;
        }
        self.st.stop.set(None);
        self.flag.store(false, Ordering::Relaxed);
        *self.st.meter.borrow_mut() = Meter::start(memory_bytes, &self.flag);
        true
    }

    /// The CPU deadline of the JS about to run, in this thread's CPU time ([`thread_cpu`]; `None`: no CPU
    /// limit, e.g. while waiting). Call on the thread that runs the context.
    pub fn set_cpu_deadline(&self, d: Option<Duration>) {
        self.st.deadline.set(d);
        // CPU time cannot run faster than the wall clock: the deadline is reached at the earliest then
        let wall = d.map(|d| Instant::now() + d.saturating_sub(thread_cpu()));
        watchdog().arm(self.id, wall, &self.flag);
    }

    /// The stop decided so far (the run is unwinding / unwound).
    pub fn stopped(&self) -> Option<Stop> {
        self.st.stop.get()
    }

    /// Ends what [`Self::begin`] started; the outermost returns the stop (if any) and resets everything.
    pub fn end(&self) -> Option<Stop> {
        let d = self.st.depth.get().saturating_sub(1);
        self.st.depth.set(d);
        if d > 0 {
            return None;
        }
        self.st.meter.borrow_mut().take();
        self.set_cpu_deadline(None);
        self.flag.store(false, Ordering::Relaxed);
        self.st.stop.take()
    }

    /// Clears a stop (the host handled it) so the context can run again (herdr keeps its realm).
    pub fn clear(&self) {
        self.st.stop.set(None);
        self.flag.store(false, Ordering::Relaxed);
    }
}

impl Drop for Limiter {
    fn drop(&mut self) {
        if self.st.deadline.get().is_some() {
            watchdog().arm(self.id, None, &self.flag);
        }
    }
}

/// CPU time the calling thread has used (the JS budget's clock: time waiting for a core is not counted).
pub fn thread_cpu() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid out-pointer; CLOCK_THREAD_CPUTIME_ID is supported on macOS 10.12+ and Linux.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// The lowest native stack address JS may use on this thread: the thread's stack bottom plus a quarter of the
/// stack as headroom (at least 256 KiB) for the `RangeError` path. `None` when the bounds are unknown.
pub fn stack_floor() -> Option<usize> {
    let (low, size) = thread_stack()?;
    Some(low + (size / 4).max(256 * 1024))
}

#[cfg(target_os = "macos")]
fn thread_stack() -> Option<(usize, usize)> {
    // SAFETY: plain queries about the calling thread.
    let (top, size) = unsafe {
        let me = libc::pthread_self();
        (libc::pthread_get_stackaddr_np(me) as usize, libc::pthread_get_stacksize_np(me))
    };
    (top > size && size > 0).then(|| (top - size, size))
}

#[cfg(target_os = "linux")]
fn thread_stack() -> Option<(usize, usize)> {
    // SAFETY: `attr` is initialised by pthread_getattr_np before use and destroyed after.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return None;
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let ok = libc::pthread_attr_getstack(&attr, &mut addr, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attr);
        (ok && size > 0).then_some((addr as usize, size))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn thread_stack() -> Option<(usize, usize)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use boa_engine::Source;

    /// The budget is CPU time: a thread that was off-CPU (here: asleep, on a loaded machine: waiting for a core)
    /// past the wall-clock deadline still runs; spinning JS is stopped once it has used the CPU.
    #[test]
    fn budget_counts_cpu_time_not_wall_time() {
        let mut ctx = Context::default();
        let lim = Limiter::install(&mut ctx, || false);
        lim.begin(usize::MAX);
        lim.set_cpu_deadline(Some(thread_cpu() + Duration::from_millis(100)));
        std::thread::sleep(Duration::from_millis(400)); // the watchdog fires: wall time is past, CPU is not
        let r = ctx.eval(Source::from_bytes("let n = 0; for (let i = 0; i < 1000; i++) n += i; n"));
        assert!(r.is_ok() && lim.stopped().is_none(), "{r:?} {:?}", lim.stopped());
        let spin = ctx.eval(Source::from_bytes("for (;;) {}"));
        assert!(spin.is_err());
        assert_eq!(lim.end(), Some(Stop::Budget));
    }

    /// A run whose live heap sits just under the cap keeps going at full speed: after a forced collection that
    /// brings it back under, the next one waits for more growth ([`Meter::rearm`]). Before, the next few KiB
    /// past the cap forced another full collection, and the next, and so on: 6× the CPU of the uncapped run
    /// here, and no progress at all (minutes) while Boa's collector also regrew its lists right after each
    /// collection (third_party/boa/PATCHES.md §6).
    #[test]
    fn live_heap_near_the_cap_does_not_collect_at_every_check_point() {
        // a 3·10⁵-long prototype chain (live to the end), then small garbage
        const SRC: &str = "let o = {}; for (let i = 0; i < 3e5; i++) o = Object.create(o); for (let i = 0; i < 2e6; i++) ({i}); 1";
        let run = |cap: usize| {
            boa_gc::force_collect(); // nothing left from an earlier context
            let mut ctx = Context::default();
            let lim = Limiter::install(&mut ctx, || false);
            lim.begin(cap);
            let (live, cpu) = (crate::heap::live(), thread_cpu());
            let r = ctx.eval(Source::from_bytes(SRC));
            let took = thread_cpu() - cpu;
            boa_gc::force_collect(); // what stays: the chain
            (r.is_ok(), lim.end(), crate::heap::live() - live, took)
        };
        let (ok, stop, chain, free_run) = run(usize::MAX / 4);
        assert!(ok && stop.is_none(), "{stop:?}");
        // the chain fills 98% of the cap: the garbage crosses it, forced collections bring the run back under
        let cap = (chain.max(0) as usize) / 98 * 100;
        let (ok, stop, _, capped) = run(cap);
        assert!(ok && stop.is_none(), "{stop:?} (cap {cap} B)");
        assert!(capped < free_run * 2 + Duration::from_secs(1), "{capped:?} under a {cap} B cap vs {free_run:?} uncapped");
    }

    /// A long prototype chain builds in linear time (third_party/boa/PATCHES.md §5): Boa pruned the root
    /// shape's prototype transitions (one per prototype, all alive in a chain) every 256 insertions, O(n²).
    #[test]
    fn prototype_chain_builds_in_linear_time() {
        let cpu = |n: u32| {
            boa_gc::force_collect();
            let mut ctx = Context::default();
            let t = thread_cpu();
            let r = ctx.eval(Source::from_bytes(&format!("let o = {{}}; for (let i = 0; i < {n}; i++) o = Object.create(o); 1")));
            assert!(r.is_ok(), "{r:?}");
            thread_cpu() - t
        };
        let (small, big) = (cpu(100_000), cpu(400_000));
        // 4× the chain: ~4× the work (quadratic: ~16×)
        assert!(big < small * 8 + Duration::from_millis(200), "1e5: {small:?}, 4e5: {big:?}");
    }
}

