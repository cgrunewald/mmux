//! Shared prepare (§7): several hosts using the same connector share one
//! prepare (one VPN login, one kinit). A successful prepare is cached per
//! connector name for `session_ttl` (forever if unset) and re-run after that,
//! or when a Reauth asks for it.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::Failure;

#[derive(Default)]
struct Entry {
    done_at: Option<Instant>,
    runs: u64,
    generation: u64,
}

struct Shared {
    entry: tokio::sync::Mutex<Entry>,
    refresh: tokio::sync::watch::Sender<u64>,
}

impl Default for Shared {
    fn default() -> Self {
        Self { entry: Default::default(), refresh: tokio::sync::watch::channel(0).0 }
    }
}

/// Includes time spent behind another host's login.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct PrepareCache {
    entries: Mutex<HashMap<String, Arc<Shared>>>,
}

/// When to (re-)run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Use a cached result if still within the ttl.
    Cached,
    /// Reauth: re-run unless someone else completed a prepare after `since`
    /// (another host sharing the connector already re-authenticated).
    Fresh { since: Instant },
    /// Proactive `session_ttl` refresh: re-run if the shared result expires
    /// within `within` (another host sharing it may already have refreshed).
    Expiring { within: Duration },
}

impl PrepareCache {
    pub fn global() -> &'static PrepareCache {
        static G: OnceLock<PrepareCache> = OnceLock::new();
        G.get_or_init(PrepareCache::default)
    }

    fn entry(&self, key: &str) -> Arc<Shared> {
        self.entries.lock().unwrap().entry(key.to_owned()).or_default().clone()
    }

    /// Run `f` unless a shared result is still valid. Concurrent callers for
    /// the same key wait for the first one and reuse its result.
    pub async fn run<F, Fut>(&self, key: &str, ttl: Option<Duration>, need: Need, f: F) -> Result<bool, Failure>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        self.run_bounded(key, ttl, need, f, PREPARE_TIMEOUT).await
    }

    /// A hook refreshed credentials. Restart an in-flight check under the same
    /// lock, or invalidate its cached result if the gate is still holding it.
    pub fn refresh(&self, key: &str) {
        if let Some(e) = self.entries.lock().unwrap().get(key) {
            e.refresh.send_modify(|generation| *generation += 1);
        }
    }

    async fn run_bounded<F, Fut>(&self, key: &str, ttl: Option<Duration>, need: Need, mut f: F, budget: Duration) -> Result<bool, Failure>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        let e = self.entry(key);
        let deadline = tokio::time::Instant::now() + budget;
        let timed_out = |_| Failure::new("prepare", format!("{key} timed out after {}s", budget.as_secs()));
        let mut g = tokio::time::timeout_at(deadline, e.entry.lock()).await.map_err(timed_out)?;
        let mut refresh = e.refresh.subscribe();
        let mut generation = *refresh.borrow_and_update();
        if g.generation != generation {
            g.done_at = None;
        }
        let valid = match (g.done_at, need) {
            (None, _) => false,
            (Some(t), Need::Fresh { since }) => t > since,
            (Some(t), Need::Cached) => ttl.is_none_or(|ttl| t.elapsed() < ttl),
            (Some(t), Need::Expiring { within }) => ttl.is_none_or(|ttl| t.elapsed() + within < ttl),
        };
        if valid {
            tracing::debug!(key, "prepare: shared result still valid");
            return Ok(false);
        }
        g.done_at = None;
        let t0 = Instant::now();
        tracing::debug!(key, ?need, "prepare: running");
        let result = loop {
            tokio::select! {
                biased;
                _ = refresh.changed() => {
                    generation = *refresh.borrow_and_update();
                    tracing::debug!(key, "prepare: credentials refreshed, checking again");
                }
                r = tokio::time::timeout_at(deadline, f()) => break r.map_err(timed_out)?,
            }
        };
        if let Err(f) = result {
            tracing::warn!(key, err = %f, dur_ms = t0.elapsed().as_millis() as u64, "prepare: failed");
            return Err(f);
        }
        tracing::info!(key, dur_ms = t0.elapsed().as_millis() as u64, "prepare: done");
        g.done_at = Some(Instant::now());
        g.generation = generation;
        g.runs += 1;
        Ok(true)
    }

    /// How many times `key` actually ran (tests, diagnostics).
    pub fn runs(&self, key: &str) -> u64 {
        let e = self.entry(key);
        let n = e.entry.try_lock().map(|g| g.runs).unwrap_or(0);
        n
    }

    /// Forget `key` (next prepare runs).
    pub fn invalidate(&self, key: &str) { self.entries.lock().unwrap().remove(key); }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test]
    async fn refresh_restarts_hung_owner_and_releases_waiter() {
        let c = PrepareCache::default();
        let calls = AtomicU32::new(0);
        let started = tokio::sync::Notify::new();
        let owner = c.run("corp", None, Need::Cached, || async {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(())
        });
        let waiter = async {
            started.notified().await;
            c.refresh("corp");
            c.run("corp", None, Need::Cached, || async { panic!("expected shared result") }).await
        };
        let (a, b) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(owner, waiter) }).await.unwrap();
        assert!(a.unwrap());
        assert!(!b.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        c.refresh("corp");
        assert!(c.run("corp", None, Need::Cached, || async { Ok(()) }).await.unwrap());
    }

    #[tokio::test]
    async fn timeout_unlocks_and_does_not_cache() {
        let c = PrepareCache::default();
        let e = c.run_bounded("corp", None, Need::Cached, std::future::pending, Duration::ZERO).await.unwrap_err();
        assert!(e.to_string().contains("timed out"));
        assert!(c.run("corp", None, Need::Cached, || async { Ok(()) }).await.unwrap());
    }

    #[tokio::test]
    async fn shared_and_ttl() {
        let c = PrepareCache::default();
        let n = AtomicU32::new(0);
        let go = || || async {
            n.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(())
        };
        // two hosts at once: one run
        let (a, b) = tokio::join!(c.run("corp", None, Need::Cached, go()), c.run("corp", None, Need::Cached, go()));
        assert_eq!((a.unwrap(), b.unwrap(), n.load(Ordering::SeqCst)), (true, false, 1));
        // cached
        assert!(!c.run("corp", None, Need::Cached, go()).await.unwrap());
        // reauth observed before the last run -> reuse; after -> rerun
        let early = Instant::now() - Duration::from_secs(60);
        assert!(!c.run("corp", None, Need::Fresh { since: early }, go()).await.unwrap());
        assert!(c.run("corp", None, Need::Fresh { since: Instant::now() }, go()).await.unwrap());
        assert_eq!(n.load(Ordering::SeqCst), 2);
        // ttl expiry
        assert!(c.run("ttl", Some(Duration::from_millis(30)), Need::Cached, go()).await.unwrap());
        assert!(!c.run("ttl", Some(Duration::from_millis(30)), Need::Cached, go()).await.unwrap());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(c.run("ttl", Some(Duration::from_millis(30)), Need::Cached, go()).await.unwrap());
        // failure is not cached
        // proactive refresh: only when close to expiry
        let ttl = Some(Duration::from_secs(60));
        assert!(c.run("exp", ttl, Need::Cached, go()).await.unwrap());
        assert!(!c.run("exp", ttl, Need::Expiring { within: Duration::from_secs(5) }, go()).await.unwrap());
        assert!(c.run("exp", ttl, Need::Expiring { within: Duration::from_secs(61) }, go()).await.unwrap());

        let r = c.run("bad", None, Need::Cached, || async { Err(Failure::new("prepare", "nope")) }).await;
        assert!(r.is_err());
        assert!(c.run("bad", None, Need::Cached, go()).await.unwrap());
        assert_eq!(c.runs("bad"), 1);
    }
}
