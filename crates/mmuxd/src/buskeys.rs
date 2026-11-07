//! Idempotency keys on the serving daemon (harness/apps/CONTRACTS.md §6.4).
//!
//! ```text
//!  bus.deliver(request, key) ─► begin(app, from, key)
//!     Miss ──────► run the handler ─► finish(…, result)   (errors not cached, except PermissionDenied)
//!     Hit(reply) ► stored reply, handler not run           (relay feed: data.dedup = true)
//!     InFlight ──► wait for the first run's result         (never two runs)
//!  signal(key) ─► seen_signal(app, from, key): true = drop (delivered once per KEY_TTL)
//! ```
//!
//! f01b ships the API with a stub that is never a hit; f17 fills it.

use std::time::Duration;

use mmux_proto::{error::RpcError, value::Value};
use tokio::sync::watch;

/// How long a key's reply is kept.
pub const KEY_TTL: Duration = Duration::from_secs(10 * 60);
/// Keys kept (oldest evicted).
pub const MAX_KEYS: usize = 16_384;

/// `(app, from, key)`.
pub type KeyId = (String, String, String);

/// What [`KeyCache::begin`] found.
#[derive(Debug)]
pub enum KeyLookup {
    /// Not seen: run the handler, then [`KeyCache::finish`].
    Miss,
    /// Already answered: return this, do not run the handler.
    Hit(Result<Value, RpcError>),
    /// Another delivery with this key is running: wait for its result
    /// (`Some` once it finishes).
    InFlight(watch::Receiver<Option<Result<Value, RpcError>>>),
}

/// The serving daemon's key cache.
#[derive(Debug, Default)]
pub struct KeyCache {
    // stub: f17 (entries, in-flight map, TTL, eviction)
}

impl KeyCache {
    pub fn new() -> KeyCache { KeyCache::default() }

    /// A request with `key` arrives at `now_ms`.
    pub fn begin(&self, app: &str, from: &str, key: &str, now_ms: u64) -> KeyLookup {
        // stub: f17 (never a hit)
        let _ = (app, from, key, now_ms);
        KeyLookup::Miss
    }

    /// The first run finished: store `result` (errors other than
    /// `PermissionDenied` are not stored) and wake waiters.
    pub fn finish(&self, app: &str, from: &str, key: &str, result: &Result<Value, RpcError>, now_ms: u64) {
        // stub: f17
        let _ = (app, from, key, result, now_ms);
    }

    /// A signal with `key`: `true` = already delivered within [`KEY_TTL`] (drop it).
    pub fn seen_signal(&self, app: &str, from: &str, key: &str, now_ms: u64) -> bool {
        // stub: f17 (never seen)
        let _ = (app, from, key, now_ms);
        false
    }

    /// Keys held.
    pub fn len(&self) -> usize {
        // stub: f17
        0
    }

    pub fn is_empty(&self) -> bool { self.len() == 0 }
}
