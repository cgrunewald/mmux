//! Bead 09b (hops): the hop count survives a republish, so a hook that answers
//! a topic by publishing it again dies at `MAX_HOPS` instead of looping
//! forever; bus requests longer than the client's 30 s call timeout work.
//!
//! ```text
//!   alpha mmuxd ══╗                          hook "looper" on both nodes:
//!                 ╠══ Relay("mac", allow-all)    on loop.** → mmux signal loop.ping
//!   beta  mmuxd ══╝                              ($MMUX_BUS_HOPS carried on)
//!
//!   test ─► alpha loop.ping (0) ─► beta 1 ─► alpha 2 ─► beta 3 ─► alpha 4 ─► relay: 5 > MAX_HOPS → Routed{ok:false}
//! ```
//!
//! Real daemons on temp sockets reached through `HostConn` + `LocalConnector`
//! (as the app does), the real `mmux_relay::Relay`, real hook processes, and
//! the real `mmux signal` (the mmuxd binary under the argv0 name `mmux`).

mod common;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use common::{config, tmpdir, T};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    error::ErrorCode,
    events::t,
    methods::m,
    relay::{bundle_sha256, BundleFile, BundleKind, BusListenParams, BusMsg, BusPublishParams, HookInstallParams, MAX_HOPS},
    value::Value,
};
use mmux_relay::{policy, Nodes, Relay, RelayEvent, StaticNodes};
use mmuxd::{server, testclient::TestClient, Daemon};
use tokio::sync::broadcast;

struct Node {
    name: String,
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
}

impl Node {
    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// alpha + beta behind a Relay that allows every topic on every edge.
async fn net() -> (Vec<Node>, Relay) {
    let set = StaticNodes::new();
    let mut nodes = Vec::new();
    for name in ["alpha", "beta"] {
        let dir = tmpdir();
        let cfg = config(dir.path());
        let sock = cfg.socket.clone();
        let daemon = Daemon::new(cfg);
        tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
        let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts {
            client_name: format!("hops-test-{name}"),
            bootstrap: None,
            backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)),
            ..Default::default()
        };
        set.insert(name, HostConn::connect(name, c, ui, opts).await.unwrap());
        nodes.push(Node { name: name.into(), _dir: dir, sock, daemon });
    }
    let cfg = policy::parse("allow = [\"* -> * topic:**\"]\n").unwrap();
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, cfg, "mac");
    for n in &nodes {
        let ok = wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == n.name).await;
        assert!(ok, "{} never attached", n.name);
    }
    (nodes, relay)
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

/// `<dir>/mmux` → the mmuxd binary: argv0 `mmux` runs the `mmux signal` CLI.
fn mmux_link(dir: &Path) -> PathBuf {
    let link = dir.join("mmux");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mmuxd"), &link).unwrap();
    link
}

/// Install a hook (`run = /bin/sh run.sh`: freshly written executables can
/// take 10-20 s to first exec on macOS) through `hook.install`.
async fn install_hook(n: &Node, name: &str, toml: &str, script: &str) {
    let f = |path: &str, mode: u32, body: &str| BundleFile { path: path.into(), mode, bytes: body.as_bytes().to_vec() };
    let manifest = format!("name = \"{name}\"\nrun = [\"/bin/sh\", \"run.sh\"]\n{toml}");
    let files = vec![f("hook.toml", 0o644, &manifest), f("run.sh", 0o755, script)];
    let p = HookInstallParams { name: name.into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files };
    n.client().await.ok::<m::HookInstall>(&p).await;
}

fn inbound(c: &TestClient) -> Vec<BusMsg> { c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).collect() }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_republishing_hook_loop_dies_at_max_hops() {
    let (nodes, relay) = net().await;
    let mut ev = relay.events();
    let scratch = tmpdir();
    let mmux = mmux_link(scratch.path());
    let log = scratch.path().join("hops.log");
    let script = format!("echo \"$MMUX_NODE $MMUX_BUS_HOPS\" >> '{}'\nexec '{}' signal loop.ping\n", log.display(), mmux.display());
    for n in &nodes {
        install_hook(n, "looper", "on = [\"loop.**\"]\ntimeout_ms = 30000\n", &script).await;
    }

    let sent = nodes[0].client().await.ok::<m::BusPublish>(&BusPublishParams { topic: "loop.ping".into(), ..Default::default() }).await;
    // Every hop republishes a new message id; the relay drops the one past MAX_HOPS.
    let dropped = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            match ev.recv().await {
                Ok(RelayEvent::Routed { ok: false, error, from, .. }) => return (from, error),
                Ok(RelayEvent::Routed { id, ok: true, .. }) if id == sent.id => {}
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("relay events: {e}"),
            }
        }
    })
    .await
    .expect("the loop was never cut");
    assert_eq!(dropped, ("alpha".to_owned(), Some(format!("dropped: more than {MAX_HOPS} hops"))));

    // The hooks saw the hop count grow by one per delivery, then the loop stopped.
    let want = "beta 1\nalpha 2\nbeta 3\nalpha 4\n";
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    assert!(wait_for(T, || read() == want).await, "hook log: {:?}", read());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(read(), want, "nothing runs after the drop");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn publish_hops_are_stamped_validated_and_optional() {
    let (nodes, relay) = net().await;
    let (alpha, beta) = (&nodes[0], &nodes[1]);
    let mut on_beta = beta.client().await;
    on_beta.ok::<m::BusListen>(&BusListenParams { patterns: vec!["**".into()] }).await;
    let mut a = alpha.client().await;

    // An old client: params without `hops` at all.
    let old = Value::Map(vec![(Value::from("topic"), Value::from("old.client")), (Value::from("to"), Value::from("beta"))]);
    a.call_raw("bus.publish", old).await.unwrap().expect("publish without hops");
    // A republish from inside a handler of a 2-hop message.
    a.ok::<m::BusPublish>(&BusPublishParams { topic: "re.pub".into(), to: Some("beta".into()), hops: 2, ..Default::default() }).await;
    assert!(on_beta.wait_until(T, |c| inbound(c).len() == 2).await, "beta got {:?}", inbound(&on_beta));
    // The relay routes each message in its own task (mmux-relay router.rs `pump`), so arrival order is not defined.
    let mut got: Vec<(String, u8)> = inbound(&on_beta).into_iter().map(|m| (m.topic, m.hops)).collect();
    got.sort();
    assert_eq!(got, vec![("old.client".into(), 1), ("re.pub".into(), 3)]);

    // > MAX_HOPS is refused at the origin.
    let e = a.call::<m::BusPublish>(&BusPublishParams { topic: "x.y".into(), hops: MAX_HOPS + 1, ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);

    // to == own node never reaches the relay, so the daemon counts that delivery itself.
    let mut on_alpha = alpha.client().await;
    on_alpha.ok::<m::BusListen>(&BusListenParams { patterns: vec!["self.*".into()] }).await;
    a.ok::<m::BusPublish>(&BusPublishParams { topic: "self.a".into(), to: Some("alpha".into()), hops: MAX_HOPS - 1, ..Default::default() }).await;
    assert!(on_alpha.wait_until(T, |c| !inbound(c).is_empty()).await);
    assert_eq!(inbound(&on_alpha)[0].hops, MAX_HOPS);
    let e = a.call::<m::BusPublish>(&BusPublishParams { topic: "self.b".into(), to: Some("alpha".into()), hops: MAX_HOPS, ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "a local republish loop dies too");
    relay.stop().await;
}

/// A 45 s request whose handler answers after 35 s: past the relay client's
/// 30 s call timeout, inside the request's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_45s_request_answered_at_35s_succeeds() {
    let (nodes, relay) = net().await;
    install_hook(&nodes[1], "slow", "serve = [\"slow.*\"]\ntimeout_ms = 50000\n", "sleep 35\necho '{\"late\": true}'\n").await;
    let scratch = tmpdir();
    let mmux = mmux_link(scratch.path());

    let t0 = Instant::now();
    let out = tokio::process::Command::new(&mmux)
        .args(["signal", "slow.answer", "{}", "--to", "beta", "--wait", "--timeout", "45s"])
        .env("MMUXD_SOCKET", &nodes[0].sock)
        .env_remove("MMUX_BUS_HOPS")
        .output()
        .await
        .unwrap();
    let took = t0.elapsed();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "mmux signal --wait failed after {took:?}: {stderr}");
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply, serde_json::json!({"late": true}));
    assert!(took >= Duration::from_secs(35), "answered after {took:?}");
    relay.stop().await;
}
