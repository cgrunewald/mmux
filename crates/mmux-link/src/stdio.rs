//! Custom link drivers: sha256-pinned programs speaking newline JSON on stdio
//! (CONTRACTS §5.4; bead f15).
//!
//! ```text
//!  LinkConn.tx ─► pump ─► {"op":"frame","conn":1,"b64":…} ─► stdin ┐
//!                                                                   driver ── tcp / proxy / … ── peer
//!  LinkConn.rx ◄─ reader ◄─ {"op":"frame","conn":1,"b64":…} ◄ stdout┘
//!                           stderr / {"op":"log"} ─► tracing::debug!
//! ```
//!
//! One process per [`StdioDriver`]. Before every start the resolved `exec[0]`
//! is hashed and compared with [`DriverSpec::sha256`] (`driver_sha`); the
//! checked path is the one executed. The driver must answer `hello` with
//! `ready` within [`READY_MS`]. When it exits (or writes bad JSON) every conn
//! closes with `"driver exited"` and the supervisor restarts it with backoff
//! 1 s → 60 s; the session layer above resumes. Conn ids for `dial` are chosen
//! here (1, 2, …); ids for `accept` are chosen by the driver (use ids ≥ 2³²
//! so they never collide with dial ids; a collision closes the accepted conn).
//!
//! Extension beyond the §5.4 table: `ready` may carry `listen: "<url>"`, the
//! URL the driver actually bound (port 0 → the real port), which
//! [`StdioListener::local_url`] reports.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
};

use crate::driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener, DEFAULT_CONNECT_TIMEOUT_MS, LINK_CHANNEL, MAX_LINK_FRAME};

/// Driver protocol version (`hello.proto`).
pub const DRIVER_PROTO: u32 = 1;
/// Max line.
pub const MAX_LINE: usize = 2 << 20;
/// Max conns per driver.
pub const MAX_CONNS: usize = 64;
/// `ready` deadline after `hello`.
pub const READY_MS: u64 = 5_000;
/// First restart delay after the driver exits.
pub const RESTART_MIN_MS: u64 = 1_000;
/// Restart delay cap.
pub const RESTART_MAX_MS: u64 = 60_000;
/// A generation up this long resets the backoff.
pub const RESTART_RESET_MS: u64 = 60_000;
/// Reason on every conn when the driver process goes away.
pub const DRIVER_EXITED: &str = "driver exited";
/// `data.reason` / error prefix for a pin mismatch (CONTRACTS §13).
pub const DRIVER_SHA: &str = "driver_sha";

/// How to start a driver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DriverSpec {
    pub name: String,
    pub exec: Vec<String>,
    /// Working directory (the bundle dir).
    pub dir: PathBuf,
    pub env: BTreeMap<String, String>,
    /// 64 hex of `exec[0]`'s resolved file, checked before every start (`driver_sha`).
    pub sha256: String,
}

/// The driver process, as [`crate::LinkState`] is for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverState {
    /// Spawned, waiting for `ready`.
    Starting,
    /// Answered `ready`. `restarts` counts starts after the first.
    Up { since_ms: u64, pid: u32, restarts: u64 },
    /// Exited or failed to start; next try in `retry_in_ms`.
    Down { reason: String, retry_in_ms: u64 },
    /// Shut down by its owner.
    Stopped,
}

struct Conn {
    gen: u64,
    inbound: mpsc::Sender<Bytes>,
    closed: watch::Sender<Option<String>>,
    opening: Option<oneshot::Sender<Result<(), String>>>,
}

#[derive(Clone)]
struct Gen {
    id: u64,
    out: mpsc::Sender<String>,
    caps: Vec<String>,
    listen: Option<String>,
}

type Inbox = mpsc::Sender<(LinkConn, String)>;

struct Shared {
    spec: DriverSpec,
    conns: Mutex<HashMap<u64, Conn>>,
    next_conn: AtomicU64,
    gen: Mutex<Option<Gen>>,
    state: watch::Sender<DriverState>,
    /// Listener inbox and the URL it asked for (re-sent after a restart).
    listener: Mutex<Option<(Inbox, String)>>,
    stop: watch::Sender<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

impl Shared {
    fn current(&self) -> Option<Gen> { lock(&self.gen).clone() }

    /// Queue a control line to the running driver without waiting.
    fn send_ctl(&self, line: String) {
        if let Some(g) = self.current() {
            if let Err(mpsc::error::TrySendError::Full(line)) = g.out.try_send(line) {
                tokio::spawn(async move {
                    let _ = g.out.send(line).await;
                });
            }
        }
    }

    /// Close one conn locally; `tell` also sends `close{conn}` to the driver.
    fn close_conn(&self, id: u64, reason: &str, tell: bool) {
        let Some(c) = lock(&self.conns).remove(&id) else { return };
        c.closed.send_replace(Some(reason.to_owned()));
        if let Some(w) = c.opening {
            let _ = w.send(Err(reason.to_owned()));
        }
        if tell {
            self.send_ctl(json!({"op": "close", "conn": id}).to_string());
        }
    }

    /// Every conn of generation `gen` closes with `reason`.
    fn close_gen(&self, gen: u64, reason: &str) {
        let dead: Vec<Conn> = {
            let mut conns = lock(&self.conns);
            let ids: Vec<u64> = conns.iter().filter(|(_, c)| c.gen == gen).map(|(id, _)| *id).collect();
            ids.into_iter().filter_map(|id| conns.remove(&id)).collect()
        };
        for c in dead {
            c.closed.send_replace(Some(reason.to_owned()));
            if let Some(w) = c.opening {
                let _ = w.send(Err(reason.to_owned()));
            }
        }
    }

    /// Register a conn and start its bus → driver pump.
    fn make_conn(self: &Arc<Self>, id: u64, gen: &Gen, describe: String, opening: Option<oneshot::Sender<Result<(), String>>>) -> Option<LinkConn> {
        let (in_tx, rx) = mpsc::channel(LINK_CHANNEL);
        let (tx, out_rx) = mpsc::channel::<Bytes>(LINK_CHANNEL);
        let (closed_tx, closed) = watch::channel(None);
        {
            let mut conns = lock(&self.conns);
            if conns.contains_key(&id) || conns.len() >= MAX_CONNS {
                return None;
            }
            conns.insert(id, Conn { gen: gen.id, inbound: in_tx, closed: closed_tx, opening });
        }
        tokio::spawn(pump(self.clone(), id, gen.out.clone(), out_rx, closed.clone()));
        Some(LinkConn { tx, rx, closed, describe })
    }
}

/// Wait until `f(value)`; dropping the guard before returning keeps the future `Send`.
async fn until<T>(rx: &mut watch::Receiver<T>, f: impl Fn(&T) -> bool) {
    let _ = rx.wait_for(|v| f(v)).await.map(|_| ());
}

/// Bus → driver for one conn. Ends when the conn closes or the bus drops `tx`.
async fn pump(shared: Arc<Shared>, id: u64, out: mpsc::Sender<String>, mut from_bus: mpsc::Receiver<Bytes>, mut closed: watch::Receiver<Option<String>>) {
    loop {
        tokio::select! {
            f = from_bus.recv() => match f {
                None => { shared.close_conn(id, "closed by bus", true); return }
                Some(b) if b.len() > MAX_LINK_FRAME => { shared.close_conn(id, "too_large", true); return }
                Some(b) => {
                    let line = json!({"op": "frame", "conn": id, "b64": B64.encode(&b)}).to_string();
                    if out.send(line).await.is_err() { return }
                }
            },
            _ = until(&mut closed, |c| c.is_some()) => return,
        }
    }
}

/// One stdout line from the driver.
#[derive(Debug, Default, Deserialize)]
struct Msg {
    op: String,
    #[serde(default)]
    conn: Option<u64>,
    #[serde(default)]
    b64: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    remote: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    caps: Vec<String>,
    #[serde(default)]
    listen: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    msg: Option<String>,
}

enum Line {
    Text(Vec<u8>),
    /// Longer than [`MAX_LINE`]: only its first and last bytes, to find its conn
    /// (`"conn"` sits before or after the big `b64` value, whatever the key order).
    Oversize { head: Vec<u8>, tail: Vec<u8> },
}

const OVERSIZE_KEEP: usize = 256;

fn keep_tail(tail: &mut Vec<u8>, more: &[u8]) {
    tail.extend_from_slice(&more[more.len().saturating_sub(OVERSIZE_KEEP)..]);
    let cut = tail.len().saturating_sub(OVERSIZE_KEEP);
    tail.drain(..cut);
}

/// Newline-split reader that never buffers more than [`MAX_LINE`].
async fn next_line<R: AsyncBufRead + Unpin>(r: &mut R) -> std::io::Result<Option<Line>> {
    let mut buf = Vec::new();
    let mut tail: Option<Vec<u8>> = None;
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(None); // EOF; a partial last line is dropped
        }
        let (chunk, used, done) = match avail.iter().position(|&b| b == b'\n') {
            Some(i) => (&avail[..i], i + 1, true),
            None => (avail, avail.len(), false),
        };
        match &mut tail {
            Some(t) => keep_tail(t, chunk),
            None if buf.len() + chunk.len() > MAX_LINE => {
                let mut t = Vec::new();
                keep_tail(&mut t, &buf);
                keep_tail(&mut t, chunk);
                let keep = OVERSIZE_KEEP.saturating_sub(buf.len()).min(chunk.len());
                buf.extend_from_slice(&chunk[..keep]);
                buf.truncate(OVERSIZE_KEEP);
                tail = Some(t);
            }
            None => buf.extend_from_slice(chunk),
        }
        r.consume(used);
        if done {
            return Ok(Some(match tail {
                Some(tail) => Line::Oversize { head: buf, tail },
                None => Line::Text(buf),
            }));
        }
    }
}

/// `"conn":<digits>` in a piece of an oversize line.
fn conn_of_prefix(prefix: &[u8]) -> Option<u64> {
    let s = String::from_utf8_lossy(prefix);
    let i = s.find("\"conn\"")? + 6;
    let rest = s[i..].trim_start().strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Resolve `exec[0]` (relative to `dir` when it has a `/`, else on `PATH`), hash it and compare.
/// Returns the canonical path that was hashed: that exact file is executed.
pub fn verify_exec(spec: &DriverSpec) -> Result<PathBuf, LinkError> {
    let prog = spec.exec.first().filter(|p| !p.is_empty()).ok_or_else(|| LinkError::Protocol("driver exec is empty".into()))?;
    let want = spec.sha256.trim().trim_start_matches("sha256:").to_ascii_lowercase();
    if want.len() != 64 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(LinkError::Auth(format!("{DRIVER_SHA}: driver {} has no valid sha256 pin", spec.name)));
    }
    let path = resolve_program(prog, &spec.dir, spec.env.get("PATH").cloned().or_else(|| std::env::var("PATH").ok()).as_deref())
        .ok_or_else(|| LinkError::Dial(format!("driver {}: {prog} not found", spec.name)))?;
    let path = path.canonicalize().map_err(|e| LinkError::Dial(format!("driver {}: {}: {e}", spec.name, path.display())))?;
    let bytes = std::fs::read(&path).map_err(|e| LinkError::Dial(format!("driver {}: {}: {e}", spec.name, path.display())))?;
    let got = hex(&Sha256::digest(&bytes));
    if got != want {
        return Err(LinkError::Auth(format!("{DRIVER_SHA}: driver {} {} has sha256 {got}, pinned {want}", spec.name, path.display())));
    }
    Ok(path)
}

fn resolve_program(prog: &str, dir: &Path, path_var: Option<&str>) -> Option<PathBuf> {
    let p = Path::new(prog);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    if prog.contains('/') {
        return Some(dir.join(p));
    }
    std::env::split_paths(path_var?).map(|d| d.join(prog)).find(|c| c.is_file())
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// Whether `e` is a pin mismatch (`reason: "driver_sha"`).
pub fn is_driver_sha(e: &LinkError) -> bool { matches!(e, LinkError::Auth(m) if m.starts_with(DRIVER_SHA)) }

/// A started process that answered `ready`.
struct Running {
    child: Child,
    stdout: BufReader<ChildStdout>,
    gen: Gen,
    pid: u32,
}

fn kill(child: &mut Child) {
    if let Some(pid) = child.id() {
        // The driver runs in its own process group: take its children too.
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.start_kill();
}

/// sha check, spawn (own process group, kill on drop), `hello`, wait for `ready`.
async fn start(shared: &Arc<Shared>, gen_id: u64) -> Result<Running, LinkError> {
    let spec = &shared.spec;
    let path = verify_exec(spec)?;
    let mut cmd = Command::new(&path);
    cmd.args(&spec.exec[1..])
        .current_dir(if spec.dir.as_os_str().is_empty() { Path::new(".") } else { &spec.dir })
        .envs(&spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| LinkError::Dial(format!("driver {}: spawn {}: {e}", spec.name, path.display())))?;
    let pid = child.id().unwrap_or(0);
    let (Some(mut stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        kill(&mut child);
        return Err(LinkError::Dial(format!("driver {}: no stdio", spec.name)));
    };
    let name = spec.name.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            tracing::debug!(driver = %name, "stderr: {l}");
        }
    });
    let (out, mut out_rx) = mpsc::channel::<String>(LINK_CHANNEL * 4);
    tokio::spawn(async move {
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });
    let mut stdout = BufReader::with_capacity(64 * 1024, stdout);
    let _ = out.send(json!({"op": "hello", "proto": DRIVER_PROTO}).to_string()).await;
    let ready = tokio::time::timeout(Duration::from_millis(READY_MS), async {
        loop {
            match next_line(&mut stdout).await {
                Ok(Some(Line::Text(l))) => match serde_json::from_slice::<Msg>(&l) {
                    Ok(m) if m.op == "ready" => return Ok(m),
                    Ok(m) if m.op == "log" => log(&shared.spec.name, &m),
                    Ok(_) => {}
                    Err(e) => return Err(format!("bad JSON before ready: {e}")),
                },
                Ok(Some(Line::Oversize { .. })) => return Err("line over 2 MiB before ready".to_owned()),
                Ok(None) => return Err("exited before ready".to_owned()),
                Err(e) => return Err(format!("stdout: {e}")),
            }
        }
    })
    .await;
    let ready = match ready {
        Ok(Ok(m)) => m,
        Ok(Err(e)) => {
            kill(&mut child);
            return Err(LinkError::Protocol(format!("driver {}: {e}", spec.name)));
        }
        Err(_) => {
            kill(&mut child);
            return Err(LinkError::Protocol(format!("driver {}: no ready within {} ms of hello", spec.name, READY_MS)));
        }
    };
    if ready.name.as_deref().is_some_and(|n| n != spec.name) {
        tracing::debug!(driver = %spec.name, ready = ?ready.name, "driver calls itself by another name");
    }
    tracing::info!(driver = %spec.name, pid, generation = gen_id, args = spec.exec.len().saturating_sub(1), "link driver started");
    Ok(Running { child, stdout, gen: Gen { id: gen_id, out, caps: ready.caps, listen: ready.listen }, pid })
}

fn log(name: &str, m: &Msg) {
    tracing::debug!(driver = %name, level = m.level.as_deref().unwrap_or("info"), "{}", m.msg.as_deref().unwrap_or(""));
}

/// Read and dispatch driver lines until it exits, writes bad JSON, or we stop.
async fn run(shared: &Arc<Shared>, r: &mut Running, restarts: u64) -> String {
    *lock(&shared.gen) = Some(r.gen.clone());
    shared.state.send_replace(DriverState::Up { since_ms: now_ms(), pid: r.pid, restarts });
    let relisten = lock(&shared.listener).as_ref().map(|(_, url)| url.clone());
    if let Some(url) = relisten {
        shared.send_ctl(json!({"op": "listen", "url": url}).to_string());
    }
    let mut stop = shared.stop.subscribe();
    loop {
        let line = tokio::select! {
            l = next_line(&mut r.stdout) => l,
            _ = until(&mut stop, |s| *s) => return "stopped".into(),
        };
        let m = match line {
            Ok(Some(Line::Text(l))) => match serde_json::from_slice::<Msg>(&l) {
                Ok(m) => m,
                Err(e) => return format!("bad JSON from driver: {e}"),
            },
            Ok(Some(Line::Oversize { head, tail })) => match conn_of_prefix(&head).or_else(|| conn_of_prefix(&tail)) {
                Some(id) => {
                    tracing::debug!(driver = %shared.spec.name, conn = id, "line over 2 MiB: conn closed");
                    shared.close_conn(id, "too_large", true);
                    continue;
                }
                None => return "line over 2 MiB without a conn".into(),
            },
            Ok(None) => return DRIVER_EXITED.into(),
            Err(e) => return format!("{DRIVER_EXITED}: {e}"),
        };
        dispatch(shared, &r.gen, m).await;
    }
}

async fn dispatch(shared: &Arc<Shared>, gen: &Gen, m: Msg) {
    let conn = m.conn.unwrap_or(0);
    match m.op.as_str() {
        "open" => {
            let w = lock(&shared.conns).get_mut(&conn).and_then(|c| c.opening.take());
            if let Some(w) = w {
                let _ = w.send(Ok(()));
            }
        }
        "frame" => {
            let inbound = lock(&shared.conns).get(&conn).map(|c| c.inbound.clone());
            let Some(inbound) = inbound else { return };
            let Ok(b) = B64.decode(m.b64.as_deref().unwrap_or_default()) else {
                shared.close_conn(conn, "bad b64 from driver", true);
                return;
            };
            if b.len() > MAX_LINK_FRAME {
                shared.close_conn(conn, "too_large", true);
                return;
            }
            if inbound.send(Bytes::from(b)).await.is_err() {
                shared.close_conn(conn, "closed by bus", true);
            }
        }
        "closed" => shared.close_conn(conn, m.reason.as_deref().unwrap_or("closed by driver"), false),
        "accept" => {
            let remote = m.remote.unwrap_or_default();
            let inbox = lock(&shared.listener).as_ref().map(|(tx, _)| tx.clone());
            let describe = format!("{} accepted {remote}", shared.spec.name);
            let lc = inbox.as_ref().and_then(|_| shared.make_conn(conn, gen, describe, None));
            match (inbox, lc) {
                (Some(inbox), Some(lc)) => {
                    if inbox.send((lc, remote)).await.is_err() {
                        shared.close_conn(conn, "listener closed", true);
                    }
                }
                _ => shared.send_ctl(json!({"op": "close", "conn": conn}).to_string()),
            }
        }
        "log" => log(&shared.spec.name, &m),
        other => tracing::debug!(driver = %shared.spec.name, op = other, "unknown op from driver"),
    }
}

/// Restart loop after the first start succeeded.
async fn supervise(shared: Arc<Shared>, first: Running) {
    let mut running = Some(first);
    let mut backoff = RESTART_MIN_MS;
    let mut restarts = 0u64;
    let mut gen_id = 1u64;
    let mut stop = shared.stop.subscribe();
    loop {
        let reason = match running.take() {
            Some(mut r) => {
                let up = Instant::now();
                let reason = run(&shared, &mut r, restarts).await;
                kill(&mut r.child);
                let _ = r.child.wait().await;
                *lock(&shared.gen) = None;
                shared.close_gen(r.gen.id, DRIVER_EXITED);
                if up.elapsed() >= Duration::from_millis(RESTART_RESET_MS) {
                    backoff = RESTART_MIN_MS;
                }
                reason
            }
            None => String::new(),
        };
        if *shared.stop.borrow() {
            tracing::info!(driver = %shared.spec.name, "link driver stopped");
            shared.state.send_replace(DriverState::Stopped);
            return;
        }
        if !reason.is_empty() {
            tracing::warn!(driver = %shared.spec.name, err = %reason, retry_in_ms = backoff, restarts, "link driver down; restarting");
            shared.state.send_replace(DriverState::Down { reason, retry_in_ms: backoff });
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
            _ = until(&mut stop, |s| *s) => { shared.state.send_replace(DriverState::Stopped); return }
        }
        backoff = (backoff * 2).min(RESTART_MAX_MS);
        gen_id += 1;
        restarts += 1;
        shared.state.send_replace(DriverState::Starting);
        match start(&shared, gen_id).await {
            Ok(r) => running = Some(r),
            Err(e) => {
                let reason = if is_driver_sha(&e) { format!("{DRIVER_SHA}: {e}") } else { e.to_string() };
                tracing::warn!(driver = %shared.spec.name, err = %reason, retry_in_ms = backoff, "link driver restart failed");
                shared.state.send_replace(DriverState::Down { reason, retry_in_ms: backoff });
            }
        }
    }
}

/// A running driver program.
pub struct StdioDriver {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for StdioDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("StdioDriver").field("name", &self.shared.spec.name).finish() }
}

impl StdioDriver {
    /// Verify the pin, start the program and wait for `ready` (≤ [`READY_MS`]).
    /// A pin mismatch fails with [`LinkError::Auth`]`("driver_sha: …")` before anything runs.
    pub async fn spawn(spec: DriverSpec) -> Result<StdioDriver, LinkError> {
        let (state, _) = watch::channel(DriverState::Starting);
        let (stop, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            spec,
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            gen: Mutex::new(None),
            state,
            listener: Mutex::new(None),
            stop,
        });
        let first = start(&shared, 1).await?;
        *lock(&shared.gen) = Some(first.gen.clone());
        shared.state.send_replace(DriverState::Up { since_ms: now_ms(), pid: first.pid, restarts: 0 });
        tokio::spawn(supervise(shared.clone(), first));
        Ok(StdioDriver { shared })
    }

    pub fn spec(&self) -> &DriverSpec { &self.shared.spec }

    /// Process state: `Starting`, `Up{pid, restarts}`, `Down{reason, retry_in_ms}`, `Stopped`.
    pub fn status(&self) -> watch::Receiver<DriverState> { self.shared.state.subscribe() }

    /// `caps` from the running driver's `ready` (empty while it is down).
    pub fn caps(&self) -> Vec<String> { self.shared.current().map(|g| g.caps).unwrap_or_default() }

    /// Open conns.
    pub fn conns(&self) -> usize { lock(&self.shared.conns).len() }

    /// Ask the driver to accept inbound links on `url` (needs cap `listen`).
    /// One listener per driver; it is re-armed after every restart.
    pub async fn listen(&self, url: &str) -> Result<StdioListener, LinkError> {
        let g = self.shared.current().ok_or_else(|| LinkError::Closed(format!("driver {} is down", self.shared.spec.name)))?;
        if !g.caps.iter().any(|c| c == "listen") {
            return Err(LinkError::Protocol(format!("driver {} has no listen cap", self.shared.spec.name)));
        }
        let (tx, rx) = mpsc::channel(LINK_CHANNEL);
        *lock(&self.shared.listener) = Some((tx, url.to_owned()));
        let _ = g.out.send(json!({"op": "listen", "url": url}).to_string()).await;
        Ok(StdioListener { shared: self.shared.clone(), url: url.to_owned(), rx: tokio::sync::Mutex::new(rx) })
    }

    /// Stop the supervisor and kill the program (also on drop).
    pub fn shutdown(&self) { self.shared.stop.send_replace(true); }
}

impl Drop for StdioDriver {
    fn drop(&mut self) { self.shutdown() }
}

#[async_trait]
impl LinkDriver for StdioDriver {
    fn name(&self) -> &str { &self.shared.spec.name }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let s = &self.shared;
        let g = s.current().ok_or_else(|| LinkError::Dial(format!("driver {} is down", s.spec.name)))?;
        let id = s.next_conn.fetch_add(1, Ordering::SeqCst);
        let (open_tx, open_rx) = oneshot::channel();
        let conn = s
            .make_conn(id, &g, format!("{} {}", s.spec.name, t.url), Some(open_tx))
            .ok_or_else(|| LinkError::Dial(format!("driver {}: {MAX_CONNS} conns open", s.spec.name)))?;
        let mut dial = json!({"op": "dial", "conn": id, "url": t.url, "peer": t.peer});
        if let Some(tok) = &t.token {
            dial["token"] = json!(tok);
        }
        if let Some(p) = &t.proxy {
            dial["proxy"] = json!(p);
        }
        if g.out.send(dial.to_string()).await.is_err() {
            s.close_conn(id, DRIVER_EXITED, false);
            return Err(LinkError::Dial(format!("driver {}: {DRIVER_EXITED}", s.spec.name)));
        }
        let ms = if t.connect_timeout_ms == 0 { DEFAULT_CONNECT_TIMEOUT_MS } else { t.connect_timeout_ms };
        match tokio::time::timeout(Duration::from_millis(ms), open_rx).await {
            Ok(Ok(Ok(()))) => Ok(conn),
            Ok(Ok(Err(reason))) => {
                s.close_conn(id, &reason, false);
                Err(LinkError::Dial(format!("{}: {reason}", t.url)))
            }
            Ok(Err(_)) => Err(LinkError::Dial(format!("{}: {DRIVER_EXITED}", t.url))),
            Err(_) => {
                s.close_conn(id, "connect timeout", true);
                Err(LinkError::Dial(format!("{}: no open within {ms} ms", t.url)))
            }
        }
    }
}

/// Inbound links from a driver with cap `listen` ([`StdioDriver::listen`]).
pub struct StdioListener {
    shared: Arc<Shared>,
    url: String,
    rx: tokio::sync::Mutex<mpsc::Receiver<(LinkConn, String)>>,
}

#[async_trait]
impl LinkListener for StdioListener {
    async fn accept(&self) -> Result<(LinkConn, String), LinkError> {
        self.rx.lock().await.recv().await.ok_or_else(|| LinkError::Closed("listener closed".into()))
    }

    /// The URL the running driver reported in `ready.listen`, else the one asked for.
    fn local_url(&self) -> String { self.shared.current().and_then(|g| g.listen).unwrap_or_else(|| self.url.clone()) }

    fn fingerprint(&self) -> Option<String> { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_are_capped_and_oversize_keeps_its_conn() {
        let big = "A".repeat(MAX_LINE + 10);
        let text = format!("{{\"op\":\"frame\",\"conn\":7,\"b64\":\"{big}\"}}\n{{\"b64\":\"{big}\",\"conn\":9,\"op\":\"frame\"}}\n{{\"op\":\"log\"}}\n");
        let mut r = BufReader::with_capacity(4096, text.as_bytes());
        for want in [7, 9] {
            match next_line(&mut r).await.unwrap() {
                Some(Line::Oversize { head, tail }) => {
                    assert!(head.len() <= OVERSIZE_KEEP && tail.len() <= OVERSIZE_KEEP);
                    assert_eq!(conn_of_prefix(&head).or_else(|| conn_of_prefix(&tail)), Some(want));
                }
                _ => panic!("want oversize"),
            }
        }
        assert!(matches!(next_line(&mut r).await.unwrap(), Some(Line::Text(l)) if l == b"{\"op\":\"log\"}"));
        assert!(next_line(&mut r).await.unwrap().is_none());
    }

    #[test]
    fn empty_or_short_pin_is_driver_sha() {
        let spec = DriverSpec { name: "x".into(), exec: vec!["/bin/sh".into()], ..Default::default() };
        assert!(is_driver_sha(&verify_exec(&spec).unwrap_err()));
    }
}
