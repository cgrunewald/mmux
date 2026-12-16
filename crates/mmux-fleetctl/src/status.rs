//! Fleet-wide app status, logs and a live feed (CONTRACTS §7.3, §9.9, §12.1;
//! bead f29).
//!
//! ```text
//!  status() ──► every reachable node, in parallel, 3 s each:
//!                 app.status{} · fleet.get{placement, policy, roster} · fleet.facts (≤ 1/min)
//!               ──► FleetStatus { apps: [instances + placed_but_missing + health], nodes }
//!               unreachable node → its last-known (or placed) instances as `unknown`
//!
//!  StatusFeeder::follow(node, HostConn) ── topic app.instance ──► instance() ─┐
//!     reconnect ─► node_up() ─► app.status re-sync ─► Snapshot             │ ≤ 4 flushes/s per app
//!  watch() ◄─────────────────────────── broadcast<StatusEvent> ◄────────────┘
//!
//!  logs(app, role, node, since_seq, max_bytes) ─► app.logs     follow_logs() polls every 1 s
//! ```
//!
//! GH #12: a placed role with no machine (an `every` role nobody matches) is
//! not dropped: `AppStatus::empty_roles` says `worker: 0 machines match
//! label:factory-worker` (the `where` comes from the controller's registered
//! manifests, kept by [`Controller::status`] for the feed's re-syncs too).
//!
//! GH #13: an instance held by `mmux apps stop` (`AppPlacement::held` in the
//! placement) has reason [`HELD`] and prints as `stopped (held)`; a held
//! machine with no instance row gets one, a whole held role with none gets
//! `app/role@*`. Held instances are never missing and never degrade health.
//!
//! Docs (placement, policy, roster) are read back from the nodes
//! (`fleet.get`, newest version wins), so status needs no controller state
//! and works for any `FleetLink`. Signatures are not re-checked here: status
//! is display only; daemons verified the docs when they accepted them.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mmux_core::conn::host::{ConnState, HostConn};
use mmux_fleet::{signed::decode_body, DocKind, FleetPolicy, Placement, Roster, HOLD_ALL};
use mmux_proto::{
    fleet::{t::AppInstance, AppJobRunsParams, AppJobRunsResult, AppLogsParams, AppLogsResult, AppRunParams, AppRunResult, JobRun, AppStatusParams, AppStatusResult, Facts, FleetGetParams, FleetGetResult, InstanceState, InstanceStatus, SignedDocWire},
    ErrorCode,
};
use serde::de::DeserializeOwned;
use tokio::{sync::broadcast, task::JoinHandle};

use crate::api::{AppHealth, AppStatus, Controller, CtlError, FleetLink, FleetStatus, NodeStatus, Result};

/// Per-node budget for `status()` and `logs()` calls.
pub const NODE_TIMEOUT: Duration = Duration::from_secs(3);
/// Min gap between two feed flushes of one app (4/s).
pub const COALESCE: Duration = Duration::from_millis(250);
/// `follow_logs` poll period.
pub const FOLLOW_EVERY: Duration = Duration::from_secs(1);
/// Facts older than this are re-fetched by `status()`.
pub const FACTS_TTL_MS: u64 = 60_000;
/// `reason` on instances of an unreachable node.
pub const UNREACHABLE: &str = "unreachable";
/// GH #13: `reason` on an instance held by `mmux apps stop` (shown as `stopped (held)`).
pub const HELD: &str = "held";
/// The daemon topic the feed follows.
pub const TOPIC: &str = "app.instance";

/// One change in the live feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEvent {
    /// An instance changed (`status.node` is the node it runs on).
    Instance { node: String, status: InstanceStatus },
    NodeReachable { node: String, reachable: bool },
    /// Full re-sync (after a reconnect or a lagged feed).
    Snapshot(FleetStatus),
}

/// f29's controller state: the feed and the last-known view of every node.
#[derive(Debug)]
pub struct StatusState {
    pub(crate) feed: broadcast::Sender<StatusEvent>,
    shared: Arc<Shared>,
}

impl Default for StatusState {
    fn default() -> Self { Self { feed: broadcast::channel(256).0, shared: Arc::default() } }
}

#[derive(Debug, Default)]
struct Shared {
    cache: Mutex<Cache>,
    gates: Mutex<HashMap<String, Gate>>,
}

/// What the controller last heard from the fleet.
#[derive(Debug, Default)]
struct Cache {
    /// Node → its instances (last `app.status` + events since).
    instances: BTreeMap<String, BTreeMap<(String, String), InstanceStatus>>,
    placement: Option<(u64, Placement)>,
    policy: Option<(u64, FleetPolicy)>,
    roster: Option<(u64, Roster)>,
    /// Node → (fetched at, facts).
    facts: BTreeMap<String, (u64, Facts)>,
    /// Nodes without `app.status` (pre-fleet daemons).
    old: BTreeSet<String>,
    /// GH #12: (app, role) → its `place.where`, from the controller's manifests.
    wheres: BTreeMap<(String, String), Vec<String>>,
}

/// Per-app coalescing of the feed.
#[derive(Debug, Default)]
struct Gate {
    last: Option<Instant>,
    /// Newest status per (node, role) since the last flush.
    pending: BTreeMap<(String, String), InstanceStatus>,
    scheduled: bool,
}

fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

fn decode<T: DeserializeOwned>(node: &str, what: &str, v: serde_json::Value) -> Result<T> { serde_json::from_value(v).map_err(|e| CtlError::Other(format!("{node}: bad {what} reply: {e}"))) }

/// `link.call` bounded by [`NODE_TIMEOUT`]; a timeout is `Unreachable`.
async fn call(link: &dyn FleetLink, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    match tokio::time::timeout(NODE_TIMEOUT, link.call(node, method, params)).await {
        Ok(r) => r,
        Err(_) => Err(CtlError::Unreachable(node.to_owned())),
    }
}

/// The node does not know the method (a pre-fleet daemon).
fn is_old(e: &CtlError) -> bool { matches!(e, CtlError::Rpc { error, .. } if error.code == ErrorCode::UnknownMethod) }

/// What one node answered.
#[derive(Default)]
struct Probe {
    reachable: bool,
    old: bool,
    instances: Option<Vec<InstanceStatus>>,
    docs: Vec<SignedDocWire>,
    facts: Option<Facts>,
}

async fn probe(link: Arc<dyn FleetLink>, node: String, want_facts: bool) -> Probe {
    let (l, node) = (link.as_ref(), node.as_str());
    let get = |kind: DocKind| async move {
        let v = call(l, node, "fleet.get", serde_json::json!(FleetGetParams { kind: kind.as_str().to_owned() })).await.ok()?;
        decode::<FleetGetResult>(node, "fleet.get", v).ok()?.doc
    };
    let facts = async {
        if !want_facts {
            return None;
        }
        decode::<Facts>(node, "fleet.facts", call(l, node, "fleet.facts", serde_json::json!({})).await.ok()?).ok()
    };
    let st = call(l, node, "app.status", serde_json::json!(AppStatusParams::default()));
    let (st, placement, policy, roster, facts) = tokio::join!(st, get(DocKind::Placement), get(DocKind::Policy), get(DocKind::Roster), facts);
    let mut p = Probe { docs: [placement, policy, roster].into_iter().flatten().collect(), facts, ..Default::default() };
    match st.and_then(|v| decode::<AppStatusResult>(node, "app.status", v)) {
        Ok(r) => {
            p.reachable = true;
            p.instances = Some(r.instances);
        }
        Err(e) if is_old(&e) => {
            p.reachable = true;
            p.old = true;
        }
        Err(e) => tracing::debug!(%node, "status: {e}"),
    }
    p
}

/// Keep the newer of `held` and the doc in `w` (when it decodes).
fn newer<T: DeserializeOwned>(held: &mut Option<(u64, T)>, w: &SignedDocWire) {
    if held.as_ref().is_some_and(|(v, _)| *v >= w.version) {
        return;
    }
    match decode_body::<T>(&w.body) {
        Ok(doc) => *held = Some((w.version, doc)),
        Err(e) => tracing::debug!(kind = %w.kind, "status: undecodable doc: {e}"),
    }
}

/// `app.status` everywhere → [`FleetStatus`] (the body of [`Controller::status`]).
async fn collect(link: Arc<dyn FleetLink>, shared: &Shared) -> FleetStatus {
    let now = now_ms();
    let reachable = link.reachable();
    let stale: BTreeSet<String> = {
        let c = lock(&shared.cache);
        reachable.iter().filter(|n| c.facts.get(*n).is_none_or(|(t, _)| now.saturating_sub(*t) >= FACTS_TTL_MS)).cloned().collect()
    };
    let mut set = tokio::task::JoinSet::new();
    for node in &reachable {
        let (link, node, want) = (link.clone(), node.clone(), stale.contains(node));
        set.spawn(async move { (node.clone(), probe(link, node, want).await) });
    }
    let mut probes = BTreeMap::new();
    while let Some(r) = set.join_next().await {
        if let Ok((n, p)) = r {
            probes.insert(n, p);
        }
    }

    let mut c = lock(&shared.cache);
    let mut up = BTreeSet::new();
    for (node, p) in probes {
        for w in &p.docs {
            match w.kind.parse::<DocKind>() {
                Ok(DocKind::Placement) => newer(&mut c.placement, w),
                Ok(DocKind::Policy) => newer(&mut c.policy, w),
                Ok(DocKind::Roster) => newer(&mut c.roster, w),
                _ => {}
            }
        }
        if let Some(f) = p.facts {
            c.facts.insert(node.clone(), (now, f));
        }
        if !p.reachable {
            continue;
        }
        up.insert(node.clone());
        if p.old {
            c.old.insert(node.clone());
        } else {
            c.old.remove(&node);
        }
        let mine = p.instances.unwrap_or_default().into_iter().map(|mut i| {
            i.node.clone_from(&node);
            ((i.app.clone(), i.role.clone()), i)
        });
        let mine = mine.collect();
        c.instances.insert(node, mine);
    }
    build(&c, &up, now)
}

/// Assemble the status from the cache; `up` = nodes that answered now.
fn build(c: &Cache, up: &BTreeSet<String>, now: u64) -> FleetStatus {
    let mut apps: BTreeMap<String, AppStatus> = BTreeMap::new();
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    let add = |apps: &mut BTreeMap<String, AppStatus>, seen: &mut BTreeSet<(String, String, String)>, i: InstanceStatus| {
        seen.insert((i.app.clone(), i.role.clone(), i.node.clone()));
        apps.entry(i.app.clone()).or_insert_with(|| AppStatus { name: i.app.clone(), ..Default::default() }).instances.push(i);
    };
    for (node, insts) in &c.instances {
        let reachable = up.contains(node);
        for i in insts.values() {
            let mut i = i.clone();
            if !reachable {
                // unreachable: keep the last-known instance, state unknown
                i.state = InstanceState::Unknown;
                i.pid = None;
                i.reason = Some(UNREACHABLE.into());
            }
            add(&mut apps, &mut seen, i);
        }
    }
    let placement = c.placement.as_ref().map(|(_, p)| p.clone()).unwrap_or_default();
    let mut missing: Vec<(String, String, String)> = Vec::new();
    for (app, ap) in &placement.apps {
        apps.entry(app.clone()).or_insert_with(|| AppStatus { name: app.clone(), ..Default::default() });
        for (role, rp) in &ap.roles {
            for node in &rp.nodes {
                if seen.contains(&(app.clone(), role.clone(), node.clone())) {
                    continue;
                }
                if up.contains(node) {
                    missing.push((app.clone(), role.clone(), node.clone()));
                } else {
                    // placed on a node we cannot see: unknown, never dropped
                    let tree = ap.bundle_for(node);
                    let i = InstanceStatus { app: app.clone(), role: role.clone(), node: node.clone(), version: tree[..tree.len().min(8)].to_owned(), state: InstanceState::Unknown, reason: Some(UNREACHABLE.into()), ..Default::default() };
                    add(&mut apps, &mut seen, i);
                }
            }
        }
    }
    for (app, role, node) in missing {
        if let Some(a) = apps.get_mut(&app) {
            a.placed_but_missing.push((role, node));
        }
    }
    // GH #13: held instances (`mmux apps stop`) are `stopped (held)`, never missing
    for (app, ap) in &placement.apps {
        let Some(a) = apps.get_mut(app) else { continue };
        for (role, held) in &ap.held {
            let all = held.contains(HOLD_ALL);
            let mut marked = BTreeSet::new();
            for i in a.instances.iter_mut().filter(|i| i.role == *role && (all || held.contains(&i.node))) {
                i.reason = Some(HELD.into());
                marked.insert(i.node.clone());
            }
            let rows: Vec<&String> = if all && marked.is_empty() { vec![held.iter().find(|n| *n == HOLD_ALL).unwrap_or(role)] } else { held.iter().filter(|n| *n != HOLD_ALL && !marked.contains(*n)).collect() };
            for node in rows {
                let tree = ap.bundle_for(node);
                a.instances.push(InstanceStatus { app: app.clone(), role: role.clone(), node: node.clone(), version: tree[..tree.len().min(8)].to_owned(), state: InstanceState::Stopped, reason: Some(HELD.into()), ..Default::default() });
            }
        }
        for role in ap.roles.iter().filter(|(r, rp)| rp.nodes.is_empty() && !ap.held.contains_key(*r)).map(|(r, _)| r) {
            let why = match c.wheres.get(&(app.clone(), role.clone())).filter(|w| !w.is_empty()) {
                Some(w) => format!("0 machines match {}", w.join(", ")),
                None => "0 machines".to_owned(),
            };
            a.empty_roles.push((role.clone(), why));
        }
    }
    let consent = c.policy.as_ref().map(|(_, p)| &p.consent);
    for a in apps.values_mut() {
        a.instances.sort_by(|x, y| (&x.role, &x.node).cmp(&(&y.role, &y.node)));
        match placement.apps.get(&a.name) {
            Some(ap) => a.tree = ap.bundle.clone(),
            None => a.tree = a.instances.iter().map(|i| i.version.clone()).find(|v| !v.is_empty()).unwrap_or_default(),
        }
        a.version = consent.and_then(|m| m.get(&a.name)).map(|c| c.version.clone()).unwrap_or_default();
        a.health = health(a);
    }

    let mut names: BTreeSet<String> = up.clone();
    names.extend(c.instances.keys().cloned());
    names.extend(c.facts.keys().cloned());
    if let Some((_, r)) = &c.roster {
        names.extend(r.machines.keys().cloned());
    }
    names.extend(placement.apps.values().flat_map(|ap| ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned())));
    let nodes = names
        .into_iter()
        .map(|name| {
            let facts = c.facts.get(&name);
            let no_caps = facts.is_some_and(|(_, f)| !f.caps.iter().any(|k| k == "apps"));
            NodeStatus {
                reachable: up.contains(&name),
                old_daemon: c.old.contains(&name) || no_caps,
                facts_age_ms: facts.map(|(t, _)| now.saturating_sub(*t)),
                link: None,
                name,
            }
        })
        .collect();
    FleetStatus { apps: apps.into_values().collect(), nodes }
}

/// `failed` when an instance failed (crash loop) or nothing is up at all;
/// `running` when every instance runs and none is missing; else `degraded`.
/// An empty `every` role (GH #12) is nothing missing: an app placed on no
/// machine at all is `running` (nothing to run, nothing wrong).
pub fn health(a: &AppStatus) -> AppHealth {
    use InstanceState as S;
    // GH #13: a held instance (`mmux apps stop`) is stopped on purpose: nothing wrong, like an empty role
    let live: Vec<&InstanceStatus> = a.instances.iter().filter(|i| i.reason.as_deref() != Some(HELD)).collect();
    let held = live.len() < a.instances.len();
    if live.iter().any(|i| i.state == S::Failed) {
        return AppHealth::Failed;
    }
    if (!live.is_empty() || !a.empty_roles.is_empty() || held) && a.placed_but_missing.is_empty() && live.iter().all(|i| matches!(i.state, S::Running | S::Scheduled)) {
        return AppHealth::Running;
    }
    if live.iter().any(|i| matches!(i.state, S::Running | S::Starting | S::Unhealthy | S::Backoff | S::Unknown | S::Scheduled)) {
        return AppHealth::Degraded;
    }
    AppHealth::Failed
}

impl Controller {
    /// `app.status` on every reachable node (3 s each); unreachable → `unknown`.
    pub async fn status(&self) -> Result<FleetStatus> {
        let wheres = self.apps().into_iter().flat_map(|(app, m)| m.roles.into_iter().map(move |(role, r)| ((app.clone(), role), r.place.where_))).collect();
        lock(&self.status.shared.cache).wheres = wheres;
        Ok(collect(self.link.clone(), &self.status.shared).await)
    }

    /// One instance's log lines after `since_seq` (`max_bytes` 0 = daemon default).
    pub async fn logs(&self, app: &str, role: &str, node: &str, since_seq: u64, max_bytes: u64) -> Result<AppLogsResult> { logs(self.link.as_ref(), app, role, node, since_seq, max_bytes).await }

    /// `app.run` on `node`: fire the scheduled job `app`/`role` now (its `overlap` applies).
    pub async fn run_job(&self, app: &str, role: &str, node: &str) -> Result<AppRunResult> {
        let v = call(self.link.as_ref(), node, "app.run", serde_json::json!(AppRunParams { app: app.to_owned(), role: role.to_owned() })).await?;
        decode(node, "app.run", v)
    }

    /// `app.job_runs` on `node`: the durable run history of `app`'s jobs there (`role`: one job),
    /// the newest `limit` per role (0 = 20), oldest first.
    pub async fn job_history(&self, app: &str, role: Option<&str>, node: &str, limit: u32) -> Result<Vec<JobRun>> {
        if !self.link.reachable().contains(node) {
            return Err(CtlError::Unreachable(node.to_owned()));
        }
        let v = call(self.link.as_ref(), node, "app.job_runs", serde_json::json!(AppJobRunsParams { app: app.to_owned(), role: role.map(str::to_owned), limit })).await?;
        Ok(decode::<AppJobRunsResult>(node, "app.job_runs", v)?.runs)
    }

    /// One job run's stored output on `node` (`run` = a run id or `last`), through `app.logs`;
    /// `result.run` is the run's history record.
    pub async fn job_run_log(&self, app: &str, role: &str, node: &str, run: &str) -> Result<AppLogsResult> {
        if !self.link.reachable().contains(node) {
            return Err(CtlError::Unreachable(node.to_owned()));
        }
        let p = AppLogsParams { app: app.to_owned(), role: role.to_owned(), run: Some(run.to_owned()), ..Default::default() };
        decode(node, "app.logs", call(self.link.as_ref(), node, "app.logs", serde_json::json!(p)).await?)
    }

    /// Follow one instance's log from `since_seq`, polling every second.
    pub fn follow_logs(&self, app: &str, role: &str, node: &str, since_seq: u64) -> LogFollow {
        LogFollow { link: self.link.clone(), app: app.to_owned(), role: role.to_owned(), node: node.to_owned(), next_seq: since_seq, max_bytes: 0, every: FOLLOW_EVERY, polled: None }
    }

    /// `app.instance` events of every followed node, coalesced ≤ 4/s per app.
    /// Feed it with [`Controller::feeder`] ([`StatusFeeder::follow`] per node).
    pub fn watch(&self) -> broadcast::Receiver<StatusEvent> { self.status.feed.subscribe() }

    /// The feed's input side (cheap to clone, `'static`).
    pub fn feeder(&self) -> StatusFeeder { StatusFeeder { link: self.link.clone(), shared: self.status.shared.clone(), feed: self.status.feed.clone() } }
}

async fn logs(link: &dyn FleetLink, app: &str, role: &str, node: &str, since_seq: u64, max_bytes: u64) -> Result<AppLogsResult> {
    if !link.reachable().contains(node) {
        return Err(CtlError::Unreachable(node.to_owned()));
    }
    let p = AppLogsParams { app: app.to_owned(), role: role.to_owned(), since_seq, max_bytes, run: None };
    decode(node, "app.logs", call(link, node, "app.logs", serde_json::json!(p)).await?)
}

/// A `tail -f` over `app.logs` ([`Controller::follow_logs`]).
pub struct LogFollow {
    link: Arc<dyn FleetLink>,
    app: String,
    role: String,
    node: String,
    next_seq: u64,
    max_bytes: u64,
    every: Duration,
    polled: Option<tokio::time::Instant>,
}

impl LogFollow {
    /// Poll period (default 1 s).
    pub fn every(mut self, d: Duration) -> Self {
        self.every = d;
        self
    }

    /// Page size per poll (0 = daemon default).
    pub fn max_bytes(mut self, n: u64) -> Self {
        self.max_bytes = n;
        self
    }

    /// The `since_seq` of the next poll.
    pub fn next_seq(&self) -> u64 { self.next_seq }

    /// The next non-empty page (polls at most once per period; the first
    /// poll is immediate). Errors (node unreachable) are returned; calling
    /// again resumes from the same seq.
    pub async fn next(&mut self) -> Result<AppLogsResult> {
        loop {
            if let Some(t) = self.polled {
                tokio::time::sleep_until(t + self.every).await;
            }
            self.polled = Some(tokio::time::Instant::now());
            let r = logs(self.link.as_ref(), &self.app, &self.role, &self.node, self.next_seq, self.max_bytes).await?;
            self.next_seq = self.next_seq.max(r.next_seq);
            if !r.lines.is_empty() || r.truncated {
                return Ok(r);
            }
        }
    }
}

/// The input side of [`Controller::watch`].
#[derive(Clone)]
pub struct StatusFeeder {
    link: Arc<dyn FleetLink>,
    shared: Arc<Shared>,
    feed: broadcast::Sender<StatusEvent>,
}

impl StatusFeeder {
    /// An `app.instance` event from `node`. Each app flushes at most every
    /// [`COALESCE`]; a flush sends the newest status of every instance that
    /// changed since the last one. Call inside a tokio runtime.
    pub fn instance(&self, node: &str, mut st: InstanceStatus) {
        st.node = node.to_owned();
        let key = (st.app.clone(), st.role.clone());
        lock(&self.shared.cache).instances.entry(node.to_owned()).or_default().insert(key, st.clone());
        let app = st.app.clone();
        let wait = {
            let mut gates = lock(&self.shared.gates);
            let g = gates.entry(app.clone()).or_default();
            g.pending.insert((node.to_owned(), st.role.clone()), st);
            if g.scheduled {
                return;
            }
            match g.last.map(|t| t.elapsed()) {
                Some(e) if e < COALESCE => {
                    g.scheduled = true;
                    Some(COALESCE - e)
                }
                _ => None,
            }
        };
        match wait {
            None => self.flush(&app),
            Some(d) => {
                let me = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(d).await;
                    me.flush(&app);
                });
            }
        }
    }

    fn flush(&self, app: &str) {
        let pending = {
            let mut gates = lock(&self.shared.gates);
            let g = gates.entry(app.to_owned()).or_default();
            g.scheduled = false;
            g.last = Some(Instant::now());
            std::mem::take(&mut g.pending)
        };
        for ((node, _), status) in pending {
            let _ = self.feed.send(StatusEvent::Instance { node, status });
        }
    }

    /// `node`'s connection dropped.
    pub fn node_down(&self, node: &str) { let _ = self.feed.send(StatusEvent::NodeReachable { node: node.to_owned(), reachable: false }); }

    /// `node` is (back) up: re-sync everything with `app.status` → `Snapshot`.
    pub async fn node_up(&self, node: &str) {
        let _ = self.feed.send(StatusEvent::NodeReachable { node: node.to_owned(), reachable: true });
        self.resync().await;
    }

    /// A full `status()` sent as a `Snapshot`.
    pub async fn resync(&self) {
        let s = collect(self.link.clone(), &self.shared).await;
        let _ = self.feed.send(StatusEvent::Snapshot(s));
    }

    /// Follow `node` over `conn`: subscribe to `app.instance` (HostConn
    /// re-sends topics after every reconnect), forward events, and re-sync
    /// on reconnect or a lagged event stream. `HostConn::subscribe`
    /// replaces the conn's topic list: a caller that subscribes other topics
    /// on the same conn must include [`TOPIC`]. Ends when the conn closes.
    pub fn follow(&self, node: &str, conn: HostConn) -> JoinHandle<()> {
        let (me, node) = (self.clone(), node.to_owned());
        tokio::spawn(async move {
            let mut events = conn.events();
            let mut state = conn.state();
            if let Err(e) = conn.subscribe(&[TOPIC.to_owned()]).await {
                tracing::debug!(%node, "status: subscribe: {e}");
            }
            let mut up = matches!(*state.borrow_and_update(), ConnState::Connected(_));
            loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Ok(ev) => {
                            if let Ok(st) = ev.decode::<AppInstance>() {
                                me.instance(&node, st);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => me.resync().await,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    ch = state.changed() => {
                        if ch.is_err() {
                            break;
                        }
                        let s = state.borrow_and_update().clone();
                        match s {
                            ConnState::Connected(_) if !up => {
                                up = true;
                                me.node_up(&node).await;
                            }
                            ConnState::Connected(_) => {}
                            ConnState::Connecting | ConnState::Reconnecting { .. } => {
                                if up {
                                    up = false;
                                    me.node_down(&node);
                                }
                            }
                            ConnState::Failed(_) | ConnState::Closed => {
                                if up {
                                    me.node_down(&node);
                                }
                                break;
                            }
                        }
                    }
                }
            }
        })
    }
}

/// `2h`, `5m`, `40s`, `3d`.
pub fn ago(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..172_800 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// One line per instance: `beads-fleet/worker@forge  running  2h  restarts 0  v 3f2a91c0`.
pub fn format_status(s: &FleetStatus) -> String { format_status_at(s, now_ms()) }

/// [`format_status`] at a given wall clock (columns aligned; placed but
/// missing instances as `missing`; a role on no machine as
/// `app/role  none  -  0 machines match <where>`; a reason, when any, last).
pub fn format_status_at(s: &FleetStatus, now_ms: u64) -> String {
    let mut rows: Vec<[String; 4]> = Vec::new();
    for a in &s.apps {
        for i in &a.instances {
            let live = matches!(i.state, InstanceState::Starting | InstanceState::Running | InstanceState::Unhealthy | InstanceState::Backoff | InstanceState::Scheduled);
            let up = if live && i.since_ms > 0 { ago(now_ms.saturating_sub(i.since_ms)) } else { "-".into() };
            let mut tail = format!("restarts {}  v {}", i.restarts, if i.version.is_empty() { "-" } else { &i.version });
            let held = i.reason.as_deref() == Some(HELD);
            if let Some(r) = i.reason.as_ref().filter(|_| !held) {
                tail.push_str("  ");
                tail.push_str(r);
            }
            // GH #13: `stopped (held)`; the whole role held with no instance left: `app/role@*`
            let state = if held { format!("{} (held)", i.state.as_str()) } else { i.state.as_str().into() };
            rows.push([format!("{}/{}@{}", i.app, i.role, i.node), state, up, tail]);
        }
        for (role, node) in &a.placed_but_missing {
            rows.push([format!("{}/{role}@{node}", a.name), "missing".into(), "-".into(), "placed, not reported".into()]);
        }
        for (role, why) in &a.empty_roles {
            rows.push([format!("{}/{role}", a.name), "none".into(), "-".into(), why.clone()]);
        }
    }
    let w: Vec<usize> = (0..3).map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for r in rows {
        out.push_str(&format!("{:<w0$}  {:<w1$}  {:<w2$}  {}\n", r[0], r[1], r[2], r[3], w0 = w[0], w1 = w[1], w2 = w[2]));
    }
    out
}

/// `in 5h` / `22h ago`.
fn rel(ms: u64, now: u64) -> String { if ms >= now { format!("in {}", ago(ms - now)) } else { format!("{} ago", ago(now - ms)) } }

/// `12s`, `2m 05s`, `1h 03m`, `340ms`.
pub fn took(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms}ms"),
        1000..60_000 => format!("{}s", ms / 1000),
        60_000..3_600_000 => format!("{}m {:02}s", ms / 60_000, ms / 1000 % 60),
        _ => format!("{}h {:02}m", ms / 3_600_000, ms / 60_000 % 60),
    }
}

/// `mmux apps jobs`: one row per scheduled job instance (job@machine, schedule, next, last,
/// result, took), then a `skipped:` / `failed:` line when there is one to explain. Times in `tz`.
pub fn format_jobs_at(s: &FleetStatus, now_ms: u64, tz: &mmux_fleet::schedule::TimeZone) -> String {
    let mut rows: Vec<[String; 6]> = vec![["JOB".into(), "SCHEDULE".into(), "NEXT".into(), "LAST RUN".into(), "RESULT".into(), "TOOK".into()]];
    let mut notes: Vec<(usize, String)> = Vec::new();
    for a in &s.apps {
        for i in a.instances.iter().filter(|i| i.job.is_some()) {
            let Some(j) = &i.job else { continue };
            let next = match (i.state, j.next_ms) {
                (InstanceState::Unknown, _) => "? (unreachable)".to_owned(),
                (_, Some(n)) => format!("{} ({})", mmux_fleet::schedule::clock_text(n, tz), rel(n, now_ms)),
                (_, None) => "never".to_owned(),
            };
            let (last, result, dur) = match &j.last {
                Some(r) => (
                    format!("{} ({})", mmux_fleet::schedule::clock_text(r.started_ms, tz), rel(r.started_ms, now_ms)),
                    match (r.result.as_str(), r.exit) {
                        ("failed", Some(c)) => format!("failed (exit {c})"),
                        ("failed", None) if r.signal.is_some() => format!("failed (signal {})", r.signal.unwrap_or_default()),
                        (x, _) if r.trigger == "caught_up" => format!("{x}, caught up"),
                        (x, _) if r.trigger == "manual" => format!("{x}, manual"),
                        (x, _) => x.to_owned(),
                    },
                    r.duration_ms.map_or_else(|| if r.result == "running" { took(now_ms.saturating_sub(r.started_ms)) } else { "-".into() }, took),
                ),
                None => ("never".into(), "-".into(), "-".into()),
            };
            let queued = if j.queued { " +1 queued" } else { "" };
            rows.push([format!("{}/{}@{}", i.app, i.role, i.node), j.text.clone(), next, last, format!("{result}{queued}"), dur]);
            let row = rows.len() - 1;
            if let Some(k) = j.last_skip.as_ref().filter(|k| j.last.as_ref().is_none_or(|r| k.started_ms >= r.started_ms)) {
                notes.push((row, format!("skipped {}: {}", mmux_fleet::schedule::clock_text(k.slot_ms, tz), k.reason.as_deref().unwrap_or("-"))));
            }
            if let Some(r) = j.last.as_ref().and_then(|r| r.reason.as_ref().map(|w| (r, w))) {
                notes.push((row, format!("{} run: {}", r.0.trigger.replace('_', " "), r.1)));
            }
            if i.job.is_some() && i.state == InstanceState::Failed && j.last.is_none() {
                notes.push((row, format!("not scheduled: {}", i.reason.as_deref().unwrap_or("-"))));
            }
        }
    }
    if rows.len() == 1 {
        return String::new();
    }
    let w: Vec<usize> = (0..5).map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for (n, r) in rows.iter().enumerate() {
        out.push_str(format!("{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}  {}", r[0], r[1], r[2], r[3], r[4], r[5], w0 = w[0], w1 = w[1], w2 = w[2], w3 = w[3], w4 = w[4]).trim_end());
        out.push('\n');
        for (_, t) in notes.iter().filter(|(row, _)| *row == n) {
            out.push_str(&format!("  └ {t}\n"));
        }
    }
    out
}

/// `1.2 KB`, `340 B`, `3.4 MB`.
fn size_text(b: u64) -> String {
    match b {
        0..1024 => format!("{b} B"),
        1024..1_048_576 => format!("{:.1} KB", b as f64 / 1024.0),
        _ => format!("{:.1} MB", b as f64 / 1_048_576.0),
    }
}

/// `mmux apps jobs <app> --history`: one row per run or skip (oldest first), then why for the
/// ones that have a reason. Times in `tz`.
pub fn format_history_at(runs: &[JobRun], app: &str, now_ms: u64, tz: &mmux_fleet::schedule::TimeZone) -> String {
    if runs.is_empty() {
        return String::new();
    }
    let clock = |ms: u64| mmux_fleet::schedule::clock_text(ms, tz);
    let mut rows: Vec<[String; 8]> = vec![["RUN".into(), "JOB".into(), "WHY".into(), "SLOT".into(), "STARTED".into(), "RESULT".into(), "TOOK".into(), "OUTPUT".into()]];
    let mut notes: Vec<(usize, String)> = Vec::new();
    for r in runs {
        let result = match (r.result.as_str(), r.exit, r.signal) {
            ("failed", Some(c), _) => format!("failed (exit {c})"),
            (x, None, Some(sig)) if x != "ok" => format!("{x} (signal {sig})"),
            (x, _, _) => x.to_owned(),
        };
        let took = match r.duration_ms {
            Some(d) if r.result != "skipped" => took(d),
            None if r.result == "running" => took(now_ms.saturating_sub(r.started_ms)),
            _ => "-".into(),
        };
        let output = match (&r.log, r.truncated) {
            (Some(_), true) => format!("{} (cut)", size_text(r.log_bytes)),
            (Some(_), false) => size_text(r.log_bytes),
            (None, _) => "-".into(),
        };
        let why = match r.trigger.as_str() {
            "caught_up" => "catch-up",
            "manual" => "apps run",
            t => t,
        };
        rows.push([r.id.clone(), format!("{app}/{}@{}", r.role, r.node), why.into(), clock(r.slot_ms), clock(r.started_ms), result, took, output]);
        if let Some(w) = &r.reason {
            notes.push((rows.len() - 1, w.clone()));
        }
    }
    let w: Vec<usize> = (0..7).map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for (n, r) in rows.iter().enumerate() {
        let line = format!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}  {:<w5$}  {:<w6$}  {}",
            r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], w0 = w[0], w1 = w[1], w2 = w[2], w3 = w[3], w4 = w[4], w5 = w[5], w6 = w[6]
        );
        out.push_str(line.trim_end());
        out.push('\n');
        for (_, t) in notes.iter().filter(|(row, _)| *row == n) {
            out.push_str(&format!("  └ {t}\n"));
        }
    }
    out
}

/// `mmux apps jobs <app>.<role> --log`: a header about the run, then its stored output
/// (`err`/`sup` lines tagged). Times in `tz`.
pub fn format_run_log(res: &AppLogsResult, app: &str, tz: &mmux_fleet::schedule::TimeZone) -> String {
    let mut out = String::new();
    if let Some(r) = &res.run {
        let exit = match (r.exit, r.signal) {
            (Some(c), _) => format!(", exit {c}"),
            (None, Some(s)) => format!(", signal {s}"),
            _ => String::new(),
        };
        let took = r.duration_ms.map(|d| format!(", {}", took(d))).unwrap_or_default();
        let cut = if r.truncated { format!("; {} written, middle dropped", size_text(r.log_bytes)) } else { String::new() };
        out.push_str(&format!("run {} of {app}/{}@{}: {} ({}) at {}{exit}{took}; version {}{cut}\n", r.id, r.role, r.node, r.result, r.trigger.replace('_', " "), mmux_fleet::schedule::clock_text(r.started_ms, tz), r.version));
        if let Some(w) = &r.reason {
            out.push_str(&format!("  └ {w}\n"));
        }
    }
    if res.lines.is_empty() {
        out.push_str("(no stored output: none written, or pruned by retention)\n");
    }
    for l in &res.lines {
        let tag = match l.stream {
            mmux_proto::fleet::LogStream::Err => "err| ",
            mmux_proto::fleet::LogStream::Sup => "sup| ",
            _ => "",
        };
        out.push_str(&format!("{tag}{}\n", l.text));
    }
    out
}
