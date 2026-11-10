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
}

#[derive(Default)]
pub struct PrepareCache {
    entries: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Entry>>>>,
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

    fn entry(&self, key: &str) -> Arc<tokio::sync::Mutex<Entry>> {
        self.entries.lock().unwrap().entry(key.to_owned()).or_default().clone()
    }

    /// Run `f` unless a shared result is still valid. Concurrent callers for
    /// the same key wait for the first one and reuse its result.
    pub async fn run<F, Fut>(&self, key: &str, ttl: Option<Duration>, need: Need, f: F) -> Result<bool, Failure>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        let e = self.entry(key);
        let mut g = e.lock().await;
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
        if let Err(f) = f().await {
            tracing::warn!(key, err = %f, dur_ms = t0.elapsed().as_millis() as u64, "prepare: failed");
            return Err(f);
        }
        tracing::info!(key, dur_ms = t0.elapsed().as_millis() as u64, "prepare: done");
        g.done_at = Some(Instant::now());
        g.runs += 1;
        Ok(true)
    }

    /// How many times `key` actually ran (tests, diagnostics).
    pub fn runs(&self, key: &str) -> u64 {
        let e = self.entry(key);
        let n = e.try_lock().map(|g| g.runs).unwrap_or(0);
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
    async fn shared_and_ttl() {
        let c = PrepareCache::default();
        let n = Arc::new(AtomicU32::new(0));
        let go = || {
            let n = n.clone();
            move || async move {
                n.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(())
            }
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
