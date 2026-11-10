//! QUIC by default (`[hosts.X] transport = "auto"`): provisioning over ssh,
//! QUIC first with ssh fallback, pin mismatch, the ssh opt-out, `mmux quic
//! authorize|revoke|clients`, `mmux host unpair`, and connection migration.
//!
//! The "remote" is a temp HOME on this machine running the real `mmux` binary
//! as `~/.local/bin/mmuxd`; a fake `ssh` runs the remote command line there
//! (target = that HOME), with a scrubbed environment. QUIC goes over
//! loopback UDP to the daemon the provisioning started. The Mac side's
//! state, identity and config live in another temp dir: nothing is written
//! under the real $HOME. Daemons exit with the test process (TEST_EXIT_WITH_PID).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Once},
    time::{Duration, Instant},
};

use mmux_core::{
    conn::{ConnectOpts, HostConn, PaneOutput},
    connector::{
        auto::{AutoConnector, PIN_MISMATCH},
        config::Config,
        ssh::SshConnector,
        transport::{self, ProvisionReq, Store},
        ui::NullUi,
        Class, Connector, Registry, Transport, Ui,
    },
};
use mmux_proto::{
    methods::{m, Empty, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
const T: Duration = Duration::from_secs(30);

static INIT: Once = Once::new();

/// Process-wide: the fake ssh (for Registry-built connectors and the CLI), no
/// askpass, the Mac side's XDG dirs in a temp dir, daemons tied to this process.
fn mac_env() -> PathBuf {
    // under target/ (CARGO_TARGET_TMPDIR): never the real $HOME, nothing left in /tmp
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("quic-auto-mac-{}", std::process::id()));
    INIT.call_once(|| {
        std::fs::create_dir_all(d.join("bin")).unwrap();
        let ssh = d.join("bin/ssh");
        std::fs::write(&ssh, FAKE_SSH).unwrap();
        std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::env::set_var("MMUX_SSH", &ssh);
        std::env::set_var("MMUX_SSH_ASKPASS", "0");
        std::env::set_var("XDG_DATA_HOME", d.join("data"));
        std::env::set_var("XDG_CONFIG_HOME", d.join("config"));
        std::env::set_var("TEST_EXIT_WITH_PID", std::process::id().to_string());
        std::env::remove_var("MMUX_TRANSPORT_STATE");
        std::env::remove_var("MMUX_NETWORK_KEY");
    });
    d
}

/// The remote side of `ssh <opts> <target> -- <cmdline>`: target = the remote HOME.
/// `-G` answers like ssh's config dump (HostName 127.0.0.1); `-O` (ControlMaster ops) fails.
/// Every remote command line is logged to `<home>/../ssh.log`.
const FAKE_SSH: &str = r#"#!/bin/sh
case " $* " in *" -G "*) echo "hostname 127.0.0.1"; echo "user tester"; exit 0;; esac
case " $* " in *" -O "*) exit 255;; esac
target=""; cmd=""; seen=0
for a; do
  if [ $seen = 1 ]; then cmd=$a; continue; fi
  if [ "$a" = "--" ]; then seen=1; continue; fi
  target=$a
done
H=$target
printf '%s\n' "$cmd" >> "$H/../ssh.log"
exec env -i HOME="$H" PATH=/usr/bin:/bin USER=tester SHELL=/bin/sh XDG_CONFIG_HOME="$H/.config" XDG_STATE_HOME="$H/.local/state" \
  XDG_DATA_HOME="$H/.local/share" XDG_RUNTIME_DIR="$H/run" TEST_EXIT_WITH_PID="$TEST_EXIT_WITH_PID" MMUX_LOG=info /bin/sh -c "$cmd"
"#;

struct Remote {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    port: u16,
}

impl Remote {
    fn new() -> Remote {
        mac_env();
        // short path: the daemon socket lives under it
        let dir = tempfile::Builder::new().prefix("mq").tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("h");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(MMUX, home.join(".local/bin/mmuxd")).unwrap();
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        Remote { _dir: dir, root, home, port }
    }

    fn target(&self) -> String { self.home.display().to_string() }
    fn ssh_log(&self) -> String { std::fs::read_to_string(self.root.join("ssh.log")).unwrap_or_default() }
    fn provisions(&self) -> usize { self.ssh_log().lines().filter(|l| l.contains("quic-provision")).count() }
    fn daemon_toml(&self) -> String { std::fs::read_to_string(self.home.join(".config/mmux/daemon.toml")).unwrap_or_default() }
    fn authorized(&self) -> String { std::fs::read_to_string(self.home.join(".config/mmux/quic/authorized_clients")).unwrap_or_default() }
    fn server_fp(&self) -> String { mmux_quic::Identity::load(&self.home.join(".config/mmux/quic"), "server").unwrap().fingerprint().to_string() }
    fn socket(&self) -> PathBuf { self.home.join("run/mmux/mmuxd.sock") }

    fn ssh(&self) -> SshConnector {
        let mut s = SshConnector::new(self.target(), vec![]);
        s.ssh = mac_env().join("bin/ssh").display().to_string();
        s
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // stop the daemon and wait for it, so it writes nothing into the dir being removed
        if let Some(pid) = std::fs::read_to_string(self.socket().with_extension("pid")).ok().and_then(|p| p.trim().parse::<i32>().ok()) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let t0 = Instant::now();
            while unsafe { libc::kill(pid, 0) } == 0 && t0.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// The Mac side of one test: transport state + client identity.
struct Mac {
    dir: tempfile::TempDir,
}

impl Mac {
    fn new() -> Mac { Mac { dir: tempfile::tempdir().unwrap() } }
    fn store(&self) -> Store { Store::new(self.dir.path().join("transport.json")) }
    fn id_dir(&self) -> PathBuf { self.dir.path().join("quic") }
    fn client_fp(&self) -> String { transport::client_identity(Some(&self.id_dir())).unwrap().fingerprint().to_string() }

    fn auto(&self, r: &Remote, mode: Transport, network: &str) -> AutoConnector {
        let mut a = AutoConnector::new("box", r.ssh(), mode);
        a.port = Some(r.port);
        a.timeout = Duration::from_millis(1500);
        a.identity_dir = Some(self.id_dir());
        a.store = self.store();
        a.network = Some(network.into());
        a.label = "test-mac".into();
        a
    }
}

fn ui() -> Ui { Arc::new(NullUi) }

fn opts() -> ConnectOpts { ConnectOpts { client_name: "quic-auto-test".into(), bootstrap: None, handshake_timeout: Duration::from_secs(15), ..Default::default() } }

async fn connect(c: Arc<AutoConnector>) -> Result<HostConn, mmux_core::connector::Failure> {
    tokio::time::timeout(T, HostConn::connect("box", c, ui(), opts())).await.expect("connect timed out")
}

fn transport_of(hc: &HostConn) -> String { hc.transport().map(|t| t.transport.to_owned()).unwrap_or_default() }

/// 1. auto: the first connect provisions over ssh (pins this Mac, enables the
/// listener, learns the fingerprint) and the stream is QUIC; provisioning is
/// idempotent and is not repeated while the endpoint works.
#[tokio::test(flavor = "multi_thread")]
async fn auto_provisions_over_ssh_then_uses_quic() {
    let r = Remote::new();
    let mac = Mac::new();
    let a = Arc::new(mac.auto(&r, Transport::Auto, "net-a"));
    let hc = connect(a.clone()).await.unwrap_or_else(|f| panic!("{f}\nssh log:\n{}", r.ssh_log()));
    let t = hc.transport().unwrap();
    assert_eq!(t.transport, "quic", "{t}; ssh log:\n{}", r.ssh_log());
    assert_eq!(t.addr, format!("127.0.0.1:{}", r.port), "dials ssh -G's HostName");
    assert_eq!(r.provisions(), 1);
    // host side: listener in daemon.toml, this Mac pinned with its label
    assert!(r.daemon_toml().contains(&format!("listen = \"[::]:{}\"", r.port)), "{}", r.daemon_toml());
    assert!(r.authorized().contains(&format!("{} test-mac", mac.client_fp())), "{}", r.authorized());
    // Mac side: the learned pin lives in the transport state, not config
    let rec = mac.store().get("box");
    assert_eq!(rec.server_fp.as_deref(), Some(r.server_fp().as_str()));
    assert_eq!(rec.port, Some(r.port));
    assert_eq!(rec.active.as_ref().map(|a| a.transport.as_str()), Some("quic"));
    // the protocol works over it
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "over-quic".into(), worktree: None, cwd: None }).await.unwrap();
    let l = hc.call::<m::SessionList>(&Empty {}).await.unwrap();
    assert!(l.sessions.iter().any(|x| x.id == s.id));
    hc.close();

    // idempotent: the same request again changes nothing on disk
    let (toml, auth) = (r.daemon_toml(), r.authorized());
    let me: mmux_quic::Fingerprint = mac.client_fp().parse().unwrap();
    let rep = transport::provision(&r.ssh(), "~/.local/bin/mmuxd", &ProvisionReq { authorize: Some((me, "test-mac".into())), listen: true, port: Some(r.port), ..Default::default() }).await.unwrap();
    assert_eq!(rep.authorized, Some(false), "already pinned");
    assert!(rep.listening);
    assert_eq!(rep.fingerprint, r.server_fp());
    assert_eq!((r.daemon_toml(), r.authorized()), (toml, auth));

    // a new connect (new connector, as after an app restart) goes straight to QUIC: no provisioning
    let before = r.provisions();
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "net-a"))).await.unwrap();
    assert_eq!(transport_of(&hc), "quic");
    assert_eq!(r.provisions(), before, "provisioned hosts are not provisioned again");
    let l = hc.call::<m::SessionList>(&Empty {}).await.unwrap();
    assert!(l.sessions.iter().any(|x| x.name == "over-quic"), "same daemon, same sessions");
    hc.close();
}

/// 2. UDP blocked (datagrams vanish): QUIC gives up after quic_timeout, ssh
/// carries the stream; the failure is remembered for this network (the next
/// connect doesn't wait), and another network tries QUIC again.
#[tokio::test(flavor = "multi_thread")]
async fn udp_blocked_falls_back_to_ssh_within_the_timeout() {
    let r = Remote::new();
    let mac = Mac::new();
    // provision (QUIC works)
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "corp"))).await.unwrap();
    assert_eq!(transport_of(&hc), "quic");
    hc.close();
    // now UDP to the host is black-holed: a socket that never answers
    let hole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let blocked = |net: &str| {
        let mut a = mac.auto(&r, Transport::Auto, net);
        a.timeout = Duration::from_millis(700);
        a.addr = Some(hole.local_addr().unwrap().to_string());
        Arc::new(a)
    };
    let t0 = Instant::now();
    let hc = connect(blocked("corp")).await.unwrap();
    let took = t0.elapsed();
    let t = hc.transport().unwrap();
    assert_eq!(t.transport, "ssh", "{t}");
    assert!(t.reason.as_deref().unwrap_or("").contains("fallback"), "{t}");
    assert!(took < Duration::from_millis(700) + Duration::from_secs(4), "fell back in {took:?}");
    assert!(took >= Duration::from_millis(700), "QUIC was tried first ({took:?})");
    assert_eq!(hc.stats().retries, 0, "fell back to ssh within the same attempt, not after a failed one");
    let rec = mac.store().get("box");
    assert!(rec.udp_failed.contains_key("corp"), "{rec:?}");
    assert!(rec.server_fp.is_some(), "a UDP failure keeps the pin");
    let l = hc.call::<m::SessionList>(&Empty {}).await;
    assert!(l.is_ok(), "the ssh stream works");
    hc.close();
    // same network again: ssh right away, no QUIC wait
    let t0 = Instant::now();
    let hc = connect(blocked("corp")).await.unwrap();
    let t = hc.transport().unwrap();
    assert_eq!(t.transport, "ssh");
    assert!(t.reason.as_deref().unwrap_or("").contains("on this network"), "{t}");
    assert!(t0.elapsed() < Duration::from_millis(700) + Duration::from_secs(3), "{:?}", t0.elapsed());
    hc.close();
    // home network (UDP fine): QUIC again
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "home"))).await.unwrap();
    assert_eq!(transport_of(&hc), "quic");
    hc.close();
}

/// 3. The daemon presents another certificate than the pinned one: an error
/// (Fatal, no retries), never a silent re-pair, no ssh fallback.
#[tokio::test(flavor = "multi_thread")]
async fn pin_mismatch_is_an_error_not_a_silent_repair() {
    let r = Remote::new();
    let mac = Mac::new();
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "n"))).await.unwrap();
    assert_eq!(transport_of(&hc), "quic");
    hc.close();
    let wrong = mmux_quic::Identity::generate("attacker").unwrap().fingerprint().to_string();
    mac.store().update("box", |rec| rec.server_fp = Some(wrong.clone()));
    let (provisions, authorized) = (r.provisions(), r.authorized());
    let a = Arc::new(mac.auto(&r, Transport::Auto, "n"));
    let f = connect(a.clone()).await.err().expect("pin mismatch must fail the connect");
    assert!(f.message.contains(PIN_MISMATCH), "{f}");
    assert!(f.message.contains("host unpair box"), "tells how to re-pair: {f}");
    assert_eq!(a.classify(&f), Class::Fatal);
    assert_eq!(mac.store().get("box").server_fp.as_deref(), Some(wrong.as_str()), "not re-pinned");
    assert_eq!(r.provisions(), provisions, "no provisioning (re-pair) behind the user's back");
    assert_eq!(r.authorized(), authorized);
    assert!(!r.ssh_log().lines().last().unwrap_or("").contains("bridge"), "no silent ssh fallback");
}

/// 4. `transport = "ssh"`: plain ssh bridge, no provisioning, nothing on the host's UDP.
#[tokio::test(flavor = "multi_thread")]
async fn transport_ssh_opts_out() {
    let r = Remote::new();
    let reg = Registry::new(Config::parse(&format!("[hosts.box-ssh]\ntarget = \"{}\"\ntransport = \"ssh\"\n", r.target())).unwrap());
    let c = reg.connector_for(&reg.host("box-ssh")).unwrap();
    assert!(c.transport().is_none(), "a plain ssh connector");
    let hc = tokio::time::timeout(T, HostConn::connect("box-ssh", c, ui(), opts())).await.unwrap().unwrap();
    assert!(hc.transport().is_none());
    let _ = hc.call::<m::SessionList>(&Empty {}).await.unwrap();
    hc.close();
    assert_eq!(r.provisions(), 0);
    assert!(r.ssh_log().contains("bridge"));
    assert!(!r.daemon_toml().contains("[quic]"), "{}", r.daemon_toml());
    assert!(r.authorized().is_empty());
    assert_eq!(Store::default().get("box-ssh"), Default::default(), "no transport state for an opted-out host");
}

fn cli(args: &[&str], config: &Path) -> (i32, String, String) {
    let o = std::process::Command::new(MMUX).args(args).env("MMUX_CONFIG", config).output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

/// 5. `mmux quic authorize|clients|revoke` (a phone's fingerprint), `mmux hosts`
/// shows the transport, `mmux host unpair` revokes this Mac and clears its state.
#[tokio::test(flavor = "multi_thread")]
async fn quic_authorize_revoke_clients_and_unpair() {
    let r = Remote::new();
    let mac = mac_env();
    let cfg = r.root.join("config.toml");
    std::fs::write(&cfg, format!("[hosts.box]\ntarget = \"{}\"\nquic_port = {}\n", r.target(), r.port)).unwrap();
    let phone = mmux_quic::Identity::generate("phone").unwrap().fingerprint().to_string();
    let (code, out, err) = cli(&["quic", "authorize", &phone, "--label", "iphone", "--host", "box"], &cfg);
    assert_eq!(code, 0, "{out}{err}\n{}", r.ssh_log());
    assert!(out.contains(&format!("box: authorized {phone} (iphone)")), "{out}");
    assert!(out.contains(&format!("daemon {}", r.server_fp())), "{out}");
    assert!(out.contains(&format!("QUIC on udp {}", r.port)), "the phone's listener is up: {out}");
    let (code, out, _) = cli(&["quic", "authorize", &phone, "--label", "iphone", "--host", "box"], &cfg);
    assert_eq!(code, 0);
    assert!(out.contains("already authorized"), "{out}");
    let (code, out, err) = cli(&["quic", "clients", "--host", "box", "--json"], &cfg);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v[0]["clients"][0]["fingerprint"], phone.as_str());
    assert_eq!(v[0]["clients"][0]["label"], "iphone");
    let (code, out, _) = cli(&["quic", "revoke", &phone, "--host", "box"], &cfg);
    assert_eq!(code, 0);
    assert!(out.contains("box: revoked"), "{out}");
    assert!(!r.authorized().contains(&phone));
    let (code, _, err) = cli(&["quic", "authorize", "nope", "--label", "x", "--host", "box"], &cfg);
    assert_ne!(code, 0, "bad fingerprint refused: {err}");

    // the Mac itself: connect once through the registry (default auto) → QUIC
    let reg = Registry::new(Config::load(&cfg).unwrap());
    let hc = tokio::time::timeout(T, HostConn::connect("box", reg.connector_for(&reg.host("box")).unwrap(), ui(), opts())).await.unwrap().unwrap();
    assert_eq!(transport_of(&hc), "quic", "{:?}", hc.transport());
    hc.close();
    let (_, out, _) = cli(&["hosts"], &cfg);
    assert!(out.contains(&format!("auto quic 127.0.0.1:{}", r.port)), "{out}");
    let me = transport::client_identity(Some(&mac.join("config/mmux/quic"))).unwrap().fingerprint().to_string();
    assert!(r.authorized().contains(&me));
    let (code, out, err) = cli(&["host", "unpair", "box"], &cfg);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("revoked this Mac's QUIC certificate"), "{out}");
    assert!(!r.authorized().contains(&me), "{}", r.authorized());
    assert!(Store::default().get("box").server_fp.is_none(), "local state cleared");
}

/// 6. Roaming on QUIC: the client moves to a new UDP socket (a Wi-Fi change)
/// mid-output; the same connection carries on: no reconnect, no lost or
/// repeated byte.
#[tokio::test(flavor = "multi_thread")]
async fn migration_keeps_the_session_without_reconnect() {
    let r = Remote::new();
    let mac = Mac::new();
    let a = Arc::new(mac.auto(&r, Transport::Auto, "wifi-1"));
    let hc = connect(a.clone()).await.unwrap();
    assert_eq!(transport_of(&hc), "quic");
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "roam".into(), worktree: None, cwd: None }).await.unwrap();
    let script = "i=0; while [ $i -lt 400 ]; do i=$((i+1)); echo line-$i; sleep 0.01; done; echo END";
    let (_, mut ap) = hc
        .spawn(&PaneSpawnParams { session: s.id, kind: PaneKind::Command, argv: Some(vec!["/bin/sh".into(), "-c".into(), script.into()]), cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await
        .unwrap();
    let ep = a.quic_endpoint().expect("QUIC endpoint");
    let mut text = String::new();
    let mut hops = 0;
    let deadline = Instant::now() + T;
    while !text.contains("END") {
        let o = tokio::time::timeout_at(deadline.into(), ap.recv()).await.expect("output stalled").expect("pane closed");
        match o {
            PaneOutput::Data { bytes, .. } => text.push_str(&String::from_utf8_lossy(&bytes)),
            PaneOutput::Reset(snap) => text.push_str(&String::from_utf8_lossy(&snap.bytes)),
            PaneOutput::Reconnecting(why) => panic!("reconnected after a network change: {why}"),
            PaneOutput::Closed(_) => break,
            other => panic!("{other:?}"),
        }
        // three network changes while lines stream
        if hops < 3 && text.contains(&format!("line-{}", 80 * (hops + 1))) {
            ep.rebind(std::net::UdpSocket::bind("127.0.0.1:0").unwrap()).unwrap();
            hops += 1;
        }
    }
    assert_eq!(hops, 3);
    for i in 1..=400 {
        assert_eq!(text.matches(&format!("line-{i}\r\n")).count(), 1, "line-{i} exactly once");
    }
    assert_eq!(hc.stats().connects, 1, "the same connection: no reconnect");
    assert_eq!(transport_of(&hc), "quic");
    hc.close();
}
