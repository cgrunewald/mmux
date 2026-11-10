//! mmux patch (whole file): a host interrupt and a native stack guard.
//!
//! - **Interrupt**: an `Arc<AtomicBool>` the VM reads at every loop back edge, every function call (JS or
//!   native) and every object internal method (`[[Get]]`, `[[Set]]`, …: the loops inside builtins), plus a host
//!   poll every `every` of those points. The flag (set by the poll, or by anything holding the `Arc`) ends the
//!   execution with the uncatchable [`RuntimeLimitError::Interrupted`]: `try` / `catch` / `finally` do not run,
//!   and builtin callbacks (`map`, `sort`, getters, promise jobs, …) are covered because they hit the same points.
//! - **Native stack guard**: the lowest native stack address the engine may run at. Native recursion that does
//!   not push VM frames (proxy chains, prototype chains, `flat`, `JSON.stringify`, `toString` / `valueOf`
//!   chains) checks it at the same points and throws a catchable `RangeError` instead of overflowing the stack.

use std::cell::Cell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::RuntimeLimitError;
use crate::{JsNativeError, JsResult};

/// The host's poll: called every `every` check points with `flagged = false`, and once with
/// `flagged = true` when the flag was found set. `true` stops the execution; `false` goes on (and clears
/// the flag), e.g. a heap cap that is no longer exceeded after a forced collection.
pub type InterruptPoll = Box<dyn Fn(bool) -> bool>;

/// See the module docs.
pub(crate) struct Interrupt {
    flag: Arc<AtomicBool>,
    poll: InterruptPoll,
    every: u32,
    left: Cell<u32>,
}

impl fmt::Debug for Interrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupt").field("every", &self.every).finish_non_exhaustive()
    }
}

impl Interrupt {
    pub(crate) fn new(flag: Arc<AtomicBool>, every: u32, poll: InterruptPoll) -> Self {
        let every = every.max(1);
        Self { flag, poll, every, left: Cell::new(every) }
    }

    #[inline]
    pub(crate) fn check(&self) -> JsResult<()> {
        if self.flag.load(Ordering::Relaxed) {
            return self.flagged();
        }
        let left = self.left.get();
        if left > 1 {
            self.left.set(left - 1);
            return Ok(());
        }
        self.left.set(self.every);
        if (self.poll)(false) {
            self.flag.store(true, Ordering::Relaxed);
            return Err(RuntimeLimitError::Interrupted.into());
        }
        Ok(())
    }

    #[cold]
    fn flagged(&self) -> JsResult<()> {
        if (self.poll)(true) {
            return Err(RuntimeLimitError::Interrupted.into());
        }
        self.flag.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// The current native stack position (an address in this frame).
#[inline(always)]
pub(crate) fn stack_position() -> usize {
    let marker = 0u8;
    std::ptr::addr_of!(marker) as usize
}

#[cold]
pub(crate) fn stack_exhausted() -> JsResult<()> {
    Err(JsNativeError::range().with_message("Maximum call stack size exceeded").into())
}

impl crate::Context {
    /// mmux patch: installs the host interrupt (see the module docs). `every` = check points between two
    /// polls. Replaces an earlier one.
    pub fn set_interrupt(
        &mut self,
        flag: Arc<AtomicBool>,
        every: u32,
        poll: impl Fn(bool) -> bool + 'static,
    ) {
        self.vm.interrupt = Some(Interrupt::new(flag, every, Box::new(poll)));
    }

    /// mmux patch: removes the host interrupt.
    pub fn clear_interrupt(&mut self) {
        self.vm.interrupt = None;
    }

    /// mmux patch: the lowest native stack address the engine may use (`None` = no guard). Below it, the check
    /// points throw `RangeError: Maximum call stack size exceeded`. The host derives it from its thread's
    /// stack size, leaving headroom for the error path.
    pub fn set_native_stack_floor(&mut self, floor: Option<usize>) {
        self.vm.native_stack_floor = floor.unwrap_or(0);
    }

    /// mmux patch: one check point (interrupt + native stack guard), for host natives with long loops.
    ///
    /// # Errors
    /// [`RuntimeLimitError::Interrupted`] (uncatchable) or a `RangeError` (native stack exhausted).
    #[inline]
    pub fn check_interrupt(&self) -> JsResult<()> {
        self.vm.check_points()
    }
}

impl super::Vm {
    /// mmux patch: the interrupt + native stack guard check point (loop back edges, JS function calls, loops of
    /// builtins over a JS-controlled length).
    #[inline]
    pub(crate) fn check_points(&self) -> JsResult<()> {
        self.check_native_stack()?;
        match &self.interrupt {
            Some(i) => i.check(),
            None => Ok(()),
        }
    }

    /// mmux patch: the native stack guard alone, for paths Boa treats as infallible on ordinary objects
    /// (internal methods, native calls): it fails only where the stack would otherwise overflow (abort).
    #[inline]
    pub(crate) fn check_native_stack(&self) -> JsResult<()> {
        if stack_position() < self.native_stack_floor {
            return stack_exhausted();
        }
        Ok(())
    }
}
