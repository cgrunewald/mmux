//! Hub reconnect on the fake fleet (bead f57): real daemons (`mmuxd::net`), a real accept-mode
//! hub, and devbox-7's own `net status` sampled every 100 ms. The f42 e2e stories without Docker:
//! another process with devbox-7's identity takes its hub connection and exits without a bye
//! while devbox-7 is stopped; a half-open link; a stuck writer.
//!
//! ```text
//!  hubbox (hub, fabric devboxes, heartbeat from the network doc)
//!    ▲ wss  devbox-7 mmuxd ── Net ── PauseDriver   freeze = SIGSTOP · mute = writes stuck
//!    ▲ wss  forger mmuxd (a copy of devbox-7's fleet dir, own runtime: drop it = process exit)
//!    ▲ wss  devbox-8 mmuxd
//! ```
//!
//! "Up" = devbox-7's `net status` for devboxes. "Held" = the hub's relay has devbox-7 attached
//! on the very session devbox-7's own link is on (its last `welcome`). Up while not held is a lie.

use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use mmux_fakefleet::{fleet::render_network, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_link::{
    frame::LinkMsg,
    ws::{Roots, WsClientConfig, WsDriver},
    DialTarget, LinkConn, LinkDriver, LinkError,
};
use mmux_relay::Hub;
use mmuxd::{server, Config, Daemon};
use tokio::sync::{mpsc, watch};

const FABRIC: &str = "devboxes";

const NETWORK: &str = r#"
[[fabric]]
name      = "devboxes"
machines  = ["devbox-7", "devbox-8"]
link      = "ws"
hub       = "wss://hubbox.invalid/bus"
heartbeat = "500ms"

[[hub]]
fabric = "devboxes"
on     = "hubbox"
listen = "wss://0.0.0.0:8443/bus"
tls    = "self-signed"
"#;

/// devbox-7's stale window: 2 × the heartbeat (`mmuxd::net::stale_after`; the re-plan below uses 400 ms).
/// Checks allow STALE + 300 ms: less than the session's own give-up (2 × 400 + 400 = 1.2 s), so
/// only the pong-based liveness can pass them.
const STALE: Duration = Duration::from_millis(800);

// ------------------------------------------------------------------ a freezable ws driver

/// The built-in ws driver, freezable (no reads or writes, dials wait: SIGSTOP; TCP stays open),
/// mutable (our writes stop, the hub's frames still arrive) and watching the handshake for the
/// session id the hub gave (`welcome`) and for the hub closing the socket.
struct PauseDriver {
    ws: WsDriver,
    frozen: watch::Sender<bool>,
    muted: watch::Sender<bool>,
    session: Arc<Mutex<String>>,
    hub_closed: Arc<Mutex<Option<Instant>>>,
    dials: AtomicU64,
}

impl PauseDriver {
    fn new() -> Arc<PauseDriver> {
        Arc::new(PauseDriver {
            ws: WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: String::new() }),
            frozen: watch::channel(false).0,
            muted: watch::channel(false).0,
            session: Arc::default(),
            hub_closed: Arc::default(),
            dials: AtomicU64::new(0),
        })
    }
    fn session(&self) -> String { self.session.lock().unwrap().clone() }

    async fn dial_inner(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let _ = self.frozen.subscribe().wait_for(|f| !*f).await;
        self.dials.fetch_add(1, Ordering::SeqCst);
        let mut inner = self.ws.dial(t).await?;
        let (out_tx, mut out_rx) = mpsc::channel(64);
        let (in_tx, in_rx) = mpsc::channel(64);
        let (closed_tx, closed) = watch::channel(None);
        let (mut frozen, mut muted) = (self.frozen.subscribe(), self.muted.subscribe());
        let mut peer = inner.closed.clone();
        let (session, hub_closed) = (self.session.clone(), self.hub_closed.clone());
        let describe = inner.describe.clone();
        tokio::spawn(async move {
            let note = || {
                hub_closed.lock().unwrap().get_or_insert_with(Instant::now);
                "peer closed"
            };
            let why = loop {
                let (fz, mu) = (*frozen.borrow_and_update(), *muted.borrow_and_update());
                tokio::select! {
                    r = frozen.changed() => if r.is_err() { break "closed" },
                    r = muted.changed() => if r.is_err() { break "closed" },
                    _ = peer.changed(), if fz => break note(),
                    m = out_rx.recv(), if !fz && !mu => match m {
                        Some(b) => if inner.tx.send(b).await.is_err() { break "closed" },
                        None => break "closed",
                    },
                    m = inner.rx.recv(), if !fz => match m {
                        Some(b) => {
                            if let Ok(LinkMsg::Welcome { session: s, .. }) = LinkMsg::decode(&b) {
                                *session.lock().unwrap() = s;
                            }
                            if in_tx.send(b).await.is_err() { break "closed" }
                        }
                        None => break note(),
                    },
                }
            };
            closed_tx.send_replace(Some(why.to_owned()));
            drop(inner);
        });
        Ok(LinkConn { tx: out_tx, rx: in_rx, closed, describe })
    }
}

impl LinkDriver for PauseDriver {
    fn name(&self) -> &str { "ws" }

    fn dial<'a, 'b, 'c>(&'a self, t: &'b DialTarget) -> Pin<Box<dyn Future<Output = Result<LinkConn, LinkError>> + Send + 'c>>
    where
        'a: 'c,
        'b: 'c,
        Self: 'c,
    {
        Box::pin(self.dial_inner(t))
    }
}

// ------------------------------------------------------------------ the fleet

struct World {
    f: FakeFleet,
    hub: Arc<Hub>,
    drv: Arc<PauseDriver>,
    lies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

fn state7(w: &World) -> String { w.f.net_status("devbox-7").fabrics.iter().find(|s| s.fabric == FABRIC).map(|s| s.state.clone()).unwrap_or_default() }

fn holds(hub: &Hub, session: &str) -> bool { !session.is_empty() && hub.relay.state().nodes.iter().any(|n| n.name == "devbox-7" && n.attached) && hub.nodes.session_of("devbox-7").as_deref() == Some(session) }

impl World {
    async fn start() -> World {
        let spec = FleetSpec { machines: vec![MachineSpec::new("hubbox"), MachineSpec::labels("devbox-7", &["devbox"]), MachineSpec::labels("devbox-8", &["devbox"])], network: Some(NETWORK.to_owned()), mac: true };
        let f = FakeFleet::start(spec).await.expect("fake fleet");
        let hub = f.hub(FABRIC).expect("the devboxes hub");
        // devbox-7's next link goes through the PauseDriver: re-plan the fabric (heartbeat 400 ms)
        let drv = PauseDriver::new();
        f.daemon("devbox-7").net.set_driver("ws", drv.clone());
        let mut net = f.network().expect("network doc").clone();
        net.fabric.iter_mut().find(|x| x.name == FABRIC).unwrap().heartbeat = Some("400ms".into());
        f.ctl().set_network(&render_network(&net)).await.expect("set_network");
        let w = World { f, hub, drv, lies: Arc::default(), stop: Arc::default() };
        assert!(wait_for(T, || w.drv.dials.load(Ordering::SeqCst) > 0 && state7(&w) == "up" && holds(&w.hub, &w.drv.session())).await, "devbox-7 never came up through the PauseDriver: {:?}", w.f.net_status("devbox-7"));
        w
    }

    /// Every 100 ms: devbox-7 `up` while the hub does not hold its session is a lie. A lie needs two
    /// samples in a row (one sample can straddle the µs between relay.attach landing and the hub
    /// marking the node attached).
    fn sample(&self) {
        let (d7, hub, drv, lies, stop) = (self.f.daemon("devbox-7").clone(), self.hub.clone(), self.drv.clone(), self.lies.clone(), self.stop.clone());
        let t0 = Instant::now();
        tokio::spawn(async move {
            let mut prev = false;
            while !stop.load(Ordering::SeqCst) {
                let st = d7.net.status(&d7.bus.node()).fabrics.into_iter().find(|s| s.fabric == FABRIC).map(|s| s.state).unwrap_or_default();
                let lie = st == "up" && !holds(&hub, &drv.session());
                if lie && prev {
                    lies.lock().unwrap().push(format!("{} ms: devbox-7 says up; hub holds {:?}, devbox-7 is on {}", t0.elapsed().as_millis(), hub.nodes.session_of("devbox-7"), drv.session()));
                }
                prev = lie;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    async fn finish(self) {
        self.stop.store(true, Ordering::SeqCst);
        let lies = self.lies.lock().unwrap().clone();
        self.f.shutdown().await;
        assert!(lies.is_empty(), "devbox-7's net status said up while the hub did not route to it:\n{}", lies.join("\n"));
    }
}

/// A process with devbox-7's identity (its fleet dir copied: machine key + signed docs) on its
/// own runtime, dialing the hub with the built-in ws driver. Dropping the runtime is the process
/// exiting: sockets close, no `bye`.
struct Forger {
    rt: Option<tokio::runtime::Runtime>,
    daemon: Arc<Daemon>,
    _dir: tempfile::TempDir,
}

impl Forger {
    fn start(fleet_dir: &Path) -> Forger {
        let dir = mmux_fakefleet::tmpdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(state.join("fleet")).unwrap();
        for e in std::fs::read_dir(fleet_dir).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_file() {
                std::fs::copy(e.path(), state.join("fleet").join(e.file_name())).unwrap();
            }
        }
        let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
        cfg.state_dir = state;
        cfg.shell_integration_dir = Some(dir.path().join("si"));
        cfg.plugins_dir = Some(dir.path().join("plugins"));
        cfg.persist = false;
        cfg.git_watch = false;
        std::fs::create_dir_all(dir.path().join("run")).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let sock = cfg.socket.clone();
        let daemon = rt.block_on(async move {
            let d = Daemon::new(cfg);
            let l = server::bind(&sock).unwrap();
            tokio::spawn(server::serve(d.clone(), l));
            d
        });
        Forger { rt: Some(rt), daemon, _dir: dir }
    }

    fn up(&self) -> bool { self.daemon.net.status(&self.daemon.bus.node()).fabrics.iter().any(|s| s.fabric == FABRIC && s.state == "up") }

    fn exit(mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl Drop for Forger {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

async fn took(within: Duration, mut f: impl FnMut() -> bool) -> Option<Duration> {
    let t = Instant::now();
    wait_for(within, &mut f).await.then(|| t.elapsed())
}

// ------------------------------------------------------------------ tests

/// f42's forged check: devbox-7 stops, a forger with its identity takes its hub connection,
/// exits without a bye, devbox-7 continues. The newest session is held within 1 s each time;
/// devbox-7 is back well inside 5 s; its net status never says up while the hub holds another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_identity_newest_wins_and_status_never_lies() {
    let w = World::start().await;
    w.sample();
    let offered = || w.hub.nodes.sessions_offered("devbox-7");

    w.drv.frozen.send_replace(true);
    assert!(took(STALE + Duration::from_millis(300), || state7(&w) != "up").await.is_some(), "stopped devbox-7 still up: {:?}", w.f.net_status("devbox-7"));

    let n0 = offered();
    let forger = tokio::task::spawn_blocking({
        let dir = w.f.root_dir().join("devbox-7/state/fleet");
        move || Forger::start(&dir)
    })
    .await
    .unwrap();
    assert!(wait_for(T, || offered() > n0).await, "the forger never reached the hub");
    let t = took(Duration::from_secs(1), || w.hub.relay.state().nodes.iter().any(|n| n.name == "devbox-7" && n.attached) && w.hub.nodes.session_of("devbox-7").is_some_and(|s| s != w.drv.session()) && forger.up()).await;
    assert!(t.is_some(), "the forger's (newest) session not held within 1 s; hub holds {:?}", w.hub.nodes.session_of("devbox-7"));

    let n1 = offered();
    tokio::task::spawn_blocking(move || forger.exit()).await.unwrap();
    let thawed = Instant::now();
    w.drv.frozen.send_replace(false);
    assert!(wait_for(T, || offered() > n1).await, "devbox-7 never dialed again after SIGCONT");
    let t = took(Duration::from_secs(1), || holds(&w.hub, &w.drv.session())).await;
    assert!(t.is_some(), "devbox-7's newest session not held within 1 s; hub holds {:?}, devbox-7 on {}", w.hub.nodes.session_of("devbox-7"), w.drv.session());
    assert!(wait_for(Duration::from_secs(5), || state7(&w) == "up").await, "devbox-7 not up: {:?}", w.f.net_status("devbox-7"));
    let back = thawed.elapsed();
    assert!(back < Duration::from_secs(5), "devbox-7 back after {back:?}");
    eprintln!("duplicate identity: devbox-7 held again {back:?} after continuing");
    w.finish().await;
}

/// devbox-7's link goes half-open (frozen, TCP open): its net status leaves `up` within the stale
/// window, the hub drops the transport by its heartbeat (the doc's 400 ms: 2 × 400 + 400 ms), and
/// after it continues the same session resumes and is held. Then its writes get stuck (the hub's
/// frames still arrive): not up, and back once writes flow.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_open_and_stuck_writer_are_detected_and_reattached() {
    let w = World::start().await;
    w.sample();
    let sess = w.drv.session();

    let t0 = Instant::now();
    w.drv.frozen.send_replace(true);
    assert!(took(STALE + Duration::from_millis(300), || state7(&w) != "up").await.is_some(), "half-open devbox-7 still up");
    let window = Duration::from_millis(1_200);
    assert!(wait_for(window + Duration::from_secs(3), || w.drv.hub_closed.lock().unwrap().is_some()).await, "the hub never dropped the half-open transport");
    let detected = w.drv.hub_closed.lock().unwrap().unwrap() - t0;
    assert!(detected <= window + Duration::from_millis(1_000), "hub detected after {detected:?} (window {window:?})");
    let thawed = Instant::now();
    w.drv.frozen.send_replace(false);
    assert!(took(Duration::from_secs(3), || state7(&w) == "up" && holds(&w.hub, &sess)).await.is_some(), "not reattached within 3 s: {:?}", w.f.net_status("devbox-7"));
    assert_eq!(w.drv.session(), sess, "resumed the same session");
    eprintln!("half-open: hub detected in {detected:?}, reattached {:?} after continuing", thawed.elapsed());

    w.drv.muted.send_replace(true);
    assert!(took(STALE + Duration::from_millis(300), || state7(&w) != "up").await.is_some(), "devbox-7 with stuck writes still up");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_ne!(state7(&w), "up", "up again while its writes are stuck");
    let t1 = Instant::now();
    w.drv.muted.send_replace(false);
    assert!(took(Duration::from_secs(5), || state7(&w) == "up" && holds(&w.hub, &w.drv.session())).await.is_some(), "not back within 5 s of writes flowing: {:?}", w.f.net_status("devbox-7"));
    eprintln!("stuck writer: back {:?} after writes resumed", t1.elapsed());
    w.finish().await;
}
