//! f01: the fleet crate's seams compile and the real parts work: every type
//! round-trips (msgpack named + JSON, canonical bytes), `resolve()` puts the
//! own node first, the `DocStore` stores without verifying (f04 adds that),
//! and every stub answers "not implemented" instead of panicking.
//!
//! Also the JSON round trip of `mmux_proto::fleet` types (mmux-proto has no
//! serde_json dev-dependency).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Debug,
};

use mmux_fleet::{
    consent, keys, manifest, msgsig, network, placement, route, seal, selector, signed, talk, AppManifest, AppPlacement, AuthDecl, AuthKind, CommandDecl, ConfigField, ConfigType, Consent,
    ConsentPlan, Decision, Diag, DocKind, DocStore, DriverDecl, End, FabricDecl, Failover, FleetError, FleetKey, FleetPolicy, FleetRule, GatewayDecl, Grant, Health, HubDecl, HubTls, Limits,
    LinkDecl, Machine, MachineConsent, MachineKey, MachineNet, MsgCtx, Need, NetworkConfig, NetworkNeeds, NextHop, PanelDecl, Place, Placement, PlanWarning, PublicKey, Restart, Role,
    RolePlacement, Roster, Runtime, SecretDecl, Selector, Service, SignedDoc, StatusDecl, Topology, UiDecl,
};
use mmux_proto::fleet as wire;
use serde::{de::DeserializeOwned, Serialize};

fn rt<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: T) {
    let bytes = rmp_serde::to_vec_named(&v).unwrap();
    let back: T = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(back, v, "msgpack");
    assert_eq!(rmp_serde::to_vec_named(&back).unwrap(), bytes, "canonical msgpack");
    let json = serde_json::to_string(&v).unwrap();
    assert_eq!(serde_json::from_str::<T>(&json).unwrap(), v, "json: {json}");
}

fn set(xs: &[&str]) -> BTreeSet<String> { xs.iter().map(|s| (*s).to_owned()).collect() }

fn placement() -> Placement {
    let mut roles = BTreeMap::new();
    roles.insert("server".to_owned(), RolePlacement { nodes: vec!["atlas".into()], epoch: 1, committed: true });
    roles.insert("worker".to_owned(), RolePlacement { nodes: vec!["forge".into(), "omarchy".into(), "mac-studio".into()], epoch: 0, committed: true });
    roles.insert("fenced".to_owned(), RolePlacement { nodes: vec!["atlas".into()], epoch: 2, committed: false });
    let app = AppPlacement { bundle: "3f2a91c0".into(), bundle_by_node: [("forge".to_owned(), "aaaa0000".to_owned())].into(), roles };
    Placement { frozen_ms: 0, apps: [("beads-fleet".to_owned(), app)].into() }
}

fn manifest() -> AppManifest {
    let server = Role {
        place: Place { count: Some(1), prefer: vec!["label:always-on".into()], ..Default::default() },
        service: Service { exec: vec!["bd".into(), "serve".into()], restart: Restart::Always, health: Health::Req("beads.ping".into()), ..Default::default() },
        serve: vec!["beads.claim".into(), "beads.done".into(), "beads.list".into()],
        queue: Some("work".into()),
        ..Default::default()
    };
    let worker = Role {
        place: Place { every: true, where_: vec!["label:agents".into(), "!role:server".into()], ..Default::default() },
        service: Service {
            exec: vec!["node".into(), "worker.mjs".into()],
            restart: Restart::OnFailure,
            env: [("A".to_owned(), "1".to_owned())].into(),
            limits: Limits { memory_mb: Some(512), cpu_secs: None, nofile: Some(1024) },
            runtime: Runtime::Process,
            ..Default::default()
        },
        grants: vec![Grant::PaneSpawn, Grant::AgentsRead, Grant::Secrets("DB_TOKEN".into())],
        exposes: [("ui".to_owned(), 8080)].into(),
        streams: vec!["logs".into()],
        failover: Some(Failover::App),
        failover_after: Some("90s".into()),
        ..Default::default()
    };
    AppManifest {
        name: "beads-fleet".into(),
        version: "0.1.0".into(),
        description: Some("beads across machines".into()),
        roles: [("server".to_owned(), server), ("worker".to_owned(), worker)].into(),
        talk: [("worker -> server".to_owned(), vec!["topic:beads.*".to_owned()])].into(),
        network: NetworkNeeds { needs: vec![Need::Request, Need::Durable, Need::Stream] },
        ui: UiDecl {
            panel: vec![PanelDecl { id: "board".into(), kind: "web".into(), entry: Some("ui/index.html".into()), where_: Some("inspector".into()), title: None }],
            status: Some(StatusDecl { command: "beads.summary".into(), role: None, every: Some("10s".into()) }),
            commands: vec![CommandDecl { title: "Import".into(), topic: "beads.import".into(), role: Some("server".into()) }],
            badges: Some("beads.badge".into()),
            notifications: vec!["beads.done".into()],
        },
        config: [(
            "max_agents".to_owned(),
            ConfigField { ty: ConfigType::Int, default: Some(serde_json::json!(2)), per_machine: true, min: Some(1.0), max: Some(8.0), ..Default::default() },
        )]
        .into(),
        secrets: vec![SecretDecl { name: "DB_TOKEN".into(), roles: vec!["server".into()], persist: false }],
        driver: vec![DriverDecl { name: "corp-proxy".into(), exec: vec!["node".into(), "driver.mjs".into()], sha256: "ab".repeat(32) }],
    }
}

fn network() -> NetworkConfig {
    NetworkConfig {
        fabric: vec![
            FabricDecl {
                name: "devboxes".into(),
                machines: vec!["label:devbox".into()],
                link: "ws".into(),
                hub: "wss://mmux-hub.dev.internal/bus".into(),
                auth: AuthDecl { kind: AuthKind::Token, env: Some("DEVBOX_IDENTITY_TOKEN".into()), file: None },
                heartbeat: Some("15s".into()),
                resume: Some(true),
                hub_pin: None,
                proxy: Some("env".into()),
            },
            FabricDecl { name: "home".into(), machines: vec!["omarchy".into()], link: "relay-mac".into(), hub: "mac".into(), ..Default::default() },
        ],
        hub: vec![
            HubDecl { fabric: "devboxes".into(), on: "beads-hub".into(), listen: "wss://0.0.0.0:8443/bus".into(), tls: HubTls::default() },
            HubDecl { fabric: "x".into(), on: "y".into(), listen: "wss://0.0.0.0:1/bus".into(), tls: HubTls::Files { cert: "c.pem".into(), key: "k.pem".into() } },
        ],
        gateway: vec![GatewayDecl { on: "mac".into(), fabrics: vec!["home".into(), "devboxes".into()] }],
        link: vec![LinkDecl { name: "tailscale".into(), driver: "ws".into(), url: "wss://beads-hub.ts.net:8443/bus".into(), fabric: "devboxes".into() }],
        driver: vec![DriverDecl { name: "corp-proxy".into(), exec: vec!["node".into()], sha256: "cd".repeat(32) }],
        machines: [("omarchy".to_owned(), MachineNet { links: vec!["tailscale".into(), "relay-mac".into()] })].into(),
    }
}

fn roster() -> Roster {
    let m = |labels: &[&str], control: bool| Machine { sign_pub: "AAAA".into(), labels: set(labels), control, hub: false, enrolled_ms: 1 };
    Roster { fleet: "FFFF".into(), machines: [("atlas".to_owned(), m(&["always-on"], false)), ("mac".to_owned(), m(&[], true)), ("forge".to_owned(), m(&["agents"], false))].into() }
}

#[test]
fn every_type_round_trips_msgpack_and_json() {
    rt(manifest());
    rt(AppManifest::default());
    rt(network());
    rt(NetworkConfig::default());
    rt(placement());
    rt(Placement::default());
    rt(roster());
    let consent = Consent {
        app: "beads-fleet".into(),
        version: "0.1.0".into(),
        grants: [("forge".to_owned(), [Grant::PaneSpawn, Grant::Secrets("DB_TOKEN".into())].into())].into(),
        revoked: [("forge".to_owned(), Grant::PaneWrite)].into(),
        drivers: set(&["abcd"]),
    };
    rt(consent.clone());
    let rule = FleetRule { app: Some("beads-fleet".into()), from: End::Role { app: "beads-fleet".into(), role: "worker".into() }, to: End::Mac, caps: vec!["beads.*".into()], text: "t".into() };
    rt(FleetPolicy { rules: vec![rule, FleetRule { from: End::Node("atlas".into()), ..Default::default() }], consent: [("beads-fleet".to_owned(), consent)].into() });
    rt(ConsentPlan {
        app: "a".into(),
        version: "1".into(),
        machines: [(
            "forge".to_owned(),
            MachineConsent { roles: vec!["worker".into()], grants: [Grant::Net].into(), talk: vec!["worker -> server".into()], drivers: [("d".to_owned(), "ab".to_owned())].into(), secrets: vec![] },
        )]
        .into(),
        warnings: vec![PlanWarning { node: Some("old".into()), reason: wire::reason::OLD_DAEMON.into(), text: "no apps cap".into() }],
        added: vec!["forge: pane.write".into()],
        removed: vec![],
        needs_prompt: true,
    });
    rt(MsgCtx { app: "a".into(), from: "forge".into(), to: "atlas".into(), topic: "beads.claim".into() });
    rt(Decision { allow: false, rule: None, reason: "denied".into(), hint: Some("talk".into()) });
    rt(NextHop { fabric: "home".into(), via_gateway: Some("mac".into()) });
    rt(Diag::new(3, 7, "unknown key `grnats`"));
    rt(seal::Sealed { epk: "e".into(), nonce: "n".into(), ct: "c".into() });
    rt(PublicKey("AAAA".into()));
    for k in DocKind::ALL {
        rt(k);
        assert_eq!(k.as_str().parse::<DocKind>().unwrap(), k);
    }
    let doc = SignedDoc { kind: DocKind::Placement, version: 3, issued_ms: 9, body: vec![0x80, 1, 255], signer: "sha256:00".into(), sig: "ed25519:AA".into() };
    rt(doc.clone());
    // SignedDoc's wire form is SignedDocWire
    let w: wire::SignedDocWire = rmp_serde::from_slice(&rmp_serde::to_vec_named(&doc).unwrap()).unwrap();
    assert_eq!((w.kind.as_str(), w.version, w.body.as_slice()), ("placement", 3, &[0x80, 1, 255][..]));
    assert!(rmp_serde::from_slice::<SignedDoc>(&rmp_serde::to_vec_named(&wire::SignedDocWire { kind: "bogus".into(), ..Default::default() }).unwrap()).is_err());
}

#[test]
fn proto_fleet_types_round_trip_json() {
    use wire::*;
    rt(MachineIdentity { node: "atlas".into(), sign_pub: "A".into(), fingerprint: "sha256:00".into(), version: "0.1.0".into(), caps: vec!["fleet".into()], fleet: None });
    rt(FleetEnrollParams { node: "atlas".into(), fleet_pub: "F".into() });
    rt(SignedDocWire { kind: "roster".into(), version: 1, issued_ms: 2, body: vec![0, 1, 255], signer: "s".into(), sig: "g".into() });
    rt(FleetPushResult { docs: vec![DocPushOutcome { kind: "roster".into(), version: 1, changed: true, error: Some("stale_placement".into()) }] });
    rt(FleetDocsResult { fleet: Some("fp".into()), docs: vec![DocVersion { kind: "policy".into(), version: 1, issued_ms: 2, sha: "ab".into() }] });
    rt(Facts { os: "macos".into(), arch: "arm64".into(), cpus: 10, mem_bytes: 1, disk_free_bytes: 2, gpu: vec![], power: Power::Battery, tailscale: None, mmuxd: "x".into(), caps: vec![] });
    rt(InstanceStatus { app: "a".into(), state: InstanceState::Failed, last_exit: Some(-1), reason: Some("crash_loop".into()), ..Default::default() });
    rt(AppLogsResult { lines: vec![LogLine { seq: 1, t_ms: 2, stream: LogStream::Err, text: "boom".into() }], next_seq: 1, truncated: false });
    rt(BundleCommitParams { app: "a".into(), version: "1".into(), files: vec![BundleEntry { path: "p".into(), mode: 0o755, size: 3, chunks: vec!["c".into()] }], tree: "t".into() });
    rt(BundlePutParams { sha: "s".into(), bytes: vec![9, 0, 255] });
    rt(BundleInfo { app: "a".into(), version: "1".into(), tree: "t".into(), active: true, files: 1, bytes: 3, committed_ms: 4 });
    rt(AppUiRequestParams { app: "a".into(), role: "server".into(), topic: "x.y".into(), data: mmux_proto::Value::from("d"), timeout_ms: 1, key: String::new() });
    rt(BusForwardParams { msg: mmux_proto::relay::BusMsg { id: "i".into(), app: "a".into(), route: vec!["hub".into()], pv: 2, ..Default::default() }, fabric: "f".into() });
    rt(NetStatus { node: "n".into(), fabrics: vec![FabricStatus { fabric: "home".into(), rtt_ms: Some(3), ..Default::default() }], queued: 1, network_version: 2 });
    rt(NetPath { hops: vec![PathHop { node: "a".into(), via: "ws".into(), fabric: "f".into() }], text: "a ─ws→ b".into(), ms: None });
    // forward compat: a state from a newer daemon decodes as Unknown
    assert_eq!(serde_json::from_str::<InstanceState>("\"hibernating\"").unwrap(), InstanceState::Unknown);
    assert_eq!(serde_json::from_str::<Power>("\"solar\"").unwrap(), Power::Unknown);
}

#[test]
fn grants_needs_health_parse_and_print() {
    for g in Grant::SIMPLE.iter().cloned().chain([Grant::Secrets("DB_TOKEN".into())]) {
        assert_eq!(g.to_string().parse::<Grant>().unwrap(), g);
        rt(g);
    }
    assert_eq!(Grant::SIMPLE.iter().map(|g| g.as_str().into_owned()).collect::<Vec<_>>(), [
        "pane.spawn",
        "pane.read",
        "pane.write",
        "agents.read",
        "fs.read",
        "net",
        "kv",
        "queue",
        "stream"
    ]);
    for bad in ["pane.spwan", "secrets:", "secrets:a b", "", "PANE.SPAWN"] {
        assert!(bad.parse::<Grant>().is_err(), "{bad}");
    }
    assert!(serde_json::from_str::<Grant>("\"root\"").is_err());
    for (s, h) in [
        ("none", Health::None),
        ("push", Health::Push),
        ("req:beads.ping", Health::Req("beads.ping".into())),
        ("tcp:8080", Health::Tcp(8080)),
        ("exec:./check --quick", Health::Exec(vec!["./check".into(), "--quick".into()])),
    ] {
        assert_eq!(s.parse::<Health>().unwrap(), h);
        assert_eq!(h.to_string(), s);
        rt(h);
    }
    for bad in ["req:", "tcp:http", "exec:", "ping", ""] {
        assert!(bad.parse::<Health>().is_err(), "{bad}");
    }
    assert_eq!(serde_json::from_str::<Need>("\"durable\"").unwrap(), Need::Durable);
    let sel = Selector::Not(Box::new(Selector::Role("server".into())));
    assert_eq!(sel.to_string(), "!role:server");
    assert_eq!(Selector::MemAtLeastGib(16).to_string(), "mem>=16");
}

#[test]
fn failover_defaults_follow_planner_8() {
    let m = manifest();
    assert_eq!(m.roles["server"].effective_failover(), Failover::None, "queue host → none");
    assert_eq!(m.roles["worker"].effective_failover(), Failover::App, "explicit wins");
    assert_eq!(Role::default().effective_failover(), Failover::Control, "stateless → control");
    assert_eq!(Role { kv: true, ..Default::default() }.effective_failover(), Failover::None);
    assert!(RolePlacement::default().committed, "committed defaults to true");
    let p: RolePlacement = rmp_serde::from_slice(&rmp_serde::to_vec_named(&serde_json::json!({"nodes": ["a"]})).unwrap()).unwrap();
    assert!(p.committed, "absent committed decodes as true");
    assert_eq!(placement().apps["beads-fleet"].bundle_for("forge"), "aaaa0000");
    assert_eq!(placement().apps["beads-fleet"].bundle_for("atlas"), "3f2a91c0");
}

#[test]
fn resolve_puts_own_node_first() {
    let p = placement();
    assert_eq!(placement::resolve(&p, "beads-fleet", "worker", "omarchy"), ["omarchy", "forge", "mac-studio"]);
    assert_eq!(placement::resolve(&p, "beads-fleet", "worker", "mac-studio"), ["mac-studio", "forge", "omarchy"]);
    assert_eq!(placement::resolve(&p, "beads-fleet", "worker", "atlas"), ["forge", "omarchy", "mac-studio"], "not a holder → placement order");
    assert_eq!(placement::resolve(&p, "beads-fleet", "server", "forge"), ["atlas"]);
    assert!(placement::resolve(&p, "beads-fleet", "fenced", "atlas").is_empty(), "uncommitted roles route nowhere");
    assert!(placement::resolve(&p, "beads-fleet", "nope", "atlas").is_empty());
    assert!(placement::resolve(&p, "other", "server", "atlas").is_empty());
    assert_eq!(placement::resolve_checked(&p, "beads-fleet", "nope", "x"), Err(wire::reason::NO_INSTANCE));
}

#[test]
fn doc_store_stores_without_verifying_and_refuses_rollback() {
    let dir = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let key = PublicKey("FFFF".into());
    let p = placement();
    {
        let store = DocStore::open(dir.path()).unwrap();
        assert!(store.get(DocKind::Placement).is_none());
        let v2 = signed::unsigned_doc(DocKind::Placement, 2, &p, 100).unwrap();
        let a = store.accept(&v2, &key).unwrap();
        assert_eq!((a.version, a.changed), (2, true));
        assert!(!store.accept(&v2, &key).unwrap().changed, "same version + body is idempotent");
        let v1 = signed::unsigned_doc(DocKind::Placement, 1, &p, 100).unwrap();
        assert!(matches!(store.accept(&v1, &key), Err(FleetError::Stale { have: 2, got: 1 })));
        let other = signed::unsigned_doc(DocKind::Placement, 2, &Placement::default(), 100).unwrap();
        assert!(matches!(store.accept(&other, &key), Err(FleetError::Stale { .. })), "same version, different body");
        let r = signed::unsigned_doc(DocKind::Roster, 1, &roster(), 100).unwrap();
        store.accept(&r, &key).unwrap();
        assert_eq!(store.versions(), [(DocKind::Roster, 1), (DocKind::Placement, 2)].into());
        store.pin(&key).unwrap();
        assert!(matches!(store.pin(&PublicKey("EEEE".into())), Err(FleetError::FleetMismatch)));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("placement.signed")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    std::fs::write(dir.path().join("roster.signed"), b"garbage").unwrap();
    let store = DocStore::open(dir.path()).unwrap();
    let (v, got): (u64, Placement) = store.current(DocKind::Placement).unwrap();
    assert_eq!((v, got), (2, p), "survives reopen");
    assert!(store.get(DocKind::Roster).is_none(), "corrupt file ignored");
}

#[test]
fn stubs_answer_without_panicking() {
    // manifest (f03): the serde parse is real
    let m = AppManifest::parse("name = \"echo\"\nversion = \"1\"\n[roles.server]\nplace = { count = 1, where = [\"node:atlas\"] }\nserve = [\"echo.*\"]\n").unwrap();
    assert_eq!(m.roles["server"].place.where_, ["node:atlas"]);
    let e = AppManifest::parse("name = \"echo\"\n[roles.server]\nplace = 7\n").unwrap_err();
    assert_eq!((e[0].line, e[0].col > 0), (3, true), "{e:?}");
    assert!(m.validate().is_ok());
    let one = AppManifest::parse("[ui]\npanel = { id = \"board\", kind = \"web\", entry = \"ui/index.html\", where = \"inspector\" }\n").unwrap();
    assert_eq!(one.ui.panel.len(), 1);
    assert_eq!(one.ui.panel[0].where_.as_deref(), Some("inspector"));
    let many = AppManifest::parse("[[ui.panel]]\nid = \"a\"\n[[ui.panel]]\nid = \"b\"\n").unwrap();
    assert_eq!(many.ui.panel.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert!(manifest::valid_name("beads-fleet") && !manifest::valid_name("Beads") && !manifest::valid_name("1x"));
    // keys / msgsig (f04)
    assert!(matches!(MachineKey::generate(), Err(FleetError::NotImplemented("f04"))));
    assert!(matches!(FleetKey::load_or_create(std::path::Path::new("/nonexistent/fleet.key")), Err(FleetError::NotImplemented(_))));
    assert!(PublicKey("AAAA".into()).verify(b"m", "ed25519:x").is_err());
    assert!(keys::fingerprint(b"x").starts_with("sha256:") && keys::fingerprint(b"x").len() == 7 + 32);
    let msg = mmux_proto::relay::BusMsg::default();
    assert_eq!(msgsig::verify_msg(&msg, &roster()), Err(wire::reason::UNSIGNED), "fails closed");
    assert!(signed::verify_doc::<Placement>(&signed::unsigned_doc(DocKind::Placement, 1, &placement(), 0).unwrap(), &PublicKey::default()).is_err());
    // roster (f04 helpers)
    let r = roster();
    assert_eq!(r.controls(), ["mac"]);
    assert_eq!(r.key_of("atlas"), Some(PublicKey("AAAA".into())));
    assert!(r.without_machine("atlas").machine("atlas").is_none());
    // network / route (f05)
    let cfg = network::parse("[[fabric]]\nname = \"home\"\nlink = \"relay-mac\"\nhub = \"mac\"\nmachines = [\"omarchy\"]\n").unwrap();
    assert_eq!(cfg.fabric[0].hub, "mac");
    let topo = Topology::build(&cfg, &r);
    assert_eq!(topo.config(), &cfg);
    assert!(topo.path("omarchy", "atlas").is_err());
    let mut table = route::RouteTable::build(&topo, &placement(), "omarchy");
    table.reachable_fabrics(&set(&["home"]));
    assert_eq!(route::next(&table, "role:beads-fleet/server", "beads-fleet"), Err(wire::reason::NO_ROUTE));
    assert_eq!(network::format_path(&[], None), "");
    // placement / selector (f06)
    let manifests = BTreeMap::new();
    let facts = BTreeMap::new();
    let none = BTreeSet::new();
    let down = BTreeMap::new();
    let input = placement::SolveInput { manifests: &manifests, roster: &r, facts: &facts, topology: &topo, current: None, reachable: &none, down_since: &down, now_ms: 0 };
    assert!(placement::solve(&input).is_err());
    assert!(!placement::failover_due(&RolePlacement::default(), Some(0), 1_000_000, placement::DEFAULT_FAILOVER_AFTER_MS, Failover::Control));
    assert!(placement::need_supported(Need::Stream, "ws"));
    assert!(Selector::parse("label:x").is_err());
    assert!(!selector::matches(&Selector::Gpu, &selector::Candidate::default()));
    // talk / consent (f07)
    assert!(talk::compile_talk(&manifest()).is_empty());
    assert!(talk::builtin_rules(true).is_empty());
    assert!(!FleetPolicy::default().allows(&MsgCtx::default(), &placement(), &r).allow, "denies until f07");
    let c = Consent {
        grants: [("forge".to_owned(), [Grant::PaneSpawn, Grant::PaneWrite].into())].into(),
        revoked: [("forge".to_owned(), Grant::PaneWrite)].into(),
        ..Default::default()
    };
    assert_eq!(consent::grants_for(&c, "forge"), [Grant::PaneSpawn].into(), "revoked grants are out");
    assert!(consent::grants_for(&c, "atlas").is_empty());
    let plan = consent::plan(&manifest(), &placement().apps["beads-fleet"], &r, None);
    assert_eq!(plan.app, "beads-fleet");
    let _ = consent::approve(&plan, &[]);
    // seal (f26)
    assert!(matches!(seal::EphemeralOpenKey::new(), Err(FleetError::NotImplemented("f26"))));
    assert!(seal::seal("epk", b"a/b/c", b"v").is_err());
    // diagnostics
    let d = Diag::at("a = 1\nbé = x\n", 10, "bad");
    assert_eq!((d.line, d.col), (2, 4));
    assert_eq!(d.to_string(), "2:4: bad");
    assert_eq!(FleetError::Stale { have: 2, got: 1 }.reason(), Some(wire::reason::STALE_PLACEMENT));
}
