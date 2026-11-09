//! f02 walking skeleton (CONTRACTS §6.2, §7.1–§7.2, §9.5, §9.7, §10.1): a
//! two-role app on two in-process daemons + the Mac relay; the worker's
//! request to `role:echo/server` is answered by the server on atlas.
//!
//! ```text
//!  install ─► bundle.put/commit/activate (atlas, forge) ─► fleet.push policy + placement v
//!     each daemon: Apps::reconcile ─► app socket + supervisor.ensure(fake-service)
//!  forge worker ── app socket bus.request{to: role:echo/server} ─► forge bus (msg.app = echo)
//!     ─► Relay("mac") resolve_target(placement) = atlas ─► atlas bus ─► AppSink(echo/server)
//!     ─► notification bus.request ─► fake-service echo ─► bus.respond {node: atlas, role: server}
//!  plain bus.publish (no app) echo.hi → atlas ─► AppSink refuses (msg.app != echo) ─► "no handler"
//!  placement v+1 without atlas ─► atlas stops echo/server ─► next request: NotFound no_instance
//! ```

use std::{path::Path, time::Duration};

use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec};
use mmux_proto::{
    error::ErrorCode,
    fleet::{reason, reason_of, InstanceState, LogStream},
    methods::m,
    relay::{BusKind, BusPublishParams},
    Value,
};
use mmux_relay::RelayEvent;
use serde_json::{json, Value as Json};
use tokio::time::Instant;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/echo-app");
/// f43 (f65 note): ceiling of each condition wait below (generous: loaded machines); a pass is the condition, not the time.
const CEILING: Duration = Duration::from_secs(45);

/// The text of `app/role`'s stdout lines on `node`.
async fn out_lines(f: &FakeFleet, node: &str, app: &str, role: &str) -> Vec<String> {
    f.logs(node, app, role).await.map(|l| l.lines.into_iter().filter(|l| l.stream == LogStream::Out).map(|l| l.text).collect()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_request_to_role_server_is_answered() {
    let t0 = Instant::now();
    let mut order: Vec<String> = Vec::new();
    let mut note = |s: String| {
        let line = format!("{:>6} ms  {s}", t0.elapsed().as_millis());
        println!("{line}");
        order.push(line);
    };

    let fleet = FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas"), MachineSpec::new("forge")], network: None, mac: true }).await.expect("start");
    note("fleet up: atlas + forge attached to the Mac relay, enrolled, roster v1".into());

    let dir = stage(Path::new(FIXTURE), &[("bin/fake-service", Path::new(env!("CARGO_BIN_EXE_fake-service")))]).expect("stage");
    let report = fleet.install(dir.path()).await.expect("install");
    assert_eq!(report.app, "echo");
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");
    assert_eq!(report.nodes.keys().cloned().collect::<Vec<_>>(), ["atlas", "forge"]);
    let (pv, placement) = fleet.placement();
    assert_eq!(placement.apps["echo"].roles["server"].nodes, ["atlas"]);
    assert_eq!(placement.apps["echo"].roles["worker"].nodes, ["forge"]);
    note(format!("installed echo tree {} ({} chunks sent), placement v{pv}", &report.tree[..8], report.chunks_sent));

    // both instances running (app.status); f43: a condition wait with a load ceiling (was a fixed 10 s)
    fleet.wait_running("echo", CEILING).await.expect("both instances running");
    let atlas = fleet.status("atlas", Some("echo")).await.unwrap();
    let forge = fleet.status("forge", Some("echo")).await.unwrap();
    assert_eq!(atlas.iter().map(|i| (i.role.as_str(), i.node.as_str(), i.state)).collect::<Vec<_>>(), [("server", "atlas", InstanceState::Running)]);
    assert_eq!(forge.iter().map(|i| (i.role.as_str(), i.node.as_str(), i.state)).collect::<Vec<_>>(), [("worker", "forge", InstanceState::Running)]);
    assert_eq!(atlas[0].version, report.tree[..8], "MMUX_APP_VERSION = bundle sha8");
    note("app.status: echo/server running on atlas, echo/worker running on forge".into());

    // the worker's own start-up request (fake-service worker mode) was answered by atlas
    let mut reply_line = String::new();
    let deadline = Instant::now() + CEILING; // f43: the worker retries its request ≤ 30 s
    while Instant::now() < deadline {
        if let Some(l) = out_lines(&fleet, "forge", "echo", "worker").await.into_iter().find(|l| l.starts_with("reply ") || l.starts_with("error ")) {
            reply_line = l;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reply: Json = serde_json::from_str(reply_line.strip_prefix("reply ").unwrap_or_else(|| panic!("worker log: {reply_line:?}"))).unwrap();
    assert_eq!((reply["node"].as_str(), reply["role"].as_str()), (Some("atlas"), Some("server")), "{reply}");
    note(format!("worker start-up request answered: {reply}"));

    // request_as through the worker's app socket; the relay routes it to atlas
    let relay = fleet.relay().expect("mac relay");
    let mut feed = relay.events();
    let served_before = out_lines(&fleet, "atlas", "echo", "server").await.iter().filter(|l| l.starts_with("request ")).count();
    let r = fleet.request_as("forge", "echo", "worker", "role:echo/server", "echo.hi", json!({"n": 1})).await.expect("request_as");
    assert_eq!(r, json!({"node": "atlas", "role": "server", "data": {"n": 1}}));
    note(format!("request_as forge echo/worker → role:echo/server echo.hi: {r}"));
    let routed = tokio::time::timeout(CEILING, async {
        loop {
            if let Ok(RelayEvent::Routed { topic, from, to, ok, .. }) = feed.recv().await {
                if topic == "echo.hi" && from == "forge" {
                    return (to, ok);
                }
            }
        }
    })
    .await
    .expect("relay feed: Routed");
    assert_eq!(routed, ("atlas".to_owned(), true), "relay feed Routed to");
    note(format!("relay feed: Routed echo.hi forge → {} ok={}", routed.0, routed.1));

    // a plain bus.publish (no app identity) of echo.hi to atlas: the app sink takes only msg.app == echo
    let mut plain = fleet.client("forge").await.unwrap();
    let p = BusPublishParams { topic: "echo.hi".into(), kind: BusKind::Request, to: Some("atlas".into()), data: Value::from(2), timeout_ms: 5_000, ..Default::default() };
    let e = plain.call::<m::BusPublish>(&p).await.unwrap().expect_err("a message with no app identity must not reach the app sink");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}"); // f38: the Mac relay checks the signed policy now (no relay.toml stand-in): an app rule never carries a non-app message
    let served_after = out_lines(&fleet, "atlas", "echo", "server").await.iter().filter(|l| l.starts_with("request ")).count();
    assert_eq!(served_after, served_before + 1, "only the app request reached the service");
    note(format!("plain bus.publish echo.hi → atlas (no app): {:?} {:?}", e.code, e.message));

    // placement v+1 without atlas: the server stops (f43: ceiling, was 5 s; the time is printed), the next request has no instance
    let (_, mut p2) = fleet.placement();
    p2.apps.get_mut("echo").unwrap().roles.get_mut("server").unwrap().nodes.clear();
    let v2 = fleet.set_placement(p2).await.expect("push placement");
    note(format!("fleet.push placement v{v2}: echo/server placed nowhere"));
    let t_push = Instant::now();
    let deadline = Instant::now() + CEILING;
    let mut stopped = false;
    while Instant::now() < deadline {
        let s = fleet.status("atlas", Some("echo")).await.unwrap();
        if s.iter().all(|i| i.role != "server" || i.state == InstanceState::Stopped) {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(stopped, "echo/server on atlas did not stop within {CEILING:?}: {:?}", fleet.status("atlas", Some("echo")).await);
    note(format!("app.status atlas: echo/server stopped {} ms after the push", t_push.elapsed().as_millis()));
    assert!(wait_for(CEILING, || !fleet.daemon("atlas").apps.socket_path("echo", "server").exists()).await, "the server's app socket is removed");
    let e = fleet.request_as("forge", "echo", "worker", "role:echo/server", "echo.hi", json!({"n": 3})).await.expect_err("no server placed");
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::NotFound, Some(reason::NO_INSTANCE)), "{e:?}");
    note(format!("request_as after v{v2}: {:?} reason {:?}", e.code, reason_of(&e)));
    // the worker is still placed and running
    assert!(fleet.status("forge", Some("echo")).await.unwrap().iter().any(|i| i.role == "worker" && i.state == InstanceState::Running));

    fleet.shutdown().await;
    note("shutdown".into());
    println!("skeleton took {:?}", t0.elapsed()); // f43: a time, not a pass/fail bound (each step above waits on its condition)
    println!("event order:\n{}", order.join("\n"));
}
