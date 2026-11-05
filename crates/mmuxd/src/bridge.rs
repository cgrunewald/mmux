//! `mmuxd bridge` (§7, task R1): find the socket, start the daemon on demand
//! (`mmuxd serve --daemonize`), then splice stdin/stdout ⇄ socket until EOF.
//! No protocol logic.

use std::{
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncWriteExt, BufWriter},
    net::UnixStream,
};

/// Poll until `socket` accepts a connection.
pub async fn wait_for_socket(socket: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(socket).await {
            Ok(s) => return Ok(s),
            Err(e) if Instant::now() >= deadline => {
                return Err(io::Error::new(e.kind(), format!("mmuxd socket {} not ready: {e}", socket.display())))
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    }
}

/// Blocking variant for `serve --daemonize` (no runtime yet).
pub fn wait_for_socket_blocking(socket: &Path, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match std::os::unix::net::UnixStream::connect(socket) {
            Ok(_) => return Ok(()),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn self_exe() -> io::Result<PathBuf> {
    crate::handoff::self_path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no executable path"))
}

/// `<self> [daemon]`: the daemon CLI of this binary (R-SINGLE, see [`crate::handoff::daemon_prefix`]).
fn self_cmd() -> io::Result<Command> {
    let exe = self_exe()?;
    let mut c = Command::new(&exe);
    c.args(crate::handoff::daemon_prefix(&exe));
    Ok(c)
}

/// `mmuxd serve --daemonize`: start a detached `mmuxd serve` (new session,
/// stdio → /dev/null, stderr → `<state>/mmuxd.log`) and wait for its socket.
pub fn daemonize(socket: &Path, log: &Path) -> io::Result<()> {
    if std::os::unix::net::UnixStream::connect(socket).is_ok() {
        return Ok(()); // already running
    }
    if let Some(d) = log.parent() {
        crate::paths::ensure_private_dir(d)?;
    }
    let logf = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let mut cmd = self_cmd()?;
    cmd.arg("serve").arg("--socket").arg(socket);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(logf));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    // Child exits early if another daemon won the lock; the socket still appears.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                // lost the lock race? give the winner a moment
                return wait_for_socket_blocking(socket, Duration::from_secs(5));
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("mmuxd did not create {}", socket.display())));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Connect, starting the daemon if needed.
pub async fn connect_or_start(socket: &Path) -> io::Result<UnixStream> {
    if let Ok(s) = UnixStream::connect(socket).await {
        return Ok(s);
    }
    // Start on demand only where a daemon may live: the default runtime dir (created
    // as needed) or a socket dir that still exists. A reconnecting client re-runs
    // `bridge --socket <tmp>/d.sock` after a test/demo removed <tmp>: don't
    // re-create it and run a daemon there forever.
    let parent_gone = socket.parent().is_some_and(|d| !d.as_os_str().is_empty() && !d.exists());
    if parent_gone && socket != crate::paths::runtime_dir().join(crate::paths::SOCKET_NAME) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{}: its directory is gone; not starting a daemon there", socket.display()),
        ));
    }
    let status = self_cmd()?
        .arg("serve")
        .arg("--daemonize")
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()?;
    if !status.success() {
        tracing::warn!("mmuxd serve --daemonize exited with {status}");
    }
    wait_for_socket(socket, Duration::from_secs(10)).await
}

/// Splice stdin/stdout ⇄ `socket` until the daemon side closes.
pub async fn run(socket: &Path) -> io::Result<()> {
    let stream = connect_or_start(socket).await?;
    let (mut sr, mut sw) = stream.into_split();
    let up = async move {
        let mut stdin = tokio::io::stdin();
        let _ = tokio::io::copy(&mut stdin, &mut sw).await;
        let _ = sw.shutdown().await;
        // keep the future pending: the bridge ends when the daemon closes
        std::future::pending::<()>().await
    };
    let down = async move {
        let mut stdout = BufWriter::with_capacity(64 * 1024, tokio::io::stdout());
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            use tokio::io::AsyncReadExt;
            let n = match sr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if stdout.write_all(&buf[..n]).await.is_err() {
                break;
            }
            if stdout.flush().await.is_err() {
                break;
            }
        }
        let _ = stdout.flush().await;
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
    Ok(())
}
