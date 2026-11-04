//! Files behind the `herdr` module (h09): `shared`/`setShared` persisted to `<home>/shared.json`,
//! `readTextFile` (≤ 1 MiB) / `writeTextFile` (compare-and-swap, atomic), and the mtime-polling folder scanner
//! behind `watchFolder` (no notify crate: the API polls every [`super::WATCH_POLL_MS`] on the host tick).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value};

/// `readTextFile` limit.
pub const READ_CAP: u64 = 1024 * 1024;
/// A watched tree larger than this reports only its root on any change ("refresh everything").
pub const WATCH_MAX_ENTRIES: usize = 20_000;

/// Writes `bytes` to `path` atomically: a temp file in the same folder, fsync, rename over. Creates parents.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// `shared.json`: one JSON object, read once, written through on every change.
#[derive(Debug)]
pub struct SharedStore {
    path: PathBuf,
    values: Map<String, Value>,
}

impl SharedStore {
    /// Loads `<home>/shared.json` (missing or unreadable = empty; a bad file is kept aside as the first write
    /// replaces it).
    pub fn load(home: &Path) -> Self {
        let path = home.join("shared.json");
        let values = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();
        SharedStore { path, values }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// Sets (or with `None` removes) `key` and persists. Returns whether the value changed.
    pub fn set(&mut self, key: &str, value: Option<Value>) -> io::Result<bool> {
        let changed = match &value {
            Some(v) => self.values.get(key) != Some(v),
            None => self.values.contains_key(key),
        };
        if !changed {
            return Ok(false);
        }
        match value {
            Some(v) => {
                self.values.insert(key.to_string(), v);
            }
            None => {
                self.values.remove(key);
            }
        }
        let text = serde_json::to_vec_pretty(&Value::Object(self.values.clone()))
            .map_err(io::Error::other)?;
        atomic_write(&self.path, &text)?;
        Ok(true)
    }
}

/// `readTextFile` on this machine: `Ok(None)` when absent; errors when too large, not UTF-8 or unreadable.
pub fn read_text(path: &Path) -> Result<Option<String>, String> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if meta.is_dir() {
        return Err(format!("{}: is a folder", path.display()));
    }
    if meta.len() > READ_CAP {
        return Err(format!(
            "{}: larger than 1 MiB ({} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{}: not UTF-8 text", path.display()))
}

/// `writeTextFile(path, text, expected)`: writes only when the file still holds `expected` (`None` = must not
/// exist). Atomic replace. The error says why (`stale`: someone changed it since it was read).
pub fn write_text_cas(path: &Path, text: &str, expected: Option<&str>) -> Result<(), String> {
    let current = match fs::read(path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let matches = match (&current, expected) {
        (None, None) => true,
        (Some(cur), Some(exp)) => cur.as_slice() == exp.as_bytes(),
        _ => false,
    };
    if !matches {
        return Err(format!(
            "stale: {} changed since it was read",
            path.display()
        ));
    }
    atomic_write(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// `(len, mtime)` of each entry under a folder.
pub type TreeState = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

/// Walks `root` (not following symlinks). `None` when the root is not a readable folder. Stops after
/// [`WATCH_MAX_ENTRIES`] entries and marks the state truncated (`true`).
pub fn scan_tree(root: &Path) -> Option<(TreeState, bool)> {
    let meta = fs::metadata(root).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let mut out = TreeState::new();
    out.insert(root.to_path_buf(), (0, meta.modified().ok()));
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if out.len() >= WATCH_MAX_ENTRIES {
                return Some((out, true));
            }
            let p = e.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            let len = if m.is_dir() { 0 } else { m.len() };
            out.insert(p.clone(), (len, m.modified().ok()));
            if m.is_dir() && !(p.ends_with(".git/objects")) {
                stack.push(p);
            }
        }
    }
    Some((out, false))
}

/// Paths that differ between two scans (added, removed or changed), sorted. The root itself is left out unless
/// nothing else changed but it did.
pub fn diff_trees(root: &Path, old: &TreeState, new: &TreeState) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for (p, v) in new {
        if old.get(p) != Some(v) {
            out.push(p.clone());
        }
    }
    for p in old.keys() {
        if !new.contains_key(p) {
            out.push(p.clone());
        }
    }
    out.sort();
    out.dedup();
    if out.len() > 1 {
        out.retain(|p| p != root);
    }
    out
}
