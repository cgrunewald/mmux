//! App state glue (CONTRACTS §8.1, §8.2, §9.3.3.2; bead f19): the app
//! socket's `kv.*` / `queue.*` methods and the `mmux.kv.<op>` /
//! `mmux.queue.<q>.<op>` request topics, over one `mmux_appstate::AppStore`
//! per app (`<state_dir>/apps/<app>/state.redb`).
//!
//! ```text
//!  app socket kv.<op>{scope?}  ─► scope local: this machine's KV (any role)
//!                                 scope fleet: only the role with `kv = true`      else NotFound no_instance
//!  app socket queue.<op>{queue?} ─► only the role whose manifest has `queue = "<q>"` else NotFound no_instance
//!  bus mmux.kv.<op> / mmux.queue.<q>.<op> (StateSink)
//!     ─► target app = role:<app>/<role> (or msg.app for a node target)
//!     ─► msg.app ≠ target app ─► PermissionDenied app_scope   (the daemon is the last fence:
//!                                                              hubs may allow by relay.toml)
//!     ─► the role is not placed here ─► NotFound stale_placement
//!     ─► no hosting role (kv / queue) ─► NotFound no_instance
//!     ─► the same op as the socket (fleet KV; claim worker = msg.from)
//!  every 1 s (EXPIRE_EVERY_MS): Queue::expire(now) for every queue hosted here;
//!     stores of apps no longer placed here (and idle) are closed (data kept)
//!  kv.watch ─► kv.changed{key, rev, value|null, scope} via AppSink::notify
//!  app.status ─► + queues: [{app, name, stats}] hosted here
//! ```
//!
//! Every store call blocks (one fsync'd redb commit per write), so it runs on
//! `spawn_blocking`. Replies are kept under [`MAX_REPLY`] bytes of JSON:
//! `claim` stops claiming and `list` stops listing before they would cross it.
//! Shapes (socket params = bus `data`):
//!
//! | op | params | result |
//! | --- | --- | --- |
//! | `kv.get` | `{key, scope?}` | `{key, value, rev, updated_ms}` or `null` |
//! | `kv.put` | `{key, value, if_rev?, scope?}` | `{rev}`; mismatch → InvalidParams `conflict`, `data.have` |
//! | `kv.del` | `{key, if_rev?, scope?}` | `{deleted}` |
//! | `kv.list` | `{prefix?, after?, limit?, scope?}` | `[{key, value, rev, updated_ms}]` |
//! | `kv.watch` | `{prefix?, scope?}` (socket only) | `{}`, then notifications `kv.changed` |
//! | `queue.put` | `{queue?, data, id?, priority?, not_before_ms?, key?}` | `{id}` |
//! | `queue.claim` | `{queue?, worker?, max? (1..=64, 1), lease_ms? (300000)}` | `[{id, data, lease, expires_ms, attempt}]` |
//! | `queue.heartbeat` | `{queue?, lease, lease_ms?}` | `{expires_ms}`; expired/unknown → NotFound `lease_lost` |
//! | `queue.ack` | `{queue?, lease, result?}` | `{}` (`lease_lost` as above) |
//! | `queue.nack` | `{queue?, lease, retry_in_ms?}` | `{}` (`lease_lost` as above) |
//! | `queue.list` | `{queue?, state?, limit? (≤ 1000, 100)}` | `[{id, state, data, priority, attempt, …}]` |
//! | `queue.stats` | `{queue?}` | `{ready, leased, done, dead}` |

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

use async_trait::async_trait;
use mmux_appstate::{
    kv::MAX_LIST,
    queue::{DEFAULT_LEASE_MS, EXPIRE_EVERY_MS, MAX_CLAIM, MAX_DATA},
    AppStore, ItemState, KvError, KvScope, KvStore, Queue, QueueError, QueueItem, QueueStats,
};
use mmux_fleet::AppManifest;
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, parse_role_target, reason, topics},
    relay::{BusMsg, MAX_BUS_DATA},
    value::Value,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use tokio::sync::broadcast::error::RecvError;

use super::appsock::{AppIdent, AppSink};
use crate::{bus::BusSink, daemon::Daemon};

/// The bus sink source of the `mmux.kv.*` / `mmux.queue.*` sink.
pub const SINK_SOURCE: &str = "state";

/// Largest reply (JSON bytes) a `claim` / `list` builds: fits `MAX_BUS_DATA`
/// with room for the envelope.
pub const MAX_REPLY: usize = MAX_BUS_DATA - 16 * 1024;

/// `kv.watch` registrations per instance (a repeated `(scope, prefix)` is one).
pub const MAX_WATCHES: usize = 32;

/// `queue.list` default / max `limit`.
pub const LIST_DEFAULT: usize = 100;
pub const LIST_MAX: usize = 1000;

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn internal(e: impl std::fmt::Display) -> RpcError { rpc(ErrorCode::Internal, format!("app state: {e}")) }

/// One queue's numbers for the inspector (`app.status` → `queues`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueStatus {
    pub app: String,
    pub name: String,
    pub stats: QueueStats,
}

/// One open app store and its opened queues (a [`Queue`] holds the db too).
struct Open {
    store: Arc<AppStore>,
    queues: Mutex<BTreeMap<String, Arc<Queue>>>,
}

/// The blocking half: the open stores.
struct Stores {
    /// `<state_dir>/apps`.
    dir: PathBuf,
    open: Mutex<BTreeMap<String, Arc<Open>>>,
}

impl Stores {
    fn open(&self, app: &str) -> Result<Arc<Open>, RpcError> {
        if !app_name_ok(app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("invalid app name {app:?}")));
        }
        // one owner per redb file: open under the lock so two callers never race
        let mut open = self.open.lock().unwrap();
        if let Some(o) = open.get(app) {
            return Ok(o.clone());
        }
        let store = AppStore::open(&self.dir.join(app)).map_err(|e| internal(format!("{app}: {e}")))?;
        let o = Arc::new(Open { store: Arc::new(store), queues: Mutex::new(BTreeMap::new()) });
        open.insert(app.to_owned(), o.clone());
        Ok(o)
    }

    fn queue(&self, app: &str, name: &str) -> Result<Arc<Queue>, RpcError> {
        let o = self.open(app)?;
        let mut qs = o.queues.lock().unwrap();
        if let Some(q) = qs.get(name) {
            return Ok(q.clone());
        }
        let q = Arc::new(o.store.queue(name).map_err(queue_err)?);
        qs.insert(name.to_owned(), q.clone());
        Ok(q)
    }

    /// Close `app`'s store when nothing else holds it (the data stays on disk).
    fn close(&self, app: &str) -> bool {
        let mut open = self.open.lock().unwrap();
        let idle = open.get(app).is_some_and(|o| Arc::strong_count(o) == 1 && Arc::strong_count(&o.store) == 1 && o.queues.lock().unwrap().values().all(|q| Arc::strong_count(q) == 1));
        if idle {
            open.remove(app);
        }
        idle
    }
}

/// App names are path components here: no separators, no dot-dirs.
fn app_name_ok(app: &str) -> bool {
    !app.is_empty() && app.len() <= 64 && !app.starts_with('.') && app.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// A `kv.watch` registration.
struct Watch {
    sink: Weak<AppSink>,
    scope: KvScope,
    prefix: String,
}

/// Every app's store on this machine, opened on first use; the socket and
/// bus front ends; the expiry loop.
pub struct AppStates {
    stores: Arc<Stores>,
    daemon: OnceLock<Weak<Daemon>>,
    /// Active manifest per app: `(tree, manifest)`.
    manifests: Mutex<BTreeMap<String, (String, Arc<AppManifest>)>>,
    watches: Arc<Mutex<Vec<Watch>>>,
}

impl AppStates {
    pub fn new(apps_state_dir: &Path) -> AppStates {
        AppStates {
            stores: Arc::new(Stores { dir: apps_state_dir.to_owned(), open: Mutex::new(BTreeMap::new()) }),
            daemon: OnceLock::new(),
            manifests: Mutex::new(BTreeMap::new()),
            watches: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Wire into the daemon (from `Apps::bind`): the `mmux.kv.*` /
    /// `mmux.queue.*` bus sink and the 1 s expiry loop.
    pub fn boot(&self, d: &Arc<Daemon>) {
        let _ = self.daemon.set(Arc::downgrade(d));
        d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(StateSink { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(expiry_loop(Arc::downgrade(d)));
        }
    }

    /// `<state_dir>/apps/<app>`.
    pub fn app_dir(&self, app: &str) -> PathBuf { self.stores.dir.join(app) }

    /// The app's store (opened and kept on first use). Blocking.
    pub fn store(&self, app: &str) -> Result<Arc<AppStore>, RpcError> { Ok(self.stores.open(app)?.store.clone()) }

    /// Whether `app`'s store is open.
    pub fn is_open(&self, app: &str) -> bool { self.stores.open.lock().unwrap().contains_key(app) }

    /// Close `app`'s store (the app was removed); `false` = not open or in use.
    /// The data dir stays until `apps rm --purge`.
    pub fn close(&self, app: &str) -> bool {
        self.manifests.lock().unwrap().remove(app);
        self.stores.close(app)
    }

    fn daemon(&self) -> Result<Arc<Daemon>, RpcError> { self.daemon.get().and_then(Weak::upgrade).ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down")) }

    /// The active bundle's manifest of `app` (cached per tree).
    pub(crate) fn manifest(&self, d: &Daemon, app: &str) -> Option<Arc<AppManifest>> {
        let tree = d.apps.bundles.active(app)?;
        if let Some((t, m)) = self.manifests.lock().unwrap().get(app) {
            if *t == tree {
                return Some(m.clone());
            }
        }
        let m = match super::compat::load_any(&d.apps.bundles.bundle_dir(app, &tree)) {
            Ok(m) => Arc::new(m),
            Err(diags) => {
                tracing::debug!(%app, err = %diags.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "), "app state: active manifest invalid");
                return None;
            }
        };
        self.manifests.lock().unwrap().insert(app.to_owned(), (tree, m.clone()));
        Some(m)
    }

    /// `(app, role)`s the newest placement puts on this node (committed only).
    fn placed_here(d: &Daemon) -> Vec<(String, String)> {
        let node = d.bus.node();
        let Some((_, p)) = d.apps.fleetdocs.placement() else { return Vec::new() };
        let mut out = Vec::new();
        for (app, ap) in &p.apps {
            for (role, rp) in &ap.roles {
                if rp.committed && rp.nodes.contains(&node) {
                    out.push((app.clone(), role.clone()));
                }
            }
        }
        out
    }

    /// Queues hosted on this node: `(app, queue)`.
    fn hosted_queues(&self, d: &Daemon) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (app, role) in Self::placed_here(d) {
            if let Some(q) = self.manifest(d, &app).and_then(|m| m.roles.get(&role).and_then(|r| r.queue.clone())) {
                out.push((app, q));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// One expiry pass over every queue hosted here; then close the stores of
    /// apps no longer placed here.
    async fn tick(&self, d: &Arc<Daemon>) {
        for (app, q) in self.hosted_queues(d) {
            let stores = self.stores.clone();
            let r = tokio::task::spawn_blocking(move || -> Result<(), RpcError> {
                let ids = stores.queue(&app, &q)?.expire(crate::now_ms()).map_err(queue_err)?;
                if !ids.is_empty() {
                    // item ids only: never data
                    tracing::debug!(%app, queue = %q, ?ids, "app state: expired leases");
                }
                Ok(())
            })
            .await;
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(err = %e, "app state: lease expiry failed"),
                Err(e) => tracing::warn!(err = %e, "app state: lease expiry task failed"),
            }
        }
        let placed: Vec<String> = Self::placed_here(d).into_iter().map(|(a, _)| a).collect();
        let open: Vec<String> = self.stores.open.lock().unwrap().keys().cloned().collect();
        for app in open {
            if !placed.contains(&app) && self.close(&app) {
                tracing::debug!(%app, "app state: closed (no role placed here)");
            }
        }
        self.watches.lock().unwrap().retain(|w| w.sink.strong_count() > 0);
    }

    /// `app.status` + `queues: [{app, name, stats}]` hosted here (filtered by `app`).
    pub async fn queue_status(&self, app: Option<&str>) -> Vec<QueueStatus> {
        let Ok(d) = self.daemon() else { return Vec::new() };
        let mut out = Vec::new();
        for (a, q) in self.hosted_queues(&d) {
            if app.is_some_and(|f| f != a) {
                continue;
            }
            let stores = self.stores.clone();
            let (a2, q2) = (a.clone(), q.clone());
            match tokio::task::spawn_blocking(move || stores.queue(&a2, &q2)?.stats().map_err(queue_err)).await {
                Ok(Ok(stats)) => out.push(QueueStatus { app: a, name: q, stats }),
                Ok(Err(e)) => tracing::debug!(app = %a, queue = %q, err = %e, "app state: stats"),
                Err(e) => tracing::debug!(err = %e, "app state: stats task"),
            }
        }
        out
    }

    /// `v` (an `AppStatusResult` map) with `queues` added.
    pub async fn with_queues(&self, v: Value, app: Option<&str>) -> Result<Value, RpcError> {
        let queues = serde_json::to_value(self.queue_status(app).await).map_err(internal)?;
        Ok(match v {
            Value::Map(mut m) => {
                m.push((Value::from("queues"), json_to_mp(&queues)));
                Value::Map(m)
            }
            other => other,
        })
    }

    /// An app socket `kv.*` / `queue.*` call from `ident`.
    pub async fn call(&self, ident: &AppIdent, method: &str, params: Json) -> Result<Json, RpcError> {
        let d = self.daemon()?;
        let params = if params.is_null() { json!({}) } else { params };
        let (family, op) = method.split_once('.').ok_or_else(|| rpc(ErrorCode::UnknownMethod, format!("{method} is not an app socket method")))?;
        let manifest = self.manifest(&d, &ident.app);
        let role = manifest.as_ref().and_then(|m| m.roles.get(&ident.role));
        match family {
            "kv" => {
                let scope = match params.get("scope").and_then(Json::as_str) {
                    None | Some("local") => KvScope::Local,
                    Some("fleet") => KvScope::Fleet,
                    Some(s) => return Err(rpc(ErrorCode::InvalidParams, format!("scope {s:?}: local or fleet"))),
                };
                if scope == KvScope::Fleet && !role.is_some_and(|r| r.kv) {
                    let host = manifest.as_ref().and_then(|m| m.roles.iter().find(|(_, r)| r.kv).map(|(n, _)| n.clone()));
                    let hint = match host {
                        Some(h) => format!("; other roles use mmux.kv.{op} to role:{}/{h}", ident.app),
                        None => String::new(),
                    };
                    return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("role {} does not host the fleet KV of {}{hint}", ident.role, ident.app)));
                }
                if op == "watch" {
                    return self.watch(&d, ident, scope, &params).await;
                }
                kv_op(self.stores.clone(), ident.app.clone(), scope, op.to_owned(), params).await
            }
            "queue" => {
                let hosted = role.and_then(|r| r.queue.clone());
                let q = match params.get("queue").and_then(Json::as_str) {
                    Some(q) => q.to_owned(),
                    None => hosted.clone().unwrap_or_default(),
                };
                if hosted.as_deref() != Some(q.as_str()) || q.is_empty() {
                    return Err(fleet_error(
                        ErrorCode::NotFound,
                        reason::NO_INSTANCE,
                        format!("role {} of {} does not host queue {q:?}; other roles use mmux.queue.<q>.{op} to the hosting role", ident.role, ident.app),
                    ));
                }
                let worker = format!("{}/{}@{}", ident.app, ident.role, d.bus.node());
                queue_op(self.stores.clone(), ident.app.clone(), q, op.to_owned(), params, worker).await
            }
            _ => Err(rpc(ErrorCode::UnknownMethod, format!("{method} is not an app socket method"))),
        }
    }

    /// `kv.watch{prefix, scope}`: `kv.changed` notifications to the calling
    /// instance until its socket goes away (or the store closes).
    async fn watch(&self, d: &Arc<Daemon>, ident: &AppIdent, scope: KvScope, params: &Json) -> Result<Json, RpcError> {
        let prefix = params.get("prefix").and_then(Json::as_str).unwrap_or("").to_owned();
        let sink = d.apps.sinks.lock().unwrap().iter().find(|s| std::ptr::eq(s.ident(), ident) || (s.ident().app == ident.app && s.ident().role == ident.role)).cloned();
        let sink = sink.ok_or_else(|| rpc(ErrorCode::Internal, format!("{}/{} has no app socket", ident.app, ident.role)))?;
        {
            let mut ws = self.watches.lock().unwrap();
            ws.retain(|w| w.sink.strong_count() > 0);
            let mine: Vec<&Watch> = ws.iter().filter(|w| w.sink.upgrade().is_some_and(|s| Arc::ptr_eq(&s, &sink))).collect();
            if mine.iter().any(|w| w.scope == scope && w.prefix == prefix) {
                return Ok(json!({}));
            }
            if mine.len() >= MAX_WATCHES {
                return Err(rpc(ErrorCode::Busy, format!("{} watches already (max {MAX_WATCHES})", mine.len())));
            }
            ws.push(Watch { sink: Arc::downgrade(&sink), scope, prefix: prefix.clone() });
        }
        let stores = self.stores.clone();
        let app = ident.app.clone();
        let open = tokio::task::spawn_blocking(move || stores.open(&app)).await.map_err(internal)??;
        let mut rx = open.store.kv(scope).watch(&prefix);
        drop(open); // the watch must not keep the store open
        let weak = Arc::downgrade(&sink);
        let watches = Arc::downgrade(&self.watches);
        let scope_s = scope.as_str();
        tokio::spawn(async move {
            loop {
                let params = match rx.recv().await {
                    Ok(ev) => json!({"key": ev.key, "rev": ev.rev, "value": ev.value, "scope": scope_s}),
                    // the watcher missed changes: re-list
                    Err(RecvError::Lagged(n)) => json!({"lagged": n, "prefix": prefix, "scope": scope_s}),
                    Err(RecvError::Closed) => break,
                };
                let Some(s) = weak.upgrade() else { break };
                s.notify("kv.changed", params);
            }
            if let Some(ws) = watches.upgrade() {
                ws.lock().unwrap().retain(|w| !(w.sink.ptr_eq(&weak) && w.scope == scope && w.prefix == prefix));
            }
        });
        Ok(json!({}))
    }

    /// A `mmux.kv.<op>` / `mmux.queue.<q>.<op>` request.
    async fn bus_request(&self, d: &Arc<Daemon>, msg: &BusMsg) -> Result<Json, RpcError> {
        let what = parse_topic(&msg.topic).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no handler for {}", msg.topic)))?;
        let to = msg.to.as_deref().unwrap_or_default();
        let (app, role) = match parse_role_target(to) {
            Some((a, r)) => (a.to_owned(), Some(r.to_owned())),
            None => (msg.app.clone(), None),
        };
        // app-scoped (CONTRACTS §9.3.3.2): only the app's own roles reach its state
        if msg.app.is_empty() || msg.app != app {
            return Err(fleet_error(
                ErrorCode::PermissionDenied,
                reason::APP_SCOPE,
                format!("{} is open only to app {app}'s own roles (caller app: {:?}, from {})", msg.topic, msg.app, msg.from),
            ));
        }
        let placed: Vec<String> = Self::placed_here(d).into_iter().filter(|(a, _)| *a == app).map(|(_, r)| r).collect();
        if let Some(r) = &role {
            if !placed.contains(r) {
                return Err(fleet_error(ErrorCode::NotFound, reason::STALE_PLACEMENT, format!("{} does not host {app}/{r}", d.bus.node())));
            }
        }
        let manifest = self.manifest(d, &app);
        let hosts = |r: &str| -> bool {
            let Some(spec) = manifest.as_ref().and_then(|m| m.roles.get(r)) else { return false };
            match &what {
                Topic::Kv(_) => spec.kv,
                Topic::Queue(q, _) => spec.queue.as_deref() == Some(q.as_str()),
            }
        };
        let host = match &role {
            Some(r) => hosts(r).then(|| r.clone()),
            None => placed.iter().find(|r| hosts(r)).cloned(),
        };
        let Some(_host) = host else {
            let thing = match &what {
                Topic::Kv(_) => "the fleet KV".to_owned(),
                Topic::Queue(q, _) => format!("queue {q:?}"),
            };
            return Err(fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("{to} on {} does not host {thing} of {app}", d.bus.node())));
        };
        let params = match mp_to_json(&msg.data) {
            Json::Null => json!({}),
            p @ Json::Object(_) => p,
            _ => return Err(rpc(ErrorCode::InvalidParams, format!("{}: data must be an object", msg.topic))),
        };
        match what {
            Topic::Kv(op) => {
                if op == "watch" {
                    // stub: remote watch (signals mmux.kv.changed to subscribed roles) is not served yet
                    return Err(rpc(ErrorCode::InvalidParams, "mmux.kv.watch: remote watch is not served; watch on the hosting role's socket"));
                }
                kv_op(self.stores.clone(), app, KvScope::Fleet, op, params).await
            }
            Topic::Queue(q, op) => queue_op(self.stores.clone(), app, q, op, params, msg.from.clone()).await,
        }
    }
}

/// The 1 s expiry loop; ends with the daemon.
async fn expiry_loop(d: Weak<Daemon>) {
    let ms = d.upgrade().map_or(EXPIRE_EVERY_MS, |d| d.cfg.daemon.apps.queue_expire_ms.max(1)); // f47: [apps] queue_expire_ms
    let mut every = tokio::time::interval(Duration::from_millis(ms)); // f47
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let Some(d) = d.upgrade() else { return };
        if !d.apps.enabled() {
            continue;
        }
        d.apps.state.tick(&d).await;
    }
}

/// `mmux.kv.<op>` / `mmux.queue.<q>.<op>`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Topic {
    Kv(String),
    Queue(String, String),
}

fn parse_topic(t: &str) -> Option<Topic> {
    let rest = t.strip_prefix(topics::NAMESPACE)?.strip_prefix('.')?;
    let parts: Vec<&str> = rest.split('.').collect();
    match parts.as_slice() {
        ["kv", op] => Some(Topic::Kv((*op).to_owned())),
        ["queue", q, op] => Some(Topic::Queue((*q).to_owned(), (*op).to_owned())),
        _ => None,
    }
}

/// Serves `mmux.kv.*` and `mmux.queue.<q>.<op>` on this node.
struct StateSink {
    daemon: Weak<Daemon>,
}

#[async_trait]
impl BusSink for StateSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }
    fn on(&self) -> Vec<String> { Vec::new() }
    fn serve(&self) -> Vec<String> { vec!["mmux.kv.*".to_owned(), "mmux.queue.*.*".to_owned()] }
    async fn signal(&self, _msg: &BusMsg) {}
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
        if !d.apps.enabled() {
            return Err(fleet_error(ErrorCode::UnknownMethod, reason::OLD_DAEMON, "[apps] enabled = false on this mmuxd"));
        }
        let r = d.apps.state.bus_request(&d, msg).await;
        if let Err(e) = &r {
            tracing::debug!(req = %msg.id, topic = %msg.topic, peer = %msg.from, app = %msg.app, err = %e, "app state: refused");
        }
        r.map(|j| json_to_mp(&j))
    }
}

// ------------------------------------------------------------------ ops

fn bad(e: impl std::fmt::Display) -> RpcError { rpc(ErrorCode::InvalidParams, e.to_string()) }

fn kv_err(e: KvError) -> RpcError {
    match e {
        KvError::Conflict { have } => RpcError {
            code: ErrorCode::InvalidParams,
            message: format!("conflict: the key is at rev {have}"),
            data: Some(Value::Map(vec![(Value::from("reason"), Value::from(reason::CONFLICT)), (Value::from("have"), Value::from(have))])),
        },
        KvError::TooLarge(m) => fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, m),
        KvError::TooMany => rpc(ErrorCode::InvalidParams, "too many keys in this scope (100000)"),
        KvError::InvalidKey(m) => rpc(ErrorCode::InvalidParams, format!("invalid key: {m}")),
        e @ (KvError::Db(_) | KvError::NotImplemented(_)) => internal(e),
    }
}

fn queue_err(e: QueueError) -> RpcError {
    match e {
        QueueError::LeaseLost => fleet_error(ErrorCode::NotFound, reason::LEASE_LOST, "the lease expired or is unknown"),
        QueueError::TooLarge(m) => fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, m),
        QueueError::Full => rpc(ErrorCode::Busy, "the queue is full"),
        QueueError::BadLease(m) => rpc(ErrorCode::InvalidParams, format!("bad lease: {m}")),
        QueueError::InvalidName(n) => rpc(ErrorCode::InvalidParams, format!("invalid queue name {n:?}")),
        QueueError::NotFound(m) => rpc(ErrorCode::NotFound, m),
        e @ (QueueError::Db(_) | QueueError::NotImplemented(_)) => internal(e),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct KvParams {
    key: String,
    value: Option<Json>,
    if_rev: Option<u64>,
    prefix: String,
    after: Option<String>,
    limit: Option<usize>,
}

fn entry_json(e: mmux_appstate::KvEntry) -> Json { json!({"key": e.key, "value": e.value, "rev": e.rev, "updated_ms": e.updated_ms}) }

/// Keep items while the JSON array stays under [`MAX_REPLY`].
fn fit(items: impl IntoIterator<Item = Json>) -> Json {
    let mut used = 2;
    let mut out = Vec::new();
    for it in items {
        let n = serde_json::to_vec(&it).map(|b| b.len()).unwrap_or(usize::MAX) + 1;
        if used + n > MAX_REPLY {
            break;
        }
        used += n;
        out.push(it);
    }
    Json::Array(out)
}

async fn kv_op(stores: Arc<Stores>, app: String, scope: KvScope, op: String, params: Json) -> Result<Json, RpcError> {
    let p: KvParams = serde_json::from_value(params).map_err(|e| bad(format!("kv.{op}: {e}")))?;
    tokio::task::spawn_blocking(move || -> Result<Json, RpcError> {
        let open = stores.open(&app)?;
        let kv: &KvStore = open.store.kv(scope);
        match op.as_str() {
            "get" => Ok(kv.get(&p.key).map_err(kv_err)?.map(entry_json).unwrap_or(Json::Null)),
            "put" => {
                let value = p.value.ok_or_else(|| bad("kv.put needs `value`"))?;
                Ok(json!({"rev": kv.put(&p.key, &value, p.if_rev, crate::now_ms()).map_err(kv_err)?}))
            }
            "del" => Ok(json!({"deleted": kv.delete(&p.key, p.if_rev).map_err(kv_err)?})),
            "list" => {
                let limit = p.limit.unwrap_or(MAX_LIST).min(MAX_LIST);
                Ok(fit(kv.list(&p.prefix, p.after.as_deref(), limit).map_err(kv_err)?.into_iter().map(entry_json)))
            }
            other => Err(rpc(ErrorCode::UnknownMethod, format!("kv.{other} is not a KV op (get, put, del, list, watch)"))),
        }
    })
    .await
    .map_err(internal)?
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QueueParams {
    data: Option<Json>,
    id: Option<String>,
    priority: i32,
    not_before_ms: Option<u64>,
    key: Option<String>,
    worker: Option<String>,
    max: Option<usize>,
    lease_ms: Option<u64>,
    lease: String,
    result: Option<Json>,
    retry_in_ms: Option<u64>,
    state: Option<ItemState>,
    limit: Option<usize>,
}

async fn queue_op(stores: Arc<Stores>, app: String, q: String, op: String, mut params: Json, default_worker: String) -> Result<Json, RpcError> {
    if let Some(o) = params.as_object_mut() {
        o.remove("queue");
    }
    let p: QueueParams = serde_json::from_value(params).map_err(|e| bad(format!("queue.{op}: {e}")))?;
    tokio::task::spawn_blocking(move || -> Result<Json, RpcError> {
        let queue = stores.queue(&app, &q)?;
        match op.as_str() {
            "put" => {
                let data = p.data.ok_or_else(|| bad("queue.put needs `data`"))?;
                let item = QueueItem { data, id: p.id, priority: p.priority, not_before_ms: p.not_before_ms, key: p.key };
                Ok(json!({"id": queue.put(item, crate::now_ms()).map_err(queue_err)?}))
            }
            "claim" => {
                let worker = p.worker.filter(|w| !w.is_empty()).unwrap_or(default_worker);
                let max = p.max.unwrap_or(1);
                if max > MAX_CLAIM {
                    return Err(fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("claim max {max} > {MAX_CLAIM}")));
                }
                claim_fitting(&queue, &worker, max, p.lease_ms.unwrap_or(DEFAULT_LEASE_MS))
            }
            "heartbeat" => Ok(json!({"expires_ms": queue.heartbeat(&p.lease, p.lease_ms, crate::now_ms()).map_err(queue_err)?})),
            "ack" => {
                queue.ack(&p.lease, p.result, crate::now_ms()).map_err(queue_err)?;
                Ok(json!({}))
            }
            "nack" => {
                queue.nack(&p.lease, p.retry_in_ms.unwrap_or(0), crate::now_ms()).map_err(queue_err)?;
                Ok(json!({}))
            }
            "list" => {
                let limit = p.limit.unwrap_or(LIST_DEFAULT).min(LIST_MAX);
                let items = queue.list(p.state, limit).map_err(queue_err)?;
                Ok(fit(items.into_iter().map(|i| serde_json::to_value(i).unwrap_or(Json::Null))))
            }
            "stats" => serde_json::to_value(queue.stats().map_err(queue_err)?).map_err(internal),
            other => Err(rpc(ErrorCode::UnknownMethod, format!("queue.{other} is not a queue op (put, claim, heartbeat, ack, nack, list, stats)"))),
        }
    })
    .await
    .map_err(internal)?
}

/// Claim up to `max` in batches small enough that the reply stays under
/// [`MAX_REPLY`] even for 64 KiB items (a claimed item is never dropped from
/// the reply). An error after some claims returns what was claimed.
fn claim_fitting(queue: &Queue, worker: &str, max: usize, lease_ms: u64) -> Result<Json, RpcError> {
    const PER_ITEM: usize = MAX_DATA + 1024; // data + lease fields, worst case
    let mut out: Vec<Json> = Vec::new();
    let mut used = 2;
    while out.len() < max {
        let room = MAX_REPLY.saturating_sub(used) / PER_ITEM;
        let k = room.max(usize::from(out.is_empty())).min(max - out.len());
        if k == 0 {
            break;
        }
        let got = match queue.claim(worker, k, lease_ms, crate::now_ms()) {
            Ok(g) => g,
            Err(e) if out.is_empty() => return Err(queue_err(e)),
            Err(_) => break,
        };
        let n = got.len();
        for l in got {
            let j = serde_json::to_value(l).map_err(internal)?;
            used += serde_json::to_vec(&j).map(|b| b.len()).unwrap_or(0) + 1;
            out.push(j);
        }
        if n < k {
            break;
        }
    }
    Ok(Json::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_parse() {
        assert_eq!(parse_topic("mmux.kv.get"), Some(Topic::Kv("get".into())));
        assert_eq!(parse_topic("mmux.queue.work.claim"), Some(Topic::Queue("work".into(), "claim".into())));
        assert_eq!(parse_topic("mmux.queue.work"), None);
        assert_eq!(parse_topic("mmux.kv.a.b"), None);
        assert_eq!(parse_topic("other.kv.get"), None);
    }

    #[test]
    fn fit_stops_before_the_limit() {
        let big = "x".repeat(60 * 1024);
        let v = fit((0..10).map(|i| json!({"i": i, "v": big})));
        let n = v.as_array().unwrap().len();
        assert!((3..10).contains(&n), "{n}");
        assert!(serde_json::to_vec(&v).unwrap().len() <= MAX_REPLY);
    }

    #[test]
    fn errors_carry_reasons() {
        let e = kv_err(KvError::Conflict { have: 3 });
        assert_eq!((e.code, mmux_proto::fleet::reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::CONFLICT)));
        let e = queue_err(QueueError::LeaseLost);
        assert_eq!((e.code, mmux_proto::fleet::reason_of(&e)), (ErrorCode::NotFound, Some(reason::LEASE_LOST)));
    }
}
