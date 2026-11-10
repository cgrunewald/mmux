//! Push (docs/relay.html "Push"): install hook / plugin bundles listed in
//! `relay.toml` `[push]` onto their node on every (re)connect, idempotently by
//! [`mmux_proto::relay::bundle_sha256`]. Only nodes named in `[push]` get
//! anything (per-host approval); the router decides who is synced.
//!
//! ```text
//!  attach(node) / set_config ─► sync(node, conn, dirs)          (one sync per node at a time)
//!     read_bundle(dir) ── error ─────────────────────────────► PushFailed{name: dir}
//!     hook.list ─► same name + kind + sha? ─► nothing (no hook.install, no event)
//!                         └─ differs ─► hook.install{name, kind, sha256, files} ─► Pushed / PushFailed
//!     dirs this relay pushed to node earlier, now gone from [push] ─► hook.remove{name}
//! ```
//!
//! - Removal only touches names this relay pushed to that node in this run:
//!   bundles installed by hand or by an earlier run are never removed.
//! - [`read_bundle`] takes every regular file under the dir except `.git`,
//!   `node_modules` and dot entries; a symlink is followed only when it
//!   resolves inside the dir (to a file); anything else refuses the bundle.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use mmux_core::conn::HostConn;
use mmux_proto::{
    error::ErrorCode,
    methods::{m, Empty},
    relay::{bundle_sha256, BundleFile, BundleKind, HookInstallParams, HookRemoveParams, MAX_BUNDLE_BYTES},
};
use tokio::sync::broadcast;

use crate::feed::RelayEvent;

/// Manifest of a hook bundle.
pub const HOOK_MANIFEST: &str = "hook.toml";
/// Manifest of a plugin bundle.
pub const PLUGIN_MANIFEST: &str = "plugin.toml";
/// Directory names never read into a bundle.
const SKIP_DIRS: [&str; 2] = [".git", "node_modules"];
/// Same limits the daemon's `hook.install` enforces (hooks.rs `safe_rel_path`).
const MAX_PATH_LEN: usize = 256;
const MAX_PATH_DEPTH: usize = 16;

pub(crate) struct Push {
    events_tx: broadcast::Sender<RelayEvent>,
    /// node → (bundle dir → name) pushed by this relay in this run.
    pushed: Mutex<HashMap<String, BTreeMap<PathBuf, String>>>,
    /// node → lock: syncs of one node never overlap (attach + set_config race).
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Push {
    pub(crate) fn new(events_tx: broadcast::Sender<RelayEvent>) -> Push {
        Push { events_tx, pushed: Mutex::new(HashMap::new()), locks: Mutex::new(HashMap::new()) }
    }

    fn emit(&self, ev: RelayEvent) { let _ = self.events_tx.send(ev); }

    fn failed(&self, node: &str, name: &str, error: impl Into<String>) {
        let error = error.into();
        tracing::warn!(node, bundle = name, "push: {error}");
        self.emit(RelayEvent::PushFailed { node: node.to_owned(), name: name.to_owned(), error });
    }

    /// Bring `node`'s installed bundles in line with `bundles` (dirs): install
    /// those whose sha differs, remove the ones this relay pushed earlier and
    /// the config no longer lists.
    pub(crate) async fn sync(&self, node: &str, conn: &HostConn, bundles: &[PathBuf]) {
        let lock = self.locks.lock().unwrap().entry(node.to_owned()).or_default().clone();
        let _g = lock.lock().await;

        let mut want: Vec<(PathBuf, String, BundleKind, Vec<BundleFile>)> = Vec::new();
        let mut names = BTreeSet::new();
        for dir in bundles {
            match read_bundle(dir) {
                Ok((name, _, _)) if !names.insert(name.clone()) => {
                    self.failed(node, &name, format!("{}: another bundle for this node is also named `{name}`", dir.display()))
                }
                Ok((name, kind, files)) => want.push((dir.clone(), name, kind, files)),
                Err(e) => self.failed(node, &dir.display().to_string(), e),
            }
        }

        let installed = match conn.call::<m::HookList>(&Empty {}).await {
            Ok(r) => r.hooks,
            Err(e) => {
                for (_, name, _, _) in &want {
                    self.failed(node, name, format!("hook.list: {e}"));
                }
                return;
            }
        };

        for (dir, name, kind, files) in want {
            let sha256 = bundle_sha256(&files);
            let current = installed.iter().any(|h| h.name == name && h.kind == kind && h.sha256.eq_ignore_ascii_case(&sha256));
            if !current {
                let p = HookInstallParams { name: name.clone(), kind, sha256: sha256.clone(), files };
                match conn.call::<m::HookInstall>(&p).await {
                    Ok(_) => {
                        tracing::info!(node, hook = %name, sha = %&sha256[..sha256.len().min(12)], "push: bundle installed");
                        self.emit(RelayEvent::Pushed { node: node.to_owned(), name: name.clone(), sha256 })
                    }
                    Err(e) => {
                        self.failed(node, &name, format!("hook.install: {e}"));
                        continue;
                    }
                }
            }
            self.pushed.lock().unwrap().entry(node.to_owned()).or_default().insert(dir, name);
        }

        // Bundles this relay pushed whose dir left [push]: remove them, unless
        // a still-listed dir now carries the same name.
        let gone: Vec<(PathBuf, String)> = {
            let pushed = self.pushed.lock().unwrap();
            let Some(m) = pushed.get(node) else { return };
            m.iter().filter(|(d, n)| !bundles.contains(d) && !names.contains(*n)).map(|(d, n)| (d.clone(), n.clone())).collect()
        };
        for (dir, name) in gone {
            match conn.call::<m::HookRemove>(&HookRemoveParams { name: name.clone() }).await {
                Ok(_) => tracing::info!(node, hook = %name, "push: bundle removed (left [push])"),
                Err(e) if e.rpc_code() == Some(ErrorCode::NotFound) => {} // already gone
                Err(e) => {
                    self.failed(node, &name, format!("hook.remove: {e}"));
                    continue;
                }
            }
            if let Some(m) = self.pushed.lock().unwrap().get_mut(node) {
                m.remove(&dir);
            }
        }
    }
}

/// Read a bundle dir: `(name, kind, files)`; name/kind from `hook.toml` or
/// `plugin.toml` (exactly one). Files are every regular file under `dir`
/// (sorted, `/`-separated relative paths, permission bits), minus `.git`,
/// `node_modules` and dot entries. Refuses symlinks that leave `dir`,
/// symlinked directories, unsafe or non-UTF-8 paths, and bundles over
/// [`MAX_BUNDLE_BYTES`].
pub fn read_bundle(dir: &Path) -> Result<(String, BundleKind, Vec<BundleFile>), String> {
    let root = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
    if !root.is_dir() {
        return Err(format!("{}: not a directory", dir.display()));
    }
    let mut files = Vec::new();
    let mut total = 0usize;
    walk(&root, &root, "", &mut files, &mut total)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let manifest = |p: &str| files.iter().find(|f| f.path == p);
    let (kind, m) = match (manifest(HOOK_MANIFEST), manifest(PLUGIN_MANIFEST)) {
        (Some(_), Some(_)) => return Err(format!("{}: has both {HOOK_MANIFEST} and {PLUGIN_MANIFEST}", dir.display())),
        (Some(f), None) => (BundleKind::Hook, f),
        (None, Some(f)) => (BundleKind::Plugin, f),
        (None, None) => return Err(format!("{}: no {HOOK_MANIFEST} or {PLUGIN_MANIFEST}", dir.display())),
    };
    let name = manifest_name(&m.bytes).map_err(|e| format!("{}/{}: {e}", dir.display(), m.path))?;
    Ok((name, kind, files))
}

/// The `name` key of a manifest.
fn manifest_name(bytes: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8".to_owned())?;
    let v: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_owned())?;
    match v.get("name") {
        Some(toml::Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err("missing `name`".into()),
    }
}

fn walk(root: &Path, dir: &Path, rel: &str, out: &mut Vec<BundleFile>, total: &mut usize) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for e in rd {
        let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
        let fname = e.file_name();
        let Some(fname) = fname.to_str() else {
            return Err(format!("{}: non-UTF-8 file name {:?}", dir.display(), e.file_name()));
        };
        if fname.starts_with('.') || SKIP_DIRS.contains(&fname) {
            continue;
        }
        let path = e.path();
        let rel = if rel.is_empty() { fname.to_owned() } else { format!("{rel}/{fname}") };
        if rel.len() > MAX_PATH_LEN || rel.split('/').count() > MAX_PATH_DEPTH {
            return Err(format!("{rel}: path too long or too deep"));
        }
        let ft = e.file_type().map_err(|e| format!("{rel}: {e}"))?;
        let real = if ft.is_symlink() {
            let t = path.canonicalize().map_err(|e| format!("{rel}: symlink: {e}"))?;
            if !t.starts_with(root) {
                return Err(format!("{rel}: symlink points outside the bundle"));
            }
            if t.is_dir() {
                return Err(format!("{rel}: symlinked directories are not supported"));
            }
            t
        } else if ft.is_dir() {
            walk(root, &path, &rel, out, total)?;
            continue;
        } else {
            path
        };
        let meta = std::fs::metadata(&real).map_err(|e| format!("{rel}: {e}"))?;
        if !meta.is_file() {
            continue; // sockets, fifos, devices
        }
        *total += meta.len() as usize;
        if *total > MAX_BUNDLE_BYTES {
            return Err(format!("bundle is over {MAX_BUNDLE_BYTES} bytes"));
        }
        let bytes = std::fs::read(&real).map_err(|e| format!("{rel}: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        out.push(BundleFile { path: rel, mode: meta.permissions().mode() & 0o777, bytes });
    }
    Ok(())
}
