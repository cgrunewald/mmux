//! Inspector resources (§11): `resource.list` over files, worktrees, logs and
//! listening ports; `resource.open` -> inline content or a stream;
//! `resource.changed` from fs watches; FETCH serving of a page's directory
//! with safe path resolution.
//!
//! URI forms (this crate defines them; the app treats them as opaque):
//! - `file`, `page`, `log`: absolute path on the host.
//! - `diff`: `<worktree-id>[?scope=unstaged|staged|ref[&base=<rev>]]`.
//! - `url`: `http://127.0.0.1:<port>/` (also accepts `:<port>` / `<port>`).

use std::{
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use mmux_proto::{
    channel::ChannelId,
    events::{EventData, ResourceChanged},
    ids::{ResourceId, WorktreeId},
    methods::{
        Empty, GitDiffParams, ResourceContent, ResourceEntry, ResourceListParams,
        ResourceListResult, ResourceOpenParams, ResourceOpenResult, ResourceRef, StreamKind,
    },
    model::{DiffScope, Resource, ResourceKind},
    stream::FetchMsg,
};
use notify::Watcher;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    err::{blocking, busy, internal, invalid, not_found, Result},
    ports,
    service::{GitService, NativeWatcher},
};

/// Inline content above this goes out as a DATA stream instead (CTRL
/// responses stay well under the 1 MiB frame cap).
pub const INLINE_MAX: usize = 256 * 1024;
/// FETCH response body chunk (several `Response`s with `more` for larger files).
pub const FETCH_CHUNK: usize = 256 * 1024;
/// Initial tail sent when following a log.
pub const LOG_TAIL: u64 = 64 * 1024;
/// Max entries returned by `resource.list`.
pub const LIST_MAX: usize = 200;
/// Max entries walked per root by `resource.list`.
const WALK_MAX: usize = 50_000;

pub(crate) struct ResEntry {
    pub kind: ResourceKind,
    pub uri: String,
    pub worktree: Option<WorktreeId>,
    /// Owns the file watcher (armed inside it, dropped off-thread: see
    /// [`GitService::arm_file_watcher`]); aborted on drop.
    task: Option<JoinHandle<()>>,
    /// Set once the file watcher is armed (`resource_watching`).
    armed: Arc<AtomicBool>,
}

impl ResEntry {
    pub fn follows_worktree(&self, id: WorktreeId) -> bool {
        self.kind == ResourceKind::Diff && self.worktree == Some(id)
    }
}

impl Drop for ResEntry {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// What `resource.open` produced. The daemon sends `result` as the
/// response and, for streams, pumps `stream` on `result.content.channel`.
#[derive(Debug)]
pub struct OpenedResource {
    pub result: ResourceOpenResult,
    pub stream: Option<ResourceStream>,
}

#[derive(Debug)]
pub enum ResourceStream {
    /// DATA frames: the file's current content (logs: last 64 KiB), then appends.
    Data(mpsc::Receiver<Vec<u8>>),
    /// Answer FETCH requests on the channel with [`FetchServer::handle`].
    Fetch(FetchServer),
}

// ------------------------------------------------------------------ FETCH

/// Serves files under one directory (a page's directory) by relative path.
#[derive(Debug, Clone)]
pub struct FetchServer {
    root: PathBuf,
}

impl FetchServer {
    /// `root` must exist; it is canonicalized (symlinks resolved) once.
    pub fn new(root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a request path safely: no absolute paths, no `..`, no NUL,
    /// and the canonical target (after symlinks) must stay under the root.
    /// `Err(403)` for escapes, `Err(404)` when missing.
    pub fn resolve(&self, req_path: &str) -> std::result::Result<PathBuf, u16> {
        let path = req_path.split(['?', '#']).next().unwrap_or("");
        let decoded = percent_decode(path).ok_or(403u16)?;
        if decoded.contains('\0') || decoded.contains('\\') {
            return Err(403);
        }
        let rel = decoded.trim_start_matches('/');
        let mut clean = PathBuf::new();
        for c in Path::new(rel).components() {
            match c {
                Component::Normal(x) => clean.push(x),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(403)
                }
            }
        }
        let mut full = self.root.join(&clean);
        if full.is_dir() {
            full.push("index.html");
        }
        let canon = full.canonicalize().map_err(|_| 404u16)?;
        if !canon.starts_with(&self.root) {
            return Err(403);
        }
        if !canon.is_file() {
            return Err(404);
        }
        Ok(canon)
    }

    /// Answer one FETCH message (blocking file read). Non-requests are ignored.
    pub fn handle(&self, msg: &FetchMsg) -> Vec<FetchMsg> {
        let FetchMsg::Request { req, path } = msg else {
            return Vec::new();
        };
        let err = |status: u16| {
            vec![FetchMsg::Response {
                req: *req,
                status,
                mime: None,
                body: Vec::new(),
                more: false,
            }]
        };
        let full = match self.resolve(path) {
            Ok(p) => p,
            Err(s) => return err(s),
        };
        let Ok(body) = std::fs::read(&full) else {
            return err(404);
        };
        let mime = Some(mime_for(&full).to_owned());
        if body.is_empty() {
            return vec![FetchMsg::Response {
                req: *req,
                status: 200,
                mime,
                body,
                more: false,
            }];
        }
        let n = body.chunks(FETCH_CHUNK).count();
        body.chunks(FETCH_CHUNK)
            .enumerate()
            .map(|(i, c)| FetchMsg::Response {
                req: *req,
                status: 200,
                mime: if i == 0 { mime.clone() } else { None },
                body: c.to_vec(),
                more: i + 1 < n,
            })
            .collect()
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn mime_for(p: &Path) -> &'static str {
    match p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("md") => "text/markdown",
        _ => "text/plain",
    }
}

fn kind_for_file(p: &Path) -> ResourceKind {
    match p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => ResourceKind::Page,
        Some("log") => ResourceKind::Log,
        _ => ResourceKind::File,
    }
}

/// Case-insensitive subsequence match; `Some(score)` (lower = better).
pub fn fuzzy(query: &str, hay: &str) -> Option<usize> {
    if query.is_empty() {
        return Some(0);
    }
    let q = query.to_lowercase();
    let h = hay.to_lowercase();
    if let Some(pos) = h.find(&q) {
        return Some(pos);
    }
    let mut it = h.chars();
    let mut gaps = 0;
    for qc in q.chars() {
        loop {
            match it.next() {
                Some(c) if c == qc => break,
                Some(_) => gaps += 1,
                None => return None,
            }
        }
    }
    Some(1000 + gaps)
}

/// `diff` resource uri -> diff params.
pub fn parse_diff_uri(uri: &str) -> Result<GitDiffParams> {
    let (id, q) = uri.split_once('?').unwrap_or((uri, ""));
    let worktree = id
        .parse()
        .map_err(|_| invalid(format!("bad worktree id in diff uri {uri:?}")))?;
    let mut p = GitDiffParams {
        worktree,
        ..Default::default()
    };
    for kv in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let v = percent_decode(v).ok_or_else(|| invalid("bad diff uri escape"))?;
        match k {
            "scope" => {
                p.scope = match v.as_str() {
                    "unstaged" => DiffScope::Unstaged,
                    "staged" => DiffScope::Staged,
                    "ref" => DiffScope::Ref,
                    _ => return Err(invalid(format!("bad diff scope {v:?}"))),
                }
            }
            "base" => p.base = Some(v),
            _ => {}
        }
    }
    Ok(p)
}

/// `pr` resource uri: `<worktree id>` (the pull request of the checked-out
/// branch), `<worktree id>#<number>` or `<worktree id>?number=<n>`.
pub fn parse_pr_uri(uri: &str) -> Result<(WorktreeId, Option<u64>)> {
    let (id, num) = match uri.split_once('#') {
        Some((id, n)) => (id, Some(n)),
        None => match uri.split_once('?') {
            Some((id, q)) => (id, q.split('&').find_map(|kv| kv.strip_prefix("number="))),
            None => (uri, None),
        },
    };
    let wt = id
        .parse()
        .map_err(|_| invalid(format!("bad worktree id in pr uri {uri:?}")))?;
    let n = match num {
        Some(n) => Some(
            n.parse::<u64>()
                .map_err(|_| invalid(format!("bad pull request number in pr uri {uri:?}")))?,
        ),
        None => None,
    };
    Ok((wt, n))
}

/// Fields `gh pr view --json` returns for a `pr` resource.
const PR_FIELDS: &str =
    "number,title,state,isDraft,url,author,headRefName,baseRefName,body,reviewDecision,statusCheckRollup,updatedAt";

/// `gh pr view [n] --json ...` in `dir`; stdout (JSON) on success. A missing
/// `gh` is a clear NotFound, not a spawn error.
async fn gh_pr_view(gh: &Path, dir: &Path, number: Option<u64>) -> Result<Vec<u8>> {
    let mut c = tokio::process::Command::new(gh);
    c.arg("pr").arg("view");
    if let Some(n) = number {
        c.arg(n.to_string());
    }
    c.args(["--json", PR_FIELDS])
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found(format!(
                "pr resources need the GitHub CLI: `{}` was not found on this host's PATH (install gh and run `gh auth login`)",
                gh.display()
            )))
        }
        Err(e) => {
            tracing::warn!(cmd = "gh", sub = "pr view", err = %e, "gh spawn failed");
            return Err(internal(format!("spawn {}: {e}", gh.display())));
        }
    };
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| {
            tracing::warn!(cmd = "gh", sub = "pr view", dur_ms = 30_000u64, "gh pr view timed out");
            busy("gh pr view timed out after 30s")
        })?
        .map_err(|e| internal(format!("gh: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        tracing::debug!(cmd = "gh", sub = "pr view", code = ?out.status.code(), "gh pr view failed");
        return Err(not_found(format!("gh pr view: {err}")));
    }
    Ok(out.stdout)
}

/// `url` resource uri -> port.
pub fn parse_url_port(uri: &str) -> Option<u16> {
    let s = uri.trim();
    let s = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
        .unwrap_or(s);
    let host_port = s.split('/').next().unwrap_or("");
    let port = host_port
        .rsplit_once(':')
        .map(|(_, p)| p)
        .unwrap_or(host_port);
    port.parse().ok()
}

fn read_tail(path: &Path, max: u64) -> std::io::Result<(Vec<u8>, u64)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let end = start + buf.len() as u64;
    Ok((buf, end))
}

impl GitService {
    /// `resource.list{kind?, query, root?}`.
    pub async fn resource_list(&self, p: ResourceListParams) -> Result<ResourceListResult> {
        let host = self.config().host_id;
        let want = |k: &ResourceKind| p.kind.as_ref().is_none_or(|w| w == k);
        let mut scored: Vec<(usize, ResourceEntry)> = Vec::new();
        let scoped = p.root.is_some();
        let worktrees: Vec<_> = self
            .lock()
            .worktrees
            .values()
            .map(|w| w.wt.clone())
            .collect();

        if !scoped && want(&ResourceKind::Diff) {
            for w in &worktrees {
                let title = w
                    .branch
                    .clone()
                    .unwrap_or_else(|| w.path.rsplit('/').next().unwrap_or("").to_owned());
                if let Some(s) = fuzzy(&p.query, &format!("{title} {}", w.path)) {
                    scored.push((
                        s,
                        ResourceEntry {
                            resource: Resource {
                                host_id: host,
                                kind: ResourceKind::Diff,
                                uri: w.id.to_string(),
                            },
                            title,
                            detail: Some(w.path.clone()),
                        },
                    ));
                }
            }
        }
        let want_files =
            want(&ResourceKind::File) || want(&ResourceKind::Page) || want(&ResourceKind::Log);
        if want_files {
            let (roots, log_dirs) = if let Some(root) = &p.root {
                let path = if root == "~" || root.starts_with("~/") {
                    let home = std::env::var_os("HOME").ok_or_else(|| not_found("HOME is unset"))?;
                    PathBuf::from(home).join(root.trim_start_matches('~').trim_start_matches('/'))
                } else {
                    PathBuf::from(root)
                };
                if !path.is_absolute() {
                    return Err(invalid("resource root must be absolute or under ~"));
                }
                (vec![(path, String::new())], Vec::new())
            } else {
                let roots = worktrees.iter()
                    .map(|w| (PathBuf::from(&w.path), w.branch.clone().unwrap_or_default()))
                    .collect();
                (roots, self.config().log_dirs.clone())
            };
            let query = p.query.clone();
            let kind = p.kind.clone();
            let found =
                blocking(move || Ok(walk_files(&roots, &log_dirs, &query, kind.as_ref(), scoped))).await?;
            for (s, path, kind, detail) in found {
                scored.push((
                    s,
                    ResourceEntry {
                        resource: Resource {
                            host_id: host,
                            kind,
                            uri: path.to_string_lossy().into_owned(),
                        },
                        title: path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        detail: Some(detail),
                    },
                ));
            }
        }
        if !scoped && want(&ResourceKind::Url) {
            let uid = p.kind.is_none().then(|| unsafe { libc::geteuid() });
            let ports = blocking(move || Ok(ports::listeners_for_user(uid))).await?;
            for lp in ports {
                let uri = format!("http://127.0.0.1:{}/", lp.port);
                let title = format!(":{}", lp.port);
                let detail = match (&lp.command, lp.pid) {
                    (Some(c), Some(pid)) => format!("{c} ({pid}) on {}", lp.addr),
                    _ => format!("listening on {}", lp.addr),
                };
                if let Some(s) = fuzzy(&p.query, &format!("{title} {detail}")) {
                    scored.push((
                        s,
                        ResourceEntry {
                            resource: Resource {
                                host_id: host,
                                kind: ResourceKind::Url,
                                uri,
                            },
                            title,
                            detail: Some(detail),
                        },
                    ));
                }
            }
        }
        scored.sort_by(|a, b| {
            (a.1.resource.kind == ResourceKind::Url, a.0, &a.1.title)
                .cmp(&(b.1.resource.kind == ResourceKind::Url, b.0, &b.1.title))
        });
        Ok(ResourceListResult {
            resources: scored.into_iter().take(LIST_MAX).map(|(_, e)| e).collect(),
        })
    }

    /// `resource.open{kind, uri}`. `alloc` is called (once) when the content
    /// is a stream, to get the new channel id from the connection.
    pub async fn resource_open(
        &self,
        p: ResourceOpenParams,
        alloc: impl FnOnce() -> ChannelId,
    ) -> Result<OpenedResource> {
        let id = ResourceId::new();
        let mut entry = ResEntry {
            kind: p.kind.clone(),
            uri: p.uri.clone(),
            worktree: None,
            task: None,
            armed: Arc::new(AtomicBool::new(false)),
        };
        let (content, stream) = match &p.kind {
            ResourceKind::Diff => {
                let params = parse_diff_uri(&p.uri)?;
                entry.worktree = Some(params.worktree);
                (ResourceContent::Diff(self.git_diff(params).await?), None)
            }
            ResourceKind::Page => {
                let path = abs_path(&p.uri)?;
                if !path.is_file() {
                    return Err(not_found(format!("{}", path.display())));
                }
                let dir = path.parent().unwrap_or(Path::new("/"));
                let server = FetchServer::new(dir).map_err(|e| not_found(e.to_string()))?;
                // live reload (R-OPEN): `resource.changed{content: None}` when the page file changes
                entry.task = Some(self.watch_file(id, path.clone(), false, entry.armed.clone())?);
                let ch = alloc();
                (
                    ResourceContent::Stream {
                        channel: ch,
                        kind: StreamKind::Fetch,
                    },
                    Some(ResourceStream::Fetch(server)),
                )
            }
            ResourceKind::File | ResourceKind::Log => {
                let path = abs_path(&p.uri)?;
                let md = std::fs::metadata(&path)
                    .map_err(|e| not_found(format!("{}: {e}", path.display())))?;
                if !md.is_file() {
                    return Err(invalid(format!("{} is not a file", path.display())));
                }
                if p.kind == ResourceKind::File && (md.len() as usize) <= INLINE_MAX {
                    let bytes = std::fs::read(&path).map_err(|e| not_found(e.to_string()))?;
                    entry.task = Some(self.watch_file(id, path.clone(), true, entry.armed.clone())?);
                    (
                        ResourceContent::Inline {
                            mime: mime_for(&path).to_owned(),
                            bytes,
                        },
                        None,
                    )
                } else {
                    let tail = if p.kind == ResourceKind::Log {
                        LOG_TAIL
                    } else {
                        u64::MAX
                    };
                    let (rx, t) = self.follow_file(path, tail, entry.armed.clone())?;
                    entry.task = Some(t);
                    let ch = alloc();
                    (
                        ResourceContent::Stream {
                            channel: ch,
                            kind: StreamKind::Data,
                        },
                        Some(ResourceStream::Data(rx)),
                    )
                }
            }
            ResourceKind::Url => {
                let port = parse_url_port(&p.uri)
                    .ok_or_else(|| invalid(format!("bad url resource {:?}", p.uri)))?;
                let uri = format!("http://127.0.0.1:{port}/");
                (
                    ResourceContent::Inline {
                        mime: "text/uri-list".into(),
                        bytes: uri.into_bytes(),
                    },
                    None,
                )
            }
            ResourceKind::Pr => {
                let (worktree, number) = parse_pr_uri(&p.uri)?;
                entry.worktree = Some(worktree);
                let dir = self.wt_path(worktree)?;
                let json = gh_pr_view(&self.inner.cfg.gh_program, &dir, number).await?;
                (
                    ResourceContent::Inline {
                        mime: "application/json".into(),
                        bytes: json,
                    },
                    None,
                )
            }
            other => {
                return Err(invalid(format!(
                    "resource kind {other} is not served by the git service"
                )))
            }
        };
        self.lock().resources.insert(id, entry);
        Ok(OpenedResource {
            result: ResourceOpenResult { id, content },
            stream,
        })
    }

    /// `resource.close{id}`: stops watches/streams.
    pub fn resource_close(&self, p: ResourceRef) -> Result<Empty> {
        self.lock()
            .resources
            .remove(&p.id)
            .ok_or_else(|| not_found(format!("resource {}", p.id)))?;
        Ok(Empty {})
    }

    /// Whether resource `id`'s file watcher is armed (File / Page / Log; see
    /// `arm_file_watcher`). Tests that edit the file and expect
    /// `resource.changed` within a short window wait for this first.
    pub fn resource_watching(&self, id: ResourceId) -> bool {
        self.lock().resources.get(&id).is_some_and(|r| r.armed.load(Ordering::SeqCst))
    }

    /// Open resources (for diagnostics/tests).
    pub fn resource_count(&self) -> usize {
        self.lock().resources.len()
    }

    /// `(kind, uri)` of an open resource (journal: opened inspector tabs).
    pub fn resource_info(&self, id: ResourceId) -> Option<(ResourceKind, String)> {
        self.lock()
            .resources
            .get(&id)
            .map(|r| (r.kind.clone(), r.uri.clone()))
    }

    /// Watch one file; on change emit `resource.changed` with new inline
    /// content (or `None` = refetch when it grew past [`INLINE_MAX`], and
    /// always `None` when `!inline`: pages reload over FETCH).
    fn watch_file(
        &self,
        id: ResourceId,
        path: PathBuf,
        inline: bool,
        armed: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        let (tx, mut rx) = mpsc::unbounded_channel::<()>();
        let canon = path.canonicalize().map_err(|e| not_found(e.to_string()))?;
        let svc = weak(self);
        let debounce = self.config().debounce;
        let arm = self.arm_file_watcher(canon, tx, armed);
        let task = tokio::spawn(async move {
            let _watch = arm.await;
            while rx.recv().await.is_some() {
                tokio::time::sleep(debounce).await;
                while rx.try_recv().is_ok() {}
                let Some(inner) = svc.upgrade() else { return };
                let svc2 = GitService { inner };
                let content = match std::fs::read(&path) {
                    Ok(b) if inline && b.len() <= INLINE_MAX => Some(ResourceContent::Inline {
                        mime: mime_for(&path).to_owned(),
                        bytes: b,
                    }),
                    _ => None,
                };
                svc2.emit(EventData::ResourceChanged(ResourceChanged { id, content }));
            }
        });
        Ok(task)
    }

    /// Arm a watcher on `path` (its parent directory, events for `path` only)
    /// that sends `()` on `tx`. Awaited inside the resource's own task, never
    /// on the `resource.open` path: registering with the OS (FSEvents:
    /// fseventsd, 10 s to minutes under build load) made `resource.open` miss
    /// 20 s client timeouts. If `path` changed while the watcher armed, `tx`
    /// gets one `()` so that change is reported too. `None`: no watcher (the
    /// resource still works, without live updates). The watcher is a
    /// [`NativeWatcher`]: dropped off-thread when the task is aborted.
    fn arm_file_watcher(
        &self,
        path: PathBuf,
        tx: mpsc::UnboundedSender<()>,
        armed: Arc<AtomicBool>,
    ) -> impl std::future::Future<Output = Option<NativeWatcher>> + Send + 'static {
        let (arm_delay, drop_delay) = (self.config().watch_arm_delay, self.config().watch_drop_delay);
        let stamp = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        let before = stamp(&path);
        async move {
            let p = path.clone();
            let t2 = tx.clone();
            let w = tokio::task::spawn_blocking(move || {
                std::thread::sleep(arm_delay);
                file_watcher(&p, t2)
            })
            .await;
            match w {
                Ok(Ok(w)) => {
                    if stamp(&path) != before {
                        let _ = tx.send(());
                    }
                    armed.store(true, Ordering::SeqCst);
                    Some(NativeWatcher::new(w, drop_delay))
                }
                Ok(Err(e)) => {
                    tracing::debug!("watch {}: {e}", path.display());
                    None
                }
                Err(e) => {
                    tracing::debug!("watch {}: task: {e}", path.display());
                    None
                }
            }
        }
    }

    /// Stream a file: its content from `len - tail`, then appended bytes.
    /// Truncation restarts from 0.
    fn follow_file(
        &self,
        path: PathBuf,
        tail: u64,
        armed: Arc<AtomicBool>,
    ) -> Result<(mpsc::Receiver<Vec<u8>>, JoinHandle<()>)> {
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        let (ntx, mut nrx) = mpsc::unbounded_channel::<()>();
        let canon = path.canonicalize().map_err(|e| not_found(e.to_string()))?;
        // armed in the background; the 1 s poll below covers the meantime
        let arm = tokio::spawn(self.arm_file_watcher(canon, ntx, armed));
        let task = tokio::spawn(async move {
            let _watch = AbortOnDrop(arm);
            let (first, mut off) = match read_tail(&path, tail) {
                Ok(x) => x,
                Err(_) => return,
            };
            for c in first.chunks(FETCH_CHUNK) {
                if tx.send(c.to_vec()).await.is_err() {
                    return;
                }
            }
            loop {
                // notify wakeups plus a 1 s poll as a safety net.
                let _ = tokio::time::timeout(Duration::from_secs(1), nrx.recv()).await;
                let p = path.clone();
                let start = off;
                let r = tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, u64)> {
                    let mut f = std::fs::File::open(&p)?;
                    let len = f.metadata()?.len();
                    let from = if len < start { 0 } else { start };
                    f.seek(SeekFrom::Start(from))?;
                    let mut buf = Vec::new();
                    f.read_to_end(&mut buf)?;
                    Ok((buf, from))
                })
                .await;
                let Ok(Ok((buf, from))) = r else { continue };
                off = from + buf.len() as u64;
                for c in buf.chunks(FETCH_CHUNK) {
                    if tx.send(c.to_vec()).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok((rx, task))
    }
}

/// Aborts the arming task with the stream task (its watcher then drops off-thread).
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) { self.0.abort(); }
}

fn weak(s: &GitService) -> std::sync::Weak<crate::service::Inner> {
    std::sync::Arc::downgrade(&s.inner)
}

fn abs_path(uri: &str) -> Result<PathBuf> {
    let s = uri.strip_prefix("file://").unwrap_or(uri);
    let p = PathBuf::from(s);
    if !p.is_absolute() {
        return Err(invalid(format!(
            "resource uri must be an absolute path: {uri:?}"
        )));
    }
    Ok(p)
}

/// Watch the parent directory of `path`, forwarding events for `path` only.
fn file_watcher(path: &Path, tx: mpsc::UnboundedSender<()>) -> Result<notify::RecommendedWatcher> {
    let canon = path.canonicalize().map_err(|e| not_found(e.to_string()))?;
    let target = canon.clone();
    let cfg = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
    let mut w = notify::RecommendedWatcher::new(
        move |ev: notify::Result<notify::Event>| {
            if let Ok(ev) = ev {
                if ev.paths.iter().any(|p| p == &target) {
                    let _ = tx.send(());
                }
            }
        },
        cfg,
    )
    .map_err(|e| crate::err::internal(e.to_string()))?;
    let dir = canon.parent().unwrap_or(Path::new("/"));
    w.watch(dir, notify::RecursiveMode::NonRecursive)
        .map_err(|e| crate::err::internal(e.to_string()))?;
    Ok(w)
}

/// Walk worktrees (gitignore-aware) and log dirs for file/page/log resources.
fn walk_files(
    roots: &[(PathBuf, String)],
    log_dirs: &[PathBuf],
    query: &str,
    kind: Option<&ResourceKind>,
    scoped: bool,
) -> Vec<(usize, PathBuf, ResourceKind, String)> {
    // Bound memory even for the empty query. Keep the best hits as the
    // iterator yields paths, including better matches late in a large tree.
    let mut out = std::collections::BTreeMap::new();
    let mut push = |s: usize, path: PathBuf, k: ResourceKind, detail: String| {
        let name = path.file_name().unwrap_or_default().to_owned();
        out.insert((s, name, path), (k, detail));
        if out.len() > LIST_MAX {
            out.pop_last();
        }
    };
    let keep = |k: &ResourceKind| kind.is_none_or(|w| w == k);
    for (root, branch) in roots {
        let walk = ignore::WalkBuilder::new(root)
            .hidden(scoped)
            .git_ignore(true)
            .git_exclude(true)
            .parents(scoped)
            .require_git(false)
            .filter_entry(|e| e.file_name() != ".git")
            .build();
        for e in walk.take(WALK_MAX).flatten() {
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let rel = e
                .path()
                .strip_prefix(root)
                .unwrap_or(e.path())
                .to_string_lossy()
                .into_owned();
            let k = kind_for_file(e.path());
            // A page or log is also listable as a plain file.
            let k = if kind == Some(&ResourceKind::File) {
                ResourceKind::File
            } else {
                k
            };
            if !keep(&k) {
                continue;
            }
            if let Some(s) = fuzzy(query, &rel) {
                let detail = if scoped {
                    e.path().to_string_lossy().into_owned()
                } else if branch.is_empty() {
                    rel
                } else {
                    format!("{branch}: {rel}")
                };
                let score = if scoped && query.is_empty() { e.depth() } else { s };
                push(score, e.path().to_owned(), k, detail);
            }
        }
    }
    if keep(&ResourceKind::Log) {
        for d in log_dirs {
            let Ok(rd) = std::fs::read_dir(d) else {
                continue;
            };
            for e in rd.take(WALK_MAX).flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                let name = p.to_string_lossy().into_owned();
                if let Some(s) = fuzzy(query, &name) {
                    push(s, p, ResourceKind::Log, d.to_string_lossy().into_owned());
                }
            }
        }
    }
    out.into_iter().map(|((score, _, path), (k, detail))| (score, path, k, detail)).collect()
}
