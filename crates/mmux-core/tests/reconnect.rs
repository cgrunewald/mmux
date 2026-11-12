//! R4: reconnect + resume through [`HostConn`] against the fake daemon:
//! drops during output resume with no lost or duplicated bytes, snapshot
//! fallback, Retry/Reauth/Fatal classification, re-subscribe, shared prepare.

use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use mmux_core::{
    conn::{
        fake::{FakeConnector, FakeDaemon, FakeOpts},
        Backoff, ConnState, ConnectOpts, HostConn, PaneOutput,
    },
    connector::{ui::ScriptedUi, Failure, Ui},
};
use mmux_proto::{
    events::t,
    methods::{m, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};

fn opts() -> ConnectOpts {
    ConnectOpts {
        bootstrap: None,
        backoff: Backoff::new(Duration::from_millis(5), Duration::from_millis(40)),
        ..Default::default()
    }
}

fn ui() -> (Arc<ScriptedUi>, Ui) {
    let s = Arc::new(ScriptedUi::default());
    (s.clone(), s)
}

async fn session(hc: &HostConn, name: &str) -> mmux_proto::model::Session {
    hc.call::<m::SessionCreate>(&SessionCreateParams { name: name.into(), worktree: None, cwd: None }).await.unwrap()
}

fn cmd(session: mmux_proto::ids::SessionId, script: &str) -> PaneSpawnParams {
    PaneSpawnParams {
        session,
        kind: PaneKind::Command,
        argv: Some(vec!["sh".into(), "-c".into(), script.into()]),
        cwd: None,
        env: None,
        size: Size { cols: 80, rows: 24 },
        private: false,
    }
}

/// Network drops while a pane streams output: the consumer still sees every
/// byte exactly once, in order (compared with the daemon's own record).
#[tokio::test]
async fn resume_after_drops_loses_nothing() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn.clone(), u, opts()).await.unwrap();
    let s = session(&hc, "netcut").await;
    let (pane, mut ap) = hc
        .spawn(&cmd(s.id, "i=0; while [ $i -lt 1500 ]; do i=$((i+1)); echo line-$i; [ $((i % 50)) = 0 ] && sleep 0.01; done"))
        .await
        .unwrap();

    let d2 = d.clone();
    let chaos = tokio::spawn(async move {
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            d2.drop_connections();
        }
    });

    let mut out = Vec::new();
    let mut next = 0u64;
    let (mut reconnecting, mut resumed) = (0, 0);
    loop {
        match tokio::time::timeout(Duration::from_secs(20), ap.recv()).await.expect("stalled").unwrap() {
            PaneOutput::Data { seq, bytes } => {
                assert_eq!(seq, next, "gap/overlap in delivered output");
                next += bytes.len() as u64;
                out.extend_from_slice(&bytes);
            }
            PaneOutput::Reconnecting(_) => reconnecting += 1,
            PaneOutput::Reconnected { resumed: r } => {
                assert!(r, "resume_seq was within the replay buffer; expected resumed");
                resumed += 1;
            }
            PaneOutput::Closed(_) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    chaos.await.unwrap();
    assert!(reconnecting >= 1 && resumed >= 1, "drops={reconnecting} resumes={resumed}");
    assert_eq!(out, d.pane_history(pane.id), "client output != daemon output");
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1500);
    for (i, l) in lines.iter().enumerate() {
        assert_eq!(*l, format!("line-{}", i + 1));
    }
    assert!(hc.stats().connects >= 2);
    assert!(conn.streams.load(Ordering::SeqCst) >= 2);
}

/// Resume point fell out of the replay buffer → Reset(snapshot), then live.
#[tokio::test]
async fn snapshot_when_resume_seq_is_gone() {
    let d = FakeDaemon::new(FakeOpts { replay_cap: 1024, ..Default::default() });
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn.clone(), u, opts()).await.unwrap();
    let s = session(&hc, "snap").await;
    let (pane, mut ap) = hc.spawn(&cmd(s.id, "echo first; sleep 30")).await.unwrap();
    loop {
        if let PaneOutput::Data { bytes, .. } = ap.recv().await.unwrap() {
            if bytes.ends_with(b"first\n") {
                break;
            }
        }
    }
    // keep the reconnect away while 4 KiB are written (2 failed attempts)
    for _ in 0..3 {
        conn.fail_with(Failure::exit("stream", 255, "ssh: connect to host fake: Connection refused"));
    }
    d.drop_connections();
    d.pane_output(pane.id, &[b'z'; 4096]);
    let mut saw_reset = None;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ap.recv()).await.unwrap().unwrap() {
            PaneOutput::Reset(snap) => saw_reset = Some(snap),
            PaneOutput::Reconnected { resumed } => {
                assert!(!resumed);
                break;
            }
            _ => {}
        }
    }
    let snap = saw_reset.expect("Reset before Reconnected");
    assert_eq!(snap.seq, d.pane_end_seq(pane.id).unwrap());
    assert_eq!(ap.next_seq(), Some(snap.seq));
    assert!(hc.stats().retries >= 3);
    // live data continues at snap.seq
    d.pane_output(pane.id, b"after");
    loop {
        if let PaneOutput::Data { seq, bytes } = ap.recv().await.unwrap() {
            assert_eq!((seq, &bytes[..]), (snap.seq, &b"after"[..]));
            break;
        }
    }
}

/// token expired → Reauth → prepare re-runs → reconnected.
#[tokio::test]
async fn reauth_reruns_prepare() {
    let d = FakeDaemon::default();
    let mut c = FakeConnector::new(d.clone());
    c.prepare_key = Some("reauth-test".into());
    let conn = Arc::new(c);
    let (s, u) = ui();
    let hc = HostConn::connect("corp", conn.clone(), u, opts()).await.unwrap();
    assert_eq!(conn.prepares.load(Ordering::SeqCst), 1);
    let mut st = hc.state();
    conn.fail_with(Failure::exit("stream", 255, "corp-ssh: token expired; re-authenticate (run corp-vpn up and enter a new OTP)"));
    d.drop_connections();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            st.changed().await.unwrap();
            if matches!(*st.borrow(), ConnState::Connected(_)) && conn.prepares.load(Ordering::SeqCst) == 2 {
                break;
            }
        }
    })
    .await
    .expect("no reauth reconnect");
    let stats = hc.stats();
    assert_eq!(stats.reauths, 1);
    assert_eq!(stats.last_class.as_deref(), Some("Reauth"));
    assert!(s.events().iter().any(|e| e.contains("re-authenticating")), "{:?}", s.events());
    // still usable
    session(&hc, "after-reauth").await;
}

/// Fatal → Failed state, panes told.
#[tokio::test]
async fn fatal_gives_up() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn.clone(), u, opts()).await.unwrap();
    let s = session(&hc, "fatal").await;
    let (_p, mut ap) = hc.spawn(&cmd(s.id, "sleep 30")).await.unwrap();
    conn.fail_with(Failure::exit("stream", 255, "dev@fake: Permission denied (publickey)."));
    d.drop_connections();
    let mut failed = false;
    while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(5), ap.recv()).await {
        if let PaneOutput::Failed(why) = o {
            assert!(why.contains("Permission denied"), "{why}");
            failed = true;
            break;
        }
    }
    assert!(failed);
    assert!(matches!(&*hc.state().borrow(), ConnState::Failed(w) if w.contains("Permission denied")));
}

/// Initial connect retries Retry-class failures; Fatal fails immediately.
#[tokio::test]
async fn initial_connect_classification() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    conn.fail_with(Failure::exit("stream", 255, "Connection timed out during banner exchange"));
    conn.fail_with(Failure::exit("stream", 255, "Connection timed out during banner exchange"));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn.clone(), u.clone(), opts()).await.unwrap();
    assert_eq!(hc.stats().retries, 2);

    let conn = Arc::new(FakeConnector::new(d.clone()));
    for _ in 0..3 {
        conn.fail_with(Failure::exit("stream", 255, "Connection timed out during banner exchange"));
    }
    assert!(HostConn::connect("fake", conn, u.clone(), opts()).await.is_err(), "3 attempts max");

    let conn = Arc::new(FakeConnector::new(d.clone()));
    conn.fail_with(Failure::exit("stream", 255, "Host key verification failed."));
    let e = HostConn::connect("fake", conn.clone(), u, opts()).await.err().unwrap();
    assert!(e.stderr.contains("Host key"));
    assert_eq!(conn.streams.load(Ordering::SeqCst), 0);
}

/// Subscriptions are re-sent after reconnect.
#[tokio::test]
async fn resubscribes_after_reconnect() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn.clone(), u.clone(), opts()).await.unwrap();
    hc.subscribe(&["session.*".into()]).await.unwrap();
    let mut ev = hc.events();
    let mut st = hc.state();
    d.drop_connections();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            st.changed().await.unwrap();
            if matches!(*st.borrow(), ConnState::Connected(_)) && hc.stats().connects == 2 {
                break;
            }
        }
    })
    .await
    .unwrap();
    // a different client creates a session; our (new) connection gets the event
    let other = HostConn::connect("other", Arc::new(FakeConnector::new(d.clone())), u, opts()).await.unwrap();
    session(&other, "from-other").await;
    let e = loop {
        let e = tokio::time::timeout(Duration::from_secs(3), ev.recv()).await.unwrap().unwrap();
        if e.topic == "session.changed" {
            break e;
        }
    };
    assert_eq!(e.decode::<t::SessionChanged>().unwrap().session.unwrap().name, "from-other");
}

/// Hosts sharing a connector share one prepare.
#[tokio::test]
async fn shared_prepare_across_hosts() {
    let d = FakeDaemon::default();
    let mk = || {
        let mut c = FakeConnector::new(d.clone());
        c.prepare_key = Some("shared-corp".into());
        Arc::new(c)
    };
    let (a, b) = (mk(), mk());
    let (_s, u) = ui();
    let (h1, h2) = tokio::join!(HostConn::connect("a", a.clone(), u.clone(), opts()), HostConn::connect("b", b.clone(), u, opts()));
    h1.unwrap();
    h2.unwrap();
    assert_eq!(a.prepares.load(Ordering::SeqCst) + b.prepares.load(Ordering::SeqCst), 1);
}

/// Input and resize go to the current connection; resize is re-applied after reconnect.
#[tokio::test]
async fn input_and_detach() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    let hc = HostConn::connect("fake", conn, u, opts()).await.unwrap();
    let s = session(&hc, "sh").await;
    let mut p = PaneSpawnParams { kind: PaneKind::Shell, argv: None, ..cmd(s.id, "") };
    p.argv = None;
    let (pane, mut ap) = hc.spawn(&p).await.unwrap();
    ap.resize(100, 30).await.unwrap();
    ap.input(b"echo hi there\r").await.unwrap();
    let mut text = String::new();
    while !text.contains("hi there\r\n$ ") {
        if let PaneOutput::Data { bytes, .. } = tokio::time::timeout(Duration::from_secs(3), ap.recv()).await.unwrap().unwrap() {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    ap.detach().await.unwrap();
    // reattach from a fresh attach: snapshot shows the earlier output
    let mut ap2 = hc.attach(pane.id, None).await.unwrap();
    match ap2.recv().await.unwrap() {
        PaneOutput::Reset(snap) => assert!(String::from_utf8_lossy(&snap.bytes).contains("hi there")),
        other => panic!("{other:?}"),
    }
}

/// R-AUTOCONNECT: Retry-class failures after a drop have no attempt cap — the
/// supervisor keeps going at the backoff cap until the host is back.
#[tokio::test]
async fn retry_class_reconnect_has_no_attempt_cap() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (s, u) = ui();
    let o = ConnectOpts { backoff: Backoff::new(Duration::from_millis(1), Duration::from_millis(2)).exact(), ..opts() };
    assert_eq!(o.reconnect_deadline, None, "default: retry forever");
    let hc = HostConn::connect("fake", conn.clone(), u, o).await.unwrap();
    // far more failures than initial_attempts / max_reauth
    for _ in 0..150 {
        conn.fail_with(Failure::exit("stream", 255, "ssh: connect to host atlas port 22: Connection refused"));
    }
    let mut st = hc.state();
    d.drop_connections();
    let t = std::time::Instant::now();
    loop {
        if matches!(&*st.borrow_and_update(), ConnState::Connected(_)) && hc.stats().retries >= 150 {
            break;
        }
        assert!(!matches!(&*st.borrow(), ConnState::Failed(_)), "gave up: {:?}", hc.stats());
        assert!(t.elapsed() < Duration::from_secs(20), "stuck: {:?}", hc.stats());
        let _ = tokio::time::timeout(Duration::from_millis(200), st.changed()).await;
    }
    assert_eq!(hc.stats().retries, 150);
    assert_eq!(s.events().iter().filter(|e| *e == "before_reconnect").count(), 151);
    assert_eq!(hc.stats().connects, 2);
}

/// `kick()` (mobile `network_changed()` / `resume()`): a reconnect sleeping in
/// a long backoff dials right away instead of waiting the delay out.
#[tokio::test]
async fn kick_cuts_the_backoff_short() {
    let d = FakeDaemon::default();
    let conn = Arc::new(FakeConnector::new(d.clone()));
    let (_s, u) = ui();
    // first retry waits 30 s: only a kick reconnects within the test's deadline
    let o = ConnectOpts { backoff: Backoff::new(Duration::from_secs(30), Duration::from_secs(60)).exact(), healthy_after: Duration::from_secs(3600), ..opts() };
    let hc = HostConn::connect("fake", conn.clone(), u, o).await.unwrap();
    let mut st = hc.state();
    d.drop_connections();
    let t = std::time::Instant::now();
    // wait until the supervisor is in its backoff sleep
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(&*st.borrow_and_update(), ConnState::Reconnecting { .. }) {
            st.changed().await.unwrap();
        }
    })
    .await
    .expect("reconnecting");
    tokio::time::sleep(Duration::from_millis(100)).await;
    hc.kick();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(&*st.borrow_and_update(), ConnState::Connected(_)) {
            st.changed().await.unwrap();
        }
    })
    .await
    .expect("kick must reconnect without waiting the 30 s backoff");
    assert!(t.elapsed() < Duration::from_secs(10));
    assert_eq!(hc.stats().connects, 2);
    hc.kick(); // connected: no effect
    assert!(matches!(&*hc.state().borrow(), ConnState::Connected(_)));
}
