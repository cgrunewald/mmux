//! Fleet apps on this daemon (harness/apps/CONTRACTS.md §7–§9): the registry
//! that routes every fleet method (`mmux_proto::fleet`) to its module.
//!
//! ```text
//!  Daemon::dispatch ─► Daemon::apps_call ─► fleet::decode
//!     fleet.*  ─► fleetdocs (identity, enroll, push, docs, get)     facts ─► facts::collect
//!     app.*    ─► supervisor (status, logs, restart, start, stop)   app.ui.request ─► (f16)
//!     bundle.* ─► bundles (have, put, commit, activate, list, remove)
//!     bus.forward ─► Bus::forward (f17)        net.status / net.path ─► Daemon.net (f22)
//!  fleet.push accepted ─► Apps::on_docs_changed ─► Apps::reconcile (f02)
//!  app socket (one per instance) ─► appsock ─► Bus::publish_app / AppSink (bus.serve)
//! ```
//!
//! `[apps] enabled = false` in daemon.toml: every method above fails
//! `UnknownMethod` with reason `old_daemon`, as an old daemon would.
//!
//! | module | bead |
//! | --- | --- |
//! | this file (glue: routing, reconcile) | f02 |
//! | [`compat`] | f03 (final here) |
//! | [`facts`] | f08 |
//! | [`supervisor`] | f09 |
//! | [`bundles`] | f10 |
//! | [`appsock`] | f16 |
//! | [`fleetdocs`] | f18 |
//! | [`state`] | f19 |
//! | [`streams`] | f24 |
//! | [`secrets`] | f26 |

pub mod appsock;
pub mod blobs; // fleet blobs (docs/apps.md §16)
pub mod bundles;
pub mod compat;
pub mod controlsink; // f45
pub mod facts;
pub mod fleetdocs;
pub mod jobruns; // scheduled jobs: durable run history + stored run output (retention, redaction)
pub mod jobs; // scheduled job roles (schedule + run): the scheduler, durable state, runs
pub mod localpolicy; // f44
pub mod loginpath; // GH #10: Mac services and jobs get the user's login-shell PATH
pub mod remotecall; // f55
pub mod secrets;
pub mod secretserve; // f46
pub mod state;
pub mod streams;
pub mod supervisor;
pub mod uicommands; // f63: ui.commands.run on the UI node (§19.3)

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::Duration,
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{self as wire, fleet_error, reason, AppStatusResult, FleetCall, InstanceState},
    methods::{Call, Empty},
    value::Value,
};

use crate::{
    bus::{Bus, BusSink},
    daemon::{ok, rpc, Config, Daemon},
    server::ConnCtx,
};

/// The bus sink source name app instances register under.
pub const SINK_SOURCE: &str = "apps";

/// The bus sink source of the `mmux.bundle.*` sink (f10).
pub const BUNDLE_SINK_SOURCE: &str = "bundles";

/// `health = "req:<topic>"` (f09): a request with the app's identity straight
/// into the instance's app sink (the daemon asks its own instance; no relay).
struct SinkProbe {
    apps: Weak<Apps>,
}

#[async_trait::async_trait]
impl supervisor::HealthProbe for SinkProbe {
    async fn request(&self, app: &str, role: &str, topic: &str, timeout: Duration) -> Result<(), String> {
        let apps = self.apps.upgrade().ok_or("daemon gone")?;
        let sink = apps.sinks.lock().unwrap().iter().find(|s| s.ident().app == app && s.ident().role == role).cloned().ok_or_else(|| format!("{app}/{role} has no app socket"))?;
        let node = apps.bus.node();
        let msg = mmux_proto::relay::BusMsg {
            id: ulid::Ulid::new().to_string(),
            app: app.to_owned(),
            topic: topic.to_owned(),
            kind: mmux_proto::relay::BusKind::Request,
            from: node.clone(),
            to: Some(node),
            ttl_ms: timeout.as_millis() as u64,
            sent_ms: crate::now_ms(),
            ..Default::default()
        };
        if !sink.accepts(&msg) || !sink.serve().iter().any(|p| mmux_proto::relay::topic_matches(p, topic)) {
            return Err(format!("{app}/{role} does not serve {topic}"));
        }
        match tokio::time::timeout(timeout, sink.request(&msg)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(e.message),
            Err(_) => Err(format!("no reply within {} ms", timeout.as_millis())),
        }
    }
}

/// `(app, role)`.
type InstanceKey = (String, String);

/// One instance [`Apps::reconcile`] wants on this node.
struct Planned {
    ident: appsock::AppIdent,
    spec: supervisor::InstanceSpec,
    /// A scheduled job role: the jobs scheduler runs it, not the supervisor.
    job: Option<mmux_fleet::Schedule>,
}

/// One instance reconcile started: its bundle version, `[config]` values and bound app socket.
struct Placed {
    version: String,
    /// The values it was started with (`MMUX_CONFIG_*`, `app.hello`): a change restarts a service.
    config: serde_json::Value,
    socket: appsock::AppSocket,
}

/// The apps registry: one per daemon (`Daemon.apps`).
pub struct Apps {
    enabled: bool,
    bus: Arc<Bus>,
    /// `<runtime_dir>/apps`: instance sockets.
    runtime_dir: PathBuf,
    /// `<state_dir>/apps`: per-app state.
    state_dir: PathBuf,
    pub fleetdocs: fleetdocs::FleetDocs,
    pub supervisor: Arc<supervisor::Supervisor>,
    /// Scheduled job roles placed here.
    pub jobs: Arc<jobs::Jobs>,
    pub bundles: bundles::BundleStore,
    pub state: state::AppStates,
    pub secrets: secrets::Secrets,
    pub streams: streams::Streams,
    /// Content-addressed blobs (docs/apps.md §16).
    pub blobs: blobs::Blobs,
    /// App bus sinks of bound instance sockets ([`appsock::AppSocket::bind`]).
    sinks: Mutex<Vec<Arc<appsock::AppSink>>>,
    /// The owning daemon ([`Apps::bind`]): app sockets need it.
    daemon: OnceLock<Weak<Daemon>>,
    /// Instances reconcile placed here; the lock serializes reconciles.
    placed: tokio::sync::Mutex<BTreeMap<InstanceKey, Placed>>,
    /// Stopped by `app.stop`: reconcile leaves them down until `app.start`.
    held: Mutex<BTreeSet<InstanceKey>>,
    /// A reconcile is waiting for the first relay attach (the node name).
    awaiting_node: AtomicBool,
}

impl Apps {
    /// Build the registry for a daemon with `cfg`. Creates no directories:
    /// each store creates its own on first write.
    pub fn new(cfg: &Config, bus: Arc<Bus>) -> Arc<Apps> {
        // hooks and plugins live in `<data_dir>`; bundles too (`<data_dir>/bundles`, `<data_dir>/apps`)
        let data_dir = cfg.plugins_dir.as_deref().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(crate::paths::data_dir);
        let runtime_dir = cfg.runtime_dir().join("apps");
        let state_dir = cfg.state_dir.join("apps");
        let node = {
            let bus = bus.clone();
            Arc::new(move || bus.node()) as supervisor::NodeFn
        };
        facts::serve(&bus); // f08: mmux.facts.* requests answered from fleet.facts
        Arc::new(Apps {
            enabled: cfg.daemon.apps.enabled,
            runtime_dir,
            fleetdocs: fleetdocs::FleetDocs::open(&cfg.state_dir),
            supervisor: supervisor::Supervisor::with_opts(cfg.socket.clone(), node, supervisor::SupervisorOpts { backoff_base_ms: cfg.daemon.apps.restart_backoff_ms.max(1), health_grace_ms: cfg.daemon.apps.health_grace_ms, ..Default::default() }), // f41: [apps] restart_backoff_ms, health_grace_ms
            jobs: jobs::Jobs::new(state_dir.clone(), cfg.socket.clone(), { let bus = bus.clone(); Arc::new(move || bus.node()) as supervisor::NodeFn }, supervisor::STOP_GRACE.as_millis() as u64),
            bundles: bundles::BundleStore::open(&data_dir),
            state: state::AppStates::new(&state_dir),
            secrets: secrets::Secrets::new(),
            streams: streams::Streams::new(),
            blobs: blobs::Blobs::new(&data_dir, &cfg.daemon.apps),
            state_dir,
            bus,
            sinks: Mutex::new(Vec::new()),
            daemon: OnceLock::new(),
            placed: tokio::sync::Mutex::new(BTreeMap::new()),
            held: Mutex::new(BTreeSet::new()),
            awaiting_node: AtomicBool::new(false),
        })
    }

    /// Remember the owning daemon (app sockets hold a `Weak<Daemon>`).
    /// Called once in `Daemon::new`, before the boot reconcile.
    pub fn bind(&self, d: &Arc<Daemon>) {
        let _ = self.daemon.set(Arc::downgrade(d));
        self.fleetdocs.boot(d); // f18: bus signer, verifier, mmux.fleet.* topics
        localpolicy::install(&self.bus, &self.fleetdocs); // f44: signed Policy + Placement on the bus (local talk check, fence); none → app messages denied
        self.supervisor.set_emit(supervisor::event_emitter(d.events.clone())); // f09: topic app.instance to subscribers
        self.jobs.set_emit(supervisor::event_emitter(d.events.clone())); // job roles: scheduled / running / failed on app.instance
        self.jobs.set_secrets(Arc::new(self.secrets.handed())); // job output (live + stored): secret values handed to the app → ***
        self.supervisor.set_probe(Arc::new(SinkProbe { apps: Arc::downgrade(&d.apps) })); // f09: req:<topic> health checks
        self.bundles.recover(); // f10: boot recovery (stale staging / tmp files, GC sweep)
        self.state.boot(d); // f19: mmux.kv.* / mmux.queue.* bus sink, 1 s queue expiry
        self.blobs.boot(d); // §16: mmux.blob.* bus sink (holders serve reads), the gc loop
        controlsink::serve(d); // f45: mmux.app.status|logs|restart|start|stop, mmux.net.status|path, mmux.fleet.identity over the bus (control node only; never fleet.enroll)
        remotecall::serve(d); // f55: mmux.call (every app-socket method on any node, authorized here)
        crate::agents::sessions::serve_bus(d); // f49: mmux.agents.<method> from the control node (the user)
        uicommands::serve(d); // f63: mmux.ui.commands.done from the UI (completes ui.commands.run)
        secretserve::serve(d); // f46: mmux.secret.get from the shared secrets.json, while this node is the roster's control node
        {
            // f10: mmux.bundle.<op> over the bus, for the roster's control node; activate → reconcile
            let (roster_of, on_act) = (Arc::downgrade(&d.apps), Arc::downgrade(&d.apps));
            let is_control: bundles::ControlFn = Arc::new(move |node: &str| bundles::is_control(roster_of.upgrade().and_then(|a| a.fleetdocs.roster()).as_ref().map(|(_, r)| r), node));
            let on_activate: bundles::ActivatedFn = Arc::new(move || {
                if let Some(a) = on_act.upgrade() {
                    a.reconcile();
                }
            });
            self.bus.set_sinks(BUNDLE_SINK_SOURCE, vec![bundles::BundleSink::new(self.bundles.clone(), is_control, Some(on_activate)) as Arc<dyn BusSink>]);
        }
    }

    /// Every instance here: the supervisor's services, then the scheduled jobs (sorted by app, role).
    pub fn instances(&self) -> Vec<mmux_proto::fleet::InstanceStatus> {
        let mut v = self.supervisor.status();
        v.extend(self.jobs.status());
        v.sort_by(|a, b| (&a.app, &a.role).cmp(&(&b.app, &b.role)));
        v
    }

    /// An instance's log: the supervisor's ring, else the job's. `None` = neither here.
    pub fn instance_logs(&self, app: &str, role: &str, since_seq: u64, max_bytes: u64) -> Option<mmux_proto::fleet::AppLogsResult> {
        self.supervisor.logs(app, role, since_seq, max_bytes).or_else(|| self.jobs.logs(app, role, since_seq, max_bytes))
    }

    /// `health.ok` from an instance's app socket (`health = "push"`). // f09
    pub fn health_ok(&self, app: &str, role: &str) -> bool { self.supervisor.health_ok(app, role) }

    /// `[apps] enabled` in daemon.toml.
    pub fn enabled(&self) -> bool { self.enabled }

    /// `<runtime_dir>/apps`.
    pub fn runtime_dir(&self) -> &Path { &self.runtime_dir }

    /// `<state_dir>/apps`.
    pub fn state_dir(&self) -> &Path { &self.state_dir }

    /// The instance socket path `<runtime_dir>/apps/<app>.<role>.sock` (CONTRACTS §7.1).
    pub fn socket_path(&self, app: &str, role: &str) -> PathBuf { self.runtime_dir.join(format!("{app}.{role}.sock")) }

    /// The instance state dir `<state_dir>/apps/<app>/data` (CONTRACTS §7.1).
    pub fn instance_state_dir(&self, app: &str) -> PathBuf { self.state_dir.join(app).join("data") }

    /// A doc was accepted by `fleet.push`: re-plan this node.
    pub fn on_docs_changed(&self) {
        // stub: f18 emits topic fleet.docs, f22 re-applies the network doc
        localpolicy::install(&self.bus, &self.fleetdocs); // f44: new Policy / Placement versions apply to local delivery at once
        self.secrets.prune(&self.state_dir, self.fleetdocs.policy().map(|(_, p)| p).as_ref(), &self.bus.node()); // f26: revoked grants drop persisted secrets
        if let Some(d) = self.daemon.get().and_then(Weak::upgrade) { d.net.reload(); } // f22: re-apply the network doc (sessions, routes, gateway)
        self.reconcile();
    }

    /// Start what the newest placement puts on this node, stop what left
    /// (CONTRACTS §7.3.5). Called at boot and on every doc change / bundle
    /// activation. Runs in the background (reconciles are serialized); before
    /// the first relay attach the node name is unknown, so one task waits for it.
    pub fn reconcile(&self) {
        if !self.enabled {
            return;
        }
        let Some(d) = self.daemon.get().and_then(Weak::upgrade) else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if self.bus.node().is_empty() {
            if self.awaiting_node.swap(true, Ordering::SeqCst) {
                return; // one waiter is enough: it reconciles with the newest docs
            }
            let weak = Arc::downgrade(&d);
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let Some(d) = weak.upgrade() else { return };
                    if !d.bus.node().is_empty() {
                        d.apps.awaiting_node.store(false, Ordering::SeqCst);
                        d.apps.reconcile_now(&d).await;
                        return;
                    }
                }
            });
            return;
        }
        rt.spawn(async move { d.apps.reconcile_now(&d).await });
    }

    /// One reconcile pass: placement ∩ this node ∩ active bundles → bound app
    /// socket + `supervisor.ensure`; placed instances no longer wanted (left
    /// the placement, fenced, new version, `app.stop`) → `supervisor.stop` and
    /// their socket (and bus sink) dropped.
    pub async fn reconcile_now(&self, d: &Arc<Daemon>) {
        let mut placed = self.placed.lock().await;
        let node = self.bus.node();
        let want = if node.is_empty() { BTreeMap::new() } else { self.planned(&node) };
        tracing::debug!(node = %node, wanted = want.len(), placed = placed.len(), "apps: reconcile");
        // live settings (`mmux apps config`): a job takes new values at its next run (its spec and its
        // socket's hello now); a service restarts with them (below: stopped here, started again).
        // Instances whose values are the same are left alone.
        let mut reconfigured: BTreeSet<InstanceKey> = BTreeSet::new();
        for (key, p) in placed.iter_mut() {
            let Some(w) = want.get(key).filter(|w| w.spec.version == p.version && w.ident.config != p.config) else { continue };
            let (old, new) = (p.config.as_object().cloned().unwrap_or_default(), w.ident.config.as_object().cloned().unwrap_or_default());
            let changed = mmux_fleet::config::changes(&old, &new).join(", ");
            if let Some(sch) = w.job.clone().filter(|_| self.jobs.has(&key.0, &key.1)) {
                tracing::info!(app = %key.0, role = %key.1, %changed, "apps: settings changed; the job uses them from its next run");
                self.jobs.note(&key.0, &key.1, &format!("settings changed: {changed} (from the next run)"));
                p.socket.set_config(w.ident.config.clone());
                p.config = w.ident.config.clone();
                self.jobs.ensure(w.spec.clone(), sch);
                continue;
            }
            tracing::info!(app = %key.0, role = %key.1, %changed, "apps: settings changed; restarting");
            self.supervisor.note(&key.0, &key.1, &format!("settings changed: {changed}; restarting"));
            reconfigured.insert(key.clone());
        }
        let gone: Vec<InstanceKey> = placed.iter().filter(|(k, p)| reconfigured.contains(*k) || want.get(*k).is_none_or(|w| w.spec.version != p.version)).map(|(k, _)| k.clone()).collect();
        for key in gone {
            if self.jobs.has(&key.0, &key.1) {
                if want.contains_key(&key) {
                    self.jobs.stop(&key.0, &key.1, "a new version is active").await; // its schedule state carries over
                } else {
                    tracing::info!(app = %key.0, role = %key.1, "apps: job no longer placed here");
                    self.jobs.remove(&key.0, &key.1).await;
                }
                placed.remove(&key);
                continue;
            }
            if !reconfigured.contains(&key) {
                tracing::info!(app = %key.0, role = %key.1, "apps: stopping (no longer placed here)");
            }
            if let Err(e) = self.supervisor.stop(&key.0, &key.1).await {
                tracing::debug!(app = %key.0, role = %key.1, err = %e, "apps: stop");
            }
            placed.remove(&key); // drops the socket + bus sink
        }
        if !want.is_empty() {
            loginpath::warm().await; // GH #10: capture the login-shell PATH off the runtime threads before a job or service spawns
        }
        let running: BTreeMap<InstanceKey, InstanceState> = self.supervisor.status().into_iter().map(|s| ((s.app, s.role), s.state)).collect();
        for (key, plan) in want {
            let up = match plan.job {
                Some(_) => self.jobs.version(&key.0, &key.1).is_some_and(|v| v == plan.spec.version),
                None => matches!(running.get(&key), Some(InstanceState::Starting | InstanceState::Running | InstanceState::Unhealthy | InstanceState::Backoff)),
            };
            if placed.contains_key(&key) && up {
                continue;
            }
            if !placed.contains_key(&key) {
                let socket = match appsock::AppSocket::bind(Arc::downgrade(d), plan.ident.clone(), &plan.spec.socket) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(app = %key.0, role = %key.1, socket = %plan.spec.socket.display(), err = %e, "apps: app socket bind failed");
                        continue;
                    }
                };
                placed.insert(key.clone(), Placed { version: plan.spec.version.clone(), config: plan.ident.config.clone(), socket });
            }
            if let Some(sch) = plan.job {
                tracing::info!(app = %key.0, role = %key.1, version = %plan.spec.version, "apps: scheduling job");
                self.jobs.ensure(plan.spec, sch);
                continue;
            }
            tracing::info!(app = %key.0, role = %key.1, version = %plan.spec.version, "apps: starting");
            if let Err(e) = self.supervisor.ensure(plan.spec).await {
                tracing::warn!(app = %key.0, role = %key.1, err = %e, "apps: start failed");
            }
        }
    }

    /// The instances the newest placement puts on `node` whose bundle is the
    /// active one here, minus the `app.stop`-held ones.
    fn planned(&self, node: &str) -> BTreeMap<InstanceKey, Planned> {
        let mut out = BTreeMap::new();
        let Some((_, placement)) = self.fleetdocs.placement() else { return out };
        let consent = self.fleetdocs.policy().map(|(_, p)| p.consent).unwrap_or_default();
        let held = self.held.lock().unwrap().clone();
        for (app, ap) in &placement.apps {
            // fenced (committed = false) roles do not run (CONTRACTS §9.6)
            let roles: Vec<&String> = ap.roles.iter().filter(|(_, rp)| rp.committed && rp.nodes.iter().any(|n| n == node)).map(|(r, _)| r).collect();
            if roles.is_empty() {
                continue;
            }
            let Some(tree) = self.bundles.active(app) else {
                tracing::debug!(%app, "apps: placed here but no active bundle yet");
                continue;
            };
            let wanted = ap.bundle_for(node);
            if !wanted.is_empty() && wanted != tree {
                tracing::debug!(%app, "apps: placement wants bundle {wanted:.8}, active is {tree:.8}; waiting");
                continue;
            }
            let dir = self.bundles.bundle_dir(app, &tree);
            let manifest = match compat::load_any(&dir) {
                Ok(m) => m,
                Err(diags) => {
                    tracing::warn!(%app, tree = &tree[..tree.len().min(8)], err = %diags.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "), "apps: active bundle manifest invalid");
                    continue;
                }
            };
            let version = tree[..8].to_owned();
            // the bundle's values under the placement's live settings (`mmux apps config`), for this machine
            let config = mmux_fleet::config::effective(&manifest, Some(ap), node);
            let grants: Vec<String> = consent
                .get(app)
                .map(|c| c.grants.get(node).into_iter().flatten().filter(|g| !c.revoked.contains(&(node.to_owned(), (*g).clone()))).map(ToString::to_string).collect())
                .unwrap_or_default();
            for role in roles {
                let key = (app.clone(), role.clone());
                if held.contains(&key) {
                    continue;
                }
                let Some(r) = manifest.roles.get(role) else {
                    tracing::warn!(%app, %role, "apps: placed role is not in the active bundle's manifest");
                    continue;
                };
                let service = match &r.run { Some(run) if r.is_job() => run.as_service(), _ => r.service.clone() }; // a job role runs `run` (never restarted)
                let mut env: BTreeMap<String, String> = self.daemon.get().and_then(Weak::upgrade).map(|d| d.cfg.pane_env.iter().cloned().chain(service.env.clone()).collect()).unwrap_or_else(|| service.env.clone()); // f38: Config.pane_env (in-process test daemons: own HOME/XDG) under the manifest env
                for (k, v) in &config {
                    env.insert(format!("MMUX_CONFIG_{}", k.to_uppercase()), v.as_str().map_or_else(|| v.to_string(), str::to_owned));
                }
                let ident = appsock::AppIdent {
                    app: app.clone(),
                    role: role.clone(),
                    node: node.to_owned(),
                    version: version.clone(),
                    config: serde_json::Value::Object(config.clone()),
                    grants: grants.clone(),
                    serve: r.serve.clone(),
                    on: r.on.clone(),
                    streams: r.streams.clone(), // f24
                };
                let spec = supervisor::InstanceSpec {
                    app: app.clone(),
                    role: role.clone(),
                    version: version.clone(),
                    dir: dir.clone(),
                    service,
                    env,
                    socket: self.socket_path(app, role),
                    state_dir: self.instance_state_dir(app),
                    ready_gate: !r.serve.is_empty(), // f41: starting until the service serves its declared topics
                };
                out.insert(key, Planned { ident, spec, job: r.schedule.clone() });
            }
        }
        out
    }

    /// Register an instance's bus sink (the app socket does this at bind).
    pub(crate) fn add_sink(&self, sink: Arc<appsock::AppSink>) {
        self.sinks.lock().unwrap().push(sink);
        self.push_sinks();
    }

    /// Drop an instance's bus sink (the app socket does this when dropped).
    pub(crate) fn remove_sink(&self, sink: &Arc<appsock::AppSink>) {
        self.sinks.lock().unwrap().retain(|s| !Arc::ptr_eq(s, sink));
        self.push_sinks();
    }

    fn push_sinks(&self) {
        let sinks: Vec<Arc<dyn BusSink>> = self.sinks.lock().unwrap().iter().map(|s| s.clone() as Arc<dyn BusSink>).collect();
        self.bus.set_sinks(SINK_SOURCE, sinks);
    }

    /// One decoded fleet method.
    async fn call(&self, d: &Arc<Daemon>, conn: &Arc<ConnCtx>, call: FleetCall) -> Result<Value, RpcError> {
        let _ = self.daemon.get_or_init(|| Arc::downgrade(d));
        match call {
            FleetCall::Identity => ok(&self.fleetdocs.identity(&self.bus.node(), d.advertised_caps())),
            FleetCall::Enroll(p) => ok(&self.fleetdocs.enroll(d, conn, p)?), // f18: caller check, machine key, signer
            FleetCall::ReplaceKey(p) => ok(&self.fleetdocs.replace_key(d, conn, p)?), // gh-47m: enroll --replace-key (same caller check)
            FleetCall::Push(p) => ok(&self.fleetdocs.push(d, conn, p)?), // f18: caller check; any change → on_docs_changed + event
            FleetCall::Docs => ok(&self.fleetdocs.docs()),
            FleetCall::Get(p) => ok(&self.fleetdocs.get(&p)?),
            FleetCall::Facts => ok(&tokio::task::spawn_blocking(facts::collect).await.map_err(|e| rpc(ErrorCode::Internal, format!("fleet.facts: {e}")))?), // f08: collect can block ~500 ms
            FleetCall::AppStatus(p) => {
                let instances = self.instances().into_iter().filter(|i| p.app.as_deref().is_none_or(|a| a == i.app)).collect();
                self.state.with_queues(ok(&AppStatusResult { instances })?, p.app.as_deref()).await // f19: + queues [{app, name, stats}]
            }
            FleetCall::AppLogs(p) => {
                let r = match p.run.as_deref() {
                    // a scheduled job's stored run output (`mmux apps jobs <app>.<role> --log`)
                    Some(run) => self.jobs.run_log(&p.app, &p.role, run, p.since_seq),
                    None => self.instance_logs(&p.app, &p.role, p.since_seq, p.max_bytes),
                };
                let what = match p.run.as_deref() {
                    Some(run) => format!("no stored run {run} of job {}/{} on this node", p.app, p.role),
                    None => format!("no instance {}/{} on this node", p.app, p.role),
                };
                ok(&r.ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, what))?)
            }
            FleetCall::AppRestart(p) => {
                tracing::info!(app = %p.app, role = p.role.as_deref().unwrap_or("*"), "apps: app.restart");
                for role in self.roles_of(&p) {
                    if self.jobs.has(&p.app, &role) {
                        continue; // a job has no process to restart (`app.run` fires it)
                    }
                    self.supervisor.restart(&p.app, &role).await?;
                }
                ok(&Empty {})
            }
            FleetCall::AppStop(p) => {
                tracing::info!(app = %p.app, role = p.role.as_deref().unwrap_or("*"), "apps: app.stop (held until app.start)");
                for role in self.roles_of(&p) {
                    self.held.lock().unwrap().insert((p.app.clone(), role.clone()));
                    if self.jobs.has(&p.app, &role) {
                        self.jobs.remove(&p.app, &role).await; // paused: `app.start` sets it up again from then
                        continue;
                    }
                    self.supervisor.stop(&p.app, &role).await?;
                }
                ok(&Empty {})
            }
            FleetCall::AppStart(p) => {
                // start = un-hold, then reconcile (only placed instances start)
                tracing::info!(app = %p.app, role = p.role.as_deref().unwrap_or("*"), "apps: app.start");
                self.held.lock().unwrap().retain(|(a, r)| *a != p.app || p.role.as_ref().is_some_and(|role| role != r));
                self.reconcile_now(d).await;
                ok(&Empty {})
            }
            FleetCall::AppRun(p) => ok(&self.jobs.fire_now(&p.app, &p.role)?),
            FleetCall::AppJobRuns(p) => ok(&mmux_proto::fleet::AppJobRunsResult { runs: self.jobs.history(&p.app, p.role.as_deref(), p.limit) }),
            FleetCall::AppUiRequest(p) => {
                // f34: a bus request to role:<app>/<role> as app `p.app`, from this node; only on the roster's control node (the Mac)
                let node = self.bus.node();
                if !bundles::is_control(self.fleetdocs.roster().as_ref().map(|(_, r)| r), &node) { return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, "app.ui.request is for the fleet's control node")); } // f34
                let bp = mmux_proto::relay::BusPublishParams { topic: p.topic, kind: mmux_proto::relay::BusKind::Request, to: Some(format!("{}{}/{}", wire::ROLE_PREFIX, p.app, p.role)), data: p.data, timeout_ms: p.timeout_ms, key: p.key, ..Default::default() }; // f34
                let r = self.bus.publish_app(crate::bus::AppOrigin { app: p.app, role: String::new(), node, conn: conn.id }, bp).await?; // f34
                ok(&wire::AppUiRequestResult { reply: r.reply.unwrap_or(Value::Nil) }) // f34
            }
            FleetCall::BundleHave(p) => ok(&self.bundles.have(&p)?),
            FleetCall::BundlePut(p) => {
                self.bundles.put(&p)?;
                ok(&Empty {})
            }
            FleetCall::BundleCommit(p) => {
                // f10: commit reads + writes every file; off the async workers
                let store = self.bundles.clone();
                ok(&tokio::task::spawn_blocking(move || store.commit(&p)).await.map_err(|e| rpc(ErrorCode::Internal, format!("bundle.commit: {e}")))??)
            }
            FleetCall::BundleActivate(p) => {
                let info = self.bundles.activate(&p)?;
                self.reconcile();
                ok(&info)
            }
            FleetCall::BundleList(p) => ok(&self.bundles.list(&p)?),
            FleetCall::BundleRemove(p) => {
                self.bundles.remove(&p)?;
                if p.tree.is_none() {
                    tracing::info!(app = %p.app, "apps: app removed (apps rm)");
                    self.jobs.purge(&p.app).await; // apps rm: job state, run history and stored output go too (rollback keeps them)
                    self.blobs.purge(&p.app); // apps rm: the app's blob refs here (files at the next gc)
                }
                ok(&Empty {})
            }
            FleetCall::BusForward(p) => ok(&self.bus.forward(conn, p).await?),
            FleetCall::NetStatus => ok(&d.net.status(&self.bus.node())),
            FleetCall::NetPath(p) => ok(&d.net.path(&p).await?),
        }
    }

    /// `role: None` = every role of the app running here.
    fn roles_of(&self, p: &wire::AppTargetParams) -> Vec<String> {
        match &p.role {
            Some(r) => vec![r.clone()],
            None => {
                let mut v: Vec<String> = self.instances().into_iter().filter(|i| i.app == p.app).map(|i| i.role).collect();
                v.dedup();
                v
            }
        }
    }
}

impl Daemon {
    /// Fleet methods (`mmux_proto::fleet`): `None` = not one of them.
    /// `[apps] enabled = false` → `UnknownMethod` reason `old_daemon`.
    pub async fn apps_call(self: &Arc<Self>, conn: &Arc<ConnCtx>, call: &Call) -> Option<Result<Value, RpcError>> {
        if let Some(r) = self.apps.streams.relay_call(self, conn, call) { return Some(r); } // f24: relay.stream (relay-only)
        if let Some(r) = crate::logs::control_call(self, conn, call).await { return Some(r); } // docs/logging.md: logs.* (the user)
        if let Some(r) = self.apps.blobs.control_call(self, conn, call).await { return Some(r); } // §16: blobs.* (mmux blobs, the Mac's panel blob URLs)
        if let Some(r) = crate::agents::sessions::control_call(self, conn, call).await { return Some(r); } // f49: agents.* sessions (control socket = the user)
        if let Some(r) = crate::agents::hookcmd::control_call(self, conn, call).await { return Some(r); } // f50: agents.hook (mmuxd agent-hook)
        let fc = match wire::decode(call)? {
            Ok(c) => c,
            Err(e) => return Some(Err(e.to_rpc())),
        };
        if !self.apps.enabled() {
            return Some(Err(fleet_error(ErrorCode::UnknownMethod, reason::OLD_DAEMON, format!("{} is not served: [apps] enabled = false on this mmuxd", call.method()))));
        }
        let r = self.apps.call(self, conn, fc).await;
        if let Err(e) = &r {
            tracing::debug!(method = call.method(), conn = conn.id, err = %e, "apps: fleet call failed");
        }
        Some(r)
    }
}
