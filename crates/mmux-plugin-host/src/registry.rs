//! On-disk registry: plugin dirs under `plugins_dir/<name>/plugin.toml`, plus a
//! persisted state file with each plugin's enabled flag and granted permissions.
//! Also `install(source)` from a local dir or a git URL.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use mmux_plugin_sdk::Permission;
use serde::{Deserialize, Serialize};

use crate::manifest::{Manifest, MANIFEST_FILE};

/// Persisted per-plugin user decisions.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginState {
    pub enabled: bool,
    /// Granted permissions (always a subset of the manifest's).
    pub grants: BTreeSet<Permission>,
    /// Set when the host disabled the plugin itself (crash loop), with the reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StateFile {
    pub plugins: BTreeMap<String, PluginState>,
}

impl StateFile {
    pub fn load(path: &Path) -> std::io::Result<StateFile> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StateFile::default()),
            Err(e) => Err(e),
        }
    }

    /// Atomic write (tmp + rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).expect("state serializes"))?;
        std::fs::rename(tmp, path)
    }
}

/// Scan `dir` for `<name>/plugin.toml`. Dot-dirs are skipped. Returns
/// `(dir, manifest)` pairs plus per-dir errors (a bad plugin never hides the rest).
pub fn scan(dir: &Path) -> (Vec<(PathBuf, Manifest)>, Vec<String>) {
    let mut ok = vec![];
    let mut errs = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return (ok, errs) };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let hidden = p.file_name().and_then(|n| n.to_str()).is_none_or(|n| n.starts_with('.'));
        if hidden || !p.is_dir() || !p.join(MANIFEST_FILE).exists() {
            continue;
        }
        match Manifest::load(&p) {
            Ok(m) => {
                if p.file_name().and_then(|n| n.to_str()) != Some(m.name.as_str()) {
                    errs.push(format!("{}: dir name differs from manifest name `{}`", p.display(), m.name));
                } else {
                    ok.push((p, m));
                }
            }
            Err(e) => errs.push(e.to_string()),
        }
    }
    (ok, errs)
}

/// True if `source` should be cloned with git rather than copied.
pub fn is_git_url(source: &str) -> bool {
    source.contains("://") || source.starts_with("git@") || (source.ends_with(".git") && !Path::new(source).is_dir())
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("source not found: {0}")]
    NotFound(String),
    #[error("git clone failed: {0}")]
    Git(String),
    #[error("{0}")]
    Manifest(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        let ft = e.file_type()?;
        let dst = to.join(&name);
        if ft.is_dir() {
            copy_tree(&e.path(), &dst)?;
        } else if ft.is_symlink() {
            let t = std::fs::read_link(e.path())?;
            std::os::unix::fs::symlink(t, dst)?;
        } else {
            std::fs::copy(e.path(), dst)?; // keeps permission bits (exec)
        }
    }
    Ok(())
}

/// Stage `source` into a fresh temp dir under `plugins_dir` and validate its
/// manifest. The caller moves it into place (`plugins_dir/<name>`).
pub fn stage(plugins_dir: &Path, source: &str) -> Result<(PathBuf, Manifest), InstallError> {
    std::fs::create_dir_all(plugins_dir)?;
    let staging = plugins_dir.join(format!(".staging-{}-{}", std::process::id(), unique()));
    let res = (|| {
        if is_git_url(source) {
            let out = Command::new("git")
                .args(["clone", "--quiet", "--depth", "1", "--", source])
                .arg(&staging)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()?;
            if !out.status.success() {
                return Err(InstallError::Git(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
            }
            let _ = std::fs::remove_dir_all(staging.join(".git"));
        } else {
            let src = Path::new(source);
            if !src.is_dir() {
                return Err(InstallError::NotFound(source.to_owned()));
            }
            copy_tree(src, &staging)?;
        }
        let m = Manifest::load(&staging).map_err(|e| InstallError::Manifest(e.to_string()))?;
        Ok(m)
    })();
    match res {
        Ok(m) => Ok((staging, m)),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    t ^ N.fetch_add(1, Ordering::Relaxed)
}

/// Replace `plugins_dir/<name>` with the staged dir.
pub fn commit(plugins_dir: &Path, staging: &Path, name: &str) -> std::io::Result<PathBuf> {
    let dst = plugins_dir.join(name);
    if dst.exists() {
        let old = plugins_dir.join(format!(".old-{name}-{}", unique()));
        std::fs::rename(&dst, &old)?;
        std::fs::rename(staging, &dst)?;
        let _ = std::fs::remove_dir_all(old);
    } else {
        std::fs::rename(staging, &dst)?;
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_url_detection() {
        assert!(is_git_url("https://github.com/x/y"));
        assert!(is_git_url("file:///tmp/repo"));
        assert!(is_git_url("git@github.com:x/y.git"));
        assert!(!is_git_url("/tmp/plugin"));
        assert!(!is_git_url("./plugins/examples/hello-world"));
    }

    #[test]
    fn state_roundtrip_and_missing_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/state.json");
        assert_eq!(StateFile::load(&p).unwrap(), StateFile::default());
        let mut s = StateFile::default();
        s.plugins.insert(
            "x".into(),
            PluginState { enabled: true, grants: [Permission::GitRead].into(), disabled_reason: None },
        );
        s.save(&p).unwrap();
        assert_eq!(StateFile::load(&p).unwrap(), s);
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"git.read\""), "{raw}");
    }

    #[test]
    fn scan_skips_bad_and_hidden() {
        let d = tempfile::tempdir().unwrap();
        let good = d.path().join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join(MANIFEST_FILE), "name = \"good\"\nversion = \"1\"\nexec = [\"x\"]\n").unwrap();
        let bad = d.path().join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join(MANIFEST_FILE), "name = 1").unwrap();
        let mism = d.path().join("other");
        std::fs::create_dir_all(&mism).unwrap();
        std::fs::write(mism.join(MANIFEST_FILE), "name = \"good2\"\nversion = \"1\"\nexec = [\"x\"]\n").unwrap();
        std::fs::create_dir_all(d.path().join(".staging-1")).unwrap();
        std::fs::write(d.path().join(".staging-1").join(MANIFEST_FILE), "garbage").unwrap();
        let (ok, errs) = scan(d.path());
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].1.name, "good");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }
}
