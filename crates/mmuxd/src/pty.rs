//! PTY spawn (§5, task D1).
//!
//! ```text
//! posix_openpt → grantpt → unlockpt → open(slave) → termios (IXON off) → TIOCSWINSZ → fork
//! child:  setsid → TIOCSCTTY → dup2 0/1/2 → (fds are CLOEXEC) → env → chdir → exec
//! parent: close(slave) → O_NONBLOCK master (wrapped in AsyncFd by the pane actor)
//! ```
//!
//! The fork/dup2/env/chdir/exec part goes through `std::process::Command`
//! with a `pre_exec` hook (setsid, TIOCSCTTY, signal reset). Every fd the
//! daemon owns is close-on-exec (std/tokio open them that way, and the
//! master is marked here), so the child starts with exactly 0/1/2.

use std::{
    ffi::{CStr, OsString},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
};

use mmux_proto::model::ExitStatus;

/// What to run in a new PTY.
#[derive(Debug, Clone, Default)]
pub struct SpawnSpec {
    /// Program and args. `argv[0]` is the program looked up on the child's `PATH`.
    pub argv: Vec<String>,
    /// Override for the child's `argv[0]` (e.g. `-zsh` for a login shell).
    pub arg0: Option<String>,
    pub cwd: PathBuf,
    /// Complete child environment (the daemon's env is NOT inherited implicitly).
    pub env: Vec<(OsString, OsString)>,
    pub cols: u16,
    pub rows: u16,
}

/// A spawned PTY child.
#[derive(Debug)]
pub struct PtyChild {
    pub master: OwnedFd,
    pub pid: i32,
}

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

static PTSNAME_LOCK: Mutex<()> = Mutex::new(());

/// Open a master/slave pair with the given size. The slave has IXON/IXOFF
/// cleared so ⌃S/⌃Q are passed through to programs and never freeze output.
pub fn open_pty(cols: u16, rows: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    unsafe {
        let m = cvt(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY))?;
        let master = OwnedFd::from_raw_fd(m);
        set_cloexec(m)?;
        cvt(libc::grantpt(m))?;
        cvt(libc::unlockpt(m))?;
        let name = {
            let _g = PTSNAME_LOCK.lock().unwrap();
            let p = libc::ptsname(m);
            if p.is_null() {
                return Err(io::Error::last_os_error());
            }
            CStr::from_ptr(p).to_owned()
        };
        let s = cvt(libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))?;
        let slave = OwnedFd::from_raw_fd(s);

        let mut t: libc::termios = std::mem::zeroed();
        cvt(libc::tcgetattr(s, &mut t))?;
        t.c_iflag &= !(libc::IXON | libc::IXOFF);
        t.c_iflag |= libc::IUTF8;
        cvt(libc::tcsetattr(s, libc::TCSANOW, &t))?;

        set_winsize(m, cols, rows)?;
        Ok((master, slave))
    }
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    unsafe {
        let flags = cvt(libc::fcntl(fd, libc::F_GETFD))?;
        cvt(libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC))?;
    }
    Ok(())
}

/// Put `fd` in non-blocking mode.
pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    unsafe {
        let flags = cvt(libc::fcntl(fd, libc::F_GETFL))?;
        cvt(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
    }
    Ok(())
}

/// `ioctl(TIOCSWINSZ)`; the kernel sends SIGWINCH to the foreground group.
pub fn set_winsize(fd: RawFd, cols: u16, rows: u16) -> io::Result<()> {
    let ws = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { cvt(libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws))? };
    Ok(())
}

/// Open a PTY and start `spec` on it. The returned master is non-blocking.
///
/// A failure in the PTY setup itself (not a missing program) is retried
/// with a fresh PTY: a recycled pty device can transiently refuse
/// TIOCSCTTY/open while its previous session is being torn down.
pub fn spawn(spec: &SpawnSpec) -> io::Result<PtyChild> {
    let mut last = None;
    for attempt in 0..3 {
        match spawn_once(spec) {
            Ok(c) => return Ok(c),
            Err(e) if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::InvalidInput => return Err(e),
            Err(e) => {
                tracing::debug!(attempt, "pty spawn failed: {e}; retrying");
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    Err(last.unwrap())
}

fn spawn_once(spec: &SpawnSpec) -> io::Result<PtyChild> {
    let Some(prog) = spec.argv.first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty argv"));
    };
    let (master, slave) = open_pty(spec.cols, spec.rows)?;

    let mut cmd = Command::new(prog);
    cmd.args(&spec.argv[1..]);
    if let Some(a0) = &spec.arg0 {
        cmd.arg0(a0);
    }
    cmd.env_clear();
    cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
    // else the pane's own HOME (an in-process test daemon gives panes one), else the daemon's
    let cwd = if spec.cwd.is_dir() {
        spec.cwd.clone()
    } else {
        spec.env.iter().rev().find(|(k, v)| k == "HOME" && !v.is_empty()).map(|(_, v)| PathBuf::from(v)).filter(|h| h.is_dir()).unwrap_or_else(crate::paths::home)
    };
    cmd.current_dir(cwd);
    cmd.stdin(Stdio::from(slave.try_clone()?));
    cmd.stdout(Stdio::from(slave.try_clone()?));
    cmd.stderr(Stdio::from(slave.try_clone()?));
    unsafe {
        cmd.pre_exec(|| {
            mmux_plugin_host::process::cloexec_inherited_fds(); // GH #1 / #15: no other spawn's pipe outlives this exec
            // New session; the PTY (now fd 0) becomes its controlling terminal.
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            // Default dispositions and an empty mask: the daemon ignores
            // SIGPIPE and tokio may block signals; exec keeps both.
            for sig in 1..32 {
                if sig != libc::SIGKILL && sig != libc::SIGSTOP {
                    libc::signal(sig, libc::SIG_DFL);
                }
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    let pid = child.id() as i32;
    drop(child); // reaped with waitpid by the pane actor
    drop(slave); // parent closes its copy of the slave
    set_nonblocking(master.as_raw_fd())?;
    Ok(PtyChild { master, pid })
}

/// Result of one master read.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadResult {
    Data(usize),
    WouldBlock,
    /// EOF or EIO: every slave fd is closed (the child exited).
    Eof,
}

/// Non-blocking read from the master. EIO (Linux) and 0 (macOS) both mean EOF.
pub fn read_master(fd: RawFd, buf: &mut [u8]) -> io::Result<ReadResult> {
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            return Ok(ReadResult::Data(n as usize));
        }
        if n == 0 {
            return Ok(ReadResult::Eof);
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return Ok(ReadResult::WouldBlock),
            Some(libc::EIO) => return Ok(ReadResult::Eof),
            _ => return Err(e),
        }
    }
}

/// Non-blocking write; `Ok(0)` on would-block.
pub fn write_master(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
    loop {
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return Ok(0),
            _ => return Err(e),
        }
    }
}

fn decode_status(st: libc::c_int) -> ExitStatus {
    if libc::WIFEXITED(st) {
        ExitStatus { code: Some(libc::WEXITSTATUS(st)), signal: None }
    } else if libc::WIFSIGNALED(st) {
        ExitStatus { code: None, signal: Some(libc::WTERMSIG(st)) }
    } else {
        ExitStatus::default()
    }
}

/// `waitpid(pid, WNOHANG)`: `Some(status)` once the child has exited.
pub fn try_wait(pid: i32) -> Option<ExitStatus> {
    let mut st = 0;
    let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
    if r == pid {
        Some(decode_status(st))
    } else if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
        Some(ExitStatus::default())
    } else {
        None
    }
}

/// Blocking `waitpid(pid, 0)`. Run it on a blocking thread.
pub fn wait_blocking(pid: i32) -> ExitStatus {
    loop {
        let mut st = 0;
        let r = unsafe { libc::waitpid(pid, &mut st, 0) };
        if r == pid {
            return decode_status(st);
        }
        if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return ExitStatus::default();
    }
}

/// Signal the child's process group (it is a session leader, so pgid == pid),
/// falling back to the pid itself.
pub fn signal(pid: i32, sig: i32) -> io::Result<()> {
    unsafe {
        if libc::kill(-pid, sig) == 0 {
            return Ok(());
        }
        cvt(libc::kill(pid, sig)).map(|_| ())
    }
}

/// Foreground process group of the terminal (`tcgetpgrp(master)`).
pub fn foreground_pgrp(master: RawFd) -> Option<i32> {
    let p = unsafe { libc::tcgetpgrp(master) };
    (p > 0).then_some(p)
}

/// `setproctitle`-style names ("tmux: client", "sshd: dev@pts/0") → the
/// program ("tmux"), so nested-mux rules match by program name (K5).
pub fn normalize_program(name: &str) -> String {
    let n = name.trim();
    match n.split_once(": ") {
        Some((prog, _)) if !prog.is_empty() && !prog.contains(' ') => prog.to_owned(),
        _ => n.to_owned(),
    }
}

/// Short process name for `pid` (Linux `/proc/<pid>/comm`, macOS `proc_name`),
/// normalized with [`normalize_program`].
pub fn process_name(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let s = normalize_program(&s);
        (!s.is_empty()).then_some(s)
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 256];
        let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n > 0 {
            return Some(normalize_program(&String::from_utf8_lossy(&buf[..n as usize])));
        }
        let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n > 0 {
            let p = String::from_utf8_lossy(&buf[..n as usize]).into_owned();
            return p.rsplit('/').next().map(str::to_owned);
        }
        None
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Foreground program of a pane whose direct child is `child_pid`:
/// `None` when the child (the shell) itself is in the foreground.
pub fn foreground_program(master: RawFd, child_pid: i32) -> Option<String> {
    let pg = foreground_pgrp(master)?;
    if pg == child_pid {
        return None;
    }
    process_name(pg)
}
