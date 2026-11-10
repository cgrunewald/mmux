//! The six worked-example traces (harness/apps/CONTRACTS.md §10.2; bead f41) on the fake fleet
//! with apps/beads-fleet installed, plus `forged_from_is_denied`, `fleet_health_runs`,
//! `secret_reaches_one_instance`, `stream_through_hub` and the `#[ignore]` `demo`.
//!
//! ```text
//!  mac ══ Mac relay (home: omarchy, atlas) ══ gateway home ⇄ devboxes ══ wss hub on beads-hub
//!  1 devbox_claims_a_bead          devbox-7 ─ws→ beads-hub (server)              route [beads-hub]
//!  2 same_code_at_home             omarchy ─relay-mac→ mac → atlas (server)      route [mac]
//!  3 home_worker_devbox_server     omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub
//!  4 ws_drops_mid_claim            the reply is lost in flight, the link cut: resume replays it
//!  5 mac_closed                    Mac down: devbox claims flow; omarchy's durable done queues,
//!                                  goes direct over tailscale, or flushes via the Mac (deduped)
//!  6 custom_link_driver            devbox-7 ─link-tcp (driver.mjs) ─CONNECT proxy─ tcp ingress ─ hub
//! ```
//!
//! What each trace sees: the envelopes as the server's daemon dispatches them (a `bus.listen`
//! tap: app, key, sig, route, from), the relays' `Routed` events, the queue (`queue.stats` /
//! `queue.list` on the server's socket) and the replies the worker acted on (its "claimed …"
//! lines and the agent's `seen.jsonl`). Beads are put straight into the queue on the server's
//! socket while the worker is stopped, so the worker's first claim takes them (no idle sleep).
//! Every test stops its fleet even on failure and asserts no process is left.
//!
//! Negative controls (harness/apps/check): `MMUX_FLEET_NEGATIVE=no-roles` fails traces 1–3,
//! `MMUX_FLEET_NEGATIVE=no-sig` fails `forged_from_is_denied`. The switches exist only in builds with
//! `--features mmuxd/negative-controls,mmux-relay/negative-controls` (off by default; no release build has them).
//!
//! cargo test -p mmux-fakefleet --test traces

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use mmux_fakefleet::{cut::split_url, fleet::render_network, stage, wait_for, FakeFleet, FeedItem, FleetSpec, MachineSpec, T};
use mmux_fleet::{msgsig::sign_msg, DriverDecl, LinkDecl, MachineKey, MachineNet};
use mmux_link::{
    frame::LinkMsg,
    testproxy::CONNECTProxy,
    DialTarget, LinkConn, LinkDriver, LinkError, Roots, WsClientConfig, WsDriver,
};
use mmux_proto::{
    error::ErrorCode,
    events::t as et,
    fleet::{m as fm, reason_of, AppTargetParams, AppUiRequestParams, InstanceState, NetPathParams},
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    value::{from_value, to_value},
};
use mmux_relay::RelayEvent;
use mmuxd::bus::{AppOrigin, MsgSigner};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const APP: &str = "beads-fleet";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/beads-fleet");
const AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/beads-fleet/test/agent.sh");
const HEALTH_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/fleet-health");
const JOBS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jobs-app");
const LINK_TCP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins/examples/link-tcp/driver.mjs");
const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
const NETWORK: &str = include_str!("fixtures/design-network.toml");
/// Long enough that no lease expires inside a trace (expiry is f40's story, not these).
const LEASE: &str = "60s";
/// Cap for the slow conditions (a driver restart, a redial through the proxy): only a broken link reaches it.
const LONG: Duration = Duration::from_secs(90);
/// A reply after the link comes back must arrive well inside the 30 s claim timeout.
const RESUMED_WITHIN: Duration = Duration::from_secs(10);

// ------------------------------------------------------------------ fleet + app setup

fn ms(name: &str, labels: &[&str]) -> MachineSpec { MachineSpec::labels(name, labels) }

fn spec(machines: Vec<MachineSpec>, network: &str) -> FleetSpec { FleetSpec { machines, network: Some(network.to_owned()), mac: true } }

/// The design network without the tailscale `[[link]]` (omarchy reaches devboxes only through the Mac).
fn network_no_tailscale() -> String { NETWORK.split("[[link]]").next().unwrap().to_owned() }

/// The shared dir of one test: the agent script, hold/release markers.
struct Shared {
    dir: PathBuf,
    _tmp: tempfile::TempDir,
}

fn shared() -> Shared {
    let tmp = tempfile::Builder::new().prefix("trc").tempdir_in("/tmp").unwrap();
    let dir = tmp.path().to_owned();
    std::fs::copy(AGENT, dir.join("agent.sh")).unwrap();
    Shared { dir, _tmp: tmp }
}

/// beads-fleet staged with the test agent (OSC 7501 states, `seen.jsonl`, `hold-*` prompts)
/// and a long lease; `driver`: also bundle link-tcp's driver.mjs and declare it (consent).
fn staged(sh: &Shared, driver: Option<&str>) -> tempfile::TempDir {
    let dir = stage(Path::new(APP_DIR), &[]).expect("stage");
    let toml = dir.path().join("app.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    let agent = format!(r#"default = "sh {0}/agent.sh {0} \"$BEAD\"""#, sh.dir.display());
    let mut new = text.replace(r#"default = "claude -p \"$BEAD\"""#, &agent).replace(r#"default = "5m""#, &format!(r#"default = "{LEASE}""#));
    assert!(new.contains(&agent) && new.contains(&format!(r#"default = "{LEASE}""#)), "app.toml config defaults changed shape");
    if let Some(sha) = driver {
        std::fs::copy(LINK_TCP, dir.path().join("driver.mjs")).unwrap();
        new.push_str(&format!("\n[[driver]]\nname = \"corp-proxy\"\nexec = [\"./driver.mjs\"]\nsha256 = \"{sha}\"\n"));
    }
    std::fs::write(&toml, new).unwrap();
    let _ = std::fs::remove_dir_all(dir.path().join("test"));
    dir
}

fn pgrep(pat: &str) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn alive(pid: u32) -> bool { std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) }

/// Processes whose cwd is under `root` (link drivers run as `node ./driver.mjs` in a bundle dir).
fn cwd_under(root: &Path, pat: &str) -> Vec<u32> {
    let out = std::process::Command::new("pgrep").args(["-f", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|p| p.parse::<u32>().ok())
        .filter(|p| {
            let o = std::process::Command::new("lsof").args(["-a", "-p", &p.to_string(), "-d", "cwd", "-Fn"]).output();
            o.map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.strip_prefix('n').is_some_and(|d| d.starts_with(&*root.to_string_lossy()) || d.starts_with(&*format!("/private{}", root.display())))))
                .unwrap_or(false)
        })
        .collect()
}

type Body = Box<dyn FnOnce(Arc<FakeFleet>, Arc<Shared>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Start `spec`, install `apps` (waiting until running), run `body` in a task (a panic is
/// caught), then stop the fleet whatever happened and prove nothing is left: instance pids,
/// agents (the shared dir), anything naming the fleet root, link drivers running in it.
async fn with_fleet(spec: FleetSpec, apps: Vec<PathBuf>, sh: Shared, body: Body) {
    let sh = Arc::new(sh);
    let t0 = Instant::now();
    let f = Arc::new(FakeFleet::start(spec).await.expect("fleet start"));
    println!("fleet up in {} ms", t0.elapsed().as_millis());
    let root = f.root_dir();
    let task = tokio::spawn({
        let (f, sh) = (f.clone(), sh.clone());
        async move {
            for a in &apps {
                let r = f.install(a).await.expect("install");
                assert!(r.nodes.values().all(|o| o.ok), "{r:?}");
            }
            let installed: Vec<String> = f.ctl().apps().keys().cloned().collect();
            for a in &installed {
                f.wait_running(a, LONG).await.expect("running");
            }
            if installed.iter().any(|a| a == APP) {
                beads_ready(&f).await;
            }
            body(f, sh).await;
        }
    });
    let r = task.await;
    let mut pids = BTreeSet::new();
    for n in f.nodes() {
        for i in f.status(&n, None).await.unwrap_or_default() {
            pids.extend(i.pid);
        }
    }
    f.shutdown().await;
    drop(f);
    let left = || (pids.iter().copied().filter(|p| alive(*p)).collect::<Vec<_>>(), pgrep(&sh.dir.to_string_lossy()), pgrep(&root.to_string_lossy()), cwd_under(&root, "driver.mjs"));
    let gone = wait_for(Duration::from_secs(10), || {
        let l = left();
        l.0.is_empty() && l.1.is_empty() && l.2.is_empty() && l.3.is_empty()
    })
    .await;
    let l = left();
    if let Err(e) = r {
        eprintln!("test body failed; after shutdown gone={gone} left={l:?}");
        for p in &l.3 {
            let _ = std::process::Command::new("/bin/kill").args(["-KILL", &p.to_string()]).status();
        }
        std::panic::resume_unwind(e.into_panic());
    }
    assert!(gone, "left running after shutdown (instance pids, agents, under root, drivers): {l:?}");
    println!("shutdown: {} instance pids gone, no agent, driver or root process left", pids.len());
}

/// The server's "serving beads.*" line and every worker's "worker ready" line.
async fn beads_ready(f: &FakeFleet) {
    let (_, p) = f.placement();
    let ap = &p.apps[APP];
    let server = server_of(f).await;
    assert!(out_has(f, &server, "server", "serving beads.*", 1, LONG).await, "server never served");
    for w in &ap.roles["worker"].nodes {
        assert!(out_has(f, w, "worker", "worker ready", 1, LONG).await, "worker on {w} never ready");
    }
}

/// The node running beads-fleet's server (from the daemons: works while the Mac is down).
async fn server_of(f: &FakeFleet) -> String {
    for n in f.nodes() {
        if f.status(&n, Some(APP)).await.unwrap_or_default().iter().any(|i| i.role == "server" && i.state == InstanceState::Running) {
            return n;
        }
    }
    panic!("no running beads-fleet server")
}

async fn out_has(f: &FakeFleet, node: &str, role: &str, needle: &str, n: usize, t: Duration) -> bool {
    let end = Instant::now() + t;
    loop {
        if f.out_lines(node, APP, role).await.iter().filter(|l| l.contains(needle)).count() >= n {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn count_out(f: &FakeFleet, node: &str, role: &str, needle: &str) -> usize { f.out_lines(node, APP, role).await.iter().filter(|l| l.contains(needle)).count() }

async fn role_op<M>(f: &FakeFleet, node: &str, role: &str)
where
    M: mmux_proto::methods::Method<Params = AppTargetParams>,
{
    f.client(node).await.unwrap().call::<M>(&AppTargetParams { app: APP.into(), role: Some(role.into()) }).await.unwrap().unwrap_or_else(|e| panic!("{} {role}@{node}: {e:?}", M::NAME));
}

async fn stop_worker(f: &FakeFleet, node: &str) {
    role_op::<fm::AppStop>(f, node, "worker").await;
    let st = || async { f.status(node, Some(APP)).await.unwrap().into_iter().find(|i| i.role == "worker").map(|i| i.state) };
    let end = Instant::now() + T;
    while st().await == Some(InstanceState::Running) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn start_worker(f: &FakeFleet, node: &str) { role_op::<fm::AppStart>(f, node, "worker").await }

/// A bead straight into the queue on the server's own socket → its id.
async fn put(f: &FakeFleet, prompt: &str) -> String {
    let server = server_of(f).await;
    let r = f.app_call(&server, APP, "server", "queue.put", json!({"queue": "work", "data": {"prompt": prompt, "title": prompt}})).await.unwrap_or_else(|e| panic!("queue.put {prompt}: {e:?}"));
    r["id"].as_str().unwrap().to_owned()
}

/// `queue.list` on the server's socket: id → item.
async fn items(f: &FakeFleet) -> BTreeMap<String, Value> {
    let server = server_of(f).await;
    let r = f.app_call(&server, APP, "server", "queue.list", json!({"queue": "work", "limit": 500})).await.expect("queue.list");
    let list = r.get("items").cloned().unwrap_or(r);
    list.as_array().cloned().unwrap_or_default().into_iter().map(|i| (i["id"].as_str().unwrap_or_default().to_owned(), i)).collect()
}

async fn wait_state(f: &FakeFleet, id: &str, state: &str, t: Duration) -> Value {
    let end = Instant::now() + t;
    loop {
        let it = items(f).await;
        if let Some(i) = it.get(id).filter(|i| i["state"] == state) {
            return i.clone();
        }
        if Instant::now() > end {
            let mut logs = Vec::new();
            for n in f.nodes() {
                for r in ["worker", "server"] {
                    if let Ok(l) = f.logs(&n, APP, r).await {
                        let l: Vec<String> = l.lines.into_iter().map(|l| format!("{:?} {}", l.stream, l.text)).collect();
                        logs.push(format!("{r}@{n}: {:?}", &l[l.len().saturating_sub(8)..]));
                    }
                }
            }
            panic!("{id} not {state} within {t:?}: {:?}\n{}", it.get(id), logs.join("\n"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `queue.stats` on the server's socket: (ready, leased, done).
async fn stats(f: &FakeFleet) -> (u64, u64, u64) {
    let server = server_of(f).await;
    let q = f.app_call(&server, APP, "server", "queue.stats", json!({"queue": "work"})).await.expect("queue.stats");
    (q["ready"].as_u64().unwrap_or(0), q["leased"].as_u64().unwrap_or(0), q["done"].as_u64().unwrap_or(0))
}

/// Prompts the agent finished on `node` (its `seen.jsonl`).
fn seen(f: &FakeFleet, node: &str) -> Vec<String> {
    let text = std::fs::read_to_string(f.home(node).join("seen.jsonl")).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| v["bead"].as_str().map(str::to_owned)).collect()
}

async fn wait_file(path: &Path, t: Duration) -> Option<String> {
    let end = Instant::now() + t;
    loop {
        if let Ok(s) = std::fs::read_to_string(path) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_owned());
            }
        }
        if Instant::now() > end {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The agent of `hold-<x>` started on `node`.
async fn held_on(f: &FakeFleet, sh: &Shared, prompt: &str, node: &str) {
    let home = wait_file(&sh.dir.join(format!("started-{prompt}")), LONG).await.unwrap_or_else(|| panic!("{prompt} never started"));
    assert_eq!(home, f.home(node).to_string_lossy(), "{prompt} ran on the wrong node");
}

fn release(sh: &Shared, prompt: &str) { std::fs::write(sh.dir.join(format!("release-{prompt}")), "").unwrap() }

// ------------------------------------------------------------------ observing the bus

/// A `bus.listen` on a node: every `beads.*` message its daemon dispatches, full envelope.
struct Tap {
    msgs: Arc<Mutex<Vec<BusMsg>>>,
    task: tokio::task::AbortHandle,
}

impl Tap {
    async fn on(f: &FakeFleet, node: &str, pattern: &str) -> Tap {
        let mut c = f.client(node).await.expect("client");
        c.ok::<m::BusListen>(&BusListenParams { patterns: vec![pattern.into()] }).await;
        let msgs = Arc::new(Mutex::new(Vec::new()));
        let m2 = msgs.clone();
        let task = tokio::spawn(async move {
            loop {
                c.wait_until(Duration::from_millis(100), |c| !c.events.is_empty()).await;
                let evs: Vec<_> = c.events.drain(..).collect();
                if evs.is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                m2.lock().unwrap().extend(evs.iter().filter_map(|e| e.decode::<et::BusInbound>().ok()));
            }
        })
        .abort_handle();
        Tap { msgs, task }
    }

    fn len(&self) -> usize { self.msgs.lock().unwrap().len() }

    /// Messages of `topic` from `from`, tapped after index `since`.
    fn of(&self, since: usize, topic: &str, from: &str) -> Vec<BusMsg> { self.msgs.lock().unwrap()[since..].iter().filter(|m| m.topic == topic && m.from == from).cloned().collect() }

    async fn wait(&self, since: usize, topic: &str, from: &str, n: usize, t: Duration) -> Vec<BusMsg> {
        assert!(wait_for(t, || self.of(since, topic, from).len() >= n).await, "tap: {n}× {topic} from {from} not seen within {t:?}; saw {:?}", self.summary(since));
        self.of(since, topic, from)
    }

    fn summary(&self, since: usize) -> Vec<(String, String, Vec<String>)> { self.msgs.lock().unwrap()[since..].iter().map(|m| (m.topic.clone(), m.from.clone(), m.route.clone())).collect() }
}

impl Drop for Tap {
    fn drop(&mut self) { self.task.abort(); }
}

fn data(m: &BusMsg) -> Value { from_value::<Value>(&m.data).unwrap_or(Value::Null) }

/// The envelope the server's daemon dispatched: app-scoped, signed by `from`, the hubs it crossed.
fn envelope(m: &BusMsg, from: &str, route: &[&str], keyed: bool) {
    assert_eq!(m.app, APP, "{m:?}");
    assert!(m.sig.starts_with("ed25519:"), "unsigned: {m:?}");
    assert_eq!(m.from, from, "{m:?}");
    assert_eq!(m.route, route, "route of {} from {from}", m.topic);
    if keyed {
        assert!(!m.key.is_empty(), "no idempotency key: {m:?}");
    }
}

/// `Routed` events for message `id`: (relay, ok, resolved, via).
fn routed(f: &FakeFleet, id: &str) -> Vec<(String, bool, Option<String>, Option<String>)> {
    f.feed()
        .into_iter()
        .filter_map(|FeedItem { relay, event, .. }| match event {
            RelayEvent::Routed { id: i, ok, resolved, via, .. } if i == id => Some((relay, ok, resolved, via)),
            _ => None,
        })
        .collect()
}

/// `Routed` events of `topic` from `from` after feed index `since`.
fn routed_topic(f: &FakeFleet, since: usize, topic: &str, from: &str) -> Vec<(String, String, bool)> {
    f.feed()[since..]
        .iter()
        .filter_map(|i| match &i.event {
            RelayEvent::Routed { id, topic: t, from: fr, ok, .. } if t == topic && fr == from => Some((i.relay.clone(), id.clone(), *ok)),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------ traces 1–3

/// One claim trace: a held bead is claimed by `worker`, leased (one lease), released, done once.
/// `relays`: the relays that route the claim, in order (each exactly once).
async fn claim_trace(f: &FakeFleet, sh: &Shared, worker: &str, route: &[&str], relays: &[&str], tag: &str) {
    let server = server_of(f).await;
    let tap = Tap::on(f, &server, "beads.**").await;
    stop_worker(f, worker).await;
    let prompt = format!("hold-{tag}");
    let id = put(f, &prompt).await;
    let since = tap.len();
    start_worker(f, worker).await;

    // the reply the worker saw: its claim line, and the agent running the bead
    held_on(f, sh, &prompt, worker).await;
    assert!(out_has(f, worker, "worker", &format!("claimed {id} (attempt 1)"), 1, LONG).await, "{worker} never logged the claim of {id}");
    assert_eq!(stats(f).await, (0, 1, 0), "one lease");
    let it = items(f).await;
    assert_eq!(it[&id]["state"], "leased");
    assert!(it[&id]["worker"].as_str().unwrap_or_default().ends_with(worker), "leased by {worker}: {}", it[&id]);

    // the envelope at the server
    let claims = tap.wait(since, "beads.claim", worker, 1, T).await;
    for c in &claims {
        envelope(c, worker, route, true);
        assert_eq!(c.kind, BusKind::Request);
        assert_eq!(c.to.as_deref(), Some(format!("role:{APP}/server").as_str()));
    }
    let r = routed(f, &claims[0].id);
    let mut ok: Vec<&str> = r.iter().filter(|x| x.1).map(|x| x.0.as_str()).collect();
    ok.sort();
    let mut want = relays.to_vec();
    want.sort();
    assert_eq!(ok, want, "relays that routed the claim (each once): {r:?}");
    assert!(r.iter().any(|x| x.2.as_deref() == Some(server.as_str())), "role:server resolved to {server}: {r:?}");
    println!("{tag}: claim {} from {worker} route {:?} relays {r:?}", claims[0].id, claims[0].route);

    // done, once, durable, same path
    release(sh, &prompt);
    let row = wait_state(f, &id, "done", LONG).await;
    assert_eq!(row["attempt"].as_u64().unwrap_or(1), 1, "{row}");
    let dones = tap.wait(since, "beads.done", worker, 1, T).await;
    let dones: Vec<&BusMsg> = dones.iter().filter(|m| data(m)["id"] == id.as_str()).collect();
    assert_eq!(dones.len(), 1, "one done dispatched: {dones:?}");
    envelope(dones[0], worker, route, false);
    // `{durable: true}` on a request = the SDK retries it with the same key until its deadline
    // (the daemon queues durable signals only), so the dispatched copy carries `durable: false`.
    assert_eq!(seen(f, worker), vec![prompt.clone()], "the agent ran the bead once");
    assert_eq!(stats(f).await, (0, 0, 1));
}

/// 1. devbox-7's worker → ws hub on beads-hub → server; route == ["beads-hub"].
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devbox_claims_a_bead() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, sh| {
            Box::pin(async move {
                assert_eq!(server_of(&f).await, "beads-hub");
                claim_trace(&f, &sh, "devbox-7", &["beads-hub"], &["beads-hub"], "t1").await;
            })
        }),
    )
    .await;
}

/// 2. omarchy's worker → Mac relay → atlas's server: the same bundle (code and config) as on a
/// devbox. atlas carries the `beads-hub` label at home; `anvil` (no role) sorts first in the roster.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_code_at_home() {
    let sh = shared();
    let dir = staged(&sh, None);
    let net = NETWORK.replace(r#"machines = ["omarchy", "atlas"]"#, r#"machines = ["omarchy", "atlas", "anvil"]"#);
    assert_ne!(net, NETWORK);
    let machines = vec![ms("anvil", &[]), ms("omarchy", &["worker"]), ms("atlas", &["beads-hub"]), ms("beads-hub", &[]), ms("devbox-7", &["devbox"])];
    let src = dir.path().to_owned();
    with_fleet(
        spec(machines, &net),
        vec![src.clone()],
        sh,
        Box::new(move |f, sh| {
            Box::pin(async move {
                assert_eq!(server_of(&f).await, "atlas");
                claim_trace(&f, &sh, "omarchy", &["mac"], &["mac"], "t2").await;
                // identical service code and config: one bundle tree on both nodes, the staged files
                let ver = |n: &'static str, r: &'static str| {
                    let f = f.clone();
                    async move { f.status(n, Some(APP)).await.unwrap().into_iter().find(|i| i.role == r).unwrap().version }
                };
                assert_eq!(ver("atlas", "server").await, ver("omarchy", "worker").await);
                for n in ["atlas", "omarchy"] {
                    let b = f.daemon(n).apps.bundles.active_dir(APP).expect("bundle");
                    for file in ["worker.mjs", "server.mjs", "lib.mjs", "app.toml"] {
                        assert_eq!(std::fs::read(b.join(file)).unwrap(), std::fs::read(src.join(file)).unwrap(), "{n}: {file}");
                    }
                }
            })
        }),
    )
    .await;
}

/// 3. omarchy (no tailscale) → Mac relay → Mac gateway → ws → beads-hub; `net.path` = §6.6.4.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn home_worker_devbox_server() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &["worker"]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox"])];
    with_fleet(
        spec(machines, &network_no_tailscale()),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, sh| {
            Box::pin(async move {
                assert_eq!(server_of(&f).await, "beads-hub");
                let p = f.client("omarchy").await.unwrap().ok::<fm::NetPath>(&NetPathParams { from: None, to: "beads-hub".into() }).await;
                let text = p.text.split(" · ").next().unwrap().to_owned();
                assert_eq!(text, "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops", "{p:?}");
                let p = f.client("omarchy").await.unwrap().ok::<fm::NetPath>(&NetPathParams { from: None, to: format!("role:{APP}/server") }).await;
                assert_eq!(p.text.split(" · ").next().unwrap(), text, "the role resolves to beads-hub: {p:?}");
                claim_trace(&f, &sh, "omarchy", &["mac", "beads-hub"], &["mac", "beads-hub"], "t3").await;
            })
        }),
    )
    .await;
}

// ------------------------------------------------------------------ trace 4

/// devbox-7's ws through a forwarder the test controls: hub→node bytes can be dropped (in
/// flight, as on a dying network) and every connection cut.
struct Lossy {
    listen: String,
    drop_down: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    accepted: Arc<AtomicU64>,
    task: tokio::task::AbortHandle,
}

impl Lossy {
    async fn start(target: SocketAddr) -> Lossy {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = l.local_addr().unwrap().to_string();
        let (drop_down, conns, accepted) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU64::new(0)));
        let (d, c, a) = (drop_down.clone(), conns.clone(), accepted.clone());
        let task = tokio::spawn(async move {
            while let Ok((inb, _)) = l.accept().await {
                a.fetch_add(1, Ordering::SeqCst);
                let d = d.clone();
                let h = tokio::spawn(async move {
                    let Ok(out) = TcpStream::connect(target).await else { return };
                    let (mut ir, mut iw) = inb.into_split();
                    let (mut or, mut ow) = out.into_split();
                    let up = async { tokio::io::copy(&mut ir, &mut ow).await };
                    let down = async {
                        let mut b = vec![0u8; 16 * 1024];
                        loop {
                            let n = or.read(&mut b).await?;
                            if n == 0 {
                                return Ok::<(), std::io::Error>(());
                            }
                            if !d.load(Ordering::SeqCst) {
                                iw.write_all(&b[..n]).await?;
                            }
                        }
                    };
                    tokio::select! { _ = up => {}, _ = down => {} }
                });
                c.lock().unwrap().push(h.abort_handle());
            }
        })
        .abort_handle();
        Lossy { listen, drop_down, conns, accepted, task }
    }

    fn cut(&self) {
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }
}

impl Drop for Lossy {
    fn drop(&mut self) {
        self.task.abort();
        self.cut();
    }
}

/// The `ws` driver of devbox-7 for trace 4: the hub through [`Lossy`].
struct ViaLossy(String);

impl ViaLossy {
    async fn dial_via(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let (scheme, _, path) = split_url(&t.url).ok_or_else(|| LinkError::Dial(format!("bad url {}", t.url)))?;
        let via = DialTarget { url: format!("{scheme}://{}{path}", self.0), ..t.clone() };
        let roots = if t.pin.is_some() { Roots::PinOnly } else { Roots::Native };
        WsDriver::new(WsClientConfig { roots, user_agent: "mmux-traces".into() }).dial(&via).await
    }
}

impl LinkDriver for ViaLossy {
    fn name(&self) -> &str { "ws" }

    fn dial<'a, 'b, 'r>(&'a self, t: &'b DialTarget) -> Pin<Box<dyn Future<Output = Result<LinkConn, LinkError>> + Send + 'r>>
    where
        'a: 'r,
        'b: 'r,
        Self: 'r,
    {
        Box::pin(self.dial_via(t))
    }
}

fn hub_addr(f: &FakeFleet, fabric: &str) -> SocketAddr { split_url(&f.hub_url(fabric)).and_then(|(_, a, _)| a.parse().ok()).expect("hub addr") }

/// 4. The claim reaches the server; its reply is lost in flight and devbox-7's ws is cut. The
/// link session resumes and the hub replays the reply: exactly one lease, the worker sees one
/// reply, no retry (one claim routed, one dispatched).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_drops_mid_claim() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, sh| {
            Box::pin(async move {
                let tap = Tap::on(&f, "beads-hub", "beads.**").await;
                let lossy = Lossy::start(hub_addr(&f, "devboxes")).await;
                f.daemon("devbox-7").net.set_driver("ws", Arc::new(ViaLossy(lossy.listen.clone())));
                // a driver is picked per session: drop devbox-7's sessions and bring them back up
                let net7 = &f.daemon("devbox-7").net;
                net7.apply(&mmux_fleet::Topology::build(&Default::default(), &Default::default()), "devbox-7");
                net7.reload();
                assert!(wait_for(T, || lossy.accepted.load(Ordering::SeqCst) >= 1).await, "devbox-7 never redialed through the test forwarder");
                // Link `up` is not bus `attached`: the hub's HostConn moves onto the new session after
                // its reconnect backoff (20 ms ± 20 %) and re-attaches over hub→node frames. Until then
                // devbox-7 has no route and the claim waits in SDK retries; once hub→node bytes are
                // dropped the attach never completes and the claim never leaves (CI: "saw []").
                // `net wait`: every fabric of devbox-7 attached over its new session.
                let routable = mmuxd::net::wait_routable(|| std::future::ready(Ok(f.net_status("devbox-7"))), &[], T, Duration::from_millis(20)).await;
                assert!(routable.is_ok(), "devbox-7 never re-attached to the hub over the new session: {routable:?}");

                stop_worker(&f, "devbox-7").await;
                let prompt = "hold-t4";
                let id = put(&f, prompt).await;
                let (since, feed0) = (tap.len(), f.feed().len());
                lossy.drop_down.store(true, Ordering::SeqCst);
                start_worker(&f, "devbox-7").await;

                // the claim arrived; the server leased the bead and replied into the lossy link
                let claim = tap.wait(since, "beads.claim", "devbox-7", 1, T).await.remove(0);
                envelope(&claim, "devbox-7", &["beads-hub"], true);
                let end = Instant::now() + T;
                while stats(&f).await != (0, 1, 0) {
                    assert!(Instant::now() < end, "never leased");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert_eq!(count_out(&f, "devbox-7", "worker", &format!("claimed {id}")).await, 0, "the reply must not have arrived yet");
                // the network dies: in-flight bytes are gone, the connection is cut
                lossy.cut();
                lossy.drop_down.store(false, Ordering::SeqCst);
                let t_cut = Instant::now();
                assert!(out_has(&f, "devbox-7", "worker", &format!("claimed {id} (attempt 1)"), 1, RESUMED_WITHIN).await, "the reply never arrived after the cut (resume replay)");
                let took = t_cut.elapsed();
                assert!(lossy.accepted.load(Ordering::SeqCst) >= 2, "devbox-7 redialed");
                held_on(&f, &sh, prompt, "devbox-7").await;
                println!("t4: reply replayed {} ms after the cut ({} dials)", took.as_millis(), lossy.accepted.load(Ordering::SeqCst));

                // exactly one lease, one claim line, no retry anywhere
                assert_eq!(stats(&f).await, (0, 1, 0));
                assert_eq!(count_out(&f, "devbox-7", "worker", &format!("claimed {id}")).await, 1);
                assert_eq!(tap.of(since, "beads.claim", "devbox-7").len(), 1, "one claim dispatched: {:?}", tap.summary(since));
                let r = routed_topic(&f, feed0, "beads.claim", "devbox-7");
                assert_eq!(r.len(), 1, "one claim routed (the app made no retry): {r:?}");

                release(&sh, prompt);
                wait_state(&f, &id, "done", LONG).await;
                assert_eq!(seen(&f, "devbox-7"), vec![prompt.to_owned()]);
                assert_eq!(stats(&f).await, (0, 0, 1));
            })
        }),
    )
    .await;
}


// ------------------------------------------------------------------ trace 5

/// 5. The Mac goes away. devbox claims keep flowing through the hub; omarchy's durable
/// `beads.done` is held while it has no path (in the detached tailscale session, or SDK retries
/// with the same key; the daemon queues durable *signals* only, so `net.status` shows 0 queued:
/// a gap) and goes direct over `links = ["tailscale", …]` when that comes back. After
/// `mac_up()` new requests take the Mac; the done already in flight on tailscale is replayed
/// there when it heals (not re-routed through the Mac: a gap), delivered once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mac_closed() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &["worker"]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, sh| {
            Box::pin(async move {
                let tap = Tap::on(&f, "beads-hub", "beads.**").await;
                stop_worker(&f, "omarchy").await;
                stop_worker(&f, "devbox-7").await;
                f.mac_down().await;

                // devbox claims keep flowing (hub only)
                let since = tap.len();
                let dev = put(&f, "t5-dev").await;
                start_worker(&f, "devbox-7").await;
                let row = wait_state(&f, &dev, "done", LONG).await;
                assert_eq!(row["result"]["node"], "devbox-7", "{row}");
                envelope(&tap.wait(since, "beads.claim", "devbox-7", 1, T).await[0], "devbox-7", &["beads-hub"], true);
                assert_eq!(seen(&f, "devbox-7"), vec!["t5-dev".to_owned()]);
                stop_worker(&f, "devbox-7").await;

                // omarchy over tailscale; its done queued while tailscale is down too
                let a = put(&f, "hold-t5a").await;
                let since = tap.len();
                start_worker(&f, "omarchy").await;
                held_on(&f, &sh, "hold-t5a", "omarchy").await;
                envelope(&tap.wait(since, "beads.claim", "omarchy", 1, T).await[0], "omarchy", &["beads-hub"], true);
                f.block_link("omarchy", "devboxes");
                let b = put(&f, "hold-t5b").await; // the worker's next claim, once it has a path
                let no_path = || f.net_status("omarchy").fabrics.iter().all(|s| s.state != "up");
                assert!(wait_for(T, no_path).await, "omarchy still has a path: {:?}", f.net_status("omarchy"));
                release(&sh, "hold-t5a");
                // no path at all: the worker's done is held (SDK retries, same key, ≤ 30 s)
                assert!(wait_file(&f.home("omarchy").join("seen.jsonl"), LONG).await.is_some(), "hold-t5a never finished");
                tokio::time::sleep(Duration::from_millis(1500)).await;
                println!("t5: no path: {:?}", f.net_status("omarchy").fabrics.iter().map(|s| (s.fabric.clone(), s.state.clone(), s.queued)).collect::<Vec<_>>());
                assert_eq!(items(&f).await[&a]["state"], "leased", "not done while omarchy has no path");
                // tailscale back: the done goes direct (no Mac on the route)
                f.heal_link("omarchy", "devboxes");
                let row = wait_state(&f, &a, "done", LONG).await;
                assert_eq!(row["result"]["node"], "omarchy");
                let done_a: Vec<BusMsg> = tap.wait(since, "beads.done", "omarchy", 1, T).await.into_iter().filter(|m| data(m)["id"] == a.as_str()).collect();
                assert_eq!(done_a.len(), 1, "{done_a:?}");
                envelope(&done_a[0], "omarchy", &["beads-hub"], false);

                // the next bead: done queued again, then the Mac comes back first → via the Mac
                held_on(&f, &sh, "hold-t5b", "omarchy").await;
                f.block_link("omarchy", "devboxes");
                assert!(wait_for(T, no_path).await, "omarchy still has a path: {:?}", f.net_status("omarchy"));
                release(&sh, "hold-t5b");
                assert!(wait_for(LONG, || seen(&f, "omarchy").len() == 2).await, "hold-t5b never finished");
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert_eq!(items(&f).await[&b]["state"], "leased", "not done while omarchy has no path");
                if let Err(e) = f.mac_up().await {
                    // omarchy's devboxes link is still blocked on purpose
                    println!("t5: mac_up: {}", format!("{e:#}").lines().next().unwrap_or_default());
                }
                assert!(f.mac_is_up());
                // new requests take the Mac now: home ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub
                let since_up = tap.len();
                let s = f.request_as("omarchy", APP, "worker", &format!("role:{APP}/server"), "beads.summary", json!({})).await.expect("beads.summary via the Mac");
                println!("t5: via the Mac: {s}");
                envelope(&tap.wait(since_up, "beads.summary", "omarchy", 1, T).await[0], "omarchy", &["mac", "beads-hub"], false);
                // the done already sent sits in omarchy's detached tailscale session (a request
                // in flight is not re-routed: gap); the link comes back inside the SDK deadline
                // and the session replays it, once. On a loaded machine the SDK's retry of that done
                // (same key) can leave after the Mac came up: a new attempt is routed afresh, via the
                // Mac. Either way it is delivered exactly once.
                let via_mac = items(&f).await[&b]["state"] == "done";
                f.heal_link("omarchy", "devboxes");
                let row = wait_state(&f, &b, "done", LONG).await;
                assert_eq!(row["result"]["node"], "omarchy");
                tokio::time::sleep(Duration::from_secs(2)).await;
                let done_b: Vec<BusMsg> = tap.of(since, "beads.done", "omarchy").into_iter().filter(|m| data(m)["id"] == b.as_str()).collect();
                assert_eq!(done_b.len(), 1, "delivered once (deduped): {done_b:?}");
                envelope(&done_b[0], "omarchy", if via_mac { &["mac", "beads-hub"] } else { &["beads-hub"] }, false);
                assert_eq!(seen(&f, "omarchy"), vec!["hold-t5a".to_owned(), "hold-t5b".to_owned()]);
                assert_eq!(stats(&f).await, (0, 0, 3));
            })
        }),
    )
    .await;
}

// ------------------------------------------------------------------ trace 6

fn node_ok() -> Result<(), String> {
    match std::process::Command::new("node").arg("--version").output() {
        Ok(o) if o.status.success() => {
            let v = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            let major: u32 = v.trim_start_matches('v').split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
            if major >= 22 {
                Ok(())
            } else {
                Err(format!("node {v} < 22"))
            }
        }
        _ => Err("node is not on PATH".into()),
    }
}

fn sha256_file(p: &str) -> String {
    let o = std::process::Command::new("shasum").args(["-a", "256", p]).output().expect("shasum");
    String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap().to_owned()
}

/// What the TCP ingress saw on each connection: the session `hello` (resume id) and the hub's
/// `welcome` (resumed?). Only these control frames are decoded; data frames are never read.
#[derive(Default, Debug, Clone)]
struct ConnLog {
    hello_session: Option<Option<String>>,
    welcome: Option<(String, bool)>,
}

/// The hub box's TCP ingress for the corp fabric: link-tcp framing (u32 BE length + frame) ⇄ the
/// ws hub on loopback. The hub, its auth and its sessions are unchanged; the frames are opaque.
async fn tcp_ingress(hub_url: String, pin: Option<String>) -> (u16, Arc<Mutex<Vec<ConnLog>>>, tokio::task::AbortHandle) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let log: Arc<Mutex<Vec<ConnLog>>> = Arc::default();
    let lg = log.clone();
    let task = tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let n = {
                let mut g = lg.lock().unwrap();
                g.push(ConnLog::default());
                g.len() - 1
            };
            let (lg, hub_url, pin) = (lg.clone(), hub_url.clone(), pin.clone());
            tokio::spawn(async move {
                let t = DialTarget { url: hub_url, peer: "beads-hub".into(), token: None, proxy: None, pin, connect_timeout_ms: 5_000 };
                let Ok(mut conn) = WsDriver::new(WsClientConfig { roots: Roots::PinOnly, user_agent: "corp-ingress".into() }).dial(&t).await else { return };
                let (mut r, mut w) = s.into_split();
                let tx = conn.tx.clone();
                let lg2 = lg.clone();
                let up = async move {
                    loop {
                        let len = r.read_u32().await? as usize;
                        let mut b = vec![0u8; len];
                        r.read_exact(&mut b).await?;
                        if let Ok(LinkMsg::Hello { session, .. }) = LinkMsg::decode(&b) {
                            lg2.lock().unwrap()[n].hello_session = Some(session);
                        }
                        if tx.send(b.into()).await.is_err() {
                            return Ok::<(), std::io::Error>(());
                        }
                    }
                };
                let down = async move {
                    while let Some(b) = conn.rx.recv().await {
                        if let Ok(LinkMsg::Welcome { session, resumed, .. }) = LinkMsg::decode(&b) {
                            lg.lock().unwrap()[n].welcome = Some((session, resumed));
                        }
                        w.write_u32(b.len() as u32).await?;
                        w.write_all(&b).await?;
                    }
                    Ok::<(), std::io::Error>(())
                };
                tokio::select! { _ = up => {}, _ = down => {} }
            });
        }
    })
    .abort_handle();
    (port, log, task)
}

/// 6. devbox-7 joins devboxes over a custom driver (`[[driver]] corp-proxy` = link-tcp's
/// driver.mjs, approved by the app's consent) through an HTTP CONNECT proxy to a TCP ingress in
/// front of the hub. The driver is killed while a bead is leased: mmuxd restarts it, redials
/// and resumes the session (the resume is inside the opaque frames; the driver just dials
/// again); the done arrives once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_link_driver() {
    if let Err(why) = node_ok() {
        println!("custom_link_driver: SKIPPED: {why} (link-tcp's driver.mjs needs node >= 22)");
        return;
    }
    let sh = shared();
    let sha = sha256_file(LINK_TCP);
    let dir = staged(&sh, Some(&sha));
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(move |f, sh| {
            Box::pin(async move {
                let root = f.root_dir();
                let hub = f.hub("devboxes").unwrap();
                let (proxy, counters) = CONNECTProxy::start().await.unwrap();
                let (port, log, ingress) = tcp_ingress(hub.url.clone(), hub.fingerprint.clone()).await;
                let mut net = f.network().unwrap().clone();
                net.driver.push(DriverDecl { name: "corp-proxy".into(), exec: vec!["./driver.mjs".into()], sha256: sha.clone() });
                net.link.push(LinkDecl { name: "corp".into(), driver: "corp-proxy".into(), url: format!("tcp://127.0.0.1:{port}"), fabric: "devboxes".into() });
                for fd in net.fabric.iter_mut().filter(|x| x.name == "devboxes") {
                    fd.proxy = Some(format!("http://{proxy}"));
                }
                net.machines.insert("devbox-7".into(), MachineNet { links: vec!["corp".into()] });
                f.ctl().set_network(&render_network(&net)).await.expect("set_network");
                let on_corp = || f.net_status("devbox-7").fabrics.iter().any(|s| s.fabric == "devboxes" && s.state == "up" && s.describe.starts_with("corp-proxy"));
                assert!(wait_for(LONG, || on_corp() && counters.connects() >= 1).await, "devbox-7 never came up on corp-proxy: {:?} (proxy connects {})", f.net_status("devbox-7"), counters.connects());
                let drivers = cwd_under(&root, "driver.mjs");
                assert_eq!(drivers.len(), 1, "one link-tcp driver: {drivers:?}");
                println!("t6: {:?}", f.net_status("devbox-7").fabrics.iter().find(|s| s.fabric == "devboxes"));

                let tap = Tap::on(&f, "beads-hub", "beads.**").await;
                stop_worker(&f, "devbox-7").await;
                let id = put(&f, "hold-t6").await;
                let since = tap.len();
                start_worker(&f, "devbox-7").await;
                held_on(&f, &sh, "hold-t6", "devbox-7").await;
                envelope(&tap.wait(since, "beads.claim", "devbox-7", 1, T).await[0], "devbox-7", &["beads-hub"], true);
                let conns0 = log.lock().unwrap().len();
                let first = log.lock().unwrap().last().cloned().unwrap();
                let session = first.welcome.clone().expect("hub welcome on the first conn").0;

                // the driver dies mid-stream
                let _ = std::process::Command::new("/bin/kill").args(["-KILL", &drivers[0].to_string()]).status();
                assert!(wait_for(LONG, || log.lock().unwrap().len() > conns0 && log.lock().unwrap().last().unwrap().welcome.is_some()).await, "never redialed after the driver died");
                let again = log.lock().unwrap().last().cloned().unwrap();
                assert_eq!(again.hello_session, Some(Some(session.clone())), "the redial resumes the session: {again:?}");
                assert_eq!(again.welcome, Some((session, true)), "the hub resumed it: {again:?}");
                assert!(counters.connects() >= 2, "redial through the proxy");
                let now = cwd_under(&root, "driver.mjs");
                assert!(now.len() == 1 && now[0] != drivers[0], "the driver restarted: {drivers:?} → {now:?}");
                assert!(wait_for(T, on_corp).await);

                release(&sh, "hold-t6");
                let row = wait_state(&f, &id, "done", LONG).await;
                assert_eq!(row["attempt"].as_u64().unwrap_or(1), 1, "{row}");
                let dones: Vec<BusMsg> = tap.wait(since, "beads.done", "devbox-7", 1, T).await.into_iter().filter(|m| data(m)["id"] == id.as_str()).collect();
                assert_eq!(dones.len(), 1);
                envelope(&dones[0], "devbox-7", &["beads-hub"], false);
                assert_eq!(seen(&f, "devbox-7"), vec!["hold-t6".to_owned()]);
                assert_eq!(count_out(&f, "devbox-7", "worker", &format!("claimed {id}")).await, 1);
                println!("t6: {} ingress conns, {} proxy CONNECTs, driver {:?} → {:?}", log.lock().unwrap().len(), counters.connects(), drivers, now);
                ingress.abort();
            })
        }),
    )
    .await;
}

// ------------------------------------------------------------------ more

/// devbox-8's daemon, compromised: it signs a claim with its own key but names devbox-7 as the
/// sender. The hub refuses it (`bad_signature`); the same claim signed honestly is routed.
struct Forger {
    key: MachineKey,
    as_node: Option<String>,
}

impl MsgSigner for Forger {
    fn sign(&self, msg: &mut BusMsg) {
        if let Some(n) = &self.as_node {
            msg.from = n.clone();
        }
        sign_msg(msg, &self.key);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_from_is_denied() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"]), ms("devbox-8", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, _sh| {
            Box::pin(async move {
                let tap = Tap::on(&f, "beads-hub", "beads.claim").await;
                let d8 = f.daemon("devbox-8").clone();
                let key = MachineKey::load_or_create(&d8.apps.fleetdocs.dir().join("machine.key")).expect("devbox-8 machine key");
                let claim = || BusPublishParams {
                    topic: "beads.claim".into(),
                    kind: BusKind::Request,
                    to: Some(format!("role:{APP}/server")),
                    data: to_value(&json!({"worker": "devbox-7", "max": 1})).unwrap(),
                    timeout_ms: 5_000,
                    key: "forged-1".into(),
                    ..Default::default()
                };
                let origin = || AppOrigin { app: APP.into(), role: "worker".into(), node: "devbox-8".into(), conn: 0 };
                let (since, feed0) = (tap.len(), f.feed().len());
                d8.bus.set_signer(Arc::new(Forger { key: MachineKey::load_or_create(&d8.apps.fleetdocs.dir().join("machine.key")).unwrap(), as_node: Some("devbox-7".into()) }));
                let r = d8.bus.publish_app(origin(), claim()).await;
                let e = r.expect_err("a claim signed by devbox-8 as devbox-7 must be refused");
                assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
                assert_eq!(reason_of(&e), Some("bad_signature"), "{e:?}");
                let denied: Vec<(String, Option<String>)> = f.feed()[feed0..]
                    .iter()
                    .filter_map(|i| match &i.event {
                        RelayEvent::Denied { from, reason, .. } if from == "devbox-7" || from == "devbox-8" => Some((i.relay.clone(), reason.clone())),
                        _ => None,
                    })
                    .collect();
                assert!(denied.contains(&("beads-hub".to_owned(), Some("bad_signature".to_owned()))), "hub Denied events: {denied:?}");
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(tap.of(since, "beads.claim", "devbox-7").iter().all(|m| m.key != "forged-1"), "the forged claim reached the server");

                // the same claim, signed honestly as devbox-8, is routed and answered
                d8.bus.set_signer(Arc::new(Forger { key, as_node: None }));
                let mut honest = claim();
                honest.key = "honest-1".into();
                let r = d8.bus.publish_app(origin(), honest).await.expect("an honest claim is answered");
                println!("forged: denied {denied:?}; honest reply {:?}", r.reply.map(|v| from_value::<Value>(&v).ok()));
                assert!(tap.of(since, "beads.claim", "devbox-8").iter().any(|m| m.key == "honest-1"));
            })
        }),
    )
    .await;
}

/// fleet-health (f39) on the design topology: a reporter on every node, the board says "5 up".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fleet_health_runs() {
    if let Err(why) = node_ok() {
        println!("fleet_health_runs: SKIPPED: {why}");
        return;
    }
    let dir = stage(Path::new(HEALTH_DIR), &[]).unwrap();
    let toml = dir.path().join("app.toml");
    let mut text = std::fs::read_to_string(&toml).unwrap();
    for (k, v) in [("report_every", "\"1s\""), ("check_every", "\"500ms\"")] {
        let start = text.find(&format!("\n{k} = {{")).expect(k);
        let at = start + text[start..].find("default = ").unwrap() + "default = ".len();
        let end = at + text[at..].find(',').unwrap();
        text.replace_range(at..end, v);
    }
    std::fs::write(&toml, text).unwrap();
    let _ = std::fs::remove_dir_all(dir.path().join("test"));
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &[]), ms("devbox-7", &["devbox"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        shared(),
        Box::new(|f, _| {
            Box::pin(async move {
                let ask = |topic: &'static str| {
                    let f = f.clone();
                    async move {
                        let mut c = f.client("mac").await.ok()?;
                        let p = AppUiRequestParams { app: "fleet-health".into(), role: "board".into(), topic: topic.into(), data: to_value(&Value::Null).ok()?, timeout_ms: 5_000, key: String::new() };
                        let r = c.call::<fm::AppUiRequest>(&p).await.ok()?.ok()?;
                        from_value::<Value>(&r.reply).ok()
                    }
                };
                let end = Instant::now() + LONG;
                let mut last = None;
                while Instant::now() < end {
                    last = ask("health.summary").await;
                    if last.as_ref().and_then(Value::as_str) == Some("5 up") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                assert_eq!(last.as_ref().and_then(Value::as_str), Some("5 up"), "health.summary");
                let g = ask("health.get").await.expect("health.get");
                println!("fleet-health: {}", g["summary"]);
                for n in ["mac", "omarchy", "atlas", "beads-hub", "devbox-7"] {
                    assert!(g.to_string().contains(&format!("\"{n}\"")), "{n} missing from health.get: {g}");
                }
            })
        }),
    )
    .await;
}

/// A secret granted to one role reaches that instance only, and never shows in a log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_reaches_one_instance() {
    let dir = stage(Path::new(JOBS_DIR), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    const V: &str = "s3cret-f41-7d1c";
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &[]), ms("devbox-7", &["devbox"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        shared(),
        Box::new(|f, _| {
            Box::pin(async move {
                f.ctl().secrets().set("jobs", "TOKEN", V).unwrap();
                let v = f.app_call("atlas", "jobs", "server", "secret.get", json!({"name": "TOKEN"})).await.expect("the server's secret");
                assert_eq!(v["value"].as_str().or(v.as_str()), Some(V), "{v:?}");
                let e = f.app_call("devbox-7", "jobs", "worker", "secret.get", json!({"name": "TOKEN"})).await.expect_err("the worker has no grant");
                assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
                assert!(!e.message.contains(V));
                for (n, r) in [("atlas", "server"), ("devbox-7", "worker")] {
                    let logs = f.logs(n, "jobs", r).await.unwrap();
                    assert!(logs.lines.iter().all(|l| !l.text.contains(V)), "{r}@{n} logged the secret");
                }
                assert!(!format!("{:?}", f.feed()).contains(V), "the secret appears in a relay event");
            })
        }),
    )
    .await;
}

/// A raw byte stream between two devboxes, spliced at the devboxes hub (not the Mac).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_through_hub() {
    let src = tempfile::Builder::new().prefix("trs").tempdir_in("/tmp").unwrap();
    std::fs::write(
        src.path().join("app.toml"),
        "name = \"streams\"\nversion = \"0.1.0\"\n\n[roles.src]\nplace = { count = 1, where = [\"node:devbox-7\"] }\nservice = { exec = [\"bin/fake-service\"], env = { FAKE_SERVICE = \"echo\" } }\nserve = [\"echo.*\"]\n\n[roles.sink]\nplace = { count = 1, where = [\"node:devbox-8\"] }\nservice = { exec = [\"bin/fake-service\"], env = { FAKE_SERVICE = \"echo\" } }\nserve = [\"echo.*\"]\nstreams = [\"data\"]\n",
    )
    .unwrap();
    let dir = stage(src.path(), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let machines = vec![ms("omarchy", &[]), ms("atlas", &[]), ms("beads-hub", &[]), ms("devbox-7", &["devbox"]), ms("devbox-8", &["devbox"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        shared(),
        Box::new(|f, _| {
            Box::pin(async move {
                // f43 (f65 note): `running` can come before the sink's service is connected (it says
                // hello late under load): retry the open while the sink has no connected service, ≤ T
                let end = tokio::time::Instant::now() + T;
                let o = loop {
                    match f.app_call("devbox-7", "streams", "src", "stream.open", json!({"to": "role:streams/sink", "name": "data"})).await {
                        Err(e) if reason_of(&e) == Some("no_instance") && tokio::time::Instant::now() < end => tokio::time::sleep(Duration::from_millis(100)).await,
                        r => break r.expect("stream.open"),
                    }
                };
                let id = o["stream"].as_str().unwrap().to_owned();
                let a = f.app_call("devbox-8", "streams", "sink", "stream.accept", json!({"stream": id})).await.expect("stream.accept");
                let mut sa = tokio::net::UnixStream::connect(o["path"].as_str().unwrap()).await.unwrap();
                let mut sb = tokio::net::UnixStream::connect(a["path"].as_str().unwrap()).await.unwrap();
                let hub = f.hub("devboxes").unwrap();
                let info = hub.relay.app_streams().into_iter().find(|s| s.id == id).unwrap_or_else(|| panic!("stream {id} is not spliced at the devboxes hub"));
                assert_eq!((info.from.as_str(), info.to.as_str()), ("devbox-7", "devbox-8"), "{info:?}");
                assert!(f.relay().unwrap().app_streams().iter().all(|s| s.id != id), "not through the Mac");
                // 1 MiB each way
                let blob: Vec<u8> = (0..1u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
                let (w, r) = tokio::join!(sa.write_all(&blob), async {
                    let mut got = vec![0u8; blob.len()];
                    sb.read_exact(&mut got).await.map(|_| got)
                });
                w.unwrap();
                assert!(r.unwrap() == blob, "a→b bytes differ");
                let (w, r) = tokio::join!(sb.write_all(&blob[..4096]), async {
                    let mut got = vec![0u8; 4096];
                    sa.read_exact(&mut got).await.map(|_| got)
                });
                w.unwrap();
                assert!(r.unwrap() == blob[..4096], "b→a bytes differ");
                drop((sa, sb));
                assert!(wait_for(T, || hub.relay.app_streams().iter().all(|s| s.id != id || !s.live)).await, "the stream did not end at the hub");
            })
        }),
    )
    .await;
}

/// `scripts/fleet-demo.sh`: the design topology with beads-fleet, held until Ctrl-C.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "interactive: scripts/fleet-demo.sh"]
async fn demo() {
    let sh = shared();
    let dir = staged(&sh, None);
    let machines = vec![ms("omarchy", &["worker"]), ms("atlas", &["worker"]), ms("beads-hub", &["beads-hub"]), ms("devbox-7", &["devbox", "worker"])];
    with_fleet(
        spec(machines, NETWORK),
        vec![dir.path().to_owned()],
        sh,
        Box::new(|f, sh| {
            Box::pin(async move {
                let root = f.root_dir();
                let mac = root.join("mac");
                // the CLI's view: a temp HOME and a config.toml whose hosts bridge to each node's socket
                let mmux = std::env::current_exe().unwrap().parent().and_then(Path::parent).map(|d| d.join("mmux")).unwrap();
                let cli = root.join("cli");
                std::fs::create_dir_all(cli.join("home")).unwrap();
                let hosts: String = f
                    .nodes()
                    .iter()
                    .map(|n| format!("[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"sh -c {{cmd}}\"\n", mmux.display(), f.socket(n).display()))
                    .collect();
                std::fs::write(cli.join("config.toml"), hosts).unwrap();
                println!("\n== fake fleet up: mac, omarchy, atlas (home, Mac relay) · beads-hub, devbox-7 (wss hub) · beads-fleet installed");
                for n in f.nodes() {
                    println!("   {n:<10} MMUX_SOCKET={}", f.socket(&n).display());
                }
                if !mmux.exists() {
                    println!("\n(no {}: cargo build -p mmux-cli --bin mmux)", mmux.display());
                }
                println!("\n== in another terminal (temp dirs only; nothing under your home):");
                println!(
                    "export PATH={}:$PATH HOME={} MMUX_CONFIG={} MMUX_SOCKET={} MMUX_CTL=/nonexistent XDG_CONFIG_HOME={} XDG_DATA_HOME={}",
                    mmux.parent().unwrap().display(),
                    cli.join("home").display(),
                    cli.join("config.toml").display(),
                    f.socket("mac").display(),
                    mac.join("xdg/config").display(),
                    mac.join("xdg/data").display()
                );
                println!("\n== try:");
                println!("   mmux net status                 # every node's fabrics");
                println!("   mmux net path omarchy beads-hub");
                println!("   mmux apps status --headless     # every instance on every node");
                println!("   agent hold/release dir: {}", sh.dir.display());
                println!("\n== Ctrl-C stops the fleet (every process is reaped)");
                let _ = tokio::signal::ctrl_c().await;
                println!("stopping");
            })
        }),
    )
    .await;
}
