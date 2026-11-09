//! f25 exposes (CONTRACTS §7.2 `exposes`, §12.2 `openExpose`): an app names a
//! service port; the Mac and the app's other roles open it by name.
//!
//! ```text
//!  app web: [roles.web] exposes = { ui = <echo port> }   [roles.worker]
//!  app other: [roles.x]
//!
//!   mac ─ app:web/ui (mac:<auto>) ══► alpha:<echo>  ──move──► beta:<echo>
//!   beta (web/worker) ── mmux.expose.open{ui} ──► app:web/ui@beta (beta:<auto>) ══► web holder
//!   beta (other/x)    ── mmux.expose.open{ui} ──► PermissionDenied app_scope
//! ```
//!
//! Every daemon runs on this host, so "the target's 127.0.0.1" is one tiny
//! HTTP echo for all; to prove a bridge points at the right node, the test
//! removes the old holder from the relay's nodes before checking it.

mod common;

use std::{sync::Arc, time::Duration};

use common::{wait_for, Net, T};
use mmux_fleet::{AppManifest, AppPlacement, Placement, Role, RolePlacement};
use mmux_proto::{
    error::ErrorCode,
    fleet::{reason, reason_of, topics},
    relay::{BusKind, BusPublishParams},
    Value,
};
use mmux_relay::{exposes, FleetDocs, Nodes, Relay};
use mmuxd::bus::AppOrigin;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// A tiny HTTP/1.0 server on 127.0.0.1 answering `echo <path>`.
async fn http_echo() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&buf).lines().next().unwrap_or_default().to_owned();
                let path = line.split(' ').nth(1).unwrap_or("?").to_owned();
                let body = format!("echo {path}");
                let resp = format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    port
}

/// `GET <path>` on 127.0.0.1:`port`; the body, or why not.
async fn get(port: u16, path: &str) -> Result<String, String> {
    let io = async {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
        s.write_all(format!("GET {path} HTTP/1.0\r\n\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        s.read_to_end(&mut out).await.map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out).into_owned();
        match text.split_once("\r\n\r\n") {
            Some((head, body)) if head.starts_with("HTTP/1.0 200") => Ok(body.to_owned()),
            _ => Err(format!("bad response {text:?}")),
        }
    };
    tokio::time::timeout(Duration::from_secs(3), io).await.unwrap_or_else(|_| Err("timeout".into()))
}

fn manifest(name: &str, roles: &[(&str, Option<(&str, u16)>)]) -> AppManifest {
    let roles = roles
        .iter()
        .map(|(r, e)| {
            let role = Role { exposes: e.iter().map(|(n, p)| (n.to_string(), *p)).collect(), ..Default::default() };
            (r.to_string(), role)
        })
        .collect();
    AppManifest { name: name.into(), version: "1".into(), roles, ..Default::default() }
}

/// `(app, role, nodes)` → placement.
fn placement(rows: &[(&str, &str, &[&str])]) -> Placement {
    let mut p = Placement::default();
    for (app, role, nodes) in rows {
        let ap = p.apps.entry(app.to_string()).or_insert_with(AppPlacement::default);
        ap.roles.insert(role.to_string(), RolePlacement { nodes: nodes.iter().map(|n| n.to_string()).collect(), epoch: 1, committed: true });
    }
    p
}

fn docs(p: Placement) -> FleetDocs { FleetDocs { placement: Some((1, p)), ..Default::default() } }

/// `mmux.expose.open{name, app?}` published by an instance of `app` on `node`
/// (`target` = the `app` field: whose expose; absent = the sender's own).
async fn bus_open(net: &Net, node: &str, app: &str, name: &str, target: Option<&str>) -> Result<Option<Value>, mmux_proto::error::RpcError> {
    let origin = AppOrigin { app: app.into(), role: "r".into(), node: node.into(), conn: 9000 };
    let p = BusPublishParams {
        topic: topics::EXPOSE_OPEN.into(),
        kind: BusKind::Request,
        to: Some("mac".into()),
        data: Value::Map([(Value::from("name"), Value::from(name))].into_iter().chain(target.map(|t| (Value::from("app"), Value::from(t)))).collect()),
        timeout_ms: 15_000,
        ..Default::default()
    };
    net.node(node).daemon.bus.publish_app(origin, p).await.map(|r| r.reply)
}

fn port_of(reply: &Option<Value>) -> u16 {
    let Some(Value::Map(kv)) = reply else { panic!("reply {reply:?}") };
    kv.iter().find(|(k, _)| k.as_str() == Some("port")).and_then(|(_, v)| v.as_u64()).expect("port") as u16
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exposes_follow_placement_and_stay_inside_the_app() {
    let echo = http_echo().await;
    let net = Net::start(&["mac", "alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    // relay.toml allows nothing: exposes are granted by the manifest + placement only
    let relay = Relay::start(nodes, mmux_relay::policy::parse("").unwrap(), "mac");
    net.wait_attached().await;

    let web = manifest("web", &[("web", Some(("ui", echo))), ("worker", None)]);
    let other = manifest("other", &[("x", None)]);
    let p1 = placement(&[("web", "web", &["alpha"]), ("web", "worker", &["beta"]), ("other", "x", &["beta"])]);
    exposes::sync(&relay, &p1, &[web.clone(), other.clone()]);
    relay.set_fleet(docs(p1)); // the fleet placement agrees

    // 1. the Mac's port serves alpha's echo
    assert!(wait_for(T, || relay.expose_port("web", "ui").is_some()).await, "no mac port: {:?}", relay.state().bridges);
    let (node, mac_port) = relay.expose_port("web", "ui").unwrap();
    assert_eq!(node, "alpha");
    assert_ne!(mac_port, echo);
    assert_eq!(get(mac_port, "/hi").await.as_deref(), Ok("echo /hi"));
    assert_eq!(relay.expose_port("web", "nope"), None);
    assert_eq!(relay.expose_port("other", "ui"), None);
    let st = relay.state().bridges.into_iter().find(|b| b.id == "app:web/ui").expect("bridge in state");
    assert!(st.up && st.to == format!("alpha:{echo}") && st.total >= 1, "{st:?}");

    // 2. a worker of the same app opens it by name (bus topic) and connects
    let r = bus_open(&net, "beta", "web", "ui", None).await.expect("same app opens");
    let worker_port = port_of(&r);
    assert_eq!(get(worker_port, "/w").await.as_deref(), Ok("echo /w"));
    // the API agrees (idempotent: same listener, same port)
    assert_eq!(relay.open_expose("web", "ui", "web", "beta").await, Ok(worker_port));

    // 3. another app → denied (bus and API); unknown names → not found
    let e = bus_open(&net, "beta", "other", "ui", Some("web")).await.expect_err("other app must be denied");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}");
    let e = bus_open(&net, "beta", "other", "ui", None).await.expect_err("other exposes no ui");
    assert_eq!(reason_of(&e), Some(reason::NO_INSTANCE), "{e:?}");
    let e = relay.open_expose("web", "ui", "other", "beta").await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}");
    // same app name claimed from a node that runs no role of it
    let e = relay.open_expose("web", "ui", "web", "mac").await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}");
    let e = relay.open_expose("web", "nope", "web", "beta").await.unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::NotFound, Some(reason::NO_INSTANCE)), "{e:?}");
    assert!(relay.state().bridges.iter().all(|b| !b.id.contains("@mac")), "no bridge for a denied open");

    // 4. the role moves alpha → beta: the bridge follows within 2 s. alpha is
    // gone from the relay first, so only a re-pointed bridge can answer.
    net.set.remove("alpha");
    assert!(wait_for(T, || relay.state().nodes.iter().all(|n| n.name != "alpha" || !n.attached)).await);
    assert!(get(mac_port, "/old").await.is_err(), "alpha is gone: the old target must not answer");
    let moved = std::time::Instant::now();
    relay.set_fleet(docs(placement(&[("web", "web", &["beta"]), ("web", "worker", &["beta"]), ("other", "x", &["beta"])])));
    let mut ok = false;
    while moved.elapsed() < Duration::from_secs(2) {
        if relay.expose_port("web", "ui").is_some_and(|(n, _)| n == "beta") && get(mac_port, "/moved").await.as_deref() == Ok("echo /moved") {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ok, "bridge did not follow within 2 s: {:?}", relay.state().bridges);
    assert_eq!(relay.expose_port("web", "ui"), Some(("beta".into(), mac_port)), "the Mac keeps its port");
    assert_eq!(get(worker_port, "/w2").await.as_deref(), Ok("echo /w2"), "the worker's bridge follows too");

    // 5. app removed → every bridge of it down, listeners closed
    relay.set_app_manifests(&[other]);
    assert!(wait_for(T, || relay.expose_port("web", "ui").is_none()).await);
    assert!(relay.state().bridges.iter().all(|b| !b.id.starts_with("app:web/")), "{:?}", relay.state().bridges);
    let closed = |port: u16| async move { TcpStream::connect(("127.0.0.1", port)).await.is_err() };
    let end = tokio::time::Instant::now() + T;
    while !(closed(mac_port).await && closed(worker_port).await) && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed(mac_port).await, "mac listener still open after app rm");
    assert!(closed(worker_port).await, "worker listener still open after app rm");
    let e = bus_open(&net, "beta", "web", "ui", None).await.expect_err("removed app");
    assert_eq!(reason_of(&e), Some(reason::NO_INSTANCE), "{e:?}");
}

/// Unplaced or fenced roles expose nothing; the Mac bridge comes back with
/// the placement. A reattached Mac daemon listens on the same port again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fenced_role_exposes_nothing_and_reattach_keeps_the_port() {
    let echo = http_echo().await;
    let net = Net::start(&["mac", "alpha"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, mmux_relay::policy::parse("").unwrap(), "mac");
    net.wait_attached().await;
    relay.set_app_manifests(&[manifest("web", &[("web", Some(("ui", echo)))])]);
    assert_eq!(relay.expose_port("web", "ui"), None, "no placement yet");

    let mut p = placement(&[("web", "web", &["alpha"])]);
    p.apps.get_mut("web").unwrap().roles.get_mut("web").unwrap().committed = false; // fenced (§9.6)
    relay.set_fleet(docs(p.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await; // nothing must appear
    assert_eq!(relay.expose_port("web", "ui"), None, "fenced role: no bridge");

    p.apps.get_mut("web").unwrap().roles.get_mut("web").unwrap().committed = true;
    relay.set_fleet(docs(p));
    assert!(wait_for(T, || relay.expose_port("web", "ui").is_some()).await);
    let (_, port) = relay.expose_port("web", "ui").unwrap();
    assert_eq!(get(port, "/a").await.as_deref(), Ok("echo /a"));

    // the Mac's daemon reconnects (new connection, listeners gone): same port again
    let conn = net.node("mac").conn.clone();
    net.set.remove("mac");
    assert!(wait_for(T, || relay.expose_port("web", "ui").is_none()).await, "detached: not listening");
    net.set.insert("mac", conn);
    assert!(wait_for(T, || relay.expose_port("web", "ui").is_some()).await);
    assert_eq!(relay.expose_port("web", "ui").map(|x| x.1), Some(port), "reattach keeps the port");
    assert!(wait_for(T, || relay.state().bridges.iter().any(|b| b.id == "app:web/ui" && b.up)).await);
    assert_eq!(get(port, "/b").await.as_deref(), Ok("echo /b"));
}
