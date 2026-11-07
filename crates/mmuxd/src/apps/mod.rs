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
pub mod bundles;
pub mod compat;
pub mod facts;
pub mod fleetdocs;
pub mod secrets;
pub mod state;
pub mod streams;
pub mod supervisor;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{self as wire, fleet_error, reason, AppStatusResult, FleetCall},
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
    pub bundles: bundles::BundleStore,
    pub state: state::AppStates,
    pub secrets: secrets::Secrets,
    pub streams: streams::Streams,
    /// App bus sinks of bound instance sockets ([`appsock::AppSocket::bind`]).
    sinks: Mutex<Vec<Arc<appsock::AppSink>>>,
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
        Arc::new(Apps {
            enabled: cfg.daemon.apps.enabled,
            runtime_dir,
            fleetdocs: fleetdocs::FleetDocs::open(&cfg.state_dir),
            supervisor: supervisor::Supervisor::new(cfg.socket.clone(), node),
            bundles: bundles::BundleStore::open(&data_dir),
            state: state::AppStates::new(&state_dir),
            secrets: secrets::Secrets::new(),
            streams: streams::Streams::new(),
            state_dir,
            bus,
            sinks: Mutex::new(Vec::new()),
        })
    }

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
        // stub: f02 (+ f18 emits topic fleet.docs, f22 re-applies the network doc)
        self.reconcile();
    }

    /// Start what the newest placement puts on this node, stop what left
    /// (CONTRACTS §7.3.5). Called at boot and on every doc change.
    pub fn reconcile(&self) {
        // stub: f02 (placement ∩ active bundles → supervisor.ensure / stop, app sockets)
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
        match call {
            FleetCall::Identity => ok(&self.fleetdocs.identity(&self.bus.node(), d.advertised_caps())),
            FleetCall::Enroll(p) => ok(&self.fleetdocs.enroll(p, d.advertised_caps())?),
            FleetCall::Push(p) => {
                let r = self.fleetdocs.push(p)?;
                if r.docs.iter().any(|o| o.changed) {
                    self.on_docs_changed();
                }
                ok(&r)
            }
            FleetCall::Docs => ok(&self.fleetdocs.docs()),
            FleetCall::Get(p) => ok(&self.fleetdocs.get(&p)?),
            FleetCall::Facts => ok(&facts::collect()),
            FleetCall::AppStatus(p) => {
                let instances = self.supervisor.status().into_iter().filter(|i| p.app.as_deref().is_none_or(|a| a == i.app)).collect();
                ok(&AppStatusResult { instances })
            }
            FleetCall::AppLogs(p) => {
                let r = self.supervisor.logs(&p.app, &p.role, p.since_seq, p.max_bytes);
                ok(&r.ok_or_else(|| fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance {}/{} on this node", p.app, p.role)))?)
            }
            FleetCall::AppRestart(p) => {
                for role in self.roles_of(&p) {
                    self.supervisor.restart(&p.app, &role).await?;
                }
                ok(&Empty {})
            }
            FleetCall::AppStop(p) => {
                for role in self.roles_of(&p) {
                    self.supervisor.stop(&p.app, &role).await?;
                }
                ok(&Empty {})
            }
            FleetCall::AppStart(p) => {
                // stub: f02 (start = reconcile with the instance un-stopped)
                let _ = p;
                Err(rpc(ErrorCode::Internal, "app.start is not implemented yet (f02)"))
            }
            FleetCall::AppUiRequest(p) => {
                // stub: f16 (bus request with app set, from = mac)
                let _ = p;
                Err(rpc(ErrorCode::Internal, "app.ui.request is not implemented yet (f16)"))
            }
            FleetCall::BundleHave(p) => ok(&self.bundles.have(&p)?),
            FleetCall::BundlePut(p) => {
                self.bundles.put(&p)?;
                ok(&Empty {})
            }
            FleetCall::BundleCommit(p) => ok(&self.bundles.commit(&p)?),
            FleetCall::BundleActivate(p) => {
                let info = self.bundles.activate(&p)?;
                self.reconcile();
                ok(&info)
            }
            FleetCall::BundleList(p) => ok(&self.bundles.list(&p)?),
            FleetCall::BundleRemove(p) => {
                self.bundles.remove(&p)?;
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
                let mut v: Vec<String> = self.supervisor.status().into_iter().filter(|i| i.app == p.app).map(|i| i.role).collect();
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
        let fc = match wire::decode(call)? {
            Ok(c) => c,
            Err(e) => return Some(Err(e.to_rpc())),
        };
        if !self.apps.enabled() {
            return Some(Err(fleet_error(ErrorCode::UnknownMethod, reason::OLD_DAEMON, format!("{} is not served: [apps] enabled = false on this mmuxd", call.method()))));
        }
        Some(self.apps.call(self, conn, fc).await)
    }
}
