//! Hub accept mode (bead f21, harness/apps/CONTRACTS.md §5.2, §0 planner 3):
//! a hub on `wss://127.0.0.1:0` (self-signed, pinned) and in-process daemons
//! that dial it with `SessionClient` and serve `handle_conn` on the stream
//! (test glue; f22 makes the daemon do it).
//!
//! ```text
//!  hubbox mmuxd (signed roster/policy/network) ◄─unix─ Hub (own tokio runtime: crash = drop it)
//!                                                        ▲ wss + session (RosterAuth: roster key, fabric, token)
//!  alpha mmuxd ◄─handle_conn── SessionStream ◄─ SessionClient ── CutDriver(WsDriver, PinOnly)
//!  beta  mmuxd ◄─handle_conn── SessionStream ◄─ SessionClient ── CutDriver(WsDriver, PinOnly)
//! ```

mod common;

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use common::{config, tmpdir, wait_for, T};
use mmux_fleet::{network, signed::sign_doc, DocKind, FleetKey, FleetPolicy, Machine, MachineKey, Roster, SignedDoc};
use mmux_link::{
    session::{HelloSpec, LinkState, SessionClient, SessionHandle, SessionOpts, Signer},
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
    policy, Hub, HubConfig, LinkKind, Nodes, RelayConfig, RelayEvent,
};
use mmuxd::{bus::BusSink, server, testclient::TestClient, Daemon};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

const FABRIC: &str = "devboxes";
const TOKEN: &str = "s3cret-devbox-token";

const NETWORK: &str = r#"
[[fabric]]
name = "devboxes"
machines = ["alpha", "beta"]
link = "ws"
hub = "hubbox"
auth = { kind = "token", env = "HUB_TOKEN" }

[[hub]]
fabric = "devboxes"
on = "hubbox"
listen = "wss://127.0.0.1:0/bus"
tls = "self-signed"
"#;

// ------------------------------------------------------------------ fleet

/// Keys + signed docs: roster {hubbox, alpha, beta, gamma}; gamma is not on the fabric; mallory is not enrolled.
struct Fleet {
    fleet: FleetKey,
    keys: std::collections::BTreeMap<&'static str, MachineKey>,
    docs: Vec<SignedDoc>,
}

fn fleet() -> Fleet {
    let fleet = FleetKey::generate().unwrap();
    let keys: std::collections::BTreeMap<&'static str, MachineKey> = ["hubbox", "alpha", "beta", "gamma", "mallory"].into_iter().map(|n| (n, MachineKey::generate().unwrap())).collect();
    let mut roster = Roster { fleet: fleet.public().0, ..Default::default() };
    for n in ["hubbox", "alpha", "beta", "gamma"] {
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

// ------------------------------------------------------------------ daemons

struct D {
    name: String,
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

async fn daemon(name: &str) -> D {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    D { name: name.into(), _dir: dir, sock, daemon }
}

/// The hub box's daemon, enrolled with the fleet docs.
async fn hubbox(f: &Fleet) -> D {
    let d = daemon("hubbox").await;
    let mut c = d.client().await;
    c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: "hubbox".into(), fleet_pub: f.fleet.public().0 }).await;
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: f.docs.iter().cloned().map(Into::into).collect() }).await;
    assert!(r.docs.iter().all(|d| d.error.is_none() && d.changed), "push: {r:?}");
    d
}

/// Signs outbound bus messages with the machine key (f18 does this in the daemon).
struct BusSigner(MachineKey);

impl mmuxd::bus::MsgSigner for BusSigner {
    fn sign(&self, msg: &mut BusMsg) { mmux_fleet::msgsig::sign_msg(msg, &self.0) }
}

/// Inbound bus messages verified against the fleet roster (f18 does this once the daemon holds the roster doc). // f22
struct RosterCheck(Roster); // f22

impl mmuxd::bus::MsgVerifier for RosterCheck { // f22
    fn verify(&self, msg: &BusMsg, _fabric: &str) -> Result<(), RpcError> { mmux_fleet::msgsig::verify_msg(msg, &self.0).map_err(|r| mmux_proto::fleet::fleet_error(mmux_proto::error::ErrorCode::PermissionDenied, r, r)) } // f22
} // f22

/// The roster `fleet()` signed. // f22
fn roster_of(f: &Fleet) -> Roster { mmux_fleet::signed::decode_body(&f.docs[0].body).unwrap() } // f22

/// Signs the link `proof`.
struct LinkSigner(String, MachineKey);

impl Signer for LinkSigner {
    fn node(&self) -> String { self.0.clone() }
    fn sign(&self, transcript: &[u8]) -> String { self.1.sign(transcript) }
}

// ------------------------------------------------------------------ a cuttable ws driver

/// `WsDriver` whose open links can be cut from the test (the session must resume).
struct CutDriver {
    ws: WsDriver,
    cut: watch::Sender<u64>,
}

impl CutDriver {
    fn new() -> Arc<CutDriver> { Arc::new(CutDriver { ws: WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: String::new() }), cut: watch::channel(0).0 }) }

    /// Drop every open link now.
    fn cut(&self) { self.cut.send_modify(|g| *g += 1); }
}

#[async_trait]
impl LinkDriver for CutDriver {
    fn name(&self) -> &str { "ws" }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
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
            drop(inner); // the ws closes
        });
        Ok(LinkConn { tx: out_tx, rx: in_rx, closed, describe })
    }
}

fn fast() -> SessionOpts {
    SessionOpts { backoff_min: Duration::from_millis(20), backoff_max: Duration::from_millis(300), heartbeat: Duration::from_secs(1), resume_window: Duration::from_secs(10), handshake: Duration::from_secs(5) }
}

/// A daemon dialing the hub: every session stream gets `handle_conn`.
struct Dialer {
    handle: SessionHandle,
    cut: Arc<CutDriver>,
    streams: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Dialer {
    fn drop(&mut self) {
        self.handle.close();
        self.task.abort();
    }
}

fn dial(d: &D, claim: &str, key: &MachineKey, token: Option<&str>, url: &str, pin: &str) -> Dialer {
    let cut = CutDriver::new();
    let target = DialTarget { url: url.into(), peer: "hub".into(), token: token.map(str::to_owned), pin: Some(pin.into()), connect_timeout_ms: 5_000, ..Default::default() };
    let hello = HelloSpec { node: claim.into(), fabric: FABRIC.into(), token: token.map(str::to_owned) };
    let (mut rx, handle) = SessionClient::start_with(cut.clone(), target, hello, Arc::new(LinkSigner(claim.into(), key.clone())), fast());
    let streams = Arc::new(AtomicUsize::new(0));
    let (daemon, n) = (d.daemon.clone(), streams.clone());
    let task = tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            n.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(server::handle_conn(daemon.clone(), s));
        }
    });
    Dialer { handle, cut, streams, task }
}

/// An honest member: signs its bus messages and dials as itself with the token.
fn join(d: &D, f: &Fleet, hub: &HubRt) -> Dialer {
    let key = &f.keys[d.name.as_str()];
    d.daemon.bus.set_signer(Arc::new(BusSigner(key.clone())));
    d.daemon.bus.set_verifier(Arc::new(RosterCheck(roster_of(f)))); // f22: deliveries now arrive on fabric devboxes (not legacy): checked against the roster
    dial(d, &d.name, key, Some(TOKEN), &hub.hub.url, hub.hub.fingerprint.as_deref().unwrap())
}

// ------------------------------------------------------------------ the hub, in its own runtime

/// The hub runs on its own runtime so a test can crash it (every task and
/// socket gone, no `bye`) and count its tasks.
struct HubRt {
    rt: Option<tokio::runtime::Runtime>,
    hub: Arc<Hub>,
    _tls: Arc<tempfile::TempDir>,
}

impl Drop for HubRt {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl HubRt {
    fn crash(mut self) { self.rt.take().unwrap().shutdown_background(); }

    fn alive_tasks(&self) -> usize { self.rt.as_ref().unwrap().metrics().num_alive_tasks() }

    fn attached(&self, node: &str) -> bool { self.hub.relay.state().nodes.iter().any(|n| n.name == node && n.attached) }
}

struct Env {
    tokens: PathBuf,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tmpdir();
    let tokens = dir.path().join("tokens");
    let hex: String = Sha256::digest(TOKEN.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&tokens, format!("# devboxes\n{}\n{hex}\n", "0".repeat(64))).unwrap();
    Env { tokens, _dir: dir }
}

async fn start_hub(hb: &D, env: &Env, tls: Arc<tempfile::TempDir>, port: u16, opts: HubOpts) -> HubRt {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let cfg = HubConfig {
        fabric: FABRIC.into(),
        listen: format!("wss://127.0.0.1:{port}/bus"),
        tls: HubTls::SelfSigned(tls.path().to_owned()),
        local_socket: Some(hb.sock.clone()),
        state_dir: tls.path().to_owned(),
        node: String::new(), // from the network doc: [[hub]] on = "hubbox"
        tokens_file: Some(env.tokens.clone()),
    };
    let hub = rt.spawn(Hub::start_with(cfg, opts)).await.unwrap().expect("hub starts");
    let h = HubRt { rt: Some(rt), hub: Arc::new(hub), _tls: tls };
    assert!(wait_for(T, || h.attached("hubbox")).await, "the hub box's own daemon never attached");
    h
}

fn hub_opts() -> HubOpts { HubOpts { session: fast(), ..Default::default() } }

fn rules(rules: &[&str]) -> RelayConfig {
    let list: Vec<String> = rules.iter().map(|r| format!("{r:?}")).collect();
    policy::parse(&format!("allow = [{}]\n", list.join(", "))).unwrap()
}

fn allow(h: &HubRt, r: &[&str]) { h.hub.relay.set_config(rules(r)); }

async fn wait_joined(h: &HubRt, d: &D) {
    let ok = wait_for(T, || h.attached(&d.name) && d.daemon.bus.relay_of(FABRIC).is_some() && d.daemon.bus.node() == d.name).await; // f22: hub attaches under its fabric
    assert!(ok, "{} never attached: {:?}", d.name, h.hub.relay.state().nodes);
}

fn signal(topic: &str, to: &str) -> BusPublishParams {
    BusPublishParams { topic: topic.into(), kind: BusKind::Signal, to: Some(to.into()), data: Value::from(7), ..Default::default() }
}

async fn listener(d: &D, patterns: &[&str]) -> TestClient {
    let mut c = d.client().await;
    c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|s| s.to_string()).collect() }).await;
    c
}

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

/// Wait for the dialer to be refused with an `auth` close.
async fn refused(dl: &Dialer) -> String {
    let mut st = dl.handle.state();
    let r = tokio::time::timeout(T, async {
        loop {
            if let LinkState::Down { reason, .. } = &*st.borrow_and_update() {
                return reason.clone();
            }
            st.changed().await.unwrap();
        }
    })
    .await
    .expect("never refused");
    r
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_daemons_attach_and_a_signal_is_routed_by_rules() {
    let f = fleet();
    let (hb, env) = (hubbox(&f).await, env());
    let h = start_hub(&hb, &env, Arc::new(tmpdir()), 0, hub_opts()).await;
    assert_eq!(h.hub.node, "hubbox", "hub node from the network doc");
    assert!(h.hub.url.starts_with("wss://127.0.0.1:") && h.hub.url.ends_with("/bus"), "{}", h.hub.url);
    assert!(h.hub.fingerprint.as_deref().is_some_and(|p| p.starts_with("sha256:")));
    assert_eq!(h.hub.relay.fleet().roster.map(|r| r.0), Some(1), "fleet docs from the local daemon");
    assert_eq!(h.hub.relay.fleet().fleet_pub, f.fleet.public().0);

    let (alpha, beta) = (daemon("alpha").await, daemon("beta").await);
    let (_da, _db) = (join(&alpha, &f, &h), join(&beta, &f, &h));
    wait_joined(&h, &alpha).await;
    wait_joined(&h, &beta).await;
    let nodes = &h.hub.nodes;
    assert_eq!(nodes.names(), vec!["alpha", "beta", "hubbox"]);
    assert_eq!((nodes.link_kind("alpha"), nodes.link_kind("beta"), nodes.link_kind("hubbox")), (LinkKind::Ws, LinkKind::Ws, LinkKind::RelayMac));
    assert_eq!(nodes.local().as_deref(), Some("hubbox"));

    allow(&h, &["alpha -> beta topic:demo.**"]);
    let mut ev = h.hub.relay.events();
    let mut on_beta = listener(&beta, &["demo.*"]).await;
    let mut on_alpha = listener(&alpha, &["demo.*"]).await;
    let r = alpha.client().await.ok::<m::BusPublish>(&signal("demo.ping", "beta")).await;
    assert!(on_beta.wait_until(T, |c| !inbound(c).is_empty()).await, "signal never reached beta");
    let got = inbound(&on_beta).remove(0);
    assert_eq!((got.id.as_str(), got.from.as_str(), got.topic.as_str()), (r.id.as_str(), "alpha", "demo.ping"));
    assert!(got.sig.starts_with("ed25519:"), "signed by alpha's machine key end to end");

    // the rule is one-way: beta -> alpha is denied at the hub
    let d = beta.client().await.ok::<m::BusPublish>(&signal("demo.ping", "alpha")).await;
    tokio::time::timeout(T, async {
        loop {
            if let Ok(RelayEvent::Denied { id, from, to, .. }) = ev.recv().await {
                if id == d.id {
                    assert_eq!((from.as_str(), to.as_str()), ("beta", "alpha"));
                    return;
                }
            }
        }
    })
    .await
    .expect("no denial for beta -> alpha");
    assert!(!on_alpha.wait_until(Duration::from_millis(400), |c| !inbound(c).is_empty()).await, "denied signal delivered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_impostors_and_bad_tokens_are_refused_at_proof() {
    let f = fleet();
    let (hb, env) = (hubbox(&f).await, env());
    let h = start_hub(&hb, &env, Arc::new(tmpdir()), 0, hub_opts()).await;
    let (url, pin) = (h.hub.url.clone(), h.hub.fingerprint.clone().unwrap());
    let (alpha, beta, gamma, mallory) = (daemon("alpha").await, daemon("beta").await, daemon("gamma").await, daemon("mallory").await);

    let cases: Vec<(&str, Dialer)> = vec![
        ("not in the roster", dial(&mallory, "mallory", &f.keys["mallory"], Some(TOKEN), &url, &pin)),
        ("impersonation: beta's key claims alpha", dial(&beta, "alpha", &f.keys["beta"], Some(TOKEN), &url, &pin)),
        ("stranger's key claims alpha", dial(&mallory, "alpha", &f.keys["mallory"], Some(TOKEN), &url, &pin)),
        ("wrong token", dial(&alpha, "alpha", &f.keys["alpha"], Some("not-the-token"), &url, &pin)),
        ("no token", dial(&alpha, "alpha", &f.keys["alpha"], None, &url, &pin)),
        ("in the roster, not on the fabric", dial(&gamma, "gamma", &f.keys["gamma"], Some(TOKEN), &url, &pin)),
        ("the hub's own name", dial(&gamma, "hubbox", &f.keys["hubbox"], Some(TOKEN), &url, &pin)),
    ];
    for (what, dl) in &cases {
        let reason = refused(dl).await;
        assert!(reason.starts_with("auth"), "{what}: refused with {reason:?}, want an auth close");
        assert!(!reason.contains(TOKEN), "{what}: token leaked into the reason");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (what, dl) in &cases {
        assert_eq!(dl.streams.load(Ordering::SeqCst), 0, "{what}: got a stream");
    }
    assert_eq!(h.hub.nodes.names(), vec!["hubbox"], "nothing attached");
    assert_eq!(h.hub.sessions(), 0, "no session kept for a refused dialer");
    assert_eq!(h.hub.nodes.conns_created(), 0);
    drop(cases);

    // positive control: the same daemon with its own key and the token gets in
    let _ok = join(&alpha, &f, &h);
    wait_joined(&h, &alpha).await;
}

/// Serves `demo.*`: counts runs, takes 600 ms (the link is cut meanwhile).
struct Slow(Arc<AtomicUsize>);

#[async_trait]
impl BusSink for Slow {
    fn name(&self) -> String { "slow".into() }
    fn on(&self) -> Vec<String> { vec![] }
    fn serve(&self) -> Vec<String> { vec!["demo.*".into()] }
    async fn signal(&self, _msg: &BusMsg) {}
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(600)).await;
        Ok(Value::Map(vec![(Value::from("from"), Value::from(msg.from.as_str()))]))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_mid_request_resumes_and_the_request_completes_once() {
    let f = fleet();
    let (hb, env) = (hubbox(&f).await, env());
    let h = start_hub(&hb, &env, Arc::new(tmpdir()), 0, hub_opts()).await;
    let (alpha, beta) = (daemon("alpha").await, daemon("beta").await);
    let (da, db) = (join(&alpha, &f, &h), join(&beta, &f, &h));
    wait_joined(&h, &alpha).await;
    wait_joined(&h, &beta).await;
    allow(&h, &["alpha -> beta topic:demo.**"]);
    let runs = Arc::new(AtomicUsize::new(0));
    beta.daemon.bus.set_sinks("test", vec![Arc::new(Slow(runs.clone()))]);

    let mut c = alpha.client().await;
    let req = tokio::spawn(async move { c.call::<m::BusPublish>(&BusPublishParams { kind: BusKind::Request, timeout_ms: 10_000, ..signal("demo.work", "beta") }).await });
    assert!(wait_for(T, || runs.load(Ordering::SeqCst) == 1).await, "request never reached beta");
    // both links die while beta works on it
    db.cut.cut();
    da.cut.cut();
    let r = tokio::time::timeout(T, req).await.expect("request hung").unwrap().unwrap().expect("request failed");
    let Some(Value::Map(kv)) = r.reply else { panic!("reply {:?}", r.reply) };
    assert_eq!(kv[0].1.as_str(), Some("alpha"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the request ran exactly once");
    assert_eq!((da.streams.load(Ordering::SeqCst), db.streams.load(Ordering::SeqCst)), (1, 1), "sessions resumed: no new stream");
    assert_eq!(h.hub.nodes.conns_created(), 2, "one HostConn per node");
    assert_eq!(alpha.daemon.bus.waiting(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_restart_loses_resume_daemons_redial_and_durable_messages_flush() {
    let f = fleet();
    let (hb, env) = (hubbox(&f).await, env());
    let tls = Arc::new(tmpdir());
    let h = start_hub(&hb, &env, tls.clone(), 0, hub_opts()).await;
    let port: u16 = h.hub.url.trim_start_matches("wss://127.0.0.1:").trim_end_matches("/bus").parse().unwrap();
    let pin = h.hub.fingerprint.clone().unwrap();
    let (alpha, beta) = (daemon("alpha").await, daemon("beta").await);
    let (da, db) = (join(&alpha, &f, &h), join(&beta, &f, &h));
    wait_joined(&h, &alpha).await;
    wait_joined(&h, &beta).await;
    let mut on_beta = listener(&beta, &["jobs.*"]).await;

    // the hub dies (no bye): the daemons keep trying to resume
    h.crash();
    let r = alpha.client().await.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..signal("jobs.run", "beta") }).await;
    assert_eq!(alpha.daemon.bus.queued(), 1, "durable message kept until a hub acks it");

    // a new hub on the same port, same cert: resume is impossible → new sessions, re-attach, flush
    // (rules in force before anyone attaches: a re-emitted durable message must not meet deny-all)
    let h2 = start_hub(&hb, &env, tls, port, HubOpts { relay: rules(&["alpha -> beta topic:jobs.*"]), ..hub_opts() }).await;
    assert_eq!(h2.hub.fingerprint.as_deref(), Some(pin.as_str()), "same self-signed cert");
    wait_joined(&h2, &alpha).await;
    wait_joined(&h2, &beta).await;
    assert!(wait_for(T, || da.streams.load(Ordering::SeqCst) == 2 && db.streams.load(Ordering::SeqCst) == 2).await, "resume_lost → one new stream each");
    assert!(on_beta.wait_until(T, |c| inbound(c).iter().any(|m| m.id == r.id)).await, "durable message never flushed");
    assert!(wait_for(T, || alpha.daemon.bus.queued() == 0).await, "never acked");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(inbound(&on_beta).iter().filter(|m| m.id == r.id).count(), 1, "delivered once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_dial_cut_cycles_leak_no_hostconn_or_task() {
    let f = fleet();
    let (hb, env) = (hubbox(&f).await, env());
    let opts = HubOpts { session: SessionOpts { resume_window: Duration::from_millis(300), ..fast() }, grace: Duration::from_secs(3), ..Default::default() };
    let h = start_hub(&hb, &env, Arc::new(tmpdir()), 0, opts).await;
    let alpha = daemon("alpha").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let baseline = h.alive_tasks();

    let mut last = None;
    for i in 0..50 {
        let dl = join(&alpha, &f, &h);
        let ok = wait_for(T, || h.attached("alpha") && alpha.daemon.bus.relay_of(FABRIC).is_some_and(|c| Some(c) != last)).await; // f22
        assert!(ok, "cycle {i}: alpha never re-attached");
        last = alpha.daemon.bus.relay_of(FABRIC); // f22
        if i % 2 == 0 {
            dl.handle.close(); // bye: the session ends at once
        } else {
            dl.cut.cut(); // the link dies, then the daemon goes away: the session expires on the hub
            dl.handle.close();
        }
        drop(dl);
    }
    assert_eq!(h.hub.nodes.conns_created(), 1, "every redial reused alpha's HostConn");
    // alpha never comes back: dropped after the grace, its tasks gone
    assert!(wait_for(T, || h.hub.nodes.names() == vec!["hubbox"]).await, "alpha never dropped: {:?}", h.hub.nodes.names());
    assert!(wait_for(T, || h.hub.relay.state().nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>() == vec!["hubbox"]).await, "relay still lists alpha");
    assert!(wait_for(T, || h.hub.sessions() == 0).await, "sessions left: {}", h.hub.sessions());
    let ok = wait_for(T, || h.alive_tasks() <= baseline).await;
    assert!(ok, "hub tasks: {} alive, baseline {baseline}", h.alive_tasks());
}
