//! Regression tests for REVIEW-1 findings in mmux-core:
//! F3 incompatible → re-bootstrap, F4 upgrade verified, F9 proactive
//! session_ttl, F11 dropped views, F12 backoff across drops, F17 call/close race,
//! welcome proto mismatch.

use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

use mmux_core::{
    bootstrap::{self, BootstrapOpts, Policy},
    conn::{
        fake::{FakeConnector, FakeDaemon, FakeOpts},
        Backoff, Client, ClientOpts, ConnError, ConnState, ConnectOpts, HostConn,
    },
    connector::{classify, ui::ScriptedUi, Ui},
};
use mmux_proto::{
    handshake::{Hello, Welcome},
    harness,
    ids::ClientId,
    methods::{m, Empty, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
    PROTO_VERSION,
};

fn opts() -> ConnectOpts {
    ConnectOpts { bootstrap: None, backoff: Backoff::new(Duration::from_millis(5), Duration::from_millis(40)), ..Default::default() }
}

fn ui() -> Ui { Arc::new(ScriptedUi::default()) }

async fn wait_state(hc: &HostConn, f: impl Fn(&ConnState) -> bool, secs: u64) -> ConnState {
    let mut rx = hc.state();
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let s = rx.borrow_and_update().clone();
            if f(&s) {
                return s;
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("state: {:?}", hc.state().borrow().clone()))
}

fn incompatible_daemon() -> FakeDaemon { FakeDaemon::new(FakeOpts { proto: PROTO_VERSION + 1, ..Default::default() }) }

/// A welcome that carries another proto (no err.incompatible) is rejected too.
#[tokio::test]
async fn welcome_proto_mismatch_is_incompatible() {
    let (ca, sa) = tokio::io::duplex(1 << 16);
    let t = tokio::spawn(async move { Client::connect(ca, Hello::new("t", ClientId::new(), &[]), ClientOpts::default()).await });
    let mut srv = harness::Peer::new(harness::framed(sa));
    let req = srv.next_request().await.unwrap();
    srv.respond::<m::Hello>(req.id, Ok(&Welcome { proto: PROTO_VERSION + 7, ..Default::default() })).await.unwrap();
    assert!(matches!(t.await.unwrap(), Err(ConnError::Incompatible(_))));
}

/// F3: first connect to an incompatible daemon re-bootstraps (restart onto
/// the installed binary) once, then connects.
#[tokio::test]
async fn incompatible_daemon_is_rebootstrapped() {
    let d = incompatible_daemon();
    let c = Arc::new(FakeConnector::new(d.clone()));
    *c.restart_to.lock().unwrap() = Some((PROTO_VERSION, "0.1.0".into()));
    let hc = HostConn::connect("h", c.clone(), ui(), opts()).await.unwrap();
    assert_eq!(c.restarts.load(Ordering::SeqCst), 1);
    assert_eq!(hc.stats().rebootstraps, 1);
    assert_eq!(c.streams.load(Ordering::SeqCst), 2);
    hc.call::<m::HostInfo>(&Empty {}).await.unwrap();
}

/// F3: still incompatible after the re-bootstrap → Fatal, no retry loop
/// (bounded attempts), on first connect and after a drop.
#[tokio::test]
async fn incompatible_twice_is_fatal_without_loop() {
    let d = incompatible_daemon();
    let c = Arc::new(FakeConnector::new(d.clone()));
    let e = HostConn::connect("h", c.clone(), ui(), opts()).await.err().expect("must fail");
    assert_eq!(e.stage, classify::STAGE_INCOMPATIBLE);
    assert_eq!(c.restarts.load(Ordering::SeqCst), 1);
    assert_eq!(c.streams.load(Ordering::SeqCst), 2);

    // reconnect path: daemon replaced by an incompatible one mid-session
    let d = FakeDaemon::default();
    let c = Arc::new(FakeConnector::new(d.clone()));
    let hc = HostConn::connect("h", c.clone(), ui(), opts()).await.unwrap();
    d.set_daemon(PROTO_VERSION + 1, "9.0.0");
    d.drop_connections();
    let st = wait_state(&hc, |s| matches!(s, ConnState::Failed(_)), 5).await;
    assert!(format!("{st:?}").contains("incompatible"), "{st:?}");
    let n = c.streams.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(c.streams.load(Ordering::SeqCst), n, "still retrying");
    assert_eq!(c.restarts.load(Ordering::SeqCst), 1);
}

/// F3: after a drop, an incompatible daemon is re-bootstrapped and the
/// session continues.
#[tokio::test]
async fn incompatible_after_drop_rebootstraps_and_reconnects() {
    let d = FakeDaemon::default();
    let c = Arc::new(FakeConnector::new(d.clone()));
    let hc = HostConn::connect("h", c.clone(), ui(), opts()).await.unwrap();
    d.set_daemon(PROTO_VERSION + 1, "9.0.0");
    *c.restart_to.lock().unwrap() = Some((PROTO_VERSION, "0.1.0".into()));
    d.drop_connections();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_state(&hc, |s| matches!(s, ConnState::Connected(_)), 5).await;
    assert_eq!(c.restarts.load(Ordering::SeqCst), 1);
    hc.call::<m::HostInfo>(&Empty {}).await.unwrap();
}

/// Remote fake whose exec runs locally with HOME = tmp, dist + embedded hash for this machine.
fn remote_setup(installed_version: Option<&str>) -> (tempfile::TempDir, BootstrapOpts) {
    let d = tempfile::tempdir().unwrap();
    let uname = String::from_utf8(std::process::Command::new("uname").arg("-sm").output().unwrap().stdout).unwrap();
    let triple = bootstrap::triples_for(uname.trim())[0];
    let bin = b"#!/bin/sh\necho mmuxd 0.2.0\n";
    std::fs::create_dir_all(d.path().join("dist").join(triple)).unwrap();
    std::fs::write(d.path().join("dist").join(triple).join(bootstrap::DIST_BIN), bin).unwrap();
    std::fs::create_dir_all(d.path().join("home/.local/bin")).unwrap();
    if let Some(v) = installed_version {
        let p = d.path().join("home/.local/bin/mmuxd");
        std::fs::write(&p, format!("#!/bin/sh\necho mmuxd {v}\n")).unwrap();
        std::process::Command::new("chmod").arg("755").arg(&p).status().unwrap();
    }
    let o = BootstrapOpts {
        policy: Policy::Auto,
        dist: d.path().join("dist"),
        version: "0.2.0".into(),
        register_service: false,
        trusted: vec![(triple.into(), bootstrap::sha256_hex(bin))],
        host: String::new(),
    };
    (d, o)
}

/// F4: after install the running daemon must report the new version; a
/// restart that left the old daemon running is a Fatal `upgrade` failure.
#[tokio::test]
async fn upgrade_is_verified_against_running_daemon() {
    // install works, restart brings up 0.2.0 → ok
    let (dir, b) = remote_setup(None);
    let d = FakeDaemon::new(FakeOpts { daemon_version: "0.1.0".into(), ..Default::default() });
    let mut fc = FakeConnector::new(d.clone());
    fc.remote = true;
    fc.home = Some(dir.path().join("home"));
    *fc.restart_to.lock().unwrap() = Some((PROTO_VERSION, "0.2.0".into()));
    let c = Arc::new(fc);
    let hc = HostConn::connect("h", c.clone(), ui(), ConnectOpts { bootstrap: Some(b), ..opts() }).await.unwrap();
    assert_eq!(c.restarts.load(Ordering::SeqCst), 1);
    assert!(dir.path().join("home/.local/bin/mmuxd").exists());
    hc.close();

    // restart did nothing: daemon still 0.1.0 → Fatal, not retried
    let (dir, b) = remote_setup(None);
    let d = FakeDaemon::new(FakeOpts { daemon_version: "0.1.0".into(), ..Default::default() });
    let mut fc = FakeConnector::new(d.clone());
    fc.remote = true;
    fc.home = Some(dir.path().join("home"));
    let c = Arc::new(fc);
    let e = HostConn::connect("h", c.clone(), ui(), ConnectOpts { bootstrap: Some(b), ..opts() }).await.err().unwrap();
    assert_eq!(e.stage, classify::STAGE_UPGRADE, "{e}");
    assert!(e.message.contains("still 0.1.0"), "{e}");
    assert_eq!(c.streams.load(Ordering::SeqCst), 1);
}

/// F3 + F4 remote: an up-to-date install but an incompatible running daemon
/// → reinstall (policy always) + upgrade, then the version is verified.
#[tokio::test]
async fn remote_incompatible_reinstalls_and_verifies() {
    let (dir, b) = remote_setup(Some("0.2.0"));
    let d = FakeDaemon::new(FakeOpts { proto: PROTO_VERSION + 1, daemon_version: "0.1.0".into(), ..Default::default() });
    let mut fc = FakeConnector::new(d.clone());
    fc.remote = true;
    fc.home = Some(dir.path().join("home"));
    *fc.restart_to.lock().unwrap() = Some((PROTO_VERSION, "0.2.0".into()));
    let c = Arc::new(fc);
    let hc = HostConn::connect("h", c.clone(), ui(), ConnectOpts { bootstrap: Some(b), ..opts() }).await.unwrap();
    assert_eq!((hc.stats().rebootstraps, c.restarts.load(Ordering::SeqCst)), (1, 1));
    // reinstalled from dist (the 0.2.0 stub that was there got replaced by the dist copy)
    let got = std::fs::read(dir.path().join("home/.local/bin/mmuxd")).unwrap();
    assert_eq!(got, b"#!/bin/sh\necho mmuxd 0.2.0\n");
}

/// F9: prepare re-runs before session_ttl runs out, with no drop.
#[tokio::test]
async fn session_ttl_refreshes_proactively() {
    let d = FakeDaemon::default();
    let mut fc = FakeConnector::new(d.clone());
    fc.prepare_key = Some(format!("ttl-{}", std::process::id()));
    fc.ttl = Some(Duration::from_millis(300));
    let c = Arc::new(fc);
    let hc = HostConn::connect("h", c.clone(), ui(), opts()).await.unwrap();
    assert_eq!(c.prepares.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let n = c.prepares.load(Ordering::SeqCst);
    assert!(n >= 3, "only {n} prepares");
    assert!(hc.stats().refreshes >= 2);
    assert_eq!(c.streams.load(Ordering::SeqCst), 1, "refresh must not reconnect");
    hc.close();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let m = c.prepares.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(c.prepares.load(Ordering::SeqCst), m, "refresher outlived close()");
}

/// W10 (matrix case b flake): the session_ttl refresher must not run
/// `prepare` while the reconnect loop owns the connection. Before the fix a
/// refresh during Reconnecting re-ran the before-steps, which in the corp
/// harness deleted the expired-token marker before the reconnect could fail
/// on it, so no reauth happened (reauths=0, connects=2).
#[tokio::test]
async fn session_ttl_refresh_pauses_while_reconnecting() {
    let d = FakeDaemon::default();
    let mut fc = FakeConnector::new(d.clone());
    fc.prepare_key = Some(format!("ttl-rc-{}", std::process::id()));
    fc.ttl = Some(Duration::from_millis(200));
    let c = Arc::new(fc);
    let o = ConnectOpts { backoff: Backoff::new(Duration::from_millis(1500), Duration::from_millis(1500)).exact(), ..opts() };
    let hc = HostConn::connect("h", c.clone(), ui(), o).await.unwrap();
    // refreshes run while connected
    tokio::time::timeout(Duration::from_secs(3), async {
        while hc.stats().refreshes < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no refresh while connected");
    d.drop_connections();
    wait_state(&hc, |s| matches!(s, ConnState::Reconnecting { .. }), 3).await;
    let (p0, r0) = (c.prepares.load(Ordering::SeqCst), hc.stats().refreshes);
    // ~5 refresher ticks (180 ms) inside the 1.5 s backoff
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(matches!(*hc.state().borrow(), ConnState::Reconnecting { .. }), "reconnected too early for the test");
    assert_eq!((c.prepares.load(Ordering::SeqCst), hc.stats().refreshes), (p0, r0), "refresher ran prepare while reconnecting");
    // and resumes once connected again
    wait_state(&hc, |s| matches!(s, ConnState::Connected(_)), 5).await;
    let r1 = hc.stats().refreshes;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(hc.stats().refreshes > r1, "refresher did not resume after reconnect");
    hc.close();
}

/// F11: a view dropped without detach() detaches on the daemon (CLOSE) and
/// is not re-attached after a reconnect.
#[tokio::test]
async fn dropped_view_detaches_and_is_not_reattached() {
    let d = FakeDaemon::default();
    let c = Arc::new(FakeConnector::new(d.clone()));
    let hc = HostConn::connect("h", c.clone(), ui(), opts()).await.unwrap();
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "s".into(), worktree: None, cwd: None }).await.unwrap();
    let p = PaneSpawnParams {
        session: s.id,
        kind: PaneKind::Command,
        argv: Some(vec!["sh".into(), "-c".into(), "sleep 5".into()]),
        cwd: None,
        env: None,
        size: Size { cols: 80, rows: 24 },
        private: false,
    };
    let (_pane, ap) = hc.spawn(&p).await.unwrap();
    let (_pane2, ap2) = hc.spawn(&p).await.unwrap();
    assert_eq!(hc.attached().len(), 2);
    drop(ap);
    assert_eq!(hc.attached(), vec![ap2.pane]);
    tokio::time::timeout(Duration::from_secs(2), async {
        while d.closes.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no CLOSE sent for the dropped view");
    d.drop_connections();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_state(&hc, |s| matches!(s, ConnState::Connected(_)), 5).await;
    assert_eq!(hc.attached(), vec![ap2.pane]);
    // explicit detach: pane.detach only, no extra CLOSE echo from the client side
    ap2.detach().await.unwrap();
    assert!(hc.attached().is_empty());
}

/// F12: a connection that drops right after connecting keeps backing off
/// (no 250 ms storm); one that stayed healthy resets.
#[tokio::test]
async fn backoff_persists_across_flapping_drops() {
    async fn flap(healthy_after: Duration) -> Duration {
        let d = FakeDaemon::default();
        let c = Arc::new(FakeConnector::new(d.clone()));
        let o = ConnectOpts {
            backoff: Backoff::new(Duration::from_millis(20), Duration::from_secs(2)).exact(),
            healthy_after,
            ..opts()
        };
        let hc = HostConn::connect("h", c.clone(), ui(), o).await.unwrap();
        let t = Instant::now();
        for i in 1..=5u32 {
            d.drop_connections();
            tokio::time::timeout(Duration::from_secs(5), async {
                while hc.stats().connects < i + 1 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
        }
        t.elapsed()
    }
    let flapping = flap(Duration::from_secs(10)).await; // 20+40+80+160+320 ms
    assert!(flapping >= Duration::from_millis(550), "{flapping:?}");
    let healthy = flap(Duration::ZERO).await; // 5 × 20 ms
    assert!(healthy < Duration::from_millis(400), "{healthy:?}");
}

/// F17: calls racing a close fail fast instead of waiting the call timeout.
#[tokio::test]
async fn calls_racing_close_fail_fast() {
    for _ in 0..20 {
        let d = FakeDaemon::default();
        let (a, b) = tokio::io::duplex(1 << 16);
        d.serve(b);
        let (c, _) = Client::connect(a, Hello::new("t", ClientId::new(), &[]), ClientOpts::default()).await.unwrap();
        let t = Instant::now();
        let calls: Vec<_> = (0..50)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.call::<m::HostInfo>(&Empty {}).await })
            })
            .collect();
        c.shutdown("bye");
        for h in calls {
            let _ = h.await.unwrap();
        }
        assert!(t.elapsed() < Duration::from_secs(3), "a call waited for the timeout");
    }
}
