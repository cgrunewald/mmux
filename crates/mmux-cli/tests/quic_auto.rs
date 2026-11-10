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
//!
//! Tailscale is simulated: both sides read their interface list from a file
//! (`MMUX_TEST_IFADDRS`) and count 127.0.0.0/8 as the tailnet
//! (`MMUX_TEST_TAILNET_RANGES`), so "the host's Tailscale address" is loopback.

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
        // this Mac is on the (simulated) tailnet
        std::fs::write(d.join("ifaddrs"), "en0 192.168.7.7\nutun3 127.0.0.1\n").unwrap();
        std::env::set_var("MMUX_TEST_IFADDRS", d.join("ifaddrs"));
        std::env::set_var("MMUX_TEST_TAILNET_RANGES", "127.0.0.0/8");
        std::env::set_var("MMUX_TAILSCALE_CLI", "");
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
  XDG_DATA_HOME="$H/.local/share" XDG_RUNTIME_DIR="$H/run" TEST_EXIT_WITH_PID="$TEST_EXIT_WITH_PID" MMUX_LOG=info \
  MMUX_TEST_IFADDRS="$H/../ifaddrs" MMUX_TEST_TAILNET_RANGES=127.0.0.0/8 MMUX_TAILSCALE_CLI= MMUX_QUIC_RESCAN_MS=100 /bin/sh -c "$cmd"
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
        mmux_testkit::warm(MMUX); // a fresh build's first-exec scan is paid here, not inside a connect
        // the daemon binds this from daemon.toml: below the ephemeral range, so no parallel client socket
        // (a QUIC endpoint binds :0) can take it between this pick and that bind
        let port = mmux_testkit::free_port();
        let r = Remote { _dir: dir, root, home, port };
        r.set_tailnet(true);
        r
    }

    /// The host's (simulated) Tailscale interface: up (loopback in the tailnet range) or down.
    fn set_tailnet(&self, up: bool) { std::fs::write(self.root.join("ifaddrs"), if up { "eth0 192.168.1.5\ntailscale0 127.0.0.1\n" } else { "eth0 192.168.1.5\n" }).unwrap() }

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
    assert_eq!(t.addr, format!("127.0.0.1:{}", r.port), "dials the host's Tailscale address");
    assert_eq!(r.provisions(), 1);
    // host side: a Tailscale-only listener in daemon.toml, this Mac pinned with its label
    assert!(r.daemon_toml().contains(&format!("listen = \"tailnet:{}\"", r.port)), "{}", r.daemon_toml());
    assert!(r.authorized().contains(&format!("{} test-mac", mac.client_fp())), "{}", r.authorized());
    // Mac side: the learned pin lives in the transport state, not config
    let rec = mac.store().get("box");
    assert_eq!(rec.server_fp.as_deref(), Some(r.server_fp().as_str()));
    assert_eq!(rec.port, Some(r.port));
    assert_eq!(rec.tailnet, vec!["127.0.0.1".to_owned()], "learned the host's tailnet address");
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
    assert_eq!(rep.bound, vec![format!("127.0.0.1:{}", r.port)], "bound to the tailnet address only, not the LAN one");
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

/// 7. Tailscale: a host without a Tailscale address gets no listener and the
/// Mac stays on ssh ("no tailscale on box"); a Mac off the tailnet stays on
/// ssh too; when the host's tailnet comes up, the next connect re-learns the
/// address over ssh and uses QUIC. `quic_bind` is the escape hatch.
#[tokio::test(flavor = "multi_thread")]
async fn no_tailnet_uses_ssh_until_tailscale_comes_up() {
    let r = Remote::new();
    r.set_tailnet(false);
    let mac = Mac::new();
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "n"))).await.unwrap_or_else(|f| panic!("{f}\n{}", r.ssh_log()));
    let t = hc.transport().unwrap();
    assert_eq!((t.transport, t.reason.as_deref()), ("ssh", Some("no tailscale on box")), "{t}");
    let _ = hc.call::<m::SessionList>(&Empty {}).await.unwrap();
    hc.close();
    assert!(r.daemon_toml().contains("tailnet:"), "listener configured, waiting for a tailnet: {}", r.daemon_toml());
    let st: serde_json::Value = serde_json::from_slice(&std::fs::read(r.socket().with_extension("quic")).unwrap()).unwrap();
    assert_eq!(st["addrs"], serde_json::json!([]), "nothing bound without Tailscale (never the LAN address)");
    assert!(mac.store().get("box").tailnet.is_empty());

    // the host joins the tailnet: the daemon binds it on its own; the next connect re-learns it over ssh
    r.set_tailnet(true);
    let before = r.provisions();
    let t0 = Instant::now();
    let hc = loop {
        let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "n"))).await.unwrap();
        if transport_of(&hc) == "quic" || t0.elapsed() > Duration::from_secs(10) {
            break hc;
        }
        hc.close();
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(transport_of(&hc), "quic", "{:?}", hc.transport());
    assert!(r.provisions() > before, "re-learned over ssh");
    assert_eq!(mac.store().get("box").tailnet, vec!["127.0.0.1".to_owned()]);
    hc.close();

    // this Mac leaves the tailnet: ssh, saying why
    let ifs = mac_env().join("ifaddrs");
    std::fs::write(&ifs, "en0 192.168.7.7\n").unwrap();
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "n"))).await.unwrap();
    let t = hc.transport().unwrap();
    std::fs::write(&ifs, "en0 192.168.7.7\nutun3 127.0.0.1\n").unwrap();
    assert_eq!((t.transport, t.reason.as_deref()), ("ssh", Some("no tailscale on this Mac")), "{t}");
    hc.close();

    // escape hatch: no Tailscale anywhere, quic_bind = an explicit address → QUIC to ssh's HostName
    r.set_tailnet(false);
    let mut a = mac.auto(&r, Transport::Auto, "n");
    a.bind = Some(format!("127.0.0.1:{}", r.port));
    let hc = connect(Arc::new(a)).await.unwrap();
    assert_eq!(transport_of(&hc), "quic", "{:?}\n{}", hc.transport(), r.daemon_toml());
    assert!(r.daemon_toml().contains(&format!("listen = \"127.0.0.1:{}\"", r.port)), "{}", r.daemon_toml());
    hc.close();
}

/// 8. QR pairing end to end: `mmux quic pair-token` (over ssh) → a phone with
/// its own cert claims it over QUIC at the link's address → `mmux quic
/// clients` lists it → `mmux quic revoke <label>` blocks its reconnect.
#[tokio::test(flavor = "multi_thread")]
async fn pair_token_qr_flow() {
    let r = Remote::new();
    mac_env();
    let cfg = r.root.join("config.toml");
    std::fs::write(&cfg, format!("[hosts.box]\ntarget = \"{}\"\nquic_port = {}\n", r.target(), r.port)).unwrap();
    let (code, out, err) = cli(&["quic", "pair-token", "--label", "iphone", "--host", "box", "--ttl", "5m", "--json"], &cfg);
    assert_eq!(code, 0, "{out}{err}\n{}", r.ssh_log());
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let uri = v[0]["token"]["uri"].as_str().unwrap().to_owned();
    let t = transport::PairToken::parse_uri(&uri).unwrap();
    assert_eq!((t.host.as_str(), t.label.as_str(), t.daemon_fp.clone()), ("box", "iphone", r.server_fp()));
    assert_eq!(t.addrs, vec![format!("127.0.0.1:{}", r.port)], "the host's Tailscale address");
    assert!(!r.ssh_log().contains(&t.token), "the token never appears in a command line");
    assert!(!std::fs::read_to_string(r.home.join(".config/mmux/quic/pair_tokens")).unwrap().contains(&t.token), "stored hashed");
    // the phone
    let phone = mmux_quic::Identity::generate("phone").unwrap();
    let fp: mmux_quic::Fingerprint = t.daemon_fp.parse().unwrap();
    let st = mmux_quic::connect(&t.addrs[0], &mmux_quic::ClientOpts::new(phone.clone(), fp)).await.expect("admitted while the token is live");
    let mut c = mmuxd::testclient::TestClient::new(st);
    let params = mmux_proto::value::to_value(&mmux_quic::pairing::PairClaimParams { token: t.token.clone(), label: "Phone 15".into() }).unwrap();
    let res = c.call_raw(mmux_quic::pairing::PAIR_CLAIM, params).await.unwrap().expect("claimed");
    let res: mmux_quic::pairing::PairClaimResult = mmux_proto::value::from_value(&res).unwrap();
    assert_eq!(res.fingerprint, phone.fingerprint().to_string());
    c.hello().await.expect("same connection is a full client now");
    drop(c);
    let (code, out, _) = cli(&["quic", "clients", "--host", "box"], &cfg);
    assert_eq!(code, 0);
    let line = out.lines().find(|l| l.contains(&phone.fingerprint().to_string())).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("iphone") && line.contains("paired") && line.contains("pair-token"), "{line}");
    let (code, out, _) = cli(&["quic", "revoke", "iphone", "--host", "box"], &cfg);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(&format!("box: revoked {}", phone.fingerprint())), "{out}");
    let refused = match mmux_quic::connect(&t.addrs[0], &mmux_quic::ClientOpts::new(phone, fp)).await {
        Err(_) => true,
        Ok(st) => mmuxd::testclient::TestClient::new(st).hello().await.is_err(),
    };
    assert!(refused, "revoked phone can't reconnect");
}

/// 9. Migration from the all-interfaces release: a host provisioned with
/// `[quic] listen = "[::]:<port>"` and a running daemon bound there moves to
/// its Tailscale address on the next connect: daemon.toml rewritten, the
/// running daemon re-binds (same pid), the Mac re-learns the address.
#[tokio::test(flavor = "multi_thread")]
async fn all_interfaces_host_migrates_to_tailscale_on_next_connect() {
    let r = Remote::new();
    let mac = Mac::new();
    std::fs::create_dir_all(r.home.join(".config/mmux")).unwrap();
    std::fs::write(r.home.join(".config/mmux/daemon.toml"), format!("[quic]\nlisten = \"[::]:{}\"\n", r.port)).unwrap();
    let out = r.ssh().exec(&["~/.local/bin/mmuxd", "serve", "--daemonize"], None).await.unwrap();
    assert!(out.success(), "{}", out.stderr);
    let status = || -> serde_json::Value { std::fs::read(r.socket().with_extension("quic")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() };
    let t0 = Instant::now();
    while status()["addrs"] != serde_json::json!([format!("[::]:{}", r.port)]) && t0.elapsed() < T {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(status()["addrs"], serde_json::json!([format!("[::]:{}", r.port)]), "the old release's listener: every interface");
    let pid = std::fs::read_to_string(r.socket().with_extension("pid")).unwrap();
    // the Mac's record from the old release: pin + port, no tailnet address
    let fp = r.server_fp();
    mac.store().update("box", |rec| {
        rec.target = r.target();
        rec.server_fp = Some(fp.clone());
        rec.port = Some(r.port);
    });
    let hc = connect(Arc::new(mac.auto(&r, Transport::Auto, "n"))).await.unwrap_or_else(|f| panic!("{f}\n{}", r.ssh_log()));
    assert_eq!(transport_of(&hc), "quic", "{:?}", hc.transport());
    assert_eq!(hc.transport().unwrap().addr, format!("127.0.0.1:{}", r.port));
    hc.close();
    assert!(r.daemon_toml().contains(&format!("listen = \"tailnet:{}\"", r.port)), "{}", r.daemon_toml());
    assert_eq!(status()["addrs"], serde_json::json!([format!("127.0.0.1:{}", r.port)]), "re-bound to the tailnet address only");
    assert_eq!(std::fs::read_to_string(r.socket().with_extension("pid")).unwrap(), pid, "same daemon");
    assert_eq!(mac.store().get("box").tailnet, vec!["127.0.0.1".to_owned()]);
}
