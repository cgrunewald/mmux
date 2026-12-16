//! Wave 7 effect executors that talk to daemons beyond panes:
//!
//! - live inspector resources (diff via `git.diff`, page via `resource.open` + FETCH,
//!   file/log, plugin views via `plugin.view`), refreshed on `git.changed` /
//!   `plugin.view_updated`;
//! - G8 hunk actions (`git.stage/unstage/discard`);
//! - N3 `nvim.open` → attach + focus / insert split;
//! - X4 `plugin.command`;
//! - Y3 worktree "new task" flow with `[repos."<path>"] worktree_root`;
//! - Y4 session layouts (`layout.get/put`, last-write-wins);
//! - I3 `mmux://` scheme over FETCH.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_core::conn::ChanMsg;
use mmux_model::layout::PaneRef;
use mmux_model::layoutsync::{adopt_remote, SessionLayout, SyncNode};
use mmux_model::store::{Intent, PaneInfo, Placement, ResourceBody};
use mmux_proto::frame::FrameKind;
use mmux_proto::ids::{HostId, PaneId, ResourceId, SessionId, WorktreeId};
use mmux_proto::methods::PaneOpenResult;
use mmux_proto::methods::*;
use mmux_proto::model::{DiffScope, HunkId, PaneKind, ResourceKind, Size, Worktree};
use mmux_proto::stream::FetchMsg;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::core::{HostHandle, Inner};
use crate::types::SchemeResponse;

/// A page resource's FETCH channel (one per open page directory).
/// One FETCH response part: (status, mime, body, more).
type FetchPart = (u16, Option<String>, Vec<u8>, bool);
/// An open inspector resource: (host, kind, uri, daemon resource id).
pub type OpenRes = (HostId, String, String, Option<ResourceId>);

pub struct PageChan {
    pub host_id: HostId,
    /// Directory the daemon serves (the page's parent), as written in the uri.
    pub root: String,
    pub channel: mmux_proto::ChannelId,
    pub client: mmux_core::conn::Client,
    pub resource: ResourceId,
    next: AtomicU32,
    waiters: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<FetchPart>>>>,
}

#[derive(Default)]
pub struct Svc {
    picker_generation: AtomicU32,
    /// resource key → (host, kind, uri, daemon resource id)
    pub open: Mutex<HashMap<String, OpenRes>>,
    pub pages: Mutex<Vec<Arc<PageChan>>>,
    /// (host, uri) → worktree (resolved once)
    pub worktrees: Mutex<HashMap<(HostId, String), Worktree>>,
    /// Y4: last layout written or adopted per (host, session).
    pub layouts: Mutex<HashMap<(HostId, SessionId), SessionLayout>>,
    pub layout_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// This app instance (LWW tiebreak).
    pub writer: String,
    /// R-PORTFWD: loopback forwarders per (host, remote port), shared by url tabs.
    pub fwds: Mutex<HashMap<(HostId, u16), mmux_core::conn::PortForward>>,
    /// Fixture-declared per-file line counts for elided diffs ((host, worktree) → path →
    /// (+, −)); live loads keep them so the summary matches the mock.
    pub diff_stats: Mutex<HashMap<(HostId, String), DiffStats>>,
}

impl Svc {
    pub fn new() -> Svc {
        Svc {
            writer: ulid::Ulid::new().to_string(),
            ..Default::default()
        }
    }
}

/// Per-file (+, −) line counts.
pub type DiffStats = std::collections::BTreeMap<String, (u32, u32)>;

fn key(h: HostId, kind: &str, uri: &str) -> String {
    mmux_model::store::resource_key(h, kind, uri)
}

fn jv(v: &Value) -> mmux_proto::Value {
    mmux_proto::value::to_value(v).unwrap_or(mmux_proto::Value::Nil)
}

fn from_pv(v: &mmux_proto::Value) -> Value {
    mmux_proto::value::from_value(v).unwrap_or(Value::Null)
}

/// Wall clock ms (LWW timestamps are compared across machines).
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ------------------------------------------------------------------ worktrees

/// Resolve a diff uri (a worktree id, or a worktree path) to the daemon's worktree.
pub async fn resolve_worktree(
    i: &Arc<Inner>,
    h: &HostHandle,
    uri: &str,
) -> Result<Worktree, String> {
    if let Some(w) = i
        .svc
        .worktrees
        .lock()
        .unwrap()
        .get(&(h.id, uri.to_string()))
    {
        return Ok(w.clone());
    }
    let as_id = uri.parse::<WorktreeId>().ok();
    let repos = h
        .conn
        .call::<m::RepoList>(&Empty {})
        .await
        .map(|r| r.repos)
        .unwrap_or_default();
    for r in repos {
        let Ok(l) = h
            .conn
            .call::<m::WorktreeList>(&WorktreeListParams { repo: r.id })
            .await
        else {
            continue;
        };
        for w in l.worktrees {
            if Some(w.id) == as_id
                || w.path == uri
                || w.path.trim_end_matches('/') == uri.trim_end_matches('/')
            {
                i.svc
                    .worktrees
                    .lock()
                    .unwrap()
                    .insert((h.id, uri.to_string()), w.clone());
                return Ok(w);
            }
        }
    }
    match as_id {
        Some(id) => Ok(Worktree {
            id,
            ..Default::default()
        }),
        None => Err(format!("no worktree at {uri}")),
    }
}

// ------------------------------------------------------------------ resources

pub fn open_resource(i: &Arc<Inner>, host_id: HostId, kind: String, uri: String) {
    let k = key(host_id, &kind, &uri);
    i.svc
        .open
        .lock()
        .unwrap()
        .insert(k, (host_id, kind.clone(), uri.clone(), None));
    let i2 = i.clone();
    i.spawn(async move {
        let Some(h) = i2.host(&host_id) else { return };
        load_resource(&i2, &h, &kind, &uri).await;
    });
}

pub fn close_resource(i: &Arc<Inner>, host_id: HostId, kind: String, uri: String) {
    let k = key(host_id, &kind, &uri);
    let Some((_, _, _, rid)) = i.svc.open.lock().unwrap().remove(&k) else {
        return;
    };
    if kind == "page" {
        i.svc
            .pages
            .lock()
            .unwrap()
            .retain(|p| !(p.host_id == host_id && Some(p.resource) == rid));
    }
    if kind == "url" {
        // last url tab for this (host, port) closed → stop its forwarder
        if let Some((port, _)) = mmux_core::conn::loopback_target(&uri) {
            let still = i.svc.open.lock().unwrap().values().any(|(h, k, u, _)| {
                *h == host_id
                    && k == "url"
                    && mmux_core::conn::loopback_target(u).is_some_and(|(p, _)| p == port)
            });
            if !still {
                if let Some(f) = i.svc.fwds.lock().unwrap().remove(&(host_id, port)) {
                    f.close();
                }
            }
        }
    }
    if let (Some(rid), Some(h)) = (rid, i.host(&host_id)) {
        i.spawn(async move {
            let _ = h
                .conn
                .call::<m::ResourceClose>(&ResourceRef { id: rid })
                .await;
        });
    }
}

fn loaded(i: &Arc<Inner>, host_id: HostId, kind: &str, uri: &str, body: ResourceBody) {
    i.apply(Intent::ResourceLoaded {
        host_id,
        kind: kind.into(),
        uri: uri.into(),
        body,
    });
}

/// Errors replace the body only when nothing was loaded before (fixture content and
/// the last good diff survive a transient failure).
fn failed(i: &Arc<Inner>, host_id: HostId, kind: &str, uri: &str, message: String) {
    tracing::warn!(host = %host_id, kind, uri, err = %message, "resource load failed");
    let k = key(host_id, kind, uri);
    let have =
        i.st.lock()
            .unwrap()
            .app
            .contents
            .get(&k)
            .is_some_and(|b| !matches!(b, ResourceBody::Loading | ResourceBody::Error { .. }));
    if !have {
        loaded(i, host_id, kind, uri, ResourceBody::Error { message });
    }
}

pub async fn load_resource(i: &Arc<Inner>, h: &Arc<HostHandle>, kind: &str, uri: &str) {
    match kind {
        "diff" => load_diff(i, h, uri).await,
        "page" => match open_page(i, h, uri).await {
            Ok(_) => {
                let url = format!("mmux://{}/{}", h.name, uri.trim_start_matches('/'));
                loaded(i, h.id, kind, uri, ResourceBody::Page { url, rev: 0 });
            }
            Err(e) => failed(i, h.id, kind, uri, e),
        },
        "file" | "log" => {
            let rk = if kind == "file" {
                ResourceKind::File
            } else {
                ResourceKind::Log
            };
            match h
                .conn
                .call::<m::ResourceOpen>(&ResourceOpenParams {
                    kind: rk,
                    uri: uri.into(),
                })
                .await
            {
                Ok(r) => {
                    if let Some(e) = i.svc.open.lock().unwrap().get_mut(&key(h.id, kind, uri)) {
                        e.3 = Some(r.id);
                    }
                    match r.content {
                        ResourceContent::Inline { mime, bytes } => loaded(
                            i,
                            h.id,
                            kind,
                            uri,
                            ResourceBody::Text {
                                mime,
                                text: String::from_utf8_lossy(&bytes).into_owned(),
                            },
                        ),
                        ResourceContent::Stream { channel, .. } => {
                            follow_log(i, h, kind, uri, channel).await
                        }
                        ResourceContent::Diff(d) => loaded(
                            i,
                            h.id,
                            kind,
                            uri,
                            ResourceBody::Diff {
                                diff: d,
                                branch: None,
                                staged: false,
                                stats: Default::default(),
                            },
                        ),
                    }
                }
                Err(e) => failed(i, h.id, kind, uri, e.to_string()),
            }
        }
        "url" if uri.starts_with("http://") || uri.starts_with("https://") => {
            match forward_url(i, h, uri).await {
                Ok(url) => loaded(i, h.id, kind, uri, ResourceBody::Page { url, rev: 0 }),
                Err(e) => failed(i, h.id, kind, uri, e),
            }
        }
        "pr" if uri.starts_with("http://") || uri.starts_with("https://") => loaded(
            i,
            h.id,
            kind,
            uri,
            ResourceBody::Page {
                url: uri.into(),
                rev: 0,
            },
        ),
        // M9: `gh:pr/14` — the host renders the PR (markdown) through resource.open
        "pr" => match h
            .conn
            .call::<m::ResourceOpen>(&ResourceOpenParams {
                kind: ResourceKind::Pr,
                uri: uri.into(),
            })
            .await
        {
            Ok(r) => match r.content {
                ResourceContent::Inline { mime, bytes } => loaded(
                    i,
                    h.id,
                    kind,
                    uri,
                    ResourceBody::Text {
                        mime,
                        text: String::from_utf8_lossy(&bytes).into_owned(),
                    },
                ),
                _ => failed(
                    i,
                    h.id,
                    kind,
                    uri,
                    "this host can't show pull requests inline".into(),
                ),
            },
            Err(e) => failed(i, h.id, kind, uri, e.to_string()),
        },
        k if k.starts_with("plugin:") => load_plugin_view(i, h, kind, uri).await,
        _ => failed(i, h.id, kind, uri, format!("can't open {kind} resources")),
    }
}

/// R-PORTFWD: the URL the web view loads for a `url` resource. Loopback URLs on a
/// remote host go through a [`mmux_core::conn::PortForward`] (`http://127.0.0.1:<local>/…`);
/// internet URLs and URLs of the local host (or fixture hosts) load directly.
pub async fn forward_url(i: &Arc<Inner>, h: &Arc<HostHandle>, uri: &str) -> Result<String, String> {
    let Some((port, path)) =
        mmux_core::conn::loopback_target(uri).filter(|_| !h.local && h.fake.is_none())
    else {
        return Ok(uri.to_string());
    };
    let existing = i
        .svc
        .fwds
        .lock()
        .unwrap()
        .get(&(h.id, port))
        .filter(|f| f.is_open())
        .cloned();
    let f = match existing {
        Some(f) => f,
        None => {
            let f = mmux_core::conn::PortForward::start(h.conn.clone(), port)
                .await
                .map_err(|e| format!("can't listen on 127.0.0.1: {e}"))?;
            i.svc.fwds.lock().unwrap().insert((h.id, port), f.clone());
            i.emit_event(json!({"type": "portfwd", "host": h.name, "remote_port": port, "local_port": f.local_port()}));
            f
        }
    };
    let url = f.url(&path);
    Ok(if uri.to_ascii_lowercase().starts_with("https://") {
        url.replacen("http://", "https://", 1)
    } else {
        url
    })
}

/// `pane.open` from a pane on `h` (R-OPEN: `mmux open`, OSC 1337;MmuxOpen, ⌘-click):
/// open the tab on THAT host, focus it, and say so in a toast.
pub fn on_pane_open(i: &Arc<Inner>, h: &Arc<HostHandle>, x: PaneOpenResult) {
    let kind = match x.kind {
        ResourceKind::Page => "page",
        ResourceKind::File => "file",
        ResourceKind::Url => "url",
        _ => return,
    };
    let shown = mmux_model::store::display_uri(kind, &x.uri);
    let short = if kind == "url" {
        shown
    } else {
        x.uri.rsplit('/').next().unwrap_or(&x.uri).to_string()
    };
    i.toast_pub(format!("{} · opening {short}", h.name), "info");
    // f62: `mmux open` / OSC 1337;MmuxOpen / ⌘-click open the tab with the `inspector open` command
    let target = format!("{}:{}", h.name, x.uri);
    i.apply(Intent::Commands { commands: vec![mmux_model::command::Command::Inspector(mmux_model::command::InspectorCmd::Open { kind: kind.into(), target })] });
    i.emit_event(json!({"type": "pane_open", "host": h.name, "pane": x.pane, "kind": kind, "uri": x.uri, "source": x.source}));
}

/// `resource.changed{id}` (R-OPEN live reload): page tabs served by that page's
/// directory channel reload (rev bump); inline file tabs take the new text.
pub fn on_resource_changed(
    i: &Arc<Inner>,
    h: &Arc<HostHandle>,
    id: ResourceId,
    content: Option<ResourceContent>,
) {
    let root = i
        .svc
        .pages
        .lock()
        .unwrap()
        .iter()
        .find(|p| p.host_id == h.id && p.resource == id)
        .map(|p| p.root.clone());
    let open: Vec<OpenRes> = i
        .svc
        .open
        .lock()
        .unwrap()
        .values()
        .filter(|(hid, ..)| *hid == h.id)
        .cloned()
        .collect();
    for (_, kind, uri, rid) in open {
        if kind == "page" && root.as_deref().is_some_and(|r| parent(&uri) == r) {
            let cur =
                i.st.lock()
                    .unwrap()
                    .app
                    .contents
                    .get(&key(h.id, "page", &uri))
                    .cloned();
            if let Some(ResourceBody::Page { url, rev }) = cur {
                loaded(
                    i,
                    h.id,
                    "page",
                    &uri,
                    ResourceBody::Page {
                        url,
                        rev: rev.wrapping_add(1),
                    },
                );
                i.emit_event(json!({"type": "resource_reloaded", "host": h.name, "kind": "page", "uri": uri, "rev": rev.wrapping_add(1)}));
            }
        } else if kind == "file" && rid == Some(id) {
            if let Some(ResourceContent::Inline { mime, bytes }) = &content {
                loaded(
                    i,
                    h.id,
                    "file",
                    &uri,
                    ResourceBody::Text {
                        mime: mime.clone(),
                        text: String::from_utf8_lossy(bytes).into_owned(),
                    },
                );
            }
        }
    }
}

/// DATA stream (log follow): keep the last 256 KiB as text.
async fn follow_log(
    i: &Arc<Inner>,
    h: &Arc<HostHandle>,
    kind: &str,
    uri: &str,
    channel: mmux_proto::ChannelId,
) {
    let Some(c) = h.conn.client() else { return };
    let Ok(mut ch) = c.open_channel(channel).await else {
        return;
    };
    let mut buf: Vec<u8> = Vec::new();
    while let Some(m) = ch.recv().await {
        match m {
            ChanMsg::Data { bytes, .. } => {
                buf.extend_from_slice(&bytes);
                if buf.len() > 256 * 1024 {
                    buf.drain(..buf.len() - 256 * 1024);
                }
                if !i
                    .svc
                    .open
                    .lock()
                    .unwrap()
                    .contains_key(&key(h.id, kind, uri))
                {
                    c.retire_channel(channel);
                    return;
                }
                loaded(
                    i,
                    h.id,
                    kind,
                    uri,
                    ResourceBody::Text {
                        mime: "text/plain".into(),
                        text: String::from_utf8_lossy(&buf).into_owned(),
                    },
                );
            }
            ChanMsg::Close(_) | ChanMsg::Lost(_) => return,
            _ => {}
        }
    }
}

/// Live Changes diff: unstaged changes (all pages); when there are none but staged
/// ones exist, the staged diff (`staged: true`, "Unstage all").
pub async fn load_diff(i: &Arc<Inner>, h: &Arc<HostHandle>, uri: &str) {
    let wt = match resolve_worktree(i, h, uri).await {
        Ok(w) => w,
        Err(e) => return failed(i, h.id, "diff", uri, e),
    };
    let fetch = |scope: DiffScope| {
        let h = h.clone();
        async move {
            let mut out = GitDiffResult::default();
            let mut cursor = None;
            for _ in 0..64 {
                let r = h
                    .conn
                    .call::<m::GitDiff>(&GitDiffParams {
                        worktree: wt.id,
                        scope,
                        cursor: cursor.clone(),
                        ..Default::default()
                    })
                    .await?;
                out.files.extend(r.files);
                cursor = r.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, mmux_core::conn::ConnError>(out)
        }
    };
    let unstaged = match fetch(DiffScope::Unstaged).await {
        Ok(d) => d,
        Err(e) => return failed(i, h.id, "diff", uri, format!("git.diff: {e}")),
    };
    let (diff, staged) = if unstaged.files.is_empty() {
        match fetch(DiffScope::Staged).await {
            Ok(s) if !s.files.is_empty() => (s, true),
            _ => (unstaged, false),
        }
    } else {
        (unstaged, false)
    };
    let branch = wt.branch.clone().or_else(|| {
        let s = i.st.lock().unwrap();
        s.app
            .panes
            .values()
            .find(|p| p.worktree.as_deref() == Some(uri))
            .and_then(|p| p.branch.clone())
    });
    if let Some(e) = i.svc.open.lock().unwrap().get_mut(&key(h.id, "diff", uri)) {
        e.3 = None;
    }
    i.svc
        .worktrees
        .lock()
        .unwrap()
        .insert((h.id, uri.to_string()), wt.clone());
    let stats = i
        .svc
        .diff_stats
        .lock()
        .unwrap()
        .get(&(h.id, uri.to_string()))
        .cloned()
        .unwrap_or_default();
    loaded(
        i,
        h.id,
        "diff",
        uri,
        ResourceBody::Diff {
            diff,
            branch,
            staged,
            stats,
        },
    );
    i.emit_event(json!({"type": "resource_loaded", "host": h.name, "kind": "diff", "uri": uri, "worktree": wt.id.to_string()}));
}

/// `git.changed{worktree}` → reload every open diff of that worktree on that host.
pub fn on_git_changed(i: &Arc<Inner>, h: &Arc<HostHandle>, worktree: WorktreeId) {
    let uris: Vec<String> = {
        let wts = i.svc.worktrees.lock().unwrap();
        i.svc
            .open
            .lock()
            .unwrap()
            .values()
            .filter(|(hid, kind, uri, _)| {
                *hid == h.id
                    && kind == "diff"
                    && (uri.parse::<WorktreeId>().ok() == Some(worktree)
                        || wts
                            .get(&(h.id, uri.clone()))
                            .is_some_and(|w| w.id == worktree))
            })
            .map(|x| x.2.clone())
            .collect()
    };
    for uri in uris {
        let (i, h) = (i.clone(), h.clone());
        i.clone()
            .spawn(async move { load_diff(&i, &h, &uri).await });
    }
}

async fn load_plugin_view(i: &Arc<Inner>, h: &Arc<HostHandle>, kind: &str, uri: &str) {
    let Some((plugin, view)) = mmux_model::pluginview::split_kind(kind) else {
        return failed(
            i,
            h.id,
            kind,
            uri,
            "plugin view kind is plugin:<plugin>.<view>".into(),
        );
    };
    let context = {
        let s = i.st.lock().unwrap();
        let mut c = s.app.plugin_context();
        c["resource"] = json!(uri);
        if !uri.is_empty() {
            c["worktree"] = json!(uri);
        }
        c
    };
    match h
        .conn
        .call::<m::PluginView>(&PluginViewParams {
            plugin,
            view,
            context: jv(&context),
        })
        .await
    {
        Ok(v) => {
            let mut content = from_pv(&v.content);
            if content.get("kind").is_none() {
                let k = serde_json::to_value(v.kind).unwrap_or(Value::Null);
                if let Value::Object(o) = &mut content {
                    o.insert("kind".into(), k);
                } else if let Value::String(t) = &content {
                    content = json!({"kind": "markdown", "text": t});
                }
            }
            loaded(i, h.id, kind, uri, ResourceBody::Plugin { view: content });
        }
        Err(e) => failed(i, h.id, kind, uri, format!("plugin.view: {e}")),
    }
}

/// `plugin.view_updated{plugin, view}` → reload open tabs of that view.
pub fn on_view_updated(i: &Arc<Inner>, h: &Arc<HostHandle>, view: &str) {
    let kind = format!("plugin:{view}");
    let uris: Vec<String> = i
        .svc
        .open
        .lock()
        .unwrap()
        .values()
        .filter(|(hid, k, ..)| *hid == h.id && *k == kind)
        .map(|x| x.2.clone())
        .collect();
    for uri in uris {
        let (i, h, kind) = (i.clone(), h.clone(), kind.clone());
        i.clone()
            .spawn(async move { load_plugin_view(&i, &h, &kind, &uri).await });
    }
}

// ------------------------------------------------------------------ pages / mmux://

fn parent(p: &str) -> String {
    p.rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default()
}

/// Open (or reuse) the FETCH channel serving `page`'s directory.
async fn open_page(
    i: &Arc<Inner>,
    h: &Arc<HostHandle>,
    page: &str,
) -> Result<Arc<PageChan>, String> {
    let root = parent(page);
    if let Some(p) = i
        .svc
        .pages
        .lock()
        .unwrap()
        .iter()
        .find(|p| p.host_id == h.id && p.root == root)
    {
        return Ok(p.clone());
    }
    let r = h
        .conn
        .call::<m::ResourceOpen>(&ResourceOpenParams {
            kind: ResourceKind::Page,
            uri: page.into(),
        })
        .await
        .map_err(|e| e.to_string())?;
    let ResourceContent::Stream {
        channel,
        kind: StreamKind::Fetch,
    } = r.content
    else {
        return Err("daemon didn't open a FETCH stream for the page".into());
    };
    if let Some(e) = i.svc.open.lock().unwrap().get_mut(&key(h.id, "page", page)) {
        e.3 = Some(r.id);
    }
    let client = h.conn.client().ok_or("host not connected")?;
    let mut ch = client
        .open_channel(channel)
        .await
        .map_err(|e| e.to_string())?;
    let waiters: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<_>>>> = Arc::default();
    let pc = Arc::new(PageChan {
        host_id: h.id,
        root,
        channel,
        client,
        resource: r.id,
        next: AtomicU32::new(1),
        waiters: waiters.clone(),
    });
    i.spawn(async move {
        while let Some(m) = ch.recv().await {
            match m {
                ChanMsg::Frame(f) if f.kind == FrameKind::Fetch => {
                    if let Ok(FetchMsg::Response {
                        req,
                        status,
                        mime,
                        body,
                        more,
                    }) = f.fetch_msg()
                    {
                        let w = waiters.lock().unwrap().get(&req).cloned();
                        if let Some(w) = w {
                            let _ = w.send((status, mime, body, more));
                        }
                        if !more {
                            waiters.lock().unwrap().remove(&req);
                        }
                    }
                }
                ChanMsg::Close(_) | ChanMsg::Lost(_) => break,
                _ => {}
            }
        }
        waiters.lock().unwrap().clear();
    });
    i.svc.pages.lock().unwrap().push(pc.clone());
    Ok(pc)
}

async fn page_get(pc: &PageChan, rel: &str) -> Result<(u16, String, Vec<u8>), String> {
    let req = pc.next.fetch_add(1, Ordering::SeqCst);
    let (tx, mut rx) = mpsc::unbounded_channel();
    pc.waiters.lock().unwrap().insert(req, tx);
    let f = mmux_proto::frame::Frame::fetch(
        pc.channel,
        &FetchMsg::Request {
            req,
            path: rel.into(),
        },
    )
    .map_err(|e| e.to_string())?;
    pc.client.send_frame(f).await.map_err(|e| e.to_string())?;
    let mut body = Vec::new();
    let mut st = (502u16, None);
    loop {
        let r = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .map_err(|_| "FETCH timeout".to_string())?;
        let Some((status, mime, b, more)) = r else {
            return Err("FETCH channel closed".into());
        };
        st = (status, mime.or(st.1));
        body.extend(b);
        if !more {
            break;
        }
    }
    Ok((st.0, st.1.unwrap_or_default(), body))
}

/// `mmux://<host>/<path>` → bytes over FETCH (blocking; called off the main thread).
pub fn scheme_fetch(i: &Arc<Inner>, host: &str, path: &str) -> SchemeResponse {
    let not = |status: i32, msg: String| SchemeResponse {
        status,
        mime: "text/plain".into(),
        body: msg.into_bytes(),
    };
    let Some(h) = ({
        let s = i.st.lock().unwrap();
        s.app.host_by_name(host)
    })
    .and_then(|id| i.host(&id)) else {
        return not(502, format!("host {host} is not connected"));
    };
    // `/~/x` → `~/x`
    let path = if path.starts_with("/~") {
        path[1..].to_string()
    } else {
        path.to_string()
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let i2 = i.clone();
    let path2 = path.clone();
    i.rt.spawn(async move {
        let path = path2;
        let existing = i2
            .svc
            .pages
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.host_id == h.id && path.starts_with(&format!("{}/", p.root)))
            .cloned();
        let pc = match existing {
            Some(p) => Ok(p),
            None => open_page(&i2, &h, &path).await,
        };
        let r = match pc {
            Ok(pc) => {
                let rel = path[pc.root.len()..].trim_start_matches('/').to_string();
                page_get(&pc, &rel).await
            }
            Err(e) => Ok((404, "text/plain".into(), e.into_bytes())),
        };
        let _ = tx.send(r);
    });
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok((status, mime, body))) => {
            let mime = if mime.is_empty() {
                crate::scheme::mime_for(&path).to_string()
            } else {
                mime
            };
            SchemeResponse {
                status: status as i32,
                mime,
                body,
            }
        }
        Ok(Err(e)) => not(502, e),
        Err(_) => not(504, "FETCH timed out".into()),
    }
}

// ------------------------------------------------------------------ git actions

pub fn git_apply(
    i: &Arc<Inner>,
    host_id: HostId,
    uri: String,
    op: String,
    paths: Vec<String>,
    hunks: Vec<String>,
) {
    let i2 = i.clone();
    i.spawn(async move {
        let Some(h) = i2.host(&host_id) else { return i2.toast_pub(format!("git {op}: host not connected"), "error") };
        let wt = match resolve_worktree(&i2, &h, &uri).await {
            Ok(w) => w,
            Err(e) => return i2.toast_pub(format!("git {op}: {e}"), "error"),
        };
        let p = GitStageParams { worktree: wt.id, paths: paths.clone(), hunks: hunks.iter().map(|x| HunkId(x.clone())).collect() };
        let r = match op.as_str() {
            "stage" => h.conn.call::<m::GitStage>(&p).await.map(|_| ()),
            "unstage" => h.conn.call::<m::GitUnstage>(&p).await.map(|_| ()),
            "discard" => h.conn.call::<m::GitDiscard>(&p).await.map(|_| ()),
            o => return i2.toast_pub(format!("unknown git op {o}"), "error"),
        };
        match r {
            Ok(()) => {
                i2.emit_event(json!({"type": "git", "op": op, "host": h.name, "worktree": wt.id.to_string(), "paths": paths, "hunks": hunks}));
                load_diff(&i2, &h, &uri).await;
            }
            Err(e) => i2.toast_pub(format!("git {op}: {e}"), "error"),
        }
    });
}

// ------------------------------------------------------------------ nvim

pub fn nvim_open(i: &Arc<Inner>, host_id: HostId, uri: String, path: String, line: Option<u32>) {
    let i2 = i.clone();
    let busy = crate::core::Busy::new(i);
    i.spawn(async move {
        let _busy = busy;
        let Some(h) = i2.host(&host_id) else { return i2.toast_pub("nvim open: host not connected".into(), "error") };
        let wt = match resolve_worktree(&i2, &h, &uri).await {
            Ok(w) => w,
            Err(e) => return i2.toast_pub(format!("nvim open: {e}"), "error"),
        };
        let r = match h.conn.call::<m::NvimOpen>(&NvimOpenParams { worktree: wt.id, path: path.clone(), line, col: None }).await {
            Ok(r) => r,
            Err(e) => return i2.toast_pub(format!("nvim open: {e}"), "error"),
        };
        let pref = PaneRef::new(host_id, r.pane);
        ensure_attached(&i2, &h, pref, PaneKind::Nvim, Some(wt.id)).await;
        i2.apply(Intent::NvimOpened { host_id, pane: r.pane, spawned: r.spawned });
        i2.emit_event(json!({"type": "nvim_open", "host": h.name, "pane": crate::core::pane_key(&pref), "path": path, "line": line, "spawned": r.spawned}));
    });
}

/// Attach a daemon pane the app doesn't show yet (nvim panes, synced layouts).
pub async fn ensure_attached(
    i: &Arc<Inner>,
    h: &Arc<HostHandle>,
    pref: PaneRef,
    kind: PaneKind,
    wt: Option<WorktreeId>,
) -> bool {
    if i.pane(&pref).is_some() {
        return true;
    }
    let (c, r) =
        i.st.lock()
            .unwrap()
            .app
            .sizes
            .get(&pref)
            .copied()
            .unwrap_or((80, 24));
    match tokio::time::timeout(
        Duration::from_secs(10),
        h.conn.attach(pref.pane_id, Some(Size { cols: c, rows: r })),
    )
    .await
    {
        Ok(Ok(ap)) => {
            i.attach_pane(pref, c, r, ap);
            let have = i.st.lock().unwrap().app.panes.contains_key(&pref);
            if !have {
                i.apply(Intent::PaneUpdate {
                    pane: pref,
                    info: PaneInfo {
                        pane: Some(pref),
                        kind,
                        worktree: wt.map(|w| w.to_string()),
                        ..Default::default()
                    },
                });
            }
            true
        }
        _ => false,
    }
}

// ------------------------------------------------------------------ plugins

pub fn plugin_call(
    i: &Arc<Inner>,
    host_id: Option<HostId>,
    plugin: String,
    command: String,
    args: Value,
    context: Value,
) {
    let i2 = i.clone();
    i.spawn(async move {
        let h = host_id.and_then(|h| i2.host(&h)).or_else(|| i2.hosts.lock().unwrap().values().find(|h| h.local).cloned());
        let Some(h) = h else { return i2.toast_pub(format!("plugin {plugin}: no host"), "error") };
        let p = PluginCommandParams { plugin: plugin.clone(), command: command.clone(), args: jv(&args), context: jv(&context) };
        match h.conn.call::<m::PluginCommand>(&p).await {
            Ok(r) => i2.emit_event(json!({"type": "plugin_result", "host": h.name, "plugin": plugin, "command": command, "result": from_pv(&r.result)})),
            Err(e) => i2.toast_pub(format!("{command}: {e}"), "error"),
        }
    });
}

// ------------------------------------------------------------------ worktree new (Y3)

/// `[repos."<path>"] worktree_root` for a repo (paths compared with `~` expanded).
pub fn worktree_root(cfg: &mmux_model::config::Config, repo_path: &str) -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let exp = |p: &str| {
        if let Some(r) = p.strip_prefix("~/") {
            format!("{home}/{r}")
        } else {
            p.to_string()
        }
    };
    let rp = exp(repo_path);
    cfg.repos
        .iter()
        .find(|(k, _)| exp(k).trim_end_matches('/') == rp.trim_end_matches('/'))
        .and_then(|(_, r)| r.worktree_root.clone())
}

pub fn worktree_new(
    i: &Arc<Inner>,
    host_id: HostId,
    cwd: String,
    branch: Option<String>,
    base: Option<String>,
    prompt: bool,
) {
    let Some(branch) = branch else {
        if prompt {
            i.effect(mmux_model::store::Effect::PromptText {
                title: "Branch for the new worktree".into(),
                command: "worktree new --branch".into(),
            });
        } else {
            i.toast_pub("worktree new: --branch is required".into(), "error");
        }
        return;
    };
    let i2 = i.clone();
    i.spawn(async move {
        let Some(h) = i2.host(&host_id) else { return i2.toast_pub("worktree new: host not connected".into(), "error") };
        let repo = match h.conn.call::<m::RepoAdd>(&RepoAddParams { path: cwd.clone() }).await {
            Ok(r) => r,
            Err(e) => return i2.toast_pub(format!("worktree new: {e}"), "error"),
        };
        let root = {
            let s = i2.st.lock().unwrap();
            worktree_root(&s.app.active.config, &repo.path)
        };
        let path = root.map(|r| format!("{}/{branch}", r.trim_end_matches('/')));
        let res = match h.conn.call::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: branch.clone(), base, path, create_session: true }).await {
            Ok(r) => r,
            Err(e) => return i2.toast_pub(format!("worktree new: {e}"), "error"),
        };
        let sess = res.session.as_ref().map(|s| s.name.clone()).unwrap_or_else(|| branch.clone());
        let (cols, rows) = {
            let s = i2.st.lock().unwrap();
            let g = s.app.grid();
            (g.w.max(1) as u16, (g.h - 1).max(1) as u16)
        };
        match i2.spawn_pane(host_id, PaneKind::Shell, Some(res.worktree.path.clone()), vec![], cols, rows, Some(&sess)).await {
            Ok((p, mut info)) => {
                info.worktree = Some(res.worktree.id.to_string());
                info.branch = res.worktree.branch.clone();
                info.session_name = Some(sess.clone());
                let req = i2.mutate(|s| {
                    let ws = s.ws_index();
                    s.reserve_spawn(Placement::NewTab { workspace: ws })
                });
                i2.apply(Intent::PaneSpawned { request: req, pane: p });
                i2.apply(Intent::PaneUpdate { pane: p, info });
            }
            Err(e) => i2.toast_pub(format!("worktree new: {e}"), "error"),
        }
        i2.apply(Intent::WorktreeCreated { host_id, path: res.worktree.path.clone() });
        i2.emit_event(json!({"type": "worktree_created", "host": h.name, "path": res.worktree.path, "branch": branch}));
    });
}

// ------------------------------------------------------------------ layouts (Y4)

/// Debounced: put every session-scoped tab whose arrangement changed.
pub fn schedule_layout_sync(i: &Arc<Inner>) {
    let w = Arc::downgrade(i);
    let h = i.rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(i) = w.upgrade() {
            sync_layouts(&i).await;
        }
    });
    if let Some(old) = i.svc.layout_timer.lock().unwrap().replace(h) {
        old.abort();
    }
}

pub async fn sync_layouts(i: &Arc<Inner>) {
    let tabs = i.st.lock().unwrap().app.session_tabs();
    for (host_id, sid, _tab, name, node, focused) in tabs {
        let Some(h) = i.host(&host_id) else { continue };
        if h.fake.is_none() && !h.local && h.conn.client().is_none() {
            continue;
        }
        let l = SessionLayout::new(
            &node,
            &name,
            Some(focused.pane_id),
            wall_ms(),
            &i.svc.writer,
        );
        let same = i
            .svc
            .layouts
            .lock()
            .unwrap()
            .get(&(host_id, sid))
            .is_some_and(|o| o.same_shape(&l));
        if same {
            continue;
        }
        i.svc
            .layouts
            .lock()
            .unwrap()
            .insert((host_id, sid), l.clone());
        match h.conn.call::<m::LayoutPut>(&LayoutPutParams { session: sid, blob: l.encode() }).await {
            Ok(_) => i.emit_event(json!({"type": "layout_put", "host": h.name, "session": sid.to_string(), "updated_ms": l.updated_ms})),
            Err(e) => tracing::debug!(err = %e, "layout.put failed"),
        }
    }
}

/// A session's layout arrived (session.changed from another client): adopt it if it
/// wins LWW and this app shows that session.
pub async fn on_remote_layout(i: &Arc<Inner>, h: &Arc<HostHandle>, s: &mmux_proto::model::Session) {
    let Some(remote) = s.layout_blob.as_deref().and_then(SessionLayout::decode) else {
        return;
    };
    if remote.writer == i.svc.writer {
        return;
    }
    let shown = {
        let st = i.st.lock().unwrap();
        st.app
            .session_tabs()
            .iter()
            .any(|t| t.0 == h.id && t.1 == s.id)
            || st.app.synced_tabs.values().any(|v| *v == (h.id, s.id))
    };
    if !shown {
        return;
    }
    let local = i.svc.layouts.lock().unwrap().get(&(h.id, s.id)).cloned();
    if !adopt_remote(local.as_ref(), Some(&remote)) {
        return;
    }
    adopt(i, h, s.id, remote, &s.panes).await;
}

async fn adopt(
    i: &Arc<Inner>,
    h: &Arc<HostHandle>,
    sid: SessionId,
    l: SessionLayout,
    alive: &[PaneId],
) {
    let Some(node) = l.root.to_node(h.id, Some(alive)) else {
        return;
    };
    let mut attached = vec![];
    for p in node.leaves() {
        if ensure_attached(i, h, p, PaneKind::Shell, None).await {
            attached.push(p.pane_id);
        }
    }
    let Some(node) = l.root.to_node(h.id, Some(&attached)) else {
        return;
    };
    let mut l2 = SessionLayout::new(&node, &l.name, l.focused, l.updated_ms, &l.writer);
    l2.root = SyncNode::from_node(&node);
    i.svc
        .layouts
        .lock()
        .unwrap()
        .insert((h.id, sid), l2.clone());
    i.apply(Intent::SessionLayoutLoaded {
        host_id: h.id,
        session: sid,
        layout: l2,
    });
    i.emit_event(json!({"type": "layout_adopted", "host": h.name, "session": sid.to_string(), "writer": l.writer}));
}

/// `session attach <name>`: layout.get → that layout (else the session's panes side by
/// side, else a new shell in the session).
pub fn session_attach(i: &Arc<Inner>, host_id: HostId, name: String) {
    let i2 = i.clone();
    let busy = crate::core::Busy::new(i);
    i.spawn(async move {
        let _busy = busy;
        let Some(h) = i2.host(&host_id) else {
            return i2.toast_pub("session attach: host not connected".into(), "error");
        };
        let list = match h.conn.call::<m::SessionList>(&Empty {}).await {
            Ok(l) => l.sessions,
            Err(e) => return i2.toast_pub(format!("session attach: {e}"), "error"),
        };
        let Some(s) = list
            .into_iter()
            .find(|s| s.name == name || s.id.to_string() == name || name.strip_prefix("pane:").is_some_and(|p| s.panes.iter().any(|x| x.to_string() == p)))
        else {
            return i2.toast_pub(format!("no session `{name}` on {}", h.name), "error");
        };
        let blob = h
            .conn
            .call::<m::LayoutGet>(&mmux_proto::methods::SessionRef { session: s.id })
            .await
            .ok()
            .and_then(|r| r.blob);
        let l = blob.as_deref().and_then(SessionLayout::decode).or_else(|| {
            (!s.panes.is_empty()).then(|| SessionLayout {
                v: mmux_model::layoutsync::BLOB_VERSION,
                updated_ms: 0,
                writer: String::new(),
                name: s.name.clone(),
                focused: s.panes.first().copied(),
                root: if s.panes.len() == 1 {
                    SyncNode::Leaf { pane: s.panes[0] }
                } else {
                    SyncNode::Split {
                        dir: mmux_model::layout::Axis::H,
                        ratios: vec![1.0 / s.panes.len() as f64; s.panes.len()],
                        children: s
                            .panes
                            .iter()
                            .map(|p| SyncNode::Leaf { pane: *p })
                            .collect(),
                        accordion: false,
                    }
                },
            })
        });
        match l {
            Some(l) => adopt(&i2, &h, s.id, l, &s.panes).await,
            None => {
                let (cols, rows) = {
                    let st = i2.st.lock().unwrap();
                    let g = st.app.grid();
                    (g.w.max(1) as u16, (g.h - 1).max(1) as u16)
                };
                // R3 N13: start in the session's worktree and show its branch (daemon session cwd,
                // else what the app knows about the session)
                let known = {
                    let st = i2.st.lock().unwrap();
                    st.app
                        .sessions
                        .iter()
                        .find(|x| x.host_id == host_id && x.name == s.name)
                        .map(|x| (x.cwd.clone(), x.branch.clone()))
                };
                let cwd = Some(s.cwd.clone())
                    .filter(|c| !c.is_empty())
                    .or_else(|| known.as_ref().and_then(|k| k.0.clone()));
                match i2
                    .spawn_pane(
                        host_id,
                        PaneKind::Shell,
                        cwd.clone(),
                        vec![],
                        cols,
                        rows,
                        Some(&s.name),
                    )
                    .await
                {
                    Ok((p, mut info)) => {
                        if let Some(c) = cwd.filter(|_| info.cwd.is_empty() || info.cwd == "~") {
                            info.cwd = c;
                        }
                        if info.branch.is_none() {
                            info.branch = known.and_then(|k| k.1);
                        }
                        info.session_name = Some(s.name.clone());
                        let req = i2.mutate(|st| {
                            let ws = st.ws_index();
                            st.reserve_spawn(Placement::NewTab { workspace: ws })
                        });
                        i2.apply(Intent::PaneSpawned {
                            request: req,
                            pane: p,
                        });
                        i2.apply(Intent::PaneUpdate { pane: p, info });
                    }
                    Err(e) => i2.toast_pub(format!("session attach: {e}"), "error"),
                }
            }
        }
        i2.emit_event(json!({"type": "session_attached", "host": h.name, "session": s.name}));
    });
}

/// A host (re)connected: load the resources that are open on it (restored tabs whose
/// host was still connecting showed "Loading" until something reopened them).
pub fn reload_host(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    let open: Vec<(String, String)> = i
        .svc
        .open
        .lock()
        .unwrap()
        .values()
        .filter(|(hid, ..)| *hid == h.id)
        .map(|(_, k, u, _)| (k.clone(), u.clone()))
        .collect();
    for (kind, uri) in open {
        let (i2, h2) = (i.clone(), h.clone());
        i.spawn(async move { load_resource(&i2, &h2, &kind, &uri).await });
    }
}

/// Stream independent batches into the picker as each root returns. Only the
/// focused machine receives its pane's cwd, never another machine's path.
/// The ordinary catalog request also works against older daemons.
pub fn picker_search(i: &Arc<Inner>) {
    let (generation, urls, query, focused, scope, cwd, hosts) = {
        let s = i.st.lock().unwrap();
        let Some(p) = s.app.picker.as_ref() else { return };
        let hosts: Vec<HostId> = s.app.hosts.values()
            .filter(|h| h.state == mmux_model::store::ConnState::Connected)
            .map(|h| h.id)
            .collect();
        let (urls, query) = p.search();
        let generation = i.svc.picker_generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let cwd = s.app.focused_info().map(|p| p.cwd.clone()).unwrap_or_default();
        (generation, urls, query.to_owned(), s.app.focused_pane().map(|p| p.host_id), s.app.active.config.ui.picker_scope, cwd, hosts)
    };
    for hid in hosts {
        let Some(h) = i.host(&hid) else { continue };
        let mut roots = vec![None];
        if !urls && Some(hid) == focused {
            roots.extend(scope.extra_roots(&cwd).into_iter().map(Some));
        }
        let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
        for root in roots {
            let (i2, h, first) = (i.clone(), h.clone(), first.clone());
            let params = ResourceListParams {
                kind: urls.then_some(ResourceKind::Url),
                query: query.clone(),
                root,
            };
            i.spawn(async move {
                // Coalesce fast typing before starting remote directory walks.
                if !params.query.is_empty() {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                if i2.svc.picker_generation.load(Ordering::Relaxed) != generation {
                    return;
                }
                let Ok(list) = h.conn.call::<m::ResourceList>(&params).await else { return };
                i2.mutate(|app| {
                    if app.picker.is_none() || app.active.config.ui.picker_scope != scope || i2.svc.picker_generation.load(Ordering::Relaxed) != generation {
                        return;
                    }
                    if first.swap(false, Ordering::Relaxed) {
                        app.picker_catalog.retain(|e| e.host_id != hid);
                    }
                    app.picker_catalog.extend(list.resources.into_iter().map(|e| mmux_model::store::PickerEntry {
                        host_id: hid,
                        title: if e.resource.kind == ResourceKind::Diff { format!("Changes · {}", e.title) } else { e.title },
                        kind: e.resource.kind.to_string(),
                        uri: e.resource.uri,
                        path: e.detail.map(|d| mmux_model::store::tilde(&d)).unwrap_or_default(),
                    }));
                });
            });
        }
    }
}
