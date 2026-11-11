//! Per-thread heap metering: the memory cap of a JS run (`[js] memory_mb`, herdr `mod_memory_mb`).
//!
//! ```text
//!  #[global_allocator] MeteredAlloc ──► System (malloc)
//!        │ every alloc / realloc / free on thread T adjusts T's `live` counter (a const thread-local: no lock,
//!        │ no allocation)
//!        └─ while T is metered ([`Meter`]) and live > start + cap: set the run's interrupt flag
//!              └─► Boa's next check point (loop back edge, JS call, builtin loop) asks the poll
//!                    └─► forced GC, still over the cap → uncatchable stop, the host reports "out of memory"
//!                        └─ back under it (to L) → [`Meter::rearm`]: the flag fires again at max(cap, 1.5 L), not
//!                           on the next allocation (no forced GC per check point while the heap sits near the cap)
//! ```
//!
//! A Boa context is `!Send`: everything a JS run allocates is allocated and freed on its thread, so the
//! per-thread net count is the run's heap growth (values handed across threads only drift it by their size).
//! One allocation larger than the cap still happens before the stop (it is counted, and the next check point
//! stops the run); the vendored engine no longer reserves memory for a JS-controlled length up front
//! (third_party/boa/PATCHES.md).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The global allocator every binary linking mmux-js uses (feature `metered-alloc`, on by default).
pub struct MeteredAlloc;

struct Tls {
    live: Cell<isize>,
    /// `live` above this sets `flag` (isize::MAX = not metered).
    limit: Cell<isize>,
    flag: Cell<*const AtomicBool>,
}

thread_local! {
    static T: Tls = const { Tls { live: Cell::new(0), limit: Cell::new(isize::MAX), flag: Cell::new(std::ptr::null()) } };
}

#[inline]
fn add(n: isize) {
    let _ = T.try_with(|t| {
        let v = t.live.get().wrapping_add(n);
        t.live.set(v);
        if n > 0 && v > t.limit.get() {
            let f = t.flag.get();
            if !f.is_null() {
                // SAFETY: `flag` points into the `Arc` a live `Meter` on this thread holds; `Meter::drop` clears
                // it before that `Arc` can go.
                unsafe { (*f).store(true, Ordering::Relaxed) };
            }
        }
    });
}

// SAFETY: every method forwards to `System` unchanged; the bookkeeping never allocates.
unsafe impl GlobalAlloc for MeteredAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            add(layout.size() as isize);
        }
        p
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            add(layout.size() as isize);
        }
        p
    }
    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        add(-(layout.size() as isize));
    }
    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            add(new_size as isize - layout.size() as isize);
        }
        p
    }
}

/// Net bytes this thread has allocated (allocations minus frees) since it started.
pub fn live() -> isize {
    T.try_with(|t| t.live.get()).unwrap_or(0)
}

/// Whether this binary's global allocator is [`MeteredAlloc`] (otherwise there is no memory cap).
pub fn installed() -> bool {
    let before = live();
    let b = std::hint::black_box(Box::new([0u8; 256]));
    let grew = live() - before >= 256;
    drop(b);
    grew
}

/// Metering of this thread while alive: growth past `cap` bytes sets `flag`. Not `Send` (thread-bound).
pub struct Meter {
    start: isize,
    cap: isize,
    flag: Arc<AtomicBool>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Meter {
    /// Starts metering this thread. `None` when it is already metered (the outer meter keeps counting).
    pub fn start(cap: usize, flag: &Arc<AtomicBool>) -> Option<Meter> {
        let cap = cap.min(isize::MAX as usize / 2) as isize;
        T.try_with(|t| {
            if !t.flag.get().is_null() {
                return None;
            }
            let start = t.live.get();
            t.flag.set(Arc::as_ptr(flag));
            t.limit.set(start.saturating_add(cap));
            Some(Meter { start, cap, flag: flag.clone(), _not_send: std::marker::PhantomData })
        })
        .ok()
        .flatten()
    }

    /// Bytes grown since the start.
    pub fn grown(&self) -> isize {
        live() - self.start
    }

    /// Over the cap now.
    pub fn over(&self) -> bool {
        self.grown() > self.cap
    }

    pub fn cap(&self) -> usize {
        self.cap as usize
    }

    /// After a collection that brought the run back under the cap (to `L` bytes of growth): the flag fires
    /// again at `max(cap, 1.5 L)`, not at the cap. With `L` just under the cap the very next allocations would
    /// cross it again (Boa's collector itself shrinks its object lists to fit after each collection and grows
    /// them on the next allocation: tens of MiB for 10⁶ objects), and every check point would force another
    /// full collection: no progress for minutes. This way a forced collection (O(L)) comes at most once per
    /// L/2 of growth, and the heap may exceed the cap by at most half of it between collections; live data
    /// over the cap at a collection still stops the run.
    pub fn rearm(&self) {
        let l = self.grown().max(0);
        let next = self.cap.max(l.saturating_add(l / 2));
        let _ = T.try_with(|t| {
            if t.flag.get() == Arc::as_ptr(&self.flag) {
                t.limit.set(self.start.saturating_add(next));
            }
        });
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        let _ = T.try_with(|t| {
            if t.flag.get() == Arc::as_ptr(&self.flag) {
                t.flag.set(std::ptr::null());
                t.limit.set(isize::MAX);
            }
        });
    }
}
