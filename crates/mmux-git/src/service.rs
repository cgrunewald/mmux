//! [`GitService`]: the daemon-facing API. Owns the repo/worktree registry,
//! the per-worktree watchers, and opened resources. Request functions map
//! 1:1 to protocol methods (`repo.*`, `worktree.*`, `git.*`, `resource.*`);
//! events (`git.changed`, `worktree.changed`, `resource.changed`) go out
//! through the channel returned by [`GitService::new`].

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use mmux_proto::{
    events::{EventData, GitChanged, WorktreeChanged},
    ids::{HostId, RepoId, WorktreeId},
    methods::*,
    model::{Commit, DiffScope, GitSummary, Repo, Worktree},
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

use crate::{
    cli::{git, git_stdin, try_git},
    diff::{self, DiffRequest},
    err::{blocking, busy, denied, internal, invalid, not_found, Result},
    status::{self, HeadInfo},
    watch::{self, Filter, WatchMode, WatchPaths, WatchStats, WatchStatsSnapshot},
    worktree::{canonical, discover_repo, git_dirs, parse_worktree_list},
};

/// Context sizes `git.stage{hunks}` searches for the requested hunk ids,
/// default first.
const HUNK_CONTEXTS: [u32; 12] = [3, 0, 1, 2, 4, 5, 6, 7, 8, 10, 12, 20];

/// How long an RPC that discovers a worktree (`repo.add`, `worktree.create`,
/// `worktree.list`, journal restore) waits for its new watcher to arm. Arming
/// registers with the OS; on macOS `FSEventStreamStart` is a mach RPC to
/// fseventsd that took 10–28 s per stream while cargo builds ran (load 10–14),
/// usually ≪ 1 s. Past this the RPC replies and the watcher keeps arming in the
/// background, then refreshes once so an edit made meanwhile is reported.
pub const WATCH_ARM_WAIT: Duration = Duration::from_secs(2);

/// Service configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// This daemon's host id (goes into `Resource.host_id`).
    pub host_id: HostId,
    /// Start a watcher per worktree (tests may turn this off).
    pub watch: bool,
    /// Above this many (non-ignored) files the watcher polls instead (§8: 200k).
    pub watch_budget: usize,
    /// Polling-mode period (§8: 5 s).
    pub poll_interval: Duration,
    /// Event coalescing window per worktree (§8: 150 ms).
    pub debounce: Duration,
    /// Per-repo worktree root (keyed by the main worktree path). Default:
    /// `<repo>/../<repo>.worktrees/`.
    pub worktree_roots: HashMap<PathBuf, PathBuf>,
    /// Extra directories searched for `log` resources.
    pub log_dirs: Vec<PathBuf>,
    /// GitHub CLI used for `pr` resources (§11). Default `gh` on `PATH`.
    pub gh_program: PathBuf,
    /// Tests: extra time each watcher takes to arm, standing in for a slow
    /// OS registration (FSEvents under build load). Zero in production.
    #[doc(hidden)]
    pub watch_arm_delay: Duration,
    /// Tests: extra time each watcher takes to drop, standing in for a slow
    /// OS unregistration (FSEvents under build load). Zero in production.
    #[doc(hidden)]
    pub watch_drop_delay: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host_id: HostId::default(),
            watch: true,
            watch_budget: 200_000,
            poll_interval: Duration::from_secs(5),
            debounce: Duration::from_millis(150),
            worktree_roots: HashMap::new(),
            log_dirs: Vec::new(),
            gh_program: PathBuf::from("gh"),
            watch_arm_delay: Duration::ZERO,
            watch_drop_delay: Duration::ZERO,
        }
    }
}

pub(crate) struct RepoEntry {
    pub repo: Repo,
}

pub(crate) struct WtEntry {
    pub wt: Worktree,
    pub paths: WatchPaths,
    pub last: Option<GitSummary>,
    pub watch: Option<WatchHandle>,
}

pub(crate) struct WatchHandle {
    trigger: mpsc::UnboundedSender<()>,
    task: JoinHandle<()>,
    stats: Arc<WatchStats>,
    mode: WatchMode,
    files: usize,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub repos: BTreeMap<RepoId, RepoEntry>,
    pub worktrees: BTreeMap<WorktreeId, WtEntry>,
    pub resources: HashMap<mmux_proto::ids::ResourceId, crate::resource::ResEntry>,
    /// Ids to reuse for worktree paths (daemon journal restore).
    pub seeded: HashMap<PathBuf, WorktreeId>,
}

pub(crate) struct Inner {
    pub cfg: Config,
    pub events: mpsc::UnboundedSender<EventData>,
    pub state: Mutex<State>,
}

/// Cheap to clone; all clones share one registry.
#[derive(Clone)]
pub struct GitService {
    pub(crate) inner: Arc<Inner>,
}

impl GitService {
    /// New service plus the event stream the daemon fans out to subscribers.
    pub fn new(cfg: Config) -> (Self, mpsc::UnboundedReceiver<EventData>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            cfg,
            events: tx,
            state: Mutex::new(State::default()),
        });
        (Self { inner }, rx)
    }

    pub fn config(&self) -> &Config {
        &self.inner.cfg
    }

    pub(crate) fn emit(&self, ev: EventData) {
        let _ = self.inner.events.send(ev);
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn wt_path(&self, id: WorktreeId) -> Result<PathBuf> {
        self.lock()
            .worktrees
            .get(&id)
            .map(|w| PathBuf::from(&w.wt.path))
            .ok_or_else(|| not_found(format!("worktree {id}")))
    }

    fn repo_main(&self, id: RepoId) -> Result<PathBuf> {
        self.lock()
            .repos
            .get(&id)
            .map(|r| PathBuf::from(&r.repo.path))
            .ok_or_else(|| not_found(format!("repo {id}")))
    }

    /// Worktree id for an exact registered path.
    pub fn worktree_by_path(&self, path: &Path) -> Option<WorktreeId> {
        let p = canonical(path);
        self.lock()
            .worktrees
            .iter()
            .find(|(_, w)| Path::new(&w.wt.path) == p)
            .map(|(id, _)| *id)
    }

    /// Worktree containing `path` (deepest match), e.g. a pane cwd.
    pub fn worktree_containing(&self, path: &Path) -> Option<WorktreeId> {
        let p = canonical(path);
        self.lock()
            .worktrees
            .iter()
            .filter(|(_, w)| p.starts_with(&w.wt.path))
            .max_by_key(|(_, w)| w.wt.path.len())
            .map(|(id, _)| *id)
    }

    /// Watch diagnostics for a worktree (`None` if not watched).
    pub fn watch_stats(&self, id: WorktreeId) -> Option<WatchStatsSnapshot> {
        let st = self.lock();
        let h = st.worktrees.get(&id)?.watch.as_ref()?;
        Some(h.stats.snapshot(h.mode, h.files))
    }

    /// Wait until worktree `id`'s watcher is armed (`watch_stats` is `Some`),
    /// up to `timeout`. Arming can outlast the RPC that started it (see
    /// [`WATCH_ARM_WAIT`]); tests that edit files and expect `git.changed` from
    /// the watcher wait here instead of sleeping.
    pub async fn wait_watching(&self, id: WorktreeId, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if self.watch_stats(id).is_some() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Hook for `pane.command_finished`: refresh the worktree holding `cwd`.
    pub fn on_command_finished(&self, cwd: &Path) {
        if let Some(id) = self.worktree_containing(cwd) {
            self.trigger(id);
        }
    }

    /// Ask the watcher to refresh `id` now (no-op when not watched).
    pub fn trigger(&self, id: WorktreeId) {
        if let Some(h) = self
            .lock()
            .worktrees
            .get(&id)
            .and_then(|w| w.watch.as_ref())
        {
            let _ = h.trigger.send(());
        }
    }

    // ------------------------------------------------------------ repo.*

    /// `repo.list`.
    /// Reuse these worktree ids when the paths are (re)discovered, so ids
    /// stay stable across daemon restarts (the daemon journals them).
    pub fn seed_worktree_ids(&self, ids: impl IntoIterator<Item = (PathBuf, WorktreeId)>) {
        let mut st = self.lock();
        for (p, id) in ids {
            st.seeded.insert(canonical(&p), id);
        }
    }

    /// Every registered worktree (paths for plugin fs roots, routing).
    pub fn worktrees(&self) -> Vec<Worktree> {
        self.lock().worktrees.values().map(|w| w.wt.clone()).collect()
    }

    pub fn repo_list(&self) -> RepoListResult {
        RepoListResult {
            repos: self.lock().repos.values().map(|r| r.repo.clone()).collect(),
        }
    }

    /// `repo.add{path}`: idempotent per main worktree. Also discovers and
    /// starts watching every worktree of the repo.
    pub async fn repo_add(&self, p: RepoAddParams) -> Result<Repo> {
        self.repo_add_with_id(p, None).await
    }

    /// `repo.add` with a caller-chosen id (journal restore).
    pub async fn repo_add_with_id(&self, p: RepoAddParams, id: Option<RepoId>) -> Result<Repo> {
        let path = PathBuf::from(&p.path);
        let info = blocking(move || discover_repo(&path)).await?;
        let main = info.main.to_string_lossy().into_owned();
        let repo = {
            let mut st = self.lock();
            if let Some(r) = st.repos.values().find(|r| r.repo.path == main) {
                return Ok(r.repo.clone());
            }
            let repo = Repo {
                id: match id {
                    Some(i) => i,
                    None => RepoId::new(),
                },
                path: main,
                name: info.name,
                remotes: info.remotes,
            };
            st.repos.insert(repo.id, RepoEntry { repo: repo.clone() });
            repo
        };
        if let Err(e) = self.sync_worktrees(repo.id).await {
            self.lock().repos.remove(&repo.id);
            return Err(e);
        }
        Ok(repo)
    }

    /// `repo.remove{id}`: forget the repo, stop its watchers.
    pub fn repo_remove(&self, p: RepoRemoveParams) -> Result<Empty> {
        let removed: Vec<WtEntry> = {
            let mut st = self.lock();
            st.repos
                .remove(&p.id)
                .ok_or_else(|| not_found(format!("repo {}", p.id)))?;
            let ids: Vec<_> = st
                .worktrees
                .iter()
                .filter(|(_, w)| w.wt.repo_id == p.id)
                .map(|(i, _)| *i)
                .collect();
            ids.into_iter()
                .filter_map(|i| st.worktrees.remove(&i))
                .collect()
        };
        for w in removed {
            self.emit(EventData::WorktreeChanged(WorktreeChanged {
                repo: p.id,
                id: w.wt.id,
                worktree: None,
            }));
        }
        Ok(Empty {})
    }

    // -------------------------------------------------------- worktree.*

    /// `worktree.list{repo}`: re-reads `git worktree list --porcelain`.
    pub async fn worktree_list(&self, p: WorktreeListParams) -> Result<WorktreeListResult> {
        self.sync_worktrees(p.repo).await?;
        let st = self.lock();
        let mut v: Vec<Worktree> = st
            .worktrees
            .values()
            .filter(|w| w.wt.repo_id == p.repo)
            .map(|w| w.wt.clone())
            .collect();
        v.sort_by(|a, b| b.is_main.cmp(&a.is_main).then(a.path.cmp(&b.path)));
        Ok(WorktreeListResult { worktrees: v })
    }

    /// Reconcile the registry with git's worktree list; emits
    /// `worktree.changed` for additions, removals and changes.
    async fn sync_worktrees(&self, repo: RepoId) -> Result<()> {
        let main = self.repo_main(repo)?;
        let out = git(&main, &["worktree", "list", "--porcelain"]).await?;
        let listed: Vec<_> = parse_worktree_list(&out.text())
            .into_iter()
            .filter(|w| !w.bare && !w.prunable)
            .collect();
        let mut seen = Vec::new();
        for (i, pw) in listed.iter().enumerate() {
            let path = canonical(&pw.path);
            if !path.exists() {
                continue;
            }
            let is_main = i == 0;
            let p2 = path.clone();
            let (snap, dirs) =
                blocking(move || Ok((status::snapshot(&p2)?, git_dirs(&p2)?))).await?;
            let ((summary, head), (gitdir, common_dir)) = (snap, dirs);
            let path_s = path.to_string_lossy().into_owned();
            let existing = self.worktree_by_path(&path);
            let id = match existing {
                Some(i) => i,
                None => {
                    let seeded = self.lock().seeded.remove(&path);
                    match seeded {
                        Some(i) => i,
                        None => WorktreeId::new(),
                    }
                }
            };
            let wt = make_worktree(id, repo, &path_s, is_main, &summary, &head);
            seen.push(id);
            let changed = {
                let mut st = self.lock();
                match st.worktrees.get_mut(&id) {
                    Some(e) => {
                        let changed = e.wt != wt;
                        e.wt = wt.clone();
                        changed
                    }
                    None => {
                        st.worktrees.insert(
                            id,
                            WtEntry {
                                wt: wt.clone(),
                                paths: WatchPaths {
                                    root: path.clone(),
                                    gitdir,
                                    common_dir,
                                },
                                last: Some(summary),
                                watch: None,
                            },
                        );
                        true
                    }
                }
            };
            if existing.is_none() && self.inner.cfg.watch {
                let (svc, late) = (self.clone(), Arc::new(AtomicBool::new(false)));
                let arm = tokio::spawn({
                    let late = late.clone();
                    async move { svc.start_watch(id, &late).await }
                });
                if tokio::time::timeout(WATCH_ARM_WAIT, arm).await.is_err() {
                    late.store(true, Ordering::SeqCst);
                    tracing::info!("watch {path_s}: still arming after {WATCH_ARM_WAIT:?}; continuing in the background");
                }
            }
            if changed {
                self.emit(EventData::WorktreeChanged(WorktreeChanged {
                    repo,
                    id,
                    worktree: Some(wt),
                }));
            }
        }
        let gone: Vec<WtEntry> = {
            let mut st = self.lock();
            let ids: Vec<_> = st
                .worktrees
                .iter()
                .filter(|(i, w)| w.wt.repo_id == repo && !seen.contains(i))
                .map(|(i, _)| *i)
                .collect();
            ids.into_iter()
                .filter_map(|i| st.worktrees.remove(&i))
                .collect()
        };
        for w in gone {
            self.emit(EventData::WorktreeChanged(WorktreeChanged {
                repo,
                id: w.wt.id,
                worktree: None,
            }));
        }
        Ok(())
    }

    /// `worktree.create{repo, branch, base?, path?}`. `create_session` is the
    /// daemon's job (it owns sessions); `session` is always `None` here.
    pub async fn worktree_create(&self, p: WorktreeCreateParams) -> Result<WorktreeCreateResult> {
        if p.branch.is_empty() || p.branch.starts_with('-') {
            return Err(invalid("bad branch name"));
        }
        let main = self.repo_main(p.repo)?;
        let path = match &p.path {
            Some(x) => PathBuf::from(x),
            None => {
                let root = self
                    .inner
                    .cfg
                    .worktree_roots
                    .get(&main)
                    .cloned()
                    .unwrap_or_else(|| {
                        let name = main
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        main.parent()
                            .unwrap_or(Path::new("/"))
                            .join(format!("{name}.worktrees"))
                    });
                root.join(&p.branch)
            }
        };
        if path.exists() {
            return Err(invalid(format!("{} already exists", path.display())));
        }
        let path_s = path.to_string_lossy().into_owned();
        let exists = try_git(
            &main,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{}", p.branch),
            ],
            None,
        )
        .await?
        .is_ok();
        let mut args = vec!["worktree", "add"];
        if exists {
            args.extend([path_s.as_str(), p.branch.as_str()]);
        } else {
            args.extend(["-b", p.branch.as_str(), path_s.as_str()]);
            if let Some(b) = &p.base {
                args.push(b);
            }
        }
        git(&main, &args).await?;
        self.sync_worktrees(p.repo).await?;
        let id = self
            .worktree_by_path(&path)
            .ok_or_else(|| internal("created worktree not listed by git"))?;
        let wt = self
            .lock()
            .worktrees
            .get(&id)
            .map(|w| w.wt.clone())
            .expect("just synced");
        Ok(WorktreeCreateResult {
            worktree: wt,
            session: None,
        })
    }

    /// `worktree.remove{id, force}`. `has_live_panes` comes from the daemon.
    /// Refuses (unless `force`) when there are live panes (`busy`) or the
    /// worktree is dirty (`permission_denied`). The main worktree can't be removed.
    pub async fn worktree_remove(
        &self,
        p: WorktreeRemoveParams,
        has_live_panes: bool,
    ) -> Result<Empty> {
        let (path, repo, is_main) = {
            let st = self.lock();
            let w = st
                .worktrees
                .get(&p.id)
                .ok_or_else(|| not_found(format!("worktree {}", p.id)))?;
            (PathBuf::from(&w.wt.path), w.wt.repo_id, w.wt.is_main)
        };
        if is_main {
            return Err(invalid("cannot remove the main worktree"));
        }
        if !p.force {
            if has_live_panes {
                return Err(busy("worktree has live panes (use force)"));
            }
            let p2 = path.clone();
            let s = blocking(move || status::summarize(&p2)).await?;
            if is_dirty(&s) {
                return Err(denied(format!(
                    "worktree is dirty ({} staged, {} unstaged, {} untracked, {} conflicted); use force",
                    s.staged, s.unstaged, s.untracked, s.conflicted
                )));
            }
        }
        let main = self.repo_main(repo)?;
        let path_s = path.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "remove"];
        if p.force {
            args.extend(["--force", "--force"]);
        }
        args.push(&path_s);
        git(&main, &args).await?;
        let removed = self.lock().worktrees.remove(&p.id);
        if removed.is_some() {
            self.emit(EventData::WorktreeChanged(WorktreeChanged {
                repo,
                id: p.id,
                worktree: None,
            }));
        }
        Ok(Empty {})
    }

    // ------------------------------------------------------------- git.*

    /// `git.status{worktree}` (also refreshes and emits if changed).
    pub async fn git_status(&self, p: WorktreeRef) -> Result<GitSummary> {
        self.refresh(p.worktree, false).await
    }

    /// `git.diff{worktree, scope, base?, paths?, context?, cursor?}`, ≤256 KiB pages.
    pub async fn git_diff(&self, p: GitDiffParams) -> Result<GitDiffResult> {
        let path = self.wt_path(p.worktree)?;
        let req = DiffRequest {
            scope: p.scope,
            base: p.base,
            paths: p.paths,
            context: p.context,
        };
        let cursor = p.cursor;
        blocking(move || {
            diff::page(
                diff::compute(&path, &req)?,
                cursor.as_deref(),
                diff::PAGE_BUDGET,
            )
        })
        .await
    }

    /// `git.log{worktree, limit}`.
    pub async fn git_log(&self, p: GitLogParams) -> Result<GitLogResult> {
        let path = self.wt_path(p.worktree)?;
        let limit = p.limit.clamp(1, 10_000);
        let commits: Vec<Commit> = blocking(move || status::log(&path, limit)).await?;
        Ok(GitLogResult { commits })
    }

    /// `git.stage{paths, hunks}`: `git add -A -- paths`; hunks are looked up
    /// in the current unstaged diff (context 3) and applied with
    /// `git apply --cached`.
    pub async fn git_stage(&self, p: GitStageParams) -> Result<Empty> {
        let path = self.wt_path(p.worktree)?;
        if !p.paths.is_empty() {
            let mut args = vec!["add", "-A", "--"];
            args.extend(p.paths.iter().map(String::as_str));
            git(&path, &args).await?;
        }
        if !p.hunks.is_empty() {
            let (patch, ctx) = self.hunk_patch(&path, DiffScope::Unstaged, p.hunks).await?;
            let mut args = vec!["apply", "--cached", "--whitespace=nowarn"];
            if ctx == 0 {
                args.push("--unidiff-zero");
            }
            args.push("-");
            git_stdin(&path, &args, Some(patch.as_bytes())).await?;
        }
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(Empty {})
    }

    /// `git.unstage{paths, hunks}`: `git reset -- paths` (or `git rm --cached`
    /// on an unborn branch); hunks are reverse-applied from the staged diff.
    pub async fn git_unstage(&self, p: GitStageParams) -> Result<Empty> {
        let path = self.wt_path(p.worktree)?;
        if !p.paths.is_empty() {
            let born = try_git(&path, &["rev-parse", "--verify", "--quiet", "HEAD"], None)
                .await?
                .is_ok();
            let mut args = if born {
                vec!["reset", "-q", "--"]
            } else {
                vec!["rm", "--cached", "-r", "-q", "--"]
            };
            args.extend(p.paths.iter().map(String::as_str));
            git(&path, &args).await?;
        }
        if !p.hunks.is_empty() {
            let (patch, ctx) = self.hunk_patch(&path, DiffScope::Staged, p.hunks).await?;
            let mut args = vec!["apply", "--cached", "-R", "--whitespace=nowarn"];
            if ctx == 0 {
                args.push("--unidiff-zero");
            }
            args.push("-");
            git_stdin(&path, &args, Some(patch.as_bytes())).await?;
        }
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(Empty {})
    }

    /// `git.discard{paths, hunks}`: drop unstaged changes. Paths: untracked
    /// files under them are deleted (`git clean -f`), tracked ones restored
    /// from the index (`git checkout --`); staged changes are kept. Hunks are
    /// looked up in the unstaged diff and reverse-applied to the worktree.
    pub async fn git_discard(&self, p: GitStageParams) -> Result<Empty> {
        let path = self.wt_path(p.worktree)?;
        if !p.paths.is_empty() {
            let mut args = vec!["clean", "-f", "-q", "--"];
            args.extend(p.paths.iter().map(String::as_str));
            git(&path, &args).await?;
            let mut tracked = Vec::new();
            for f in &p.paths {
                let out = git(&path, &["ls-files", "-z", "--", f]).await?;
                if !out.stdout.is_empty() {
                    tracked.push(f.as_str());
                }
            }
            if !tracked.is_empty() {
                let mut args = vec!["checkout", "-q", "--"];
                args.extend(tracked);
                git(&path, &args).await?;
            }
        }
        if !p.hunks.is_empty() {
            let (patch, ctx) = self.hunk_patch(&path, DiffScope::Unstaged, p.hunks).await?;
            let mut args = vec!["apply", "-R", "--whitespace=nowarn"];
            if ctx == 0 {
                args.push("--unidiff-zero");
            }
            args.push("-");
            git_stdin(&path, &args, Some(patch.as_bytes())).await?;
        }
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(Empty {})
    }

    /// Patch for hunk `ids` plus the context size it was built with. Hunk ids
    /// hash the hunk's lines, context included, and `git.stage` carries no
    /// context size: try the default (3) first, then the other context sizes a
    /// client may have diffed with (review-2 F5), so a hunk shown with
    /// `context: 1` (or 0, 5, ...) stages exactly that hunk.
    async fn hunk_patch(
        &self,
        path: &Path,
        scope: DiffScope,
        ids: Vec<mmux_proto::model::HunkId>,
    ) -> Result<(String, u32)> {
        let path = path.to_owned();
        blocking(move || {
            let mut first_err = None;
            for ctx in HUNK_CONTEXTS {
                let files = diff::compute(
                    &path,
                    &DiffRequest {
                        scope,
                        context: Some(ctx),
                        ..Default::default()
                    },
                )?;
                match diff::patch_for_ids(&files, &ids) {
                    Ok(p) => return Ok((p, ctx)),
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            Err(first_err.expect("HUNK_CONTEXTS is not empty"))
        })
        .await
    }

    /// `git.commit{message, amend}` via the CLI (hooks run).
    pub async fn git_commit(&self, p: GitCommitParams) -> Result<GitCommitResult> {
        let path = self.wt_path(p.worktree)?;
        let mut args = vec!["commit", "-q", "-F", "-"];
        if p.amend {
            args.push("--amend");
        }
        git_stdin(&path, &args, Some(p.message.as_bytes())).await?;
        let oid = git(&path, &["rev-parse", "HEAD"])
            .await?
            .text()
            .trim()
            .to_owned();
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(GitCommitResult { oid })
    }

    /// `git.checkout{target, create}`.
    pub async fn git_checkout(&self, p: GitCheckoutParams) -> Result<Empty> {
        let path = self.wt_path(p.worktree)?;
        if p.target.starts_with('-') {
            return Err(invalid("bad checkout target"));
        }
        let mut args = vec!["checkout", "-q"];
        if p.create {
            args.push("-b");
        }
        args.push(&p.target);
        git(&path, &args).await?;
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(Empty {})
    }

    /// `git.fetch{remote?}` (no prompts: `GIT_TERMINAL_PROMPT=0`).
    pub async fn git_fetch(&self, p: GitFetchParams) -> Result<Empty> {
        let path = self.wt_path(p.worktree)?;
        let mut args = vec!["fetch", "-q"];
        if let Some(r) = &p.remote {
            if r.starts_with('-') {
                return Err(invalid("bad remote"));
            }
            args.push(r);
        }
        git(&path, &args).await?;
        self.refresh_inner(p.worktree, false, true).await?;
        Ok(Empty {})
    }

    // ------------------------------------------------------- live service

    /// Recompute status; emit `git.changed` (and `worktree.changed`,
    /// `resource.changed` for open diff resources) if it changed.
    /// `cli = true` uses `git status --porcelain=v2` (fsmonitor-aware).
    pub async fn refresh(&self, id: WorktreeId, cli: bool) -> Result<GitSummary> {
        self.refresh_inner(id, cli, false).await
    }

    /// `touched`: files/index were known to change (watcher event or a git
    /// write), so open diff resources are told to refetch even when the
    /// summary is identical (e.g. a second edit to an already-modified file).
    pub(crate) async fn refresh_inner(
        &self,
        id: WorktreeId,
        cli: bool,
        touched: bool,
    ) -> Result<GitSummary> {
        let path = self.wt_path(id)?;
        let (summary, head) = if cli {
            let out = git(
                &path,
                &[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "-z",
                    "--untracked-files=all",
                    "--no-renames",
                ],
            )
            .await?;
            status::parse_porcelain_v2_head(&out.stdout)
        } else {
            let p2 = path.clone();
            blocking(move || status::snapshot(&p2)).await?
        };
        let mut events = Vec::new();
        {
            let mut guard = self.lock();
            let st = &mut *guard;
            let Some(e) = st.worktrees.get_mut(&id) else {
                return Ok(summary);
            };
            let changed = e.last.as_ref() != Some(&summary);
            if changed {
                e.last = Some(summary.clone());
                if let Some(w) = &e.watch {
                    w.stats.emitted.fetch_add(1, Ordering::Relaxed);
                }
                events.push(EventData::GitChanged(GitChanged {
                    worktree: id,
                    summary: summary.clone(),
                }));
            }
            if changed || touched {
                for (rid, r) in &st.resources {
                    if r.follows_worktree(id) {
                        events.push(EventData::ResourceChanged(
                            mmux_proto::events::ResourceChanged {
                                id: *rid,
                                content: None,
                            },
                        ));
                    }
                }
            }
            let e = st.worktrees.get_mut(&id).expect("present");
            let wt = make_worktree(id, e.wt.repo_id, &e.wt.path, e.wt.is_main, &summary, &head);
            if wt != e.wt {
                e.wt = wt.clone();
                events.push(EventData::WorktreeChanged(WorktreeChanged {
                    repo: wt.repo_id,
                    id,
                    worktree: Some(wt),
                }));
            }
        }
        for ev in events {
            self.emit(ev);
        }
        Ok(summary)
    }

    /// Arm worktree `id`'s watcher. `late`: the RPC that asked stopped waiting
    /// ([`WATCH_ARM_WAIT`]), so refresh once armed (edits made meanwhile).
    async fn start_watch(&self, id: WorktreeId, late: &AtomicBool) {
        let Some(paths) = self.lock().worktrees.get(&id).map(|w| w.paths.clone()) else {
            return;
        };
        let budget = self.inner.cfg.watch_budget;
        let root = paths.root.clone();
        let scan = match blocking(move || Ok(watch::scan(&root, budget))).await {
            Ok(s) => s,
            Err(_) => return,
        };
        let mode = if scan.over_budget {
            WatchMode::Polling
        } else {
            WatchMode::Events
        };
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        // Watcher setup blocks (FSEvents stream start / thread join): keep it
        // off the async worker that is serving this RPC.
        let (p2, dirs, delay) = (paths.clone(), scan.dirs, self.inner.cfg.watch_arm_delay);
        let started = tokio::task::spawn_blocking(move || {
            std::thread::sleep(delay);
            watch::start(&p2, mode, &dirs, ev_tx)
        })
        .await;
        let watcher = match started {
            Ok(Ok(w)) => w,
            Ok(Err(e)) => {
                tracing::warn!("watch {}: {e}", paths.root.display());
                return;
            }
            Err(e) => {
                tracing::warn!("watch {}: task: {e}", paths.root.display());
                return;
            }
        };
        let (trig_tx, trig_rx) = mpsc::unbounded_channel();
        let stats = Arc::new(WatchStats::default());
        let task = tokio::spawn(watch_loop(
            Arc::downgrade(&self.inner),
            id,
            Filter::new(paths),
            NativeWatcher::new(watcher, self.inner.cfg.watch_drop_delay),
            mode,
            ev_rx,
            trig_rx,
            stats.clone(),
        ));
        let handle = WatchHandle {
            trigger: trig_tx,
            task,
            stats,
            mode,
            files: scan.files,
        };
        let armed = match self.lock().worktrees.get_mut(&id) {
            // gone meanwhile (removed): `handle` drops, its task ends
            Some(e) if e.watch.is_none() => {
                e.watch = Some(handle);
                true
            }
            _ => false,
        };
        if armed && late.load(Ordering::SeqCst) {
            // Unwatched until now: anything may have changed (summary and open diffs).
            if let Err(e) = self.refresh_inner(id, false, true).await {
                tracing::debug!("refresh {id} after a late watch: {e}");
            }
        }
    }
}

fn is_dirty(s: &GitSummary) -> bool {
    s.staged + s.unstaged + s.untracked + s.conflicted > 0
}

fn make_worktree(
    id: WorktreeId,
    repo: RepoId,
    path: &str,
    is_main: bool,
    s: &GitSummary,
    h: &HeadInfo,
) -> Worktree {
    Worktree {
        id,
        repo_id: repo,
        path: path.to_owned(),
        branch: h.branch.clone(),
        head_oid: h.oid.clone(),
        is_main,
        dirty: is_dirty(s),
        ahead: s.ahead,
        behind: s.behind,
    }
}

/// A worktree's native watcher, owned by its `watch_loop` task, dropped on a
/// thread of its own: notify's `FsEventWatcher` drop joins its runloop thread,
/// which unregisters from fseventsd (`FSEventStreamStop` / `Invalidate`),
/// seconds under build load. The task is dropped where it is aborted (an async
/// worker: `repo.remove`, a removed worktree), which froze a current-thread
/// daemon for that long.
pub(crate) struct NativeWatcher {
    w: Option<notify::RecommendedWatcher>,
    /// [`Config::watch_drop_delay`].
    drop_delay: Duration,
}

impl NativeWatcher {
    pub(crate) fn new(w: notify::RecommendedWatcher, drop_delay: Duration) -> Self { Self { w: Some(w), drop_delay } }
}

impl std::ops::Deref for NativeWatcher {
    type Target = notify::RecommendedWatcher;
    fn deref(&self) -> &Self::Target { self.w.as_ref().expect("until drop") }
}

impl std::ops::DerefMut for NativeWatcher {
    fn deref_mut(&mut self) -> &mut Self::Target { self.w.as_mut().expect("until drop") }
}

impl Drop for NativeWatcher {
    fn drop(&mut self) {
        let (w, delay) = (self.w.take(), self.drop_delay);
        // If the thread can't start, the closure (and the watcher) drops here.
        let _ = std::thread::Builder::new().name("mmux-git watch drop".into()).spawn(move || {
            std::thread::sleep(delay);
            drop(w);
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn watch_loop(
    inner: Weak<Inner>,
    id: WorktreeId,
    mut filter: Filter,
    mut watcher: NativeWatcher,
    mode: WatchMode,
    mut ev_rx: mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
    mut trig_rx: mpsc::UnboundedReceiver<()>,
    stats: Arc<WatchStats>,
) {
    use notify::Watcher as _;
    let debounce = inner
        .upgrade()
        .map(|i| i.cfg.debounce)
        .unwrap_or(Duration::from_millis(150));
    let poll_every = inner
        .upgrade()
        .map(|i| i.cfg.poll_interval)
        .unwrap_or(Duration::from_secs(5));
    let mut deadline: Option<Instant> = None;
    let mut trigger_only = false;
    let mut poll = tokio::time::interval_at(Instant::now() + poll_every, poll_every);
    loop {
        let sleep = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        let mut use_cli = false;
        let mut touched = false;
        tokio::select! {
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { return };
                let Ok(ev) = ev else { continue };
                let mut any = false;
                for p in &ev.paths {
                    if filter.relevant(p) {
                        any = true;
                        if cfg!(target_os = "linux") && mode == WatchMode::Events
                            && matches!(ev.kind, notify::EventKind::Create(_)) && p.is_dir()
                        {
                            // New directory: watch it (and anything already inside).
                            let _ = watcher.watch(p, notify::RecursiveMode::NonRecursive);
                            for d in watch::scan(p, usize::MAX).dirs {
                                let _ = watcher.watch(&d, notify::RecursiveMode::NonRecursive);
                            }
                        }
                    }
                }
                if any {
                    stats.events.fetch_add(1, Ordering::Relaxed);
                    trigger_only = false;
                    // Leading-edge window: bounded latency even under a steady stream.
                    deadline.get_or_insert(Instant::now() + debounce);
                } else {
                    stats.ignored.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            t = trig_rx.recv() => {
                if t.is_none() { return; }
                deadline = Some(Instant::now());
                trigger_only = true;
                continue;
            }
            _ = sleep => { deadline = None; touched = !std::mem::take(&mut trigger_only); }
            _ = poll.tick(), if mode == WatchMode::Polling => { use_cli = true; }
        }
        let Some(inner) = inner.upgrade() else { return };
        stats.refreshes.fetch_add(1, Ordering::Relaxed);
        let svc = GitService { inner };
        if let Err(e) = svc.refresh_inner(id, use_cli, touched).await {
            tracing::debug!("refresh {id}: {e}");
        }
    }
}
