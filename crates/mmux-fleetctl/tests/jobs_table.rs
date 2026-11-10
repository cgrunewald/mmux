//! `mmux apps jobs`: the table `format_jobs_at` prints (pure; times in UTC here).
//!
//! cargo test -p mmux-fleetctl --test jobs_table

use mmux_fleet::schedule::TimeZone;
use mmux_fleetctl::{
    api::{AppHealth, AppStatus, FleetStatus},
    status::{format_history_at, format_jobs_at, format_run_log},
};
use mmux_proto::fleet::{AppLogsResult, InstanceState, InstanceStatus, JobRun, JobStatus, LogLine, LogStream};

/// 2025-12-10 10:00:00 UTC.
const NOW: u64 = 1_765_360_800_000;
const H: u64 = 3_600_000;
/// 2025-12-10 03:00 UTC.
const SLOT: u64 = NOW - 7 * H;

fn run(trigger: &str, result: &str, exit: Option<i32>, started: u64, took: u64, reason: Option<&str>) -> JobRun {
    JobRun { id: "01J".into(), slot_ms: SLOT, started_ms: started, finished_ms: Some(started + took), duration_ms: Some(took), exit, result: result.into(), trigger: trigger.into(), reason: reason.map(str::to_owned), ..Default::default() }
}

fn inst(node: &str, state: InstanceState, jitter: u64, last: Option<JobRun>, last_skip: Option<JobRun>) -> InstanceStatus {
    InstanceStatus {
        app: "backup".into(),
        role: "nightly".into(),
        node: node.into(),
        state,
        job: Some(Box::new(JobStatus { cron: "0 3 * * *".into(), tz: "UTC".into(), text: "every day at 03:00 UTC".into(), next_ms: Some(SLOT + 24 * H + jitter), jitter_ms: jitter, last, last_skip, runs: 4, ..Default::default() })),
        ..Default::default()
    }
}

#[test]
fn jobs_table_rows_and_notes() {
    let s = FleetStatus {
        apps: vec![AppStatus {
            name: "backup".into(),
            instances: vec![
                inst("devbox-1", InstanceState::Scheduled, 120_000, Some(run("scheduled", "ok", Some(0), SLOT + 120_000, 74_000, None)), None),
                inst("devbox-2", InstanceState::Failed, 240_000, Some(run("caught_up", "failed", Some(2), SLOT + 2 * H, 3_000, Some("missed 1 run: the machine slept or its clock jumped ahead (2h unaccounted)"))), None),
                inst("devbox-3", InstanceState::Scheduled, 0, None, Some(run("scheduled", "skipped", None, SLOT, 0, Some("run 01H is still going (overlap = skip)")))),
                // a service instance is not a job row
                InstanceStatus { app: "backup".into(), role: "web".into(), node: "atlas".into(), state: InstanceState::Running, ..Default::default() },
            ],
            health: AppHealth::Failed,
            ..Default::default()
        }],
        nodes: Vec::new(),
    };
    let out = format_jobs_at(&s, NOW, &TimeZone::UTC);
    let want = "\
JOB                      SCHEDULE                NEXT                   LAST RUN               RESULT           TOOK
backup/nightly@devbox-1  every day at 03:00 UTC  Dec 11 03:02 (in 17h)  Dec 10 03:02 (6h ago)  ok               1m 14s
backup/nightly@devbox-2  every day at 03:00 UTC  Dec 11 03:04 (in 17h)  Dec 10 05:00 (5h ago)  failed (exit 2)  3s
  └ caught up run: missed 1 run: the machine slept or its clock jumped ahead (2h unaccounted)
backup/nightly@devbox-3  every day at 03:00 UTC  Dec 11 03:00 (in 17h)  never                  -                -
  └ skipped Dec 10 03:00: run 01H is still going (overlap = skip)
";
    assert_eq!(out, want, "\n{out}");
    assert_eq!(format_jobs_at(&FleetStatus::default(), NOW, &TimeZone::UTC), "", "no jobs: nothing");
}

#[test]
fn history_table_and_run_log() {
    let mut a = run("scheduled", "ok", Some(0), SLOT + 120_000, 74_000, None);
    (a.id, a.role, a.node, a.log, a.log_bytes) = ("01JA".into(), "nightly".into(), "devbox-1".into(), Some("01JA.log".into()), 12_800);
    let mut b = run("caught_up", "timeout", None, SLOT + 2 * H, 1_800_000, Some("timed out after 30 minutes"));
    (b.id, b.role, b.node, b.signal, b.log, b.log_bytes, b.truncated) = ("01JB".into(), "nightly".into(), "devbox-2".into(), Some(15), Some("01JB.log".into()), 3_000_000, true);
    let mut c = run("scheduled", "skipped", None, SLOT, 0, Some("run 01JA is still going (overlap = skip)"));
    (c.id, c.role, c.node) = ("01JC".into(), "nightly".into(), "devbox-1".into());
    let out = format_history_at(&[a.clone(), b, c], "backup", NOW, &TimeZone::UTC);
    let want = "\
RUN   JOB                      WHY        SLOT          STARTED       RESULT               TOOK     OUTPUT
01JA  backup/nightly@devbox-1  scheduled  Dec 10 03:00  Dec 10 03:02  ok                   1m 14s   12.5 KB
01JB  backup/nightly@devbox-2  catch-up   Dec 10 03:00  Dec 10 05:00  timeout (signal 15)  30m 00s  2.9 MB (cut)
  └ timed out after 30 minutes
01JC  backup/nightly@devbox-1  scheduled  Dec 10 03:00  Dec 10 03:00  skipped              -        -
  └ run 01JA is still going (overlap = skip)
";
    assert_eq!(out, want, "\n{out}");
    let log = AppLogsResult {
        lines: vec![
            LogLine { seq: 1, t_ms: 1, stream: LogStream::Sup, text: "run 01JA started pid 4242".into() },
            LogLine { seq: 2, t_ms: 2, stream: LogStream::Out, text: "token=***".into() },
            LogLine { seq: 3, t_ms: 3, stream: LogStream::Err, text: "warning: slow".into() },
        ],
        run: Some(JobRun { version: "5f2c9a1e".into(), ..a }),
        ..Default::default()
    };
    let want = "\
run 01JA of backup/nightly@devbox-1: ok (scheduled) at Dec 10 03:02, exit 0, 1m 14s; version 5f2c9a1e
sup| run 01JA started pid 4242
token=***
err| warning: slow
";
    assert_eq!(format_run_log(&log, "backup", &TimeZone::UTC), want);
    assert!(format_run_log(&AppLogsResult::default(), "backup", &TimeZone::UTC).contains("no stored output"));
}
