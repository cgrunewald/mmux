//! H2: the daemon over QUIC. Same protocol, sessions and resume_seq as the
//! unix socket; mTLS pins instead of the peer-uid check; migration keeps the
//! pane stream going without a resync.

mod common;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use common::*;
use mmux_proto::methods::{m, AttachStart, Empty, PaneAttachParams};
use mmux_quic::{AuthorizedClients, ClientOpts, Fingerprint, Identity, QuicStream};
use mmuxd::testclient::TestClient;

struct Q {
    env: Env,
    addr: SocketAddr,
    server_fp: Fingerprint,
    client: Identity,
    qdir: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

/// In-process daemon + QUIC listener; one client identity paired.
async fn start_quic() -> Q {
    let env = start().await;
    let dir = tmpdir();
    let qdir = dir.path().join("quic");
    let l = Arc::new(mmuxd::quic::bind("127.0.0.1:0".parse().unwrap(), &qdir).unwrap());
    let addr = l.local_addr().unwrap();
    tokio::spawn(mmuxd::quic::serve(env.daemon.clone(), l, qdir.clone()));
    let server_fp = Identity::load(&qdir, "server").unwrap().fingerprint();
    let client = Identity::generate("client").unwrap();
    AuthorizedClients::authorize(&AuthorizedClients::path(&qdir), client.fingerprint(), "test").unwrap();
    Q { env, addr, server_fp, client, qdir, _dir: dir }
}

impl Q {
    /// QUIC + stream as `id` (no hello).
    async fn raw(&self, id: &Identity) -> Result<TestClient<QuicStream>, mmux_quic::QuicError> {
        Ok(TestClient::new(mmux_quic::connect(&self.addr.to_string(), &ClientOpts::new(id.clone(), self.server_fp)).await?))
    }

    fn token(&self, label: &str, ttl: Duration) -> String { mmux_quic::pairing::PairTokens::create(&self.qdir, label, ttl, "client").unwrap().0 }

    async fn quic_client(&self) -> TestClient<QuicStream> {
        let st = mmux_quic::connect(&self.addr.to_string(), &ClientOpts::new(self.client.clone(), self.server_fp)).await.unwrap();
        let mut c = TestClient::new(st);
        c.hello().await.unwrap();
        c
    }
}

#[tokio::test]
async fn quic_client_shares_sessions_with_socket_clients() {
    let q = start_quic().await;
    let mut a = q.quic_client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("while read l; do echo \"got:$l\"; done"), (80, 24)).await;
    a.input(p.channel, b"over-quic\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).contains("got:over-quic")).await, "{}", a.text(p.channel));
    // the same pane over the unix socket
    let mut u = q.env.client().await;
    let sessions = u.ok::<m::SessionList>(&Empty {}).await;
    assert!(sessions.sessions.iter().any(|x| x.id == s), "QUIC-created session visible on the socket");
    let r = u.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    u.credit(r.channel, 256 * 1024).await.unwrap();
    u.input(r.channel, b"from-socket\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).contains("got:from-socket")).await, "QUIC client sees socket input");
    assert_eq!(a.chan(p.channel).gaps, 0);
}

#[tokio::test]
async fn quic_reconnect_resumes_by_seq() {
    let q = start_quic().await;
    let mut a = q.quic_client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("while read l; do echo \"got:$l\"; done"), (80, 24)).await;
    a.input(p.channel, b"one\r").await.unwrap();
    assert!(a.wait_until(T, |c| c.text(p.channel).contains("got:one")).await);
    let seen = a.chan(p.channel).next_seq.unwrap();
    drop(a); // connection gone
    // output while away (via the socket)
    let mut u = q.env.client().await;
    let r = u.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: None }).await;
    u.credit(r.channel, 256 * 1024).await.unwrap();
    u.input(r.channel, b"missed\r").await.unwrap();
    assert!(u.wait_until(T, |c| c.text(r.channel).contains("got:missed")).await);
    // new QUIC connection: resume_seq replays exactly what was missed
    let mut b = q.quic_client().await;
    let r = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: p.pane.id, resume_seq: Some(seen) }).await;
    assert_eq!(r.start, AttachStart::Resumed { seq: seen });
    b.credit(r.channel, 256 * 1024).await.unwrap();
    assert!(b.wait_until(T, |c| c.text(r.channel).contains("got:missed")).await);
    assert!(!b.text(r.channel).contains("got:one"), "nothing before resume_seq is replayed");
    assert_eq!(b.chan(r.channel).gaps, 0);
}

#[tokio::test]
async fn migration_keeps_the_pane_stream_without_resync() {
    let q = start_quic().await;
    let mut a = q.quic_client().await;
    let s = session(&mut a, None).await;
    let p = spawn(&mut a, s, sh("i=0; while [ $i -lt 600 ]; do i=$((i+1)); echo line-$i; sleep 0.005; done; echo END"), (80, 24)).await;
    assert!(a.wait_until(T, |c| c.text(p.channel).contains("line-50")).await);
    let conn = a.io.get_ref().connection().clone();
    for hop in 0..3 {
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        a.io.get_ref().rebind(sock).unwrap();
        let want = format!("line-{}", 150 * (hop + 1));
        assert!(a.wait_until(T, |c| c.text(p.channel).contains(&want)).await, "stream stalled after hop {hop}");
    }
    assert!(a.wait_until(Duration::from_secs(30), |c| c.text(p.channel).contains("END")).await);
    let text = a.text(p.channel);
    for i in 1..=600 {
        assert_eq!(text.matches(&format!("line-{i}\r\n")).count(), 1, "line-{i} exactly once");
    }
    let ch = a.chan(p.channel);
    assert_eq!(ch.gaps, 0, "DATA seq contiguous");
    assert!(ch.resyncs.is_empty(), "no resync: the same connection carried on");
    assert!(conn.close_reason().is_none());
}

#[tokio::test]
async fn unpaired_and_wrong_pin_never_reach_the_protocol() {
    let q = start_quic().await;
    // unpaired client cert
    let stranger = Identity::generate("stranger").unwrap();
    let r = async {
        let st = mmux_quic::connect(&q.addr.to_string(), &ClientOpts::new(stranger, q.server_fp)).await?;
        let mut c = TestClient::new(st);
        c.hello().await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        anyhow::Ok(())
    };
    let e = tokio::time::timeout(T, r).await.unwrap().expect_err("unpaired client must not get a welcome");
    println!("unpaired: {e:#}");
    // wrong server pin
    let bad = Identity::generate("x").unwrap().fingerprint();
    let e = match mmux_quic::connect(&q.addr.to_string(), &ClientOpts::new(q.client.clone(), bad)).await {
        Err(e) => e,
        Ok(_) => panic!("wrong pin connected"),
    };
    assert!(matches!(e, mmux_quic::QuicError::PinMismatch { .. }), "{e}");
    // the daemon is still fine for the paired client
    let mut ok = q.quic_client().await;
    let _ = ok.ok::<m::SessionList>(&Empty {}).await;
}

/// The real binary: `quic-pair` then `serve --quic`.
#[tokio::test]
async fn binary_quic_pair_and_serve_flag() {
    let dir = tmpdir();
    let home = dir.path();
    let bin = env!("CARGO_BIN_EXE_mmuxd");
    let run = |args: &[&str]| {
        let o = std::process::Command::new(bin).args(args).env("HOME", home).env("XDG_CONFIG_HOME", home.join("cfg")).env_remove("MMUX_QUIC_LISTEN").output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    };
    let blob = run(&["quic-pair"]);
    assert!(blob.starts_with("mmux-quic:v1:sha256:"), "{blob}");
    let client = Identity::generate("c").unwrap();
    let out = run(&["quic-pair", "--authorize", &client.fingerprint().to_string(), "--label", "test"]);
    assert!(out.starts_with("authorized"), "{out}");
    let port = free_udp_port();
    let sock = home.join("run/mmuxd.sock");
    let mut child = tokio::process::Command::new(bin)
        .args(["serve", "--socket", sock.to_str().unwrap(), "--quic", &format!("127.0.0.1:{port}")])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("cfg"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env_remove("MMUX_QUIC_LISTEN")
        .env("SHELL", "/bin/sh")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    mmuxd::bridge::wait_for_socket(&sock, T).await.unwrap();
    let opts = ClientOpts::new(client, blob.parse().unwrap());
    let mut c = None;
    for _ in 0..50 {
        if let Ok(st) = mmux_quic::connect(&format!("127.0.0.1:{port}"), &opts).await {
            c = Some(TestClient::new(st));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut c = c.expect("QUIC connect to the serve --quic daemon");
    let w = c.hello().await.unwrap();
    assert!(w.has_cap("resume"));
    let _ = c.ok::<m::SessionList>(&Empty {}).await;
    drop(c);
    unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) };
    let st = tokio::time::timeout(T, child.wait()).await.unwrap().unwrap();
    assert!(st.success(), "{st:?}");
}

#[test]
fn daemon_toml_quic_section() {
    let c = mmuxd::config::DaemonConfig::parse("[quic]\nlisten = \"0.0.0.0:7787\"\ndir = \"~/q\"\n").unwrap();
    assert_eq!(c.quic.listen.as_deref(), Some("0.0.0.0:7787"));
    assert!(mmuxd::quic::dir(&c.quic).ends_with("q"));
    assert_eq!(mmuxd::config::DaemonConfig::parse("").unwrap().quic.listen, None, "off by default");
}

/// The real binary: a running daemon (no QUIC) with a live pane gets QUIC
/// from `quic-provision` (daemon.toml + SIGHUP), without a restart: same pid,
/// the pane's process keeps running, and the pinned client connects.
#[tokio::test]
async fn quic_provision_enables_the_listener_on_a_running_daemon() {
    let dir = tmpdir();
    let home = dir.path();
    let bin = env!("CARGO_BIN_EXE_mmuxd");
    let sock = home.join("run/mmux/mmuxd.sock");
    let envs = |c: &mut std::process::Command| {
        c.env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("cfg"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", home.join("run"))
            .env("TEST_EXIT_WITH_PID", std::process::id().to_string())
            .env("SHELL", "/bin/sh")
            .env("MMUX_TEST_IFADDRS", home.join("ifaddrs"))
            .env("MMUX_TEST_TAILNET_RANGES", "127.0.0.0/8")
            .env("MMUX_TAILSCALE_CLI", "")
            .env_remove("MMUX_QUIC_LISTEN")
            .env_remove("MMUX_SOCKET");
    };
    std::fs::write(home.join("ifaddrs"), "en0 192.168.1.5\nutun4 127.0.0.1\n").unwrap();
    let mut c = std::process::Command::new(bin);
    c.args(["serve", "--daemonize", "--socket", sock.to_str().unwrap()]);
    envs(&mut c);
    assert!(c.status().unwrap().success());
    mmuxd::bridge::wait_for_socket(&sock, T).await.unwrap();
    let pid = std::fs::read_to_string(sock.with_extension("pid")).unwrap().trim().to_owned();
    let st = mmuxd::quic::DaemonQuicStatus::read(&sock).expect("status file with the reload marker");
    assert!(st.reload && st.addr.is_none(), "{st:?}");
    // a live pane
    let mut u = TestClient::new(tokio::net::UnixStream::connect(&sock).await.unwrap());
    u.hello().await.unwrap();
    let s = session(&mut u, None).await;
    let p = spawn(&mut u, s, sh("while read l; do echo \"got:$l\"; done"), (80, 24)).await;
    u.input(p.channel, b"before\r").await.unwrap();
    assert!(u.wait_until(T, |c| c.text(p.channel).contains("got:before")).await);

    let client = Identity::generate("mac").unwrap();
    let port = free_udp_port();
    let provision = || {
        let mut c = std::process::Command::new(bin);
        c.args(["quic-provision", "--authorize", &client.fingerprint().to_string(), "--label", "mac", "--port", &port.to_string(), "--socket", sock.to_str().unwrap()]);
        envs(&mut c);
        let o = c.output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<mmux_quic::ProvisionReport>(&o.stdout).unwrap()
    };
    let rep = provision();
    assert!(rep.listening, "{rep:?}");
    assert_eq!(rep.authorized, Some(true));
    assert_eq!((rep.listen.clone(), rep.tailnet.clone(), rep.bound.clone()), (Some(format!("tailnet:{port}")), vec!["127.0.0.1".to_owned()], vec![format!("127.0.0.1:{port}")]), "Tailscale address only");
    assert_eq!(rep.port, Some(port));
    assert_eq!(std::fs::read_to_string(sock.with_extension("pid")).unwrap().trim(), pid, "same daemon: no restart");
    // the pane survived and the socket client is still connected
    u.input(p.channel, b"after\r").await.unwrap();
    assert!(u.wait_until(T, |c| c.text(p.channel).contains("got:after")).await, "pane alive after provisioning");
    // QUIC to the same daemon sees the same pane
    let fp: Fingerprint = rep.fingerprint.parse().unwrap();
    let st = mmux_quic::connect(&format!("127.0.0.1:{port}"), &ClientOpts::new(client.clone(), fp)).await.expect("QUIC over the tailnet address");
    let mut q = TestClient::new(st);
    q.hello().await.unwrap();
    let l = q.ok::<m::SessionList>(&Empty {}).await;
    assert!(l.sessions.iter().any(|x| x.id == s));
    // idempotent: again → nothing new, still listening, still the same pid
    let again = provision();
    assert_eq!((again.authorized, again.listening, again.fingerprint), (Some(false), true, rep.fingerprint));
    assert_eq!(std::fs::read_to_string(sock.with_extension("pid")).unwrap().trim(), pid);
    drop((q, u));
    let pid: i32 = pid.parse().unwrap();
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t0 = std::time::Instant::now();
    while unsafe { libc::kill(pid, 0) } == 0 && t0.elapsed() < T {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn claim(c: &mut TestClient<QuicStream>, token: &str) -> Result<mmux_quic::pairing::PairClaimResult, mmux_proto::error::RpcError> {
    let params = mmux_proto::value::to_value(&mmux_quic::pairing::PairClaimParams { token: token.into(), label: "Phone 15".into() }).unwrap();
    match tokio::time::timeout(T, c.call_raw(mmux_quic::pairing::PAIR_CLAIM, params)).await.expect("claim answered") {
        Ok(Ok(v)) => Ok(mmux_proto::value::from_value(&v).unwrap()),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(mmux_proto::error::RpcError::new(mmux_proto::error::ErrorCode::Internal, format!("closed: {e}"))),
    }
}

/// The connection is closed by the daemon (a request gets no answer).
async fn closed(c: &mut TestClient<QuicStream>) -> bool {
    matches!(tokio::time::timeout(T, c.call_raw("host.info", mmux_proto::value::nil())).await, Ok(Err(_)))
}

/// QR pairing: a valid token pins the phone's cert and the SAME connection
/// carries on as a full client; the pin outlives the connection.
#[tokio::test]
async fn pair_claim_authorizes_the_device_on_the_same_connection() {
    let q = start_quic().await;
    let phone = Identity::generate("phone").unwrap();
    let token = q.token("iphone", Duration::from_secs(600));
    let mut c = q.raw(&phone).await.expect("admitted while a token is live");
    let r = claim(&mut c, &token).await.expect("valid token");
    assert_eq!((r.fingerprint, r.label), (phone.fingerprint().to_string(), "iphone".to_owned()));
    c.hello().await.expect("same connection, now authorized");
    let _ = c.ok::<m::SessionList>(&Empty {}).await;
    let pins = AuthorizedClients::load(&AuthorizedClients::path(&q.qdir)).unwrap();
    assert!(pins.entries.contains(&(phone.fingerprint(), "iphone".into())));
    let meta = mmux_quic::pairing::ClientMeta::load(&q.qdir);
    let m = &meta[&phone.fingerprint().to_string()];
    assert_eq!((m.via.as_deref(), m.device.as_deref()), (Some("pair-token"), Some("Phone 15")));
    drop(c);
    // reconnect: a plain hello, no token needed (and none left)
    assert!(!mmux_quic::pairing::PairTokens::any_live(&q.qdir), "consumed");
    let mut again = q.raw(&phone).await.unwrap();
    again.hello().await.expect("paired device reconnects");
}

#[tokio::test]
async fn pair_claim_rejects_wrong_expired_and_reused_tokens() {
    let q = start_quic().await;
    let live = q.token("live", Duration::from_secs(600));
    let expired = q.token("old", Duration::ZERO);
    // expired first: a later claim attempt prunes expired tokens from the store
    for (what, tok) in [("expired", expired), ("wrong", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned())] {
        let id = Identity::generate("p").unwrap();
        let mut c = q.raw(&id).await.unwrap();
        let e = claim(&mut c, &tok).await.expect_err(what);
        assert_eq!(e.code, mmux_proto::error::ErrorCode::PermissionDenied, "{what}: {e}");
        assert!(closed(&mut c).await, "{what}: connection closed after a refused claim");
        assert!(!AuthorizedClients::load(&AuthorizedClients::path(&q.qdir)).unwrap().contains(&id.fingerprint()), "{what}");
    }
    let a = Identity::generate("a").unwrap();
    claim(&mut q.raw(&a).await.unwrap(), &live).await.expect("first use");
    // reused: another device with the same token (keep one token live so it is admitted at all)
    let _keep = q.token("other", Duration::from_secs(600));
    let b = Identity::generate("b").unwrap();
    let mut c = q.raw(&b).await.unwrap();
    assert_eq!(claim(&mut c, &live).await.expect_err("reused").code, mmux_proto::error::ErrorCode::PermissionDenied);
    assert!(!AuthorizedClients::load(&AuthorizedClients::path(&q.qdir)).unwrap().contains(&b.fingerprint()));
}

/// An unpaired cert may call nothing but pair.claim; with no live token it
/// isn't even admitted (TLS refuses it, as before pairing existed).
#[tokio::test]
async fn unpaired_certificate_can_only_call_pair_claim() {
    let q = start_quic().await;
    let stranger = Identity::generate("stranger").unwrap();
    let no_token = match q.raw(&stranger).await {
        Err(_) => true,
        Ok(mut c) => c.hello().await.is_err(),
    };
    assert!(no_token, "no live token: an unpaired cert is refused");
    let _t = q.token("x", Duration::from_secs(600));
    for method in ["hello", "session.list", "host.info"] {
        let mut c = q.raw(&stranger).await.unwrap();
        let r = tokio::time::timeout(T, c.call_raw(method, mmux_proto::value::nil())).await.unwrap().unwrap();
        let e = r.expect_err(method);
        assert_eq!(e.code, mmux_proto::error::ErrorCode::PermissionDenied, "{method}: {e}");
        assert!(e.message.contains("pair.claim"), "{e}");
        assert!(closed(&mut c).await, "{method}: closed");
    }
}

/// 5 failed claims a minute from one source, then that source's unpaired
/// connections are dropped, even with a valid token.
#[tokio::test]
async fn pair_claim_is_rate_limited_per_source() {
    let q = start_quic().await;
    let good = q.token("good", Duration::from_secs(600));
    for i in 0..5 {
        let mut c = q.raw(&Identity::generate("p").unwrap()).await.unwrap();
        assert!(claim(&mut c, "wrong-token").await.is_err(), "attempt {i}");
    }
    let late = Identity::generate("late").unwrap();
    let mut c = q.raw(&late).await.unwrap();
    assert!(claim(&mut c, &good).await.is_err(), "limited: even a valid token is dropped");
    assert!(!AuthorizedClients::load(&AuthorizedClients::path(&q.qdir)).unwrap().contains(&late.fingerprint()));
    assert!(mmux_quic::pairing::PairTokens::any_live(&q.qdir), "the token was not spent");
    // a paired client from the same source is unaffected
    let _ = q.quic_client().await;
}

/// Revoking a paired phone (by label) blocks its next connection.
#[tokio::test]
async fn revoked_device_cannot_reconnect() {
    let q = start_quic().await;
    let phone = Identity::generate("phone").unwrap();
    let token = q.token("iphone", Duration::from_secs(600));
    let mut c = q.raw(&phone).await.unwrap();
    claim(&mut c, &token).await.unwrap();
    c.hello().await.unwrap();
    drop(c);
    let cfg = q.qdir.join("daemon.toml");
    let r = mmuxd::quic::provision_files(&cfg, &q.qdir, &mmuxd::quic::ProvisionReq { revoke: Some("iphone".into()), ..Default::default() }).unwrap();
    assert_eq!(r.revoked_fps, vec![phone.fingerprint().to_string()]);
    let refused = match q.raw(&phone).await {
        Err(_) => true,
        Ok(mut c) => c.hello().await.is_err(),
    };
    assert!(refused, "revoked: reconnect refused");
}

/// A free port below the ephemeral range, for a port the code under test binds from config
/// ([`mmux_testkit::free_port`]: never a just-released `:0` port a parallel `connect` can take).
fn free_udp_port() -> u16 { mmux_testkit::free_port() }

/// `[quic] listen = "tailnet:<port>"` binds only Tailscale-range addresses
/// (here a fake interface list where loopback stands in for the tailnet),
/// starts no listener without one, picks one up when it appears and drops it
/// when it goes, without the daemon exiting.
#[tokio::test]
async fn tailnet_listener_follows_the_interfaces() {
    let dir = tmpdir();
    let home = dir.path();
    let bin = env!("CARGO_BIN_EXE_mmuxd");
    let sock = home.join("run/mmux/mmuxd.sock");
    let port = free_udp_port();
    let ifs = home.join("ifaddrs");
    std::fs::write(&ifs, "en0 192.168.1.5\nen1 10.0.0.1\n").unwrap();
    std::fs::create_dir_all(home.join("cfg/mmux")).unwrap();
    std::fs::write(home.join("cfg/mmux/daemon.toml"), format!("[quic]\nlisten = \"tailnet:{port}\"\n")).unwrap();
    let mut c = std::process::Command::new(bin);
    c.args(["serve", "--daemonize", "--socket", sock.to_str().unwrap()])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("cfg"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("TEST_EXIT_WITH_PID", std::process::id().to_string())
        .env("MMUX_TEST_IFADDRS", &ifs)
        .env("MMUX_TEST_TAILNET_RANGES", "127.0.0.0/8")
        .env("MMUX_QUIC_RESCAN_MS", "100")
        .env("SHELL", "/bin/sh")
        .env_remove("MMUX_QUIC_LISTEN")
        .env_remove("MMUX_SOCKET");
    assert!(c.status().unwrap().success());
    mmuxd::bridge::wait_for_socket(&sock, T).await.unwrap();
    let pid: i32 = std::fs::read_to_string(sock.with_extension("pid")).unwrap().trim().parse().unwrap();
    let status = || mmuxd::quic::DaemonQuicStatus::read(&sock).unwrap();
    let sk = sock.clone();
    let until = move |want: Vec<String>| {
        let sk = sk.clone();
        async move {
            let t0 = std::time::Instant::now();
            while t0.elapsed() < T {
                if mmuxd::quic::DaemonQuicStatus::read(&sk).is_some_and(|s| s.addrs == want) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }
    };
    let st = status();
    assert_eq!(st.listen.as_deref(), Some(format!("tailnet:{port}").as_str()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(status().addrs.is_empty(), "no tailnet address: no listener (never 0.0.0.0 / the LAN)");
    // the tailnet comes up
    std::fs::write(&ifs, "en0 192.168.1.5\nen1 10.0.0.1\nutun4 127.0.0.1\n").unwrap();
    assert!(until(vec![format!("127.0.0.1:{port}")]).await, "listener on the tailnet address only: {:?}", status());
    let qdir = home.join("cfg/mmux/quic");
    let client = Identity::generate("mac").unwrap();
    AuthorizedClients::authorize(&AuthorizedClients::path(&qdir), client.fingerprint(), "mac").unwrap();
    let fp = Identity::load(&qdir, "server").unwrap().fingerprint();
    let mut q = TestClient::new(mmux_quic::connect(&format!("127.0.0.1:{port}"), &ClientOpts::new(client.clone(), fp)).await.expect("QUIC over the tailnet address"));
    q.hello().await.unwrap();
    drop(q);
    // and goes away: listener closed, daemon still up
    std::fs::write(&ifs, "en0 192.168.1.5\n").unwrap();
    assert!(until(Vec::new()).await, "listener dropped with the address: {:?}", status());
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "the daemon keeps running");
    // back again: rebinds
    std::fs::write(&ifs, "utun4 127.0.0.1\n").unwrap();
    assert!(until(vec![format!("127.0.0.1:{port}")]).await, "rebinds when the tailnet returns");
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t0 = std::time::Instant::now();
    while unsafe { libc::kill(pid, 0) } == 0 && t0.elapsed() < T {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
