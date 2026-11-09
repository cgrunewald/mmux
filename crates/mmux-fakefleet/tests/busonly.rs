//! f45 a hub-only machine managed entirely over the bus (CONTRACTS §9.9
//! BusLink, `topics::for_method`): the controller has no direct link to
//! devbox-7, so install, wait-for-running, status, logs, restart and
//! net.status all travel as `mmux.*` requests through the hub and are
//! answered by devbox-7's control sink.
//!
//! ```text
//!  Controller ── MultiLink ── BusLink ── Mac daemon bus ══ Mac relay ═ gateway ═ beads-hub ══ devbox-7
//!      mmux.bundle.* · mmux.app.status|logs|restart · mmux.net.status ─────────────────────► ControlSink
//! ```

use std::{path::Path, time::Duration};

use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_fleetctl::Approval;
use mmux_proto::fleet::{AppLogsResult, InstanceState, InstanceStatus, NetStatus};
use serde_json::json;

const NETWORK: &str = include_str!("fixtures/design-network.toml");
const JOBS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jobs-app");
const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");

fn design() -> FleetSpec {
    FleetSpec {
        machines: vec![MachineSpec::new("omarchy"), MachineSpec::new("atlas"), MachineSpec::new("beads-hub"), MachineSpec::labels("devbox-7", &["devbox"])],
        network: Some(NETWORK.to_owned()),
        mac: true,
    }
}

/// devbox-7's `jobs/worker` as the controller's fleet status reports it.
async fn worker(f: &FakeFleet) -> Option<InstanceStatus> {
    let st = f.ctl().status().await.ok()?;
    st.apps.into_iter().find(|a| a.name == "jobs")?.instances.into_iter().find(|i| i.node == "devbox-7" && i.role == "worker")
}

async fn until<F: AsyncFnMut() -> bool>(mut f: F) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_only_devbox_is_installed_watched_and_restarted_over_the_bus() {
    let f = FakeFleet::start(design()).await.expect("start");
    f.via_bus("devbox-7").await.expect("devbox-7 over the bus");
    assert!(f.direct().conn("devbox-7").is_none(), "no direct link to devbox-7");
    let ctl = f.ctl();
    ctl.set_wait_running(T); // the real wait: it must succeed, not time out

    // install: devbox-7 hosts the worker; apply waits for it running over the bus
    let dir = stage(Path::new(JOBS), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let staged = ctl.stage(&dir.path().to_string_lossy()).await.unwrap();
    let plan = ctl.plan(&staged).await.unwrap();
    let report = ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.expect("apply");
    f.sync_relay();
    let o = &report.nodes["devbox-7"];
    assert!(o.ok, "apply on devbox-7 (wait-for-running over the bus): {report:?}");
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");
    assert!(f.direct().conn("devbox-7").is_none(), "still bus-only");

    // fleet status: devbox-7's instance running, as the controller sees it
    let w = worker(&f).await.expect("devbox-7's worker in ctl.status()");
    assert_eq!(w.state, InstanceState::Running, "{w:?}");
    let n0 = w.restarts;
    let node = ctl.status().await.unwrap().nodes.into_iter().find(|n| n.name == "devbox-7").unwrap();
    assert!(node.reachable, "{node:?}");

    // logs over the bus: the worker's own lines
    let mut lines = Vec::new();
    assert!(
        until(async || {
            lines = ctl.logs("jobs", "worker", "devbox-7", 0, 0).await.map(|l: AppLogsResult| l.lines.into_iter().map(|l| l.text).collect()).unwrap_or_default();
            lines.iter().any(|l| l.starts_with("hello jobs/worker on devbox-7"))
        })
        .await,
        "worker logs over the bus: {lines:?}"
    );

    // app.restart over the bus: restart count +1, running again
    let link = ctl.link().clone();
    link.call("devbox-7", "app.restart", json!({"app": "jobs", "role": "worker"})).await.expect("app.restart over the bus");
    assert!(until(async || worker(&f).await.is_some_and(|w| w.restarts == n0 + 1 && w.state == InstanceState::Running)).await, "restart over the bus: {:?}", worker(&f).await);
    let local = f.status("devbox-7", Some("jobs")).await.unwrap();
    assert_eq!(local.iter().find(|i| i.role == "worker").map(|i| i.restarts), Some(n0 + 1), "the daemon itself counts the restart");

    // net.status for devbox-7 answers via the bus: its own view (devboxes fabric up)
    let v = link.call("devbox-7", "net.status", json!({})).await.expect("net.status over the bus");
    let ns: NetStatus = serde_json::from_value(v).unwrap();
    assert_eq!(ns.node, "devbox-7");
    assert!(ns.fabrics.iter().any(|s| s.fabric == "devboxes" && s.state == "up"), "{ns:?}");
    assert_eq!(ns.fabrics.iter().map(|s| &s.fabric).collect::<Vec<_>>(), f.net_status("devbox-7").fabrics.iter().map(|s| &s.fabric).collect::<Vec<_>>());

    // enrollment is never served over the bus
    let e = link.call("devbox-7", "fleet.enroll", json!({"node": "devbox-7", "fleet_pub": "AAAA"})).await;
    assert!(e.is_err(), "fleet.enroll over the bus must fail: {e:?}");
    f.shutdown().await;
}
