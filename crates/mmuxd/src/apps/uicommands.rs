//! `ui.commands.run` on the UI node (harness/apps/CONTRACTS.md §19.3; bead f63).
//!
//! ```text
//!  service ── ui.commands.run{commands, context?} ──► app socket (grant ui.commands, method table)
//!  service on A ── remote.call{node: mac, method: ui.commands.run} ──► mmux.call ──► mac (§18)
//!                                                                       └► same handler, caller A
//!  mac's mmuxd, run():
//!     1. grants = the app's grants on THIS node (signed Consent, not revoked)
//!     2. mmux_fleet::commands::check: grant / allowlist (ui.commands:<verb>) / FORBIDDEN / other
//!        apps' commands ─► PermissionDenied (grant_missing | denied), the UI never sees it
//!     3. signal mmux.ui.commands.run {id, app, role, node, commands, context} to this node's
//!        bus.listen clients only (dispatch_local: hops 0, app "", from = this node; never on
//!        the bus) ─► nobody listening ─► NotFound no_ui
//!  the UI (mmux-ffi app_commands.rs, a local bus.listen client): checks again on the parsed
//!     commands, runs them, request mmux.ui.commands.done {id, ok, results | refused} to this node
//!  DoneSink (non-app, from this node only) ─► the waiting run ─► {ok, results} to the service
//! ```
//!
//! Command text is never logged above trace.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use async_trait::async_trait;
use mmux_fleet::commands::{self as fc, RunParams, UiDone, UiRun};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::fleet_error,
    relay::{BusKind, BusMsg},
    value::Value,
};
use serde_json::{json, Value as Json};
use tokio::sync::oneshot;

use super::appsock::{self, AppIdent};
use crate::{bus::BusSink, daemon::Daemon};

/// The bus sink source of [`DoneSink`].
pub const SINK_SOURCE: &str = "uicommands";
/// How long a run waits for the UI.
pub const UI_TIMEOUT: Duration = Duration::from_secs(20);

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

type Waiters = Mutex<HashMap<String, oneshot::Sender<UiDone>>>;
/// Per daemon (tests run several in one process).
type ByDaemon = Mutex<Vec<(Weak<Daemon>, Arc<Waiters>)>>;

fn registry() -> &'static ByDaemon {
    static R: std::sync::OnceLock<ByDaemon> = std::sync::OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// `d`'s runs waiting for the UI.
fn waiters(d: &Arc<Daemon>) -> Arc<Waiters> {
    let mut r = registry().lock().unwrap();
    r.retain(|(w, _)| w.strong_count() > 0);
    if let Some((_, s)) = r.iter().find(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(d))) {
        return s.clone();
    }
    let s = Arc::new(Waiters::default());
    r.push((Arc::downgrade(d), s.clone()));
    s
}

/// Register the done sink. `[apps] enabled = false`: nothing.
pub fn serve(d: &Arc<Daemon>) {
    if !d.apps.enabled() {
        return;
    }
    d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(DoneSink { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
}

/// `ui.commands.run` for `ident` (local instance, or a remote caller via `mmux.call`).
pub async fn run(d: &Arc<Daemon>, ident: &AppIdent, p: Json) -> Result<Json, RpcError> {
    let params: RunParams = serde_json::from_value(p).map_err(|e| rpc(ErrorCode::InvalidParams, format!("ui.commands.run {{commands: string | [string], context?}}: {e}")))?;
    let grants = appsock::current_grants(d, ident);
    if let Err(r) = fc::check(&ident.app, &grants, &params.commands) {
        tracing::info!(app = %ident.app, from = %ident.node, reason = %r.reason, "ui.commands.run refused");
        if r.reason == "invalid" {
            return Err(rpc(ErrorCode::InvalidParams, r.message));
        }
        return Err(fleet_error(ErrorCode::PermissionDenied, &r.reason, r.message));
    }
    let node = d.bus.node();
    let id = ulid::Ulid::new().to_string();
    let run = UiRun { id: id.clone(), app: ident.app.clone(), role: ident.role.clone(), node: ident.node.clone(), commands: params.commands, context: params.context };
    let (tx, rx) = oneshot::channel();
    let w = waiters(d);
    w.lock().unwrap().insert(id.clone(), tx);
    let msg = BusMsg {
        id: id.clone(),
        topic: fc::RUN_TOPIC.to_owned(),
        kind: BusKind::Signal,
        from: node.clone(),
        to: Some(node.clone()),
        data: json_to_mp(&serde_json::to_value(&run).unwrap_or(Json::Null)),
        sent_ms: crate::now_ms(),
        ..Default::default() // app "" and hops 0: the UI accepts only this daemon's own runs
    };
    let listeners = d.bus.dispatch_local(msg);
    if listeners == 0 {
        w.lock().unwrap().remove(&id);
        return Err(fleet_error(ErrorCode::NotFound, fc::NO_UI, format!("no mmux UI is attached to {node}: open the mmux app there")));
    }
    tracing::trace!(app = %ident.app, %id, commands = ?run.commands, "ui.commands.run → UI");
    let r = tokio::time::timeout(UI_TIMEOUT, rx).await;
    w.lock().unwrap().remove(&id);
    let done = match r {
        Ok(Ok(done)) => done,
        Ok(Err(_)) => return Err(rpc(ErrorCode::Internal, "ui.commands.run: cancelled")),
        Err(_) => return Err(rpc(ErrorCode::Timeout, format!("the UI on {node} did not answer within {} s", UI_TIMEOUT.as_secs()))),
    };
    if let Some(r) = done.refused {
        return Err(fleet_error(ErrorCode::PermissionDenied, &r.reason, r.message));
    }
    Ok(json!({"ok": done.ok, "results": done.results, "node": node}))
}

/// Completes runs: [`fc::DONE_TOPIC`] requests from a non-app client on this node.
struct DoneSink {
    daemon: Weak<Daemon>,
}

#[async_trait]
impl BusSink for DoneSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { vec![fc::DONE_TOPIC.to_owned()] }

    /// Only a local, non-app client (the UI's own connection): never an app instance, never
    /// another node.
    fn accepts(&self, msg: &BusMsg) -> bool {
        let node = self.daemon.upgrade().map(|d| d.bus.node()).unwrap_or_default();
        msg.app.is_empty() && !node.is_empty() && msg.from == node
    }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
        let done: UiDone = serde_json::from_value(mp_to_json(&msg.data)).map_err(|e| rpc(ErrorCode::InvalidParams, format!("{}: {e}", fc::DONE_TOPIC)))?;
        let tx = waiters(&d).lock().unwrap().remove(&done.id);
        match tx {
            Some(tx) => {
                let _ = tx.send(done);
                Ok(Value::Nil)
            }
            None => Err(rpc(ErrorCode::NotFound, format!("no run {} is waiting (late or unknown)", done.id))),
        }
    }
}
