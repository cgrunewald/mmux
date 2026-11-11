//! Fleet app state on the role's machine: KV and queue on redb
//! (harness/apps/CONTRACTS.md §8).
//!
//! One redb file per app per machine: `<state_dir>/apps/<app>/state.redb`,
//! opened by [`AppStore::open`] (real, f01). [`kv`] is f11's, [`queue`] f12's.
//! [`blobs`] is the machine's content-addressed blob store (docs/apps.md §16).
//! Time comes in as `now_ms` arguments (no clock reads).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub mod blobs;
pub mod kv;
pub mod queue;

pub use kv::{KvEntry, KvError, KvEvent, KvStore};
pub use queue::{ItemState, ItemView, Lease, Queue, QueueError, QueueItem, QueueStats};

/// The state file inside an app's state dir.
pub const STATE_FILE: &str = "state.redb";

/// Which KV: this machine's instance (`local`) or the app-wide one hosted by
/// the role with `kv = true` (`fleet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KvScope {
    Local,
    Fleet,
}

impl KvScope {
    pub fn as_str(self) -> &'static str {
        match self {
            KvScope::Local => "local",
            KvScope::Fleet => "fleet",
        }
    }
}

/// Opening the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Includes "already open" (one owner per file).
    #[error("db: {0}")]
    Db(String),
}

/// A queue / KV name: `[a-z0-9_-]{1,32}`.
pub fn valid_name(s: &str) -> bool { !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') }

/// One app's state on this machine.
pub struct AppStore {
    dir: PathBuf,
    db: Arc<redb::Database>,
    local: KvStore,
    fleet: KvStore,
}

impl AppStore {
    /// Open (or create) `<dir>/state.redb`; `dir` is created `0700`. A second
    /// owner of the same file is refused.
    pub fn open(dir: &Path) -> Result<AppStore, StoreError> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let db = Arc::new(redb::Database::create(dir.join(STATE_FILE)).map_err(|e| StoreError::Db(e.to_string()))?);
        Ok(AppStore { dir: dir.to_owned(), local: KvStore::new(db.clone(), KvScope::Local), fleet: KvStore::new(db.clone(), KvScope::Fleet), db })
    }

    pub fn dir(&self) -> &Path { &self.dir }

    pub fn db(&self) -> &Arc<redb::Database> { &self.db }

    pub fn kv(&self, scope: KvScope) -> &KvStore {
        match scope {
            KvScope::Local => &self.local,
            KvScope::Fleet => &self.fleet,
        }
    }

    /// The queue `name` (`[a-z0-9_-]{1,32}`).
    pub fn queue(&self, name: &str) -> Result<Queue, QueueError> {
        if !valid_name(name) {
            return Err(QueueError::InvalidName(name.to_owned()));
        }
        Queue::open(self.db.clone(), name)
    }
}
