//! The phone's view, end to end: a real mmuxd (in-process, temp socket, QUIC
//! listener on 127.0.0.1) and `mmux-client` used exactly as an app would.
//! libghostty-vt (mmux-vt) stands in for the app's Ghostty surface: every
//! Snapshot resets it, every Data is fed, and its screen must equal the
//! daemon's own (pane.snapshot rendered by a fresh Ghostty terminal).
//!
//! QR (one-time token) → pair.claim → connect → list → attach → Ghostty
//! screen == daemon → input echo → resize (`stty size`) → migration (rebind)
//! → hard drop + resume → suspend + resume (replay, then snapshot fallback) →
//! exit → detach → revoke.
//!
//! Pairing goes through the daemon's real pre-auth path: a token in its store
//! (`PairTokens::create`, what `mmuxd quic-provision --pair-token` does) admits
//! the unpaired phone cert to `pair.claim` on the daemon's own QUIC listener; same
//! wire behavior, then the stream is handed to the real daemon.

use std::{path::Path, sync::Arc, time::Duration};

use mmux_client::{pair_all, ClientIdentity, ConnectOptions, Connection, ConnectionState, Error, HostEndpoint, HostEvent, PaneEvent, PaneStream, PairingPayload};
use mmux_core::connector::pair::{pair_host, PairToken};
use mmux_quic::pairing::{ClientMeta, PairTokens};
use mmux_proto::{
    ids::{PaneId, SessionId},
    methods::{m, PaneRef, PaneSpawnParams, PaneWriteParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmux_quic::{AuthorizedClients, Fingerprint, Identity};
use mmux_vt::{Terminal, TextRange};
use mmuxd::{server, testclient::TestClient, Config, Daemon};

const T: Duration = Duration::from_secs(20);

struct Host {
    dir: tempfile::TempDir,
    sock: std::path::PathBuf,
    qdir: std::path::PathBuf,
    port: u16,
    server_fp: Fingerprint,
}

/// mmuxd on a temp socket + QUIC on 127.0.0.1:<random>, like `mmux daemon serve --quic`.
async fn start_host() -> Host {
    let dir = tempfile::Builder::new().prefix("mmc").tempdir_in("/tmp").unwrap();
    let d = dir.path();
    let mut cfg = Config::new(d.join("run/mmuxd.sock"));
    cfg.state_dir = d.join("state");
    cfg.shell_integration_dir = Some(d.join("si"));
    cfg.plugins_dir = Some(d.join("plugins"));
    cfg.git_watch = false;
    let home = d.join("home");
    std::fs::create_dir_all(&home).unwrap();
    cfg.pane_env = vec![("HOME".into(), home.to_string_lossy().into_owned()), ("PS1".into(), "$ ".into())];
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    let qdir = d.join("quic");
    let l = Arc::new(mmuxd::quic::bind("127.0.0.1:0".parse().unwrap(), &qdir).unwrap());
    let port = l.local_addr().unwrap().port();
    tokio::spawn(mmuxd::quic::serve(daemon, l, qdir.clone()));
    let server_fp = Identity::load(&qdir, "server").unwrap().fingerprint();
    Host { dir, sock, qdir, port, server_fp }
}

impl Host {
    /// Where the phone dials this host once paired (an unreachable address first: the dialer races them).
    fn endpoint(&self) -> HostEndpoint {
        let dead = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        HostEndpoint::new("e2e-host", &[self.server_fp], &[dead.to_string(), format!("127.0.0.1:{}", self.port)])
    }

    /// Already paired (tests that are not about pairing).
    fn authorize(&self, fp: Fingerprint) { AuthorizedClients::authorize(&AuthorizedClients::path(&self.qdir), fp, "phone").unwrap(); }

    /// "The Mac": a one-time token in the daemon's store (what `create_pair_token`
    /// gets back over ssh from `mmuxd quic-provision --pair-token`).
    fn issue(&self, ttl: Duration) -> PairToken {
        let (token, e) = PairTokens::create(&self.qdir, "iPhone", ttl, "client").unwrap();
        let addr = format!("127.0.0.1:{}", self.port);
        PairToken { token, host: "e2e-host".into(), label: e.label, daemon_fp: self.server_fp.to_string(), addrs: vec![addr], dns_name: None, port: self.port, expires_ms: e.expires_ms }
    }

    fn revoke(&self, fp: Fingerprint) { assert!(AuthorizedClients::revoke(&AuthorizedClients::path(&self.qdir), &fp).unwrap()); }

    /// "The Mac": a plain unix-socket client.
    async fn mac(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// The Mac creates a session with an interactive sh; it prints a title, colors and lines.
async fn mac_session(mac: &mut TestClient) -> (SessionId, PaneId) {
    let s = mac.ok::<m::SessionCreate>(&SessionCreateParams { name: "work".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let r = mac
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s,
            kind: PaneKind::Command,
            argv: Some(vec!["/bin/sh".into()]),
            cwd: Some("/tmp".into()),
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        })
        .await;
    let pane = r.pane.id;
    // stop following it from the "Mac" (its unread channel must not matter)
    let _ = mac.call::<m::PaneDetach>(&PaneRef { pane }).await;
    write(mac, pane, "printf '\\033]2;phone-e2e\\007\\033[1;31mRED\\033[0m plain\\n'; i=0; while [ $i -lt 40 ]; do i=$((i+1)); echo row-$i; done\n").await;
    (s, pane)
}

async fn write(mac: &mut TestClient, pane: PaneId, s: &str) { mac.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: s.as_bytes().to_vec() }).await; }

/// The app side of one pane: a Ghostty terminal fed from the stream.
struct Surface {
    stream: PaneStream,
    term: Terminal,
    next_seq: Option<u64>,
    /// Data bytes since the last snapshot (to count lines exactly once).
    log: Vec<u8>,
    snapshots: usize,
    events: Vec<String>,
    last: Option<PaneEvent>,
}

impl Surface {
    fn new(stream: PaneStream) -> Self { Self { stream, term: Terminal::new(1, 1, 2000).unwrap(), next_seq: None, log: Vec::new(), snapshots: 0, events: Vec::new(), last: None } }

    /// Apply one event like the app does. Returns false at the end of the stream.
    fn apply(&mut self, ev: PaneEvent) -> bool {
        match &ev {
            PaneEvent::Snapshot { bytes, seq, cols, rows } => {
                // reset = a fresh terminal at the snapshot's size, then the bytes
                self.term = Terminal::new(*cols, *rows, 2000).unwrap();
                self.term.feed(bytes);
                self.next_seq = Some(*seq);
                self.log.clear();
                self.snapshots += 1;
                self.events.push(format!("snapshot@{seq} {cols}x{rows}"));
            }
            PaneEvent::Data { bytes, seq } => {
                let want = self.next_seq.expect("Data before any Snapshot");
                assert_eq!(*seq, want, "Data must be contiguous (no gap, no overlap)");
                self.term.feed(bytes);
                self.log.extend_from_slice(bytes);
                self.next_seq = Some(seq + bytes.len() as u64);
            }
            other => self.events.push(format!("{other:?}")),
        }
        let end = ev.is_terminal();
        self.last = Some(ev);
        !end
    }

    /// Pump events until `pred` holds.
    async fn until(&mut self, what: &str, mut pred: impl FnMut(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + T;
        while !pred(self) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, self.stream.next()).await {
                Ok(Some(ev)) => {
                    if !self.apply(ev) && !pred(self) {
                        panic!("{what}: stream ended: {:?}; events {:?}", self.last, self.events);
                    }
                }
                Ok(None) => panic!("{what}: stream closed; events {:?}", self.events),
                Err(_) => panic!("{what}: timed out; screen:\n{}\nevents {:?}", self.screen(), self.events),
            }
        }
    }

    /// Drain whatever is queued right now (short idle window).
    async fn settle(&mut self) {
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(150), self.stream.next()).await {
            if !self.apply(ev) {
                return;
            }
        }
    }

    fn screen(&self) -> String { trim(&self.term.text(TextRange::Viewport)) }
}

fn trim(s: &str) -> String { s.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim_end().to_owned() }

/// The daemon's view: its snapshot rendered by a fresh Ghostty terminal.
async fn daemon_screen(conn: &Connection, pane: PaneId) -> (String, u16, u16) {
    let s = conn.host_conn().call::<m::PaneSnapshot>(&PaneRef { pane }).await.unwrap();
    let mut t = Terminal::new(s.size.cols, s.size.rows, 2000).unwrap();
    t.feed(&s.bytes);
    (trim(&t.text(TextRange::Viewport)), s.size.cols, s.size.rows)
}

/// The "works with Ghostty" check: the phone's Ghostty screen equals the daemon's.
async fn assert_same_screen(conn: &Connection, sf: &mut Surface, pane: PaneId, when: &str) {
    let deadline = tokio::time::Instant::now() + T;
    loop {
        sf.settle().await;
        let (want, cols, rows) = daemon_screen(conn, pane).await;
        let got = sf.screen();
        if got == want && (sf.term.cols(), sf.term.rows()) == (cols, rows) {
            assert!(!got.is_empty(), "{when}: empty screen");
            return;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("{when}: phone Ghostty screen != daemon\n--- phone {}x{}\n{got}\n--- daemon {cols}x{rows}\n{want}\nevents {:?}", sf.term.cols(), sf.term.rows(), sf.events);
        }
    }
}

fn phone_identity(dir: &Path) -> ClientIdentity { ClientIdentity::in_dir(dir.join("phone-id"), "Test iPhone").unwrap() }

fn opts() -> ConnectOptions { ConnectOptions { client_name: "e2e-phone".into(), connect_timeout: Duration::from_secs(3), ..Default::default() } }

async fn wait_state(conn: &Connection, what: &str, pred: impl Fn(&ConnectionState) -> bool) {
    let deadline = tokio::time::Instant::now() + T;
    while !pred(&conn.state()) {
        assert!(tokio::time::Instant::now() < deadline, "{what}: state stuck at {:?}", conn.state());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_pairs_attaches_and_survives_the_network() {
    let host = start_host().await;
    let mut mac = host.mac().await;
    let (session, pane) = mac_session(&mut mac).await;

    // ---- the phone app's first launch: a key on the device; not paired: refused fast, as Auth
    let id = phone_identity(host.dir.path());
    let t0 = std::time::Instant::now();
    match Connection::connect(&host.endpoint(), &id, opts()).await {
        Err(Error::Auth(why)) => println!("unpaired phone refused: {why}"),
        Err(e) => panic!("want Auth, got {e:?}"),
        Ok(_) => panic!("unauthorized phone connected"),
    }
    assert!(t0.elapsed() < Duration::from_secs(10), "auth failure must not retry: {:?}", t0.elapsed());

    // ---- pair: the Mac issues a one-time token, the QR carries it, the phone claims it
    let qr = PairingPayload::new(Some("iPhone"), vec![pair_host(&host.issue(Duration::from_secs(600)), "e2e-host")]).to_uri();
    let payload = PairingPayload::parse(&qr).unwrap();
    assert!(!qr.contains("PRIVATE"), "no key in the QR");
    let mut res = pair_all(&payload, &id, None, opts()).await.unwrap();
    let (paired, claimed) = res.remove(0).result.expect("claimed");
    assert_eq!((claimed.fingerprint.as_str(), claimed.label.as_str()), (id.fingerprint().to_string().as_str(), "iPhone"));
    assert!(paired.sessions().await.is_ok(), "the claiming connection carries on");
    paired.close();
    // single use: another device scanning the same QR is refused, as Claim (not Auth/Unreachable), fast;
    // a second live token keeps the daemon's pre-auth door open, so this is the claim itself failing
    let _other = host.issue(Duration::from_secs(600));
    let thief = ClientIdentity::in_dir(host.dir.path().join("thief-id"), "Other phone").unwrap();
    match pair_all(&payload, &thief, None, opts()).await.unwrap().remove(0).result {
        Err(Error::Claim(m)) => assert!(m.contains("already used"), "{m}"),
        r => panic!("want Claim, got {:?}", r.err()),
    }

    // ---- connect + list
    let conn = Connection::connect(&host.endpoint(), &id, opts()).await.unwrap();
    assert!(matches!(conn.state(), ConnectionState::Connected { .. }), "{:?}", conn.state());
    let mut host_events = conn.events();
    let sessions = conn.sessions().await.unwrap();
    let s = sessions.iter().find(|s| s.id == session).expect("the Mac's session is listed");
    assert_eq!((s.name.as_str(), s.panes.as_slice()), ("work", &[pane][..]));
    let mut panes = Vec::new();
    for _ in 0..100 {
        panes = conn.panes().await.unwrap();
        if panes.iter().any(|p| p.id == pane && p.title == "phone-e2e") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let p = panes.iter().find(|p| p.id == pane).unwrap();
    assert_eq!((p.title.as_str(), p.session_name.as_str(), p.exited), ("phone-e2e", "work", false), "{p:?}");
    assert!(p.cwd.starts_with("/tmp") || p.cwd.starts_with("/private/tmp"), "{p:?}");

    // ---- attach at the phone's size: Snapshot first, at that size, then Data
    let mut sf = Surface::new(conn.attach(pane, 100, 30).await.unwrap());
    sf.until("first snapshot", |s| s.snapshots > 0).await;
    assert!(sf.events[0].starts_with("snapshot@"), "{:?}", sf.events);
    sf.until("snapshot at the phone's size", |s| (s.term.cols(), s.term.rows()) == (100, 30)).await;
    assert!(sf.screen().contains("row-40"), "{}", sf.screen());
    assert_same_screen(&conn, &mut sf, pane, "after attach").await;
    // colors survived the snapshot (the bold red cell)
    let style = sf.term.text(TextRange::Scrollback { last_n: 100 });
    assert!(style.contains("RED plain"), "{style}");

    // ---- input echo (bytes from the app's key encoder)
    sf.stream.input(b"echo hello-$((6*7))\r").await.unwrap();
    sf.until("echo", |s| s.screen().contains("hello-42")).await;
    assert_same_screen(&conn, &mut sf, pane, "after input").await;

    // ---- resize: the pty follows the surface
    sf.stream.resize(90, 20).await.unwrap();
    sf.term.resize(90, 20).unwrap(); // the app's surface changed size first
    sf.stream.input(b"stty size\r").await.unwrap();
    sf.until("stty size", |s| s.screen().contains("20 90")).await;
    assert_same_screen(&conn, &mut sf, pane, "after resize").await;

    // ---- network change while connected: QUIC migration, same connection, no resync
    let snaps = sf.snapshots;
    let ev_before = sf.events.len();
    conn.network_changed();
    sf.stream.input(b"i=0; while [ $i -lt 200 ]; do i=$((i+1)); echo mig-$i; done\r").await.unwrap();
    sf.until("output after migration", |s| String::from_utf8_lossy(&s.log).contains("mig-200\r\n")).await;
    assert_eq!(sf.snapshots, snaps, "migration: no snapshot");
    assert!(!sf.events[ev_before..].iter().any(|e| e.contains("Reconnecting")), "migration must not reconnect: {:?}", &sf.events[ev_before..]);
    let log = String::from_utf8_lossy(&sf.log).into_owned();
    for i in 1..=200 {
        assert_eq!(log.matches(&format!("mig-{i}\r\n")).count(), 1, "mig-{i} exactly once");
    }
    assert_same_screen(&conn, &mut sf, pane, "after migration").await;

    // ---- hard drop mid-output: reconnect + resume_seq, every byte exactly once
    sf.log.clear();
    sf.stream.input(b"i=0; while [ $i -lt 400 ]; do i=$((i+1)); echo drop-$i; [ $((i % 40)) = 0 ] && sleep 0.05; done; echo DROP-END-$((1+1))\r").await.unwrap();
    sf.until("output started", |s| String::from_utf8_lossy(&s.log).contains("drop-10\r\n")).await;
    conn.simulate_drop();
    sf.until("resumed", |s| s.events.iter().any(|e| e.contains("Reconnected"))).await;
    sf.until("output finished", |s| String::from_utf8_lossy(&s.log).contains("DROP-END-2\r\n")).await;
    assert!(sf.events.iter().any(|e| e.contains("Reconnecting")), "{:?}", sf.events);
    assert!(sf.events.iter().any(|e| e == "Reconnected { resumed: true }"), "{:?}", sf.events);
    assert_eq!(sf.snapshots, snaps, "short drop: replay, not a snapshot");
    let log = String::from_utf8_lossy(&sf.log).into_owned();
    for i in 1..=400 {
        assert_eq!(log.matches(&format!("drop-{i}\r\n")).count(), 1, "drop-{i} exactly once after the drop\n{log:?}\n{:?}", sf.events);
    }
    assert_same_screen(&conn, &mut sf, pane, "after drop + resume").await;

    // ---- background: suspend holds the socket closed; output while away; foreground resumes it
    conn.suspend();
    assert_eq!(conn.state(), ConnectionState::Suspended, "suspend is immediate for the UI");
    write(&mut mac, pane, "echo while-away-$((40+2))\n").await;
    // typed on the phone while away: kept, delivered after resume (not an error)
    tokio::time::sleep(Duration::from_millis(300)).await;
    sf.stream.input(b"echo typed-away-$((1+2))\r").await.expect("input while suspended is queued");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(conn.state(), ConnectionState::Suspended, "no reconnect while suspended");
    sf.settle().await;
    assert!(!sf.screen().contains("while-away-42"), "suspended: nothing delivered yet");
    conn.resume();
    sf.until("caught up after resume", |s| s.screen().contains("while-away-42")).await;
    sf.until("queued input delivered", |s| s.screen().contains("typed-away-3")).await;
    // typed right after a suspend/resume blip (the pump has not seen Reconnecting yet): not lost
    conn.suspend();
    conn.resume();
    sf.stream.input(b"echo blip-$((2+5))\r").await.expect("queued");
    sf.until("input across a blip", |s| s.screen().contains("blip-7")).await;
    wait_state(&conn, "connected after resume", |s| matches!(s, ConnectionState::Connected { .. })).await;
    assert_eq!(sf.snapshots, snaps, "short background: replayed from seq");
    assert_same_screen(&conn, &mut sf, pane, "after resume").await;

    // ---- long background: more output than the host's replay ring → Snapshot, then live again
    conn.suspend();
    wait_state(&conn, "suspended again", |s| *s == ConnectionState::Suspended).await;
    write(&mut mac, pane, "head -c 400000 /dev/zero | tr '\\0' 'x' | fold -w 79; echo; echo LONG-AWAY-$((2*3))\n").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    conn.resume();
    sf.until("snapshot after a long background", |s| s.snapshots > snaps).await;
    sf.until("live after snapshot", |s| s.screen().contains("LONG-AWAY-6")).await;
    sf.until("Reconnected{resumed: false} after the snapshot", |s| s.events.iter().any(|e| e == "Reconnected { resumed: false }")).await;
    assert_same_screen(&conn, &mut sf, pane, "after snapshot fallback").await;
    sf.stream.input(b"clear; echo back-$((1+1))-live\r").await.unwrap();
    sf.until("input after snapshot", |s| s.screen().contains("back-2-live")).await;
    assert_same_screen(&conn, &mut sf, pane, "live after snapshot fallback").await;

    // ---- a second pane: create from the phone, detach; it keeps running on the host
    let (ns, mut np) = {
        let (info, st) = conn.create_session("from-phone", 60, 15, Some("/tmp".into()), None).await.unwrap();
        (info, Surface::new(st))
    };
    np.until("blank snapshot for a new pane", |s| s.snapshots == 1).await;
    // This pane uses the user's shell, including fish. Keep the expected
    // output out of the typed command so a terminal echo alone cannot pass.
    np.stream.input(b"printf 'new-pane-%s\\n' 7\r").await.unwrap();
    np.until("new pane echo", |s| s.screen().contains("new-pane-7")).await;
    np.stream.detach().await.unwrap();
    np.until("detached", |s| matches!(s.last, Some(PaneEvent::Detached { .. }))).await;
    assert!(np.stream.next().await.is_none(), "stream ends after Detached");
    let listed = conn.panes().await.unwrap();
    assert!(listed.iter().any(|p| p.id == ns.panes[0] && !p.exited), "detached pane still runs: {listed:?}");

    // host events reached the phone (list change from create_session)
    let mut saw_list = false;
    while let Ok(ev) = host_events.try_recv() {
        saw_list |= ev == HostEvent::ListChanged;
    }
    assert!(saw_list, "ListChanged after create_session");

    // ---- exit: the last event carries the status
    sf.stream.input(b"exit 3\r").await.unwrap();
    sf.until("exited", |s| matches!(s.last, Some(PaneEvent::Exited { .. }))).await;
    assert_eq!(sf.last, Some(PaneEvent::Exited { code: Some(3), signal: None }));

    // ---- revocation (`mmux quic revoke`): the next reconnect fails for good
    let mut np2 = Surface::new(conn.attach(ns.panes[0], 60, 15).await.unwrap());
    np2.until("reattach snapshot", |s| s.snapshots == 1).await;
    host.revoke(id.fingerprint());
    conn.simulate_drop();
    np2.until("failed after revoke", |s| matches!(s.last, Some(PaneEvent::Failed { .. }))).await;
    wait_state(&conn, "failed", |s| matches!(s, ConnectionState::Failed { .. })).await;
    println!("events: {:?}", sf.events);
}

/// A pairing whose first fingerprint is stale (daemon identity rotated, both
/// listed) still connects; one with only a wrong fingerprint is Auth.
#[tokio::test]
async fn pairing_fingerprints_are_pins() {
    let host = start_host().await;
    let id = phone_identity(host.dir.path());
    host.authorize(id.fingerprint());
    let other = Identity::generate("old").unwrap().fingerprint();
    let addr = vec![format!("127.0.0.1:{}", host.port)];
    let rotated = HostEndpoint::new("h", &[other, host.server_fp], &addr);
    let conn = Connection::connect(&rotated, &id, opts()).await.expect("second pin accepted");
    assert!(conn.sessions().await.is_ok());
    conn.close();
    let wrong = HostEndpoint::new("h", &[other], &addr);
    match Connection::connect(&wrong, &id, opts()).await {
        Err(Error::Auth(why)) => assert!(why.contains("fingerprint mismatch"), "{why}"),
        Err(e) => panic!("want Auth, got {e:?}"),
        Ok(_) => panic!("connected to a daemon that is not the paired one"),
    }
    // nothing listening at all: Unreachable (not Auth)
    let dead = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let nobody = HostEndpoint::new("h", &[host.server_fp], &[dead.to_string()]);
    let o = ConnectOptions { connect_timeout: Duration::from_millis(400), initial_attempts: 1, ..opts() };
    match Connection::connect(&nobody, &id, o.clone()).await {
        Err(Error::Unreachable(m)) => assert!(m.contains("is the host on a network") && !m.contains("Tailscale"), "{m}"),
        r => panic!("want Unreachable, got {:?}", r.err()),
    }
    // a tailnet address that does not answer: the error points at the phone's Tailscale
    // (100.100.100.101 is tailnet space; nothing on loopback test machines routes it)
    let ts = HostEndpoint::new("box", &[host.server_fp], &["100.100.100.101:7787".into()]);
    match Connection::connect(&ts, &id, o).await {
        Err(Error::Unreachable(m)) => assert!(m.contains("is Tailscale connected on this phone?"), "{m}"),
        r => panic!("want Unreachable, got {:?}", r.err()),
    }
}

/// `network_changed()` while connected moves the connection to a new local
/// socket (migration); the daemon keeps the same connection.
#[tokio::test]
async fn network_changed_migrates_to_a_new_socket() {
    let host = start_host().await;
    let id = phone_identity(host.dir.path());
    host.authorize(id.fingerprint());
    let conn = Connection::connect(&host.endpoint(), &id, opts()).await.unwrap();
    assert!(conn.host_conn().client().is_some());
    let before = conn.local_udp_addr().unwrap();
    conn.network_changed();
    let after = conn.local_udp_addr().unwrap();
    assert_ne!(before, after, "rebound to a new UDP socket");
    // still the same protocol connection: a call works without a reconnect
    assert!(conn.sessions().await.is_ok());
    assert_eq!(conn.host_conn().stats().connects, 1, "no reconnect");
}

/// Scan and done, several hosts: one QR, each host claimed on its own; a
/// stale token fails for that host only; the paired connection attaches and
/// the phone's Ghostty screen equals the daemon's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_qr_pairs_each_host_and_reports_each() {
    let (a, b) = (start_host().await, start_host().await);
    let id = phone_identity(a.dir.path());
    let mut mac = a.mac().await;
    let (_, pane) = mac_session(&mut mac).await;

    // box: this phone's token is stale; another device's live token keeps pre-auth open there
    let stale = b.issue(Duration::from_millis(1));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let _other = b.issue(Duration::from_secs(600));
    let qr = PairingPayload::new(Some("iPhone"), vec![pair_host(&a.issue(Duration::from_secs(600)), "atlas"), pair_host(&stale, "box")]).to_uri();
    let res = pair_all(&PairingPayload::parse(&qr).unwrap(), &id, Some("Calvin's iPhone"), opts()).await.unwrap();
    let names: Vec<_> = res.iter().map(|r| (r.host.name.as_str(), r.result.is_ok())).collect();
    assert_eq!(names, [("atlas", true), ("box", false)]);
    match &res[1].result {
        Err(Error::Claim(m)) => assert!(m.contains("expired"), "{m}"),
        r => panic!("box: want Claim, got {:?}", r.as_ref().err()),
    }
    assert!(!AuthorizedClients::load(&AuthorizedClients::path(&b.qdir)).unwrap().contains(&id.fingerprint()), "box did not authorize");
    let auth_a = std::fs::read_to_string(AuthorizedClients::path(&a.qdir)).unwrap();
    assert!(auth_a.contains(&id.fingerprint().to_string()) && auth_a.contains("iPhone"), "{auth_a}");
    let meta = ClientMeta::load(&a.qdir);
    assert_eq!(meta.get(&id.fingerprint().to_string()).and_then(|c| c.device.as_deref()), Some("Calvin's iPhone"), "device name kept");

    // the claiming connection itself attaches; Ghostty == daemon
    let (conn, _) = res.into_iter().next().unwrap().result.unwrap();
    let mut sf = Surface::new(conn.attach(pane, 90, 25).await.unwrap());
    sf.until("snapshot", |s| s.snapshots > 0 && s.screen().contains("row-40")).await;
    assert_same_screen(&conn, &mut sf, pane, "after pairing").await;
    sf.stream.input(b"echo paired-$((6*7))\r").await.unwrap();
    sf.until("echo", |s| s.screen().contains("paired-42")).await;
    assert_same_screen(&conn, &mut sf, pane, "after input").await;
}
