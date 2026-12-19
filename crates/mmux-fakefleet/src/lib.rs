//! Fake fleet for tests and app dev (harness/apps/CONTRACTS.md §10.1): N
//! in-process mmuxd daemons, the Mac (its daemon, relay and controller),
//! accept-mode WebSocket hubs and gateways on loopback, links a test can cut.
//!
//! ```text
//!  /tmp/mmf<rand>/                          removed on drop (every service killed first)
//!    <node>/run/mmuxd.sock  state/ data/    one Daemon per machine; services get <node>/home + xdg/*
//!    <node>/mac.sock ─unix fwd─► mmuxd.sock the Mac dials relay-mac nodes through it (cut / block)
//!    hubs/<fabric>/                         hub cert + token hashes
//!    ctl/                                   controller: fleet key (0600), secrets, signed docs
//!
//!  start(spec)
//!    daemons ─► Mac relay (StaticNodes over the unix forwarders, local = mac)
//!    Controller(MultiLink{DirectLink, BusLink(mac daemon)}, FileKeyProvider, FileSecrets)
//!       enroll every machine ─► roster + policy (built-ins), signed, pushed
//!    [[hub]] ─► mmux_relay Hub on ws(s)://127.0.0.1:0/bus (self-signed, pinned) on its node's daemon
//!    network.toml with the live URLs + pins ─► set_network (signed, pushed)
//!    every daemon's Net dials its fabric hubs through FwdDriver ─► TCP forwarder per (node, fabric)
//!    wait: every fabric of every node `up` + attached in net.status, and attached at its hub
//!  install(dir)        stage + plan + approve all + apply (the real f28 path)
//!  cut_link / block_link / heal_link (node, fabric)       mac_down / mac_up
//!  request_as · net_status · queue_stats · feed (Mac relay + hub events)
//! ```
//!
//! Isolation: no `std::env::set_var`. Each daemon's `Config.pane_env` carries
//! its node's `HOME` / `XDG_*` / `CLAUDE_CONFIG_DIR` / `CODEX_HOME`, which
//! panes and supervised services get; the test process's own home is never
//! read or written.

pub mod cut;
pub mod fleet;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{NetworkConfig, Placement, Topology};
use mmux_fleetctl::{
    docs::{CtlConfig, DocUpdate},
    Approval, BusLink, Controller, DirectLink, FileKeyProvider, FileSecrets, FleetLink, InstallReport, MultiLink,
};
use mmux_link::session::SessionOpts;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, m as fm, AppLogsParams, AppLogsResult, AppStatusParams, InstanceState, InstanceStatus, NetStatus},
};
use mmux_relay::{
    accept::{HubOpts, HubTls},
    Hub, HubConfig, Nodes, Relay, RelayEvent, StaticNodes,
};
use mmuxd::{apps::bundles::sha256_hex, server, testclient::TestClient, Config, Daemon}; // f46: BusSink no longer used here
use serde_json::{json, Value};

pub use mmux_app_sdk::QueueStats;

/// Default cap on condition waits: only a broken fleet reaches it (on a loaded machine starting a fleet
/// of daemons and services takes seconds).
pub const T: Duration = Duration::from_secs(60);
/// `start` / `mac_up`: every planned link up within this (a cap, like [`T`]).
pub const LINKS_UP: Duration = Duration::from_secs(60);

/// The fleet to start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FleetSpec {
    pub machines: Vec<MachineSpec>,
    /// network.toml text (hub URLs are replaced by the live ones); `None` =
    /// every machine on the Mac relay only.
    pub network: Option<String>,
    /// A Mac node (`mac`): its daemon, the Mac relay and the controller's
    /// home. Without it the controller still runs (headless) but nothing
    /// dials relay-mac.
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

    pub fn labels(name: &str, labels: &[&str]) -> MachineSpec { MachineSpec { name: name.to_owned(), labels: labels.iter().map(|s| s.to_string()).collect() } }
}

/// One event of the Mac relay or a hub.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    /// `mac` or the hub's node.
    pub relay: String,
    /// The relay's fabric (`home` for the Mac relay).
    pub fabric: String,
    pub event: RelayEvent,
}

/// One in-process node.
struct Node {
    dir: PathBuf,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    server: tokio::task::AbortHandle,
}

/// One running hub.
struct HubRun {
    fabric: String,
    hub: Arc<Hub>,
}

/// What the Mac holds while it is up.
struct MacUp {
    /// Bumps on every `mac_up`.
    gen: u64,
    relay: Relay,
    /// The relay's and the controller's connections to relay-mac nodes.
    conns: Vec<HostConn>,
}

/// A running fake fleet.
pub struct FakeFleet {
    root: Option<tempfile::TempDir>,
    nodes: BTreeMap<String, Node>,
    daemons: BTreeMap<String, Arc<Daemon>>,
    links: Arc<cut::Links>,
    /// Nodes the Mac dials over relay-mac (incl. `mac`), and that fabric's name.
    mac_nodes: Vec<String>,
    mac_fabric: String,
    has_mac: bool,
    mac: Arc<Mutex<Option<MacUp>>>,
    mac_gen: std::sync::atomic::AtomicU64,
    ctl: fleet::CtlSlot,
    ctl_cfg: CtlConfig,
    direct: Arc<DirectLink>,
    ctl_link: Arc<MultiLink>,
    hubs: Vec<HubRun>,
    /// The signed network doc as pushed (live URLs).
    network: Option<NetworkConfig>,
    feed: Arc<Mutex<Vec<FeedItem>>>,
    /// Fabric tokens the daemons read (kept for [`FakeFleet::restart_node`]).
    tokens: Tokens,
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    startup: Duration,
    closed: AtomicBool,
}

/// Short temp dirs: unix socket paths are limited to ~104 bytes on macOS.
pub fn tmpdir() -> Result<tempfile::TempDir> { Ok(tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp")?) }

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
    copy_tree(src, dst.path())?;
    for (rel, file) in bins {
        let to = dst.path().join(rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(file, &to).with_context(|| format!("copy {}", file.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755))?;
        prerun(&to); // f43
    }
    Ok(dst)
}

/// f43 (f65 note): exec a staged binary once, outside any app socket, so macOS's first-exec
/// assessment of a fresh build (seconds under load) is paid here and not inside a supervisor's
/// ready_wait or a test's startup budget. Waits ≤ 30 s, then kills it; the outcome is ignored
/// (`fake-service` exits 2 at once without `$MMUX_APP_SOCKET`).
fn prerun(bin: &Path) { // f43
    use std::process::{Command, Stdio}; // f43
    let Ok(mut c) = Command::new(bin).env_remove("MMUX_APP_SOCKET").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return }; // f43
    let end = Instant::now() + Duration::from_secs(30); // f43
    while Instant::now() < end { // f43
        if !matches!(c.try_wait(), Ok(None)) { return } // f43
        std::thread::sleep(Duration::from_millis(20)); // f43
    } // f43
    let _ = c.kill(); // f43
    let _ = c.wait(); // f43
} // f43

/// Copy every regular file under `src` into `dst` (dot-dirs skipped).
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    for rel in files_of(src)? {
        let to = dst.join(&rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(src.join(&rel), &to).with_context(|| format!("copy {rel}"))?;
    }
    Ok(())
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
/// A daemon that stops answering fails the test with the call it stopped on, not a silent hang until the
/// runner's timeout (#33: `traces::mac_closed` sat 15 min with no trail). The load cap, like every other wait.
const RPC_CAP: Duration = Duration::from_secs(60);

async fn client(sock: &Path) -> Result<TestClient> {
    let mut c = tokio::time::timeout(RPC_CAP, TestClient::connect(sock)).await.map_err(|_| anyhow!("connect {}: no answer in {RPC_CAP:?}", sock.display()))??;
    tokio::time::timeout(RPC_CAP, c.hello()).await.map_err(|_| anyhow!("hello {}: no answer in {RPC_CAP:?}", sock.display()))?.map_err(|e| anyhow!("hello: {}", e.message))?;
    Ok(c)
}

async fn call<M: mmux_proto::methods::Method>(c: &mut TestClient, p: &M::Params) -> Result<M::Result> {
    tokio::time::timeout(RPC_CAP, c.call::<M>(p))
        .await
        .map_err(|_| anyhow!("{}: the daemon didn't answer in {RPC_CAP:?}", M::NAME))?
        .map_err(|e| anyhow!("{}: {e}", M::NAME))?
        .map_err(|e| anyhow!("{}: {:?} {}", M::NAME, e.code, e.message))
}

/// Link session timers for loopback: quick redials, resume window of a minute; a silent link is
/// dead after 1.5 s (2 missed 500 ms heartbeats + 500 ms; production 15 s heartbeats → 35 s).
pub fn session_opts() -> SessionOpts {
    SessionOpts { backoff_min: Duration::from_millis(50), backoff_max: Duration::from_millis(500), heartbeat: Duration::from_millis(500), resume_window: Duration::from_secs(60), handshake: Duration::from_secs(5) }
}

/// f47: every fake-fleet daemon's `[apps]` timers (daemon.toml; production in brackets): expired
/// queue leases go back to ready within 50 ms [1 s], a stream's one-shot socket waits 2 s for its
/// service [10 s], a stream drains 200 ms after one side's EOF [5 s]. Queue leases themselves
/// are the app's (`lease_ms` ≥ 1 s, the store's minimum).
pub fn fast_timers() -> mmuxd::config::AppsSection { mmuxd::config::AppsSection { queue_expire_ms: 50, stream_accept_ms: 2_000, stream_eof_grace_ms: 200, restart_backoff_ms: 100, health_grace_ms: 200, ..Default::default() } } // f41: restart backoff 100 ms [1 s], first health check 200 ms [2 s]

/// A `HostConn` to the daemon socket `sock` (reconnects with a short backoff).
async fn host_conn(name: &str, sock: &Path, client: &str) -> Result<HostConn> {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_owned()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: client.to_owned(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect(name, c, ui, opts).await.map_err(|e| anyhow!("connect {name}: {e}"))
}

type Tokens = Arc<Mutex<BTreeMap<String, String>>>;

/// Start one daemon under `<root>/<name>`.
async fn start_node(root: &Path, name: &str, tokens: &Tokens, links: &Arc<cut::Links>) -> Result<Node> {
    let dir = root.join(name);
    let mut cfg = Config::new(dir.join("run/mmuxd.sock"));
    cfg.state_dir = dir.join("state");
    cfg.shell_integration_dir = Some(dir.join("si"));
    cfg.plugins_dir = Some(dir.join("data/plugins"));
    cfg.persist = false;
    cfg.git_watch = false;
    cfg.daemon.apps = fast_timers();
    // the node's own home for panes and services (CONTRACTS §2.3)
    let mut env = Vec::new();
    for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "xdg/config"), ("XDG_CACHE_HOME", "xdg/cache"), ("XDG_DATA_HOME", "xdg/data"), ("XDG_STATE_HOME", "xdg/state"), ("XDG_RUNTIME_DIR", "xdg/run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
        let p = dir.join(sub);
        std::fs::create_dir_all(&p)?;
        env.push((k.to_owned(), p.to_string_lossy().into_owned()));
    }
    std::fs::write(dir.join("home/.zshrc"), "")?;
    cfg.pane_env = env;
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock)?;
    let server = tokio::spawn(server::serve(daemon.clone(), l)).abort_handle();
    let toks = tokens.clone();
    daemon.net.set_env(Arc::new(move |k: &str| toks.lock().unwrap_or_else(|e| e.into_inner()).get(k).cloned()));
    daemon.net.set_driver("ws", Arc::new(cut::FwdDriver { node: name.to_owned(), links: links.clone() }));
    daemon.net.set_session_opts(session_opts());
    Ok(Node { dir, sock, daemon, server })
}

impl FakeFleet {
    /// Start every machine (+ `mac`), the Mac relay, the controller, the
    /// hubs; enroll everyone; push the docs; wait until every link is up.
    pub async fn start(spec: FleetSpec) -> Result<FakeFleet> {
        let t0 = Instant::now();
        let root = tmpdir()?;
        let mut machines = spec.machines.clone();
        if spec.mac && !machines.iter().any(|m| m.name == "mac") {
            machines.insert(0, MachineSpec::new("mac"));
        }
        let names: BTreeSet<String> = machines.iter().map(|m| m.name.clone()).collect();
        if names.len() != machines.len() {
            bail!("duplicate machine names in {:?}", machines.iter().map(|m| &m.name).collect::<Vec<_>>());
        }
        let mut net = match &spec.network {
            Some(t) => Some(mmux_fleet::network::parse(t).map_err(|d| anyhow!("network.toml: {}", d.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")))?),
            None => None,
        };
        let labels: Vec<(String, Vec<String>)> = machines.iter().map(|m| (m.name.clone(), m.labels.clone())).collect();
        let topo: Option<Topology> = net.as_ref().map(|n| fleet::topology(n, &labels));

        // who the Mac dials: members of Mac-hub fabrics (all machines without a network doc)
        let (mac_nodes, mac_fabric): (Vec<String>, String) = match &topo {
            None => (if spec.mac { names.iter().cloned().collect() } else { Vec::new() }, "home".to_owned()),
            Some(t) => {
                let mac_fabrics: Vec<String> = net.as_ref().unwrap().fabric.iter().filter(|f| t.hub_of(&f.name).is_some_and(|h| h.mac)).map(|f| f.name.clone()).collect();
                let mut set = BTreeSet::new();
                if spec.mac {
                    for f in &mac_fabrics {
                        set.extend(t.members(f).into_iter().filter(|n| names.contains(n)));
                    }
                    set.insert("mac".to_owned());
                }
                (set.into_iter().collect(), mac_fabrics.first().cloned().unwrap_or_else(|| "home".to_owned()))
            }
        };

        // tokens for token fabrics: the daemons' env + the hubs' hash files
        let tokens: Tokens = Arc::default();
        let mut token_of: BTreeMap<String, String> = BTreeMap::new();
        if let Some(n) = &net {
            for (fabric, var) in fleet::token_envs(n) {
                let tok = format!("ff-{}", &sha256_hex(format!("{}:{fabric}:{:?}", root.path().display(), t0).as_bytes())[..32]);
                tokens.lock().unwrap().insert(var, tok.clone());
                token_of.insert(fabric, tok);
            }
        }

        let links = Arc::new(cut::Links::default());
        let mut nodes = BTreeMap::new();
        for m in &machines {
            nodes.insert(m.name.clone(), start_node(root.path(), &m.name, &tokens, &links).await?);
        }
        let daemons = nodes.iter().map(|(k, n)| (k.clone(), n.daemon.clone())).collect();

        // the Mac's unix forwarders (relay-mac links)
        for n in &mac_nodes {
            let node = &nodes[n];
            let f = cut::Forwarder::unix(&cut::mac_sock(&node.dir), &node.sock)?;
            links.insert(n, &mac_fabric, f);
        }

        // the controller: direct links to every daemon (the Mac's go through the forwarders;
        // the others stand in for `mmux fleet join` on the box), bus link via its own daemon
        let direct = Arc::new(DirectLink::new());
        let ctl_home = mac_nodes.iter().find(|n| *n == "mac").cloned().or_else(|| names.iter().next().cloned()).ok_or_else(|| anyhow!("no machines"))?;
        let bus = Arc::new(BusLink::new(nodes[&ctl_home].sock.clone()));
        let ctl_link = Arc::new(MultiLink { direct: direct.clone(), bus });
        let mut ctl_cfg = CtlConfig { control: spec.mac.then(|| "mac".to_owned()), ..Default::default() };
        for m in &machines {
            if !m.labels.is_empty() {
                ctl_cfg.labels.insert(m.name.clone(), m.labels.iter().cloned().collect());
            }
        }
        for (name, n) in &nodes {
            if !mac_nodes.contains(name) {
                direct.add(name, Arc::new(host_conn(name, &n.sock, "fakefleet-join").await?));
            }
        }

        let mut fleet = FakeFleet {
            root: Some(root),
            nodes,
            daemons,
            links,
            mac_nodes,
            mac_fabric,
            has_mac: spec.mac,
            mac: Arc::default(),
            mac_gen: Default::default(),
            ctl: Arc::default(),
            ctl_cfg,
            direct,
            ctl_link,
            hubs: Vec::new(),
            network: None,
            feed: Arc::default(),
            tokens: tokens.clone(),
            tasks: Mutex::new(Vec::new()),
            startup: Duration::ZERO,
            closed: AtomicBool::new(false),
        };
        fleet.ctl_up()?;
        if spec.mac {
            fleet.mac_side_up().await?;
            // f46: mmux.secret.get is served by the mac daemon's own secretserve sink (fleet::SecretSink no longer registered)
        }
        fleet.docs_sync();

        // enroll (mac first: the control node)
        let ctl = fleet.ctl();
        let mut order: Vec<String> = fleet.nodes.keys().cloned().collect();
        order.sort_by_key(|n| n != "mac");
        for n in &order {
            ctl.enroll(n).await.map_err(|e| anyhow!("enroll {n}: {e}"))?;
        }

        // hubs, then the network doc with their live URLs
        if let Some(n) = net.as_mut() {
            for h in n.hub.clone() {
                let Some(node) = fleet.nodes.get(&h.on) else { bail!("[[hub]] fabric {} on {}: not a machine of this fleet", h.fabric, h.on) };
                let dir = fleet.root().join("hubs").join(&h.fabric);
                std::fs::create_dir_all(&dir)?;
                let tokens_file = match token_of.get(&h.fabric) {
                    Some(tok) => {
                        let p = dir.join("tokens");
                        std::fs::write(&p, format!("{}\n", sha256_hex(tok.as_bytes())))?;
                        Some(p)
                    }
                    None => None,
                };
                let tls = fleet::hub_tls(&h);
                let cfg = HubConfig {
                    fabric: h.fabric.clone(),
                    listen: if tls { "wss://127.0.0.1:0/bus" } else { "ws://127.0.0.1:0/bus" }.to_owned(),
                    tls: if tls { HubTls::SelfSigned(dir.join("tls")) } else { HubTls::Plain },
                    local_socket: Some(node.sock.clone()),
                    state_dir: dir.clone(),
                    node: h.on.clone(),
                    tokens_file,
                };
                let opts = HubOpts { session: session_opts(), docs_poll: Duration::from_millis(100), ..Default::default() };
                let hub = Hub::start_with(cfg, opts).await.map_err(|e| anyhow!("hub {} on {}: {e}", h.fabric, h.on))?;
                let addr = cut::split_url(&hub.url).and_then(|(_, a, _)| a.parse().ok()).ok_or_else(|| anyhow!("hub url {}", hub.url))?;
                fleet.links.set_hub(&hub.url, &h.fabric, addr);
                fleet::substitute(n, &h.fabric, &hub.url, hub.fingerprint.as_deref());
                fleet.follow(&hub.relay, &h.on, &h.fabric);
                fleet.hubs.push(HubRun { fabric: h.fabric.clone(), hub: Arc::new(hub) });
            }
            ctl.set_network(&fleet::render_network(n)).await.map_err(|e| anyhow!("set_network: {e}"))?;
        }
        fleet.network = net;
        fleet.sync_relay();
        fleet.wait_links_up(LINKS_UP).await?;
        fleet.startup = t0.elapsed();
        Ok(fleet)
    }

    fn root(&self) -> &Path { self.root.as_ref().expect("fake fleet root").path() }

    /// The temp root (`/tmp/mmf…`): everything of this fleet lives under it.
    pub fn root_dir(&self) -> PathBuf { self.root().to_owned() }

    /// `start` took this long (daemons → links up).
    pub fn startup(&self) -> Duration { self.startup }

    /// The in-process daemon of `node` (panics on an unknown node: a test bug).
    pub fn daemon(&self, node: &str) -> &Arc<mmuxd::Daemon> { self.daemons.get(node).unwrap_or_else(|| panic!("fake fleet has no node {node:?}")) }

    /// Every node name (incl. `mac`).
    pub fn nodes(&self) -> Vec<String> { self.daemons.keys().cloned().collect() }

    /// `node`'s daemon socket.
    pub fn socket(&self, node: &str) -> PathBuf { self.nodes.get(node).unwrap_or_else(|| panic!("fake fleet has no node {node:?}")).sock.clone() }

    /// `node`'s own home dir (what its services see as `$HOME`).
    pub fn home(&self, node: &str) -> PathBuf { self.nodes.get(node).unwrap_or_else(|| panic!("fake fleet has no node {node:?}")).dir.join("home") }

    /// The Mac relay (`None` without a Mac or while it is down).
    pub fn relay(&self) -> Option<Relay> { self.mac.lock().unwrap().as_ref().map(|m| m.relay.clone()) }

    /// The hub of `fabric`.
    pub fn hub(&self, fabric: &str) -> Option<Arc<Hub>> { self.hubs.iter().find(|h| h.fabric == fabric).map(|h| h.hub.clone()) }

    /// The hub URL of `fabric` (`wss://127.0.0.1:<port>/bus`); the Mac relay's fabric → `mac`.
    pub fn hub_url(&self, fabric: &str) -> String {
        if let Some(h) = self.hub(fabric) {
            return h.url.clone();
        }
        if fabric == self.mac_fabric && self.has_mac {
            return "mac".into();
        }
        String::new()
    }

    /// The network doc as signed (live hub URLs and pins).
    pub fn network(&self) -> Option<&NetworkConfig> { self.network.as_ref() }

    /// The controller (panics while the Mac is down).
    pub fn ctl(&self) -> Arc<Controller> { self.ctl.lock().unwrap().clone().expect("the controller is down (mac_down)") }

    /// The controller's direct links; `via_bus(node)` drops one so the
    /// controller reaches that node through its daemon's bus (`BusLink`).
    pub fn direct(&self) -> &Arc<DirectLink> { &self.direct }

    /// Reach `node` only through the bus from now on (no direct link).
    pub async fn via_bus(&self, node: &str) -> Result<()> {
        self.direct.remove(node);
        // seed the bus link's reachability (it only knows nodes it reached)
        let end = tokio::time::Instant::now() + T;
        loop {
            match self.ctl_link.bus.call(node, "fleet.docs", json!({})).await {
                Ok(_) => return Ok(()),
                Err(e) if tokio::time::Instant::now() >= end => bail!("{node} over the bus: {e}"),
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    /// A raw protocol client on `node`'s daemon socket (a plain local process:
    /// no app identity).
    pub async fn client(&self, node: &str) -> Result<TestClient> { client(&self.nodes.get(node).ok_or_else(|| anyhow!("no node {node}"))?.sock).await }

    /// The placement the controller holds (latest version, doc).
    pub fn placement(&self) -> (u64, Placement) { self.ctl().placement().unwrap_or_default() }

    /// Sign `p` as the next placement version and push it everywhere. Returns the version.
    pub async fn set_placement(&self, p: Placement) -> Result<u64> {
        let ctl = self.ctl();
        let r = ctl.update_docs(DocUpdate { placement: Some(p), ..Default::default() }).await.map_err(|e| anyhow!("placement: {e}"))?;
        if let Some((n, np)) = r.nodes.iter().find(|(_, np)| np.error.is_some()) {
            bail!("{n} refused the placement: {}", np.error.as_deref().unwrap_or_default());
        }
        self.sync_relay();
        Ok(ctl.placement().map_or(0, |p| p.0))
    }

    /// Stage + plan + approve everything + apply the app in `dir`.
    pub async fn install(&self, dir: &Path) -> Result<InstallReport> {
        let ctl = self.ctl();
        let staged = ctl.stage(&dir.to_string_lossy()).await.map_err(|e| anyhow!("stage {}: {e}", dir.display()))?;
        let plan = ctl.plan(&staged).await.map_err(|e| anyhow!("plan: {e}"))?;
        let report = ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.map_err(|e| anyhow!("apply: {e}"))?;
        self.sync_relay();
        if let Some((n, o)) = report.nodes.iter().find(|(_, o)| !o.ok) {
            bail!("install {} on {n}: {} (report {report:?})", report.app, o.error.as_deref().unwrap_or_default());
        }
        Ok(report)
    }

    /// Restart `node`'s mmuxd on the same dirs (its signed docs, bundles and app state stay on
    /// disk): the old daemon shuts down (its instances stop), its links are cut so the relay and
    /// the controller redial, a new daemon boots and reconciles from what it holds. Waits until
    /// every link is up again. Nodes the Mac relay dials only (their links go through a
    /// forwarder the restart cuts): a fleet without a network doc.
    pub async fn restart_node(&mut self, name: &str) -> Result<()> {
        if !self.mac_nodes.iter().any(|n| n == name) {
            bail!("restart_node {name}: only nodes the Mac relay dials (relay-mac) can be restarted");
        }
        let old = self.nodes.remove(name).ok_or_else(|| anyhow!("no node {name}"))?;
        old.daemon.shutdown().await;
        old.server.abort();
        let links: Vec<(String, String)> = self.links.keys().into_iter().filter(|(n, _)| n == name).collect();
        for (n, f) in &links {
            if let Some(l) = self.links.get(n, f) {
                l.gate.block();
                l.gate.cut();
            }
        }
        let root = self.root().to_owned();
        let mut started = None;
        let end = tokio::time::Instant::now() + T;
        while started.is_none() {
            // the old listener goes away with its aborted task
            match start_node(&root, name, &self.tokens, &self.links).await {
                Ok(n) => started = Some(n),
                Err(e) if tokio::time::Instant::now() >= end => bail!("restart {name}: {e}"),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        let node = started.expect("started");
        self.daemons.insert(name.to_owned(), node.daemon.clone());
        self.nodes.insert(name.to_owned(), node);
        for (n, f) in &links {
            if let Some(l) = self.links.get(n, f) {
                l.gate.heal();
            }
        }
        self.wait_links_up(LINKS_UP).await
    }

    /// `app.status` on `node`.
    pub async fn status(&self, node: &str, app: Option<&str>) -> Result<Vec<InstanceStatus>> {
        let mut c = self.client(node).await?;
        Ok(call::<fm::AppStatus>(&mut c, &AppStatusParams { app: app.map(str::to_owned) }).await?.instances)
    }

    /// `app.logs` of `app/role` on `node` (from the start).
    pub async fn logs(&self, node: &str, app: &str, role: &str) -> Result<AppLogsResult> {
        let mut c = self.client(node).await?;
        call::<fm::AppLogs>(&mut c, &AppLogsParams { app: app.to_owned(), role: role.to_owned(), since_seq: 0, max_bytes: 0, run: None }).await
    }

    /// stdout lines of `app/role` on `node`.
    pub async fn out_lines(&self, node: &str, app: &str, role: &str) -> Vec<String> {
        self.logs(node, app, role).await.map(|l| l.lines.into_iter().filter(|l| l.stream == mmux_proto::fleet::LogStream::Out).map(|l| l.text).collect()).unwrap_or_default()
    }

    /// Until every instance the placement puts on a node for `app` is
    /// `running` there (`app.status`); a scheduled job role: `scheduled` (or running a run).
    pub async fn wait_running(&self, app: &str, timeout: Duration) -> Result<()> {
        let (_, p) = self.placement();
        let ap = p.apps.get(app).ok_or_else(|| anyhow!("{app} is not placed"))?;
        let want: Vec<(String, String)> = ap.roles.iter().filter(|(_, rp)| rp.committed).flat_map(|(r, rp)| rp.nodes.iter().map(move |n| (n.clone(), r.clone()))).collect();
        let end = tokio::time::Instant::now() + timeout;
        loop {
            let mut missing = Vec::new();
            for (node, role) in &want {
                let st = self.status(node, Some(app)).await?;
                let inst = st.iter().find(|i| i.role == *role);
                if inst.is_none_or(|i| !matches!(i.state, InstanceState::Running | InstanceState::Scheduled)) { // a job role is up when scheduled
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

    /// One fake clock for every node's job scheduler (wall time `wall_ms`): tests fire scheduled
    /// jobs by moving it ([`mmuxd::apps::jobs::FakeClock::advance`] / `suspend`), never by sleeping.
    /// Install it before the app, so its schedules count from the fake time.
    pub fn fake_clock(&self, wall_ms: u64) -> Arc<mmuxd::apps::jobs::FakeClock> {
        let c = mmuxd::apps::jobs::FakeClock::new(wall_ms);
        for d in self.daemons.values() {
            d.apps.jobs.set_clock(c.clone());
            d.apps.blobs.set_clock(c.clone()); // blob ttls count with the same clock (docs/apps.md §16)
        }
        c
    }

    /// A request from the instance `app/role` on `node` (through its app socket).
    pub async fn request_as(&self, node: &str, app: &str, role: &str, to: &str, topic: &str, data: Value) -> Result<Value, RpcError> { self.request_as_within(node, app, role, to, topic, data, Duration::from_secs(10)).await }

    /// [`request_as`](Self::request_as) with the request's own `timeout_ms` (f47: a request
    /// that must fail need not wait the 10 s a request that must succeed is given).
    #[allow(clippy::too_many_arguments)]
    pub async fn request_as_within(&self, node: &str, app: &str, role: &str, to: &str, topic: &str, data: Value, timeout: Duration) -> Result<Value, RpcError> {
        let r = self.app_call(node, app, role, "bus.request", json!({"to": to, "topic": topic, "data": data, "timeout_ms": timeout.as_millis() as u64})).await?;
        Ok(r.get("reply").cloned().unwrap_or(Value::Null))
    }

    /// Any app-socket method as the instance `app/role` on `node`.
    pub async fn app_call(&self, node: &str, app: &str, role: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        let sock = self.daemons.get(node).ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, format!("no node {node}")))?.apps.socket_path(app, role);
        let method = method.to_owned();
        let r = tokio::task::spawn_blocking(move || {
            let c = mmux_app_sdk::Client::connect(&sock)?;
            c.call_timeout(&method, params, Duration::from_secs(15))
        })
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        r.map_err(|e| {
            let code = serde_json::to_value(e.code).ok().and_then(|c| serde_json::from_value::<ErrorCode>(c).ok()).unwrap_or(ErrorCode::Internal);
            match e.reason {
                Some(r) => fleet_error(code, &r, e.message),
                None => RpcError::new(code, e.message),
            }
        })
    }

    /// `net.status` of `node` (its own view of its fabrics).
    pub fn net_status(&self, node: &str) -> NetStatus {
        let d = self.daemon(node);
        d.net.status(&d.bus.node())
    }

    /// `queue.stats` of `app`'s queue `queue`, on the node hosting it.
    pub async fn queue_stats(&self, app: &str, queue: &str) -> Result<QueueStats> {
        let ctl = self.ctl();
        let m = ctl.apps().get(app).cloned().ok_or_else(|| anyhow!("{app} is not installed"))?;
        let role = m.roles.iter().find(|(_, r)| r.queue.as_deref() == Some(queue)).map(|(n, _)| n.clone()).ok_or_else(|| anyhow!("{app} has no queue {queue}"))?;
        let (_, p) = self.placement();
        let node = p.apps.get(app).and_then(|ap| ap.roles.get(&role)).and_then(|rp| rp.nodes.first().cloned()).ok_or_else(|| anyhow!("{app}/{role} is not placed"))?;
        let v = self.app_call(&node, app, &role, "queue.stats", json!({"queue": queue})).await.map_err(|e| anyhow!("queue.stats on {node}: {e:?}"))?;
        Ok(serde_json::from_value(v)?)
    }

    /// Every event of the Mac relay and the hubs so far, in arrival order.
    pub fn feed(&self) -> Vec<FeedItem> { self.feed.lock().unwrap().clone() }

    /// Until an event matching `f` is in the feed.
    pub async fn wait_feed(&self, timeout: Duration, f: impl Fn(&FeedItem) -> bool) -> Option<FeedItem> {
        let end = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(i) = self.feed.lock().unwrap().iter().find(|i| f(i)) {
                return Some(i.clone());
            }
            if tokio::time::Instant::now() >= end {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    // ------------------------------------------------------------ links

    fn gate(&self, node: &str, fabric: &str) -> Arc<cut::Forwarder> {
        let fabric = if fabric == "default" || (fabric == "home" && self.network.is_none()) { self.mac_fabric.as_str() } else { fabric };
        self.links.get(node, fabric).unwrap_or_else(|| panic!("no link {node} → {fabric} (links: {:?})", self.links.keys()))
    }

    /// Drop `node`'s connection(s) to `fabric`'s hub: a ws link's session
    /// redials and resumes; a relay-mac HostConn reconnects.
    pub fn cut_link(&self, node: &str, fabric: &str) { self.gate(node, fabric).gate.cut(); }

    /// Cut and refuse new connections until [`FakeFleet::heal_link`].
    pub fn block_link(&self, node: &str, fabric: &str) {
        let g = self.gate(node, fabric);
        g.gate.block();
        g.gate.cut();
    }

    pub fn heal_link(&self, node: &str, fabric: &str) { self.gate(node, fabric).gate.heal(); }

    /// The forwarder of `node`'s link into `fabric` (counts, state).
    pub fn link(&self, node: &str, fabric: &str) -> Arc<cut::Forwarder> { self.gate(node, fabric) }

    /// Until every fabric in every node's `net.status` is `up` and attached, and every hub
    /// holds each of its fabric's nodes attached (else an error listing each node's `net.status`).
    ///
    /// `up` alone is the link session; the relay attaches over it afterwards (`up (attaching)`,
    /// `attached: false`), and the hub marks the node attached only once the node answered
    /// `relay.attach`. A fleet is up when both ends say so.
    pub async fn wait_links_up(&self, timeout: Duration) -> Result<()> {
        let end = tokio::time::Instant::now() + timeout;
        loop {
            let mut bad = Vec::new();
            let hub_nodes: Vec<(String, Vec<mmux_relay::NodeState>)> = self.hubs.iter().map(|h| (h.fabric.clone(), h.hub.relay.state().nodes)).collect();
            for n in self.nodes.keys() {
                let st = self.net_status(n);
                let hub_attached = |fabric: &str| hub_nodes.iter().find(|(f, _)| f == fabric).is_none_or(|(_, ns)| ns.iter().any(|s| s.name == *n && s.attached));
                let down: Vec<String> = st.fabrics.iter().filter(|f| f.state != "up" || !mmuxd::net::fabric_routable(f) || !hub_attached(&f.fabric)).map(|f| format!("{}={}", f.fabric, f.state)).collect();
                let unattached = self.network.is_none() && self.mac_nodes.contains(n) && self.daemon(n).bus.relay_conn().is_none();
                if !down.is_empty() || unattached || (self.network.is_some() && self.daemon(n).bus.node() != *n) {
                    bad.push(n.clone());
                }
            }
            if bad.is_empty() {
                return Ok(());
            }
            if tokio::time::Instant::now() >= end {
                let all: Vec<String> = self.nodes.keys().map(|n| format!("  {n} (bus node {:?}): {:?}", self.daemon(n).bus.node(), self.net_status(n))).collect();
                bail!("links not up after {timeout:?} on {bad:?}; net.status:\n{}\nhubs: {hub_nodes:?}", all.join("\n"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    // ------------------------------------------------------------ the Mac

    /// The controller on its state dir (the same dir across `mac_down` / `mac_up`).
    fn ctl_up(&self) -> Result<()> {
        let dir = self.root().join("ctl");
        let keys = Arc::new(FileKeyProvider::new(dir.join("keys")));
        let (sdir, state) = self.nodes.get("mac").map(|n| (n.dir.join("xdg/config/mmux/fleet"), n.dir.join("xdg/data/mmux/fleet"))).unwrap_or_else(|| (dir.join("secrets"), dir.join("state"))); // f46: the Mac's $XDG_CONFIG_HOME|$XDG_DATA_HOME/mmux/fleet (as the app), which its daemon's secretserve reads
        let secrets = Arc::new(FileSecrets::new(sdir));
        let c = Controller::new(self.ctl_link.clone(), keys, secrets, &state).map_err(|e| anyhow!("controller: {e}"))?;
        c.set_config(self.ctl_cfg.clone());
        c.set_wait_running(mmux_fleetctl::install::WAIT_RUNNING); // the shipped cap: a loaded machine needs it
        *self.ctl.lock().unwrap() = Some(Arc::new(c));
        Ok(())
    }

    /// The Mac relay over the unix forwarders + the controller's direct links to those nodes.
    async fn mac_side_up(&self) -> Result<()> {
        let set = StaticNodes::new();
        let mut conns = Vec::new();
        for n in &self.mac_nodes {
            let path = cut::mac_sock(&self.nodes[n].dir);
            let c = host_conn(n, &path, "fakefleet-mac-relay").await?;
            set.insert(n, c.clone());
            conns.push(c);
            let cc = host_conn(n, &path, "fakefleet-mac-ctl").await?;
            self.direct.add(n, Arc::new(cc.clone()));
            conns.push(cc);
        }
        if self.mac_nodes.iter().any(|n| n == "mac") {
            set.set_local("mac");
        }
        let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, mmux_relay::RelayConfig::default(), "mac");
        if let Some(d) = self.ctl.lock().unwrap().as_ref().and_then(|c| fleet::relay_docs(c)) {
            relay.set_fleet(d);
        }
        self.follow(&relay, "mac", &self.mac_fabric);
        let gen = self.mac_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *self.mac.lock().unwrap() = Some(MacUp { gen, relay, conns });
        for n in &self.mac_nodes {
            let d = self.daemon(n);
            if !wait_for(T, || d.bus.relay_conn().is_some()).await {
                bail!("{n} never attached to the Mac relay");
            }
        }
        Ok(())
    }

    /// Every Mac link: relay-mac forwarders and the mac node's own hub links.
    fn mac_links(&self) -> Vec<(String, String)> { self.links.keys().into_iter().filter(|(n, f)| *f == self.mac_fabric || n == "mac").collect() }

    /// The Mac goes away: the relay, the controller, and every link of the
    /// Mac (relay-mac conns, the mac node's hub sessions) cut and refused.
    pub async fn mac_down(&self) {
        assert!(self.has_mac, "mac_down on a fleet without a Mac");
        *self.ctl.lock().unwrap() = None;
        let up = self.mac.lock().unwrap().take();
        if let Some(up) = up {
            up.relay.stop().await;
            for c in &up.conns {
                c.close();
            }
        }
        for n in &self.mac_nodes {
            self.direct.remove(n);
        }
        for (n, f) in self.mac_links() {
            self.block_link(&n, &f);
        }
    }

    /// The Mac comes back on the same state dirs: links healed, relay and
    /// controller restarted, docs re-pushed; waits until every link is up.
    pub async fn mac_up(&self) -> Result<()> {
        assert!(self.has_mac, "mac_up on a fleet without a Mac");
        for (n, f) in self.mac_links() {
            self.heal_link(&n, &f);
        }
        self.ctl_up()?;
        self.mac_side_up().await?;
        self.ctl().push_docs().await.map_err(|e| anyhow!("push after mac_up: {e}"))?;
        self.sync_relay();
        self.wait_links_up(LINKS_UP).await
    }

    /// Whether the Mac is up.
    pub fn mac_is_up(&self) -> bool { self.mac.lock().unwrap().is_some() }

    /// Hand the controller's newest docs to the Mac relay.
    pub fn sync_relay(&self) {
        let ctl = self.ctl.lock().unwrap().clone();
        if let (Some(c), Some(m)) = (ctl, self.mac.lock().unwrap().as_ref()) {
            if let Some(d) = fleet::relay_docs(&c) {
                m.relay.set_fleet(d);
            }
        }
    }

    /// Keep the Mac relay's docs = the controller's (polls every 50 ms).
    fn docs_sync(&self) {
        if !self.has_mac {
            return;
        }
        let (ctl, mac) = (self.ctl.clone(), self.mac.clone());
        let t = tokio::spawn(async move {
            let mut last: Option<(u64, BTreeMap<mmux_fleet::DocKind, u64>)> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let c = ctl.lock().unwrap().clone();
                let r = mac.lock().unwrap().as_ref().map(|m| (m.gen, m.relay.clone()));
                let (Some(c), Some((gen, r))) = (c, r) else { continue };
                let v = fleet::doc_versions(&c);
                if last.as_ref() != Some(&(gen, v.clone())) {
                    if let Some(d) = fleet::relay_docs(&c) {
                        r.set_fleet(d);
                    }
                    last = Some((gen, v));
                }
            }
        });
        self.tasks.lock().unwrap().push(t.abort_handle());
    }

    /// Subscribe the feed to `relay`'s events.
    fn follow(&self, relay: &Relay, name: &str, fabric: &str) {
        let mut rx = relay.events();
        let (feed, name, fabric) = (self.feed.clone(), name.to_owned(), fabric.to_owned());
        let t = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => feed.lock().unwrap().push(FeedItem { relay: name.clone(), fabric: fabric.clone(), event }),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => tracing::warn!("fakefleet feed lagged {n} events of {name}"),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        self.tasks.lock().unwrap().push(t.abort_handle());
    }

    // ------------------------------------------------------------ shutdown

    /// Stop every supervised instance, hub, relay and task (call at the end
    /// of a test; `Drop` does it too).
    pub async fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        for d in self.daemons.values() {
            d.shutdown().await;
        }
        for h in &self.hubs {
            h.hub.stop().await;
        }
        *self.ctl.lock().unwrap() = None;
        let up = self.mac.lock().unwrap().take();
        if let Some(up) = up {
            up.relay.stop().await;
            for c in &up.conns {
                c.close();
            }
        }
        self.close_rest();
    }

    /// Tasks, direct links, forwarders, servers.
    fn close_rest(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        for n in self.nodes.keys() {
            if let Some(c) = self.direct.conn(n) {
                c.close();
            }
            self.direct.remove(n);
        }
        self.links.clear();
        for n in self.nodes.values() {
            n.server.abort();
        }
    }

    /// Kill every instance's process group without a runtime to await on.
    fn kill_all(&self) {
        for d in self.daemons.values() {
            for i in d.apps.supervisor.status() {
                if let Some(pid) = i.pid {
                    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &format!("-{pid}")]).status();
                    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &pid.to_string()]).status();
                }
            }
        }
    }
}

impl Drop for FakeFleet {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::SeqCst) {
            match tokio::runtime::Handle::try_current() {
                Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| h.block_on(self.shutdown())),
                _ => {
                    self.kill_all();
                    self.closed.store(true, Ordering::SeqCst);
                    self.close_rest();
                }
            }
        }
        // the root (and every socket, state dir, bundle under it) goes with the TempDir
        drop(self.root.take());
    }
}

#[cfg(test)]
mod timer_tests {
    use super::*;

    /// f47: the fast timers keep sane ratios and change nothing else.
    #[test]
    fn fast_timers_are_short_with_sane_ratios() {
        let f = fast_timers();
        let prod = mmuxd::config::AppsSection::default();
        assert_eq!(mmuxd::config::AppsSection { queue_expire_ms: prod.queue_expire_ms, stream_accept_ms: prod.stream_accept_ms, stream_eof_grace_ms: prod.stream_eof_grace_ms, restart_backoff_ms: prod.restart_backoff_ms, health_grace_ms: prod.health_grace_ms, ..f.clone() }, prod, "only timers differ"); // f41: + supervisor timers
        // the expiry scan is far below the shortest lease the store accepts
        assert!(f.queue_expire_ms * 10 <= 1_000, "{f:?}"); // mmux_appstate::queue::MIN_LEASE_MS
        assert!(f.stream_accept_ms >= 1_000 && f.stream_eof_grace_ms >= 100, "{f:?}");
        let s = session_opts();
        assert!(s.heartbeat * 3 <= s.dead_after() && s.backoff_min < s.backoff_max && s.resume_window > s.dead_after() * 10, "{s:?}");
    }
}
