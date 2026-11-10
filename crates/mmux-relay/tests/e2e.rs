//! Integration (bead 17): the `scripts/relay-demo.sh` journey in-process, so
//! `cargo test` covers it without a shell. Three real daemons on temp sockets,
//! the real [`Relay`], real hook processes (the bundles in
//! `plugins/examples/relay-hooks`, which call the real `mmux` CLI) and the
//! real `bus-echo` example plugin (node).
//!
//! ```text
//!   local mmuxd (addressed as mac; bus-echo plugin) ══╗
//!   atlas mmuxd (db + loop hooks, pushed)           ══╬══ Relay("mac", relay.toml below)
//!   forge mmuxd (loop hook, pushed; TCP echo on pg) ══╝
//!
//!   3 forge deploy.done ─► atlas db hook ─► mmux signal notify.migrated --to mac ─► local listener
//!   4 forge db.migrate (request) ─► db hook stdout ─► reply
//!   5 atlas deploy.done ─► forge: no rule ─► PermissionDenied + Denied{allow_hint}
//!   6 relay gone ─► forge durable ─► queued ─► new relay ─► atlas gets it once
//!   7 client ─► atlas:BP ═ PORTFWD ═ relay ═ PORTFWD ═► forge:PG echo, 1 MiB
//!   8 forge echo.hi "x" (request, to mac) ─► bus-echo on local ─► "x"
//!   9 loop hook atlas ⇄ forge ─► relay drops it at hop 5: `dropped: more than 4 hops`
//! ```

mod common;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use common::{config, mmux_bin, tmpdir, wait_for, T};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    error::ErrorCode,
    events::t,
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    Value,
};
use mmux_relay::{policy, Nodes, Relay, RelayConfig, RelayEvent, StaticNodes};
use mmuxd::{server, testclient::TestClient, Daemon};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn repo() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }

/// Hooks run `mmux signal`: put the built `mmux` first on PATH (daemons pass PATH on to hooks).
fn mmux_on_path() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = tmpdir();
        std::os::unix::fs::symlink(mmux_bin(), d.path().join("mmux")).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", d.path().display()));
        d
    });
}

struct Node {
    name: String,
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
}

impl Node {
    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// A daemon; `local` gets the bus-echo plugin, enabled, before it starts (it scans once).
async fn node(name: &str) -> Node {
    let dir = tmpdir();
    let cfg = config(dir.path());
    if name == "local" {
        let (ex, p) = (repo().join("plugins/examples/bus-echo"), dir.path().join("plugins"));
        for f in ["plugin.toml", "dist/main.mjs", "dist/mmux-sdk.mjs"] {
            std::fs::create_dir_all(p.join("bus-echo").join(f).parent().unwrap()).unwrap();
            std::fs::copy(ex.join(f), p.join("bus-echo").join(f)).unwrap();
        }
        std::fs::write(p.join(".state.json"), r#"{"plugins":{"bus-echo":{"enabled":true,"grants":["bus.publish"]}}}"#).unwrap();
    }
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    Node { name: name.into(), _dir: dir, sock, daemon }
}

/// Connect to every node like the app does; local = `local` (alias mac).
async fn connect(nodes: &[Node]) -> (StaticNodes, Vec<HostConn>) {
    let set = StaticNodes::new();
    set.set_local("local");
    let mut conns = Vec::new();
    for n in nodes {
        let c: DynConnector = Arc::new(LocalConnector { socket: Some(n.sock.clone()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts {
            client_name: format!("e2e-{}", n.name),
            bootstrap: None,
            backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)),
            ..Default::default()
        };
        let hc = HostConn::connect(&n.name, c, ui, opts).await.unwrap();
        set.insert(&n.name, hc.clone());
        conns.push(hc);
    }
    (set, conns)
}

/// A free port below the ephemeral range, for a port the code under test binds from config
/// ([`mmux_testkit::free_port`]: never a just-released `:0` port a parallel `connect` can take).
fn free_port() -> u16 { mmux_testkit::free_port() }

/// The demo's relay.toml.
fn relay_toml(pg: u16, bp: u16) -> RelayConfig {
    let hooks = repo().join("plugins/examples/relay-hooks");
    let (db, lp) = (hooks.join("db"), hooks.join("loop"));
    policy::parse(&format!(
        r#"allow = [
  "forge -> atlas topic:deploy.**",
  "forge -> atlas topic:db.*",
  "atlas -> forge port:{pg}",
  "* -> mac topic:notify.*",
  "forge -> mac topic:echo.**",
  "atlas -> forge topic:loop.*",
  "forge -> atlas topic:loop.*",
]

[[bridge]]
id = "pg"
from = "atlas:{bp}"
to = "forge:{pg}"

[push]
atlas = [{db:?}, {lp:?}]
forge = [{lp:?}]
"#
    ))
    .unwrap()
}

fn feed(r: &Relay) -> Vec<RelayEvent> { r.state().feed.into_iter().map(|e| e.event).collect() }

/// Wait until the relay feed has an event matching `f`; returns it.
async fn wait_event(r: &Relay, what: &str, secs: u64, f: impl Fn(&RelayEvent) -> bool) -> RelayEvent {
    let mut found = None;
    wait_for(Duration::from_secs(secs), || {
        found = feed(r).into_iter().find(|e| f(e));
        found.is_some()
    })
    .await;
    found.unwrap_or_else(|| panic!("relay never reported {what}; feed: {:#?}", feed(r)))
}

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

/// `key` of a msgpack map.
fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_map()?.iter().find(|(k, _)| k.as_str() == Some(key)).map(|(_, v)| v)
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str { get(v, key).and_then(Value::as_str).unwrap_or("") }

fn msg(topic: &str, to: &str, data: Value) -> BusPublishParams { BusPublishParams { topic: topic.into(), to: Some(to.into()), data, ..Default::default() } }
fn request(topic: &str, to: &str, data: Value) -> BusPublishParams { BusPublishParams { kind: BusKind::Request, timeout_ms: 15_000, ..msg(topic, to, data) } }
fn map(kv: &[(&str, &str)]) -> Value { Value::Map(kv.iter().map(|(k, v)| (Value::from(*k), Value::from(*v))).collect()) }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_demo_journey_in_process() {
    let t0 = std::time::Instant::now();
    let step = |n: u32, what: &str| eprintln!("e2e {:>5.1}s step {n}: {what}", t0.elapsed().as_secs_f32());
    mmux_on_path();
    let nodes = vec![node("local").await, node("atlas").await, node("forge").await];
    let by = |n: &str| nodes.iter().find(|x| x.name == n).unwrap();
    let (local, atlas, forge) = (by("local"), by("atlas"), by("forge"));

    // 1. relay.toml; every node attaches
    step(1, "relay.toml");
    let (pg, bp) = (free_port(), free_port());
    let (set, conns) = connect(&nodes).await;
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, relay_toml(pg, bp), "mac");
    for n in &nodes {
        assert!(wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == n.name).await, "{} never attached", n.name);
    }

    // 2. push: db + loop on atlas, loop on forge
    step(2, "push");
    for (n, h) in [("atlas", "db"), ("atlas", "loop"), ("forge", "loop")] {
        wait_event(&relay, &format!("pushed {h} -> {n}"), 20, |e| matches!(e, RelayEvent::Pushed { node, name, .. } if node == n && name == h)).await;
    }
    assert!(!feed(&relay).iter().any(|e| matches!(e, RelayEvent::PushFailed { .. })), "{:#?}", feed(&relay));

    // 3. forge deploy.done → atlas db hook → notify.migrated on the Mac
    step(3, "signal → hook → Mac");
    let mut on_mac = local.client().await;
    on_mac.ok::<m::BusListen>(&BusListenParams { patterns: vec!["notify.*".into()] }).await;
    let mut f = forge.client().await;
    f.ok::<m::BusPublish>(&msg("deploy.done", "atlas", map(&[("sha", "abc")]))).await;
    assert!(on_mac.wait_until(Duration::from_secs(60), |c| !inbound(c).is_empty()).await, "the Mac never got notify.*; feed {:#?}", feed(&relay));
    let n = &inbound(&on_mac)[0];
    let deploy = get(&n.data, "deploy").cloned().unwrap_or(Value::Nil);
    assert_eq!((n.topic.as_str(), n.from.as_str(), s(&n.data, "node"), s(&deploy, "sha")), ("notify.migrated", "atlas", "atlas", "abc"), "{n:?}");

    // 4. forge db.migrate (request) → the hook's JSON reply
    step(4, "request");
    let r = f.ok::<m::BusPublish>(&request("db.migrate", "atlas", map(&[]))).await;
    let reply = r.reply.expect("a reply");
    assert_eq!((get(&reply, "migrated").and_then(Value::as_bool), s(&reply, "node"), s(&reply, "asked_by")), (Some(true), "atlas", "forge"), "{reply:?}");

    // 5. denied: atlas → forge deploy.done has no rule
    step(5, "denied");
    let mut a = atlas.client().await;
    let e = a.call::<m::BusPublish>(&request("deploy.done", "forge", map(&[("sha", "nope")]))).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    let d = wait_event(&relay, "denied atlas -> forge", 5, |e| matches!(e, RelayEvent::Denied { from, to, .. } if from == "atlas" && to == "forge")).await;
    let RelayEvent::Denied { what, allow_hint, .. } = d else { unreachable!() };
    assert_eq!((what.as_str(), allow_hint.as_str()), ("topic:deploy.done", "mmux relay allow 'atlas -> forge topic:deploy.done'"));

    // 6. durable: relay gone → queued at forge; a new relay → atlas gets it exactly once
    step(6, "durable");
    relay.stop().await;
    for c in &conns {
        c.close();
    }
    assert!(wait_for(T, || nodes.iter().all(|n| n.daemon.bus.relay_conn().is_none())).await, "daemons still see a relay");
    let mut on_atlas = atlas.client().await;
    on_atlas.ok::<m::BusListen>(&BusListenParams { patterns: vec!["deploy.*".into()] }).await;
    let mut f = forge.client().await;
    let q = f.ok::<m::BusPublish>(&BusPublishParams { durable: true, ..msg("deploy.done", "atlas", map(&[("sha", "durable-1")])) }).await;
    assert!(q.queued, "relay down: the durable signal must be queued");
    let (set, _conns) = connect(&nodes).await;
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, relay_toml(pg, bp), "mac");
    // if forge redelivers before atlas attaches, the relay first reports `atlas is not connected` and
    // parks the message; atlas gets it on attach
    let ev = wait_event(&relay, "the durable message routed", 30, |e| matches!(e, RelayEvent::Routed { id, ok: true, .. } if *id == q.id)).await;
    assert!(matches!(ev, RelayEvent::Routed { ok: true, .. }), "{ev:?}");
    on_atlas.wait_until(Duration::from_secs(3), |_| false).await; // a second delivery would land here
    let got: Vec<BusMsg> = inbound(&on_atlas).into_iter().filter(|m| m.id == q.id).collect();
    assert_eq!(got.len(), 1, "delivered {} times", got.len());
    assert_eq!((got[0].from.as_str(), s(&got[0].data, "sha")), ("forge", "durable-1"));

    // 7. bridge: client → atlas:bp → forge:pg echo, 1 MiB round trip
    step(7, "bridge");
    let echo = tokio::net::TcpListener::bind(("127.0.0.1", pg)).await.unwrap();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = c.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    wait_event(&relay, "bridge pg up", 20, |e| matches!(e, RelayEvent::BridgeUp { id } if id == "pg")).await;
    let data: Vec<u8> = (0..1u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", bp)).await.unwrap();
    let (mut r, mut w) = c.split();
    let mut back = vec![0u8; data.len()];
    let (wr, rd) = tokio::time::timeout(T, async { tokio::join!(w.write_all(&data), r.read_exact(&mut back)) }).await.expect("1 MiB round trip timed out");
    wr.unwrap();
    rd.unwrap();
    assert!(back == data, "the bytes that came back differ");
    let races: Vec<RelayEvent> = feed(&relay).into_iter().filter(|e| matches!(e, RelayEvent::BridgeDown { reason, .. } if reason.contains("Address already in use"))).collect();
    assert!(races.is_empty(), "spurious bridge_down (listen race): {races:?}");

    // 8. plugin: bus-echo on the Mac serves echo.**
    step(8, "plugin");
    let mut out = None;
    for _ in 0..3 {
        // the first request starts node; give it another chance
        match f.call::<m::BusPublish>(&request("echo.hi", "mac", Value::from("x"))).await.unwrap() {
            Ok(r) => {
                out = r.reply;
                break;
            }
            Err(e) => eprintln!("echo.hi: {e:?}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(out, Some(Value::from("x")));

    // 9. hop limit: the loop hook (atlas ⇄ forge) dies
    step(9, "hop limit");
    f.ok::<m::BusPublish>(&msg("loop.ping", "atlas", map(&[]))).await;
    let loops = |r: &Relay| -> Vec<(String, String, bool, Option<String>)> {
        feed(r)
            .into_iter()
            .filter_map(|e| match e {
                RelayEvent::Routed { topic, from, to, ok, error, .. } if topic == "loop.ping" => Some((from, to, ok, error)),
                _ => None,
            })
            .collect()
    };
    let drop = wait_event(&relay, "a dropped loop.ping", 90, |e| matches!(e, RelayEvent::Routed { topic, ok: false, .. } if topic == "loop.ping")).await;
    let RelayEvent::Routed { error, from, .. } = drop else { unreachable!() };
    assert_eq!((from.as_str(), error.as_deref()), ("forge", Some("dropped: more than 4 hops")));
    tokio::time::sleep(Duration::from_secs(3)).await;
    let hops: Vec<String> = loops(&relay).into_iter().map(|(f, t, ok, _)| format!("{f}->{t} {ok}")).collect();
    assert_eq!(hops, ["forge->atlas true", "atlas->forge true", "forge->atlas true", "atlas->forge true", "forge->atlas false"], "nothing runs after the drop");
    relay.stop().await;
}
