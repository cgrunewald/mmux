//! Per-app KV with revisions, compare-and-set, prefix listing and watch
//! (CONTRACTS §8.1; bead f11). Tables `kv_local` / `kv_fleet` in the app's
//! `state.redb`; every write one durable transaction; watch events after commit.
//!
//! # Storage
//!
//! One redb table per scope, `&str` key → `[rev: u64 BE][updated_ms: u64 BE][JSON bytes]`.
//! `rev` is per key and starts at 1; a deleted key that is put again starts at 1 again.
//!
//! # Concurrency
//!
//! Every write ([`KvStore::put`], [`KvStore::delete`]) is one redb write transaction with
//! the default durability (fsync before `commit` returns). redb admits one write transaction
//! at a time, so concurrent writers are serialized by redb itself: there is no extra lock
//! around the transaction. Reads use read transactions and never wait for a writer (they see
//! the last committed state). All methods are blocking (a durable commit is ~5 ms); async
//! callers run them on `spawn_blocking`.
//!
//! # Watch
//!
//! [`KvStore::watch`] returns a bounded [`broadcast::Receiver`] ([`WATCH_CAP`]) that sees every
//! committed change to keys starting with its prefix, in commit order, and nothing from a write
//! that did not commit (an `if_rev` conflict, a limit, a failed commit). Events are sent only
//! after the commit returned. A watcher that falls more than [`WATCH_CAP`] events behind gets
//! [`broadcast::error::RecvError::Lagged`]: it lost events and must re-read the state with
//! [`KvStore::list`] (then keep receiving; later events still arrive in order).
//!
//! Commit order is kept without a lock around the write: each transaction takes a sequence
//! number while it still holds redb's write slot (so numbers follow commit order) and the
//! emitter releases events strictly by that number. A transaction that took a number and then
//! did not commit releases the number with no event.

use std::{
    collections::BTreeMap,
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, TableError};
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

const LOCAL: TableDefinition<&str, &[u8]> = TableDefinition::new("kv_local");
const FLEET: TableDefinition<&str, &[u8]> = TableDefinition::new("kv_fleet");
const HEADER: usize = 16;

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

/// A committed change (`value: None` = deleted; `rev` is then the rev the key had).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KvEvent {
    pub key: String,
    pub rev: u64,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum KvError {
    /// `if_rev` mismatch (reason `conflict`, `data.have`; `have` = 0 when the key is absent).
    #[error("conflict: have rev {have}")]
    Conflict { have: u64 },
    /// Key > [`MAX_KEY`] bytes or value > [`MAX_VALUE`] bytes of JSON (reason `too_large`).
    #[error("too large: {0}")]
    TooLarge(String),
    /// The scope already holds [`MAX_KEYS`] keys and the put would add one.
    #[error("too many keys")]
    TooMany,
    /// Empty key.
    #[error("invalid key: {0}")]
    InvalidKey(String),
    #[error("db: {0}")]
    Db(String),
    #[error("not implemented ({0})")]
    NotImplemented(&'static str),
}

fn db_err(e: impl std::fmt::Display) -> KvError {
    KvError::Db(e.to_string())
}

/// Releases events in commit (sequence) order to the watchers whose prefix matches.
struct Emitter {
    next: u64,
    pending: BTreeMap<u64, Option<KvEvent>>,
    watchers: Vec<(String, broadcast::Sender<KvEvent>)>,
}

impl Emitter {
    fn release(&mut self, seq: u64, ev: Option<KvEvent>) {
        self.pending.insert(seq, ev);
        while let Some(ev) = self.pending.remove(&self.next) {
            self.next += 1;
            let Some(ev) = ev else { continue };
            self.watchers.retain(|(_, tx)| tx.receiver_count() > 0);
            for (prefix, tx) in &self.watchers {
                if ev.key.starts_with(prefix.as_str()) {
                    let _ = tx.send(ev.clone());
                }
            }
        }
    }
}

/// One KV scope of one app.
pub struct KvStore {
    db: Arc<redb::Database>,
    scope: KvScope,
    seq: AtomicU64,
    emitter: Mutex<Emitter>,
}

fn encode(rev: u64, updated_ms: u64, json: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(HEADER + json.len());
    b.extend_from_slice(&rev.to_be_bytes());
    b.extend_from_slice(&updated_ms.to_be_bytes());
    b.extend_from_slice(json);
    b
}

fn decode(key: &str, b: &[u8]) -> Result<KvEntry, KvError> {
    if b.len() < HEADER {
        return Err(KvError::Db(format!("corrupt entry {key:?}")));
    }
    let rev = u64::from_be_bytes(b[..8].try_into().expect("8 bytes"));
    let updated_ms = u64::from_be_bytes(b[8..HEADER].try_into().expect("8 bytes"));
    let value = serde_json::from_slice(&b[HEADER..]).map_err(db_err)?;
    Ok(KvEntry {
        key: key.to_owned(),
        value,
        rev,
        updated_ms,
    })
}

fn rev_of(b: &[u8]) -> u64 {
    b.get(..8)
        .map_or(0, |r| u64::from_be_bytes(r.try_into().expect("8 bytes")))
}

fn check_key(key: &str) -> Result<(), KvError> {
    if key.is_empty() {
        return Err(KvError::InvalidKey("empty".into()));
    }
    if key.len() > MAX_KEY {
        return Err(KvError::TooLarge(format!(
            "key {} bytes > {MAX_KEY}",
            key.len()
        )));
    }
    Ok(())
}

fn check_rev(if_rev: Option<u64>, have: u64) -> Result<(), KvError> {
    match if_rev {
        Some(want) if want != have => Err(KvError::Conflict { have }),
        _ => Ok(()),
    }
}

impl KvStore {
    pub fn new(db: Arc<redb::Database>, scope: KvScope) -> KvStore {
        KvStore {
            db,
            scope,
            seq: AtomicU64::new(0),
            emitter: Mutex::new(Emitter {
                next: 0,
                pending: BTreeMap::new(),
                watchers: Vec::new(),
            }),
        }
    }

    pub fn scope(&self) -> KvScope {
        self.scope
    }

    fn table(&self) -> TableDefinition<'static, &'static str, &'static [u8]> {
        match self.scope {
            KvScope::Local => LOCAL,
            KvScope::Fleet => FLEET,
        }
    }

    /// Runs `f` on a read snapshot of the table; a table never written reads as empty.
    fn read<T>(
        &self,
        empty: T,
        f: impl FnOnce(&redb::ReadOnlyTable<&str, &[u8]>) -> Result<T, KvError>,
    ) -> Result<T, KvError> {
        let r = self.db.begin_read().map_err(db_err)?;
        match r.open_table(self.table()) {
            Ok(t) => f(&t),
            Err(TableError::TableDoesNotExist(_)) => Ok(empty),
            Err(e) => Err(db_err(e)),
        }
    }

    /// One write transaction: `f` checks and mutates the table and returns the result plus the
    /// event to emit. An `Err` from `f` aborts (nothing written, nothing emitted).
    fn write<T>(
        &self,
        f: impl FnOnce(&mut redb::Table<&str, &[u8]>) -> Result<(T, Option<KvEvent>), KvError>,
    ) -> Result<T, KvError> {
        let w = self.db.begin_write().map_err(db_err)?;
        let out = {
            let mut t = w.open_table(self.table()).map_err(db_err)?;
            f(&mut t)
        };
        let (res, ev) = match out {
            Ok(v) => v,
            Err(e) => {
                let _ = w.abort();
                return Err(e);
            }
        };
        if ev.is_none() {
            // Nothing changed (delete of an absent key): no commit needed.
            let _ = w.abort();
            return Ok(res);
        }
        // Taken while redb's write slot is held, so seq order = commit order.
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let committed = w.commit().map_err(db_err);
        let mut em = self.emitter.lock().unwrap_or_else(|p| p.into_inner());
        match committed {
            Ok(()) => {
                em.release(seq, ev);
                Ok(res)
            }
            Err(e) => {
                em.release(seq, None);
                Err(e)
            }
        }
    }

    pub fn get(&self, key: &str) -> Result<Option<KvEntry>, KvError> {
        self.read(None, |t| match t.get(key).map_err(db_err)? {
            Some(v) => decode(key, v.value()).map(Some),
            None => Ok(None),
        })
    }

    /// `if_rev`: `Some(0)` = must not exist, `Some(n)` = must equal. → new rev.
    pub fn put(
        &self,
        key: &str,
        value: &Value,
        if_rev: Option<u64>,
        now_ms: u64,
    ) -> Result<u64, KvError> {
        check_key(key)?;
        let json = serde_json::to_vec(value).map_err(db_err)?;
        if json.len() > MAX_VALUE {
            return Err(KvError::TooLarge(format!(
                "value {} bytes > {MAX_VALUE}",
                json.len()
            )));
        }
        self.write(|t| {
            let have = t.get(key).map_err(db_err)?.map_or(0, |v| rev_of(v.value()));
            let rev = have + 1;
            let ev = KvEvent {
                key: key.to_owned(),
                rev,
                value: Some(value.clone()),
            };
            check_rev(if_rev, have)?;
            if have == 0 && t.len().map_err(db_err)? >= MAX_KEYS {
                return Err(KvError::TooMany);
            }
            t.insert(key, encode(rev, now_ms, &json).as_slice())
                .map_err(db_err)?;
            Ok((rev, Some(ev)))
        })
    }

    /// `if_rev` as in [`put`](Self::put) (`Some(0)` succeeds only when the key is absent, as a
    /// no-op). → whether the key existed.
    pub fn delete(&self, key: &str, if_rev: Option<u64>) -> Result<bool, KvError> {
        check_key(key)?;
        self.write(|t| {
            let have = t.get(key).map_err(db_err)?.map_or(0, |v| rev_of(v.value()));
            check_rev(if_rev, have)?;
            if have == 0 {
                return Ok((false, None));
            }
            t.remove(key).map_err(db_err)?;
            Ok((
                true,
                Some(KvEvent {
                    key: key.to_owned(),
                    rev: have,
                    value: None,
                }),
            ))
        })
    }

    /// Keys with `prefix`, after `after`, in order, ≤ `limit` (clamped to [`MAX_LIST`]).
    /// Page with `after` = the last key of the previous page.
    pub fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KvEntry>, KvError> {
        let limit = limit.min(MAX_LIST);
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.read(Vec::new(), |t| {
            let lower = match after {
                Some(a) if a >= prefix => Bound::Excluded(a),
                _ => Bound::Included(prefix),
            };
            let mut out = Vec::new();
            for item in t.range((lower, Bound::<&str>::Unbounded)).map_err(db_err)? {
                let (k, v) = item.map_err(db_err)?;
                let k = k.value();
                if !k.starts_with(prefix) {
                    break;
                }
                out.push(decode(k, v.value())?);
                if out.len() == limit {
                    break;
                }
            }
            Ok(out)
        })
    }

    /// Committed changes to keys starting with `prefix`, in commit order, from now on.
    /// On `Lagged` the watcher lost events and must re-[`list`](Self::list).
    pub fn watch(&self, prefix: &str) -> broadcast::Receiver<KvEvent> {
        let (tx, rx) = broadcast::channel(WATCH_CAP);
        let mut em = self.emitter.lock().unwrap_or_else(|p| p.into_inner());
        em.watchers.retain(|(_, tx)| tx.receiver_count() > 0);
        em.watchers.push((prefix.to_owned(), tx));
        rx
    }

    pub fn len(&self) -> Result<u64, KvError> {
        self.read(0, |t| t.len().map_err(db_err))
    }

    pub fn is_empty(&self) -> Result<bool, KvError> {
        self.len().map(|n| n == 0)
    }
}
