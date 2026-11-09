//! f23: hubs forward across fabrics through gateway nodes; the origin's
//! `from`/`sig` travel end to end (CONTRACTS §6.6, §6.3.3, §6.7; the design's
//! "Home worker, devbox server" trace).
//!
//! ```text
//!   fabric home (hub "mac")                       fabric devboxes (hub "beads-hub")
//!   omarchy ══╗                                ╔══ beads-hub (local; role beads/server)
//!   mac ══════╬══ Relay "mac" ─ bus.forward ─► mac (gateway) ─ws═╬══ devbox-7
//!   nas-gw ═══╝   (FakeNodes)    {msg, devboxes}   nas-gw ═══ws══╝   (FakeNodes: mac, devbox-7, nas-gw are Ws)
//! ```
//!
//! Real in-process daemons; `mac` and `nas-gw` have two connections each
//! (one per hub). The Mac relay is started as the app starts it
//! (`Relay::start`, no fabric: daemons file it as `default`, which stands for
//! home); the devboxes hub with `start_on_fabric`. Every daemon signs with its
//! roster key through a test [`MsgSigner`], routes on its one attachment with a
//! test [`BusRouter`], and the gateways answer `bus.forward` with f22's
//! [`NetGateway`] over the network doc.

mod common;

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{node, wait_for, Node, T};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{network, AppPlacement, FleetPolicy, Machine, MachineKey, NetworkConfig, Placement, RolePlacement, Roster, Topology};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{reason, reason_of},
    methods::m,
    relay::{bundle_sha256, BundleFile, BundleKind, BusKind, BusMsg, BusPublishParams, BusPublishResult, HookInstallParams},
    Value,
};
use mmux_relay::{
    gateway::{self, GatewayHop},
    policy, FleetDocs, LinkKind, Nodes, Relay, RelayEvent, StaticNodes,
};
use mmuxd::{
    bus::{BusRouter, MsgSigner, MsgVerifier},
    net::NetGateway,
};
use tokio::sync::{broadcast, watch};

const NAMES: [&str; 5] = ["omarchy", "mac", "beads-hub", "devbox-7", "nas-gw"];

/// The design's home + devboxes fabrics, the Mac as gateway, a second gateway
/// (`nas-gw`), a `lab` fabric no gateway joins, and `ghost` (named, never up).
const NET: &str = r#"
[[fabric]]
name = "home"
machines = ["omarchy"]
link = "relay-mac"
hub = "mac"

[[fabric]]
name = "devboxes"
machines = ["devbox-7", "ghost"]
link = "ws"
hub = "wss://beads-hub.test:8443/bus"
auth = { kind = "none" }

[[hub]]
fabric = "devboxes"
on = "beads-hub"
listen = "wss://0.0.0.0:8443/bus"

[[fabric]]
name = "lab"
machines = ["labbox"]
link = "ws"
hub = "wss://labbox.test:8443/bus"
auth = { kind = "none" }

[[hub]]
fabric = "lab"
on = "labbox"
listen = "wss://0.0.0.0:8443/bus"

[[gateway]]
on = "mac"
fabrics = ["home", "devboxes"]

[[gateway]]
on = "nas-gw"
fabrics = ["home", "devboxes"]
"#;

const ALLOW: &str = "allow = [\"* -> * topic:demo.**\", \"* -> * topic:far.**\"]";

fn net(extra: &str) -> NetworkConfig { network::parse(&format!("{NET}{extra}")).unwrap_or_else(|d| panic!("{d:?}")) }

// ------------------------------------------------------------------ fakes

/// [`StaticNodes`] whose `link_kind` says `Ws` for chosen nodes.
struct FakeNodes {
    set: StaticNodes,
    ws: BTreeSet<String>,
}

impl Nodes for FakeNodes {
    fn get(&self, name: &str) -> Option<HostConn> { self.set.get(name) }
    fn names(&self) -> Vec<String> { self.set.names() }
    fn local(&self) -> Option<String> { self.set.local() }
    fn changed(&self) -> watch::Receiver<u64> { self.set.changed() }
    fn link_kind(&self, name: &str) -> LinkKind {
        if self.ws.contains(name) {
            LinkKind::Ws
        } else {
            LinkKind::RelayMac
        }
    }
}

/// Edits each outbound message, then (optionally) signs it with `key`.
type Edit = Box<dyn Fn(&mut BusMsg) + Send + Sync>;
struct TestSigner {
    edit: Edit,
    key: Option<MachineKey>,
}

impl MsgSigner for TestSigner {
    fn sign(&self, msg: &mut BusMsg) {
        (self.edit)(msg);
        if let Some(k) = &self.key {
            mmux_fleet::msgsig::sign_msg(msg, k);
        }
    }
}

/// Everything leaves on one fabric.
struct OneFabric(Mutex<String>);

impl BusRouter for OneFabric {
    fn next(&self, _msg: &BusMsg) -> Result<String, RpcError> { Ok(self.0.lock().unwrap().clone()) }
}

/// The enrolled daemon's verifier (f18 `RosterVerifier`) with the test roster:
/// `default` (the Mac relay) is relay-mac (unsigned accepted), anything signed must verify.
struct RosterCheck(Roster);

impl MsgVerifier for RosterCheck {
    fn verify(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError> {
        if msg.sig.is_empty() && self.legacy(fabric) {
            return Ok(());
        }
        mmux_fleet::msgsig::verify_msg(msg, &self.0).map_err(|r| mmux_proto::fleet::fleet_error(ErrorCode::PermissionDenied, r, format!("daemon: {r}")))
    }
    fn legacy(&self, fabric: &str) -> bool { fabric.is_empty() || fabric == network::DEFAULT_FABRIC }
}


// ------------------------------------------------------------------ fixture

struct Fleet {
    nodes: Vec<Node>,
    /// Hub "mac" (fabric home) and hub "beads-hub" (fabric devboxes).
    home: Relay,
    dev: Relay,
    dev_set: StaticNodes,
    keys: Vec<(String, MachineKey)>,
    routers: Vec<(String, Arc<OneFabric>)>,
}

/// A second app-style connection to `n`'s daemon (one per hub).
async fn second_conn(n: &Node) -> HostConn {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(n.sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("gw-test-{}-2", n.name), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect(&n.name, c, ui, opts).await.unwrap()
}

impl Fleet {
    async fn start(home_toml: &str, dev_toml: &str) -> Fleet {
        let mut nodes = Vec::new();
        for n in NAMES {
            nodes.push(node(n).await);
        }
        let get = |n: &str| nodes.iter().find(|x| x.name == n).unwrap();
        let home_set = StaticNodes::new();
        for n in ["omarchy", "mac", "nas-gw"] {
            home_set.insert(n, get(n).conn.clone());
        }
        home_set.set_local("mac");
        let dev_set = StaticNodes::new();
        dev_set.insert("beads-hub", get("beads-hub").conn.clone());
        dev_set.insert("devbox-7", get("devbox-7").conn.clone());
        dev_set.insert("mac", second_conn(get("mac")).await);
        dev_set.insert("nas-gw", second_conn(get("nas-gw")).await);
        dev_set.set_local("beads-hub");

        let keys: Vec<(String, MachineKey)> = NAMES.iter().map(|n| (n.to_string(), MachineKey::generate().unwrap())).collect();
        let topo = Topology::build(&net(""), &roster_of(&keys));
        let mut routers = Vec::new();
        for n in &nodes {
            // the Mac relay attaches as `default` (Relay::start, as in the app)
            let fabric = if ["beads-hub", "devbox-7"].contains(&n.name.as_str()) { "devboxes" } else { network::DEFAULT_FABRIC };
            let r = Arc::new(OneFabric(Mutex::new(fabric.into())));
            n.daemon.bus.set_router(r.clone());
            routers.push((n.name.clone(), r));
            let key = keys.iter().find(|(k, _)| *k == n.name).unwrap().1.clone();
            n.daemon.bus.set_signer(Arc::new(TestSigner { edit: Box::new(|_| {}), key: Some(key) }));
            n.daemon.bus.set_verifier(Arc::new(RosterCheck(roster_of(&keys))));
            if n.name == "mac" || n.name == "nas-gw" {
                // f22's gateway check: `default` (the Mac relay's attachment) stands for home
                n.daemon.bus.set_gateway(Arc::new(NetGateway { topo: topo.clone(), me: n.name.clone(), relay_mac: ["home".to_string()].into() }));
            }
        }

        let home_nodes = Arc::new(FakeNodes { set: home_set, ws: BTreeSet::new() });
        // the app's Mac relay: no fabric (daemons file it as `default`); it is the hub of `hub = "mac"` fabrics
        let home = Relay::start(home_nodes, policy::parse(home_toml).unwrap(), "mac");
        let dev_nodes = Arc::new(FakeNodes { set: dev_set.clone(), ws: ["mac", "devbox-7", "nas-gw"].iter().map(|s| s.to_string()).collect() });
        let dev = Relay::start_on_fabric(dev_nodes, policy::parse(dev_toml).unwrap(), "beads-hub", "devboxes");

        let f = Fleet { nodes, home, dev, dev_set, keys, routers };
        for (n, fabrics) in [("omarchy", &["default"][..]), ("mac", &["default", "devboxes"]), ("nas-gw", &["default", "devboxes"]), ("beads-hub", &["devboxes"]), ("devbox-7", &["devboxes"])] {
            let d = &f.node(n).daemon;
            for fab in fabrics {
                assert!(wait_for(T, || d.bus.relay_of(fab).is_some()).await, "{n} never attached on {fab}");
            }
        }
        let docs = f.docs(net(""));
        f.home.set_fleet(docs.clone());
        f.dev.set_fleet(docs);
        for n in ["beads-hub", "devbox-7"] {
            serve(f.node(n), n).await;
        }
        f
    }

    fn node(&self, name: &str) -> &Node { self.nodes.iter().find(|n| n.name == name).unwrap() }

    fn key(&self, node: &str) -> MachineKey { self.keys.iter().find(|(n, _)| n == node).unwrap().1.clone() }

    /// Roster v1, empty policy v1, placement v1 (beads/server on beads-hub), network v1.
    fn docs(&self, network: NetworkConfig) -> FleetDocs {
        let mut p = Placement::default();
        let rp = RolePlacement { nodes: vec!["beads-hub".into()], committed: true, ..Default::default() };
        p.apps.entry("beads".into()).or_insert_with(AppPlacement::default).roles.insert("server".into(), rp);
        FleetDocs {
            fleet_pub: "fleetpub".into(),
            roster: Some((1, roster_of(&self.keys))),
            policy: Some((1, FleetPolicy::default())),
            placement: Some((1, p)),
            network: Some((1, network)),
        }
    }

    /// `node` edits then signs what it emits with `key` (None = unsigned).
    fn sign_with(&self, node: &str, key: Option<MachineKey>, edit: impl Fn(&mut BusMsg) + Send + Sync + 'static) {
        self.node(node).daemon.bus.set_signer(Arc::new(TestSigner { edit: Box::new(edit), key }));
    }

    fn route_on(&self, node: &str, fabric: &str) { *self.routers.iter().find(|(n, _)| n == node).unwrap().1 .0.lock().unwrap() = fabric.into(); }

    async fn publish(&self, node: &str, p: &BusPublishParams) -> Result<BusPublishResult, RpcError> { self.node(node).client().await.call::<m::BusPublish>(p).await.unwrap() }
}

fn roster_of(keys: &[(String, MachineKey)]) -> Roster {
    let machines = keys.iter().map(|(n, k)| (n.clone(), Machine { sign_pub: k.public().as_b64().to_owned(), ..Default::default() })).collect();
    Roster { fleet: "fleetpub".into(), machines }
}

/// A hook on `node` serving `demo.*` / `far.*`; replies `{node, from}`.
async fn serve(n: &Node, name: &str) {
    let toml = "name = \"echo\"\nserve = [\"demo.*\", \"far.*\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n";
    let script = format!("cat >/dev/null\necho \"{{\\\"node\\\":\\\"{name}\\\",\\\"from\\\":\\\"$MMUX_BUS_FROM\\\"}}\"\n");
    let files = vec![
        BundleFile { path: "hook.toml".into(), mode: 0o644, bytes: toml.as_bytes().to_vec() },
        BundleFile { path: "run.sh".into(), mode: 0o755, bytes: script.into_bytes() },
    ];
    let p = HookInstallParams { name: "echo".into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files };
    n.client().await.ok::<m::HookInstall>(&p).await;
}

fn field(reply: &Option<Value>, k: &str) -> String {
    let Some(Value::Map(kv)) = reply else { panic!("reply {reply:?}") };
    kv.iter().find(|(key, _)| key.as_str() == Some(k)).and_then(|(_, v)| v.as_str()).unwrap_or_default().to_owned()
}

fn request(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from(1), timeout_ms: 10_000, ..Default::default() } }

fn durable(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), kind: BusKind::Signal, to: Some(to.into()), data: Value::from(1), durable: true, ..Default::default() } }

/// Next event `f` picks, within `T`.
async fn next_event<R>(rx: &mut broadcast::Receiver<RelayEvent>, mut f: impl FnMut(&RelayEvent) -> Option<R>) -> R {
    tokio::time::timeout(T, async {
        loop {
            if let Ok(e) = rx.recv().await {
                if let Some(r) = f(&e) {
                    return r;
                }
            }
        }
    })
    .await
    .expect("event")
}

/// `(to, ok, error, resolved, via)` of the next `Routed` for `id`.
type Routed = (String, bool, Option<String>, Option<String>, Option<String>);
async fn routed_of(rx: &mut broadcast::Receiver<RelayEvent>, id: &str) -> Routed {
    next_event(rx, |e| match e {
        RelayEvent::Routed { id: i, to, ok, error, resolved, via, .. } if i == id => Some((to.clone(), *ok, error.clone(), resolved.clone(), via.clone())),
        _ => None,
    })
    .await
}

/// `(from, reason, hint)` of the next `Denied` on `topic`.
async fn denied_on(rx: &mut broadcast::Receiver<RelayEvent>, topic: &str) -> (String, Option<String>, String) {
    let what = format!("topic:{topic}");
    next_event(rx, move |e| match e {
        RelayEvent::Denied { what: w, from, reason, allow_hint, .. } if *w == what => Some((from.clone(), reason.clone(), allow_hint.clone())),
        _ => None,
    })
    .await
}

// ------------------------------------------------------------------ pure

#[test]
fn next_hop_follows_the_network_doc() {
    let keys: Vec<(String, MachineKey)> = NAMES.iter().map(|n| (n.to_string(), MachineKey::generate().unwrap())).collect();
    let topo = Topology::build(&net(""), &roster_of(&keys));
    let hop = |g: &str, f: &str| Some(GatewayHop { gateway: g.into(), fabric: f.into() });
    // home → devboxes: two gateways join them; ties by name → mac
    assert_eq!(gateway::next_hop(&topo, "home", "beads-hub"), hop("mac", "devboxes"));
    assert_eq!(gateway::next_hop(&topo, "devboxes", "omarchy"), hop("mac", "home"));
    // in this fabric (or unknown to the doc): direct
    assert_eq!(gateway::next_hop(&topo, "home", "omarchy"), None);
    assert_eq!(gateway::route_to(&topo, &["home".into()], "stranger"), Ok(None));
    // known, but no gateway reaches lab
    assert_eq!(gateway::route_to(&topo, &["home".into()], "labbox"), Err(reason::NO_ROUTE));
    // the Mac relay started without a fabric is the hub of every `hub = "mac"` fabric
    assert_eq!(gateway::hub_fabrics(&topo, "mac", ""), vec!["home".to_string()]);
    // a gateway files the Mac relay's attachment as `default`
    assert_eq!(gateway::forward_fabrics(&topo, "home"), vec!["home".to_string(), "default".to_string()]);
    assert_eq!(gateway::forward_fabrics(&topo, "devboxes"), vec!["devboxes".to_string()]);
    assert_eq!(gateway::hub_fabrics(&topo, "elsewhere", ""), vec![network::DEFAULT_FABRIC.to_string()]);
    // who may carry omarchy's messages into devboxes
    let mine = ["devboxes".to_string()];
    assert!(gateway::gateway_may_carry(&topo, "mac", "omarchy", &mine));
    assert!(!gateway::gateway_may_carry(&topo, "devbox-7", "omarchy", &mine), "not a gateway");
    let lab_gw = Topology::build(&net("\n[[gateway]]\non = \"devbox-7\"\nfabrics = [\"home\", \"lab\"]\n"), &roster_of(&keys));
    assert!(!gateway::gateway_may_carry(&lab_gw, "devbox-7", "omarchy", &mine), "a gateway, but not onto devboxes");
    assert!(gateway::gateway_may_carry(&lab_gw, "devbox-7", "omarchy", &["lab".to_string()]), "onto lab it is");
    // a chain: lab ─gw-x→ devboxes ─mac→ home; omarchy (home) reaches lab's hub through two gateways
    let chain = Topology::build(&net("\n[[gateway]]\non = \"gw-x\"\nfabrics = [\"devboxes\", \"lab\"]\n"), &roster_of(&keys));
    assert!(gateway::gateway_may_carry(&chain, "gw-x", "omarchy", &["lab".to_string()]));
    assert_eq!(gateway::next_hop(&chain, "home", "labbox"), hop("mac", "devboxes"));
    assert_eq!(gateway::next_hop(&chain, "devboxes", "labbox"), hop("gw-x", "lab"));
}

// ------------------------------------------------------------------ the trace

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn home_worker_reaches_the_devbox_server_through_the_mac_gateway() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let (mut home_ev, mut dev_ev) = (f.home.events(), f.dev.events());

    let r = f.publish("omarchy", &request("demo.claim", "role:beads/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "beads-hub", "the far hub's role instance served it");
    assert_eq!(field(&r.reply, "from"), "omarchy", "origin from preserved across the gateway");

    // hub "mac": resolved the role, handed it to the gateway
    let (to, ok, err, resolved, via) = routed_of(&mut home_ev, &r.id).await;
    assert_eq!((to.as_str(), ok, resolved.as_deref(), via.as_deref()), ("beads-hub", true, Some("beads-hub"), Some("mac")), "{err:?}");
    // hub "beads-hub": delivered directly, with the origin's from
    let ev = next_event(&mut dev_ev, |e| match e {
        RelayEvent::Routed { id, from, to, ok, via, .. } if *id == r.id => Some((from.clone(), to.clone(), *ok, via.clone())),
        _ => None,
    })
    .await;
    assert_eq!(ev, ("omarchy".into(), "beads-hub".into(), true, None));
    // reply path: nothing left waiting at the origin or the gateway
    assert!(wait_for(T, || f.node("mac").daemon.bus.waiting() == 0 && f.node("omarchy").daemon.bus.waiting() == 0).await);

    // the reverse direction: devbox-7 → omarchy through the same gateway
    serve(f.node("omarchy"), "omarchy").await;
    let r = f.publish("devbox-7", &request("demo.ping", "omarchy")).await.unwrap();
    assert_eq!((field(&r.reply, "node").as_str(), field(&r.reply, "from").as_str()), ("omarchy", "devbox-7"));
    let (to, ok, _, _, via) = routed_of(&mut dev_ev, &r.id).await;
    assert_eq!((to.as_str(), ok, via.as_deref()), ("omarchy", true, Some("mac")));

    // a node lab only (no gateway reaches it): no_route at the first hub
    let e = f.publish("omarchy", &request("demo.claim", "labbox")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::RelayDown, Some(reason::NO_ROUTE)), "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_durable_signal_across_the_gateway_is_acked_only_once_delivered() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let (mut home_ev, mut dev_ev) = (f.home.events(), f.dev.events());
    let omarchy = &f.node("omarchy").daemon.bus;

    // the far target is down: the far hub parks it, nobody acks the origin
    let hub_conn = f.dev_set.get("beads-hub").unwrap();
    f.dev_set.remove("beads-hub");
    let r = f.publish("omarchy", &durable("demo.done", "beads-hub")).await.unwrap();
    let (to, ok, _, _, _) = routed_of(&mut dev_ev, &r.id).await;
    assert_eq!((to.as_str(), ok), ("beads-hub", false), "parked at the far hub");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(omarchy.queued(), 1, "not acked while undelivered");
    assert!(!f.home.state().feed.iter().any(|e| matches!(&e.event, RelayEvent::Routed { id, ok: true, .. } if *id == r.id)));

    // it comes back: delivered, the gateway's forward returns ok, the origin is acked
    f.dev_set.insert("beads-hub", hub_conn);
    f.dev_set.set_local("beads-hub");
    let (to, ok, _, _, _) = next_event(&mut dev_ev, |e| match e {
        RelayEvent::Routed { id, to, ok: true, error, resolved, via, .. } if *id == r.id => Some((to.clone(), true, error.clone(), resolved.clone(), via.clone())),
        _ => None,
    })
    .await;
    assert_eq!((to.as_str(), ok), ("beads-hub", true));
    let (to, ok, err, _, via) = next_event(&mut home_ev, |e| match e {
        RelayEvent::Routed { id, to, ok: true, error, resolved, via, .. } if *id == r.id => Some((to.clone(), true, error.clone(), resolved.clone(), via.clone())),
        _ => None,
    })
    .await;
    assert_eq!((to.as_str(), ok, via.as_deref()), ("beads-hub", true, Some("mac")), "{err:?}");
    assert!(wait_for(T, || omarchy.queued() == 0).await, "origin acked once delivered");

    // a role signal: one forward, the far hub fans out
    let r = f.publish("omarchy", &durable("demo.done", "role:beads/server")).await.unwrap();
    let (to, ok, _, resolved, via) = routed_of(&mut home_ev, &r.id).await;
    assert_eq!((to.as_str(), ok, resolved.as_deref(), via.as_deref()), ("beads-hub", true, Some("beads-hub"), Some("mac")));
    assert!(wait_for(T, || omarchy.queued() == 0).await);
}

// ------------------------------------------------------------------ signatures

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_non_gateway_relaying_someone_elses_signed_message_is_denied() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let mut dev_ev = f.dev.events();

    // devbox-7 replays a message omarchy really signed
    f.sign_with("devbox-7", Some(f.key("omarchy")), |m| m.from = "omarchy".into());
    let e = f.publish("devbox-7", &request("demo.claim", "beads-hub")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::BAD_SIGNATURE)), "{e:?}");
    let (from, why, hint) = denied_on(&mut dev_ev, "demo.claim").await;
    assert_eq!((from.as_str(), why.as_deref()), ("devbox-7", Some(reason::BAD_SIGNATURE)));
    assert!(hint.contains("not a gateway onto devboxes"), "{hint}");

    // a gateway, but between home and lab: it may not inject into devboxes (f20 accepted this)
    f.dev.set_fleet(FleetDocs { network: Some((2, net("\n[[gateway]]\non = \"devbox-7\"\nfabrics = [\"home\", \"lab\"]\n"))), ..Default::default() });
    let e = f.publish("devbox-7", &request("demo.claim", "beads-hub")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::BAD_SIGNATURE)), "{e:?}");

    // the same node made a gateway onto devboxes: accepted, origin kept
    f.dev.set_fleet(FleetDocs { network: Some((3, net("\n[[gateway]]\non = \"devbox-7\"\nfabrics = [\"home\", \"devboxes\"]\n"))), ..Default::default() });
    let r = f.publish("devbox-7", &request("demo.claim", "beads-hub")).await.unwrap();
    assert_eq!(field(&r.reply, "from"), "omarchy");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_from_through_the_gateway_is_bad_signature() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let mut dev_ev = f.dev.events();

    // the gateway itself claims to carry omarchy's message but signs with its own key
    f.route_on("mac", "devboxes");
    f.sign_with("mac", Some(f.key("mac")), |m| m.from = "omarchy".into());
    let e = f.publish("mac", &request("demo.claim", "beads-hub")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::BAD_SIGNATURE)), "{e:?}");
    let (_, why, _) = denied_on(&mut dev_ev, "demo.claim").await;
    assert_eq!(why.as_deref(), Some(reason::BAD_SIGNATURE));

    // a field flipped after omarchy signed it, on the way through the gateway
    let k = f.key("omarchy");
    f.sign_with("mac", None, move |m| {
        m.from = "omarchy".into();
        mmux_fleet::msgsig::sign_msg(m, &k);
        m.topic = "demo.other".into();
    });
    let e = f.publish("mac", &request("demo.claim", "beads-hub")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::BAD_SIGNATURE), "{e:?}");

    // a name the roster does not have → not_in_roster
    f.sign_with("mac", Some(MachineKey::generate().unwrap()), |m| m.from = "stranger".into());
    let e = f.publish("mac", &request("demo.claim", "beads-hub")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::NOT_IN_ROSTER), "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsigned_message_does_not_cross_a_gateway() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let mut home_ev = f.home.events();
    // relay-mac accepts it (from := omarchy) but it would lose its origin past the gateway
    f.sign_with("omarchy", None, |_| {});
    let e = f.publish("omarchy", &request("demo.claim", "role:beads/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::UNSIGNED)), "{e:?}");
    let (from, why, _) = denied_on(&mut home_ev, "demo.claim").await;
    assert_eq!((from.as_str(), why.as_deref()), ("omarchy", Some(reason::UNSIGNED)));
    // inside home it still works (legacy relay-mac)
    serve(f.node("omarchy"), "omarchy").await;
    f.sign_with("nas-gw", None, |_| {});
    let r = f.publish("nas-gw", &request("demo.hi", "omarchy")).await.unwrap();
    assert_eq!(field(&r.reply, "from"), "nas-gw");
}

// ------------------------------------------------------------------ policy

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_is_checked_at_both_hubs() {
    // home allows demo.** and far.**; devboxes allows only demo.**
    let f = Fleet::start(ALLOW, "allow = [\"* -> * topic:demo.**\"]").await;
    let (mut home_ev, mut dev_ev) = (f.home.events(), f.dev.events());

    // allowed at home, refused at the far hub: the denial comes back through the gateway
    let e = f.publish("omarchy", &request("far.claim", "role:beads/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{e:?}");
    let (from, why, _) = denied_on(&mut dev_ev, "far.claim").await;
    assert_eq!((from.as_str(), why.as_deref()), ("omarchy", Some(reason::DENIED)));

    // refused at home: never handed to the gateway
    let e = f.publish("omarchy", &request("near.claim", "role:beads/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{e:?}");
    let (_, why, _) = denied_on(&mut home_ev, "near.claim").await;
    assert_eq!(why.as_deref(), Some(reason::DENIED));
    assert!(!f.dev.state().feed.iter().any(|e| matches!(&e.event, RelayEvent::Routed { topic, .. } | RelayEvent::Denied { what: topic, .. } if topic.contains("near.claim"))), "the far hub never saw it");
}

// ------------------------------------------------------------------ loops and hops

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_loop_between_two_gateways_is_dropped() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let mut home_ev = f.home.events();
    // Stale, disagreeing docs: home thinks ghost is in devboxes (via mac); the
    // devboxes hub thinks ghost is in home, reachable only through nas-gw (mac
    // joins devboxes and lab there). The message goes home → mac → devboxes →
    // nas-gw → home, which finds itself on the route.
    let alt = r#"
[[fabric]]
name = "home"
machines = ["omarchy", "ghost"]
link = "relay-mac"
hub = "mac"

[[fabric]]
name = "devboxes"
machines = ["devbox-7"]
link = "ws"
hub = "wss://beads-hub.test:8443/bus"
auth = { kind = "none" }

[[hub]]
fabric = "devboxes"
on = "beads-hub"
listen = "wss://0.0.0.0:8443/bus"

[[fabric]]
name = "lab"
machines = ["labbox"]
link = "ws"
hub = "wss://labbox.test:8443/bus"
auth = { kind = "none" }

[[hub]]
fabric = "lab"
on = "labbox"
listen = "wss://0.0.0.0:8443/bus"

[[gateway]]
on = "mac"
fabrics = ["devboxes", "lab"]

[[gateway]]
on = "nas-gw"
fabrics = ["home", "devboxes"]
"#;
    f.dev.set_fleet(FleetDocs { network: Some((2, network::parse(alt).unwrap_or_else(|d| panic!("{d:?}")))), ..Default::default() });

    let e = f.publish("omarchy", &request("demo.claim", "ghost")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::LOOP)), "{e:?}");
    // home's feed: the looped copy (from nas-gw's re-emit) dropped with the reason
    let err = next_event(&mut home_ev, |e| match e {
        RelayEvent::Routed { to, ok: false, error: Some(err), .. } if to == "ghost" && err.starts_with("loop") => Some(err.clone()),
        _ => None,
    })
    .await;
    // route as it came back: hub+gateway mac once, the far hub, the second gateway
    assert!(err.contains("(mac → beads-hub → nas-gw)"), "route shows the cycle: {err}");
    assert!(wait_for(T, || ["mac", "nas-gw", "omarchy"].iter().all(|n| f.node(n).daemon.bus.waiting() == 0)).await, "every waiter answered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hop_limit_counts_the_gateway() {
    let f = Fleet::start(ALLOW, ALLOW).await;
    let mut dev_ev = f.dev.events();

    // hops 2 → home 3 → gateway 4 → devboxes hub 5 > MAX_HOPS: dropped there, reason in the feed
    let mut p = request("demo.claim", "beads-hub");
    p.hops = 2;
    let e = f.publish("omarchy", &p).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::LOOP)), "{e:?}");
    let err = next_event(&mut dev_ev, |e| match e {
        // (loop / hops run before the signature step: `from` is still the arrival, the gateway)
        RelayEvent::Routed { from, ok: false, error: Some(err), .. } if from == "mac" && err.contains("hops") => Some(err.clone()),
        _ => None,
    })
    .await;
    assert_eq!(err, "dropped: more than 4 hops");

    // hops 3 → home 4: the gateway refuses to forward it (f17)
    p.hops = 3;
    let e = f.publish("omarchy", &p).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::LOOP)), "{e:?}");

    // hops 1 still makes it
    p.hops = 1;
    let r = f.publish("omarchy", &p).await.unwrap();
    assert_eq!(field(&r.reply, "from"), "omarchy");
}
