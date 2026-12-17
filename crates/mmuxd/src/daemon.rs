//! Session model, method dispatch, event bus and size policy (§4, §6, task D4);
//! journal + restore (§15, Y1/Y5–Y7); nvim routing (§9, N1/N2).
//!
//! Git/worktree/resource methods are served by [`crate::wire`] (mmux-git),
//! plugin methods by mmux-plugin-host.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use mmux_proto::{
    envelope::{Event, Request},
    error::{ErrorCode, RpcError},
    events::{self, EventData},
    handshake::{caps, Welcome, PROTO_VERSION},
    ids::{HostId, PaneId, SessionId, WorktreeId},
    methods::*,
    model::{HostInfo, Pane, PaneKind, PaneState, Session, SessionState, Size},
    value::{to_value, Value},
    frame::Frame,
    ChannelId,
};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::{
    config::{self, DaemonConfig, RestoreAction},
    journal::{Journal, Rec, SessionRec, State},
    nvim::{self, NvimPane},
    outq::ConnOut,
    pane::{self, emit, PaneCmd, PaneHandle, PaneInfo, PaneNote, StartOpts, Subscriber, View},
    pty, shellint,
    server::ConnCtx,
    snapwire,
};

/// Daemon configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub socket: PathBuf,
    /// Host id, log, journal, screen files, nvim sessions.
    pub state_dir: PathBuf,
    /// Where the shell integration is installed; `None` disables injection.
    pub shell_integration_dir: Option<PathBuf>,
    /// Peer uid accepted on the socket (§16). Defaults to the daemon's uid.
    pub allowed_uid: u32,
    /// Shell for `pane.spawn` without argv. Default: `$SHELL`, passwd, `/bin/sh`.
    pub default_shell: Option<String>,
    /// `daemon.toml`.
    pub daemon: DaemonConfig,
    /// Journal + restore on start (§15).
    pub persist: bool,
    /// CTRL requests per second per connection (token bucket), and burst.
    pub ctrl_rate: (u32, u32),
    /// Start fs watchers for registered worktrees (§8).
    pub git_watch: bool,
    /// Plugins dir; `None` = `~/.local/share/mmux/plugins`.
    pub plugins_dir: Option<PathBuf>,
    /// Re-exec handoff (H1): adopt these sessions/panes instead of restoring
    /// from the journal.
    pub handoff: Option<Arc<crate::handoff::Manifest>>,
    /// Set in every pane's environment over the daemon's own (a spawn's `env` still wins).
    /// Empty for a real daemon; in-process tests give each daemon its own `HOME`, so pane
    /// shells don't read the user's rc files or share (and lock) the user's shell history.
    pub pane_env: Vec<(String, String)>,
}

impl Config {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            state_dir: crate::paths::state_dir(),
            shell_integration_dir: Some(shellint::default_dir()),
            allowed_uid: unsafe { libc::getuid() },
            default_shell: None,
            daemon: DaemonConfig::default(),
            persist: true,
            ctrl_rate: (500, 1000),
            git_watch: true,
            plugins_dir: None,
            handoff: None,
            pane_env: Vec::new(),
        }
    }

    pub fn runtime_dir(&self) -> PathBuf { self.socket.parent().map(Path::to_path_buf).unwrap_or_else(crate::paths::runtime_dir) }
}

pub struct Daemon {
    pub cfg: Config,
    pub host_id: HostId,
    pub started_at: u64,
    pub hostname: String,
    /// Daemon events fanned out to subscribed connections (`host.subscribe`).
    pub events: broadcast::Sender<Event>,
    /// The bus (docs/relay.html): sinks, listeners, the attached relay.
    pub bus: Arc<crate::bus::Bus>,
    /// Hook bundles under `<data_dir>/hooks/`.
    pub hooks: Arc<crate::hooks::Hooks>,
    /// Bridge listeners (`relay.listen`).
    pub rports: Arc<crate::rport::RPorts>,
    pub(crate) sessions: Mutex<BTreeMap<SessionId, Session>>,
    /// Per-session `[restore] scrollback` override.
    session_scrollback: Mutex<HashMap<SessionId, bool>>,
    pub(crate) panes: Mutex<HashMap<PaneId, Arc<PaneHandle>>>,
    pub(crate) nvims: Mutex<HashMap<PaneId, Arc<NvimPane>>>,
    notes: mpsc::UnboundedSender<PaneNote>,
    activity: AtomicU64,
    next_conn: AtomicU64,
    pub(crate) journal: Option<Journal>,
    shutting_down: AtomicBool,
    conns: Mutex<HashMap<u64, std::sync::Weak<ConnOut>>>,
    /// Repos, worktrees, live status, resources (§8, §11).
    pub git: mmux_git::GitService,
    /// Plugins (§10).
    pub plugins: mmux_plugin_host::PluginHost,
    /// Caller context for plugin→daemon requests.
    pub(crate) plugin_conn: Arc<ConnCtx>,
    /// Plugin `pane.attach` output streams: (plugin, pane) → (generation, stop).
    #[allow(clippy::type_complexity)]
    plugin_streams: Mutex<HashMap<(String, PaneId), (u64, oneshot::Sender<()>)>>,
    /// Client connections that sent requests (for `client.list`, §4 Client).
    clients: Mutex<HashMap<u64, std::sync::Weak<ConnCtx>>>,
    /// `pane.open` rate limits (R-OPEN).
    open_limits: crate::open::Limits,
    /// Pane labels, agent status, `t<n>` addresses (h10).
    pub(crate) labels: crate::labels::Labels,
    /// Agent tracking (`agent.*`).
    pub agents: crate::agents::Agents,
    /// Paste uploads (`file.put.*`).
    pub files: crate::files::Files,
    /// Clipboard bridge (`clip.*`).
    pub clip: crate::clip::Clip,
    /// Fleet apps (harness/apps/CONTRACTS.md): fleet docs, supervisor, bundles, app sockets.
    pub apps: Arc<crate::apps::Apps>,
    /// Link sessions per fabric (CONTRACTS §5, f22).
    pub net: Arc<crate::net::Net>,
}

pub(crate) fn rpc(code: ErrorCode, msg: impl Into<String>) -> RpcError { RpcError::new(code, msg) }

pub(crate) fn ok<T: Serialize>(v: &T) -> Result<Value, RpcError> { to_value(v).map_err(|e| e.to_rpc()) }


/// Environment overrides that look like secrets are never saved (§16).
/// GH #20: `app:<app>/<name>`, the session `agents.start({session_name})` makes for one job (not the
/// app's shared `app:<app>`).
pub fn is_job_session(name: &str) -> bool { name.strip_prefix("app:").and_then(|r| r.split_once('/')).is_some_and(|(app, job)| !app.is_empty() && !job.is_empty()) }

pub fn is_secret_env(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    ["TOKEN", "_KEY", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"].iter().any(|s| u.contains(s)) || u.ends_with("KEY")
}

/// Local `HH:MM`.
fn local_hhmm() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// What to spawn.
struct SpawnReq {
    id: PaneId,
    session: SessionId,
    kind: PaneKind,
    argv: Option<Vec<String>>,
    cwd: String,
    env: BTreeMap<String, String>,
    size: Size,
    private: bool,
}

impl Daemon {
    /// Must be called inside a tokio runtime. Recovers the journal and
    /// restores sessions/panes when `cfg.persist`.
    pub fn new(mut cfg: Config) -> Arc<Self> {
        let handoff = cfg.handoff.take();
        if let Err(e) = crate::paths::ensure_private_dir(&cfg.state_dir) {
            tracing::warn!(dir = %cfg.state_dir.display(), err = %e, "state dir");
        }
        let host_id = load_host_id(&cfg.state_dir);
        if let Some(dir) = &cfg.shell_integration_dir {
            if let Err(e) = shellint::install(dir) {
                tracing::warn!(dir = %dir.display(), err = %e, "shell integration install failed");
            }
        }
        let (journal, state) = if cfg.persist {
            match Journal::open(&cfg.state_dir) {
                Ok((j, s)) => (Some(j), s),
                Err(e) => {
                    tracing::error!(dir = %cfg.state_dir.display(), err = %e, "journal open failed; persistence disabled");
                    (None, State::default())
                }
            }
        } else {
            (None, State::default())
        };
        let (events_tx, _) = broadcast::channel(4096);
        let (notes, mut notes_rx) = mpsc::unbounded_channel();
        let mut gc = mmux_git::Config { host_id, watch: cfg.git_watch, ..Default::default() };
        cfg.daemon.git.apply(&mut gc); // [git] watch budget + per-repo worktree roots (review-2 F14)
        let (git, git_events) = mmux_git::GitService::new(gc);
        let plugins_dir = cfg.plugins_dir.clone().unwrap_or_else(|| crate::paths::data_dir().join("plugins"));
        // hooks live next to the plugins dir (`<data_dir>/hooks`, docs/relay.html)
        let data_dir = plugins_dir.parent().map(Path::to_path_buf).unwrap_or_else(crate::paths::data_dir);
        let bus = crate::bus::Bus::new(&cfg.state_dir);
        let apps = crate::apps::Apps::new(&cfg, bus.clone());
        let net = crate::net::Net::new(bus.clone());
        let agents = crate::agents::Agents::new(cfg.daemon.agents.clone());
        let hooks = crate::hooks::Hooks::load(&data_dir);
        let _ = std::fs::create_dir_all(&plugins_dir);
        let mut hc = mmux_plugin_host::HostConfig::new(plugins_dir);
        hc.host_version = crate::VERSION.to_owned();
        let (plugins, plugin_ch) = mmux_plugin_host::PluginHost::new(hc);
        let (pout, _prx) = ConnOut::new(0);
        let plugin_conn = Arc::new(ConnCtx::new(0, Arc::new(pout), true));
        let d = Arc::new(Self {
            cfg,
            host_id,
            started_at: crate::now_ms(),
            hostname: hostname(),
            events: events_tx,
            bus,
            hooks,
            rports: crate::rport::RPorts::new(),
            sessions: Mutex::new(BTreeMap::new()),
            session_scrollback: Mutex::new(HashMap::new()),
            panes: Mutex::new(HashMap::new()),
            nvims: Mutex::new(HashMap::new()),
            notes,
            activity: AtomicU64::new(1),
            next_conn: AtomicU64::new(1),
            journal,
            shutting_down: AtomicBool::new(false),
            conns: Mutex::new(HashMap::new()),
            git,
            plugins,
            plugin_conn,
            plugin_streams: Mutex::new(HashMap::new()),
            clients: Mutex::new(HashMap::new()),
            open_limits: Default::default(),
            labels: Default::default(),
            agents,
            files: Default::default(),
            clip: Default::default(),
            apps,
            net,
        });
        d.hooks.bind(&d); // hooks.rs: MMUXD_SOCKET / MMUX_NODE for hook runs (bead 05, one-line exception)
        d.bus.set_sinks("hooks", d.hooks.sinks());
        crate::busplugins::watch(&d.bus, &d.plugins);
        let ext = state.ext.clone();
        d.load_labels(&state, handoff.is_some());
        let weak = Arc::downgrade(&d);
        tokio::spawn(async move {
            while let Some(n) = notes_rx.recv().await {
                let Some(d) = weak.upgrade() else { break };
                if d.shutting_down.load(Ordering::Relaxed) {
                    continue; // panes die with the daemon; keep them journaled as running
                }
                match n {
                    PaneNote::Dirty(id) => d.journal_pane(id),
                    PaneNote::Exited(id) => d.on_pane_exit(id),
                    PaneNote::AgentStatus(id, state, app) => d.on_agent_status(id, state, app),
                    PaneNote::AgentEnded(id, app) => d.agents_on_osc_end(id, app),
                    PaneNote::AgentScreen { pane, output_bytes, last_output_ms, last_input_ms, tail, .. } => d.agents_on_screen(pane, output_bytes, last_output_ms, last_input_ms, tail),
                    PaneNote::Open(id, target) => {
                        let p = PaneOpenParams { pane: id, target, cwd: None, source: "osc".into() };
                        if let Err(e) = d.pane_open(p) {
                            tracing::info!(pane = %id, err = %e.message, "OSC MmuxOpen refused");
                        }
                    }
                }
            }
        });
        {
            // agents: process scan, engine timers, coalesced emission
            let weak = Arc::downgrade(&d);
            tokio::spawn(async move {
                let mut t = tokio::time::interval(Duration::from_millis(250));
                loop {
                    t.tick().await;
                    let Some(d) = weak.upgrade() else { break };
                    d.agents_tick(crate::now_ms());
                }
            });
        }
        if d.journal.is_some() {
            let weak = Arc::downgrade(&d);
            tokio::spawn(async move {
                let mut t = tokio::time::interval(Duration::from_millis(250));
                loop {
                    t.tick().await;
                    let Some(d) = weak.upgrade() else { break };
                    if !d.journal.as_ref().is_some_and(|j| j.is_dirty()) {
                        continue; // idle: no blocking-pool hop
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Some(j) = &d.journal {
                            if let Err(e) = j.sync() {
                                tracing::error!(err = %e, "journal fsync");
                            }
                        }
                    })
                    .await;
                }
            });
        }
        match handoff {
            Some(m) => d.adopt(Arc::unwrap_or_clone(m), false),
            None if d.journal.is_some() => d.restore(state),
            None => {}
        }
        crate::wire::start(&d, git_events, plugin_ch, ext);
        d.apps.bind(&d); // f02 one-line exception: app sockets need the daemon
        d.net.bind(&d); // f22: link sessions per fabric from the held network doc, ping handler, net.link ticker
        d.apps.reconcile(); // start the instances the newest placement puts here (f02)
        d
    }

    pub fn next_conn_id(&self) -> u64 { self.next_conn.fetch_add(1, Ordering::Relaxed) }

    pub fn register_conn(&self, out: &Arc<ConnOut>) {
        let mut c = self.conns.lock().unwrap();
        c.retain(|_, w| w.strong_count() > 0);
        c.insert(out.id, Arc::downgrade(out));
    }

    /// No sessions and no client connections (`exit_empty`, §15).
    pub fn is_empty(&self) -> bool {
        self.sessions.lock().unwrap().is_empty() && self.conns.lock().unwrap().values().all(|w| w.strong_count() == 0)
    }

    /// A live connection's output queue (tests, diagnostics).
    pub fn conn_out(&self, id: u64) -> Option<Arc<ConnOut>> { self.conns.lock().unwrap().get(&id).and_then(|w| w.upgrade()) }

    /// `(conn id, queued CTRL bytes, dropped events)` for live connections.
    pub fn conn_stats(&self) -> Vec<(u64, usize, u64)> {
        self.conns
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, w)| w.upgrade().map(|o| {
                let (b, d) = o.ctrl_stats();
                (*id, b, d)
            }))
            .collect()
    }

    fn tick(&self) -> u64 { self.activity.fetch_add(1, Ordering::Relaxed) }

    pub fn caps() -> Vec<String> {
        let paste = [(crate::files::IMPLEMENTED, caps::FILES), (crate::clip::IMPLEMENTED, caps::CLIP)].into_iter().filter_map(|(on, c)| on.then_some(c));
        let fleet = [caps::FLEET, caps::APPS, caps::BUNDLES2, caps::NET, caps::APP_CONFIG];
        [caps::RESUME, caps::NVIM, caps::GIT, caps::RESOURCES, caps::FETCH, caps::PORTFWD, caps::PLUGINS, caps::RELAY, caps::AGENTS, caps::AGENTS_ICASE].into_iter().chain(paste).chain(fleet).map(|s| s.to_owned()).collect()
    }

    /// [`Daemon::caps`] minus the fleet caps when `[apps] enabled = false`.
    pub fn advertised_caps(&self) -> Vec<String> {
        let mut c = Self::caps();
        if !self.apps.enabled() {
            c.retain(|c| ![caps::FLEET, caps::APPS, caps::BUNDLES2, caps::NET, caps::APP_CONFIG].contains(&c.as_str()));
        }
        c
    }

    pub fn welcome(&self) -> Welcome {
        Welcome {
            proto: PROTO_VERSION,
            daemon_version: crate::VERSION.to_owned(),
            host_id: self.host_id,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            caps: self.advertised_caps(),
            ghostty_rev: crate::ghostty_rev().to_owned(),
        }
    }

    pub fn pane(&self, id: PaneId) -> Option<Arc<PaneHandle>> { self.panes.lock().unwrap().get(&id).cloned() }

    pub fn sessions(&self) -> Vec<Session> { self.sessions.lock().unwrap().values().cloned().collect() }

    /// `pane.list` (raw method): every pane's model (title, cwd, size, state), by id.
    fn pane_list_call(&self, call: &Call) -> Option<Result<Value, RpcError>> {
        let r = mmux_proto::methods::raw::decode::<mmux_proto::methods::raw::PaneList>(call)?;
        Some(r.map_err(|e| e.to_rpc()).and_then(|_| {
            let handles: Vec<Arc<PaneHandle>> = self.panes.lock().unwrap().values().cloned().collect();
            let mut panes: Vec<_> = handles.iter().map(|h| h.info.lock().unwrap().pane.clone()).collect();
            panes.sort_by_key(|p| p.id);
            ok(&mmux_proto::methods::PaneListResult { panes })
        }))
    }

    fn pane_or_404(&self, id: PaneId) -> Result<Arc<PaneHandle>, RpcError> {
        self.pane(id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {id}")))
    }

    // ------------------------------------------------------------ journal

    fn vt_path(&self, id: PaneId) -> PathBuf { self.cfg.state_dir.join("panes").join(format!("{id}.vt")) }

    fn scrollback_enabled(&self, session: SessionId) -> bool {
        self.session_scrollback.lock().unwrap().get(&session).copied().unwrap_or(self.cfg.daemon.restore.scrollback)
    }

    /// Screen file for a pane, or None if it must not be saved.
    fn pane_vt_path(&self, session: SessionId, id: PaneId, private: bool) -> Option<PathBuf> {
        (self.journal.is_some() && !private && self.scrollback_enabled(session)).then(|| self.vt_path(id))
    }

    fn journal(&self, r: Rec) {
        if let Some(j) = &self.journal {
            j.append(r);
        }
    }

    fn journal_session(&self, id: SessionId) {
        let s = self.sessions.lock().unwrap().get(&id).cloned();
        match s {
            Some(mut session) => {
                // private panes never reach the disk, not even their ids
                session.panes.retain(|p| self.pane(*p).is_none_or(|h| !h.info.lock().unwrap().pane.private));
                let scrollback = self.session_scrollback.lock().unwrap().get(&id).copied();
                self.journal(Rec::Session(SessionRec { session, scrollback }));
            }
            None => self.journal(Rec::SessionRemove(id)),
        }
    }

    /// Journal a pane's restore-relevant metadata (private panes never).
    fn journal_pane(&self, id: PaneId) {
        let Some(h) = self.pane(id) else { return };
        let mut p = h.info.lock().unwrap().pane.clone();
        if p.private {
            self.journal(Rec::PaneRemove(id));
            return;
        }
        p.pid = None;
        p.last_activity = 0;
        p.badges.clear();
        p.env_overrides.retain(|k, _| !is_secret_env(k));
        // command lines can carry secrets (`export TOKEN=…`, `mysql -p…`):
        // only a redacted copy reaches the disk (§16, review-2 F9)
        p.last_command = p.last_command.as_deref().map(config::redact_command);
        p.title = config::redact_command(&p.title);
        self.journal(Rec::Pane(p));
    }

    fn delete_pane_files(&self, id: PaneId) {
        let _ = std::fs::remove_file(self.vt_path(id));
        let _ = std::fs::remove_file(nvim::session_file_for(&self.cfg.state_dir, id));
        self.forget_labels(id);
    }

    // ------------------------------------------------------------ lifecycle

    fn session_changed(&self, id: SessionId) {
        let session = self.sessions.lock().unwrap().get(&id).cloned();
        self.journal_session(id);
        emit(&self.events, EventData::SessionChanged(events::SessionChanged { id, session }));
    }

    fn on_pane_exit(&self, id: PaneId) {
        self.agents_pane_gone(id); // agent gone now, not on the next agents tick
        let Some(h) = self.pane(id) else { return };
        if h.remove_on_exit.load(Ordering::Relaxed) {
            self.remove_pane(id);
        } else {
            self.session_changed(h.session);
            self.end_finished_job_session(h.session);
        }
    }

    /// GH #20: an app's per-job session (`app:<app>/<name>`, from `agents.start({session_name})`)
    /// ends once none of its panes runs: it was made for one job, and an app running one job per
    /// bead would otherwise keep an empty session per bead forever. Clients get the same
    /// `session.changed` (no session) as `session.kill`. The shared `app:<app>` and user sessions
    /// keep their panes (exited) and stay.
    fn end_finished_job_session(&self, id: SessionId) {
        let panes = match self.sessions.lock().unwrap().get(&id) {
            Some(s) if is_job_session(&s.name) => s.panes.clone(),
            _ => return,
        };
        if panes.iter().any(|p| self.pane(*p).is_some_and(|h| h.info.lock().unwrap().pane.state != PaneState::Exited)) {
            return;
        }
        tracing::info!(session = %id, "session: its job's last pane exited; ending it");
        let _ = self.kill_session(id);
    }

    /// `pane.open` (R-OPEN): resolve on this host, rate-limit, emit `pane.open`.
    pub(crate) fn pane_open(&self, p: PaneOpenParams) -> Result<PaneOpenResult, RpcError> {
        let h = self.pane_or_404(p.pane)?;
        if !self.open_limits.take(p.pane) {
            return Err(rpc(ErrorCode::Busy, "too many open requests from this pane; try again in a few seconds"));
        }
        let pane_cwd = {
            let i = h.info.lock().unwrap();
            i.pane.osc7_cwd.clone().filter(|c| Path::new(c).is_dir()).unwrap_or_else(|| i.pane.cwd.clone())
        };
        let cwd = p.cwd.filter(|c| Path::new(c).is_absolute()).unwrap_or(pane_cwd);
        let (kind, uri) = crate::open::resolve(&p.target, Path::new(&cwd), &crate::paths::home())?;
        let source = if p.source.is_empty() { "cli".to_owned() } else { p.source };
        let r = PaneOpenResult { pane: p.pane, kind, uri, source };
        tracing::info!(pane = %p.pane, "pane.open {} {} ({})", r.kind, r.uri, r.source);
        emit(&self.events, EventData::PaneOpen(r.clone()));
        Ok(r)
    }

    fn remove_pane(&self, id: PaneId) {
        self.open_limits.forget(id);
        let Some(h) = self.panes.lock().unwrap().remove(&id) else { return };
        tracing::info!(pane = %id, session = %h.session, "pane: removed");
        self.nvims.lock().unwrap().remove(&id);
        h.send(PaneCmd::Shutdown);
        self.journal(Rec::PaneRemove(id));
        self.delete_pane_files(id);
        let found = {
            let mut s = self.sessions.lock().unwrap();
            s.get_mut(&h.session).map(|s| s.panes.retain(|p| *p != id)).is_some()
        };
        if found {
            self.session_changed(h.session);
        }
        self.agents_pane_gone(id);
        if found {
            self.end_finished_job_session(h.session);
        }
    }

    fn kill_session(&self, id: SessionId) -> Result<Session, RpcError> {
        let s = self.sessions.lock().unwrap().remove(&id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {id}")))?;
        tracing::info!(session = %id, panes = s.panes.len(), "session: killed");
        for pid in &s.panes {
            if let Some(h) = self.panes.lock().unwrap().remove(pid) {
                h.send(PaneCmd::Shutdown);
            }
            self.nvims.lock().unwrap().remove(pid);
            self.journal(Rec::PaneRemove(*pid));
            self.delete_pane_files(*pid);
            self.agents_pane_gone(*pid);
        }
        self.session_scrollback.lock().unwrap().remove(&id);
        self.session_changed(id);
        Ok(s)
    }

    /// Clean shutdown (SIGTERM / upgrade): save every screen and nvim
    /// session, compact the journal. Panes stay journaled as running so the
    /// next start restores them.
    pub async fn shutdown(&self) {
        let t0 = std::time::Instant::now();
        tracing::info!(panes = self.panes.lock().unwrap().len(), "shutdown: stopping plugins, apps and jobs; saving screens");
        self.shutting_down.store(true, Ordering::Relaxed);
        self.plugins.shutdown_all().await;
        self.apps.supervisor.shutdown_all().await; // app instances (f09)
        self.apps.jobs.shutdown_all().await; // scheduled jobs: runs end (interrupted), schedules stay on disk
        let nv: Vec<_> = self.nvims.lock().unwrap().values().cloned().collect();
        for n in nv {
            if let Some(c) = n.client() {
                match tokio::time::timeout(Duration::from_secs(2), c.mksession(&n.session_file)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::debug!(err = %e, "shutdown: nvim mksession"),
                    Err(_) => tracing::warn!("shutdown: nvim mksession timed out (2 s)"),
                }
            }
        }
        let hs: Vec<_> = self.panes.lock().unwrap().values().cloned().collect();
        let mut waits = Vec::new();
        for h in hs {
            let (tx, rx) = oneshot::channel();
            if h.send(PaneCmd::SaveNow(tx)) {
                waits.push(rx);
            }
        }
        let n = waits.len();
        if tokio::time::timeout(Duration::from_secs(3), futures::future::join_all(waits)).await.is_err() {
            tracing::warn!(panes = n, "shutdown: screen saves did not finish within 3 s");
        }
        if let Some(j) = &self.journal {
            if let Err(e) = j.compact() {
                tracing::error!(err = %e, "journal compaction at shutdown");
            }
        }
        tracing::info!(dur_ms = t0.elapsed().as_millis() as u64, "shutdown: state saved");
    }

    // ------------------------------------------------------------ handoff (H1)

    /// Stop journaling pane notes and plugins before the panes are frozen.
    pub(crate) async fn begin_handoff(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
        self.plugins.shutdown_all().await;
        self.apps.supervisor.shutdown_all().await; // f02 one-line exception (f09): app instances stop before execv
        self.apps.jobs.shutdown_all().await; // scheduled jobs: runs end (interrupted), schedules stay on disk
    }

    pub(crate) fn scrollback_overrides(&self) -> Vec<(SessionId, bool)> {
        self.session_scrollback.lock().unwrap().iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// Take over sessions and live PTYs from a handoff manifest: same pane
    /// ids, pids, seq and emulator state; no restore banner. `in_place`: a
    /// failed exec, the panes come back to this image.
    pub(crate) fn adopt(self: &Arc<Self>, m: crate::handoff::Manifest, in_place: bool) {
        use std::os::fd::{FromRawFd, OwnedFd};
        let mut adopted = 0;
        // session pane order is kept; panes that don't come over are pruned below
        for s in m.sessions {
            self.sessions.lock().unwrap().insert(s.id, s);
        }
        for (sid, sb) in m.scrollback {
            self.session_scrollback.lock().unwrap().insert(sid, sb);
        }
        for hp in m.panes {
            let id = hp.pane.id;
            let session = hp.pane.session_id;
            if hp.fd < 0 || hp.pid <= 0 {
                // exited before the handoff: drop it (like a removed pane)
                self.journal(Rec::PaneRemove(id));
                self.delete_pane_files(id);
                continue;
            }
            if let Err(e) = crate::handoff::set_cloexec(hp.fd, true) {
                tracing::warn!(pane = %id, err = %e, "handoff: setting FD_CLOEXEC on the adopted pty master");
            }
            let master = unsafe { OwnedFd::from_raw_fd(hp.fd) };
            let size = Size { cols: hp.pane.size.cols.max(1), rows: hp.pane.size.rows.max(1) };
            let raw = crate::handoff::unb64(&hp.vt);
            let vt = mmux_vt::Terminal::snapshot_decode(&raw).ok().or_else(|| {
                tracing::warn!(pane = %id, "handoff: vt snapshot unreadable; screen file fallback");
                crate::vtstore::load(&self.vt_path(id), size.cols, size.rows, pane::SCROLLBACK_LINES)
            });
            let kind = hp.pane.kind;
            let private = hp.pane.private;
            let info = PaneInfo { pane: hp.pane, seq: hp.seq, vt_path: self.pane_vt_path(session, id, private), max_lines: self.cfg.daemon.restore.max_lines };
            let opts = StartOpts { vt, seq_base: hp.seq, banner: Vec::new(), startup_input: None };
            let child = pty::PtyChild { master, pid: hp.pid };
            match pane::start(info, child, opts, self.events.clone(), self.notes.clone()) {
                Ok(h) => {
                    self.panes.lock().unwrap().insert(id, h);
                    if let Some(s) = self.sessions.lock().unwrap().get_mut(&session) {
                        if !s.panes.contains(&id) {
                            s.panes.push(id);
                        }
                    }
                    if kind == PaneKind::Nvim {
                        self.start_nvim_broker(id, nvim::socket_for(&self.cfg.runtime_dir(), id));
                    }
                    self.journal_pane(id);
                    adopted += 1;
                }
                Err(e) => tracing::error!(pane = %id, session = %session, err = %e, "handoff: adopt failed"),
            }
        }
        let ids: Vec<SessionId> = {
            let live: std::collections::HashSet<PaneId> = self.panes.lock().unwrap().keys().copied().collect();
            let mut ss = self.sessions.lock().unwrap();
            for s in ss.values_mut() {
                s.panes.retain(|p| live.contains(p));
            }
            ss.keys().copied().collect()
        };
        for sid in ids {
            self.journal_session(sid);
        }
        self.agents_adopt(m.agents); // agent states are memory: the old image handed them over
        self.agents_rewatch(); // new actors: agents found before (in place) are watched again
        self.shutting_down.store(false, Ordering::Relaxed);
        tracing::info!(
            panes = adopted,
            version = %m.from_version,
            in_place,
            "handoff: adopted {adopted} pane(s) in {} session(s) from mmuxd {} (started {}){}",
            self.sessions.lock().unwrap().len(),
            m.from_version,
            m.from_started_at,
            if in_place { " [in place, exec failed]" } else { "" }
        );
    }

    // ------------------------------------------------------------ dispatch

    /// Handle one request from `conn`.
    /// Returns the result plus frames that must follow the response
    /// immediately (`snapshot.chunk`, see [`crate::snapwire`]).
    pub async fn handle(self: &Arc<Self>, conn: &Arc<ConnCtx>, req: &Request) -> (Result<Value, RpcError>, Vec<Frame>) {
        if !conn.internal {
            let mut c = self.clients.lock().unwrap();
            if !c.contains_key(&conn.id) {
                c.retain(|_, w| w.strong_count() > 0);
                c.insert(conn.id, Arc::downgrade(conn));
            }
        }
        let mut tr = Vec::new();
        let t0 = std::time::Instant::now();
        let r = match req.call() {
            Ok(call) => self.call(conn, call, &mut tr).await,
            Err(e) => Err(e.to_rpc()),
        };
        let dur_ms = t0.elapsed().as_millis() as u64;
        match &r {
            Ok(_) => tracing::trace!(conn = conn.id, req = req.id, method = %req.method, dur_ms, "request ok"),
            // an internal error is the daemon's fault: worth a warn; the rest are the caller's (not found, invalid, busy…)
            Err(e) if e.code == ErrorCode::Internal => tracing::warn!(conn = conn.id, req = req.id, method = %req.method, dur_ms, code = ?e.code, err = %e.message, "request failed"),
            Err(e) => tracing::debug!(conn = conn.id, req = req.id, method = %req.method, dur_ms, code = ?e.code, err = %e.message, "request failed"),
        }
        (r, tr)
    }

    /// Run one typed call (client connections and plugin requests).
    pub async fn call(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: Call, tr: &mut Vec<Frame>) -> Result<Value, RpcError> {
        match call {
            Call::PaneSpawn(p) => {
                let private = p.private;
                self.pane_spawn(conn, p, private).await
            }
            Call::PaneAttach(p) => self.pane_attach(conn, p, tr).await,
            Call::PaneSnapshot(p) => self.pane_snapshot(p.pane, tr).await,
            Call::PaneOpen(p) => ok(&self.pane_open(p)?),
            Call::PaneRerun(p) => {
                let h = self.pane_or_404(p.pane)?;
                let cmd = h.info.lock().unwrap().pane.last_command.clone();
                let cmd = cmd.ok_or_else(|| rpc(ErrorCode::NotFound, "no command to re-run"))?;
                if cmd.contains(config::REDACTED) {
                    return Err(rpc(ErrorCode::InvalidParams, "the saved command had secrets removed; type it again"));
                }
                if !h.try_input(format!("{cmd}\r").into_bytes().into()) {
                    return Err(rpc(ErrorCode::Busy, "pane input queue full"));
                }
                ok(&Empty {})
            }
            Call::PaneWrite(p) => {
                let h = self.pane_or_404(p.pane)?;
                let interrupt = matches!(p.bytes[..], [0x1b] | [0x03]);
                if !h.try_input(p.bytes.into()) {
                    return Err(rpc(ErrorCode::Busy, "pane input queue full"));
                }
                self.agents_on_input(p.pane, if interrupt { &[0x1b] } else { &[] }); // typed / pasted: done → idle
                ok(&Empty {})
            }
            Call::PaneDecorate(p) => {
                let h = self.pane_or_404(p.pane)?;
                {
                    let mut i = h.info.lock().unwrap();
                    match &p.badge {
                        Some(b) => i.pane.badges.insert(p.source.clone(), b.clone()),
                        None => i.pane.badges.remove(&p.source),
                    };
                }
                emit(&self.events, EventData::PaneDecorated(p));
                ok(&Empty {})
            }
            Call::PaneSetPrivate(p) => {
                let h = self.pane_or_404(p.pane)?;
                {
                    let mut i = h.info.lock().unwrap();
                    i.pane.private = p.private;
                    i.vt_path = self.pane_vt_path(h.session, h.id, p.private);
                }
                if p.private {
                    self.delete_pane_files(h.id);
                }
                self.journal_pane(h.id);
                self.journal_session(h.session);
                ok(&Empty {})
            }
            Call::SessionSetRestore(p) => {
                let panes = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&p.session)
                    .map(|s| s.panes.clone())
                    .ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {}", p.session)))?;
                self.session_scrollback.lock().unwrap().insert(p.session, p.scrollback);
                for id in panes {
                    if let Some(h) = self.pane(id) {
                        let mut i = h.info.lock().unwrap();
                        i.vt_path = self.pane_vt_path(h.session, id, i.pane.private);
                    }
                    if !p.scrollback {
                        let _ = std::fs::remove_file(self.vt_path(id));
                    }
                }
                self.journal_session(p.session);
                ok(&Empty {})
            }
            Call::SessionForget(p) => {
                let _ = self.kill_session(p.session);
                forget_offline(&self.cfg.state_dir, p.session, self.journal.as_ref());
                ok(&Empty {})
            }
            Call::PluginCommand(p) => ok(&self.plugins.command(&p.plugin, &p.command, &p.args, &p.context).await?),
            c @ (Call::PluginList(_) | Call::PluginInstall(_) | Call::PluginEnable(_) | Call::PluginDisable(_) | Call::PluginView(_)) => {
                let r = self.plugins.handle_call(&c).await.unwrap_or_else(|| Err(rpc(ErrorCode::Internal, "plugin call")));
                if matches!(c, Call::PluginInstall(_) | Call::PluginEnable(_)) {
                    self.plugins.set_worktree_roots(self.git.worktrees().into_iter().map(|w| PathBuf::from(w.path)).collect());
                }
                r
            }
            c @ (Call::RepoList(_)
            | Call::RepoAdd(_)
            | Call::RepoRemove(_)
            | Call::WorktreeList(_)
            | Call::WorktreeCreate(_)
            | Call::WorktreeRemove(_)
            | Call::GitStatus(_)
            | Call::GitDiff(_)
            | Call::GitLog(_)
            | Call::GitStage(_)
            | Call::GitUnstage(_)
            | Call::GitDiscard(_)
            | Call::GitCommit(_)
            | Call::GitCheckout(_)
            | Call::GitFetch(_)
            | Call::ResourceList(_)
            | Call::ResourceOpen(_)
            | Call::ResourceClose(_)
            | Call::ResourcePortfwdOpen(_)) => self.git_call(conn, c, tr).await,
            // bus + relay (docs/relay.html): bus.rs, rport.rs, hooks.rs
            c @ (Call::BusPublish(_) | Call::BusDeliver(_) | Call::BusReply(_) | Call::BusAck(_) | Call::BusListen(_) | Call::RelayAttach(_)) => {
                self.bus.call(self, conn, c).await
            }
            Call::RelayListen(p) => ok(&self.rports.listen(self, conn, p).await?),
            Call::RelayUnlisten(p) => {
                if self.bus.relay_conn() != Some(conn.id) {
                    return Err(rpc(ErrorCode::PermissionDenied, "relay.unlisten: not the relay connection"));
                }
                self.rports.unlisten(&p.id);
                ok(&Empty {})
            }
            c @ (Call::HookList(_) | Call::HookInstall(_) | Call::HookRemove(_)) => self.hooks.call(self, c).await,
            other => self.dispatch(conn, other).await,
        }
    }

    async fn pane_snapshot(&self, pane: PaneId, tr: &mut Vec<Frame>) -> Result<Value, RpcError> {
        let h = self.pane_or_404(pane)?;
        let (tx, rx) = oneshot::channel();
        h.send(PaneCmd::Snapshot(tx));
        let mut snap = rx.await.map_err(|_| rpc(ErrorCode::NotFound, "pane gone"))?;
        if let Some(r) = snapwire::split(&mut snap) {
            tr.extend(snapwire::frames(r));
        }
        ok(&snap)
    }

    /// `{channel, start}` with a large snapshot chunked into `tr`.
    fn attach_value(channel: ChannelId, mut start: AttachStart, tr: &mut Vec<Frame>) -> Result<Value, RpcError> {
        if let AttachStart::Snapshot(s) = &mut start {
            if let Some(r) = snapwire::split(s) {
                tr.extend(snapwire::frames(r));
            }
        }
        ok(&PaneAttachResult { channel, start })
    }

    /// Dispatch one decoded request from `conn`.
    pub async fn dispatch(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: Call) -> Result<Value, RpcError> {
        match call {
            Call::Hello(_) => Err(rpc(ErrorCode::InvalidParams, "hello already done")),
            Call::HostInfo(_) => ok(&HostInfo {
                host_id: self.host_id,
                name: self.hostname.clone(),
                os: std::env::consts::OS.to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                daemon_version: crate::VERSION.to_owned(),
                ghostty_rev: crate::ghostty_rev().to_owned(),
                caps: self.advertised_caps(),
                started_at: self.started_at,
            }),
            Call::HostSubscribe(p) => {
                *conn.subs.lock().unwrap() = p;
                ok(&Empty {})
            }

            Call::SessionList(_) => ok(&SessionListResult { sessions: self.sessions() }),
            Call::SessionCreate(p) => {
                // a worktree session starts in the worktree (§4, review-2 F3)
                let wt_path = p.worktree.and_then(|id| self.git.worktrees().into_iter().find(|w| w.id == id)).map(|w| w.path);
                let cwd = p
                    .cwd
                    .filter(|c| !c.is_empty())
                    .or(wt_path)
                    .unwrap_or_else(|| self.default_cwd());
                ok(&self.create_session(p.name, p.worktree, cwd))
            }
            Call::SessionRename(p) => {
                self.update_session(p.session, |s| s.name = p.name)?;
                ok(&Empty {})
            }
            Call::SessionKill(p) => {
                self.kill_session(p.session)?;
                ok(&Empty {})
            }
            Call::SessionRespawn(p) => {
                let ids = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&p.session)
                    .map(|s| s.panes.clone())
                    .ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {}", p.session)))?;
                for id in ids {
                    let Some(h) = self.pane(id) else { continue };
                    let info = h.snapshot_info();
                    if info.pane.state != PaneState::Exited {
                        continue;
                    }
                    self.panes.lock().unwrap().remove(&id);
                    self.nvims.lock().unwrap().remove(&id);
                    // keep what the exited pane showed
                    let vt = {
                        let (tx, rx) = oneshot::channel();
                        h.send(PaneCmd::Snapshot(tx));
                        rx.await.ok().and_then(|snap| {
                            let mut t = mmux_vt::Terminal::new(snap.size.cols.max(1), snap.size.rows.max(1), pane::SCROLLBACK_LINES).ok()?;
                            t.feed(&snap.bytes);
                            t.take_replies();
                            Some(t)
                        })
                    };
                    h.send(PaneCmd::Shutdown);
                    if let Err(e) = self.respawn_pane(info.pane, "respawned", vt) {
                        tracing::warn!(pane = %id, "respawn: {e}");
                    }
                }
                self.session_changed(p.session);
                let s = self.sessions.lock().unwrap().get(&p.session).cloned().unwrap_or_default();
                ok(&s)
            }
            Call::LayoutGet(p) => {
                let blob = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&p.session)
                    .ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {}", p.session)))?
                    .layout_blob
                    .clone();
                ok(&LayoutGetResult { blob })
            }
            Call::LayoutPut(p) => {
                self.update_session(p.session, |s| s.layout_blob = Some(p.blob))?;
                ok(&Empty {})
            }

            Call::PaneDetach(p) => {
                let chans = conn.channels_for(p.pane);
                if chans.is_empty() {
                    return Err(rpc(ErrorCode::NotFound, format!("pane {} not attached on this connection", p.pane)));
                }
                for ch in chans {
                    self.detach_channel(conn, ch, true);
                }
                ok(&Empty {})
            }
            Call::PaneResize(p) => {
                let h = self.pane_or_404(p.pane)?;
                let size = Size { cols: p.cols.max(1), rows: p.rows.max(1) };
                {
                    let mut v = h.views.lock().unwrap();
                    let tick = self.tick();
                    let e = v.entry(conn.id).or_insert(View { size: None, active_at: tick });
                    e.size = Some(size);
                }
                self.apply_size(&h);
                ok(&Empty {})
            }
            Call::PaneFocus(p) => {
                let h = self.pane_or_404(p.pane)?;
                self.touch(conn.id, &h);
                ok(&Empty {})
            }
            Call::PaneKill(p) => {
                let h = self.pane_or_404(p.pane)?;
                if h.info.lock().unwrap().pane.state != PaneState::Exited {
                    h.remove_on_exit.store(true, Ordering::Relaxed);
                    h.send(PaneCmd::Signal(p.signal.unwrap_or(libc::SIGHUP)));
                    // Raced with an exit that was already handled: remove now.
                    if h.info.lock().unwrap().pane.state == PaneState::Exited {
                        self.remove_pane(p.pane);
                    }
                } else {
                    self.remove_pane(p.pane);
                }
                ok(&Empty {})
            }

            Call::NvimOpen(p) => self.nvim_open(conn, p).await,
            Call::NvimExec(p) => {
                let n = self.nvims.lock().unwrap().get(&p.pane).cloned().ok_or_else(|| rpc(ErrorCode::NotFound, format!("pane {} is not an nvim pane", p.pane)))?;
                let c = n.wait_client(Duration::from_secs(10)).await.ok_or_else(|| rpc(ErrorCode::Busy, "nvim not attached"))?;
                let output = c.exec(&p.cmd).await.map_err(|e| rpc(ErrorCode::Internal, e))?;
                ok(&NvimExecResult { output })
            }
            Call::NvimList(_) => {
                let nv: Vec<_> = self.nvims.lock().unwrap().values().cloned().collect();
                let sessions = self.sessions.lock().unwrap().clone();
                let mut instances: Vec<NvimInstance> = nv
                    .iter()
                    .filter_map(|n| {
                        let h = self.pane(n.pane)?;
                        Some(NvimInstance {
                            pane: n.pane,
                            session: h.session,
                            worktree: sessions.get(&h.session).and_then(|s| s.worktree_id),
                            socket: n.socket.to_string_lossy().into_owned(),
                            attached: n.client().is_some(),
                        })
                    })
                    .collect();
                instances.sort_by_key(|i| i.pane);
                ok(&NvimListResult { instances })
            }

            Call::ClientList(_) => ok(&ClientListResult { clients: self.clients() }),
            other => match mmux_proto::files::decode(&other) {
                Some(Ok(mmux_proto::files::PasteCall::File(c))) => self.file_call(conn, c).await,
                Some(Ok(mmux_proto::files::PasteCall::Clip(c))) => self.clip_call(conn, c).await,
                Some(Err(e)) => Err(e.to_rpc()),
                None => match self.agent_call(conn, &other).or_else(|| self.label_call(&other)).or_else(|| self.pane_list_call(&other)) {
                    Some(r) => r,
                    // fleet apps (harness/apps/CONTRACTS.md): fleet.*, app.*, bundle.*, bus.forward, net.*
                    None => match self.apps_call(conn, &other).await {
                        Some(r) => r,
                        None => Err(rpc(ErrorCode::UnknownMethod, format!("{} is not implemented by this mmuxd", other.method()))),
                    },
                },
            },
        }
    }

    pub(crate) fn subscribers(&self, topic: &str) -> Vec<Arc<ConnCtx>> { self.clients.lock().unwrap().values().filter_map(|w| w.upgrade()).filter(|c| !c.out.is_closed() && c.subs.lock().unwrap().matches(topic)).collect() } // p05: live client conns subscribed to `topic` (clip.request)

    /// Attached clients (§4 `Client`): name and id from `hello`, the panes
    /// attached on the connection, the pane it was last active in.
    pub fn clients(&self) -> Vec<mmux_proto::model::Client> {
        let conns: Vec<Arc<ConnCtx>> = {
            let mut c = self.clients.lock().unwrap();
            c.retain(|_, w| w.strong_count() > 0);
            c.values().filter_map(|w| w.upgrade()).collect()
        };
        let mut out: Vec<mmux_proto::model::Client> = conns
            .iter()
            .filter(|c| !c.out.is_closed())
            .map(|c| {
                let (name, id) = c.hello.lock().unwrap().as_ref().map(|h| (h.client_name.clone(), h.client_id)).unwrap_or_default();
                let mut attached: Vec<(PaneId, u64)> = c
                    .channels
                    .lock()
                    .unwrap()
                    .values()
                    .map(|h| (h.id, h.views.lock().unwrap().get(&c.id).map(|v| v.active_at).unwrap_or(0)))
                    .collect();
                attached.sort();
                attached.dedup_by_key(|a| a.0);
                let active = attached.iter().filter(|a| a.1 > 0).max_by_key(|a| a.1).copied();
                mmux_proto::model::Client {
                    id,
                    name,
                    attached_panes: attached.iter().map(|a| a.0).collect(),
                    active_pane: active.map(|a| a.0),
                    focused_at: active.map(|a| a.1).unwrap_or(0),
                }
            })
            .collect();
        out.sort_by(|a, b| b.focused_at.cmp(&a.focused_at).then(a.name.cmp(&b.name)));
        out
    }

    /// Change a session and emit its `session.changed` under the same lock, then journal it. Snapshotting
    /// after the lock was released let two racing writes (layout.put from two clients) both emit the
    /// second value: a client saw the final blob before the other write's event arrived.
    fn update_session(&self, id: SessionId, f: impl FnOnce(&mut Session)) -> Result<(), RpcError> {
        {
            let mut ss = self.sessions.lock().unwrap();
            let s = ss.get_mut(&id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {id}")))?;
            f(s);
            emit(&self.events, EventData::SessionChanged(events::SessionChanged { id, session: Some(s.clone()) }));
        }
        self.journal_session(id);
        Ok(())
    }

    fn default_shell(&self) -> String {
        if let Some(s) = &self.cfg.default_shell {
            return s.clone();
        }
        if let Some(s) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
            return s.to_string_lossy().into_owned();
        }
        unsafe {
            let pw = libc::getpwuid(libc::getuid());
            if !pw.is_null() && !(*pw).pw_shell.is_null() {
                let s = std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
                if !s.is_empty() {
                    return s;
                }
            }
        }
        "/bin/sh".to_owned()
    }

    /// Build argv/env, fork the PTY child, start the actor and register the pane.
    fn spawn_pane(self: &Arc<Self>, r: SpawnReq, mut opts: StartOpts, state: PaneState, last_command: Option<String>) -> Result<Arc<PaneHandle>, RpcError> {
        let SpawnReq { id, session, kind, argv: user_argv, cwd, env: env_over, size, private } = r;
        let nvim_sock = (kind == PaneKind::Nvim).then(|| nvim::socket_for(&self.cfg.runtime_dir(), id));
        let explicit = user_argv.filter(|a| !a.is_empty());
        let display_argv = match &nvim_sock {
            Some(_) => explicit.clone().unwrap_or_else(|| vec!["nvim".into()]),
            None => explicit.clone().unwrap_or_else(|| vec![self.default_shell()]),
        };
        let mut argv = match &nvim_sock {
            Some(sock) => {
                let _ = std::fs::remove_file(sock);
                nvim::nvim_argv(Some(&display_argv), sock)
            }
            None => display_argv.clone(),
        };

        let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(k, _)| !matches!(k.to_str(), Some("COLUMNS" | "LINES" | "MMUX_ORIG_ZDOTDIR" | "TERM_PROGRAM_VERSION" | "NVIM" | "NVIM_LISTEN_ADDRESS")))
            .collect();
        // R-OPEN: `mmux open` in the pane talks to this daemon; the installed `mmux` link sits
        // next to the daemon binary, so that dir goes on PATH (last: the user's PATH wins).
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            let cur = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
            if !std::env::split_paths(&cur).any(|p| p == dir) {
                let mut v = cur;
                if !v.is_empty() {
                    v.push(":");
                }
                v.push(dir.as_os_str());
                env.retain(|(k, _)| k != "PATH");
                env.push(("PATH".into(), v));
            }
        }
        if let Some(shim) = crate::clip::shim_dir() { crate::clip::prepend_shim(&mut env, &shim); } // paste: clipboard shim first on PATH (CONTRACTS §12)
        let mut set = |k: &str, v: OsString| {
            env.retain(|(ek, _)| ek != k);
            env.push((k.into(), v));
        };
        set("TERM", "xterm-256color".into());
        set("COLORTERM", "truecolor".into());
        set("TERM_PROGRAM", "mmux".into());
        set("MMUX_PANE", id.to_string().into());
        set("MMUX_SESSION", session.to_string().into());
        set("MMUXD_SOCKET", self.cfg.socket.clone().into_os_string());
        set("HC_TERMINAL_ID", self.pane_address(id, private).into());
        set("MMUX_HERDR", "1".into());
        set("PWD", cwd.clone().into());
        for (k, v) in &self.cfg.pane_env {
            set(k, v.into());
        }
        for (k, v) in &env_over {
            set(k, v.into());
        }
        let mut arg0 = None;
        let shell = match &self.cfg.shell_integration_dir {
            Some(dir) if kind == PaneKind::Shell => shellint::inject(dir, &mut argv, &mut env),
            _ => None,
        };
        if explicit.is_none() && nvim_sock.is_none() {
            // Default shell runs as a login shell (bash: interactive non-login so --rcfile applies).
            let base = argv[0].rsplit('/').next().unwrap_or(&argv[0]).to_owned();
            if shell != Some(shellint::Shell::Bash) {
                arg0 = Some(format!("-{base}"));
            }
        }

        let spec = pty::SpawnSpec { argv, arg0, cwd: PathBuf::from(&cwd), env, cols: size.cols, rows: size.rows };
        let child = pty::spawn(&spec).map_err(|e| {
            // argv[0] + count only: arguments may carry secrets
            tracing::warn!(pane = %id, session = %session, argv0 = %spec.argv.first().map(String::as_str).unwrap_or(""), args = spec.argv.len().saturating_sub(1), err = %e, "pane: spawn failed");
            rpc(ErrorCode::Internal, format!("spawn {:?}: {e}", spec.argv))
        })?;
        let worktree = self.git.worktree_containing(Path::new(&cwd));
        let pane = Pane {
            id,
            session_id: session,
            kind,
            argv: display_argv,
            cwd,
            env_overrides: env_over,
            size,
            title: String::new(),
            osc7_cwd: None,
            pid: Some(child.pid as u32),
            exit_status: None,
            last_activity: crate::now_ms(),
            program: None,
            state,
            private,
            last_command,
            command_running: false,
            worktree,
            badges: BTreeMap::new(),
        };
        let info = PaneInfo { pane, seq: 0, vt_path: self.pane_vt_path(session, id, private), max_lines: self.cfg.daemon.restore.max_lines };
        if opts.vt.is_none() {
            opts.vt = None;
        }
        let h = pane::start(info, child, opts, self.events.clone(), self.notes.clone()).map_err(|e| {
            tracing::error!(pane = %id, session = %session, err = %e, "pane: actor start failed");
            rpc(ErrorCode::Internal, e.to_string())
        })?;
        self.panes.lock().unwrap().insert(id, h.clone());
        let in_session = {
            let mut s = self.sessions.lock().unwrap();
            match s.get_mut(&session) {
                Some(s) => {
                    if !s.panes.contains(&id) {
                        s.panes.push(id);
                    }
                    true
                }
                None => false,
            }
        };
        if !in_session {
            tracing::debug!(pane = %id, session = %session, "pane: session was killed during spawn");
            self.remove_pane(id);
            return Err(rpc(ErrorCode::NotFound, "session was killed"));
        }
        if let Some(sock) = nvim_sock {
            self.start_nvim_broker(id, sock);
        }
        self.journal_pane(id);
        Ok(h)
    }

    async fn pane_spawn(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: PaneSpawnParams, private: bool) -> Result<Value, RpcError> {
        let session_cwd = self
            .sessions
            .lock()
            .unwrap()
            .get(&p.session)
            .map(|s| (s.cwd.clone(), s.state))
            .ok_or_else(|| rpc(ErrorCode::NotFound, format!("no session {}", p.session)))?;
        let (session_cwd, state) = session_cwd;
        if state == SessionState::Dead {
            return Err(rpc(ErrorCode::InvalidParams, format!("session {} is dead (its worktree was removed)", p.session)));
        }
        let size = Size { cols: if p.size.cols == 0 { 80 } else { p.size.cols }, rows: if p.size.rows == 0 { 24 } else { p.size.rows } };
        let req = SpawnReq {
            id: PaneId::new(),
            session: p.session,
            kind: p.kind,
            argv: p.argv,
            cwd: p.cwd.filter(|c| !c.is_empty()).unwrap_or(session_cwd),
            env: p.env.unwrap_or_default(),
            size,
            private,
        };
        let h = self.spawn_pane(req, StartOpts::default(), PaneState::Running, None)?;
        // Attach the caller from byte 0, so no early output is missed.
        // A fresh pane (seq_base 0) always resumes from byte 0: no snapshot.
        // Internal callers (plugins) don't attach.
        let channel = if conn.internal {
            ChannelId(0)
        } else {
            h.views.lock().unwrap().insert(conn.id, View { size: Some(size), active_at: self.tick() });
            self.attach(conn, &h, Some(0)).await?.0
        };
        let pane = h.snapshot_info().pane;
        emit(&self.events, EventData::PaneSpawned(events::PaneSpawned { pane: pane.clone() }));
        self.session_changed(p.session);
        ok(&PaneSpawnResult { pane, channel })
    }

    /// Spawn a pane nobody is attached to yet (worktree.create session,
    /// nvim.open); emits `pane.spawned` + `session.changed`.
    pub(crate) fn spawn_detached(self: &Arc<Self>, session: SessionId, kind: PaneKind, cwd: String) -> Result<Arc<PaneHandle>, RpcError> {
        let req = SpawnReq { id: PaneId::new(), session, kind, argv: None, cwd, env: BTreeMap::new(), size: Size { cols: 120, rows: 40 }, private: false };
        let h = self.spawn_pane(req, StartOpts::default(), PaneState::Running, None)?;
        emit(&self.events, EventData::PaneSpawned(events::PaneSpawned { pane: h.snapshot_info().pane }));
        self.session_changed(session);
        Ok(h)
    }

    /// Where a session without a cwd starts: the `HOME` its panes get (`Config.pane_env`
    /// for an in-process daemon), else the daemon's own. A test daemon must not start panes
    /// in the user's real home with a `HOME` of their own: tools resolved there (a mise shim
    /// finds `~/.config/mise/config.toml` as an untrusted project config) fail.
    pub(crate) fn default_cwd(&self) -> String {
        self.cfg.pane_env.iter().rev().find(|(k, v)| k == "HOME" && !v.is_empty()).map(|(_, v)| v.clone()).unwrap_or_else(|| crate::paths::home().to_string_lossy().into_owned())
    }

    /// New live session (journaled, `session.changed`).
    pub(crate) fn create_session(&self, name: String, worktree: Option<WorktreeId>, cwd: String) -> Session {
        let s = Session {
            id: SessionId::new(),
            name,
            worktree_id: worktree,
            cwd,
            panes: Vec::new(),
            layout_blob: None,
            created_at: crate::now_ms(),
            state: SessionState::Live,
        };
        self.sessions.lock().unwrap().insert(s.id, s.clone());
        tracing::info!(session = %s.id, worktree = ?s.worktree_id, "session: created");
        self.session_changed(s.id);
        s
    }

    // ------------------------------------------------------------ restore (§15)

    fn restore(self: &Arc<Self>, state: State) {
        let mut restored = 0;
        for (sid, rec) in &state.sessions {
            let mut s = rec.session.clone();
            if s.state == SessionState::Dead {
                // its worktree is gone: keep the record, start nothing
                for pid in &s.panes {
                    self.journal(Rec::PaneRemove(*pid));
                    self.delete_pane_files(*pid);
                }
                s.panes.clear();
                self.sessions.lock().unwrap().insert(*sid, s);
                self.journal_session(*sid);
                continue;
            }
            s.panes.retain(|p| state.panes.contains_key(p));
            s.state = SessionState::Live;
            let order = s.panes.clone();
            s.panes.clear();
            self.sessions.lock().unwrap().insert(*sid, s);
            if let Some(sb) = rec.scrollback {
                self.session_scrollback.lock().unwrap().insert(*sid, sb);
            }
            for pid in order {
                let p = state.panes[&pid].clone();
                if p.state == PaneState::Exited || p.private {
                    self.journal(Rec::PaneRemove(pid));
                    self.delete_pane_files(pid);
                    continue;
                }
                match self.respawn_pane(p, "restored", None) {
                    Ok(_) => restored += 1,
                    Err(e) => {
                        tracing::warn!(pane = %pid, session = %sid, err = %e.message, "restore failed");
                        self.journal(Rec::PaneRemove(pid));
                    }
                }
            }
            self.journal_session(*sid);
        }
        // panes whose session is gone
        for pid in state.panes.keys() {
            if self.pane(*pid).is_none() {
                self.journal(Rec::PaneRemove(*pid));
            }
        }
        if restored > 0 || !state.sessions.is_empty() {
            tracing::info!(sessions = state.sessions.len(), panes = restored, "restored {} session(s), {restored} pane(s)", state.sessions.len());
        }
    }

    /// Respawn a journaled pane (same id): prefill its screen, add the
    /// divider, start the shell in its last cwd, apply `[restore.programs]`.
    /// A command that was running is never re-run automatically.
    fn respawn_pane(self: &Arc<Self>, p: Pane, label: &str, vt_override: Option<mmux_vt::Terminal>) -> Result<Arc<PaneHandle>, RpcError> {
        let size = Size { cols: p.size.cols.max(1), rows: p.size.rows.max(1) };
        let vt = vt_override.or_else(|| {
            if self.pane_vt_path(p.session_id, p.id, p.private).is_some() {
                crate::vtstore::load(&self.vt_path(p.id), size.cols, size.rows, pane::SCROLLBACK_LINES)
            } else {
                None
            }
        });
        let cwd = p.osc7_cwd.clone().filter(|c| Path::new(c).is_dir()).unwrap_or_else(|| p.cwd.clone());
        let running: Option<String> = if p.command_running {
            p.last_command.clone().or_else(|| p.program.clone())
        } else {
            p.program.clone()
        };
        let program = p.program.clone().or_else(|| running.as_deref().and_then(|c| c.split_whitespace().next()).map(str::to_owned));

        let mut banner = format!("\r\n\x1b[0m\x1b[2m──── {label} · {} ────\x1b[0m\r\n", local_hhmm()).into_bytes();
        let mut startup_input = None;
        let (kind, argv) = match p.kind {
            PaneKind::Nvim => {
                let sf = nvim::session_file_for(&self.cfg.state_dir, p.id);
                let mut argv = p.argv.clone();
                let rule = self.cfg.daemon.restore.programs.get("nvim").cloned().unwrap_or_default();
                if sf.is_file() && rule.contains("{session_file}") {
                    argv.extend(["-S".to_owned(), sf.to_string_lossy().into_owned()]);
                }
                (PaneKind::Nvim, Some(argv))
            }
            kind => {
                // A default shell comes back as the default (login) shell, not as an
                // explicit argv (review-2 F10: .zprofile/path_helper must run).
                let shell_argv = if kind == PaneKind::Shell && !(p.argv.len() == 1 && p.argv[0] == self.default_shell()) {
                    Some(p.argv.clone())
                } else {
                    None
                };
                if let Some(cmd) = &running {
                    let action = config::restore_action(&self.cfg.daemon.restore.programs, program.as_deref(), Some(cmd), None, &cwd);
                    match action {
                        RestoreAction::Shell => {
                            banner.extend_from_slice(format!("\x1b[2mwas running: {cmd}\x1b[0m\r\n").as_bytes());
                        }
                        RestoreAction::Run(c) => {
                            banner.extend_from_slice(format!("\x1b[2mresuming: {c}\x1b[0m\r\n").as_bytes());
                            startup_input = Some(format!("{c}\r").into_bytes());
                        }
                    }
                }
                (PaneKind::Shell, shell_argv)
            }
        };
        let req = SpawnReq { id: p.id, session: p.session_id, kind, argv, cwd, env: p.env_overrides.clone(), size, private: p.private };
        let opts = StartOpts { vt, seq_base: crate::now_ms() << 20, banner, startup_input };
        let last = if p.command_running { running } else { p.last_command.clone() };
        let h = self.spawn_pane(req, opts, PaneState::Restored, last)?;
        {
            let mut i = h.info.lock().unwrap();
            i.pane.title = p.title;
        }
        Ok(h)
    }

    // ------------------------------------------------------------ nvim (§9)

    fn start_nvim_broker(self: &Arc<Self>, id: PaneId, socket: PathBuf) {
        let np = Arc::new(NvimPane {
            pane: id,
            socket: socket.clone(),
            session_file: nvim::session_file_for(&self.cfg.state_dir, id),
            client: Mutex::new(None),
            attached: tokio::sync::Notify::new(),
        });
        self.nvims.lock().unwrap().insert(id, np.clone());
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            // connect once the socket appears (nvim creates it at startup)
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            let client = loop {
                if let Ok(c) = nvim::NvimClient::connect(&socket).await {
                    break Some(c);
                }
                let alive = weak.upgrade().is_some_and(|d| d.pane(id).is_some_and(|h| h.info.lock().unwrap().pane.state != PaneState::Exited));
                if !alive || tokio::time::Instant::now() >= deadline {
                    break None;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            let Some(client) = client else {
                tracing::warn!(pane = %id, "nvim socket {} never appeared", socket.display());
                return;
            };
            // plugin notifications → nvim.buffer / nvim.cursor / nvim.diagnostics
            let wbus = weak.clone();
            client.set_notify(Box::new(move |method, params| {
                if let (Some(d), Some(ev)) = (wbus.upgrade(), nvim::plugin_event(id, method, params)) {
                    emit(&d.events, ev);
                }
            }));
            if let Err(e) = client.set_client_info().await {
                tracing::debug!(pane = %id, "nvim_set_client_info: {e}");
            }
            *np.client.lock().unwrap() = Some(client.clone());
            np.attached.notify_waiters();
            if let Some(d) = weak.upgrade() {
                emit(&d.events, EventData::NvimAttached(events::NvimAttached { pane: id, socket: socket.to_string_lossy().into_owned() }));
            }
            // :mksession on idle (2 s after activity), for restore
            let mut saved_at = 0u64;
            let mut t = tokio::time::interval(Duration::from_secs(1));
            loop {
                t.tick().await;
                if client.is_closed() {
                    break;
                }
                let Some(d) = weak.upgrade() else { break };
                let Some(h) = d.pane(id) else { break };
                let (last, private) = {
                    let i = h.info.lock().unwrap();
                    (i.pane.last_activity, i.pane.private)
                };
                if private || d.journal.is_none() || last == saved_at || crate::now_ms().saturating_sub(last) < 2000 {
                    continue;
                }
                saved_at = last;
                if let Some(dir) = np.session_file.parent() {
                    let _ = crate::paths::ensure_private_dir(dir);
                }
                if let Err(e) = client.mksession(&np.session_file).await {
                    tracing::debug!(pane = %id, "mksession: {e}");
                }
            }
        });
    }

    /// `nvim.open`: the most recently focused nvim pane in the worktree's
    /// sessions; spawn one in the worktree's newest session if there is none.
    /// A nil worktree id means any worktree (panes whose cwd contains `path` first).
    async fn nvim_open(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: NvimOpenParams) -> Result<Value, RpcError> {
        let any_worktree = p.worktree.0 .0 == 0;
        let sessions = self.sessions.lock().unwrap().clone();
        let in_scope = |sid: SessionId| any_worktree || sessions.get(&sid).and_then(|s| s.worktree_id) == Some(p.worktree);
        // the worktree's directory (a pane whose cwd is inside it belongs to it)
        let wt_path = self.git.worktrees().into_iter().find(|w| w.id == p.worktree).map(|w| PathBuf::from(w.path));
        let nv: Vec<_> = self.nvims.lock().unwrap().values().cloned().collect();
        let mut best: Option<(u64, Arc<NvimPane>)> = None;
        for n in nv {
            let Some(h) = self.pane(n.pane) else { continue };
            let info = h.snapshot_info();
            if info.pane.state == PaneState::Exited {
                continue;
            }
            let cwd = info.pane.osc7_cwd.clone().unwrap_or(info.pane.cwd.clone());
            let cwd_in_wt = info.pane.worktree == Some(p.worktree) || wt_path.as_ref().is_some_and(|w| Path::new(&cwd).starts_with(w));
            if !(cwd_in_wt || in_scope(h.session)) {
                continue;
            }
            // no worktree given: prefer panes whose cwd contains the file
            let cwd_match = any_worktree && Path::new(&p.path).is_absolute() && Path::new(&p.path).starts_with(&cwd);
            let score = h.focused_at.load(Ordering::Relaxed) + if cwd_match { 1 << 40 } else { 0 };
            if best.as_ref().is_none_or(|(s, _)| score >= *s) {
                best = Some((score, n));
            }
        }
        let (np, spawned) = match best {
            Some((_, n)) => (n, false),
            None => {
                let session = match sessions.values().filter(|s| in_scope(s.id)).max_by_key(|s| s.created_at).cloned() {
                    Some(s) => s,
                    // a registered worktree without a session: make one
                    None => match (&wt_path, any_worktree) {
                        (Some(w), false) => {
                            let name = w.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            self.create_session(name, Some(p.worktree), w.to_string_lossy().into_owned())
                        }
                        _ => return Err(rpc(ErrorCode::NotFound, "no session for that worktree")),
                    },
                };
                let cwd = wt_path.as_ref().map(|w| w.to_string_lossy().into_owned()).unwrap_or(session.cwd.clone());
                let h = self.spawn_detached(session.id, PaneKind::Nvim, cwd)?;
                let _ = conn;
                let n = self.nvims.lock().unwrap().get(&h.id).cloned().ok_or_else(|| rpc(ErrorCode::Internal, "nvim broker missing"))?;
                (n, true)
            }
        };
        let c = np.wait_client(Duration::from_secs(15)).await.ok_or_else(|| rpc(ErrorCode::Busy, "nvim not attached"))?;
        c.open(&p.path, p.line, p.col).await.map_err(|e| rpc(ErrorCode::Internal, e))?;
        if let Some(h) = self.pane(np.pane) {
            h.focused_at.store(self.tick(), Ordering::Relaxed);
        }
        emit(&self.events, EventData::PaneFocusRequest(events::PaneOnly { pane: np.pane }));
        ok(&NvimOpenResult { pane: np.pane, spawned })
    }

    // ------------------------------------------------------------ attach / size

    async fn attach(&self, conn: &Arc<ConnCtx>, h: &Arc<PaneHandle>, resume_seq: Option<u64>) -> Result<(ChannelId, AttachStart), RpcError> {
        let channel = conn
            .alloc
            .lock()
            .unwrap()
            .allocate()
            .ok_or_else(|| rpc(ErrorCode::Busy, "channel ids exhausted; reconnect"))?;
        conn.out.open_channel(channel, h.id);
        conn.channels.lock().unwrap().insert(channel, h.clone());
        let (tx, rx) = oneshot::channel();
        let sub = Subscriber { out: conn.out.clone(), channel };
        if !h.send(PaneCmd::Attach { sub, resume_seq, reply: tx }) {
            conn.channels.lock().unwrap().remove(&channel);
            conn.out.drop_channel(channel);
            return Err(rpc(ErrorCode::NotFound, "pane gone"));
        }
        let start = rx.await.map_err(|_| rpc(ErrorCode::NotFound, "pane gone"))?;
        Ok((channel, start))
    }

    async fn pane_attach(self: &Arc<Self>, conn: &Arc<ConnCtx>, p: PaneAttachParams, tr: &mut Vec<Frame>) -> Result<Value, RpcError> {
        let h = self.pane_or_404(p.pane)?;
        let _serial = conn.attach_lock.lock().await;
        // One channel per pane per connection: re-attach replaces the old one.
        for ch in conn.channels_for(p.pane) {
            self.detach_channel(conn, ch, true);
        }
        let tick = self.tick();
        h.views.lock().unwrap().entry(conn.id).or_insert(View { size: None, active_at: tick }).active_at = tick;
        let (channel, start) = self.attach(conn, &h, p.resume_seq).await?;
        tracing::debug!(conn = conn.id, pane = %p.pane, channel = channel.0, resume_seq = ?p.resume_seq, "pane: attached");
        self.apply_size(&h);
        Self::attach_value(channel, start, tr)
    }

    /// Stop `ch` on `conn`. `echo` sends a CLOSE frame to the client.
    pub fn detach_channel(&self, conn: &ConnCtx, ch: ChannelId, echo: bool) {
        if self.close_stream(conn, ch, echo) {
            return;
        }
        let Some(h) = conn.channels.lock().unwrap().remove(&ch) else { return };
        tracing::debug!(conn = conn.id, pane = %h.id, channel = ch.0, echo, "pane: detached");
        h.send(PaneCmd::Detach { conn: conn.id, channel: ch });
        if echo {
            if let Ok(f) = mmux_proto::frame::Frame::close(ch, &Default::default()) {
                conn.out.close_channel(ch, f);
            }
        } else {
            conn.out.drop_channel(ch);
        }
        if conn.channels_for(h.id).is_empty() {
            h.views.lock().unwrap().remove(&conn.id);
            self.apply_size(&h);
        }
    }

    /// Connection closed: detach everything it had.
    pub fn conn_gone(&self, conn: &ConnCtx) {
        self.bus.conn_gone(conn.id);
        self.rports.conn_gone(conn.id);
        self.files.conn_gone(conn.id);
        self.conn_streams_gone(conn);
        let chans: Vec<ChannelId> = conn.channels.lock().unwrap().keys().copied().collect();
        for ch in chans {
            self.detach_channel(conn, ch, false);
        }
        let hs: Vec<_> = self.panes.lock().unwrap().values().cloned().collect();
        for h in hs {
            if h.views.lock().unwrap().remove(&conn.id).is_some() {
                self.apply_size(&h); // F16
            }
        }
        self.conns.lock().unwrap().remove(&conn.id);
    }

    /// Activity from `conn` on a pane (input, focus): it becomes the latest
    /// active client and its requested size wins.
    pub fn touch(&self, conn: u64, h: &PaneHandle) {
        let tick = self.tick();
        h.focused_at.store(tick, Ordering::Relaxed);
        let changed = {
            let mut v = h.views.lock().unwrap();
            let latest = v.values().map(|v| v.active_at).max().unwrap_or(0);
            let e = v.entry(conn).or_insert(View { size: None, active_at: 0 });
            let was_latest = e.active_at == latest && latest != 0;
            e.active_at = tick;
            !was_latest
        };
        if changed {
            self.apply_size(h);
        }
    }

    /// Size policy (§4): the latest active attached client with a size decides.
    fn apply_size(&self, h: &PaneHandle) {
        let want = h.views.lock().unwrap().values().filter(|v| v.size.is_some()).max_by_key(|v| v.active_at).and_then(|v| v.size);
        if let Some(size) = want {
            h.request_size(size);
        }
    }
}

/// `client.list` (no params) → [`ClientListResult`]: the §4 `Client` model.
/// Typed in the mmux-proto method table (`Call::ClientList`).
pub const CLIENT_LIST: &str = <mmux_proto::methods::m::ClientList as mmux_proto::methods::Method>::NAME;
pub use mmux_proto::methods::ClientListResult;

/// Initial and per-chunk credit for a plugin's `pane.attach` stream.
const PLUGIN_STREAM_CREDIT: u32 = 1 << 20;

impl Daemon {
    /// A worktree was removed (by `worktree.remove` or from outside): every
    /// live session bound to it becomes `dead`, its panes are stopped and
    /// `session.changed` goes out (§8, review-2 F4).
    pub(crate) fn worktree_gone(&self, wt: WorktreeId) {
        let ids: Vec<SessionId> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.worktree_id == Some(wt) && s.state == SessionState::Live)
            .map(|s| s.id)
            .collect();
        for sid in ids {
            let panes = {
                let mut ss = self.sessions.lock().unwrap();
                let Some(s) = ss.get_mut(&sid) else { continue };
                s.state = SessionState::Dead;
                std::mem::take(&mut s.panes)
            };
            for pid in panes {
                if let Some(h) = self.panes.lock().unwrap().remove(&pid) {
                    h.send(PaneCmd::Shutdown);
                }
                self.nvims.lock().unwrap().remove(&pid);
                self.journal(Rec::PaneRemove(pid));
                self.delete_pane_files(pid);
            }
            tracing::info!(session = %sid, worktree = %wt, "worktree removed: session is dead");
            self.session_changed(sid);
        }
    }

    /// Plugin `pane.attach{pane}` (needs `pane.read`): stream the pane's
    /// output to the plugin as `pane.output{pane, seq, bytes}` events through
    /// its bounded event queue (a slow plugin drops output, never blocks the
    /// pane). The current screen comes first as `pane.output{snapshot: true}`.
    pub(crate) async fn plugin_attach(self: &Arc<Self>, plugin: &str, pane: PaneId) -> Result<Value, RpcError> {
        let h = self.pane_or_404(pane)?;
        let _ = self.plugin_detach(plugin, pane);
        let (out, mut resync_rx) = ConnOut::new(self.next_conn_id());
        let out = Arc::new(out);
        let ctx = Arc::new(ConnCtx::new(out.id, out.clone(), false));
        let (ch, start) = self.attach(&ctx, &h, None).await?;
        out.add_credit(ch, PLUGIN_STREAM_CREDIT);
        let seq = match &start {
            AttachStart::Snapshot(snap) => {
                let bytes = snap.bytes.clone();
                self.plugins.push_event(plugin, "pane.output", serde_json::json!({"pane": pane.to_string(), "seq": snap.seq, "snapshot": true, "bytes": bytes}));
                snap.seq
            }
            AttachStart::Resumed { seq } => *seq,
        };
        let gen = self.tick();
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        self.plugin_streams.lock().unwrap().insert((plugin.to_owned(), pane), (gen, stop_tx));
        let weak = Arc::downgrade(self);
        let name = plugin.to_owned();
        tokio::spawn(async move {
            let mut lagged = false;
            loop {
                tokio::select! {
                    _ = out.wait() => {}
                    _ = &mut stop_rx => break,
                    r = resync_rx.recv() => if r.is_some() { lagged = true },
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                let Some(d) = weak.upgrade() else { break };
                if !d.plugins.is_running(&name) {
                    break;
                }
                let mut closed = false;
                for f in out.take_batch() {
                    if let Some((seq, bytes)) = f.as_data() {
                        let n = bytes.len() as u32;
                        d.plugins.push_event(&name, "pane.output", serde_json::json!({"pane": pane.to_string(), "seq": seq, "bytes": bytes.to_vec()}));
                        out.add_credit(ch, n);
                    } else if f.kind == mmux_proto::frame::FrameKind::Close {
                        closed = true;
                    }
                }
                if lagged {
                    // the pane outran our queue: restart from a fresh screen
                    d.plugins.push_event(&name, "pane.output", serde_json::json!({"pane": pane.to_string(), "lagged": true}));
                    break;
                }
                if closed {
                    d.plugins.push_event(&name, "pane.output", serde_json::json!({"pane": pane.to_string(), "closed": true}));
                    break;
                }
            }
            if let Some(d) = weak.upgrade() {
                d.detach_channel(&ctx, ch, false);
                let mut m = d.plugin_streams.lock().unwrap();
                if m.get(&(name.clone(), pane)).is_some_and(|(g, _)| *g == gen) {
                    m.remove(&(name, pane));
                }
            }
            out.close();
        });
        ok(&PaneAttachResult { channel: ChannelId(0), start: AttachStart::Resumed { seq } })
    }

    /// Plugin `pane.detach{pane}`: stop its output stream.
    pub(crate) fn plugin_detach(&self, plugin: &str, pane: PaneId) -> Result<Value, RpcError> {
        match self.plugin_streams.lock().unwrap().remove(&(plugin.to_owned(), pane)) {
            Some((_, stop)) => {
                let _ = stop.send(());
                ok(&Empty {})
            }
            None => Err(rpc(ErrorCode::NotFound, format!("pane {pane} is not attached by plugin {plugin}"))),
        }
    }

    /// Output streams a plugin holds (tests, diagnostics).
    pub fn plugin_stream_count(&self, plugin: &str) -> usize {
        self.plugin_streams.lock().unwrap().keys().filter(|(p, _)| p == plugin).count()
    }
}

/// Delete everything saved for `session` (screen files, nvim sessions,
/// journal records). Works with the daemon stopped (`mmuxd forget`).
pub fn forget_offline(state_dir: &Path, session: SessionId, journal: Option<&Journal>) -> usize {
    let own;
    let j = match journal {
        Some(j) => j,
        None => match Journal::open(state_dir) {
            Ok((j, _)) => {
                own = j;
                &own
            }
            Err(_) => return 0,
        },
    };
    let st = j.state();
    let panes: Vec<PaneId> = st.panes.values().filter(|p| p.session_id == session).map(|p| p.id).collect();
    for id in &panes {
        let _ = std::fs::remove_file(state_dir.join("panes").join(format!("{id}.vt")));
        let _ = std::fs::remove_file(nvim::session_file_for(state_dir, *id));
        j.append(Rec::PaneRemove(*id));
    }
    j.append(Rec::SessionRemove(session));
    let _ = j.compact();
    panes.len()
}

/// Resolve a session by id or (unique) name from the journal.
pub fn find_session(state: &State, key: &str) -> Option<SessionId> {
    if let Ok(id) = key.parse::<SessionId>() {
        if state.sessions.contains_key(&id) {
            return Some(id);
        }
    }
    let m: Vec<_> = state.sessions.values().filter(|s| s.session.name == key).collect();
    (m.len() == 1).then(|| m[0].session.id)
}

fn load_host_id(dir: &Path) -> HostId {
    let p = dir.join("host_id");
    if let Some(id) = std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse().ok()) {
        return id;
    }
    let id = HostId::new();
    let _ = std::fs::write(&p, id.to_string());
    id
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return String::new();
    }
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn secret_env_names() {
        for k in ["GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY", "API_KEY", "DB_PASSWORD", "SSH_KEY"] {
            assert!(super::is_secret_env(k), "{k}");
        }
        for k in ["PATH", "EDITOR", "RUST_LOG", "KEYMAP_MODE"] {
            assert!(!super::is_secret_env(k), "{k}");
        }
    }
}
