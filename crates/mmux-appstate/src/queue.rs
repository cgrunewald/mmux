//! Durable queue with leases, heartbeats, ack/nack, expiry, dead letters and
//! idempotent put (CONTRACTS §8.2; bead f12). Every op one durable redb
//! transaction; lease clock = `now_ms` args (the hosting machine's clock).
//!
//! Tables per queue (`queue/<name>/…` in the app's `state.redb`):
//!
//! | table | key → value | what |
//! | --- | --- | --- |
//! | `items` | id → JSON record | every item not yet trimmed |
//! | `ready` | (prio desc, not_before, seq) → id | claim order |
//! | `leases` | lease → id | live (or expired, not yet swept) leases |
//! | `exp` | (expires_ms, lease) → id | expiry sweep order |
//! | `done` | done seq → id | newest [`KEEP_DONE`] kept |
//! | `dead` | dead seq → id | dead letters |
//! | `keys` | put key → (id, put_ms) | idempotent put, [`PUT_KEY_TTL_MS`] |
//! | `keytime` | (put_ms, key) → key | key pruning order |
//! | `meta` | name → u64 | counters |
//!
//! Claims are exclusive: a claim and every lease transition run in one redb
//! write transaction (writers are serialized), and an item is in exactly one of
//! `ready` / `leases` / `done` / `dead`. A lease is valid while
//! `now_ms < expires_ms`; past that it is lost for good, whether or not the
//! sweep ([`Queue::expire`], also run lazily at the start of every claim) has
//! returned the item to ready yet.

use std::sync::Arc;

use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, WriteTransaction};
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
/// Max JSON size of an item's `data` (and of an ack `result`).
pub const MAX_DATA: usize = 64 * 1024;
/// Max bytes of an explicit item id or a put key.
pub const MAX_ID: usize = 256;
/// Max live items (ready + leased + dead) per queue; past it put → [`QueueError::Full`].
pub const MAX_ITEMS: u64 = 100_000;
/// Keys pruned per put (bounds the work of one put).
const PRUNE_KEYS: usize = 64;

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

macro_rules! db_err {
    ($($t:ty),*) => {$(
        impl From<$t> for QueueError {
            fn from(e: $t) -> Self { QueueError::Db(e.to_string()) }
        }
    )*};
}
db_err!(redb::Error, redb::TransactionError, redb::TableError, redb::StorageError, redb::CommitError);

impl From<serde_json::Error> for QueueError {
    fn from(e: serde_json::Error) -> Self { QueueError::Db(format!("record: {e}")) }
}

/// The stored item.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Rec {
    id: String,
    state: ItemState,
    data: Value,
    priority: i32,
    not_before_ms: Option<u64>,
    /// Put order.
    seq: u64,
    put_ms: u64,
    attempt: u32,
    lease: Option<String>,
    worker: Option<String>,
    expires_ms: Option<u64>,
    /// The lease length of the current lease (heartbeat default).
    lease_ms: Option<u64>,
    result: Option<Value>,
    /// Position in `done` / `dead`.
    slot: u64,
}

impl Rec {
    fn view(self) -> ItemView {
        ItemView {
            id: self.id,
            state: self.state,
            data: self.data,
            priority: self.priority,
            attempt: self.attempt,
            not_before_ms: self.not_before_ms,
            lease: self.lease,
            worker: self.worker,
            expires_ms: self.expires_ms,
            put_ms: self.put_ms,
            result: self.result,
        }
    }

    fn ready_key(&self) -> [u8; 20] {
        let mut k = [0u8; 20];
        // Priority descending: flip the sign bit (ascending as u32), then invert.
        k[..4].copy_from_slice(&(!((self.priority as u32) ^ 0x8000_0000)).to_be_bytes());
        k[4..12].copy_from_slice(&self.not_before_ms.unwrap_or(0).to_be_bytes());
        k[12..].copy_from_slice(&self.seq.to_be_bytes());
        k
    }

    fn clear_lease(&mut self) {
        self.lease = None;
        self.worker = None;
        self.expires_ms = None;
        self.lease_ms = None;
    }
}

fn exp_key(expires_ms: u64, lease: &str) -> Vec<u8> {
    let mut k = expires_ms.to_be_bytes().to_vec();
    k.extend_from_slice(lease.as_bytes());
    k
}

fn ready_nb(key: &[u8]) -> u64 { u64::from_be_bytes(key[4..12].try_into().expect("ready key is 20 bytes")) }

fn check_lease_ms(lease_ms: u64) -> Result<(), QueueError> {
    if (MIN_LEASE_MS..=MAX_LEASE_MS).contains(&lease_ms) {
        Ok(())
    } else {
        Err(QueueError::BadLease(format!("lease_ms {lease_ms} outside {MIN_LEASE_MS}..={MAX_LEASE_MS}")))
    }
}

fn check_size(what: &str, v: &Value) -> Result<(), QueueError> {
    let n = serde_json::to_vec(v)?.len();
    if n > MAX_DATA {
        return Err(QueueError::TooLarge(format!("{what} is {n} bytes (max {MAX_DATA})")));
    }
    Ok(())
}

/// Table names of one queue.
struct Names {
    items: String,
    ready: String,
    leases: String,
    exp: String,
    done: String,
    dead: String,
    keys: String,
    keytime: String,
    meta: String,
}

impl Names {
    fn new(q: &str) -> Names {
        let t = |s: &str| format!("queue/{q}/{s}");
        Names {
            items: t("items"),
            ready: t("ready"),
            leases: t("leases"),
            exp: t("exp"),
            done: t("done"),
            dead: t("dead"),
            keys: t("keys"),
            keytime: t("keytime"),
            meta: t("meta"),
        }
    }
    fn items(&self) -> TableDefinition<'_, &'static str, &'static [u8]> { TableDefinition::new(&self.items) }
    fn ready(&self) -> TableDefinition<'_, &'static [u8], &'static str> { TableDefinition::new(&self.ready) }
    fn leases(&self) -> TableDefinition<'_, &'static str, &'static str> { TableDefinition::new(&self.leases) }
    fn exp(&self) -> TableDefinition<'_, &'static [u8], &'static str> { TableDefinition::new(&self.exp) }
    fn done(&self) -> TableDefinition<'_, u64, &'static str> { TableDefinition::new(&self.done) }
    fn dead(&self) -> TableDefinition<'_, u64, &'static str> { TableDefinition::new(&self.dead) }
    fn keys(&self) -> TableDefinition<'_, &'static str, &'static [u8]> { TableDefinition::new(&self.keys) }
    fn keytime(&self) -> TableDefinition<'_, &'static [u8], &'static str> { TableDefinition::new(&self.keytime) }
    fn meta(&self) -> TableDefinition<'_, &'static str, u64> { TableDefinition::new(&self.meta) }
}

#[derive(Serialize, Deserialize)]
struct KeyRec {
    id: String,
    put_ms: u64,
}

/// The open tables of one write transaction.
struct W<'t> {
    items: redb::Table<'t, &'static str, &'static [u8]>,
    ready: redb::Table<'t, &'static [u8], &'static str>,
    leases: redb::Table<'t, &'static str, &'static str>,
    exp: redb::Table<'t, &'static [u8], &'static str>,
    done: redb::Table<'t, u64, &'static str>,
    dead: redb::Table<'t, u64, &'static str>,
    keys: redb::Table<'t, &'static str, &'static [u8]>,
    keytime: redb::Table<'t, &'static [u8], &'static str>,
    meta: redb::Table<'t, &'static str, u64>,
}

impl<'t> W<'t> {
    fn open(tx: &'t WriteTransaction, n: &Names) -> Result<W<'t>, QueueError> {
        Ok(W {
            items: tx.open_table(n.items())?,
            ready: tx.open_table(n.ready())?,
            leases: tx.open_table(n.leases())?,
            exp: tx.open_table(n.exp())?,
            done: tx.open_table(n.done())?,
            dead: tx.open_table(n.dead())?,
            keys: tx.open_table(n.keys())?,
            keytime: tx.open_table(n.keytime())?,
            meta: tx.open_table(n.meta())?,
        })
    }

    fn rec(&self, id: &str) -> Result<Option<Rec>, QueueError> {
        match self.items.get(id)? {
            Some(v) => Ok(Some(serde_json::from_slice(v.value())?)),
            None => Ok(None),
        }
    }

    fn save(&mut self, r: &Rec) -> Result<(), QueueError> {
        let bytes = serde_json::to_vec(r)?;
        self.items.insert(r.id.as_str(), bytes.as_slice())?;
        Ok(())
    }

    fn next(&mut self, counter: &str) -> Result<u64, QueueError> {
        let n = self.meta.get(counter)?.map(|v| v.value()).unwrap_or(0) + 1;
        self.meta.insert(counter, n)?;
        Ok(n)
    }

    /// The live lease `lease` at `now_ms`, removed from the lease indexes.
    /// Expired (`now_ms >= expires_ms`) or unknown → `LeaseLost`.
    fn take_lease(&mut self, lease: &str, now_ms: u64) -> Result<Rec, QueueError> {
        let r = self.live_lease(lease, now_ms)?;
        self.leases.remove(lease)?;
        self.exp.remove(exp_key(r.expires_ms.unwrap_or(0), lease).as_slice())?;
        Ok(r)
    }

    fn live_lease(&self, lease: &str, now_ms: u64) -> Result<Rec, QueueError> {
        let Some(id) = self.leases.get(lease)?.map(|v| v.value().to_owned()) else {
            return Err(QueueError::LeaseLost);
        };
        let r = self.rec(&id)?.ok_or(QueueError::LeaseLost)?;
        if r.state != ItemState::Leased || r.lease.as_deref() != Some(lease) {
            return Err(QueueError::LeaseLost);
        }
        // An expired lease is lost even before the sweep returns the item.
        if now_ms >= r.expires_ms.unwrap_or(0) {
            return Err(QueueError::LeaseLost);
        }
        Ok(r)
    }

    /// A failed attempt (expiry or nack): back to ready with `attempt + 1`,
    /// or dead past `max_attempts`.
    fn fail(&mut self, mut r: Rec, max_attempts: u32, not_before_ms: Option<u64>) -> Result<(), QueueError> {
        r.clear_lease();
        r.attempt += 1;
        if r.attempt > max_attempts {
            r.state = ItemState::Dead;
            r.slot = self.next("dead_seq")?;
            self.dead.insert(r.slot, r.id.as_str())?;
        } else {
            r.state = ItemState::Ready;
            r.not_before_ms = not_before_ms;
            self.ready.insert(r.ready_key().as_slice(), r.id.as_str())?;
        }
        self.save(&r)
    }

    fn expire(&mut self, now_ms: u64, max_attempts: u32) -> Result<Vec<String>, QueueError> {
        // Expired iff expires_ms <= now_ms: every key below (now_ms + 1, "").
        let end = now_ms.saturating_add(1).to_be_bytes();
        let mut gone = Vec::new();
        for e in self.exp.range(..end.as_slice())? {
            let (k, v) = e?;
            gone.push((k.value().to_vec(), v.value().to_owned()));
        }
        let mut ids = Vec::with_capacity(gone.len());
        for (k, id) in gone {
            self.exp.remove(k.as_slice())?;
            let lease = std::str::from_utf8(&k[8..]).map_err(|e| QueueError::Db(e.to_string()))?;
            self.leases.remove(lease)?;
            let Some(r) = self.rec(&id)? else { continue };
            let nb = r.not_before_ms;
            self.fail(r, max_attempts, nb)?;
            ids.push(id);
        }
        Ok(ids)
    }

    /// Drop put keys older than the TTL (a bounded number per call).
    fn prune_keys(&mut self, now_ms: u64) -> Result<(), QueueError> {
        let Some(cut) = now_ms.checked_sub(PUT_KEY_TTL_MS) else { return Ok(()) };
        let end = cut.saturating_add(1).to_be_bytes();
        let mut old = Vec::new();
        for e in self.keytime.range(..end.as_slice())?.take(PRUNE_KEYS) {
            let (k, v) = e?;
            old.push((k.value().to_vec(), v.value().to_owned()));
        }
        for (tk, key) in old {
            self.keytime.remove(tk.as_slice())?;
            let stale = match self.keys.get(key.as_str())? {
                Some(v) => serde_json::from_slice::<KeyRec>(v.value())?.put_ms <= cut,
                None => false,
            };
            if stale {
                self.keys.remove(key.as_str())?;
            }
        }
        Ok(())
    }
}

/// One named queue in an app's `state.redb`.
pub struct Queue {
    db: Arc<redb::Database>,
    name: String,
    names: Names,
    max_attempts: u32,
    max_items: u64,
}

impl Queue {
    /// Open (creating its tables) the queue `name` in `db`.
    pub fn open(db: Arc<redb::Database>, name: &str) -> Result<Queue, QueueError> {
        let q = Queue { db, name: name.to_owned(), names: Names::new(name), max_attempts: DEFAULT_MAX_ATTEMPTS, max_items: MAX_ITEMS };
        q.write(|_| Ok(()))?;
        Ok(q)
    }

    pub fn name(&self) -> &str { &self.name }

    /// Attempts allowed before an item goes dead (the queue's configuration;
    /// not stored).
    pub fn with_max_attempts(mut self, n: u32) -> Self {
        self.max_attempts = n;
        self
    }

    pub fn max_attempts(&self) -> u32 { self.max_attempts }

    /// Live items (ready + leased + dead) allowed before put → [`QueueError::Full`]
    /// (default [`MAX_ITEMS`]; capped at it).
    pub fn with_max_items(mut self, n: u64) -> Self {
        self.max_items = n.min(MAX_ITEMS);
        self
    }

    /// One durable write transaction; committed only when `f` succeeds.
    fn write<T>(&self, f: impl FnOnce(&mut W<'_>) -> Result<T, QueueError>) -> Result<T, QueueError> {
        let tx = self.db.begin_write()?;
        let out = {
            let mut w = W::open(&tx, &self.names)?;
            f(&mut w)
        };
        match out {
            Ok(v) => {
                tx.commit()?;
                Ok(v)
            }
            Err(e) => {
                tx.abort()?;
                Err(e)
            }
        }
    }

    /// → item id (same `key` within 24 h → the same id, no second item; an
    /// explicit `id` that already exists → that id, no second item).
    pub fn put(&self, item: QueueItem, now_ms: u64) -> Result<String, QueueError> {
        check_size("data", &item.data)?;
        if let Some(id) = &item.id {
            if id.is_empty() || id.len() > MAX_ID {
                return Err(QueueError::TooLarge(format!("id must be 1..={MAX_ID} bytes")));
            }
        }
        if let Some(key) = &item.key {
            if key.is_empty() || key.len() > MAX_ID {
                return Err(QueueError::TooLarge(format!("key must be 1..={MAX_ID} bytes")));
            }
        }
        let max_items = self.max_items;
        self.write(|w| {
            w.prune_keys(now_ms)?;
            if let Some(key) = &item.key {
                if let Some(v) = w.keys.get(key.as_str())? {
                    let k: KeyRec = serde_json::from_slice(v.value())?;
                    if now_ms.saturating_sub(k.put_ms) < PUT_KEY_TTL_MS {
                        return Ok(k.id);
                    }
                }
            }
            let id = item.id.clone().unwrap_or_else(|| ulid::Ulid::new().to_string());
            if w.items.get(id.as_str())?.is_none() {
                if w.ready.len()? + w.leases.len()? + w.dead.len()? >= max_items {
                    return Err(QueueError::Full);
                }
                let r = Rec {
                    id: id.clone(),
                    state: ItemState::Ready,
                    data: item.data,
                    priority: item.priority,
                    not_before_ms: item.not_before_ms,
                    seq: w.next("seq")?,
                    put_ms: now_ms,
                    attempt: 1,
                    ..Default::default()
                };
                w.ready.insert(r.ready_key().as_slice(), r.id.as_str())?;
                w.save(&r)?;
            }
            if let Some(key) = &item.key {
                let kr = serde_json::to_vec(&KeyRec { id: id.clone(), put_ms: now_ms })?;
                w.keys.insert(key.as_str(), kr.as_slice())?;
                let mut tk = now_ms.to_be_bytes().to_vec();
                tk.extend_from_slice(key.as_bytes());
                w.keytime.insert(tk.as_slice(), key.as_str())?;
            }
            Ok(id)
        })
    }

    /// Lease up to `max` ready items (priority desc, `not_before`, put order),
    /// skipping items with `not_before_ms > now_ms`. Expired leases are swept
    /// first, in the same transaction.
    pub fn claim(&self, worker: &str, max: usize, lease_ms: u64, now_ms: u64) -> Result<Vec<Lease>, QueueError> {
        check_lease_ms(lease_ms)?;
        if max > MAX_CLAIM {
            return Err(QueueError::TooLarge(format!("claim max {max} > {MAX_CLAIM}")));
        }
        if max == 0 {
            return Ok(Vec::new());
        }
        let max_attempts = self.max_attempts;
        self.write(|w| {
            w.expire(now_ms, max_attempts)?;
            let mut picked = Vec::new();
            for e in w.ready.iter()? {
                let (k, v) = e?;
                if ready_nb(k.value()) > now_ms {
                    continue;
                }
                picked.push((k.value().to_vec(), v.value().to_owned()));
                if picked.len() == max {
                    break;
                }
            }
            let expires_ms = now_ms + lease_ms;
            let mut out = Vec::with_capacity(picked.len());
            for (k, id) in picked {
                w.ready.remove(k.as_slice())?;
                let mut r = w.rec(&id)?.ok_or_else(|| QueueError::Db(format!("ready index names missing item {id}")))?;
                let lease = ulid::Ulid::new().to_string();
                r.state = ItemState::Leased;
                r.lease = Some(lease.clone());
                r.worker = Some(worker.to_owned());
                r.expires_ms = Some(expires_ms);
                r.lease_ms = Some(lease_ms);
                w.leases.insert(lease.as_str(), id.as_str())?;
                w.exp.insert(exp_key(expires_ms, &lease).as_slice(), id.as_str())?;
                w.save(&r)?;
                out.push(Lease { id, data: r.data, lease, expires_ms, attempt: r.attempt });
            }
            Ok(out)
        })
    }

    /// → new `expires_ms` (`now_ms + lease_ms`, default the lease's own
    /// length); expired/unknown → [`QueueError::LeaseLost`] (never revived).
    pub fn heartbeat(&self, lease: &str, lease_ms: Option<u64>, now_ms: u64) -> Result<u64, QueueError> {
        if let Some(ms) = lease_ms {
            check_lease_ms(ms)?;
        }
        self.write(|w| {
            let mut r = w.take_lease(lease, now_ms)?;
            let ms = lease_ms.or(r.lease_ms).unwrap_or(DEFAULT_LEASE_MS);
            let expires_ms = now_ms + ms;
            r.expires_ms = Some(expires_ms);
            r.lease_ms = Some(ms);
            w.leases.insert(lease, r.id.as_str())?;
            w.exp.insert(exp_key(expires_ms, lease).as_slice(), r.id.as_str())?;
            w.save(&r)?;
            Ok(expires_ms)
        })
    }

    /// Lease → done (with `result`); the newest [`KEEP_DONE`] done items are kept.
    pub fn ack(&self, lease: &str, result: Option<Value>, now_ms: u64) -> Result<(), QueueError> {
        if let Some(v) = &result {
            check_size("result", v)?;
        }
        self.write(|w| {
            let mut r = w.take_lease(lease, now_ms)?;
            r.clear_lease();
            r.state = ItemState::Done;
            r.result = result;
            r.slot = w.next("done_seq")?;
            w.done.insert(r.slot, r.id.as_str())?;
            w.save(&r)?;
            while w.done.len()? > KEEP_DONE as u64 {
                let Some((_, id)) = w.done.pop_first()?.map(|(k, v)| (k.value(), v.value().to_owned())) else { break };
                w.items.remove(id.as_str())?;
            }
            Ok(())
        })
    }

    /// Give the lease back as a failed attempt: ready again (`attempt + 1`,
    /// not before `now_ms + retry_in_ms`), or dead past `max_attempts`.
    pub fn nack(&self, lease: &str, retry_in_ms: u64, now_ms: u64) -> Result<(), QueueError> {
        let max_attempts = self.max_attempts;
        self.write(|w| {
            let r = w.take_lease(lease, now_ms)?;
            let nb = if retry_in_ms > 0 { Some(now_ms + retry_in_ms) } else { r.not_before_ms };
            w.fail(r, max_attempts, nb)
        })
    }

    /// Expired leases (`expires_ms <= now_ms`) → ready (`attempt + 1`) or
    /// dead; → affected ids.
    pub fn expire(&self, now_ms: u64) -> Result<Vec<String>, QueueError> {
        let max_attempts = self.max_attempts;
        self.write(|w| w.expire(now_ms, max_attempts))
    }

    /// Items in `state` (ready: claim order; leased: by expiry; done: newest
    /// first; dead: oldest first), or every item (by id) when `None`.
    pub fn list(&self, state: Option<ItemState>, limit: usize) -> Result<Vec<ItemView>, QueueError> {
        let tx = self.db.begin_read()?;
        let items = tx.open_table(self.names.items())?;
        let load = |id: &str| -> Result<Option<ItemView>, QueueError> {
            match items.get(id)? {
                Some(v) => Ok(Some(serde_json::from_slice::<Rec>(v.value())?.view())),
                None => Ok(None),
            }
        };
        let mut ids: Vec<String> = Vec::new();
        match state {
            None => {
                let mut out = Vec::new();
                for e in items.iter()?.take(limit) {
                    out.push(serde_json::from_slice::<Rec>(e?.1.value())?.view());
                }
                return Ok(out);
            }
            Some(ItemState::Ready) => {
                for e in tx.open_table(self.names.ready())?.iter()?.take(limit) {
                    ids.push(e?.1.value().to_owned());
                }
            }
            Some(ItemState::Leased) => {
                for e in tx.open_table(self.names.exp())?.iter()?.take(limit) {
                    ids.push(e?.1.value().to_owned());
                }
            }
            Some(ItemState::Done) => {
                for e in tx.open_table(self.names.done())?.iter()?.rev().take(limit) {
                    ids.push(e?.1.value().to_owned());
                }
            }
            Some(ItemState::Dead) => {
                for e in tx.open_table(self.names.dead())?.iter()?.take(limit) {
                    ids.push(e?.1.value().to_owned());
                }
            }
        }
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.extend(load(&id)?);
        }
        Ok(out)
    }

    pub fn stats(&self) -> Result<QueueStats, QueueError> {
        let tx = self.db.begin_read()?;
        Ok(QueueStats {
            ready: tx.open_table(self.names.ready())?.len()?,
            leased: tx.open_table(self.names.leases())?.len()?,
            done: tx.open_table(self.names.done())?.len()?,
            dead: tx.open_table(self.names.dead())?.len()?,
        })
    }

    pub fn get(&self, id: &str) -> Result<Option<ItemView>, QueueError> {
        let tx = self.db.begin_read()?;
        let items = tx.open_table(self.names.items())?;
        let found = match items.get(id)? {
            Some(v) => Some(serde_json::from_slice::<Rec>(v.value())?.view()),
            None => None,
        };
        Ok(found)
    }

    /// Dead → ready, with a fresh `attempt = 1` and no `not_before`.
    /// Unknown or not dead → [`QueueError::NotFound`].
    pub fn requeue(&self, id: &str) -> Result<(), QueueError> {
        self.write(|w| {
            let Some(mut r) = w.rec(id)? else {
                return Err(QueueError::NotFound(format!("item {id}")));
            };
            if r.state != ItemState::Dead {
                return Err(QueueError::NotFound(format!("dead item {id}")));
            }
            w.dead.remove(r.slot)?;
            r.state = ItemState::Ready;
            r.attempt = 1;
            r.not_before_ms = None;
            r.slot = 0;
            w.ready.insert(r.ready_key().as_slice(), r.id.as_str())?;
            w.save(&r)
        })
    }
}
