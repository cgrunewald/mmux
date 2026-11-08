//! beads-fleet on the fake fleet (harness/apps/beads/f40-app-beads-fleet.md): the design's
//! topology, real daemons / relay / hub / controller, the app's node services.
//!
//! ```text
//!   mac ══ Mac relay (home: omarchy, atlas) ══ gateway home ⇄ devboxes ══ wss hub on beads-hub
//!   server role → beads-hub (label beads-hub; no label → any, e.g. atlas)    queue `work` lives there
//!   worker role → devbox-7 (hub only, managed over the bus), omarchy (tailscale + relay-mac), atlas (Mac only)
//!   each worker: beads.claim → pane `sh agent.sh <shared> "$BEAD"` → OSC 7501 done → beads.done
//! ```
//!
//! Stories: 20 beads by 3 workers, each exactly once; a worker killed mid-bead; the server
//! crashing (queue intact); the Mac down (devboxes keep pulling through the hub); the devboxes
//! hub unreachable (home keeps working); a worker's links cut mid-job (lease expires, reclaimed,
//! the late done refused: exactly one completion). Every test stops its fleet even on failure and
//! checks that no service, pane or agent process is left.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec};
use mmux_proto::{
    error::ErrorCode,
    fleet::{m as fm, AppTargetParams, InstanceState},
};
use serde_json::{json, Value};

const APP: &str = "beads-fleet";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/agent.sh");
const NETWORK: &str = include_str!("../../../crates/mmux-fakefleet/tests/fixtures/design-network.toml");
const WORKERS: [&str; 3] = ["atlas", "devbox-7", "omarchy"];
/// f47: the app's timers in these tests, staged as `[config]` defaults (production in brackets).
/// The lease is the queue store's minimum (1 s) doubled and stays 5× the renew, so a working
/// worker never loses it; the daemons' lease expiry scan is mmux-fakefleet's `fast_timers()`.
struct Timers {
    /// queue lease [5m]
    lease: &'static str,
    /// worker's lease renew [60s]
    renew: &'static str,
    /// worker's idle `app.sleep` after an empty claim [10s]
    idle: &'static str,
    /// worker's longest request retry backoff [5s]
    retry_max: &'static str,
}

fn fast_timers() -> Timers { Timers { lease: "2s", renew: "400ms", idle: "250ms", retry_max: "500ms" } }

/// "250ms" / "2s" / "5m" → Duration.
fn ms(d: &str) -> Duration {
    let (n, unit) = d.find(|c: char| !c.is_ascii_digit()).map_or((d, "ms"), |i| d.split_at(i));
    let n: u64 = n.parse().unwrap();
    Duration::from_millis(match unit {
        "ms" => n,
        "s" => n * 1_000,
        "m" => n * 60_000,
        u => panic!("unit {u}"),
    })
}

const LONG: Duration = Duration::from_secs(45);
/// After its hub is back, a devbox worker's first claim comes at most this long after there is
/// work: one idle sleep of the design loop + the SDK's max retry backoff + slack (with the
/// production timers: 10 s + 5 s + 5 s).
fn resume_claim() -> Duration { ms(fast_timers().idle) + ms(fast_timers().retry_max) + Duration::from_secs(5) }
/// A request that must not get through (no route) is given this long (any reply on loopback
/// comes within milliseconds; `request_as` gives 10 s).
const NO_ROUTE: Duration = Duration::from_secs(3);
/// …and its six beads are done within this.
const RESUME: Duration = Duration::from_secs(40);

/// mac, omarchy, atlas, beads-hub, devbox-7 (design-network.toml); `hub_label`: whether
/// beads-hub carries the `beads-hub` label the server prefers.
fn design(hub_label: bool) -> FleetSpec {
    FleetSpec {
        machines: vec![
            MachineSpec::labels("omarchy", &["worker"]),
            MachineSpec::labels("atlas", &["worker"]),
            MachineSpec::labels("beads-hub", if hub_label { &["beads-hub"] } else { &[] }),
            MachineSpec::labels("devbox-7", &["devbox", "worker"]),
        ],
        network: Some(NETWORK.to_owned()),
        mac: true,
    }
}

/// The shared dir of one test: the agent script, hold/release markers.
struct Shared {
    dir: PathBuf,
    _tmp: tempfile::TempDir,
}

fn shared() -> Shared {
    let tmp = tempfile::Builder::new().prefix("bft").tempdir_in("/tmp").unwrap();
    let dir = tmp.path().to_owned();
    std::fs::copy(AGENT, dir.join("agent.sh")).unwrap();
    Shared { _tmp: tmp, dir }
}

/// The app staged with the test agent command and a short lease (config defaults: the
/// daemon hands defaults to the services).
fn staged(sh: &Shared) -> (tempfile::TempDir, PathBuf) {
    let dir = stage(Path::new(APP_DIR), &[]).expect("stage");
    let toml = dir.path().join("app.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    let agent = format!(r#"default = "sh {0}/agent.sh {0} \"$BEAD\"""#, sh.dir.display());
    let t = fast_timers();
    let mut new = text.replace(r#"default = "claude -p \"$BEAD\"""#, &agent);
    assert!(new.contains(&agent), "app.toml config defaults changed shape");
    // `<key> = { type = "string", default = "<production>", …` → the test value
    for (key, prod, test) in [("lease", "5m", t.lease), ("renew", "60s", t.renew), ("idle", "10s", t.idle), ("retry_max", "5s", t.retry_max)] {
        let line = new.lines().find(|l| l.split('=').next().is_some_and(|k| k.trim() == key)).unwrap_or_else(|| panic!("app.toml has no config {key}")).to_owned();
        let want = format!(r#"default = "{prod}""#);
        assert!(line.contains(&want), "app.toml config {key}: production default is not {prod}: {line}");
        new = new.replace(&line, &line.replace(&want, &format!(r#"default = "{test}""#)));
    }
    std::fs::write(&toml, new).unwrap();
    let _ = std::fs::remove_dir_all(dir.path().join("test"));
    let p = dir.path().to_owned();
    (dir, p)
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

/// Every log line (out, err, sup, app.log) of `role` on `node`.
async fn all_logs(f: &FakeFleet, node: &str, role: &str) -> Vec<String> { f.logs(node, APP, role).await.map(|l| l.lines.into_iter().map(|l| l.text).collect()).unwrap_or_default() }

/// A request from the worker instance on `via` to role:server.
async fn ask(f: &FakeFleet, via: &str, topic: &str, data: Value) -> Result<Value, String> {
    f.request_as(via, APP, "worker", &format!("role:{APP}/server"), topic, data).await.map_err(|e| format!("{e:?}"))
}

async fn add(f: &FakeFleet, via: &str, prompt: &str) {
    let r = ask(f, via, "beads.add", json!({ "prompt": prompt })).await.unwrap_or_else(|e| panic!("beads.add {prompt} via {via}: {e}"));
    assert!(r["id"].is_string(), "{r}");
}

/// `beads.list` via `via`: prompt → row.
async fn board(f: &FakeFleet, via: &str) -> Result<(BTreeMap<String, Value>, Value), String> {
    let r = ask(f, via, "beads.list", json!({})).await?;
    let rows = r["beads"].as_array().cloned().unwrap_or_default().into_iter().map(|b| (b["prompt"].as_str().unwrap_or_default().to_owned(), b)).collect();
    Ok((rows, r["stats"].clone()))
}

/// Until every prompt in `want` is done (or `t` passes); the last board.
async fn wait_done(f: &FakeFleet, via: &str, want: &[String], t: Duration) -> BTreeMap<String, Value> {
    let end = Instant::now() + t;
    let mut last = BTreeMap::new();
    loop {
        if let Ok((rows, _)) = board(f, via).await {
            last = rows;
            if want.iter().all(|p| last.get(p).is_some_and(|b| b["state"] == "done")) {
                return last;
            }
        }
        if Instant::now() > end {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Every worker's seen.jsonl: node → prompts in order.
fn seen(f: &FakeFleet) -> BTreeMap<String, Vec<String>> {
    WORKERS
        .iter()
        .map(|n| {
            let text = std::fs::read_to_string(f.home(n).join("seen.jsonl")).unwrap_or_default();
            let v = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| v["bead"].as_str().map(str::to_owned)).collect();
            (n.to_string(), v)
        })
        .collect()
}

/// Prompts run more than once across the fleet (excluding `allow`).
fn dups(s: &BTreeMap<String, Vec<String>>, allow: &[&str]) -> Vec<(String, usize)> {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for p in s.values().flatten() {
        *count.entry(p).or_default() += 1;
    }
    count.into_iter().filter(|(p, n)| *n > 1 && !allow.contains(p)).map(|(p, n)| (p.to_owned(), n)).collect()
}

async fn pid_of(f: &FakeFleet, node: &str, role: &str) -> Option<u32> { f.status(node, Some(APP)).await.ok()?.into_iter().find(|i| i.role == role && i.state == InstanceState::Running)?.pid }

fn kill9(pid: u32) {
    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &format!("-{pid}")]).status();
    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &pid.to_string()]).status();
}

fn alive(pid: u32) -> bool { std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) }

fn pgrep(pat: &str) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Until `path` exists; its contents.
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

fn node_of_home(f: &FakeFleet, home: &str) -> String { WORKERS.iter().find(|n| f.home(n).to_string_lossy() == home).map(|n| n.to_string()).unwrap_or_else(|| panic!("no worker has home {home}")) }

/// Fabrics `node` belongs to.
fn fabrics(f: &FakeFleet, node: &str) -> Vec<String> { f.net_status(node).fabrics.into_iter().map(|s| s.fabric).collect() }

type Body = Box<dyn FnOnce(Arc<FakeFleet>, Arc<Shared>, String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Install the staged app, wait for the server's serving line and every worker's ready line.
/// → the server's node.
async fn setup(f: &FakeFleet, dir: &Path, via_bus: &[&str]) -> String {
    let t0 = Instant::now();
    for n in via_bus {
        f.via_bus(n).await.expect("via_bus");
    }
    f.install(dir).await.expect("install");
    f.wait_running(APP, LONG).await.expect("running");
    let (_, p) = f.placement();
    let ap = &p.apps[APP];
    let server = ap.roles["server"].nodes.clone();
    assert_eq!(ap.roles["worker"].nodes.iter().map(String::as_str).collect::<BTreeSet<_>>(), WORKERS.into_iter().collect(), "workers on every `worker` machine");
    assert_eq!(server.len(), 1, "one server: {server:?}");
    assert!(out_has(f, &server[0], "server", "serving beads.*", 1, LONG).await, "server never served: {:?}", all_logs(f, &server[0], "server").await);
    for w in WORKERS {
        assert!(out_has(f, w, "worker", "worker ready", 1, LONG).await, "worker on {w} never ready: {:?}", all_logs(f, w, "worker").await);
    }
    println!("installed and serving in {} ms (server on {}, via bus {via_bus:?})", t0.elapsed().as_millis(), server[0]);
    server[0].clone()
}

/// Start the fleet; setup + `body` in a task (a panic is caught); then stop the fleet whatever
/// happened and prove nothing is left running: instance pids, panes and agents (by the shared
/// dir in their command lines), anything naming the fleet root.
async fn with_fleet(hub_label: bool, via_bus: &'static [&'static str], body: Body) {
    let sh = Arc::new(shared());
    let (_stage, dir) = staged(&sh);
    let t0 = Instant::now();
    let f = Arc::new(FakeFleet::start(design(hub_label)).await.expect("fleet start"));
    println!("design topology up in {} ms", t0.elapsed().as_millis());
    let root = f.root_dir();
    let task = tokio::spawn({
        let (f, sh) = (f.clone(), sh.clone());
        async move {
            let server = setup(&f, &dir, via_bus).await;
            body(f, sh, server).await;
        }
    });
    let r = task.await;
    let body_ms = t0.elapsed().as_millis();
    let t_stop = Instant::now();
    let mut pids = BTreeSet::new();
    for n in f.nodes() {
        for i in f.status(&n, None).await.unwrap_or_default() {
            pids.extend(i.pid);
        }
    }
    f.shutdown().await;
    drop(f);
    let gone = mmux_fakefleet::wait_for(Duration::from_secs(10), || pids.iter().all(|p| !alive(*p)) && pgrep(&sh.dir.to_string_lossy()).is_empty() && pgrep(&root.to_string_lossy()).is_empty()).await;
    let left = (pids.iter().filter(|p| alive(**p)).collect::<Vec<_>>(), pgrep(&sh.dir.to_string_lossy()), pgrep(&root.to_string_lossy()));
    if let Err(e) = r {
        eprintln!("test body failed; after shutdown gone={gone} left={left:?}");
        std::panic::resume_unwind(e.into_panic());
    }
    assert!(gone, "left running after shutdown (instance pids, agents, under root): {left:?}");
    assert!(!root.exists(), "fleet root {root:?} not removed");
    println!("shutdown: {} instance pids gone, no agent or root process left (fleet up + body {body_ms} ms, shutdown {} ms)", pids.len(), t_stop.elapsed().as_millis());
}

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 }

/// `t_ms` of every "claimed …" line of the worker on `node` (its stdout, oldest first).
async fn claim_times(f: &FakeFleet, node: &str) -> Vec<u64> {
    f.logs(node, APP, "worker").await.map(|l| l.lines.into_iter().filter(|l| l.text.starts_with("claimed ")).map(|l| l.t_ms).collect()).unwrap_or_default()
}

fn prompts(prefix: &str, n: usize) -> Vec<String> { (1..=n).map(|i| format!("{prefix}-{i:02}")).collect() }

/// Rows of `want` done by a node outside `nodes`.
fn done_elsewhere(rows: &BTreeMap<String, Value>, want: &[String], nodes: &[&str]) -> Vec<(String, Value)> {
    want.iter().filter_map(|p| rows.get(p).map(|b| (p.clone(), b["node"].clone()))).filter(|(_, n)| !nodes.iter().any(|x| n == x)).collect()
}

/// The design: server on beads-hub, workers on devbox-7 (managed over the bus, hub only),
/// omarchy and atlas. 20 beads, each run and completed exactly once; then a worker killed
/// mid-bead, the server crashing, the Mac going away and coming back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_beads_exactly_once_through_a_killed_worker_a_crashed_server_and_the_mac_away() {
    with_fleet(
        true,
        &["devbox-7", "beads-hub"],
        Box::new(|f, sh, server| {
            Box::pin(async move {
                assert_eq!(server, "beads-hub", "the server prefers label:beads-hub");
                let mut all: Vec<String> = Vec::new();

                // 1. twenty beads, three workers on three kinds of path
                let twenty = prompts("b", 20);
                let t0 = Instant::now();
                for p in &twenty {
                    add(&f, "devbox-7", p).await;
                }
                let rows = wait_done(&f, "devbox-7", &twenty, LONG).await;
                let took = t0.elapsed();
                all.extend(twenty.iter().cloned());
                // exactly-once first: under a claim without a lease this is what fails
                let s = seen(&f);
                assert_eq!(dups(&s, &[]), vec![], "a bead ran twice: {s:?}");
                let missing: Vec<&String> = twenty.iter().filter(|p| rows.get(*p).is_none_or(|b| b["state"] != "done")).collect();
                if !missing.is_empty() {
                    let mut logs = Vec::new();
                    for n in WORKERS {
                        logs.push((n, f.out_lines(n, APP, "worker").await.into_iter().rev().take(6).collect::<Vec<_>>()));
                    }
                    panic!("not done after {LONG:?}: {missing:?}; seen {s:?}; worker out (newest first) {logs:?}");
                }
                let (_, stats) = board(&f, "devbox-7").await.unwrap();
                assert_eq!(stats["done"], 20, "{stats}");
                let per: BTreeMap<&str, usize> = WORKERS.iter().map(|n| (*n, s[*n].len())).collect();
                println!("20 beads done in {} ms; per worker {per:?}", took.as_millis());
                for n in WORKERS {
                    assert!(per[n] >= 1, "{n} finished none of the 20: {per:?}");
                }
                let ran: BTreeSet<&String> = s.values().flatten().collect();
                assert_eq!(ran, twenty.iter().collect(), "seen.jsonl ≠ the 20 beads");
                for p in &twenty {
                    let node = rows[p]["node"].as_str().unwrap();
                    assert!(s[node].contains(p), "{p} done by {node} per the server but not in its seen.jsonl");
                }
                let q = f.queue_stats(APP, "work").await.unwrap();
                assert_eq!((q.done, q.leased, q.ready), (20, 0, 0), "{q:?}");

                // 2. a worker killed mid-bead: its lease expires, the bead is reclaimed, done once
                add(&f, "devbox-7", "hold-kill").await;
                let home = wait_file(&sh.dir.join("started-hold-kill"), LONG).await.expect("hold-kill never started");
                let victim = node_of_home(&f, &home);
                let pid = pid_of(&f, &victim, "worker").await.expect("victim pid");
                kill9(pid);
                let agent = format!("{}/agent.sh {} hold-kill", sh.dir.display(), sh.dir.display());
                let _ = std::process::Command::new("pkill").args(["-KILL", "-f", &agent]).status();
                let t_kill = Instant::now();
                let rows = wait_done(&f, "devbox-7", &["hold-kill".to_owned()], LONG).await;
                let b = &rows["hold-kill"];
                assert_eq!(b["state"], "done", "hold-kill: {b}");
                assert!(b["attempt"].as_u64().unwrap() >= 2, "reclaimed after the lease: {b}");
                println!("killed the worker on {victim} mid-bead; reclaimed and done by {} (attempt {}) {} ms later", b["node"], b["attempt"], t_kill.elapsed().as_millis());
                all.push("hold-kill".into());
                assert!(out_has(&f, &victim, "worker", "worker ready", 2, LONG).await, "the supervisor restarts the killed worker: {:?}", f.status(&victim, Some(APP)).await);

                // 3. the server crashes: the supervisor restarts it, the queue is intact
                let spid = pid_of(&f, &server, "server").await.expect("server pid");
                kill9(spid);
                assert!(out_has(&f, &server, "server", "serving beads.*", 2, LONG).await, "server not back: {:?}", all_logs(&f, &server, "server").await);
                let (rows, stats) = board(&f, "devbox-7").await.expect("list after the crash");
                assert_eq!(stats["done"], 21, "queue intact after the crash: {stats}");
                assert!(all.iter().all(|p| rows.get(p).is_some_and(|b| b["state"] == "done")));
                let after = prompts("c", 3);
                for p in &after {
                    add(&f, "devbox-7", p).await;
                }
                let rows = wait_done(&f, "devbox-7", &after, LONG).await;
                assert!(after.iter().all(|p| rows[p]["state"] == "done"), "after the crash: {rows:?}");
                all.extend(after);
                println!("server killed (pid {spid}) and restarted: 21 done kept, 3 more done ({} ms)", t_kill.elapsed().as_millis());

                // 4. the Mac goes away: devbox-7 (hub) and omarchy (tailscale) keep pulling; atlas (Mac only) waits
                f.mac_down().await;
                let away = prompts("m", 6);
                for p in &away {
                    add(&f, "devbox-7", p).await;
                }
                let rows = wait_done(&f, "devbox-7", &away, LONG).await;
                assert!(away.iter().all(|p| rows.get(p).is_some_and(|b| b["state"] == "done")), "with the Mac down: {:?}", away.iter().map(|p| (p, rows.get(p).map(|b| b["state"].clone()))).collect::<Vec<_>>());
                assert_eq!(done_elsewhere(&rows, &away, &["devbox-7", "omarchy"]), vec![], "only hub-side workers can work while the Mac is down");
                println!("Mac down ({} ms since the kill): 6 beads done by {:?}", t_kill.elapsed().as_millis(), away.iter().map(|p| rows[p]["node"].as_str().unwrap_or("?").to_owned()).collect::<BTreeSet<_>>());
                all.extend(away.iter().cloned());
                f.mac_up().await.expect("mac_up");
                let back = prompts("u", 6);
                for p in &back {
                    add(&f, "atlas", p).await;
                }
                let rows = wait_done(&f, "devbox-7", &back, LONG).await;
                assert!(back.iter().all(|p| rows[p]["state"] == "done"), "after mac_up: {rows:?}");
                all.extend(back);

                // 5. the whole run: every bead done once, run once, by the node the server says
                let s = seen(&f);
                assert_eq!(dups(&s, &[]), vec![], "a bead ran twice: {s:?}");
                let (rows, stats) = board(&f, "devbox-7").await.unwrap();
                assert_eq!(stats["done"].as_u64().unwrap() as usize, all.len(), "{stats}");
                assert_eq!(rows.len(), all.len());
                let ran: BTreeSet<&String> = s.values().flatten().collect();
                assert_eq!(ran, all.iter().collect(), "seen.jsonl ≠ every bead");
                for p in &all {
                    let node = rows[p]["node"].as_str().unwrap();
                    assert!(s[node].contains(p), "{p}: done by {node} but not in its seen.jsonl");
                }
                println!("{} beads, each done once and run once: {:?}", all.len(), s.iter().map(|(n, v)| (n.clone(), v.len())).collect::<BTreeMap<_, _>>());
            })
        }),
    )
    .await;
}

/// The server at home (no beads-hub label → `prefer` falls back to any machine: atlas). With
/// the devboxes hub unreachable, the home side (atlas, omarchy over the Mac) keeps working;
/// once the hub is back (and the home workers stopped) devbox-7 resumes pulling and does them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn home_keeps_working_while_the_devboxes_hub_is_down() {
    with_fleet(
        false,
        &[],
        Box::new(|f, _sh, server| {
            Box::pin(async move {
                assert_eq!(server, "atlas", "no machine has label beads-hub: the server goes anywhere (atlas)");
                // every link into the hub from another machine (beads-hub itself is local to it)
                let hub_links: Vec<String> = f.nodes().into_iter().filter(|n| n != "beads-hub" && fabrics(&f, n).iter().any(|x| x == "devboxes")).collect();
                assert_eq!(hub_links.iter().map(String::as_str).collect::<BTreeSet<_>>(), ["devbox-7", "mac", "omarchy"].into_iter().collect());
                let t_block = Instant::now();
                for n in &hub_links {
                    f.block_link(n, "devboxes");
                }
                assert!(mmux_fakefleet::wait_for(LONG, || f.net_status("devbox-7").fabrics.iter().all(|s| s.state != "up")).await, "devbox-7 still up: {:?}", f.net_status("devbox-7"));
                let home = prompts("h", 8);
                for p in &home {
                    add(&f, "omarchy", p).await;
                }
                let rows = wait_done(&f, "omarchy", &home, LONG).await;
                assert!(home.iter().all(|p| rows.get(p).is_some_and(|b| b["state"] == "done")), "hub down: {rows:?}");
                assert_eq!(done_elsewhere(&rows, &home, &["atlas", "omarchy"]), vec![], "devbox-7 cannot reach the server with its hub down");
                // no route: the request waits out its timeout (any reply would come in ms on loopback)
                let t_ask = Instant::now();
                let e = f.request_as_within("devbox-7", APP, "worker", &format!("role:{APP}/server"), "beads.list", json!({}), NO_ROUTE).await.expect_err("devbox-7 reached the server with its hub down");
                println!("devbox-7 → server with the hub down: {:?} {:?} after {} ms", e.code, e.message, t_ask.elapsed().as_millis());
                assert!(matches!(e.code, ErrorCode::Timeout | ErrorCode::RelayDown), "devbox-7's request failed for another reason than no route: {e:?}");
                println!("hub down ({} ms after the block): 8 beads done at home by {:?}", t_block.elapsed().as_millis(), home.iter().map(|p| rows[p]["node"].as_str().unwrap_or("?").to_owned()).collect::<BTreeSet<_>>());

                // the home workers step aside, so only devbox-7 can take the next beads: it must
                // resume pulling once its hub is back
                for n in ["atlas", "omarchy"] {
                    let mut c = f.client(n).await.expect("client");
                    c.call::<fm::AppStop>(&AppTargetParams { app: APP.into(), role: Some("worker".into()) }).await.expect("app.stop").expect("app.stop");
                }
                println!("home workers stopped ({} ms after the block)", t_block.elapsed().as_millis());
                let claims_before = claim_times(&f, "devbox-7").await.len();
                for n in &hub_links {
                    f.heal_link(n, "devboxes");
                }
                let healed_ms = now_ms();
                let t_heal = Instant::now();
                f.wait_links_up(LONG).await.expect("links back");
                let links_ms = t_heal.elapsed().as_millis();
                let later = prompts("l", 6);
                for p in &later {
                    // through omarchy's instance socket? stopped: add through devbox-7 (its own path back)
                    let end = Instant::now() + LONG;
                    loop {
                        match ask(&f, "devbox-7", "beads.add", json!({ "prompt": p })).await {
                            Ok(_) => break,
                            Err(e) => assert!(Instant::now() < end, "devbox-7 never reached the server again: {e}"),
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
                let added_ms = now_ms();
                let rows = wait_done(&f, "devbox-7", &later, RESUME).await;
                let claims = claim_times(&f, "devbox-7").await;
                let first = claims.get(claims_before).copied();
                assert!(later.iter().all(|p| rows.get(p).is_some_and(|b| b["state"] == "done")), "devbox-7 did not finish the beads within {RESUME:?} of the hub coming back: {:?}; devbox-7 out {:?}", later.iter().map(|p| (p, rows.get(p).map(|b| b["state"].clone()))).collect::<Vec<_>>(), f.out_lines("devbox-7", APP, "worker").await);
                assert_eq!(done_elsewhere(&rows, &later, &["devbox-7"]), vec![], "only devbox-7 was working");
                let first = first.expect("devbox-7 claimed nothing after the heal");
                println!(
                    "hub back: links up {links_ms} ms after heal; beads added {} ms after heal; devbox-7's first claim {} ms after heal ({} ms after the add); 6 done by devbox-7 in {} ms",
                    added_ms - healed_ms,
                    first.saturating_sub(healed_ms),
                    first.saturating_sub(added_ms),
                    t_heal.elapsed().as_millis()
                );
                assert!(first.saturating_sub(added_ms) <= resume_claim().as_millis() as u64, "devbox-7's first claim came {} ms after the beads were added (bound {:?})", first - added_ms, resume_claim());
                let s = seen(&f);
                assert_eq!(dups(&s, &[]), vec![], "a bead ran twice: {s:?}");
                assert_eq!(s.values().flatten().count(), 14);
                assert_eq!(s["devbox-7"].iter().filter(|p| p.starts_with("l-")).count(), 6);
                println!("hub back: devbox-7 resumed through its hub → Mac gateway → atlas; 14 done once: {:?}", s.iter().map(|(n, v)| (n.clone(), v.len())).collect::<BTreeMap<_, _>>());
            })
        }),
    )
    .await;
}

/// A worker's links are cut mid-job: its lease expires, another worker reclaims and completes
/// the bead; when the links come back the first worker's late `beads.done` is refused
/// (lease_lost). The bead ran twice (leases give at-least-once runs) but completed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_worker_loses_its_lease_and_the_bead_completes_once() {
    with_fleet(
        true,
        &[],
        Box::new(|f, sh, _server| {
            Box::pin(async move {
                add(&f, "devbox-7", "hold-cut").await;
                let home = wait_file(&sh.dir.join("started-hold-cut"), LONG).await.expect("hold-cut never started");
                let victim = node_of_home(&f, &home);
                let other = WORKERS.iter().find(|n| **n != victim && **n != "atlas").copied().unwrap_or("atlas");
                let cut = fabrics(&f, &victim);
                for fab in &cut {
                    f.block_link(&victim, fab);
                }
                let t_cut = Instant::now();
                let rows = wait_done(&f, other, &["hold-cut".to_owned()], LONG).await;
                let b = rows["hold-cut"].clone();
                assert_eq!(b["state"], "done", "{b}");
                assert_ne!(b["node"], victim.as_str(), "reclaimed by another worker");
                assert!(b["attempt"].as_u64().unwrap() >= 2, "{b}");
                println!("cut {victim} {cut:?} mid-job: reclaimed and done by {} after {} ms", b["node"], t_cut.elapsed().as_millis());

                // f53: release the victim's run while it is still cut (it finishes and records the run),
                // then heal: its late beads.done is refused; the job also stops a session whose lease is lost
                std::fs::write(sh.dir.join("release-hold-cut"), "").unwrap();
                let seen_at = Instant::now() + LONG;
                while !seen(&f)[victim.as_str()].iter().any(|p| p == "hold-cut") && Instant::now() < seen_at {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                for fab in &cut {
                    f.heal_link(&victim, fab);
                }
                let end = Instant::now() + LONG;
                loop {
                    let l = all_logs(&f, &victim, "worker").await;
                    // f53: either the renew finds the lease gone first (the job stops the session:
                    // "<id>: lease lost (session …)") or the late beads.done is refused ("loop: … lease lost")
                    if l.iter().any(|x| (x.contains("loop: ") && x.contains("lease lost")) || x.contains(": lease lost (session ")) {
                        println!("{victim}'s late done refused: {:?}", l.iter().find(|x| x.contains("lease lost")).unwrap());
                        break;
                    }
                    if Instant::now() >= end {
                        let agents = f.app_call(&victim, APP, "worker", "agents.list", json!({})).await;
                        panic!("{victim} never saw lease_lost: {l:?}; seen {:?}; agents {agents:?}", seen(&f));
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                let (rows, stats) = board(&f, other).await.unwrap();
                assert_eq!(stats["done"], 1, "{stats}");
                assert_eq!(rows["hold-cut"]["node"], b["node"], "the completion is the reclaimer's, not overwritten");
                let s = seen(&f);
                assert_eq!(s.values().flatten().filter(|p| *p == "hold-cut").count(), 2, "ran by both (at-least-once runs): {s:?}");
                assert!(s[&victim].iter().any(|p| p == "hold-cut"));
            })
        }),
    )
    .await;
}
