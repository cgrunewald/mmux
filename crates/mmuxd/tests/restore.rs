//! Y1/Y5/Y6/Y7 + lifecycle: journal crash safety, restart restore (kill -9),
//! program restore, privacy, `mmuxd forget`, `mmuxd upgrade`, service takeover.

mod common;

use std::{path::Path, time::Duration};

use common::*;
use mmux_proto::{
    ids::{PaneId, SessionId},
    methods::{m, Empty, PaneRef, PaneSpawnParams, PaneSpawnResult, SessionCreateParams},
    model::{PaneKind, Size},
    value::{from_params, to_value},
    Value,
};
use mmuxd::{
    journal::{Journal, Rec, SessionRec},
    testclient::TestClient,
};

fn shell() -> String {
    for s in ["/bin/zsh", "/usr/bin/zsh", "/bin/bash"] {
        if Path::new(s).exists() {
            return s.into();
        }
    }
    "/bin/sh".into()
}

async fn spawn_shell(c: &mut TestClient, s: SessionId, env: &[(&str, &str)], private: bool) -> PaneSpawnResult {
    let p = PaneSpawnParams {
        session: s,
        kind: PaneKind::Shell,
        argv: Some(vec![shell()]),
        cwd: None,
        env: Some(env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
        size: Size { cols: 100, rows: 30 },
        private,
    };
    let v = to_value(&p).unwrap();
    let r: PaneSpawnResult = from_params(&c.call_raw("pane.spawn", v).await.unwrap().unwrap()).unwrap();
    c.credit(r.channel, c.window).await.unwrap();
    r
}

async fn screen(c: &mut TestClient, pane: PaneId) -> String {
    let s = c.ok::<m::PaneSnapshot>(&PaneRef { pane }).await;
    String::from_utf8_lossy(&s.bytes).into_owned()
}

async fn wait_screen(c: &mut TestClient, pane: PaneId, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..150 {
        last = screen(c, pane).await;
        if last.contains(needle) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{needle:?} not on screen of {pane}:\n{last}");
}

async fn raw_ok(c: &mut TestClient, method: &str, kv: Vec<(&str, Value)>) -> Value {
    let v = Value::Map(kv.into_iter().map(|(k, v)| (k.into(), v)).collect());
    c.call_raw(method, v).await.unwrap().unwrap_or_else(|e| panic!("{method}: {e}"))
}

fn sid(s: SessionId) -> Value { s.to_string().into() }
fn pid_v(p: PaneId) -> Value { p.to_string().into() }

/// Y1: a writer process killed with SIGKILL mid-stream loses nothing it
/// wrote; recovery yields a contiguous prefix; a torn tail is discarded.
#[test]
fn journal_survives_kill_9_mid_write() {
    if let Ok(dir) = std::env::var("MMUX_JOURNAL_WRITER") {
        let (j, _) = Journal::open(Path::new(&dir)).unwrap();
        for i in 0u64.. {
            let mut s = SessionRec::default();
            s.session.id = SessionId::new();
            s.session.name = format!("s{i}");
            s.session.cwd = "x".repeat(200);
            j.append(Rec::Session(s));
            if i % 64 == 0 {
                let _ = j.sync();
            }
        }
        unreachable!();
    }
    let d = tmpdir();
    let dir = d.path().join("state");
    for round in 0..3 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "journal_survives_kill_9_mid_write", "--nocapture", "--test-threads=1"])
            .env("MMUX_JOURNAL_WRITER", &dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(400 + 150 * round));
        unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
        let _ = child.wait();
        // a torn last line on top (a write cut short by power loss)
        if round == 1 {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(dir.join("journal.log")).unwrap();
            f.write_all(br#"{"t":"session","v":{"session":{"name":"TORN"#).unwrap();
        }
        let (_j, st) = Journal::open(&dir).unwrap();
        let mut idx: Vec<u64> = st.sessions.values().map(|s| s.session.name[1..].parse().unwrap()).collect();
        idx.sort_unstable();
        assert!(idx.len() > 10, "round {round}: writer made progress ({})", idx.len());
        // each writer run starts again at s0, names repeat across rounds: the
        // set must still be exactly 0..n
        idx.dedup();
        assert_eq!(idx, (0..idx.len() as u64).collect::<Vec<_>>(), "round {round}: contiguous prefix");
        eprintln!("round {round}: recovered s0..s{}", idx.len() - 1);
    }
}

/// Y5/Y6/Y7 end-to-end through the real binary: two sessions with shells,
/// output, a running `sleep 100`, kill -9 the daemon, start again.
#[tokio::test(flavor = "multi_thread")]
async fn restart_after_kill_9_restores_sessions() {
    let h = Home::new();
    std::fs::create_dir_all(h.root.join("config/mmux")).unwrap();
    std::fs::write(h.root.join("config/mmux/daemon.toml"), "[restore.programs]\ncat = \"echo RESUMED-CAT\"\n").unwrap();
    let work = h.root.join("work");
    std::fs::create_dir_all(work.join("sub dir")).unwrap();
    let work_s = work.to_string_lossy().into_owned();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid1 = h.wait_new_pid(None).await;
    let mut c = h.client().await;

    let s1 = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "one".into(), worktree: None, cwd: Some(work_s.clone()) }).await.id;
    let s2 = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "two".into(), worktree: None, cwd: Some(work_s.clone()) }).await.id;
    let s3 = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "nosave".into(), worktree: None, cwd: Some(work_s.clone()) }).await.id;
    raw_ok(&mut c, "session.set_restore", vec![("session", sid(s3)), ("scrollback", false.into())]).await;

    let a = spawn_shell(&mut c, s1, &[("GITHUB_TOKEN", "ghp_SECRETVALUE"), ("MMUX_TEST_KEEP", "kept")], false).await;
    let b = spawn_shell(&mut c, s2, &[], false).await;
    let cat = spawn_shell(&mut c, s2, &[], false).await;
    let p = spawn_shell(&mut c, s1, &[], true).await;
    let e = spawn_shell(&mut c, s3, &[], false).await;
    for (r, cmd) in [
        (&a, "cd 'sub dir' && echo HELLO-$((40+2))-A\r"),
        (&b, "echo HELLO-B; sleep 100\r"),
        (&cat, "cat\r"),
        (&p, "echo PRIVATE-$((1+1))\r"),
        (&e, "echo NOSAVE-$((2+3))\r"),
    ] {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.input(r.channel, cmd.as_bytes()).await.unwrap();
    }
    wait_screen(&mut c, a.pane.id, "HELLO-42-A").await;
    wait_screen(&mut c, b.pane.id, "HELLO-B").await;
    wait_screen(&mut c, p.pane.id, "PRIVATE-2").await;
    wait_screen(&mut c, e.pane.id, "NOSAVE-5").await;
    // screens are written after 2 s idle
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let panes = h.state().join("panes");
    assert!(panes.join(format!("{}.vt", a.pane.id)).exists());
    assert!(!panes.join(format!("{}.vt", p.pane.id)).exists(), "private pane never written");
    assert!(!panes.join(format!("{}.vt", e.pane.id)).exists(), "scrollback opt-out session never written");
    use std::os::unix::fs::PermissionsExt;
    for f in [h.state().join("journal.log"), h.state().join("state.snap"), panes.join(format!("{}.vt", a.pane.id))] {
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{}", f.display());
    }
    assert_eq!(std::fs::metadata(h.state()).unwrap().permissions().mode() & 0o777, 0o700);
    drop(c);

    unsafe { libc::kill(pid1, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_millis(200)).await;
    for f in ["journal.log", "state.snap"] {
        let t = std::fs::read_to_string(h.state().join(f)).unwrap_or_default();
        assert!(!t.contains("ghp_SECRETVALUE") && !t.contains("GITHUB_TOKEN"), "secret env not saved ({f})");
        assert!(!t.contains(&p.pane.id.to_string()), "private pane not journaled ({f})");
    }

    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let _pid2 = h.wait_new_pid(Some(pid1)).await;
    let mut c = h.client().await;
    let list = c.ok::<m::SessionList>(&Empty {}).await.sessions;
    let names: Vec<_> = list.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(list.len(), 3, "{names:?}");
    let one = list.iter().find(|s| s.id == s1).unwrap();
    assert_eq!(one.panes, vec![a.pane.id], "private pane not restored");
    assert_eq!(list.iter().find(|s| s.id == s2).unwrap().panes, vec![b.pane.id, cat.pane.id]);

    // screen text + divider
    let sa = wait_screen(&mut c, a.pane.id, "restored").await;
    assert!(sa.contains("HELLO-42-A"), "{sa}");
    // cwd preserved (OSC 7 cwd) and env override reapplied, secret not
    let r = c.ok::<m::PaneAttach>(&mmux_proto::methods::PaneAttachParams { pane: a.pane.id, resume_seq: None }).await;
    c.credit(r.channel, c.window).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    c.input(r.channel, b"echo CWD=$(pwd)/ KEEP=$MMUX_TEST_KEEP TOK=${GITHUB_TOKEN:-none}\r").await.unwrap();
    let sa = wait_screen(&mut c, a.pane.id, "TOK=none").await;
    assert!(sa.contains("sub dir/ KEEP=kept"), "{sa}");

    // was running, not re-run
    let sb = wait_screen(&mut c, b.pane.id, "was running: echo HELLO-B; sleep 100").await;
    assert!(sb.contains("HELLO-B"), "{sb}");
    assert!(!sb.contains("resuming"), "{sb}");
    // [restore.programs] cat = "echo RESUMED-CAT" runs
    wait_screen(&mut c, cat.pane.id, "resuming: echo RESUMED-CAT").await;
    wait_screen(&mut c, cat.pane.id, "\nRESUMED-CAT").await;
    // pane.rerun types the last command line again
    raw_ok(&mut c, "pane.rerun", vec![("pane", pid_v(b.pane.id))]).await;
    // opt-out session: restored pane but no saved screen
    let se = wait_screen(&mut c, e.pane.id, "restored").await;
    assert!(!se.contains("NOSAVE-5"), "{se}");

    // forget (online) removes the session and its files
    let out = h.cmd(&["forget", "two"]).output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let list = c.ok::<m::SessionList>(&Empty {}).await.sessions;
    assert!(list.iter().all(|s| s.id != s2));
    assert!(!panes.join(format!("{}.vt", b.pane.id)).exists());

    // forget (offline) with the daemon stopped
    let pid = h.daemon_pid().unwrap();
    unsafe { libc::kill(pid, libc::SIGTERM) };
    while unsafe { libc::kill(pid, 0) } == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let out = h.cmd(&["forget", "one"]).output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("offline"));
    assert!(!panes.join(format!("{}.vt", a.pane.id)).exists());
    let (_j, st) = Journal::open(&h.state()).unwrap();
    assert!(!st.sessions.contains_key(&s1) && st.sessions.contains_key(&s3));
}

/// `mmuxd upgrade --restart` without a service manager: warns, SIGTERMs
/// (clean shutdown saves screens), starts the new daemon, which restores.
#[tokio::test(flavor = "multi_thread")]
async fn upgrade_restarts_and_restores() {
    let h = Home::new();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid1 = h.wait_new_pid(None).await;
    let mut c = h.client().await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "u".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let a = spawn_shell(&mut c, s, &[], false).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    c.input(a.channel, b"echo UP-$((6*7))\r").await.unwrap();
    wait_screen(&mut c, a.pane.id, "UP-42").await;
    // upgrade right away: the clean shutdown must save the screen itself
    let out = h.cmd(&["upgrade", "--restart"]).output().await.unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("1 live pane"), "{err}");
    let pid2 = h.wait_new_pid(Some(pid1)).await;
    assert_ne!(pid1, pid2);
    let mut c = h.client().await;
    let sa = wait_screen(&mut c, a.pane.id, "restored").await;
    assert!(sa.contains("UP-42"), "{sa}");
    unsafe { libc::kill(pid2, libc::SIGTERM) };
}

/// F4: a service-managed `serve` takes over from a bridge-started daemon
/// instead of crash-looping on the lock.
#[tokio::test(flavor = "multi_thread")]
async fn service_serve_takes_over_lock() {
    let h = Home::new();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid1 = h.wait_new_pid(None).await;
    let mut c = h.client().await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "keep".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    drop(c);
    let mut svc = h.cmd(&["serve"]);
    svc.env("MMUX_SERVICE", "1").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = svc.spawn().unwrap();
    let pid2 = h.wait_new_pid(Some(pid1)).await;
    assert_eq!(pid2 as u32, child.id().unwrap());
    assert!(unsafe { libc::kill(pid1, 0) } != 0, "old daemon exited");
    let mut c = h.client().await;
    let list = c.ok::<m::SessionList>(&Empty {}).await.sessions;
    assert!(list.iter().any(|x| x.id == s), "state carried over");
    unsafe { libc::kill(pid2, libc::SIGTERM) };
    let st = child.wait().await.unwrap();
    assert!(st.success());
}

/// session.respawn: exited panes come back (same id, last cwd, divider).
#[tokio::test(flavor = "multi_thread")]
async fn session_respawn_restarts_exited_panes() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, Some("/tmp")).await;
    let r = spawn(&mut c, s, sh("echo FIRST-RUN; exit 3"), (80, 24)).await;
    assert!(c.wait_until(T, |c| has::<mmux_proto::events::t::PaneExited>(c, r.pane.id, |_| true)).await);
    let sess = c.ok::<m::SessionRespawn>(&mmux_proto::methods::SessionRef { session: s }).await;
    assert_eq!(sess.panes, vec![r.pane.id]);
    let h = env.daemon.pane(r.pane.id).unwrap();
    assert_eq!(h.snapshot_info().pane.state, mmux_proto::model::PaneState::Restored);
    let mut c2 = env.client().await;
    let txt = wait_screen(&mut c2, r.pane.id, "respawned").await;
    assert!(txt.contains("FIRST-RUN"), "{txt}");
}
