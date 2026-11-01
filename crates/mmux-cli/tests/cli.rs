//! L1/R8: the `mmux` binary against the in-process fake daemon over a unix
//! socket (local connector, `$MMUX_SOCKET`). Attach runs on a real PTY.

mod support;

use std::time::Duration;

use mmux_core::conn::fake::FakeDaemon;
use support::{run, Pty};

struct Env {
    _rt: tokio::runtime::Runtime,
    daemon: FakeDaemon,
    dir: tempfile::TempDir,
}

impl Env {
    fn new(config: &str) -> Env {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::default();
        let sock = dir.path().join("mmuxd.sock");
        let d = daemon.clone();
        let _server = rt.block_on(async { d.listen_unix(&sock) }).unwrap();
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        Env { _rt: rt, daemon, dir }
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("MMUX_SOCKET", self.dir.path().join("mmuxd.sock").display().to_string()),
            ("MMUX_CONFIG", self.dir.path().join("config.toml").display().to_string()),
            ("MMUX_BOOTSTRAP", "never".into()),
        ]
    }
}

const T: Duration = Duration::from_secs(10);

#[test]
fn hosts_lists_config() {
    let e = Env::new(
        r#"
[hosts.atlas]
ssh_args = ["-F", "/x"]
[hosts.prod-box]
connect = "corp"
target = "prod-box-17.internal"
[connectors.corp]
kind = "command"
stream = "corp-ssh {target} -- {remote_mmuxd} bridge"
exec = "corp-ssh {target} -- {cmd}"
"#,
    );
    let (code, out, err) = run(&["hosts"], &e.env());
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("atlas            ssh      atlas"), "{out}");
    assert!(out.contains("prod-box         command  prod-box-17.internal via corp"), "{out}");
}

#[test]
fn new_ls_send_attach_detach_reattach() {
    let e = Env::new("");
    let env = e.env();

    // new -d prints host:pane
    let (code, out, err) = run(&["new", "local", "-s", "work", "-d"], &env);
    assert_eq!(code, 0, "{err}");
    let target = out.trim().to_owned();
    assert!(target.starts_with("local:"), "{out}");
    let pane = target.split_once(':').unwrap().1.to_owned();

    let (code, out, _) = run(&["ls", "local"], &env);
    assert_eq!(code, 0);
    assert!(out.contains("local  work  ") && out.contains(&format!("pane local:{pane}")), "{out}");

    // send by pane id and by session name
    let (code, _, err) = run(&["send", &target, "echo hello", "--enter"], &env);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = run(&["send", "-e", "local:work", r"echo second\r"], &env);
    assert_eq!(code, 0, "{err}");
    let hist = || String::from_utf8_lossy(&e.daemon.pane_history(pane.parse().unwrap())).into_owned();
    let t = std::time::Instant::now();
    while !hist().contains("second\r\n") && t.elapsed() < T {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(hist().contains("hello\r\n") && hist().contains("second\r\n"), "{:?}", hist());

    // attach on a pty: snapshot shows earlier output, typing works, C-\ d detaches
    let mut p = Pty::spawn(&["attach", "local:work"], &env);
    p.wait_for("second", 0, T).unwrap();
    let mark = p.len();
    p.write(b"echo typed-live\r");
    p.wait_for("typed-live\r\n$ ", mark, T).unwrap();
    // C-\ C-\ is a literal C-\ (fake shell echoes it), not a detach
    p.write(b"\x1c\x1c");
    std::thread::sleep(Duration::from_millis(200));
    assert!(p.child.try_wait().unwrap().is_none(), "C-\\ C-\\ must not detach");
    p.write(b"\x7f");
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
    p.wait_for(&format!("[mmux: detached from local:{pane}]"), 0, T).unwrap();
    assert!(p.text().contains("\x1b[?1049h") && p.text().contains("\x1b[?1049l"), "alt screen enter/leave");

    // reattach: shows what was typed in the previous attach
    let mut p = Pty::spawn(&["attach", &target], &env);
    p.wait_for("typed-live", 0, T).unwrap();
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
}

#[test]
fn new_attached_runs_command_and_exits_with_pane() {
    let e = Env::new("");
    let mut p = Pty::spawn(&["new", "local", "-s", "cmd", "--", "sh", "-c", "echo from-cmd; read x; echo got-$x"], &e.env());
    p.wait_for("from-cmd", 0, T).unwrap();
    p.write(b"abc\n");
    p.wait_for("got-abc", 0, T).unwrap();
    assert_eq!(p.wait_exit(T).unwrap(), 0);
    p.wait_for("[mmux: pane exited from local:", 0, T).unwrap();
}

#[test]
fn attach_resizes_on_sigwinch() {
    let e = Env::new("");
    let (code, out, _) = run(&["new", "local", "-s", "rs", "-d"], &e.env());
    assert_eq!(code, 0);
    let target = out.trim().to_owned();
    let mut p = Pty::spawn(&["attach", &target], &e.env());
    p.wait_for("$ ", 0, T).unwrap();
    p.resize(132, 43);
    unsafe { libc::kill(p.child.id() as i32, libc::SIGWINCH) };
    // the fake daemon records the size; check via a fresh client's snapshot size
    let pane: mmux_proto::ids::PaneId = target.split_once(':').unwrap().1.parse().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sock = e.dir.path().join("mmuxd.sock");
    let t = std::time::Instant::now();
    loop {
        let size = rt.block_on(async {
            let s = tokio::net::UnixStream::connect(&sock).await.unwrap();
            let hello = mmux_proto::handshake::Hello::new("t", mmux_proto::ids::ClientId::new(), &[]);
            let (c, _) = mmux_core::conn::Client::connect(s, hello, Default::default()).await.unwrap();
            c.call::<mmux_proto::methods::m::PaneSnapshot>(&mmux_proto::methods::PaneRef { pane }).await.unwrap().size
        });
        if (size.cols, size.rows) == (132, 43) {
            break;
        }
        assert!(t.elapsed() < T, "pane never resized: {size:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
}

#[test]
fn host_test_local_ok_and_failures_exit_codes() {
    let e = Env::new(
        r#"
[hosts.broken]
connect = "brk"
[connectors.brk]
kind = "command"
before = ["true"]
exec = "sh -c {cmd}"
stream = "echo 'brk: token expired' >&2; exit 255"
reauth_on = ["exit:255 && stderr~=token expired"]

[hosts.noprep]
connect = "np"
[connectors.np]
kind = "command"
before = [{ run = "echo vpn down >&2; exit 3", name = "VPN check" }]
exec = "sh -c {cmd}"
stream = "cat"
"#,
    );
    let (code, out, err) = run(&["host", "test", "local"], &e.env());
    assert_eq!(code, 0, "{out}\n{err}");
    for want in ["[1/5] config", "[2/5] prepare", "[5/5] stream + handshake", "welcome: proto 1 · mmuxd 0.1.0-fake", "local: all checks passed"] {
        assert!(out.contains(want), "missing {want:?}:\n{out}");
    }

    let (code, out, err) = run(&["host", "test", "broken", "--no-install"], &e.env());
    assert_eq!(code, 6, "{out}\n{err}");
    assert!(out.contains("uname") || out.contains("Darwin") || out.contains("Linux"), "{out}");
    assert!(out.contains("--no-install: would be"), "{out}");
    assert!(out.contains("stderr| brk: token expired") && out.contains("classify → Reauth"), "{out}");

    let (code, out, err) = run(&["host", "test", "noprep"], &e.env());
    assert_eq!(code, 3, "{out}\n{err}");
    assert!(out.contains("stderr| vpn down") && err.contains("FAILED  VPN check"), "{out}\n{err}");

    let (code, out, _) = run(&["host", "test", "nope"], &[("MMUX_CONFIG", "/nonexistent/x.toml".into())]);
    assert_eq!(code, 4, "implicit ssh host 'nope' fails at probe: {out}");
}

/// F9 + F10: a `session_ttl` refresh during `mmux attach` runs an
/// interactive `before` step: the terminal is lent to it in cooked mode
/// (`read` sees Enter as a newline), the attach stdin pump does not steal its
/// keystrokes, and the attach resumes (raw, redrawn, input works) afterwards.
#[test]
fn interactive_reauth_during_attach_gets_the_tty() {
    if std::process::Command::new("nc").arg("-h").output().is_err() {
        eprintln!("skip: no nc");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display().to_string();
    // run 1 = attach's connect (silent); run 2 = the ttl refresh (prompts); later runs silent
    std::fs::write(
        dir.path().join("step.sh"),
        format!(
            "n=$(cat {d}/n 2>/dev/null || echo 0); n=$((n+1)); echo $n > {d}/n\n[ $n = 2 ] || exit 0\nprintf 'OTP: '; read -r x; echo \"$x\" > {d}/otp\n"
        ),
    )
    .unwrap();
    let e = Env::new("");
    let sock = e.dir.path().join("mmuxd.sock").display().to_string();
    std::fs::write(
        e.dir.path().join("config.toml"),
        format!(
            r#"
[hosts.box]
connect = "corp"
[connectors.corp]
kind = "command"
before = [{{ run = "sh {d}/step.sh", interactive = true }}]
stream = "nc -U {sock}"
exec = "echo uname=Linux x86_64; echo version=mmuxd 9.9.9"
session_ttl = "2s"
"#
        ),
    )
    .unwrap();
    let env = e.env();
    let (code, out, err) = run(&["new", "local", "-s", "ttl", "-d"], &env);
    assert_eq!(code, 0, "{err}");
    let pane = out.trim().split_once(':').unwrap().1.to_owned();

    let mut p = Pty::spawn(&["attach", &format!("box:{pane}")], &env);
    p.wait_for("$ ", 0, T).unwrap();
    let mark = p.len();
    p.wait_for("OTP: ", mark, T).unwrap();
    // cooked mode: \r → \n (ICRNL), so `read` completes
    p.write(b"4242\r");
    let otp = dir.path().join("otp");
    let t = std::time::Instant::now();
    while !otp.exists() {
        assert!(t.elapsed() < T, "interactive step never got its line (raw mode or stolen by attach)");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(std::fs::read_to_string(&otp).unwrap().trim(), "4242");
    // the pane never saw the OTP
    let hist = String::from_utf8_lossy(&e.daemon.pane_history(pane.parse().unwrap())).to_string();
    assert!(!hist.contains("4242"), "OTP leaked into the pane: {hist:?}");
    // attach is back: raw + alt screen again, input reaches the pane
    let mark = p.len();
    p.write(b"echo after-otp\r");
    p.wait_for("after-otp\r\n", mark, T).unwrap();
    assert!(p.text()[..].matches("\x1b[?1049h").count() >= 2, "alt screen not re-entered");
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
}

/// Wave 6 CLI: send (pane.write), snapshot (raw/--text), kill pane/session, forget.
#[test]
fn send_snapshot_kill_forget() {
    let e = Env::new("");
    let env = e.env();
    let (code, out, err) = run(&["new", "local", "-s", "ops", "-d"], &env);
    assert_eq!(code, 0, "{err}");
    let target = out.trim().to_owned();
    let (code, _, err) = run(&["send", &target, "echo via-write", "--enter"], &env);
    assert_eq!(code, 0, "{err}");
    let t = std::time::Instant::now();
    loop {
        let (code, out, err) = run(&["snapshot", "local:ops", "--text"], &env);
        assert_eq!(code, 0, "{err}");
        if out.contains("via-write") {
            break;
        }
        assert!(t.elapsed() < T, "{out}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (code, raw, _) = run(&["snapshot", &target], &env);
    assert_eq!(code, 0);
    assert!(raw.contains("via-write"));

    // kill the pane (by id), then a second session by name, then forget
    let (code, out, err) = run(&["kill", &target], &env);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("killed pane local:"), "{out}");
    let (code, _, _) = run(&["new", "local", "-s", "gone", "-d"], &env);
    assert_eq!(code, 0);
    let (code, out, err) = run(&["kill", "local:gone"], &env);
    assert_eq!((code, out.trim()), (0, "killed session local:gone"), "{err}");
    let (code, out, err) = run(&["forget", "local:ops"], &env);
    assert_eq!((code, out.trim()), (0, "forgot session local:ops"), "{err}");
    let (_, ls, _) = run(&["ls", "local"], &env);
    assert!(!ls.contains("ops") && !ls.contains("gone"), "{ls}");
    let (code, _, err) = run(&["forget", "local:nope"], &env);
    assert_eq!(code, 1);
    assert!(err.contains("no session \"nope\""), "{err}");
}
