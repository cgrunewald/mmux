//! `fs/promises` subset: `readdir`, `readFile`, `exists`, `stat`, scoped to the app home. Relative paths resolve
//! against the home; a path (after `..` and symlinks) outside the home is refused with an `EACCES`-style error.
//! The JS wrappers (in the prelude) turn these synchronous results into resolved/rejected promises.

use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Lexically normalizes `p` (drops `.`, applies `..`).
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Resolves `p` inside `home`; `Err` when it escapes.
pub fn resolve_in_home(home: &Path, p: &str) -> Result<PathBuf, String> {
    let raw = Path::new(p);
    let joined = if raw.is_absolute() {
        normalize(raw)
    } else {
        normalize(&home.join(raw))
    };
    let home_n = normalize(home);
    let home_c = std::fs::canonicalize(home).unwrap_or_else(|_| home_n.clone());
    let lexical_ok = joined.starts_with(&home_n) || joined.starts_with(&home_c);
    if !lexical_ok {
        return Err(format!("EACCES: outside the app home: {p}"));
    }
    // Symlinks must not lead out of the home.
    if let Ok(real) = std::fs::canonicalize(&joined) {
        if !real.starts_with(&home_c) {
            return Err(format!("EACCES: outside the app home: {p}"));
        }
    }
    Ok(joined)
}

fn io_err(op: &str, p: &str, e: std::io::Error) -> String {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => "EIO",
    };
    format!("{code}: {op} {p}: {e}")
}

/// Entry names (sorted) and whether each is a directory.
pub fn readdir(home: &Path, p: &str) -> Result<Vec<(String, bool)>, String> {
    let path = resolve_in_home(home, p)?;
    let rd = std::fs::read_dir(&path).map_err(|e| io_err("readdir", p, e))?;
    let mut out: Vec<(String, bool)> = rd
        .filter_map(Result::ok)
        .map(|e| {
            let dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                || (e.file_type().map(|t| t.is_symlink()).unwrap_or(false) && e.path().is_dir());
            (e.file_name().to_string_lossy().into_owned(), dir)
        })
        .collect();
    out.sort();
    Ok(out)
}

pub fn read_file(home: &Path, p: &str) -> Result<Vec<u8>, String> {
    let path = resolve_in_home(home, p)?;
    std::fs::read(&path).map_err(|e| io_err("open", p, e))
}

/// `false` for missing paths and for paths outside the home.
pub fn exists(home: &Path, p: &str) -> bool {
    resolve_in_home(home, p)
        .map(|path| path.exists())
        .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub size: u64,
    pub mtime_ms: f64,
    pub is_dir: bool,
    pub is_file: bool,
}

pub fn stat(home: &Path, p: &str) -> Result<Stat, String> {
    let path = resolve_in_home(home, p)?;
    let md = std::fs::metadata(&path).map_err(|e| io_err("stat", p, e))?;
    let mtime_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    Ok(Stat {
        size: md.len(),
        mtime_ms,
        is_dir: md.is_dir(),
        is_file: md.is_file(),
    })
}
