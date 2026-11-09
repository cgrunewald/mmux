//! SIGTERM / SIGINT → a flag `run` and `run_loop` poll (the supervisor sends
//! SIGTERM, then SIGKILL after 5 s; CONTRACTS §7.3.4). No libc dependency:
//! `signal(3)` is declared here; the handler only stores an atomic, which is
//! async-signal-safe.

use std::{
    ffi::c_int,
    sync::{
        atomic::{AtomicBool, Ordering},
        Once,
    },
};

static TERM: AtomicBool = AtomicBool::new(false);

const SIGINT: c_int = 2;
const SIGTERM: c_int = 15;

extern "C" fn on_term(_: c_int) { TERM.store(true, Ordering::SeqCst) }

extern "C" {
    fn signal(signum: c_int, handler: usize) -> usize;
}

/// Catch SIGTERM and SIGINT from now on (idempotent). `run`/`run_loop` call it.
pub fn install_term_handler() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let h = on_term as extern "C" fn(c_int) as usize;
        // SAFETY: `signal` is the C library's; the handler is a plain `extern "C"`
        // fn that only stores to a static atomic.
        unsafe {
            signal(SIGTERM, h);
            signal(SIGINT, h);
        }
    });
}

/// SIGTERM or SIGINT arrived since [`install_term_handler`].
pub fn term_requested() -> bool { TERM.load(Ordering::SeqCst) }
