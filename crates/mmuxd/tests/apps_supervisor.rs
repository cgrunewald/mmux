//! f09 supervisor (harness/apps/CONTRACTS.md §7.1, §7.3, §13 `crash_loop`):
//! restart policies, backoff, crash loop, health, limits, logs, stop,
//! concurrency and env, driven with the shell fixtures in
//! `tests/fixtures/apps/` (no network beyond a 127.0.0.1 listener).
//!
//! ```text
//!  test ─► Supervisor::with_opts(shrunk timings) ─► /bin/sh fixtures/apps/<x>.sh
//!            │ EmitFn ─► recorded app.instance statuses
//!            └ runs() / logs() / status()  ─► assertions
//!  every test ends with finish(): shutdown_all + no process left in any group it started
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_fleet::{Health, Limits, Restart, Service};
use mmux_proto::fleet::{reason, InstanceState, InstanceStatus, LogLine, LogStream};
use mmuxd::apps::supervisor::{HealthProbe, InstanceSpec, RunRecord, Supervisor, SupervisorOpts, LOG_RING_BYTES, MAX_LINE};

const APP: &str = "demo";
const WAIT: Duration = Duration::from_secs(15);

fn fixture(name: &str) -> String { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/apps").join(name).to_string_lossy().into_owned() }

/// Shrunk timings: backoff 50 ms, health every 100 ms after 100 ms, push
/// window 300 ms, RSS every 100 ms, stop grace 2 s. Emit gap stays 250 ms.
fn fast() -> SupervisorOpts {
    SupervisorOpts {
        backoff_base_ms: 50,
        backoff_max_ms: 2_000,
        healthy_reset_ms: 60_000,
        health_every_ms: 100,
        health_timeout_ms: 1_000,
        health_grace_ms: 100,
        push_window_ms: 300,
        rss_every_ms: 100,
        stop_grace_ms: 2_000,
        ..SupervisorOpts::default()
    }
}

struct T {
    dir: tempfile::TempDir,
    sup: Arc<Supervisor>,
    events: Arc<Mutex<Vec<(Instant, InstanceStatus)>>>,
}

fn setup(opts: SupervisorOpts) -> T {
    let dir = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let sup = Supervisor::with_opts(dir.path().join("mmuxd.sock"), Arc::new(|| "n1".to_owned()), opts);
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    // f43: stamp before taking the lock (the stamp is the emit time, not the lock wait)
    sup.set_emit(Arc::new(move |s: &InstanceStatus| {
        let at = Instant::now();
        ev.lock().unwrap().push((at, s.clone()))
    }));
    T { dir, sup, events }
}

impl T {
    fn path(&self, p: &str) -> PathBuf { self.dir.path().join(p) }

    fn spec(&self, role: &str, script: &str, args: &[&str], restart: Restart) -> InstanceSpec {
        let mut exec = vec!["/bin/sh".to_owned(), fixture(script)];
        exec.extend(args.iter().map(|a| a.to_string()));
        InstanceSpec {
            app: APP.into(),
            role: role.into(),
            version: "v1".into(),
            dir: self.dir.path().to_owned(),
            service: Service { exec, restart, ..Default::default() },
            socket: self.path(&format!("{APP}.{role}.sock")),
            state_dir: self.path("state/data"),
            ..Default::default()
        }
    }

    fn st(&self, role: &str) -> InstanceStatus { self.sup.status().into_iter().find(|s| s.role == role).expect("instance") }
    fn runs(&self, role: &str) -> Vec<RunRecord> { self.sup.runs(APP, role) }

    fn logs(&self, role: &str) -> Vec<LogLine> {
        let (mut out, mut since) = (Vec::new(), 0);
        loop {
            let page = self.sup.logs(APP, role, since, 0).expect("instance");
            if page.lines.is_empty() {
                return out;
            }
            since = page.next_seq;
            out.extend(page.lines);
        }
    }

    fn log_text(&self, role: &str) -> String { self.logs(role).iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n") }

    /// Stop everything, then prove no process of any group this test
    /// started is left (the leakcheck idea: group membership, via ps).
    async fn finish(self, extra_pids: &[u32]) {
        let t0 = Instant::now();
        self.sup.shutdown_all().await;
        assert!(t0.elapsed() < Duration::from_secs(7), "shutdown_all took {:?}", t0.elapsed());
        let mut groups: BTreeSet<u32> = extra_pids.iter().copied().collect();
        // every `*pids` file a fixture wrote
        for e in std::fs::read_dir(self.dir.path()).unwrap().flatten() {
            if e.file_name().to_string_lossy().ends_with("pids") {
                groups.extend(pids_in(&e.path()));
            }
        }
        for s in self.sup.status() {
            assert_eq!(s.state, InstanceState::Stopped, "{s:?}");
            groups.extend(self.sup.runs(APP, &s.role).iter().filter_map(|r| r.pid));
        }
        let leaks = wait_for(Duration::from_secs(3), || {
            let left = group_members(&groups);
            left.is_empty().then_some(()).ok_or(left)
        })
        .await;
        if let Err(left) = leaks {
            for (pid, _, _) in &left {
                unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
            }
            panic!("leaked processes: {left:?}");
        }
    }
}

/// `(pid, pgid, command)` of every process whose group is in `groups`.
fn group_members(groups: &BTreeSet<u32>) -> Vec<(u32, u32, String)> {
    let out = std::process::Command::new("ps").args(["-axo", "pid=,pgid=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid: u32 = f.next()?.parse().ok()?;
            let pg: u32 = f.next()?.parse().ok()?;
            groups.contains(&pg).then(|| (pid, pg, f.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

fn alive(pid: u32) -> bool { unsafe { libc::kill(pid as i32, 0) == 0 } }

/// Poll `f` every 20 ms until it returns `Ok`, or give its last `Err` after `limit`.
async fn wait_for<R, E>(limit: Duration, mut f: impl FnMut() -> Result<R, E>) -> Result<R, E> {
    let t0 = Instant::now();
    loop {
        match f() {
            Ok(r) => return Ok(r),
            Err(e) if t0.elapsed() > limit => return Err(e),
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    if wait_for(WAIT, || f().then_some(()).ok_or(())).await.is_err() {
        panic!("timed out waiting for {what}");
    }
}

fn pids_in(file: &Path) -> Vec<u32> { std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect() }

/// Gap between the end of run `i` and the start of run `i + 1`.
fn gap(runs: &[RunRecord], i: usize) -> u64 { runs[i + 1].started_ms - runs[i].exited_ms.unwrap() }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_policies_always_on_failure_never() {
    let t = setup(fast());
    t.sup.ensure(t.spec("always", "exit_with.sh", &["0"], Restart::Always)).await.unwrap();
    t.sup.ensure(t.spec("clean", "exit_with.sh", &["0"], Restart::OnFailure)).await.unwrap();
    t.sup.ensure(t.spec("fails", "exit_with.sh", &["3"], Restart::OnFailure)).await.unwrap();
    t.sup.ensure(t.spec("never", "exit_with.sh", &["3"], Restart::Never)).await.unwrap();

    // always: a clean exit is restarted (starting → running → backoff → starting …)
    until("always: 3 runs", || t.runs("always").len() >= 3).await;
    assert!(t.runs("always").iter().all(|r| r.exit == Some(0) && r.backoff_ms.is_some()));
    assert!(t.st("always").restarts >= 2);
    // on-failure: a crash is restarted, a clean exit is not (running → stopped)
    until("fails: 2 runs", || t.runs("fails").len() >= 2).await;
    assert!(t.runs("fails").iter().all(|r| r.exit == Some(3)));
    assert!(t.log_text("fails").contains("exited with code 3"), "{}", t.log_text("fails"));
    until("clean: stopped", || t.st("clean").state == InstanceState::Stopped && t.runs("clean").len() == 1).await;
    until("never: stopped", || t.st("never").state == InstanceState::Stopped && t.runs("never").len() == 1).await;
    tokio::time::sleep(Duration::from_millis(400)).await; // 8× the backoff base: nothing restarts
    for (role, code) in [("clean", 0), ("never", 3)] {
        let (st, runs) = (t.st(role), t.runs(role));
        assert_eq!((runs.len(), st.restarts, st.last_exit, st.state), (1, 0, Some(code), InstanceState::Stopped), "{role}: {st:?}");
        assert_eq!(runs[0].backoff_ms, None);
    }
    assert!(t.log_text("clean").contains("not restarting"));
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backoff_gaps_double() {
    let t = setup(SupervisorOpts { backoff_base_ms: 150, backoff_max_ms: 10_000, ..fast() });
    t.sup.ensure(t.spec("crashy", "exit_with.sh", &["1"], Restart::OnFailure)).await.unwrap();
    until("4 runs", || t.runs("crashy").len() >= 4).await;
    let runs = t.runs("crashy");
    for (i, want) in [150u64, 300, 600].into_iter().enumerate() {
        assert_eq!(runs[i].backoff_ms, Some(want), "{runs:?}");
        let g = gap(&runs, i);
        assert!(g + 5 >= want && g <= want + 300, "gap {i} = {g} ms, want {want} ms: {runs:?}");
    }
    assert!(t.log_text("crashy").contains("restart in 300 ms"));
    t.finish(&[]).await;
}

/// The break target: without the reset after a healthy period, run 5 waits
/// 1200 ms instead of the base 150 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn healthy_period_resets_the_backoff() {
    let t = setup(SupervisorOpts { backoff_base_ms: 150, backoff_max_ms: 10_000, healthy_reset_ms: 700, ..fast() });
    let dir = t.dir.path().to_string_lossy().into_owned();
    // runs 1–3 crash at once (150, 300, 600 ms), run 4 is up 1.2 s (> 700 ms) then crashes
    t.sup.ensure(t.spec("svc", "counted.sh", &[&dir, "4", "1.2"], Restart::OnFailure)).await.unwrap();
    until("5 runs", || t.runs("svc").len() >= 5).await;
    let runs = t.runs("svc");
    assert_eq!(runs[2].backoff_ms, Some(600), "{runs:?}");
    assert!(runs[3].exited_ms.unwrap() - runs[3].started_ms >= 1_100, "run 4 was up: {runs:?}");
    assert_eq!(runs[3].backoff_ms, Some(150), "after a healthy period the backoff restarts at the base: {runs:?}");
    assert!(gap(&runs, 3) < 600, "gap {} ms: {runs:?}", gap(&runs, 3));
    assert_eq!(runs[4].backoff_ms, Some(300), "then doubles again: {runs:?}");
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_loop_fails_then_restart_revives() {
    let t = setup(SupervisorOpts { backoff_base_ms: 10, backoff_max_ms: 20, ..fast() });
    let dir = t.dir.path().to_string_lossy().into_owned();
    let spec = t.spec("loop", "flagged.sh", &[&dir], Restart::OnFailure);
    t.sup.ensure(spec.clone()).await.unwrap();
    until("failed", || t.st("loop").state == InstanceState::Failed).await;
    let st = t.st("loop");
    assert_eq!((st.reason.as_deref(), st.last_exit, st.pid), (Some(reason::CRASH_LOOP), Some(1), None), "{st:?}");
    let runs = t.runs("loop");
    assert_eq!(runs.len(), 10, "10 crashes in the window: {runs:?}");
    assert_eq!(runs.last().unwrap().backoff_ms, None);
    assert!(t.log_text("loop").contains("crash loop: 10 crashes"));
    // same version again: stays failed (only app.restart or a new version revive it)
    t.sup.ensure(spec).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!((t.st("loop").state, t.runs("loop").len()), (InstanceState::Failed, 10));

    // app.instance: ≥ 250 ms between non-terminal events (≤ 4/s), failed never dropped and last
    {
        let ev = t.events.lock().unwrap();
        let transitions = 10 * 3; // starting, running, backoff per run
        assert!(ev.len() < transitions / 2, "coalesced: {} events for ~{transitions} transitions", ev.len());
        // f43: InstanceStatus has no emit timestamp (since_ms is when the state was entered), so the
        // stamp is taken in the emit callback, a scheduling delay after the supervisor's own decision.
        // That delay hits one event, never accumulates: assert the ≥ 250 ms spacing between every pair
        // of non-terminal events as span ≥ 250·k − JITTER (k = events apart), not adjacent ≥ 245 ms.
        // GH #14: a loaded CI runner delayed one callback by ~240 ms, so JITTER is one full interval
        // (scaled): far from the 30 uncoalesced transitions this guards against, which come in a few ms.
        let jitter = mmux_testkit::scaled(Duration::from_millis(250));
        let nt: Vec<_> = ev.iter().filter(|e| !matches!(e.1.state, InstanceState::Stopped | InstanceState::Failed)).collect();
        for i in 0..nt.len() {
            for j in i + 1..nt.len() {
                let want = Duration::from_millis(250 * (j - i) as u64).saturating_sub(jitter);
                let span = nt[j].0.duration_since(nt[i].0);
                assert!(span >= want, "events too close: {span:?} for {} gaps (want ≥ {want:?}): {:?} → {:?}", j - i, nt[i].1, nt[j].1);
            }
        }
        let last = &ev.last().unwrap().1;
        assert_eq!((last.state, last.reason.as_deref(), last.node.as_str()), (InstanceState::Failed, Some(reason::CRASH_LOOP), "n1"));
    }

    std::fs::write(t.path("ok"), "").unwrap();
    let before = t.st("loop").restarts;
    t.sup.restart(APP, "loop").await.unwrap(); // failed → starting → running
    until("running again", || t.st("loop").state == InstanceState::Running && t.st("loop").pid.is_some()).await;
    let st = t.st("loop");
    assert!(st.restarts > before && st.reason.is_none(), "{st:?}");
    assert!(alive(st.pid.unwrap()));
    until("running event", || t.events.lock().unwrap().last().is_some_and(|e| e.1.state == InstanceState::Running)).await;
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exec_health_failing_three_times_restarts() {
    let t = setup(fast());
    let mut spec = t.spec("web", "pidfile.sh", &[&t.path("pids").to_string_lossy()], Restart::OnFailure);
    spec.service.health = Health::Exec(vec!["/bin/sh".into(), "-c".into(), "test -f healthy".into()]);
    t.sup.ensure(spec).await.unwrap();
    // running → unhealthy (3 failed checks) → SIGTERM → backoff → starting → running
    until("an unhealthy restart", || t.runs("web").iter().any(|r| r.cause.as_deref() == Some("unhealthy"))).await;
    let r = &t.runs("web")[0];
    assert_eq!((r.cause.as_deref(), r.exit, r.backoff_ms), (Some("unhealthy"), Some(-libc::SIGTERM), Some(50)), "{r:?}");
    let logs = t.log_text("web");
    assert!(logs.contains("(3/3)") && logs.contains("unhealthy after 3 failed checks") && logs.contains("killed by SIGTERM"), "{logs}");
    assert!(t.events.lock().unwrap().iter().any(|e| e.1.state == InstanceState::Unhealthy) || logs.contains("(3/3)"));
    until("restarted", || pids_in(&t.path("pids")).len() >= 2).await;
    // now healthy: stays up, health_ms reported
    std::fs::write(t.path("healthy"), "").unwrap();
    until("health_ms", || t.st("web").health_ms.is_some() && t.st("web").state == InstanceState::Running).await;
    let n = t.runs("web").len();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(t.runs("web").len(), n, "healthy: no more restarts");
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unhealthy_recovers_to_running_when_restart_is_never() {
    let t = setup(fast());
    let mut spec = t.spec("calm", "pidfile.sh", &[&t.path("pids").to_string_lossy()], Restart::Never);
    spec.service.health = Health::Exec(vec!["/bin/sh".into(), "-c".into(), "test -f healthy".into()]);
    t.sup.ensure(spec).await.unwrap();
    until("unhealthy", || t.st("calm").state == InstanceState::Unhealthy).await;
    assert!(t.st("calm").reason.as_deref().is_some_and(|r| r.starts_with("unhealthy")));
    std::fs::write(t.path("healthy"), "").unwrap();
    until("running again", || t.st("calm").state == InstanceState::Running).await; // unhealthy → running
    assert!(t.runs("calm").is_empty(), "never restarted: {:?}", t.runs("calm"));
    assert_eq!(pids_in(&t.path("pids")).len(), 1);
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_health_missing_restarts() {
    let t = setup(fast());
    let mut spec = t.spec("pusher", "pidfile.sh", &[&t.path("pids").to_string_lossy()], Restart::OnFailure);
    spec.service.health = Health::Push;
    t.sup.ensure(spec).await.unwrap();
    until("running", || t.st("pusher").state == InstanceState::Running).await;
    let sup = t.sup.clone();
    let pushing = Arc::new(AtomicBool::new(true));
    let p = pushing.clone();
    let pusher = tokio::spawn(async move {
        while p.load(Ordering::SeqCst) {
            assert!(sup.health_ok(APP, "pusher"));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(1_000)).await; // > 3 push windows
    assert!(t.runs("pusher").is_empty(), "health.ok kept it up: {:?}", t.runs("pusher"));
    assert_eq!(t.st("pusher").state, InstanceState::Running);
    pushing.store(false, Ordering::SeqCst);
    pusher.await.unwrap();
    until("push missing → restart", || t.runs("pusher").iter().any(|r| r.cause.as_deref() == Some("unhealthy"))).await;
    assert!(t.log_text("pusher").contains("no health.ok for"));
    assert!(!t.sup.health_ok(APP, "nope"));
    t.finish(&[]).await;
}

struct FakeProbe {
    ok: AtomicBool,
    calls: AtomicU32,
}

#[async_trait]
impl HealthProbe for FakeProbe {
    async fn request(&self, app: &str, role: &str, topic: &str, _timeout: Duration) -> Result<(), String> {
        assert_eq!((app, role, topic), (APP, "rq", "demo.health"));
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("no reply".into())
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tcp_and_req_health() {
    let t = setup(fast());
    let probe = Arc::new(FakeProbe { ok: AtomicBool::new(true), calls: AtomicU32::new(0) });
    t.sup.set_probe(probe.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut tcp = t.spec("tcp", "pidfile.sh", &[&t.path("tcp.pids").to_string_lossy()], Restart::OnFailure);
    tcp.service.health = Health::Tcp(port);
    let mut rq = t.spec("rq", "pidfile.sh", &[&t.path("rq.pids").to_string_lossy()], Restart::OnFailure);
    rq.service.health = Health::Req("demo.health".into());
    t.sup.ensure(tcp).await.unwrap();
    t.sup.ensure(rq).await.unwrap();
    until("both checked", || t.st("tcp").health_ms.is_some() && t.st("rq").health_ms.is_some()).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(t.runs("tcp").is_empty() && t.runs("rq").is_empty(), "healthy: {:?} {:?}", t.runs("tcp"), t.runs("rq"));
    drop(listener);
    probe.ok.store(false, Ordering::SeqCst);
    until("tcp restart", || t.runs("tcp").iter().any(|r| r.cause.as_deref() == Some("unhealthy"))).await;
    until("req restart", || t.runs("rq").iter().any(|r| r.cause.as_deref() == Some("unhealthy"))).await;
    assert!(probe.calls.load(Ordering::SeqCst) >= 4);
    assert!(t.log_text("tcp").contains(&format!("health tcp:{port}: connect 127.0.0.1:{port}")));
    let mut pids = pids_in(&t.path("tcp.pids"));
    pids.extend(pids_in(&t.path("rq.pids")));
    t.finish(&pids).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_limit_kills_and_restarts() {
    let t = setup(fast());
    let mut spec = t.spec("hog", "alloc.sh", &["96"], Restart::OnFailure);
    spec.service.limits = Limits { memory_mb: Some(32), ..Default::default() };
    t.sup.ensure(spec).await.unwrap();
    until("killed for memory", || t.runs("hog").iter().any(|r| r.cause.as_deref() == Some("memory"))).await;
    let r = t.runs("hog").into_iter().find(|r| r.cause.as_deref() == Some("memory")).unwrap();
    assert_eq!((r.exit, r.backoff_ms.is_some()), (Some(-libc::SIGKILL), true), "{r:?}");
    assert!(t.log_text("hog").contains("over the 32 MB limit (SIGKILL)"), "{}", t.log_text("hog"));
    until("restarted", || t.runs("hog").len() >= 2 || t.st("hog").pid.is_some_and(|p| p != r.pid.unwrap())).await;
    t.finish(&[]).await;
}

/// GitHub #11: `memory_mb` holds a service to its anonymous memory, not its
/// RSS. A process that mmaps and reads a file 4× the limit (git with its pack
/// files) runs on; one that allocates and touches as much is SIGKILLed. Both
/// are this test binary run again as [`memhog_child`].
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_limit_counts_anonymous_memory_not_mmapped_files() {
    const LIMIT_MB: u64 = 32;
    const HOG_MB: u64 = 128;
    let t = setup(fast());
    // the "pack file" sits on disk under target/, not in /tmp (tmpfs on some Linux hosts)
    let packs = tempfile::Builder::new().prefix("mmf-pack").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let pack = packs.path().join("pack.bin");
    std::fs::write(&pack, vec![0x5a_u8; (HOG_MB << 20) as usize]).unwrap();
    let hog = |role: &str, mode: &str| {
        let mut spec = t.spec(role, "alloc.sh", &[], Restart::Never);
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        spec.service.exec = vec![exe, "memhog_child".into(), "--exact".into(), "--ignored".into(), "--test-threads=1".into()];
        spec.service.env = BTreeMap::from([
            ("HOG_MODE".to_owned(), mode.to_owned()),
            ("HOG_MB".to_owned(), HOG_MB.to_string()),
            ("HOG_FILE".to_owned(), pack.to_string_lossy().into_owned()),
            ("HOG_READY".to_owned(), t.path(&format!("{role}.ready")).to_string_lossy().into_owned()),
        ]);
        spec.service.limits = Limits { memory_mb: Some(LIMIT_MB), ..Default::default() };
        spec
    };
    let limit = LIMIT_MB << 20;

    t.sup.ensure(hog("mmap", "mmap")).await.unwrap();
    let mmap_ready = t.path("mmap.ready");
    assert!(mmux_testkit::wait_until_async(mmux_testkit::CAP, || mmap_ready.exists()).await, "mmap child never touched its mapping: {}", t.log_text("mmap"));
    let pid = t.st("mmap").pid.expect("mmap child running");
    // the old reading (RSS) is over the limit: an RSS watchdog would kill it now
    let rss_over = mmux_testkit::wait_until_async(mmux_testkit::CAP, || mmux_plugin_host::process::rss_bytes(pid).is_some_and(|b| b > limit)).await;
    assert!(rss_over, "RSS {:?} never passed {LIMIT_MB} MB", mmux_plugin_host::process::rss_bytes(pid));
    let mem = mmuxd::apps::supervisor::group_memory(pid as i32).expect("group readable");
    assert!(mem.bytes < limit && mem.what == "anonymous", "{mem:?} with {} MB mapped", HOG_MB);

    t.sup.ensure(hog("anon", "anon")).await.unwrap();
    let killed = mmux_testkit::wait_until_async(mmux_testkit::CAP, || t.runs("anon").iter().any(|r| r.cause.as_deref() == Some("memory"))).await;
    assert!(killed, "anon child not killed: {:?}\n{}", t.runs("anon"), t.log_text("anon"));
    let r = t.runs("anon").into_iter().find(|r| r.cause.as_deref() == Some("memory")).unwrap();
    assert_eq!(r.exit, Some(-libc::SIGKILL), "{r:?}");
    assert!(t.log_text("anon").contains(&format!("MB (anonymous) over the {LIMIT_MB} MB limit (SIGKILL)")), "{}", t.log_text("anon"));

    // 10 more watchdog periods (100 ms) with the mapping resident: still the same run
    tokio::time::sleep(mmux_testkit::scaled(Duration::from_secs(1))).await;
    assert!(t.runs("mmap").is_empty(), "mmap child was stopped: {:?}\n{}", t.runs("mmap"), t.log_text("mmap"));
    let st = t.st("mmap");
    assert_eq!((st.state, st.pid), (InstanceState::Running, Some(pid)), "{st:?}\n{}", t.log_text("mmap"));
    t.finish(&[]).await;
}

/// The process [`memory_limit_counts_anonymous_memory_not_mmapped_files`]
/// runs (this binary again, with `HOG_*` set): `mmap` maps `HOG_FILE`
/// read-only and reads every page, `anon` allocates `HOG_MB` and writes every
/// page; then it writes `HOG_READY` and keeps the pages touched. Without
/// `HOG_MODE` (a plain `--ignored` run) it does nothing.
#[test]
#[ignore = "child process of memory_limit_counts_anonymous_memory_not_mmapped_files"]
fn memhog_child() {
    let Ok(mode) = std::env::var("HOG_MODE") else { return };
    let len = std::env::var("HOG_MB").unwrap().parse::<usize>().unwrap() << 20;
    let ready = std::env::var("HOG_READY").unwrap();
    let ptr: *mut u8 = match mode.as_str() {
        "mmap" => {
            let f = std::fs::File::open(std::env::var("HOG_FILE").unwrap()).unwrap();
            use std::os::fd::AsRawFd;
            let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
            assert_ne!(p, libc::MAP_FAILED);
            p as *mut u8
        }
        "anon" => Box::leak(vec![0u8; len].into_boxed_slice()).as_mut_ptr(),
        m => panic!("HOG_MODE {m}"),
    };
    let touch = |n: u8| {
        let mut sum = 0u64;
        for off in (0..len).step_by(4096) {
            unsafe {
                if mode == "anon" {
                    ptr.add(off).write_volatile(n | 1);
                } else {
                    sum += ptr.add(off).read_volatile() as u64;
                }
            }
        }
        std::hint::black_box(sum);
    };
    touch(1);
    std::fs::write(&ready, "ready").unwrap();
    for n in 2.. {
        std::thread::sleep(Duration::from_millis(50));
        touch(n);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_keep_the_newest_512k_and_cut_long_lines() {
    let t = setup(fast());
    t.sup.ensure(t.spec("chatty", "chatty.sh", &[], Restart::OnFailure)).await.unwrap();
    until("the long line", || t.logs("chatty").last().is_some_and(|l| l.text.starts_with('L'))).await;
    let first = t.sup.logs(APP, "chatty", 0, 0).unwrap();
    assert!(first.truncated, "the oldest lines are gone");
    let lines = t.logs("chatty");
    let bytes: usize = lines.iter().map(|l| l.text.len()).sum();
    assert!(bytes <= LOG_RING_BYTES && bytes > LOG_RING_BYTES - 8 * 1024, "{bytes} bytes kept");
    assert!(t.sup.dropped(APP, "chatty").unwrap() > 0);
    let out: Vec<&LogLine> = lines.iter().filter(|l| l.stream == LogStream::Out).collect();
    let long = out.last().unwrap();
    assert_eq!(long.text.len(), MAX_LINE, "a 10 KiB line is cut to 4 KiB");
    assert!(long.text.ends_with('…') && long.text.starts_with("L000"));
    assert!(out[out.len() - 2].text.starts_with("0599"), "newest kept");
    assert!(!out[0].text.starts_with("0000"), "oldest dropped");
    assert!(lines.windows(2).all(|w| w[1].seq == w[0].seq + 1), "contiguous seq");
    // paging: small pages walk the same lines
    let mut paged = 0;
    let mut since = lines[0].seq - 1;
    loop {
        let p = t.sup.logs(APP, "chatty", since, 8 * 1024).unwrap();
        if p.lines.is_empty() {
            break;
        }
        assert!(p.lines.iter().map(|l| l.text.len()).sum::<usize>() <= 8 * 1024);
        paged += p.lines.len();
        since = p.next_seq;
    }
    assert_eq!(paged, lines.len());
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdout_and_stderr_interleave_in_seq_order_and_exit_signal_is_logged() {
    let t = setup(fast());
    t.sup.ensure(t.spec("mix", "interleave.sh", &[], Restart::Never)).await.unwrap();
    until("stopped", || t.st("mix").state == InstanceState::Stopped && t.runs("mix").len() == 1).await;
    let lines = t.logs("mix");
    let app: Vec<(LogStream, &str)> = lines.iter().filter(|l| l.stream != LogStream::Sup).map(|l| (l.stream, l.text.as_str())).collect();
    let want: Vec<(LogStream, String)> = (1..=5).flat_map(|i| [(LogStream::Out, format!("out{i}")), (LogStream::Err, format!("err{i}"))]).collect();
    assert_eq!(app, want.iter().map(|(s, t)| (*s, t.as_str())).collect::<Vec<_>>());
    assert!(lines.windows(2).all(|w| w[1].seq > w[0].seq && w[1].t_ms >= w[0].t_ms));
    let sup: Vec<&str> = lines.iter().filter(|l| l.stream == LogStream::Sup).map(|l| l.text.as_str()).collect();
    assert!(sup[0].starts_with("started pid ") && sup[0].ends_with("(version v1)"), "{sup:?}");
    assert!(sup.contains(&"killed by SIGUSR1"), "{sup:?}");
    assert_eq!(t.st("mix").last_exit, Some(-libc::SIGUSR1));
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_ignoring_service_is_killed_after_5s() {
    let t = setup(SupervisorOpts::default()); // real 5 s grace
    t.sup.ensure(t.spec("stubborn", "ignore_term.sh", &[], Restart::Always)).await.unwrap();
    until("ready", || t.log_text("stubborn").contains("ready")).await;
    let pid = t.st("stubborn").pid.unwrap();
    let t0 = Instant::now();
    t.sup.stop(APP, "stubborn").await.unwrap();
    let took = t0.elapsed();
    assert!(took >= Duration::from_millis(4_900) && took < Duration::from_millis(6_500), "stop took {took:?}");
    assert!(!alive(pid));
    let logs = t.log_text("stubborn");
    assert!(logs.contains("stopping (SIGTERM)") && logs.contains("did not stop in 5 s (SIGKILL)") && logs.contains("killed by SIGKILL"), "{logs}");
    let st = t.st("stubborn");
    assert_eq!((st.state, st.pid, st.last_exit), (InstanceState::Stopped, None, Some(-libc::SIGKILL)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(t.st("stubborn").state, InstanceState::Stopped, "stop is not a crash: always does not restart it");
    t.finish(&[pid]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_all_stops_everything_in_parallel_within_6s() {
    let t = setup(SupervisorOpts::default());
    for role in ["a", "b"] {
        t.sup.ensure(t.spec(role, "ignore_term.sh", &[], Restart::Always)).await.unwrap();
    }
    t.sup.ensure(t.spec("c", "pidfile.sh", &[&t.path("pids").to_string_lossy()], Restart::Always)).await.unwrap();
    until("all up", || ["a", "b"].iter().all(|r| t.log_text(r).contains("ready")) && t.st("c").pid.is_some()).await;
    let pids: Vec<u32> = t.sup.status().iter().filter_map(|s| s.pid).collect();
    assert_eq!(pids.len(), 3);
    let t0 = Instant::now();
    t.sup.shutdown_all().await;
    let took = t0.elapsed();
    assert!(took < Duration::from_secs(6), "shutdown_all took {took:?}");
    assert!(took >= Duration::from_millis(4_900), "the stubborn ones got the full grace: {took:?}");
    assert!(pids.iter().all(|p| !alive(*p)));
    assert!(t.sup.status().iter().all(|s| s.state == InstanceState::Stopped));
    t.finish(&pids).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_ensures_start_one_process() {
    let t = setup(fast());
    let spec = t.spec("one", "pidfile.sh", &[&t.path("pids").to_string_lossy()], Restart::Always);
    let (a, b) = tokio::join!(t.sup.ensure(spec.clone()), t.sup.ensure(spec.clone()));
    a.unwrap();
    b.unwrap();
    until("pid written", || !pids_in(&t.path("pids")).is_empty()).await;
    t.sup.ensure(spec).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pids = pids_in(&t.path("pids"));
    assert_eq!(pids.len(), 1, "one process: {pids:?}");
    assert_eq!(t.sup.status().len(), 1);
    assert_eq!(t.st("one").pid, Some(pids[0]));
    t.finish(&pids).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_has_every_instance_var_and_no_daemon_secret() {
    let t = setup(fast());
    let out = t.path("out");
    std::fs::create_dir(&out).unwrap();
    let mut spec = t.spec("envy", "env.sh", &[&out.to_string_lossy()], Restart::OnFailure);
    spec.service.env = BTreeMap::from([("FOO".into(), "bar".into())]);
    spec.env = BTreeMap::from([("MMUX_CONFIG_GREETING".into(), "hi".into()), ("MMUX_APP".into(), "evil".into()), ("PATH".into(), "/evil".into())]);
    t.sup.ensure(spec.clone()).await.unwrap();
    // f43: cwd.txt exists from the redirect's open(2), before pwd writes it: wait for the full line
    until("env written", || out.join("env.txt").exists() && std::fs::read_to_string(out.join("cwd.txt")).is_ok_and(|c| c.ends_with('\n'))).await;
    let env: BTreeMap<String, String> = std::fs::read_to_string(out.join("env.txt")).unwrap().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    let socket = spec.socket.to_string_lossy().into_owned();
    let state = spec.state_dir.to_string_lossy().into_owned();
    let mmuxd = t.path("mmuxd.sock").to_string_lossy().into_owned();
    for (k, v) in [
        ("MMUX_APP", APP),
        ("MMUX_ROLE", "envy"),
        ("MMUX_NODE", "n1"),
        ("MMUX_APP_VERSION", "v1"),
        ("MMUX_APP_SOCKET", socket.as_str()),
        ("MMUX_APP_STATE", state.as_str()),
        ("MMUXD_SOCKET", mmuxd.as_str()),
        ("MMUX_CONFIG_GREETING", "hi"),
        ("FOO", "bar"),
    ] {
        assert_eq!(env.get(k).map(String::as_str), Some(v), "{k} in {env:?}");
    }
    let daemon_dir = std::env::current_exe().unwrap().parent().unwrap().to_string_lossy().into_owned();
    assert!(env["PATH"].starts_with(&format!("{daemon_dir}:")), "daemon dir first: {}", env["PATH"]);
    // nothing else of the daemon's env: the test process has CARGO_* (a stand-in for a token)
    assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
    let allowed: BTreeSet<&str> = [
        "MMUX_APP", "MMUX_ROLE", "MMUX_NODE", "MMUX_APP_VERSION", "MMUX_APP_SOCKET", "MMUX_APP_STATE", "MMUXD_SOCKET", "PATH", "MMUX_CONFIG_GREETING", "FOO",
        // inherited allowlist
        "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TMPDIR", "TZ",
        // set by /bin/sh itself
        "PWD", "OLDPWD", "SHLVL", "_",
    ]
    .into();
    let extra: Vec<&String> = env.keys().filter(|k| !allowed.contains(k.as_str())).collect();
    assert!(extra.is_empty(), "unexpected env: {extra:?}");
    assert!(!env.keys().any(|k| k.contains("SECRET") || k.starts_with("CARGO")));
    let cwd = std::fs::read_to_string(out.join("cwd.txt")).unwrap();
    assert_eq!(Path::new(cwd.trim()), t.dir.path().canonicalize().unwrap(), "cwd = the bundle dir");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&spec.state_dir).unwrap().permissions().mode() & 0o777, 0o700);
    t.finish(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_version_stops_the_old_one() {
    let t = setup(fast());
    let v1 = t.spec("srv", "pidfile.sh", &[&t.path("v1.pids").to_string_lossy()], Restart::Always);
    t.sup.ensure(v1).await.unwrap();
    until("v1 up", || !pids_in(&t.path("v1.pids")).is_empty()).await;
    let old = pids_in(&t.path("v1.pids"))[0];
    let dir2 = t.path("v2");
    std::fs::create_dir(&dir2).unwrap();
    let mut v2 = t.spec("srv", "pidfile.sh", &[&t.path("v2.pids").to_string_lossy()], Restart::Always);
    v2.version = "v2".into();
    v2.dir = dir2;
    t.sup.ensure(v2).await.unwrap();
    assert!(!alive(old), "old version stopped before ensure returned");
    until("v2 up", || !pids_in(&t.path("v2.pids")).is_empty()).await;
    let new = pids_in(&t.path("v2.pids"))[0];
    let st = t.st("srv");
    assert_eq!((st.version.as_str(), st.state, st.pid), ("v2", InstanceState::Running, Some(new)));
    let runs = t.runs("srv");
    assert_eq!((runs[0].version.as_str(), runs[0].cause.as_deref()), ("v1", Some("stopped")));
    assert!(t.log_text("srv").contains("version v1 → v2"));
    assert_eq!(pids_in(&t.path("v1.pids")).len(), 1, "the old version was not restarted");
    t.finish(&[old, new]).await;
}

/// The fds ≥ 3 open in `pid` (a service has only stdin / stdout / stderr of its own).
#[cfg(target_os = "macos")]
fn extra_fds(pid: u32) -> Vec<i32> {
    let mut buf = vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; 256];
    let size = (buf.len() * std::mem::size_of::<libc::proc_fdinfo>()) as libc::c_int;
    let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDLISTFDS, 0, buf.as_mut_ptr() as *mut libc::c_void, size) };
    assert!(n > 0, "proc_pidinfo({pid}): {}", std::io::Error::last_os_error());
    buf.truncate(n as usize / std::mem::size_of::<libc::proc_fdinfo>());
    buf.iter().map(|f| f.proc_fd).filter(|fd| *fd > 2).collect()
}

#[cfg(target_os = "linux")]
fn extra_fds(pid: u32) -> Vec<i32> {
    std::fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|fd| *fd > 2).collect()
}

/// GH #1 / #15: services started at the same moment (one reconcile per node, each on its own runtime
/// thread) must not inherit each other's pipes. On macOS std makes a spawn's pipes (stdout, stderr and the
/// exec-error pipe whose EOF tells `spawn()` the exec happened) with `pipe()` and only then marks them
/// close-on-exec: a fork on another thread in between gives that other child the write end, it survives
/// its exec, and the first `spawn()` waits on the exec-error pipe for as long as the other service lives,
/// leaving its instance `starting` with no pid and no restart. Every service starts with fds 0-2 only.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_starts_never_share_pipes() {
    const ROLES: usize = 12;
    const ROUNDS: usize = 25;
    for round in 0..ROUNDS {
        let t = setup(fast());
        let specs: Vec<InstanceSpec> = (0..ROLES)
            .map(|i| {
                let mut s = t.spec(&format!("r{i}"), "pidfile.sh", &[], Restart::Never);
                s.service.exec = vec!["/bin/sleep".into(), "120".into()];
                s
            })
            .collect();
        let tasks: Vec<_> = specs.into_iter().map(|s| { let sup = t.sup.clone(); tokio::spawn(async move { sup.ensure(s).await }) }).collect();
        // a spawn held by another service's copy of its exec-error pipe never returns: ensure hangs
        for h in tasks {
            let Ok(r) = tokio::time::timeout(WAIT, h).await else {
                let held: Vec<String> = t.sup.status().iter().map(|s| format!("{} {:?} pid {:?} fds {:?}", s.role, s.state, s.pid, s.pid.map(extra_fds).unwrap_or_default())).collect();
                panic!("round {round}: an ensure never returned (its spawn waits on its exec-error pipe):\n{}", held.join("\n"));
            };
            r.unwrap().unwrap();
        }
        let pids: Vec<u32> = t.sup.status().iter().map(|s| s.pid.unwrap_or_else(|| panic!("round {round}: {s:?}"))).collect();
        assert_eq!(pids.len(), ROLES);
        // dyld may hold a file open for a moment after the exec; a pipe inherited from another spawn stays
        for (st, pid) in t.sup.status().iter().zip(&pids) {
            if let Err(fds) = wait_for(WAIT, || { let fds = extra_fds(*pid); fds.is_empty().then_some(()).ok_or(fds) }).await {
                panic!("round {round}: {}/{} (pid {pid}) holds fds {fds:?} of another spawn", st.app, st.role);
            }
        }
        t.finish(&pids).await;
    }
}
