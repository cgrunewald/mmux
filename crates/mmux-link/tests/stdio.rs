//! Custom stdio link drivers (CONTRACTS §5.4, bead f15), against the Rust test
//! driver `mmux-link-pipe` and the node example `plugins/examples/link-tcp`.
//!
//! ```text
//!  dialer StdioDriver ⇄ mmux-link-pipe ⇄ tcp (or CONNECT proxy) ⇄ mmux-link-pipe --listen ⇄ listener StdioDriver
//! ```

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use bytes::Bytes;
use mmux_link::{
    stdio::{is_driver_sha, DriverState, StdioListener},
    testproxy::CONNECTProxy,
    DialTarget, DriverSpec, LinkConn, LinkDriver, LinkListener, StdioDriver,
};
use sha2::{Digest, Sha256};

const PIPE: &str = env!("CARGO_BIN_EXE_mmux-link-pipe");
const WAIT: Duration = Duration::from_secs(15);

fn sha_hex(path: &Path) -> String {
    let b = std::fs::read(path.canonicalize().unwrap()).unwrap();
    Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect()
}

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

/// The pipe driver, executed once beforehand: its first exec can take seconds on a loaded Mac (the OS scans a
/// new binary), which must not land inside the 5 s `ready` window a test is about.
fn pipe() -> &'static str {
    mmux_testkit::warm(PIPE);
    PIPE
}

fn pipe_spec(name: &str, args: &[&str]) -> DriverSpec {
    pipe();
    let mut exec = vec![PIPE.to_owned()];
    exec.extend(args.iter().map(|a| a.to_string()));
    DriverSpec { name: name.into(), exec, dir: std::env::temp_dir(), env: BTreeMap::new(), sha256: sha_hex(Path::new(PIPE)) }
}

async fn spawn(name: &str, args: &[&str]) -> StdioDriver { StdioDriver::spawn(pipe_spec(name, args)).await.expect("driver starts") }

/// A listening pipe driver and its listener.
async fn listener(args: &[&str]) -> (StdioDriver, StdioListener, String) {
    let mut a = vec!["--listen", "tcp://127.0.0.1:0"];
    a.extend_from_slice(args);
    let d = spawn("pipe-l", &a).await;
    let l = d.listen("tcp://127.0.0.1:0").await.expect("listen");
    let url = l.local_url();
    assert!(url.starts_with("tcp://127.0.0.1:") && !url.ends_with(":0"), "bound url {url}");
    (d, l, url)
}

async fn dial(d: &StdioDriver, l: &StdioListener, url: &str) -> (LinkConn, LinkConn) {
    let c = tokio::time::timeout(WAIT, d.dial(&DialTarget::new(url, "hub"))).await.expect("dial in time").expect("dial");
    let (s, remote) = tokio::time::timeout(WAIT, l.accept()).await.expect("accept in time").expect("accept");
    assert!(remote.starts_with("127.0.0.1:"), "remote {remote}");
    (c, s)
}

async fn recv(c: &mut LinkConn) -> Option<Bytes> { tokio::time::timeout(WAIT, c.rx.recv()).await.expect("frame or close in time") }

/// The bus is done sending on `c` (its only `tx` is dropped).
fn drop_tx(c: &mut LinkConn) { drop(std::mem::replace(&mut c.tx, tokio::sync::mpsc::channel(1).0)) }

async fn closed(c: &mut LinkConn) -> String {
    let r = tokio::time::timeout(WAIT, c.closed.wait_for(|r| r.is_some())).await.expect("closed in time").expect("watch");
    r.clone().unwrap()
}

/// Frames of several sizes both ways, in order.
async fn round_trip(a: &mut LinkConn, b: &mut LinkConn) {
    let frames: Vec<Bytes> = vec![Bytes::from_static(b"hello"), Bytes::new(), Bytes::from(vec![7u8; 300 * 1024]), Bytes::from((0..=255u8).collect::<Vec<_>>())];
    for f in &frames {
        a.tx.send(f.clone()).await.unwrap();
    }
    for f in &frames {
        assert_eq!(recv(b).await.as_ref(), Some(f), "a → b");
    }
    for f in frames.iter().rev() {
        b.tx.send(f.clone()).await.unwrap();
    }
    for f in frames.iter().rev() {
        assert_eq!(recv(a).await.as_ref(), Some(f), "b → a");
    }
}

async fn wait_state(d: &StdioDriver, f: impl Fn(&DriverState) -> bool) -> DriverState {
    let mut st = d.status();
    let r = tokio::time::timeout(WAIT, st.wait_for(|s| f(s))).await.expect("state in time").expect("watch");
    r.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dial_and_listen_pair_round_trips_frames() {
    let (ld, l, url) = listener(&[]).await;
    assert_eq!(ld.caps(), vec!["dial", "listen"]);
    let d = spawn("pipe-d", &[]).await;
    assert!(d.listen("tcp://127.0.0.1:0").await.is_err(), "no listen cap → listen refused");
    let (mut c, mut s) = dial(&d, &l, &url).await;
    assert!(c.describe.contains(&url) && !c.describe.contains("token"));
    round_trip(&mut c, &mut s).await;
    // a second conn is independent
    let (mut c2, mut s2) = dial(&d, &l, &url).await;
    round_trip(&mut s2, &mut c2).await;
    assert_eq!((d.conns(), ld.conns()), (2, 2));
    // the bus dropping tx closes the conn end to end
    drop_tx(&mut c);
    assert_eq!(closed(&mut c).await, "closed by bus");
    let reason = closed(&mut s).await;
    assert_eq!(reason, "eof");
    round_trip(&mut c2, &mut s2).await;
    // nothing listens: the driver reports closed → dial error
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("tcp://{}", dead.local_addr().unwrap());
    drop(dead);
    assert!(matches!(d.dial(&DialTarget::new(dead_url, "hub")).await, Err(mmux_link::LinkError::Dial(_))));
    assert!(matches!(&*d.status().borrow(), DriverState::Up { restarts: 0, .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dials_through_a_connect_proxy() {
    let (addr, counters) = CONNECTProxy::start().await.unwrap();
    let (_ld, l, url) = listener(&[]).await;
    let d = spawn("pipe-proxy", &["--via-connect", &addr.to_string()]).await;
    let (mut c, mut s) = dial(&d, &l, &url).await;
    round_trip(&mut c, &mut s).await;
    assert_eq!(counters.connects(), 1);
    assert!(counters.bytes() > 300 * 1024, "frames went through the proxy");
    // per-dial proxy field, and a refusing proxy fails the dial
    let plain = spawn("pipe-plain", &[]).await;
    let mut t = DialTarget::new(url.clone(), "hub");
    t.proxy = Some(format!("http://{addr}"));
    let (mut c2, mut s2) = (plain.dial(&t).await.unwrap(), l.accept().await.unwrap().0);
    round_trip(&mut c2, &mut s2).await;
    assert_eq!(counters.connects(), 2);
    counters.set_deny(true);
    let e = d.dial(&DialTarget::new(url, "hub")).await.unwrap_err();
    assert!(e.to_string().contains("proxy"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_exit_closes_conns_and_restarts() {
    let (_ld, l, url) = listener(&[]).await;
    let d = spawn("pipe-exit", &["--exit-after", "3"]).await;
    let DriverState::Up { pid: pid1, .. } = d.status().borrow().clone() else { panic!("up") };
    let (mut c, mut s) = dial(&d, &l, &url).await;
    let (mut c2, _s2) = dial(&d, &l, &url).await;
    for i in 0..3u8 {
        c.tx.send(Bytes::from(vec![i])).await.unwrap();
    }
    for i in 0..3u8 {
        assert_eq!(recv(&mut s).await, Some(Bytes::from(vec![i])));
    }
    // the third frame made it exit: every conn closes, rx ends
    assert_eq!(closed(&mut c).await, "driver exited");
    assert_eq!(closed(&mut c2).await, "driver exited");
    assert_eq!(recv(&mut c).await, None);
    let down = wait_state(&d, |s| matches!(s, DriverState::Down { .. } | DriverState::Starting | DriverState::Up { restarts: 1, .. })).await;
    if let DriverState::Down { retry_in_ms, .. } = down {
        assert_eq!(retry_in_ms, 1_000);
    }
    let t0 = Instant::now();
    let DriverState::Up { pid: pid2, .. } = wait_state(&d, |s| matches!(s, DriverState::Up { restarts: 1, .. })).await else { unreachable!() };
    assert_ne!(pid1, pid2);
    assert!(t0.elapsed() < mmux_testkit::scaled(Duration::from_secs(5)), "restart after the 1 s backoff took {:?}", t0.elapsed());
    // a new dial works on the restarted driver (2 frames < 3)
    let (mut c3, mut s3) = dial(&d, &l, &url).await;
    c3.tx.send(Bytes::from_static(b"again")).await.unwrap();
    assert_eq!(recv(&mut s3).await.as_deref(), Some(&b"again"[..]));
    s3.tx.send(Bytes::from_static(b"back")).await.unwrap();
    assert_eq!(recv(&mut c3).await.as_deref(), Some(&b"back"[..]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_base64_closes_only_that_conn() {
    // the listening driver garbles every 5th frame it reads from tcp on each conn
    let (ld, l, url) = listener(&["--garble-every", "5"]).await;
    let d = spawn("pipe-d", &[]).await;
    let (mut a, mut sa) = dial(&d, &l, &url).await;
    let (mut b, mut sb) = dial(&d, &l, &url).await;
    for i in 0..5u8 {
        a.tx.send(Bytes::from(vec![i])).await.unwrap();
    }
    for i in 0..4u8 {
        assert_eq!(recv(&mut sa).await, Some(Bytes::from(vec![i])));
    }
    assert_eq!(closed(&mut sa).await, "bad b64 from driver");
    assert_eq!(recv(&mut sa).await, None);
    // the dial side learns through the tcp close
    closed(&mut a).await;
    // b is untouched and the driver kept running
    for i in 0..4u8 {
        b.tx.send(Bytes::from(vec![i])).await.unwrap();
        assert_eq!(recv(&mut sb).await, Some(Bytes::from(vec![i])));
        sb.tx.send(Bytes::from(vec![i + 100])).await.unwrap();
        assert_eq!(recv(&mut b).await, Some(Bytes::from(vec![i + 100])));
    }
    assert!(sb.closed.borrow().is_none());
    assert!(matches!(&*ld.status().borrow(), DriverState::Up { restarts: 0, .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_ready_is_a_spawn_error_within_5s() {
    let t0 = Instant::now();
    let e = StdioDriver::spawn(pipe_spec("silent", &["--no-ready"])).await.unwrap_err();
    let took = t0.elapsed();
    assert!(e.to_string().contains("no ready"), "{e}");
    assert!(took >= Duration::from_millis(4_500) && took < Duration::from_millis(5_000) + mmux_testkit::scaled(Duration::from_millis(1_500)), "{took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sha_mismatch_never_runs_the_program() {
    let dir = tmp();
    let marker = dir.path().join("ran");
    let script = dir.path().join("driver.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\nexec '{}'\n", marker.display(), pipe())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let good = sha_hex(&script);
    let mut spec = DriverSpec { name: "pinned".into(), exec: vec!["./driver.sh".into()], dir: dir.path().into(), env: BTreeMap::new(), sha256: "0".repeat(64) };
    let e = StdioDriver::spawn(spec.clone()).await.unwrap_err();
    assert!(is_driver_sha(&e), "{e}");
    assert!(e.to_string().contains(&good), "names the actual sha: {e}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!marker.exists(), "the program ran despite a pin mismatch");
    // control: the right pin runs it (relative exec resolves against dir)
    spec.sha256 = good.to_uppercase();
    let d = StdioDriver::spawn(spec).await.expect("pinned driver starts");
    assert!(marker.exists());
    drop(d);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversize_line_closes_the_conn_not_the_driver() {
    let (_ld, l, url) = listener(&[]).await;
    // the dialing driver answers the first frame it reads from tcp with a > 2 MiB line
    let d = spawn("pipe-big", &["--oversize"]).await;
    let (mut c, s) = dial(&d, &l, &url).await;
    s.tx.send(Bytes::from_static(b"x")).await.unwrap();
    assert_eq!(closed(&mut c).await, "too_large");
    assert_eq!(recv(&mut c).await, None);
    assert!(matches!(&*d.status().borrow(), DriverState::Up { restarts: 0, .. }), "driver stays up");
    let (mut c2, mut s2) = dial(&d, &l, &url).await;
    c2.tx.send(Bytes::from_static(b"still here")).await.unwrap();
    assert_eq!(recv(&mut s2).await.as_deref(), Some(&b"still here"[..]));
    // frames larger than MAX_LINK_FRAME are refused on the way in too
    c2.tx.send(Bytes::from(vec![0u8; mmux_link::MAX_LINK_FRAME + 1])).await.unwrap();
    assert_eq!(closed(&mut c2).await, "too_large");
}

fn example_dir() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/link-tcp").canonicalize().unwrap() }

fn node_ok() -> Result<(), String> {
    let out = std::process::Command::new("node").arg("--version").output().map_err(|e| format!("node not on PATH ({e})"))?;
    let v = String::from_utf8_lossy(&out.stdout);
    let major: u32 = v.trim().trim_start_matches('v').split('.').next().and_then(|m| m.parse().ok()).ok_or(format!("node --version: {v}"))?;
    if major < 22 {
        return Err(format!("node {v} < 22"));
    }
    Ok(())
}

#[test]
fn example_readme_pins_the_current_driver() {
    let dir = example_dir();
    let sha = sha_hex(&dir.join("driver.mjs"));
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    assert!(readme.contains(&sha), "README.md must carry driver.mjs's sha256 {sha}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_example_round_trips_with_the_rust_driver() {
    if let Err(why) = node_ok() {
        println!("skipping node example: {why}");
        return;
    }
    let dir = example_dir();
    let spec = |args: &[&str], env: &[(&str, String)]| {
        let mut exec = vec!["./driver.mjs".to_owned()];
        exec.extend(args.iter().map(|a| a.to_string()));
        DriverSpec {
            name: "link-tcp".into(),
            exec,
            dir: dir.clone(),
            env: env.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            sha256: sha_hex(&dir.join("driver.mjs")),
        }
    };
    let no_proxy = [("HTTPS_PROXY", String::new()), ("https_proxy", String::new())];
    // node dials → rust pipe listens
    let (_ld, l, url) = listener(&[]).await;
    let nd = StdioDriver::spawn(spec(&[], &no_proxy)).await.expect("node driver starts");
    assert_eq!(nd.caps(), vec!["dial"]);
    let (mut c, mut s) = dial(&nd, &l, &url).await;
    round_trip(&mut c, &mut s).await;
    drop_tx(&mut c);
    closed(&mut s).await;
    // rust pipe dials → node listens
    let nl = StdioDriver::spawn(spec(&["--listen", "tcp://127.0.0.1:0"], &no_proxy)).await.expect("node listener starts");
    let nlis = nl.listen("tcp://127.0.0.1:0").await.unwrap();
    let nurl = nlis.local_url();
    assert!(nurl.starts_with("tcp://127.0.0.1:") && !nurl.ends_with(":0"), "{nurl}");
    let d = spawn("pipe-d", &[]).await;
    let (mut c, mut s) = dial(&d, &nlis, &nurl).await;
    round_trip(&mut c, &mut s).await;
    // node through CONNECT via $HTTPS_PROXY
    let (addr, counters) = CONNECTProxy::start().await.unwrap();
    let np = StdioDriver::spawn(spec(&[], &[("HTTPS_PROXY", format!("http://{addr}"))])).await.unwrap();
    let (mut c, mut s) = dial(&np, &l, &url).await;
    round_trip(&mut c, &mut s).await;
    assert_eq!(counters.connects(), 1);
}
