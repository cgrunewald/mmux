//! D1: PTY spawn (§5) — exit code, resize, ^C, EIO/EOF, IXON off, env/cwd, fd hygiene.

use std::{
    ffi::OsString,
    os::fd::{AsRawFd, RawFd},
    path::PathBuf,
    time::{Duration, Instant},
};

use mmuxd::pty::{self, ReadResult, SpawnSpec};

fn spec(argv: &[&str]) -> SpawnSpec {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    env.push(("TERM".into(), "xterm-256color".into()));
    SpawnSpec { argv: argv.iter().map(|s| s.to_string()).collect(), arg0: None, cwd: PathBuf::from("/"), env, cols: 80, rows: 24 }
}

fn poll_in(fd: RawFd, ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, ms) > 0 }
}

/// Read until `pred(output)` or EOF/timeout. Returns (output, saw_eof).
fn read_until(fd: RawFd, timeout: Duration, pred: impl Fn(&str) -> bool) -> (String, bool) {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if pred(&String::from_utf8_lossy(&out)) {
            return (String::from_utf8_lossy(&out).into_owned(), false);
        }
        if !poll_in(fd, 50) {
            continue;
        }
        match pty::read_master(fd, &mut buf).unwrap() {
            ReadResult::Data(n) => out.extend_from_slice(&buf[..n]),
            ReadResult::WouldBlock => {}
            ReadResult::Eof => return (String::from_utf8_lossy(&out).into_owned(), true),
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), false)
}

fn wait(pid: i32) -> mmux_proto::model::ExitStatus {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = pty::try_wait(pid) {
            return s;
        }
        assert!(Instant::now() < end, "child {pid} did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn exit_code_is_reported() {
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "echo bye; exit 7"])).unwrap();
    let (out, _) = read_until(c.master.as_raw_fd(), Duration::from_secs(5), |o| o.contains("bye"));
    assert!(out.contains("bye"));
    assert_eq!(wait(c.pid).code, Some(7));
}

#[test]
fn eio_or_eof_after_child_exits() {
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "echo done"])).unwrap();
    let (out, eof) = read_until(c.master.as_raw_fd(), Duration::from_secs(5), |_| false);
    assert!(out.contains("done"), "{out:?}");
    assert!(eof, "master read must report EOF (EIO on Linux) once the child is gone");
    assert_eq!(wait(c.pid).code, Some(0));
}

#[test]
fn resize_reaches_stty_size() {
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "stty size; read x; stty size; sleep 0.2"])).unwrap();
    let fd = c.master.as_raw_fd();
    let (out, _) = read_until(fd, Duration::from_secs(5), |o| o.contains("24 80"));
    assert!(out.contains("24 80"), "{out:?}");
    pty::set_winsize(fd, 132, 50).unwrap();
    pty::write_master(fd, b"\n").unwrap();
    let (out, _) = read_until(fd, Duration::from_secs(5), |o| o.contains("50 132"));
    assert!(out.contains("50 132"), "{out:?}");
    wait(c.pid);
}

#[test]
fn ctrl_c_sends_sigint_to_foreground() {
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "echo ready; exec sleep 30"])).unwrap();
    let fd = c.master.as_raw_fd();
    read_until(fd, Duration::from_secs(5), |o| o.contains("ready"));
    std::thread::sleep(Duration::from_millis(100));
    pty::write_master(fd, b"\x03").unwrap();
    // drain the echoed ^C so the line discipline never blocks on output
    read_until(fd, Duration::from_millis(300), |o| o.contains("^C"));
    let st = wait(c.pid);
    assert_eq!(st.signal, Some(libc::SIGINT), "{st:?}");
}

#[test]
fn ixon_is_off() {
    // termios flag
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "stty -a"])).unwrap();
    let (out, _) = read_until(c.master.as_raw_fd(), Duration::from_secs(5), |_| false);
    assert!(out.contains("-ixon"), "{out}");
    wait(c.pid);
    // behaviour: ^S reaches the program and output keeps flowing
    let c = pty::spawn(&spec(&["/bin/cat"])).unwrap();
    let fd = c.master.as_raw_fd();
    std::thread::sleep(Duration::from_millis(100));
    pty::write_master(fd, b"\x13flowing\n").unwrap();
    let (out, _) = read_until(fd, Duration::from_secs(5), |o| o.matches("flowing").count() >= 2);
    assert!(out.matches("flowing").count() >= 2, "output froze after ^S: {out:?}");
    pty::signal(c.pid, libc::SIGKILL).unwrap();
    wait(c.pid);
}

#[test]
fn env_cwd_and_no_leaked_fds() {
    let mut s = spec(&["/bin/sh", "-c", ""]);
    let (probe_m, _probe_s) = pty::open_pty(10, 10).unwrap(); // a daemon fd that must not leak
    let leaked = probe_m.as_raw_fd();
    s.argv[2] = format!("echo T=$TERM; echo C=$(pwd); [ -e /dev/fd/{leaked} ] && echo LEAK || echo NOLEAK; tty");
    s.cwd = PathBuf::from("/tmp");
    let c = pty::spawn(&s).unwrap();
    let (out, _) = read_until(c.master.as_raw_fd(), Duration::from_secs(5), |o| o.contains("/dev/"));
    assert!(out.contains("T=xterm-256color"), "{out}");
    assert!(out.contains("C=/tmp") || out.contains("C=/private/tmp"), "{out}");
    assert!(out.contains("NOLEAK"), "{out}");
    assert!(out.contains("/dev/pts/") || out.contains("/dev/ttys"), "controlling tty: {out}");
    wait(c.pid);
}

#[test]
fn foreground_program_detection() {
    let c = pty::spawn(&spec(&["/bin/sh", "-c", "sleep 2; echo x"])).unwrap();
    let fd = c.master.as_raw_fd();
    // sh is the session leader; `sleep` runs in sh's process group (no job control),
    // so the foreground group is the shell itself.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(pty::foreground_pgrp(fd), Some(c.pid));
    assert_eq!(pty::foreground_program(fd, c.pid), None);
    assert!(pty::process_name(c.pid).is_some());
    pty::signal(c.pid, libc::SIGKILL).unwrap();
    wait(c.pid);
}

/// K5: setproctitle-style process names map to the program.
#[test]
fn program_names_are_normalized() {
    use mmuxd::pty::normalize_program as n;
    assert_eq!(n("tmux: client"), "tmux");
    assert_eq!(n("tmux: server"), "tmux");
    assert_eq!(n("sshd: dev@pts/0"), "sshd");
    assert_eq!(n("herdr\n"), "herdr");
    assert_eq!(n("zellij"), "zellij");
    assert_eq!(n("Web Content: x"), "Web Content: x");
}
