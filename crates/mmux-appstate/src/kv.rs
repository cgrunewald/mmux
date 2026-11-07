//! Per-app KV with revisions, compare-and-set, prefix listing and watch
//! (CONTRACTS §8.1; bead f11). Tables `kv_local` / `kv_fleet` in the app's
//! `state.redb`; every write one durable transaction; watch events after commit.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::KvScope;

/// Max key bytes.
pub const MAX_KEY: usize = 256;
/// Max value bytes (JSON).
pub const MAX_VALUE: usize = 64 * 1024;
/// Max keys per scope.
pub const MAX_KEYS: u64 = 100_000;
/// Max `list` page.
pub const MAX_LIST: usize = 500;
/// Watch channel capacity (a lagging watcher gets `Lagged` and must re-list).
pub const WATCH_CAP: usize = 1024;

/// One stored key.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KvEntry {
    pub key: String,
    pub value: Value,
    /// Per key, starts at 1.
    pub rev: u64,
    pub updated_ms: u64,
}

/// A committed change (`value: None` = deleted).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KvEvent {
    pub key: String,
    pub rev: u64,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum KvError {
    /// `if_rev` mismatch (reason `conflict`, `data.have`).
    #[error("conflict: have rev {have}")]
    Conflict { have: u64 },
    #[error("too large: {0}")]
    TooLarge(String),
    #[error("too many keys")]
    TooMany,
    #[error("invalid key: {0}")]
    InvalidKey(String),
    #[error("db: {0}")]
    Db(String),
    #[error("not implemented ({0})")]
    NotImplemented(&'static str),
}

/// One KV scope of one app.
pub struct KvStore {
    // stub: f11
    db: Arc<redb::Database>,
    scope: KvScope,
    events: broadcast::Sender<KvEvent>,
}

impl KvStore {
    pub fn new(db: Arc<redb::Database>, scope: KvScope) -> KvStore {
        let (events, _) = broadcast::channel(WATCH_CAP);
        KvStore { db, scope, events }
    }

    pub fn scope(&self) -> KvScope { self.scope }

    pub fn get(&self, key: &str) -> Result<Option<KvEntry>, KvError> {
        // stub: f11
        let _ = (key, &self.db);
        Err(KvError::NotImplemented("f11"))
    }

    /// `if_rev`: `Some(0)` = must not exist, `Some(n)` = must equal. → new rev.
    pub fn put(&self, key: &str, value: &Value, if_rev: Option<u64>, now_ms: u64) -> Result<u64, KvError> {
        // stub: f11
        let _ = (key, value, if_rev, now_ms);
        Err(KvError::NotImplemented("f11"))
    }

    /// → whether the key existed.
    pub fn delete(&self, key: &str, if_rev: Option<u64>) -> Result<bool, KvError> {
        // stub: f11
        let _ = (key, if_rev);
        Err(KvError::NotImplemented("f11"))
    }

    /// Keys with `prefix`, after `after`, in order, ≤ `limit` (≤ [`MAX_LIST`]).
    pub fn list(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<KvEntry>, KvError> {
        // stub: f11
        let _ = (prefix, after, limit);
        Err(KvError::NotImplemented("f11"))
    }

    /// Committed changes (callers filter by `prefix`).
    pub fn watch(&self, prefix: &str) -> broadcast::Receiver<KvEvent> {
        // stub: f11 (prefix filter)
        let _ = prefix;
        self.events.subscribe()
    }

    pub fn len(&self) -> Result<u64, KvError> {
        // stub: f11
        Err(KvError::NotImplemented("f11"))
    }

    pub fn is_empty(&self) -> Result<bool, KvError> { self.len().map(|n| n == 0) }
}
