//! Supervisor: one long-running process per app instance (CONTRACTS §7.1,
//! §7.3; bead f09).
//!
//! ```text
//!  ensure(spec) ─► runner task (one per instance, per version)
//!
//!    ┌──────────► starting ──spawn──► running ◄──ok── unhealthy ◄── 3 failed checks
//!    │                 └─ ready_gate: stays starting after the spawn until the
//!    │                    service's first bus.serve ([`Supervisor::ready`], f41), at most ready_wait_ms
//!    │                    after its app.hello when that comes within ready_wait_ms of the spawn ([`Supervisor::hello`], f43), else of the spawn
//!    │                                  │                  │ (policy ≠ never: SIGTERM → SIGKILL 5 s)
//!    │                    exit / anon mem > memory_mb / unhealthy kill
//!    │                                  ▼
//!    │     policy says no ─► stopped    ≥ 10 crashes in 10 min ─► failed (crash_loop)
//!    └── backoff (1 s → 60 s ×2; reset after 60 s up)
//!
//!  stop / restart / new version / shutdown_all ─► SIGTERM to the group, SIGKILL after 5 s
//!  every status change ─► EmitFn (topic app.instance; ≤ 4/s per instance, stopped/failed never dropped)
//!  stdout / stderr ─► log ring (512 KiB, lines ≤ 4 KiB cut with …, seq; `sup` = supervisor events)
//! ```
//!
//! Containment is ported from `mmux_plugin_host::process`: own process group,
//! RLIMIT_CORE 0, RLIMIT_CPU (`cpu_secs`), RLIMIT_NOFILE (`nofile`, 4096), a
//! memory watchdog over the whole group (`memory_mb`, 1024; anonymous memory,
//! not RSS: [`group_memory`], GitHub #11) and `killpg`. After
//! the leader exits the group is SIGKILLed, so nothing a service forked
//! outlives it. The child env is cleared to a small allowlist plus §7.1:
//! the daemon's own env (tokens, keys) never reaches a service.
//!
//! **Daemon handoff (re-exec, H1) keeps nothing.** Instances are not part of
//! the handoff manifest: their pipes are close-on-exec, so the daemon must
//! `shutdown_all()` before it execs, and the new daemon's boot reconcile
//! starts them again (fresh logs, restart count 0).
//!
//! **PATH** (GitHub #10): on macOS a child's PATH is mmuxd's own dir, then the
//! user's login-shell PATH ([`super::loginpath`], captured once), then the
//! daemon's PATH entries not already in it; elsewhere mmuxd's dir + the
//! daemon's PATH. A bare `exec[0]` not found on that PATH is not spawned: the
//! instance goes `failed` with reason `exec: <prog> not found on PATH` (no
//! crash loop; `app.restart` or a new version tries again).
//!
//! Wiring for the glue (f02): [`Supervisor::set_emit`] with
//! [`event_emitter`] on the daemon's events, [`Supervisor::set_probe`] for
//! `req:` health, [`Supervisor::health_ok`] for the app socket's `health.ok`.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use super::loginpath::{self, LoginPath};
use mmux_fleet::{Health, Limits, Restart, Runtime, Service};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, AppLogsResult, InstanceState, InstanceStatus, LogLine, LogStream},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::{mpsc, watch},
};

/// Log ring size per instance.
pub const LOG_RING_BYTES: usize = 512 * 1024;
/// Longest kept log line (a longer one is cut and ends with `…`).
pub const MAX_LINE: usize = 4 * 1024;
/// `app.logs` default page size.
pub const DEFAULT_LOG_PAGE: usize = 64 * 1024;
/// SIGTERM → SIGKILL grace.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// Marker appended to a cut line.
const CUT: &str = "…";
/// Daemon env vars a service inherits (everything else is cleared).
const INHERITED_ENV: &[&str] = &["HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TMPDIR", "TZ"];
/// Run records kept per instance ([`Supervisor::runs`]).
const MAX_RUNS: usize = 64;

/// This node's name (the bus node; `""` before the first relay attach).
pub type NodeFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Receives every published [`InstanceStatus`] (topic `app.instance`).
pub type EmitFn = Arc<dyn Fn(&InstanceStatus) + Send + Sync>;

/// An [`EmitFn`] that broadcasts topic `app.instance` on the daemon's events.
pub fn event_emitter(tx: tokio::sync::broadcast::Sender<mmux_proto::Event>) -> EmitFn {
    Arc::new(move |s: &InstanceStatus| {
        if let Ok(ev) = mmux_proto::Event::typed::<mmux_proto::fleet::t::AppInstance>(s) {
            let _ = tx.send(ev);
        }
    })
}

/// `health = "req:<topic>"`: a bus request from the daemon to the instance
/// (implemented by the glue; tests pass a fake). `Ok` = answered in time.
#[async_trait]
pub trait HealthProbe: Send + Sync {
    async fn request(&self, app: &str, role: &str, topic: &str, timeout: Duration) -> Result<(), String>;
}

/// Timings and thresholds; [`Default`] = CONTRACTS §7.3 (tests shrink them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorOpts {
    /// First restart delay (doubles per crash).
    pub backoff_base_ms: u64,
    pub backoff_max_ms: u64,
    /// A run at least this long resets the backoff to the base.
    pub healthy_reset_ms: u64,
    /// This many crashes inside `crash_window_ms` → `failed` (`crash_loop`).
    pub crash_limit: usize,
    pub crash_window_ms: u64,
    pub health_every_ms: u64,
    pub health_timeout_ms: u64,
    /// First check this long after start.
    pub health_grace_ms: u64,
    /// Consecutive failed checks → `unhealthy`.
    pub health_failures: u32,
    /// `push`: longest gap between `health.ok`s.
    pub push_window_ms: u64,
    /// Memory watchdog period ([`group_memory`]).
    pub rss_every_ms: u64,
    /// SIGTERM → SIGKILL.
    pub stop_grace_ms: u64,
    /// Min gap between two non-terminal `app.instance` events of one instance (250 = 4/s).
    pub emit_gap_ms: u64,
    /// f41: a gated process that never calls `bus.serve` goes `running` this long after its `app.hello` if that came within this long of the spawn, else after the spawn (f43; with a log line).
    pub ready_wait_ms: u64,
}

impl Default for SupervisorOpts {
    fn default() -> Self {
        SupervisorOpts {
            backoff_base_ms: 1_000,
            backoff_max_ms: 60_000,
            healthy_reset_ms: 60_000,
            crash_limit: 10,
            crash_window_ms: 600_000,
            health_every_ms: 10_000,
            health_timeout_ms: 5_000,
            health_grace_ms: 2_000,
            health_failures: 3,
            push_window_ms: 30_000,
            rss_every_ms: 2_000,
            stop_grace_ms: STOP_GRACE.as_millis() as u64,
            emit_gap_ms: 250,
            ready_wait_ms: 5_000, // f41
        }
    }
}

/// What to run (CONTRACTS §7.3).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstanceSpec {
    pub app: String,
    pub role: String,
    /// Bundle tree sha8 (`MMUX_APP_VERSION`).
    pub version: String,
    /// The active bundle dir (cwd).
    pub dir: PathBuf,
    pub service: Service,
    /// Extra env: manifest `env` + `MMUX_CONFIG_<NAME>` values (the glue builds it). Never secrets.
    pub env: BTreeMap<String, String>,
    /// The instance's app socket (`MMUX_APP_SOCKET`).
    pub socket: PathBuf,
    /// `<state_dir>/apps/<app>/data` (`MMUX_APP_STATE`, created `0700`).
    pub state_dir: PathBuf,
    /// f41: the role declares `serve` topics, so a spawned process stays
    /// `starting` until it says it serves them ([`Supervisor::ready`]);
    /// `false` = `running` at spawn (any process).
    pub ready_gate: bool,
}

/// One process run of an instance (the supervisor's recorded timestamps).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunRecord {
    pub pid: Option<u32>,
    pub version: String,
    pub started_ms: u64,
    pub exited_ms: Option<u64>,
    /// Exit code, or `-signal` when killed by a signal.
    pub exit: Option<i32>,
    /// Why the supervisor ended it: `unhealthy`, `memory`, `stopped`, `spawn: …`.
    pub cause: Option<String>,
    /// The backoff before the next run (`None`: no restart followed).
    pub backoff_ms: Option<u64>,
}

fn reserved_env(k: &str) -> bool { k.starts_with("MMUX_APP") || k == "MMUX_ROLE" || k == "MMUX_NODE" || k == "MMUXD_SOCKET" || k == "PATH" }

/// The §7.1 environment of an instance, in this order: the inherited
/// allowlist (`HOME`, `USER`, locale, `TMPDIR`, …), the manifest
/// `service.env`, `spec.env`, then the identity vars and `PATH` (the
/// daemon's dir first), which neither env can override. The child's env is
/// cleared first, so nothing else of the daemon's env leaks.
pub fn instance_env(spec: &InstanceSpec, node: &str, mmuxd_socket: &Path) -> Vec<(String, String)> { instance_env_with(spec, node, mmuxd_socket, &loginpath::global()) }

/// [`instance_env`] with the PATH from `login` ([`LoginPath::child_path`]).
pub fn instance_env_with(spec: &InstanceSpec, node: &str, mmuxd_socket: &Path, login: &LoginPath) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = INHERITED_ENV.iter().filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_owned(), v))).collect();
    for (k, v) in spec.service.env.iter().chain(&spec.env) {
        if !reserved_env(k) {
            env.push((k.clone(), v.clone()));
        }
    }
    let own = std::env::var("PATH").unwrap_or_default();
    let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_string_lossy().into_owned()));
    let path = login.child_path(dir.as_deref(), &own);
    env.extend([
        ("MMUX_APP".to_owned(), spec.app.clone()),
        ("MMUX_ROLE".to_owned(), spec.role.clone()),
        ("MMUX_NODE".to_owned(), node.to_owned()),
        ("MMUX_APP_VERSION".to_owned(), spec.version.clone()),
        ("MMUX_APP_SOCKET".to_owned(), spec.socket.to_string_lossy().into_owned()),
        ("MMUX_APP_STATE".to_owned(), spec.state_dir.to_string_lossy().into_owned()),
        ("MMUXD_SOCKET".to_owned(), mmuxd_socket.to_string_lossy().into_owned()),
        ("PATH".to_owned(), path),
    ]);
    env
}

// ------------------------------------------------------------------ log ring

/// One instance's log ring (kept across restarts and versions; a job role's across its runs).
#[derive(Debug, Default)]
pub(crate) struct LogRing {
    lines: VecDeque<LogLine>,
    bytes: usize,
    last_seq: u64,
    /// Lines evicted to stay under [`LOG_RING_BYTES`].
    dropped: u64,
}

/// `text` cut to [`MAX_LINE`] bytes ending in `…` (char boundary).
fn cut_line(text: &mut String) {
    let mut cut = MAX_LINE - CUT.len();
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str(CUT);
}

impl LogRing {
    /// Append one line; `cut` = the reader already dropped the rest of it.
    pub(crate) fn push(&mut self, stream: LogStream, text: &str, cut: bool) {
        let mut text = text.trim_end_matches(['\r', '\n']).to_owned();
        if cut || text.len() > MAX_LINE {
            cut_line(&mut text);
        }
        self.last_seq += 1;
        self.bytes += text.len();
        self.lines.push_back(LogLine { seq: self.last_seq, t_ms: crate::now_ms(), stream, text });
        while self.bytes > LOG_RING_BYTES {
            let Some(old) = self.lines.pop_front() else { break };
            self.bytes -= old.text.len();
            self.dropped += 1;
        }
    }

    pub(crate) fn read(&self, since_seq: u64, max_bytes: u64) -> AppLogsResult {
        let max = if max_bytes == 0 { DEFAULT_LOG_PAGE } else { max_bytes as usize };
        let truncated = self.lines.front().is_some_and(|l| l.seq > since_seq + 1);
        let (mut lines, mut used) = (Vec::new(), 0usize);
        for l in self.lines.iter().filter(|l| l.seq > since_seq) {
            if used + l.text.len() > max && !lines.is_empty() {
                break;
            }
            used += l.text.len();
            lines.push(l.clone());
        }
        let next_seq = lines.last().map_or(since_seq, |l: &LogLine| l.seq);
        AppLogsResult { lines, next_seq, truncated, run: None }
    }
}

// ------------------------------------------------------------------ instance

/// Shared by the supervisor and every runner.
struct Hub {
    mmuxd_socket: PathBuf,
    node: NodeFn,
    opts: SupervisorOpts,
    emit: Mutex<Option<EmitFn>>,
    probe: Mutex<Option<Arc<dyn HealthProbe>>>,
    /// Where a child's PATH comes from (default: [`loginpath::global`]).
    login: Mutex<Arc<LoginPath>>,
}

impl Hub {
    fn login(&self) -> Arc<LoginPath> { self.login.lock().unwrap().clone() }
}

#[derive(Default)]
struct Emitter {
    last: Option<Instant>,
    /// A coalesced flush is scheduled.
    pending: bool,
}

/// Crash window, backoff and run history.
#[derive(Default)]
struct Life {
    crashes: VecDeque<Instant>,
    /// Next restart delay.
    backoff_ms: u64,
    runs: VecDeque<RunRecord>,
}

/// The running runner task of an instance.
struct Runner {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

/// One supervised (app, role), across restarts and versions.
struct Instance {
    hub: Arc<Hub>,
    spec: Mutex<InstanceSpec>,
    status: Mutex<InstanceStatus>,
    ring: Arc<Mutex<LogRing>>,
    emitter: Mutex<Emitter>,
    life: Mutex<Life>,
    /// Last `health.ok` (push health).
    push_ok: Mutex<Instant>,
    runner: Mutex<Option<Runner>>,
    /// f41: the current process said it serves its declared topics (reset before every spawn).
    ready: Mutex<bool>,
    /// f43: the current process said `app.hello` (reset before every spawn); the ready_wait fallback counts from it.
    hello: watch::Sender<bool>, // f43
}

impl Instance {
    fn new(hub: Arc<Hub>, spec: InstanceSpec) -> Arc<Instance> {
        let status = InstanceStatus { app: spec.app.clone(), role: spec.role.clone(), version: spec.version.clone(), state: InstanceState::Stopped, since_ms: crate::now_ms(), ..Default::default() };
        let backoff_ms = hub.opts.backoff_base_ms;
        Arc::new(Instance {
            hub,
            spec: Mutex::new(spec),
            status: Mutex::new(status),
            ring: Arc::default(),
            emitter: Mutex::new(Emitter::default()),
            life: Mutex::new(Life { backoff_ms, ..Default::default() }),
            push_ok: Mutex::new(Instant::now()),
            runner: Mutex::new(None),
            ready: Mutex::new(false),
            hello: watch::channel(false).0, // f43
        })
    }

    fn log(&self, stream: LogStream, text: &str) { self.ring.lock().unwrap().push(stream, text, false); }

    fn snapshot(&self) -> InstanceStatus {
        let mut s = self.status.lock().unwrap().clone();
        if s.node.is_empty() {
            s.node = (self.hub.node)();
        }
        s
    }

    /// Change the status; a real change is published.
    fn set(self: &Arc<Self>, f: impl FnOnce(&mut InstanceStatus)) {
        let changed = {
            let mut s = self.status.lock().unwrap();
            let before = s.clone();
            f(&mut s);
            if s.state != before.state {
                s.since_ms = crate::now_ms();
            }
            *s != before
        };
        if changed {
            self.publish();
        }
    }

    /// Emit the current status now, or coalesce it into one flush per
    /// `emit_gap_ms`. `stopped` / `failed` always go out at once, in order.
    fn publish(self: &Arc<Self>) {
        let Some(emit) = self.hub.emit.lock().unwrap().clone() else { return };
        let gap = Duration::from_millis(self.hub.opts.emit_gap_ms);
        let mut e = self.emitter.lock().unwrap();
        let snap = self.snapshot();
        let terminal = matches!(snap.state, InstanceState::Stopped | InstanceState::Failed);
        let now = Instant::now();
        if terminal || e.last.is_none_or(|l| now.duration_since(l) >= gap) {
            e.last = Some(now);
            e.pending = false;
            emit(&snap);
            return;
        }
        if e.pending {
            return;
        }
        e.pending = true;
        let wait = gap.saturating_sub(now.duration_since(e.last.unwrap_or(now)));
        let me = self.clone();
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(emit) = me.hub.emit.lock().unwrap().clone() else { return };
            let mut e = me.emitter.lock().unwrap();
            if e.pending {
                e.pending = false;
                e.last = Some(Instant::now());
                emit(&me.snapshot());
            }
        });
    }

    /// f41: the state of a live process: `running` once ready (or ungated), else `starting`.
    fn live_state(&self, spec: &InstanceSpec) -> InstanceState {
        if !spec.ready_gate || *self.ready.lock().unwrap() {
            InstanceState::Running
        } else {
            InstanceState::Starting
        }
    }

    fn runner_alive(&self) -> bool { self.runner.lock().unwrap().as_ref().is_some_and(|r| !*r.done.borrow()) }

    /// Forget the crash window and the backoff (`restart`, new version).
    fn reset_life(&self) {
        let mut l = self.life.lock().unwrap();
        l.crashes.clear();
        l.backoff_ms = self.hub.opts.backoff_base_ms;
    }

    fn push_run(&self, r: RunRecord) {
        let mut l = self.life.lock().unwrap();
        if l.runs.len() == MAX_RUNS {
            l.runs.pop_front();
        }
        l.runs.push_back(r);
    }

    fn start_runner(self: &Arc<Self>) {
        let (stop, stop_rx) = watch::channel(false);
        let (done_tx, done) = watch::channel(false);
        let spec = self.spec.lock().unwrap().clone();
        *self.runner.lock().unwrap() = Some(Runner { stop, done });
        // the first process starts before ensure / restart return
        self.set(|s| {
            s.state = InstanceState::Starting;
            s.version = spec.version.clone();
            s.pid = None;
            s.reason = None;
        });
        let started = (Instant::now(), crate::now_ms());
        *self.ready.lock().unwrap() = false; // f41
        self.hello.send_replace(false); // f43
        let child = spawn_instance(self, &spec);
        if let Ok(c) = &child {
            let pid = c.id();
            let state = self.live_state(&spec); // f41
            self.set(|s| {
                s.state = state;
                s.pid = pid;
            });
        }
        let span = tracing::info_span!("app_instance", app = %spec.app, role = %spec.role, version = %spec.version);
        tokio::spawn(tracing::Instrument::instrument(run(self.clone(), spec, stop_rx, done_tx, Some((child, started))), span));
    }

    /// Stop the runner (SIGTERM → SIGKILL) and wait for it.
    async fn stop_runner(&self) {
        let Some(r) = self.runner.lock().unwrap().take() else { return };
        let _ = r.stop.send(true);
        let mut done = r.done;
        let limit = Duration::from_millis(self.hub.opts.stop_grace_ms) + Duration::from_secs(3);
        let _ = tokio::time::timeout(limit, done.wait_for(|d| *d)).await;
    }
}

/// Resolves once `stop` is set (or its sender is gone).
async fn stop_requested(stop: &mut watch::Receiver<bool>) { let _ = stop.wait_for(|s| *s).await; }

/// Sends `done` when the runner ends, however it ends.
struct DoneGuard(watch::Sender<bool>);
impl Drop for DoneGuard {
    fn drop(&mut self) { let _ = self.0.send(true); }
}

/// How one process run ended.
struct Outcome {
    pid: Option<u32>,
    status: Option<ExitStatus>,
    cause: Option<String>,
    /// Ended by `stop` (no restart).
    stopped: bool,
}

impl Outcome {
    fn exit(&self) -> Option<i32> { self.status.and_then(|s| s.code().or_else(|| s.signal().map(|n| -n))) }
}

pub(crate) fn fmt_ms(ms: u64) -> String {
    if ms % 1000 == 0 {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// `SIGTERM` for 15, …
pub fn signal_name(sig: i32) -> String {
    let n = match sig {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGSYS => "SIGSYS",
        _ => return format!("signal {sig}"),
    };
    n.to_owned()
}

pub(crate) fn exit_text(st: Option<ExitStatus>) -> String {
    match st {
        Some(s) => match (s.code(), s.signal()) {
            (Some(c), _) => format!("exited with code {c}"),
            (None, Some(n)) => format!("killed by {}", signal_name(n)),
            _ => format!("exited: {s}"),
        },
        None => "exited (status unknown)".to_owned(),
    }
}

/// The instance lifecycle: start, supervise, restart with backoff, until
/// stopped, the policy says no, or a crash loop.
/// `first`: the process `start_runner` already spawned, with its start times.
type FirstRun = (std::io::Result<Child>, (Instant, u64));

async fn run(inst: Arc<Instance>, spec: InstanceSpec, mut stop: watch::Receiver<bool>, done: watch::Sender<bool>, mut first: Option<FirstRun>) {
    let _done = DoneGuard(done);
    let o = inst.hub.opts.clone();
    loop {
        if *stop.borrow() {
            inst.set(|s| {
                s.state = InstanceState::Stopped;
                s.pid = None;
            });
            return;
        }
        let (child, (started, started_ms)) = match first.take() {
            Some(f) => f,
            None => {
                inst.set(|s| {
                    s.state = InstanceState::Starting;
                    s.pid = None;
                    s.reason = None;
                    s.restarts += 1;
                });
                let started = (Instant::now(), crate::now_ms());
                *inst.ready.lock().unwrap() = false; // f41
                inst.hello.send_replace(false); // f43
                (spawn_instance(&inst, &spec), started)
            }
        };
        let out = match child {
            Ok(child) => supervise(&inst, &spec, child, &mut stop).await,
            Err(e) if not_on_path(&e) => {
                // a missing program is not a crash: no restart until app.restart / a new version
                let why = e.to_string();
                tracing::error!(err = %why, "service program not found on PATH; failed until app.restart or a new version");
                inst.log(LogStream::Sup, &why);
                inst.push_run(RunRecord { version: spec.version.clone(), started_ms, exited_ms: Some(crate::now_ms()), cause: Some(why.clone()), ..Default::default() });
                inst.set(|s| {
                    s.state = InstanceState::Failed;
                    s.pid = None;
                    s.reason = Some(why);
                });
                return;
            }
            Err(e) => {
                let argv0 = spec.service.exec.first().map_or("", |s| s.as_str());
                tracing::error!(argv0, args = spec.service.exec.len().saturating_sub(1), err = %e, "service spawn failed");
                let why = format!("spawn {argv0}: {e}");
                inst.log(LogStream::Sup, &why);
                Outcome { pid: None, status: None, cause: Some(why), stopped: false }
            }
        };
        let ran = started.elapsed();
        let mut rec = RunRecord { pid: out.pid, version: spec.version.clone(), started_ms, exited_ms: Some(crate::now_ms()), exit: out.exit(), cause: out.cause.clone(), backoff_ms: None };
        let last_exit = out.exit();
        let dur_ms = ran.as_millis() as u64;
        if out.stopped {
            tracing::info!(pid = out.pid, exit = last_exit, dur_ms, "service stopped");
            rec.cause = Some("stopped".into());
            inst.push_run(rec);
            inst.set(|s| {
                s.state = InstanceState::Stopped;
                s.pid = None;
                s.last_exit = last_exit;
            });
            return;
        }
        let failure = out.cause.is_some() || out.status.is_none_or(|s| s.code() != Some(0));
        let again = match spec.service.restart {
            Restart::Always => true,
            Restart::OnFailure => failure,
            Restart::Never => false,
        };
        if failure {
            tracing::warn!(pid = out.pid, exit = last_exit, cause = out.cause.as_deref().unwrap_or(""), dur_ms, "service exited");
        } else {
            tracing::info!(pid = out.pid, exit = last_exit, dur_ms, "service exited");
        }
        if !again {
            tracing::info!(restart = ?spec.service.restart, "service not restarting");
            inst.push_run(rec);
            inst.log(LogStream::Sup, &format!("not restarting (restart = {:?})", spec.service.restart));
            inst.set(|s| {
                s.state = InstanceState::Stopped;
                s.pid = None;
                s.last_exit = last_exit;
                s.reason = out.cause.clone();
            });
            return;
        }
        let delay = {
            let mut l = inst.life.lock().unwrap();
            let now = Instant::now();
            l.crashes.push_back(now);
            let window = Duration::from_millis(o.crash_window_ms);
            while l.crashes.front().is_some_and(|t| now.duration_since(*t) > window) {
                l.crashes.pop_front();
            }
            if l.crashes.len() >= o.crash_limit {
                None
            } else {
                if ran >= Duration::from_millis(o.healthy_reset_ms) {
                    l.backoff_ms = o.backoff_base_ms;
                }
                let d = l.backoff_ms;
                l.backoff_ms = d.saturating_mul(2).min(o.backoff_max_ms);
                Some(d)
            }
        };
        let Some(delay) = delay else {
            inst.push_run(rec);
            tracing::error!(crashes = o.crash_limit, window_ms = o.crash_window_ms, "service crash loop; failed until app.restart or a new version");
            inst.log(LogStream::Sup, &format!("crash loop: {} crashes in {}; failed until app.restart or a new version", o.crash_limit, fmt_ms(o.crash_window_ms)));
            inst.set(|s| {
                s.state = InstanceState::Failed;
                s.pid = None;
                s.last_exit = last_exit;
                s.reason = Some(reason::CRASH_LOOP.into());
            });
            return;
        };
        rec.backoff_ms = Some(delay);
        inst.push_run(rec);
        tracing::warn!(backoff_ms = delay, "service restarting after backoff");
        let msg = format!("restart in {}", fmt_ms(delay));
        inst.log(LogStream::Sup, &msg);
        inst.set(|s| {
            s.state = InstanceState::Backoff;
            s.pid = None;
            s.last_exit = last_exit;
            s.reason = Some(msg);
        });
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
            _ = stop_requested(&mut stop) => {}
        }
    }
}

/// Spawn the service contained (ported from `mmux_plugin_host::process::spawn`).
fn spawn_instance(inst: &Instance, spec: &InstanceSpec) -> std::io::Result<Child> { spawn_contained_with(spec, &(inst.hub.node)(), &inst.hub.mmuxd_socket, &[], &inst.hub.login()) }

/// `exec[0]` was not found on the child's PATH (the error [`spawn_contained`] returns for it).
#[derive(Debug)]
pub struct NotOnPath(pub String);

impl std::fmt::Display for NotOnPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "exec: {} not found on PATH", self.0) }
}

impl std::error::Error for NotOnPath {}

/// `e` is a [`NotOnPath`].
pub fn not_on_path(e: &std::io::Error) -> bool { e.get_ref().is_some_and(|i| i.is::<NotOnPath>()) }

/// Spawn `spec.service.exec` contained: [`instance_env`] (+ `extra`), cwd = the bundle, its own
/// process group, rlimits; stdout/stderr piped. Also the job runner's spawn (jobs.rs).
/// The PATH is [`loginpath::global`]'s; a bare `exec[0]` not on it fails with [`NotOnPath`].
pub(crate) fn spawn_contained(spec: &InstanceSpec, node: &str, mmuxd_socket: &Path, extra: &[(String, String)]) -> std::io::Result<Child> { spawn_contained_with(spec, node, mmuxd_socket, extra, &loginpath::global()) }

fn spawn_contained_with(spec: &InstanceSpec, node: &str, mmuxd_socket: &Path, extra: &[(String, String)], login: &LoginPath) -> std::io::Result<Child> {
    if let Err(e) = crate::paths::ensure_private_dir(&spec.state_dir) {
        tracing::warn!(app = %spec.app, role = %spec.role, dir = %spec.state_dir.display(), err = %e, "app state dir");
    }
    let Some((prog, args)) = spec.service.exec.split_first() else { return Err(std::io::Error::other("service.exec is empty")) };
    let mut env = instance_env_with(spec, node, mmuxd_socket, login);
    env.extend(extra.iter().cloned());
    if !prog.contains('/') {
        let path = env.iter().rev().find(|(k, _)| k == "PATH").map_or("", |(_, v)| v.as_str());
        if loginpath::find_on_path(prog, path).is_none() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, NotOnPath(prog.clone())));
        }
    }
    let mut cmd = Command::new(prog);
    cmd.args(args).env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).process_group(0);
    if !spec.dir.as_os_str().is_empty() {
        cmd.current_dir(&spec.dir);
    }
    let cpu = spec.service.limits.cpu_secs;
    let nofile = spec.service.limits.nofile.unwrap_or(Limits::DEFAULT_NOFILE);
    // SAFETY: only async-signal-safe libc calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            mmux_plugin_host::process::cloexec_inherited_fds(); // GH #1 / #15: no other spawn's pipe outlives this exec
            let set = |res, cur: u64, max: u64| {
                let rl = libc::rlimit { rlim_cur: cur as libc::rlim_t, rlim_max: max as libc::rlim_t };
                if libc::setrlimit(res, &rl) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            };
            set(libc::RLIMIT_CORE, 0, 0)?;
            if let Some(cpu) = cpu {
                set(libc::RLIMIT_CPU, cpu, cpu.saturating_add(2))?;
            }
            let mut cur = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut cur) == 0 {
                #[allow(clippy::unnecessary_cast)] // rlim_t is not u64 everywhere
                let n = nofile.min(cur.rlim_max as u64);
                set(libc::RLIMIT_NOFILE, n, n)?;
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// SIGTERM the group, SIGKILL after the grace; the exit status.
async fn terminate(inst: &Instance, pg: Option<i32>, child: &mut Child) -> Option<ExitStatus> {
    let grace = Duration::from_millis(inst.hub.opts.stop_grace_ms);
    if let Some(pg) = pg {
        unsafe { libc::killpg(pg, libc::SIGTERM) };
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(st) => st.ok(),
        Err(_) => {
            inst.log(LogStream::Sup, &format!("did not stop in {} (SIGKILL)", fmt_ms(grace.as_millis() as u64)));
            tracing::warn!(pg, grace_ms = grace.as_millis() as u64, "service did not stop in its grace (SIGKILL)");
            if let Some(pg) = pg {
                unsafe { libc::killpg(pg, libc::SIGKILL) };
            }
            let _ = child.start_kill();
            tokio::time::timeout(Duration::from_secs(1), child.wait()).await.ok().and_then(|r| r.ok())
        }
    }
}

/// Watch one running process: exit, stop, unhealthy, memory.
async fn supervise(inst: &Arc<Instance>, spec: &InstanceSpec, mut child: Child, stop: &mut watch::Receiver<bool>) -> Outcome {
    let o = &inst.hub.opts;
    let pid = child.id();
    let pg = pid.map(|p| p as i32);
    inst.log(LogStream::Sup, &format!("started pid {} (version {})", pid.unwrap_or(0), spec.version));
    tracing::info!(app = %spec.app, role = %spec.role, version = %spec.version, pid, "service started");
    *inst.push_ok.lock().unwrap() = Instant::now();
    let state = inst.live_state(spec); // f41
    inst.set(|s| {
        s.state = state;
        s.pid = pid;
        s.health_ms = None;
    });
    if state == InstanceState::Starting { // f41: a service that never serves is not held in `starting` forever
        let (i, wait, mut hello) = (inst.clone(), inst.hub.opts.ready_wait_ms, inst.hello.subscribe()); // f43
        tokio::spawn(async move {
            // f43: a process that says app.hello within ready_wait of its spawn gets ready_wait from that hello
            // (a slow start is not `running` before it could serve); one that never says hello (any process,
            // §0) still goes `running` ready_wait after the spawn, as before.
            let spawn_end = tokio::time::Instant::now() + Duration::from_millis(wait); // f43
            let helloed = loop { // f43
                if *hello.borrow_and_update() { break true } // f43
                tokio::select! { r = hello.changed() => if r.is_err() { return }, _ = tokio::time::sleep_until(spawn_end) => break false } // f43
            }; // f43
            if helloed { tokio::time::sleep(Duration::from_millis(wait)).await; } // f43
            let mut late = false;
            i.set(|s| if s.state == InstanceState::Starting && pid.is_some() && s.pid == pid { s.state = InstanceState::Running; late = true; });
            if late {
                i.log(LogStream::Sup, &format!("ready: no bus.serve within {}; running anyway", fmt_ms(wait)));
            }
        });
    }
    let mut pumps = Vec::new();
    if let Some(out) = child.stdout.take() {
        pumps.push(tokio::spawn(pump(inst.ring.clone(), out, LogStream::Out)));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(tokio::spawn(pump(inst.ring.clone(), err, LogStream::Err)));
    }
    let (kill_tx, mut kill_rx) = mpsc::channel::<String>(1);
    let health = (spec.service.health != Health::None).then(|| tokio::spawn(health_loop(inst.clone(), spec.clone(), kill_tx)));
    let limit_mb = spec.service.limits.memory_mb.unwrap_or(Limits::DEFAULT_MEMORY_MB);
    let mut rss_tick = tokio::time::interval(Duration::from_millis(o.rss_every_ms.max(1)));
    rss_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (status, cause, stopped) = loop {
        tokio::select! {
            st = child.wait() => break (st.ok(), None, false),
            _ = stop_requested(stop) => {
                inst.log(LogStream::Sup, "stopping (SIGTERM)");
                break (terminate(inst, pg, &mut child).await, None, true);
            }
            Some(why) = kill_rx.recv() => {
                inst.log(LogStream::Sup, &format!("{why}: restarting (SIGTERM)"));
                tracing::warn!(why = %why, "service unhealthy; restarting");
                break (terminate(inst, pg, &mut child).await, Some("unhealthy".to_owned()), false);
            }
            _ = rss_tick.tick() => {
                let Some(pg) = pg else { continue };
                let Some(mem) = group_memory(pg) else { continue };
                if mem.bytes > limit_mb.saturating_mul(1024 * 1024) {
                    inst.log(LogStream::Sup, &format!("{} (SIGKILL)", mem.over_text(limit_mb)));
                    tracing::warn!(bytes = mem.bytes, measured = mem.what, limit_mb, "service over its memory limit (SIGKILL)");
                    unsafe { libc::killpg(pg, libc::SIGKILL) };
                    let st = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(|r| r.ok());
                    break (st, Some("memory".to_owned()), false);
                }
            }
        }
    };
    if let Some(h) = health {
        h.abort();
    }
    if let Some(pg) = pg {
        // whatever the service forked dies with it
        unsafe { libc::killpg(pg, libc::SIGKILL) };
    }
    for p in pumps {
        let _ = tokio::time::timeout(Duration::from_secs(1), p).await;
    }
    inst.log(LogStream::Sup, &exit_text(status));
    Outcome { pid, status, cause, stopped }
}

/// What `limits.memory_mb` holds a group to (GitHub #11): its **anonymous**
/// memory, summed over every process in the group. Not RSS: RSS counts
/// file-backed pages a process mmapped (git mmaps its pack files), so `git
/// fetch` on a big repo looked like a 2 GB service and was SIGKILLed
/// mid-write. Clean file pages can be dropped by the kernel at any time; they
/// are not the service's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupMemory {
    pub bytes: u64,
    /// What `bytes` measured, for the kill line: `anonymous`, or `rss` where
    /// the anonymous reading is not available (Linux before 4.5).
    pub what: &'static str,
}

impl GroupMemory {
    /// `memory 1298 MB (anonymous) over the 1024 MB limit`.
    pub fn over_text(&self, limit_mb: u64) -> String { format!("memory {} MB ({}) over the {limit_mb} MB limit", self.bytes / (1024 * 1024), self.what) }
}

/// [`GroupMemory`] of process group `pg` (the leader alone when the group
/// cannot be listed); `None` when nothing in it could be read. One reading for
/// the service watchdog and the job runner (`jobs.rs`).
///
/// - **Linux:** `RssAnon` from `/proc/<pid>/status` (heap, stacks, private
///   copies of mapped pages). `RssFile` (mmapped and executable files) is left
///   out, and so is `RssShmem`: it also holds mapped tmpfs files (a repo
///   under a tmpfs `/tmp`), which would bring #11 back there. The cost: shared
///   anonymous memory (`MAP_SHARED|MAP_ANONYMOUS`, SysV shm) is not counted.
/// - **macOS:** `proc_pid_rusage` `ri_phys_footprint`: dirty anonymous memory
///   plus its compressed part (what Activity Monitor calls Memory), without
///   clean file-backed pages.
pub fn group_memory(pg: i32) -> Option<GroupMemory> {
    let mut pids = group_pids(pg);
    if pids.is_empty() {
        pids.push(pg as u32);
    }
    let mut what = "anonymous";
    let mut total = None;
    for pid in pids {
        let Some((b, w)) = process_memory(pid) else { continue };
        if w != "anonymous" {
            what = w;
        }
        total = Some(total.unwrap_or(0) + b);
    }
    total.map(|bytes| GroupMemory { bytes, what })
}

#[cfg(target_os = "linux")]
fn process_memory(pid: u32) -> Option<(u64, &'static str)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb = |key: &str| -> Option<u64> {
        status.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok())
    };
    match kb("RssAnon") {
        Some(anon) => Some((anon * 1024, "anonymous")),
        // RssAnon exists since Linux 4.5; before that the only per-process
        // reading is the whole resident set (file pages included), as before #11.
        None => mmux_plugin_host::process::rss_bytes(pid).map(|b| (b, "rss")),
    }
}

#[cfg(target_os = "macos")]
fn process_memory(pid: u32) -> Option<(u64, &'static str)> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::proc_pid_rusage(pid as libc::c_int, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut libc::rusage_info_t) };
    (r == 0).then_some((info.ri_phys_footprint, "anonymous"))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_memory(_pid: u32) -> Option<(u64, &'static str)> { None }

#[cfg(target_os = "macos")]
fn group_pids(pg: i32) -> Vec<u32> {
    let mut buf = [0 as libc::pid_t; 512];
    let size = std::mem::size_of_val(&buf) as libc::c_int;
    let n = unsafe { libc::proc_listpgrppids(pg, buf.as_mut_ptr() as *mut libc::c_void, size) };
    if n <= 0 {
        return Vec::new();
    }
    // the count (or byte size, by libproc version): extra slots stay 0
    buf.iter().take((n as usize).min(buf.len())).filter(|p| **p > 0).map(|p| *p as u32).collect()
}

#[cfg(target_os = "linux")]
fn group_pids(pg: i32) -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
    rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
            // pid (comm) state ppid pgrp …
            let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) else { return false };
            rest.split_whitespace().nth(2).and_then(|g| g.parse::<i32>().ok()) == Some(pg)
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn group_pids(_pg: i32) -> Vec<u32> { Vec::new() }

// ------------------------------------------------------------------ health

/// Probe on the schedule; 3 failures → `unhealthy`, then (policy permitting)
/// ask the supervisor to restart. Recovers to `running` on success.
async fn health_loop(inst: Arc<Instance>, spec: InstanceSpec, kill: mpsc::Sender<String>) {
    let o = inst.hub.opts.clone();
    tokio::time::sleep(Duration::from_millis(o.health_grace_ms)).await;
    let mut fails = 0u32;
    let mut warned = false;
    loop {
        let t0 = Instant::now();
        let r = check(&inst, &spec, &mut warned).await;
        let ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
        match r {
            Ok(()) => {
                if fails >= o.health_failures {
                    inst.log(LogStream::Sup, &format!("health {}: ok again", spec.service.health));
                    tracing::info!(app = %spec.app, role = %spec.role, "service healthy again");
                }
                fails = 0;
                let live = inst.live_state(&spec); // f41
                inst.set(|s| {
                    s.health_ms = Some(ms);
                    if s.state == InstanceState::Unhealthy {
                        s.state = live;
                        s.reason = None;
                    }
                });
            }
            Err(why) => {
                fails += 1;
                inst.log(LogStream::Sup, &format!("health {}: {why} ({fails}/{})", spec.service.health, o.health_failures));
                tracing::debug!(app = %spec.app, role = %spec.role, fails, err = %why, "service health check failed");
                if fails >= o.health_failures {
                    if fails == o.health_failures {
                        tracing::warn!(app = %spec.app, role = %spec.role, fails, err = %why, "service unhealthy");
                        inst.set(|s| {
                            s.state = InstanceState::Unhealthy;
                            s.reason = Some(format!("unhealthy: {why}"));
                        });
                    }
                    if spec.service.restart != Restart::Never {
                        let _ = kill.send(format!("unhealthy after {fails} failed checks")).await;
                        return;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(o.health_every_ms)).await;
    }
}

async fn check(inst: &Instance, spec: &InstanceSpec, warned: &mut bool) -> Result<(), String> {
    let o = &inst.hub.opts;
    let timeout = Duration::from_millis(o.health_timeout_ms);
    match &spec.service.health {
        Health::None => Ok(()),
        Health::Push => {
            let since = inst.push_ok.lock().unwrap().elapsed();
            if since <= Duration::from_millis(o.push_window_ms) {
                Ok(())
            } else {
                Err(format!("no health.ok for {} ms", since.as_millis()))
            }
        }
        Health::Tcp(port) => match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(("127.0.0.1", *port))).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(format!("connect 127.0.0.1:{port}: {e}")),
            Err(_) => Err(format!("connect 127.0.0.1:{port}: timed out")),
        },
        Health::Exec(argv) => {
            let Some((prog, args)) = argv.split_first() else { return Err("empty exec".into()) };
            let mut cmd = Command::new(prog);
            cmd.args(args)
                .env_clear()
                .envs(instance_env_with(spec, &(inst.hub.node)(), &inst.hub.mmuxd_socket, &inst.hub.login()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .process_group(0);
            if !spec.dir.as_os_str().is_empty() {
                cmd.current_dir(&spec.dir);
            }
            let mut child = cmd.spawn().map_err(|e| format!("spawn {prog}: {e}"))?;
            match tokio::time::timeout(timeout, child.wait()).await {
                Ok(Ok(st)) if st.success() => Ok(()),
                Ok(Ok(st)) => Err(exit_text(Some(st))),
                Ok(Err(e)) => Err(format!("wait: {e}")),
                Err(_) => {
                    if let Some(p) = child.id() {
                        unsafe { libc::killpg(p as i32, libc::SIGKILL) };
                    }
                    let _ = child.wait().await;
                    Err("timed out".into())
                }
            }
        }
        Health::Req(topic) => {
            let probe = inst.hub.probe.lock().unwrap().clone();
            let Some(probe) = probe else {
                if !*warned {
                    *warned = true;
                    inst.log(LogStream::Sup, "health req: no probe wired; not checked");
                }
                return Ok(());
            };
            match tokio::time::timeout(timeout, probe.request(&spec.app, &spec.role, topic, timeout)).await {
                Ok(r) => r,
                Err(_) => Err(format!("req {topic}: timed out")),
            }
        }
    }
}

// ------------------------------------------------------------------ supervisor

type Key = (String, String);

/// The instances of this daemon.
pub struct Supervisor {
    hub: Arc<Hub>,
    instances: Mutex<BTreeMap<Key, Arc<Instance>>>,
    /// One async lock per instance: `ensure` / `stop` / `restart` never interleave.
    locks: Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>,
}

fn no_instance(app: &str, role: &str) -> RpcError { fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, format!("no instance {app}/{role}")) }

impl Supervisor {
    pub fn new(mmuxd_socket: PathBuf, node: NodeFn) -> Arc<Supervisor> { Self::with_opts(mmuxd_socket, node, SupervisorOpts::default()) }

    pub fn with_opts(mmuxd_socket: PathBuf, node: NodeFn, opts: SupervisorOpts) -> Arc<Supervisor> {
        let hub = Arc::new(Hub { mmuxd_socket, node, opts, emit: Mutex::new(None), probe: Mutex::new(None), login: Mutex::new(loginpath::global()) });
        Arc::new(Supervisor { hub, instances: Mutex::new(BTreeMap::new()), locks: Mutex::new(HashMap::new()) })
    }

    pub fn opts(&self) -> &SupervisorOpts { &self.hub.opts }

    /// Where `app.instance` statuses go (the glue: [`event_emitter`]).
    pub fn set_emit(&self, f: EmitFn) { *self.hub.emit.lock().unwrap() = Some(f); }

    /// Where children's PATH comes from (default: the daemon's [`loginpath::global`]; tests pass their own).
    pub fn set_login_path(&self, lp: Arc<LoginPath>) { *self.hub.login.lock().unwrap() = lp; }

    /// The `req:` health prober (the glue: a bus request to the instance).
    pub fn set_probe(&self, p: Arc<dyn HealthProbe>) { *self.hub.probe.lock().unwrap() = Some(p); }

    /// `health.ok` from the instance (push health). `false` = no such instance.
    pub fn health_ok(&self, app: &str, role: &str) -> bool {
        let Some(i) = self.get(app, role) else { return false };
        *i.push_ok.lock().unwrap() = Instant::now();
        true
    }

    /// f43: the instance's current process said `app.hello` (the app socket calls this): starts its ready_wait
    /// fallback clock. Logs `hello` once per process. `false` = no such instance.
    pub fn hello(&self, app: &str, role: &str) -> bool { // f43
        let Some(i) = self.get(app, role) else { return false }; // f43
        if !i.hello.send_replace(true) { i.log(LogStream::Sup, "hello"); } // f43
        true // f43
    } // f43

    /// f43 (f40 note): one `log` call of the service (SDK `app.log`) into the instance log ring that `app.logs`
    /// reads: `error`/`warn` on the err stream, others on out, as `<level>: <msg>`. `false` = no such instance.
    pub fn service_log(&self, app: &str, role: &str, level: &str, msg: &str) -> bool { // f43
        let Some(i) = self.get(app, role) else { return false }; // f43
        let stream = if matches!(level, "error" | "warn") { LogStream::Err } else { LogStream::Out }; // f43
        i.log(stream, &format!("{level}: {msg}")); // f43
        true // f43
    } // f43

    /// f41: the instance's current process registered its serve handlers (the app socket calls this): `starting` → `running`.
    /// Idempotent; `false` = no such instance.
    pub fn ready(&self, app: &str, role: &str) -> bool {
        let Some(i) = self.get(app, role) else { return false };
        let first = !std::mem::replace(&mut *i.ready.lock().unwrap(), true);
        let mut up = false;
        i.set(|s| {
            if s.state == InstanceState::Starting && s.pid.is_some() {
                s.state = InstanceState::Running;
                up = true;
            }
        });
        if first && up {
            i.log(LogStream::Sup, "ready: serving");
        }
        true
    }

    fn get(&self, app: &str, role: &str) -> Option<Arc<Instance>> { self.instances.lock().unwrap().get(&(app.to_owned(), role.to_owned())).cloned() }

    fn lock_of(&self, key: &Key) -> Arc<tokio::sync::Mutex<()>> { self.locks.lock().unwrap().entry(key.clone()).or_default().clone() }

    /// Run `spec`. Idempotent: the same version already up (starting,
    /// running, unhealthy, backoff) or `failed` → nothing; a new version
    /// stops the old process first and resets the crash window. Two
    /// concurrent calls start one process. Must be called inside a tokio
    /// runtime.
    pub async fn ensure(&self, spec: InstanceSpec) -> Result<(), RpcError> {
        let key = (spec.app.clone(), spec.role.clone());
        let lock = self.lock_of(&key);
        let _g = lock.lock().await;
        if spec.service.runtime != Runtime::Process {
            return Err(RpcError::new(ErrorCode::InvalidParams, format!("{}/{}: runtime {:?} runs in the plugin host", spec.app, spec.role, spec.service.runtime)));
        }
        loginpath::warm_path(self.hub.login()).await; // GH #10: the login shell runs once, off the runtime threads
        let inst = self.instances.lock().unwrap().entry(key).or_insert_with(|| Instance::new(self.hub.clone(), spec.clone())).clone();
        let (same, state) = (inst.spec.lock().unwrap().version == spec.version, inst.status.lock().unwrap().state);
        let alive = inst.runner_alive();
        if same && (alive || state == InstanceState::Failed) {
            return Ok(());
        }
        inst.stop_runner().await;
        if !same {
            let old = std::mem::take(&mut inst.spec.lock().unwrap().version);
            inst.log(LogStream::Sup, &format!("version {old} → {}", spec.version));
            tracing::info!(app = %spec.app, role = %spec.role, from = %old, version = %spec.version, "service version change");
            inst.reset_life();
        }
        *inst.spec.lock().unwrap() = spec.clone();
        if spec.service.exec.is_empty() {
            inst.log(LogStream::Sup, "no service.exec");
            tracing::error!(app = %spec.app, role = %spec.role, "service has no service.exec");
            inst.set(|s| {
                s.state = InstanceState::Failed;
                s.version = spec.version.clone();
                s.reason = Some("no service.exec".into());
            });
            return Err(RpcError::new(ErrorCode::InvalidParams, format!("{}/{}: service.exec is empty", spec.app, spec.role)));
        }
        inst.start_runner();
        Ok(())
    }

    /// Stop the instance (SIGTERM to its group, SIGKILL after the grace);
    /// it stays `stopped` until `ensure` / `restart`. Unknown instance →
    /// `NotFound` reason `no_instance`.
    pub async fn stop(&self, app: &str, role: &str) -> Result<(), RpcError> {
        let key = (app.to_owned(), role.to_owned());
        let lock = self.lock_of(&key);
        let _g = lock.lock().await;
        let inst = self.get(app, role).ok_or_else(|| no_instance(app, role))?;
        tracing::info!(app, role, "service stop requested");
        inst.stop_runner().await;
        inst.set(|s| {
            s.state = InstanceState::Stopped;
            s.pid = None;
        });
        Ok(())
    }

    /// Stop, reset the crash-loop window and the backoff, start the same
    /// spec again (also revives a `failed` instance).
    pub async fn restart(&self, app: &str, role: &str) -> Result<(), RpcError> {
        let key = (app.to_owned(), role.to_owned());
        let lock = self.lock_of(&key);
        let _g = lock.lock().await;
        let inst = self.get(app, role).ok_or_else(|| no_instance(app, role))?;
        inst.stop_runner().await;
        if inst.spec.lock().unwrap().service.exec.is_empty() {
            return Err(RpcError::new(ErrorCode::InvalidParams, format!("{app}/{role}: service.exec is empty")));
        }
        inst.reset_life();
        inst.log(LogStream::Sup, "restart requested");
        tracing::info!(app, role, "service restart requested");
        inst.set(|s| {
            s.restarts += 1;
            s.reason = None;
        });
        inst.start_runner();
        Ok(())
    }

    /// A supervisor line in the instance's log (`mmux apps logs`); unknown instance: nothing.
    pub fn note(&self, app: &str, role: &str, text: &str) {
        if let Some(i) = self.get(app, role) {
            i.log(LogStream::Sup, text);
        }
    }

    /// Every instance, sorted by (app, role).
    pub fn status(&self) -> Vec<InstanceStatus> { self.instances.lock().unwrap().values().map(|i| i.snapshot()).collect() }

    /// Log lines with `seq > since_seq`, up to `max_bytes` (0 = 64 KiB).
    /// `None` = no such instance.
    pub fn logs(&self, app: &str, role: &str, since_seq: u64, max_bytes: u64) -> Option<AppLogsResult> { Some(self.get(app, role)?.ring.lock().unwrap().read(since_seq, max_bytes)) }

    /// Lines evicted from the instance's log ring so far.
    pub fn dropped(&self, app: &str, role: &str) -> Option<u64> { Some(self.get(app, role)?.ring.lock().unwrap().dropped) }

    /// The last process runs of the instance, oldest first (≤ 64).
    pub fn runs(&self, app: &str, role: &str) -> Vec<RunRecord> { self.get(app, role).map(|i| i.life.lock().unwrap().runs.iter().cloned().collect()).unwrap_or_default() }

    /// Stop every instance in parallel (daemon shutdown and before a
    /// re-exec handoff): ≤ grace + 1 s in total.
    pub async fn shutdown_all(&self) {
        let keys: Vec<Key> = self.instances.lock().unwrap().keys().cloned().collect();
        let stops = keys.iter().map(|(a, r)| self.stop(a, r));
        futures::future::join_all(stops).await;
    }
}

/// Copy one output stream into the ring, line by line, holding at most
/// [`MAX_LINE`] bytes of a line (the rest is dropped and the line ends `…`).
/// Never logged elsewhere.
pub(crate) async fn pump(ring: Arc<Mutex<LogRing>>, r: impl AsyncRead + Unpin, stream: LogStream) { pump_with(r, |text, cut| ring.lock().unwrap().push(stream, &text, cut)).await }

/// [`pump`] with each line (`MAX_LINE`-capped; `cut` = the rest was dropped) handed to `f`
/// (scheduled jobs: redact, then the ring and the run's stored log).
pub(crate) async fn pump_with(r: impl AsyncRead + Unpin, mut f: impl FnMut(String, bool)) {
    let mut r = BufReader::with_capacity(16 * 1024, r);
    let mut line: Vec<u8> = Vec::with_capacity(256);
    let mut cut = false;
    loop {
        let (consumed, end) = {
            let buf = match r.fill_buf().await {
                Ok([]) | Err(_) => break,
                Ok(b) => b,
            };
            let nl = buf.iter().position(|b| *b == b'\n');
            let chunk = &buf[..nl.unwrap_or(buf.len())];
            if !cut {
                let take = MAX_LINE.saturating_sub(line.len()).min(chunk.len());
                line.extend_from_slice(&chunk[..take]);
                cut = take < chunk.len();
            }
            (nl.map_or(buf.len(), |i| i + 1), nl.is_some())
        };
        r.consume(consumed);
        if end {
            f(String::from_utf8_lossy(&line).into_owned(), cut);
            line.clear();
            cut = false;
        }
    }
    if !line.is_empty() || cut {
        f(String::from_utf8_lossy(&line).into_owned(), cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_the_newest_and_pages_by_seq() {
        let mut r = LogRing::default();
        let line = "x".repeat(1024);
        for _ in 0..600 {
            r.push(LogStream::Out, &line, false);
        }
        assert!(r.bytes <= LOG_RING_BYTES);
        assert_eq!(r.dropped, 600 - 512);
        let page = r.read(0, 0);
        assert!(page.truncated, "the oldest lines were dropped");
        assert_eq!(page.lines.first().unwrap().seq, 600 - 512 + 1);
        let next = r.read(page.next_seq, 0);
        assert!(!next.truncated);
        assert_eq!(next.lines.first().map(|l| l.seq), Some(page.next_seq + 1));
        r.push(LogStream::Err, &"y".repeat(10 * 1024), false);
        let last = &r.lines.back().unwrap().text;
        assert_eq!(last.len(), MAX_LINE);
        assert!(last.ends_with(CUT));
    }

    #[test]
    fn signal_names() {
        assert_eq!(signal_name(libc::SIGTERM), "SIGTERM");
        assert_eq!(signal_name(libc::SIGKILL), "SIGKILL");
        assert_eq!(signal_name(200), "signal 200");
    }

    #[test]
    fn group_memory_reads_this_process() {
        let pg = unsafe { libc::getpgrp() };
        let m = group_memory(pg).expect("own group readable");
        assert!(m.bytes > 0 && m.bytes < 64 << 30, "{m:?}");
        assert_eq!(GroupMemory { bytes: 1298 << 20, what: "anonymous" }.over_text(1024), "memory 1298 MB (anonymous) over the 1024 MB limit");
    }
}
