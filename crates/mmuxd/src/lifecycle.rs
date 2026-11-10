//! `mmuxd upgrade` and `mmuxd forget` (§15).
//!
//! upgrade, default (H1): SIGUSR2 → the daemon re-execs the installed binary
//! keeping its pid, PTYs and screens ([`crate::handoff`]); verified by the old
//! connection closing and a new handshake whose `started_at` changed.
//! Fallback / `--restart`: warn about live panes (v1 restarts their processes; screens,
//! cwd and layout come back from the journal), then restart through the
//! service manager running the daemon (`systemctl --user restart
//! mmuxd.service`, `launchctl kickstart -k gui/<uid>/dev.mmux.mmuxd`), or
//! SIGTERM the pid in `<socket>.pid` and `serve --daemonize` again.

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use mmux_proto::{
    ids::SessionId,
    methods::{m, Empty},
    model::Session,
    value::to_value,
};
use serde::Serialize;

use crate::{bridge, daemon, journal::Journal, paths, testclient::TestClient};

pub const SYSTEMD_UNIT: &str = "mmuxd.service";
pub const LAUNCHD_LABEL: &str = "dev.mmux.mmuxd";

fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime") }

/// Sessions of the running daemon on `socket`, or None if none answers.
async fn live_sessions(socket: &Path) -> Option<(TestClient, Vec<Session>)> {
    let mut c = tokio::time::timeout(Duration::from_secs(2), TestClient::connect(socket)).await.ok()?.ok()?;
    tokio::time::timeout(Duration::from_secs(5), c.hello()).await.ok()?.ok()?;
    let r = tokio::time::timeout(Duration::from_secs(5), c.call::<m::SessionList>(&Empty {})).await.ok()?.ok()?.ok()?;
    Some((c, r.sessions))
}

fn quiet(cmd: &mut Command) -> bool { cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) }

fn read_pid(socket: &Path) -> Option<i32> { std::fs::read_to_string(socket.with_extension("pid")).ok()?.trim().parse().ok() }

fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }

enum Manager {
    Systemd,
    Launchd,
}

fn service_manager(socket: &Path) -> Option<Manager> {
    // Services run the default socket only.
    if socket != paths::default_socket() {
        return None;
    }
    if quiet(Command::new("systemctl").args(["--user", "is-active", "--quiet", SYSTEMD_UNIT])) {
        return Some(Manager::Systemd);
    }
    if cfg!(target_os = "macos") {
        let uid = unsafe { libc::getuid() };
        if quiet(Command::new("launchctl").args(["print", &format!("gui/{uid}/{LAUNCHD_LABEL}")])) {
            return Some(Manager::Launchd);
        }
    }
    None
}

/// H1: ask the daemon (pid) to re-exec; Ok((panes kept, new version)).
async fn handoff(socket: &Path, pid: i32, mut old: TestClient, panes: usize) -> Result<(usize, String), String> {
    let before = old.call::<m::HostInfo>(&Empty {}).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    if unsafe { libc::kill(pid, libc::SIGUSR2) } != 0 {
        return Err(format!("signal pid {pid}: {}", std::io::Error::last_os_error()));
    }
    // exec closes every connection of the old image
    let closed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if old.recv().await.is_err() {
                break;
            }
        }
    })
    .await;
    if closed.is_err() {
        return Err("daemon did not re-exec within 20 s (handoff failed; see its log)".into());
    }
    let t = Instant::now();
    loop {
        if let Ok(Ok(mut c)) = tokio::time::timeout(Duration::from_secs(2), TestClient::connect(socket)).await {
            if let Ok(Ok(w)) = tokio::time::timeout(Duration::from_secs(5), c.hello()).await {
                if let Ok(Ok(Ok(info))) = tokio::time::timeout(Duration::from_secs(5), c.call::<m::HostInfo>(&Empty {})).await {
                    if info.started_at != before.started_at {
                        if read_pid(socket) != Some(pid) {
                            return Err("daemon pid changed during handoff".into());
                        }
                        let kept: usize = match c.call::<m::SessionList>(&Empty {}).await {
                            Ok(Ok(r)) => r.sessions.iter().map(|s| s.panes.len()).sum(),
                            _ => panes,
                        };
                        return Ok((kept, w.daemon_version));
                    }
                }
            }
        }
        if t.elapsed() > Duration::from_secs(20) {
            return Err("new image did not answer after the handoff".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Only the re-exec handoff (same pid, live panes kept), never a restart:
/// `quic-provision` uses it to move an older running daemon onto the
/// installed binary so it re-reads daemon.toml. Err = nothing was changed
/// (no daemon, or the handoff failed and the old image carries on).
pub async fn handoff_only(socket: &Path) -> Result<String, String> {
    let pid = read_pid(socket).filter(|p| alive(*p)).ok_or("no running daemon")?;
    let (c, sessions) = live_sessions(socket).await.ok_or("the daemon does not answer")?;
    let panes: usize = sessions.iter().map(|s| s.panes.len()).sum();
    let (kept, version) = handoff(socket, pid, c, panes).await?;
    Ok(format!("re-exec handoff (pid {pid} kept, {kept} live pane(s) kept), now {version}"))
}

pub fn upgrade(socket: &Path, wait: bool, try_handoff: bool) -> i32 {
    let rt = rt();
    let mut live = rt.block_on(live_sessions(socket));
    let pid = read_pid(socket).filter(|p| alive(*p));
    if try_handoff {
        if let (Some(p), Some((c, sessions))) = (pid, live.take()) {
            let panes: usize = sessions.iter().map(|s| s.panes.len()).sum();
            match rt.block_on(handoff(socket, p, c, panes)) {
                Ok((kept, version)) => {
                    println!("mmuxd upgrade: re-exec handoff (pid {p} kept, {kept} live pane(s) kept), now {version}");
                    return 0;
                }
                Err(e) => {
                    eprintln!("mmuxd upgrade: handoff failed: {e}; restarting instead");
                    live = rt.block_on(live_sessions(socket));
                }
            }
        }
    }
    let pid = read_pid(socket).filter(|p| alive(*p));
    if let Some((_, sessions)) = &live {
        let panes: usize = sessions.iter().map(|s| s.panes.len()).sum();
        if panes > 0 {
            eprintln!(
                "mmuxd upgrade: warning: {panes} live pane(s) in {} session(s) will be restarted; screens, cwd and layout are restored, running commands are not re-run",
                sessions.len()
            );
        }
    }
    let old_pid = pid;
    let how = match service_manager(socket) {
        Some(Manager::Systemd) => {
            if !quiet(Command::new("systemctl").args(["--user", "restart", SYSTEMD_UNIT])) {
                eprintln!("mmuxd upgrade: systemctl --user restart {SYSTEMD_UNIT} failed");
                return 1;
            }
            "systemd"
        }
        Some(Manager::Launchd) => {
            let uid = unsafe { libc::getuid() };
            if !quiet(Command::new("launchctl").args(["kickstart", "-k", &format!("gui/{uid}/{LAUNCHD_LABEL}")])) {
                eprintln!("mmuxd upgrade: launchctl kickstart failed");
                return 1;
            }
            "launchd"
        }
        None => {
            let Some(pid) = pid else {
                if live.is_none() {
                    println!("mmuxd upgrade: no daemon running on {}; the next connection starts the new binary", socket.display());
                    return 0;
                }
                eprintln!("mmuxd upgrade: daemon answers but {} is missing", socket.with_extension("pid").display());
                return 1;
            };
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let t = Instant::now();
            while alive(pid) && t.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if alive(pid) {
                eprintln!("mmuxd upgrade: pid {pid} did not exit after SIGTERM");
                return 1;
            }
            // The lock is released with the process; start the new binary.
            if let Err(e) = bridge::daemonize(socket, &paths::state_dir().join("mmuxd.log")) {
                eprintln!("mmuxd upgrade: start: {e}");
                return 1;
            }
            "restart"
        }
    };
    if wait {
        let t = Instant::now();
        loop {
            let new_pid = read_pid(socket).filter(|p| alive(*p));
            if new_pid.is_some() && new_pid != old_pid && bridge::wait_for_socket_blocking(socket, Duration::from_millis(200)).is_ok() {
                break;
            }
            if t.elapsed() > Duration::from_secs(20) {
                eprintln!("mmuxd upgrade: new daemon did not come up on {}", socket.display());
                return 1;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    println!("mmuxd upgrade: restarted ({how}), now {}", crate::VERSION);
    0
}

fn resolve(sessions: impl IntoIterator<Item = Session>, key: &str) -> Result<SessionId, String> {
    let all: Vec<Session> = sessions.into_iter().collect();
    if let Some(s) = all.iter().find(|s| s.id.to_string() == key) {
        return Ok(s.id);
    }
    let m: Vec<_> = all.iter().filter(|s| s.name == key).collect();
    match m.len() {
        1 => Ok(m[0].id),
        0 => Err(format!("no session {key:?}")),
        n => Err(format!("{n} sessions are named {key:?}; use the id")),
    }
}

#[derive(Serialize)]
struct ForgetParams {
    session: SessionId,
}

pub fn forget(socket: &Path, key: &str) -> i32 {
    let r: Result<String, String> = rt().block_on(async {
        if let Some((mut c, sessions)) = live_sessions(socket).await {
            let id = resolve(sessions, key)?;
            let p = to_value(&ForgetParams { session: id }).map_err(|e| e.to_string())?;
            match c.call_raw("session.forget", p).await {
                Ok(Ok(_)) => Ok(format!("forgot session {id} (daemon)")),
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            }
        } else {
            // Don't edit the journal under a daemon that holds the lock.
            let lock_path = socket.with_extension("lock");
            let _lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
                Ok(f) => {
                    use std::os::fd::AsRawFd;
                    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                        return Err("a daemon holds the lock but does not answer; retry".into());
                    }
                    Some(f)
                }
                Err(_) => None,
            };
            let dir = paths::state_dir();
            let (j, st) = Journal::open(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let id = resolve(st.sessions.values().map(|r| r.session.clone()), key)?;
            let n = daemon::forget_offline(&dir, id, Some(&j));
            Ok(format!("forgot session {id} ({n} pane(s), offline)"))
        }
    });
    match r {
        Ok(m) => {
            println!("{m}");
            0
        }
        Err(e) => {
            eprintln!("mmuxd forget: {e}");
            1
        }
    }
}
