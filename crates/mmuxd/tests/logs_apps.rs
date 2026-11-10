//! Debug logging of fleet apps: a scheduled job's run finishing and a failed
//! bundle install each leave a structured tracing event (the trail a user's
//! daemon log needs). Each test fails if its event is removed.

mod common;

use std::{collections::BTreeMap, sync::Arc};

use common::logcap;
use mmux_fleet::{RunDecl, Schedule};
use mmux_proto::fleet::{BundleCommitParams, BundleEntry};
use mmuxd::apps::{bundles::BundleStore, jobs::Jobs, supervisor::InstanceSpec};
use tracing::Level;

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmlog").tempdir_in("/tmp").unwrap() }

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_job_run_logs_its_exit_and_duration() {
    logcap::install();
    let dir = tmp();
    let root = dir.path();
    let bundle = root.join("bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("job.sh"), "exit 0\n").unwrap();
    let spec = InstanceSpec {
        app: "logjobapp".into(),
        role: "nightly".into(),
        version: "abcd1234".into(),
        dir: bundle,
        service: RunDecl { exec: vec!["sh".into(), "job.sh".into()], ..Default::default() }.as_service(),
        env: BTreeMap::new(),
        socket: root.join("app.sock"),
        state_dir: root.join("state/apps/logjobapp/data"),
        ready_gate: false,
    };
    let jobs = Jobs::new(root.join("state/apps"), root.join("mmuxd.sock"), Arc::new(|| "atlas".to_owned()), 300);
    jobs.ensure(spec, Schedule { cron: "0 3 * * *".into(), tz: Some("UTC".into()), ..Default::default() });
    let run = jobs.fire_now("logjobapp", "nightly").unwrap();
    assert_eq!(run.outcome, "started");
    let ev = logcap::wait_for(15, "job run finished (logjobapp)", |e| e.message == "job run finished" && e.field("app") == Some("logjobapp")).await;
    assert_eq!(ev.level, Level::INFO);
    assert_eq!(ev.field("role"), Some("nightly"));
    assert_eq!(ev.field("exit"), Some("0"));
    assert_eq!(ev.field("result"), Some("ok"));
    assert!(ev.field("dur_ms").is_some_and(|d| d.parse::<u64>().is_ok()), "{ev:?}");
    assert_eq!(ev.field("run"), Some(run.run.as_str()), "inherits the job_run span: {ev:?}");
    assert!(logcap::find(|e| e.message == "job run started" && e.field("app") == Some("logjobapp")).len() == 1);
    jobs.shutdown_all().await;
}

#[test]
fn a_failed_bundle_install_logs_the_app_and_the_error() {
    logcap::install();
    let dir = tmp();
    let store = BundleStore::open(dir.path());
    // one file whose chunk was never put: the commit is refused (bundle_missing)
    let sha = "ab".repeat(32);
    let files = vec![BundleEntry { path: "app.toml".into(), mode: 0o644, size: 3, chunks: vec![sha] }];
    let tree = mmuxd::apps::bundles::tree_sha(&files);
    let err = store.commit(&BundleCommitParams { app: "logfailapp".into(), version: "1".into(), files, tree }).unwrap_err();
    let ev = logcap::find(|e| e.message == "bundle commit failed" && e.field("app") == Some("logfailapp"));
    assert_eq!(ev.len(), 1, "{:?}", logcap::find(|_| true));
    assert_eq!(ev[0].level, Level::WARN);
    assert!(ev[0].field("err").is_some_and(|e| e.contains("missing") && e.contains(&err.message)), "{:?}", ev[0]);
}
