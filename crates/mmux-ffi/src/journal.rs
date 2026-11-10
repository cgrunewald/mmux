//! App journal (§15 "App side", Y8): windows, workspaces, tabs and inspector tabs.
//!
//! `<data>/journal/app.log` — append-only, one full `Persisted` JSON per line (fsync
//! batched 250 ms). `<data>/journal/app.json` — compacted snapshot, rewritten when the
//! log passes 1 MiB and on clean shutdown. Restore = last valid log line, else the
//! snapshot; a torn last line is discarded. Dir 0700, files 0600.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const COMPACT_AT: u64 = 1 << 20;
const BATCH: Duration = Duration::from_millis(250);

pub struct Journal {
    dir: PathBuf,
    st: Arc<Mutex<JState>>,
}

#[derive(Default)]
struct JState {
    pending: Option<String>,
    scheduled: bool,
    last: Option<String>,
}

impl Journal {
    pub fn new(data_dir: &Path) -> Self {
        Journal {
            dir: data_dir.join("journal"),
            st: Arc::default(),
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("app.log")
    }
    pub fn snap_path(&self) -> PathBuf {
        self.dir.join("app.json")
    }

    fn ensure_dir(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
    }

    /// Queue a state; written (one line + fsync) at most every 250 ms.
    pub fn persist(&self, rt: &tokio::runtime::Handle, json: String) {
        let mut g = self.st.lock().unwrap();
        if g.last.as_deref() == Some(json.as_str()) {
            return;
        }
        g.pending = Some(json);
        if g.scheduled {
            return;
        }
        g.scheduled = true;
        drop(g);
        let st = self.st.clone();
        let dir = self.dir.clone();
        rt.spawn(async move {
            tokio::time::sleep(BATCH).await;
            let j = Journal { dir, st };
            j.flush();
        });
    }

    /// Write the pending state now.
    pub fn flush(&self) {
        let p = {
            let mut g = self.st.lock().unwrap();
            g.scheduled = false;
            g.pending.take()
        };
        if let Some(p) = p {
            self.append(&p);
        }
    }

    /// Write `json` immediately (shutdown).
    pub fn write_now(&self, json: &str) {
        {
            let mut g = self.st.lock().unwrap();
            g.pending = None;
            if g.last.as_deref() == Some(json) {
                return;
            }
        }
        self.append(json);
    }

    fn append(&self, json: &str) {
        if let Err(e) = self.ensure_dir() {
            tracing::warn!(dir = %self.dir.display(), err = %e, "app journal: dir not created; state not saved");
            return;
        }
        let line = json.replace('\n', " ");
        let r = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.log_path())
            .and_then(|mut f| {
                f.write_all(line.as_bytes())?;
                f.write_all(b"\n")?;
                f.sync_data()
            });
        match r {
            Ok(()) => self.st.lock().unwrap().last = Some(json.to_string()),
            Err(e) => tracing::warn!(err = %e, bytes = line.len(), "app journal: append failed"),
        }
        if fs::metadata(self.log_path())
            .map(|m| m.len() > COMPACT_AT)
            .unwrap_or(false)
        {
            self.compact();
        }
    }

    /// Snapshot = latest state; truncate the log.
    pub fn compact(&self) {
        let Some(latest) = self.load() else { return };
        if self.ensure_dir().is_err() {
            return;
        }
        let tmp = self.dir.join("app.json.tmp");
        let ok = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(latest.as_bytes())?;
                f.sync_all()
            });
        let ok = ok.and_then(|()| fs::rename(&tmp, self.snap_path()));
        if let Err(e) = &ok {
            tracing::warn!(err = %e, "app journal: compaction failed");
        }
        if ok.is_ok() {
            tracing::debug!(bytes = latest.len(), "app journal: compacted");
            let _ = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(self.log_path());
        }
    }

    /// Latest persisted state (last valid log line, else the snapshot).
    pub fn load(&self) -> Option<String> {
        if let Ok(text) = fs::read_to_string(self.log_path()) {
            for line in text.lines().rev() {
                if serde_json::from_str::<serde_json::Value>(line).is_ok() {
                    return Some(line.to_string());
                }
            }
        }
        let s = fs::read_to_string(self.snap_path()).ok()?;
        serde_json::from_str::<serde_json::Value>(&s)
            .ok()
            .map(|_| s)
    }
}
