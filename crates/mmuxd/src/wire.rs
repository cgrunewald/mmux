//! Daemon wiring for mmux-git (§8, §11) and mmux-plugin-host (§10).
//!
//! - `repo.*` / `worktree.*` / `git.*` / `resource.*` → [`mmux_git::GitService`];
//!   `worktree.create{create_session}` makes a session with one shell;
//!   `worktree.remove` refuses while panes live in the worktree.
//! - `resource.open` streams: DATA channels (file/log follow), FETCH servers
//!   (pages), and `resource.portfwd.open` PORTFWD channels ([`crate::streams`]).
//! - Git events (`git.changed`, `worktree.changed`, `resource.changed`) go to
//!   subscribers; `pane.cwd` / `pane.command_finished` refresh the pane's
//!   worktree; `pane.worktree` follows the cwd.
//! - Repos and worktree ids are journaled (`ext` records `repo/<id>`,
//!   `worktree/<id>`) and re-added on start with the same ids.
//! - Plugins: every daemon event → `dispatch_event`; plugin→daemon requests
//!   (already permission-checked) run as daemon calls; plugin events → bus;
//!   plugin fs roots = registered worktrees.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use mmux_git::ResourceStream;
use mmux_proto::{
    envelope::Event,
    error::{ErrorCode, RpcError},
    events::EventData,
    frame::Frame,
    ids::{RepoId, WorktreeId},
    methods::*,
    model::{PaneKind, PaneState, ResourceKind},
    value::Value,
    ChannelId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    daemon::{ok, rpc, Daemon},
    journal::Rec,
    pane::emit,
    server::ConnCtx,
    streams::{self, Stream, StreamKind},
};

#[derive(Serialize, Deserialize)]
struct RepoRec {
    path: String,
}
#[derive(Serialize, Deserialize)]
struct WorktreeRec {
    path: String,
    repo: RepoId,
}

/// Background tasks; called once from [`Daemon::new`].
pub fn start(
    d: &Arc<Daemon>,
    mut git_events: mpsc::UnboundedReceiver<EventData>,
    plugin_ch: mmux_plugin_host::HostChannels,
    ext: BTreeMap<String, serde_json::Value>,
) {
    // git events → bus (+ journal worktree ids, plugin roots)
    let w = Arc::downgrade(d);
    tokio::spawn(async move {
        while let Some(ev) = git_events.recv().await {
            let Some(d) = w.upgrade() else { break };
            if let EventData::WorktreeChanged(c) = &ev {
                let key = format!("worktree/{}", c.id);
                let value = c.worktree.as_ref().and_then(|wt| serde_json::to_value(WorktreeRec { path: wt.path.clone(), repo: wt.repo_id }).ok());
                d.journal_ext(key, value);
                d.refresh_plugin_roots();
                d.refresh_pane_worktrees();
                if c.worktree.is_none() {
                    d.worktree_gone(c.id); // removed, here or from outside
                }
            }
            emit(&d.events, ev);
        }
    });

    // plugin events → bus
    let mmux_plugin_host::HostChannels { mut requests, mut events } = plugin_ch;
    let w = Arc::downgrade(d);
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            let Some(d) = w.upgrade() else { break };
            emit(&d.events, ev);
        }
    });

    // plugin → daemon requests (permission already checked by the host)
    let w = Arc::downgrade(d);
    tokio::spawn(async move {
        while let Some(req) = requests.recv().await {
            let Some(d) = w.upgrade() else { break };
            tokio::spawn(async move {
                let r = match req.call() {
                    // output stream to the plugin itself (pane.read)
                    Ok(Call::PaneAttach(p)) => d.plugin_attach(&req.plugin, p.pane).await,
                    Ok(Call::PaneDetach(p)) => d.plugin_detach(&req.plugin, p.pane),
                    Ok(call) => {
                        let conn = d.plugin_conn.clone();
                        d.call(&conn, call, &mut Vec::new()).await
                    }
                    Err(e) => Err(e.to_rpc()),
                };
                if r.is_err() {
                    tracing::debug!(plugin = %req.plugin, method = %req.method, err = ?r.as_ref().err().map(|e| &e.message), "plugin request failed");
                }
                let _ = req.reply.send(r);
            });
        }
    });

    // pane cwd/command → worktree + git refresh. Its own bus receiver, so
    // nothing plugins do can delay it (review-2 F1).
    let mut bus = d.events.subscribe();
    let w = Arc::downgrade(d);
    tokio::spawn(async move {
        loop {
            let ev = match bus.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            let Some(d) = w.upgrade() else { break };
            d.on_event(&ev);
        }
    });

    // every daemon event → plugins (permission-gated, per-plugin bounded
    // queues; only a lazy activation is awaited here)
    let mut bus = d.events.subscribe();
    let w = Arc::downgrade(d);
    tokio::spawn(async move {
        loop {
            let ev = match bus.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(count = n, "plugin event fan-out lagged; events not delivered to plugins");
                    continue;
                }
                Err(_) => break,
            };
            let Some(d) = w.upgrade() else { break };
            d.plugins.dispatch_event(&ev.topic, &ev.data).await;
        }
    });

    // restore repos (same repo + worktree ids), then load plugins
    let d2 = d.clone();
    tokio::spawn(async move {
        let mut seeds = Vec::new();
        let mut repos = Vec::new();
        for (k, v) in &ext {
            if let Some(id) = k.strip_prefix("worktree/").and_then(|i| i.parse::<WorktreeId>().ok()) {
                if let Ok(r) = serde_json::from_value::<WorktreeRec>(v.clone()) {
                    seeds.push((PathBuf::from(r.path), id));
                }
            } else if let Some(id) = k.strip_prefix("repo/").and_then(|i| i.parse::<RepoId>().ok()) {
                if let Ok(r) = serde_json::from_value::<RepoRec>(v.clone()) {
                    repos.push((id, r.path));
                }
            }
        }
        d2.git.seed_worktree_ids(seeds);
        for (id, path) in repos {
            if let Err(e) = d2.git.repo_add_with_id(RepoAddParams { path: path.clone() }, Some(id)).await {
                tracing::warn!(path = %path, err = %e, "restore repo");
            }
        }
        d2.refresh_pane_worktrees();
        d2.refresh_plugin_roots();
        let loaded = d2.plugins.load_dir().await;
        if !loaded.is_empty() {
            tracing::info!(count = loaded.len(), "plugins loaded");
        }
    });
}

impl Daemon {
    pub(crate) fn journal_ext(&self, key: String, value: Option<serde_json::Value>) {
        if let Some(j) = &self.journal {
            j.append(Rec::Ext { key, value });
        }
    }

    fn refresh_plugin_roots(&self) {
        self.plugins.set_worktree_roots(self.git.worktrees().into_iter().map(|w| PathBuf::from(w.path)).collect());
    }

    /// Re-derive `pane.worktree` for every pane (worktrees came or went).
    pub(crate) fn refresh_pane_worktrees(&self) {
        let hs: Vec<_> = self.panes.lock().unwrap().values().cloned().collect();
        for h in hs {
            let mut i = h.info.lock().unwrap();
            let cwd = i.pane.osc7_cwd.clone().unwrap_or_else(|| i.pane.cwd.clone());
            i.pane.worktree = self.git.worktree_containing(std::path::Path::new(&cwd));
        }
    }

    /// Daemon reactions to its own events (G7: shell integration feeds git).
    fn on_event(&self, ev: &Event) {
        match ev.data() {
            Ok(EventData::PaneCwd(c)) => {
                let wt = self.git.worktree_containing(std::path::Path::new(&c.cwd));
                if let Some(h) = self.pane(c.pane) {
                    h.info.lock().unwrap().pane.worktree = wt;
                }
                if let Some(wt) = wt {
                    self.git.trigger(wt);
                }
            }
            Ok(EventData::PaneCommandFinished(c)) => {
                if let Some(h) = self.pane(c.pane) {
                    let cwd = {
                        let i = h.info.lock().unwrap();
                        i.pane.osc7_cwd.clone().unwrap_or_else(|| i.pane.cwd.clone())
                    };
                    // the watcher may be off or polling (big repos): refresh
                    // directly; git.changed goes out only if the status changed
                    if let Some(wt) = self.git.worktree_containing(std::path::Path::new(&cwd)) {
                        let g = self.git.clone();
                        tokio::spawn(async move {
                            let _ = g.refresh(wt, false).await;
                        });
                    }
                }
            }
            _ => {}
        }
    }

    /// Any live pane in the worktree (by session or by cwd).
    pub fn has_live_panes(&self, wt: WorktreeId) -> bool {
        let sessions = self.sessions.lock().unwrap().clone();
        self.panes.lock().unwrap().values().any(|h| {
            let i = h.info.lock().unwrap();
            i.pane.state != PaneState::Exited && (i.pane.worktree == Some(wt) || sessions.get(&h.session).and_then(|s| s.worktree_id) == Some(wt))
        })
    }

    pub(crate) async fn git_call(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: Call, tr: &mut Vec<Frame>) -> Result<Value, RpcError> {
        let g = &self.git;
        match call {
            Call::RepoList(_) => ok(&g.repo_list()),
            Call::RepoAdd(p) => {
                let r = g.repo_add(p).await?;
                self.journal_ext(format!("repo/{}", r.id), serde_json::to_value(RepoRec { path: r.path.clone() }).ok());
                self.refresh_pane_worktrees();
                ok(&r)
            }
            Call::RepoRemove(p) => {
                let id = p.id;
                let r = g.repo_remove(p)?;
                self.journal_ext(format!("repo/{id}"), None);
                ok(&r)
            }
            Call::WorktreeList(p) => ok(&g.worktree_list(p).await?),
            Call::WorktreeCreate(p) => {
                let want_session = p.create_session;
                let mut r = g.worktree_create(p).await?;
                if want_session {
                    let name = r.worktree.branch.clone().unwrap_or_else(|| {
                        std::path::Path::new(&r.worktree.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    });
                    let s = self.create_session(name, Some(r.worktree.id), r.worktree.path.clone());
                    self.spawn_detached(s.id, PaneKind::Shell, r.worktree.path.clone())?;
                    r.session = self.sessions.lock().unwrap().get(&s.id).cloned();
                }
                self.refresh_pane_worktrees();
                ok(&r)
            }
            Call::WorktreeRemove(p) => {
                let id = p.id;
                let live = self.has_live_panes(id);
                let r = g.worktree_remove(p, live).await?;
                // bound sessions become dead now, not only when the
                // worktree.changed event comes through (review-2 F4)
                self.worktree_gone(id);
                ok(&r)
            }
            Call::GitStatus(p) => ok(&g.git_status(p).await?),
            Call::GitDiff(p) => ok(&g.git_diff(p).await?),
            Call::GitLog(p) => ok(&g.git_log(p).await?),
            Call::GitStage(p) => ok(&g.git_stage(p).await?),
            Call::GitUnstage(p) => ok(&g.git_unstage(p).await?),
            Call::GitDiscard(p) => ok(&g.git_discard(p).await?),
            Call::GitCommit(p) => ok(&g.git_commit(p).await?),
            Call::GitCheckout(p) => ok(&g.git_checkout(p).await?),
            Call::GitFetch(p) => ok(&g.git_fetch(p).await?),
            Call::ResourceList(p) => ok(&g.resource_list(p).await?),
            Call::ResourceOpen(p) => {
                if conn.internal {
                    return Err(rpc(ErrorCode::PermissionDenied, "resource.open needs a client connection"));
                }
                let mut alloc_err = false;
                let opened = g
                    .resource_open(p, || match conn.alloc.lock().unwrap().allocate() {
                        Some(c) => c,
                        None => {
                            alloc_err = true;
                            ChannelId(0)
                        }
                    })
                    .await?;
                if alloc_err {
                    let _ = g.resource_close(ResourceRef { id: opened.result.id });
                    return Err(rpc(ErrorCode::Busy, "channel ids exhausted; reconnect"));
                }
                let id = opened.result.id;
                conn.resources.lock().unwrap().push(id);
                if let (Some(stream), ResourceContent::Stream { channel, .. }) = (opened.stream, &opened.result.content) {
                    let ch = *channel;
                    let s = match stream {
                        ResourceStream::Data(rx) => {
                            conn.out.open_stream(ch, false);
                            Stream { resource: Some(id), kind: StreamKind::Data, tasks: vec![streams::pump_data(conn.out.clone(), ch, rx)] }
                        }
                        ResourceStream::Fetch(server) => Stream { resource: Some(id), kind: StreamKind::Fetch(server), tasks: vec![] },
                    };
                    conn.streams.lock().unwrap().insert(ch, s);
                }
                ok(&opened.result)
            }
            Call::ResourceClose(p) => {
                let id = p.id;
                let r = g.resource_close(p)?;
                conn.resources.lock().unwrap().retain(|x| *x != id);
                let chans: Vec<ChannelId> = conn.streams.lock().unwrap().iter().filter(|(_, s)| s.resource == Some(id)).map(|(c, _)| *c).collect();
                for ch in chans {
                    self.close_stream(conn, ch, true);
                }
                ok(&r)
            }
            Call::ResourcePortfwdOpen(p) => {
                if conn.internal {
                    return Err(rpc(ErrorCode::PermissionDenied, "portfwd needs a client connection"));
                }
                let port = match p.target()? {
                    PortFwdTarget::Port(port) => port,
                    PortFwdTarget::Resource(rid) => match g.resource_info(rid) {
                        Some((ResourceKind::Url, uri)) => mmux_git::resource::parse_url_port(&uri).ok_or_else(|| rpc(ErrorCode::InvalidParams, "bad url resource"))?,
                        Some(_) => return Err(rpc(ErrorCode::InvalidParams, "resource is not a url")),
                        None => return Err(rpc(ErrorCode::NotFound, format!("resource {rid}"))),
                    },
                };
                if port == 0 {
                    return Err(rpc(ErrorCode::InvalidParams, "port 0"));
                }
                let ch = conn.alloc.lock().unwrap().allocate().ok_or_else(|| rpc(ErrorCode::Busy, "channel ids exhausted; reconnect"))?;
                let s = streams::portfwd(conn.out.clone(), ch, port).await.map_err(|e| rpc(ErrorCode::NotFound, format!("127.0.0.1:{port}: {e}")))?;
                conn.streams.lock().unwrap().insert(ch, s);
                // the client may send this much before our next CREDIT
                tr.push(Frame::credit(ch, streams::PORTFWD_WINDOW));
                ok(&PortFwdOpenResult { channel: ch })
            }
            other => Err(rpc(ErrorCode::UnknownMethod, format!("{} is not a git call", other.method()))),
        }
    }

    /// Drop a stream channel (client CLOSE, resource.close, disconnect).
    pub(crate) fn close_stream(&self, conn: &ConnCtx, ch: ChannelId, echo: bool) -> bool {
        let Some(s) = conn.streams.lock().unwrap().remove(&ch) else { return false };
        drop(s);
        if echo {
            if let Some(f) = streams::close_frame(ch, "closed") {
                conn.out.close_channel(ch, f);
            }
        } else {
            conn.out.drop_channel(ch);
        }
        true
    }

    /// Connection gone: streams and the resources it opened.
    pub(crate) fn conn_streams_gone(&self, conn: &ConnCtx) {
        conn.streams.lock().unwrap().clear();
        for id in std::mem::take(&mut *conn.resources.lock().unwrap()) {
            let _ = self.git.resource_close(ResourceRef { id });
        }
    }
}
