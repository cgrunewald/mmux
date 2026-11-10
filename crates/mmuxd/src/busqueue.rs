//! Durable bus messages waiting for the relay (docs/relay.html "Durable
//! delivery"; harness/CONTRACTS.md `bus.publish`, `bus.ack`, `relay.attach`).
//!
//! ```text
//!  <state_dir>/bus/            (0700)
//!    queue.jsonl               (0600) one record per line, appended:
//!      {"op":"push","msg":{…BusMsg…}}   fsync'd before push() returns
//!      {"op":"ack","ids":["…",…]}       bus.ack, TTL expiry, cap eviction
//!    queue.jsonl.tmp           compaction scratch (stale copies are ignored)
//!
//!  open ─► replay queue.jsonl ─► compact ─► append handle
//!  compact = live pushes ─► .tmp ─► fsync ─► rename over queue.jsonl ─► fsync dir
//! ```
//!
//! Replay is idempotent: a push of an id already queued is ignored and an ack
//! of an unknown id is a no-op, so replaying old records over a compacted file
//! (a crash between the rename and reopening the log) gives the same state. A
//! torn last line (no trailing newline, or not JSON) is discarded, as in
//! [`crate::journal`]. Compaction runs on open and whenever the file passes
//! [`COMPACT_AT`] (or twice the live bytes, so a large live queue does not
//! compact on every push).
//!
//! Caps: [`MAX_MSGS`] messages or [`MAX_BYTES`] of encoded records; past
//! either, the oldest messages are dropped (written as an ack record) and
//! counted in [`BusQueue::evicted`]. Expiry: `sent_ms + ttl < now` with
//! `ttl = ttl_ms`, or [`DEFAULT_TTL_MS`] when 0. Message `data` is never logged.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use mmux_proto::relay::{BusMsg, DEFAULT_TTL_MS};
use serde::{Deserialize, Serialize};

/// Subdirectory of the daemon's state dir.
pub const QUEUE_DIR: &str = "bus";
pub const QUEUE_FILE: &str = "queue.jsonl";
pub const QUEUE_TMP: &str = "queue.jsonl.tmp";
/// Compact when the file passes this (and twice the live bytes).
pub const COMPACT_AT: u64 = 1 << 20;
pub const MAX_MSGS: usize = 10_000;
pub const MAX_BYTES: u64 = 64 << 20;

/// Size limits; [`Limits::default`] is the production set. Tests shrink them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_msgs: usize,
    pub max_bytes: u64,
    pub compact_at: u64,
}

impl Default for Limits {
    fn default() -> Self { Limits { max_msgs: MAX_MSGS, max_bytes: MAX_BYTES, compact_at: COMPACT_AT } }
}

/// One line of `queue.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // f01: BusMsg gained the fleet fields (app, key, sig, route, pv)
pub enum Rec {
    Push { msg: BusMsg },
    Ack { ids: Vec<String> },
}

/// Encoding side of [`Rec`] without cloning the message.
#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum RecRef<'a> {
    Push { msg: &'a BusMsg },
    Ack { ids: &'a [String] },
}

fn line(r: &RecRef) -> io::Result<Vec<u8>> {
    let mut l = serde_json::to_vec(r).map_err(io::Error::other)?;
    l.push(b'\n');
    Ok(l)
}

/// Parse queue bytes; returns records and how many lines were discarded
/// (a torn last line, or lines that are not a valid record).
pub fn parse_log(bytes: &[u8]) -> (Vec<Rec>, usize) {
    let complete = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(i) => &bytes[..=i],
        None => &bytes[..0],
    };
    let mut bad = usize::from(complete.len() < bytes.len());
    let mut recs = Vec::new();
    for l in complete.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        match serde_json::from_slice::<Rec>(l) {
            Ok(r) => recs.push(r),
            Err(_) => bad += 1,
        }
    }
    (recs, bad)
}

struct Entry {
    msg: BusMsg,
    /// Encoded push-line length (counts toward `max_bytes`).
    bytes: u64,
}

/// The daemon's on-disk queue of durable messages not yet acked by the relay.
pub struct BusQueue {
    dir: PathBuf,
    limits: Limits,
    f: File,
    /// Current `queue.jsonl` size.
    size: u64,
    /// Insertion order (oldest first).
    entries: BTreeMap<u64, Entry>,
    by_id: HashMap<String, u64>,
    next_seq: u64,
    live_bytes: u64,
    evicted: u64,
}

fn open_append(p: &Path) -> io::Result<File> { OpenOptions::new().create(true).append(true).mode(0o600).open(p) }

impl BusQueue {
    /// Open (or create) the queue at `<state_dir>/bus/queue.jsonl`.
    pub fn open(state_dir: &Path) -> io::Result<BusQueue> { Self::open_with(state_dir, Limits::default()) }

    /// [`Self::open`] with explicit limits.
    pub fn open_with(state_dir: &Path, limits: Limits) -> io::Result<BusQueue> {
        let dir = state_dir.join(QUEUE_DIR);
        crate::paths::ensure_private_dir(&dir)?;
        let _ = std::fs::remove_file(dir.join(QUEUE_TMP)); // crash before rename: old file is intact
        let path = dir.join(QUEUE_FILE);
        let log = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let (recs, bad) = parse_log(&log);
        if bad > 0 {
            tracing::warn!(count = bad, "bus queue: discarded torn/invalid line(s)");
        }
        let f = open_append(&path)?;
        let mut q = BusQueue {
            dir,
            limits,
            f,
            size: log.len() as u64,
            entries: BTreeMap::new(),
            by_id: HashMap::new(),
            next_seq: 0,
            live_bytes: 0,
            evicted: 0,
        };
        for r in recs {
            match r {
                Rec::Push { msg } => {
                    let bytes = line(&RecRef::Push { msg: &msg })?.len() as u64;
                    q.insert(msg, bytes);
                }
                Rec::Ack { ids } => {
                    q.remove(&ids);
                }
            }
        }
        // Replay of a file written under larger caps: evict now (persisted by the compaction).
        q.evict_over_cap();
        q.compact()?;
        Ok(q)
    }

    /// Append durably (fsync'd before returning). A message whose id is
    /// already queued is ignored. May evict the oldest messages past the cap.
    pub fn push(&mut self, msg: &BusMsg) -> io::Result<()> {
        if self.by_id.contains_key(&msg.id) {
            return Ok(());
        }
        let l = line(&RecRef::Push { msg })?;
        self.f.write_all(&l)?;
        self.f.sync_data()?;
        self.size += l.len() as u64;
        self.insert(msg.clone(), l.len() as u64);
        let gone = self.evict_over_cap();
        if !gone.is_empty() {
            tracing::warn!(count = gone.len(), total = self.evicted, "bus queue: full; dropped the oldest message(s)");
            self.append_ack(&gone);
        }
        self.maybe_compact();
        Ok(())
    }

    /// Drop delivered / refused ids (unknown ids are ignored).
    pub fn ack(&mut self, ids: &[String]) {
        let gone = self.remove(ids);
        if !gone.is_empty() {
            self.append_ack(&gone);
            self.maybe_compact();
        }
    }

    /// Unacked, unexpired messages, oldest first (expired ones are dropped).
    pub fn pending(&mut self, now_ms: u64) -> Vec<BusMsg> {
        let expired: Vec<String> = self
            .entries
            .values()
            .filter(|e| {
                let ttl = if e.msg.ttl_ms == 0 { DEFAULT_TTL_MS } else { e.msg.ttl_ms };
                e.msg.sent_ms.saturating_add(ttl) < now_ms
            })
            .map(|e| e.msg.id.clone())
            .collect();
        if !expired.is_empty() {
            tracing::debug!(count = expired.len(), "bus queue: message(s) expired");
            self.ack(&expired);
        }
        self.entries.values().map(|e| e.msg.clone()).collect()
    }

    pub fn len(&self) -> usize { self.entries.len() }

    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    /// Messages dropped by the cap since this queue was opened (incl. on open).
    pub fn evicted(&self) -> u64 { self.evicted }

    /// `<state_dir>/bus/queue.jsonl`.
    pub fn path(&self) -> PathBuf { self.dir.join(QUEUE_FILE) }

    /// Current file size (bytes).
    pub fn file_len(&self) -> u64 { self.size }

    /// Rewrite the file to the live pushes: tmp + fsync + rename + fsync dir.
    pub fn compact(&mut self) -> io::Result<()> {
        let tmp = self.dir.join(QUEUE_TMP);
        let mut size = 0u64;
        {
            let f = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
            let mut w = io::BufWriter::new(f);
            for e in self.entries.values() {
                let l = line(&RecRef::Push { msg: &e.msg })?;
                w.write_all(&l)?;
                size += l.len() as u64;
            }
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        std::fs::rename(&tmp, self.path())?;
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
        self.f = open_append(&self.path())?;
        self.size = size;
        Ok(())
    }

    fn insert(&mut self, msg: BusMsg, bytes: u64) {
        if self.by_id.contains_key(&msg.id) {
            return;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.by_id.insert(msg.id.clone(), seq);
        self.live_bytes += bytes;
        self.entries.insert(seq, Entry { msg, bytes });
    }

    /// Remove known ids; returns the ones that were queued.
    fn remove(&mut self, ids: &[String]) -> Vec<String> {
        let mut gone = Vec::new();
        for id in ids {
            if let Some(seq) = self.by_id.remove(id) {
                if let Some(e) = self.entries.remove(&seq) {
                    self.live_bytes -= e.bytes;
                }
                gone.push(id.clone());
            }
        }
        gone
    }

    /// Drop oldest until within caps (in memory); returns the dropped ids.
    fn evict_over_cap(&mut self) -> Vec<String> {
        let mut gone = Vec::new();
        while self.entries.len() > self.limits.max_msgs || (self.live_bytes > self.limits.max_bytes && !self.entries.is_empty()) {
            let Some((_, e)) = self.entries.pop_first() else { break };
            self.by_id.remove(&e.msg.id);
            self.live_bytes -= e.bytes;
            self.evicted += 1;
            gone.push(e.msg.id);
        }
        gone
    }

    /// Best effort: a lost ack record only means a redelivery the receiver dedupes.
    fn append_ack(&mut self, ids: &[String]) {
        let res = line(&RecRef::Ack { ids }).and_then(|l| {
            self.f.write_all(&l)?;
            Ok(l.len() as u64)
        });
        match res {
            Ok(n) => self.size += n,
            Err(e) => tracing::error!(err = %e, "bus queue: ack write"),
        }
    }

    fn maybe_compact(&mut self) {
        if self.size > self.limits.compact_at && self.size > 2 * self.live_bytes {
            if let Err(e) = self.compact() {
                tracing::error!(err = %e, "bus queue: compaction");
            }
        }
    }
}
