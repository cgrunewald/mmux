//! f24 app streams (harness/apps/CONTRACTS.md §7.5, §9.3.3.2): duplex byte
//! streams between app instances, set up over the bus and spliced by the
//! relay that routes the pair, flow-controlled end to end.
//!
//! ```text
//!  worker (demo, on n1) ── SDK client ── app socket ── mmuxd n1 ══╗
//!                                                                 ╠══ Relay("mac", fleet docs: built-in rules + placement)
//!  server (demo, on n2, streams = ["data"]) ── mmuxd n2 ══════════╝     intercept mmux.stream.open ─► splice
//!  other/server (another app, on n2)
//!
//!  stream.open{to: role:demo/server, name} ─► {stream, path}   (one-shot unix socket on n1)
//!  server gets stream.incoming{stream, name, from, role, path}  (one-shot unix socket on n2)
//! ```

mod common;

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

use common::{config, tmpdir, T};
use mmux_app_sdk::{client::Client, AppError, ErrorCode as SdkCode};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{talk::builtin_rules, AppPlacement, FleetPolicy, Placement, RolePlacement};
use mmux_proto::fleet::reason;
use mmux_relay::{policy, FleetDocs, Nodes, Relay, RelayEvent, StaticNodes};
use mmuxd::{
    apps::appsock::{AppIdent, AppSocket},
    server, Daemon,
};
use serde_json::{json, Value as Json};

const MIB: usize = 1 << 20;

/// f47: the daemon's stream timers for these tests (daemon.toml `[apps]`; production: 10 s
/// one-shot accept, 5 s EOF grace). Accept stays well above a test's own connect latency.
fn fast_timers() -> mmuxd::config::AppsSection { mmuxd::config::AppsSection { stream_accept_ms: 1_500, stream_eof_grace_ms: 200, ..Default::default() } }

const WINDOW: u64 = mmux_relay::streams::WINDOW as u64;

struct Node {
    _dir: tempfile::TempDir,
    daemon: Arc<Daemon>,
}

/// n1 (worker) + n2 (server, other/server) behind the Mac relay; app sockets bound.
struct Fleet {
    nodes: Vec<Node>,
    relay: Relay,
    _sockets: Vec<AppSocket>,
    worker: Arc<Client>,
    server: Arc<Client>,
    server_notes: mpsc::Receiver<mmux_app_sdk::client::Notification>,
}

fn rp(node: &str) -> RolePlacement { RolePlacement { nodes: vec![node.into()], ..Default::default() } }

fn placement() -> Placement {
    let mut p = Placement::default();
    for (app, role, node) in [("demo", "worker", "n1"), ("demo", "server", "n2"), ("other", "server", "n2")] {
        p.apps.entry(app.into()).or_insert_with(AppPlacement::default).roles.insert(role.into(), rp(node));
    }
    p
}

fn ident(app: &str, role: &str, node: &str, streams: &[&str]) -> AppIdent {
    AppIdent { app: app.into(), role: role.into(), node: node.into(), version: "abcd1234".into(), streams: streams.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// Run blocking SDK / socket code off the runtime.
async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

impl Fleet {
    async fn start() -> Fleet {
        let set = StaticNodes::new();
        let mut nodes = Vec::new();
        for name in ["n1", "n2"] {
            let dir = tmpdir();
            let mut cfg = config(dir.path());
            cfg.daemon.apps = fast_timers();
            let sock = cfg.socket.clone();
            let daemon = Daemon::new(cfg);
            tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
            let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
            let ui: Ui = Arc::new(NullUi);
            let opts = ConnectOpts { client_name: format!("streams-test-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
            set.insert(name, HostConn::connect(name, c, ui, opts).await.unwrap());
            nodes.push(Node { _dir: dir, daemon });
        }
        // relay.toml allows nothing: only the signed fleet policy's built-ins (mmux.stream.** within an app)
        let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, policy::parse("").unwrap(), "mac");
        relay.set_fleet(FleetDocs {
            fleet_pub: "fleetpub".into(),
            policy: Some((1, FleetPolicy { rules: builtin_rules(false), ..Default::default() })),
            placement: Some((1, placement())),
            ..Default::default()
        });
        for (n, name) in nodes.iter().zip(["n1", "n2"]) {
            assert!(wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == name).await, "{name} never attached");
        }
        let bind = |n: &Node, id: AppIdent| AppSocket::bind(Arc::downgrade(&n.daemon), id.clone(), &n.daemon.apps.socket_path(&id.app, &id.role)).unwrap();
        let w = bind(&nodes[0], ident("demo", "worker", "n1", &[]));
        let s = bind(&nodes[1], ident("demo", "server", "n2", &["data"]));
        let o = bind(&nodes[1], ident("other", "server", "n2", &["data"]));
        let (wp, sp) = (w.path().to_owned(), s.path().to_owned());
        let (worker, server) = blocking(move || (Arc::new(Client::connect(&wp).unwrap()), Arc::new(Client::connect(&sp).unwrap()))).await;
        let server_notes = server.notifications().unwrap();
        // the server's connection must be registered before anything is sent to it
        let s2 = server.clone();
        blocking(move || s2.call("app.hello", json!({"sdk": "test", "version": "0"})).unwrap()).await;
        Fleet { nodes, relay, _sockets: vec![w, s, o], worker, server, server_notes }
    }

    /// `stream.open` from the worker.
    async fn open(&self, to: &str, name: &str) -> Result<(String, PathBuf), AppError> {
        let (w, to, name) = (self.worker.clone(), to.to_owned(), name.to_owned());
        blocking(move || {
            let r = w.call_timeout("stream.open", json!({"to": to, "name": name}), T)?;
            Ok((r["stream"].as_str().unwrap().to_owned(), PathBuf::from(r["path"].as_str().unwrap())))
        })
        .await
    }

    /// The server's next `stream.incoming`.
    fn incoming(&self) -> Json {
        loop {
            let n = self.server_notes.recv_timeout(T).expect("no stream.incoming");
            if n.method == "stream.incoming" {
                return n.params;
            }
        }
    }

    /// Open a stream to the server and connect both ends.
    async fn pair(&self) -> (String, UnixStream, UnixStream) {
        let (id, path) = self.open("role:demo/server", "data").await.unwrap();
        let inc = self.incoming();
        assert_eq!((inc["stream"].as_str(), inc["name"].as_str(), inc["from"].as_str(), inc["role"].as_str()), (Some(id.as_str()), Some("data"), Some("n1"), Some("worker")), "{inc}");
        let a = UnixStream::connect(&path).unwrap();
        let b = UnixStream::connect(inc["path"].as_str().unwrap()).unwrap();
        (id, a, b)
    }

    fn stream(&self, id: &str) -> Option<mmux_relay::streams::StreamInfo> { self.relay.app_streams().into_iter().find(|s| s.id == id) }
}

/// `n` bytes of a deterministic, position-dependent pattern (xorshift).
fn pattern(seed: u64, n: usize) -> Arc<Vec<u8>> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(n);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    Arc::new(v)
}

/// Read exactly `want.len()` bytes and compare them as they come; `pause` between reads.
fn read_expect(mut s: UnixStream, want: Arc<Vec<u8>>, chunk: usize, pause: Duration) -> UnixStream {
    let mut buf = vec![0u8; chunk];
    let mut at = 0;
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    while at < want.len() {
        let n = s.read(&mut buf).unwrap_or_else(|e| panic!("read at {at}: {e}"));
        assert!(n > 0, "EOF at {at} of {}", want.len());
        assert!(buf[..n] == want[at..at + n], "bytes differ in [{at}, {})", at + n);
        at += n;
        if !pause.is_zero() {
            std::thread::sleep(pause);
        }
    }
    s
}

fn err_of(r: Result<(String, PathBuf), AppError>) -> AppError { r.expect_err("stream.open should fail") }

// ------------------------------------------------------------------ bytes

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixty_four_mib_cross_byte_identical_both_ways_at_once() {
    let f = Fleet::start().await;
    let (id, a, b) = f.pair().await;
    let (ab, ba) = (pattern(1, 64 * MIB), pattern(2, 64 * MIB));
    let started = Instant::now();
    let spawn_write = |mut s: UnixStream, data: Arc<Vec<u8>>| std::thread::spawn(move || s.write_all(&data).unwrap());
    let wa = spawn_write(a.try_clone().unwrap(), ab.clone());
    let wb = spawn_write(b.try_clone().unwrap(), ba.clone());
    let (ab2, ba2) = (ab.clone(), ba.clone());
    let ra = std::thread::spawn(move || read_expect(a, ba2, 256 * 1024, Duration::ZERO));
    let rb = std::thread::spawn(move || read_expect(b, ab2, 256 * 1024, Duration::ZERO));
    let (a, b) = blocking(move || {
        wa.join().unwrap();
        wb.join().unwrap();
        (ra.join().unwrap(), rb.join().unwrap())
    })
    .await;
    eprintln!("64 MiB each way in {:?}", started.elapsed());
    let s = f.stream(&id).unwrap();
    assert_eq!((s.bytes_ab, s.bytes_ba), ((64 * MIB) as u64, (64 * MIB) as u64), "{s:?}");
    assert!(s.max_pending <= 2 * WINDOW, "the relay held {} B for one direction (window {WINDOW})", s.max_pending);
    drop((a, b));
    assert!(wait_for(T, || f.stream(&id).is_some_and(|s| !s.live)).await, "the stream never ended at the relay");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_reader_holds_the_relay_to_its_window() {
    let f = Fleet::start().await;
    let (id, mut a, b) = f.pair().await;
    let data = pattern(3, 6 * MIB);
    let d2 = data.clone();
    let writer = std::thread::spawn(move || {
        a.write_all(&d2).unwrap();
        a
    });
    // ~4 MB/s on the reader: the writer is far ahead the whole time
    let reader = std::thread::spawn(move || read_expect(b, data, 8 * 1024, Duration::from_millis(2)));
    let (a, b) = blocking(move || (writer.join().unwrap(), reader.join().unwrap())).await;
    let s = f.stream(&id).unwrap();
    eprintln!("slow reader: relay max_pending {} B, {} B moved", s.max_pending, s.bytes_ab);
    assert_eq!(s.bytes_ab, (6 * MIB) as u64);
    assert!(s.max_pending <= 2 * WINDOW, "a slow reader made the relay hold {} B (bound: 2 windows = {} B)", s.max_pending, 2 * WINDOW);
    drop((a, b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eof_from_one_side_closes_the_other_and_the_feed_shows_it() {
    let f = Fleet::start().await;
    let (id, mut a, mut b) = f.pair().await;
    let (mut a, b) = blocking(move || {
        a.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        b.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        b.write_all(b"pong").unwrap();
        a.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"pong");
        (a, b)
    })
    .await;
    assert!(f.stream(&id).is_some_and(|s| s.live));
    assert!(f.relay.state().bridges.iter().any(|b| b.id == format!("stream:{id}")), "live stream in the relay state");
    // the server closes: the worker reads EOF
    drop(b);
    let n = blocking(move || {
        a.set_read_timeout(Some(T)).unwrap();
        let mut buf = [0u8; 16];
        a.read(&mut buf)
    })
    .await;
    assert_eq!(n.unwrap(), 0, "the worker's end must see EOF");
    assert!(wait_for(T, || f.stream(&id).is_some_and(|s| !s.live)).await);
    let feed = f.relay.state().feed;
    let key = format!("stream:{id}");
    assert!(feed.iter().any(|e| matches!(&e.event, RelayEvent::BridgeUp { id } if *id == key)), "BridgeUp in the feed");
    assert!(feed.iter().any(|e| matches!(&e.event, RelayEvent::BridgeDown { id, .. } if *id == key)), "BridgeDown in the feed");
    // both daemons forgot it (slots, entries, socket paths)
    assert!(wait_for(T, || f.nodes[0].daemon.apps.streams.count("demo", "worker") == 0 && f.nodes[1].daemon.apps.streams.count("demo", "server") == 0).await);

    // and the other way round: the worker closes, the server reads EOF
    let (_, a, mut b) = f.pair().await;
    drop(a);
    let n = blocking(move || {
        b.set_read_timeout(Some(T)).unwrap();
        b.read(&mut [0u8; 16])
    })
    .await;
    assert_eq!(n.unwrap(), 0, "the server's end must see EOF");
}

// ------------------------------------------------------------------ refusals

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlisted_names_other_apps_and_non_roles_are_refused() {
    let f = Fleet::start().await;
    // the server's role does not list `logs`
    let e = err_of(f.open("role:demo/server", "logs").await);
    assert_eq!(e.code, SdkCode::NotFound, "{e:?}");
    assert!(f.incoming_none(), "no stream.incoming for a refused stream");
    // another app's role: app_scope at the relay
    let e = err_of(f.open("role:other/server", "data").await);
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some(reason::APP_SCOPE)), "{e:?}");
    // an unplaced role: no instance
    let e = err_of(f.open("role:demo/nope", "data").await);
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::NotFound, Some(reason::NO_INSTANCE)), "{e:?}");
    // a node, not a role
    let e = err_of(f.open("n2", "data").await);
    assert_eq!(e.code, SdkCode::InvalidParams, "{e:?}");
    // a bad name never leaves the daemon
    let e = err_of(f.open("role:demo/server", "Bad Name").await);
    assert_eq!(e.code, SdkCode::InvalidParams, "{e:?}");
    // nothing left behind on either daemon or the relay
    assert_eq!(f.nodes[0].daemon.apps.streams.count("demo", "worker"), 0);
    assert_eq!(f.nodes[1].daemon.apps.streams.count("demo", "server"), 0);
    assert!(f.relay.app_streams().is_empty());
}

impl Fleet {
    fn incoming_none(&self) -> bool { self.server_notes.recv_timeout(Duration::from_millis(200)).map(|n| n.method != "stream.incoming").unwrap_or(true) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sixty_fifth_stream_of_an_instance_is_busy() {
    let f = Fleet::start().await;
    for i in 0..64 {
        f.open("role:demo/server", "data").await.unwrap_or_else(|e| panic!("stream {i}: {e}"));
    }
    assert_eq!(f.relay.app_streams().iter().filter(|s| s.live).count(), 64);
    let e = err_of(f.open("role:demo/server", "data").await);
    assert_eq!(e.code, SdkCode::Busy, "{e:?}");
    // the refused one left nothing pending on the opener
    assert_eq!(f.nodes[0].daemon.apps.streams.count("demo", "worker"), 64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_one_shot_socket_takes_one_connection_and_vanishes_unused() {
    let f = Fleet::start().await;
    let (_, path) = f.open("role:demo/server", "data").await.unwrap();
    let inc = f.incoming();
    let server_path = PathBuf::from(inc["path"].as_str().unwrap());
    use std::os::unix::fs::PermissionsExt;
    for p in [&path, &server_path] {
        assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600, "{}", p.display());
    }
    // the worker connects once; a second connection is refused (the path is gone)
    let mut a = UnixStream::connect(&path).unwrap();
    assert!(wait_for(T, || !path.exists()).await, "the opener's socket path stays after its connection");
    assert!(UnixStream::connect(&path).is_err(), "a second connection must be refused");
    // the server never connects: its socket disappears after the accept wait (production 10 s),
    // and the worker sees EOF
    let accept = Duration::from_millis(fast_timers().stream_accept_ms);
    let opened = Instant::now();
    assert!(server_path.exists());
    let gone = wait_for(accept * 2 + Duration::from_secs(5), || !exists(&server_path)).await;
    assert!(gone, "the unused one-shot socket never went away");
    assert!(opened.elapsed() >= accept * 8 / 10, "gone after {:?}: too early (accept wait {accept:?})", opened.elapsed());
    assert!(UnixStream::connect(&server_path).is_err());
    let n = blocking(move || {
        let _ = a.set_read_timeout(Some(T)); // EINVAL on macOS once the peer already shut it down
        a.read(&mut [0u8; 8])
    })
    .await;
    assert_eq!(n.unwrap(), 0, "the opener's end closes when the other side never came");
    let _ = &f.server;
}

fn exists(p: &Path) -> bool { p.exists() }

/// f47: production stream timers are unchanged by the knobs (daemon.toml `[apps]` defaults).
#[test]
fn stream_timer_defaults_are_the_production_constants() {
    let d = mmuxd::config::AppsSection::default();
    assert_eq!(d.stream_accept_ms, 10_000);
    assert_eq!(mmuxd::apps::streams::ACCEPT_WAIT, Duration::from_secs(10));
    assert_eq!(d.stream_eof_grace_ms, 5_000);
    assert_eq!(mmuxd::streams::EOF_GRACE, Duration::from_secs(5));
}
