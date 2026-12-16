//! Hosts: connect through mmux-core's [`HostConn`] (Live: connectors from config;
//! Fixture: in-process fake daemons), feed connection state, events and connect-sheet
//! steps into the store, attach restored panes.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use mmux_core::conn::{ConnectOpts, HostConn};
use mmux_core::connector::{DynConnector, PromptUi, Registry, StepState, Ui, UiPrompt};
use mmux_model::store::{ConnState, ConnectStep, Intent, PaneInfo};
use mmux_model::view::Status;
use mmux_proto::events::EventData;
use mmux_proto::ids::HostId;
use mmux_proto::model::Size;
use serde_json::json;

use crate::core::{conn_state, host_id_for, HostHandle, Inner, Out};

/// The connect sheet (§7): connector steps + prompts → `Intent::ConnectProgress`.
pub struct AppUi {
    gated: bool,
    pub i: Weak<Inner>,
    pub host_id: HostId,
    pub name: String,
    pub steps: Mutex<Vec<ConnectStep>>,
    /// R-AUTOCONNECT: an automatic attempt: no connect sheet, no prompts, no
    /// browser. Anything that needs the user fails the attempt (`needed_user`).
    /// Cleared once connected, so later reauths prompt as usual.
    pub auto: AtomicBool,
    pub needed_user: AtomicBool,
}

impl AppUi {
    pub fn new(i: &Arc<Inner>, host_id: HostId, name: &str, auto: bool, gated: bool) -> AppUi {
        AppUi {
            gated,
            i: Arc::downgrade(i),
            host_id,
            name: name.into(),
            steps: Mutex::default(),
            auto: AtomicBool::new(auto),
            needed_user: AtomicBool::new(false),
        }
    }

    /// In an automatic attempt: note that the user was needed; true = don't ask.
    fn quiet(&self) -> bool {
        if self.auto.load(Ordering::SeqCst) {
            self.needed_user.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    fn push(&self, prompt: Option<String>, secret: bool) {
        if self.auto.load(Ordering::SeqCst) {
            return; // quiet: progress of an automatic attempt shows only in the host row
        }
        let Some(i) = self.i.upgrade() else { return };
        let steps = self.steps.lock().unwrap().clone();
        i.apply(Intent::ConnectProgress {
            host_id: self.host_id,
            steps: steps.clone(),
            prompt,
            secret,
            digits: None,
        });
        i.emit_event(json!({"type": "connector", "host": self.name, "steps": steps}));
    }
}

#[async_trait]
impl PromptUi for AppUi {
    async fn before_reconnect(&self) {
        if self.gated {
            if let Some(i) = self.i.upgrade() {
                crate::hooks::before_connect(&i, &self.name, true).await;
            }
        }
    }

    fn step(&self, step: &str, state: StepState) {
        let st = match state {
            StepState::Running | StepState::Other => "active",
            StepState::Ok => "done",
            StepState::Failed => "failed",
        };
        {
            let mut s = self.steps.lock().unwrap();
            // "Probe host: Linux x86_64 · mmuxd 0.1.0" is how "Probe host" finishes: one row
            let base = |n: &str| n.split(':').next().unwrap_or(n).trim().to_string();
            match s.iter().position(|x| base(&x.name) == base(step)) {
                Some(k) => {
                    // a step starting again is a new attempt: what came after it is stale
                    // (the old "✕ Sign in" under a fresh probe)
                    if st == "active" && s[k].state != "active" {
                        s.truncate(k + 1);
                    }
                    s[k].name = step.into();
                    s[k].state = st.into();
                }
                None => s.push(ConnectStep {
                    name: step.into(),
                    state: st.into(),
                    detail: None,
                }),
            }
        }
        self.push(None, false);
    }

    async fn prompt(&self, p: &UiPrompt) -> Option<String> {
        self.prompt_secret(p).await.map(|x| x.0)
    }

    /// R-SSHPASS: the connect sheet's secure field (dots), with a
    /// "Remember password" checkbox when `p.remember`. The text goes only
    /// through the oneshot: never into state, events or the journal.
    async fn prompt_secret(&self, p: &UiPrompt) -> Option<(String, bool)> {
        if self.quiet() {
            tracing::info!(host = %self.name, "connect prompt in an automatic attempt: needs the user");
            return None;
        }
        // never the answer; the prompt id/flags only
        tracing::debug!(host = %self.name, prompt = %p.id, masked = p.secret, remember = p.remember, "connect prompt shown");
        let i = self.i.upgrade()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        i.prompts.lock().unwrap().insert(self.host_id, tx);
        drop(i);
        self.push(Some(p.text.clone()), p.secret);
        if p.remember {
            if let Some(i) = self.i.upgrade() {
                i.apply(Intent::ConnectOffer {
                    host_id: self.host_id,
                });
            }
        }
        // A timed-out or refreshed script prepare drops this future. Discard
        // its abandoned prompt so it cannot keep automatic retries paused.
        struct PromptGuard<'a> {
            app: &'a AppUi,
            rx: tokio::sync::oneshot::Receiver<Option<(String, bool)>>,
        }
        impl Drop for PromptGuard<'_> {
            fn drop(&mut self) {
                let Some(i) = self.app.i.upgrade() else { return };
                let host_id = self.app.host_id;
                let mut pending = i.prompts.lock().unwrap();
                self.rx.close();
                if pending.get(&host_id).is_some_and(|tx| tx.is_closed()) {
                    pending.remove(&host_id);
                    drop(pending);
                    i.apply(Intent::ConnectDone { host_id });
                }
            }
        }
        let mut guard = PromptGuard { app: self, rx };
        (&mut guard.rx).await.ok().flatten()
    }

    async fn open_url(&self, url: &str) {
        if self.quiet() {
            return;
        }
        if let Some(i) = self.i.upgrade() {
            i.send(Out::Url(url.to_string()));
        }
    }

    fn notify(&self, text: &str) {
        if self.auto.load(Ordering::SeqCst) {
            return;
        }
        if let Some(i) = self.i.upgrade() {
            i.send(Out::Toast(
                json!({"id": 0, "text": text, "level": "info"}).to_string(),
            ));
        }
    }

    async fn run_interactive(
        &self,
        _cmd: &str,
        _env: &BTreeMap<String, String>,
    ) -> std::io::Result<i32> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, INTERACTIVE_ERROR))
    }
}

/// Short local host name (`mbp`).
pub fn local_name() -> String {
    let mut buf = [0u8; 256];
    let n = unsafe {
        if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) != 0 {
            return "local".into();
        }
        buf.iter().position(|b| *b == 0).unwrap_or(buf.len())
    };
    let s = String::from_utf8_lossy(&buf[..n]).to_string();
    let short = s.split('.').next().unwrap_or("local").to_ascii_lowercase();
    if short.is_empty() {
        "local".into()
    } else {
        short
    }
}

/// Live mode: connect the local daemon + every `[hosts.*]` from config.
pub fn start_live(i: &Arc<Inner>) {
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    let cfg = parse_config(&text);
    let reg = Registry::new(cfg.clone());
    tracing::info!(hosts = reg.hosts().len(), "hosts: starting live connections");
    let local = reg.host("local");
    start_host(
        i,
        local_name(),
        true,
        reg.connector_for(&local).map_err(|e| e.to_string()),
    );
    for (name, c) in remote_hosts(&reg, &text) {
        start_host(i, name, false, c);
    }
    crate::autoconnect::start(i);
}

/// The connector config of `text`; a broken one logs and falls back to the defaults.
fn parse_config(text: &str) -> mmux_core::connector::Config {
    mmux_core::connector::Config::parse(text).unwrap_or_else(|e| {
        tracing::warn!(err = %e, "hosts: config has errors; using default connectors");
        Default::default()
    })
}

/// Live mode, after a config reload: add the `[hosts.*]` that aren't in the sidebar
/// yet, as launch would have (connect, or "click to connect" with `auto_connect = false`).
/// Before launch's own connect has run (login env capture), it picks them up itself.
pub fn sync_live(i: &Arc<Inner>) {
    if !matches!(i.mode, crate::CoreMode::Live { connect: true, .. })
        || !i.auto.started.load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    let cfg = match mmux_core::connector::Config::parse(&text) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(err = %e, "hosts: config reload has errors; hosts unchanged");
            return;
        }
    };
    let reg = Registry::new(cfg);
    let known: std::collections::HashSet<HostId> =
        i.st.lock().unwrap().app.hosts.keys().copied().collect();
    for (name, c) in remote_hosts(&reg, &text) {
        if !known.contains(&host_id_for(&name)) {
            tracing::info!(host = %name, "hosts: host added by config reload");
            i.emit_event(json!({"type": "host_added", "host": name}));
            start_host(i, name, false, c);
        }
    }
}

const INTERACTIVE_ERROR: &str = "interactive = true requires a terminal. Use a host-connect hook or the CLI.";
/// What both forms of the interactive-step error say (this one and `InteractiveStep::host_note`).
const INTERACTIVE_MARK: &str = "interactive = true requires a terminal";

/// GH #4: the host-listing note for each host whose connector has a `before` step with
/// `interactive = true` (the app can't run it): what's wrong and the `[[hook]]` to write
/// instead, built from the connector's name, `run` and hosts. `text` is the config file.
pub fn interactive_notes(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for s in mmux_model::config::interactive_steps("config.toml", text) {
        for h in &s.hosts {
            out.entry(h.clone()).or_insert_with(|| s.host_note());
        }
    }
    out
}

fn app_connector(
    reg: &Registry,
    h: &mmux_core::connector::HostConfig,
    notes: &BTreeMap<String, String>,
) -> Result<DynConnector, String> {
    if crate::autoconnect::interactive(&reg.config, &h.name) {
        return Err(notes
            .get(&h.name)
            .cloned()
            .unwrap_or_else(|| format!("[connectors.{}] {INTERACTIVE_ERROR}", h.connect)));
    }
    reg.connector_for(h).map_err(|e| e.to_string())
}

/// Configured remote hosts (not the local machine) with their connectors.
fn remote_hosts(reg: &Registry, text: &str) -> Vec<(String, Result<DynConnector, String>)> {
    let notes = interactive_notes(text);
    reg.hosts()
        .into_iter()
        .filter(|h| h.name != "local" && h.connect != "local")
        .map(|h| {
            let c = app_connector(reg, &h, &notes);
            (h.name.clone(), c)
        })
        .collect()
}

/// One host at launch or when added to config: connect it, or show it disconnected.
fn start_host(i: &Arc<Inner>, name: String, local: bool, c: Result<DynConnector, String>) {
    let id = host_id_for(&name);
    if !crate::autoconnect::auto_connect(i, &name, local) {
        // R-AUTOCONNECT: `auto_connect = false` → shown, connected on click
        tracing::debug!(host = %name, "host has auto_connect = false; not connecting");
        i.apply(Intent::HostUpdate {
            host_id: id,
            name: name.clone(),
            state: ConnState::Disconnected,
            latency_ms: None,
            local,
        });
        crate::autoconnect::on_state(i, &name, local, ConnState::Disconnected);
        match &c {
            // a connector the app can't run: the row says so now, not after a click (GH #4)
            Err(e) if e.contains(INTERACTIVE_MARK) => {
                crate::autoconnect::setup_error(i, &name, e);
                i.emit_event(json!({"type": "host", "host": name, "state": "disconnected", "auto_connect": false, "error": e}));
            }
            _ => i.emit_event(
                json!({"type": "host", "host": name, "state": "disconnected", "auto_connect": false}),
            ),
        }
        return;
    }
    match c {
        // the launch connect is automatic: startup hooks with blocks = "connect" hold it
        Ok(c) => connect_host_gated(i, name, local, c, ConnectOpts::default(), None, None, false, true),
        Err(e) => {
            tracing::error!(host = %name, err = %e, "host connector config invalid");
            i.apply(Intent::HostUpdate {
                host_id: id,
                name: name.clone(),
                state: ConnState::Failed,
                latency_ms: None,
                local,
            });
            crate::autoconnect::setup_error(i, &name, &e);
            i.emit_event(json!({"type": "host", "host": name, "state": "failed", "error": e}));
        }
    }
}

/// Connect one host in the background; on success register it and attach its panes.
pub fn connect_host(
    i: &Arc<Inner>,
    name: String,
    local: bool,
    connector: DynConnector,
    opts: ConnectOpts,
    latency_ms: Option<u32>,
    fake: Option<mmux_core::conn::fake::FakeDaemon>,
) {
    connect_host_with(i, name, local, connector, opts, latency_ms, fake, false)
}

/// [`connect_host`]; `auto` = an automatic retry (quiet [`AppUi`], R-AUTOCONNECT).
#[allow(clippy::too_many_arguments)]
pub fn connect_host_with(
    i: &Arc<Inner>,
    name: String,
    local: bool,
    connector: DynConnector,
    opts: ConnectOpts,
    latency_ms: Option<u32>,
    fake: Option<mmux_core::conn::fake::FakeDaemon>,
    auto: bool,
) {
    connect_host_gated(i, name, local, connector, opts, latency_ms, fake, auto, auto)
}

/// [`connect_host_with`]; `automatic` = launch or a retry: hooks with blocks = "connect" hold it
/// (a click waits only for the host's pre-connect hooks; docs/hooks.md).
#[allow(clippy::too_many_arguments)]
fn connect_host_gated(
    i: &Arc<Inner>,
    name: String,
    local: bool,
    connector: DynConnector,
    mut opts: ConnectOpts,
    latency_ms: Option<u32>,
    fake: Option<mmux_core::conn::fake::FakeDaemon>,
    auto: bool,
    automatic: bool,
) {
    let id = host_id_for(&name);
    i.apply(Intent::HostUpdate {
        host_id: id,
        name: name.clone(),
        state: ConnState::Connecting,
        latency_ms,
        local,
    });
    opts.client_name = "mmux-app".into();
    if local || fake.is_some() {
        opts.bootstrap = None;
    }
    let gated = !local && fake.is_none();
    let app_ui = Arc::new(AppUi::new(i, id, &name, auto, gated));
    let ui: Ui = app_ui.clone();
    let w = Arc::downgrade(i);
    let span = tracing::info_span!("host", host = %name, local, auto);
    tracing::debug!(parent: &span, host = %name, connector = connector.kind(), automatic, "host connect requested");
    i.spawn(tracing::Instrument::instrument(async move {
        if gated {
            let Some(i) = w.upgrade() else { return };
            crate::hooks::before_connect(&i, &name, automatic).await;
        }
        let r = HostConn::connect(&name, connector, ui, opts).await;
        let Some(i) = w.upgrade() else { return };
        match r {
            Ok(conn) => {
                app_ui.auto.store(false, Ordering::SeqCst);
                let live = fake.is_none();
                let h = Arc::new(HostHandle { name: name.clone(), id, local, conn, session: tokio::sync::Mutex::new(None), fake });
                i.hosts.lock().unwrap().insert(id, h.clone());
                let transport = h.conn.transport();
                i.apply(Intent::HostTransport { host_id: id, transport: transport.as_ref().map(|t| t.transport.to_owned()) });
                i.apply(Intent::HostUpdate { host_id: id, name: name.clone(), state: ConnState::Connected, latency_ms, local });
                i.apply(Intent::ConnectDone { host_id: id });
                i.emit_event(json!({"type": "host", "host": name, "state": "connected", "auto": auto, "transport": transport.map(|t| t.to_string())}));
                if live {
                    crate::autoconnect::on_state(&i, &name, local, ConnState::Connected);
                }
                if let Err(e) = h.conn.subscribe(&["pane.*".to_string(), "session.*".to_string(), "git.*".to_string(), "plugin.*".to_string(), "nvim.*".to_string(), "resource.*".to_string(), mmux_proto::files::TOPICS[0].to_string(), mmux_proto::agents::TOPICS[0].to_string(), mmux_fleetctl::status::TOPIC.to_string(), mmux_proto::agent_session::TOPIC_SESSION.to_string()]).await { // f34: + app.instance; f52: + agent.session
                    tracing::warn!(host = %name, err = %e, "host event subscribe failed");
                }
                watch_host(&i, h.clone(), latency_ms);
                crate::agents::on_connect(&i, &h);
                crate::apps::on_connect(&i, &h); // f34
                attach_restored(&i, &h).await;
                crate::services::reload_host(&i, &h);
            }
            Err(f) => {
                tracing::debug!(host = %name, err = %f, needed_user = app_ui.needed_user.load(Ordering::SeqCst), "host connect failed (app)");
                i.apply(Intent::HostUpdate { host_id: id, name: name.clone(), state: ConnState::Failed, latency_ms: None, local });
                i.emit_event(json!({"type": "host", "host": name, "state": "failed", "error": f.to_string(), "auto": auto}));
                if let Some(note) = mmux_core::bootstrap::build_note(&f.to_string()) {
                    crate::autoconnect::setup_error(&i, &name, note);
                    return;
                }
                if app_ui.needed_user.load(Ordering::SeqCst) {
                    crate::autoconnect::needs_user(&i, &name);
                }
                crate::autoconnect::on_state(&i, &name, local, ConnState::Failed);
            }
        }
    }, span));
}

/// Connection state + daemon events → intents.
fn watch_host(i: &Arc<Inner>, h: Arc<HostHandle>, latency_ms: Option<u32>) {
    let w = Arc::downgrade(i);
    let h2 = h.clone();
    i.spawn(async move {
        let mut st = h2.conn.state();
        while st.changed().await.is_ok() {
            let state = st.borrow().clone();
            let s = conn_state(&state);
            let Some(i) = w.upgrade() else { return };
            // a replaced connection (reconnect click / auto retry) no longer speaks for the host
            if !i.host(&h2.id).is_some_and(|cur| Arc::ptr_eq(&cur, &h2)) {
                tracing::debug!(host = %h2.name, "host connection replaced; old watcher stops");
                return;
            }
            tracing::debug!(host = %h2.name, state = s.name(), "host state");
            // a reconnect may have moved between QUIC and ssh
            let transport = (s == ConnState::Connected).then(|| h2.conn.transport()).flatten();
            if let Some(t) = &transport {
                i.apply(Intent::HostTransport { host_id: h2.id, transport: Some(t.transport.to_owned()) });
            }
            i.apply(Intent::HostUpdate {
                host_id: h2.id,
                name: h2.name.clone(),
                state: s,
                latency_ms,
                local: h2.local,
            });
            match &transport {
                Some(t) => i.emit_event(json!({"type": "host", "host": h2.name, "state": s.name(), "transport": t.to_string()})),
                None => i.emit_event(json!({"type": "host", "host": h2.name, "state": s.name()})),
            }
            if h2.fake.is_none() {
                if let mmux_core::conn::ConnState::Failed(reason) = &state {
                    if let Some(note) = mmux_core::bootstrap::build_note(reason) {
                        crate::autoconnect::setup_error(&i, &h2.name, note);
                        continue;
                    }
                }
                crate::autoconnect::on_state(&i, &h2.name, h2.local, s);
            }
        }
    });
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let mut ev = h.conn.events();
        loop {
            let e = match ev.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(host = %h.name, dropped = n, "host events lagged in the app");
                    continue;
                }
                Err(_) => return,
            };
            let Some(i) = w.upgrade() else { return };
            let d = match EventData::decode(&e.topic, &e.data) {
                Ok(d) => d,
                Err(err) => {
                    tracing::debug!(host = %h.name, topic = %e.topic, err = %err, "host event did not decode");
                    continue;
                }
            };
            on_event(&i, &h, d);
        }
    });
}

fn update_info(
    i: &Arc<Inner>,
    h: &HostHandle,
    pane: mmux_proto::ids::PaneId,
    f: impl FnOnce(&mut PaneInfo),
) {
    let p = mmux_model::layout::PaneRef::new(h.id, pane);
    let info = i.st.lock().unwrap().app.panes.get(&p).cloned();
    if let Some(mut info) = info {
        f(&mut info);
        i.apply(Intent::PaneUpdate { pane: p, info });
    }
}

fn on_event(i: &Arc<Inner>, h: &HostHandle, d: EventData) {
    match d {
        EventData::PaneExited(x) => {
            let p = mmux_model::layout::PaneRef::new(h.id, x.pane);
            update_info(i, h, x.pane, |n| {
                n.exit_code = x.status.code;
                n.exit_signal = x.status.signal;
            });
            i.apply(Intent::PaneExited { pane: p });
            i.emit_event(json!({"type": "pane_exited", "pane": crate::core::pane_key(&p), "status": x.status}));
        }
        EventData::PaneTitle(x) => update_info(i, h, x.pane, |n| n.title = x.title),
        EventData::PaneCwd(x) => update_info(i, h, x.pane, |n| n.cwd = x.cwd),
        EventData::PaneProgram(x) => update_info(i, h, x.pane, |n| n.program = x.program),
        EventData::PaneCommandStarted(x) => {
            update_info(i, h, x.pane, |n| n.status = Status::Running)
        }
        EventData::PaneCommandFinished(x) => {
            update_info(i, h, x.pane, |n| n.status = Status::Done);
            i.emit_event(
                json!({"type": "command_finished", "host": h.name, "pane": x.pane, "exit": x.exit}),
            );
        }
        EventData::SessionChanged(x) => {
            if let Some(s) = x.session.clone().filter(|s| s.layout_blob.is_some()) {
                let (i2, h2) = (i.clone(), i.host(&h.id));
                if let Some(h2) = h2 {
                    i.spawn(async move { crate::services::on_remote_layout(&i2, &h2, &s).await });
                }
            }
            if let Some(s) = x.session {
                // read-modify-write under one lock: a concurrent app-side SessionUpdate
                // (fixture status/branch) must not be overwritten with stale defaults
                let hid = h.id;
                i.mutate(|app| {
                    match app
                        .sessions
                        .iter_mut()
                        .find(|o| o.host_id == hid && o.id == s.id)
                    {
                        Some(o) => {
                            if o.name != s.name {
                                crate::core::rename_session_local(app, hid, s.id, &s.name);
                            }
                        }
                        None => app.sessions.push(crate::core::session_info(
                            hid,
                            s.id,
                            &s.name,
                            None,
                            Status::Idle,
                        )),
                    }
                });
            } else {
                // GH #20: the session ended (killed, or an app's per-job session after its last
                // pane exited): its row and the tabs showing only its panes go
                i.apply(Intent::SessionEnded {
                    host_id: h.id,
                    session: x.id,
                });
            }
        }
        EventData::GitChanged(x) => {
            i.emit_event(json!({"type": "git_changed", "host": h.name, "worktree": x.worktree}));
            if let Some(h2) = i.host(&h.id) {
                crate::services::on_git_changed(i, &h2, x.worktree);
            }
        }
        // R-OPEN
        EventData::PaneOpen(x) => {
            if let Some(h2) = i.host(&h.id) {
                crate::services::on_pane_open(i, &h2, x);
            }
        }
        EventData::ResourceChanged(x) => {
            if let Some(h2) = i.host(&h.id) {
                crate::services::on_resource_changed(i, &h2, x.id, x.content);
            }
        }
        EventData::PluginViewUpdated(x) => {
            if let Some(h2) = i.host(&h.id) {
                crate::services::on_view_updated(i, &h2, &x.view);
            }
        }
        // mmux.nvim (typed daemon events): header label `nvim · file` + diagnostics badge
        EventData::NvimBuffer(x) => update_info(i, h, x.pane, |n| {
            n.kind = mmux_proto::model::PaneKind::Nvim;
            n.nvim
                .get_or_insert_with(Default::default)
                .on_buffer(&x.event, x.buf, x.path, x.modified)
        }),
        EventData::NvimCursor(x) => update_info(i, h, x.pane, |n| {
            n.nvim
                .get_or_insert_with(Default::default)
                .on_cursor(x.buf, x.path, x.line, x.col)
        }),
        EventData::NvimDiagnostics(x) => update_info(i, h, x.pane, |n| {
            let c = x.counts;
            n.nvim.get_or_insert_with(Default::default).on_diagnostics(
                x.buf,
                mmux_model::view::DiagBadge {
                    error: c.error,
                    warn: c.warn,
                    info: c.info,
                    hint: c.hint,
                },
            )
        }),
        EventData::PaneFocusRequest(x) => {
            let p = mmux_model::layout::PaneRef::new(h.id, x.pane);
            let shown =
                i.st.lock()
                    .unwrap()
                    .app
                    .workspaces
                    .values()
                    .any(|w| w.tabs.iter().any(|t| t.layout.contains(p)));
            if shown {
                i.apply(Intent::Focus { pane: p });
            }
        }
        EventData::Unknown { topic, data } if topic == <mmux_proto::files::t::ClipRequest as mmux_proto::events::Topic>::NAME => {
            if let Ok(req) = mmux_proto::value::from_value(&data) {
                crate::clip::on_clip_request(i, h, req);
            }
        }
        other => { crate::apps::on_event(i, h, &other); crate::agents::on_event(i, h, &other) } // f34: + apps
    }
}

/// Re-attach panes of restored layouts on this host; drop the ones that are gone.
async fn attach_restored(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    let want: Vec<(mmux_model::layout::PaneRef, u16, u16)> = {
        let s = i.st.lock().unwrap();
        s.app
            .all_panes()
            .into_iter()
            .filter(|p| p.host_id == h.id)
            .map(|p| {
                let (c, r) = s.app.sizes.get(&p).copied().unwrap_or((80, 24));
                (p, c, r)
            })
            .collect()
    };
    for (p, c, r) in want {
        if i.pane(&p).is_some() {
            continue;
        }
        match tokio::time::timeout(
            Duration::from_secs(10),
            h.conn.attach(p.pane_id, Some(Size { cols: c, rows: r })),
        )
        .await
        {
            Ok(Ok(ap)) => {
                i.attach_pane(p, c, r, ap);
                if !i.st.lock().unwrap().app.panes.contains_key(&p) {
                    i.apply(Intent::PaneUpdate {
                        pane: p,
                        info: PaneInfo {
                            pane: Some(p),
                            ..Default::default()
                        },
                    });
                }
            }
            r => {
                let err = match r {
                    Ok(Err(e)) => e.to_string(),
                    _ => "timed out".to_string(),
                };
                tracing::info!(host = %h.name, pane = %p.pane_id, err = %err, "restored pane is gone; closing it");
                i.apply(Intent::PaneClosed { pane: p })
            }
        }
    }
    restore_sessions(i, h).await;
}

/// After a relaunch the layouts come back from the app's state but the sidebar's
/// session rows don't: ask the daemon which sessions the restored panes belong to
/// and put those rows (and the panes' session) back.
async fn restore_sessions(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    let list = match h.conn.call::<mmux_proto::methods::m::SessionList>(&mmux_proto::methods::Empty {}).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(host = %h.name, err = %e, "restore sessions: session.list failed");
            return;
        }
    };
    let hid = h.id;
    i.mutate(|app| {
        let shown: std::collections::BTreeSet<_> = app
            .all_panes()
            .into_iter()
            .filter(|p| p.host_id == hid)
            .map(|p| p.pane_id)
            .collect();
        for s in &list.sessions {
            if !s.panes.iter().any(|p| shown.contains(p)) {
                continue;
            }
            if !app.sessions.iter().any(|o| o.host_id == hid && o.id == s.id) {
                app.sessions.push(crate::core::session_info(hid, s.id, &s.name, None, Status::Idle));
            }
            for p in &s.panes {
                let r = mmux_model::layout::PaneRef::new(hid, *p);
                if let Some(info) = app.panes.get_mut(&r) {
                    info.session_id.get_or_insert(s.id);
                    info.session_name.get_or_insert_with(|| s.name.clone());
                }
            }
        }
    });
}

/// R2 N9: reconnect a host that is signed out / offline / failed (sidebar host click):
/// fixture hosts reopen their connect sheet, live hosts run their connector again.
pub fn reconnect(i: &Arc<Inner>, name: &str) -> Result<(), String> {
    let id = host_id_for(name);
    if i.fixture.lock().unwrap().is_some() {
        return if crate::fixture::reopen_connect(i, id) {
            Ok(())
        } else {
            Err(format!("{name}: nothing to reconnect"))
        };
    }
    // A dropped host already has a supervisor. Wake it instead of starting
    // a parallel connection that would lose the attached pane streams.
    if let Some(h) = i.host(&id) {
        if matches!(*h.conn.state().borrow(), mmux_core::conn::ConnState::Reconnecting { .. }) {
            h.conn.kick();
            return Ok(());
        }
    }
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    let cfg = mmux_core::connector::Config::parse(&text).unwrap_or_default();
    let reg = Registry::new(cfg);
    let (local, c) = live_connector(&reg, &text, name).inspect_err(|e| tracing::warn!(host = %name, err = %e, "host reconnect: no connector"))?;
    tracing::info!(host = %name, "host reconnect requested by the user");
    crate::autoconnect::user_connect(i, name);
    connect_host(
        i,
        name.to_string(),
        local,
        c,
        ConnectOpts::default(),
        None,
        None,
    );
    Ok(())
}

/// The connector of a live host by sidebar name (the local machine included).
fn live_connector(reg: &Registry, text: &str, name: &str) -> Result<(bool, DynConnector), String> {
    if name == local_name() {
        return Ok((
            true,
            reg.connector_for(&reg.host("local"))
                .map_err(|e| e.to_string())?,
        ));
    }
    let h = reg
        .hosts()
        .into_iter()
        .find(|h| h.name == name)
        .ok_or_else(|| format!("no [hosts.{name}] in config"))?;
    Ok((false, app_connector(reg, &h, &interactive_notes(text))?))
}

/// R-AUTOCONNECT: one automatic attempt for a live host (quiet UI, no sheet).
pub fn connect_auto(i: &Arc<Inner>, name: &str) -> Result<(), String> {
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    let reg = Registry::new(mmux_core::connector::Config::parse(&text).map_err(|e| e.to_string())?);
    let (local, c) = live_connector(&reg, &text, name)?;
    connect_host_with(
        i,
        name.to_string(),
        local,
        c,
        ConnectOpts::default(),
        None,
        None,
        true,
    );
    Ok(())
}
