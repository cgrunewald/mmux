//! One shell command for a lifecycle hook or `mmux.sh.run` (docs/hooks.md): the user's login
//! shell (`$SHELL -l -c <cmd>`), cwd `$HOME`, stdin closed, in its own process group; stdout and
//! stderr streamed to a callback and captured; a timeout or a cancel ends the whole group
//! (SIGTERM, then SIGKILL after [`KILL_GRACE`]).
//!
//! ```text
//! spawn (pgid = pid) ─▶ on_spawn(pgid) ─▶ read stdout/stderr ─▶ on_output(chunk)
//!   exit            ─▶ drain the pipes ≤ DRAIN (a background child may hold them) ─▶ Done
//!   timeout/cancel  ─▶ killpg TERM ─▶ (KILL_GRACE) killpg KILL ─▶ Done{Timeout|Cancelled}
//! ```
//! The captured text never goes to a log (it may hold secrets): the caller decides where it goes.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::Instant;
pub use tokio_util::sync::CancellationToken;

/// Between SIGTERM and SIGKILL of a timed-out / cancelled group.
pub const KILL_GRACE: Duration = Duration::from_secs(2);
/// After the shell exited, how long its pipes may still be read (a background child can hold them).
pub const DRAIN: Duration = Duration::from_millis(250);
/// Captured bytes kept per stream (the callback still sees everything).
pub const CAPTURE_MAX: usize = 1 << 20;

/// What to run.
#[derive(Debug, Clone)]
pub struct ShellCmd {
    /// The shell (`login_shell()` unless overridden).
    pub shell: String,
    pub cmd: String,
    pub cwd: PathBuf,
    /// Extra environment (`MMUX_HOOK=…`).
    pub env: Vec<(String, String)>,
    /// None = no limit.
    pub timeout: Option<Duration>,
}

impl ShellCmd {
    /// `cmd` in the user's login shell, cwd `$HOME`.
    pub fn login(cmd: &str) -> ShellCmd {
        ShellCmd {
            shell: crate::connector::process::login_shell(),
            cmd: cmd.to_string(),
            cwd: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")),
            env: vec![],
            timeout: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Killed by this signal (not by us).
    Signal(i32),
    Timeout,
    Cancelled,
}

impl Exit {
    pub fn ok(&self) -> bool {
        *self == Exit::Code(0)
    }
    /// The exit code JS sees: the code, 128 + signal, or -1 (timeout / cancel).
    pub fn code(&self) -> i32 {
        match self {
            Exit::Code(c) => *c,
            Exit::Signal(s) => 128 + s,
            Exit::Timeout | Exit::Cancelled => -1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Done {
    pub exit: Exit,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Bytes → text across chunk boundaries (a UTF-8 sequence split between two reads stays whole).
#[derive(Default)]
struct Utf8 {
    rest: Vec<u8>,
}

impl Utf8 {
    fn push(&mut self, b: &[u8]) -> String {
        self.rest.extend_from_slice(b);
        let n = match std::str::from_utf8(&self.rest) {
            Ok(_) => self.rest.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => self.rest.len(), // invalid bytes: lossy
        };
        let out = String::from_utf8_lossy(&self.rest[..n]).into_owned();
        self.rest.drain(..n);
        out
    }
}

async fn rd<R: AsyncRead + Unpin>(r: &mut Option<R>, b: &mut [u8]) -> Option<usize> {
    match r {
        Some(r) => r.read(b).await.ok(),
        None => std::future::pending().await,
    }
}

async fn at(t: Option<Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Signal the whole group (`pgid` = the shell's pid).
pub fn kill_group(pgid: i32, sig: i32) {
    if pgid > 1 {
        // SAFETY: plain syscall; a gone group is ESRCH, ignored
        unsafe {
            libc::killpg(pgid, sig);
        }
    }
}

/// Run `c`. `on_spawn(pgid)` right after the spawn (the caller can kill the group on quit);
/// `on_output` gets every chunk as it arrives.
pub async fn run(c: ShellCmd, cancel: CancellationToken, on_spawn: impl FnOnce(i32), mut on_output: impl FnMut(Stream, &str)) -> std::io::Result<Done> {
    let mut cmd = tokio::process::Command::new(&c.shell);
    cmd.arg("-l").arg("-c").arg(&c.cmd).current_dir(&c.cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).kill_on_drop(true);
    for (k, v) in &c.env {
        cmd.env(k, v);
    }
    let t0 = Instant::now();
    let shell = crate::connector::process::prog_name(std::ffi::OsStr::new(&c.shell));
    // never the command text or env values (may hold secrets): the caller's span names the hook
    let mut child = cmd.spawn().inspect_err(|e| tracing::warn!(shell = %shell, err = %e, "hookproc: spawn failed"))?;
    let pgid = child.id().map(|p| p as i32).unwrap_or(0);
    tracing::debug!(shell = %shell, pgid, timeout_ms = c.timeout.map(|t| t.as_millis() as u64), env = c.env.len(), "hookproc: spawned");
    on_spawn(pgid);
    let (mut so, mut se) = (child.stdout.take(), child.stderr.take());
    let (mut b1, mut b2) = ([0u8; 4096], [0u8; 4096]);
    let (mut d1, mut d2) = (Utf8::default(), Utf8::default());
    let (mut out, mut err) = (String::new(), String::new());
    let deadline = c.timeout.map(|t| Instant::now() + t);
    let mut status: Option<std::process::ExitStatus> = None;
    let mut why: Option<Exit> = None;
    let mut kill_at: Option<Instant> = None;
    let mut drain_until: Option<Instant> = None;
    let keep = |buf: &mut String, t: &str| {
        if buf.len() < CAPTURE_MAX {
            buf.push_str(t);
        }
    };
    loop {
        if status.is_some() && so.is_none() && se.is_none() {
            break;
        }
        tokio::select! {
            r = rd(&mut so, &mut b1) => match r {
                Some(n) if n > 0 => { let t = d1.push(&b1[..n]); keep(&mut out, &t); on_output(Stream::Stdout, &t); }
                _ => so = None,
            },
            r = rd(&mut se, &mut b2) => match r {
                Some(n) if n > 0 => { let t = d2.push(&b2[..n]); keep(&mut err, &t); on_output(Stream::Stderr, &t); }
                _ => se = None,
            },
            st = child.wait(), if status.is_none() => {
                status = Some(st?);
                drain_until = Some(Instant::now() + DRAIN);
            }
            _ = at(deadline), if why.is_none() && status.is_none() => {
                tracing::debug!(pgid, dur_ms = t0.elapsed().as_millis() as u64, "hookproc: deadline; SIGTERM to group");
                why = Some(Exit::Timeout);
                kill_group(pgid, libc::SIGTERM);
                kill_at = Some(Instant::now() + KILL_GRACE);
            }
            _ = cancel.cancelled(), if why.is_none() && status.is_none() => {
                tracing::debug!(pgid, dur_ms = t0.elapsed().as_millis() as u64, "hookproc: cancelled; SIGTERM to group");
                why = Some(Exit::Cancelled);
                kill_group(pgid, libc::SIGTERM);
                kill_at = Some(Instant::now() + KILL_GRACE);
            }
            _ = at(kill_at), if kill_at.is_some() => {
                tracing::warn!(pgid, "hookproc: group ignored SIGTERM; SIGKILL");
                kill_group(pgid, libc::SIGKILL);
                kill_at = None;
            }
            _ = at(drain_until), if drain_until.is_some() => break,
        }
    }
    if why.is_some() {
        // the shell is gone; nothing it started outlives a timeout / cancel
        kill_group(pgid, libc::SIGKILL);
    }
    use std::os::unix::process::ExitStatusExt;
    let exit = why.unwrap_or_else(|| match status {
        Some(s) => match (s.code(), s.signal()) {
            (Some(c), _) => Exit::Code(c),
            (None, Some(sig)) => Exit::Signal(sig),
            _ => Exit::Code(-1),
        },
        None => Exit::Code(-1),
    });
    let dur_ms = t0.elapsed().as_millis() as u64;
    match exit {
        Exit::Code(0) => tracing::debug!(pgid, exit = 0, dur_ms, "hookproc: exited"),
        Exit::Code(code) => tracing::debug!(pgid, exit = code, dur_ms, "hookproc: exited nonzero"),
        Exit::Signal(sig) => tracing::debug!(pgid, signal = sig, dur_ms, "hookproc: killed by signal"),
        Exit::Timeout => tracing::warn!(pgid, dur_ms, bytes = out.len() + err.len(), "hookproc: timeout"),
        Exit::Cancelled => tracing::debug!(pgid, dur_ms, "hookproc: cancelled"),
    }
    Ok(Done { exit, stdout: out, stderr: err })
}
