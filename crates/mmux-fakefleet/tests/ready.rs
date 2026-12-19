//! f41 (orchestrator, from f34): an instance is `running` only once its
//! service is ready to answer, not at process spawn.
//!
//! ```text
//!  spawn ─► starting (pid set) ── app.hello ── 3 s ── bus.serve [echo.*] ─► running   (supervisor ready gate)
//!                    └ requests here: NotFound "no handler"     Controller::apply returns only now
//!  worker role (no serve declared) ─► running at spawn
//! ```
//!
//! f65: the transitions are read from what the daemon recorded, not sampled: the `app.instance`
//! events (state, pid, `since_ms`) and the supervisor's own log lines (`started pid N`,
//! `ready: serving`, `ready: no bus.serve within 5 s` (of the hello, f43), each with its `t_ms`). A window in which
//! the service did not serve within `ready_wait` (5 s from its hello: a loaded machine) is named as
//! such, and the gate is then checked on the next `app.restart` window instead.
//!
//! cargo test -p mmux-fakefleet --test ready

use std::{path::Path, sync::Arc, time::Duration};

use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{t as ft, InstanceState, InstanceStatus, LogLine, LogStream},
    methods::{m, HostSubscribeParams},
};
use mmuxd::testclient::TestClient;
use serde_json::{json, Value};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/slow-ready-app");
const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
/// The server's `FAKE_SERVE_DELAY_MS` (fixture): it serves 3 s after its hello.
const DELAY_MS: u64 = 3_000;
/// Restart windows tried at most when a window did not show the gate (load).
const MAX_RESTARTS: u32 = 3;

/// `pgrep -fl <root>`: processes whose command line names the fleet root.
fn procs_under(root: &Path) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", &root.to_string_lossy()]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `app.instance` events of `slowready/<role>` received so far, in order.
fn events_of(c: &TestClient, role: &str) -> Vec<InstanceStatus> { c.events.iter().filter_map(|e| e.decode::<ft::AppInstance>().ok()).filter(|s| s.app == "slowready" && s.role == role).collect() }

/// The supervisor's lines of `slowready/<role>` on `node`.
async fn sup_lines(f: &FakeFleet, node: &str, role: &str) -> Vec<LogLine> { f.logs(node, "slowready", role).await.unwrap().lines.into_iter().filter(|l| l.stream == LogStream::Sup).collect() }

/// One request sent while the server was `starting`: (wall ms sent, wall ms answered, result).
type Early = (u64, u64, Result<Value, RpcError>);

/// One server process, as the daemon recorded it.
#[derive(Debug)]
struct Window {
    pid: u32,
    /// `started pid N` (the spawn; state `starting` with the pid from here).
    started_ms: u64,
    /// `ready: serving`: the service's first bus.serve made it `running`.
    served_ms: Option<u64>,
    /// `ready: no bus.serve within 5 s; running anyway`: ready_wait made it `running` (not served yet).
    fell_back: bool,
    /// The `running` event's `since_ms`.
    running_ms: u64,
    early: Option<Early>,
}

impl Window {
    /// The ready gate was exercised: the service served before ready_wait ran out.
    fn served(&self) -> bool { self.served_ms.is_some() && !self.fell_back }
}

/// Pump `ev` until the server on atlas is `running` with `restarts` (≤ `T` + the 5 s ready_wait).
/// While it is `starting` with a pid and has printed its `delaying serve` line of this process,
/// send one request to it (`early`). Returns the window (supervisor lines + events).
async fn observe(f: &FakeFleet, ev: &mut TestClient, restarts: u32) -> Window {
    let end = tokio::time::Instant::now() + T + Duration::from_secs(5);
    let mut early: Option<Early> = None;
    let running = loop {
        ev.wait_until(Duration::from_millis(50), |_| false).await;
        let evs = events_of(ev, "server");
        if let Some(r) = evs.iter().find(|s| s.restarts == restarts && s.state == InstanceState::Running) {
            break r.clone();
        }
        let starting = evs.iter().rev().find(|s| s.restarts == restarts).is_some_and(|s| s.state == InstanceState::Starting && s.pid.is_some());
        if starting && early.is_none() {
            let delaying = f.out_lines("atlas", "slowready", "server").await.iter().filter(|l| l.starts_with("delaying serve")).count();
            if delaying > restarts as usize {
                let sent = mmuxd::now_ms();
                let r = f.request_as("forge", "slowready", "worker", "role:slowready/server", "echo.early", json!(1)).await;
                early = Some((sent, mmuxd::now_ms(), r));
            }
        }
        assert!(tokio::time::Instant::now() < end, "server (restarts {restarts}) never running: events {evs:?}, sup {:?}", sup_lines(f, "atlas", "server").await);
    };
    let pid = running.pid.expect("running has a pid");
    let sup = sup_lines(f, "atlas", "server").await;
    let start = sup.iter().position(|l| l.text.starts_with(&format!("started pid {pid} "))).unwrap_or_else(|| panic!("no `started pid {pid}`: {sup:?}"));
    let next = sup[start + 1..].iter().position(|l| l.text.starts_with("started pid ")).map_or(sup.len(), |i| start + 1 + i);
    let w = &sup[start..next];
    let evs = events_of(ev, "server");
    // the events of this process: `starting` with its pid before `running`, never `running` first
    let mine: Vec<&InstanceStatus> = evs.iter().filter(|s| s.restarts == restarts && s.pid == Some(pid)).collect();
    let first_starting = mine.iter().position(|s| s.state == InstanceState::Starting);
    let first_running = mine.iter().position(|s| s.state == InstanceState::Running);
    assert!(first_starting.is_some_and(|s| first_running.is_some_and(|r| s < r)), "pid {pid}: starting (with the pid) must come before running: {mine:?}");
    Window {
        pid,
        // GH #15: the process's `hello` can be logged just before its `started pid` line (the spawn logs after
        // the child is already running); the service's 3 s wait starts at that hello
        started_ms: if start > 0 && sup[start - 1].text == "hello" { sup[start - 1].t_ms.min(w[0].t_ms) } else { w[0].t_ms },
        served_ms: w.iter().find(|l| l.text == "ready: serving").map(|l| l.t_ms),
        fell_back: w.iter().any(|l| l.text.starts_with("ready: no bus.serve")),
        running_ms: running.since_ms,
        early,
    }
}

/// The gate held in `w`: `starting` from the spawn until the service served (≥ its 3 s delay),
/// `running` from that moment; a request sent before it served found no handler.
/// Returns whether the early request landed inside the window (else: it was late, no claim).
fn check_gate(w: &Window, sup: &[LogLine]) -> bool {
    let served = w.served_ms.expect("served");
    println!("pid {}: starting at {} ms, served at +{} ms, running at +{} ms; early request {:?}", w.pid, w.started_ms, served - w.started_ms, w.running_ms.saturating_sub(w.started_ms), w.early.as_ref().map(|(s, d, r)| (s.saturating_sub(w.started_ms), d.saturating_sub(w.started_ms), r.as_ref().map_err(|e| e.message.clone()))));
    assert!(served >= w.started_ms + DELAY_MS, "served {} ms after the spawn, the service waits {DELAY_MS} ms after hello: {sup:?}", served - w.started_ms);
    // `running` is set by the serve itself (then the line is logged): same moment, not before
    assert!(w.running_ms >= w.started_ms + DELAY_MS && w.running_ms <= served, "running at +{} ms, served at +{} ms: {w:?}", w.running_ms - w.started_ms, served - w.started_ms);
    match &w.early {
        Some((_, _, Err(e))) => {
            assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
            assert!(e.message.contains("no handler"), "{e:?}");
            true
        }
        // answered: only possible when it reached the service after it served
        Some((_, done, Ok(_))) => {
            assert!(*done >= served, "a request answered at {done} ms before the service served at {served} ms: {w:?}");
            false
        }
        None => false,
    }
}

/// A service that serves 3 s after its hello shows `starting` (with a pid)
/// for that window; requests in it find no handler; `apply` returns only
/// once it is `running`, and the first request after `apply` is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_until_the_service_serves_and_apply_waits_for_ready() {
    // f65: one exec of the binary first, so macOS's first-exec assessment of a fresh build (seconds
    // under load) is not inside the server's 5 s ready_wait
    let warm = std::process::Command::new(SERVICE).env_remove("MMUX_APP_SOCKET").env("FAKE_SERVICE", "warm").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().expect("fake-service");
    assert_eq!(warm.code(), Some(2), "fake-service without an app socket exits 2");
    let f = Arc::new(FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas"), MachineSpec::new("forge")], network: None, mac: true }).await.expect("start"));
    let root = f.root_dir();
    let dir = stage(Path::new(FIXTURE), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let mut ev = f.client("atlas").await.unwrap();
    ev.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: vec!["app.instance".into()] }).await;

    let install = tokio::spawn({
        let (f, p) = (f.clone(), dir.path().to_owned());
        async move {
            let r = f.install(&p).await;
            (r, mmuxd::now_ms())
        }
    });
    let first = observe(&f, &mut ev, 0).await;
    let (report, applied_ms) = install.await.unwrap();
    let report = report.expect("install");
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");
    // apply returns only once the server is running (whatever made it running)
    assert!(applied_ms >= first.running_ms, "apply returned at {applied_ms}, the server ran from {}: {first:?}", first.running_ms);
    let st = f.status("atlas", Some("slowready")).await.unwrap();
    assert_eq!(st.iter().map(|i| (i.role.as_str(), i.state)).collect::<Vec<_>>(), [("server", InstanceState::Running)]);
    let sup = sup_lines(&f, "atlas", "server").await;

    // the gate: on the install's window when the service served in time, else on a restart's
    let mut denied = false;
    if first.served() {
        denied = check_gate(&first, &sup);
        // after apply: the very next request is answered
        let r = f.request_as("forge", "slowready", "worker", "role:slowready/server", "echo.now", json!(2)).await.expect("answered right after apply");
        assert_eq!(r["node"], "atlas");
    } else {
        println!("install window: the server did not serve within ready_wait (5 s from its hello; load): {first:?}; the gate is checked on restarts");
    }

    // the worker declares no serve: running from the spawn on
    let w = f.status("forge", Some("slowready")).await.unwrap();
    assert_eq!(w.iter().filter(|i| i.role == "worker").map(|i| (i.role.as_str(), i.state)).collect::<Vec<_>>(), [("worker", InstanceState::Running)]);

    // a role that declares serve but never serves: `running` after ready_wait_ms (5 s), with a log line; apply waited for it
    let mute = w.iter().find(|i| i.role == "mute").unwrap_or_else(|| panic!("{w:?}"));
    assert_eq!(mute.state, InstanceState::Running, "{w:?}");
    assert!(applied_ms >= mute.since_ms, "apply returned at {applied_ms}, before mute's ready_wait ran out at {}", mute.since_ms);
    let mute_sup = sup_lines(&f, "forge", "mute").await;
    let started = mute_sup.iter().find(|l| l.text.starts_with("started pid ")).map(|l| l.t_ms).unwrap_or_else(|| panic!("{mute_sup:?}"));
    let late = mute_sup.iter().find(|l| l.text == "ready: no bus.serve within 5 s; running anyway").map(|l| l.t_ms).unwrap_or_else(|| panic!("{mute_sup:?}"));
    assert!(late >= started + 5_000, "mute ran at +{} ms: {mute_sup:?}", late - started);

    // a restart goes through starting again (and, when the install's window could not, shows the gate)
    let mut restarts = 0;
    loop {
        restarts += 1;
        f.client("atlas").await.unwrap().call::<mmux_proto::fleet::m::AppRestart>(&mmux_proto::fleet::AppTargetParams { app: "slowready".into(), role: Some("server".into()) }).await.unwrap().unwrap();
        let w = observe(&f, &mut ev, restarts).await;
        if w.served() {
            denied |= check_gate(&w, &sup_lines(&f, "atlas", "server").await);
            let r = f.request_as("forge", "slowready", "worker", "role:slowready/server", "echo.now", json!(3)).await.expect("answered once running");
            assert_eq!(r["node"], "atlas");
        } else {
            println!("restart {restarts}: no serve within ready_wait (load): {w:?}");
        }
        if denied || restarts >= MAX_RESTARTS {
            break;
        }
    }
    assert!(denied, "no window showed a request refused while starting ({restarts} restarts): events {:?}", events_of(&ev, "server"));

    // no process left
    f.shutdown().await;
    drop(f);
    assert!(wait_for(T, || procs_under(&root).is_empty()).await, "left running: {}", procs_under(&root));
}

const HELLO_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/slow-hello-app");
/// The `late` role's `FAKE_HELLO_DELAY_MS` (fixture): it says app.hello 1.5 s after its spawn.
const HELLO_DELAY_MS: u64 = 1_500;
/// The supervisor's default ready_wait_ms.
const READY_WAIT_MS: u64 = 5_000;

/// f43 (f65 note): a role that declares serve but never serves goes `running` ready_wait (5 s) after
/// its app.hello, not after the spawn: a service slow to start is not shown `running` before it could
/// have served. f43 (f40 note): the service's SDK `app.log` line is in `app.logs` (err stream for warn).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ready_wait_counts_from_hello_and_sdk_log_lines_reach_app_logs() {
    let warm = std::process::Command::new(SERVICE).env_remove("MMUX_APP_SOCKET").env("FAKE_SERVICE", "warm").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().expect("fake-service");
    assert_eq!(warm.code(), Some(2), "fake-service without an app socket exits 2");
    let f = FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas")], network: None, mac: true }).await.expect("start");
    let root = f.root_dir();
    let dir = stage(Path::new(HELLO_FIXTURE), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let report = f.install(dir.path()).await.expect("install");
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");
    // one process window per try: a hello that came within ready_wait of the spawn shows the rule; a hello
    // later than that (load) is the no-hello path (running ready_wait after the spawn), checked, then restart
    let mut restarts = 0;
    loop {
        let st = f.status("atlas", Some("slowhello")).await.unwrap();
        assert_eq!(st.iter().map(|i| (i.role.as_str(), i.state)).collect::<Vec<_>>(), [("late", InstanceState::Running)]);
        let pid = st[0].pid.expect("running has a pid");
        let lines = f.logs("atlas", "slowhello", "late").await.unwrap().lines;
        let from = lines.iter().position(|l| l.stream == LogStream::Sup && l.text.starts_with(&format!("started pid {pid} "))).unwrap_or_else(|| panic!("no `started pid {pid}`: {lines:?}"));
        let mine = &lines[from..];
        let sup: Vec<&LogLine> = mine.iter().filter(|l| l.stream == LogStream::Sup).collect();
        let at = |p: &str| sup.iter().find(|l| l.text.starts_with(p)).map(|l| l.t_ms);
        let (started, late) = (at("started pid ").unwrap(), at("ready: no bus.serve within 5 s").unwrap_or_else(|| panic!("no fallback line: {sup:?}")));
        match at("hello").filter(|h| *h < started + READY_WAIT_MS) {
            Some(hello) => {
                println!("late (restart {restarts}): hello at +{} ms, running at +{} ms after the spawn", hello - started, late - started);
                // `started` is stamped after the spawn returns: the child's own 1.5 s can begin a few ms before it (#33: +1499)
                assert!(hello + 50 >= started + HELLO_DELAY_MS, "hello at +{} ms, the service waits {HELLO_DELAY_MS} ms: {sup:?}", hello - started);
                assert!(late + 50 >= hello + READY_WAIT_MS, "running {} ms after hello (ready_wait {READY_WAIT_MS} ms counts from hello): {sup:?}", late.saturating_sub(hello));
                assert!(st[0].since_ms + 50 >= hello + READY_WAIT_MS, "running since {} < hello {hello} + {READY_WAIT_MS}", st[0].since_ms);
                // the SDK log line: in the same ring as stdout/stderr, warn on the err stream, after the hello
                let logged = mine.iter().find(|l| l.text == "warn: late says hi").unwrap_or_else(|| panic!("SDK app.log line not in app.logs: {mine:?}"));
                assert_eq!(logged.stream, LogStream::Err, "{logged:?}");
                assert!(logged.t_ms >= hello, "{mine:?}");
                break;
            }
            None => {
                // no hello within ready_wait of the spawn: running ready_wait after the spawn (a process that never says hello)
                println!("late (restart {restarts}): no hello within {READY_WAIT_MS} ms of the spawn (load); running at +{} ms", late - started);
                assert!(late + 50 >= started + READY_WAIT_MS, "{sup:?}");
            }
        }
        restarts += 1;
        assert!(restarts <= 3, "no window with a hello within {READY_WAIT_MS} ms of the spawn in 3 restarts");
        f.client("atlas").await.unwrap().call::<mmux_proto::fleet::m::AppRestart>(&mmux_proto::fleet::AppTargetParams { app: "slowhello".into(), role: Some("late".into()) }).await.unwrap().unwrap();
        let ok = {
            let end = tokio::time::Instant::now() + T + Duration::from_secs(10);
            loop {
                let s = f.status("atlas", Some("slowhello")).await.unwrap();
                if s.iter().any(|i| i.restarts == restarts && i.state == InstanceState::Running) { break true }
                if tokio::time::Instant::now() >= end { break false }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        assert!(ok, "late not running again after restart {restarts}");
    }
    f.shutdown().await;
    drop(f);
    assert!(wait_for(T, || procs_under(&root).is_empty()).await, "left running: {}", procs_under(&root));
}
