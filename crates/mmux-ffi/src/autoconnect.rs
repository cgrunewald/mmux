//! R-AUTOCONNECT (app side, live mode): the login environment for connector
//! processes, and automatic retries of offline hosts.
//!
//! ```text
//! startup ─ spawn_blocking: $SHELL -l -c 'env -0' (≤ 3 s) ─► start_live (connect hosts)
//! host Failed / Disconnected ─► eligible? ─ yes ─► AutoRetry.failed  ─► row "retrying in 1m"
//!                                         └ no  ─► row "click to connect" (auto_connect = false)
//! driver: due hosts ─► connect with an *auto* UI (no sheet; a prompt / OAuth /
//!         interactive step = "needs you": stop retrying, row "signed out")
//! `system wake|network` (Swift: NSWorkspace didWake, NWPathMonitor) ─► AutoRetry.nudge
//! ```
//!
//! Eligible: live mode, `auto_connect` on for the host, its connector has no
//! interactive `before` step, and the last auto attempt didn't need the user.
//! A host whose connect sheet waits for input is skipped at fire time.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mmux_core::conn::autoretry::{retry_label, AutoRetry};
use mmux_core::connector::{Config, ConnectorConfig};
use mmux_model::store::{ConnState, Intent};
use serde_json::json;
use tokio::sync::Notify;

use crate::core::{host_id_for, Inner};

/// Row note for a host that is not connected automatically.
/// Row note of a host whose automatic attempt needed the user (password, OTP).
pub const SIGN_IN: &str = "Sign in";
pub const CLICK_TO_CONNECT: &str = "click to connect";

#[derive(Default)]
pub struct Auto {
    pub sched: Mutex<AutoRetry>,
    pub wake: Arc<Notify>,
    /// Hosts whose last automatic attempt needed the user (prompt, OAuth,
    /// interactive step): not retried until the user connects them.
    pub needs_user: Mutex<HashSet<String>>,
    pub started: AtomicBool,
}

/// Login env capture at Live startup (`MMUX_LOGIN_ENV=0` skips it), then `then`.
/// Runs off the calling thread; never blocks launch longer than the timeout.
pub fn capture_then(i: &Arc<Inner>, then: impl FnOnce(&Arc<Inner>) + Send + 'static) {
    let skip = std::env::var("MMUX_LOGIN_ENV").is_ok_and(|v| v == "0");
    let w = Arc::downgrade(i);
    i.spawn(async move {
        if !skip {
            let t0 = Instant::now();
            let r = tokio::task::spawn_blocking(|| {
                mmux_core::connector::process::capture_login_env(mmux_core::connector::process::LOGIN_ENV_TIMEOUT)
            })
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
            let ms = t0.elapsed().as_millis() as u64;
            let shell = mmux_core::connector::process::login_shell();
            let Some(i) = w.upgrade() else { return };
            match r {
                Ok(n) => i.emit_event(json!({"type": "login_env", "ok": true, "shell": shell, "vars": n, "ms": ms})),
                Err(e) => {
                    // keep the process env; connectors still run (mmux-core logged the failure)
                    tracing::info!(err = %e, dur_ms = ms, "login env not captured; using the app's environment");
                    i.emit_event(json!({"type": "login_env", "ok": false, "shell": shell, "error": e.to_string(), "ms": ms}));
                }
            }
        }
        if let Some(i) = w.upgrade() {
            then(&i);
        }
    });
}

fn config(i: &Inner) -> Config {
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    Config::parse(&text).unwrap_or_default()
}

/// The host's connector asks the user on every connect (interactive `before` step).
pub fn interactive(cfg: &Config, name: &str) -> bool {
    let h = cfg.host(name);
    matches!(cfg.connector(&h.connect), Some(ConnectorConfig::Command { before, .. }) if before.iter().any(|b| b.interactive))
}

/// `auto_connect` for a host (the local machine always connects).
pub fn auto_connect(i: &Inner, name: &str, local: bool) -> bool {
    local || i.st.lock().unwrap().app.host_auto_connect(name)
}

fn eligible(i: &Inner, name: &str, local: bool) -> bool {
    !i.down.load(Ordering::SeqCst)
        && i.fixture.lock().unwrap().is_none()
        && auto_connect(i, name, local)
        && !interactive(&config(i), name)
        && !i.auto.needs_user.lock().unwrap().contains(name)
}

/// A connector's sheet is waiting for the user on this host.
fn sheet_waiting(i: &Inner, name: &str) -> bool {
    let id = host_id_for(name);
    i.prompts.lock().unwrap().contains_key(&id)
        || i.st
            .lock()
            .unwrap()
            .app
            .connect
            .as_ref()
            .is_some_and(|c| c.host_id == id && c.prompt.is_some())
}

fn set_note(i: &Arc<Inner>, name: &str, label: Option<String>) {
    let id = host_id_for(name);
    let cur = i.st.lock().unwrap().app.host_retry.get(&id).cloned();
    if cur != label {
        i.apply(Intent::HostRetry { host_id: id, label });
    }
}

/// A local setup error cannot be fixed by retrying the connection.
pub fn setup_error(i: &Arc<Inner>, name: &str, label: &str) {
    i.auto.sched.lock().unwrap().forget(name);
    set_note(i, name, Some(label.into()));
}

/// Every live host state change goes through here.
pub fn on_state(i: &Arc<Inner>, name: &str, local: bool, state: ConnState) {
    if i.down.load(Ordering::SeqCst) {
        return;
    }
    match state {
        ConnState::Connected => {
            i.auto.sched.lock().unwrap().connected(name);
            i.auto.needs_user.lock().unwrap().remove(name);
            set_note(i, name, None);
        }
        ConnState::Failed | ConnState::Disconnected => {
            if eligible(i, name, local) {
                tracing::debug!(host = %name, ?state, "autoconnect: scheduling a retry");
                i.auto.sched.lock().unwrap().failed(name, Instant::now());
                refresh_note(i, name);
                i.auto.wake.notify_one();
            } else {
                i.auto.sched.lock().unwrap().forget(name);
                let note = if !auto_connect(i, name, local) {
                    Some(CLICK_TO_CONNECT.to_string())
                } else if i.auto.needs_user.lock().unwrap().contains(name) {
                    // R-SSHPASS: e.g. a password host with nothing remembered; a click prompts
                    Some(SIGN_IN.to_string())
                } else {
                    None
                };
                set_note(i, name, note);
            }
        }
        ConnState::Connecting | ConnState::Reconnecting => {}
    }
}

/// The user connects a host by hand: it may need them again (prompts allowed).
pub fn user_connect(i: &Inner, name: &str) {
    i.auto.needs_user.lock().unwrap().remove(name);
}

/// An automatic attempt needed the user: stop retrying until they connect it.
pub fn needs_user(i: &Arc<Inner>, name: &str) {
    tracing::info!(host = %name, "autoconnect: attempt needed the user; not retrying until a manual connect");
    i.auto.needs_user.lock().unwrap().insert(name.to_string());
    i.auto.sched.lock().unwrap().forget(name);
    i.emit_event(json!({"type": "autoconnect", "host": name, "skip": "needs_user"}));
}

/// `system wake|network`: retry scheduled hosts now (each at most once per gap).
pub fn nudge(i: &Arc<Inner>, event: &str) {
    let n = i.auto.sched.lock().unwrap().nudge(Instant::now());
    tracing::debug!(event = %event, hosts = n, "autoconnect: nudged");
    i.emit_event(json!({"type": "autoconnect", "nudge": event, "hosts": n}));
    i.auto.wake.notify_one();
}

fn refresh_note(i: &Arc<Inner>, name: &str) {
    let left = i.auto.sched.lock().unwrap().retry_in(name, Instant::now());
    set_note(i, name, Some(retry_label(left)));
}

fn cadence(i: &Inner) -> (Duration, Duration) {
    let s = i.st.lock().unwrap();
    let u = &s.app.active.config.ui;
    (
        Duration::from_secs(u.auto_connect_retry),
        Duration::from_secs(u.auto_connect_max),
    )
}

/// The retry driver (one per core, live mode).
pub fn start(i: &Arc<Inner>) {
    if i.auto.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let (b, c) = cadence(i);
    i.auto.sched.lock().unwrap().set_cadence(b, c);
    let w = Arc::downgrade(i);
    i.spawn(async move {
        loop {
            let Some(i) = w.upgrade() else { return };
            if i.down.load(Ordering::SeqCst) {
                return;
            }
            let (b, c) = cadence(&i);
            let now = Instant::now();
            let due = {
                let mut s = i.auto.sched.lock().unwrap();
                s.set_cadence(b, c);
                s.take_due(now, |h| sheet_waiting(&i, h))
            };
            for h in &due {
                if eligible(&i, h, h == &crate::hosts::local_name()) {
                    set_note(&i, h, Some(retry_label(None)));
                    let attempt = i.auto.sched.lock().unwrap().attempts.get(h).copied().unwrap_or(0);
                    tracing::info!(host = %h, attempt, "autoconnect: retrying");
                    i.emit_event(json!({"type": "autoconnect", "host": h, "attempt": attempt}));
                    if let Err(e) = crate::hosts::connect_auto(&i, h) {
                        tracing::warn!(host = %h, err = %e, "autoconnect: retry could not start");
                        i.emit_event(json!({"type": "autoconnect", "host": h, "error": e}));
                        i.auto.sched.lock().unwrap().failed(h, Instant::now());
                    }
                } else {
                    i.auto.sched.lock().unwrap().forget(h);
                }
            }
            // quiet row notes: they only change at the label's own granularity
            let tracked: Vec<String> = i.auto.sched.lock().unwrap().hosts().map(str::to_string).collect();
            for h in &tracked {
                if i.auto.sched.lock().unwrap().retry_in(h, Instant::now()).is_some() {
                    refresh_note(&i, h);
                }
            }
            let next = i.auto.sched.lock().unwrap().next_due();
            let sleep = match next {
                Some(t) => t.saturating_duration_since(Instant::now()).min(Duration::from_secs(5)),
                None => Duration::from_secs(3600),
            };
            let wake = i.auto.wake.clone();
            drop(i);
            tokio::select! {
                _ = tokio::time::sleep(sleep) => {}
                _ = wake.notified() => {}
            }
        }
    });
}
