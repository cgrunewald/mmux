//! Misbehaving hook / `mmux.sh.run` processes (docs/fuzzing.md): a hang, a SIGTERM-ignoring shell, grandchildren,
//! an output flood, invalid UTF-8, a background child holding the pipes. Invariants: `run` returns in bounded
//! time, captured output stays capped, nothing the hook started outlives a timeout or cancel, the next run works.

use std::time::{Duration, Instant};

use mmux_core::hookproc::{run, CancellationToken, Exit, ShellCmd, CAPTURE_MAX, DRAIN, KILL_GRACE};

fn sh(cmd: &str, timeout_ms: Option<u64>) -> ShellCmd {
    ShellCmd { shell: "/bin/sh".into(), cmd: cmd.into(), cwd: std::env::temp_dir(), env: vec![], timeout: timeout_ms.map(Duration::from_millis) }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence
    unsafe { libc::kill(pid, 0) == 0 }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

#[test]
fn a_hang_times_out_and_the_group_dies() {
    rt().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        // the shell, a child and a grandchild, all sleeping
        let cmd = format!("sh -c 'sleep 600 & echo $! >> {p}; sleep 600' & echo $! >> {p}; sleep 600", p = pids.display());
        let t = Instant::now();
        let d = run(sh(&cmd, Some(300)), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Timeout);
        assert!(t.elapsed() < Duration::from_millis(300) + KILL_GRACE + Duration::from_secs(2), "{:?}", t.elapsed());
        tokio::time::sleep(Duration::from_millis(200)).await;
        for p in std::fs::read_to_string(&pids).unwrap_or_default().lines().filter_map(|l| l.trim().parse::<i32>().ok()) {
            assert!(!alive(p), "pid {p} outlived the timeout");
        }
    });
}

#[test]
fn sigterm_is_ignored_then_killed() {
    rt().block_on(async {
        let t = Instant::now();
        let d = run(sh("trap '' TERM; while :; do sleep 1; done", Some(200)), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Timeout);
        let took = t.elapsed();
        assert!(took >= KILL_GRACE && took < KILL_GRACE + Duration::from_secs(3), "{took:?}");
    });
}

#[test]
fn cancel_ends_a_hang() {
    rt().block_on(async {
        let tok = CancellationToken::new();
        let t2 = tok.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            t2.cancel();
        });
        let d = run(sh("sleep 600", None), tok, |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Cancelled);
        assert_eq!(d.exit.code(), -1);
    });
}

#[test]
fn an_output_flood_is_capped_and_ends() {
    rt().block_on(async {
        let mut seen = 0usize;
        let t = Instant::now();
        // ~64 MiB of stdout and stderr, then exit
        let d = run(sh("head -c 33554432 /dev/zero | tr '\\0' x; head -c 33554432 /dev/zero | tr '\\0' y >&2", Some(60_000)), CancellationToken::new(), |_| {}, |_, t| seen += t.len()).await.unwrap();
        assert_eq!(d.exit, Exit::Code(0));
        assert!(d.stdout.len() <= CAPTURE_MAX + 8192, "stdout kept {}", d.stdout.len());
        assert!(d.stderr.len() <= CAPTURE_MAX + 8192, "stderr kept {}", d.stderr.len());
        assert_eq!(seen, 64 << 20, "the callback sees every byte");
        assert!(t.elapsed() < Duration::from_secs(60));
    });
}

#[test]
fn a_flood_that_never_ends_still_times_out() {
    rt().block_on(async {
        let d = run(sh("yes flood", Some(300)), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Timeout);
        assert!(d.stdout.len() <= CAPTURE_MAX + 8192);
    });
}

#[test]
fn invalid_utf8_and_control_bytes_are_text() {
    rt().block_on(async {
        let d = run(sh("printf '\\377\\376ok\\000\\033[2J\\342\\202'; printf '\\254 end' ", Some(5000)), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Code(0));
        assert!(d.stdout.contains("ok") && d.stdout.contains("end"), "{:?}", d.stdout);
    });
}

#[test]
fn a_background_child_holding_the_pipes_does_not_hold_the_run() {
    rt().block_on(async {
        let t = Instant::now();
        let d = run(sh("sleep 30 & echo started", Some(60_000)), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Code(0));
        assert!(t.elapsed() < DRAIN + Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(d.stdout.contains("started"));
    });
}

#[test]
fn exit_codes_and_signals_and_a_missing_shell() {
    rt().block_on(async {
        let d = run(sh("exit 42", None), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Code(42));
        let d = run(sh("kill -SEGV $$", None), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.exit, Exit::Signal(libc::SIGSEGV));
        assert_eq!(d.exit.code(), 128 + libc::SIGSEGV);
        let mut c = sh("true", None);
        c.shell = "/nonexistent/shell".into();
        assert!(run(c, CancellationToken::new(), |_| {}, |_, _| {}).await.is_err());
        // and the next run works
        let d = run(sh("echo fine", None), CancellationToken::new(), |_| {}, |_, _| {}).await.unwrap();
        assert_eq!(d.stdout.trim(), "fine");
    });
}

#[test]
fn many_hooks_at_once() {
    rt().block_on(async {
        let runs = (0..32).map(|i| tokio::spawn(run(sh(&format!("echo {i}; sleep 0.1"), Some(10_000)), CancellationToken::new(), |_| {}, |_, _| {})));
        for (i, r) in runs.enumerate() {
            let d = r.await.unwrap().unwrap();
            assert_eq!(d.stdout.trim(), i.to_string());
        }
    });
}
