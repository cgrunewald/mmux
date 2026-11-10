//! Remote calls (harness/apps/CONTRACTS.md §18; bead f55): every app-socket
//! method that acts on machine state runs on any node. One wire: a bus request
//! `mmux.call` to `<node>`; one table: [`appsock::method_meta`]; one handler:
//! the app socket's own (`appsock::handle`) with the caller's identity.
//!
//! ```text
//!  service on A ── remote.call{node: B, method, params} ──► A's daemon (this file, caller side)
//!     publish_app as {app, role} ── mmux.call{op: call, method, params, role} ──► hub(s) ──► B
//!       hubs: signature, then the built-in "role:<app>/* -> node:<b> topic:mmux.call"
//!             (the app holds a grant or a role on B; mmux_fleet talk.rs)
//!  B's daemon: RemoteSink (to == B only)
//!     1. signed by `from`'s roster key, app message, caller role placed on `from`
//!     2. method_meta(method): unknown → NotFound unknown_method · local_only → PermissionDenied local_only
//!     3. Consent.grants[B] (not revoked) ∋ the method's grant, else PermissionDenied
//!        grant_missing_on_target (grant-free methods: the app has a role placed on B)
//!     4. appsock::handle(caller sink {app, role, node: A}) ──► {ok: <the local result>}
//!        stream methods (app.logs{follow}) ──► a subscription on B ──► {sub}
//!  A: {sub} ──► one-shot unix socket (0600) for the service; a pump pulls
//!     mmux.call{op: next, sub, after} (≤ NEXT_WAIT_MS each), writes NDJSON in order;
//!     the service closes → op: close; B ends → EOF to the service.
//! ```
//!
//! Errors at A: B's errors come back as they are. A's own mapping: `RelayDown`
//! / no route → `RelayDown` reason `unreachable`; no reply in time → `Timeout`
//! reason `unreachable`; "no handler for mmux.call"
//! (a daemon without this sink) → `UnknownMethod` reason `old_daemon`. A
//! never decides for B: it routes, B authorizes.
//!
//! Deviation from §18.2 (subscriptions "carried as §7.5 streams"): relay
//! streams (f24) are role-targeted and single-hub; a subscription must reach
//! one node's instance across gateways, so it is pulled in ordered batches over
//! `mmux.call` and handed to the service as a one-shot socket like a §7.5 stream.
//! Event payloads (log text) are never logged.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_fleet::{consent::grants_for, msgsig::verify_msg, Placement};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, reason_of, InstanceState, ROLE_PREFIX},
    relay::{BusKind, BusMsg, BusPublishParams, MAX_BUS_DATA},
    value::Value,
};
use serde_json::{json, Value as Json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
    sync::{mpsc, watch},
};

use super::appsock::{self, AppIdent, AppSink, MethodMeta};
use crate::{
    bus::{AppOrigin, BusSink},
    daemon::Daemon,
};

/// The bus topic of a remote call (§18.2).
pub const TOPIC: &str = "mmux.call";
/// The bus sink source this sink is registered under.
pub const SINK_SOURCE: &str = "remotecall";

/// §18.3 reasons (`data.reason`) beyond §13.
pub mod reasons {
    /// The app lacks the method's grant on the target node (checked there).
    pub const GRANT_MISSING_ON_TARGET: &str = "grant_missing_on_target";
    /// The target does not know the method.
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    /// The method only runs on the caller's own node.
    pub const LOCAL_ONLY: &str = "local_only";
    /// The target could not be reached (link / hub down, no route).
    pub const UNREACHABLE: &str = "unreachable";
    /// The target's daemon has no `mmux.call` sink (§14).
    pub const OLD_DAEMON: &str = mmux_proto::fleet::reason::OLD_DAEMON;
}

/// `remote.call` without `timeout_ms`.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// The longest `remote.call` timeout.
pub const MAX_TIMEOUT_MS: u64 = 3_600_000 + 10_000;
/// How long B holds one `next` with nothing to send.
pub const NEXT_WAIT_MS: u64 = 5_000;
/// A subscription nobody pulled for this long is dropped on B.
pub const SUB_IDLE: Duration = Duration::from_secs(30);
/// Events buffered per subscription on B; more → the subscription ends (`lagged`).
pub const MAX_BUFFERED: usize = 1024;
/// Live subscriptions per daemon (served here).
pub const MAX_SUBS: usize = 256;
/// Event bytes (JSON) per `next` reply.
const MAX_BATCH_BYTES: usize = MAX_BUS_DATA / 2;
/// Log follow: how often the instance's log ring is read.
const LOG_POLL: Duration = Duration::from_millis(100);
/// Pump: failed `next` calls in a row before the stream ends.
const PUMP_RETRIES: u32 = 3;

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

// ------------------------------------------------------------------ per-daemon state

/// One subscription served here: events buffered for the caller's pulls.
struct Sub {
    /// `(app, caller node)`: only they may pull or close it.
    owner: (String, String),
    q: Mutex<SubQ>,
    /// Bumped on every new event or end.
    ver: watch::Sender<u64>,
    producer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct SubQ {
    buf: VecDeque<(u64, Json)>,
    next_seq: u64,
    /// `Some("")` = ended cleanly, `Some(why)` = ended with an error.
    end: Option<String>,
    last_poll: Instant,
}

impl Drop for Sub {
    fn drop(&mut self) {
        if let Some(t) = self.producer.lock().unwrap().take() {
            t.abort();
        }
    }
}

/// Remote-call state of one daemon.
#[derive(Default)]
pub struct State {
    /// Caller identities `(app, role, node)` → their sink (rate bucket, internal conn).
    callers: Mutex<HashMap<(String, String, String), Arc<AppSink>>>,
    /// Subscriptions served here, by id.
    subs: Mutex<HashMap<String, Arc<Sub>>>,
    /// Stream sockets handed to local services (log follow, remote subscriptions).
    local: AtomicUsize,
}

impl State {
    fn sweep(&self) {
        let now = Instant::now();
        self.subs.lock().unwrap().retain(|_, s| now.duration_since(s.q.lock().unwrap().last_poll) < SUB_IDLE);
    }
}

type Registry = Mutex<Vec<(Weak<Daemon>, Arc<State>)>>;

fn registry() -> &'static Registry {
    static R: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    R.get_or_init(Registry::default)
}

/// `d`'s state (created on first use; entries of dropped daemons are pruned).
fn state(d: &Arc<Daemon>) -> Arc<State> {
    let mut r = registry().lock().unwrap();
    r.retain(|(w, _)| w.strong_count() > 0);
    if let Some((_, s)) = r.iter().find(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(d))) {
        return s.clone();
    }
    let s = Arc::new(State::default());
    r.push((Arc::downgrade(d), s.clone()));
    s
}

/// Subscriptions `d` serves to remote callers now.
pub fn served_subscriptions(d: &Arc<Daemon>) -> usize {
    let st = state(d);
    st.sweep();
    let n = st.subs.lock().unwrap().len();
    n
}

/// Stream sockets `d` has handed (or is about to hand) to its local services.
pub fn local_streams(d: &Arc<Daemon>) -> usize { state(d).local.load(Ordering::SeqCst) }

// ------------------------------------------------------------------ the sink (target side)

/// Register the `mmux.call` sink on `d`'s bus. `[apps] enabled = false`:
/// nothing (as an old daemon: requests find no handler).
pub fn serve(d: &Arc<Daemon>) {
    if !d.apps.enabled() {
        return;
    }
    d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(RemoteSink { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
}

struct RemoteSink {
    daemon: Weak<Daemon>,
}

#[async_trait]
impl BusSink for RemoteSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { vec![TOPIC.to_owned()] }

    /// Only calls addressed to this node by name (never a role target, never a broadcast).
    fn accepts(&self, msg: &BusMsg) -> bool {
        let node = self.daemon.upgrade().map(|d| d.bus.node()).unwrap_or_default();
        !node.is_empty() && msg.to.as_deref() == Some(node.as_str())
    }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
        serve_call(&d, msg).await.map(|v| json_to_mp(&v))
    }
}

/// Who may call: a signed app message from a roster machine.
fn verify(d: &Daemon, msg: &BusMsg) -> Result<(), RpcError> {
    let deny = |r: &str, why: String| {
        tracing::info!(req = %msg.id, peer = %msg.from, app = %msg.app, reason = r, why = %why, "mmux.call refused");
        Err(fleet_error(ErrorCode::PermissionDenied, r, format!("mmux.call from {}: {why}", msg.from)))
    };
    if msg.app.is_empty() {
        return deny(reason::DENIED, "only app instances make remote calls (no app identity)".into());
    }
    let Some((_, roster)) = d.apps.fleetdocs.roster() else {
        return deny(reason::NOT_IN_ROSTER, "this node holds no roster".into());
    };
    if let Err(r) = verify_msg(msg, &roster) {
        return deny(r, format!("signature check failed ({r})"));
    }
    Ok(())
}

fn placed(p: &Placement, app: &str, role: &str, node: &str) -> bool { p.apps.get(app).and_then(|a| a.roles.get(role)).is_some_and(|rp| rp.nodes.iter().any(|n| n == node)) }

fn placed_any(p: &Placement, app: &str, node: &str) -> bool { p.apps.get(app).is_some_and(|a| a.roles.values().any(|rp| rp.nodes.iter().any(|n| n == node))) }

/// Authorization at the target (§18.3): the method's grant on THIS node in
/// the signed Policy (not revoked); a grant-free method needs the app placed here.
fn authorize(d: &Daemon, app: &str, method: &str, meta: &MethodMeta) -> Result<(), RpcError> {
    let me = d.bus.node();
    match &meta.grant {
        Some(g) => {
            let grants = d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(app).map(|c| grants_for(c, &me))).unwrap_or_default();
            if grants.contains(g) {
                return Ok(());
            }
            Err(fleet_error(ErrorCode::PermissionDenied, reasons::GRANT_MISSING_ON_TARGET, format!("{method}: app {app} has no `{g}` grant on {me}")))
        }
        None => {
            let p = d.apps.fleetdocs.placement().map(|(_, p)| p).unwrap_or_default();
            if placed_any(&p, app, &me) {
                return Ok(());
            }
            Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method}: app {app} runs no role on {me}")))
        }
    }
}

fn caller_sink(st: &State, ident: AppIdent) -> Arc<AppSink> {
    let key = (ident.app.clone(), ident.role.clone(), ident.node.clone());
    st.callers.lock().unwrap().entry(key).or_insert_with(|| AppSink::for_caller(ident)).clone()
}

async fn serve_call(d: &Arc<Daemon>, msg: &BusMsg) -> Result<Json, RpcError> {
    let r = serve_call_inner(d, msg).await;
    if let Err(e) = &r {
        tracing::debug!(req = %msg.id, peer = %msg.from, app = %msg.app, err = %e, "mmux.call: served with an error");
    }
    r
}

async fn serve_call_inner(d: &Arc<Daemon>, msg: &BusMsg) -> Result<Json, RpcError> {
    verify(d, msg)?;
    let st = state(d);
    st.sweep();
    let data = mp_to_json(&msg.data);
    let s = |k: &str| data.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
    match data.get("op").and_then(Json::as_str).unwrap_or("call") {
        "call" => {
            let (method, role) = (s("method"), s("role"));
            let params = data.get("params").cloned().filter(|p| !p.is_null()).unwrap_or_else(|| json!({}));
            let placement = d.apps.fleetdocs.placement().map(|(_, p)| p).unwrap_or_default();
            if role.is_empty() || !placed(&placement, &msg.app, &role, &msg.from) {
                return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("mmux.call from {}: {}/{role:?} is not placed there", msg.from, msg.app)));
            }
            let Some(meta) = appsock::method_meta(&method, &params) else {
                return Err(fleet_error(ErrorCode::NotFound, reasons::UNKNOWN_METHOD, format!("{method:?} is not an app socket method on {}", d.bus.node())));
            };
            if meta.local_only {
                return Err(fleet_error(ErrorCode::PermissionDenied, reasons::LOCAL_ONLY, format!("{method} runs only on the caller's own node")));
            }
            authorize(d, &msg.app, &method, &meta)?;
            let ident = AppIdent { app: msg.app.clone(), role, node: msg.from.clone(), ..Default::default() };
            let sink = caller_sink(&st, ident);
            if !sink.take_token() {
                return Err(fleet_error(ErrorCode::Busy, reason::RATE, format!("more than {} remote calls/s from {}/{} on {}", appsock::RATE, msg.app, sink.ident().role, msg.from)));
            }
            if meta.stream {
                let rx = open_events(d, sink.ident(), &method, &params)?;
                let id = subscribe(d, &st, (msg.app.clone(), msg.from.clone()), rx)?;
                tracing::debug!(app = %msg.app, from = %msg.from, %method, sub = %id, "remote subscription opened");
                return Ok(json!({"sub": id}));
            }
            let v = appsock::handle(&Arc::downgrade(d), &sink, 0, &method, params).await?;
            Ok(json!({"ok": v}))
        }
        "next" => {
            let sub = owned_sub(&st, msg, &s("sub"))?;
            let after = data.get("after").and_then(Json::as_u64).unwrap_or(0);
            let wait = data.get("wait_ms").and_then(Json::as_u64).unwrap_or(NEXT_WAIT_MS).min(msg.effective_ttl_ms().saturating_sub(1_000)).min(30_000);
            next(&st, &s("sub"), &sub, after, Duration::from_millis(wait)).await
        }
        "close" => {
            let id = s("sub");
            owned_sub(&st, msg, &id)?;
            st.subs.lock().unwrap().remove(&id);
            tracing::debug!(app = %msg.app, from = %msg.from, sub = %id, "remote subscription closed by the caller");
            Ok(json!({}))
        }
        op => Err(rpc(ErrorCode::InvalidParams, format!("mmux.call: unknown op {op:?}"))),
    }
}

fn owned_sub(st: &State, msg: &BusMsg, id: &str) -> Result<Arc<Sub>, RpcError> {
    let sub = st.subs.lock().unwrap().get(id).cloned();
    match sub {
        Some(s) if s.owner == (msg.app.clone(), msg.from.clone()) => Ok(s),
        _ => Err(rpc(ErrorCode::NotFound, format!("no subscription {id:?} for {}/{}", msg.app, msg.from))),
    }
}

/// Buffer `rx`'s events for the caller's pulls → the subscription id.
fn subscribe(d: &Arc<Daemon>, st: &Arc<State>, owner: (String, String), mut rx: mpsc::Receiver<Json>) -> Result<String, RpcError> {
    if st.subs.lock().unwrap().len() >= MAX_SUBS {
        return Err(fleet_error(ErrorCode::Busy, reason::RATE, format!("{} already serves {MAX_SUBS} remote subscriptions", d.bus.node())));
    }
    let id = format!("sub-{}", ulid::Ulid::new());
    let (ver, _) = watch::channel(0);
    let sub = Arc::new(Sub { owner, q: Mutex::new(SubQ { buf: VecDeque::new(), next_seq: 1, end: None, last_poll: Instant::now() }), ver, producer: Mutex::new(None) });
    let weak = Arc::downgrade(&sub);
    let task = tokio::spawn(async move {
        let end = loop {
            let Some(ev) = rx.recv().await else { break String::new() };
            let Some(sub) = weak.upgrade() else { return };
            let mut q = sub.q.lock().unwrap();
            if q.buf.len() >= MAX_BUFFERED {
                break "lagged: the caller did not keep up".to_owned();
            }
            let seq = q.next_seq;
            q.next_seq += 1;
            q.buf.push_back((seq, ev));
            drop(q);
            sub.ver.send_modify(|v| *v += 1);
        };
        if let Some(sub) = weak.upgrade() {
            sub.q.lock().unwrap().end = Some(end);
            sub.ver.send_modify(|v| *v += 1);
        }
    });
    *sub.producer.lock().unwrap() = Some(task);
    st.subs.lock().unwrap().insert(id.clone(), sub);
    Ok(id)
}

/// Events after `after` (waits ≤ `wait` for one) → `{events: [{seq, data}], end, error?}`.
async fn next(st: &State, id: &str, sub: &Arc<Sub>, after: u64, wait: Duration) -> Result<Json, RpcError> {
    let mut changed = sub.ver.subscribe();
    let take = |sub: &Sub| -> Option<Json> {
        let mut q = sub.q.lock().unwrap();
        q.last_poll = Instant::now();
        while q.buf.front().is_some_and(|(s, _)| *s <= after) {
            q.buf.pop_front(); // acknowledged by `after`
        }
        if q.buf.is_empty() && q.end.is_none() {
            return None;
        }
        let (mut events, mut bytes) = (Vec::new(), 0);
        for (seq, ev) in &q.buf {
            let n = serde_json::to_vec(ev).map_or(0, |v| v.len()) + 16;
            if !events.is_empty() && bytes + n > MAX_BATCH_BYTES {
                break;
            }
            bytes += n;
            events.push(json!({"seq": seq, "data": ev}));
        }
        let end = q.end.is_some() && events.len() == q.buf.len();
        let mut r = json!({"events": events, "end": end});
        if end && q.end.as_deref().is_some_and(|e| !e.is_empty()) {
            r["error"] = json!(q.end);
        }
        Some(r)
    };
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(r) = take(sub) {
            if r["end"] == json!(true) {
                st.subs.lock().unwrap().remove(id); // everything delivered; nothing more will come
            }
            return Ok(r);
        }
        match tokio::time::timeout_at(deadline, changed.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Ok(json!({"events": [], "end": true})),
            Err(_) => return Ok(json!({"events": [], "end": false})),
        }
    }
}

// ------------------------------------------------------------------ methods (app socket)

/// `app.status`, `app.logs`, `remote.call`, `remote.nodes` (the appsock dispatch routes them here).
pub(crate) async fn handle(d: &Arc<Daemon>, sink: &Arc<AppSink>, method: &str, p: Json) -> Result<Json, RpcError> {
    let ident = sink.ident();
    match method {
        "app.status" => {
            let instances: Vec<_> = d.apps.instances().into_iter().filter(|i| i.app == ident.app).collect();
            Ok(json!({"node": d.bus.node(), "instances": instances}))
        }
        "app.logs" if p.get("follow").and_then(Json::as_bool).unwrap_or(false) => {
            let rx = open_events(d, ident, method, &p)?;
            let (stream, path) = stream_socket(d, rx).await?;
            Ok(json!({"stream": stream, "path": path, "node": d.bus.node()}))
        }
        "app.logs" => {
            let role = role_param(ident, &p);
            let since = p.get("since_seq").and_then(Json::as_u64).unwrap_or(0);
            let max = p.get("max_bytes").and_then(Json::as_u64).unwrap_or(0);
            let r = d.apps.instance_logs(&ident.app, &role, since, max).ok_or_else(|| no_instance(d, &ident.app, &role))?;
            serde_json::to_value(r).map_err(|e| rpc(ErrorCode::Internal, e.to_string()))
        }
        "remote.nodes" => Ok(json!({"nodes": nodes(d, ident, p.get("selector").unwrap_or(&json!("*")))?})),
        "remote.call" => remote_call(d, ident, &p).await,
        m => Err(rpc(ErrorCode::UnknownMethod, format!("{m} is not an app socket method"))),
    }
}

fn role_param(ident: &AppIdent, p: &Json) -> String { p.get("role").and_then(Json::as_str).filter(|r| !r.is_empty()).map_or_else(|| ident.role.clone(), str::to_owned) }

fn no_instance(d: &Daemon, app: &str, role: &str) -> RpcError { fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance {app}/{role} on {}", d.bus.node())) }

/// The events of a stream method: `app.logs{role?, since_seq?, follow: true}`
/// = the instance's log lines, then every new one, until it stops.
fn open_events(d: &Arc<Daemon>, ident: &AppIdent, method: &str, p: &Json) -> Result<mpsc::Receiver<Json>, RpcError> {
    if crate::agents::sessions::is_method(method) { return crate::agents::sessions::open_stream_for(d, ident, method, p); } // f49: agents.events / agents.watch
    if method != "app.logs" {
        return Err(rpc(ErrorCode::UnknownMethod, format!("{method} has no stream")));
    }
    let (app, role) = (ident.app.clone(), role_param(ident, p));
    let mut seq = p.get("since_seq").and_then(Json::as_u64).unwrap_or(0);
    if d.apps.supervisor.logs(&app, &role, seq, 1).is_none() {
        return Err(no_instance(d, &app, &role));
    }
    let (tx, rx) = mpsc::channel::<Json>(256);
    let weak = Arc::downgrade(d);
    tokio::spawn(async move {
        let mut last = false;
        loop {
            let Some(d) = weak.upgrade() else { return };
            let Some(r) = d.apps.supervisor.logs(&app, &role, seq, 0) else { return };
            let stopped = d.apps.supervisor.status().into_iter().find(|i| i.app == app && i.role == role).is_none_or(|i| i.state == InstanceState::Stopped);
            drop(d);
            for l in r.lines {
                if tx.send(serde_json::to_value(l).unwrap_or(Json::Null)).await.is_err() {
                    return;
                }
            }
            seq = r.next_seq;
            if last {
                return; // stopped: drained once more, the follow ends (EOF)
            }
            last = stopped;
            tokio::select! {
                _ = tokio::time::sleep(LOG_POLL) => {}
                _ = tx.closed() => return,
            }
        }
    });
    Ok(rx)
}

/// `remote.nodes{selector}`: `"*"` (every roster machine), `{label}`, `{nodes: [..]}`, `{role}`
/// (nodes the newest placement puts this app's role on).
fn nodes(d: &Daemon, ident: &AppIdent, sel: &Json) -> Result<Vec<String>, RpcError> {
    let roster = d.apps.fleetdocs.roster().map(|(_, r)| r).unwrap_or_default();
    let bad = || rpc(ErrorCode::InvalidParams, format!("selector {sel}: \"*\" | {{label}} | {{nodes: [..]}} | {{role}}"));
    if sel.as_str() == Some("*") {
        return Ok(roster.machines.keys().cloned().collect());
    }
    if let Some(l) = sel.get("label").and_then(Json::as_str) {
        return Ok(roster.machines.iter().filter(|(_, m)| m.labels.contains(l)).map(|(n, _)| n.clone()).collect());
    }
    if let Some(ns) = sel.get("nodes").and_then(Json::as_array) {
        let mut out: Vec<String> = Vec::new();
        for n in ns {
            let n = n.as_str().filter(|n| !n.is_empty()).ok_or_else(bad)?;
            if !out.iter().any(|o| o == n) {
                out.push(n.to_owned());
            }
        }
        return Ok(out);
    }
    if let Some(r) = sel.get("role").and_then(Json::as_str) {
        let p = d.apps.fleetdocs.placement().map(|(_, p)| p).unwrap_or_default();
        return Ok(p.apps.get(&ident.app).and_then(|a| a.roles.get(r)).map(|rp| rp.nodes.clone()).unwrap_or_default());
    }
    Err(bad())
}

// ------------------------------------------------------------------ caller side

/// `remote.call{node, method, params?, timeout_ms?}` → B's result (same shape
/// as the method's local result); a stream method → `{stream, path, node}`.
async fn remote_call(d: &Arc<Daemon>, ident: &AppIdent, p: &Json) -> Result<Json, RpcError> {
    let node = p.get("node").and_then(Json::as_str).filter(|n| !n.is_empty() && !n.starts_with(ROLE_PREFIX)).ok_or_else(|| rpc(ErrorCode::InvalidParams, "remote.call needs `node` (a node name)"))?;
    let method = p.get("method").and_then(Json::as_str).filter(|m| !m.is_empty()).ok_or_else(|| rpc(ErrorCode::InvalidParams, "remote.call needs `method`"))?;
    let params = p.get("params").cloned().filter(|v| !v.is_null()).unwrap_or_else(|| json!({}));
    let timeout_ms = p.get("timeout_ms").and_then(Json::as_u64).filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS);
    let t0 = std::time::Instant::now();
    let r = call_node(d, ident, node, json!({"op": "call", "method": method, "params": params, "role": ident.role}), timeout_ms)
        .await
        .inspect_err(|e| tracing::debug!(app = %ident.app, role = %ident.role, node, method, dur_ms = t0.elapsed().as_millis() as u64, err = %e, "remote.call failed"))?;
    tracing::debug!(app = %ident.app, role = %ident.role, node, method, dur_ms = t0.elapsed().as_millis() as u64, "remote.call ok");
    if let Some(sub) = r.get("sub").and_then(Json::as_str) {
        let rx = pull(d, ident.clone(), node.to_owned(), sub.to_owned());
        let (_, path) = stream_socket(d, rx).await?;
        return Ok(json!({"stream": sub, "path": path, "node": node}));
    }
    Ok(r.get("ok").cloned().unwrap_or(Json::Null))
}

/// One `mmux.call` to `node` as this instance (app + role identity, signed by this daemon).
async fn call_node(d: &Arc<Daemon>, ident: &AppIdent, node: &str, data: Json, timeout_ms: u64) -> Result<Json, RpcError> {
    let origin = AppOrigin { app: ident.app.clone(), role: ident.role.clone(), node: d.bus.node(), conn: 0 };
    let bp = BusPublishParams { topic: TOPIC.to_owned(), kind: BusKind::Request, to: Some(node.to_owned()), data: json_to_mp(&data), timeout_ms, ..Default::default() };
    match d.bus.publish_app(origin, bp).await {
        Ok(r) => Ok(r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null)),
        Err(e) => Err(caller_error(node, e)),
    }
}

/// A's mapping of what the path (not B) said (§18.3, §18.6).
pub fn caller_error(node: &str, e: RpcError) -> RpcError {
    let why = reason_of(&e).map(str::to_owned);
    if e.code == ErrorCode::NotFound && why.is_none() && e.message.starts_with(&format!("no handler for {TOPIC}")) {
        return fleet_error(ErrorCode::UnknownMethod, reasons::OLD_DAEMON, format!("{node}: its mmuxd does not serve remote calls (old daemon)"));
    }
    if e.code == ErrorCode::RelayDown || why.as_deref() == Some(reason::NO_ROUTE) {
        return fleet_error(ErrorCode::RelayDown, reasons::UNREACHABLE, format!("{node} is unreachable: {}", e.message));
    }
    // this bus's own wait ran out (B's methods report their own timeouts with other text)
    if e.code == ErrorCode::Timeout && why.is_none() && e.message.starts_with("no reply within") {
        return fleet_error(ErrorCode::Timeout, reasons::UNREACHABLE, format!("{node} did not answer: {}", e.message));
    }
    e
}

/// Pull subscription `sub` from `node` in order into a channel; closing the
/// channel (the service went away) closes the subscription on `node`.
fn pull(d: &Arc<Daemon>, ident: AppIdent, node: String, sub: String) -> mpsc::Receiver<Json> {
    let (tx, rx) = mpsc::channel::<Json>(256);
    let weak = Arc::downgrade(d);
    tokio::spawn(async move {
        let (mut after, mut fails, mut ended) = (0u64, 0u32, false);
        'pull: loop {
            let Some(d) = weak.upgrade() else { return };
            let data = json!({"op": "next", "sub": sub, "after": after, "wait_ms": NEXT_WAIT_MS});
            let r = tokio::select! {
                r = call_node(&d, &ident, &node, data, NEXT_WAIT_MS + 5_000) => r,
                _ = tx.closed() => break 'pull,
            };
            drop(d);
            match r {
                Ok(v) => {
                    fails = 0;
                    for ev in v.get("events").and_then(Json::as_array).into_iter().flatten() {
                        let seq = ev.get("seq").and_then(Json::as_u64).unwrap_or(0);
                        if seq <= after {
                            continue; // a retried pull: already delivered
                        }
                        after = seq;
                        if tx.send(ev.get("data").cloned().unwrap_or(Json::Null)).await.is_err() {
                            break 'pull;
                        }
                    }
                    if v.get("end").and_then(Json::as_bool).unwrap_or(false) {
                        if let Some(e) = v.get("error").and_then(Json::as_str) {
                            tracing::debug!(%node, %sub, err = %e, "remote subscription ended");
                        }
                        ended = true;
                        break;
                    }
                }
                Err(e) if fails < PUMP_RETRIES && matches!(e.code, ErrorCode::RelayDown | ErrorCode::Timeout | ErrorCode::Busy) => {
                    fails += 1;
                    tracing::debug!(%node, %sub, fails, err = %e, "remote subscription pull failed; retrying");
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(fails))).await;
                }
                Err(e) => {
                    tracing::warn!(%node, %sub, err = %e, "remote subscription lost");
                    break;
                }
            }
        }
        if !ended {
            if let Some(d) = weak.upgrade() {
                let _ = call_node(&d, &ident, &node, json!({"op": "close", "sub": sub}), 5_000).await;
            }
        }
    });
    rx
}

/// Decrements the local stream count when a socket task ends.
struct Count(Arc<State>);

impl Drop for Count {
    fn drop(&mut self) { self.0.local.fetch_sub(1, Ordering::SeqCst); }
}

/// A one-shot unix socket (`0600`, accepted once within the daemon's stream
/// accept wait) that carries `rx`'s events as NDJSON. Either end closing ends
/// both: the service's EOF drops `rx`; `rx` ending closes the socket.
pub(crate) async fn stream_socket(d: &Arc<Daemon>, mut rx: mpsc::Receiver<Json>) -> Result<(String, String), RpcError> { // f49: pub(crate) (agents.events/watch on the app socket)
    use std::os::unix::fs::PermissionsExt;
    let id = ulid::Ulid::new().to_string();
    let dir = d.apps.runtime_dir().to_owned();
    crate::paths::ensure_private_dir(&dir).map_err(|e| rpc(ErrorCode::Internal, format!("stream dir: {e}")))?;
    let path = dir.join(format!("rc{id}.sock"));
    let listener = UnixListener::bind(&path).map_err(|e| rpc(ErrorCode::Internal, format!("stream socket: {e}")))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| rpc(ErrorCode::Internal, format!("stream socket: {e}")))?;
    let st = state(d);
    st.local.fetch_add(1, Ordering::SeqCst);
    let count = Count(st);
    let wait = Duration::from_millis(d.cfg.daemon.apps.stream_accept_ms.max(100));
    let uid = d.cfg.allowed_uid;
    let p = path.clone();
    tokio::spawn(async move {
        let _count = count;
        let accepted = tokio::time::timeout(wait, listener.accept()).await;
        let _ = std::fs::remove_file(&p);
        drop(listener);
        let Ok(Ok((sock, _))) = accepted else { return }; // unused: rx dropped, the source stops
        if !sock.peer_cred().is_ok_and(|c| crate::server::peer_allowed(c.uid(), uid)) {
            tracing::warn!("remote call stream: connection from a foreign uid refused");
            return;
        }
        let (mut r, mut w) = sock.into_split();
        let mut scratch = [0u8; 256];
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Some(v) => {
                        let mut line = serde_json::to_vec(&v).unwrap_or_default();
                        line.push(b'\n');
                        if w.write_all(&line).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
                n = r.read(&mut scratch) => match n {
                    Ok(0) | Err(_) => break, // the service closed its end
                    Ok(_) => {}              // input is ignored
                },
            }
        }
        let _ = w.shutdown().await;
    });
    Ok((id, path.to_string_lossy().into_owned()))
}
