//! fleet-health on the fake fleet (bead f39): the design topology, the app installed through
//! the real controller, then:
//!
//! ```text
//!  1. a reporter on every node (mac, omarchy, atlas, beads-hub, devbox-7), the board on one
//!  2. the board holds 5 rows (health.get from the Mac, and fleet KV node/<name>) within 40 s
//!  3. health.summary (the Mac's status item) = "5 up"
//!  4. stop devbox-7's reporter → "4 up · 1 stale", devbox-7 stale,
//!     exactly one health.alert at the Mac (the board re-sends it every check, same key)
//!     and still one row per node
//! ```
//!
//! Intervals are shrunk by rewriting the staged app.toml's `[config]` defaults. The fleet is
//! shut down on every path, and every service process is gone afterwards (checked by pid).

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::{
    events::t as et,
    fleet::{m as fm, AppTargetParams, AppUiRequestParams, InstanceState},
    methods::m,
    relay::BusListenParams,
    value::{from_value, to_value},
};
use mmuxd::testclient::TestClient;
use serde_json::{json, Value};

const APP: &str = "fleet-health";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const NETWORK: &str = include_str!("../../../../crates/mmux-fakefleet/tests/fixtures/design-network.toml");
const NODES: [&str; 5] = ["atlas", "beads-hub", "devbox-7", "mac", "omarchy"];
/// The reporter the test stops: the hub-only devbox (its reports cross the hub + Mac gateway).
const VICTIM: &str = "devbox-7";
/// Shrunk `[config]`: report every 1 s, check every 500 ms, stale after 4 s.
const CONFIG: [(&str, &str); 3] = [("report_every", "\"1s\""), ("check_every", "\"500ms\""), ("stale_after_s", "4")];

fn design() -> FleetSpec {
    FleetSpec {
        machines: vec![MachineSpec::new("omarchy"), MachineSpec::new("atlas"), MachineSpec::new("beads-hub"), MachineSpec::labels("devbox-7", &["devbox"])],
        network: Some(NETWORK.to_owned()),
        mac: true,
    }
}

/// A real `node` (mise shims need the real HOME; services get their node's temp HOME).
fn node_bin() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("FLEET_HEALTH_NODE") {
        return Ok(p.into());
    }
    ["/opt/homebrew/bin/node", "/usr/local/bin/node", "/usr/bin/node"].iter().map(PathBuf::from).find(|p| p.exists()).ok_or_else(|| anyhow!("no node binary (set FLEET_HEALTH_NODE)"))
}

/// The app staged into a temp dir with `node` absolute and the `[config]` defaults shrunk.
fn staged() -> Result<impl AsRef<Path>> {
    let dir = stage(Path::new(APP_DIR), &[])?;
    let path = dir.path().join("app.toml");
    let mut toml = std::fs::read_to_string(&path)?;
    let node = node_bin()?;
    ensure!(toml.contains("exec = [\"node\""), "app.toml: no exec = [\"node\" …]");
    toml = toml.replace("exec = [\"node\"", &format!("exec = [{:?}", node.to_string_lossy()));
    for (k, v) in CONFIG {
        let start = toml.find(&format!("\n{k} = {{")).ok_or_else(|| anyhow!("app.toml [config] has no {k}"))?;
        let at = start + toml[start..].find("default = ").ok_or_else(|| anyhow!("{k}: no default"))? + "default = ".len();
        let end = at + toml[at..].find(',').ok_or_else(|| anyhow!("{k}: default not followed by ,"))?;
        toml.replace_range(at..end, v);
    }
    std::fs::write(&path, toml)?;
    Ok(dir)
}

/// `app.ui.request` on the Mac's daemon: what the status item and the web panel send.
async fn ui_request(f: &FakeFleet, topic: &str, data: Value) -> Result<Value> {
    let mut c = f.client("mac").await?;
    let p = AppUiRequestParams { app: APP.into(), role: "board".into(), topic: topic.into(), data: to_value(&data)?, timeout_ms: 5_000, key: String::new() };
    let r = c.call::<fm::AppUiRequest>(&p).await?.map_err(|e| anyhow!("app.ui.request {topic}: {:?} {}", e.code, e.message))?;
    Ok(from_value::<Value>(&r.reply)?)
}

async fn summary(f: &FakeFleet) -> Result<String> {
    let v = ui_request(f, "health.summary", Value::Null).await?;
    v.as_str().map(str::to_owned).ok_or_else(|| anyhow!("health.summary replied {v}"))
}

/// Until `f()` returns Ok(Some(x)), or `timeout` (the last error / "never" in the message).
async fn until<X, F, Fut>(what: &str, timeout: Duration, mut f: F) -> Result<X>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<X>>>,
{
    let end = Instant::now() + timeout;
    let mut last = String::from("never held");
    loop {
        match f().await {
            Ok(Some(x)) => return Ok(x),
            Ok(None) => {}
            Err(e) => last = format!("{e:#}"),
        }
        if Instant::now() >= end {
            bail!("{what}: not within {timeout:?} ({last})");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The board's fleet KV keys (`node/…`), read on its own socket.
async fn kv_keys(f: &FakeFleet, board: &str) -> Result<Vec<String>> {
    let v = f.app_call(board, APP, "board", "kv.list", json!({"prefix": "node/", "scope": "fleet", "limit": 500})).await.map_err(|e| anyhow!("kv.list: {e:?}"))?;
    let rows = v.as_array().ok_or_else(|| anyhow!("kv.list replied {v}"))?;
    Ok(rows.iter().filter_map(|e| e["key"].as_str().map(str::to_owned)).collect())
}

/// `health.alert` signals the Mac's daemon delivered to the listener: (from, node, key).
fn alerts(l: &TestClient) -> Vec<(String, String, String)> {
    l.events
        .iter()
        .filter_map(|e| e.decode::<et::BusInbound>().ok())
        .filter(|m| m.topic == "health.alert")
        .map(|m| {
            let d: Value = from_value(&m.data).unwrap_or(Value::Null);
            (m.from.clone(), d["node"].as_str().unwrap_or_default().to_owned(), m.key.clone())
        })
        .collect()
}

async fn run(f: &FakeFleet, pids: &mut Vec<u32>) -> Result<()> {
    let dir = staged()?;
    let t0 = Instant::now();
    let report = f.install(dir.as_ref()).await.context("install")?;
    println!("installed {} ({}) on {:?} in {} ms", report.app, &report.tree[..8], report.nodes.keys().collect::<Vec<_>>(), t0.elapsed().as_millis());
    f.wait_running(APP, T).await?;

    // 1. a reporter on every node, the board on one
    let (_, p) = f.placement();
    let ap = &p.apps[APP];
    let mut reporters = ap.roles["reporter"].nodes.clone();
    reporters.sort();
    ensure!(reporters == NODES, "reporter placed on {reporters:?}, want every node {NODES:?}");
    ensure!(ap.roles["board"].nodes.len() == 1, "board on {:?}", ap.roles["board"].nodes);
    let board = ap.roles["board"].nodes[0].clone();
    for n in NODES {
        let st = f.status(n, Some(APP)).await?;
        pids.extend(st.iter().filter_map(|i| i.pid));
        ensure!(st.iter().any(|i| i.role == "reporter" && i.state == InstanceState::Running), "{n}: no running reporter: {st:?}");
        until(&format!("{n}: reporter ready line"), T, || async move { Ok(f.out_lines(n, APP, "reporter").await.iter().any(|l| l.starts_with("reporter on ")).then_some(())) }).await?;
    }
    let b = board.as_str();
    until("board ready line", T, || async move { Ok(f.out_lines(b, APP, "board").await.iter().any(|l| l.starts_with("board serving ")).then_some(())) }).await?;
    println!("1. reporter on {reporters:?}, board on {board}");

    // the Mac listens for alerts before anything can go stale
    let mut mac = f.client("mac").await?;
    mac.ok::<m::BusListen>(&BusListenParams { patterns: vec!["health.alert".into()] }).await;

    // 2. five rows within 40 s, none stale; one fleet KV row per node
    let t_rows = Instant::now();
    let g = until("the board holds 5 fresh rows", Duration::from_secs(40), || async {
        let g = ui_request(f, "health.get", Value::Null).await?;
        let rows = g["rows"].as_array().cloned().unwrap_or_default();
        let fresh: Vec<&str> = rows.iter().filter(|r| r["stale"] == false).filter_map(|r| r["node"].as_str()).collect();
        Ok((fresh == NODES).then_some(g))
    })
    .await?;
    let keys = kv_keys(f, &board).await?;
    ensure!(keys == NODES.map(|n| format!("node/{n}")), "fleet KV rows {keys:?}");
    let row = g["rows"].as_array().unwrap().iter().find(|r| r["node"] == "atlas").cloned().unwrap();
    ensure!(row["mem_total"].as_f64().is_some_and(|x| x > 0.0) && row["cpus"].as_f64().is_some_and(|x| x >= 1.0) && row["load"].as_array().is_some_and(|l| l.len() == 3), "atlas row {row}");
    ensure!(row["disk_free"].as_f64().is_some_and(|x| x > 0.0), "atlas disk_free {row}");
    println!("2. 5 rows in {} ms; kv {keys:?}", t_rows.elapsed().as_millis());

    // 3. the status item's text
    let s = summary(f).await?;
    ensure!(s == "5 up", "health.summary = {s:?}");
    println!("3. health.summary = {s:?}");

    // 4. stop the devbox's reporter → stale, one alert at the Mac, still one row per node
    let mut c = f.client(VICTIM).await?;
    c.call::<fm::AppStop>(&AppTargetParams { app: APP.into(), role: Some("reporter".into()) }).await?.map_err(|e| anyhow!("app.stop: {e:?}"))?;
    let t_stop = Instant::now();
    let s = until("summary 4 up · 1 stale", T, || async { let s = summary(f).await?; Ok((s == "4 up · 1 stale").then_some(s)) }).await?;
    println!("4. {s:?} {} ms after the stop", t_stop.elapsed().as_millis());
    let g = ui_request(f, "health.get", Value::Null).await?;
    let stale: Vec<&str> = g["rows"].as_array().unwrap().iter().filter(|r| r["stale"] == true).filter_map(|r| r["node"].as_str()).collect();
    ensure!(stale == [VICTIM], "stale rows {stale:?}");
    ensure!(g["summary"] == "4 up · 1 stale", "health.get summary {}", g["summary"]);
    ensure!(mac.wait_until(T, |c| !alerts(c).is_empty()).await, "no health.alert at the Mac");
    // the board re-sends every 500 ms with the episode's key: listen 4 s more (≈ 8 re-sends)
    mac.wait_until(Duration::from_secs(4), |c| alerts(c).len() > 1).await;
    let got = alerts(&mac);
    let keys = kv_keys(f, &board).await?;
    println!("4. alerts at the Mac: {got:?}; kv {keys:?}");
    // one row per node, no duplicate alert
    ensure!(keys == NODES.map(|n| format!("node/{n}")) && got.len() == 1, "one row per node, no duplicate alert: rows {keys:?}, alerts {got:?}");
    ensure!(got[0].0 == board && got[0].1 == VICTIM, "alert {:?}: want from {board} about {VICTIM}", got[0]);
    Ok(())
}

fn alive(pid: u32) -> bool { std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) }

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let f = match FakeFleet::start(design()).await {
        Ok(f) => f,
        Err(e) => {
            eprintln!("FAIL: fake fleet: {e:#}");
            std::process::exit(1);
        }
    };
    let root = f.root_dir();
    let mut pids = Vec::new();
    // a panic in the body still reaches the shutdown below
    let body = std::panic::AssertUnwindSafe(run(&f, &mut pids));
    let r = futures_catch(body).await;
    // every pid the supervisors had, even if the body failed before collecting them
    for n in NODES {
        if let Ok(st) = f.status(n, Some(APP)).await {
            pids.extend(st.iter().filter_map(|i| i.pid));
        }
    }
    f.shutdown().await;
    drop(f);
    pids.sort();
    pids.dedup();
    let end = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|p| alive(*p)) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let left: Vec<u32> = pids.iter().copied().filter(|p| alive(*p)).collect();
    println!("shutdown: {} service pids, {} alive, root removed: {}", pids.len(), left.len(), !root.exists());
    let r = r.and_then(|()| {
        ensure!(left.is_empty(), "service processes left: {left:?}");
        ensure!(!root.exists(), "{root:?} not removed");
        Ok(())
    });
    match r {
        Ok(()) => println!("PASS fleet-health"),
        Err(e) => {
            eprintln!("FAIL: {e:#}");
            std::process::exit(1);
        }
    }
}

/// `fut`, with a panic turned into an error.
async fn futures_catch(fut: impl std::future::Future<Output = Result<()>>) -> Result<()> {
    use std::{panic::AssertUnwindSafe, pin::pin, task::Poll};
    let mut fut = pin!(fut);
    std::future::poll_fn(|cx| match std::panic::catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
        Ok(Poll::Pending) => Poll::Pending,
        Ok(Poll::Ready(r)) => Poll::Ready(r),
        Err(p) => Poll::Ready(Err(anyhow!("panic: {}", p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()))),
    })
    .await
}
