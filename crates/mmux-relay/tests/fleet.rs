//! f20: the relay enforces the signed fleet docs (CONTRACTS §6.2, §6.3, §6.7,
//! §9.3, §9.6). Real in-process daemons; a fake [`Nodes`] reports chosen
//! nodes as `Ws` (accept-mode links); a test [`MsgSigner`] on a daemon edits
//! and signs what that daemon emits (forged `from`, `app`, `pv`, `route`).
//!
//! ```text
//!  atlas ══╗                                   placement / roster / policy (set_fleet)
//!  forge ══╬══ Relay("mac", FakeNodes{ws: …}) ─ loop → hops → expiry → signature
//!  omarchy═╝                                    → resolve role → relay.toml OR fleet policy
//! ```

mod common;

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{wait_for, Net, T};
use mmux_core::conn::HostConn;
use mmux_fleet::{AppPlacement, End, FleetPolicy, FleetRule, Machine, MachineKey, Placement, RolePlacement, Roster};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{reason, reason_of},
    methods::m,
    relay::{bundle_sha256, BundleFile, BundleKind, BusKind, BusMsg, BusPublishParams, BusPublishResult, HookInstallParams},
    Value,
};
use mmux_relay::{fleet::FleetVersions, policy, FleetDocs, LinkKind, Nodes, Relay, RelayEvent, StaticNodes};
use mmuxd::bus::MsgSigner;
use tokio::sync::{broadcast, watch};

const NAMES: [&str; 3] = ["atlas", "forge", "omarchy"];

// ------------------------------------------------------------------ fakes

/// [`StaticNodes`] whose `link_kind` says `Ws` for chosen nodes.
struct FakeNodes {
    set: StaticNodes,
    ws: Mutex<BTreeSet<String>>,
}

impl Nodes for FakeNodes {
    fn get(&self, name: &str) -> Option<HostConn> { self.set.get(name) }
    fn names(&self) -> Vec<String> { self.set.names() }
    fn local(&self) -> Option<String> { self.set.local() }
    fn changed(&self) -> watch::Receiver<u64> { self.set.changed() }
    fn link_kind(&self, name: &str) -> LinkKind {
        if self.ws.lock().unwrap().contains(name) {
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

// ------------------------------------------------------------------ fixture

struct Fleet {
    net: Net,
    relay: Relay,
    keys: Vec<(String, MachineKey)>,
}

impl Fleet {
    /// Three daemons behind one relay ("mac"); `ws` nodes report `Ws` links.
    async fn start(ws: &[&str], relay_toml: &str) -> Fleet {
        let net = Net::start(&NAMES).await;
        let nodes = Arc::new(FakeNodes { set: net.set.clone(), ws: Mutex::new(ws.iter().map(|s| s.to_string()).collect()) });
        let relay = Relay::start(nodes, policy::parse(relay_toml).unwrap(), "mac");
        net.wait_attached().await;
        let keys = NAMES.iter().map(|n| (n.to_string(), MachineKey::generate().unwrap())).collect();
        let f = Fleet { net, relay, keys };
        for n in NAMES {
            serve(&f.net, n).await;
        }
        f
    }

    fn key(&self, node: &str) -> MachineKey { self.keys.iter().find(|(n, _)| n == node).unwrap().1.clone() }

    fn roster(&self) -> Roster {
        let machines = self.keys.iter().map(|(n, k)| (n.clone(), Machine { sign_pub: k.public().as_b64().to_owned(), ..Default::default() })).collect();
        Roster { fleet: "fleetpub".into(), machines }
    }

    /// Roster v1 + policy v1 + placement v`pv`.
    fn docs(&self, rules: Vec<FleetRule>, pv: u64, p: Placement) -> FleetDocs {
        FleetDocs { fleet_pub: "fleetpub".into(), roster: Some((1, self.roster())), policy: Some((1, FleetPolicy { rules, ..Default::default() })), placement: Some((pv, p)), network: None }
    }

    /// `node` signs everything it emits with its own key after `edit`.
    fn sign_on(&self, node: &str, edit: impl Fn(&mut BusMsg) + Send + Sync + 'static) { self.sign_with(node, Some(self.key(node)), edit) }

    fn sign_with(&self, node: &str, key: Option<MachineKey>, edit: impl Fn(&mut BusMsg) + Send + Sync + 'static) {
        self.net.node(node).daemon.bus.set_signer(Arc::new(TestSigner { edit: Box::new(edit), key }));
    }

    async fn publish(&self, node: &str, p: &BusPublishParams) -> Result<BusPublishResult, RpcError> { self.net.node(node).client().await.call::<m::BusPublish>(p).await.unwrap() }
}

/// A hook on `node` serving every topic used here; replies `{node, from}`.
async fn serve(net: &Net, node: &str) {
    let toml = "name = \"echo\"\nserve = [\"demo.*\", \"b.*\", \"a.*\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n";
    let script = format!("cat >/dev/null\necho \"{{\\\"node\\\":\\\"{node}\\\",\\\"from\\\":\\\"$MMUX_BUS_FROM\\\"}}\"\n");
    let files = vec![
        BundleFile { path: "hook.toml".into(), mode: 0o644, bytes: toml.as_bytes().to_vec() },
        BundleFile { path: "run.sh".into(), mode: 0o755, bytes: script.into_bytes() },
    ];
    let p = HookInstallParams { name: "echo".into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files };
    net.node(node).client().await.ok::<m::HookInstall>(&p).await;
}

fn field(reply: &Option<Value>, k: &str) -> String {
    let Some(Value::Map(kv)) = reply else { panic!("reply {reply:?}") };
    kv.iter().find(|(key, _)| key.as_str() == Some(k)).and_then(|(_, v)| v.as_str()).unwrap_or_default().to_owned()
}

fn request(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from(1), timeout_ms: 10_000, ..Default::default() } }

fn signal(topic: &str, to: &str) -> BusPublishParams { BusPublishParams { topic: topic.into(), kind: BusKind::Signal, to: Some(to.into()), data: Value::from(1), ..Default::default() } }

fn rp(nodes: &[&str], committed: bool) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| s.to_string()).collect(), committed, ..Default::default() } }

/// `[(app, role, nodes, committed)]` → placement.
fn place(roles: &[(&str, &str, &[&str], bool)]) -> Placement {
    let mut p = Placement::default();
    for (app, role, nodes, committed) in roles {
        p.apps.entry(app.to_string()).or_insert_with(AppPlacement::default).roles.insert(role.to_string(), rp(nodes, *committed));
    }
    p
}

fn role_end(app: &str, role: &str) -> End { End::Role { app: app.into(), role: role.into() } }

/// `[talk] "worker -> server" = ["topic:<app>.claim"]` in `app`.
fn talk(app: &str, cap: &str) -> FleetRule { FleetRule { app: Some(app.into()), from: role_end(app, "worker"), to: role_end(app, "server"), caps: vec![cap.into()], text: format!("{app}: worker -> server topic:{cap}") } }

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

/// The `Denied` event for message `id`: (from, reason, allow_hint).
async fn denied_of(rx: &mut broadcast::Receiver<RelayEvent>, id: &str) -> (String, Option<String>, String) {
    let id = id.to_owned();
    next_event(rx, move |e| match e {
        RelayEvent::Denied { id: i, from, reason, allow_hint, .. } if *i == id => Some((from.clone(), reason.clone(), allow_hint.clone())),
        _ => None,
    })
    .await
}

/// The id of the last `Denied` (signals: the publisher does not see the id of a refused copy).
async fn any_denied(rx: &mut broadcast::Receiver<RelayEvent>, topic: &str) -> (String, Option<String>, String) {
    let what = format!("topic:{topic}");
    next_event(rx, move |e| match e {
        RelayEvent::Denied { what: w, from, reason, allow_hint, .. } if *w == what => Some((from.clone(), reason.clone(), allow_hint.clone())),
        _ => None,
    })
    .await
}

const ALLOW_DEMO: &str = "allow = [\"* -> * topic:demo.**\"]";

// ------------------------------------------------------------------ resolution

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_request_resolves_to_the_placed_node_and_the_fence_freezes_it() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, place(&[("demo", "server", &["omarchy"], true)])));
    let mut ev = f.relay.events();

    let r = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "omarchy", "role request goes to the placed node");
    let id = r.id.clone();
    let (to, resolved) = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id: i, to, ok: true, resolved, .. } if *i == id => Some((to.clone(), resolved.clone())),
        _ => None,
    })
    .await;
    assert_eq!((to.as_str(), resolved.as_deref()), ("omarchy", Some("omarchy")));

    // a plain node target: Routed.resolved stays None
    let r = f.publish("atlas", &request("demo.hi", "forge")).await.unwrap();
    let id = r.id.clone();
    let resolved = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id: i, ok: true, resolved, .. } if *i == id => Some(resolved.clone()),
        _ => None,
    })
    .await;
    assert_eq!(resolved, None);

    // failover fence (§9.6): v2 moves the role to forge, committed = false
    f.relay.set_fleet(f.docs(vec![], 2, place(&[("demo", "server", &["forge"], false)])));
    let e = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::Busy, Some(reason::PLACEMENT_FROZEN)), "{e:?}");

    // v3 commits: the new holder serves
    f.relay.set_fleet(f.docs(vec![], 3, place(&[("demo", "server", &["forge"], true)])));
    let r = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge");

    // an unknown role: no instance
    let e = f.publish("atlas", &request("demo.hi", "role:demo/nope")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::NotFound, Some(reason::NO_INSTANCE)), "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signal_to_an_every_role_reaches_all_three() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, place(&[("demo", "agent", &NAMES, true)])));
    let mut ev = f.relay.events();
    let r = f.publish("forge", &signal("demo.ping", "role:demo/agent")).await.unwrap();
    let id = r.id.clone();
    let mut reached = BTreeSet::new();
    while reached.len() < 3 {
        let n = next_event(&mut ev, |e| match e {
            RelayEvent::Routed { id: i, ok: true, resolved: Some(n), .. } if *i == id => Some(n.clone()),
            _ => None,
        })
        .await;
        reached.insert(n);
    }
    assert_eq!(reached, NAMES.iter().map(|s| s.to_string()).collect());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_pv_waits_for_the_placement_else_stale_placement() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, place(&[("demo", "server", &["omarchy"], true)])));

    // the origin resolved with placement v5; the relay holds v1 and nothing comes
    f.sign_with("atlas", None, |m| m.pv = 5);
    let started = std::time::Instant::now();
    let e = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::Busy, Some(reason::STALE_PLACEMENT)), "{e:?}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(1900) && waited < Duration::from_secs(5), "waited {waited:?}");

    // v2 arrives while the message waits: it routes with the new placement
    f.sign_with("atlas", None, |m| m.pv = 2);
    let relay = f.relay.clone();
    let docs = f.docs(vec![], 2, place(&[("demo", "server", &["forge"], true)]));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        relay.set_fleet(docs);
    });
    let r = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn older_set_fleet_is_ignored_per_kind() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 3, place(&[("demo", "server", &["forge"], true)])));
    assert_eq!(f.relay.fleet_versions(), FleetVersions { roster: 1, policy: 1, placement: 3, network: 0 });

    // placement v2 (older) is ignored; the roster v2 in the same call is taken
    let mut old = f.docs(vec![], 2, place(&[("demo", "server", &["omarchy"], true)]));
    old.roster = Some((2, f.roster()));
    f.relay.set_fleet(old);
    assert_eq!(f.relay.fleet_versions(), FleetVersions { roster: 2, policy: 1, placement: 3, network: 0 });
    let r = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge", "the rolled-back placement must not route");

    // a kind left out keeps the held doc
    f.relay.set_fleet(FleetDocs { fleet_pub: "fleetpub".into(), ..Default::default() });
    assert_eq!(f.relay.fleet_versions().placement, 3);

    // docs for another fleet key are ignored entirely
    let mut other = f.docs(vec![], 9, place(&[("demo", "server", &["omarchy"], true)]));
    other.fleet_pub = "someone-else".into();
    f.relay.set_fleet(other);
    assert_eq!(f.relay.fleet_versions().placement, 3);
    let r = f.publish("atlas", &request("demo.hi", "role:demo/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_role_signal_follows_the_role_to_its_new_holder() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, place(&[("demo", "server", &["omarchy"], true)])));
    // omarchy goes away: a durable role signal for it is parked
    f.net.set.remove("omarchy");
    assert!(wait_for(T, || f.relay.state().nodes.iter().all(|n| n.name != "omarchy")).await);
    let mut ev = f.relay.events();
    let p = BusPublishParams { durable: true, ttl_ms: 60_000, ..signal("demo.job", "role:demo/server") };
    let r = f.publish("atlas", &p).await.unwrap();
    let id = r.id.clone();
    next_event(&mut ev, |e| matches!(e, RelayEvent::Routed { id: i, to, ok: false, .. } if *i == id && to == "omarchy").then_some(())).await;

    // the placement moves the role to forge: the parked copy goes there, not to omarchy
    f.relay.set_fleet(f.docs(vec![], 2, place(&[("demo", "server", &["forge"], true)])));
    let id = r.id.clone();
    let resolved = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { id: i, ok: true, resolved, .. } if *i == id => Some(resolved.clone()),
        _ => None,
    })
    .await;
    assert_eq!(resolved.as_deref(), Some("forge"));
}

// ------------------------------------------------------------------ signatures

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsigned_from_ws_is_denied_from_relay_mac_accepted_with_from_overwritten() {
    let f = Fleet::start(&["atlas"], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, Placement::default()));
    let mut ev = f.relay.events();

    // atlas is a Ws link: unsigned → denied `unsigned`
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::UNSIGNED)), "{e:?}");
    let (from, why, _) = any_denied(&mut ev, "demo.hi").await;
    assert_eq!((from.as_str(), why.as_deref()), ("atlas", Some(reason::UNSIGNED)));

    // forge is relay-mac: unsigned and claiming to be atlas → accepted, from := forge
    f.sign_with("forge", None, |m| m.from = "atlas".into());
    let r = f.publish("forge", &request("demo.hi", "omarchy")).await.unwrap();
    assert_eq!((field(&r.reply, "node").as_str(), field(&r.reply, "from").as_str()), ("omarchy", "forge"), "the relay's view of the connection wins");

    // atlas signs with its own key: accepted over Ws
    f.sign_on("atlas", |_| {});
    let r = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap();
    assert_eq!(field(&r.reply, "from"), "atlas");

    // a signed field flipped after signing → bad_signature
    let k = f.key("atlas");
    f.sign_with("atlas", None, move |m| {
        mmux_fleet::msgsig::sign_msg(m, &k);
        m.topic = "demo.other".into();
    });
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::BAD_SIGNATURE), "{e:?}");

    // a key the roster does not have, claiming a node it does not list → not_in_roster
    f.sign_with("atlas", Some(MachineKey::generate().unwrap()), |m| m.from = "stranger".into());
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::NOT_IN_ROSTER), "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_by_forge_but_arriving_from_atlas_is_denied_unless_atlas_is_a_gateway() {
    let f = Fleet::start(&["atlas"], ALLOW_DEMO).await;
    f.relay.set_fleet(f.docs(vec![], 1, Placement::default()));
    let mut ev = f.relay.events();

    // atlas replays a message forge really signed
    f.sign_with("atlas", Some(f.key("forge")), |m| m.from = "forge".into());
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::BAD_SIGNATURE)), "{e:?}");
    let (_, why, hint) = any_denied(&mut ev, "demo.hi").await;
    assert_eq!(why.as_deref(), Some(reason::BAD_SIGNATURE));
    assert!(hint.contains("not a gateway"), "{hint}");

    // forged from: claims forge, signed with atlas's key → bad_signature
    f.sign_with("atlas", Some(f.key("atlas")), |m| m.from = "forge".into());
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::BAD_SIGNATURE), "{e:?}");

    // the same over a relay-mac link (forge's signature, arriving from omarchy) → denied too
    f.sign_with("omarchy", Some(f.key("forge")), |m| m.from = "forge".into());
    let e = f.publish("omarchy", &request("demo.hi", "atlas")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::BAD_SIGNATURE), "{e:?}");

    // the signed network doc makes atlas a gateway onto forge's fabric: accepted, origin kept
    let net = mmux_fleet::network::parse(
        "[[fabric]]\nname = \"home\"\nmachines = [\"forge\", \"omarchy\"]\nlink = \"relay-mac\"\nhub = \"mac\"\n\n\
         [[fabric]]\nname = \"far\"\nmachines = [\"atlas\"]\nlink = \"ws\"\nhub = \"wss://hub.example/bus\"\nauth = { kind = \"none\" }\n\n\
         [[hub]]\nfabric = \"far\"\non = \"hubbox\"\nlisten = \"wss://0.0.0.0:8443/bus\"\n\n\
         [[gateway]]\non = \"atlas\"\nfabrics = [\"home\", \"far\"]\n",
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    f.relay.set_fleet(FleetDocs { network: Some((1, net)), ..Default::default() });
    f.sign_with("atlas", Some(f.key("forge")), |m| m.from = "forge".into());
    let r = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap();
    assert_eq!(field(&r.reply, "from"), "forge", "a gateway carries the origin's from");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn looped_route_is_dropped() {
    let f = Fleet::start(&[], ALLOW_DEMO).await;
    let mut ev = f.relay.events();
    // the message already passed this relay ("mac"): a gateway cycle
    f.sign_with("atlas", None, |m| m.route = vec!["far-hub".into(), "mac".into()]);
    let e = f.publish("atlas", &request("demo.hi", "forge")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::LOOP), "{e:?}");
    let err = next_event(&mut ev, |e| match e {
        RelayEvent::Routed { topic, ok: false, error, .. } if topic == "demo.hi" => Some(error.clone().unwrap_or_default()),
        _ => None,
    })
    .await;
    assert!(err.starts_with("loop"), "{err}");
    // a route that does not name this relay passes (and gains it)
    f.sign_with("atlas", None, |m| m.route = vec!["far-hub".into()]);
    let r = f.publish("atlas", &request("demo.hi", "forge")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge");
}

// ------------------------------------------------------------------ fleet policy

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_scoped_talk_rules_cross_app_and_hints() {
    // relay.toml allows nothing: only the signed fleet policy can allow
    let f = Fleet::start(&[], "").await;
    let p = place(&[("a", "worker", &["atlas"], true), ("b", "worker", &["omarchy"], true), ("b", "server", &["forge"], true)]);
    f.relay.set_fleet(f.docs(vec![talk("b", "b.claim")], 1, p));
    let mut ev = f.relay.events();

    // b's worker → b's server, topic in [talk]: allowed
    f.sign_on("omarchy", |m| m.app = "b".into());
    let r = f.publish("omarchy", &request("b.claim", "role:b/server")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "forge");

    // same edge, a topic [talk] does not list: denied with the [talk] hint
    let e = f.publish("omarchy", &request("b.drop", "role:b/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{e:?}");
    assert!(e.message.contains("[talk] \"worker -> server\" = [\"topic:b.drop\"] in b's app.toml"), "{}", e.message);
    let (from, why, hint) = any_denied(&mut ev, "b.drop").await;
    assert_eq!((from.as_str(), why.as_deref()), ("omarchy", Some(reason::DENIED)));
    assert!(hint.starts_with("[talk]"), "{hint}");

    // app a's worker → app b's server topic: app_scope
    f.sign_on("atlas", |m| m.app = "a".into());
    let e = f.publish("atlas", &request("b.claim", "role:b/server")).await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}");
    let (_, why, _) = any_denied(&mut ev, "b.claim").await;
    assert_eq!(why.as_deref(), Some(reason::APP_SCOPE));

    // atlas pretending its message is b's (app is signed: it can claim, but it is not b's worker)
    f.sign_on("atlas", |m| m.app = "b".into());
    let e = f.publish("atlas", &request("b.claim", "role:b/server")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::DENIED), "{e:?}");

    // signals are checked the same way: refused copy, Denied with reason
    let r = f.publish("atlas", &signal("b.claim", "role:b/server")).await.unwrap();
    let (_, why, _) = denied_of(&mut ev, &r.id).await;
    assert_eq!(why.as_deref(), Some(reason::DENIED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_docs_only_legacy_traffic_routes() {
    let f = Fleet::start(&["atlas"], ALLOW_DEMO).await;
    // legacy: unsigned, relay-mac, not an app message
    let r = f.publish("forge", &request("demo.hi", "omarchy")).await.unwrap();
    assert_eq!(field(&r.reply, "node"), "omarchy");
    // an app message needs a policy doc, even when relay.toml allows the topic
    f.sign_with("forge", None, |m| m.app = "demo".into());
    let e = f.publish("forge", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::DENIED), "{e:?}");
    // a Ws link without a roster: signed or not, refused
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::UNSIGNED), "{e:?}");
    f.sign_on("atlas", |_| {});
    let e = f.publish("atlas", &request("demo.hi", "omarchy")).await.unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::NOT_IN_ROSTER), "{e:?}");
}

// ------------------------------------------------------------------ fabrics

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_attaches_daemons_under_its_fabric_next_to_the_mac_relay() {
    let net = Net::start(&["atlas", "forge"]).await;
    let mac = Relay::start(Arc::new(net.set.clone()), policy::parse(ALLOW_DEMO).unwrap(), "mac");
    net.wait_attached().await;
    let hub = Relay::start_on_fabric(Arc::new(net.set.clone()), policy::parse(ALLOW_DEMO).unwrap(), "beads-hub", "devboxes");
    // both attachments live side by side: the hub did not take over fabric `default`
    for n in ["atlas", "forge"] {
        let bus = &net.node(n).daemon.bus;
        assert!(wait_for(T, || bus.relay_of("devboxes").is_some()).await, "{n} never filed the hub under devboxes");
        assert!(bus.relay_of("default").is_some(), "{n} lost the Mac relay");
    }
    assert!(wait_for(T, || hub.state().nodes.iter().filter(|s| s.attached).count() == 2).await);
    assert!(mac.state().nodes.iter().all(|s| s.attached), "the Mac relay was replaced: {:?}", mac.state().nodes);
}
