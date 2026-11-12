//! Lifecycle hooks, the app side (docs/hooks.md): fire `[[hook]]`s on their events, run them one at
//! a time (login shell / JS engine), draw the hook sheet, gate host connects, keep a run log.
//!
//! ```text
//! startup (Core::startup, before the launch connects) ─┐
//! `system wake|unlock|lock|active <s>` ─▶ Presence ────┤
//! HostUpdate Connected / dropped (apply) ──────────────┼─▶ fire ─▶ when? ─▶ enqueue (coalesced by name[@host])
//! before a host's connect (hosts.rs) ─▶ pre-connect ───┘                       │ blocks = "connect" → gate
//! `hooks run <name>` / ctl `hooks {op: run}` ──────────────────────────────────┘
//! worker: one job at a time ─▶ sheet / toast ─▶ hookproc::run | JS engine ─▶ Ok: then · dismiss
//!                                                                         └ Failed: Retry / Skip ─▶ on_fail
//!          ─▶ RunRecord (log: hook, event, result, code, ms — never the output) ─▶ gate released
//! JS: mmux.sh.run ─▶ hookproc::run (killed when its run ends) · mmux.ui.sheet ─▶ the same sheet stack
//! quit (Core::shutdown) ─▶ every live process group SIGKILL
//! ```
//!
//! Gate: automatic connects (launch, retries) wait while a startup / resume / wake / unlock hook
//! with `blocks = "connect"` is queued or running; a pre-connect hook (`on = "host-connect"`,
//! `blocks = "connect"`) holds its host's every connect. A hook
//! ends the wait however it ends; a failed or cancelled one toasts "connecting anyway" + Retry.
//! A failed sheet waiting for Retry / Skip still holds the gate (you are looking at it).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mmux_core::hookproc::{self, Exit, ShellCmd};
use mmux_js::{Outcome, RunId, Script};
use mmux_model::command::{self, HooksCmd};
use mmux_model::hooks::{self as mh, Blocks, Dismiss, HookAction, HookEvent, HookResult, HookSheetView, HookSpec, HookUi, OutputTail, RunRecord, SheetButton, Signal};
use mmux_model::store::{ConnState, Intent};
use mmux_model::view::ToastAction;
use serde_json::{json, Value};
use tokio::sync::{oneshot, Notify};
use mmux_core::hookproc::CancellationToken;

use crate::core::Inner;

/// Runs `mmux hooks log` keeps.
pub const LOG_MAX: usize = 100;
/// A succeeded sheet stays this long before it closes (you see the ✓).
pub const OK_LINGER: Duration = Duration::from_millis(700);
/// Sheet output is published at most this often while it streams.
const PUBLISH_EVERY: Duration = Duration::from_millis(50);

/// `Inner.hooks`.
#[derive(Default)]
pub struct Hooks {
    st: Mutex<St>,
    /// The gate opened (a blocking hook ended).
    gate: Notify,
}

#[derive(Default)]
struct St {
    presence: mh::Presence,
    queue: VecDeque<Job>,
    worker: bool,
    /// Job keys (`name` / `name@host`) queued or running: a hook already on its way isn't re-fired.
    pending: BTreeSet<String>,
    /// Waiters of a pending job (ctl `hooks run`).
    waiters: BTreeMap<String, Vec<oneshot::Sender<RunRecord>>>,
    /// Blocking jobs: key → host scope (None = every automatic connect).
    gates: BTreeMap<String, Option<String>>,
    log: VecDeque<RunRecord>,
    /// The last run's output per hook (memory only: the sheet's Show; never logged).
    outputs: BTreeMap<String, OutputTail>,
    sheets: Vec<Sheet>,
    next_sheet: u64,
    running: Option<Running>,
    /// Test override: (shell, cwd) for every command.
    shell: Option<(String, PathBuf)>,
    /// Live process groups (hooks + `mmux.sh.run`): killed on quit.
    pgids: BTreeSet<i32>,
    /// `mmux.sh.run` of each JS run: cancelled when the run ends.
    js_procs: BTreeMap<RunId, Vec<CancellationToken>>,
    /// JS runs a hook started (their failures are the hook's to report).
    hook_runs: BTreeMap<RunId, String>,
    last_publish: Option<Instant>,
    publish_pending: bool,
}

struct Job {
    name: String,
    event: HookEvent,
    host: Option<String>,
    away_ms: u64,
    manual: bool,
}

impl Job {
    fn key(&self) -> String {
        key(&self.name, self.host.as_deref())
    }
}

fn key(name: &str, host: Option<&str>) -> String {
    match host {
        Some(h) => format!("{name}@{h}"),
        None => name.to_string(),
    }
}

struct Running {
    name: String,
    cancel: CancellationToken,
    js_run: Option<RunId>,
    /// The sheet showing this run (ui = sheet, or opened from the toast's Show).
    sheet: Option<u64>,
    tail: OutputTail,
}

struct Sheet {
    id: u64,
    hook: String,
    title: String,
    message: String,
    state: String,
    status: String,
    tail: OutputTail,
    buttons: Vec<SheetButton>,
    /// Someone waits for a button (the worker after a failure, a JS `wait()`).
    press: Option<oneshot::Sender<Option<String>>>,
    /// A press nobody waited for yet (a JS sheet's `wait()` after the click).
    pressed: Option<String>,
    /// Opened by this JS run (closed when it ends).
    js_run: Option<RunId>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn specs(i: &Inner) -> Vec<HookSpec> {
    i.st.lock().unwrap().app.active.config.hook.clone()
}

fn spec(i: &Inner, name: &str) -> Option<HookSpec> {
    specs(i).into_iter().find(|h| h.name == name)
}

// ================================================================== events

/// App launch (after the config loaded, before the launch connects).
pub fn startup(i: &Arc<Inner>) {
    fire(i, HookEvent::Startup, None, 0);
}

/// `system …` from the Mac (`wake 3600`, `lock`, `unlock 90`, `active 7200`, `network`).
pub fn on_system(i: &Arc<Inner>, event: &str) {
    let Some(sig) = Signal::parse(event) else { return };
    let now = i.start.elapsed().as_millis() as u64 + 1;
    let raised = i.hooks.st.lock().unwrap().presence.observe(sig);
    for r in raised {
        i.emit_event(json!({"type": "hooks", "raised": r.event.as_str(), "away_ms": r.away_ms}));
        let names = {
            let hs = specs(i);
            i.hooks.st.lock().unwrap().presence.due(&hs, r, now)
        };
        for n in names {
            enqueue_checked(i, &n, r.event, None, r.away_ms);
        }
    }
}

/// A host's state changed (every `Intent::HostUpdate`): Connected → `host-connect`, a connected
/// host dropped → `host-disconnect`. Pre-connect hooks (blocks = "connect") ran before the connect.
pub fn on_host_state(i: &Arc<Inner>, host: &str, before: Option<ConnState>, after: ConnState) {
    let was = before == Some(ConnState::Connected);
    let ev = match (was, after) {
        (false, ConnState::Connected) => HookEvent::HostConnect,
        (true, ConnState::Reconnecting | ConnState::Disconnected | ConnState::Failed) => HookEvent::HostDisconnect,
        _ => return,
    };
    for h in specs(i).iter().filter(|h| h.on.contains(&ev) && !(ev == HookEvent::HostConnect && h.pre_connect())) {
        enqueue_checked(i, &h.name, ev, Some(host.to_string()), 0);
    }
}

/// Fire every hook of `event` (config order).
fn fire(i: &Arc<Inner>, event: HookEvent, host: Option<String>, away_ms: u64) {
    for h in specs(i).iter().filter(|h| h.on.contains(&event)) {
        enqueue_checked(i, &h.name, event, host.clone(), away_ms);
    }
}

/// `when` (checked against the state now), then queue.
fn enqueue_checked(i: &Arc<Inner>, name: &str, event: HookEvent, host: Option<String>, away_ms: u64) {
    let Some(h) = spec(i, name) else { return };
    let ok = mh::when_ok(&i.st.lock().unwrap().app, &h, event, host.as_deref(), away_ms);
    if !ok {
        tracing::debug!(target: "mmux_hooks", hook = %name, event = event.as_str(), host = host.as_deref().unwrap_or(""), "hook skipped (when)");
        i.emit_event(json!({"type": "hooks", "hook": name, "event": event.as_str(), "host": host, "skip": "when"}));
        return;
    }
    enqueue(i, &h, Job { name: name.to_string(), event, host, away_ms, manual: false }, None);
}

/// Queue a job (coalesced: the same hook [for the same host] already on its way is not queued twice).
fn enqueue(i: &Arc<Inner>, h: &HookSpec, job: Job, waiter: Option<oneshot::Sender<RunRecord>>) {
    let k = job.key();
    let start_worker = {
        let mut st = i.hooks.st.lock().unwrap();
        if let Some(w) = waiter {
            st.waiters.entry(k.clone()).or_default().push(w);
        }
        if !st.pending.insert(k.clone()) {
            drop(st);
            tracing::debug!(target: "mmux_hooks", hook = %job.name, event = job.event.as_str(), "hook coalesced (already queued)");
            i.emit_event(json!({"type": "hooks", "hook": job.name, "event": job.event.as_str(), "coalesced": true}));
            return;
        }
        if h.blocks == Blocks::Connect && job.event != HookEvent::HostDisconnect {
            let scope = if job.event == HookEvent::HostConnect { job.host.clone() } else { None };
            st.gates.insert(k.clone(), scope);
        }
        i.emit_event(json!({"type": "hooks", "hook": job.name, "event": job.event.as_str(), "host": job.host, "queued": true}));
        st.queue.push_back(job);
        !std::mem::replace(&mut st.worker, true)
    };
    if start_worker {
        let w = Arc::downgrade(i);
        i.spawn(async move {
            loop {
                let Some(i) = w.upgrade() else { return };
                if i.down.load(Ordering::SeqCst) {
                    return;
                }
                let job = {
                    let mut st = i.hooks.st.lock().unwrap();
                    match st.queue.pop_front() {
                        Some(j) => j,
                        None => {
                            st.worker = false;
                            return;
                        }
                    }
                };
                let span = tracing::info_span!("hook_run", hook = %job.name, event = job.event.as_str(), host = job.host.as_deref().unwrap_or(""));
                tracing::Instrument::instrument(run_job(&i, job), span).await;
            }
        });
    }
}

/// `hooks run <name>` (palette, ctl): run now, `when` not checked. `waiter` gets the record.
pub fn run_now(i: &Arc<Inner>, name: &str, waiter: Option<oneshot::Sender<RunRecord>>) -> Result<(), String> {
    let h = spec(i, name).ok_or_else(|| {
        let names: Vec<String> = specs(i).into_iter().map(|h| h.name).collect();
        if names.is_empty() {
            format!("no hook `{name}` (no [[hook]] in config.toml)")
        } else {
            format!("no hook `{name}` (hooks: {})", names.join(", "))
        }
    })?;
    let event = h.on.first().copied().unwrap_or(HookEvent::Startup);
    enqueue(i, &h, Job { name: h.name.clone(), event, host: None, away_ms: 0, manual: true }, waiter);
    Ok(())
}

// ================================================================== the connect gate

fn blocked(st: &St, host: &str, automatic: bool) -> Option<String> {
    st.gates.iter().find(|(_, scope)| match scope {
        Some(h) => h == host,
        None => automatic,
    }).map(|(k, _)| k.clone())
}

/// Before `host` connects (hosts.rs; live, remote hosts): its pre-connect hooks are queued, then this waits while a gate holds it. `automatic` = launch or a retry
/// (startup / resume gates hold only those; a click connects at once unless a pre-connect hook runs).
pub async fn before_connect(i: &Arc<Inner>, host: &str, automatic: bool) {
    let pre: Vec<HookSpec> = specs(i).into_iter().filter(|h| h.pre_connect()).collect();
    for h in pre {
        enqueue_checked(i, &h.name, HookEvent::HostConnect, Some(host.to_string()), 0);
    }
    let mut said = false;
    loop {
        let wait = i.hooks.gate.notified();
        tokio::pin!(wait);
        wait.as_mut().enable();
        let b = blocked(&i.hooks.st.lock().unwrap(), host, automatic);
        let Some(by) = b else { break };
        if !said {
            said = true;
            tracing::info!(target: "mmux_hooks", host = %host, by = %by, "connect held by a pre-connect hook");
            i.emit_event(json!({"type": "hooks", "gate": "wait", "host": host, "by": by}));
        }
        wait.await;
        if i.down.load(Ordering::SeqCst) {
            return;
        }
    }
    if said {
        tracing::info!(target: "mmux_hooks", host = %host, "connect gate open");
        i.emit_event(json!({"type": "hooks", "gate": "open", "host": host}));
    }
}

// ================================================================== the sheet stack

/// The front sheet → the model (`ViewModel.hook`), throttled while output streams.
fn publish(i: &Arc<Inner>, force: bool) {
    let v = {
        let mut st = i.hooks.st.lock().unwrap();
        let now = Instant::now();
        if !force && st.last_publish.is_some_and(|t| now.duration_since(t) < PUBLISH_EVERY) {
            if !std::mem::replace(&mut st.publish_pending, true) {
                let w = Arc::downgrade(i);
                i.spawn(async move {
                    tokio::time::sleep(PUBLISH_EVERY).await;
                    if let Some(i) = w.upgrade() {
                        publish(&i, true);
                    }
                });
            }
            return;
        }
        st.last_publish = Some(now);
        st.publish_pending = false;
        let queued = st.sheets.len().saturating_sub(1) as u32;
        st.sheets.first().map(|s| HookSheetView {
            id: "sheet.hook".into(),
            hook: s.hook.clone(),
            title: s.title.clone(),
            message: s.message.clone(),
            state: s.state.clone(),
            status: s.status.clone(),
            output: s.tail.tail(mh::SHEET_LINES),
            buttons: s.buttons.clone(),
            queued,
        })
    };
    let changed = i.st.lock().unwrap().app.hook_sheet != v;
    if changed {
        let opened = v.is_some();
        i.mutate(move |s| s.hook_sheet = v);
        if opened {
            i.emit_event(json!({"type": "hooks", "sheet": true}));
        }
    }
}

/// A new sheet, filled by `fill` before it is published: it never shows half made (empty output, no buttons).
fn open_sheet(i: &Arc<Inner>, hook: &str, title: &str, message: &str, js_run: Option<RunId>, fill: impl FnOnce(&mut Sheet)) -> u64 {
    let id = {
        let mut st = i.hooks.st.lock().unwrap();
        st.next_sheet += 1;
        let id = st.next_sheet;
        let mut s = Sheet { id, hook: hook.into(), title: title.into(), message: message.into(), state: "running".into(), status: String::new(), tail: OutputTail::default(), buttons: vec![], press: None, pressed: None, js_run };
        fill(&mut s);
        st.sheets.push(s);
        id
    };
    publish(i, true);
    id
}

fn with_sheet(i: &Arc<Inner>, id: u64, f: impl FnOnce(&mut Sheet)) -> bool {
    let found = {
        let mut st = i.hooks.st.lock().unwrap();
        match st.sheets.iter_mut().find(|s| s.id == id) {
            Some(s) => {
                f(s);
                true
            }
            None => false,
        }
    };
    if found {
        publish(i, true);
    }
    found
}

fn close_sheet(i: &Arc<Inner>, id: u64) {
    let gone = {
        let mut st = i.hooks.st.lock().unwrap();
        let n = st.sheets.len();
        let mut out = None;
        st.sheets.retain_mut(|s| {
            if s.id == id {
                out = s.press.take();
                false
            } else {
                true
            }
        });
        if let Some(r) = st.running.as_mut().filter(|r| r.sheet == Some(id)) {
            r.sheet = None;
        }
        (n != st.sheets.len(), out)
    };
    if let (_, Some(tx)) = gone {
        let _ = tx.send(None);
    }
    if gone.0 {
        publish(i, true);
    }
}

/// Show buttons on sheet `id` (`f`) and wait for one (None: the sheet closed). The waiter is registered under
/// the same lock that puts the buttons up, so a press that comes the moment they show (Return on a failed
/// sheet: Retry) reaches it instead of finding no one to tell.
async fn ask(i: &Arc<Inner>, id: u64, f: impl FnOnce(&mut Sheet)) -> Option<String> {
    let rx = {
        let mut st = i.hooks.st.lock().unwrap();
        let s = st.sheets.iter_mut().find(|s| s.id == id)?;
        f(s);
        let (tx, rx) = oneshot::channel();
        s.press = Some(tx);
        rx
    };
    publish(i, true);
    rx.await.ok().flatten()
}

/// Wait for a button of sheet `id` (None: the sheet closed).
async fn wait_press(i: &Arc<Inner>, id: u64) -> Option<String> {
    let rx = {
        let mut st = i.hooks.st.lock().unwrap();
        let s = st.sheets.iter_mut().find(|s| s.id == id)?;
        if let Some(p) = s.pressed.take() {
            return Some(p);
        }
        let (tx, rx) = oneshot::channel();
        s.press = Some(tx);
        rx
    };
    rx.await.ok().flatten()
}

/// Output text → the running job's tail and its sheet.
fn output(i: &Arc<Inner>, sheet: Option<u64>, text: &str) {
    {
        let mut st = i.hooks.st.lock().unwrap();
        if let Some(r) = st.running.as_mut() {
            if sheet.is_none() || r.sheet == sheet {
                r.tail.push(text);
            }
        }
        let sid = sheet.or_else(|| st.running.as_ref().and_then(|r| r.sheet));
        if let Some(s) = sid.and_then(|id| st.sheets.iter_mut().find(|s| s.id == id)) {
            s.tail.push(text);
        }
    }
    publish(i, false);
}

/// `hooks press <key>` (a sheet button, Esc = `esc`, Return = `return`).
pub fn press(i: &Arc<Inner>, key: &str) {
    enum Do {
        Nothing,
        Cancel,
        Tell(oneshot::Sender<Option<String>>, String),
        Keep(u64, String),
        Close(u64),
    }
    let what = {
        let mut st = i.hooks.st.lock().unwrap();
        let running_sheet = st.running.as_ref().and_then(|r| r.sheet);
        let Some(s) = st.sheets.first_mut() else { return };
        let has = |k: &str| s.buttons.iter().any(|b| b.key() == k);
        let k = match key {
            "esc" => ["cancel", "skip", "done", "close"].into_iter().find(|k| has(k)).unwrap_or("close").to_string(),
            "return" => s.buttons.iter().find(|b| b.primary).map(|b| b.key().to_string()).unwrap_or_default(),
            k => k.to_string(),
        };
        if k.is_empty() {
            Do::Nothing
        } else if s.press.is_some() {
            Do::Tell(s.press.take().unwrap(), k)
        } else if k == "cancel" && running_sheet == Some(s.id) {
            Do::Cancel
        } else if s.js_run.is_some() && k != "close" {
            Do::Keep(s.id, k)
        } else if matches!(k.as_str(), "close" | "done" | "skip" | "cancel") {
            Do::Close(s.id)
        } else {
            Do::Nothing
        }
    };
    match what {
        Do::Nothing => {}
        Do::Cancel => cancel_running(i),
        Do::Tell(tx, k) => {
            let _ = tx.send(Some(k));
        }
        Do::Keep(id, k) => {
            with_sheet(i, id, |s| s.pressed = Some(k));
        }
        Do::Close(id) => close_sheet(i, id),
    }
}

fn cancel_running(i: &Arc<Inner>) {
    let (tok, js) = {
        let st = i.hooks.st.lock().unwrap();
        match &st.running {
            Some(r) => (Some(r.cancel.clone()), r.js_run),
            None => (None, None),
        }
    };
    if let Some(t) = tok {
        t.cancel();
    }
    if let (Some(run), Some(rt)) = (js, crate::js::engine(i)) {
        rt.engine().cancel_run(run);
    }
}

/// `hooks show <name>`: the running job's sheet (a toast / no-UI hook), else the last run's output.
pub fn show(i: &Arc<Inner>, name: &str) {
    let Some(h) = spec(i, name) else { return i.toast_pub(format!("no hook `{name}`"), "error") };
    let running = {
        let st = i.hooks.st.lock().unwrap();
        st.running.as_ref().filter(|r| r.name == name).map(|r| (r.sheet, r.tail.clone()))
    };
    match running {
        Some((Some(_), _)) => {}
        Some((None, tail)) => {
            let id = open_sheet(i, name, &h.display_title(), &h.message, None, |s| {
                s.tail = tail;
                s.status = running_status(&h);
                s.buttons = vec![SheetButton::new("cancel", "Cancel", false)];
            });
            if let Some(r) = i.hooks.st.lock().unwrap().running.as_mut() {
                r.sheet = Some(id);
            }
        }
        None => {
            let (tail, last) = {
                let st = i.hooks.st.lock().unwrap();
                (st.outputs.get(name).cloned().unwrap_or_default(), st.log.iter().rev().find(|r| r.hook == name).cloned())
            };
            open_sheet(i, name, &h.display_title(), &h.message, None, |s| {
                s.tail = tail;
                s.state = match last.as_ref().map(|r| r.result) {
                    Some(HookResult::Ok) => "ok".into(),
                    Some(HookResult::Cancelled) => "cancelled".into(),
                    Some(_) => "failed".into(),
                    None => "ok".into(),
                };
                s.status = last.as_ref().map(|r| result_status(r.result, r.code, &h)).unwrap_or_else(|| "Not run yet".into());
                s.buttons = vec![SheetButton::new("close", "Close", true)];
            });
        }
    }
}

fn running_status(h: &HookSpec) -> String {
    match &h.action {
        HookAction::Run(c) => format!("Running {}", c.lines().next().unwrap_or("")),
        HookAction::Js(_) | HookAction::JsFile(_) => "Running script".into(),
        HookAction::Commands => "Running".into(),
    }
}

fn result_status(r: HookResult, code: Option<i32>, h: &HookSpec) -> String {
    match (r, code) {
        (HookResult::Ok, _) => "Done".into(),
        (HookResult::Timeout, _) => format!("Timed out after {}", words(h.timeout)),
        (HookResult::Cancelled, _) => "Cancelled".into(),
        (HookResult::Skipped, _) => "Skipped".into(),
        (HookResult::Failed, Some(c)) if c > 128 && matches!(h.action, HookAction::Run(_)) => format!("Killed by signal {}", c - 128),
        (HookResult::Failed, Some(c)) => format!("Exited with status {c}"),
        (HookResult::Failed, None) => "Failed".into(),
    }
}

/// `90` → `90 s`, `120` → `2 min`, `3600` → `1 h`.
fn words(s: u64) -> String {
    if s >= 3600 && s % 3600 == 0 {
        format!("{} h", s / 3600)
    } else if s >= 60 && s % 60 == 0 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

// ================================================================== running a job

async fn run_job(i: &Arc<Inner>, job: Job) {
    let k = job.key();
    let Some(h) = spec(i, &job.name) else {
        finish(i, &job, &k, None, None);
        return;
    };
    let started = Instant::now();
    let at_ms = now_unix_ms();
    let title = h.display_title();
    tracing::info!(target: "mmux_hooks", hook = %h.name, event = job.event.as_str(), host = job.host.as_deref().unwrap_or(""), manual = job.manual, timeout_s = h.timeout, "hook started");
    i.emit_event(json!({"type": "hooks", "hook": h.name, "event": job.event.as_str(), "host": job.host, "start": true, "manual": job.manual}));
    let sheet = (h.ui == HookUi::Sheet && h.action != HookAction::Commands).then(|| open_sheet(i, &h.name, &title, &h.message, None, |_| {}));
    let toast_key = format!("hook:{}", h.name);
    let mut attempts = 0u32;
    // what announces the end (the sheet closing, the last toast) waits until the run is in the log: whoever
    // sees the run end (a `then` command, the sheet gone, a toast) finds it in `hooks log` / `hooks list`
    let mut end = Ending::default();
    let (result, code) = loop {
        attempts += 1;
        let cancel = CancellationToken::new();
        i.hooks.st.lock().unwrap().running = Some(Running { name: h.name.clone(), cancel: cancel.clone(), js_run: None, sheet, tail: OutputTail::default() });
        if let Some(id) = sheet {
            with_sheet(i, id, |s| {
                s.state = "running".into();
                s.status = running_status(&h);
                s.tail.clear();
                s.buttons = vec![SheetButton::new("cancel", "Cancel", false)];
            });
        }
        if h.ui == HookUi::Toast {
            let t = format!("{title}…");
            let a = ToastAction { label: "Show".into(), id: format!("toast.hook.show:{}", h.name) };
            let k2 = toast_key.clone();
            i.mutate(move |s| _ = s.push_toast_action(t, "info", Some(k2), Some(a)));
        }
        let t_attempt = Instant::now();
        let (result, code) = execute(i, &h, &job, cancel).await;
        tracing::debug!(target: "mmux_hooks", hook = %h.name, attempt = attempts, result = result.as_str(), code = ?code, dur_ms = t_attempt.elapsed().as_millis() as u64, "hook attempt done");
        let sheet_now = {
            let mut st = i.hooks.st.lock().unwrap();
            let r = st.running.take();
            let sheet_now = r.as_ref().and_then(|r| r.sheet);
            st.outputs.insert(h.name.clone(), r.map(|r| r.tail).unwrap_or_default());
            sheet_now
        };
        let status = result_status(result, code, &h);
        i.emit_event(json!({"type": "hooks", "hook": h.name, "attempt": attempts, "result": result.as_str(), "code": code}));
        match result {
            HookResult::Ok => {
                // A passive event notification must not restart credentials.
                // Connect gates and recovery hooks are the auth boundaries.
                if h.blocks == Blocks::Connect || job.event == HookEvent::HostDisconnect {
                    refresh_prepares(i, &job);
                }
                if h.ui == HookUi::Toast {
                    end.toast = Some((format!("✓ {title}"), "info", None));
                }
                if let Some(id) = sheet_now {
                    if h.dismiss == Dismiss::Manual {
                        ask(i, id, |s| {
                            s.state = "ok".into();
                            s.status = status;
                            s.buttons = vec![SheetButton::new("done", "Done", true)];
                        })
                        .await;
                    } else {
                        with_sheet(i, id, |s| {
                            s.state = "ok".into();
                            s.status = status;
                            s.buttons = vec![];
                        });
                        tokio::time::sleep(OK_LINGER).await;
                    }
                    end.close = Some(id);
                }
                break (result, code);
            }
            HookResult::Cancelled | HookResult::Skipped => {
                end.close = sheet_now;
                end.clear_toast = true;
                break (result, code);
            }
            HookResult::Failed | HookResult::Timeout => {
                if let Some(id) = sheet_now.filter(|_| h.dismiss != Dismiss::OnExit) {
                    i.mutate(|s| s.toasts.retain(|t| t.key.as_deref() != Some(toast_key.as_str())));
                    let pressed = ask(i, id, |s| {
                        s.state = "failed".into();
                        s.status = status;
                        s.buttons = vec![SheetButton::new("skip", "Skip", false), SheetButton::new("retry", "Retry", true)];
                    })
                    .await;
                    if pressed.as_deref() == Some("retry") {
                        continue;
                    }
                    end.close = Some(id);
                } else {
                    end.close = sheet_now;
                    let a = ToastAction { label: "Show".into(), id: format!("toast.hook.show:{}", h.name) };
                    end.toast = Some((format!("{title}: {}", status.to_lowercase()), "error", Some(a)));
                }
                break (result, code);
            }
        }
    };
    let rec = RunRecord { hook: h.name.clone(), event: job.event.as_str().into(), host: job.host.clone(), at_ms, duration_ms: started.elapsed().as_millis() as u64, result, code, attempts };
    match rec.result {
        HookResult::Failed | HookResult::Timeout => tracing::warn!(
            target: "mmux_hooks", hook = %rec.hook, event = %rec.event, host = rec.host.as_deref().unwrap_or(""), result = rec.result.as_str(),
            code = ?rec.code, ms = rec.duration_ms, dur_ms = rec.duration_ms, attempts = rec.attempts, "hook ran"
        ),
        _ => tracing::info!(
            target: "mmux_hooks", hook = %rec.hook, event = %rec.event, host = rec.host.as_deref().unwrap_or(""), result = rec.result.as_str(),
            code = ?rec.code, ms = rec.duration_ms, dur_ms = rec.duration_ms, attempts = rec.attempts, "hook ran"
        ),
    }
    record(i, &rec);
    // the run is in the log: now its end shows (sheet closed, toast), then its commands run
    if let Some(id) = end.close {
        close_sheet(i, id);
    }
    if end.clear_toast {
        i.mutate(|s| s.toasts.retain(|t| t.key.as_deref() != Some(toast_key.as_str())));
    }
    if let Some((t, level, a)) = end.toast {
        let k2 = toast_key.clone();
        i.mutate(move |s| _ = s.push_toast_action(t, level, Some(k2), a));
    }
    // after the sheet: its commands (an error in one toasts, like the old [hooks] lists)
    let cmds = if result == HookResult::Ok { &h.then } else if matches!(result, HookResult::Failed | HookResult::Timeout) { &h.on_fail } else { &vec![] };
    run_commands(i, &h.name, cmds);
    finish(i, &job, &k, Some(&h), Some(rec));
}

/// How a run's end shows once it is recorded ([`run_job`]).
#[derive(Default)]
struct Ending {
    close: Option<u64>,
    clear_toast: bool,
    toast: Option<(String, &'static str, Option<ToastAction>)>,
}

/// Append a finished run to the log (`hooks log`, `hooks list`'s `last`).
fn record(i: &Inner, rec: &RunRecord) {
    let mut st = i.hooks.st.lock().unwrap();
    st.log.push_back(rec.clone());
    while st.log.len() > LOG_MAX {
        st.log.pop_front();
    }
}

fn run_commands(i: &Arc<Inner>, name: &str, cmds: &[mmux_model::config::Spanned]) {
    for c in cmds {
        match command::parse_chain(&c.value) {
            Ok(v) => i.apply(Intent::Commands { commands: v }),
            Err(e) => {
                tracing::warn!(target: "mmux_hooks", hook = %name, err = %e.message, "hook command did not parse");
                i.toast_pub(format!("hook {name}: {}", e.message), "error")
            }
        }
    }
}

/// A successful login may have superseded a command or script still waiting
/// for credentials. Restart each affected connector once, keeping its waiters.
fn refresh_prepares(i: &Inner, job: &Job) {
    use mmux_core::connector::{prepare::PrepareCache, Config};

    let hosts: Vec<_> = i.st.lock().unwrap().app.hosts.values()
        .filter(|h| !h.local && matches!(h.state, ConnState::Connecting | ConnState::Reconnecting))
        .filter(|h| job.host.as_ref().is_none_or(|name| name == &h.name))
        .map(|h| h.name.clone())
        .collect();
    if hosts.is_empty() {
        return;
    }
    let Some(text) = i.config_text.lock().unwrap().clone() else { return };
    let Ok(cfg) = Config::parse(&text) else { return };
    let mut keys = BTreeSet::new();
    for name in hosts {
        let connector = cfg.host(&name).connect;
        if let Some(kind @ ("command" | "script")) = cfg.connector(&connector).map(|c| c.kind()) {
            keys.insert(format!("{kind}:{connector}"));
        }
    }
    for key in keys {
        PrepareCache::global().refresh(&key);
    }
}

/// A run is over (recorded by [`record`] already): release the gate, answer waiters.
fn finish(i: &Arc<Inner>, job: &Job, k: &str, h: Option<&HookSpec>, rec: Option<RunRecord>) {
    let (gated, waiters) = {
        let mut st = i.hooks.st.lock().unwrap();
        st.pending.remove(k);
        let gated = st.gates.remove(k).is_some();
        (gated, st.waiters.remove(k).unwrap_or_default())
    };
    if let Some(r) = &rec {
        i.emit_event(json!({"type": "hooks", "hook": r.hook, "event": r.event, "host": r.host, "done": r.result.as_str(), "code": r.code, "ms": r.duration_ms}));
        if gated && r.result != HookResult::Ok {
            if let Some(h) = h {
                let t = format!("{} didn't finish: connecting anyway", h.display_title());
                let a = ToastAction { label: "Retry".into(), id: format!("toast.hook.retry:{}", h.name) };
                let key = format!("hook.gate:{}", h.name);
                i.mutate(move |s| _ = s.push_toast_action(t, "warn", Some(key), Some(a)));
            }
        }
        for w in waiters {
            let _ = w.send(r.clone());
        }
    }
    if gated {
        i.hooks.gate.notify_waiters();
        i.emit_event(json!({"type": "hooks", "gate": "released", "hook": job.name, "host": job.host}));
    }
}

fn shell_cmd(i: &Inner, cmd: &str) -> ShellCmd {
    let mut c = ShellCmd::login(cmd);
    // tests / ui-test: a fixed shell instead of the user's login shell
    if let Some(sh) = std::env::var("MMUX_HOOK_SHELL").ok().filter(|s| !s.is_empty()) {
        c.shell = sh;
    }
    if let Some((sh, cwd)) = i.hooks.st.lock().unwrap().shell.clone() {
        c.shell = sh;
        c.cwd = cwd;
    }
    c
}

async fn execute(i: &Arc<Inner>, h: &HookSpec, job: &Job, cancel: CancellationToken) -> (HookResult, Option<i32>) {
    match &h.action {
        HookAction::Commands => (HookResult::Ok, None),
        HookAction::Run(cmd) => {
            let mut c = shell_cmd(i, cmd);
            c.timeout = (h.timeout > 0).then(|| Duration::from_secs(h.timeout));
            c.env = vec![("MMUX_HOOK".into(), h.name.clone()), ("MMUX_HOOK_EVENT".into(), job.event.as_str().into())];
            if let Some(host) = &job.host {
                c.env.push(("MMUX_HOOK_HOST".into(), host.clone()));
            }
            let w = Arc::downgrade(i);
            let pg = Arc::new(Mutex::new(0));
            let pg2 = pg.clone();
            let r = hookproc::run(
                c,
                cancel,
                |p| {
                    *pg2.lock().unwrap() = p;
                    i.hooks.st.lock().unwrap().pgids.insert(p);
                    i.emit_event(json!({"type": "hooks", "hook": h.name, "pgid": p}));
                },
                move |_, t| {
                    if let Some(i) = w.upgrade() {
                        output(&i, None, t);
                    }
                },
            )
            .await;
            let p = *pg.lock().unwrap();
            i.hooks.st.lock().unwrap().pgids.remove(&p);
            match r {
                Err(e) => {
                    tracing::error!(target: "mmux_hooks", hook = %h.name, err = %e, "hook: could not start the shell");
                    output(i, None, &format!("could not start the shell: {e}\n"));
                    (HookResult::Failed, None)
                }
                Ok(d) => match d.exit {
                    Exit::Code(0) => (HookResult::Ok, Some(0)),
                    Exit::Timeout => (HookResult::Timeout, None),
                    Exit::Cancelled => (HookResult::Cancelled, None),
                    e => (HookResult::Failed, Some(e.code())),
                },
            }
        }
        HookAction::Js(_) | HookAction::JsFile(_) => {
            let script = match &h.action {
                HookAction::Js(s) => Script::Inline(s.clone()),
                HookAction::JsFile(p) => Script::File(p.clone()),
                _ => unreachable!(),
            };
            let ctx = json!({"hook": h.name, "event": job.event.as_str(), "host": job.host, "away_s": job.away_ms / 1000});
            let (run, rx) = crate::js::run_for_hook(i, script, ctx);
            {
                let mut st = i.hooks.st.lock().unwrap();
                st.hook_runs.insert(run, h.name.clone());
                if let Some(r) = st.running.as_mut() {
                    r.js_run = Some(run);
                }
            }
            let limit = (h.timeout > 0).then(|| Duration::from_secs(h.timeout));
            let wait = tokio::task::spawn_blocking(move || rx.recv().ok());
            let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (t2, w) = (timed_out.clone(), Arc::downgrade(i));
            let guard = limit.map(|l| {
                let c = cancel.clone();
                i.rt.spawn(async move {
                    tokio::select! {
                        _ = tokio::time::sleep(l) => {
                            tracing::warn!(target: "mmux_hooks", dur_ms = l.as_millis() as u64, "hook script timed out; cancelling");
                            t2.store(true, Ordering::SeqCst);
                            if let (Some(i), true) = (w.upgrade(), true) {
                                if let Some(rt) = crate::js::engine(&i) { rt.engine().cancel_run(run); }
                            }
                        }
                        _ = c.cancelled() => {}
                    }
                })
            });
            let outcome = wait.await.ok().flatten();
            if let Some(g) = guard {
                g.abort();
            }
            i.hooks.st.lock().unwrap().hook_runs.remove(&run);
            match outcome {
                Some(Outcome::Ok(Value::Bool(false))) => (HookResult::Failed, None),
                Some(Outcome::Ok(_)) => (HookResult::Ok, None),
                Some(Outcome::Cancelled) if timed_out.load(Ordering::SeqCst) => (HookResult::Timeout, None),
                Some(Outcome::Cancelled) => (HookResult::Cancelled, None),
                Some(o) => {
                    tracing::warn!(target: "mmux_hooks", hook = %h.name, err = %o.toast().unwrap_or_default(), "hook script failed");
                    output(i, None, &format!("{}\n", o.toast().unwrap_or_default()));
                    (HookResult::Failed, None)
                }
                None => {
                    tracing::warn!(target: "mmux_hooks", hook = %h.name, "hook script ended without an outcome");
                    (HookResult::Failed, None)
                }
            }
        }
    }
}

// ================================================================== JS: mmux.sh / mmux.ui

/// A JS run a hook started (its toasts are the hook's).
pub fn is_hook_run(i: &Inner, run: RunId) -> bool {
    i.hooks.st.lock().unwrap().hook_runs.contains_key(&run)
}

/// The sheet of the hook that owns JS run `run`, if it has one.
fn hook_sheet_of(i: &Inner, run: RunId) -> Option<u64> {
    let st = i.hooks.st.lock().unwrap();
    st.running.as_ref().filter(|r| r.js_run == Some(run)).and_then(|r| r.sheet)
}

/// `console.*` of a hook's run → its sheet.
pub fn console(i: &Arc<Inner>, run: RunId, text: &str) -> bool {
    if !is_hook_run(i, run) {
        return false;
    }
    output(i, None, &format!("{text}\n"));
    true
}

/// `mmux.sh.run`: the login shell, streamed to `progress`; killed when `run` ends.
pub fn sh_run(i: &Arc<Inner>, run: RunId, cmd: String, timeout_ms: u64, progress: Option<mmux_js::Progress>, reply: mmux_js::Reply) {
    let mut c = shell_cmd(i, &cmd);
    c.timeout = (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms));
    c.env.push(("MMUX_JS".into(), "1".into()));
    let tok = CancellationToken::new();
    i.hooks.st.lock().unwrap().js_procs.entry(run).or_default().push(tok.clone());
    let sheet = hook_sheet_of(i, run);
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let Some(i) = w.upgrade() else { return };
        let pg = Arc::new(Mutex::new(0));
        let pg2 = pg.clone();
        let w2 = Arc::downgrade(&i);
        let r = hookproc::run(
            c,
            tok,
            |p| {
                *pg2.lock().unwrap() = p;
                i.hooks.st.lock().unwrap().pgids.insert(p);
            },
            move |_, t| {
                if let Some(p) = &progress {
                    p.send(json!(t));
                }
                if let (Some(id), Some(i)) = (sheet, w2.upgrade()) {
                    output(&i, Some(id), t);
                }
            },
        )
        .await;
        let p = *pg.lock().unwrap();
        i.hooks.st.lock().unwrap().pgids.remove(&p);
        match r {
            Ok(d) => reply.send(Ok(json!({"code": d.exit.code(), "ok": d.exit.ok(), "stdout": d.stdout, "stderr": d.stderr, "timed_out": d.exit == Exit::Timeout}))),
            Err(e) => reply.send(Err(mmux_js::HostError::new(mmux_js::code::INTERNAL, format!("could not start the shell: {e}")))),
        }
    });
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn buttons_of(v: &Value) -> Option<Vec<SheetButton>> {
    let a = v.get("buttons")?.as_array()?;
    Some(
        a.iter()
            .enumerate()
            .filter_map(|(n, b)| match b {
                Value::String(l) => Some(SheetButton::new(&key_of(l, n), l, false)),
                Value::Object(_) => {
                    let label = str_of(b, "label")?;
                    let id = str_of(b, "id").unwrap_or_else(|| key_of(&label, n));
                    Some(SheetButton::new(&key_of(&id, n), &label, b.get("primary").and_then(Value::as_bool).unwrap_or(false)))
                }
                _ => None,
            })
            .collect(),
    )
}

fn key_of(label: &str, n: usize) -> String {
    let s = mh::slug(label);
    if s.is_empty() {
        format!("b{n}")
    } else {
        s
    }
}

fn apply_opts(s: &mut Sheet, o: &Value) {
    if let Some(t) = str_of(o, "title") {
        s.title = t;
    }
    if let Some(m) = str_of(o, "message") {
        s.message = m;
    }
    if let Some(st) = str_of(o, "state").filter(|x| matches!(x.as_str(), "running" | "ok" | "failed" | "cancelled")) {
        s.state = st;
    }
    if let Some(st) = str_of(o, "status") {
        s.status = st;
    }
    if let Some(b) = buttons_of(o) {
        s.buttons = b;
    }
}

/// `mmux.ui.sheet(opts)` → the sheet id. A hook's run with a sheet gets that sheet.
pub fn ui_sheet(i: &Arc<Inner>, run: RunId, opts: &Value) -> u64 {
    if let Some(id) = hook_sheet_of(i, run) {
        with_sheet(i, id, |s| apply_opts(s, opts));
        return id;
    }
    open_sheet(i, "js", "", "", Some(run), |s| {
        s.buttons = vec![SheetButton::new("close", "Close", false)];
        apply_opts(s, opts);
    })
}

/// `handle.update / output / close`.
pub fn ui_sheet_op(i: &Arc<Inner>, id: u64, op: &str, opts: &Value) -> Result<(), String> {
    match op {
        "update" => {
            with_sheet(i, id, |s| apply_opts(s, opts));
        }
        "output" => output(i, Some(id), &str_of(opts, "text").unwrap_or_default()),
        "close" => close_sheet(i, id),
        o => return Err(format!("sheet: unknown op `{o}`")),
    }
    Ok(())
}

/// `handle.wait()`.
pub fn ui_sheet_wait(i: &Arc<Inner>, id: u64, reply: mmux_js::Reply) {
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let Some(i) = w.upgrade() else { return };
        let b = wait_press(&i, id).await;
        reply.send(Ok(b.map(Value::String).unwrap_or(Value::Null)));
    });
}

/// A JS run ended: its `mmux.sh.run` processes stop, its own sheets close.
pub fn js_finished(i: &Arc<Inner>, run: RunId) {
    let (toks, sheets) = {
        let mut st = i.hooks.st.lock().unwrap();
        let toks = st.js_procs.remove(&run).unwrap_or_default();
        let sheets: Vec<u64> = st.sheets.iter().filter(|s| s.js_run == Some(run)).map(|s| s.id).collect();
        (toks, sheets)
    };
    for t in toks {
        t.cancel();
    }
    for id in sheets {
        close_sheet(i, id);
    }
}

// ================================================================== ctl, quit, tests

/// ctl `hooks {op: list|log|run, name}`.
pub async fn ctl(i: &Arc<Inner>, a: &Value) -> Result<Value, String> {
    match a.get("op").and_then(Value::as_str).unwrap_or("list") {
        "list" => {
            let st = i.hooks.st.lock().unwrap();
            let running = st.running.as_ref().map(|r| r.name.clone());
            Ok(json!(specs(i)
                .iter()
                .map(|h| json!({
                    "name": h.name, "on": h.on, "title": h.title, "action": h.action.kind(), "ui": h.ui, "dismiss": h.dismiss,
                    "blocks": h.blocks, "idle_after": h.idle_after, "timeout": h.timeout, "when": h.when.as_ref().map(|w| w.value.clone()),
                    "loc": h.loc.to_string(), "running": running.as_deref() == Some(h.name.as_str()),
                    "last": st.log.iter().rev().find(|r| r.hook == h.name),
                }))
                .collect::<Vec<_>>()))
        }
        "log" => Ok(json!(i.hooks.st.lock().unwrap().log.iter().cloned().collect::<Vec<_>>())),
        "run" => {
            let name = a.get("name").and_then(Value::as_str).ok_or("hooks run: name")?;
            let (tx, rx) = oneshot::channel();
            run_now(i, name, Some(tx))?;
            if a.get("wait").and_then(Value::as_bool) == Some(false) {
                return Ok(json!({"queued": true}));
            }
            let wait_s = a.get("wait_s").and_then(Value::as_u64).unwrap_or(3600);
            match tokio::time::timeout(Duration::from_secs(wait_s), rx).await {
                Ok(Ok(r)) => Ok(json!(r)),
                Ok(Err(_)) => Err("the app dropped the run".into()),
                Err(_) => Ok(json!({"running": true})),
            }
        }
        o => Err(format!("hooks: unknown op `{o}` (list | log | run)")),
    }
}

/// `Effect::Hooks`.
pub fn handle(i: &Arc<Inner>, cmd: HooksCmd) {
    match cmd {
        HooksCmd::Run(n) => {
            if let Err(e) = run_now(i, &n, None) {
                i.toast_pub(e, "error");
            }
        }
        HooksCmd::Press(k) => press(i, &k),
        HooksCmd::Show(n) => show(i, &n),
    }
}

/// Quit: every hook / `mmux.sh.run` process group is killed; queued jobs are dropped.
pub fn shutdown(i: &Inner) {
    let mut st = i.hooks.st.lock().unwrap();
    st.queue.clear();
    if let Some(r) = &st.running {
        r.cancel.cancel();
    }
    for t in st.js_procs.values().flatten() {
        t.cancel();
    }
    for p in std::mem::take(&mut st.pgids) {
        hookproc::kill_group(p, libc::SIGKILL);
    }
    drop(st);
    i.hooks.gate.notify_waiters();
}

/// Tests: run every command with this shell and cwd (never the user's login shell / home).
pub fn set_shell(core: &crate::Core, shell: &str, cwd: &std::path::Path) {
    core.inner.hooks.st.lock().unwrap().shell = Some((shell.to_string(), cwd.to_path_buf()));
}

/// Tests: the live hook process groups.
pub fn live_pgids(core: &crate::Core) -> Vec<i32> {
    core.inner.hooks.st.lock().unwrap().pgids.iter().copied().collect()
}
