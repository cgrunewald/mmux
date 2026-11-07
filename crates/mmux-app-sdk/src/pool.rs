//! A small fixed thread pool for handlers (≤ [`MAX_WORKERS`] at once), and
//! the topic pattern rules the bus uses.
//!
//! A job that panics is caught here as a last resort (the request path
//! catches it first to turn it into an error reply), so a worker thread never
//! dies and the service never crashes because of a handler.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{mpsc, Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Handlers running at the same time, at most.
pub const MAX_WORKERS: usize = 8;

type Job = Box<dyn FnOnce() + Send + 'static>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

pub(crate) struct Pool {
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    /// Jobs queued or running.
    busy: Arc<(Mutex<usize>, Condvar)>,
}

impl Pool {
    pub(crate) fn new() -> Pool { Pool { tx: Mutex::new(None), busy: Arc::new((Mutex::new(0), Condvar::new())) } }

    /// Run `job` on a pool thread (the threads start with the first job).
    pub(crate) fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let mut tx = lock(&self.tx);
        let tx = tx.get_or_insert_with(|| self.start());
        *lock(&self.busy.0) += 1;
        if tx.send(Box::new(job)).is_err() {
            Self::done(&self.busy);
        }
    }

    fn start(&self) -> mpsc::Sender<Job> {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..MAX_WORKERS {
            let (rx, busy) = (rx.clone(), self.busy.clone());
            let _ = thread::Builder::new().name(format!("mmux-app-sdk-handler-{i}")).spawn(move || loop {
                let job = match lock(&rx).recv() {
                    Ok(j) => j,
                    Err(_) => return,
                };
                let _ = catch_unwind(AssertUnwindSafe(job));
                Self::done(&busy);
            });
        }
        tx
    }

    fn done(busy: &(Mutex<usize>, Condvar)) {
        let mut n = lock(&busy.0);
        *n = n.saturating_sub(1);
        busy.1.notify_all();
    }

    /// Jobs queued or running now.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> usize { *lock(&self.busy.0) }

    /// Wait until no job is queued or running, at most `grace`. → idle?
    pub(crate) fn wait_idle(&self, grace: Duration) -> bool {
        let end = Instant::now() + grace;
        let mut n = lock(&self.busy.0);
        while *n > 0 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            n = self.busy.1.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

/// Does bus `pattern` match `topic`? (`mmux_proto::relay::topic_matches`:
/// `*` = exactly one segment, a final `**` = one or more.)
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    let mut ps = pattern.split('.').peekable();
    let mut ts = topic.split('.');
    while let Some(p) = ps.next() {
        if p == "**" {
            return ps.peek().is_none() && ts.next().is_some();
        }
        match ts.next() {
            Some(t) if p == "*" || p == t => {}
            _ => return false,
        }
    }
    ts.next().is_none()
}

/// `(literal segments, total segments)`: the most specific request handler
/// wins (`db.migrate` > `db.*` > `db.**`), as on the bus.
pub fn pattern_specificity(p: &str) -> (u32, u32) {
    p.split('.').fold((0, 0), |(lit, total), s| (lit + u32::from(s != "*" && s != "**"), total + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn patterns() {
        assert!(topic_matches("demo.*", "demo.hi"));
        assert!(!topic_matches("demo.*", "demo.a.b"));
        assert!(topic_matches("demo.**", "demo.a.b"));
        assert!(!topic_matches("demo.**", "demo"));
        assert!(topic_matches("demo.hi", "demo.hi"));
        assert!(!topic_matches("demo.**.x", "demo.a.x"));
        assert!(pattern_specificity("db.migrate") > pattern_specificity("db.*"));
        assert!(pattern_specificity("db.x.*") > pattern_specificity("db.*"));
    }

    #[test]
    fn at_most_eight_at_once_and_panics_do_not_kill_workers() {
        let pool = Pool::new();
        let (now, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        for i in 0..40 {
            let (now, peak) = (now.clone(), peak.clone());
            pool.submit(move || {
                let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(n, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(10));
                now.fetch_sub(1, Ordering::SeqCst);
                if i % 3 == 0 {
                    panic!("job {i} panics");
                }
            });
        }
        assert!(pool.wait_idle(Duration::from_secs(15)));
        assert!(peak.load(Ordering::SeqCst) <= MAX_WORKERS, "peak {}", peak.load(Ordering::SeqCst));
        assert_eq!(pool.busy(), 0);
    }
}
