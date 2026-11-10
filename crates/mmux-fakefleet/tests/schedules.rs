//! Scheduled jobs across a fake fleet (docs/apps.md §15) with one injected clock
//! (`FakeFleet::fake_clock`): the job fires only on the machines it is placed on, each at the
//! slot + its own jitter; `apps run` fires it now; a simulated sleep is caught up once or skipped.
//! No sleeps on the schedule: the tests move the clock and wait for conditions.
//!
//! cargo test -p mmux-fakefleet --test schedules

use std::time::Duration;

use mmux_fakefleet::{wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::fleet::{InstanceState, InstanceStatus, JobStatus};

/// 2025-12-10 02:00:00 UTC.
const T0: u64 = 1_765_332_000_000;
/// 03:00 that day.
const SLOT: u64 = T0 + 3_600_000;

const BACKUP: &str = r#"name = "backup"
version = "0.1.0"

[roles.nightly]
place    = { every = true, where = ["label:devbox"] }
schedule = { cron = "0 3 * * *", tz = "UTC", jitter = "5m", catch_up = "once", overlap = "skip", timeout = "30m" }
run      = { exec = ["sh", "job.sh"] }
"#;

const HOURLY: &str = r#"name = "hourly"
version = "0.1.0"

[roles.once]
place    = { count = 1, where = ["node:devbox-1"] }
schedule = { cron = "@hourly", tz = "UTC", catch_up = "once" }
run      = { exec = ["sh", "job.sh"] }

[roles.skip]
place    = { count = 1, where = ["node:devbox-1"] }
schedule = { cron = "@hourly", tz = "UTC", catch_up = "skip" }
run      = { exec = ["sh", "job.sh"] }
"#;

const JOB: &str = "echo \"ran $MMUX_JOB_TRIGGER on $MMUX_NODE slot $MMUX_JOB_SLOT_MS\"\n";

fn app_dir(toml: &str) -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("mmjob").tempdir_in("/tmp").unwrap();
    std::fs::write(d.path().join("app.toml"), toml).unwrap();
    std::fs::write(d.path().join("job.sh"), JOB).unwrap();
    d
}

async fn fleet() -> FakeFleet {
    let machines = vec![MachineSpec::labels("devbox-1", &["devbox"]), MachineSpec::labels("devbox-2", &["devbox"]), MachineSpec::new("mac-mini")];
    let f = FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("start");
    f.ctl().set_wait_running(T);
    f
}

async fn inst(f: &FakeFleet, node: &str, app: &str, role: &str) -> Option<InstanceStatus> { f.status(node, Some(app)).await.ok()?.into_iter().find(|i| i.role == role) }
async fn job(f: &FakeFleet, node: &str, app: &str, role: &str) -> JobStatus { *inst(f, node, app, role).await.and_then(|i| i.job).unwrap_or_else(|| panic!("no job {app}/{role} on {node}")) }

/// Until every node's scheduler has looked at the clock after a move.
async fn settle(f: &FakeFleet, before: &[(String, u64)]) {
    for (n, b) in before {
        let jobs = f.daemon(n).apps.jobs.clone();
        assert!(wait_for(T, || jobs.looks() > *b).await, "{n}: the scheduler never looked again");
    }
}
/// Scheduler passes per node that has jobs (a node with none runs no scheduler).
fn looks(f: &FakeFleet) -> Vec<(String, u64)> { f.nodes().into_iter().filter(|n| !f.daemon(n).apps.jobs.status().is_empty()).map(|n| (n.clone(), f.daemon(&n).apps.jobs.looks())).collect() }

async fn wait_job(f: &FakeFleet, node: &str, app: &str, role: &str, what: &str, ok: impl Fn(&JobStatus) -> bool) -> JobStatus {
    let end = tokio::time::Instant::now() + T;
    loop {
        let j = job(f, node, app, role).await;
        if ok(&j) {
            return j;
        }
        assert!(tokio::time::Instant::now() < end, "{node}: {what}: {j:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_fires_only_on_placed_machines_at_slot_plus_jitter_and_apps_run_fires_now() {
    let f = fleet().await;
    let clock = f.fake_clock(T0);
    let dir = app_dir(BACKUP);
    f.install(dir.path()).await.expect("install");
    f.wait_running("backup", T).await.expect("scheduled");

    // placed on the devboxes only
    assert!(inst(&f, "mac-mini", "backup", "nightly").await.is_none(), "mac-mini is not labelled devbox");
    let off = |n: &str| mmux_fleet::schedule::jitter_offset_ms("backup", "nightly", n, 300_000);
    for n in ["devbox-1", "devbox-2"] {
        let i = inst(&f, n, "backup", "nightly").await.unwrap();
        assert_eq!(i.state, InstanceState::Scheduled);
        let j = i.job.unwrap();
        assert_eq!((j.next_ms, j.jitter_ms, j.text.as_str()), (Some(SLOT + off(n)), off(n), "every day at 03:00 UTC"));
        assert!(j.last.is_none());
    }
    let (first, second) = if off("devbox-1") <= off("devbox-2") { ("devbox-1", "devbox-2") } else { ("devbox-2", "devbox-1") };

    // 03:00 + the earlier jitter: only that machine runs, at exactly that time
    let b = looks(&f);
    clock.advance_to(SLOT + off(first));
    settle(&f, &b).await;
    let j = wait_job(&f, first, "backup", "nightly", "fired", |j| j.last.as_ref().is_some_and(|r| r.result == "ok")).await;
    let r = j.last.unwrap();
    assert_eq!((r.slot_ms, r.started_ms, r.trigger.as_str()), (SLOT, SLOT + off(first), "scheduled"));
    if off(first) != off(second) {
        assert!(job(&f, second, "backup", "nightly").await.last.is_none(), "{second} fires at its own jitter");
    }
    assert!(f.out_lines(first, "backup", "nightly").await.iter().any(|l| l == &format!("ran scheduled on {first} slot {SLOT}")));

    // then the other one
    let b = looks(&f);
    clock.advance_to(SLOT + off(second));
    settle(&f, &b).await;
    let r = wait_job(&f, second, "backup", "nightly", "fired", |j| j.last.as_ref().is_some_and(|r| r.result == "ok")).await.last.unwrap();
    assert_eq!((r.slot_ms, r.started_ms), (SLOT, SLOT + off(second)));
    let next = job(&f, first, "backup", "nightly").await.next_ms;
    assert_eq!(next, Some(SLOT + 86_400_000 + off(first)), "tomorrow");
    assert!(f.daemon("mac-mini").apps.jobs.status().is_empty(), "nothing ever scheduled on mac-mini");

    // apps run: now, on one machine, through the controller (`mmux apps run backup.nightly --on …`)
    let out = f.ctl().run_job("backup", "nightly", "devbox-1").await.expect("app.run");
    assert_eq!((out.node.as_str(), out.outcome.as_str()), ("devbox-1", "started"));
    let j = wait_job(&f, "devbox-1", "backup", "nightly", "manual run", |j| j.last.as_ref().is_some_and(|r| r.trigger == "manual" && r.result == "ok")).await;
    assert_eq!(j.last.unwrap().id, out.run);
    assert_eq!(j.runs, 2);
    assert_eq!(job(&f, "devbox-2", "backup", "nightly").await.runs, 1, "--on devbox-1 only");
    let err = f.ctl().run_job("backup", "nightly", "mac-mini").await.expect_err("not placed there");
    assert!(err.to_string().contains("no scheduled job"), "{err}");

    // apps rm: the schedule goes away
    f.ctl().remove("backup").await.expect("rm");
    assert!(wait_for(T, || f.daemon("devbox-1").apps.jobs.status().is_empty()).await, "rm removes the job");
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catch_up_once_vs_skip_across_a_sleep() {
    let f = fleet().await;
    let clock = f.fake_clock(T0 + 30_000); // 02:00:30
    let dir = app_dir(HOURLY);
    f.install(dir.path()).await.expect("install");
    f.wait_running("hourly", T).await.expect("scheduled");
    let b = looks(&f);
    clock.advance(1_000); // a normal look, so the scheduler has a wall/monotonic baseline
    settle(&f, &b).await;

    // the machine sleeps 3 h: wall time moves, monotonic time does not (03:00, 04:00, 05:00 missed)
    let b = looks(&f);
    clock.suspend(3 * 3_600_000);
    settle(&f, &b).await;

    let once = wait_job(&f, "devbox-1", "hourly", "once", "caught up", |j| j.last.as_ref().is_some_and(|r| r.result == "ok")).await;
    let r = once.last.unwrap();
    assert_eq!((r.trigger.as_str(), r.slot_ms, once.runs), ("caught_up", T0 + 3 * 3_600_000, 1), "one run for the 3 missed slots");
    let why = r.reason.unwrap();
    assert!(why.starts_with("missed 3 runs: the machine slept or its clock jumped ahead"), "{why}");

    let skip = wait_job(&f, "devbox-1", "hourly", "skip", "skipped", |j| j.last_skip.is_some()).await;
    assert!(skip.last.is_none() && skip.runs == 0, "catch_up = skip runs nothing: {skip:?}");
    let why = skip.last_skip.unwrap().reason.unwrap();
    assert!(why.contains("missed 3 runs") && why.contains("catch_up = skip"), "{why}");
    // both are back on schedule: 06:00
    for role in ["once", "skip"] {
        assert_eq!(job(&f, "devbox-1", "hourly", role).await.next_ms, Some(T0 + 4 * 3_600_000), "{role}");
    }
    f.shutdown().await;
}
