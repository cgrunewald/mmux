//! Watcher plumbing (§8 live git service): which paths to watch, which
//! events matter, the file-count budget and the notify watcher itself.
//! The debounce/refresh loop lives in [`crate::service`].

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use ignore::gitignore::Gitignore;
use notify::{PathOp, RecursiveMode, Watcher};
use tokio::sync::mpsc;

/// How a worktree is being followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchMode {
    /// notify on the tree + gitdir.
    #[default]
    Events,
    /// Tree too large for the budget: poll status every `poll_interval`
    /// (CLI status, so fsmonitor applies), still notify on the gitdir.
    Polling,
}

/// Counters for tests and diagnostics.
#[derive(Debug, Default)]
pub struct WatchStats {
    pub events: AtomicU64,
    pub ignored: AtomicU64,
    pub refreshes: AtomicU64,
    pub emitted: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchStatsSnapshot {
    pub mode: WatchMode,
    /// Files counted by the budget scan (stops at budget + 1).
    pub files: usize,
    pub events: u64,
    pub ignored: u64,
    pub refreshes: u64,
    pub emitted: u64,
}

impl WatchStats {
    pub fn snapshot(&self, mode: WatchMode, files: usize) -> WatchStatsSnapshot {
        WatchStatsSnapshot {
            mode,
            files,
            events: self.events.load(Ordering::Relaxed),
            ignored: self.ignored.load(Ordering::Relaxed),
            refreshes: self.refreshes.load(Ordering::Relaxed),
            emitted: self.emitted.load(Ordering::Relaxed),
        }
    }
}

/// Result of the budget scan.
#[derive(Debug, Default)]
pub struct Scan {
    pub files: usize,
    pub over_budget: bool,
    /// Non-ignored directories (for per-directory inotify watches).
    pub dirs: Vec<PathBuf>,
}

/// Walk `root` respecting .gitignore, counting files until `budget` is exceeded.
pub fn scan(root: &Path, budget: usize) -> Scan {
    let mut s = Scan::default();
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for e in walk.flatten() {
        match e.file_type() {
            Some(t) if t.is_dir() => s.dirs.push(e.into_path()),
            Some(_) => {
                s.files += 1;
                if s.files > budget {
                    s.over_budget = true;
                    break;
                }
            }
            None => {}
        }
    }
    s
}

/// Per-directory `.gitignore` matchers, loaded lazily and cached.
pub struct IgnoreCache {
    root: PathBuf,
    exclude: Option<Gitignore>,
    dirs: HashMap<PathBuf, Option<Arc<Gitignore>>>,
}

impl IgnoreCache {
    pub fn new(root: &Path, gitdir_common: &Path) -> Self {
        let ex = gitdir_common.join("info/exclude");
        let exclude = if ex.exists() {
            let mut b = ignore::gitignore::GitignoreBuilder::new(root);
            b.add(ex);
            b.build().ok()
        } else {
            None
        };
        Self {
            root: root.to_owned(),
            exclude,
            dirs: HashMap::new(),
        }
    }

    fn matcher(&mut self, dir: &Path) -> Option<Arc<Gitignore>> {
        self.dirs
            .entry(dir.to_owned())
            .or_insert_with(|| {
                let f = dir.join(".gitignore");
                if !f.exists() {
                    return None;
                }
                let (gi, _err) = Gitignore::new(&f);
                Some(Arc::new(gi))
            })
            .clone()
    }

    /// Drop the cached matcher for `dir` (its .gitignore changed).
    pub fn invalidate(&mut self, dir: &Path) {
        self.dirs.remove(dir);
    }

    /// `path` (absolute, under root) is ignored by the .gitignore rules.
    pub fn is_ignored(&mut self, path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return false;
        };
        let mut verdict = None;
        if let Some(ex) = &self.exclude {
            let m = ex.matched_path_or_any_parents(path, is_dir);
            if m.is_ignore() {
                verdict = Some(true);
            } else if m.is_whitelist() {
                verdict = Some(false);
            }
        }
        let mut dir = self.root.clone();
        let comps: Vec<_> = rel.components().collect();
        for (i, c) in comps.iter().enumerate() {
            if let Some(m) = self.matcher(&dir) {
                let r = m.matched_path_or_any_parents(path, is_dir || i + 1 < comps.len());
                if r.is_ignore() {
                    verdict = Some(true);
                } else if r.is_whitelist() {
                    verdict = Some(false);
                }
            }
            if i + 1 < comps.len() {
                dir.push(c);
            }
        }
        verdict.unwrap_or(false)
    }
}

/// Where a worktree's state lives.
#[derive(Debug, Clone)]
pub struct WatchPaths {
    pub root: PathBuf,
    pub gitdir: PathBuf,
    pub common_dir: PathBuf,
}

/// Classifies notify paths for one worktree.
pub struct Filter {
    pub paths: WatchPaths,
    pub ignore: IgnoreCache,
}

impl Filter {
    pub fn new(paths: WatchPaths) -> Self {
        let ignore = IgnoreCache::new(&paths.root, &paths.common_dir);
        Self { paths, ignore }
    }

    fn git_meta_relevant(rel: &Path) -> bool {
        let s = rel.to_string_lossy();
        if s.starts_with("objects") || s.ends_with(".lock") || s.contains("fsmonitor") {
            return false;
        }
        true
    }

    /// Does a change at `path` possibly change this worktree's git status?
    pub fn relevant(&mut self, path: &Path) -> bool {
        let p = &self.paths;
        if let Ok(rel) = path.strip_prefix(&p.gitdir) {
            return Self::git_meta_relevant(rel);
        }
        if let Ok(rel) = path.strip_prefix(&p.common_dir) {
            // Another linked worktree's private gitdir: not ours.
            if rel.starts_with("worktrees") && rel.components().count() > 1 {
                return false;
            }
            return Self::git_meta_relevant(rel);
        }
        let Ok(rel) = path.strip_prefix(&p.root) else {
            return false;
        };
        if rel.components().any(|c| c.as_os_str() == ".git") {
            // Nested repo / `.git` file of a linked worktree.
            return false;
        }
        if path.file_name().is_some_and(|n| n == ".gitignore") {
            if let Some(dir) = path.parent() {
                self.ignore.invalidate(dir);
            }
            return true;
        }
        let is_dir = path.is_dir();
        !self.ignore.is_ignored(path, is_dir)
    }
}

/// Create the notify watcher for a worktree. Events go to `tx`.
/// Every path a worktree's watcher needs, as ONE batch for `update_paths`
/// (required ops first: the tree on FSEvents, then the gitdir; the count of
/// required ops is returned). One batch = at most one FSEvents stream restart.
pub fn watch_plan(paths: &WatchPaths, mode: WatchMode, linux: bool) -> (Vec<PathOp>, usize) {
    let mut ops = Vec::new();
    if mode == WatchMode::Events && !linux {
        // FSEvents: one recursive stream is cheapest.
        ops.push(PathOp::watch_recursive(&paths.root));
    }
    ops.push(PathOp::watch_non_recursive(&paths.gitdir));
    let n_required = ops.len();
    if paths.common_dir != paths.gitdir {
        ops.push(PathOp::watch_non_recursive(&paths.common_dir));
    }
    let refs = paths.common_dir.join("refs");
    if refs.is_dir() {
        ops.push(PathOp::watch_recursive(&refs));
    }
    let logs = paths.gitdir.join("logs");
    if logs.is_dir() {
        ops.push(PathOp::watch_non_recursive(&logs));
    }
    (ops, n_required)
}

pub fn start(
    paths: &WatchPaths,
    mode: WatchMode,
    dirs: &[PathBuf],
    tx: mpsc::UnboundedSender<notify::Result<notify::Event>>,
) -> notify::Result<notify::RecommendedWatcher> {
    let cfg = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
    let mut w = notify::RecommendedWatcher::new(
        move |ev: notify::Result<notify::Event>| {
            let _ = tx.send(ev);
        },
        cfg,
    )?;
    // Every path in ONE update_paths batch: the FSEvents backend restarts its
    // stream (stop + join + replay from the last event id) on each change of
    // roots, so one watch() per path cost ~0.5 s each and seconds under load,
    // inside worktree.create (E2-flake-rca.txt). inotify applies ops one by one.
    if mode == WatchMode::Events && cfg!(target_os = "linux") {
        // inotify: one watch per non-ignored directory so node_modules,
        // target/ ... cost nothing. New dirs are added as they appear.
        for d in dirs {
            if let Err(e) = w.watch(d, RecursiveMode::NonRecursive) {
                tracing::debug!(dir = %d.display(), err = %e, "inotify watch failed");
            }
        }
        if let Err(e) = w.watch(&paths.root, RecursiveMode::NonRecursive) {
            tracing::warn!(root = %paths.root.display(), err = %e, "inotify watch of the repo root failed");
        }
    }
    let (ops, n_required) = watch_plan(paths, mode, cfg!(target_os = "linux"));
    let mut pending = ops;
    let mut applied_required = 0;
    loop {
        let before = pending.len();
        match w.update_paths(std::mem::take(&mut pending)) {
            Ok(()) => break,
            Err(e) if e.origin.is_none() => return Err(e.source), // stream failed to start
            Err(e) => {
                // ops before `origin` were applied; `remaining` were not
                let failed_at = before - e.remaining.len() - 1;
                applied_required += failed_at;
                if applied_required < n_required {
                    return Err(e.source); // root or gitdir: no usable watcher
                }
                // an optional path failed (e.g. removed meanwhile): keep the rest
                pending = e.remaining;
                if pending.is_empty() {
                    break;
                }
            }
        }
    }
    Ok(w)
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    /// A linked worktree's state lives in three places outside its tree
    /// (gitdir, common dir, refs) and FSEvents restarts its stream on every
    /// new root: all of them must go in the one batch (E2-flake-rca.txt).
    #[test]
    fn linked_worktree_paths_are_one_batch_with_tree_and_gitdir_required() {
        let t = tempfile::tempdir().unwrap();
        let common = t.path().join("repo/.git");
        let gitdir = common.join("worktrees/feat");
        std::fs::create_dir_all(common.join("refs")).unwrap();
        std::fs::create_dir_all(gitdir.join("logs")).unwrap();
        let root = t.path().join("repo.worktrees/feat");
        std::fs::create_dir_all(&root).unwrap();
        let paths = WatchPaths { root: root.clone(), gitdir: gitdir.clone(), common_dir: common.clone() };
        let (ops, required) = watch_plan(&paths, WatchMode::Events, false);
        let got: Vec<_> = ops.iter().map(|o| o.as_path().to_path_buf()).collect();
        assert_eq!(got, vec![root, gitdir.clone(), common.clone(), common.join("refs"), gitdir.join("logs")]);
        assert_eq!(required, 2, "tree + gitdir are required, the rest optional");
        // inotify: the tree is watched per directory separately; gitdir still required
        let (ops, required) = watch_plan(&paths, WatchMode::Events, true);
        assert_eq!((ops.len(), required), (4, 1));
        // polling mode: no tree watch at all
        let (ops, required) = watch_plan(&paths, WatchMode::Polling, false);
        assert_eq!((ops.len(), required), (4, 1));
    }
}
