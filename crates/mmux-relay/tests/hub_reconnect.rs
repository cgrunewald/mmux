//! Hub reconnect (bead f57): the newest authenticated session of a node wins
//! at the hub at once, a half-open or write-stuck link is detected by its
//! heartbeat and reattached, and the dialer never counts its link as live
//! while the hub cannot route to it.
//!
//! ```text
//!  hubbox mmuxd ◄─unix─ Hub (own runtime; heartbeat from the network doc: 500 ms)
//!                         ▲ wss + link session
//!  alpha  mmuxd ◄─handle_conn── SessionClient ── PauseDriver   freeze = SIGSTOP (no reads/writes, dials wait)
//!  forger mmuxd ◄─handle_conn── SessionClient ── PauseDriver   alpha's key; kill = process exit (no bye)
//!  beta   mmuxd ◄─handle_conn── SessionClient ── PauseDriver   sends the probes
//! ```
//!
//! "Live" (the dialer's view, what `net status` reports as `up`): the session
//! is Up, the hub answered a ping within 2 × heartbeat, and the daemon holds
//! the hub's `relay.attach`. "Held" (the hub's view): the relay has the node
//! attached on the very session the real alpha is on. A sampler checks every
//! 100 ms that alpha is never live while not held.

mod common;

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use common::{config, tmpdir, wait_for};
use mmux_fleet::{network, signed::sign_doc, DocKind, FleetKey, FleetPolicy, Machine, MachineKey, Roster, SignedDoc};
use mmux_link::{
    session::{HelloSpec, SessionClient, SessionHandle, SessionOpts, Signer},
    ws::{Roots, WsClientConfig, WsDriver},
    DialTarget, LinkConn, LinkDriver, LinkError,
};
use mmux_proto::{
    error::RpcError,
    events::t,
    fleet::{m as fm, FleetEnrollParams, FleetPushParams},
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    Value,
};
use mmux_relay::{
    accept::{HubOpts, HubTls},
    policy, Hub, HubConfig, RelayConfig,
};
use mmuxd::{server, testclient::TestClient, Daemon};
use tokio::sync::{mpsc, watch};

const FABRIC: &str = "devboxes";
/// The fabric heartbeat (network doc); the hub's own default is 15 s.
const HB: Duration = Duration::from_millis(500);
/// Liveness window of the dialer (as `net status`: 2 × heartbeat).
const STALE: Duration = Duration::from_millis(1_000);
const T: Duration = Duration::from_secs(15);

const NETWORK: &str = r#"
[[fabric]]
name = "devboxes"
machines = ["alpha", "beta"]
link = "ws"
hub = "hubbox"
heartbeat = "500ms"

[[hub]]
fabric = "devboxes"
on = "hubbox"
listen = "wss://127.0.0.1:0/bus"
tls = "self-signed"
"#;

// ------------------------------------------------------------------ fleet + daemons

struct Fleet {
    fleet: FleetKey,
    keys: std::collections::BTreeMap<&'static str, MachineKey>,
    docs: Vec<SignedDoc>,
}

fn fleet() -> Fleet {
    let fleet = FleetKey::generate().unwrap();
    let keys: std::collections::BTreeMap<&'static str, MachineKey> = ["hubbox", "alpha", "beta"].into_iter().map(|n| (n, MachineKey::generate().unwrap())).collect();
    let mut roster = Roster { fleet: fleet.public().0, ..Default::default() };
    for n in ["hubbox", "alpha", "beta"] {
        roster.machines.insert(n.into(), Machine { sign_pub: keys[n].public().0, hub: n == "hubbox", ..Default::default() });
    }
    let net = network::parse(NETWORK).expect("network.toml");
    let now = mmux_relay::now_ms();
    let docs = vec![
        sign_doc(DocKind::Roster, 1, &roster, &fleet, now).unwrap(),
        sign_doc(DocKind::Policy, 1, &FleetPolicy::default(), &fleet, now).unwrap(),
        sign_doc(DocKind::Network, 1, &net, &fleet, now).unwrap(),
    ];
    Fleet { fleet, keys, docs }
}

fn roster_of(f: &Fleet) -> Roster { mmux_fleet::signed::decode_body(&f.docs[0].body).unwrap() }

struct D {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
}

impl D {
    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

async fn daemon() -> D {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    D { _dir: dir, sock, daemon }
}

async fn hubbox(f: &Fleet) -> D {
    let d = daemon().await;
    let mut c = d.client().await;
    c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: "hubbox".into(), fleet_pub: f.fleet.public().0 }).await;
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: f.docs.iter().cloned().map(Into::into).collect() }).await;
    assert!(r.docs.iter().all(|d| d.error.is_none() && d.changed), "push: {r:?}");
    d
}

struct BusSigner(MachineKey);

impl mmuxd::bus::MsgSigner for BusSigner {
    fn sign(&self, msg: &mut BusMsg) { mmux_fleet::msgsig::sign_msg(msg, &self.0) }
}

struct RosterCheck(Roster);

impl mmuxd::bus::MsgVerifier for RosterCheck {
    fn verify(&self, msg: &BusMsg, _fabric: &str) -> Result<(), RpcError> { mmux_fleet::msgsig::verify_msg(msg, &self.0).map_err(|r| mmux_proto::fleet::fleet_error(mmux_proto::error::ErrorCode::PermissionDenied, r, r)) }
}

struct LinkSigner(String, MachineKey);

impl Signer for LinkSigner {
    fn node(&self) -> String { self.0.clone() }
    fn sign(&self, transcript: &[u8]) -> String { self.1.sign(transcript) }
}

// ------------------------------------------------------------------ a freezable ws driver

/// `WsDriver` whose links can be frozen (nothing read or written, new dials
/// wait: the process is stopped; TCP stays open as under SIGSTOP), muted
/// (our writes stop, the hub's frames still arrive: a stuck writer) or killed
/// (the socket closes, no `bye`: the process exited). It notes when the hub
/// closed a link (its heartbeat gave up on us).
struct PauseDriver {
    ws: WsDriver,
    frozen: watch::Sender<bool>,
    muted: watch::Sender<bool>,
    kill: watch::Sender<u64>,
    hub_closed: Arc<Mutex<Option<Instant>>>,
}

impl PauseDriver {
    fn new() -> Arc<PauseDriver> {
        Arc::new(PauseDriver {
            ws: WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: String::new() }),
            frozen: watch::channel(false).0,
            muted: watch::channel(false).0,
            kill: watch::channel(0).0,
            hub_closed: Arc::default(),
        })
    }
    fn freeze(&self) { self.frozen.send_replace(true); }
    fn thaw(&self) { self.frozen.send_replace(false); }
    fn mute(&self, on: bool) { self.muted.send_replace(on); }
    fn kill(&self) { self.kill.send_modify(|g| *g += 1); }
    fn hub_closed(&self) -> Option<Instant> { *self.hub_closed.lock().unwrap() }
}

#[async_trait]
impl LinkDriver for PauseDriver {
    fn name(&self) -> &str { "ws" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let _ = self.frozen.subscribe().wait_for(|f| !*f).await;
        let mut inner = self.ws.dial(t).await?;
        let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(64);
        let (in_tx, in_rx) = mpsc::channel::<Bytes>(64);
        let (closed_tx, closed) = watch::channel(None);
        let mut kill = self.kill.subscribe();
        kill.borrow_and_update();
        let (mut frozen, mut muted) = (self.frozen.subscribe(), self.muted.subscribe());
        let mut peer = inner.closed.clone();
        let describe = inner.describe.clone();
        let hub_closed = self.hub_closed.clone();
        tokio::spawn(async move {
            let note = |why: &'static str| {
                hub_closed.lock().unwrap().get_or_insert_with(Instant::now);
                why
            };
            let why = loop {
                let (fz, mu) = (*frozen.borrow_and_update(), *muted.borrow_and_update());
                tokio::select! {
                    _ = kill.changed() => break "killed",
                    r = frozen.changed() => if r.is_err() { break "closed" },
                    r = muted.changed() => if r.is_err() { break "closed" },
                    _ = peer.changed(), if fz => break note("peer closed"),
                    m = out_rx.recv(), if !fz && !mu => match m {
                        Some(b) => if inner.tx.send(b).await.is_err() { break "closed" },
                        None => break "closed",
                    },
                    m = inner.rx.recv(), if !fz => match m {
                        Some(b) => if in_tx.send(b).await.is_err() { break "closed" },
                        None => break note("peer closed"),
                    },
                }
            };
            closed_tx.send_replace(Some(why.to_owned()));
            drop(inner);
        });
        Ok(LinkConn { tx: out_tx, rx: in_rx, closed, describe })
    }
}

/// A daemon dialing the hub: every session stream gets `handle_conn`.
struct Dialer {
    handle: SessionHandle,
    drv: Arc<PauseDriver>,
    streams: Arc<AtomicUsize>,
    /// Session id of the newest stream.
    session: Arc<Mutex<String>>,
    daemon: Arc<Daemon>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Dialer {
    fn drop(&mut self) {
        self.handle.close();
        self.task.abort();
    }
}

impl Dialer {
    /// What the daemon's `net status` reports as `up`: session Up, a pong within the window, the hub's attach held.
    fn live(&self) -> bool { self.handle.silent_for().is_some_and(|s| s <= STALE) && self.daemon.bus.relay_of(FABRIC).is_some() }
    fn session(&self) -> String { self.session.lock().unwrap().clone() }
}

fn dial_with(d: &D, f: &Fleet, hub: &HubRt, as_node: &str) -> Dialer {
    let opts = SessionOpts { backoff_min: Duration::from_millis(20), backoff_max: Duration::from_millis(300), heartbeat: HB, resume_window: Duration::from_secs(60), handshake: Duration::from_secs(5) };
    dial_opts(d, f, hub, as_node, opts)
}

fn dial_opts(d: &D, f: &Fleet, hub: &HubRt, as_node: &str, opts: SessionOpts) -> Dialer {
    let key = f.keys[as_node].clone();
    d.daemon.bus.set_signer(Arc::new(BusSigner(key.clone())));
    d.daemon.bus.set_verifier(Arc::new(RosterCheck(roster_of(f))));
    let drv = PauseDriver::new();
    let target = DialTarget { url: hub.hub.url.clone(), peer: "hub".into(), pin: hub.hub.fingerprint.clone(), connect_timeout_ms: 5_000, ..Default::default() };
    let hello = HelloSpec { node: as_node.into(), fabric: FABRIC.into(), token: None };
    let (mut rx, handle) = SessionClient::start_with(drv.clone(), target, hello, Arc::new(LinkSigner(as_node.into(), key)), opts);
    let streams = Arc::new(AtomicUsize::new(0));
    let session = Arc::new(Mutex::new(String::new()));
    let (daemon, n, sess) = (d.daemon.clone(), streams.clone(), session.clone());
    let task = tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            n.fetch_add(1, Ordering::SeqCst);
            *sess.lock().unwrap() = s.session().to_owned();
            tokio::spawn(server::handle_conn(daemon.clone(), s));
        }
    });
    Dialer { handle, drv, streams, session, daemon: d.daemon.clone(), task }
}

// ------------------------------------------------------------------ the hub

struct HubRt {
    rt: Option<tokio::runtime::Runtime>,
    hub: Arc<Hub>,
    tls: Arc<tempfile::TempDir>,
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
    /// The relay has `node` attached on session `session`.
    fn holds(&self, node: &str, session: &str) -> bool { !session.is_empty() && self.attached(node) && self.hub.nodes.session_of(node).as_deref() == Some(session) }
}

/// The hub with production timers (`HubOpts::default()`: 15 s heartbeat, 120 s resume window,
/// 60 s grace) except the rules; the fabric's 500 ms heartbeat comes from the signed network doc.
async fn start_hub(hb: &D) -> HubRt { start_hub_on(hb, 0, Arc::new(tmpdir())).await }

/// `port` 0 = any; the same `tls` dir = the same self-signed cert (pin).
async fn start_hub_on(hb: &D, port: u16, tls: Arc<tempfile::TempDir>) -> HubRt {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let cfg = HubConfig {
        fabric: FABRIC.into(),
        listen: format!("wss://127.0.0.1:{port}/bus"),
        tls: HubTls::SelfSigned(tls.path().to_owned()),
        local_socket: Some(hb.sock.clone()),
        state_dir: tls.path().to_owned(),
        node: String::new(),
        tokens_file: None,
    };
    let opts = HubOpts { relay: rules(&["beta -> alpha topic:probe.**"]), ..HubOpts::default() };
    let hub = rt.spawn(Hub::start_with(cfg, opts)).await.unwrap().expect("hub starts");
    let h = HubRt { rt: Some(rt), hub: Arc::new(hub), tls };
    assert!(wait_for(T, || h.attached("hubbox")).await, "the hub box's own daemon never attached");
    h
}

fn rules(rules: &[&str]) -> RelayConfig {
    let list: Vec<String> = rules.iter().map(|r| format!("{r:?}")).collect();
    policy::parse(&format!("allow = [{}]\n", list.join(", "))).unwrap()
}

fn probe() -> BusPublishParams { BusPublishParams { topic: "probe.x".into(), kind: BusKind::Signal, to: Some("alpha".into()), data: Value::from(7), ..Default::default() } }

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

/// A signal from beta reaches the real alpha through the hub (retried until `within`).
async fn probe_reaches(beta: &D, on_alpha: &mut TestClient, within: Duration) -> bool {
    let end = Instant::now() + within;
    let mut c = beta.client().await;
    while Instant::now() < end {
        if let Ok(Ok(r)) = c.call::<m::BusPublish>(&probe()).await {
            if on_alpha.wait_until(Duration::from_millis(200), |c| inbound(c).iter().any(|m| m.id == r.id)).await {
                return true;
            }
        } else {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    false
}

// ------------------------------------------------------------------ the scenario

struct World {
    f: Fleet,
    _hb: D,
    h: HubRt,
    _alpha: D,
    beta: D,
    da: Arc<Dialer>,
    _db: Dialer,
    on_alpha: TestClient,
    lies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    t0: Instant,
}

impl World {
    async fn start() -> World {
        let f = fleet();
        let hb = hubbox(&f).await;
        let h = start_hub(&hb).await;
        let (alpha, beta) = (daemon().await, daemon().await);
        let da = Arc::new(dial_with(&alpha, &f, &h, "alpha"));
        let db = dial_with(&beta, &f, &h, "beta");
        assert!(wait_for(T, || h.holds("alpha", &da.session()) && h.attached("beta") && da.live()).await, "alpha/beta never attached");
        let mut c = alpha.client().await;
        c.ok::<m::BusListen>(&BusListenParams { patterns: vec!["probe.*".into()] }).await;
        World { f, _hb: hb, h, _alpha: alpha, beta, da, _db: db, on_alpha: c, lies: Arc::default(), stop: Arc::default(), t0: Instant::now() }
    }

    /// Every 100 ms: alpha live while the hub does not hold alpha's own session is a lie.
    fn sample(&self) {
        let (da, lies, stop, t0) = (self.da.clone(), self.lies.clone(), self.stop.clone(), self.t0);
        let hub = self.h.hub.clone();
        tokio::spawn(async move {
            let mut prev = false;
            while !stop.load(Ordering::SeqCst) {
                let sess = da.session();
                let held = hub.relay.state().nodes.iter().any(|n| n.name == "alpha" && n.attached) && hub.nodes.session_of("alpha").as_deref() == Some(sess.as_str());
                let lie = da.live() && !held;
                // a lie needs two samples in a row: one sample can straddle the few µs between
                // the hub's relay.attach landing on alpha and the hub marking it attached
                if lie && prev {
                    lies.lock().unwrap().push(format!("{} ms: alpha live, hub holds {:?}, alpha is on {sess}", t0.elapsed().as_millis(), hub.nodes.session_of("alpha")));
                }
                prev = lie;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    fn finish(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let lies = self.lies.lock().unwrap();
        assert!(lies.is_empty(), "alpha reported its link live while the hub did not route to it:\n{}", lies.join("\n"));
    }
}

/// Until `f` holds; the time it took (`None`: not within `within`).
async fn took(within: Duration, mut f: impl FnMut() -> bool) -> Option<Duration> {
    let t = Instant::now();
    wait_for(within, &mut f).await.then(|| t.elapsed())
}

// ------------------------------------------------------------------ tests

/// The e2e's forged check (f42) without Docker: alpha is stopped, another process with alpha's
/// key dials the hub as alpha, does its thing and exits without a bye, then alpha continues.
/// Before f57 the hub could stay on the vanished session (relay.attach hanging on it) while
/// alpha's own link looked up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_identity_newest_session_wins_at_once() {
    let mut w = World::start().await;
    w.sample();
    let offered = |w: &World| w.h.hub.nodes.sessions_offered("alpha");

    // alpha stops (SIGSTOP): within the liveness window it no longer counts itself live
    w.da.drv.freeze();
    assert!(took(STALE + Duration::from_millis(500), || !w.da.live()).await.is_some(), "frozen alpha still live after {STALE:?}");

    // the forger (alpha's key, another daemon) dials: the newest session is held within 1 s
    let forger = daemon().await;
    let n0 = offered(&w);
    let df = dial_with(&forger, &w.f, &w.h, "alpha");
    assert!(wait_for(T, || offered(&w) > n0).await, "the forger's session never reached the hub");
    let t = took(Duration::from_secs(1), || w.h.holds("alpha", &df.session()) && forger.daemon.bus.relay_of(FABRIC).is_some()).await;
    assert!(t.is_some(), "newest (forger) session not attached within 1 s: hub holds {:?}, forger on {}", w.h.hub.nodes.session_of("alpha"), df.session());

    // the forger exits without a bye; alpha continues: its newest session is held within 1 s of
    // reaching the hub, the link is back well inside 5 s, probes reach the real alpha
    df.drv.kill();
    drop(df);
    let n1 = offered(&w);
    let thawed = Instant::now();
    w.da.drv.thaw();
    assert!(wait_for(T, || offered(&w) > n1).await, "alpha never dialed again after SIGCONT");
    let t = took(Duration::from_secs(1), || w.h.holds("alpha", &w.da.session())).await;
    assert!(t.is_some(), "alpha's newest session not held within 1 s of reaching the hub: hub holds {:?}, alpha on {}", w.h.hub.nodes.session_of("alpha"), w.da.session());
    assert!(wait_for(T, || w.da.live()).await);
    assert!(thawed.elapsed() < Duration::from_secs(5), "alpha back after {:?}", thawed.elapsed());
    assert!(probe_reaches(&w.beta, &mut w.on_alpha, Duration::from_secs(5)).await, "probes never reached the real alpha");
    assert_eq!(w.da.streams.load(Ordering::SeqCst), 2, "the displaced session ended (bye): alpha opened exactly one new session");
    w.finish();
}

/// alpha stops reading and writing with TCP left open (a half-open peer, as SIGSTOP or a dead
/// NAT): the hub's heartbeat (the fabric's 500 ms, not its own 15 s default) closes the transport
/// within 2 × 500 + 500 ms; alpha is not live meanwhile; after it continues the session resumes
/// (same stream) and the hub holds it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_open_peer_is_detected_and_reattached() {
    let mut w = World::start().await;
    w.sample();
    let sess = w.da.session();
    let frozen = Instant::now();
    w.da.drv.freeze();
    assert!(took(STALE + Duration::from_millis(500), || !w.da.live()).await.is_some(), "half-open alpha still live");
    let dead_after = HB * 2 + HB; // SessionOpts::dead_after at the fabric heartbeat
    assert!(wait_for(dead_after + Duration::from_secs(2), || w.da.drv.hub_closed().is_some()).await, "the hub never dropped the half-open transport");
    let detected = w.da.drv.hub_closed().unwrap() - frozen;
    assert!(detected <= dead_after + Duration::from_millis(1_000), "hub detected the half-open peer after {detected:?} (window {dead_after:?})");
    tokio::time::sleep(Duration::from_secs(1)).await; // stays out a while longer
    let thawed = Instant::now();
    w.da.drv.thaw();
    let t = took(Duration::from_secs(3), || w.da.live() && w.h.holds("alpha", &sess)).await;
    assert!(t.is_some(), "not reattached within 3 s of continuing");
    assert_eq!((w.da.session(), w.da.streams.load(Ordering::SeqCst)), (sess, 1), "resumed: same session, no new stream");
    assert!(probe_reaches(&w.beta, &mut w.on_alpha, Duration::from_secs(5)).await, "probes never reached alpha");
    eprintln!("half-open: hub detected in {detected:?}, reattached {:?} after continuing", thawed.elapsed());
    w.finish();
}

/// alpha's writes stall (the hub's frames still arrive: its pings, its data). Hearing the hub
/// is not liveness: no pong comes back, so alpha is not live; the hub gives up on the transport;
/// once writes flow again the link recovers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stuck_writer_is_never_live_and_recovers() {
    let mut w = World::start().await;
    w.sample();
    w.da.drv.mute(true);
    assert!(took(STALE + Duration::from_millis(500), || !w.da.live()).await.is_some(), "alpha with stuck writes still live");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!w.da.live(), "live again while its writes are stuck");
    let t0 = Instant::now();
    w.da.drv.mute(false);
    let t = took(Duration::from_secs(5), || w.da.live() && w.h.holds("alpha", &w.da.session())).await;
    assert!(t.is_some(), "not back within 5 s of writes flowing");
    assert!(probe_reaches(&w.beta, &mut w.on_alpha, Duration::from_secs(5)).await, "probes never reached alpha");
    eprintln!("stuck writer: back {:?} after writes resumed", t0.elapsed());
    w.finish();
}

/// f42's hub restart: the in-flight beads of devbox-7/8 were re-run after `docker restart hub`
/// because the devboxes stayed detached past their 30 s lease. With production dialer timers
/// (backoff from 250 ms, doubling) a long outage pushed the redial delay to its cap: 30 s before
/// f57, so a hub back after ~15 s was redialed up to ~36 s later. The daemon's cap is now
/// `mmuxd::net::REDIAL_MAX` (3 s, +20 % jitter): back within 5 s of the hub being reachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_back_after_a_long_outage_is_redialed_within_5s() {
    let f = fleet();
    let hb = hubbox(&f).await;
    let h = start_hub(&hb).await;
    let port: u16 = h.hub.url.trim_start_matches("wss://127.0.0.1:").trim_end_matches("/bus").parse().unwrap();
    let tls = h.tls.clone();
    let alpha = daemon().await;
    // the daemon's production redial timers (mmuxd::net: SessionOpts::default + REDIAL_MAX)
    let opts = SessionOpts { backoff_max: mmuxd::net::REDIAL_MAX, heartbeat: HB, ..SessionOpts::default() };
    let da = dial_opts(&alpha, &f, &h, "alpha", opts);
    assert!(wait_for(T, || h.attached("alpha") && da.live()).await, "alpha never attached");

    // the hub dies (no bye) and stays away 15 s: every redial fails, the backoff climbs to its cap
    let crashed = Instant::now();
    drop(h);
    assert!(took(STALE + Duration::from_secs(2), || !da.live()).await.is_some(), "alpha still live with the hub gone");
    tokio::time::sleep(Duration::from_secs(15)).await;
    let h2 = start_hub_on(&hb, port, tls).await;
    let back = Instant::now();
    let t = took(Duration::from_secs(5), || h2.holds("alpha", &da.session()) && da.live()).await;
    assert!(t.is_some(), "alpha not back within 5 s of the hub returning (down {:?})", back - crashed);
    eprintln!("hub restart: alpha back {:?} after the hub returned ({:?} outage)", back.elapsed(), back - crashed);
}

/// A busy link is a live link: with beta flooding alpha through the hub for 3 s, alpha's pongs
/// keep arriving (the ping tick must not starve behind a ready inbound stream), so it never reads
/// as stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_link_stays_live() {
    let w = World::start().await;
    let stop = Arc::new(AtomicBool::new(false));
    let mut senders = Vec::new();
    for _ in 0..4 {
        let (mut c, stop) = (w.beta.client().await, stop.clone());
        senders.push(tokio::spawn(async move {
            let mut n = 0u64;
            while !stop.load(Ordering::SeqCst) {
                if c.call::<m::BusPublish>(&probe()).await.is_ok() {
                    n += 1;
                }
            }
            n
        }));
    }
    let (end, mut stale) = (Instant::now() + Duration::from_secs(3), Vec::new());
    while Instant::now() < end {
        if !w.da.live() {
            stale.push(format!("{:?}: silent {:?}", w.t0.elapsed(), w.da.handle.silent_for()));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.store(true, Ordering::SeqCst);
    let mut sent = 0;
    for s in senders {
        sent += s.await.unwrap();
    }
    eprintln!("busy link: {sent} signals in 3 s, {} stale samples", stale.len());
    assert!(sent > 100, "not busy: {sent} signals");
    assert!(stale.is_empty(), "alpha read stale while busy:\n{}", stale.join("\n"));
    w.finish();
}
