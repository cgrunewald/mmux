//! Run limits of herdr mods: every entry into a mod's JS (render, handler, timer, fetch callback, promise job,
//! module load, the element tree read after a render) runs under a CPU budget and a heap cap
//! (settings.json `mod_budget_ms` / `mod_memory_mb`), enforced by the vendored Boa interrupt
//! ([`mmux_js::limits`]). A mod that goes over is **disabled** until the next reload: a `Diag` (the app's toast)
//! says why, and its renders, handlers, timers and queued jobs no longer run, so one bad mod cannot hang the UI.
//!
//! ```text
//!  entry(mod) ─ Guard::enter ─ deadline = thread CPU now + budget (each entry, nested ones too; a busy machine
//!               does not count: time waiting for a core is not CPU time)
//!     JS … loop back edge / call / builtin loop ─► poll: past the deadline? heap over the cap after a GC?
//!  Guard::leave → Some(stop) ─► disable(mod) + Diag; the stop is cleared, the outer entry goes on
//! ```

use std::cell::{Cell, RefCell};
use std::time::Duration;

use boa_engine::Context;
use mmux_js::limits::{thread_cpu, Limiter, Stop};

use super::host;
use crate::Diag;

/// Limits of one mod entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModLimits {
    /// CPU time one entry may use, ms (time waiting for a core does not count).
    pub budget_ms: u64,
    /// Heap growth one entry may cause, MiB.
    pub memory_mb: u64,
}

/// Default CPU budget: a render is normally a few ms; one second is a hang the user sees once, not a frozen UI.
/// A debug build runs Boa 10-30x slower (the built-in `files` mod: ~300 ms of CPU for one call), so the same
/// JS gets 10x the budget there; an explicit `mod_budget_ms` is taken as is.
pub const DEFAULT_BUDGET_MS: u64 = if cfg!(debug_assertions) { 10_000 } else { 1000 };

impl Default for ModLimits {
    fn default() -> Self {
        ModLimits { budget_ms: DEFAULT_BUDGET_MS, memory_mb: 256 }
    }
}

impl ModLimits {
    /// settings.json `mod_budget_ms` / `mod_memory_mb` over the defaults.
    pub fn from_settings(s: &crate::formats::settings::Settings) -> Self {
        let d = ModLimits::default();
        ModLimits { budget_ms: s.mod_budget_ms.unwrap_or(d.budget_ms), memory_mb: s.mod_memory_mb.unwrap_or(d.memory_mb) }
    }
}

/// The limiter of the runtime's context plus the deadlines of the entries in progress.
pub struct Guard {
    lim: Limiter,
    limits: Cell<ModLimits>,
    /// Deadlines of the entries in progress, outermost first (an inner entry gets its own budget; the outer one's
    /// deadline is restored when it returns).
    deadlines: RefCell<Vec<Duration>>,
}

impl Guard {
    pub fn install(ctx: &mut Context) -> Guard {
        Guard { lim: Limiter::install(ctx, || false), limits: Cell::new(ModLimits::default()), deadlines: RefCell::new(Vec::new()) }
    }

    pub fn set_limits(&self, l: ModLimits) {
        self.limits.set(l);
    }

    pub fn limits(&self) -> ModLimits {
        self.limits.get()
    }

    /// Starts an entry into JS.
    pub fn enter(&self) {
        let l = self.limits.get();
        self.lim.begin((l.memory_mb as usize).saturating_mul(1024 * 1024));
        let d = thread_cpu() + Duration::from_millis(l.budget_ms);
        self.deadlines.borrow_mut().push(d);
        self.lim.set_cpu_deadline(Some(d));
    }

    /// Ends the entry [`Self::enter`] started: `Some` when the limits stopped it (the stop is cleared so an outer
    /// entry can go on; the caller disables the mod).
    pub fn leave(&self) -> Option<Stop> {
        let mut ds = self.deadlines.borrow_mut();
        ds.pop();
        let stop = self.lim.stopped();
        let outer_end = self.lim.end();
        match ds.last() {
            Some(d) => {
                self.lim.clear();
                self.lim.set_cpu_deadline(Some(*d));
                stop
            }
            None => outer_end.or(stop),
        }
    }

    /// A stop is unwinding the current entry.
    pub fn stopping(&self) -> bool {
        self.lim.stopped().is_some()
    }

    /// Why a mod was disabled, in words for the toast.
    pub fn reason(&self, stop: Stop) -> String {
        let l = self.limits.get();
        match stop {
            Stop::Memory => format!("disabled: used more than {} MiB of memory in one call (settings.json mod_memory_mb); reload to retry", l.memory_mb),
            Stop::Budget | Stop::Cancelled => format!("disabled: ran longer than {} ms in one call (settings.json mod_budget_ms); reload to retry", l.budget_ms),
        }
    }
}

/// Disables `module` (none: the stop is reported under "herdr") and files the Diag the app shows.
pub fn disable(ctx: &Context, module: Option<&str>, why: String) -> Diag {
    let d = match module {
        Some(m) => {
            tracing::warn!(target: "mmux_herdr", module = m, why = %why, "herdr mod disabled by the run limits");
            if let Some(h) = host::try_host(ctx) {
                h.borrow_mut().disabled.insert(m.to_string(), why.clone());
            }
            Diag::error(format!("mods/{m}"), why)
        }
        None => Diag::error("herdr", format!("a script was stopped: {}", why.trim_start_matches("disabled: "))),
    };
    host::push_diag(ctx, d.clone());
    d
}

/// Why `module` is disabled (None: it is not).
pub fn disabled(ctx: &Context, module: Option<&str>) -> Option<String> {
    let m = module?;
    host::try_host(ctx).and_then(|h| h.borrow().disabled.get(m).cloned())
}
