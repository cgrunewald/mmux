//! Who may send `agent.report` / `clip.get` for a pane (CONTRACTS §12 item 6, §14):
//!
//! ```text
//! caller (unix socket peer, identity re-checked)      agent.report{B}   clip.get{B}
//!   a process of pane B (session / tty / descendant)       ok               served
//!   a process of pane A, $MMUX_PANE=B forged                PermissionDenied PermissionDenied
//!   outside every pane (the app, its ssh bridge, ctl)       ok               PermissionDenied
//!   no local process (QUIC, in-process)                     ok               PermissionDenied
//!   the peer exited / its pid now names another process     PermissionDenied PermissionDenied
//! ```
//!
//! Pane processes are real: `mmuxd bridge` on two FIFOs, started by the pane's
//! [`PANE_RUNNER`] shell ([`InPane`]); a `setsid` one through perl.

mod common;

use std::path::Path;

use common::*;
use mmux_proto::{
    agents::{m as am, AgentInfo, AgentReportParams, AgentState},
    error::ErrorCode,
    files::{m as fm, ClipGetParams},
    ids::PaneId,
    methods::{m, Empty, PaneWriteParams},
    RpcError,
};
use mmuxd::{
    peer::Peer,
    server,
    testclient::{FifoIo, InPane, TestClient, PANE_RUNNER},
};

struct Pane {
    id: PaneId,
    /// The pane shell's pid.
    pid: i32,
}

async fn runner(c: &mut TestClient, s: mmux_proto::ids::SessionId) -> Pane {
    let p = spawn(c, s, sh(PANE_RUNNER), (120, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("RUNNER-READY")).await, "runner pane");
    Pane { id: p.pane.id, pid: p.pane.pid.expect("pane pid") as i32 }
}

/// A connection made by a process of `pane` (`wrap`: a command prefix for its `mmuxd bridge`).
async fn in_pane(env: &Env, c: &mut TestClient, pane: PaneId, wrap: &str) -> TestClient<FifoIo> {
    let inp = InPane::bridge(Path::new(env!("CARGO_BIN_EXE_mmuxd")), &env.dir.path().join("inpane")).unwrap();
    let script = std::str::from_utf8(&inp.line).unwrap().trim().to_owned();
    let body = std::fs::read_to_string(&script).unwrap();
    std::fs::write(&script, body.replacen("exec ", &format!("exec {wrap}"), 1)).unwrap();
    let _: Empty = c.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: inp.line.clone() }).await;
    let mut w = inp.connect(T).await.unwrap();
    w.hello().await.unwrap();
    w
}

fn report(pane: PaneId, state: AgentState) -> AgentReportParams { AgentReportParams { pane, state: Some(state), app: Some("claude".into()), ..Default::default() } }

async fn send<S: IO>(c: &mut TestClient<S>, p: &AgentReportParams) -> Result<AgentInfo, RpcError> { c.call::<am::AgentReport>(p).await.unwrap() }

fn denied<T: std::fmt::Debug>(r: Result<T, RpcError>, why: &str) -> String {
    let e = r.expect_err(why);
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{why}: {e:?}");
    e.message
}

/// `agent.report` naming pane B: from B's own process, from outside every pane
/// (the app), and refused from a process of pane A with `$MMUX_PANE` / the
/// address forged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pane_reports_only_on_itself() {
    let env = start().await;
    let mut app = env.client().await;
    let s = session(&mut app, None).await;
    let (a, b) = (runner(&mut app, s).await, runner(&mut app, s).await);

    let mut from_b = in_pane(&env, &mut app, b.id, "").await;
    let ok = send(&mut from_b, &report(b.id, AgentState::Blocked)).await.expect("B reports on itself");
    assert_eq!((ok.pane, ok.state), (b.id, AgentState::Blocked));

    let mut from_a = in_pane(&env, &mut app, a.id, "").await;
    let msg = denied(send(&mut from_a, &report(b.id, AgentState::Idle)).await, "A forging B");
    assert!(msg.contains("another pane") && msg.contains(&b.id.to_string()), "{msg}");
    let addr = AgentReportParams { address: Some(ok.address.clone()), ..report(PaneId::default(), AgentState::Idle) };
    denied(send(&mut from_a, &addr).await, "A forging B by address");
    // nothing changed on B; A may still report on itself
    let list = app.ok::<am::AgentList>(&Empty {}).await;
    assert_eq!(list.agents.iter().find(|x| x.pane == b.id).map(|x| x.state), Some(AgentState::Blocked), "{list:?}");
    send(&mut from_a, &report(a.id, AgentState::Working)).await.expect("A reports on itself");

    // the app's connection (a local process outside every pane) reports on any pane
    let r = send(&mut app, &report(b.id, AgentState::Done)).await.expect("the app");
    assert_eq!(r.state, AgentState::Done);
}

/// A pane program's `setsid` child (no session, no terminal of the pane) is
/// still the pane's: its shell is an ancestor. clip.get and agent.report both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setsid_child_is_still_of_its_pane() {
    if std::process::Command::new("perl").args(["-MPOSIX", "-e", "1"]).status().map_or(true, |s| !s.success()) {
        eprintln!("SKIP: no perl POSIX for setsid");
        return;
    }
    let env = start().await;
    let mut app = env.client().await;
    let s = session(&mut app, None).await;
    let (a, b) = (runner(&mut app, s).await, runner(&mut app, s).await);
    let setsid = "perl -MPOSIX -e 'POSIX::setsid() or die; exec @ARGV or die' ";
    let mut w = in_pane(&env, &mut app, b.id, setsid).await;
    send(&mut w, &report(b.id, AgentState::Blocked)).await.expect("setsid child of B reports on B");
    denied(send(&mut w, &report(a.id, AgentState::Blocked)).await, "setsid child of B forging A");
    // clip.get gets past the caller check (no app subscribed: NotFound, not PermissionDenied)
    let e = w.call::<fm::ClipGet>(&ClipGetParams { pane: b.id, mime: Some("image/png".into()), list: false }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
}

/// pid reuse: the peer pid is checked against the identity taken at accept
/// (macOS pidversion, Linux pidfd, else start time). A connection whose identity no longer matches (the process that
/// connected is gone and the pid names another one) is refused, though the pid
/// is the pane's own shell; the same pid with its real start time is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_peer_pid_is_refused() {
    let env = start().await;
    let mut app = env.client().await;
    let s = session(&mut app, None).await;
    let b = runner(&mut app, s).await;

    let conn = |peer: Peer| {
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(server::handle_conn_from(env.daemon.clone(), theirs, Some(peer)));
        TestClient::new(mine)
    };
    let real = Peer::at_accept(Some(b.pid)).unwrap();
    let mut same = conn(real.clone());
    same.hello().await.unwrap();
    send(&mut same, &report(b.id, AgentState::Blocked)).await.expect("the pane shell itself");

    // the identity of a process that is gone (its pid free to be reused) under B's pid
    let dead = {
        let mut c = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let p = Peer::at_accept(Some(c.id() as i32)).unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
        p
    };
    let reused = Peer { pid: real.pid, id: dead.id };
    let mut other = conn(reused);
    other.hello().await.unwrap();
    let msg = denied(send(&mut other, &report(b.id, AgentState::Idle)).await, "a reused pid");
    assert!(msg.contains("exited"), "{msg}");
    let msg = denied(other.call::<fm::ClipGet>(&ClipGetParams { pane: b.id, mime: None, list: true }).await.unwrap(), "clip.get, reused pid");
    assert!(msg.contains("exited"), "{msg}");

}
