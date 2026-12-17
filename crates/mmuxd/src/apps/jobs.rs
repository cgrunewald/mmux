//! Scheduled jobs: the job roles placed on this node (`schedule` + `run` in app.toml,
//! docs/apps.md §15). One scheduler loop per daemon; one process per fire.
//!
//! ```text
//!  reconcile ─► ensure(spec, schedule) ─► Job (durable state <state>/apps/<app>/jobs/<role>.json)
//!                stop (new version) · remove (left the placement / app.stop / rm: the slot resets)
//!
//!  loop: wall + monotonic from the Clock ─► every job: slots in (last_slot, now − jitter]
//!     none ─► sleep until the next fire (≤ 30 s, so a wall-clock jump is seen)
//!     one, on time ─────────────────────────► fire (scheduled)
//!     several / > 90 s late / wall jumped ahead of monotonic (slept, clock set)
//!        catch_up = once ─► fire once (caught_up, reason "missed N runs: …")
//!        catch_up = skip ─► recorded as skipped
//!  fire: a run is going? overlap skip ─► skipped · queue ─► one waits · kill ─► SIGTERM its group, start
//!  run: contained like a service (env, cwd, socket, grants, rlimits, own process group);
//!       timeout ─► SIGTERM the group, SIGKILL after the grace; the whole group is SIGKILLed after
//!       the leader exits. stdout/stderr ─► the job's log ring (`app.logs`).
//!  state: scheduled ─► running ─► scheduled | failed (last run failed); topic app.instance
//! ```
//!
//! The clock is injectable ([`Jobs::set_clock`], [`FakeClock`]): tests fire jobs by moving
//! time, never by sleeping. Durable state survives a daemon restart or handoff: the next
//! boot sees the slots it missed and applies `catch_up`.

use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock, Weak,
    },
    time::{Duration, Instant},
};

use jiff::tz::TimeZone;
use mmux_fleet::{
    schedule::{self, Cron},
    CatchUp, Limits, Overlap, Schedule,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, AppLogsResult, AppRunResult, InstanceState, InstanceStatus, JobRun, JobStatus, LogLine, LogStream},
};
use serde::{Deserialize, Serialize};
use tokio::{
    process::Child,
    sync::{oneshot, watch, Notify},
};

use super::{
    jobruns::{self, Retention, RunLog},
    supervisor::{self, EmitFn, InstanceSpec, LogRing, NodeFn},
};

/// The secret values an app's runs may have been handed (`Secrets`): redacted from stored and
/// live job output.
pub type SecretsFn = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// The loop looks at the clocks at least this often (a wall-clock jump is seen within it).
pub const TICK_MAX_MS: u64 = 30_000;
/// A slot fired later than this (or several slots at once) counts as missed (`catch_up`).
pub const LATE_GRACE_MS: u64 = 90_000;
/// Wall time moving this much more than monotonic time between two looks = slept / clock set.
pub const JUMP_MS: i64 = 60_000;
/// Slots counted at most when catching up.
const MAX_DUE: u64 = 100_000;
/// `tick_ms` is written to disk at most this often (it only words the catch-up reason).
const TICK_PERSIST_MS: u64 = 600_000;

// ------------------------------------------------------------------ clock

/// A future the clock resolves.
pub type Sleep = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Wall + monotonic time for the scheduler. Monotonic time does not advance while the machine
/// sleeps (macOS `mach_absolute_time`, Linux `CLOCK_MONOTONIC`), wall time does.
pub trait Clock: Send + Sync {
    fn wall_ms(&self) -> u64;
    fn mono_ms(&self) -> u64;
    /// Resolves after about `ms` of monotonic time, or earlier: callers look at the clock again.
    fn sleep(&self, ms: u64) -> Sleep;
}

/// The real clocks.
pub struct SystemClock {
    t0: Instant,
}

impl Default for SystemClock {
    fn default() -> Self { SystemClock { t0: Instant::now() } }
}

impl Clock for SystemClock {
    fn wall_ms(&self) -> u64 { crate::now_ms() }
    fn mono_ms(&self) -> u64 { self.t0.elapsed().as_millis() as u64 }
    fn sleep(&self, ms: u64) -> Sleep { Box::pin(tokio::time::sleep(Duration::from_millis(ms))) }
}

/// A clock tests move by hand: every move wakes every sleeper (which looks again).
pub struct FakeClock {
    wall: AtomicU64,
    mono: AtomicU64,
    gen: watch::Sender<u64>,
}

impl FakeClock {
    pub fn new(wall_ms: u64) -> Arc<FakeClock> { Arc::new(FakeClock { wall: AtomicU64::new(wall_ms), mono: AtomicU64::new(1_000_000), gen: watch::channel(0).0 }) }

    fn bump(&self) { self.gen.send_modify(|g| *g += 1); }

    /// Time passes normally (wall and monotonic).
    pub fn advance(&self, ms: u64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
        self.mono.fetch_add(ms, Ordering::SeqCst);
        self.bump();
    }

    /// Time passes normally until wall time is `wall_ms` (no-op when already there).
    pub fn advance_to(&self, wall_ms: u64) {
        let now = self.wall.load(Ordering::SeqCst);
        if wall_ms > now {
            self.advance(wall_ms - now);
        }
    }

    /// The machine sleeps for `ms`: wall time moves, monotonic time does not.
    pub fn suspend(&self, ms: u64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
        self.bump();
    }
}

impl Clock for FakeClock {
    fn wall_ms(&self) -> u64 { self.wall.load(Ordering::SeqCst) }
    fn mono_ms(&self) -> u64 { self.mono.load(Ordering::SeqCst) }
    fn sleep(&self, _ms: u64) -> Sleep {
        let mut rx = self.gen.subscribe();
        Box::pin(async move {
            let _ = rx.changed().await;
        })
    }
}

/// Until `clock`'s monotonic time reaches `deadline`.
async fn until_mono(clock: Arc<dyn Clock>, deadline: u64) {
    loop {
        let now = clock.mono_ms();
        if now >= deadline {
            return;
        }
        clock.sleep(deadline - now).await;
    }
}

// ------------------------------------------------------------------ durable state

/// `<state>/apps/<app>/jobs/<role>.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Durable {
    cron: String,
    tz: String,
    /// The newest slot handled (fired, caught up or skipped); the next fire is after it.
    last_slot_ms: Option<u64>,
    /// Wall ms the scheduler last looked (words "mmuxd was not running for …").
    tick_ms: u64,
    last: Option<JobRun>,
    last_skip: Option<JobRun>,
    runs: u64,
    /// A fire waits for the running one (`overlap = "queue"`).
    queued: bool,
    /// The schedule left this node (placement, `app.stop`, `rm`): a later setup starts fresh.
    removed_ms: Option<u64>,
}

fn write_json(path: &Path, d: &Durable) {
    let Some(dir) = path.parent() else { return };
    if let Err(e) = crate::paths::ensure_private_dir(dir) {
        tracing::warn!(dir = %dir.display(), err = %e, "jobs: state dir");
        return;
    }
    let tmp = path.with_extension("json.tmp");
    let r = serde_json::to_vec_pretty(d).map_err(std::io::Error::other).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = r {
        tracing::warn!(path = %path.display(), err = %e, "jobs: write state");
    }
}

fn read_json(path: &Path) -> Option<Durable> { serde_json::from_slice(&std::fs::read(path).ok()?).ok() }

// ------------------------------------------------------------------ jobs

type Key = (String, String);

/// The parsed schedule of one job on this node.
struct Plan {
    sch: Schedule,
    cron: Result<Cron, String>,
    tz: Result<TimeZone, String>,
    tz_name: String,
    offset_ms: u64,
    timeout_ms: Option<u64>,
    text: String,
}

impl Plan {
    fn new(app: &str, role: &str, node: &str, sch: &Schedule) -> Plan {
        let jitter = sch.jitter.as_deref().and_then(mmux_fleet::manifest::parse_duration_ms).unwrap_or(0);
        Plan {
            cron: schedule::parse(&sch.cron),
            tz: schedule::time_zone(sch.tz.as_deref()).map_err(|e| format!("{e} on this machine")),
            tz_name: sch.tz.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "local".into()),
            offset_ms: schedule::jitter_offset_ms(app, role, node, jitter),
            timeout_ms: sch.timeout.as_deref().and_then(mmux_fleet::manifest::parse_duration_ms),
            text: schedule::describe(&sch.cron, sch.tz.as_deref()),
            sch: sch.clone(),
        }
    }

    fn error(&self) -> Option<String> {
        match (&self.cron, &self.tz) {
            (Err(e), _) | (_, Err(e)) => Some(e.clone()),
            _ => None,
        }
    }

    /// The first slot after `after` (wall ms, before jitter).
    fn next_slot(&self, after: u64) -> Option<u64> {
        let (Ok(c), Ok(tz)) = (&self.cron, &self.tz) else { return None };
        c.next_after(after as i64, tz).map(|t| t as u64)
    }
}

/// How a run was ended from outside.
struct KillWhy {
    /// `killed` | `interrupted`.
    result: &'static str,
    why: String,
}

/// The run going now.
struct Active {
    id: String,
    pid: Option<u32>,
    kill: Option<oneshot::Sender<KillWhy>>,
    done: watch::Receiver<bool>,
}

/// One job role on this node.
struct Job {
    key: Key,
    spec: Mutex<InstanceSpec>,
    plan: Mutex<Plan>,
    d: Mutex<Durable>,
    path: PathBuf,
    ring: Arc<Mutex<LogRing>>,
    active: Mutex<Option<Active>>,
    /// Published state and since when.
    shown: Mutex<(InstanceState, u64)>,
    /// Durable state came from disk (this daemon did not set the schedule up): a first late
    /// look says "mmuxd was not running".
    loaded: bool,
    ticked: AtomicBool,
    /// The stored output of the run going now (scheduler lines go into it too).
    run_log: Mutex<Option<Arc<Mutex<RunLog>>>>,
}

impl Job {
    fn log(&self, text: &str) {
        self.ring.lock().unwrap().push(LogStream::Sup, text, false);
        if let Some(l) = self.run_log.lock().unwrap().as_ref() {
            l.lock().unwrap().line(crate::now_ms(), LogStream::Sup, text);
        }
    }

    fn persist(&self) { write_json(&self.path, &self.d.lock().unwrap()); }

    fn running(&self) -> bool { self.active.lock().unwrap().as_ref().is_some_and(|a| !*a.done.borrow()) }

    fn state(&self) -> InstanceState {
        if self.plan.lock().unwrap().error().is_some() {
            return InstanceState::Failed;
        }
        if self.running() {
            return InstanceState::Running;
        }
        match self.d.lock().unwrap().last.as_ref().map(|r| r.result.as_str()) {
            Some("failed" | "timeout" | "killed") => InstanceState::Failed,
            _ => InstanceState::Scheduled,
        }
    }

    fn snapshot(&self, node: &str) -> InstanceStatus {
        let state = self.state();
        let (spec, plan, d) = (self.spec.lock().unwrap().clone(), self.plan.lock().unwrap(), self.d.lock().unwrap().clone());
        let pid = self.active.lock().unwrap().as_ref().filter(|a| !*a.done.borrow()).and_then(|a| a.pid);
        let next = d.last_slot_ms.and_then(|s| plan.next_slot(s)).map(|s| s + plan.offset_ms);
        let reason = match (plan.error(), state) {
            (Some(e), _) => Some(e),
            (None, InstanceState::Failed) => d.last.as_ref().map(|r| {
                let exit = r.exit.map(|c| format!(" (exit {c})")).unwrap_or_default();
                // a timeout / kill / memory / spawn says why; a plain failure: its exit code
                match r.reason.as_deref().filter(|w| r.result != "failed" || w.starts_with("memory") || w.starts_with("run ")) {
                    Some(w) => format!("last run {}: {w}", r.result),
                    None => format!("last run {}{exit}", r.result),
                }
            }),
            _ => None,
        };
        InstanceStatus {
            app: self.key.0.clone(),
            role: self.key.1.clone(),
            node: node.to_owned(),
            version: spec.version.clone(),
            state,
            pid,
            since_ms: self.shown.lock().unwrap().1,
            restarts: 0,
            last_exit: d.last.as_ref().and_then(|r| r.exit),
            reason,
            health_ms: None,
            job: Some(Box::new(JobStatus { cron: plan.sch.cron.clone(), tz: plan.tz_name.clone(), text: plan.text.clone(), next_ms: next, jitter_ms: plan.offset_ms, queued: d.queued, last: d.last.clone(), last_skip: d.last_skip.clone(), runs: d.runs })),
        }
    }
}

struct Inner {
    /// `<state_dir>/apps`.
    apps_state: PathBuf,
    mmuxd_socket: PathBuf,
    node: NodeFn,
    clock: RwLock<Arc<dyn Clock>>,
    /// Bumps when the clock is replaced (the loop forgets its last look).
    clock_gen: AtomicU64,
    emit: Mutex<Option<EmitFn>>,
    jobs: Mutex<BTreeMap<Key, Arc<Job>>>,
    /// Log rings by job, kept across versions (dropped when the job leaves this node).
    rings: Mutex<BTreeMap<Key, Arc<Mutex<LogRing>>>>,
    wake: Arc<Notify>,
    looping: AtomicBool,
    /// Scheduler passes so far (tests wait for one after moving the clock).
    looks: AtomicU64,
    stop_grace_ms: u64,
    retention: RwLock<Retention>,
    secrets: RwLock<Option<SecretsFn>>,
}

/// The scheduled jobs of this daemon (`Apps.jobs`).
pub struct Jobs {
    inner: Arc<Inner>,
}

fn no_job(app: &str, role: &str) -> RpcError { fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no scheduled job {app}/{role} on this node")) }

impl Jobs {
    /// `apps_state` = `<state_dir>/apps`; `stop_grace_ms` = SIGTERM → SIGKILL.
    pub fn new(apps_state: PathBuf, mmuxd_socket: PathBuf, node: NodeFn, stop_grace_ms: u64) -> Arc<Jobs> {
        Arc::new(Jobs {
            inner: Arc::new(Inner {
                apps_state,
                mmuxd_socket,
                node,
                clock: RwLock::new(Arc::new(SystemClock::default())),
                clock_gen: AtomicU64::new(0),
                emit: Mutex::new(None),
                jobs: Mutex::new(BTreeMap::new()),
                rings: Mutex::new(BTreeMap::new()),
                wake: Arc::new(Notify::new()),
                looping: AtomicBool::new(false),
                looks: AtomicU64::new(0),
                stop_grace_ms,
                retention: RwLock::new(Retention::default()),
                secrets: RwLock::new(None),
            }),
        })
    }

    /// Replace the clock (tests: a [`FakeClock`]). Jobs set up later count from its time.
    pub fn set_clock(&self, c: Arc<dyn Clock>) {
        *self.inner.clock.write().unwrap() = c;
        self.inner.clock_gen.fetch_add(1, Ordering::SeqCst);
        self.inner.wake.notify_one();
    }

    pub fn clock(&self) -> Arc<dyn Clock> { self.inner.clock() }

    /// How much run history / output each job keeps (tests: small).
    pub fn set_retention(&self, r: Retention) { *self.inner.retention.write().unwrap() = r; }

    /// Where the secret values to redact come from (`Apps`: the values `Secrets` handed out).
    pub fn set_secrets(&self, f: SecretsFn) { *self.inner.secrets.write().unwrap() = Some(f); }

    /// Where `app.instance` statuses go.
    pub fn set_emit(&self, f: EmitFn) { *self.inner.emit.lock().unwrap() = Some(f); }

    fn get(&self, app: &str, role: &str) -> Option<Arc<Job>> { self.inner.jobs.lock().unwrap().get(&(app.to_owned(), role.to_owned())).cloned() }

    /// A job `app`/`role` is set up here.
    pub fn has(&self, app: &str, role: &str) -> bool { self.get(app, role).is_some() }

    /// A supervisor line in the job's log (`mmux apps logs`); unknown job: nothing.
    pub fn note(&self, app: &str, role: &str, text: &str) {
        if let Some(j) = self.get(app, role) {
            j.log(text);
        }
    }

    /// The bundle version (sha8) the job `app`/`role` runs.
    pub fn version(&self, app: &str, role: &str) -> Option<String> { Some(self.get(app, role)?.spec.lock().unwrap().version.clone()) }

    /// Set up (or update) a job. A new schedule (or one that left this node before) starts
    /// from now; one known from disk keeps its last slot, so missed fires are caught up.
    /// Must be called inside a tokio runtime.
    pub fn ensure(&self, spec: InstanceSpec, sch: Schedule) {
        let inner = &self.inner;
        let key = (spec.app.clone(), spec.role.clone());
        let node = (inner.node)();
        let plan = Plan::new(&spec.app, &spec.role, &node, &sch);
        let now = inner.clock().wall_ms();
        if let Some(j) = self.get(&key.0, &key.1) {
            {
                let mut d = j.d.lock().unwrap();
                if d.cron != sch.cron || d.tz != plan.tz_name {
                    j.log(&format!("schedule {} ({}) → {} ({})", d.cron, d.tz, sch.cron, plan.tz_name));
                    tracing::info!(app = %key.0, role = %key.1, cron = %sch.cron, tz = %plan.tz_name, "job schedule changed");
                    d.cron.clone_from(&sch.cron);
                    d.tz.clone_from(&plan.tz_name);
                    d.last_slot_ms = Some(now);
                }
            }
            *j.spec.lock().unwrap() = spec;
            *j.plan.lock().unwrap() = plan;
            j.persist();
            inner.publish(&j);
            inner.wake.notify_one();
            return;
        }
        let path = inner.apps_state.join(&key.0).join("jobs").join(format!("{}.json", key.1));
        let old = read_json(&path);
        let fresh = old.as_ref().is_none_or(|d| d.removed_ms.is_some() || d.cron != sch.cron || d.tz != plan.tz_name);
        let d = match old {
            Some(d) if !fresh => d,
            old => Durable { cron: sch.cron.clone(), tz: plan.tz_name.clone(), last_slot_ms: Some(now), tick_ms: now, runs: old.as_ref().map_or(0, |o| o.runs), last: old.and_then(|o| o.last), ..Durable::default() },
        };
        let ring = inner.rings.lock().unwrap().entry(key.clone()).or_default().clone();
        let err = plan.error();
        let job = Arc::new(Job {
            key: key.clone(),
            spec: Mutex::new(spec.clone()),
            plan: Mutex::new(plan),
            d: Mutex::new(d),
            path,
            ring,
            active: Mutex::new(None),
            shown: Mutex::new((InstanceState::Stopped, now)),
            loaded: !fresh,
            ticked: AtomicBool::new(false),
            run_log: Mutex::new(None),
        });
        match &err {
            Some(e) => tracing::warn!(app = %key.0, role = %key.1, version = %spec.version, err = %e, "job not scheduled"),
            None => tracing::info!(app = %key.0, role = %key.1, version = %spec.version, cron = %sch.cron, resumed = !fresh, "job scheduled"),
        }
        match err {
            Some(e) => job.log(&format!("not scheduled: {e}")),
            None => job.log(&format!("scheduled {} (version {}){}", job.plan.lock().unwrap().text, spec.version, if fresh { "" } else { "; resumed from its saved state" })),
        }
        job.persist();
        inner.jobs.lock().unwrap().insert(key, job.clone());
        inner.publish(&job);
        self.start_loop();
        inner.wake.notify_one();
    }

    fn start_loop(&self) {
        if self.inner.looping.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            self.inner.looping.store(false, Ordering::SeqCst);
            return;
        };
        rt.spawn(run_loop(Arc::downgrade(&self.inner), self.inner.wake.clone()));
    }

    /// End its run (if any) and forget the job here; its schedule state stays on disk (a new
    /// version set up next resumes it).
    pub async fn stop(&self, app: &str, role: &str, why: &str) {
        let Some(job) = self.inner.jobs.lock().unwrap().remove(&(app.to_owned(), role.to_owned())) else { return };
        tracing::info!(app, role, why, "job stopped");
        self.inner.end_run(&job, KillWhy { result: "interrupted", why: why.to_owned() }).await;
        {
            let mut d = job.d.lock().unwrap();
            d.tick_ms = self.inner.clock().wall_ms();
        }
        job.persist();
        self.inner.emit_stopped(&job);
    }

    /// The job left this node (placement, `app.stop`, `apps rm`): end its run, forget it; a
    /// later setup starts from then (nothing missed in between is caught up).
    pub async fn remove(&self, app: &str, role: &str) {
        let Some(job) = self.get(app, role) else { return };
        self.stop(app, role, "removed from this machine").await;
        job.d.lock().unwrap().removed_ms = Some(self.inner.clock().wall_ms());
        job.persist();
        self.inner.rings.lock().unwrap().remove(&job.key);
        job.log("removed from this machine");
        tracing::info!(app, role, "job removed from this machine");
    }

    /// Daemon shutdown / handoff: end every run (`interrupted`), keep every schedule on disk.
    pub async fn shutdown_all(&self) {
        let keys: Vec<Key> = self.inner.jobs.lock().unwrap().keys().cloned().collect();
        futures::future::join_all(keys.iter().map(|(a, r)| self.stop(a, r, "mmuxd stopped"))).await;
    }

    /// Every job here, sorted by (app, role).
    pub fn status(&self) -> Vec<InstanceStatus> {
        let node = (self.inner.node)();
        self.inner.jobs.lock().unwrap().values().map(|j| j.snapshot(&node)).collect()
    }

    /// The job's log (runs' stdout/stderr + scheduler lines). `None` = no such job here.
    pub fn logs(&self, app: &str, role: &str, since_seq: u64, max_bytes: u64) -> Option<AppLogsResult> {
        let ring = self.inner.rings.lock().unwrap().get(&(app.to_owned(), role.to_owned())).cloned()?;
        let r = ring.lock().unwrap().read(since_seq, max_bytes);
        Some(r)
    }

    /// The durable run history of `app` here (every job role, or `role`), the newest `limit` per
    /// role (0 = 20), oldest first. Read from disk: a job removed from this machine still answers.
    pub fn history(&self, app: &str, role: Option<&str>, limit: u32) -> Vec<JobRun> {
        let limit = if limit == 0 { 20 } else { limit as usize };
        let roles: Vec<String> = match role {
            Some(r) => vec![r.to_owned()],
            None => std::fs::read_dir(jobruns::jobs_dir(&self.inner.apps_state, app))
                .map(|rd| rd.filter_map(Result::ok).filter_map(|e| e.file_name().into_string().ok()?.strip_suffix(".runs.jsonl").map(str::to_owned)).collect())
                .unwrap_or_default(),
        };
        let mut out = Vec::new();
        for r in roles {
            let mut v = jobruns::read(&jobruns::history_path(&self.inner.apps_state, app, &r), limit);
            for x in &mut v {
                if x.role.is_empty() {
                    x.role.clone_from(&r);
                }
            }
            out.extend(v);
        }
        out.sort_by(|a, b| (a.started_ms, &a.id).cmp(&(b.started_ms, &b.id)));
        out
    }

    /// One run's stored output (`run` = a run id or `last`: the newest run with output). Lines
    /// from `since_seq`; `None` = no such job history or run here.
    pub fn run_log(&self, app: &str, role: &str, run: &str, since_seq: u64) -> Option<AppLogsResult> {
        let runs = jobruns::read(&jobruns::history_path(&self.inner.apps_state, app, role), 0);
        let mut rec = match run {
            "last" | "" => runs.into_iter().rev().find(|r| r.log.is_some()),
            id => runs.into_iter().rev().find(|r| r.id == id),
        };
        // the run going now: not in the history yet
        if rec.is_none() {
            if let Some(j) = self.get(app, role) {
                let d = j.d.lock().unwrap();
                rec = d.last.clone().filter(|l| l.result == "running" && (run == "last" || run.is_empty() || l.id == run));
            }
        }
        let rec = rec?;
        let file = rec.log.clone().unwrap_or_else(|| format!("{}.log", rec.id));
        let lines: Vec<LogLine> = jobruns::read_log(&jobruns::runs_dir(&self.inner.apps_state, app, role), &file).unwrap_or_default().into_iter().filter(|l| l.seq > since_seq).collect();
        let next_seq = lines.last().map_or(since_seq, |l| l.seq);
        Some(AppLogsResult { lines, next_seq, truncated: rec.truncated, run: Some(rec) })
    }

    /// `apps rm` (bundle.remove of the whole app): its jobs' state, history and run output go.
    pub async fn purge(&self, app: &str) {
        let roles: Vec<String> = self.inner.jobs.lock().unwrap().keys().filter(|k| k.0 == app).map(|k| k.1.clone()).collect();
        for r in roles {
            self.remove(app, &r).await;
        }
        let dir = jobruns::jobs_dir(&self.inner.apps_state, app);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => tracing::warn!(app, dir = %dir.display(), err = %e, "jobs: purge state"),
            _ => {}
        }
    }

    /// SDK `app.log` from a run: into the job's ring. `false` = no such job.
    pub fn service_log(&self, app: &str, role: &str, level: &str, msg: &str) -> bool {
        let Some(j) = self.get(app, role) else { return false };
        let stream = if matches!(level, "error" | "warn") { LogStream::Err } else { LogStream::Out };
        let text = jobruns::redact(&format!("{level}: {msg}"), &self.inner.secret_values(app));
        j.ring.lock().unwrap().push(stream, &text, false);
        if let Some(l) = j.run_log.lock().unwrap().as_ref() {
            l.lock().unwrap().line(self.inner.clock().wall_ms(), stream, &text);
        }
        true
    }

    /// `app.run`: fire now (`overlap` applies).
    pub fn fire_now(&self, app: &str, role: &str) -> Result<AppRunResult, RpcError> {
        let job = self.get(app, role).ok_or_else(|| no_job(app, role))?;
        if let Some(e) = job.plan.lock().unwrap().error() {
            return Err(fleet_error(ErrorCode::InvalidParams, reason::NO_INSTANCE, format!("{app}/{role} is not scheduled here: {e}")));
        }
        let now = self.inner.clock().wall_ms();
        tracing::info!(app, role, "job fired manually");
        Ok(self.inner.fire(&job, "manual", now, Some("asked for (mmux apps run)".into())))
    }

    /// One scheduler pass now (the loop runs them on its own; tests may call it).
    pub fn tick(&self) { self.inner.wake.notify_one(); }

    /// Scheduler passes so far: after moving a [`FakeClock`], wait for this to grow past its
    /// value from before the move (that pass saw the new time).
    pub fn looks(&self) -> u64 { self.inner.looks.load(Ordering::SeqCst) }
}

impl Inner {
    fn clock(&self) -> Arc<dyn Clock> { self.clock.read().unwrap().clone() }

    fn secret_values(&self, app: &str) -> Vec<String> { self.secrets.read().unwrap().as_ref().map(|f| f(app)).unwrap_or_default() }

    /// A finished run or a skip: one history line (rotated).
    fn record(&self, job: &Job, r: &JobRun) {
        let ret = *self.retention.read().unwrap();
        let path = jobruns::history_path(&self.apps_state, &job.key.0, &job.key.1);
        if let Err(e) = jobruns::append(&path, r, &ret) {
            tracing::warn!(app = %job.key.0, role = %job.key.1, run = %r.id, path = %path.display(), err = %e, "jobs: history append failed");
        }
    }

    /// A new run record for `job`.
    fn new_run(&self, job: &Job, id: String, trigger: &str, slot: u64, why: Option<String>) -> JobRun {
        JobRun { id, slot_ms: slot, trigger: trigger.into(), reason: why, role: job.key.1.clone(), node: (self.node)(), version: job.spec.lock().unwrap().version.clone(), ..Default::default() }
    }

    /// Publish the job's status when its state changed (and always on setup).
    fn publish(&self, job: &Job) {
        let state = job.state();
        let changed = {
            let mut s = job.shown.lock().unwrap();
            let c = s.0 != state;
            if c {
                *s = (state, self.clock().wall_ms());
            }
            c
        };
        let _ = changed;
        let Some(emit) = self.emit.lock().unwrap().clone() else { return };
        emit(&job.snapshot(&(self.node)()));
    }

    fn emit_stopped(&self, job: &Job) {
        let Some(emit) = self.emit.lock().unwrap().clone() else { return };
        let mut s = job.snapshot(&(self.node)());
        s.state = InstanceState::Stopped;
        s.pid = None;
        emit(&s);
    }

    /// Look at one job at wall `now`; `jump` = wall moved this much more than monotonic since the
    /// last look. Returns its next fire (wall ms).
    fn tick_job(self: &Arc<Self>, job: &Arc<Job>, now: u64, jump: Option<i64>) -> Option<u64> {
        let (due, latest, next_fire, late, catch_up, why) = {
            let plan = job.plan.lock().unwrap();
            if plan.error().is_some() {
                return None;
            }
            let mut d = job.d.lock().unwrap();
            let start = *d.last_slot_ms.get_or_insert(now);
            let (mut due, mut latest, mut s) = (0u64, None, start);
            while let Some(n) = plan.next_slot(s) {
                if n + plan.offset_ms > now || due >= MAX_DUE {
                    break;
                }
                due += 1;
                latest = Some(n);
                s = n;
            }
            let next_fire = plan.next_slot(s).map(|n| n + plan.offset_ms);
            let first = !job.ticked.swap(true, Ordering::SeqCst);
            let Some(latest) = latest else {
                if now.saturating_sub(d.tick_ms) >= TICK_PERSIST_MS {
                    d.tick_ms = now;
                    drop(d);
                    job.persist();
                }
                return next_fire;
            };
            let late = now.saturating_sub(latest + plan.offset_ms);
            let why = match jump {
                Some(j) if j > 0 => format!("the machine slept or its clock jumped ahead ({} unaccounted)", supervisor::fmt_ms(j as u64)),
                _ if first && job.loaded => format!("mmuxd was not running (last checked {} before)", schedule::dur_words(now.saturating_sub(d.tick_ms).max(1000) / 1000 * 1000)),
                _ => format!("it came {} late", supervisor::fmt_ms(late)),
            };
            let missed = due > 1 || late > LATE_GRACE_MS || jump.is_some_and(|j| j > 0);
            d.last_slot_ms = Some(latest);
            d.tick_ms = now;
            (due, latest, next_fire, missed, plan.sch.catch_up, why)
        };
        job.persist();
        let runs = if due == 1 { "1 run".to_owned() } else { format!("{due} runs") };
        if late {
            tracing::info!(app = %job.key.0, role = %job.key.1, due, catch_up = ?catch_up, why = %why, "job missed scheduled runs");
        }
        if !late {
            self.fire(job, "scheduled", latest, None);
        } else {
            match catch_up {
                CatchUp::Once => {
                    job.log(&format!("missed {runs}: {why}; catching up once (catch_up = once)"));
                    self.fire(job, "caught_up", latest, Some(format!("missed {runs}: {why}")));
                }
                CatchUp::Skip => {
                    job.log(&format!("missed {runs}: {why}; skipped (catch_up = skip)"));
                    self.skip(job, latest, "caught_up", format!("missed {runs}: {why} (catch_up = skip)"));
                }
            }
        }
        next_fire
    }

    /// A fire that does not run.
    fn skip(&self, job: &Arc<Job>, slot: u64, trigger: &str, why: String) {
        let now = self.clock().wall_ms();
        tracing::debug!(app = %job.key.0, role = %job.key.1, trigger, why = %why, "job run skipped");
        let mut r = self.new_run(job, ulid::Ulid::new().to_string(), trigger, slot, Some(why));
        (r.started_ms, r.result, r.finished_ms, r.duration_ms) = (now, "skipped".into(), Some(now), Some(0));
        self.record(job, &r);
        job.d.lock().unwrap().last_skip = Some(r);
        job.persist();
        self.publish(job);
    }

    /// Fire `job` for `slot` (`overlap` decides when a run is going).
    fn fire(self: &Arc<Self>, job: &Arc<Job>, trigger: &str, slot: u64, why: Option<String>) -> AppRunResult {
        let node = (self.node)();
        let out = |outcome: &str, run: String, reason: Option<String>| AppRunResult { node: node.clone(), outcome: outcome.into(), run, reason };
        if !job.running() {
            let id = self.start(job, trigger, slot, why);
            return out("started", id, None);
        }
        let running = job.active.lock().unwrap().as_ref().map(|a| a.id.clone()).unwrap_or_default();
        let overlap = job.plan.lock().unwrap().sch.overlap;
        match overlap {
            Overlap::Skip => {
                let why = format!("run {running} is still going (overlap = skip)");
                job.log(&format!("{trigger} fire skipped: {why}"));
                self.skip(job, slot, trigger, why.clone());
                out("skipped", String::new(), Some(why))
            }
            Overlap::Queue => {
                let first = !std::mem::replace(&mut job.d.lock().unwrap().queued, true);
                job.persist();
                let why = format!("run {running} is still going; this one starts when it ends (overlap = queue{})", if first { "" } else { ", already one waiting" });
                job.log(&format!("{trigger} fire queued: {why}"));
                tracing::debug!(app = %job.key.0, role = %job.key.1, trigger, running = %running, "job fire queued behind a running run");
                self.publish(job);
                out("queued", String::new(), Some(why))
            }
            Overlap::Kill => {
                let Ok(rt) = tokio::runtime::Handle::try_current() else { return out("skipped", String::new(), Some("no runtime".into())) };
                let me = self.clone();
                let (job, trigger, id) = (job.clone(), trigger.to_owned(), ulid::Ulid::new().to_string());
                job.log(&format!("{trigger} fire: stopping run {running} first (overlap = kill)"));
                tracing::info!(app = %job.key.0, role = %job.key.1, trigger = %trigger, running = %running, "job run replaced (overlap = kill)");
                let id2 = id.clone();
                rt.spawn(async move {
                    me.end_run(&job, KillWhy { result: "killed", why: format!("replaced by run {id2} (overlap = kill)") }).await;
                    me.start_id(&job, &trigger, slot, why, id2);
                });
                out("restarted", id, None)
            }
        }
    }

    fn start(self: &Arc<Self>, job: &Arc<Job>, trigger: &str, slot: u64, why: Option<String>) -> String {
        let id = ulid::Ulid::new().to_string();
        self.start_id(job, trigger, slot, why, id.clone());
        id
    }

    /// Spawn one run (contained like a service) and its watcher.
    fn start_id(self: &Arc<Self>, job: &Arc<Job>, trigger: &str, slot: u64, why: Option<String>, id: String) {
        let clock = self.clock();
        let (started, started_mono) = (clock.wall_ms(), clock.mono_ms());
        let spec = job.spec.lock().unwrap().clone();
        let node = (self.node)();
        let extra = [("MMUX_JOB_RUN".to_owned(), id.clone()), ("MMUX_JOB_TRIGGER".to_owned(), trigger.to_owned()), ("MMUX_JOB_SLOT_MS".to_owned(), slot.to_string())];
        let child = supervisor::spawn_contained(&spec, &node, &self.mmuxd_socket, &extra);
        let mut rec = self.new_run(job, id.clone(), trigger, slot, why);
        (rec.started_ms, rec.result) = (started, "running".into());
        let child = match child {
            Ok(c) => c,
            Err(e) => {
                let argv0 = spec.service.exec.first().map_or("", String::as_str);
                tracing::error!(app = %job.key.0, role = %job.key.1, run = %id, trigger, argv0, err = %e, "job run spawn failed");
                let msg = format!("run {id}: spawn {argv0}: {e}");
                job.log(&msg);
                rec.result = "failed".into();
                rec.finished_ms = Some(started);
                rec.duration_ms = Some(0);
                rec.reason = Some(msg);
                self.record(job, &rec);
                {
                    let mut d = job.d.lock().unwrap();
                    d.runs += 1;
                    d.last = Some(rec);
                }
                job.persist();
                self.publish(job);
                return;
            }
        };
        let pid = child.id();
        tracing::info!(app = %job.key.0, role = %job.key.1, run = %id, trigger, pid, version = %spec.version, "job run started");
        let ret = *self.retention.read().unwrap();
        *job.run_log.lock().unwrap() = Some(Arc::new(Mutex::new(RunLog::create(&jobruns::runs_dir(&self.apps_state, &job.key.0, &job.key.1), &id, ret.run_log_bytes))));
        job.log(&format!("run {id} started pid {} ({trigger}{}; version {})", pid.unwrap_or(0), rec.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default(), spec.version));
        let (kill_tx, kill_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(false);
        *job.active.lock().unwrap() = Some(Active { id: id.clone(), pid, kill: Some(kill_tx), done: done_rx });
        {
            let mut d = job.d.lock().unwrap();
            d.runs += 1;
            d.last = Some(rec);
        }
        job.persist();
        self.publish(job);
        let timeout = job.plan.lock().unwrap().timeout_ms;
        let limit_mb = spec.service.limits.memory_mb.unwrap_or(Limits::DEFAULT_MEMORY_MB);
        let span = tracing::info_span!("job_run", app = %job.key.0, role = %job.key.1, run = %id);
        tokio::spawn(tracing::Instrument::instrument(watch_run(self.clone(), job.clone(), child, kill_rx, done_tx, clock, started_mono, timeout, limit_mb), span));
    }

    /// Stop the job's run (SIGTERM its group, SIGKILL after the grace) and wait for its watcher.
    async fn end_run(&self, job: &Arc<Job>, why: KillWhy) {
        let (kill, mut done) = {
            let mut a = job.active.lock().unwrap();
            match a.as_mut() {
                Some(a) if !*a.done.borrow() => (a.kill.take(), a.done.clone()),
                _ => return,
            }
        };
        if let Some(k) = kill {
            let _ = k.send(why);
        }
        let limit = Duration::from_millis(self.stop_grace_ms) + Duration::from_secs(3);
        let _ = tokio::time::timeout(limit, done.wait_for(|d| *d)).await;
    }
}

async fn run_loop(w: Weak<Inner>, wake: Arc<Notify>) {
    let mut prev: Option<(u64, u64, u64)> = None; // (clock gen, wall, mono)
    loop {
        let (clock, next) = {
            let Some(inner) = w.upgrade() else { return };
            let clock = inner.clock();
            let gen = inner.clock_gen.load(Ordering::SeqCst);
            let (wall, mono) = (clock.wall_ms(), clock.mono_ms());
            let jump = prev.filter(|p| p.0 == gen).and_then(|(_, pw, pm)| {
                let d = (wall as i64 - pw as i64) - (mono as i64 - pm as i64);
                (d.abs() > JUMP_MS).then_some(d)
            });
            if let Some(j) = jump {
                tracing::info!(jump_ms = j, "jobs: wall clock moved more than monotonic time (sleep or clock change)");
            }
            prev = Some((gen, wall, mono));
            let jobs: Vec<Arc<Job>> = inner.jobs.lock().unwrap().values().cloned().collect();
            let mut next = TICK_MAX_MS;
            for j in &jobs {
                if let Some(n) = inner.tick_job(j, wall, jump) {
                    next = next.min(n.saturating_sub(wall));
                }
            }
            inner.looks.fetch_add(1, Ordering::SeqCst);
            (clock, next.max(1))
        };
        tokio::select! {
            _ = clock.sleep(next) => {}
            _ = wake.notified() => {}
        }
    }
}

/// Wait for one run: exit, timeout, memory, or an end from outside; then record it.
#[allow(clippy::too_many_arguments)]
async fn watch_run(inner: Arc<Inner>, job: Arc<Job>, mut child: Child, kill_rx: oneshot::Receiver<KillWhy>, done_tx: watch::Sender<bool>, clock: Arc<dyn Clock>, started_mono: u64, timeout: Option<u64>, limit_mb: u64) {
    let pid = child.id();
    let pg = pid.map(|p| p as i32);
    let mut pumps = Vec::new();
    let tee = |stream: LogStream| {
        let (inner, job, clock) = (inner.clone(), job.clone(), clock.clone());
        let log = job.run_log.lock().unwrap().clone();
        move |text: String, cut: bool| {
            let text = jobruns::redact(&text, &inner.secret_values(&job.key.0));
            job.ring.lock().unwrap().push(stream, &text, cut);
            if let Some(l) = &log {
                l.lock().unwrap().line(clock.wall_ms(), stream, &if cut { format!("{text} …") } else { text });
            }
        }
    };
    if let Some(out) = child.stdout.take() {
        pumps.push(tokio::spawn(supervisor::pump_with(out, tee(LogStream::Out))));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(tokio::spawn(supervisor::pump_with(err, tee(LogStream::Err))));
    }
    let grace = Duration::from_millis(inner.stop_grace_ms);
    let deadline = async {
        match timeout {
            Some(t) => until_mono(clock.clone(), started_mono + t).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(deadline);
    tokio::pin!(kill_rx);
    let mut rss = tokio::time::interval(Duration::from_secs(2));
    rss.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (status, ended): (Option<std::process::ExitStatus>, Option<(&'static str, String)>) = loop {
        tokio::select! {
            st = child.wait() => break (st.ok(), None),
            _ = &mut deadline => {
                let t = timeout.unwrap_or_default();
                tracing::warn!(timeout_ms = t, "job run timed out; stopping its process group");
                job.log(&format!("timeout after {}: stopping its process group (SIGTERM, SIGKILL after {})", schedule::dur_words(t), supervisor::fmt_ms(grace.as_millis() as u64)));
                break (terminate(pg, &mut child, grace).await, Some(("timeout", format!("timed out after {}", schedule::dur_words(t)))));
            }
            w = &mut kill_rx => {
                let w = w.unwrap_or(KillWhy { result: "interrupted", why: "stopped".into() });
                job.log(&format!("stopping it: {}", w.why));
                tracing::info!(result = w.result, why = %w.why, "job run being stopped");
                break (terminate(pg, &mut child, grace).await, Some((w.result, w.why)));
            }
            _ = rss.tick() => {
                let Some(pg) = pg else { continue };
                if let Some(mem) = supervisor::group_memory(pg).filter(|m| m.bytes > limit_mb.saturating_mul(1024 * 1024)) {
                    let over = mem.over_text(limit_mb);
                    job.log(&format!("{over} (SIGKILL)"));
                    tracing::warn!(bytes = mem.bytes, measured = mem.what, limit_mb, "job run over its memory limit (SIGKILL)");
                    unsafe { libc::killpg(pg, libc::SIGKILL) };
                    let st = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(|r| r.ok());
                    break (st, Some(("failed", over)));
                }
            }
        }
    };
    if let Some(pg) = pg {
        // whatever the run forked dies with it
        unsafe { libc::killpg(pg, libc::SIGKILL) };
    }
    for p in pumps {
        let _ = tokio::time::timeout(Duration::from_secs(1), p).await;
    }
    use std::os::unix::process::ExitStatusExt;
    let (exit, signal) = (status.and_then(|s| s.code()), status.and_then(|s| s.signal()));
    let (result, why) = match ended {
        Some((r, w)) => (r.to_owned(), Some(w)),
        None if exit == Some(0) => ("ok".to_owned(), None),
        None => ("failed".to_owned(), None),
    };
    let dur = clock.mono_ms().saturating_sub(started_mono);
    if matches!(result.as_str(), "ok" | "interrupted" | "killed") {
        tracing::info!(app = %job.key.0, role = %job.key.1, result = %result, exit, signal, dur_ms = dur, "job run finished");
    } else {
        tracing::warn!(app = %job.key.0, role = %job.key.1, result = %result, exit, signal, dur_ms = dur, why = why.as_deref().unwrap_or(""), "job run finished");
    }
    job.log(&format!("run {} {} after {}: {result}", job.active.lock().unwrap().as_ref().map(|a| a.id.clone()).unwrap_or_default(), supervisor::exit_text(status), supervisor::fmt_ms(dur)));
    let now = clock.wall_ms();
    let stored = job.run_log.lock().unwrap().take().map(|l| l.lock().unwrap().finish(now));
    // history first, then the status record and `done` together: whoever sees the finished
    // record sees the history line and no run going
    let queued = {
        let mut d = job.d.lock().unwrap();
        if let Some(mut r) = d.last.clone().filter(|r| r.result == "running") {
            r.finished_ms = Some(now);
            r.duration_ms = Some(dur);
            r.exit = exit;
            r.signal = signal;
            r.result = result;
            if why.is_some() {
                r.reason = why;
            }
            if let Some((file, bytes, cut)) = stored {
                (r.log, r.log_bytes, r.truncated) = (file, bytes, cut);
            }
            inner.record(&job, &r);
            jobruns::prune_logs(&jobruns::runs_dir(&inner.apps_state, &job.key.0, &job.key.1), &inner.retention.read().unwrap());
            d.last = Some(r);
        }
        let _ = done_tx.send(true);
        std::mem::replace(&mut d.queued, false)
    };
    job.persist();
    inner.publish(&job);
    // a queued fire starts now, unless the job is being stopped or removed
    let still_here = inner.jobs.lock().unwrap().get(&job.key).is_some_and(|j| Arc::ptr_eq(j, &job));
    if queued && still_here {
        let now = clock.wall_ms();
        inner.start(&job, "queued", now, Some("waited for the previous run (overlap = queue)".into()));
    }
}

/// SIGTERM the group, SIGKILL after `grace`; the exit status.
async fn terminate(pg: Option<i32>, child: &mut Child, grace: Duration) -> Option<std::process::ExitStatus> {
    if let Some(pg) = pg {
        unsafe { libc::killpg(pg, libc::SIGTERM) };
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(st) => st.ok(),
        Err(_) => {
            if let Some(pg) = pg {
                unsafe { libc::killpg(pg, libc::SIGKILL) };
            }
            let _ = child.start_kill();
            tokio::time::timeout(Duration::from_secs(1), child.wait()).await.ok().and_then(|r| r.ok())
        }
    }
}

#[cfg(test)]
mod tests {
    //! The job runner with a [`FakeClock`]: overlap, timeout, failed state, restart. Condition
    //! waits only (`until`), no sleeps on the schedule.
    use super::*;
    use mmux_fleet::RunDecl;

    /// 2025-12-10 10:00:30 UTC.
    const T0: u64 = 1_765_360_830_000;

    struct Rig {
        _dir: tempfile::TempDir,
        root: PathBuf,
        clock: Arc<FakeClock>,
    }

    fn rig() -> Rig {
        let dir = tempfile::Builder::new().prefix("mmjob").tempdir_in("/tmp").unwrap();
        let root = dir.path().to_owned();
        Rig { _dir: dir, root, clock: FakeClock::new(T0) }
    }

    impl Rig {
        fn jobs(&self) -> Arc<Jobs> {
            let j = Jobs::new(self.root.join("state/apps"), self.root.join("mmuxd.sock"), Arc::new(|| "atlas".to_owned()), 300);
            j.set_clock(self.clock.clone());
            j
        }
        /// `sh job.sh` in the bundle dir.
        fn spec(&self, script: &str) -> InstanceSpec {
            let bundle = self.root.join("bundle");
            std::fs::create_dir_all(&bundle).unwrap();
            std::fs::write(bundle.join("job.sh"), script).unwrap();
            InstanceSpec {
                app: "backup".into(),
                role: "nightly".into(),
                version: "abcd1234".into(),
                dir: bundle,
                service: RunDecl { exec: vec!["sh".into(), "job.sh".into()], ..Default::default() }.as_service(),
                env: BTreeMap::new(),
                socket: self.root.join("app.sock"),
                state_dir: self.root.join("state/apps/backup/data"),
                ready_gate: false,
            }
        }
        fn file(&self, name: &str) -> PathBuf { self.root.join("bundle").join(name) }
    }

    fn sch(cron: &str, f: impl FnOnce(&mut Schedule)) -> Schedule {
        let mut s = Schedule { cron: cron.into(), tz: Some("UTC".into()), ..Default::default() };
        f(&mut s);
        s
    }

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(15);
        while !f() {
            assert!(tokio::time::Instant::now() < end, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn job(j: &Jobs) -> JobStatus { *j.status()[0].job.clone().unwrap() }
    fn last(j: &Jobs) -> JobRun { job(j).last.expect("a run") }
    fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
    fn pid_in(p: &Path) -> Option<i32> { std::fs::read_to_string(p).ok()?.trim().parse().ok() }

    /// Waits for `go` (a file), so the test decides when a run ends.
    const GATED: &str = "echo \"run $MMUX_JOB_TRIGGER\"\nwhile [ ! -f go ]; do sleep 0.02; done\n";

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlap_skip_leaves_the_run_alone() {
        let r = rig();
        let j = r.jobs();
        j.ensure(r.spec(GATED), sch("0 3 * * *", |s| s.overlap = Overlap::Skip));
        assert_eq!(j.status()[0].state, InstanceState::Scheduled);
        let a = j.fire_now("backup", "nightly").unwrap();
        assert_eq!(a.outcome, "started");
        assert_eq!(j.status()[0].state, InstanceState::Running);
        let b = j.fire_now("backup", "nightly").unwrap();
        assert_eq!(b.outcome, "skipped", "{b:?}");
        assert!(b.reason.unwrap().contains("overlap = skip"));
        assert_eq!(job(&j).last_skip.unwrap().result, "skipped");
        assert_eq!(last(&j).id, a.run, "the first run is untouched");
        std::fs::write(r.file("go"), "").unwrap();
        until("the run to end ok", || last(&j).result == "ok").await;
        assert_eq!(job(&j).runs, 1);
        assert_eq!(j.status()[0].state, InstanceState::Scheduled);
        j.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlap_queue_runs_one_more_after() {
        let r = rig();
        let j = r.jobs();
        j.ensure(r.spec(GATED), sch("0 3 * * *", |s| s.overlap = Overlap::Queue));
        let a = j.fire_now("backup", "nightly").unwrap();
        assert_eq!(j.fire_now("backup", "nightly").unwrap().outcome, "queued");
        assert_eq!(j.fire_now("backup", "nightly").unwrap().outcome, "queued", "at most one waits");
        assert!(job(&j).queued);
        assert_eq!(last(&j).id, a.run);
        std::fs::write(r.file("go"), "").unwrap();
        until("the queued run to finish", || { let l = last(&j); l.trigger == "queued" && l.result == "ok" }).await;
        assert_eq!(job(&j).runs, 2, "one run, then exactly one queued run");
        assert!(!job(&j).queued);
        j.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlap_kill_stops_the_run_and_starts_again() {
        let r = rig();
        let j = r.jobs();
        j.ensure(r.spec("echo $$ > pid.$MMUX_JOB_TRIGGER\nexec sleep 300\n"), sch("0 3 * * *", |s| s.overlap = Overlap::Kill));
        j.fire_now("backup", "nightly").unwrap();
        until("the first pid", || pid_in(&r.file("pid.manual")).is_some()).await;
        let first = pid_in(&r.file("pid.manual")).unwrap();
        std::fs::remove_file(r.file("pid.manual")).unwrap();
        let b = j.fire_now("backup", "nightly").unwrap();
        assert_eq!(b.outcome, "restarted");
        until("the second run", || pid_in(&r.file("pid.manual")).is_some() && last(&j).id == b.run).await;
        until("the first run gone", || !alive(first)).await;
        let l = last(&j);
        assert_eq!((l.id.as_str(), l.result.as_str()), (b.run.as_str(), "running"));
        let logs = j.logs("backup", "nightly", 0, 0).unwrap().lines.into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(logs.contains("overlap = kill"), "{logs}");
        assert_eq!(job(&j).runs, 2);
        j.shutdown_all().await;
        assert!(!alive(pid_in(&r.file("pid.manual")).unwrap()), "shutdown ends the run");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timeout_kills_the_process_group() {
        let r = rig();
        let j = r.jobs();
        // the run forks a grandchild in its group, then waits
        j.ensure(r.spec("sleep 300 &\necho $! > grandchild\nwait\n"), sch("0 3 * * *", |s| s.timeout = Some("10m".into())));
        j.fire_now("backup", "nightly").unwrap();
        until("the grandchild", || pid_in(&r.file("grandchild")).is_some()).await;
        let gc = pid_in(&r.file("grandchild")).unwrap();
        assert!(alive(gc));
        r.clock.advance(9 * 60_000);
        assert_eq!(last(&j).result, "running", "not yet");
        r.clock.advance(60_000 + 1);
        until("the timeout", || last(&j).result == "timeout").await;
        until("the grandchild killed", || !alive(gc)).await;
        let l = last(&j);
        assert_eq!(l.reason.as_deref(), Some("timed out after 10 minutes"));
        assert_eq!(j.status()[0].state, InstanceState::Failed, "the last run failed");
        j.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_run_then_ok_run() {
        let r = rig();
        let j = r.jobs();
        j.ensure(r.spec("[ -f go ] || exit 3\n"), sch("0 3 * * *", |_| ()));
        j.fire_now("backup", "nightly").unwrap();
        until("the failed run", || last(&j).result == "failed").await;
        assert_eq!((last(&j).exit, j.status()[0].state), (Some(3), InstanceState::Failed));
        assert_eq!(j.status()[0].reason.as_deref(), Some("last run failed (exit 3)"));
        std::fs::write(r.file("go"), "").unwrap();
        j.fire_now("backup", "nightly").unwrap();
        until("the ok run", || last(&j).result == "ok").await;
        assert_eq!(j.status()[0].state, InstanceState::Scheduled);
        j.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn state_survives_a_daemon_restart() {
        let r = rig();
        let path = r.root.join("state/apps/backup/jobs/nightly.json");
        let s = sch("0 * * * *", |_| ());
        {
            let j = r.jobs();
            j.ensure(r.spec("echo \"$MMUX_JOB_TRIGGER $MMUX_JOB_SLOT_MS\"\n"), s.clone());
            assert_eq!(job(&j).next_ms, Some(T0 - 30_000 + 3_600_000), "11:00 UTC");
            let before = j.looks();
            r.clock.advance(3_600_000); // 11:00:30: the 11:00 slot, on time
            until("the 11:00 run", || j.looks() > before && job(&j).last.is_some_and(|l| l.result == "ok")).await;
            assert_eq!((last(&j).trigger.as_str(), last(&j).slot_ms), ("scheduled", T0 - 30_000 + 3_600_000));
            j.shutdown_all().await;
        }
        assert!(path.exists(), "durable state at {}", path.display());
        // the daemon is down for 3 hours (12:00, 13:00 and 14:00 missed), then a new one starts
        r.clock.advance(3 * 3_600_000);
        let j = r.jobs();
        j.ensure(r.spec("echo \"$MMUX_JOB_TRIGGER $MMUX_JOB_SLOT_MS\"\n"), s);
        until("the catch-up run", || job(&j).last.is_some_and(|l| l.trigger == "caught_up" && l.result == "ok")).await;
        let l = last(&j);
        assert_eq!(l.slot_ms, T0 - 30_000 + 4 * 3_600_000, "the newest missed slot (14:00)");
        let why = l.reason.unwrap();
        assert!(why.starts_with("missed 3 runs: mmuxd was not running"), "{why}");
        assert_eq!(job(&j).runs, 2, "the run count carried over");
        assert_eq!(job(&j).next_ms, Some(T0 - 30_000 + 5 * 3_600_000));
        // the run history and both runs' output survived the restart
        let h = j.history("backup", Some("nightly"), 0);
        assert_eq!(h.iter().map(|r| (r.trigger.as_str(), r.result.as_str())).collect::<Vec<_>>(), [("scheduled", "ok"), ("caught_up", "ok")]);
        assert!(h.iter().all(|r| r.node == "atlas" && r.version == "abcd1234" && r.role == "nightly" && r.exit == Some(0)), "{h:?}");
        let first = j.run_log("backup", "nightly", &h[0].id, 0).expect("the pre-restart run's output");
        assert!(first.lines.iter().any(|l| l.stream == LogStream::Out && l.text == format!("scheduled {}", T0 - 30_000 + 3_600_000)), "{:?}", first.lines);
        j.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stored_output_is_redacted_capped_and_rotated() {
        let r = rig();
        let j = r.jobs();
        j.set_retention(Retention { history_runs: 3, history_bytes: 1 << 20, logs_runs: 2, logs_bytes: 1 << 20, run_log_bytes: 2_000 });
        j.set_secrets(Arc::new(|app: &str| if app == "backup" { vec!["s3cr3t-T0KEN".to_owned()] } else { Vec::new() }));
        // prints the secret (as a job handed it would) on both streams, then 200 numbered lines (over the 2 KB
        // cap). The two pipes are read concurrently: under load the stderr copy can arrive after the head is
        // full and fall in the dropped middle, so the kept head is asserted on the stdout copy
        j.ensure(r.spec("echo \"token=s3cr3t-T0KEN\" >&2\necho \"token=s3cr3t-T0KEN\"\ni=0; while [ $i -lt 200 ]; do echo \"line $i\"; i=$((i+1)); done\nexit 4\n"), sch("0 3 * * *", |_| ()));
        let mut ids = Vec::new();
        for n in 1..=4u64 {
            ids.push(j.fire_now("backup", "nightly").unwrap().run);
            until("the run to end", || job(&j).runs == n && last(&j).result == "failed").await;
        }
        let h = j.history("backup", Some("nightly"), 0);
        assert_eq!(h.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), ids[1..], "history rotated to the newest 3");
        let l = &h[2];
        assert_eq!((l.exit, l.result.as_str(), l.trigger.as_str(), l.truncated), (Some(4), "failed", "manual", true), "{l:?}");
        assert!(l.log_bytes > 2_000 && l.log.as_deref() == Some(&format!("{}.log", l.id)[..]));
        // the stored output: no secret, the head, the drop marker, the tail
        let out = j.run_log("backup", "nightly", "last", 0).unwrap();
        let text: Vec<&str> = out.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(text.contains(&"token=***"), "{text:?}");
        assert!(text.iter().any(|t| t.contains("bytes dropped")) && text.contains(&"line 199") && text.contains(&"line 0"), "{text:?}");
        let runs = r.root.join("state/apps/backup/jobs/nightly/runs");
        let raw: String = std::fs::read_dir(&runs).unwrap().map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        assert!(!raw.contains("s3cr3t-T0KEN"), "the secret never reaches the disk");
        let live = j.logs("backup", "nightly", 0, 0).unwrap().lines;
        assert!(!live.iter().any(|l| l.text.contains("s3cr3t-T0KEN")), "nor the live log");
        assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 2, "run output rotated to the newest 2");
        assert!(j.run_log("backup", "nightly", &ids[0], 0).is_none(), "rotated out of the history");
        let gone = j.run_log("backup", "nightly", &ids[1], 0).unwrap();
        assert!(gone.lines.is_empty() && gone.run.is_some(), "in the history, output pruned");
        // apps rm: everything goes
        j.purge("backup").await;
        assert!(!r.root.join("state/apps/backup/jobs").exists());
        assert!(j.history("backup", None, 0).is_empty());
    }
}
