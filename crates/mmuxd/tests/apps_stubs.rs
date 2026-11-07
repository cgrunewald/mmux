//! f01b daemon seams (harness/apps/CONTRACTS.md §6, §7, §9, §14): the fleet
//! caps, the method routing, `[apps] enabled = false`, role targets on the
//! bus, and the minimal-real fleet docs, supervisor and app socket.
//!
//! ```text
//!  TestClient ── mmuxd (in-process) ── apps_call ─► fleetdocs / supervisor / bundles / net
//!  SDK client ── app socket ─► Bus::publish_app ─► local dispatch ─► AppSink ─► SDK serve loop
//! ```

mod common;

use std::{sync::Arc, time::Duration};

use common::{start, start_with, Env, T};
use mmux_fleet::{AppPlacement, DocKind, FleetKey, Placement, RolePlacement, Service};
use mmux_proto::{
    error::ErrorCode,
    fleet::{self, m as fm, reason, AppLogsParams, AppStatusParams, AppTargetParams, FleetEnrollParams, FleetGetParams, FleetPushParams, InstanceState},
    handshake::caps,
    methods::{m, Empty},
    relay::{BusKind, BusPublishParams, RelayAttachParams},
    Value,
};
use mmuxd::{
    apps::{
        appsock::{AppIdent, AppSocket},
        supervisor::InstanceSpec,
    },
    testclient::TestClient,
};
use serde_json::json;

const FLEET_CAPS: [&str; 4] = [caps::FLEET, caps::APPS, caps::BUNDLES2, caps::NET];

async fn raw(env: &Env) -> (TestClient, Vec<String>) {
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    let w = c.hello().await.unwrap();
    (c, w.caps)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn advertises_fleet_caps_identity_and_empty_status() {
    let env = start().await;
    let (mut c, caps) = raw(&env).await;
    for cap in FLEET_CAPS {
        assert!(caps.iter().any(|c| c == cap), "welcome caps {caps:?} lack {cap}");
    }
    let id = c.ok::<fm::FleetIdentity>(&Empty {}).await;
    assert_eq!(id.version, mmuxd::VERSION);
    assert!(id.caps.iter().any(|c| c == caps::FLEET));
    assert!(id.sign_pub.is_empty() && id.fleet.is_none(), "not enrolled: {id:?}");
    let st = c.ok::<fm::AppStatus>(&AppStatusParams::default()).await;
    assert!(st.instances.is_empty());
    // every routed fleet method answers (a stub may fail, but never as an unknown method)
    let ns = c.ok::<fm::NetStatus>(&Empty {}).await;
    assert!(ns.fabrics.is_empty());
    let facts = c.ok::<fm::FleetFacts>(&Empty {}).await;
    assert!(!facts.os.is_empty() && facts.cpus > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apps_disabled_refuses_like_an_old_daemon() {
    let env = start_with(|c| c.daemon.apps.enabled = false).await;
    let (mut c, caps) = raw(&env).await;
    assert!(!caps.iter().any(|c| FLEET_CAPS.contains(&c.as_str())), "caps {caps:?}");
    for e in [c.call::<fm::AppStatus>(&AppStatusParams::default()).await.unwrap().unwrap_err(), c.call::<fm::FleetIdentity>(&Empty {}).await.unwrap().unwrap_err()] {
        assert_eq!(e.code, ErrorCode::UnknownMethod, "{e:?}");
        assert_eq!(fleet::reason_of(&e), Some(reason::OLD_DAEMON), "{e:?}");
    }
    // a method that is not a fleet method stays a plain unknown method
    let e = c.call_raw("nope.nothing", Value::Map(vec![])).await.unwrap().unwrap_err();
    assert_eq!((e.code, fleet::reason_of(&e)), (ErrorCode::UnknownMethod, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_target_passes_validation_and_needs_a_relay() {
    let env = start().await;
    let mut c = env.client().await;
    let req = |to: &str| BusPublishParams { topic: "x.ping".into(), kind: BusKind::Request, to: Some(to.into()), timeout_ms: 2_000, ..Default::default() };
    let e = c.call::<m::BusPublish>(&req("role:x/y")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::RelayDown, "validation passed, no relay: {e:?}");
    let e = c.call::<m::BusPublish>(&req("role:x")).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "malformed role target: {e:?}");
    let e = c.call::<m::BusPublish>(&BusPublishParams { key: "bad key!".into(), ..req("role:x/y") }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "bad idempotency key: {e:?}");
    // bus.forward is real (f17): only an attached relay may forward
    let e = c.call::<fm::BusForward>(&fleet::BusForwardParams::default()).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "non-relay forward: {e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fleet_push_docs_get_round_trip() {
    let env = start().await;
    let mut c = env.client().await;
    assert!(!env.dir.path().join("state/fleet").exists(), "nothing created before the first enroll / push");
    let mut p = Placement::default();
    p.apps.insert("demo".into(), AppPlacement { roles: [("server".to_owned(), RolePlacement { nodes: vec!["beta".into()], ..Default::default() })].into(), ..Default::default() });
    let fk = FleetKey::generate().unwrap();
    let doc = mmux_fleet::signed::sign_doc(DocKind::Placement, 1, &p, &fk, 1).unwrap();
    // not enrolled: refused per doc
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![doc.clone().into()] }).await;
    assert!(!r.docs[0].changed && r.docs[0].error.is_some(), "{r:?}");
    let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: "n1".into(), fleet_pub: fk.public().0.clone() }).await;
    assert_eq!(id.fleet, Some(fk.public().fingerprint()));
    let other = FleetKey::generate().unwrap();
    let e = c.call::<fm::FleetEnroll>(&FleetEnrollParams { node: "n1".into(), fleet_pub: other.public().0.clone() }).await.unwrap().unwrap_err();
    assert_eq!((e.code, fleet::reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::FLEET_MISMATCH)));
    let unsigned = mmux_fleet::signed::unsigned_doc(DocKind::Placement, 2, &p, 1).unwrap();
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![unsigned.into()] }).await;
    assert_eq!(r.docs[0].error.as_deref(), Some(reason::UNSIGNED));
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![doc.clone().into()] }).await;
    assert_eq!((r.docs.len(), r.docs[0].changed, r.docs[0].version), (1, true, 1));
    let again = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![doc.clone().into()] }).await;
    assert!(!again.docs[0].changed && again.docs[0].error.is_none());
    let older = mmux_fleet::signed::sign_doc(DocKind::Placement, 0, &p, &fk, 1).unwrap();
    let stale = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![older.into()] }).await;
    assert_eq!(stale.docs[0].error.as_deref(), Some(reason::STALE_PLACEMENT));
    let docs = c.ok::<fm::FleetDocs>(&Empty {}).await;
    assert_eq!(docs.docs.iter().map(|d| (d.kind.as_str(), d.version)).collect::<Vec<_>>(), vec![("placement", 1)]);
    let got = c.ok::<fm::FleetGet>(&FleetGetParams { kind: "placement".into() }).await.doc.expect("held");
    assert_eq!(got.body, doc.body);
    assert_eq!(env.daemon.apps.fleetdocs.placement().map(|(v, p)| (v, p.apps["demo"].roles["server"].nodes.clone())), Some((1, vec!["beta".to_owned()])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn supervisor_spawns_once_with_env_and_logs() {
    let env = start().await;
    let mut c = env.client().await;
    let d = &env.daemon;
    let script = "echo app=$MMUX_APP role=$MMUX_ROLE sock=$MMUX_APP_SOCKET; echo oops >&2; exec sleep 30";
    let spec = InstanceSpec {
        app: "demo".into(),
        role: "server".into(),
        version: "abcd1234".into(),
        dir: env.dir.path().to_owned(),
        service: Service { exec: vec!["/bin/sh".into(), "-c".into(), script.into()], ..Default::default() },
        socket: d.apps.socket_path("demo", "server"),
        state_dir: d.apps.instance_state_dir("demo"),
        ..Default::default()
    };
    d.apps.supervisor.ensure(spec.clone()).await.unwrap();
    d.apps.supervisor.ensure(spec).await.unwrap(); // same version running: no second process
    let st = c.ok::<fm::AppStatus>(&AppStatusParams { app: Some("demo".into()) }).await;
    assert_eq!(st.instances.len(), 1);
    assert_eq!((st.instances[0].state, st.instances[0].version.as_str()), (InstanceState::Running, "abcd1234"));
    let lp = AppLogsParams { app: "demo".into(), role: "server".into(), ..Default::default() };
    let mut text = String::new();
    for _ in 0..200 {
        text = c.ok::<fm::AppLogs>(&lp).await.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
        if text.contains("oops") && text.contains("app=demo") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let sock = d.apps.socket_path("demo", "server");
    assert!(text.contains(&format!("app=demo role=server sock={}", sock.display())), "{text}");
    assert!(text.contains("oops"), "{text}");
    assert!(d.apps.instance_state_dir("demo").is_dir(), "MMUX_APP_STATE created");
    c.ok::<fm::AppStop>(&AppTargetParams { app: "demo".into(), role: None }).await;
    let st = c.ok::<fm::AppStatus>(&AppStatusParams::default()).await;
    assert_eq!(st.instances[0].state, InstanceState::Stopped);
    let e = c.call::<fm::AppLogs>(&AppLogsParams { app: "nope".into(), role: "x".into(), ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!((e.code, fleet::reason_of(&e)), (ErrorCode::NotFound, Some(reason::NO_INSTANCE)));
}

/// Serve `demo.*` through the SDK client on a blocking thread: each
/// `bus.request` notification is answered with `{got: data, app, from}`.
fn serve_with_sdk(sock: std::path::PathBuf) -> Arc<mmux_app_sdk::client::Client> {
    let client = Arc::new(mmux_app_sdk::client::Client::connect(&sock).unwrap());
    let notes = client.notifications().unwrap();
    client.call("bus.serve", json!({"patterns": ["demo.*"]})).unwrap();
    let c = client.clone();
    std::thread::spawn(move || {
        while let Ok(n) = notes.recv() {
            if n.method != "bus.request" {
                continue;
            }
            let msg = &n.params["msg"];
            let ok = json!({"got": msg["data"], "app": msg["app"], "from": msg["from"]});
            if c.call("bus.respond", json!({"id": n.params["id"], "ok": ok})).is_err() {
                return;
            }
        }
    });
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_socket_hello_serve_and_request_round_trip() {
    let env = start().await;
    let d = env.daemon.clone();
    d.bus.set_local_policy(Arc::new(mmuxd::bus::AllowLocal)); // f44: plumbing test without a signed Policy (fail-closed by default; see apps_localpolicy)
    // a fake relay names this node "n1" (requests to n1 short-circuit locally)
    let mut relay = env.client().await;
    relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "n1".into(), ..Default::default() }).await;

    let ident = |role: &str| AppIdent { app: "demo".into(), role: role.into(), version: "abcd1234".into(), config: json!({"n": 2}), serve: vec!["demo.*".into()], ..Default::default() };
    let server = AppSocket::bind(Arc::downgrade(&d), ident("server"), &d.apps.socket_path("demo", "server")).unwrap();
    let worker = AppSocket::bind(Arc::downgrade(&d), ident("worker"), &d.apps.socket_path("demo", "worker")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(server.path()).unwrap().permissions().mode() & 0o777, 0o600);

    let (spath, wpath) = (server.path().to_owned(), worker.path().to_owned());
    let reply = tokio::task::spawn_blocking(move || {
        let srv = serve_with_sdk(spath);
        let app = mmux_app_sdk::App::with_client(mmux_app_sdk::client::Client::connect(&wpath).unwrap()).unwrap();
        assert_eq!((app.app(), app.role(), app.node(), app.version()), ("demo", "worker", "n1", "abcd1234"));
        assert_eq!(app.config()["n"], 2);
        let r = app.client().call_timeout("bus.request", json!({"to": "n1", "topic": "demo.hi", "data": {"x": 1}, "timeout_ms": 5000}), T).unwrap();
        drop(srv);
        r
    })
    .await
    .unwrap();
    assert_eq!(reply["reply"], json!({"got": {"x": 1}, "app": "demo", "from": "n1"}), "{reply}");

    // a plain bus.publish (no app identity) never reaches the app sink
    let mut plain = env.client().await;
    let e = plain
        .call::<m::BusPublish>(&BusPublishParams { topic: "demo.hi".into(), kind: BusKind::Request, to: Some("n1".into()), timeout_ms: 2_000, ..Default::default() })
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    drop((server, worker));
    assert!(!d.apps.socket_path("demo", "server").exists(), "socket removed on drop");
}
