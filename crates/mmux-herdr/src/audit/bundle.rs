//! Which files a mod loads, their content hash, and auditing a folder laid out like a herdr home
//! (`layouts/ mods/ themes/`): an installed home, or a bundle fetched for review before install.
//!
//! A mod's files ("unit") = every file under `mods/<name>/` (scripts it may `exec`, like `player.py`, count:
//! changing them changes what runs) + every JS file outside it that its JS imports (`../other/lib.js`; the
//! loader lets a mod import any file inside the home). Skipped: `.DS_Store`, `.git`, `__pycache__`.
//!
//! Hash = `sha256:` + hex of, for each file in path order: the root-relative path, NUL, its length (u64 LE),
//! its bytes. Root-relative paths make the hash of a bundle folder and of its installed copy in the home equal
//! when the files are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::scan::{self, Unit};
use super::Finding;

const SKIP: &[&str] = &[".DS_Store", ".git", "__pycache__", "node_modules"];

fn is_js(p: &str) -> bool {
    p.ends_with(".js") || p.ends_with(".mjs")
}

/// Every regular file under `dir`, as `(root-relative path, absolute path)`, sorted. Symlinked folders are not
/// followed.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if SKIP.contains(&name) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            walk(root, &p, out);
        } else if meta.is_file() || (meta.file_type().is_symlink() && p.is_file()) {
            if let Ok(rel) = p.strip_prefix(root) {
                out.push((rel_str(rel), p.clone()));
            }
        }
    }
}

fn rel_str(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The files of mod `name` under `root` (a home or a bundle folder): its folder + JS imported from outside it.
/// Empty when the mod folder is missing.
pub fn mod_files(root: &Path, name: &str) -> Vec<(String, PathBuf)> {
    let dir = root.join("mods").join(name);
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    walk(root, &dir, &mut files);
    let mut seen: BTreeSet<String> = files.iter().map(|(r, _)| r.clone()).collect();
    let mut queue: Vec<(String, PathBuf)> =
        files.iter().filter(|(r, _)| is_js(r)).cloned().collect();
    while let Some((rel, abs)) = queue.pop() {
        let Ok(src) = std::fs::read_to_string(&abs) else {
            continue;
        };
        for spec in Unit::parse(rel.clone(), src).relative_imports() {
            let Some(target) = scan::resolve_rel(&rel, &spec) else {
                continue;
            };
            if seen.contains(&target) {
                continue;
            }
            let p = root.join(&target);
            if p.is_file() {
                seen.insert(target.clone());
                files.push((target.clone(), p.clone()));
                queue.push((target, p));
            }
        }
    }
    files.sort();
    files
}

/// Only the files under `mods/<name>/` (no import closure): the gate's cheap "did files come or go" check.
pub fn mod_files_shallow(root: &Path, name: &str) -> Vec<(String, PathBuf)> {
    let mut v = Vec::new();
    walk(root, &root.join("mods").join(name), &mut v);
    v
}

/// Content hash of `files` (see the module docs).
pub fn hash_files(files: &[(String, PathBuf)]) -> String {
    let mut h = Sha256::new();
    for (rel, abs) in files {
        let bytes = std::fs::read(abs).unwrap_or_default();
        h.update(rel.as_bytes());
        h.update([0u8]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    }
    format!("sha256:{}", hex(&h.finalize()))
}

/// The same hash over in-memory files (the embedded defaults): `(root-relative path, bytes)`.
pub fn hash_bytes<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut v: Vec<(&str, &[u8])> = files.into_iter().collect();
    v.sort();
    let mut h = Sha256::new();
    for (rel, bytes) in v {
        h.update(rel.as_bytes());
        h.update([0u8]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    format!("sha256:{}", hex(&h.finalize()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `mod_files` + `hash_files`; `None` when the mod folder is missing.
pub fn mod_hash(root: &Path, name: &str) -> Option<String> {
    let files = mod_files(root, name);
    (!files.is_empty()).then(|| hash_files(&files))
}

/// Cheap change detector for a file list: (path, len, mtime).
pub type Fingerprint = Vec<(String, u64, Option<SystemTime>)>;

pub fn fingerprint(files: &[(String, PathBuf)]) -> Fingerprint {
    files
        .iter()
        .map(|(r, p)| {
            let m = std::fs::metadata(p).ok();
            (
                r.clone(),
                m.as_ref().map(|m| m.len()).unwrap_or(0),
                m.and_then(|m| m.modified().ok()),
            )
        })
        .collect()
}

/// Hash of a bundle from its mods' hashes (`mod name → hash`).
pub fn bundle_hash(mods: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (m, mh) in mods {
        h.update(m.as_bytes());
        h.update([0u8]);
        h.update(mh.as_bytes());
        h.update([b'\n']);
    }
    format!("sha256:{}", hex(&h.finalize()))
}

// ---------------------------------------------------------------------------------------------- bundles

/// What a folder laid out like a herdr home holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contents {
    pub layouts: Vec<String>,
    pub mods: Vec<String>,
    pub themes: Vec<String>,
}

fn names_in(dir: &Path, ext: Option<&str>) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            let n = p.file_name()?.to_str()?.to_string();
            if n.starts_with('.') {
                return None;
            }
            match ext {
                Some(x) => n.strip_suffix(&format!(".{x}")).map(str::to_string),
                None => p.is_dir().then_some(n),
            }
        })
        .collect();
    v.sort();
    v
}

pub fn contents(root: &Path) -> Contents {
    Contents {
        layouts: names_in(&root.join("layouts"), Some("json")),
        mods: names_in(&root.join("mods"), None),
        themes: names_in(&root.join("themes"), Some("json")),
    }
}

/// A bundle's name: its one layout, else `fallback` (the repo or folder name).
pub fn bundle_name(c: &Contents, fallback: &str) -> String {
    match c.layouts.as_slice() {
        [one] => one.clone(),
        _ => fallback.to_string(),
    }
}

/// Every capability use in `mods` under `root` (each mod's JS + the JS it imports, scanned together so
/// re-exports carry across files). Findings have no links yet.
pub fn audit_mods(root: &Path, mods: &[String]) -> Vec<Finding> {
    let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
    for m in mods {
        for (rel, abs) in mod_files(root, m) {
            if is_js(&rel) {
                files.insert(rel, abs);
            }
        }
    }
    let units: Vec<Unit> = files
        .into_iter()
        .map(|(rel, abs)| Unit::parse(rel, std::fs::read_to_string(abs).unwrap_or_default()))
        .collect();
    scan::scan_units(&units)
}

/// Hash of each mod under `root`.
pub fn mod_hashes(root: &Path, mods: &[String]) -> BTreeMap<String, String> {
    mods.iter()
        .filter_map(|m| mod_hash(root, m).map(|h| (m.clone(), h)))
        .collect()
}

// ---------------------------------------------------------------------------------------------- links

/// Where a bundle came from (recorded at `add`; shown and linked by `audit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Origin {
    Git {
        url: String,
        /// Commit the files were taken from (`git rev-parse HEAD` of the clone).
        commit: Option<String>,
        /// Folder inside the repo that is laid out like a home.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sub: Option<String>,
    },
    Local {
        path: String,
    },
}

impl Origin {
    pub fn describe(&self) -> String {
        match self {
            Origin::Git { url, commit, sub } => format!(
                "{url}{}{}",
                sub.as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default(),
                commit
                    .as_deref()
                    .map(|c| format!(" @ {}", &c[..c.len().min(12)]))
                    .unwrap_or_default()
            ),
            Origin::Local { path } => path.clone(),
        }
    }

    /// A pinned GitHub blob URL for `rel` (bundle-relative) at `line`, when this is a GitHub repo with a known
    /// commit.
    pub fn github_link(&self, rel: &str, line: u32) -> Option<String> {
        let Origin::Git {
            url,
            commit: Some(sha),
            sub,
        } = self
        else {
            return None;
        };
        let rest = url
            .strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .or_else(|| url.strip_prefix("git@github.com:"))?;
        let repo = rest.trim_end_matches('/').trim_end_matches(".git");
        let path = match sub {
            Some(s) => format!("{}/{rel}", s.trim_matches('/')),
            None => rel.to_string(),
        };
        Some(format!(
            "https://github.com/{repo}/blob/{sha}/{}#L{line}",
            url_path(&path)
        ))
    }
}

/// `file://` URL of `root/rel` at `line` (`#L<line>` like GitHub; editors that understand it jump there).
pub fn file_link(root: &Path, rel: &str, line: u32) -> String {
    let abs = root.join(rel);
    let abs = abs.canonicalize().unwrap_or(abs);
    format!("file://{}#L{line}", url_path(&abs.to_string_lossy()))
}

fn url_path(p: &str) -> String {
    let mut out = String::new();
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~@+".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Fills each finding's link. While `pinned` (the files are still the ones taken from `origin`): a GitHub blob
/// URL at the commit, or for another git host `<url> @ <commit> <path>#L<line>` (no web URL is guessed).
/// Otherwise (a local folder, or files changed since): `file://` under `root`.
pub fn link_findings(fs: &mut [Finding], root: &Path, origin: Option<&Origin>, pinned: bool) {
    for f in fs {
        f.link = match origin.filter(|_| pinned) {
            Some(o @ Origin::Git { url, commit, sub }) => {
                o.github_link(&f.file, f.line).or_else(|| {
                    let path = match sub {
                        Some(s) => format!("{}/{}", s.trim_matches('/'), f.file),
                        None => f.file.clone(),
                    };
                    Some(format!(
                        "{url} @ {} {path}#L{}",
                        commit.as_deref().unwrap_or("?"),
                        f.line
                    ))
                })
            }
            _ => Some(file_link(root, &f.file, f.line)),
        };
    }
}
