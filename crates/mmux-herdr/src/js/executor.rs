//! The runtime's Boa `JobExecutor`: a FIFO microtask queue that
//! - remembers the **origin** (running view copy and mod) of the code that enqueued each job and restores it while
//!   the job runs, so an `await` continuation still knows its copy (for `localStorage` scope, `props()`, …);
//! - reports a failing job as a `Diag` and keeps going (Boa's `SimpleJobExecutor` drops the whole queue on the
//!   first error, which would let one bad mod stall every other mod's promises);
//! - caps one drain at [`MAX_JOBS_PER_PUMP`] so a `for(;;) await 0` cannot hang the engine thread;
//! - runs each job as one entry under the run limits ([`super::limits`]): a job over them disables its mod, and
//!   jobs of a disabled mod are dropped.
//!
//! Boa's timeout/interval jobs are not used (timers are host-driven, see `timers.rs`) and are dropped.
//! Async (future) jobs come only from module loading; our loader never suspends, so they are polled to
//! completion with a no-op waker.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskCx, Poll, Waker};

use boa_engine::job::{GenericJob, Job, JobExecutor, NativeAsyncJob, PromiseJob};
use boa_engine::{Context, JsResult};

use super::host::{self, Origin};
use super::limits::{self, Guard};

/// Upper bound on jobs run by one `run_jobs` call.
pub const MAX_JOBS_PER_PUMP: usize = 200_000;

enum Queued {
    Promise(PromiseJob),
    Async(NativeAsyncJob),
    Generic(GenericJob),
}

#[derive(Default)]
pub struct HostExecutor {
    queue: RefCell<VecDeque<(Origin, Queued)>>,
    guard: RefCell<Option<Rc<Guard>>>,
}

impl HostExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// The run limits jobs run under (the runtime's).
    pub fn set_guard(&self, g: Rc<Guard>) {
        *self.guard.borrow_mut() = Some(g);
    }

    pub fn pending(&self) -> usize {
        self.queue.borrow().len()
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = TaskCx::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

impl JobExecutor for HostExecutor {
    fn enqueue_job(self: Rc<Self>, job: Job, context: &mut Context) {
        let q = match job {
            Job::PromiseJob(p) => Queued::Promise(p),
            Job::AsyncJob(a) | Job::FinalizationRegistryCleanupJob(a) => Queued::Async(a),
            Job::GenericJob(g) => Queued::Generic(g),
            Job::TimeoutJob(_) | Job::IntervalJob(_) => return,
            _ => return,
        };
        let origin = host::origin(context);
        self.queue.borrow_mut().push_back((origin, q));
    }

    fn run_jobs(self: Rc<Self>, context: &mut Context) -> JsResult<()> {
        let saved = host::origin(context);
        let mut ran = 0usize;
        loop {
            let Some((origin, job)) = self.queue.borrow_mut().pop_front() else {
                break;
            };
            ran += 1;
            if ran > MAX_JOBS_PER_PUMP {
                host::push_diag(
                    context,
                    crate::Diag::error(
                        "herdr",
                        format!("more than {MAX_JOBS_PER_PUMP} promise jobs in one pump; the rest wait for the next tick"),
                    ),
                );
                self.queue.borrow_mut().push_front((origin, job));
                break;
            }
            let module = origin.module.clone();
            if limits::disabled(context, module.as_deref()).is_some() {
                continue; // a disabled mod's job: dropped
            }
            host::set_origin(context, origin);
            let guard = self.guard.borrow().clone();
            if let Some(g) = &guard {
                g.enter();
            }
            let r = match job {
                Queued::Promise(j) => j.call(context),
                Queued::Generic(j) => j.call(context),
                Queued::Async(j) => {
                    let cell = RefCell::new(&mut *context);
                    block_on(j.call(&cell))
                }
            };
            if let Some(stop) = guard.as_ref().and_then(|g| g.leave()) {
                let why = guard.as_ref().map(|g| g.reason(stop)).unwrap_or_default();
                limits::disable(context, module.as_deref(), why);
                continue;
            }
            if let Err(e) = r {
                host::report_error(context, &e);
            }
        }
        host::set_origin(context, saved);
        Ok(())
    }
}
