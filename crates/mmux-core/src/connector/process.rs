//! Local process helpers shared by the ssh / command / script / local kinds.
//!
//! Every connector process is started in its own session (`setsid`), so it has
//! no controlling terminal: tools can't grab the user's TTY in the middle of an
//! `mmux attach` (raw mode). Things that need a TTY belong in an
//! `interactive = true` before step ([`super::PromptUi::run_interactive`]).

use std::{
    collections::BTreeMap,
    io,
    pin::Pin,
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    process::{Child, ChildStdin, ChildStdout, Command},
};

use super::{Failure, Output, Stream};

/// Max stderr bytes kept per process (the tail is what matters).
pub const STDERR_TAIL: usize = 64 * 1024;

/// Exit code, or 128+signal.
pub fn exit_code(st: &ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0))
}

// ------------------------------------------------------------ spawning

/// f58: one fork at a time per process. On macOS std makes a child's pipes (its stdio and the
/// exec-error pipe it reads after `fork` on the `pre_exec`/`setsid` path) with `pipe()` and then
/// `FD_CLOEXEC`: not atomic. Two connectors spawned at once on two threads (a fleet command
/// connects every machine concurrently) can hand one pipe's write end to the other's child, a
/// long-lived bridge; the first `spawn()` then blocks in `read()` until that bridge exits, on a
/// runtime worker where no timeout can fire (seen: `mmux fleet network` stuck ~6 h).
/// Hold this guard across pipe creation and `spawn()`; it is held for the fork+exec only.
static SPAWN: Mutex<()> = Mutex::new(());

/// The process-wide spawn guard ([`SPAWN`]).
pub fn spawn_guard() -> std::sync::MutexGuard<'static, ()> { SPAWN.lock().unwrap_or_else(|e| e.into_inner()) }

/// `cmd.spawn()` (std) under [`spawn_guard`].
pub fn spawn_std(cmd: &mut std::process::Command) -> io::Result<std::process::Child> {
    let _g = spawn_guard();
    cmd.spawn()
}

/// `cmd.spawn()` under [`spawn_guard`].
pub fn spawn(cmd: &mut Command) -> io::Result<Child> {
    let _g = spawn_guard();
    cmd.spawn()
}

// ------------------------------------------------------------ login env

static LOGIN_ENV: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Default bound on [`capture_login_env`]: a slow or broken shell rc must not
/// hold up connecting.
pub const LOGIN_ENV_TIMEOUT: Duration = Duration::from_secs(3);

/// Vars from the capture that describe the capturing shell, not the user.
const SHELL_LOCAL: &[&str] = &["_", "SHLVL", "PWD", "OLDPWD"];

/// The user's login shell: `$SHELL`, else the passwd entry, else `/bin/sh`
/// (a launchd-started app may have no `$SHELL`).
pub fn login_shell() -> String {
    if let Some(s) = std::env::var("SHELL").ok().filter(|s| !s.is_empty()) {
        return s;
    }
    // SAFETY: getpwuid returns a pointer into static storage or null.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_shell).to_str() {
                if !s.is_empty() {
                    return s.to_owned();
                }
            }
        }
    }
    "/bin/sh".into()
}

/// Run `<shell> -l -c 'env -0'` (stdin closed, own process group) and parse the
/// result. Killed after `timeout`.
pub fn read_login_env(shell: &str, timeout: Duration) -> io::Result<BTreeMap<String, String>> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-l", "-c", "echo __MMUX_LOGIN_ENV__; env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = spawn_std(&mut cmd)?; // f58
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut v);
        v
    });
    let t0 = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if t0.elapsed() >= timeout {
            // the whole group: rc files may have started helpers
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{shell} -l -c env: no answer in {timeout:?}")));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(io::Error::other(format!("{shell} -l -c env failed: {status}")));
    }
    // rc files may print before env does: start after the marker
    const MARK: &[u8] = b"__MMUX_LOGIN_ENV__\n";
    let body = out.windows(MARK.len()).position(|w| w == MARK).map(|i| &out[i + MARK.len()..]).unwrap_or(&out[..]);
    let map: BTreeMap<String, String> = body
        .split(|b| *b == 0)
        .filter_map(|kv| {
            let kv = String::from_utf8_lossy(kv);
            kv.split_once('=').filter(|(k, _)| !k.is_empty() && !k.contains(char::is_whitespace)).map(|(k, v)| (k.to_owned(), v.to_owned()))
        })
        .filter(|(k, _)| !SHELL_LOCAL.contains(&k.as_str()))
        .collect();
    if !map.contains_key("PATH") {
        return Err(io::Error::other(format!("{shell} -l -c env: no PATH in the output")));
    }
    Ok(map)
}

/// §7: connector commands run with the user's login environment. A CLI started
/// from a terminal already has it (default: inherit). The app (launched by
/// launchd, so with launchd's bare env) calls this once at startup, off the
/// main thread. On error nothing is set and commands keep the process env.
pub fn capture_login_env(timeout: Duration) -> io::Result<usize> {
    let t0 = std::time::Instant::now();
    let shell = login_shell();
    let map = match read_login_env(&shell, timeout) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(shell = %prog_name(std::ffi::OsStr::new(&shell)), err = %e, dur_ms = t0.elapsed().as_millis() as u64, "login env: capture failed");
            return Err(e);
        }
    };
    let n = map.len();
    // only the key count: values may hold secrets
    tracing::info!(shell = %prog_name(std::ffi::OsStr::new(&shell)), keys = n, dur_ms = t0.elapsed().as_millis() as u64, "login env: captured");
    set_login_env(map);
    Ok(n)
}

/// argv[0]'s file name only (never the args: they may hold secrets).
pub(crate) fn prog_name(p: &std::ffi::OsStr) -> String {
    std::path::Path::new(p).file_name().unwrap_or(p).to_string_lossy().into_owned()
}

/// `(argv[0] file name, arg count)` of `cmd`, for logs.
pub(crate) fn cmd_shape(cmd: &Command) -> (String, usize) {
    let c = cmd.as_std();
    (prog_name(c.get_program()), c.get_args().count())
}

/// Use `env` as the login environment (first call wins).
pub fn set_login_env(env: BTreeMap<String, String>) { let _ = LOGIN_ENV.set(env); }

/// The captured login environment, if any.
pub fn login_env() -> Option<&'static BTreeMap<String, String>> { LOGIN_ENV.get() }

/// `name` looked up on the login `PATH` (spawn looks a bare name up on the
/// app's own `PATH`, launchd's minimal one). Paths and misses pass through.
pub fn program(name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        return name.into();
    }
    if let Some(path) = login_env().and_then(|e| e.get("PATH")) {
        for dir in path.split(':').filter(|d| !d.is_empty()) {
            let p = std::path::Path::new(dir).join(name);
            if std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
                return p;
            }
        }
    }
    name.into()
}

/// Apply the captured login env (if any) to `cmd`: it overlays the inherited
/// env, and vars set on `cmd` before this call keep their values.
pub fn apply_login_env(cmd: &mut Command) {
    let Some(env) = login_env() else { return };
    let explicit: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> =
        cmd.as_std().get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
    cmd.envs(env);
    for (k, v) in explicit {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
}

/// `/bin/sh -c <line>` in a new session with the login env.
pub fn sh(line: &str) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(line);
    prepare_cmd(&mut c);
    c
}

/// Login env + setsid + kill on drop.
pub fn prepare_cmd(c: &mut Command) {
    apply_login_env(c);
    c.kill_on_drop(true);
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

// ------------------------------------------------------------ stderr tail

/// Callback that also receives each drained chunk.
pub type Echo = Arc<dyn Fn(&[u8]) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Tail(Arc<Mutex<Vec<u8>>>);

impl Tail {
    pub fn push(&self, b: &[u8]) {
        let mut v = self.0.lock().unwrap();
        v.extend_from_slice(b);
        if v.len() > STDERR_TAIL {
            let cut = v.len() - STDERR_TAIL;
            v.drain(..cut);
        }
    }
    pub fn string(&self) -> String { String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned() }

    /// Spawn a reader that drains `r` into the tail; `echo` also gets each chunk.
    pub fn drain<R: AsyncRead + Unpin + Send + 'static>(
        &self,
        mut r: R,
        echo: Option<Echo>,
    ) -> tokio::task::JoinHandle<()> {
        let tail = self.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = r.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                tail.push(&buf[..n]);
                if let Some(e) = &echo {
                    e(&buf[..n]);
                }
            }
        })
    }
}

// ------------------------------------------------------------ processes

/// Kills a connector's whole process group (it is a session leader via
/// [`prepare_cmd`], so pgid == pid): SIGTERM now, SIGKILL shortly after.
/// `sh -c "corp-ssh …"` wrappers and their children go with it (F6).
#[derive(Debug)]
pub struct PgGuard {
    pgid: Option<i32>,
}

impl PgGuard {
    pub fn new(pid: Option<u32>) -> Self { Self { pgid: pid.map(|p| p as i32).filter(|p| *p > 1) } }

    /// Signal the group now (idempotent).
    pub fn kill(&mut self) {
        let Some(pg) = self.pgid.take() else { return };
        // SAFETY: plain signal syscalls on our own child's group.
        unsafe { libc::kill(-pg, libc::SIGTERM) };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            unsafe { libc::kill(-pg, libc::SIGKILL) };
        });
    }
}

impl Drop for PgGuard {
    fn drop(&mut self) { self.kill(); }
}

/// A running connector process (stream or exec) and its stderr tail.
pub struct ProcHandle {
    pub child: Child,
    pub stderr: Tail,
    drain: Option<tokio::task::JoinHandle<()>>,
    /// Extra resources kept alive with the process (script fds).
    pub keep: Vec<Box<dyn std::any::Any + Send + Sync>>,
    pg: PgGuard,
}

impl ProcHandle {
    pub fn new(child: Child, stderr: Tail, drain: Option<tokio::task::JoinHandle<()>>) -> Self {
        let pg = PgGuard::new(child.id());
        Self { child, stderr, drain, keep: Vec::new(), pg }
    }

    /// Process-group id (== pid of the session leader).
    pub fn pgid(&self) -> Option<i32> { self.pg.pgid }

    pub fn stderr_now(&self) -> String { self.stderr.string() }

    /// Wait up to `grace` for exit (else kill), then return (exit, stderr).
    pub async fn finish(&mut self, grace: Duration) -> (Option<i32>, String) {
        let st = match tokio::time::timeout(grace, self.child.wait()).await {
            Ok(Ok(st)) => Some(exit_code(&st)),
            Ok(Err(_)) => None,
            Err(_) => {
                let _ = self.child.start_kill();
                let _ = self.child.wait().await;
                None
            }
        };
        // The leader is gone; don't leave its children (ssh under a wrapper).
        self.pg.kill();
        if let Some(d) = self.drain.take() {
            let _ = tokio::time::timeout(Duration::from_millis(500), d).await;
        }
        (st, self.stderr.string())
    }
}

/// stdin + stdout of a child as one duplex stream.
pub struct ChildIo {
    pub r: ChildStdout,
    pub w: ChildStdin,
}

impl AsyncRead for ChildIo {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.r).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildIo {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.w).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.w).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.w).poll_shutdown(cx)
    }
}

/// Spawn `cmd` as a stream: stdin/stdout = the byte stream, stderr captured.
pub fn spawn_stream(mut cmd: Command, describe: String, stage: &str) -> Result<Stream, Failure> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (prog, args) = cmd_shape(&cmd);
    let mut child = spawn(&mut cmd).map_err(|e| {
        tracing::warn!(stage, prog = %prog, args, err = %e, "connector: stream spawn failed");
        Failure::io(stage, &e)
    })?; // f58
    tracing::debug!(stage, prog = %prog, args, pid = child.id(), describe = %describe, "connector: stream process started");
    let r = child.stdout.take().unwrap();
    let w = child.stdin.take().unwrap();
    let tail = Tail::default();
    let drain = tail.drain(child.stderr.take().unwrap(), None);
    Ok(Stream {
        io: Box::new(ChildIo { r, w }),
        proc: Some(ProcHandle::new(child, tail, Some(drain))),
        describe,
    })
}

/// Run `cmd` to completion, feeding `stdin`, collecting stdout/stderr.
pub async fn run(mut cmd: Command, stdin: Option<Bytes>, stage: &str) -> Result<Output, Failure> {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (prog, args) = cmd_shape(&cmd);
    let t0 = std::time::Instant::now();
    let mut child = spawn(&mut cmd).map_err(|e| {
        tracing::warn!(stage, prog = %prog, args, err = %e, "connector: spawn failed");
        Failure::io(stage, &e)
    })?; // f58
    // Dropped on return or when this future is cancelled: no orphans.
    let _pg = PgGuard::new(child.id());
    let feeder = match (stdin, child.stdin.take()) {
        (Some(data), Some(mut w)) => Some(tokio::spawn(async move {
            let r = w.write_all(&data).await;
            let _ = w.shutdown().await;
            drop(w);
            r
        })),
        _ => None,
    };
    let out = child.wait_with_output().await.map_err(|e| {
        tracing::warn!(stage, prog = %prog, args, err = %e, "connector: wait failed");
        Failure::io(stage, &e)
    })?;
    if let Some(f) = feeder {
        // A broken pipe here is fine if the command didn't want all input;
        // the exit status tells the real story.
        if let Ok(Err(e)) = f.await {
            tracing::trace!(stage, prog = %prog, err = %e, "connector: stdin feed ended early");
        }
    }
    let status = exit_code(&out.status);
    tracing::debug!(stage, prog = %prog, args, status, dur_ms = t0.elapsed().as_millis() as u64, bytes = out.stdout.len(), "connector: command finished");
    Ok(Output {
        status,
        stdout: Bytes::from(out.stdout),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alive(pattern: &str) -> bool {
        std::process::Command::new("pgrep").args(["-f", pattern]).output().map(|o| o.status.success()).unwrap_or(false)
    }

    async fn wait_gone(pattern: &str) -> bool {
        for _ in 0..50 {
            if !alive(pattern) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// f58: connectors spawned at once on many threads (a fleet command connects every machine
    /// concurrently) while long-lived bridges keep running: no spawn blocks and no short command
    /// waits on a pipe end a bridge inherited. Without [`spawn_guard`] this hung within seconds
    /// on macOS (`spawn()` blocked in `read()` on its exec-error pipe).
    /// The FD column of an lsof line (`143`, `143r`, `5u` → the number).
    fn lsof_fd(line: &str) -> Option<u32> {
        line.split_whitespace().nth(3)?.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok()
    }

    /// Pipe fds (> 2) open in `pids` (comma-separated), per lsof.
    fn pipe_fds(pids: &str) -> std::collections::HashSet<u32> {
        let out = std::process::Command::new("lsof").args(["-n", "-P", "-a", "-d", "3-9999", "-p", pids]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains("PIPE")).filter_map(lsof_fd).collect()
    }

    #[test]
    fn concurrent_spawns_never_hand_a_pipe_to_a_long_lived_child() {
        let tag = format!("{}", 8_000_000 + std::process::id() % 100_000);
        let (tx, rx) = std::sync::mpsc::channel();
        let pattern = format!("sleep {tag}");
        // a loaded machine (the hangs came during builds): preemption between `pipe()` and
        // `FD_CLOEXEC` is what opens the window
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // set on timeout: the hung spawns resume once their bridges die and must not start more
        let abort = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let abort2 = abort.clone();
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let burners: Vec<_> = (0..cores * 2)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 0u64;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                    }
                })
            })
            .collect();
        // pipe fds this test process already holds without FD_CLOEXEC (CI runners hand some down
        // to every descendant): children inherit them at the same number, but they are not leaks
        // from our spawns, so they are left out below
        let inherited = pipe_fds(&std::process::id().to_string());
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(16).enable_all().build().unwrap();
            let done = rt.block_on(async move {
                let mut set = tokio::task::JoinSet::new();
                for _ in 0..16 {
                    let (tag, abort) = (tag.clone(), abort2.clone());
                    set.spawn(async move {
                        let mut bridges = Vec::new();
                        for _ in 0..40 {
                            if abort.load(std::sync::atomic::Ordering::SeqCst) {
                                break;
                            }
                            bridges.push(spawn_stream(sh(&format!("exec sleep {tag}")), "bridge".into(), "stream").unwrap());
                            let out = run(sh("echo ok"), None, "exec").await.unwrap();
                            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
                        }
                        bridges
                    });
                }
                let mut n = 0;
                let mut bridges = Vec::new();
                while let Some(r) = set.join_next().await {
                    let b = r.unwrap();
                    n += b.len();
                    bridges.extend(b);
                }
                // every bridge alive: any pipe a child holds beyond its own stdio (fd > 2) leaked
                // from a concurrent spawn
                let pids: Vec<String> = String::from_utf8_lossy(&std::process::Command::new("pgrep").args(["-f", &format!("sleep {tag}")]).output().unwrap().stdout).split_whitespace().map(str::to_owned).collect();
                let out = std::process::Command::new("lsof").args(["-n", "-P", "-a", "-d", "3-9999", "-p", &pids.join(",")]).output().unwrap();
                let leaked: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| l.contains("PIPE") && !lsof_fd(l).is_some_and(|fd| inherited.contains(&fd)))
                    .map(str::to_owned)
                    .collect();
                drop(bridges);
                (n, pids.len(), leaked)
            });
            let _ = tx.send(done);
        });
        let r = rx.recv_timeout(Duration::from_secs(60));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for b in burners {
            let _ = b.join();
        }
        match r {
            Ok((n, alive, leaked)) => {
                assert_eq!(n, 640);
                assert!(alive >= 640, "{alive} bridges alive");
                assert!(leaked.is_empty(), "{} pipe end(s) leaked into long-lived children:\n{}", leaked.len(), leaked.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
            }
            Err(_) => {
                abort.store(true, std::sync::atomic::Ordering::SeqCst);
                for _ in 0..3 {
                    let _ = std::process::Command::new("pkill").args(["-f", &pattern]).status();
                    std::thread::sleep(Duration::from_millis(500));
                }
                panic!("concurrent spawns hung for 60 s (a pipe end leaked into a long-lived child)");
            }
        }
        let _ = std::process::Command::new("pkill").args(["-f", &pattern]).status();
    }

    /// F6: a wrapper (`sh -c`) that spawns a child: dropping the stream kills
    /// the child too, not just `sh`.
    #[tokio::test]
    async fn dropped_stream_kills_wrapper_children() {
        let tag = format!("{}", 7_000_000 + std::process::id() % 100_000);
        let st = spawn_stream(sh(&format!("sleep {tag}1 & sleep {tag}2; true")), "t".into(), "stream").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(alive(&format!("sleep {tag}1")) && alive(&format!("sleep {tag}2")));
        drop(st);
        assert!(wait_gone(&format!("sleep {tag}1")).await, "background child orphaned");
        assert!(wait_gone(&format!("sleep {tag}2")).await, "foreground child orphaned");
    }

    /// finish() after the leader exits also reaps its group; a cancelled exec too.
    #[tokio::test]
    async fn finish_and_cancelled_run_kill_group() {
        let tag = format!("{}", 8_000_000 + std::process::id() % 100_000);
        let mut st = spawn_stream(sh(&format!("sleep {tag}3 & exit 4")), "t".into(), "stream").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (exit, _) = st.proc.as_mut().unwrap().finish(Duration::from_secs(2)).await;
        assert_eq!(exit, Some(4));
        assert!(wait_gone(&format!("sleep {tag}3")).await, "child of exited leader orphaned");

        let fut = run(sh(&format!("sleep {tag}4 & sleep {tag}5")), None, "exec");
        let _ = tokio::time::timeout(Duration::from_millis(300), fut).await;
        assert!(wait_gone(&format!("sleep {tag}4")).await && wait_gone(&format!("sleep {tag}5")).await, "cancelled exec orphaned");
    }
}
