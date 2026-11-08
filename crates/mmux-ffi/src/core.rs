//! The app runtime behind the C ABI (§11): AppState store + effect executor, hosts
//! (mmux-core HostConn; fixture = in-process fake daemons), per-pane libghostty-vt
//! terminals → coalesced PaneFrames, config watch + hot reload, app journal, ctl server.
//!
//! Threads: a tokio runtime (2 workers) does all I/O; one `mmux-emit` thread delivers
//! every observer callback in order (so callbacks may re-enter the core safely).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc as smpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use mmux_core::conn::{AttachedPane, HostConn, PaneOutput};
use mmux_model::expr::{Context, Value as EVal};
use mmux_model::keymap::KeyResult;
use mmux_model::layout::{PaneRef, RectF};
use mmux_model::store::{
    eval_wait, reduce, AppState, ConnState, Effect, Intent, PaneInfo, SessionInfo,
};
use mmux_model::view::{diff, ViewModel};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_proto::methods::{m, PaneKillParams, PaneSpawnParams, SessionCreateParams};
use mmux_proto::model::{PaneKind, Size};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Notify};

use crate::journal::Journal;
use crate::panes::{self, PaneTerm};
use crate::types::*;

/// Callbacks to the app (JSON payloads, see docs/ffi-api.md).
pub trait Observer: Send + Sync + 'static {
    fn on_state(&self, diff_json: &str);
    fn on_pane_frame(&self, pane: &str, frame_json: &str);
    fn on_ctl_request(&self, id: u64, req_json: &str);
    fn on_toast(&self, toast_json: &str);
    fn on_open_url(&self, url: &str);
    /// An agent notification to post (`Effect::AgentAlert` as JSON; harness/agents/CONTRACTS.md §7).
    fn on_agent_alert(&self, alert_json: &str) {
        let _ = alert_json;
    }
    /// Set (Some) or clear (None) the dock badge.
    fn on_dock_badge(&self, text: Option<&str>) {
        let _ = text;
    }
    /// Show the apps consent sheet (`Effect::AppConsentPrompt` as JSON; harness/apps/CONTRACTS.md §9.4).
    fn on_app_consent(&self, json: &str) {
        let _ = json;
    }
    /// A web panel bridge reply (`Effect::AppPanelReply` as JSON; §12.2).
    fn on_app_panel_reply(&self, json: &str) {
        let _ = json;
    }
    /// An app notification (`Effect::AppNotify` as JSON).
    fn on_app_notify(&self, json: &str) {
        let _ = json;
    }
}

/// Minimum interval between two frames of one pane (120 Hz).
pub const FRAME_INTERVAL: Duration = Duration::from_micros(8_333);

pub enum Out {
    State(String),
    Frame(String, String),
    Ctl(u64, String),
    Toast(String),
    Url(String),
    /// `Effect::AgentAlert` as JSON.
    AgentAlert(String),
    /// Dock badge text (None clears it).
    DockBadge(Option<String>),
    /// `Effect::AppConsentPrompt` as JSON (harness/apps/CONTRACTS.md §12.1).
    AppConsent(String),
    /// `Effect::AppPanelReply` as JSON.
    AppPanelReply(String),
    /// `Effect::AppNotify` as JSON.
    AppNotify(String),
    Flush(smpsc::Sender<()>),
}

pub struct St {
    pub app: AppState,
    last: Option<ViewModel>,
    seq: u64,
    toast_hw: u64,
}

pub enum PaneOp {
    Input(Vec<u8>),
    Resize(u16, u16),
    Detach,
}

pub struct PaneHandle {
    pub pref: PaneRef,
    pub key: String,
    pub term: Mutex<PaneTerm>,
    pub ops: mpsc::UnboundedSender<PaneOp>,
    pub last_output: Mutex<Instant>,
}

pub struct HostHandle {
    pub name: String,
    pub id: HostId,
    pub local: bool,
    pub conn: HostConn,
    pub session: tokio::sync::Mutex<Option<SessionId>>,
    /// Fixture mode: the in-process fake daemon behind this host.
    #[allow(dead_code)]
    pub fake: Option<mmux_core::conn::fake::FakeDaemon>,
}

pub struct Inner {
    pub obs_tx: Mutex<Option<smpsc::Sender<Out>>>,
    pub st: Mutex<St>,
    pub panes: Mutex<HashMap<PaneRef, Arc<PaneHandle>>>,
    pub hosts: Mutex<HashMap<HostId, Arc<HostHandle>>>,
    pub rt: tokio::runtime::Handle,
    pub down: AtomicBool,
    pub frame_notify: Notify,
    pub start: Instant,
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub mode: CoreMode,
    pub scale: Mutex<f64>,
    pub events: broadcast::Sender<Value>,
    pub recent: Mutex<VecDeque<Value>>,
    pub ui_pending: Mutex<HashMap<u64, oneshot::Sender<CtlUiResult>>>,
    pub next_req: AtomicU64,
    pub tick: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Open connect-sheet prompts: answer + "Remember password".
    #[allow(clippy::type_complexity)]
    pub prompts: Mutex<HashMap<HostId, oneshot::Sender<Option<(String, bool)>>>>,
    pub messages: Mutex<Vec<oneshot::Sender<Value>>>,
    pub drive_epoch: AtomicU64,
    pub journal: Journal,
    pub ctl_path: Mutex<Option<PathBuf>>,
    pub tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub drag: Mutex<Option<(u64, Vec<usize>, usize)>>,
    pub state_seq: watch::Sender<u64>,
    pub approvals: Mutex<HashSet<String>>,
    pub fixture: Mutex<Option<crate::fixture::FixtureRt>>,
    pub last_focus: Mutex<Option<PaneRef>>,
    pub config_text: Mutex<Option<String>>,
    pub emit_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    pub emit_thread_id: Mutex<Option<std::thread::ThreadId>>,
    /// Wave 7 daemon services state (resources, pages, layouts).
    pub svc: crate::services::Svc,
    /// Self reference for timers started from `&self` paths (toast expiry).
    pub me: std::sync::Weak<Inner>,
    /// M4: bumped by every agent pointer command; the idle timer of an older one is void.
    pub drive_seq: AtomicU64,
    /// M4: bumped by every `say`; an older expiry timer is void.
    pub say_seq: AtomicU64,
    /// R2 M6: async layout work in flight (session attach, nvim open); ctl `state_after` waits for it.
    pub busy: std::sync::atomic::AtomicUsize,
    /// R-AUTOCONNECT: retry scheduler for offline live hosts.
    pub auto: crate::autoconnect::Auto,
    /// h13: the herdr engine (layouts, themes, JS mods), when the app started it.
    pub herdr: crate::herdr::Slot,
    /// p07: clipboard bridge gate (Ctrl+V per pane, image rate limit).
    pub clip: crate::clip::Gate,
}

/// The one core object.
pub struct Core {
    pub(crate) inner: Arc<Inner>,
    rt: Mutex<Option<tokio::runtime::Runtime>>,
}

/// Deterministic app-side host id from the host name (stable across runs, known
/// before connecting; the daemon's own host_id is not used as a key).
pub fn host_id_for(name: &str) -> HostId {
    // FNV-1a 128 over the name → ULID bits.
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in name.as_bytes() {
        h ^= *b as u128;
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    HostId(ulid::Ulid::from(h))
}

pub fn pane_key(p: &PaneRef) -> String {
    format!("{}/{}", p.host_id, p.pane_id)
}

impl Core {
    pub fn new(
        config_dir: PathBuf,
        data_dir: PathBuf,
        mode: CoreMode,
        obs: Arc<dyn Observer>,
    ) -> Result<Core, String> {
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("data_dir {}: {e}", data_dir.display()))?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mmux-core")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let config_path = std::env::var_os("MMUX_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| config_dir.join("config.toml"));
        let (tx, rx) = smpsc::channel::<Out>();
        let (events, _) = broadcast::channel(1024);
        let (state_seq, _) = watch::channel(0);
        let inner = Arc::new_cyclic(|me| Inner {
            me: me.clone(),
            obs_tx: Mutex::new(Some(tx)),
            st: Mutex::new(St {
                app: AppState::new(),
                last: None,
                seq: 0,
                toast_hw: 0,
            }),
            panes: Mutex::default(),
            hosts: Mutex::default(),
            rt: rt.handle().clone(),
            down: AtomicBool::new(false),
            frame_notify: Notify::new(),
            start: Instant::now(),
            journal: Journal::new(&data_dir),
            data_dir,
            config_path,
            mode: mode.clone(),
            scale: Mutex::new(2.0),
            events,
            recent: Mutex::default(),
            ui_pending: Mutex::default(),
            next_req: AtomicU64::new(1),
            tick: Mutex::default(),
            prompts: Mutex::default(),
            messages: Mutex::default(),
            drive_epoch: AtomicU64::new(0),
            drive_seq: AtomicU64::new(0),
            say_seq: AtomicU64::new(0),
            busy: Default::default(),
            ctl_path: Mutex::default(),
            tasks: Mutex::default(),
            drag: Mutex::default(),
            state_seq,
            approvals: Mutex::default(),
            fixture: Mutex::default(),
            last_focus: Mutex::default(),
            config_text: Mutex::default(),
            emit_thread: Mutex::default(),
            emit_thread_id: Mutex::default(),
            svc: crate::services::Svc::new(),
            auto: Default::default(),
            herdr: Default::default(),
            clip: Default::default(),
        });
        // emitter thread
        let th = std::thread::Builder::new()
            .name("mmux-emit".into())
            .spawn(move || {
                for o in rx {
                    match o {
                        Out::State(j) => obs.on_state(&j),
                        Out::Frame(p, j) => obs.on_pane_frame(&p, &j),
                        Out::Ctl(id, j) => obs.on_ctl_request(id, &j),
                        Out::Toast(j) => obs.on_toast(&j),
                        Out::Url(u) => obs.on_open_url(&u),
                        Out::AgentAlert(j) => obs.on_agent_alert(&j),
                        Out::DockBadge(t) => obs.on_dock_badge(t.as_deref()),
                        Out::AppConsent(j) => obs.on_app_consent(&j),
                        Out::AppPanelReply(j) => obs.on_app_panel_reply(&j),
                        Out::AppNotify(j) => obs.on_app_notify(&j),
                        Out::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
                drop(obs);
            })
            .map_err(|e| e.to_string())?;
        *inner.emit_thread_id.lock().unwrap() = Some(th.thread().id());
        *inner.emit_thread.lock().unwrap() = Some(th);

        let core = Core {
            inner: inner.clone(),
            rt: Mutex::new(Some(rt)),
        };
        let _g = inner.rt.enter();
        inner.startup()?;
        core.flush();
        Ok(core)
    }

    /// Wait until every callback queued so far was delivered.
    pub fn flush(&self) {
        self.inner.flush();
    }

    pub fn is_shutdown(&self) -> bool {
        self.inner.down.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        if self.inner.down.swap(true, Ordering::SeqCst) {
            return;
        }
        let i = &self.inner;
        crate::herdr::stop_inner(i);
        // final journal write
        let json = i.st.lock().unwrap().app.persist_json();
        i.journal.write_now(&json);
        i.journal.compact();
        if let Some(p) = i.ctl_path.lock().unwrap().take() {
            let _ = std::fs::remove_file(p);
        }
        for h in i.hosts.lock().unwrap().values() {
            h.conn.close();
        }
        for t in i.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        if let Some(rt) = self.rt.lock().unwrap().take() {
            rt.shutdown_timeout(Duration::from_millis(500));
        }
        // stop the emitter after it drained
        i.obs_tx.lock().unwrap().take();
        let me = std::thread::current().id();
        if *i.emit_thread_id.lock().unwrap() != Some(me) {
            if let Some(t) = i.emit_thread.lock().unwrap().take() {
                let _ = t.join();
            }
        }
    }

    /// Fixture mode: the in-process fake daemon behind host `name` (tests).
    pub fn fake_daemon(&self, name: &str) -> Option<mmux_core::conn::fake::FakeDaemon> {
        let id = host_id_for(name);
        self.inner.host(&id).and_then(|h| h.fake.clone())
    }

    /// Click an element by id with a click count (same as Swift handling it natively).
    pub fn click(&self, id: &str, count: u8) {
        self.inner.click_element_n(id, count)
    }

    pub fn dispatch(&self, i: Intent) {
        self.inner.apply(i);
    }

    pub fn dispatch_json(&self, j: &str) -> Result<(), String> {
        if self.is_shutdown() {
            return Err("core is shut down".into());
        }
        let i: Intent = serde_json::from_str(j).map_err(|e| format!("bad intent: {e}"))?;
        self.dispatch(i);
        Ok(())
    }

    pub fn command(&self, t: &str) {
        self.dispatch(Intent::Command { text: t.into() })
    }

    pub fn key_event(&self, k: &KeyInput) -> KeyOutcome {
        let _g = self.inner.rt.enter();
        self.inner.key_event(k)
    }

    pub fn mouse_event(&self, m: &MouseInput) {
        let _g = self.inner.rt.enter();
        self.inner.mouse_event(m)
    }

    pub fn paste(&self, pane: Option<&str>, text: &str) -> Result<(), String> {
        let p = match pane {
            Some(s) => self.inner.resolve_pane(s).ok_or("no such pane")?,
            None => self.inner.focused_pane().ok_or("no focused pane")?,
        };
        let h = self.inner.pane(&p).ok_or("pane not attached")?;
        let bytes = h.term.lock().unwrap().term.encode_paste(text);
        let _ = h.ops.send(PaneOp::Input(bytes));
        Ok(())
    }

    pub fn viewport(&self, window: u64, w: f64, h: f64, cell_w: f64, cell_h: f64, scale: f64) {
        *self.inner.scale.lock().unwrap() = if scale > 0.0 { scale } else { 1.0 };
        {
            let s = scale.max(1.0);
            for p in self.inner.panes.lock().unwrap().values() {
                p.term.lock().unwrap().cell_px = (cell_w * s, cell_h * s);
            }
        }
        self.dispatch(Intent::Viewport {
            window,
            w,
            h,
            cell_w,
            cell_h,
        })
    }

    pub fn frames(&self, window: u64, f: Vec<ElementFrame>) {
        // frames don't change the view model; no diff is published
        let mut s = self.inner.st.lock().unwrap();
        let _ = reduce(
            &mut s.app,
            Intent::Frames {
                window,
                frames: f.into_iter().map(|e| (e.id, e.rect)).collect(),
            },
        );
    }

    pub fn request_full_frame(&self, pane: Option<&str>) {
        let ps: Vec<Arc<PaneHandle>> = match pane {
            Some(s) => self
                .inner
                .resolve_pane(s)
                .and_then(|p| self.inner.pane(&p))
                .into_iter()
                .collect(),
            None => self.inner.panes.lock().unwrap().values().cloned().collect(),
        };
        for p in ps {
            p.term.lock().unwrap().want_full = true;
        }
        self.inner.frame_notify.notify_one();
    }

    pub fn view_json(&self) -> String {
        serde_json::to_string(&self.inner.st.lock().unwrap().app.view()).unwrap_or_default()
    }

    pub fn state_json(&self, path: Option<&str>) -> Result<String, String> {
        let v = self.inner.readstate(path)?;
        Ok(v.to_string())
    }

    pub fn tree_json(&self, window: u64) -> String {
        serde_json::to_string(&self.inner.st.lock().unwrap().app.element_tree(window))
            .unwrap_or_default()
    }

    pub fn ctl_socket_path(&self) -> Option<String> {
        self.inner
            .ctl_path
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| p.display().to_string())
    }

    pub fn scheme_fetch(&self, url: &str) -> SchemeResponse {
        crate::scheme::fetch(&self.inner, url)
    }

    pub fn ctl_reply(&self, id: u64, j: &str) -> bool {
        let r: CtlUiResult = serde_json::from_str(j).unwrap_or(CtlUiResult {
            ok: false,
            error: Some(format!("bad reply json: {j}")),
            ..Default::default()
        });
        match self.inner.ui_pending.lock().unwrap().remove(&id) {
            Some(tx) => {
                let _ = tx.send(r);
                true
            }
            None => false,
        }
    }

    /// Text of a pane's core-owned selection (mouse drag), for copy.
    pub fn selection_text(&self, pane: &str) -> Option<String> {
        let p = self.inner.resolve_pane(pane)?;
        let h = self.inner.pane(&p)?;
        let t = h.term.lock().unwrap();
        t.selection_text()
    }

    /// Plain text of a pane (`ctl read-pane`).
    pub fn pane_text(&self, pane: &str, scrollback: usize) -> Option<String> {
        let p = self.inner.resolve_pane(pane)?;
        Some(self.inner.pane(&p)?.term.lock().unwrap().text(scrollback))
    }

    /// Run a closure with the app state (tests, ctl).
    /// Recent core events (the ctl `events` buffer), oldest first.
    pub fn recent_events(&self) -> Vec<Value> {
        self.inner.recent.lock().unwrap().iter().cloned().collect()
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        f(&self.inner.st.lock().unwrap().app)
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Block until `expr` (wait --for language) holds or the timeout passes.
    pub fn wait_for(&self, expr: &str, timeout: Duration) -> Result<bool, String> {
        let i = self.inner.clone();
        let e = expr.to_string();
        self.inner
            .rt
            .block_on(async move { i.wait_for(&e, timeout).await })
    }

    /// Run a ctl request in-process (same handler as the socket).
    pub fn ctl(&self, req: Value) -> Value {
        let i = self.inner.clone();
        self.inner
            .rt
            .block_on(async move { crate::ctl::handle(&i, req, None).await })
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// =================================================================== Inner

impl Inner {
    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn send(&self, o: Out) {
        if let Some(tx) = self.obs_tx.lock().unwrap().as_ref() {
            let _ = tx.send(o);
        }
    }

    pub fn flush(&self) {
        let (tx, rx) = smpsc::channel();
        self.send(Out::Flush(tx));
        if *self.emit_thread_id.lock().unwrap() != Some(std::thread::current().id()) {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    pub fn emit_event(&self, ev: Value) {
        let mut r = self.recent.lock().unwrap();
        r.push_back(ev.clone());
        while r.len() > 500 {
            r.pop_front();
        }
        drop(r);
        let _ = self.events.send(ev);
    }

    fn publish_locked(&self, s: &mut St) {
        let vm = s.app.view();
        let next = s.seq + 1;
        let d = diff(s.last.as_ref(), &vm, next);
        if d.is_empty() {
            return;
        }
        s.seq = next;
        let new_toasts: Vec<_> = vm
            .toasts
            .iter()
            .filter(|t| t.id > s.toast_hw)
            .cloned()
            .collect();
        if let Some(m) = vm.toasts.iter().map(|t| t.id).max() {
            s.toast_hw = s.toast_hw.max(m);
        }
        let keys: Vec<String> = d.changed.keys().cloned().collect();
        self.send(Out::State(serde_json::to_string(&d).unwrap_or_default()));
        for t in &new_toasts {
            self.send(Out::Toast(serde_json::to_string(t).unwrap_or_default()));
            self.emit_event(json!({"type": "toast", "text": t.text, "level": t.level}));
            // M14: toasts expire (info 4 s, warn 6 s, error 8 s); a replaced toast gets a
            // new id, so an older timer finds nothing to dismiss
            let w = self.me.clone();
            let (id, ms) = (t.id, mmux_model::store::toast_ttl_ms(&t.level));
            self.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                if let Some(i) = w.upgrade() {
                    if i.st.lock().unwrap().app.toasts.iter().any(|t| t.id == id) {
                        i.apply(Intent::ToastDismiss { id });
                    }
                }
            });
        }
        let focus_changed = s
            .last
            .as_ref()
            .map(|l| l.focus != vm.focus || l.mode != vm.mode)
            .unwrap_or(true);
        s.last = Some(vm);
        self.emit_event(json!({"type": "state", "seq": next, "changed": keys}));
        if focus_changed {
            let l = s.last.as_ref().unwrap();
            self.emit_event(json!({"type": "focus", "focus": l.focus, "mode": l.mode}));
        }
        self.state_seq.send_replace(next);
    }

    /// reduce + publish + run effects.
    pub fn apply(self: &Arc<Self>, i: Intent) {
        if self.down.load(Ordering::SeqCst) {
            return;
        }
        let fx = {
            let mut s = self.st.lock().unwrap();
            let fx = reduce(&mut s.app, i);
            self.publish_locked(&mut s);
            fx
        };
        self.run_effects(fx);
    }

    /// Mutate the state directly (helpers for intents the model doesn't have).
    pub fn mutate<R>(self: &Arc<Self>, f: impl FnOnce(&mut AppState) -> R) -> R {
        let mut s = self.st.lock().unwrap();
        let r = f(&mut s.app);
        self.publish_locked(&mut s);
        r
    }

    pub fn spawn<F: std::future::Future<Output = ()> + Send + 'static>(&self, f: F) {
        let h = self.rt.spawn(f);
        let mut t = self.tasks.lock().unwrap();
        t.retain(|h| !h.is_finished());
        t.push(h);
    }

    pub fn pane(&self, p: &PaneRef) -> Option<Arc<PaneHandle>> {
        self.panes.lock().unwrap().get(p).cloned()
    }

    pub fn focused_pane(&self) -> Option<PaneRef> {
        self.st.lock().unwrap().app.focused_pane()
    }

    pub fn host(&self, h: &HostId) -> Option<Arc<HostHandle>> {
        self.hosts.lock().unwrap().get(h).cloned()
    }

    /// `atlas/01JD7` (host name + pane id prefix), `<HOST_ULID>/<PANE_ULID>`, or `pane:atlas/..`.
    pub fn resolve_pane(&self, r: &str) -> Option<PaneRef> {
        self.resolve_pane_err(r).ok()
    }

    /// m10: a pane reference: `host/<pane id prefix>`, a bare `host` (when it has one
    /// pane, or one in the current tab), `focused`, or a fixture pane key (`test`).
    pub fn resolve_pane_err(&self, r: &str) -> Result<PaneRef, String> {
        let forms =
            "use host/<pane id prefix> (see `panes`), a host with one pane (`atlas`), or `focused`";
        let r = r.strip_prefix("pane:").unwrap_or(r);
        if r == "focused" {
            return self.focused_pane().ok_or_else(|| "no focused pane".into());
        }
        if !r.contains(['/', ':']) {
            if let Some(p) = self
                .fixture
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|f| f.panes.get(r).copied())
            {
                return Ok(p);
            }
            let s = self.st.lock().unwrap();
            let Some(host) = s.app.host_by_name(r) else {
                return Err(format!("no pane `{r}`: {forms}"));
            };
            let on: Vec<PaneRef> = s
                .app
                .panes
                .keys()
                .copied()
                .filter(|p| p.host_id == host)
                .collect();
            if on.len() == 1 {
                return Ok(on[0]);
            }
            let visible: Vec<PaneRef> = s
                .app
                .tab()
                .map(|t| t.layout.leaves())
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.host_id == host)
                .collect();
            return match (on.len(), visible.len()) {
                (0, _) => Err(format!("no panes on {r}")),
                (_, 1) => Ok(visible[0]),
                (n, _) => Err(format!("{r} has {n} panes: {forms}")),
            };
        }
        self.resolve_pane_full(r)
            .ok_or_else(|| format!("no pane `{r}`: {forms}"))
    }

    fn resolve_pane_full(&self, r: &str) -> Option<PaneRef> {
        let (h, p) = r.split_once(['/', ':'])?;
        let p = p.to_ascii_uppercase();
        let s = self.st.lock().unwrap();
        let host = s.app.host_by_name(h).or_else(|| h.parse::<HostId>().ok())?;
        let mut all: Vec<PaneRef> = s.app.panes.keys().copied().collect();
        all.extend(self.panes.lock().unwrap().keys().copied());
        all.sort();
        all.dedup();
        let hits: Vec<PaneRef> = all
            .into_iter()
            .filter(|x| x.host_id == host && x.pane_id.to_string().starts_with(&p))
            .collect();
        (hits.len() == 1).then(|| hits[0])
    }

    // ------------------------------------------------------------- startup

    fn startup(self: &Arc<Self>) -> Result<(), String> {
        // config first (keymap, theme, ctl settings)
        crate::config_watch::load_now(self);
        // first full state
        {
            let mut s = self.st.lock().unwrap();
            self.publish_locked(&mut s);
        }
        match self.mode.clone() {
            CoreMode::Fixture { path, .. } => {
                crate::fixture::load(self, Path::new(&path))?;
                crate::relay::start(self); // bead 15: the fixture's scripted relay (one-line exception)
                let own_config = self
                    .fixture
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|f| f.fx.config.is_some());
                if !own_config {
                    crate::config_watch::start(self);
                }
            }
            CoreMode::Live { connect, .. } => {
                if let Some(json) = self.journal.load() {
                    self.apply(Intent::Restore { json });
                }
                if connect {
                    // R-AUTOCONNECT: connectors run with the login env (captured off the
                    // main thread, bounded), so connect once it's in
                    crate::autoconnect::capture_then(self, crate::hosts::start_live);
                }
                crate::config_watch::start(self);
                // docs/relay.html: the app's relay (live mode only)
                crate::relay::start(self);
            }
        }
        self.start_frame_pump();
        if self.mode.ctl_enabled() {
            let enabled = self.st.lock().unwrap().app.active.config.ctl.enabled;
            if enabled {
                let path = self
                    .mode
                    .ctl_socket()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.data_dir.join("ctl.sock"));
                crate::ctl::start_server(self, &path)?;
            }
        }
        self.apply(Intent::Startup);
        Ok(())
    }

    fn start_frame_pump(self: &Arc<Self>) {
        let w = Arc::downgrade(self);
        self.spawn(async move {
            let mut last = Instant::now() - FRAME_INTERVAL;
            loop {
                let Some(i) = w.upgrade() else { return };
                i.frame_notify.notified().await;
                drop(i);
                let since = last.elapsed();
                if since < FRAME_INTERVAL {
                    tokio::time::sleep(FRAME_INTERVAL - since).await;
                }
                last = Instant::now();
                let Some(i) = w.upgrade() else { return };
                i.pump_frames();
            }
        });
    }

    /// Render + emit frames of all dirty panes (coalesced since the previous pump).
    pub fn pump_frames(self: &Arc<Self>) {
        let ps: Vec<Arc<PaneHandle>> = self.panes.lock().unwrap().values().cloned().collect();
        let defaults = {
            let s = self.st.lock().unwrap();
            let t = s.app.theme();
            // the mock's terminal tokens (`--text` on `--term`), else the theme's fg/bg
            let fg = t.token("text").unwrap_or(t.foreground);
            let bg = t.token("term").unwrap_or(t.background);
            (
                Some((fg.hex6(), bg.hex6())),
                Some(t.ansi.map(|c| [c.r, c.g, c.b])),
            )
        };
        let (defaults, ansi) = defaults;
        let mut title_updates = Vec::new();
        for p in ps {
            let (f, alt) = {
                let mut t = p.term.lock().unwrap();
                let f = t.frame_themed_ansi(&p.key, defaults.clone(), ansi);
                (f, t.term.is_alt_screen())
            };
            if let Some(f) = f {
                if let Some(t) = &f.title {
                    title_updates.push((p.pref, t.clone(), alt));
                }
                let j = serde_json::to_string(&f).unwrap_or_default();
                self.send(Out::Frame(p.key.clone(), j));
            }
        }
        for (p, title, alt) in title_updates {
            let info = self.st.lock().unwrap().app.panes.get(&p).cloned();
            if let Some(mut info) = info {
                if info.title != title || info.alt_screen != alt {
                    info.title = title;
                    info.alt_screen = alt;
                    self.apply(Intent::PaneUpdate { pane: p, info });
                }
            }
        }
    }

    // ------------------------------------------------------------- panes

    /// Register an attached pane: emulator + I/O task.
    pub fn attach_pane(
        self: &Arc<Self>,
        pref: PaneRef,
        cols: u16,
        rows: u16,
        ap: AttachedPane,
    ) -> Arc<PaneHandle> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut term = PaneTerm::new(cols, rows);
        {
            let s = self.st.lock().unwrap();
            if let Some(w) = s.app.windows.first() {
                let sc = self.scale.lock().unwrap().max(1.0);
                term.cell_px = (
                    w.viewport.cell_w.max(1.0) * sc,
                    w.viewport.cell_h.max(1.0) * sc,
                );
            }
        }
        let h = Arc::new(PaneHandle {
            pref,
            key: pane_key(&pref),
            term: Mutex::new(term),
            ops: tx,
            last_output: Mutex::new(Instant::now()),
        });
        self.panes.lock().unwrap().insert(pref, h.clone());
        let w = Arc::downgrade(self);
        let h2 = h.clone();
        self.spawn(pane_task(w, h2, ap, rx));
        self.frame_notify.notify_one();
        h
    }

    pub fn drop_pane(&self, p: &PaneRef) {
        if let Some(h) = self.panes.lock().unwrap().remove(p) {
            let _ = h.ops.send(PaneOp::Detach);
        }
    }

    // ------------------------------------------------------------- effects

    pub fn run_effects(self: &Arc<Self>, fx: Vec<Effect>) {
        for e in fx {
            self.effect(e);
        }
    }

    pub fn toast_pub(self: &Arc<Self>, text: String, level: &str) {
        self.toast(text, level)
    }

    fn toast(self: &Arc<Self>, text: String, level: &str) {
        // the model owns toasts; route through a command-free path
        let t = text.clone();
        let lv = level.to_string();
        // one id space with model toasts (a 1_000_000 offset hid later model toasts
        // from the "new toast" high-water mark); identical toasts replace each other
        self.mutate(move |s| {
            s.push_toast(t, &lv, None);
        });
    }

    pub fn effect(self: &Arc<Self>, e: Effect) {
        let _g = self.rt.enter();
        match e {
            Effect::SpawnPane {
                request,
                host_id,
                kind,
                cwd,
                argv,
                cols,
                rows,
            } => {
                let i = self.clone();
                // h16: a split lands in the focused pane's session (that session's tab is where it shows;
                // herdr maps space = session), not the host's first session
                let session = {
                    let s = self.st.lock().unwrap();
                    s.app
                        .focused_pane()
                        .filter(|p| p.host_id == host_id)
                        .and_then(|p| s.app.panes.get(&p).and_then(|x| x.session_id))
                        .and_then(|sid| {
                            s.app
                                .sessions
                                .iter()
                                .find(|x| x.host_id == host_id && x.id == sid)
                                .map(|x| x.name.clone())
                        })
                };
                self.spawn(async move {
                    match i
                        .spawn_pane(host_id, kind, cwd, argv, cols, rows, session.as_deref())
                        .await
                    {
                        Ok(p) => {
                            i.apply(Intent::PaneSpawned { request, pane: p.0 });
                            i.apply(Intent::PaneUpdate {
                                pane: p.0,
                                info: p.1,
                            });
                        }
                        Err(error) => i.apply(Intent::PaneSpawnFailed { request, error }),
                    }
                });
            }
            Effect::SendInput { pane, bytes } => {
                if let Some(h) = self.pane(&pane) {
                    let _ = h.ops.send(PaneOp::Input(bytes));
                }
            }
            Effect::Resize { pane, cols, rows } => {
                if let Some(h) = self.pane(&pane) {
                    h.term.lock().unwrap().resize(cols, rows);
                    let _ = h.ops.send(PaneOp::Resize(cols, rows));
                    self.frame_notify.notify_one();
                    crate::fixture::redraw_on_resize(self, pane);
                }
            }
            Effect::PaneFocused { pane } => {
                let old = self.last_focus.lock().unwrap().replace(pane);
                for (p, on) in [(old, false), (Some(pane), true)] {
                    let Some(p) = p else { continue };
                    if old == Some(pane) {
                        break;
                    }
                    if let Some(h) = self.pane(&p) {
                        let b = h.term.lock().unwrap().term.encode_focus(on);
                        if !b.is_empty() {
                            let _ = h.ops.send(PaneOp::Input(b));
                        }
                    }
                }
                self.emit_event(json!({"type": "pane_focused", "pane": pane_key(&pane)}));
            }
            Effect::ClosePane { pane } | Effect::KillPane { pane } => {
                let i = self.clone();
                self.spawn(async move {
                    if let Some(h) = i.host(&pane.host_id) {
                        let _ = h
                            .conn
                            .call::<m::PaneKill>(&PaneKillParams {
                                pane: pane.pane_id,
                                signal: None,
                            })
                            .await;
                    }
                    i.drop_pane(&pane);
                    i.apply(Intent::PaneClosed { pane });
                    i.emit_event(json!({"type": "pane_closed", "pane": pane_key(&pane)}));
                });
            }
            Effect::DetachPane { pane } => {
                self.drop_pane(&pane);
                self.apply(Intent::PaneClosed { pane });
            }
            Effect::RespawnPane { pane } => {
                let i = self.clone();
                self.spawn(async move {
                    if let Some(h) = i.host(&pane.host_id) {
                        let r = h
                            .conn
                            .call::<m::PaneRerun>(&mmux_proto::methods::PaneRerunParams {
                                pane: pane.pane_id,
                            })
                            .await;
                        if let Err(e) = r {
                            i.toast(format!("respawn: {e}"), "error");
                        }
                    }
                });
            }
            Effect::SessionNew { host_id, name } => {
                let i = self.clone();
                self.spawn(async move {
                    let Some(h) = i.host(&host_id) else { return };
                    let name = name.unwrap_or_else(|| "session".into());
                    match h
                        .conn
                        .call::<m::SessionCreate>(&SessionCreateParams {
                            name: name.clone(),
                            worktree: None,
                            cwd: None,
                        })
                        .await
                    {
                        Ok(s) => {
                            i.apply(Intent::SessionUpdate {
                                session: SessionInfo {
                                    host_id,
                                    id: s.id,
                                    name: name.clone(),
                                    ..Default::default()
                                },
                            });
                            // a new session opens right away (a shell pane), like clicking its row;
                            // by id: several sessions can share the default name
                            crate::services::session_attach(&i, host_id, s.id.to_string());
                        }
                        Err(e) => i.toast(format!("session new: {e}"), "error"),
                    }
                });
            }
            Effect::SessionAttach { host_id, name } => {
                crate::services::session_attach(self, host_id, name)
            }
            Effect::SessionRename {
                host_id,
                session,
                name,
            } => {
                let i = self.clone();
                self.spawn(async move {
                    let (Some(h), Some(id)) = (i.host(&host_id), session) else {
                        return;
                    };
                    let ok = h
                        .conn
                        .call::<m::SessionRename>(&mmux_proto::methods::SessionRenameParams {
                            session: id,
                            name: name.clone(),
                        })
                        .await
                        .is_ok();
                    if ok {
                        i.mutate(|app| rename_session_local(app, host_id, id, &name));
                    }
                });
            }
            Effect::OpenResource { host_id, kind, uri } => {
                self.emit_event(json!({"type": "resource_open", "host": self.st.lock().unwrap().app.host_name(host_id), "kind": kind, "uri": uri}));
                crate::services::open_resource(self, host_id, kind, uri);
            }
            Effect::CloseResource { host_id, kind, uri } => {
                crate::services::close_resource(self, host_id, kind, uri)
            }
            Effect::ResourcePicker => crate::services::picker_search(self),
            Effect::RunShell { command } => {
                self.spawn(async move {
                    let mut c = tokio::process::Command::new("/bin/sh");
                    mmux_core::connector::process::apply_login_env(&mut c);
                    let _ = c
                        .arg("-c")
                        .arg(&command)
                        .stdin(std::process::Stdio::null())
                        .status()
                        .await;
                });
            }
            Effect::SystemEvent { event } => crate::autoconnect::nudge(self, &event),
            Effect::Notify { text } => {
                self.send(Out::Toast(
                    json!({"id": 0, "text": text, "level": "notify"}).to_string(),
                ));
                self.emit_event(json!({"type": "notify", "text": text}));
            }
            Effect::Herdr { args } => crate::herdr::on_command(self, args),
            Effect::InstallCli => {
                let i = self.clone();
                self.spawn(async move {
                    let r = tokio::task::spawn_blocking(|| match crate::install::source() {
                        Some(src) => crate::install::install(&src, &crate::install::default_dir()).map_err(|e| e.to_string()),
                        None => Err("this build has no bundled mmux binary (run scripts/dist.sh)".to_string()),
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                    match &r {
                        Ok(m) => i.toast_pub(m.clone(), "info"),
                        Err(e) => i.toast_pub(format!("Install command-line tool: {e}"), "error"),
                    }
                    i.emit_event(json!({"type": "install_cli", "ok": r.is_ok(), "message": r.clone().unwrap_or_else(|e| e), "dir": crate::install::default_dir()}));
                });
            }
            Effect::ReloadConfig => {
                // R2 N16: an explicit reload always answers (unchanged file → still a toast)
                let file = self
                    .config_path
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_else(|| "config".into());
                let before = self.st.lock().unwrap().app.active.generation;
                crate::config_watch::load_now(self);
                let (after, err) = {
                    let s = self.st.lock().unwrap();
                    (
                        s.app.active.generation,
                        s.app
                            .toasts
                            .iter()
                            .any(|t| t.key.as_deref() == Some("config")),
                    )
                };
                if !err {
                    let t = if after != before {
                        format!("Reloaded {file}")
                    } else {
                        format!("{file} unchanged")
                    };
                    self.toast(t, "info");
                }
            }
            Effect::Persist { json } => {
                self.journal.persist(&self.rt, json);
                crate::services::schedule_layout_sync(self);
            }
            Effect::Git { command, .. } => {
                self.emit_event(json!({"type": "git", "command": command}))
            }
            Effect::WorktreeNew {
                host_id,
                cwd,
                branch,
                base,
                prompt,
            } => crate::services::worktree_new(self, host_id, cwd, branch, base, prompt),
            Effect::NvimOpen { .. } => {
                self.toast(
                    "nvim open: select a hunk or file in the Changes tab".into(),
                    "info",
                );
            }
            Effect::Plugin { id, cmd, args } => {
                let ctx = self.st.lock().unwrap().app.plugin_context();
                crate::services::plugin_call(
                    self,
                    None,
                    id.clone(),
                    format!("{id}.{cmd}"),
                    json!(args),
                    ctx,
                );
            }
            Effect::GitApply {
                host_id,
                worktree,
                op,
                paths,
                hunks,
            } => crate::services::git_apply(self, host_id, worktree, op, paths, hunks),
            Effect::NvimOpenPath {
                host_id,
                worktree,
                path,
                line,
            } => crate::services::nvim_open(self, host_id, worktree, path, line),
            Effect::PluginCall {
                host_id,
                plugin,
                command,
                args,
                context,
            } => crate::services::plugin_call(self, host_id, plugin, command, args, context),
            Effect::PromptText { title, command } => {
                self.emit_event(json!({"type": "prompt_text", "title": title, "command": command}));
            }
            Effect::ConnectAnswer {
                host_id,
                text,
                remember,
            } => {
                if let Some(tx) = self.prompts.lock().unwrap().remove(&host_id) {
                    let _ = tx.send(Some((text, remember)));
                } else {
                    crate::fixture::connect_answer(self, host_id, text);
                }
            }
            Effect::ConnectCancel { host_id } => {
                if let Some(tx) = self.prompts.lock().unwrap().remove(&host_id) {
                    let _ = tx.send(None);
                }
            }
            Effect::Talk { pane } => self.deliver_message(pane, None),
            Effect::RelayKillBridge { id } => crate::relay::kill_bridge(self, &id),
            Effect::RelayOpenConfig => crate::relay::open_config(self),
            e @ Effect::AgentAlert { .. } => {
                let mut v = serde_json::to_value(&e).unwrap_or_default();
                if let Some(o) = v.as_object_mut() {
                    o.remove("effect");
                }
                self.send(Out::AgentAlert(v.to_string()));
                if let Some(o) = v.as_object_mut() {
                    o.insert("type".into(), json!("agent_alert"));
                }
                crate::agents::record_alert(self, &v);
                self.emit_event(v);
            }
            Effect::DockBadge { text } => self.send(Out::DockBadge(text)),
            // `paste image`: Swift reads the pasteboard and calls `mmux_paste` (CONTRACTS §11)
            Effect::PasteImage { pane } => self.send(Out::Url(crate::capi::event_url(crate::capi::EVENT_PASTE_IMAGE, &json!({ "pane": pane.map(|p| pane_key(&p)) }).to_string()))),
            Effect::AgentConfigure { host_id } => crate::agents::configure_host(self, host_id),
            Effect::AgentSessionCall { host_id, method, params } => crate::agent_sessions::call(self, host_id, method, params), // f52
            e @ (Effect::AppAction { .. } | Effect::AppConsentPrompt { .. } | Effect::AppNotify { .. } | Effect::AppPanelReply { .. }) => {
                crate::apps::handle_effect(self, e)
            }
            Effect::StopAgent => {
                self.drive_epoch.fetch_add(1, Ordering::SeqCst);
                self.emit_event(json!({"type": "agent_stopped"}));
            }
            Effect::ScheduleTick { at_ms } => {
                let i = Arc::downgrade(self);
                let now = self.now_ms();
                let d = Duration::from_millis(at_ms.saturating_sub(now));
                let h = self.rt.spawn(async move {
                    tokio::time::sleep(d).await;
                    if let Some(i) = i.upgrade() {
                        i.apply(Intent::Tick {
                            now_ms: at_ms.max(i.now_ms()),
                        });
                    }
                });
                if let Some(old) = self.tick.lock().unwrap().replace(h) {
                    old.abort();
                }
            }
        }
    }

    /// `wait-message`: hand the user's message + context to waiting agents.
    pub fn deliver_message(self: &Arc<Self>, pane: Option<PaneRef>, text: Option<String>) {
        let (ctx_pane, insp, sel) = {
            let s = self.st.lock().unwrap();
            let sel = s.app.selection.as_ref().map(|(p, t)| json!({"pane": p.map(|p| format!("{}/{}", s.app.host_name(p.host_id), p.pane_id)), "text": t})).unwrap_or(Value::Null);
            let insp = s.app.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active)).map(|t| json!({"host": s.app.host_name(t.resource.host_id), "kind": t.resource.kind, "uri": t.resource.uri, "title": t.title}));
            (pane.map(|p| (p, s.app.host_name(p.host_id))), insp, sel)
        };
        let pane_text = ctx_pane
            .as_ref()
            .and_then(|(p, _)| self.pane(p))
            .map(|h| h.term.lock().unwrap().text(0));
        let msg = json!({
            "text": text.unwrap_or_default(),
            "pane": ctx_pane.as_ref().map(|(p, hn)| format!("{hn}/{}", p.pane_id)),
            "pane_text": pane_text,
            "selection": sel,
            "inspector": insp,
        });
        let ws: Vec<_> = self.messages.lock().unwrap().drain(..).collect();
        if ws.is_empty() {
            self.toast("no agent is waiting for a message".into(), "info");
        }
        for w in ws {
            let _ = w.send(msg.clone());
        }
        self.emit_event(json!({"type": "message", "message": msg}));
    }

    pub async fn ensure_session(
        &self,
        h: &HostHandle,
        name: Option<&str>,
    ) -> Result<SessionId, String> {
        let mut g = h.session.lock().await;
        if name.is_none() {
            if let Some(s) = *g {
                return Ok(s);
            }
        }
        let list = h
            .conn
            .call::<m::SessionList>(&mmux_proto::methods::Empty {})
            .await
            .map_err(|e| e.to_string())?;
        let want = name.unwrap_or("main");
        if let Some(s) = list
            .sessions
            .iter()
            .find(|s| s.name == want)
            .or(if name.is_none() {
                list.sessions.first()
            } else {
                None
            })
        {
            if name.is_none() {
                *g = Some(s.id);
            }
            return Ok(s.id);
        }
        let s = h
            .conn
            .call::<m::SessionCreate>(&SessionCreateParams {
                name: want.into(),
                worktree: None,
                cwd: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        if name.is_none() {
            *g = Some(s.id);
        }
        Ok(s.id)
    }

    /// pane.spawn on a host, attach the emulator. Returns the pane ref + initial info.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_pane(
        self: &Arc<Self>,
        host_id: HostId,
        kind: PaneKind,
        cwd: Option<String>,
        argv: Vec<String>,
        cols: u16,
        rows: u16,
        session: Option<&str>,
    ) -> Result<(PaneRef, PaneInfo), String> {
        let h = self
            .host(&host_id)
            .ok_or_else(|| "host not connected".to_string())?;
        // Y3 per-host settings: [hosts.<name>] default_session, env, shell
        let hc = {
            // one lock: the fallback must not re-lock `st` (deadlock)
            let st = self.st.lock().unwrap();
            let hosts = &st.app.active.config.hosts;
            hosts
                .get(&h.name)
                .or_else(|| if h.local { hosts.get("local") } else { None })
                .cloned()
        };
        let session = session.or(hc.as_ref().and_then(|c| c.default_session.as_deref()));
        let sid = self.ensure_session(&h, session).await?;
        let mut env: std::collections::BTreeMap<String, String> =
            hc.as_ref().map(|c| c.env.clone()).unwrap_or_default();
        let argv = match (&hc, kind) {
            (Some(c), PaneKind::Shell) if argv.is_empty() => {
                c.shell.clone().map(|sh| vec![sh]).unwrap_or_default()
            }
            _ => argv,
        };
        if h.local {
            if let Some(p) = self.ctl_path.lock().unwrap().as_ref() {
                env.insert("MMUX_CTL".to_string(), p.display().to_string());
            }
        }
        let params = PaneSpawnParams {
            session: sid,
            kind,
            argv: (!argv.is_empty()).then_some(argv),
            cwd,
            env: (!env.is_empty()).then_some(env),
            size: Size {
                cols: cols.max(1),
                rows: rows.max(1),
            },
            ..Default::default()
        };
        let (pane, ap) = h.conn.spawn(&params).await.map_err(|e| e.to_string())?;
        let pref = PaneRef::new(host_id, pane.id);
        self.attach_pane(pref, cols.max(1), rows.max(1), ap);
        let info = PaneInfo {
            pane: Some(pref),
            session_id: Some(sid),
            kind: pane.kind,
            program: pane.program.clone(),
            title: pane.title.clone(),
            cwd: pane.osc7_cwd.clone().unwrap_or(pane.cwd.clone()),
            worktree: pane.worktree.map(|w| w.to_string()),
            session_name: session.map(str::to_string),
            ..Default::default()
        };
        Ok((pref, info))
    }

    // ------------------------------------------------------------- keys

    pub(crate) fn key_event(self: &Arc<Self>, k: &KeyInput) -> KeyOutcome {
        if k.is_release {
            // only kitty release reporting wants key-ups
            let Some(p) = self.focused_pane() else {
                return KeyOutcome::Ignored;
            };
            let Some(h) = self.pane(&p) else {
                return KeyOutcome::Ignored;
            };
            let mut t = h.term.lock().unwrap();
            if t.term.modes().kitty_keyboard_flags & 2 == 0 {
                return KeyOutcome::Ignored;
            }
            let b = t.term.encode_key(&panes::vt_key(k));
            drop(t);
            if !b.is_empty() {
                let _ = h.ops.send(PaneOp::Input(b));
            }
            return KeyOutcome::Passthrough;
        }
        if let Some(o) = self.native_field_key(k) {
            return o;
        }
        // f37: the apps consent sheet is modal: Esc = Cancel; no other key reaches a pane or a binding
        // (Approve is the sheet's drawn button, or Return through Swift's ConsentSheet.key)
        let consent_app = self.st.lock().unwrap().app.apps.consent.as_ref().map(|p| {
            p.get("app").and_then(|a| a.as_str()).unwrap_or_default().to_owned()
        }); // f37
        if let Some(app) = consent_app {
            // f37
            if k.keycode == 53 {
                let deselected = Vec::new(); // f37
                self.apply(Intent::AppConsentAnswer { app, approved: false, deselected }); // f37
            }
            return KeyOutcome::Consumed; // f37
        } // f37
        let ev = k.model_event();
        let now = self.now_ms();
        let (r, fx) = {
            let mut s = self.st.lock().unwrap();
            let before = s.app.persist_json();
            // synthetic (ctl) keys never take control back from the agent
            let stash = if k.synthetic {
                s.app.driving.take()
            } else {
                None
            };
            let (r, mut fx) = s.app.key_event(&ev, now);
            if stash.is_some() && s.app.driving.is_none() {
                s.app.driving = stash;
            }
            let after = s.app.persist_json();
            if after != before {
                fx.push(Effect::Persist { json: after });
            }
            self.publish_locked(&mut s);
            (r, fx)
        };
        self.run_effects(fx);
        match r {
            KeyResult::Consumed { .. } => KeyOutcome::Consumed,
            KeyResult::Pending => KeyOutcome::Pending,
            KeyResult::Passthrough => {
                let Some(p) = self.focused_pane() else {
                    return KeyOutcome::Ignored;
                };
                let Some(h) = self.pane(&p) else {
                    return KeyOutcome::Ignored;
                };
                let b = h.term.lock().unwrap().term.encode_key(&panes::vt_key(k));
                if b.is_empty() {
                    return KeyOutcome::Ignored;
                }
                let _ = h.ops.send(PaneOp::Input(b));
                KeyOutcome::Passthrough
            }
        }
    }

    /// Palette / connect sheet: navigation keys handled here (the text itself is a
    /// native Swift field → PaletteQuery / ConnectSubmit).
    fn native_field_key(self: &Arc<Self>, k: &KeyInput) -> Option<KeyOutcome> {
        use mmux_model::store::FocusArea;
        let (focus, field) = {
            let s = self.st.lock().unwrap();
            // a pending prefix sequence finishes in the keymap
            (
                s.app.focus.clone(),
                s.app.text_field.is_some() && s.app.engine.pending_seq().is_none(),
            )
        };
        let plain = k.mods & (1 | 2 | 8) == 0;
        // a focused native text field (plugin form) owns plain typing; ⌃/⌘ chords still
        // reach the keymap (prefix, palette)
        if field
            && k.mods & (1 | 8) == 0
            && !matches!(
                focus,
                FocusArea::Palette | FocusArea::Picker | FocusArea::Sheet
            )
        {
            return Some(KeyOutcome::Ignored);
        }
        match focus {
            FocusArea::Palette => {
                let i = match (k.keycode, plain) {
                    (53, _) => Intent::PaletteClose,
                    (36 | 76, true) => Intent::PaletteAccept,
                    (126, true) => Intent::PaletteMove { delta: -1 },
                    (125, true) => Intent::PaletteMove { delta: 1 },
                    (51, true) => {
                        let mut q = self.st.lock().unwrap().app.palette.query.clone();
                        q.pop();
                        Intent::PaletteQuery { query: q }
                    }
                    _ if plain
                        && k.keycode != 0xFFFF
                        && !k.chars.is_empty()
                        && !k.chars.chars().any(char::is_control) =>
                    {
                        let q = format!(
                            "{}{}",
                            self.st.lock().unwrap().app.palette.query,
                            k.text.clone().unwrap_or(k.chars.clone())
                        );
                        Intent::PaletteQuery { query: q }
                    }
                    _ => {
                        // R2 N3: in a prompt / confirm the prefix is a real chord (falls to the
                        // "other global chord" branch: close, then the keymap arms it) — never text
                        let (chord, prefix, palette_key, query, dialog) = {
                            let s = self.st.lock().unwrap();
                            let km = &s.app.active.keymap;
                            (
                                k.model_event().to_chord(km.layout),
                                km.prefix,
                                km.bindings.iter().any(|b| {
                                    b.mode == "main"
                                        && b.seq.len() == 1
                                        && b.commands == [mmux_model::command::Command::Palette]
                                        && k.model_event().to_chord(km.layout) == Some(b.seq[0])
                                }),
                                s.app.palette.query.clone(),
                                s.app.palette.prompt.is_some() || s.app.palette.confirm.is_some(),
                            )
                        };
                        let chord = chord?;
                        if chord == prefix && !dialog {
                            // M13: the prefix typed in the palette starts a key lookup
                            // (`⌃S ` → "what does ⌃S h do?") instead of arming the prefix
                            let sep = if query.is_empty() || query.ends_with(' ') {
                                ""
                            } else {
                                " "
                            };
                            Intent::PaletteQuery {
                                query: format!("{query}{sep}{} ", chord.glyph()),
                            }
                        } else if palette_key {
                            // the palette key toggles it closed
                            Intent::PaletteClose
                        } else {
                            // m6: any other global chord closes the palette first, then runs
                            if !k.synthetic {
                                self.apply(Intent::UserInput);
                            }
                            self.apply(Intent::PaletteClose);
                            return None;
                        }
                    }
                };
                if !k.synthetic {
                    self.apply(Intent::UserInput);
                }
                self.apply(i);
                Some(KeyOutcome::Consumed)
            }
            FocusArea::Picker => {
                let i = match (k.keycode, plain) {
                    (53, _) => Intent::PickerClose,
                    (36 | 76, true) => Intent::PickerAccept,
                    (126, true) => Intent::PickerMove { delta: -1 },
                    (125, true) => Intent::PickerMove { delta: 1 },
                    (51, true) => {
                        let mut q = self
                            .st
                            .lock()
                            .unwrap()
                            .app
                            .picker
                            .as_ref()
                            .map(|p| p.query.clone())
                            .unwrap_or_default();
                        q.pop();
                        Intent::PickerQuery { query: q }
                    }
                    _ if plain
                        && k.keycode != 0xFFFF
                        && !k.chars.is_empty()
                        && !k.chars.chars().any(char::is_control) =>
                    {
                        let q = self
                            .st
                            .lock()
                            .unwrap()
                            .app
                            .picker
                            .as_ref()
                            .map(|p| p.query.clone())
                            .unwrap_or_default();
                        Intent::PickerQuery {
                            query: format!("{q}{}", k.text.clone().unwrap_or(k.chars.clone())),
                        }
                    }
                    _ => return None,
                };
                if !k.synthetic {
                    self.apply(Intent::UserInput);
                }
                self.apply(i);
                Some(KeyOutcome::Consumed)
            }
            FocusArea::Sheet if k.keycode == 53 => {
                self.apply(Intent::ConnectCancel);
                Some(KeyOutcome::Consumed)
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------- mouse

    fn mouse_event(self: &Arc<Self>, m: &MouseInput) {
        if !m.synthetic {
            let driving = self.st.lock().unwrap().app.driving.is_some();
            if driving && matches!(m.kind, MouseKind::Down | MouseKind::Scroll) {
                self.apply(Intent::UserInput);
            }
        }
        // split-handle drag in progress
        let drag = self.drag.lock().unwrap().clone();
        if let Some((w, path, b)) = drag {
            match m.kind {
                MouseKind::Drag | MouseKind::Move => {
                    self.apply(Intent::DragSplit {
                        window: w,
                        path,
                        boundary: b,
                        x: m.x,
                        y: m.y,
                    });
                    return;
                }
                MouseKind::Up => {
                    self.apply(Intent::DragSplit {
                        window: w,
                        path,
                        boundary: b,
                        x: m.x,
                        y: m.y,
                    });
                    *self.drag.lock().unwrap() = None;
                    return;
                }
                _ => {}
            }
        }
        let (vm_win, tree) = {
            let s = self.st.lock().unwrap();
            let vm = s.app.view();
            (
                vm.windows.into_iter().find(|w| w.id == m.window),
                s.app.element_tree(m.window),
            )
        };
        let Some(win) = vm_win else { return };
        // h16: a pane a herdr layout hosts takes the mouse in its hosted terminal area (selection, mouse
        // reporting, ⌘-click), not mmux's own (hidden) layout and its split handles. An open palette / picker
        // keeps its click-outside rule (below).
        let hosted = {
            let s = self.st.lock().unwrap();
            (!s.app.palette.open && s.app.picker.is_none())
                .then(|| s.app.hosted_at(m.window, m.x, m.y))
                .flatten()
                .map(|h| (h, s.app.focused_pane() == Some(h.pane)))
        };
        if let Some((hp, focused)) = hosted {
            if m.kind == MouseKind::Down && !focused {
                self.apply(Intent::Focus { pane: hp.pane });
            }
            self.pane_mouse(hp.pane, hp.rect(), m);
            return;
        }
        // handles first (they sit between panes)
        if m.kind == MouseKind::Down && m.button == Button::Left {
            for h in &win.handles {
                let r = grow(h.rect, 3.0);
                if r.contains(m.x, m.y) {
                    *self.drag.lock().unwrap() = Some((m.window, h.path.clone(), h.boundary));
                    return;
                }
            }
        }
        let hit_id = m
            .element
            .clone()
            .or_else(|| mmux_model::element::hit_test(&tree, m.x, m.y).map(|e| e.id.clone()));
        if m.kind == MouseKind::Down && m.button == Button::Left {
            // m6: a click outside the open palette / picker closes it (and does nothing else)
            let (pal, pick) = {
                let s = self.st.lock().unwrap();
                (s.app.palette.open, s.app.picker.is_some())
            };
            let inside = |pre: &str| hit_id.as_deref().is_some_and(|h| h.starts_with(pre));
            if pal && !inside("palette") {
                self.apply(Intent::PaletteClose);
                return;
            }
            if pick && !inside("picker") {
                self.apply(Intent::PickerClose);
                return;
            }
            // R2 N1: a click inside the palette / picker belongs to it — run the row, never
            // fall through to the pane underneath
            if (pal && inside("palette")) || (pick && inside("picker")) {
                let h = hit_id.clone().unwrap_or_default();
                if h.starts_with("palette.item:")
                    || h.starts_with("picker.item:")
                    || h.starts_with("picker.host:")
                {
                    self.click_element_n(&h, m.click_count.max(1));
                }
                return;
            }
            // V6: the exited / dead pane's action line sits inside the pane rect
            if let Some(h) = hit_id
                .as_deref()
                .filter(|h| h.starts_with("pane.restart:") || h.starts_with("pane.close:") || h.starts_with("sheet.consent.")) // f37: + the consent sheet (it sits over panes)
            {
                let h = h.to_string();
                self.click_element_n(&h, 1);
                return;
            }
        }
        // panes
        if let Some(pv) = win.panes.iter().find(|p| p.rect.contains(m.x, m.y)) {
            let pref = pv.pane;
            if m.kind == MouseKind::Down && !pv.focused {
                self.apply(Intent::Focus { pane: pref });
            }
            // focus follows mouse: hovering a pane focuses it, unless a popover or sheet is open
            // (Swift sends a move only when the pointer enters a pane other than the focused one)
            if m.kind == MouseKind::Move && !pv.focused && !m.synthetic {
                let ok = {
                    let s = self.st.lock().unwrap();
                    s.app.active.config.ui.focus_follows_mouse && !s.app.palette.open && s.app.picker.is_none() && s.app.connect.is_none()
                };
                if ok {
                    self.apply(Intent::Focus { pane: pref });
                }
            }
            if pv.term_rect.contains(m.x, m.y) {
                self.pane_mouse(pref, pv.term_rect, m);
            }
            return;
        }
        if m.kind != MouseKind::Down || m.button != Button::Left {
            return;
        }
        let Some(id) = hit_id else { return };
        self.click_element_n(&id, m.click_count.max(1));
    }

    fn pane_mouse(self: &Arc<Self>, pref: PaneRef, term: RectF, m: &MouseInput) {
        let Some(h) = self.pane(&pref) else { return };
        if m.kind == MouseKind::Down && m.button == Button::Left {
            // m7: one selection at a time — a press in this pane clears the others
            let others: Vec<Arc<PaneHandle>> = self
                .panes
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| **p != pref)
                .map(|(_, h)| h.clone())
                .collect();
            for o in others {
                let mut t = o.term.lock().unwrap();
                t.selecting = false;
                t.set_selection(None);
            }
        }
        let scale = self.scale.lock().unwrap().max(1.0);
        let (px, py) = (
            ((m.x - term.x) * scale) as f32,
            ((m.y - term.y) * scale) as f32,
        );
        let (cw, ch) = {
            let s = self.st.lock().unwrap();
            let vp = s
                .app
                .windows
                .iter()
                .find(|w| w.id.0 == m.window)
                .or(s.app.windows.first())
                .map(|w| w.viewport)
                .unwrap_or_default();
            (vp.cell_w.max(1.0), vp.cell_h.max(1.0))
        };
        // R-OPEN: ⌘-click on a hyperlink / path / URL asks the pane's daemon to open it
        // (resolved on the pane's host against its cwd), even under mouse reporting
        if m.kind == MouseKind::Down && m.button == Button::Left && m.mods & 8 != 0 {
            let target = {
                let t = h.term.lock().unwrap();
                let (cols, rows) = (t.term.cols().max(1), t.term.rows().max(1));
                let cell = (
                    (((m.x - term.x) / cw).floor().max(0.0) as u16).min(cols - 1),
                    (((m.y - term.y) / ch).floor().max(0.0) as u16).min(rows - 1),
                );
                t.link_at(cell)
            };
            if let Some(target) = target {
                self.open_from_click(pref, target);
                return;
            }
        }
        let mut t = h.term.lock().unwrap();
        let modes = t.term.modes();
        // text selection: no mouse reporting, or shift held (bypass)
        let selecting = modes.mouse_tracking == mmux_vt::MouseTracking::None || m.mods & 4 != 0;
        if selecting
            && m.kind != MouseKind::Scroll
            && matches!(m.button, Button::Left | Button::None)
        {
            let (cols, rows) = (t.term.cols().max(1), t.term.rows().max(1));
            let cell = (
                (((m.x - term.x) / cw).floor().max(0.0) as u16).min(cols - 1),
                (((m.y - term.y) / ch).floor().max(0.0) as u16).min(rows - 1),
            );
            match m.kind {
                MouseKind::Down if m.button == Button::Left && m.click_count >= 2 => {
                    // m7: double-click selects the word (triple: the line)
                    t.selecting = false;
                    let sel = if m.click_count >= 3 {
                        Some(((0, cell.1), (cols - 1, cell.1)))
                    } else {
                        t.word_at(cell)
                    };
                    t.set_selection(sel);
                }
                MouseKind::Down if m.button == Button::Left => {
                    t.selecting = true;
                    t.set_selection(Some((cell, cell)));
                }
                MouseKind::Drag | MouseKind::Move if t.selecting => {
                    let a = t.sel.map(|s| s.0).unwrap_or(cell);
                    t.set_selection(Some((a, cell)));
                }
                MouseKind::Up if t.selecting => {
                    t.selecting = false;
                    let a = t.sel.map(|s| s.0).unwrap_or(cell);
                    t.set_selection(Some((a, cell)));
                }
                _ => {}
            }
            drop(t);
            self.frame_notify.notify_one();
            return;
        }
        let btn = match m.button {
            Button::Left => Some(mmux_vt::MouseButton::Left),
            Button::Right => Some(mmux_vt::MouseButton::Right),
            Button::Middle => Some(mmux_vt::MouseButton::Middle),
            Button::None => None,
        };
        let mut out = Vec::new();
        match m.kind {
            MouseKind::Scroll => {
                let lines = if m.precise {
                    (m.dy / t.cell_px.1.max(1.0) * scale).round() as i64
                } else {
                    m.dy.round() as i64
                };
                if lines == 0 {
                    return;
                }
                let up = lines > 0;
                if modes.mouse_tracking != mmux_vt::MouseTracking::None {
                    let b = if up {
                        mmux_vt::MouseButton::Four
                    } else {
                        mmux_vt::MouseButton::Five
                    };
                    for _ in 0..lines.unsigned_abs().min(10) {
                        out.extend(t.term.encode_mouse(&panes::vt_mouse(
                            mmux_vt::MouseAction::Press,
                            Some(b),
                            m.mods,
                            px,
                            py,
                        )));
                    }
                } else if modes.alt_screen && modes.alt_scroll {
                    let seq: &[u8] = match (up, modes.cursor_keys_application) {
                        (true, true) => b"\x1bOA",
                        (true, false) => b"\x1b[A",
                        (false, true) => b"\x1bOB",
                        (false, false) => b"\x1b[B",
                    };
                    for _ in 0..lines.unsigned_abs().min(10) {
                        out.extend_from_slice(seq);
                    }
                }
            }
            MouseKind::Down => {
                out = t.term.encode_mouse(&panes::vt_mouse(
                    mmux_vt::MouseAction::Press,
                    btn,
                    m.mods,
                    px,
                    py,
                ))
            }
            MouseKind::Up => {
                out = t.term.encode_mouse(&panes::vt_mouse(
                    mmux_vt::MouseAction::Release,
                    btn,
                    m.mods,
                    px,
                    py,
                ))
            }
            MouseKind::Move | MouseKind::Drag => {
                out = t.term.encode_mouse(&panes::vt_mouse(
                    mmux_vt::MouseAction::Motion,
                    btn,
                    m.mods,
                    px,
                    py,
                ))
            }
        }
        drop(t);
        if !out.is_empty() {
            let _ = h.ops.send(PaneOp::Input(out));
        }
    }

    /// ⌘-click target → `pane.open{source: click}` on the pane's host; errors toast.
    pub fn open_from_click(self: &Arc<Self>, pref: PaneRef, target: String) {
        let i = self.clone();
        self.emit_event(json!({"type": "cmd_click", "pane": pane_key(&pref), "target": target}));
        self.spawn(async move {
            let Some(h) = i.host(&pref.host_id) else {
                return;
            };
            let p = mmux_proto::methods::PaneOpenParams {
                pane: pref.pane_id,
                target: target.clone(),
                cwd: None,
                source: "click".into(),
            };
            if let Err(e) = h.conn.call::<m::PaneOpen>(&p).await {
                let msg = match e.rpc_code() {
                    Some(_) => e.to_string().trim_start_matches("rpc error: ").to_string(),
                    None => e.to_string(),
                };
                i.toast_pub(format!("{} · can't open {target}: {msg}", h.name), "error");
            }
        });
    }

    /// Clicking a chrome element runs its action (same as Swift handling it natively).
    pub fn click_element(self: &Arc<Self>, id: &str) {
        self.click_element_n(id, 1)
    }

    /// Click with a click count (2 = double-click).
    pub fn click_element_n(self: &Arc<Self>, id: &str, count: u8) {
        use mmux_model::command::{Command as C, GitCmd, GitUnit, InspectorCmd};
        use mmux_model::store::FocusArea;
        let diff_cmds = |sel: Option<String>, then: Vec<C>| {
            let mut v = vec![];
            if let Some(sel) = sel {
                v.push(C::Inspector(InspectorCmd::Select(sel)));
            }
            v.extend(then);
            v
        };
        let diff = |cmds: Vec<C>| {
            self.apply(Intent::FocusArea {
                area: FocusArea::Inspector("diff".into()),
            });
            self.apply(Intent::Commands { commands: cmds });
        };
        // resource picker (UX-1 C6)
        if let Some(h) = id.strip_prefix("picker.host:") {
            let cur = self
                .st
                .lock()
                .unwrap()
                .app
                .picker
                .as_ref()
                .and_then(|p| p.host);
            let same = cur.is_some_and(|c| self.st.lock().unwrap().app.host_name(c) == h);
            return self.apply(Intent::PickerHost {
                host: (!same).then(|| h.to_string()),
            });
        }
        if let Some(n) = id
            .strip_prefix("picker.item:")
            .and_then(|n| n.parse::<i64>().ok())
        {
            let cur = self
                .st
                .lock()
                .unwrap()
                .app
                .picker
                .as_ref()
                .map(|p| p.selected as i64)
                .unwrap_or(0);
            self.apply(Intent::PickerMove {
                delta: (n - cur) as i32,
            });
            return self.apply(Intent::PickerAccept);
        }
        if let Some(h) = id.strip_prefix("insp.diff.hunk:") {
            // N3: clicking a hunk opens it in nvim on the diff's host; R2 N4: a single click
            // leaves the keyboard on the diff (s/u/d act on it), a double click goes to nvim
            self.st.lock().unwrap().app.nvim_keep_focus = count < 2;
            return diff(diff_cmds(
                Some(format!("hunk:{h}")),
                vec![C::NvimOpen(Some(GitUnit::Hunk))],
            ));
        }
        if let Some(p) = id.strip_prefix("insp.diff.file:") {
            let then = if count >= 2 {
                vec![C::NvimOpen(Some(GitUnit::File))]
            } else {
                vec![]
            };
            return diff(diff_cmds(Some(format!("file:{p}")), then));
        }
        for (pre, unit, g) in [
            ("insp.diff.stage:", "hunk", GitCmd::Stage(GitUnit::Hunk)),
            ("insp.diff.unstage:", "hunk", GitCmd::Unstage(GitUnit::Hunk)),
            ("insp.diff.discard:", "hunk", GitCmd::Discard(GitUnit::Hunk)),
            (
                "insp.diff.file_stage:",
                "file",
                GitCmd::Stage(GitUnit::File),
            ),
            (
                "insp.diff.file_unstage:",
                "file",
                GitCmd::Unstage(GitUnit::File),
            ),
            (
                "insp.diff.file_discard:",
                "file",
                GitCmd::Discard(GitUnit::File),
            ),
        ] {
            if let Some(x) = id.strip_prefix(pre) {
                return diff(diff_cmds(Some(format!("{unit}:{x}")), vec![C::Git(g)]));
            }
        }
        if id == "insp.diff.stage_all" {
            return diff(vec![C::Git(GitCmd::StageAll)]);
        }
        if id == "insp.diff.unstage_all" {
            return diff(vec![C::Git(GitCmd::UnstageAll)]);
        }
        // S→R6: the invalid-view card's text actions
        if id == "plugin.reload" || id == "plugin.open_manifest" {
            let res = self
                .st
                .lock()
                .unwrap()
                .app
                .workspace()
                .and_then(|w| w.inspector.tabs.get(w.inspector.active))
                .map(|t| t.resource.clone());
            let Some(res) = res else { return };
            if id == "plugin.reload" {
                crate::services::open_resource(self, res.host_id, res.kind, res.uri);
            } else if let Some((plugin, _)) = mmux_model::pluginview::split_kind(&res.kind) {
                // §X1 manifest location on the plugin's host
                let host = self.st.lock().unwrap().app.host_name(res.host_id);
                self.apply(Intent::Command { text: format!("inspector open file {host}:~/.local/share/mmux/plugins/{plugin}/plugin.toml") });
            }
            return;
        }
        if let Some(n) = id.strip_prefix("plugin.act:") {
            if let Ok(action) = n.parse() {
                self.apply(Intent::PluginAction {
                    action,
                    values: None,
                });
            }
            return;
        }
        if id.starts_with("plugin.item:") || id.starts_with("plugin.row:") {
            let act = {
                let s = self.st.lock().unwrap();
                s.app.active_plugin_view().and_then(|(_, m)| match &m.body {
                    mmux_model::pluginview::PluginBody::Tree { rows }
                    | mmux_model::pluginview::PluginBody::List { rows } => rows
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.action.clone()),
                    mmux_model::pluginview::PluginBody::Table { rows, .. } => rows
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.action.clone()),
                    _ => None,
                })
            };
            if let Some(a) =
                act.and_then(|a| a.strip_prefix("plugin.act:").and_then(|n| n.parse().ok()))
            {
                self.apply(Intent::PluginAction {
                    action: a,
                    values: None,
                });
            }
            return;
        }
        if let Some(name) = id.strip_prefix("sidebar.host:") {
            let off = {
                let s = self.st.lock().unwrap();
                s.app
                    .host_by_name(name)
                    .and_then(|h| s.app.hosts.get(&h))
                    .is_some_and(|h| matches!(h.state, ConnState::Disconnected | ConnState::Failed))
            };
            if off {
                if let Err(e) = crate::hosts::reconnect(self, name) {
                    self.toast(e, "warn");
                }
            }
            return;
        }
        if let Some(n) = id.strip_prefix("sidebar.ws:") {
            // double-click a workspace heading: rename it (the first click already switched;
            // a second `workspace n` could bounce back-and-forth)
            let text = if count >= 2 {
                "workspace rename".to_string()
            } else {
                format!("workspace {n}")
            };
            self.apply(Intent::Command { text });
        } else if count >= 2 && id.starts_with("sidebar.session:") {
            // double-click a session row: rename it (the first click opened it)
            self.apply(Intent::Command {
                text: "session rename".into(),
            });
        } else if let Some(n) = id.strip_prefix("tab:") {
            self.apply(Intent::Command {
                text: format!("tab {n}"),
            });
        } else if let Some(n) = id.strip_prefix("status.hint:") {
            // a status-bar hint does what its key does (`⌘K commands` → palette, `⌃S keys` → the prefix)
            let cmd = {
                let s = self.st.lock().unwrap();
                n.parse::<usize>().ok().and_then(|i| s.app.view().status.hints.get(i).and_then(|h| h.command.clone()))
            };
            match cmd.as_deref() {
                Some("@prefix") => {
                    let prefix = self.st.lock().unwrap().app.active.keymap.prefix;
                    let k = crate::types::KeyInput::from_model(&mmux_model::keys::KeyEvent::from_chord(prefix), true);
                    self.key_event(&k);
                }
                Some(c) => {
                    self.apply(Intent::Command { text: c.to_string() });
                }
                None => {}
            }
        } else if id.starts_with("insp.relay.kill:") {
            // bead 16: a Relay bridge row's ×: the command the model bound to it (`relay kill-bridge <id>`)
            let cmd = {
                let s = self.st.lock().unwrap();
                match &s.app.view().inspector.content {
                    Some(mmux_model::view::InspectorContentView::Relay(r)) => {
                        r.bridges.iter().find(|b| b.kill_id == id).map(|b| b.kill_command.clone())
                    }
                    _ => None,
                }
            };
            if let Some(text) = cmd {
                self.apply(Intent::Command { text });
            }
        } else if id.starts_with("insp.apps.") || id.starts_with("status.app:") || id.starts_with("sheet.consent") {
            // harness/apps/CONTRACTS.md §12.3: Apps tab buttons, app status items, the consent sheet
            crate::apps::click(self, id);
        } else if id == "status.agents" {
            // a10: the status bar's agents item opens the Agents tab
            self.apply(Intent::Command { text: "agents open".into() });
        } else if (id.starts_with("insp.agents.") || id.starts_with("pane.agentrelease:")) && crate::agent_sessions::click(self, id) { // f52: session chips / Release
        } else if let Some(f) = id.strip_prefix("insp.agents.filter:").and_then(mmux_model::agents::AgentFilter::parse) {
            // a11: an Agents tab filter pill (rows: AgentsView.swift → Intent::AgentAlertClicked)
            self.mutate(|s| s.agents.filter = f);
        } else if id == "status.relay" {
            // bead 16: the status bar's relay item opens the Relay tab
            self.apply(Intent::Command { text: "relay open".into() });
        } else if id == "insp.close" {
            // the active inspector tab's ×
            self.apply(Intent::Command { text: "inspector close".into() });
        } else if id == "insp.add" {
            // "+": the resource picker (same as ⌃S o)
            self.apply(Intent::Command { text: "inspector picker".into() });
        } else if id == "insp.collapse" || id == "insp.expand" {
            self.apply(Intent::Command { text: "inspector toggle".into() });
        } else if id.starts_with("insp.tab:") {
            let idx = self
                .st
                .lock()
                .unwrap()
                .app
                .view()
                .inspector
                .tabs
                .iter()
                .position(|t| t.id == id);
            if let Some(index) = idx {
                self.apply(Intent::InspectorSelect { index });
            }
        } else if let Some(n) = id.strip_prefix("palette.item:") {
            if let Ok(n) = n.parse::<i64>() {
                let cur = self.st.lock().unwrap().app.palette.selected as i64;
                self.apply(Intent::PaletteMove {
                    delta: (n - cur) as i32,
                });
                self.apply(Intent::PaletteAccept);
            }
        } else if let Some(n) = id.strip_prefix("toast:") {
            if let Ok(id) = n.parse() {
                self.apply(Intent::ToastDismiss { id });
            }
        } else if let Some(name) = id.strip_prefix("sidebar.session:") {
            let p = {
                let s = self.st.lock().unwrap();
                let mine: Vec<_> = s
                    .app
                    .all_panes()
                    .into_iter()
                    .filter(|p| s.app.panes.get(p).and_then(|i| i.session_name.as_deref()) == Some(name))
                    .collect();
                // already on this row: step to its next view (a row can hold several — same-named
                // sessions on two machines, or a session shown twice), so every view stays reachable
                // without a tab bar
                let here = s.app.focused_pane().filter(|f| mine.contains(f));
                match (here, s.app.tab()) {
                    (Some(f), Some(t)) => {
                        let at = mine.iter().position(|x| *x == f).unwrap_or(0);
                        (1..mine.len())
                            .map(|k| mine[(at + k) % mine.len()])
                            .find(|c| !t.layout.contains(*c))
                            .or(Some(f))
                    }
                    _ => mine.first().copied(),
                }
            };
            if let Some(pane) = p {
                self.apply(Intent::Focus { pane });
            } else {
                // M11: a session with no pane here opens: switch to its workspace and attach
                // (its layout, or a fresh shell in the session)
                let target = {
                    let s = self.st.lock().unwrap();
                    let cur = s.app.ws_index();
                    let mut c: Vec<_> = s
                        .app
                        .sessions
                        .iter()
                        .filter(|x| x.name == name)
                        .cloned()
                        .collect();
                    c.sort_by_key(|x| s.app.session_workspace(x).as_deref() != Some(cur.as_str()));
                    c.into_iter().next().map(|x| {
                        (
                            x.host_id,
                            s.app.session_workspace(&x),
                            s.app.host_off(x.host_id),
                        )
                    })
                };
                match target {
                    Some((_, _, true)) => {
                        self.toast(format!("{name}: its machine isn't connected"), "warn")
                    }
                    Some((host, ws, false)) => {
                        if let Some(ws) = ws {
                            self.apply(Intent::Command {
                                text: format!("workspace {ws}"),
                            });
                        }
                        crate::services::session_attach(self, host, name.to_string());
                    }
                    None => {}
                }
            }
        } else if let Some(r) = id.strip_prefix("pane.restart:") {
            // V6: the exited / dead pane's "⏎ restart"
            if let Some(pane) = self.resolve_pane(r) {
                self.apply(Intent::Focus { pane });
                self.apply(Intent::Command {
                    text: "pane respawn".into(),
                });
            }
        } else if let Some(r) = id.strip_prefix("pane.close:") {
            if let Some(pane) = self.resolve_pane(r) {
                self.apply(Intent::Focus { pane });
                self.apply(Intent::Command {
                    text: "pane close".into(),
                });
            }
        } else if id == "palette.input" {
            self.apply(Intent::FocusArea {
                area: mmux_model::store::FocusArea::Palette,
            });
        }
    }

    // ------------------------------------------------------------- reads

    pub fn readstate(&self, path: Option<&str>) -> Result<Value, String> {
        let s = self.st.lock().unwrap();
        let app = &s.app;
        let tv = |x: &dyn erased::Ser| x.json();
        let panes: Vec<Value> = app
            .panes
            .iter()
            .map(|(p, i)| {
                let mut v = serde_json::to_value(i).unwrap_or_default();
                if let Value::Object(o) = &mut v {
                    o.insert(
                        "ref".into(),
                        json!(format!("{}/{}", app.host_name(p.host_id), p.pane_id)),
                    );
                    o.insert("host".into(), json!(app.host_name(p.host_id)));
                }
                v
            })
            .collect();
        let hosts: serde_json::Map<String, Value> = app.hosts.values().map(|h| (h.name.clone(), json!({"id": h.id, "state": h.state.name(), "latency_ms": h.latency_ms, "local": h.local, "label": app.host_label(h).0}))).collect();
        let v = json!({
            "windows": tv(&app.windows),
            "focused_window": app.focused_window,
            "current_workspace": app.ws_index(),
            "workspaces": tv(&app.workspaces),
            "hosts": hosts,
            "panes": panes,
            "sessions": tv(&app.sessions),
            "focus": app.focus.name(),
            "text_field": app.text_field,
            "focused_pane": app.focused_pane().map(|p| format!("{}/{}", app.host_name(p.host_id), p.pane_id)),
            "mode": app.engine.mode,
            "pending_prefix": app.engine.pending_seq().map(mmux_model::keys::seq_glyph),
            "palette": tv(&app.palette),
            "toasts": tv(&app.toasts),
            "driving": tv(&app.driving),
            "connect": tv(&app.connect),
            "say": app.say,
            "appearance": tv(&app.appearance),
            "sidebar_visible": app.sidebar_visible,
            "inspector_visible": app.inspector_visible,
            "git_panel_visible": app.git_panel_visible,
            "config_diagnostics": tv(&app.config_diagnostics),
            "config_generation": app.active.generation,
            "theme": app.theme().name,
            "native": tv(&app.native),
            "view": tv(&app.view()),
        });
        drop(s);
        match path {
            None | Some("") => Ok(v),
            Some(p) => {
                let mut cur = &v;
                for seg in p.split('.') {
                    cur = match cur {
                        Value::Object(o) => o
                            .get(seg)
                            .ok_or_else(|| format!("no `{seg}` in path {p}"))?,
                        Value::Array(a) => seg
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| a.get(i))
                            .ok_or_else(|| format!("bad index `{seg}` in path {p}"))?,
                        _ => return Err(format!("path {p}: `{seg}` is not a container")),
                    };
                }
                Ok(cur.clone())
            }
        }
    }

    pub fn idle(&self) -> bool {
        let quiet = self
            .panes
            .lock()
            .unwrap()
            .values()
            .all(|p| p.last_output.lock().unwrap().elapsed() > Duration::from_millis(300));
        quiet && self.ui_pending.lock().unwrap().is_empty()
    }

    pub async fn wait_for(self: &Arc<Self>, expr: &str, timeout: Duration) -> Result<bool, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut rx = self.state_seq.subscribe();
        loop {
            let ok = {
                let ext = IoCtx { i: self };
                let s = self.st.lock().unwrap();
                eval_wait(&s.app, expr, Some(&ext)).map_err(|e| e.to_string())?
            };
            if ok {
                return Ok(true);
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            // re-check on state changes, and every 50 ms (pane text / idle)
            let _ = tokio::time::timeout(left.min(Duration::from_millis(50)), rx.changed()).await;
        }
    }
}

fn grow(r: RectF, d: f64) -> RectF {
    RectF {
        x: r.x - d,
        y: r.y - d,
        w: r.w + 2.0 * d,
        h: r.h + 2.0 * d,
    }
}

/// What only the I/O layer knows for `wait --for`: pane text, idle, element(), state.
struct IoCtx<'a> {
    i: &'a Arc<Inner>,
}

impl Context for IoCtx<'_> {
    fn resolve(&self, root: &str, args: Option<&[EVal]>, fields: &[String]) -> EVal {
        let f: Vec<&str> = fields.iter().map(|s| s.as_str()).collect();
        let text_of = |p: Option<PaneRef>| -> EVal {
            match p.and_then(|p| self.i.pane(&p)) {
                Some(h) => EVal::Str(h.term.lock().unwrap().text(200)),
                None => EVal::Null,
            }
        };
        match (root, args, f.as_slice()) {
            ("idle", None, []) => EVal::Bool(self.i.idle()),
            ("pane", Some(a), ["text"]) => {
                let r = a.first().and_then(|v| v.as_str()).map(str::to_string);
                // resolve_pane locks st: we're called with st locked → use the lock-free variant
                text_of(r.and_then(|r| resolve_unlocked(self.i, &r)))
            }
            ("pane", None, ["text"]) | ("focus", None, ["pane", "text"]) => {
                text_of(*self.i.last_focus.lock().unwrap())
            }
            _ => EVal::Null,
        }
    }
}

/// Pane lookup without the state lock (only attached panes, by host-name-free key or ULID prefix).
fn resolve_unlocked(i: &Inner, r: &str) -> Option<PaneRef> {
    let r = r.strip_prefix("pane:").unwrap_or(r);
    let (h, p) = r.split_once(['/', ':'])?;
    let p = p.to_ascii_uppercase();
    let hid = h.parse::<HostId>().ok().unwrap_or_else(|| host_id_for(h));
    let hits: Vec<PaneRef> = i
        .panes
        .lock()
        .unwrap()
        .keys()
        .copied()
        .filter(|x| x.host_id == hid && x.pane_id.to_string().starts_with(&p))
        .collect();
    (hits.len() == 1).then(|| hits[0])
}

/// One pane's I/O: daemon output → emulator, ops → daemon.
async fn pane_task(
    w: Weak<Inner>,
    h: Arc<PaneHandle>,
    mut ap: AttachedPane,
    mut rx: mpsc::UnboundedReceiver<PaneOp>,
) {
    loop {
        tokio::select! {
            o = ap.recv() => {
                let Some(o) = o else { break };
                let Some(i) = w.upgrade() else { return };
                match o {
                    PaneOutput::Reset(s) => h.term.lock().unwrap().reset_with(&s.bytes),
                    PaneOutput::Data { bytes, .. } => {
                        let mut t = h.term.lock().unwrap();
                        t.feed(&bytes);
                        // the daemon's emulator answers queries; drop ours
                        let _ = t.term.take_replies();
                    }
                    PaneOutput::InputDropped(n) => {
                        i.emit_event(json!({"type": "input_dropped", "pane": h.key, "bytes": n}));
                    }
                    PaneOutput::Reconnecting(_) | PaneOutput::Reconnected { .. } => {}
                    // A6: a normal close is an exit; an error close means the pane is gone on
                    // its host (dead); Failed = gave up on the host, the screen stays as stale.
                    PaneOutput::Closed(r) if r.code.is_some() => {
                        let info = i.st.lock().unwrap().app.panes.get(&h.pref).filter(|n| !n.exited).cloned();
                        if let Some(mut info) = info {
                            info.dead = Some(r.message.clone());
                            i.apply(Intent::PaneUpdate { pane: h.pref, info });
                        }
                        i.emit_event(json!({"type": "pane_dead", "pane": h.key, "reason": r.message}));
                        i.frame_notify.notify_one();
                        break;
                    }
                    PaneOutput::Closed(_) => {
                        i.apply(Intent::PaneExited { pane: h.pref });
                        i.emit_event(json!({"type": "pane_exited", "pane": h.key}));
                        i.frame_notify.notify_one();
                        break;
                    }
                    PaneOutput::Failed(e) => {
                        i.emit_event(json!({"type": "pane_stale", "pane": h.key, "reason": e}));
                        i.frame_notify.notify_one();
                        break;
                    }
                }
                *h.last_output.lock().unwrap() = Instant::now();
                i.frame_notify.notify_one();
            }
            op = rx.recv() => {
                match op {
                    None => break,
                    Some(PaneOp::Input(b)) => {
                        // p07: a Ctrl+V opens the clipboard bridge for this pane
                        if let Some(i) = w.upgrade() {
                            crate::clip::note_input(&i, h.pref, &b);
                        }
                        let _ = ap.input(&b).await;
                    }
                    Some(PaneOp::Resize(c, r)) => { let _ = ap.resize(c, r).await; }
                    Some(PaneOp::Detach) => { let _ = ap.detach().await; return; }
                }
            }
        }
    }
    // keep serving input ops is pointless after close; drain
    while let Ok(op) = rx.try_recv() {
        if let PaneOp::Detach = op {
            break;
        }
    }
}

/// Session info helper for hosts/fixtures.
/// A session's new name in the sidebar row and on its panes (rows and row clicks go by name).
pub fn rename_session_local(app: &mut mmux_model::store::AppState, host_id: HostId, id: SessionId, name: &str) {
    if let Some(s) = app.sessions.iter_mut().find(|s| s.host_id == host_id && s.id == id) {
        s.name = name.to_string();
    }
    for (p, info) in app.panes.iter_mut() {
        if p.host_id == host_id && info.session_id == Some(id) {
            info.session_name = Some(name.to_string());
        }
    }
    for w in app.workspaces.values_mut() {
        for t in w.tabs.iter_mut() {
            if t.layout.leaves().iter().any(|p| p.host_id == host_id) && app.synced_tabs.get(&t.id.0) == Some(&(host_id, id)) {
                t.name = name.to_string();
            }
        }
    }
}

pub fn session_info(
    host_id: HostId,
    id: SessionId,
    name: &str,
    branch: Option<String>,
    status: mmux_model::view::Status,
) -> SessionInfo {
    SessionInfo {
        host_id,
        id,
        name: name.into(),
        branch,
        status,
        ..Default::default()
    }
}

pub fn conn_state(c: &mmux_core::conn::ConnState) -> ConnState {
    match c {
        mmux_core::conn::ConnState::Connecting => ConnState::Connecting,
        mmux_core::conn::ConnState::Connected(_) => ConnState::Connected,
        mmux_core::conn::ConnState::Reconnecting { .. } => ConnState::Reconnecting,
        mmux_core::conn::ConnState::Failed(_) => ConnState::Failed,
        mmux_core::conn::ConnState::Closed => ConnState::Disconnected,
    }
}

#[allow(dead_code)]
fn _assert_send() {
    fn s<T: Send + Sync>() {}
    s::<Inner>();
    let _ = PaneId::new;
}

mod erased {
    pub trait Ser {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
        }
    }
}

/// Counts one unit of async layout work on `Inner::busy` until dropped.
pub struct Busy(std::sync::Arc<Inner>);
impl Busy {
    pub fn new(i: &std::sync::Arc<Inner>) -> Self {
        i.busy.fetch_add(1, Ordering::SeqCst);
        Busy(i.clone())
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}
