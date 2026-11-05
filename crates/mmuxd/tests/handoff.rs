//! H1: re-exec upgrade handoff through the real binary. `mmuxd upgrade`
//! makes the daemon execve the installed binary with the same pid; PTY
//! masters, the listening socket and the full emulator state (incl. Kitty
//! images) pass over; pane processes keep running; clients resume at the
//! same seq.

mod common;

use std::{path::Path, time::Duration};

use common::*;
use mmux_proto::{
    ids::{PaneId, SessionId},
    methods::{m, AttachStart, Empty, PaneAttachParams, PaneRef, PaneSpawnParams, PaneSpawnResult, SessionCreateParams},
    model::{PaneKind, Size},
    value::{from_params, to_value},
};
use mmuxd::testclient::TestClient;

fn shell() -> String {
    for s in ["/bin/bash", "/bin/zsh", "/usr/bin/zsh"] {
        if Path::new(s).exists() {
            return s.into();
        }
    }
    "/bin/sh".into()
}

async fn spawn_argv(c: &mut TestClient, s: SessionId, kind: PaneKind, argv: Vec<String>) -> PaneSpawnResult {
    let p = PaneSpawnParams { session: s, kind, argv: Some(argv), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false };
    let r: PaneSpawnResult = from_params(&c.call_raw("pane.spawn", to_value(&p).unwrap()).await.unwrap().unwrap()).unwrap();
    c.credit(r.channel, c.window).await.unwrap();
    r
}

async fn screen(c: &mut TestClient, pane: PaneId) -> String {
    let s = c.ok::<m::PaneSnapshot>(&PaneRef { pane }).await;
    let mut t = mmux_vt::Terminal::new(s.size.cols, s.size.rows, 1000).unwrap();
    t.feed(&s.bytes);
    t.text(mmux_vt::TextRange::Scrollback { last_n: 1000 })
}

async fn wait_screen(c: &mut TestClient, pane: PaneId, pred: impl Fn(&str) -> bool, what: &str) -> String {
    let mut last = String::new();
    for _ in 0..150 {
        last = screen(c, pane).await;
        if pred(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what}: not on screen of {pane}:\n{last}");
}

fn ticks(s: &str) -> u64 { s.lines().filter_map(|l| l.trim().strip_prefix("tick-")).filter_map(|n| n.trim().parse().ok()).max().unwrap_or(0) }

async fn images(c: &mut TestClient, pane: PaneId) -> Vec<mmux_vt::ImagePlacement> {
    let snap = c.ok::<m::PaneSnapshot>(&PaneRef { pane }).await;
    let mut t = mmux_vt::Terminal::new(snap.size.cols, snap.size.rows, 1000).unwrap();
    t.feed(&snap.bytes);
    t.images()
}

/// SIGTERMs the (setsid'd, daemonized) daemon even when an assertion panics.
struct KillOnDrop(i32);
impl Drop for KillOnDrop {
    fn drop(&mut self) { unsafe { libc::kill(self.0, libc::SIGTERM) }; }
}

fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_hands_off_live_panes_by_reexec() {
    let h = Home::new();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid = h.wait_new_pid(None).await;
    let _guard = KillOnDrop(pid);
    let mut c = h.client().await;
    let info0 = c.ok::<m::HostInfo>(&Empty {}).await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "h1".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let a = spawn_argv(&mut c, s, PaneKind::Shell, vec![shell()]).await;
    let b = spawn_argv(&mut c, s, PaneKind::Command, vec!["/bin/sh".into(), "-c".into(), "i=0; while :; do i=$((i+1)); echo tick-$i; sleep 0.2; done".into()]).await;
    let (pa, pb) = (a.pane.pid.unwrap() as i32, b.pane.pid.unwrap() as i32);
    tokio::time::sleep(Duration::from_millis(600)).await;
    // text + a 1x1 Kitty image (q=2: no reply) + shell state (a variable)
    c.input(a.channel, b"H1VAR=kept-$((40+2)); printf 'PRE-%s\\n' $((6*7)); printf '\\033_Ga=T,f=24,s=1,v=1,i=7,c=2,r=1,q=2;AAAA\\033\\\\'\r").await.unwrap();
    wait_screen(&mut c, a.pane.id, |s| s.contains("PRE-42"), "PRE-42").await;
    let tb0 = ticks(&wait_screen(&mut c, b.pane.id, |s| ticks(s) >= 2, "ticks").await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seq_a = c.ok::<m::PaneSnapshot>(&PaneRef { pane: a.pane.id }).await.seq;
    assert!(images(&mut c, a.pane.id).await.iter().any(|i| i.image_id == 7), "kitty image before the upgrade");

    for round in 1..=2 {
        let out = h.cmd(&["upgrade"]).output().await.unwrap();
        let (so, se) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "round {round}: {so}{se}");
        assert!(so.contains("re-exec handoff") && so.contains(&format!("pid {pid} kept")) && so.contains("2 live pane(s) kept"), "round {round}: {so}{se}");
        eprintln!("round {round}: {}", so.trim());
        // the old connection was closed by the exec
        let closed = tokio::time::timeout(T, async {
            while c.recv().await.is_ok() {}
        })
        .await;
        assert!(closed.is_ok(), "old connection closed by the exec");
        assert_eq!(h.daemon_pid(), Some(pid), "same daemon pid");
        assert!(alive(pa) && alive(pb), "pane processes survived");
        c = h.client().await;
        let info = c.ok::<m::HostInfo>(&Empty {}).await;
        assert_ne!(info.started_at, info0.started_at, "a new image answers");
    }

    let list = c.ok::<m::SessionList>(&Empty {}).await.sessions;
    let sess = list.iter().find(|x| x.id == s).expect("session kept");
    assert_eq!(sess.panes, vec![a.pane.id, b.pane.id], "pane order kept");

    // screen came over without a restore divider; the Kitty image too
    let sa = screen(&mut c, a.pane.id).await;
    assert!(sa.contains("PRE-42") && !sa.contains("restored"), "{sa}");
    let snap = c.ok::<m::PaneSnapshot>(&PaneRef { pane: a.pane.id }).await;
    let mut t = mmux_vt::Terminal::new(snap.size.cols, snap.size.rows, 1000).unwrap();
    t.feed(&snap.bytes);
    let imgs = t.images();
    assert!(imgs.iter().any(|i| i.image_id == 7 && i.image_width == 1 && i.image_height == 1), "kitty image kept: {imgs:?}");

    // resume at the pre-upgrade seq: no snapshot needed
    let r = c.ok::<m::PaneAttach>(&PaneAttachParams { pane: a.pane.id, resume_seq: Some(seq_a) }).await;
    assert_eq!(r.start, AttachStart::Resumed { seq: seq_a }, "resumed at the handed-over seq");
    c.credit(r.channel, c.window).await.unwrap();
    // the same shell process (its variable) still takes input
    c.input(r.channel, b"echo POST-$H1VAR\r").await.unwrap();
    wait_screen(&mut c, a.pane.id, |s| s.contains("POST-kept-42"), "POST-kept-42").await;
    assert!(c.wait_until(T, |c| c.text(r.channel).contains("POST-kept-42")).await, "live DATA after resume");
    // the command pane kept counting (never restarted at tick-1)
    let sb = wait_screen(&mut c, b.pane.id, |s| ticks(s) > tb0 + 5, "ticks continue").await;
    assert!(!sb.contains("restored"), "{sb}");

    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..100 {
        if !alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A failed exec (missing binary) leaves the daemon running with its panes.
#[tokio::test(flavor = "multi_thread")]
async fn failed_exec_resumes_in_place() {
    let h = Home::new();
    let mut d = h.cmd(&["serve", "--daemonize"]);
    d.env("MMUX_HANDOFF_EXE", h.root.join("no-such-mmuxd"));
    assert!(d.status().await.unwrap().success());
    let pid = h.wait_new_pid(None).await;
    let _guard = KillOnDrop(pid);
    let mut c = h.client().await;
    let info0 = c.ok::<m::HostInfo>(&Empty {}).await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "h1f".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let a = spawn_argv(&mut c, s, PaneKind::Command, vec!["/bin/cat".into()]).await;
    c.input(a.channel, b"before\n").await.unwrap();
    wait_screen(&mut c, a.pane.id, |s| s.matches("before").count() >= 2, "cat echo").await;
    unsafe { libc::kill(pid, libc::SIGUSR2) };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut c = h.client().await;
    let info = c.ok::<m::HostInfo>(&Empty {}).await;
    assert_eq!(info.started_at, info0.started_at, "same image");
    assert!(alive(a.pane.pid.unwrap() as i32));
    let r = c.ok::<m::PaneAttach>(&PaneAttachParams { pane: a.pane.id, resume_seq: None }).await;
    c.credit(r.channel, c.window).await.unwrap();
    c.input(r.channel, b"after\n").await.unwrap();
    wait_screen(&mut c, a.pane.id, |s| s.matches("after").count() >= 2, "cat still echoes").await;
    let log = std::fs::read_to_string(h.state().join("mmuxd.log")).unwrap_or_default();
    assert!(log.contains("resuming in place"), "{log}");
    unsafe { libc::kill(pid, libc::SIGTERM) };
}

/// Agent states are daemon memory: a re-exec upgrade must carry them (a
/// blocked Claude Code reported by its hook stays blocked, from the hook, with
/// its detail), not drop to "idle from the process scan" until the next hook.
#[tokio::test(flavor = "multi_thread")]
async fn upgrade_keeps_agent_states() {
    use mmux_proto::agents::{m as am, AgentReportParams, AgentSource, AgentState};
    use mmux_proto::labels::AgentState as S;
    let h = Home::new();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid = h.wait_new_pid(None).await;
    let _guard = KillOnDrop(pid);
    let mut c = h.client().await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "ag".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let a = spawn_argv(&mut c, s, PaneKind::Command, vec!["/bin/sleep".into(), "600".into()]).await;
    let r = c
        .ok::<am::AgentReport>(&AgentReportParams { pane: a.pane.id, state: Some(S::Blocked), app: Some("claude".into()), detail: Some("permission: Bash".into()), ..Default::default() })
        .await;
    assert_eq!((r.state, r.source), (AgentState::Blocked, AgentSource::Hook));
    let out = h.cmd(&["upgrade"]).output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    c = h.client().await;
    tokio::time::sleep(Duration::from_millis(1500)).await; // a process scan or two in the new image
    let l = c.ok::<am::AgentList>(&Empty {}).await;
    let got = l.agents.iter().find(|x| x.pane == a.pane.id).map(|x| (x.app.clone(), x.state, x.source, x.detail.clone()));
    assert_eq!(got, Some(("claude".into(), AgentState::Blocked, AgentSource::Hook, Some("permission: Bash".into()))), "{l:?}");
    // and the hook tier still outranks the screen: a report keeps working
    let r = c.ok::<am::AgentReport>(&AgentReportParams { pane: a.pane.id, state: Some(S::Done), ..Default::default() }).await;
    assert_eq!((r.state, r.source), (AgentState::Done, AgentSource::Hook));
}
