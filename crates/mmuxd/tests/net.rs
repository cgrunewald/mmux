//! The daemon end of the network layer (bead f22, harness/apps/CONTRACTS.md
//! §5.5, §6.5, §6.6.2, §9.8): `Net` dials one link session per fabric from the
//! signed network doc, routes by fabric, reports link health and paths.
//!
//! ```text
//!  Mac relay (Relay "mac", StaticNodes, attaches as `default` = fabric home)
//!     ├── omarchy ── [[link]] tailscale ══╗
//!     ├── atlas                           ║ wss + session (CutDriver(WsDriver, PinOnly), token from the daemon env)
//!     └── mac (gateway home + devboxes) ══╣
//!                                 devbox ═╣
//!                                         ▼
//!  hub (mmux_relay accept mode, own runtime) ◄─unix─ beads-hub mmuxd (hub node of devboxes)
//! ```
//!
//! Every daemon is enrolled; roster + network docs are signed with a test
//! fleet key and pushed; the daemons' own `Net` does all dialing.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use common::{config, subscribe, tmpdir, T};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{network, signed::sign_doc, DocKind, FleetKey, Machine, Roster, SignedDoc};
use mmux_link::{
    session::SessionOpts,
    ws::{Roots, ServerTls, WsClientConfig, WsDriver, WsListener},
    DialTarget, LinkConn, LinkDriver, LinkError, LinkListener,
};
use mmux_proto::{
    events::t,
    fleet::{m as fm, t as ft, FabricStatus, FleetEnrollParams, FleetPushParams, NetPathParams, NetStatus},
    methods::{m, Empty},
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    Value,
};
use mmux_relay::{
    accept::{HubOpts, HubTls},
    policy, Hub, HubConfig, Nodes, Relay, RelayConfig, RelayEvent, StaticNodes,
};
use mmuxd::{net::status_text, server, testclient::TestClient, Daemon};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

const TOKEN: &str = "tok-f22-never-log-me-7c41";
const TOKEN_ENV: &str = "HUB_TOKEN";

// ------------------------------------------------------------------ log capture

/// Every tracing event at every level, from every test in this binary.
fn log() -> Arc<Mutex<String>> {
    static LOG: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(String::new()));
        let _ = tracing::subscriber::set_global_default(Capture(log.clone()));
        log
    })
    .clone()
}

struct Capture(Arc<Mutex<String>>);
struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) { let _ = write!(self.0, "{}={v:?} ", f.name()); }
}

// mmux's own events at debug and up: every rustls/tungstenite/tokio trace event behind this one
// lock, rescanned by `logged` every 20 ms, starved a loaded run (#30)
impl tracing::Subscriber for Capture {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool { m.target().starts_with("mmux") && *m.level() <= tracing::Level::DEBUG }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> { Some(tracing::level_filters::LevelFilter::DEBUG) }
    fn new_span(&self, a: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        a.record(&mut Fields(&mut self.0.lock().unwrap()));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, r: &tracing::span::Record<'_>) { r.record(&mut Fields(&mut self.0.lock().unwrap())); }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, e: &tracing::Event<'_>) {
        let mut s = self.0.lock().unwrap();
        let _ = write!(s, "\n{} ", e.metadata().target());
        e.record(&mut Fields(&mut s));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// ------------------------------------------------------------------ watchdog

/// A test (process: nextest runs one per process) still running after `WATCHDOG`, its teardown
/// included, prints the captured log's tail and aborts: a hang fails fast with a trail instead of
/// a silent runner kill (#30). Never cancelled: the process ends with the test.
const WATCHDOG: Duration = Duration::from_secs(240);

fn watchdog() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let name = std::thread::current().name().unwrap_or("?").to_owned();
        std::thread::spawn(move || {
            std::thread::sleep(WATCHDOG);
            // try_lock: the hang may be someone holding it
            let tail = match log().try_lock() {
                Ok(l) => l.lines().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"),
                Err(_) => "(the log lock is held)".to_owned(),
            };
            eprintln!("watchdog: {name} still running after {}s; last log lines:\n{tail}", WATCHDOG.as_secs());
            std::process::abort();
        });
    });
}

// ------------------------------------------------------------------ helpers

/// Some captured log line holds every one of `parts`.
fn logged(parts: &[&str]) -> bool { log().lock().unwrap().lines().any(|l| parts.iter().all(|p| l.contains(p))) }

async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

fn fast() -> SessionOpts {
    SessionOpts { backoff_min: Duration::from_millis(20), backoff_max: Duration::from_millis(200), heartbeat: Duration::from_secs(1), resume_window: Duration::from_secs(20), handshake: Duration::from_secs(5) }
}

fn allow_all() -> RelayConfig { policy::parse("allow = [\"* -> * topic:**\"]\n").unwrap() }

fn fabric<'a>(s: &'a NetStatus, f: &str) -> Option<&'a FabricStatus> { s.fabrics.iter().find(|x| x.fabric == f) }

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

fn signal(topic: &str, to: &str, durable: bool) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Signal, to: Some(to.into()), data: Value::from(7), durable, ..Default::default() }
}

/// A `WsDriver` whose links the test can cut, and whose dials it can refuse.
struct CutDriver {
    ws: WsDriver,
    cut: watch::Sender<u64>,
    refuse: AtomicBool,
}

impl CutDriver {
    fn new() -> Arc<CutDriver> { Arc::new(CutDriver { ws: WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: String::new() }), cut: watch::channel(0).0, refuse: AtomicBool::new(false) }) }

    /// Drop every open link; with `refuse`, every redial fails until `heal`.
    fn down(&self) {
        self.refuse.store(true, Ordering::SeqCst);
        self.cut.send_modify(|g| *g += 1);
    }

    fn heal(&self) { self.refuse.store(false, Ordering::SeqCst); }
}

#[async_trait]
impl LinkDriver for CutDriver {
    fn name(&self) -> &str { "ws" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(LinkError::Dial("test: link down".into()));
        }
        let mut inner = self.ws.dial(t).await?;
        let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(64);
        let (in_tx, in_rx) = mpsc::channel::<Bytes>(64);
        let (closed_tx, closed) = watch::channel(None);
        let mut cut = self.cut.subscribe();
        cut.borrow_and_update();
        let describe = inner.describe.clone();
        tokio::spawn(async move {
            let why = loop {
                tokio::select! {
                    _ = cut.changed() => break "cut",
                    m = out_rx.recv() => match m {
                        Some(b) => if inner.tx.send(b).await.is_err() { break "closed" },
                        None => break "closed",
                    },
                    m = inner.rx.recv() => match m {
                        Some(b) => if in_tx.send(b).await.is_err() { break "closed" },
                        None => break "peer closed",
                    },
                }
            };
            closed_tx.send_replace(Some(why.to_owned()));
            drop(inner);
        });
        Ok(LinkConn { tx: out_tx, rx: in_rx, closed, describe })
    }
}

// ------------------------------------------------------------------ daemons

struct D {
    name: String,
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    cut: Arc<CutDriver>,
}

impl D {
    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }

    fn status(&self) -> NetStatus { self.daemon.net.status(&self.daemon.bus.node()) }

    fn state(&self, f: &str) -> String { fabric(&self.status(), f).map(|s| s.state.clone()).unwrap_or_default() }

    async fn listener(&self, patterns: &[&str]) -> TestClient {
        let mut c = self.client().await;
        c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|s| s.to_string()).collect() }).await;
        c
    }
}

/// A daemon whose `Net` reads the token from a test env and dials through a cuttable driver.
async fn daemon(name: &str) -> D {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    let cut = CutDriver::new();
    daemon.net.set_env(Arc::new(|k: &str| (k == TOKEN_ENV).then(|| TOKEN.to_owned())));
    daemon.net.set_driver("ws", cut.clone());
    daemon.net.set_session_opts(fast());
    D { name: name.into(), _dir: dir, sock, daemon, cut }
}

// ------------------------------------------------------------------ the hub

/// The hub on its own runtime, so a test can crash it (no `bye`).
struct HubRt {
    rt: Option<tokio::runtime::Runtime>,
    hub: Arc<Hub>,
}

impl Drop for HubRt {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl HubRt {
    fn attached(&self, node: &str) -> bool { self.hub.relay.state().nodes.iter().any(|n| n.name == node && n.attached) }
}

// ------------------------------------------------------------------ the world

struct World {
    fleet: FleetKey,
    nodes: BTreeMap<String, D>,
    pubs: BTreeMap<String, String>,
    url: String,
    pin: String,
    tls: tempfile::TempDir,
    tokens: PathBuf,
    _tokdir: tempfile::TempDir,
    hub: Option<HubRt>,
    mac: Option<Relay>,
    version: u64,
    /// `true`: the hub holds every node's re-attach (HubOpts::hold_attach).
    hold: watch::Sender<bool>,
}

fn network_toml(url: &str, pin: &str, devboxes: &[&str]) -> String {
    let members: Vec<String> = devboxes.iter().map(|m| format!("{m:?}")).collect();
    format!(
        r#"
[[fabric]]
name = "home"
machines = ["omarchy", "atlas"]
link = "relay-mac"
hub = "mac"

[[fabric]]
name = "devboxes"
machines = [{members}]
link = "ws"
hub = "{url}"
hub_pin = "{pin}"
heartbeat = "1s"
auth = {{ kind = "token", env = "{TOKEN_ENV}" }}

[[hub]]
fabric = "devboxes"
on = "beads-hub"
listen = "{url}"
tls = "self-signed"

[[gateway]]
on = "mac"
fabrics = ["home", "devboxes"]

[[link]]
name = "tailscale"
driver = "ws"
url = "{url}"
fabric = "devboxes"

[machines.omarchy]
links = ["tailscale", "relay-mac"]
"#,
        members = members.join(", ")
    )
}

impl World {
    /// Daemons `names` (always incl. beads-hub), enrolled, docs pushed; the hub
    /// and (when `mac_relay`) the Mac relay up.
    async fn start(names: &[&str], mac_relay: bool) -> World {
        log();
        watchdog();
        // the hub's cert and port, before the doc that pins them
        let tls = tmpdir();
        let probe = WsListener::bind("wss://127.0.0.1:0/bus", ServerTls::SelfSigned { dir: tls.path().to_owned() }).await.unwrap();
        let (url, pin) = (probe.local_url(), probe.fingerprint().unwrap());
        drop(probe);
        let tokdir = tmpdir();
        let tokens = tokdir.path().join("tokens");
        let hex: String = Sha256::digest(TOKEN.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(&tokens, format!("{hex}\n")).unwrap();

        let fleet = FleetKey::generate().unwrap();
        let mut nodes = BTreeMap::new();
        let mut pubs = BTreeMap::new();
        for n in names {
            let d = daemon(n).await;
            let mut c = d.client().await;
            let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: (*n).into(), fleet_pub: fleet.public().0 }).await;
            pubs.insert(n.to_string(), id.sign_pub);
            nodes.insert(n.to_string(), d);
        }
        let mut w = World { fleet, nodes, pubs, url, pin, tls, tokens, _tokdir: tokdir, hub: None, mac: None, version: 0, hold: watch::channel(false).0 };
        w.push(&["devbox"]).await;
        if mac_relay {
            w.mac_relay().await;
        }
        w.start_hub().await;
        w
    }

    fn d(&self, n: &str) -> &D { &self.nodes[n] }

    /// Sign roster v1 + network v(n+1) with `devboxes` as that fabric's machines; push to every daemon.
    async fn push(&mut self, devboxes: &[&str]) {
        self.version += 1;
        let mut roster = Roster { fleet: self.fleet.public().0, ..Default::default() };
        for (n, p) in &self.pubs {
            roster.machines.insert(n.clone(), Machine { sign_pub: p.clone(), hub: n == "beads-hub", control: n == "mac", ..Default::default() });
        }
        let net = network::parse(&network_toml(&self.url, &self.pin, devboxes)).expect("network.toml");
        let now = mmux_relay::now_ms();
        let docs: Vec<SignedDoc> = vec![sign_doc(DocKind::Roster, 1, &roster, &self.fleet, now).unwrap(), sign_doc(DocKind::Network, self.version, &net, &self.fleet, now).unwrap()];
        for d in self.nodes.values() {
            let mut c = d.client().await;
            c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.iter().cloned().map(Into::into).collect() }).await;
        }
    }

    /// The Mac relay of fabric home: omarchy, atlas and the mac gateway (its local node).
    async fn mac_relay(&mut self) {
        let set = StaticNodes::new();
        for n in ["omarchy", "atlas", "mac"] {
            let Some(d) = self.nodes.get(n) else { continue };
            let c: DynConnector = Arc::new(LocalConnector { socket: Some(d.sock.clone()), mmuxd: None });
            let ui: Ui = Arc::new(NullUi);
            let opts = ConnectOpts { client_name: format!("net-test-{n}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
            set.insert(n, HostConn::connect(n, c, ui, opts).await.unwrap());
        }
        set.set_local("mac");
        self.mac = Some(Relay::start(Arc::new(set) as Arc<dyn Nodes>, allow_all(), "mac"));
    }

    async fn start_hub(&mut self) {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let cfg = HubConfig {
            fabric: "devboxes".into(),
            listen: self.url.clone(),
            tls: HubTls::SelfSigned(self.tls.path().to_owned()),
            local_socket: Some(self.d("beads-hub").sock.clone()),
            state_dir: self.tls.path().to_owned(),
            node: String::new(),
            tokens_file: Some(self.tokens.clone()),
        };
        let opts = HubOpts { session: fast(), relay: allow_all(), hold_attach: Some(self.hold.subscribe()), ..Default::default() };
        // the port was free a moment ago: retry while the probe listener lets go of it
        let mut hub = None;
        for _ in 0..100 {
            match rt.spawn(Hub::start_with(cfg.clone(), opts.clone())).await.unwrap() {
                Ok(h) => {
                    hub = Some(h);
                    break;
                }
                Err(e) => {
                    tracing::debug!("hub start: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
        let h = HubRt { rt: Some(rt), hub: Arc::new(hub.expect("the hub starts")) };
        assert!(wait_for(T, || h.attached("beads-hub")).await, "the hub box's own daemon never attached");
        self.hub = Some(h);
    }

    fn hub(&self) -> &HubRt { self.hub.as_ref().unwrap() }

    /// Crash the hub: every task and socket gone, no `bye`.
    fn crash_hub(&mut self) { drop(self.hub.take()); }

    /// `n` attached to the hub under fabric devboxes, and its Net reports it up.
    async fn joined(&self, n: &str) {
        let d = self.d(n);
        let ok = wait_for(T, || self.hub().attached(n) && d.daemon.bus.relay_of("devboxes").is_some() && d.daemon.bus.node() == n && d.state("devboxes") == "up").await;
        assert!(ok, "{n} never joined devboxes: {:?} {:?}", d.status(), d.daemon.bus.relay_conns());
    }
}

fn relay_saw(ev: &mut tokio::sync::broadcast::Receiver<RelayEvent>, id: &str) -> bool {
    while let Ok(e) = ev.try_recv() {
        match e {
            RelayEvent::Routed { id: i, .. } | RelayEvent::Denied { id: i, .. } if i == id => return true,
            _ => {}
        }
    }
    false
}

// ------------------------------------------------------------------ tests

/// devbox dials the hub and attaches as `devboxes`; the mac gateway holds two
/// attachments; omarchy's messages leave on the fabric its route picks, and
/// fall back to relay-mac when the tailscale link is down. Tokens stay out of
/// `net.status` and the logs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fabrics_attach_and_messages_pick_the_fabric() {
    let w = World::start(&["beads-hub", "devbox", "mac", "omarchy", "atlas"], true).await;
    for n in ["devbox", "mac", "omarchy"] {
        w.joined(n).await;
    }
    // the gateway: one attachment per fabric (the Mac relay files as `default` = home)
    let mac = w.d("mac");
    assert!(wait_for(T, || mac.daemon.bus.relay_of("default").is_some() && mac.daemon.bus.relay_of("devboxes").is_some()).await, "{:?}", mac.daemon.bus.relay_conns());
    assert!(wait_for(T, || mac.state("home") == "up" && mac.state("devboxes") == "up").await, "{:?}", mac.status());
    let st = mac.status();
    assert_eq!(st.network_version, 1);
    assert_eq!(fabric(&st, "devboxes").unwrap().link, "ws");
    assert_eq!(fabric(&st, "devboxes").unwrap().hub, "beads-hub");
    assert!(w.d("atlas").daemon.bus.relay_of("default").is_some() || wait_for(T, || w.d("atlas").daemon.bus.relay_of("default").is_some()).await);
    assert!(w.d("atlas").daemon.bus.relay_of("devboxes").is_none(), "atlas is home only");

    let mut on_hub = w.d("beads-hub").listener(&["f22.**"]).await;
    let mut on_atlas = w.d("atlas").listener(&["f22.**"]).await;
    let mut hub_feed = w.hub().hub.relay.events();
    let mut mac_feed = w.mac.as_ref().unwrap().events();
    let om = w.d("omarchy");
    let mut c = om.client().await;

    // omarchy → beads-hub: tailscale (devboxes) first in its links
    let hop = om.daemon.net.next_hop("beads-hub", "").unwrap();
    assert_eq!((hop.fabric.as_str(), hop.via_gateway.as_deref()), ("devboxes", None));
    let r = c.ok::<m::BusPublish>(&signal("f22.direct", "beads-hub", false)).await;
    assert!(on_hub.wait_until(T, |c| inbound(c).iter().any(|m| m.id == r.id)).await, "beads-hub never got the direct signal");
    assert!(wait_for(T, || relay_saw(&mut hub_feed, &r.id)).await, "the direct signal did not cross the devboxes hub");
    assert!(!relay_saw(&mut mac_feed, &r.id), "the direct signal went through the Mac");

    // omarchy → atlas: home, over the Mac relay
    let hop = om.daemon.net.next_hop("atlas", "").unwrap();
    assert_eq!(hop.fabric, "home");
    let r = c.ok::<m::BusPublish>(&signal("f22.home", "atlas", false)).await;
    assert!(on_atlas.wait_until(T, |c| inbound(c).iter().any(|m| m.id == r.id)).await, "atlas never got the home signal");
    assert!(wait_for(T, || relay_saw(&mut mac_feed, &r.id)).await, "the home signal did not cross the Mac relay");

    // devbox → beads-hub path, measured
    let mut dc = w.d("devbox").client().await;
    let p = dc.ok::<fm::NetPath>(&NetPathParams { from: None, to: "beads-hub".into() }).await;
    assert!(p.ms.is_some(), "no round trip: {p:?}");
    assert!(p.text.starts_with("devbox ─ws→ beads-hub   1 hop · "), "{}", p.text);

    // tailscale down → relay-mac (via the mac gateway)
    om.cut.down();
    assert!(wait_for(T, || om.state("devboxes") == "down").await, "{:?}", om.status());
    let hop = om.daemon.net.next_hop("beads-hub", "").unwrap();
    assert_eq!((hop.fabric.as_str(), hop.via_gateway.as_deref()), ("home", Some("mac")), "tailscale down must route over relay-mac");
    let r = c.ok::<m::BusPublish>(&signal("f22.fallback", "beads-hub", false)).await;
    assert!(wait_for(T, || relay_saw(&mut mac_feed, &r.id)).await, "the fallback signal never reached the Mac relay");
    let st = om.status();
    assert_eq!(fabric(&st, "devboxes").unwrap().link, "tailscale");
    assert!(fabric(&st, "devboxes").unwrap().last_error.is_some(), "{st:?}");
    om.cut.heal();
    assert!(wait_for(T, || om.state("devboxes") == "up").await, "{:?}", om.status());
    assert_eq!(om.daemon.net.next_hop("beads-hub", "").unwrap().fabric, "devboxes");

    // the token: in no status, in no log line
    for d in w.nodes.values() {
        let s = serde_json::to_string(&d.status()).unwrap();
        assert!(!s.contains(TOKEN), "{} net.status leaks the token: {s}", d.name);
        let mut c = d.client().await;
        let s = format!("{:?}", c.ok::<fm::NetStatus>(&Empty {}).await);
        assert!(!s.contains(TOKEN));
    }
    let l = log().lock().unwrap().clone();
    assert!(l.contains("net: dialing the fabric hub"), "the capture saw no net logs");
    assert!(!l.contains(TOKEN), "a log line carries the token");
}

/// Cut the ws link: net.status goes down, then up on the same session
/// (resumed), and every signal sent meanwhile arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_cut_shows_down_then_up_and_loses_nothing() {
    let w = World::start(&["beads-hub", "devbox"], false).await;
    w.joined("devbox").await;
    let dev = w.d("devbox");
    let mut ev = dev.client().await;
    subscribe(&mut ev, &["net.link"]).await;
    let mut on_hub = w.d("beads-hub").listener(&["f22.**"]).await;
    let conns = w.hub().hub.nodes.conns_created();

    log();
    dev.cut.down();
    assert!(wait_for(T, || dev.state("devboxes") == "down").await, "{:?}", dev.status());
    // the daemon log has the trail: the link went down and the fabric detached (warn)
    assert!(wait_for(T, || logged(&["net: link state", "fabric=devboxes", "to=down"])).await, "no `net: link state … to=down` line");
    assert!(wait_for(T, || logged(&["net: fabric detached", "fabric=devboxes"])).await, "no `net: fabric detached` line");
    let mut c = dev.client().await;
    let mut ids = BTreeSet::new();
    for i in 0..20 {
        let r = c.ok::<m::BusPublish>(&signal(&format!("f22.cut.{i}"), "beads-hub", false)).await;
        ids.insert(r.id);
    }
    dev.cut.heal();
    assert!(wait_for(T, || dev.state("devboxes") == "up").await, "{:?}", dev.status());
    assert!(wait_for(T, || logged(&["net: link state", "fabric=devboxes", "from=down", "to=up"])).await, "no `net: link state … to=up` line");
    assert!(wait_for(T, || logged(&["net: fabric attached", "fabric=devboxes"])).await, "no `net: fabric attached` line");
    assert!(on_hub.wait_until(T, |c| ids.iter().all(|id| inbound(c).iter().any(|m| &m.id == id))).await, "lost signals across the cut");
    let got: Vec<String> = inbound(&on_hub).into_iter().map(|m| m.id).filter(|i| ids.contains(i)).collect();
    assert_eq!(got.len(), ids.len(), "duplicates after resume");
    assert_eq!(w.hub().hub.nodes.conns_created(), conns, "resume made a new connection instead of resuming");
    // topic net.link: down, then up
    let states = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<ft::NetLink>().ok()).filter(|s| s.fabric == "devboxes").map(|s| s.state).collect::<Vec<_>>();
    assert!(ev.wait_until(T, |c| { let s = states(c); s.iter().position(|x| x == "down").is_some_and(|i| s[i..].iter().any(|x| x == "up")) }).await, "net.link: {:?}", states(&ev));
}

/// Link `up` is not bus `attached`. devbox gets a new session (its plan replaced, as
/// ws_drops_mid_claim does) while the hub holds the re-attach: the link reads `up`, but
/// `attached: false` (`up (attaching)`), sends get `no_route` and `net wait` keeps waiting.
/// Released, the hub attaches over the new session: `attached` (net.link says so), `net wait`
/// returns, and a send right after it routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn up_is_not_attached_until_the_hub_reattaches() {
    let w = World::start(&["beads-hub", "devbox"], false).await;
    w.joined("devbox").await;
    let dev = w.d("devbox");
    let devboxes = |d: &D| fabric(&d.status(), "devboxes").cloned().unwrap_or_default();
    assert!(wait_for(T, || devboxes(dev).attached == Some(true)).await, "{:?}", dev.status());
    assert!(devboxes(dev).attached_since_ms > 0);
    let mut ev = dev.client().await;
    subscribe(&mut ev, &["net.link"]).await;
    let mut on_hub = w.d("beads-hub").listener(&["f22.**"]).await;

    // hold the hub's re-attach; a new session for devbox
    w.hold.send_replace(true);
    dev.daemon.net.apply(&mmux_fleet::Topology::build(&Default::default(), &Default::default()), "devbox");
    dev.daemon.net.reload();
    assert!(wait_for(T, || devboxes(dev).state == "up").await, "devbox never redialed: {:?}", dev.status());
    let st = devboxes(dev);
    assert_eq!((st.attached, st.attached_since_ms), (Some(false), 0), "link up, the hub has not re-attached: {st:?} {:?}", dev.daemon.bus.relay_conns());
    let text = status_text(&dev.status(), now_ms_after(&dev.status()));
    assert!(text.starts_with("devboxes: hub beads-hub up (attaching) "), "{text}");
    let mut c = dev.client().await;
    let e = c.call::<m::BusPublish>(&signal("f22.early", "beads-hub", false)).await.unwrap().unwrap_err();
    assert_eq!(mmux_proto::fleet::reason_of(&e), Some("no_route"), "not attached must not route: {e:?}");

    // net wait: asks again and again, and does not return while the attach is held
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (d, n) = (dev.daemon.clone(), polls.clone());
    let waiter = tokio::spawn(async move {
        let fetch = || {
            n.fetch_add(1, Ordering::SeqCst);
            let s = d.net.status(&d.bus.node());
            async move { Ok(s) }
        };
        mmuxd::net::wait_routable(fetch, &["devboxes".to_owned()], T, Duration::from_millis(20)).await
    });
    assert!(wait_for(T, || polls.load(Ordering::SeqCst) >= 5 || waiter.is_finished()).await);
    assert!(!waiter.is_finished(), "net wait returned while the hub had not re-attached");
    assert_eq!(devboxes(dev).attached, Some(false));

    // released: the hub attaches over the new session
    w.hold.send_replace(false);
    let got = tokio::time::timeout(T, waiter).await.expect("net wait never returned").unwrap();
    let st = got.expect("routable");
    assert!(fabric(&st, "devboxes").is_some_and(|f| f.attached == Some(true) && f.attached_since_ms > 0), "{st:?}");
    // a send right after `net wait` routes (no retry)
    let r = c.ok::<m::BusPublish>(&signal("f22.attached", "beads-hub", false)).await;
    assert!(on_hub.wait_until(T, |c| inbound(c).iter().any(|m| m.id == r.id)).await, "the send after net wait never arrived");
    assert!(!status_text(&dev.status(), now_ms_after(&dev.status())).contains("attaching"));
    // topic net.link: up without attached, then attached
    let seen = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<ft::NetLink>().ok()).filter(|s| s.fabric == "devboxes").map(|s| (s.state, s.attached)).collect::<Vec<_>>();
    let up_then_attached = |c: &TestClient| {
        let s = seen(c);
        s.iter().position(|x| *x == ("up".to_owned(), Some(false))).is_some_and(|i| s[i..].contains(&("up".to_owned(), Some(true))))
    };
    assert!(ev.wait_until(T, up_then_attached).await, "net.link: {:?}", seen(&ev));
}

/// The hub goes away: a durable message waits in the queue and net.status
/// counts it for devboxes; the hub returns and it is delivered once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_gone_queues_durable_then_flushes() {
    let mut w = World::start(&["beads-hub", "devbox"], false).await;
    w.joined("devbox").await;
    let mut on_hub = w.d("beads-hub").listener(&["f22.**"]).await;
    w.crash_hub();
    let dev = w.d("devbox");
    assert!(wait_for(T, || dev.state("devboxes") == "down").await, "{:?}", dev.status());
    let mut c = dev.client().await;
    let r = c.ok::<m::BusPublish>(&signal("f22.done", "beads-hub", true)).await;
    assert!(wait_for(T, || fabric(&dev.status(), "devboxes").is_some_and(|f| f.queued == 1)).await, "{:?}", dev.status());
    // fu-agents: between redials the link reads `connecting`, not `unreachable` (a loaded run catches
    // it there): wait for the unreachable text instead of reading it once
    let text = || status_text(&dev.status(), mmux_relay::now_ms());
    let ok = |t: &str| t.starts_with("devboxes: hub beads-hub unreachable ") && t.contains(" · 1 durable queued · links: ws down");
    assert!(wait_for(T, || ok(&text())).await, "{}", text());
    assert_eq!(dev.status().queued, 1);

    w.start_hub().await;
    w.joined("devbox").await;
    assert!(on_hub.wait_until(T, |c| inbound(c).iter().any(|m| m.id == r.id)).await, "the durable message was not flushed");
    let dev = w.d("devbox");
    assert!(wait_for(T, || dev.status().queued == 0 && fabric(&dev.status(), "devboxes").is_some_and(|f| f.queued == 0)).await, "{:?}", dev.status());
    assert_eq!(inbound(&on_hub).iter().filter(|m| m.id == r.id).count(), 1, "delivered twice");
}

/// A network doc that drops devbox from devboxes closes its session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_doc_removing_the_fabric_closes_the_session() {
    log();
    let mut w = World::start(&["beads-hub", "devbox"], false).await;
    w.joined("devbox").await;
    w.push(&["beads-hub"]).await;
    let dev = w.d("devbox");
    assert!(wait_for(T, || dev.daemon.bus.relay_of("devboxes").is_none() && fabric(&dev.status(), "devboxes").is_none()).await, "{:?} {:?}", dev.status(), dev.daemon.bus.relay_conns());
    assert!(wait_for(T, || !w.hub().attached("devbox")).await, "the hub still has devbox attached");
    assert!(wait_for(T, || w.hub().hub.sessions() == 0).await, "the hub still holds {} session(s)", w.hub().hub.sessions());
    assert!(logged(&["net: link plan gone or changed", "fabric=devboxes"]), "no `link plan gone` line");
    assert_eq!(dev.status().network_version, 2);
    let mut c = dev.client().await;
    let e = c.call::<m::BusPublish>(&signal("f22.gone", "beads-hub", false)).await.unwrap().unwrap_err();
    assert_eq!(mmux_proto::fleet::reason_of(&e), Some("no_route"), "{e:?}");
}

/// `net.path` and `net.status` text on the design's network.toml, seen from omarchy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn net_path_and_status_text_for_the_design_topology() {
    log();
    watchdog();
    let fleet = FleetKey::generate().unwrap();
    let d = daemon("omarchy").await;
    let mut c = d.client().await;
    let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: "omarchy".into(), fleet_pub: fleet.public().0 }).await;
    let mut roster = Roster { fleet: fleet.public().0, ..Default::default() };
    let other = mmux_fleet::MachineKey::generate().unwrap().public().0;
    roster.machines.insert("omarchy".into(), Machine { sign_pub: id.sign_pub, ..Default::default() });
    for n in ["mac", "beads-hub", "mac-studio", "devbox-7"] {
        let labels = if n == "devbox-7" { BTreeSet::from(["devbox".to_owned()]) } else { BTreeSet::new() };
        roster.machines.insert(n.into(), Machine { sign_pub: other.clone(), labels, ..Default::default() });
    }
    let net = network::parse(include_str!("../../mmux-fleet/tests/fixtures/network/design.toml")).expect("design.toml");
    let now = mmux_relay::now_ms();
    let docs = [sign_doc(DocKind::Roster, 1, &roster, &fleet, now).unwrap(), sign_doc(DocKind::Network, 1, &net, &fleet, now).unwrap()];
    c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.iter().cloned().map(Into::into).collect() }).await;

    let p = c.ok::<fm::NetPath>(&NetPathParams { from: None, to: "beads-hub".into() }).await;
    assert_eq!(p.text, "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops", "{p:?}");
    assert_eq!(p.ms, None, "nothing is attached: no round trip");
    let p = c.ok::<fm::NetPath>(&NetPathParams { from: Some("devbox-7".into()), to: "beads-hub".into() }).await;
    assert_eq!(p.text, "devbox-7 ─ws→ beads-hub   1 hop");
    let p = c.ok::<fm::NetPath>(&NetPathParams { from: None, to: "mac-studio".into() }).await;
    assert_eq!(p.text, "omarchy ─relay-mac→ mac ─relay-mac→ mac-studio   2 hops");

    // the Mac is closed: a durable message to home waits, and the status says so
    let r = c.ok::<m::BusPublish>(&signal("beads.done", "mac-studio", true)).await;
    assert!(r.queued);
    let st = c.ok::<fm::NetStatus>(&Empty {}).await;
    assert_eq!(st.node, "omarchy");
    let tail = fabric(&st, "devboxes").unwrap();
    assert_eq!((tail.link.as_str(), tail.state.as_str()), ("tailscale", "down"));
    assert!(tail.last_error.as_deref().unwrap_or("").contains("$DEVBOX_IDENTITY_TOKEN"), "{tail:?}");
    let text = status_text(&st, now_ms_after(&st));
    let home = text.lines().find(|l| l.starts_with("home:")).unwrap_or_default();
    assert!(home.starts_with("home: hub mac unreachable ") && home.ends_with(" · 1 durable queued · links: tailscale down, relay-mac down"), "{text}");
}

/// A wall clock not earlier than any `since_ms` in `st`.
fn now_ms_after(st: &NetStatus) -> u64 { st.fabrics.iter().map(|f| f.since_ms).max().unwrap_or(0).max(mmux_relay::now_ms()) }
