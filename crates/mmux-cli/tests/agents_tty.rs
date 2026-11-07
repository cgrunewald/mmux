//! Agent reports with no mmuxd to tell (docs/agents.md §4 items 2–3): at the other
//! end of `ssh`, `mmux agents report` and the dependency-free `--tty` hook commands
//! write OSC 7501 to the agent's terminal, which ssh carries to the mmux pane.
//!
//! Each case runs under a real pty (the test reads the master side) and checks
//! the exact bytes: plain, tmux DCS passthrough (`$TMUX`), screen DCS (`$STY`),
//! and with no controlling terminal (how Claude Code runs hooks), where the
//! ancestor's tty is used.

use std::{
    io::Read,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");

/// Runs `argv` on a fresh pty (its controlling terminal unless `detach`: then a
/// child in its own session with no controlling terminal, whose parent keeps the
/// pty) with `env` (on top of a minimal one); returns what reached the pty.
fn on_pty(argv: &[&str], env: &[(&str, &str)], detach: bool, stdin: &str) -> Vec<u8> {
    let ws = nix::pty::Winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
    let p = nix::pty::openpty(Some(&ws), None).expect("openpty");
    let slave = p.slave.into_raw_fd();
    let mut cmd = if detach {
        // python parent on the pty; the program in a new session (no ctty), like a hook of Claude Code
        let mut c = Command::new("python3");
        c.arg("-I").arg("-c").arg("import os, sys\npid = os.fork()\nif pid == 0:\n    os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])\nos.waitpid(pid, 0)").args(argv);
        c
    } else {
        let mut c = Command::new(argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.env_clear().env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin").env("HOME", std::env::temp_dir());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let stdin_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(stdin_file.path(), stdin).unwrap();
    unsafe {
        cmd.stdin(std::fs::File::open(stdin_file.path()).unwrap()).stdout(Stdio::from_raw_fd(libc::dup(slave))).stderr(Stdio::from_raw_fd(slave));
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(1, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn");
    let mut master = std::fs::File::from(p.master);
    // non-blocking reads until the child is gone and the pty is drained
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let mut out = Vec::new();
    let t0 = Instant::now();
    let mut buf = [0u8; 4096];
    let mut exited = None;
    loop {
        match master.read(&mut buf) {
            Ok(n) if n > 0 => out.extend_from_slice(&buf[..n]),
            _ => {
                if exited.is_none() {
                    if let Ok(Some(_)) = child.try_wait() {
                        exited = Some(Instant::now());
                    }
                }
                if exited.is_some_and(|e| e.elapsed() > Duration::from_millis(200)) || t0.elapsed() > Duration::from_secs(10) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    out
}

const OSC_BLOCKED: &[u8] = b"\x1b]7501;state=blocked:app=claude\x07";

fn has(hay: &[u8], needle: &[u8]) -> bool { hay.windows(needle.len()).any(|w| w == needle) }

#[test]
fn report_without_a_pane_writes_osc_to_the_terminal() {
    let r = |env: &[(&str, &str)], detach: bool| on_pty(&[MMUX, "agents", "report", "--from", "claude", "--state", "blocked"], env, detach, "");
    let out = r(&[], false);
    assert!(has(&out, OSC_BLOCKED), "plain: {:?}", String::from_utf8_lossy(&out));
    // tmux: DCS passthrough, every ESC inside doubled
    let out = r(&[("TMUX", "/tmp/tmux-1/default,1,0")], false);
    assert!(has(&out, b"\x1bPtmux;\x1b\x1b]7501;state=blocked:app=claude\x07\x1b\\"), "tmux: {:?}", String::from_utf8_lossy(&out));
    // GNU screen: DCS
    let out = r(&[("STY", "1.pts-0.box")], false);
    assert!(has(&out, b"\x1bP\x1b]7501;state=blocked:app=claude\x07\x1b\\"), "screen: {:?}", String::from_utf8_lossy(&out));
    // no controlling terminal (Claude Code's hooks): the parent's tty
    let out = r(&[], true);
    assert!(has(&out, OSC_BLOCKED), "no ctty: {:?}", String::from_utf8_lossy(&out));
    // a pane id whose daemon is not there (stale $MMUX_PANE through ssh): the terminal too
    let out = r(&[("MMUX_PANE", "0190f0a0-0000-7000-8000-000000000001"), ("MMUXD_SOCKET", "/nonexistent/d.sock")], false);
    assert!(has(&out, OSC_BLOCKED), "no daemon: {:?}", String::from_utf8_lossy(&out));
    // opt-out
    let out = r(&[("MMUX_AGENTS_TTY", "0")], false);
    assert!(!has(&out, b"7501"), "MMUX_AGENTS_TTY=0: {:?}", String::from_utf8_lossy(&out));
    // hook JSON on stdin: SessionEnd → ended=1
    let out = on_pty(&[MMUX, "agents", "report", "--from", "claude"], &[], false, r#"{"hook_event_name":"SessionEnd","reason":"exit"}"#);
    assert!(has(&out, b"\x1b]7501;state=idle:app=claude:ended=1\x07"), "SessionEnd: {:?}", String::from_utf8_lossy(&out));
}

/// `hooks install claude --tty`: every event's command is plain `sh` (no mmux in
/// it) and prints its state's OSC to the terminal, with or without a controlling one.
#[test]
fn tty_hook_commands_print_their_state_without_mmux() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude");
    let o = Command::new(MMUX).args(["agents", "hooks", "install", "claude", "--tty"]).env("HOME", dir.path()).env("CLAUDE_CONFIG_DIR", &cfg).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(cfg.join("settings.json")).unwrap()).unwrap();
    let cmd = |ev: &str, i: usize| v["hooks"][ev][i]["hooks"][0]["command"].as_str().unwrap().to_string();
    for (ev, i, want) in [
        ("UserPromptSubmit", 0, "state=working:app=claude\x07"),
        ("PermissionRequest", 0, "state=blocked:app=claude\x07"),
        ("Notification", 0, "state=blocked:app=claude\x07"),
        ("Notification", 1, "state=idle:app=claude\x07"),
        ("Stop", 0, "state=done:app=claude\x07"),
        ("SessionEnd", 0, "state=idle:app=claude:ended=1\x07"),
    ] {
        let c = cmd(ev, i);
        assert!(!c.contains(MMUX) && !c.contains("agents report"), "{ev}: {c}");
        for detach in [false, true] {
            let out = on_pty(&["/bin/sh", "-c", &c], &[], detach, "{}");
            let want = [b"\x1b]7501;".as_slice(), want.as_bytes()].concat();
            assert!(has(&out, &want), "{ev}[{i}] detach={detach}: {:?}", String::from_utf8_lossy(&out));
        }
    }
    assert_eq!(v["hooks"]["Notification"][0]["matcher"], "permission_prompt|elicitation_dialog|elicitation_url_dialog");
    assert_eq!(v["hooks"]["Notification"][1]["matcher"], "idle_prompt");
    let out = on_pty(&["/bin/sh", "-c", &cmd("Stop", 0)], &[("TMUX", "x")], false, "");
    assert!(has(&out, b"\x1bPtmux;\x1b\x1b]7501;state=done:app=claude\x07\x1b\\"), "tmux: {:?}", String::from_utf8_lossy(&out));
    // switching kinds replaces ours, keeps nothing twice
    let o = Command::new(MMUX).args(["agents", "hooks", "install", "claude"]).env("HOME", dir.path()).env("CLAUDE_CONFIG_DIR", &cfg).output().unwrap();
    assert!(o.status.success());
    let text = std::fs::read_to_string(cfg.join("settings.json")).unwrap();
    assert!(!text.contains("#mmux-agents") && text.matches("agents report --from claude").count() == 10, "{text}");
    let st = Command::new(MMUX).args(["agents", "hooks", "uninstall", "claude"]).env("HOME", dir.path()).env("CLAUDE_CONFIG_DIR", &cfg).output().unwrap();
    assert!(st.status.success());
    let left = std::fs::read_to_string(cfg.join("settings.json")).unwrap_or_default();
    assert!(!left.contains("#mmux-agents") && !left.contains("agents report"), "uninstall removes both kinds: {left}");
    assert!(Path::new(&cfg).exists());
}

/// A BusyBox remote (Alpine): its `ps` has no `-p` (nor `-o tty=` per pid), so the hook
/// without a controlling terminal finds its ancestor's tty in `/proc/<pid>/fd` and walks
/// the ppid in `/proc/<pid>/stat`. A `ps` that fails like BusyBox's is first on PATH.
/// (No `/proc` here: macOS keeps `ps`; agents-real.sh runs it on a real Alpine over ssh.)
#[test]
fn tty_hooks_find_the_terminal_without_ps_p() {
    if !Path::new("/proc/self/stat").exists() {
        eprintln!("no /proc on this OS: the ps path is the one tested above");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let ps = bin.join("ps");
    std::fs::write(&ps, "#!/bin/sh\necho 'ps: unrecognized option: p' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&ps, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let cfg = dir.path().join("claude");
    let o = Command::new(MMUX).args(["agents", "hooks", "install", "claude", "--tty"]).env("HOME", dir.path()).env("CLAUDE_CONFIG_DIR", &cfg).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(cfg.join("settings.json")).unwrap()).unwrap();
    let c = v["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].as_str().unwrap().to_string();
    let out = on_pty(&["/bin/sh", "-c", &c], &[("PATH", &path)], true, "{}");
    assert!(has(&out, OSC_BLOCKED), "--tty hook, BusyBox ps: {:?}", String::from_utf8_lossy(&out));
    let out = on_pty(&[MMUX, "agents", "report", "--from", "claude", "--state", "blocked"], &[("PATH", &path)], true, "");
    assert!(has(&out, OSC_BLOCKED), "mmux agents report, BusyBox ps: {:?}", String::from_utf8_lossy(&out));
}
