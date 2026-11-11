//! Where `mmux install` keeps things.
//!
//! ```text
//!  $MMUX_SOURCES_DIR, else $XDG_DATA_HOME/mmux/sources, else ~/.local/share/mmux/sources
//!    <host>/<owner>/<repo>/   a real git checkout, detached at the installed commit
//!    sources.json             {"version": 1, "sources": [Entry…]}: one entry per installed app, plugin or skin
//!    .lock                    flock: one install / update at a time
//! ```

use std::{
    io::Write,
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::spec::Remote;

/// The sources root.
pub fn root() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_SOURCES_DIR").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(p) if !p.is_empty() && Path::new(&p).is_absolute() => PathBuf::from(p),
        _ => mmux_core::connector::config::home().join(".local/share"),
    }
    .join("mmux/sources")
}

/// A file-name-safe segment.
fn safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    if t.is_empty() || t == "." || t == ".." {
        "_".into()
    } else {
        t
    }
}

/// `<root>/<host>/<path…>` for a remote.
pub fn checkout_dir(r: &Remote) -> PathBuf {
    let mut p = root().join(safe(&r.host));
    for s in &r.path {
        p.push(safe(s));
    }
    p
}

/// One installed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Entry {
    /// What was asked for, without the ref: `owner/repo`, a git URL, or a folder (absolute).
    pub source: String,
    /// The ref asked for (`v1.2`, `main`, a sha); `null` = the newest tag, else the default branch.
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    /// The commit installed.
    pub sha: String,
    /// `app`, `plugin` or `skin`.
    pub kind: String,
    /// The app / plugin name, or the skin bundle name.
    pub installed_as: String,
    /// RFC 3339, UTC.
    pub installed_at: String,
    /// The tag the commit was installed as, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The branch it follows (no tag given or found), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The folder inside the repo (`""` = its root).
    pub path: String,
    /// The fetch URL (empty for a folder).
    pub url: String,
    /// The kept checkout (empty for a folder).
    pub checkout: String,
}

impl Entry {
    pub fn is_local(&self) -> bool { self.url.is_empty() }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sources {
    pub version: u32,
    pub sources: Vec<Entry>,
}

pub fn file() -> PathBuf { root().join("sources.json") }

pub fn load() -> Result<Sources> {
    match std::fs::read(file()) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("{} is not valid", file().display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Sources { version: 1, sources: Vec::new() }),
        Err(e) => Err(e).with_context(|| format!("reading {}", file().display())),
    }
}

/// Write atomically (temp + rename).
pub fn save(s: &Sources) -> Result<()> {
    let dir = root();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".sources.json.{}.tmp", std::process::id()));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(s)?)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    std::fs::rename(&tmp, file())?;
    Ok(())
}

/// Add or replace the entry for (`kind`, `installed_as`).
pub fn record(e: Entry) -> Result<()> {
    let mut s = load()?;
    s.version = 1;
    s.sources.retain(|x| !(x.kind == e.kind && x.installed_as == e.installed_as));
    s.sources.push(e);
    s.sources.sort_by(|a, b| (&a.installed_as, &a.kind).cmp(&(&b.installed_as, &b.kind)));
    save(&s)
}

/// Held while an install / update runs (another one waits).
pub struct Lock(#[allow(dead_code)] std::fs::File);

pub fn lock() -> Result<Lock> {
    let dir = root();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
    // SAFETY: flock(2) on a descriptor we own; released when the file closes.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        eprintln!("mmux: another mmux install / update is running; waiting for it");
        // SAFETY: as above, blocking.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error()).context("locking the sources");
        }
    }
    Ok(Lock(f))
}

/// Now as RFC 3339 UTC (`2026-12-11T17:04:05Z`).
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    rfc3339(secs)
}

pub fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil from days (H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_922_245), "2026-12-10T17:04:05Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }
}
