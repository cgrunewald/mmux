//! Supervisor: one long-running process per app instance (CONTRACTS §7.1,
//! §7.3; bead f09).
//!
//! ```text
//!  ensure(InstanceSpec) ─► spawn exec[] (own process group, §7.1 env, cwd = bundle dir)
//!     stdout / stderr lines ─► log ring (512 KiB, lines ≤ 4 KiB, seq)   sup lines: start, exit
//!     exit ─► state stopped (last_exit)            status() / logs(since_seq, max_bytes)
//!  stop / restart / shutdown_all ─► SIGTERM to the group, SIGKILL after 5 s
//! ```
//!
//! f01b: **minimal real**: spawn once, logs, status, stop. Restart policy,
//! backoff, crash loop, health, limits and the `app.instance` topic are
//! `// stub: f09`.

use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_fleet::Service;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{AppLogsResult, InstanceState, InstanceStatus, LogLine, LogStream},
};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// Log ring size per instance.
pub const LOG_RING_BYTES: usize = 512 * 1024;
/// Longest kept log line.
pub const MAX_LINE: usize = 4 * 1024;
/// `app.logs` default page size.
pub const DEFAULT_LOG_PAGE: usize = 64 * 1024;
/// SIGTERM → SIGKILL grace.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// This node's name (the bus node; `""` before the first relay attach).
pub type NodeFn = Arc<dyn Fn() -> String + Send + Sync>;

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
}

/// The §7.1 environment of an instance, in this order: the identity vars,
/// `PATH` (the daemon's dir first), then `spec.env` (which cannot override
/// the identity vars).
pub fn instance_env(spec: &InstanceSpec, node: &str, mmuxd_socket: &std::path::Path) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    for (k, v) in &spec.env {
        if !k.starts_with("MMUX_APP") && k != "MMUX_ROLE" && k != "MMUX_NODE" && k != "MMUXD_SOCKET" && k != "PATH" {
            env.push((k.clone(), v.clone()));
        }
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let path = match std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_string_lossy().into_owned())) {
        Some(d) if path.is_empty() => d,
        Some(d) => format!("{d}:{path}"),
        None => path,
    };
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

/// One instance's log ring.
#[derive(Debug, Default)]
struct LogRing {
    lines: VecDeque<LogLine>,
    bytes: usize,
    last_seq: u64,
}

impl LogRing {
    fn push(&mut self, stream: LogStream, text: &str) {
        let mut text = text.trim_end_matches(['\r', '\n']).to_owned();
        if text.len() > MAX_LINE {
            let mut cut = MAX_LINE;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        self.last_seq += 1;
        self.bytes += text.len();
        self.lines.push_back(LogLine { seq: self.last_seq, t_ms: crate::now_ms(), stream, text });
        while self.bytes > LOG_RING_BYTES {
            let Some(old) = self.lines.pop_front() else { break };
            self.bytes -= old.text.len();
        }
    }

    fn read(&self, since_seq: u64, max_bytes: u64) -> AppLogsResult {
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
        AppLogsResult { lines, next_seq, truncated }
    }
}

/// One supervised instance.
struct Instance {
    spec: InstanceSpec,
    status: Mutex<InstanceStatus>,
    ring: Mutex<LogRing>,
    /// Process group id of the running child.
    pgid: Mutex<Option<i32>>,
    /// Signalled when the child exits.
    exited: tokio::sync::watch::Sender<bool>,
}

impl Instance {
    fn log(&self, stream: LogStream, text: &str) { self.ring.lock().unwrap().push(stream, text); }

    fn set(&self, f: impl FnOnce(&mut InstanceStatus)) {
        let mut s = self.status.lock().unwrap();
        f(&mut s);
        s.since_ms = crate::now_ms();
        // stub: f09 (emit topic app.instance on every change)
    }
}

/// The instances of this daemon.
pub struct Supervisor {
    mmuxd_socket: PathBuf,
    node: NodeFn,
    instances: Mutex<BTreeMap<(String, String), Arc<Instance>>>,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

impl Supervisor {
    pub fn new(mmuxd_socket: PathBuf, node: NodeFn) -> Arc<Supervisor> { Arc::new(Supervisor { mmuxd_socket, node, instances: Mutex::new(BTreeMap::new()) }) }

    fn get(&self, app: &str, role: &str) -> Option<Arc<Instance>> { self.instances.lock().unwrap().get(&(app.to_owned(), role.to_owned())).cloned() }

    /// Run `spec` unless the same version is already running. Must be called
    /// inside a tokio runtime.
    pub async fn ensure(&self, spec: InstanceSpec) -> Result<(), RpcError> {
        if let Some(cur) = self.get(&spec.app, &spec.role) {
            let state = cur.status.lock().unwrap().state;
            if cur.spec.version == spec.version && matches!(state, InstanceState::Starting | InstanceState::Running) {
                return Ok(());
            }
            self.stop(&spec.app, &spec.role).await?;
        }
        self.spawn(spec).map(|_| ())
    }

    fn spawn(&self, spec: InstanceSpec) -> Result<Arc<Instance>, RpcError> {
        let node = (self.node)();
        let (exited, _) = tokio::sync::watch::channel(false);
        let inst = Arc::new(Instance {
            status: Mutex::new(InstanceStatus { app: spec.app.clone(), role: spec.role.clone(), node: node.clone(), version: spec.version.clone(), state: InstanceState::Starting, since_ms: crate::now_ms(), ..Default::default() }),
            ring: Mutex::new(LogRing::default()),
            pgid: Mutex::new(None),
            exited,
            spec,
        });
        self.instances.lock().unwrap().insert((inst.spec.app.clone(), inst.spec.role.clone()), inst.clone());
        let spec = &inst.spec;
        let Some((prog, args)) = spec.service.exec.split_first() else {
            inst.log(LogStream::Sup, "no service.exec");
            inst.set(|s| {
                s.state = InstanceState::Failed;
                s.reason = Some("no service.exec".into());
            });
            return Err(rpc(ErrorCode::InvalidParams, format!("{}/{}: service.exec is empty", spec.app, spec.role)));
        };
        if let Err(e) = crate::paths::ensure_private_dir(&spec.state_dir) {
            tracing::warn!(app = %spec.app, "state dir {}: {e}", spec.state_dir.display());
        }
        // stub: f09 (rlimits, RSS watchdog, ported mmux_plugin_host::process containment)
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .envs(instance_env(spec, &node, &self.mmuxd_socket))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if spec.dir.as_os_str().is_empty() {
            tracing::debug!(app = %spec.app, "no bundle dir; cwd inherited");
        } else {
            cmd.current_dir(&spec.dir);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let why = format!("spawn {prog}: {e}");
                inst.log(LogStream::Sup, &why);
                inst.set(|s| {
                    s.state = InstanceState::Failed;
                    s.reason = Some(why.clone());
                });
                return Err(rpc(ErrorCode::Internal, why));
            }
        };
        let pid = child.id();
        *inst.pgid.lock().unwrap() = pid.map(|p| p as i32);
        inst.log(LogStream::Sup, &format!("started pid {}", pid.unwrap_or(0)));
        inst.set(|s| {
            s.state = InstanceState::Running;
            s.pid = pid;
        });
        if let Some(out) = child.stdout.take() {
            tokio::spawn(pump(inst.clone(), out, LogStream::Out));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(pump(inst.clone(), err, LogStream::Err));
        }
        let i = inst.clone();
        tokio::spawn(async move {
            let st = child.wait().await;
            let code = st.as_ref().ok().and_then(|s| s.code());
            let text = match &st {
                Ok(s) => format!("exited: {s}"),
                Err(e) => format!("wait: {e}"),
            };
            i.log(LogStream::Sup, &text);
            *i.pgid.lock().unwrap() = None;
            i.set(|s| {
                s.state = InstanceState::Stopped;
                s.pid = None;
                s.last_exit = code;
            });
            let _ = i.exited.send(true);
            // stub: f09 (restart policy, backoff, crash loop)
        });
        Ok(inst)
    }

    /// Stop the instance (SIGTERM to its group, SIGKILL after [`STOP_GRACE`]).
    /// Unknown instance → `NotFound` reason `no_instance`.
    pub async fn stop(&self, app: &str, role: &str) -> Result<(), RpcError> {
        let inst = self.get(app, role).ok_or_else(|| mmux_proto::fleet::fleet_error(ErrorCode::NotFound, mmux_proto::fleet::reason::NO_INSTANCE, format!("no instance {app}/{role}")))?;
        let mut exited = inst.exited.subscribe();
        let pgid = *inst.pgid.lock().unwrap();
        if let Some(pg) = pgid {
            inst.log(LogStream::Sup, "stopping (SIGTERM)");
            unsafe { libc::killpg(pg, libc::SIGTERM) };
            if tokio::time::timeout(STOP_GRACE, exited.wait_for(|e| *e)).await.is_err() {
                inst.log(LogStream::Sup, "did not stop in 5 s (SIGKILL)");
                unsafe { libc::killpg(pg, libc::SIGKILL) };
                let _ = tokio::time::timeout(STOP_GRACE, exited.wait_for(|e| *e)).await;
            }
        }
        inst.set(|s| {
            s.state = InstanceState::Stopped;
            s.pid = None;
        });
        Ok(())
    }

    /// Stop, then start the same spec again.
    pub async fn restart(&self, app: &str, role: &str) -> Result<(), RpcError> {
        let inst = self.get(app, role).ok_or_else(|| mmux_proto::fleet::fleet_error(ErrorCode::NotFound, mmux_proto::fleet::reason::NO_INSTANCE, format!("no instance {app}/{role}")))?;
        self.stop(app, role).await?;
        // stub: f09 (restart count, crash-loop window reset)
        self.spawn(inst.spec.clone()).map(|_| ())
    }

    /// Every instance, sorted by (app, role).
    pub fn status(&self) -> Vec<InstanceStatus> {
        let node = (self.node)();
        self.instances
            .lock()
            .unwrap()
            .values()
            .map(|i| {
                let mut s = i.status.lock().unwrap().clone();
                if s.node.is_empty() {
                    s.node = node.clone();
                }
                s
            })
            .collect()
    }

    /// Log lines with `seq > since_seq`, up to `max_bytes` (0 = 64 KiB).
    /// `None` = no such instance.
    pub fn logs(&self, app: &str, role: &str, since_seq: u64, max_bytes: u64) -> Option<AppLogsResult> { Some(self.get(app, role)?.ring.lock().unwrap().read(since_seq, max_bytes)) }

    /// Stop every instance (daemon shutdown).
    pub async fn shutdown_all(&self) {
        let keys: Vec<(String, String)> = self.instances.lock().unwrap().keys().cloned().collect();
        let stops = keys.iter().map(|(a, r)| self.stop(a, r));
        futures::future::join_all(stops).await;
    }
}

/// Copy one output stream into the ring, line by line (never logged elsewhere).
async fn pump(inst: Arc<Instance>, r: impl AsyncRead + Unpin, stream: LogStream) {
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => inst.log(stream, &String::from_utf8_lossy(&buf)),
        }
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
            r.push(LogStream::Out, &line);
        }
        assert!(r.bytes <= LOG_RING_BYTES);
        let page = r.read(0, 0);
        assert!(page.truncated, "the oldest lines were dropped");
        assert_eq!(page.lines.first().unwrap().seq, 600 - 512 + 1);
        let next = r.read(page.next_seq, 0);
        assert!(!next.truncated);
        assert_eq!(next.lines.first().map(|l| l.seq), Some(page.next_seq + 1));
        r.push(LogStream::Err, &"y".repeat(10 * 1024));
        assert_eq!(r.lines.back().unwrap().text.len(), MAX_LINE);
    }
}
