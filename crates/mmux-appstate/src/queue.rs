//! Durable queue with leases, heartbeats, ack/nack, expiry, dead letters and
//! idempotent put (CONTRACTS §8.2; bead f12). Every op one durable redb
//! transaction; lease clock = `now_ms` args (the hosting machine's clock).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Max items per claim.
pub const MAX_CLAIM: usize = 64;
pub const MIN_LEASE_MS: u64 = 1_000;
pub const MAX_LEASE_MS: u64 = 3_600_000;
pub const DEFAULT_LEASE_MS: u64 = 300_000;
/// `attempt > max_attempts` → dead.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;
/// Done items kept.
pub const KEEP_DONE: usize = 1000;
/// Same put key within this window → the same id.
pub const PUT_KEY_TTL_MS: u64 = 24 * 3_600_000;
/// Expiry sweep period on the hosting daemon.
pub const EXPIRE_EVERY_MS: u64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    #[default]
    Ready,
    Leased,
    Done,
    Dead,
}

/// `put{data, id?, priority?, not_before_ms?, key?}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueItem {
    pub data: Value,
    pub id: Option<String>,
    /// Higher first.
    pub priority: i32,
    pub not_before_ms: Option<u64>,
    /// Idempotency key.
    pub key: Option<String>,
}

/// One claimed item: `{id, data, lease, expires_ms, attempt}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Lease {
    pub id: String,
    pub data: Value,
    /// Lease id (ULID).
    pub lease: String,
    pub expires_ms: u64,
    /// Starts at 1.
    pub attempt: u32,
}

/// An item as listed (inspector rows).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemView {
    pub id: String,
    pub state: ItemState,
    pub data: Value,
    pub priority: i32,
    pub attempt: u32,
    pub not_before_ms: Option<u64>,
    pub lease: Option<String>,
    pub worker: Option<String>,
    pub expires_ms: Option<u64>,
    pub put_ms: u64,
    pub result: Option<Value>,
}

/// `stats → {ready, leased, done, dead}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueStats {
    pub ready: u64,
    pub leased: u64,
    pub done: u64,
    pub dead: u64,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum QueueError {
    /// Expired or unknown lease (reason `lease_lost`).
    #[error("lease lost")]
    LeaseLost,
    #[error("too large: {0}")]
    TooLarge(String),
    #[error("queue full")]
    Full,
    #[error("bad lease: {0}")]
    BadLease(String),
    #[error("invalid queue name: {0}")]
    InvalidName(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("db: {0}")]
    Db(String),
    #[error("not implemented ({0})")]
    NotImplemented(&'static str),
}

/// One named queue in an app's `state.redb`.
pub struct Queue {
    // stub: f12
    db: Arc<redb::Database>,
    name: String,
    max_attempts: u32,
}

impl Queue {
    pub fn open(db: Arc<redb::Database>, name: &str) -> Result<Queue, QueueError> {
        // stub: f12 (create tables)
        Ok(Queue { db, name: name.to_owned(), max_attempts: DEFAULT_MAX_ATTEMPTS })
    }

    pub fn name(&self) -> &str { &self.name }

    pub fn with_max_attempts(mut self, n: u32) -> Self {
        self.max_attempts = n;
        self
    }

    pub fn max_attempts(&self) -> u32 { self.max_attempts }

    /// → item id (same `key` within 24 h → the same id, no second item).
    pub fn put(&self, item: QueueItem, now_ms: u64) -> Result<String, QueueError> {
        // stub: f12
        let _ = (item, now_ms, &self.db);
        Err(QueueError::NotImplemented("f12"))
    }

    /// Lease up to `max` ready items (priority desc, `not_before`, put order).
    pub fn claim(&self, worker: &str, max: usize, lease_ms: u64, now_ms: u64) -> Result<Vec<Lease>, QueueError> {
        // stub: f12
        let _ = (worker, max, lease_ms, now_ms);
        Err(QueueError::NotImplemented("f12"))
    }

    /// → new `expires_ms`; expired/unknown → [`QueueError::LeaseLost`] (never revived).
    pub fn heartbeat(&self, lease: &str, lease_ms: Option<u64>, now_ms: u64) -> Result<u64, QueueError> {
        // stub: f12
        let _ = (lease, lease_ms, now_ms);
        Err(QueueError::NotImplemented("f12"))
    }

    pub fn ack(&self, lease: &str, result: Option<Value>, now_ms: u64) -> Result<(), QueueError> {
        // stub: f12
        let _ = (lease, result, now_ms);
        Err(QueueError::NotImplemented("f12"))
    }

    pub fn nack(&self, lease: &str, retry_in_ms: u64, now_ms: u64) -> Result<(), QueueError> {
        // stub: f12
        let _ = (lease, retry_in_ms, now_ms);
        Err(QueueError::NotImplemented("f12"))
    }

    /// Expired leases → ready (`attempt + 1`) or dead; → affected ids.
    pub fn expire(&self, now_ms: u64) -> Result<Vec<String>, QueueError> {
        // stub: f12
        let _ = now_ms;
        Err(QueueError::NotImplemented("f12"))
    }

    pub fn list(&self, state: Option<ItemState>, limit: usize) -> Result<Vec<ItemView>, QueueError> {
        // stub: f12
        let _ = (state, limit);
        Err(QueueError::NotImplemented("f12"))
    }

    pub fn stats(&self) -> Result<QueueStats, QueueError> {
        // stub: f12
        Err(QueueError::NotImplemented("f12"))
    }

    pub fn get(&self, id: &str) -> Result<Option<ItemView>, QueueError> {
        // stub: f12
        let _ = id;
        Err(QueueError::NotImplemented("f12"))
    }

    /// Dead → ready.
    pub fn requeue(&self, id: &str) -> Result<(), QueueError> {
        // stub: f12
        let _ = id;
        Err(QueueError::NotImplemented("f12"))
    }
}
