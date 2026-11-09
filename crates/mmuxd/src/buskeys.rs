//! Idempotency keys on the serving daemon (harness/apps/CONTRACTS.md §6.4).
//!
//! ```text
//!  bus.deliver(request, key) ─► begin(app, from, key)
//!     Miss ──────► (key now in flight) run the handler ─► finish(…, result)
//!                  errors are not stored (a retry runs again), except PermissionDenied
//!     Hit(reply) ► stored reply, handler not run           (relay feed: data.dedup = true)
//!     InFlight ──► wait for the first run's result         (never two runs)
//!  signal(key) ─► seen_signal(app, from, key): true = drop (delivered once per KEY_TTL)
//!
//!  entries: (app, from, key) → InFlight(watch) | Done(result, at) | Signal(at)
//!  order:   insertion seq → key; past `max` the oldest finished entry goes;
//!           entries older than `ttl` are dropped from the front and on lookup
//! ```
//!
//! The registration in [`KeyCache::begin`] and the lookup are one critical
//! section, so of N concurrent deliveries with one key exactly one sees
//! `Miss`. A first run that never calls [`KeyCache::finish`] (cancelled)
//! must call [`KeyCache::abandon`] (the bus does it from a drop guard); its
//! waiters then see the channel close.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::Duration,
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    value::Value,
};
use tokio::sync::watch;

/// How long a key's reply is kept.
pub const KEY_TTL: Duration = Duration::from_secs(10 * 60);
/// Keys kept (oldest evicted).
pub const MAX_KEYS: usize = 16_384;

/// `(app, from, key)`.
pub type KeyId = (String, String, String);

/// What a first run produced (shared with the waiters).
pub type KeyResult = Result<Value, RpcError>;

/// What [`KeyCache::begin`] found.
#[derive(Debug)]
pub enum KeyLookup {
    /// Not seen: the key is now in flight; run the handler, then
    /// [`KeyCache::finish`] (or [`KeyCache::abandon`]).
    Miss,
    /// Already answered: return this, do not run the handler.
    Hit(KeyResult),
    /// Another delivery with this key is running: wait for its result
    /// (`Some` once it finishes; the sender closes if it was abandoned).
    InFlight(watch::Receiver<Option<KeyResult>>),
}

enum Slot {
    InFlight(watch::Sender<Option<KeyResult>>),
    Done { result: KeyResult, at_ms: u64 },
    Signal { at_ms: u64 },
}

struct Entry {
    seq: u64,
    slot: Slot,
}

#[derive(Default)]
struct Inner {
    map: HashMap<KeyId, Entry>,
    order: BTreeMap<u64, KeyId>,
    next: u64,
}

/// The serving daemon's key cache.
pub struct KeyCache {
    ttl_ms: u64,
    max: usize,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for KeyCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("KeyCache").field("ttl_ms", &self.ttl_ms).field("max", &self.max).field("len", &self.len()).finish() }
}

impl Default for KeyCache {
    fn default() -> Self { KeyCache::with_limits(KEY_TTL, MAX_KEYS) }
}

fn id(app: &str, from: &str, key: &str) -> KeyId { (app.to_owned(), from.to_owned(), key.to_owned()) }

impl Inner {
    fn expired(slot: &Slot, ttl_ms: u64, now_ms: u64) -> bool {
        match slot {
            Slot::InFlight(_) => false,
            Slot::Done { at_ms, .. } | Slot::Signal { at_ms } => at_ms.saturating_add(ttl_ms) <= now_ms,
        }
    }

    fn remove(&mut self, k: &KeyId) -> Option<Entry> {
        let e = self.map.remove(k)?;
        self.order.remove(&e.seq);
        Some(e)
    }

    fn insert(&mut self, k: KeyId, slot: Slot, ttl_ms: u64, max: usize, now_ms: u64) {
        self.remove(&k);
        // Expired entries at the front go first (insertion order ≈ age).
        while let Some((&seq, front)) = self.order.iter().next() {
            match self.map.get(front) {
                Some(e) if Self::expired(&e.slot, ttl_ms, now_ms) => {
                    let front = front.clone();
                    self.order.remove(&seq);
                    self.map.remove(&front);
                }
                Some(_) => break,
                None => {
                    self.order.remove(&seq);
                }
            }
        }
        // Over the cap: evict the oldest finished entries (never an in-flight one:
        // that would let a second run start).
        while self.map.len() >= max {
            let victim = self.order.iter().find(|(_, k)| !matches!(self.map.get(*k).map(|e| &e.slot), Some(Slot::InFlight(_)))).map(|(s, k)| (*s, k.clone()));
            let Some((seq, k)) = victim else { break };
            self.order.remove(&seq);
            self.map.remove(&k);
        }
        let seq = self.next;
        self.next += 1;
        self.order.insert(seq, k.clone());
        self.map.insert(k, Entry { seq, slot });
    }
}

impl KeyCache {
    pub fn new() -> KeyCache { KeyCache::default() }

    /// A cache with its own TTL and cap (tests; production uses [`KEY_TTL`], [`MAX_KEYS`]).
    pub fn with_limits(ttl: Duration, max: usize) -> KeyCache { KeyCache { ttl_ms: ttl.as_millis() as u64, max: max.max(1), inner: Mutex::new(Inner::default()) } }

    /// A request with `key` arrives at `now_ms`. On `Miss` the key is
    /// registered as in flight before this returns.
    pub fn begin(&self, app: &str, from: &str, key: &str, now_ms: u64) -> KeyLookup {
        let k = id(app, from, key);
        let mut g = self.inner.lock().unwrap();
        if let Some(e) = g.map.get(&k) {
            match &e.slot {
                Slot::InFlight(tx) => return KeyLookup::InFlight(tx.subscribe()),
                Slot::Done { result, .. } if !Inner::expired(&e.slot, self.ttl_ms, now_ms) => return KeyLookup::Hit(result.clone()),
                _ => {} // expired, or a signal's key: run
            }
        }
        let (tx, _) = watch::channel(None);
        g.insert(k, Slot::InFlight(tx), self.ttl_ms, self.max, now_ms);
        KeyLookup::Miss
    }

    /// The first run finished: wake waiters with `result`, then store it
    /// (errors other than `PermissionDenied` are not stored).
    pub fn finish(&self, app: &str, from: &str, key: &str, result: &KeyResult, now_ms: u64) {
        let k = id(app, from, key);
        let mut g = self.inner.lock().unwrap();
        let Some(e) = g.remove(&k) else { return };
        if let Slot::InFlight(tx) = &e.slot {
            tx.send_replace(Some(result.clone()));
        }
        let keep = match result {
            Ok(_) => true,
            Err(err) => err.code == ErrorCode::PermissionDenied,
        };
        if keep {
            g.insert(k, Slot::Done { result: result.clone(), at_ms: now_ms }, self.ttl_ms, self.max, now_ms);
        }
    }

    /// The first run was cancelled before [`Self::finish`]: forget the
    /// in-flight key (waiters see the channel close; a retry runs again).
    pub fn abandon(&self, app: &str, from: &str, key: &str) {
        let k = id(app, from, key);
        let mut g = self.inner.lock().unwrap();
        if matches!(g.map.get(&k).map(|e| &e.slot), Some(Slot::InFlight(_))) {
            g.remove(&k);
        }
    }

    /// A signal with `key`: `true` = already delivered within the TTL (drop
    /// it); `false` = first time (now remembered).
    pub fn seen_signal(&self, app: &str, from: &str, key: &str, now_ms: u64) -> bool {
        let k = id(app, from, key);
        let mut g = self.inner.lock().unwrap();
        if let Some(e) = g.map.get(&k) {
            if !Inner::expired(&e.slot, self.ttl_ms, now_ms) {
                return true;
            }
        }
        g.insert(k, Slot::Signal { at_ms: now_ms }, self.ttl_ms, self.max, now_ms);
        false
    }

    /// Keys held (in flight, answered, signals).
    pub fn len(&self) -> usize { self.inner.lock().unwrap().map.len() }

    pub fn is_empty(&self) -> bool { self.len() == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000;

    #[test]
    fn hit_after_finish_and_expiry_after_ttl() {
        let c = KeyCache::new();
        assert!(matches!(c.begin("a", "n", "k", T0), KeyLookup::Miss));
        c.finish("a", "n", "k", &Ok(Value::from(1)), T0);
        match c.begin("a", "n", "k", T0 + 1) {
            KeyLookup::Hit(Ok(v)) => assert_eq!(v, Value::from(1)),
            other => panic!("{other:?}"),
        }
        assert!(matches!(c.begin("b", "n", "k", T0), KeyLookup::Miss), "other app: own key space");
        assert!(matches!(c.begin("a", "m", "k", T0), KeyLookup::Miss), "other sender: own key space");
        let later = T0 + KEY_TTL.as_millis() as u64;
        assert!(matches!(c.begin("a", "n", "k", later), KeyLookup::Miss), "expired");
    }

    #[test]
    fn errors_are_not_cached_except_permission_denied() {
        let c = KeyCache::new();
        assert!(matches!(c.begin("a", "n", "k", T0), KeyLookup::Miss));
        c.finish("a", "n", "k", &Err(RpcError::new(ErrorCode::Timeout, "slow")), T0);
        assert!(matches!(c.begin("a", "n", "k", T0), KeyLookup::Miss), "a retry runs again");
        c.finish("a", "n", "k", &Err(RpcError::new(ErrorCode::PermissionDenied, "no")), T0);
        assert!(matches!(c.begin("a", "n", "k", T0), KeyLookup::Hit(Err(e)) if e.code == ErrorCode::PermissionDenied));
    }

    #[test]
    fn in_flight_waiters_get_the_first_result_or_a_close() {
        let c = KeyCache::new();
        assert!(matches!(c.begin("a", "n", "k", T0), KeyLookup::Miss));
        let KeyLookup::InFlight(rx) = c.begin("a", "n", "k", T0) else { panic!("in flight") };
        c.finish("a", "n", "k", &Ok(Value::from(2)), T0);
        assert_eq!(rx.borrow().clone().unwrap().unwrap(), Value::from(2));

        assert!(matches!(c.begin("a", "n", "x", T0), KeyLookup::Miss));
        let KeyLookup::InFlight(rx) = c.begin("a", "n", "x", T0) else { panic!("in flight") };
        c.abandon("a", "n", "x");
        assert!(rx.has_changed().is_err(), "sender dropped");
        assert!(matches!(c.begin("a", "n", "x", T0), KeyLookup::Miss));
    }

    #[test]
    fn cap_evicts_the_oldest_finished_never_in_flight() {
        let c = KeyCache::with_limits(KEY_TTL, 3);
        assert!(matches!(c.begin("a", "n", "inflight", T0), KeyLookup::Miss));
        for k in ["k1", "k2", "k3"] {
            assert!(matches!(c.begin("a", "n", k, T0), KeyLookup::Miss));
            c.finish("a", "n", k, &Ok(Value::Nil), T0);
        }
        assert_eq!(c.len(), 3);
        assert!(matches!(c.begin("a", "n", "inflight", T0), KeyLookup::InFlight(_)), "in-flight kept");
        assert!(matches!(c.begin("a", "n", "k3", T0), KeyLookup::Hit(_)), "newest kept");
        assert!(matches!(c.begin("a", "n", "k1", T0), KeyLookup::Miss), "oldest evicted");
    }

    #[test]
    fn signals_once_per_ttl() {
        let c = KeyCache::new();
        assert!(!c.seen_signal("a", "n", "s", T0));
        assert!(c.seen_signal("a", "n", "s", T0 + 5));
        assert!(!c.seen_signal("a", "n", "s", T0 + KEY_TTL.as_millis() as u64));
    }
}
