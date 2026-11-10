//! Journal (§15, task Y1). Directory `~/.local/state/mmux/` (0700):
//!
//! - `journal.log`: append-only JSON lines, one [`Rec`] per state change.
//!   Each line is written with a single `write(2)` as soon as it happens (a
//!   killed daemon loses nothing that was written); `fsync` is batched every
//!   250 ms by [`Journal::sync`].
//! - `state.snap`: the compacted [`State`], rewritten (tmp + fsync + rename)
//!   when `journal.log` exceeds 4 MiB, on clean shutdown and after recovery.
//!
//! Recovery = `state.snap` + replay `journal.log`. A torn last line (no
//! trailing newline, or not valid JSON) is discarded. Records are idempotent
//! upserts/removes, so replaying a journal over a snapshot that already
//! contains it (crash between rename and truncate) is harmless.

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

use mmux_proto::{
    ids::{PaneId, SessionId},
    model::{Pane, Session},
};
use serde::{Deserialize, Serialize};

pub const JOURNAL: &str = "journal.log";
pub const SNAP: &str = "state.snap";
pub const COMPACT_AT: u64 = 4 << 20;

/// A session plus daemon-side restore flags.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRec {
    pub session: Session,
    /// Per-session override of `[restore] scrollback`.
    pub scrollback: Option<bool>,
}

/// Everything restore needs.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub sessions: BTreeMap<SessionId, SessionRec>,
    pub panes: BTreeMap<PaneId, Pane>,
    /// Hooks for later record kinds (worktree, inspector tabs …), keyed `kind/id`.
    pub ext: BTreeMap<String, serde_json::Value>,
}

/// One journal line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Rec {
    Session(SessionRec),
    SessionRemove(SessionId),
    Pane(Pane),
    PaneRemove(PaneId),
    /// Generic upsert for future kinds (worktree, inspector). `None` removes.
    Ext { key: String, value: Option<serde_json::Value> },
}

impl State {
    /// Apply a record; `false` if it changed nothing.
    pub fn apply(&mut self, r: &Rec) -> bool {
        match r {
            Rec::Session(s) => {
                if self.sessions.get(&s.session.id) == Some(s) {
                    return false;
                }
                self.sessions.insert(s.session.id, s.clone());
            }
            Rec::SessionRemove(id) => {
                if self.sessions.remove(id).is_none() {
                    return false;
                }
                self.panes.retain(|_, p| p.session_id != *id);
            }
            Rec::Pane(p) => {
                if self.panes.get(&p.id) == Some(p) {
                    return false;
                }
                self.panes.insert(p.id, p.clone());
            }
            Rec::PaneRemove(id) => return self.panes.remove(id).is_some(),
            Rec::Ext { key, value } => match value {
                Some(v) => {
                    if self.ext.get(key) == Some(v) {
                        return false;
                    }
                    self.ext.insert(key.clone(), v.clone());
                }
                None => return self.ext.remove(key).is_some(),
            },
        }
        true
    }
}

struct Inner {
    f: File,
    size: u64,
    state: State,
    dirty: bool,
}

pub struct Journal {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

fn open_append(p: &Path, truncate: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).mode(0o600);
    if truncate {
        o.write(true).truncate(true);
    } else {
        o.append(true);
    }
    o.open(p)
}

/// Parse journal bytes; returns records and how many lines were discarded.
pub fn parse_log(bytes: &[u8]) -> (Vec<Rec>, usize) {
    let mut recs = Vec::new();
    let mut bad = 0;
    let complete = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(i) => &bytes[..=i],
        None => &bytes[..0],
    };
    if complete.len() < bytes.len() {
        bad += 1; // torn last line
    }
    for line in complete.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        match serde_json::from_slice::<Rec>(line) {
            Ok(r) => recs.push(r),
            Err(_) => bad += 1,
        }
    }
    (recs, bad)
}

impl Journal {
    /// Recover state from `dir` and open the journal for appending.
    pub fn open(dir: &Path) -> io::Result<(Journal, State)> {
        crate::paths::ensure_private_dir(dir)?;
        let mut state: State = match std::fs::read(dir.join(SNAP)) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::error!(err = %e, "state.snap unreadable; starting from the journal only");
                State::default()
            }),
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(err = %e, "state.snap unreadable; starting from the journal only");
                }
                State::default()
            }
        };
        let log = std::fs::read(dir.join(JOURNAL)).unwrap_or_else(|e| {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!(err = %e, "journal unreadable; starting from state.snap only");
            }
            Vec::new()
        });
        let (recs, bad) = parse_log(&log);
        if bad > 0 {
            tracing::warn!(count = bad, "journal: discarded torn/invalid line(s)");
        }
        for r in &recs {
            state.apply(r);
        }
        let f = open_append(&dir.join(JOURNAL), false)?;
        let j = Journal { dir: dir.to_owned(), inner: Mutex::new(Inner { f, size: log.len() as u64, state: state.clone(), dirty: false }) };
        j.compact()?; // start from a clean snapshot (drops any torn tail)
        tracing::info!(dir = %dir.display(), records = recs.len(), sessions = state.sessions.len(), panes = state.panes.len(), "journal opened");
        Ok((j, state))
    }

    pub fn dir(&self) -> &Path { &self.dir }

    /// Append a record (no-op if it changes nothing). Compacts past 4 MiB.
    pub fn append(&self, r: Rec) {
        let mut g = self.inner.lock().unwrap();
        if !g.state.apply(&r) {
            return;
        }
        let mut line = match serde_json::to_vec(&r) {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(err = %e, "journal encode");
                return;
            }
        };
        line.push(b'\n');
        if let Err(e) = g.f.write_all(&line) {
            tracing::error!(err = %e, "journal write");
            return;
        }
        g.size += line.len() as u64;
        g.dirty = true;
        if g.size > COMPACT_AT {
            if let Err(e) = Self::compact_locked(&self.dir, &mut g) {
                tracing::error!(err = %e, "journal compaction");
            }
        }
    }

    /// fsync if anything was written since the last sync (called every 250 ms).
    /// Unsynced appends since the last [`Self::sync`].
    pub fn is_dirty(&self) -> bool { self.inner.lock().unwrap().dirty }

    pub fn sync(&self) -> io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        if g.dirty {
            g.f.sync_data()?;
            g.dirty = false;
        }
        Ok(())
    }

    /// Write `state.snap` atomically and truncate the journal.
    pub fn compact(&self) -> io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        Self::compact_locked(&self.dir, &mut g)
    }

    fn compact_locked(dir: &Path, g: &mut Inner) -> io::Result<()> {
        let tmp = dir.join("state.snap.tmp");
        {
            let mut f = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(&serde_json::to_vec(&g.state).map_err(io::Error::other)?)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, dir.join(SNAP))?;
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        g.f = open_append(&dir.join(JOURNAL), true)?;
        g.f.sync_all()?;
        g.f = open_append(&dir.join(JOURNAL), false)?;
        g.size = 0;
        g.dirty = false;
        Ok(())
    }

    pub fn state(&self) -> State { self.inner.lock().unwrap().state.clone() }

    pub fn journal_len(&self) -> u64 { self.inner.lock().unwrap().size }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("mmuxd-j-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn sess(name: &str) -> SessionRec {
        SessionRec { session: Session { id: SessionId::new(), name: name.into(), ..Default::default() }, scrollback: None }
    }

    #[test]
    fn append_recover_and_torn_tail() {
        let d = dir();
        let (j, s) = Journal::open(&d).unwrap();
        assert_eq!(s, State::default());
        let a = sess("a");
        let b = sess("b");
        j.append(Rec::Session(a.clone()));
        j.append(Rec::Session(b.clone()));
        j.append(Rec::Session(a.clone())); // no-op, not written
        let p = Pane { id: PaneId::new(), session_id: a.session.id, cwd: "/tmp".into(), ..Default::default() };
        j.append(Rec::Pane(p.clone()));
        j.append(Rec::SessionRemove(b.session.id));
        j.sync().unwrap();
        let lines = std::fs::read_to_string(d.join(JOURNAL)).unwrap().lines().count();
        assert_eq!(lines, 4);
        drop(j);
        // torn last line (killed mid-write) + garbage
        let mut f = OpenOptions::new().append(true).open(d.join(JOURNAL)).unwrap();
        f.write_all(br#"{"t":"session_remove","v":"#).unwrap();
        drop(f);
        let (j, s) = Journal::open(&d).unwrap();
        assert_eq!(s.sessions.len(), 1);
        assert_eq!(s.sessions[&a.session.id], a);
        assert_eq!(s.panes[&p.id], p);
        // recovery compacted: journal empty, snapshot holds the state
        assert_eq!(std::fs::metadata(d.join(JOURNAL)).unwrap().len(), 0);
        assert_eq!(j.state(), s);
        use std::os::unix::fs::PermissionsExt;
        for f in [JOURNAL, SNAP] {
            assert_eq!(std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
        }
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn compaction_at_4mib_and_replay_over_snapshot() {
        let d = dir();
        let (j, _) = Journal::open(&d).unwrap();
        let mut s = sess("big");
        for i in 0..40_000u32 {
            s.session.name = format!("name-{i}-{}", "x".repeat(100));
            j.append(Rec::Session(s.clone()));
        }
        assert!(j.journal_len() < COMPACT_AT, "compacted");
        let snap: State = serde_json::from_slice(&std::fs::read(d.join(SNAP)).unwrap()).unwrap();
        assert!(snap.sessions.contains_key(&s.session.id));
        // crash between snapshot rename and truncate: same records replayed again
        let log = std::fs::read(d.join(JOURNAL)).unwrap();
        drop(j);
        let mut f = OpenOptions::new().append(true).open(d.join(JOURNAL)).unwrap();
        f.write_all(&log).unwrap();
        drop(f);
        let (_j, st) = Journal::open(&d).unwrap();
        assert_eq!(st.sessions[&s.session.id], s);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn parse_log_discards_invalid() {
        let (r, bad) = parse_log(b"not json\n{\"t\":\"pane_remove\",\"v\":\"01ARZ3NDEKTSV4RRFFQ69G5FAV\"}\n{\"t\":");
        assert_eq!(r.len(), 1);
        assert_eq!(bad, 2);
    }
}
