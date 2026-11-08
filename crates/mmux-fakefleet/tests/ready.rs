//! f41 (orchestrator, from f34): an instance is `running` only once its
//! service is ready to answer, not at process spawn.
//!
//! ```text
//!  spawn ─► starting (pid set) ── app.hello ── 3 s ── bus.serve [echo.*] ─► running   (supervisor ready gate)
//!                    └ requests here: NotFound "no handler"     Controller::apply returns only now
//!  worker role (no serve declared) ─► running at spawn
//! ```
//!
//! cargo test -p mmux-fakefleet --test ready

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::{
    error::ErrorCode,
    fleet::{InstanceState, LogStream},
};
use serde_json::json;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/slow-ready-app");
const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
const DELAY: Duration = Duration::from_secs(3);

/// `pgrep -fl <root>`: processes whose command line names the fleet root.
fn procs_under(root: &Path) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", &root.to_string_lossy()]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A service that serves 3 s after its hello shows `starting` (with a pid)
/// for that window; requests in it find no handler; `apply` returns only
/// once it is `running`, and the first request after `apply` is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_until_the_service_serves_and_apply_waits_for_ready() {
    let f = Arc::new(FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas"), MachineSpec::new("forge")], network: None, mac: true }).await.expect("start"));
    let root = f.root_dir();
    let dir = stage(Path::new(FIXTURE), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();

    let t0 = Instant::now();
    let install = tokio::spawn({
        let (f, p) = (f.clone(), dir.path().to_owned());
        async move {
            let r = f.install(&p).await;
            (r, Instant::now())
        }
    });

    // sample atlas's app.status until the install returns: (t, state, pid)
    let mut samples: Vec<(Duration, InstanceState, Option<u32>)> = Vec::new();
    let mut denied_while_starting = None;
    while !install.is_finished() {
        if let Ok(st) = f.status("atlas", Some("slowready")).await {
            if let Some(i) = st.iter().find(|i| i.role == "server") {
                samples.push((t0.elapsed(), i.state, i.pid));
                // once, inside the window: a request reaches the instance before it serves
                if i.state == InstanceState::Starting && i.pid.is_some() && denied_while_starting.is_none() {
                    let lines = f.out_lines("atlas", "slowready", "server").await;
                    if lines.iter().any(|l| l.starts_with("delaying serve")) {
                        denied_while_starting = Some(f.request_as("forge", "slowready", "worker", "role:slowready/server", "echo.early", json!(1)).await);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (report, done_at) = install.await.unwrap();
    let report = report.expect("install");
    let applied = done_at.duration_since(t0);
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");

    let first_starting = samples.iter().find(|(_, s, pid)| *s == InstanceState::Starting && pid.is_some()).map(|(t, ..)| *t);
    let first_running = samples.iter().find(|(_, s, _)| *s == InstanceState::Running).map(|(t, ..)| *t);
    let first_starting = first_starting.unwrap_or_else(|| panic!("never saw starting with a pid: {samples:?}"));
    let window = first_running.unwrap_or(applied).saturating_sub(first_starting);
    println!("server: starting (pid) at {} ms, running at {:?} ms, apply returned at {} ms; starting window ≥ {} ms over {} samples", first_starting.as_millis(), first_running.map(|t| t.as_millis()), applied.as_millis(), window.as_millis(), samples.len());
    assert!(window >= DELAY - Duration::from_millis(500), "starting for only {window:?} (the service waits {DELAY:?}): {samples:?}");
    // no `running` sample before the service could have served
    assert!(samples.iter().filter(|(t, ..)| *t < first_starting + DELAY - Duration::from_millis(500)).all(|(_, s, _)| *s != InstanceState::Running), "running before serving: {samples:?}");
    assert!(applied >= first_starting + DELAY - Duration::from_millis(500), "apply returned at {applied:?}, before the service served");

    // the request inside the window found no handler (why `running` must wait)
    match denied_while_starting {
        Some(Err(e)) => {
            assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
            assert!(e.message.contains("no handler"), "{e:?}");
        }
        other => panic!("expected a no-handler request while starting, got {other:?}"),
    }

    // after apply: running, and the very next request is answered
    let st = f.status("atlas", Some("slowready")).await.unwrap();
    assert_eq!(st.iter().map(|i| (i.role.as_str(), i.state)).collect::<Vec<_>>(), [("server", InstanceState::Running)]);
    let r = f.request_as("forge", "slowready", "worker", "role:slowready/server", "echo.now", json!(2)).await.expect("answered right after apply");
    assert_eq!(r["node"], "atlas");
    let sup: Vec<String> = f.logs("atlas", "slowready", "server").await.unwrap().lines.into_iter().filter(|l| l.stream == LogStream::Sup).map(|l| l.text).collect();
    assert!(sup.iter().any(|l| l == "ready: serving"), "{sup:?}");
    // the worker declares no serve: running from the spawn on
    let w = f.status("forge", Some("slowready")).await.unwrap();
    assert_eq!(w.iter().filter(|i| i.role == "worker").map(|i| (i.role.as_str(), i.state)).collect::<Vec<_>>(), [("worker", InstanceState::Running)]);

    // a role that declares serve but never serves: `running` after ready_wait_ms (5 s), with a log line
    assert!(applied >= first_starting + Duration::from_millis(4_500), "apply returned at {applied:?}: it must wait for mute's ready_wait");
    assert_eq!(w.iter().find(|i| i.role == "mute").map(|i| i.state), Some(InstanceState::Running), "{w:?}");
    let mute: Vec<String> = f.logs("forge", "slowready", "mute").await.unwrap().lines.into_iter().filter(|l| l.stream == LogStream::Sup).map(|l| l.text).collect();
    assert!(mute.iter().any(|l| l == "ready: no bus.serve within 5 s; running anyway"), "{mute:?}");

    // a restart goes through starting again
    f.client("atlas").await.unwrap().call::<mmux_proto::fleet::m::AppRestart>(&mmux_proto::fleet::AppTargetParams { app: "slowready".into(), role: Some("server".into()) }).await.unwrap().unwrap();
    let (mut saw_starting, mut back) = (false, false);
    let end = Instant::now() + T;
    while Instant::now() < end && !back {
        let st = f.status("atlas", Some("slowready")).await.unwrap();
        match st.iter().find(|i| i.role == "server").map(|i| (i.state, i.restarts)) {
            Some((InstanceState::Starting, r)) if r >= 1 => saw_starting = true,
            Some((InstanceState::Running, r)) if r >= 1 && saw_starting => back = true,
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_starting && back, "restart: starting {saw_starting}, running again {back}");

    // no process left
    f.shutdown().await;
    drop(f);
    assert!(wait_for(T, || procs_under(&root).is_empty()).await, "left running: {}", procs_under(&root));
}
