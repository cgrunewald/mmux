//! One relay per user (bead f58): the app's relay and a headless `mmux relay run` must not
//! both act as this machine's relay (`relay.attach` is last-wins, so two would take the
//! daemons from each other). Whoever starts first holds `<fleet state dir>/relay.lock`
//! (`$XDG_DATA_HOME/mmux/fleet/`, shared by the app and the CLI); the other one stays off
//! and says who holds it.
//!
//! ```text
//!  RelayLock::acquire(path, "mmux relay run")
//!     bind a unix socket at path ─ ok ─► held: a thread answers every connect with "<pid> <who>\n"
//!        │                                     (drop: stop the thread, remove the socket)
//!        └ in use ─► connect ─ answers ─► Err(Held{pid, who})
//!                            └ refused (holder died) ─► stale: remove, bind again
//! ```
//!
//! A listening socket, not a pid file or flock (std's `File::try_lock` is newer than the MSRV):
//! a crashed holder leaves a file nobody listens on, which the next relay replaces.

use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// The lock's name in the fleet state dir.
pub const FILE: &str = "relay.lock";
/// What the app writes as the holder.
pub const APP: &str = "the mmux app";
/// What the headless relay writes as the holder.
pub const HEADLESS: &str = "mmux relay run";
/// How long a holder has to say who it is.
const ASK: Duration = Duration::from_secs(2);
/// Accept poll of the holder's thread (also the longest a drop waits).
const POLL: Duration = Duration::from_millis(50);

/// A held relay lock. Dropping it releases the lock.
#[derive(Debug)]
pub struct RelayLock {
    pub path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The socket's inode: drop removes the file only while it is still ours.
    ino: u64,
}

/// Someone else is the relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub pid: Option<u32>,
    /// [`APP`], [`HEADLESS`] or what the holder said.
    pub who: String,
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pid {
            Some(p) => write!(f, "{} (pid {p}) is already this machine's relay", self.who),
            None => write!(f, "{} is already this machine's relay", self.who),
        }
    }
}

/// Acquiring failed.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("{0}")]
    Held(Held),
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
}

impl RelayLock {
    /// Take the lock at `path` (its dir is created `0700`) as `who`.
    pub fn acquire(path: &Path, who: &str) -> Result<RelayLock, LockError> {
        let io = |e| LockError::Io(path.to_owned(), e);
        if let Some(dir) = path.parent() {
            if !dir.exists() {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true);
                std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
                b.create(dir).map_err(io)?;
            }
        }
        for _ in 0..3 {
            match UnixListener::bind(path) {
                Ok(l) => return Self::serve(path, l, who).map_err(io),
                Err(e) if e.kind() == ErrorKind::AddrInUse => match UnixStream::connect(path) {
                    Ok(s) => return Err(LockError::Held(ask(s))),
                    // nobody listens: a holder that died; take its place
                    Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => {
                        let _ = std::fs::remove_file(path);
                    }
                    Err(e) => return Err(io(e)),
                },
                Err(e) => return Err(io(e)),
            }
        }
        Err(io(std::io::Error::new(ErrorKind::AddrInUse, "another relay keeps taking the lock")))
    }

    fn serve(path: &Path, l: UnixListener, who: &str) -> std::io::Result<RelayLock> {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let ino = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(path)?);
        // non-blocking accept polled with the stop flag: drop never depends on reaching the
        // socket by path (the file may be gone or replaced by then)
        l.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let line = format!("{} {who}\n", std::process::id());
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("mmux-relay-lock".into()).spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match l.accept() {
                    Ok((mut c, _)) => {
                        let _ = c.set_nonblocking(false);
                        let _ = c.set_write_timeout(Some(ASK));
                        let _ = c.write_all(line.as_bytes());
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(POLL),
                    Err(_) => std::thread::sleep(POLL),
                }
            }
        })?;
        Ok(RelayLock { path: path.to_owned(), stop, thread: Some(thread), ino })
    }
}

impl Drop for RelayLock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join(); // ≤ POLL
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| std::os::unix::fs::MetadataExt::ino(&m) == self.ino) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The holder's "<pid> <who>" line.
fn ask(s: UnixStream) -> Held {
    let _ = s.set_read_timeout(Some(ASK));
    let mut line = String::new();
    let _ = BufReader::new(s).read_line(&mut line);
    let line = line.trim();
    let (pid, who) = match line.split_once(' ') {
        Some((p, w)) => (p.parse().ok(), w.trim()),
        None => (line.parse().ok(), ""),
    };
    Held { pid, who: if who.is_empty() { "another relay (not answering)".into() } else { who.to_owned() } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_is_refused_with_the_first_ones_name_freed_on_drop_and_stale_replaced() {
        let dir = tempfile::Builder::new().prefix("mrl").tempdir_in("/tmp").unwrap();
        let p = dir.path().join("fleet").join(FILE);
        let a = RelayLock::acquire(&p, HEADLESS).unwrap();
        match RelayLock::acquire(&p, APP) {
            Err(LockError::Held(h)) => {
                assert_eq!(h, Held { pid: Some(std::process::id()), who: HEADLESS.into() });
                assert_eq!(h.to_string(), format!("mmux relay run (pid {}) is already this machine's relay", std::process::id()));
            }
            r => panic!("{r:?}"),
        }
        drop(a);
        assert!(!p.exists(), "released");
        let b = RelayLock::acquire(&p, APP).unwrap();
        // a holder that died without dropping (socket file left, nobody listening)
        std::mem::forget(b);
        let dead = dir.path().join("dead.sock");
        drop(UnixListener::bind(&dead).unwrap());
        assert!(dead.exists());
        let c = RelayLock::acquire(&dead, HEADLESS).unwrap();
        assert!(matches!(RelayLock::acquire(&dead, APP), Err(LockError::Held(Held { who, .. })) if who == HEADLESS));
        // the dir was wiped and another relay took the path: dropping returns at once, leaves its socket
        std::fs::remove_file(&dead).unwrap();
        let d = RelayLock::acquire(&dead, APP).unwrap();
        let t = std::time::Instant::now();
        drop(c);
        assert!(t.elapsed() < Duration::from_secs(1), "drop hung {:?}", t.elapsed());
        assert!(matches!(RelayLock::acquire(&dead, HEADLESS), Err(LockError::Held(Held { who, .. })) if who == APP), "the new holder's socket stays");
        drop(d);
    }
}
