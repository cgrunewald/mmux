//! f45 control sink (harness/apps/CONTRACTS.md §7.2 topics, §6.7, §13): the
//! daemon's management methods as `mmux.*` bus requests, so a machine the
//! control node reaches only through a hub (`BusLink`, `topics::for_method`)
//! can be applied, watched and restarted like a directly linked one.
//!
//! ```text
//!  controller BusLink ── mmux.app.status ──► hub ──► bus.deliver ──► ControlSink
//!      caller check: msg.app == "" and from = roster control node
//!      (mmux.fleet.identity: any roster node)          │
//!                                                      ▼
//!      Daemon::apps_call(Call "app.status", data) ── the same handler as the local method
//! ```
//!
//! | topic | local method → handler |
//! | --- | --- |
//! | `mmux.app.status` | `app.status` → `Apps::call` AppStatus (supervisor + queues) |
//! | `mmux.app.logs` | `app.logs` → `Apps::call` AppLogs (supervisor log ring) |
//! | `mmux.app.restart` | `app.restart` → `Apps::call` AppRestart |
//! | `mmux.app.start` | `app.start` → `Apps::call` AppStart (un-hold + reconcile) |
//! | `mmux.app.stop` | `app.stop` → `Apps::call` AppStop (hold + stop) |
//! | `mmux.app.run` | `app.run` → `Apps::call` AppRun → `Jobs::fire_now` (a scheduled job, now) |
//! | `mmux.app.job_runs` | `app.job_runs` → `Apps::call` AppJobRuns → `Jobs::history` (durable run history) |
//! | `mmux.net.status` | `net.status` → `Apps::call` NetStatus → `Net::status` |
//! | `mmux.net.path` | `net.path` → `Apps::call` NetPath → `Net::path` |
//! | `mmux.fleet.identity` | `fleet.identity` → `Apps::call` Identity → `FleetDocs::identity` |
//! | `mmux.logs.read` | `logs.read` → [`crate::logs`] (this node's log files, cursor paging; docs/logging.md §8) |
//! | `mmux.logs.level` | `logs.level` → [`crate::logs`] (this daemon's log filter, live) |
//! | `mmux.logs.bundle` | `logs.bundle` → [`crate::logs`] (a bug-report .tar.gz, fetched in chunks) |
//!
//! Not served, by design: `mmux.fleet.enroll`. Pinning a fleet key over the
//! bus would be trust on first use by whoever reaches the hub first;
//! enrollment stays local or on a direct link. A request for it finds no
//! handler and fails closed.

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, topics},
    methods::Call,
    relay::BusMsg,
    value::Value,
};

use crate::{
    bus::BusSink,
    daemon::{rpc, Daemon},
    outq::ConnOut,
    server::ConnCtx,
};

/// The bus sink source this sink is registered under.
pub const SINK_SOURCE: &str = "control";

/// The topics served: exactly these, never `mmux.fleet.enroll`.
pub const SINK_TOPICS: [&str; 13] = [topics::APP_STATUS, topics::APP_LOGS, topics::APP_RESTART, topics::APP_START, topics::APP_STOP, topics::APP_RUN, topics::APP_JOB_RUNS, topics::NET_STATUS, topics::NET_PATH, topics::FLEET_IDENTITY, topics::LOGS_READ, topics::LOGS_LEVEL, topics::LOGS_BUNDLE];

/// Serves [`SINK_TOPICS`] for the roster's control node.
struct ControlSink {
    daemon: Weak<Daemon>,
    /// The connection the delegated calls run on (no local peer, not a plugin).
    conn: OnceLock<Arc<ConnCtx>>,
}

/// Register the control sink on `d`'s bus (source [`SINK_SOURCE`]).
/// `[apps] enabled = false`: nothing (as an old daemon, no handler).
pub fn serve(d: &Arc<Daemon>) {
    if !d.apps.enabled() {
        return;
    }
    d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(ControlSink { daemon: Arc::downgrade(d), conn: OnceLock::new() }) as Arc<dyn BusSink>]);
}

/// May `msg` call its topic? App messages never; `mmux.fleet.identity` for
/// any roster node (public keys and the node name only); the rest for the
/// roster's control node ([`super::bundles::is_control`]; no roster: `mac`).
fn check(d: &Daemon, msg: &BusMsg) -> Result<(), RpcError> {
    let deny = |why: String| {
        tracing::info!(req = %msg.id, peer = %msg.from, topic = %msg.topic, why = %why, "control topic refused");
        Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{}: {why}", msg.topic)))
    };
    if !msg.app.is_empty() {
        return deny(format!("apps may not call daemon control methods (app {} on {})", msg.app, msg.from));
    }
    let roster = d.apps.fleetdocs.roster().map(|(_, r)| r);
    if super::bundles::is_control(roster.as_ref(), &msg.from) {
        return Ok(());
    }
    if msg.topic == topics::FLEET_IDENTITY && roster.as_ref().is_some_and(|r| r.machines.contains_key(&msg.from)) {
        return Ok(());
    }
    deny(format!("only the fleet's control node may call it (from {:?})", msg.from))
}

#[async_trait]
impl BusSink for ControlSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { SINK_TOPICS.map(str::to_owned).to_vec() }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::Internal, "daemon is shutting down"))?;
        if !SINK_TOPICS.contains(&msg.topic.as_str()) {
            return Err(rpc(ErrorCode::UnknownMethod, format!("{} is not a control topic", msg.topic)));
        }
        check(&d, msg)?;
        let method = msg.topic.strip_prefix(topics::NAMESPACE).and_then(|m| m.strip_prefix('.')).unwrap_or_default();
        // BusLink sends `{}` for methods without params; a bare request may carry nil
        let params = if matches!(msg.data, Value::Nil) { Value::Map(Vec::new()) } else { msg.data.clone() };
        let conn = self
            .conn
            .get_or_init(|| {
                let id = d.next_conn_id();
                Arc::new(ConnCtx::new(id, Arc::new(ConnOut::new(id).0), false))
            })
            .clone();
        // the local method's own path: decode, [apps] gate, Apps::call
        d.apps_call(&conn, &Call::Unknown { method: method.to_owned(), params }).await.unwrap_or_else(|| Err(rpc(ErrorCode::Internal, format!("{method} is not a fleet method"))))
    }
}
