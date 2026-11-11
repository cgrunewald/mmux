//! D2/D3/D4: in-process server + test client over the real unix socket.

mod common;

use std::{os::unix::fs::PermissionsExt, time::Duration};

use common::*;
use mmux_proto::{
    envelope::{Envelope, Request},
    error::ErrorCode,
    events::t,
    frame::Frame,
    handshake::Hello,
    ids::ClientId,
    methods::{m, AttachStart, Empty, LayoutPutParams, PaneAttachParams, PaneKillParams, PaneRef, PaneResizeParams, SessionRef, SessionRenameParams},
    model::{PaneState, Size},
    value::to_value,
};
use mmuxd::{server::peer_allowed, testclient::TestClient};

#[tokio::test]
async fn handshake_welcome_and_host_info() {
    let env = start().await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    let w = c.hello().await.unwrap();
    assert_eq!(w.proto, 1);
    assert_eq!(w.host_id, env.daemon.host_id);
    assert!(w.has_cap("resume"));
    assert_eq!(w.ghostty_rev.len(), 40);
    let info = c.ok::<m::HostInfo>(&Empty {}).await;
    assert_eq!(info.host_id, w.host_id);
    assert_eq!(info.os, std::env::consts::OS);
    // host id persists across daemon restarts (state_dir/host_id)
    let id2 = mmuxd::Daemon::new(mmuxd::Config { ..env.daemon.cfg.clone() }).host_id;
    assert_eq!(id2, w.host_id);
}

#[tokio::test]
async fn handshake_major_mismatch_is_rejected_and_closed() {
    let env = start().await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    let mut h = Hello::new("old", ClientId::new(), &[]);
    h.proto = 99;
    let r = c.call_raw("hello", to_value(&h).unwrap()).await.unwrap();
    assert_eq!(r.unwrap_err().code, ErrorCode::Incompatible);
    assert!(matches!(c.recv().await, Err(mmux_proto::ProtoError::Closed)), "daemon must close after incompatible");
}

#[tokio::test]
async fn first_request_must_be_hello() {
    let env = start().await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    let r = c.call::<m::SessionList>(&Empty {}).await.unwrap();
    assert_eq!(r.unwrap_err().code, ErrorCode::InvalidParams);
    assert!(c.recv().await.is_err());
}

#[tokio::test]
async fn unknown_and_out_of_scope_methods() {
    let env = start().await;
    let mut c = env.client().await;
    let r = c.call_raw("no.such", mmux_proto::Value::Nil).await.unwrap();
    assert_eq!(r.unwrap_err().code, ErrorCode::UnknownMethod);
    // repo.* is served now (mmux-git wired); still-unserved typed methods: none left in §6
    let r = c.call::<m::RepoList>(&Empty {}).await.unwrap();
    assert!(r.unwrap().repos.is_empty());
    // bad params -> invalid_params
    let r = c.call_raw("pane.resize", mmux_proto::Value::from(3)).await.unwrap();
    assert_eq!(r.unwrap_err().code, ErrorCode::InvalidParams);
}

#[test]
fn peer_uid_check_unit() {
    assert!(peer_allowed(501, 501));
    assert!(!peer_allowed(0, 501));
    assert!(!peer_allowed(502, 501));
}

#[tokio::test]
async fn peer_uid_enforced_on_socket() {
    // The daemon only accepts its own uid; pretend it runs as uid+1.
    let env = start_with(|c| c.allowed_uid = unsafe { libc::getuid() } + 1).await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    let r = c.call_raw("hello", to_value(&Hello::new("x", ClientId::new(), &[])).unwrap()).await;
    assert!(r.is_err(), "foreign uid must be disconnected without a welcome: {r:?}");
}

#[tokio::test]
async fn socket_and_dir_permissions() {
    let env = start().await;
    let dir_mode = std::fs::metadata(env.sock.parent().unwrap()).unwrap().permissions().mode() & 0o777;
    let sock_mode = std::fs::metadata(&env.sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);
    // a second bind on a live socket refuses instead of stealing it
    assert_eq!(mmuxd::server::bind(&env.sock).unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
}

#[tokio::test]
async fn session_lifecycle_and_layout() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["session.*"]).await;
    let s = session(&mut c, Some("/tmp")).await;
    let _: Empty = c.ok::<m::SessionRename>(&SessionRenameParams { session: s, name: "renamed".into() }).await;
    let _: Empty = c.ok::<m::LayoutPut>(&LayoutPutParams { session: s, blob: vec![1, 2, 3] }).await;
    let l = c.ok::<m::LayoutGet>(&SessionRef { session: s }).await;
    assert_eq!(l.blob, Some(vec![1, 2, 3]));
    let list = c.ok::<m::SessionList>(&Empty {}).await;
    assert_eq!(list.sessions.len(), 1);
    assert_eq!(list.sessions[0].name, "renamed");
    assert_eq!(list.sessions[0].cwd, "/tmp");
    let p = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await;
    let _: Empty = c.ok::<m::SessionKill>(&SessionRef { session: s }).await;
    assert!(c.ok::<m::SessionList>(&Empty {}).await.sessions.is_empty());
    // the pane is gone and its channel closed
    assert!(c.wait_until(T, |c| c.chan(p.channel).closed.is_some()).await);
    let r = c.call::<m::PaneSnapshot>(&PaneRef { pane: p.pane.id }).await.unwrap();
    assert_eq!(r.unwrap_err().code, ErrorCode::NotFound);
    assert!(c.wait_until(T, |c| c.events.iter().filter(|e| e.topic == "session.changed").count() >= 5).await);
    let last = c.events.iter().rev().find(|e| e.topic == "session.changed").unwrap();
    assert_eq!(last.decode::<t::SessionChanged>().unwrap().session, None);
}

#[tokio::test]
async fn spawn_output_input_exit() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh("echo start; read x; echo got-$x; exit 4"), (80, 24)).await;
    assert_eq!(p.pane.state, PaneState::Running);
    assert!(p.pane.pid.is_some());
    let ch = p.channel;
    assert!(c.wait_until(T, |c| c.text(ch).contains("start")).await);
    c.input(ch, b"hello\r").await.unwrap();
    assert!(c.wait_until(T, |c| c.text(ch).contains("got-hello")).await, "{}", c.text(ch));
    let id = p.pane.id;
    assert!(c.wait_until(T, |c| has::<t::PaneExited>(c, id, |d| d.status.code == Some(4))).await);
    assert!(c.wait_until(T, |c| c.chan(ch).closed.is_some()).await);
    assert_eq!(c.chan(ch).gaps, 0);
    assert_eq!(c.chan(ch).next_seq, Some(c.chan(ch).data.len() as u64));
}

#[tokio::test]
async fn attach_detach_and_two_clients() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, vec!["/bin/cat".into()], (80, 24)).await;
    a.input(p.channel, b"before\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).matches("before").count() >= 2).await);

    let r = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    let AttachStart::Snapshot(snap) = r.start else { panic!("expected snapshot") };
    assert!(String::from_utf8_lossy(&snap.bytes).contains("before"));
    assert_eq!(snap.size, Size { cols: 80, rows: 24 });
    b.credit(r.channel, 512 * 1024).await.unwrap();

    // input from b, both see the echo
    b.input(r.channel, b"both\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).matches("both").count() >= 2).await);
    assert!(b.wait_until(T, |c| c.text(r.channel).matches("both").count() >= 2).await);
    // b's stream continues exactly where its snapshot ended
    assert_eq!(b.chan(r.channel).gaps, 0);
    let a_all = a.chan(p.channel).data;
    assert_eq!(&a_all[snap.seq as usize..], &b.chan(r.channel).data[..], "same bytes after the snapshot point");

    // detach b: it gets CLOSE and no more data
    let _: Empty = b.ok::<m::PaneDetach>(&PaneRef { pane: p.pane.id }).await;
    assert!(b.wait_until(T, |c| c.chan(r.channel).closed.is_some()).await);
    let before = b.chan(r.channel).data.len();
    a.input(p.channel, b"after\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).matches("after").count() >= 2).await);
    b.wait_until(Duration::from_millis(300), |_| false).await;
    assert_eq!(b.chan(r.channel).data.len(), before);
    // detaching again is an error; the pane still runs
    assert_eq!(b.call::<m::PaneDetach>(&PaneRef { pane: p.pane.id }).await.unwrap().unwrap_err().code, ErrorCode::NotFound);
    // channel ids are never reused on a connection
    let r2 = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    assert!(r2.channel.0 > r.channel.0);
}

#[tokio::test]
async fn lagging_client_is_resynced() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    subscribe(&mut b, &["session.changed"]).await; // not pane.*: resync is delivered regardless
    let s = session(&mut a, None).await;
    // Wait for b to attach, then flood 2.5 MiB, then wait for a line of input.
    let p = spawn(&mut a, s, sh("read go; head -c 2621440 /dev/zero | tr '\\0' x; echo; echo FLOOD-DONE; read l; echo AFTER-$l"), (80, 24)).await;
    let rb = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    // b never grants credit and stops reading
    b.auto_credit = false;
    a.input(p.channel, b"go\r").await.unwrap();
    // tail_has, not text(): text() copies all 2.5 MiB per frame, which took a debug build past 30 s on CI
    assert!(a.wait_until(Duration::from_secs(30), |c| c.tail_has(p.channel, "FLOOD-DONE", 64 * 1024)).await, "a (fast) must not be blocked by b");
    // `a` reads as fast as it can; if the PTY still outran it (fast Linux PTY vs
    // a debug-build client) it was resynced rather than the PTY being stalled.
    let a_resynced = !a.chan(p.channel).resyncs.is_empty();
    assert!(a_resynced || a.chan(p.channel).data.len() > 2_621_440);
    assert_eq!(a.chan(p.channel).gaps, 0);
    // b received nothing (no credit) and has not been resynced yet
    b.wait_until(Duration::from_millis(200), |_| false).await;
    assert!(b.chan(rb.channel).data.is_empty());
    assert!(b.chan(rb.channel).resyncs.is_empty());

    // b drains: grant credit -> pane.resync{seq, snapshot} then live data from seq
    b.auto_credit = true;
    b.credit(rb.channel, 512 * 1024).await.unwrap();
    assert!(b.wait_until(T, |c| !c.chan(rb.channel).resyncs.is_empty()).await, "no resync");
    let (rseq, snap) = b.chan(rb.channel).resyncs[0].clone();
    assert!(rseq >= 2_621_440, "resync seq {rseq}");
    assert!(String::from_utf8_lossy(&snap.bytes).contains("FLOOD-DONE"));
    assert!(b.has_event("pane.resync", |_| true));
    a.input(p.channel, b"now\r").await.unwrap();
    assert!(b.wait_until(T, |c| c.text(rb.channel).contains("AFTER-now")).await);
    assert!(a.wait_until(T, |c| c.tail_has(p.channel, "AFTER-now", 64 * 1024)).await);
    assert_eq!(b.chan(rb.channel).gaps, 0, "DATA after resync continues at the snapshot seq");
    if !a_resynced {
        let bdata = b.chan(rb.channel).data;
        let adata = a.chan(p.channel).data;
        assert_eq!(&adata[rseq as usize..rseq as usize + bdata.len()], &bdata[..]);
    }
}

/// A client that is lagging (queue dropped, waiting for a resync) when the
/// pane exits must still get the final state: a resync to the last seq before
/// CLOSE. Before the fix the writer never resyncs a closing channel, so the
/// client kept a stale screen and never learned the tail (E2-flake-rca.txt).
#[tokio::test]
async fn lagging_client_gets_final_resync_when_pane_exits() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("read go; head -c 2621440 /dev/zero | tr '\\0' x; echo; echo FLOOD-DONE"), (80, 24)).await;
    let rb = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    b.auto_credit = false; // b lags: > 1 MiB unsent -> queue dropped, resync pending
    a.input(p.channel, b"go\r").await.unwrap();
    assert!(a.wait_until(Duration::from_secs(30), |c| c.tail_has(p.channel, "FLOOD-DONE", 64 * 1024)).await);
    assert!(b.wait_until(T, |c| c.chan(rb.channel).closed.is_some()).await, "b's channel closes when the pane exits");
    let ch = b.chan(rb.channel);
    let (rseq, snap) = ch.resyncs.last().cloned().expect("a final resync before CLOSE");
    assert!(rseq >= 2_621_440, "final resync seq {rseq}");
    assert!(String::from_utf8_lossy(&snap.bytes).contains("FLOOD-DONE"), "final screen reaches the lagging client");
}

#[tokio::test]
async fn resume_seq_within_and_outside_ring() {
    let env = start().await;
    let mut a = env.client().await;
    let s = session(&mut a, None).await;
    let script = "while read l; do if [ \"$l\" = big ]; then head -c 400000 /dev/zero | tr '\\0' z; echo; echo BIG-DONE; else echo \"$l\"; fi; done";
    let p = spawn(&mut a, s, sh(script), (80, 24)).await;
    a.input(p.channel, b"one\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).matches("one").count() >= 2).await);
    let seen = a.chan(p.channel).next_seq.unwrap();
    drop(a); // connection lost

    let mut b = env.client().await;
    // output produced while nobody is attached
    let r = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    b.credit(r.channel, 512 * 1024).await.unwrap();
    b.input(r.channel, b"missed\r").await.unwrap();
    assert!(b.wait_until(T, |c| c.text(r.channel).matches("missed").count() >= 2).await);
    let _: Empty = b.ok::<m::PaneDetach>(&PaneRef { pane: p.pane.id }).await;

    // within the ring: resumed from `seen`, replaying exactly what was missed
    let mut c = env.client().await;
    let r = c.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: Some(seen) }).await;
    assert_eq!(r.start, AttachStart::Resumed { seq: seen });
    c.credit(r.channel, 512 * 1024).await.unwrap();
    assert!(c.wait_until(T, |c| c.text(r.channel).matches("missed").count() >= 2).await);
    assert!(!c.text(r.channel).contains("one"));
    assert_eq!(c.chan(r.channel).gaps, 0);

    // push > 256 KiB through the ring, then resume from the old seq -> snapshot
    c.input(r.channel, b"big\r").await.unwrap();
    assert!(c.wait_until(Duration::from_secs(30), |c| c.tail_has(r.channel, "BIG-DONE", 64 * 1024)).await);
    let mut d = env.client().await;
    let r = d.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: Some(seen) }).await;
    let AttachStart::Snapshot(snap) = r.start else { panic!("resume outside ring must snapshot") };
    assert!(snap.seq > seen + 256 * 1024);
    // resume from the future is not valid either
    let r = d.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: Some(u64::MAX) }).await;
    assert!(matches!(r.start, AttachStart::Snapshot(_)));
}

/// A pane whose program ended before the attach reached its actor: `pane.spawn` attaches the spawner from
/// byte 0 only after the child runs, so a quick `sh -c 'echo …'` can print and exit first (under load the
/// spawner's task is descheduled in between). The attach must still replay the output, then close: it
/// used to close at once with no DATA, and the spawner waited for output that never came
/// (bridge_starts_daemon_and_splices, 60 s, CI). Same for any resume of an exited pane.
#[tokio::test]
async fn attach_after_exit_replays_the_output_then_closes() {
    let env = start().await;
    let mut a = env.client().await;
    subscribe(&mut a, &["pane.*"]).await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("echo quick-$((6*7))"), (80, 24)).await;
    let id = p.pane.id;
    assert!(a.wait_until(T, |c| has::<t::PaneExited>(c, id, |_| true)).await);
    let mut b = env.client().await;
    let r = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: id, resume_seq: Some(0) }).await;
    assert_eq!(r.start, AttachStart::Resumed { seq: 0 });
    b.credit(r.channel, 64 * 1024).await.unwrap();
    assert!(b.wait_until(T, |c| c.chan(r.channel).closed.is_some()).await, "the channel of an exited pane closes");
    assert!(b.text(r.channel).contains("quick-42"), "replayed before the close: {:?}", b.text(r.channel));
    assert_eq!(b.chan(r.channel).gaps, 0);
    assert_eq!(b.chan(r.channel).next_seq, Some(b.chan(r.channel).data.len() as u64));
}

async fn pane_size(c: &mut TestClient, pane: mmux_proto::ids::PaneId) -> Size { c.ok::<m::PaneSnapshot>(&PaneRef { pane }).await.size }

async fn wait_size(c: &mut TestClient, pane: mmux_proto::ids::PaneId, want: Size) -> Size {
    let mut got = Size::default();
    for _ in 0..100 {
        got = pane_size(c, pane).await;
        if got == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    got
}

#[tokio::test]
async fn size_policy_latest_active_client() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("while read l; do stty size; done"), (100, 30)).await;
    let id = p.pane.id;
    let rb = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: id, resume_seq: None }).await;
    b.credit(rb.channel, 512 * 1024).await.unwrap();
    let _: Empty = a.ok::<m::PaneFocus>(&PaneRef { pane: id }).await;
    // b asks for a different size but a is the latest active client
    let _: Empty = b.ok::<m::PaneResize>(&PaneResizeParams { pane: id, cols: 90, rows: 20 }).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(pane_size(&mut a, id).await, Size { cols: 100, rows: 30 });
    // b becomes active (input) -> its size wins, and the program sees it
    b.input(rb.channel, b"\r").await.unwrap();
    assert_eq!(wait_size(&mut a, id, Size { cols: 90, rows: 20 }).await, Size { cols: 90, rows: 20 });
    assert!(b.wait_until(T, |c| c.text(rb.channel).contains("20 90")).await, "{}", b.text(rb.channel));
    // a focuses again -> back to a's size
    let _: Empty = a.ok::<m::PaneFocus>(&PaneRef { pane: id }).await;
    assert_eq!(wait_size(&mut a, id, Size { cols: 100, rows: 30 }).await, Size { cols: 100, rows: 30 });
    // a's own resize applies immediately while it is the latest active
    let _: Empty = a.ok::<m::PaneResize>(&PaneResizeParams { pane: id, cols: 120, rows: 40 }).await;
    assert_eq!(wait_size(&mut a, id, Size { cols: 120, rows: 40 }).await, Size { cols: 120, rows: 40 });
    // a disconnects -> b (only attached client) decides
    drop(a);
    assert_eq!(wait_size(&mut b, id, Size { cols: 90, rows: 20 }).await, Size { cols: 90, rows: 20 });
}

#[tokio::test]
async fn pane_events_title_bell_program_kill() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*", "session.changed"]).await;
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh("printf '\\033]2;my-title\\007\\007'; read x; exec sleep 30"), (80, 24)).await;
    let id = p.pane.id;
    assert!(c.has_event("pane.spawned", |_| true) || c.wait_until(T, |c| c.has_event("pane.spawned", |_| true)).await);
    assert!(c.wait_until(T, |c| has::<t::PaneTitle>(c, id, |d| d.title == "my-title")).await);
    assert!(c.wait_until(T, |c| has::<t::PaneBell>(c, id, |_| true)).await);
    c.input(p.channel, b"\r").await.unwrap();
    // `exec sleep` keeps the pid, so the foreground pgrp stays the child: no program
    // event. Spawn a job-control shell instead to see one.
    let p2 = spawn(&mut c, s, vec!["/bin/sh".into(), "-i".into()], (80, 24)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.input(p2.channel, b"sleep 30\r").await.unwrap();
    let id2 = p2.pane.id;
    assert!(
        c.wait_until(T, |c| has::<t::PaneProgram>(c, id2, |d| d.program.as_deref() == Some("sleep"))).await,
        "no pane.program sleep: {:?}",
        c.events
    );
    c.input(p2.channel, b"\x03").await.unwrap();
    assert!(c.wait_until(T, |c| has::<t::PaneProgram>(c, id2, |d| d.program.is_none())).await);

    // The foreground job's leader execs after taking the terminal (same pgrp,
    // new name): pane.program must follow it, not keep the pre-exec name.
    // Regression for a shell forking `ssh` and the poll reading "bash" first.
    c.input(p2.channel, b"sh -c 'sleep 1; exec sleep 31'\r").await.unwrap();
    assert!(
        c.wait_until(T, |c| {
            // the last program event for this pane is "sleep" (the pre-exec
            // leader's name comes first: "sh"/"bash" depending on the platform)
            let last = c.events.iter().rev().find_map(|e| e.decode::<t::PaneProgram>().ok().filter(|d| d.pane == id2));
            last.is_some_and(|d| d.program.as_deref() == Some("sleep"))
        })
        .await,
        "pane.program stuck at the pre-exec name: {:?}",
        c.events
    );
    c.input(p2.channel, b"\x03").await.unwrap();
    assert!(c.wait_until(T, |c| has::<t::PaneProgram>(c, id2, |d| d.program.is_none())).await);

    // kill: SIGTERM -> pane.exited{signal} -> pane removed from the session
    let _: Empty = c.ok::<m::PaneKill>(&PaneKillParams { pane: id, signal: Some(libc::SIGTERM) }).await;
    assert!(c.wait_until(T, |c| has::<t::PaneExited>(c, id, |d| d.status.signal == Some(libc::SIGTERM))).await);
    assert!(
        c.wait_until(T, |c| {
            c.events.iter().any(|e| {
                e.decode::<t::SessionChanged>().ok().and_then(|d| d.session).is_some_and(|s| s.panes == vec![id2])
            })
        })
        .await
    );
}

#[tokio::test]
async fn terminal_queries_are_answered() {
    // DA1 (CSI c) and CPR (CSI 6n) replies from the daemon emulator are
    // written back to the PTY (fish 4 waits for DA1 at startup).
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let script = "stty -icanon -echo min 1 time 20; printf '\\033[c'; r=$(dd bs=1 count=4 2>/dev/null | od -An -c | tr -d ' '); echo \"DA=$r\"";
    let p = spawn(&mut c, s, sh(script), (80, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("DA=")).await);
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("DA=033[?")).await, "{:?}", c.text(p.channel));
}

#[tokio::test]
async fn ctrl_frames_are_bounded_by_frame_limit() {
    // Large scrollback: the attach snapshot must still fit one CTRL frame.
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh("i=0; while [ $i -lt 6000 ]; do echo \"line $i $(printf '%0150d' 0)\"; i=$((i+1)); done; echo END; sleep 30"), (200, 50)).await;
    assert!(c.wait_until(Duration::from_secs(60), |c| c.text(p.channel).contains("END")).await);
    let mut d = env.client().await;
    let r = d.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    let AttachStart::Snapshot(snap) = r.start else { panic!() };
    assert!(snap.bytes.len() <= mmuxd::pane::SNAPSHOT_MAX, "{}", snap.bytes.len());
    assert!(String::from_utf8_lossy(&snap.bytes).contains("END"));
    let _ = Frame::ctrl(&Envelope::Request(Request { id: 1, method: "x".into(), params: mmux_proto::Value::Nil }));
}
