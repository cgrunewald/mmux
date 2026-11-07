//! Fake fleet for tests and app dev (harness/apps/CONTRACTS.md §10.1): N
//! in-process mmuxd daemons, the Mac relay, WebSocket hubs and gateways on
//! loopback, each daemon with its own temp dirs.
//!
//! ```text
//!  FakeFleet::start(FleetSpec) ─► daemons (temp sockets) + Relay("mac", StaticNodes) + fleet key
//!     every daemon: fleet.enroll (pin) ─► fleet.push roster v1          relay.set_fleet(roster)
//!  install(dir) ─► manifest ─► placement by hand ([roles.*].place node: selectors)
//!     placed nodes: bundle.have ─► bundle.put (missing chunks) ─► bundle.commit ─► bundle.activate
//!     every daemon: fleet.push policy + placement (signed)   relay: set_fleet + relay.toml from [talk]
//!  wait_running(app) ─► app.status on every node
//!  request_as(node, app, role, to, topic, data) ─► that instance's app socket ─► bus.request
//! ```
//!
//! f02 (thin): start / install / wait_running / request_as / set_placement.
//! Placement here is hand-built from `node:` selectors (`count` = the first
//! n listed nodes, `every` = all of them); the solver, hubs, gateways, the
//! controller, link cuts and Mac down/up are f38's. `// stub: f38`.
//!
//! Isolation: every node has its own temp dir (socket, state, data, plugins);
//! the process `HOME` / `XDG_*` / `CLAUDE_CONFIG_DIR` / `CODEX_HOME` point at
//! one temp dir per test process (set once, before the first daemon), so
//! supervised services never see the real home.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, talk, AppManifest, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Machine, Placement, RolePlacement, Roster};
use mmux_fleetctl::api::{InstallReport, NodeOutcome};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, m as fm, AppLogsParams, AppLogsResult, AppStatusParams, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundlePutParams, FleetEnrollParams, FleetPushParams, InstanceState, InstanceStatus, CHUNK},
};
use mmux_relay::{FleetDocs, Nodes, Relay, StaticNodes};
use mmuxd::{server, testclient::TestClient, Config, Daemon};
use serde_json::{json, Value};
use mmuxd::apps::bundles::sha256_hex;

/// Default wait for conditions.
pub const T: Duration = Duration::from_secs(15);

/// The fleet to start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FleetSpec {
    pub machines: Vec<MachineSpec>,
    /// network.toml text; `None` = every machine on the Mac relay only.
    pub network: Option<String>,
    /// Start the Mac relay + controller.
    pub mac: bool,
}

/// One machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MachineSpec {
    pub name: String,
    pub labels: Vec<String>,
}

impl MachineSpec {
    pub fn new(name: &str) -> MachineSpec { MachineSpec { name: name.to_owned(), labels: Vec::new() } }
}

/// One in-process node.
struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    _conn: HostConn,
}

/// The docs the fake controller has signed so far.
#[derive(Default)]
struct Docs {
    roster: (u64, Roster),
    policy: (u64, FleetPolicy),
    placement: (u64, Placement),
    /// Installed manifests (for [talk] → policy / relay.toml).
    manifests: BTreeMap<String, AppManifest>,
}

/// A running fake fleet.
pub struct FakeFleet {
    daemons: BTreeMap<String, Arc<mmuxd::Daemon>>,
    nodes: BTreeMap<String, Node>,
    relay: Option<Relay>,
    key: FleetKey,
    docs: Mutex<Docs>,
}

/// Short temp dirs: unix socket paths are limited to ~104 bytes on macOS.
pub fn tmpdir() -> Result<tempfile::TempDir> { Ok(tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp")?) }

/// Point `HOME` and friends at one temp dir for this test process (once).
fn isolate_home() -> Result<()> {
    static HOME: OnceLock<std::result::Result<tempfile::TempDir, String>> = OnceLock::new();
    let home = HOME.get_or_init(|| {
        let d = tmpdir().map_err(|e| e.to_string())?;
        for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
            let p = d.path().join(sub);
            std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
            std::env::set_var(k, p);
        }
        Ok(d)
    });
    home.as_ref().map(|_| ()).map_err(|e| anyhow!("temp home: {e}"))
}

/// Poll `f` every 20 ms until it holds or `timeout` passes.
pub async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// Copy the app dir `src` into a temp dir and add `bins` (`(bundle path,
/// file)`, mode 0755): test apps carry the `fake-service` binary this way.
pub fn stage(src: &Path, bins: &[(&str, &Path)]) -> Result<tempfile::TempDir> {
    let dst = tmpdir()?;
    for rel in files_of(src)? {
        let to = dst.path().join(&rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(src.join(&rel), &to).with_context(|| format!("copy {rel}"))?;
    }
    for (rel, file) in bins {
        let to = dst.path().join(rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(file, &to).with_context(|| format!("copy {}", file.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(dst)
}

/// Regular files under `dir`, relative, sorted (symlinks and dot-dirs skipped).
fn files_of(dir: &Path) -> Result<Vec<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
            let e = e?;
            let ft = e.file_type()?;
            let name = e.file_name().to_string_lossy().into_owned();
            if ft.is_dir() && !name.starts_with('.') {
                walk(root, &e.path(), out)?;
            } else if ft.is_file() {
                out.push(e.path().strip_prefix(root)?.to_string_lossy().into_owned());
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

/// A raw protocol client on `sock`.
async fn client(sock: &Path) -> Result<TestClient> {
    let mut c = TestClient::connect(sock).await?;
    c.hello().await.map_err(|e| anyhow!("hello: {}", e.message))?;
    Ok(c)
}

async fn call<M: mmux_proto::methods::Method>(c: &mut TestClient, p: &M::Params) -> Result<M::Result> {
    c.call::<M>(p).await.map_err(|e| anyhow!("{}: {e}", M::NAME))?.map_err(|e| anyhow!("{}: {:?} {}", M::NAME, e.code, e.message))
}

/// Start one daemon on a temp socket and connect to it like the app does.
async fn start_node(name: &str) -> Result<Node> {
    let dir = tmpdir()?;
    let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("data/plugins"));
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock)?;
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("fakefleet-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.map_err(|e| anyhow!("connect {name}: {e}"))?;
    Ok(Node { _dir: dir, sock, daemon, _conn: conn })
}

/// The nodes a `place` puts a role on: its `node:` selectors (in order)
/// that are fleet machines; `count = n` keeps the first n.
fn place_by_hand(app: &str, role: &str, place: &mmux_fleet::Place, fleet: &BTreeSet<String>) -> Result<Vec<String>> {
    let mut nodes = Vec::new();
    for sel in &place.where_ {
        match sel.strip_prefix("node:") {
            Some(n) if fleet.contains(n) => nodes.push(n.to_owned()),
            Some(n) => bail!("{app}/{role}: node:{n} is not in the fake fleet"),
            None => bail!("{app}/{role}: the thin fake fleet places by node: selectors only, not {sel:?} (f38)"), // stub: f38 (placement::solve)
        }
    }
    if let Some(n) = place.count {
        nodes.truncate(n as usize);
    }
    if nodes.is_empty() {
        bail!("{app}/{role}: no node: selector");
    }
    Ok(nodes)
}

/// `"a -> b"` → the two role ends.
fn talk_ends(rule: &str) -> Option<(&str, &str)> {
    let (a, b) = rule.split_once("->")?;
    Some((a.trim(), b.trim()))
}

impl FakeFleet {
    /// Start every machine, enroll it (pin the fleet key), push roster v1.
    pub async fn start(spec: FleetSpec) -> Result<FakeFleet> {
        isolate_home()?;
        if spec.network.is_some() {
            bail!("mmux-fakefleet: network.toml fleets are f38's"); // stub: f38
        }
        let set = StaticNodes::new();
        let mut nodes = BTreeMap::new();
        for m in &spec.machines {
            let n = start_node(&m.name).await?;
            set.insert(&m.name, n._conn.clone());
            nodes.insert(m.name.clone(), n);
        }
        let relay = spec.mac.then(|| {
            let ns: Arc<dyn Nodes> = Arc::new(set.clone());
            Relay::start(ns, mmux_relay::RelayConfig::default(), "mac")
        });
        if relay.is_some() {
            for (name, n) in &nodes {
                let ok = wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == *name).await;
                if !ok {
                    bail!("{name} never attached to the Mac relay");
                }
            }
        }
        let key = FleetKey::generate().map_err(|e| anyhow!("fleet key: {e}"))?;
        let mut roster = Roster { fleet: key.public().as_b64().to_owned(), machines: BTreeMap::new() };
        for (name, n) in &nodes {
            let mut c = client(&n.sock).await?;
            let id = call::<fm::FleetEnroll>(&mut c, &FleetEnrollParams { node: name.clone(), fleet_pub: key.public().as_b64().to_owned() }).await?;
            let labels = spec.machines.iter().find(|m| m.name == *name).map(|m| m.labels.iter().cloned().collect()).unwrap_or_default();
            roster.machines.insert(name.clone(), Machine { sign_pub: id.sign_pub, labels, enrolled_ms: mmuxd::now_ms(), ..Default::default() });
        }
        let daemons = nodes.iter().map(|(k, n)| (k.clone(), n.daemon.clone())).collect();
        let fleet = FakeFleet { daemons, nodes, relay, key, docs: Mutex::new(Docs::default()) };
        fleet.docs.lock().unwrap().roster = (1, roster);
        fleet.push(&[DocKind::Roster]).await?;
        Ok(fleet)
    }

    /// The in-process daemon of `node` (panics on an unknown node: a test bug).
    pub fn daemon(&self, node: &str) -> &Arc<mmuxd::Daemon> { self.daemons.get(node).unwrap_or_else(|| panic!("fake fleet has no node {node:?}")) }

    /// Every node name.
    pub fn nodes(&self) -> Vec<String> { self.daemons.keys().cloned().collect() }

    /// The Mac relay (`None` when started with `mac: false`).
    pub fn relay(&self) -> Option<&Relay> { self.relay.as_ref() }

    /// A raw protocol client on `node`'s daemon socket (a plain local process:
    /// no app identity).
    pub async fn client(&self, node: &str) -> Result<TestClient> { client(&self.nodes.get(node).ok_or_else(|| anyhow!("no node {node}"))?.sock).await }

    /// The placement the fake controller holds (latest version, doc).
    pub fn placement(&self) -> (u64, Placement) { self.docs.lock().unwrap().placement.clone() }

    /// Sign `p` as the next placement version and push it everywhere
    /// (`fleet.push` on every daemon, the relay's docs, relay.toml). Returns the version.
    pub async fn set_placement(&self, p: Placement) -> Result<u64> {
        let v = {
            let mut d = self.docs.lock().unwrap();
            d.placement = (d.placement.0 + 1, p);
            d.placement.0
        };
        self.push(&[DocKind::Placement]).await?;
        Ok(v)
    }

    /// Sign the held docs of `kinds` and push them to every daemon; then
    /// refresh the relay's docs and its relay.toml (`[talk]` × placement).
    async fn push(&self, kinds: &[DocKind]) -> Result<()> {
        let (signed, relay_docs, allow) = {
            let d = self.docs.lock().unwrap();
            let now = mmuxd::now_ms();
            let mut signed = Vec::new();
            for k in kinds {
                let doc = match k {
                    DocKind::Roster => sign_doc(*k, d.roster.0, &d.roster.1, &self.key, now),
                    DocKind::Policy => sign_doc(*k, d.policy.0, &d.policy.1, &self.key, now),
                    DocKind::Placement => sign_doc(*k, d.placement.0, &d.placement.1, &self.key, now),
                    DocKind::Network => bail!("network docs are f38's"), // stub: f38
                };
                signed.push(doc.map_err(|e| anyhow!("sign {}: {e}", k.as_str()))?.into());
            }
            let some = |v: u64| v > 0;
            let relay_docs = FleetDocs {
                fleet_pub: self.key.public().as_b64().to_owned(),
                roster: some(d.roster.0).then(|| d.roster.clone()),
                policy: some(d.policy.0).then(|| d.policy.clone()),
                placement: some(d.placement.0).then(|| d.placement.clone()),
                network: None,
            };
            (signed, relay_docs, relay_allow(&d))
        };
        if let Some(r) = &self.relay {
            // relay.toml rules first: the relay must allow what the policy allows
            // until the signed FleetPolicy is checked at the hub (f20)
            let text = format!("allow = [{}]\n", allow.iter().map(|a| format!("{a:?}")).collect::<Vec<_>>().join(", "));
            r.set_config(mmux_relay::policy::parse(&text).map_err(|e| anyhow!("relay.toml from [talk]: {e}"))?);
            r.set_fleet(relay_docs);
        }
        for (name, n) in &self.nodes {
            let mut c = client(&n.sock).await?;
            let r = call::<fm::FleetPush>(&mut c, &FleetPushParams { docs: signed.clone() }).await?;
            if let Some(bad) = r.docs.iter().find(|o| o.error.is_some()) {
                bail!("{name} refused {} v{}: {}", bad.kind, bad.version, bad.error.as_deref().unwrap_or_default());
            }
        }
        Ok(())
    }

    /// Stage + plan + approve everything + apply the app in `dir`.
    pub async fn install(&self, dir: &Path) -> Result<InstallReport> {
        let manifest = mmux_fleet::manifest::load_any(dir).map_err(|d| anyhow!("{}: {}", dir.display(), d.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")))?;
        let app = manifest.name.clone();
        let fleet: BTreeSet<String> = self.daemons.keys().cloned().collect();
        let mut roles = BTreeMap::new();
        for (role, r) in &manifest.roles {
            roles.insert(role.clone(), RolePlacement { nodes: place_by_hand(&app, role, &r.place, &fleet)?, ..Default::default() });
        }
        let placed: BTreeSet<String> = roles.values().flat_map(|r| r.nodes.iter().cloned()).collect();

        // the bundle: chunks + entries + tree
        let mut chunks: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut files = Vec::new();
        for rel in files_of(dir)? {
            let path = dir.join(&rel);
            let bytes = std::fs::read(&path)?;
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
            let mut shas = Vec::new();
            for c in bytes.chunks(CHUNK) {
                let sha = sha256_hex(c);
                chunks.entry(sha.clone()).or_insert_with(|| c.to_vec());
                shas.push(sha);
            }
            files.push(BundleEntry { path: rel, mode, size: bytes.len() as u64, chunks: shas });
        }
        let tree = mmuxd::apps::bundles::tree_sha(&files);
        let mut report = InstallReport { app: app.clone(), version: manifest.version.clone(), tree: tree.clone(), ..Default::default() };
        for node in &placed {
            let r = self.send_bundle(node, &app, &manifest.version, &files, &tree, &chunks).await;
            report.chunks_sent += r.as_ref().copied().unwrap_or(0);
            let outcome = match r {
                Ok(_) => NodeOutcome { ok: true, ..Default::default() },
                Err(e) => NodeOutcome { ok: false, error: Some(format!("{e:#}")), reason: None },
            };
            report.nodes.insert(node.clone(), outcome);
        }
        if let Some((n, o)) = report.nodes.iter().find(|(_, o)| !o.ok) {
            bail!("install {app} on {n}: {}", o.error.as_deref().unwrap_or_default());
        }

        // approve everything: consent = every role's grants on its nodes
        {
            let mut d = self.docs.lock().unwrap();
            let mut grants: BTreeMap<String, BTreeSet<mmux_fleet::Grant>> = BTreeMap::new();
            for (role, r) in &manifest.roles {
                for n in &roles[role].nodes {
                    grants.entry(n.clone()).or_default().extend(r.grants.iter().cloned());
                }
            }
            d.manifests.insert(app.clone(), manifest.clone());
            let mut rules = talk::builtin_rules(true);
            for m in d.manifests.values() {
                rules.extend(talk::compile_talk(m));
            }
            let mut consent = d.policy.1.consent.clone();
            consent.insert(app.clone(), Consent { app: app.clone(), version: manifest.version.clone(), grants, ..Default::default() });
            d.policy = (d.policy.0 + 1, FleetPolicy { rules, consent });
            let mut p = d.placement.1.clone();
            p.apps.insert(app.clone(), AppPlacement { bundle: tree.clone(), roles, ..Default::default() });
            d.placement = (d.placement.0 + 1, p);
        }
        self.push(&[DocKind::Policy, DocKind::Placement]).await?;
        Ok(report)
    }

    /// have → put missing → commit → activate on `node`; returns chunks sent.
    async fn send_bundle(&self, node: &str, app: &str, version: &str, files: &[BundleEntry], tree: &str, chunks: &BTreeMap<String, Vec<u8>>) -> Result<u64> {
        let mut c = self.client(node).await?;
        let have = call::<fm::BundleHave>(&mut c, &BundleHaveParams { chunks: chunks.keys().cloned().collect() }).await?;
        for sha in &have.missing {
            call::<fm::BundlePut>(&mut c, &BundlePutParams { sha: sha.clone(), bytes: chunks[sha].clone() }).await?;
        }
        call::<fm::BundleCommit>(&mut c, &BundleCommitParams { app: app.to_owned(), version: version.to_owned(), files: files.to_vec(), tree: tree.to_owned() }).await?;
        call::<fm::BundleActivate>(&mut c, &BundleActivateParams { app: app.to_owned(), tree: tree.to_owned() }).await?;
        Ok(have.missing.len() as u64)
    }

    /// `app.status` on `node`.
    pub async fn status(&self, node: &str, app: Option<&str>) -> Result<Vec<InstanceStatus>> {
        let mut c = self.client(node).await?;
        Ok(call::<fm::AppStatus>(&mut c, &AppStatusParams { app: app.map(str::to_owned) }).await?.instances)
    }

    /// `app.logs` of `app/role` on `node` (from the start).
    pub async fn logs(&self, node: &str, app: &str, role: &str) -> Result<AppLogsResult> {
        let mut c = self.client(node).await?;
        call::<fm::AppLogs>(&mut c, &AppLogsParams { app: app.to_owned(), role: role.to_owned(), since_seq: 0, max_bytes: 0 }).await
    }

    /// Until every instance the placement puts on a node for `app` is
    /// `running` there (`app.status`).
    pub async fn wait_running(&self, app: &str, timeout: Duration) -> Result<()> {
        let (_, p) = self.placement();
        let ap = p.apps.get(app).ok_or_else(|| anyhow!("{app} is not placed"))?;
        let want: Vec<(String, String)> = ap.roles.iter().flat_map(|(r, rp)| rp.nodes.iter().map(move |n| (n.clone(), r.clone()))).collect();
        let end = tokio::time::Instant::now() + timeout;
        loop {
            let mut missing = Vec::new();
            for (node, role) in &want {
                let st = self.status(node, Some(app)).await?;
                let inst = st.iter().find(|i| i.role == *role);
                if inst.is_none_or(|i| i.state != InstanceState::Running) {
                    // supervisor lines only: service output stays out of errors
                    let sup = self.logs(node, app, role).await.map(|l| l.lines.into_iter().filter(|l| l.stream == mmux_proto::fleet::LogStream::Sup).map(|l| l.text).collect::<Vec<_>>().join(" | ")).unwrap_or_default();
                    missing.push(format!("{app}/{role}@{node} ({:?} {:?}; sup: {sup})", inst.map(|i| i.state), inst.and_then(|i| i.reason.clone())));
                }
            }
            if missing.is_empty() {
                return Ok(());
            }
            if tokio::time::Instant::now() >= end {
                bail!("not running after {timeout:?}: {}", missing.join(", "));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A request from the instance `app/role` on `node` (through its app socket).
    pub async fn request_as(&self, node: &str, app: &str, role: &str, to: &str, topic: &str, data: Value) -> Result<Value, RpcError> {
        let sock = self.daemons.get(node).ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, format!("no node {node}")))?.apps.socket_path(app, role);
        let params = json!({"to": to, "topic": topic, "data": data, "timeout_ms": 10_000});
        let r = tokio::task::spawn_blocking(move || {
            let c = mmux_app_sdk::Client::connect(&sock)?;
            c.call_timeout("bus.request", params, Duration::from_secs(15))
        })
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        match r {
            Ok(v) => Ok(v.get("reply").cloned().unwrap_or(Value::Null)),
            Err(e) => {
                let code = serde_json::to_value(e.code).ok().and_then(|c| serde_json::from_value::<ErrorCode>(c).ok()).unwrap_or(ErrorCode::Internal);
                Err(match e.reason {
                    Some(r) => fleet_error(code, &r, e.message),
                    None => RpcError::new(code, e.message),
                })
            }
        }
    }

    /// Stop every supervised instance on every node (call at the end of a
    /// test; services also exit when their app socket closes).
    pub async fn shutdown(&self) {
        for d in self.daemons.values() {
            d.apps.supervisor.shutdown_all().await;
        }
        if let Some(r) = &self.relay {
            r.stop().await;
        }
    }

    /// Drop `node`'s driver connection on `fabric` (the session must resume).
    pub fn cut_link(&self, node: &str, fabric: &str) {
        // stub: f38
        let _ = (node, fabric);
    }

    pub fn heal_link(&self, node: &str, fabric: &str) {
        // stub: f38
        let _ = (node, fabric);
    }

    /// Stop the Mac relay + controller.
    pub fn mac_down(&self) {
        // stub: f38
    }

    pub fn mac_up(&self) {
        // stub: f38
    }

    /// The hub URL of `fabric` (`wss://127.0.0.1:<port>/bus`).
    pub fn hub_url(&self, fabric: &str) -> String {
        // stub: f38
        let _ = fabric;
        String::new()
    }
}

/// relay.toml allow lines for every installed app's `[talk]`, expanded over
/// the placement: `"worker -> server" = ["topic:echo.*"]` → `forge -> atlas topic:echo.*`.
fn relay_allow(d: &Docs) -> Vec<String> {
    let mut out = BTreeSet::new();
    for (app, m) in &d.manifests {
        let Some(ap) = d.placement.1.apps.get(app) else { continue };
        let all: BTreeSet<String> = ap.roles.values().flat_map(|r| r.nodes.iter().cloned()).collect();
        let nodes_of = |end: &str| -> Vec<String> {
            match end {
                "mac" => vec!["mac".to_owned()],
                "*" => all.iter().cloned().collect(),
                r => ap.roles.get(r).map(|rp| rp.nodes.clone()).unwrap_or_default(),
            }
        };
        for (rule, caps) in &m.talk {
            let Some((a, b)) = talk_ends(rule) else { continue };
            let topics: Vec<&str> = caps.iter().filter(|c| c.starts_with("topic:")).map(String::as_str).collect();
            if topics.is_empty() {
                continue;
            }
            for from in nodes_of(a) {
                for to in nodes_of(b) {
                    out.insert(format!("{from} -> {to} {}", topics.join(", ")));
                }
            }
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_by_hand_keeps_node_selectors_in_order() {
        let fleet: BTreeSet<String> = ["atlas", "forge"].iter().map(|s| s.to_string()).collect();
        let place = mmux_fleet::Place { count: Some(1), where_: vec!["node:forge".into(), "node:atlas".into()], ..Default::default() };
        assert_eq!(place_by_hand("a", "r", &place, &fleet).unwrap(), vec!["forge"]);
        let every = mmux_fleet::Place { every: true, where_: vec!["node:atlas".into(), "node:forge".into()], ..Default::default() };
        assert_eq!(place_by_hand("a", "r", &every, &fleet).unwrap(), vec!["atlas", "forge"]);
        let label = mmux_fleet::Place { every: true, where_: vec!["label:gpu".into()], ..Default::default() };
        assert!(place_by_hand("a", "r", &label, &fleet).is_err());
    }
}
