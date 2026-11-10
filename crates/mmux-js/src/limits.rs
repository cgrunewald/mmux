//! Run limits both engines (mmux-js, herdr mods) enforce through the vendored Boa interrupt
//! (third_party/boa/PATCHES.md §2): CPU budget, cancel (Esc), heap cap, native stack guard.
//!
//! ```text
//!  host ── Limiter::install(ctx, cancel) ─► ctx.set_interrupt(flag, CHECK_EVERY, poll)
//!                                          ctx.set_native_stack_floor(thread stack low + headroom)
//!  run / entry:  begin(memory) ─ segment(deadline) … JS … ─ end() → Option<Stop>
//!  Boa, at every loop back edge / JS call / builtin loop:   flag set? or every CHECK_EVERY points:
//!        poll ─► cancel()? → Cancelled · past the deadline? → Budget · heap over the cap after a GC? → Memory
//!              └─ a stop is sticky (uncatchable `RuntimeLimitError::Interrupted` until `end`)
//! ```

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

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
    deadline: Cell<Option<Instant>>,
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
        }
        if (self.cancel)() {
            self.stop.set(Some(Stop::Cancelled));
            return true;
        }
        if self.deadline.get().is_some_and(|d| Instant::now() >= d) {
            self.stop.set(Some(Stop::Budget));
            return true;
        }
        false
    }
}

/// The limits of one context. Dropping it does not remove the interrupt (rebuild or `clear_interrupt`).
pub struct Limiter {
    flag: Arc<AtomicBool>,
    st: Rc<State>,
}

impl Limiter {
    /// Installs the interrupt and the native stack guard on `ctx` (call on the thread that runs it).
    /// `cancel` is polled (cheap: an atomic load).
    pub fn install(ctx: &mut Context, cancel: impl Fn() -> bool + 'static) -> Limiter {
        let flag = Arc::new(AtomicBool::new(false));
        let st = Rc::new(State { deadline: Cell::new(None), cancel: Box::new(cancel), stop: Cell::new(None), meter: RefCell::new(None), depth: Cell::new(0) });
        let s2 = st.clone();
        ctx.set_interrupt(flag.clone(), CHECK_EVERY, move |flagged| s2.poll(flagged));
        ctx.set_native_stack_floor(stack_floor());
        Limiter { flag, st }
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

    /// The CPU deadline of the JS about to run (`None`: no CPU limit, e.g. while waiting).
    pub fn set_deadline(&self, d: Option<Instant>) {
        self.st.deadline.set(d);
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
        self.st.deadline.set(None);
        self.flag.store(false, Ordering::Relaxed);
        self.st.stop.take()
    }

    /// Clears a stop (the host handled it) so the context can run again (herdr keeps its realm).
    pub fn clear(&self) {
        self.st.stop.set(None);
        self.flag.store(false, Ordering::Relaxed);
    }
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
