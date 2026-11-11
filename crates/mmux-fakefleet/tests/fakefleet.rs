//! f38 the full fake fleet (CONTRACTS §10.1, §5.1 cut semantics, §9.8): the
//! design topology on one process, with the real controller, signed docs, an
//! accept-mode hub, the Mac gateway, link cuts and the Mac going away.
//!
//! ```text
//!         Mac relay (home) ── omarchy, atlas, mac            beads-hub: wss hub of devboxes (token, pinned)
//!  mac ═══ gateway home ⇄ devboxes ════ws════╗                     ▲          ▲
//!  omarchy ══ [[link]] tailscale ═════ws═════╬═════════════════════╝          │
//!  devbox-7 (label devbox) ═══════════ws════╝ (TCP forwarder per node+fabric: cut / block / heal)
//! ```

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use mmux_fakefleet::{stage, wait_for, FakeFleet, FeedItem, FleetSpec, MachineSpec, T};
use mmux_proto::{
    fleet::{t as ft, InstanceState},
    methods::{m, HostSubscribeParams},
};
use mmux_relay::RelayEvent;
use serde_json::{json, Value};

const NETWORK: &str = include_str!("fixtures/design-network.toml");
const JOBS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jobs-app");
const BIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/big-app");
const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
/// f65: the ceiling of a wait on a condition that a loaded machine (load 15–40, other workers'
/// builds) only slows down: each wait returns as soon as its condition holds.
const LOAD: Duration = Duration::from_secs(45);

/// f65: one exec of the fake service before a test times anything, so macOS's first-exec
/// assessment of a fresh build (seconds under load) is not inside a service's start.
fn warm_service() {
    let st = std::process::Command::new(SERVICE).env_remove("MMUX_APP_SOCKET").env("FAKE_SERVICE", "warm").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().expect("fake-service");
    assert_eq!(st.code(), Some(2), "fake-service without an app socket exits 2");
}

/// f65: until `f` gives `Some` (async), checked every 50 ms, at most `limit`.
async fn until<T, F: std::future::Future<Output = Option<T>>>(limit: Duration, mut f: impl FnMut() -> F) -> Option<T> {
    let end = tokio::time::Instant::now() + limit;
    loop {
        if let Some(v) = f().await {
            return Some(v);
        }
        if tokio::time::Instant::now() >= end {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// mac, omarchy, atlas, beads-hub, devbox-7; fabrics home + devboxes; mac gateway.
fn design() -> FleetSpec {
    FleetSpec {
        machines: vec![MachineSpec::new("omarchy"), MachineSpec::new("atlas"), MachineSpec::new("beads-hub"), MachineSpec::labels("devbox-7", &["devbox"])],
        network: Some(NETWORK.to_owned()),
        mac: true,
    }
}

/// The real home's `~/.config/mmux` mtime (read only; `None` when absent).
fn real_config_mtime() -> Option<SystemTime> {
    let home = std::env::var_os("HOME")?;
    std::fs::metadata(PathBuf::from(home).join(".config/mmux")).and_then(|m| m.modified()).ok()
}

/// `pgrep -f <root>`: processes whose command line names the fleet root.
fn procs_under(root: &Path) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", &root.to_string_lossy()]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `(fabric, state)` of every fabric in `node`'s net.status.
fn fabrics(f: &FakeFleet, node: &str) -> Vec<(String, String)> { f.net_status(node).fabrics.into_iter().map(|s| (s.fabric, s.state)).collect() }

fn up(names: &[&str]) -> Vec<(String, String)> { names.iter().map(|n| (n.to_string(), "up".to_string())).collect() }

/// The design topology starts with every link up (f65: `FakeFleet::start` waits on each link;
/// the time is printed, the ceiling is [`LOAD`], not 10 s: 11.2 s at load 27); a ws cut shows
/// down then up (resumed, same hub connection); the Mac goes down and comes
/// back; drop leaves no process and no root; the real home is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn design_topology_links_cuts_and_the_mac_going_away() {
    let home_before = real_config_mtime();
    let t0 = Instant::now();
    let f = FakeFleet::start(design()).await.expect("start");
    let startup = t0.elapsed();
    println!("design topology up in {} ms (start says {} ms)", startup.as_millis(), f.startup().as_millis());
    assert!(startup < LOAD, "startup took {startup:?}"); // f65: was 10 s
    let root = f.root_dir();
    assert!(root.starts_with("/tmp") && root.file_name().unwrap().to_string_lossy().starts_with("mmf"), "{root:?}");

    // every node: its fabrics, all up
    assert_eq!(fabrics(&f, "mac"), up(&["devboxes", "home"]));
    assert_eq!(fabrics(&f, "omarchy"), up(&["devboxes", "home"]), "omarchy reaches devboxes over tailscale");
    assert_eq!(fabrics(&f, "atlas"), up(&["home"]));
    assert_eq!(fabrics(&f, "devbox-7"), up(&["devboxes"]));
    assert_eq!(fabrics(&f, "beads-hub"), up(&["devboxes"]));
    let dev = f.net_status("devbox-7");
    assert_eq!((dev.node.as_str(), dev.fabrics[0].link.as_str(), dev.fabrics[0].hub.as_str()), ("devbox-7", "ws", "beads-hub"));
    assert!(f.hub_url("devboxes").starts_with("wss://127.0.0.1:"), "{}", f.hub_url("devboxes"));
    let net = f.network().unwrap();
    assert_eq!(net.fabric.iter().find(|x| x.name == "devboxes").unwrap().hub, f.hub_url("devboxes"), "the live URL is in the signed doc");
    assert!(net.fabric.iter().find(|x| x.name == "devboxes").unwrap().hub_pin.as_deref().is_some_and(|p| p.starts_with("sha256:")));
    let hub = f.hub("devboxes").unwrap();
    for n in ["mac", "omarchy", "devbox-7", "beads-hub"] {
        assert!(hub.relay.state().nodes.iter().any(|s| s.name == n && s.attached), "{n} not attached to the devboxes hub; hub nodes {:?}; {n} net.status {:?}", hub.relay.state().nodes, f.net_status(n));
    }
    // the controller: roster of 5, network v1, the Mac relay holds its docs
    let ctl = f.ctl();
    assert_eq!(ctl.roster().unwrap().1.machines.len(), 5);
    assert!(ctl.roster().unwrap().1.machines["mac"].control && ctl.roster().unwrap().1.machines["beads-hub"].hub);
    assert_eq!(ctl.network().unwrap().0, 1);
    let relay = f.relay().unwrap();
    assert!(wait_for(T, || relay.fleet_versions().roster == ctl.roster().unwrap().0).await, "Mac relay docs: {:?}", relay.fleet_versions());

    // cut devbox-7's ws link: net.link down, then up within 3 s, on the same hub connection (resumed)
    let mut ev = f.client("devbox-7").await.unwrap();
    ev.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: vec!["net.link".into()] }).await;
    let conns = hub.nodes.conns_created();
    let accepted = f.link("devbox-7", "devboxes").gate.accepted();
    let t_cut = Instant::now();
    f.cut_link("devbox-7", "devboxes");
    let states = |c: &mmuxd::testclient::TestClient| c.events.iter().filter_map(|e| e.decode::<ft::NetLink>().ok()).filter(|s| s.fabric == "devboxes").map(|s| s.state).collect::<Vec<_>>();
    let down_up = ev.wait_until(Duration::from_secs(3), |c| { let s = states(c); s.iter().position(|x| x == "down").is_some_and(|i| s[i..].iter().any(|x| x == "up")) }).await;
    assert!(down_up, "cut devbox-7/devboxes: net.link {:?} within 3 s", states(&ev));
    assert!(wait_for(Duration::from_secs(3).saturating_sub(t_cut.elapsed()), || f.net_status("devbox-7").fabrics.iter().all(|s| s.state == "up")).await, "net.status after the cut: {:?}", f.net_status("devbox-7"));
    println!("cut devbox-7/devboxes: down → up in {} ms, net.link {:?}", t_cut.elapsed().as_millis(), states(&ev));
    assert_eq!(hub.nodes.conns_created(), conns, "the session resumed onto the same hub connection");
    assert!(f.link("devbox-7", "devboxes").gate.accepted() > accepted, "the redial went through the forwarder");

    // block → down (and stays down), heal → up
    f.block_link("devbox-7", "devboxes");
    assert!(wait_for(T, || fabrics(&f, "devbox-7") == vec![("devboxes".to_owned(), "down".to_owned())]).await, "{:?}", f.net_status("devbox-7"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fabrics(&f, "devbox-7")[0].1, "down", "blocked links stay down");
    f.heal_link("devbox-7", "devboxes");
    assert!(wait_for(T, || fabrics(&f, "devbox-7") == up(&["devboxes"])).await, "{:?}", f.net_status("devbox-7"));

    // a relay-mac cut: atlas's HostConn reconnects and re-attaches
    f.cut_link("atlas", "home");
    assert!(wait_for(T, || f.daemon("atlas").bus.relay_of("default").is_some() && fabrics(&f, "atlas") == up(&["home"])).await, "{:?}", f.net_status("atlas"));

    // the Mac goes away: no relay, no controller; home nodes lose the Mac, devboxes keep their hub
    f.mac_down().await;
    assert!(f.relay().is_none() && !f.mac_is_up());
    for n in ["atlas", "omarchy"] {
        let d = f.daemon(n);
        assert!(wait_for(T, || d.bus.relay_of("default").is_none()).await, "{n} still attached to the Mac relay");
    }
    assert!(wait_for(T, || fabrics(&f, "mac").iter().all(|(_, s)| s != "up")).await, "mac: {:?}", f.net_status("mac"));
    assert!(wait_for(T, || fabrics(&f, "atlas") == vec![("home".to_owned(), "down".to_owned())]).await, "atlas: {:?}", f.net_status("atlas"));
    assert_eq!(fabrics(&f, "devbox-7"), up(&["devboxes"]), "devboxes do not need the Mac");
    assert!(f.link("mac", "devboxes").gate.is_blocked() && f.link("mac", "devboxes").gate.open() == 0, "the mac gateway's hub link is cut and refused");
    let pv = {
        let d = f.daemon("devbox-7");
        d.apps.fleetdocs.placement().map_or(0, |p| p.0)
    };

    // and comes back on the same state: same fleet key, docs, links up
    let t_up = Instant::now();
    f.mac_up().await.expect("mac_up");
    println!("mac_up: every link up again in {} ms", t_up.elapsed().as_millis());
    assert!(f.mac_is_up());
    assert_eq!(f.ctl().roster().unwrap().0, ctl.roster().unwrap().0, "the controller reloaded its state dir");
    assert_eq!(f.ctl().keys().fleet_key().unwrap().public(), ctl.keys().fleet_key().unwrap().public());
    for n in ["mac", "omarchy", "atlas", "devbox-7", "beads-hub"] {
        assert!(f.net_status(n).fabrics.iter().all(|s| s.state == "up"), "{n}: {:?}", f.net_status(n));
    }
    assert_eq!(f.daemon("devbox-7").apps.fleetdocs.placement().map_or(0, |p| p.0), pv);
    drop(ctl);

    // drop: no process under the root, the root gone, the real home untouched
    drop(relay);
    drop(hub);
    drop(f);
    assert!(wait_for(T, || procs_under(&root).is_empty()).await, "left running: {}", procs_under(&root));
    assert!(!root.exists(), "{root:?} not removed");
    assert_eq!(real_config_mtime(), home_before, "the real ~/.config/mmux changed");
}

/// install through the real controller: a queue server at home, a worker on
/// a devbox; the worker's claims cross the hub and the Mac gateway; the
/// server reads a secret from the Mac's controller (mmux.secret.get).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_queue_worker_across_the_gateway_and_a_secret_from_the_mac() {
    warm_service(); // f65
    let f = FakeFleet::start(design()).await.expect("start");
    let dir = stage(Path::new(JOBS), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    f.ctl().secrets().set("jobs", "TOKEN", "s3cret-f38").unwrap();
    let report = f.install(dir.path()).await.expect("install");
    assert_eq!(report.nodes.keys().cloned().collect::<Vec<_>>(), ["atlas", "devbox-7"]);
    f.wait_running("jobs", LOAD).await.unwrap(); // f65: T
    let (_, p) = f.placement();
    assert_eq!(p.apps["jobs"].roles["server"].nodes, ["atlas"]);
    assert_eq!(p.apps["jobs"].roles["worker"].nodes, ["devbox-7"]);
    // services see their node's own HOME
    assert!(f.status("atlas", Some("jobs")).await.unwrap().iter().all(|i| i.state == InstanceState::Running));

    // put one job (as the server, on its own queue); the devbox worker claims it through the gateway
    let serving = until(LOAD, || async { f.out_lines("atlas", "jobs", "server").await.iter().any(|l| l == "serving q.put").then_some(()) }).await; // f65: was 200 × 25 ms
    assert!(serving.is_some(), "server never registered q.put: {:?}", f.out_lines("atlas", "jobs", "server").await);
    let r = f.request_as("atlas", "jobs", "server", "role:jobs/server", "q.put", json!({"data": {"n": 1}, "key": "job-1"})).await.expect("q.put");
    let id = r["id"].as_str().unwrap().to_owned();
    let state = f.daemon("devbox-7").apps.instance_state_dir("jobs").join("seen.jsonl");
    // f41: the worker appends with a plain `writeln!` (several writes): wait for a complete line that parses
    let complete = |s: &str| s.ends_with('\n') && s.contains(&id) && s.lines().all(|l| serde_json::from_str::<Value>(l).is_ok()); // f41
    assert!(wait_for(LOAD, || std::fs::read_to_string(&state).is_ok_and(|s| complete(&s))).await, "the worker never saw {id}: {:?}", f.out_lines("devbox-7", "jobs", "worker").await); // f41
    let seen: Vec<Value> = std::fs::read_to_string(&state).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["leases"][0]["data"], json!({"n": 1}));
    let done = until(LOAD, || async { f.queue_stats("jobs", "jobs").await.ok().filter(|s| s.done == 1) }).await; // f65: was 100 × 50 ms
    let Some(s) = done else { panic!("{:?}", f.queue_stats("jobs", "jobs").await.ok()) };
    assert_eq!((s.ready, s.leased, s.dead), (0, 0, 0));
    // the claim went devbox-7 → beads-hub → (gateway mac) → Mac relay → atlas
    let claim = |i: &FeedItem| matches!(&i.event, RelayEvent::Routed { topic, from, .. } if topic == "mmux.queue.jobs.claim" && from == "devbox-7");
    let at_hub = f.wait_feed(LOAD, |i| i.relay == "beads-hub" && claim(i)).await.expect("the hub routed the claim");
    let at_mac = f.wait_feed(LOAD, |i| i.relay == "mac" && claim(i)).await.expect("the Mac relay routed the claim");
    let RelayEvent::Routed { via, .. } = &at_hub.event else { unreachable!() };
    assert_eq!(via.as_deref(), Some("mac"), "{at_hub:?}");
    let RelayEvent::Routed { to, .. } = &at_mac.event else { unreachable!() };
    assert_eq!(to, "atlas", "{at_mac:?}");

    // the server's secret: daemon → mmux.secret.get to mac → controller (sealed) → value
    let v = f.app_call("atlas", "jobs", "server", "secret.get", json!({"name": "TOKEN"})).await.expect("secret.get");
    assert_eq!(v["value"], "s3cret-f38");
    // the worker has no grant
    let e = f.app_call("devbox-7", "jobs", "worker", "secret.get", json!({"name": "TOKEN"})).await.expect_err("worker has no secrets grant");
    assert_eq!(e.code, mmux_proto::error::ErrorCode::PermissionDenied, "{e:?}");
    f.shutdown().await;
}

/// The controller reaches a hub-only node through its daemon's bus (BusLink,
/// no direct link): an install with full 192 KiB chunks lands and runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_to_a_hub_only_node_over_the_bus() {
    warm_service(); // f65
    let f = FakeFleet::start(design()).await.expect("start");
    f.via_bus("devbox-7").await.expect("devbox-7 over the bus");
    assert!(f.direct().conn("devbox-7").is_none());
    let dir = stage(Path::new(BIG), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    // 600 KiB of incompressible-ish bytes: 3 full chunks + a tail
    let blob: Vec<u8> = (0..600 * 1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(dir.path().join("blob.bin"), &blob).unwrap();
    let ctl = f.ctl();
    let staged = ctl.stage(&dir.path().to_string_lossy()).await.unwrap();
    let plan = ctl.plan(&staged).await.unwrap();
    let report = ctl.apply(&plan, mmux_fleetctl::Approval { approved: true, deselected: Vec::new() }).await.expect("apply over the bus");
    assert_eq!(report.nodes.keys().cloned().collect::<Vec<_>>(), ["devbox-7"]);
    assert!(report.chunks_sent >= 4, "{report:?}");
    // f45 serves mmux.app.status on the bus, so apply's wait-running step sees the bus-only node
    assert!(report.nodes["devbox-7"].ok, "{report:?}");
    f.sync_relay();
    f.wait_running("big", LOAD).await.unwrap(); // f65: T
    // running ≠ serving: wait until the service has registered echo.* before requesting
    let deadline = tokio::time::Instant::now() + LOAD; // f65: T
    while !f.out_lines("devbox-7", "big", "server").await.iter().any(|l| l.contains("serving echo.*")) {
        assert!(tokio::time::Instant::now() < deadline, "big/server@devbox-7 never printed 'serving echo.*'");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = f.request_as("devbox-7", "big", "server", "role:big/server", "echo.big", json!(1)).await.unwrap();
    assert_eq!(r["node"], "devbox-7");
    let bundle = f.daemon("devbox-7").apps.bundles.bundle_dir("big", &report.tree);
    assert_eq!(std::fs::read(bundle.join("blob.bin")).unwrap(), blob, "the blob arrived byte for byte");
    f.shutdown().await;
}

const TS_APP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ts-app");
const SDK_TS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/app-ts");

/// f65: a copy of `sdk/app-ts`'s sources (`src/`, `tsconfig.json`; `node_modules` linked) taken
/// while no file changed under it, so tsc never reads the shared working copy while another
/// worker is editing it. Copied again (≤ 20×) until the copy equals the tree read after it.
fn snapshot_sdk(into: &Path) -> PathBuf {
    let sdk = Path::new(SDK_TS);
    let read = || -> Vec<(PathBuf, Vec<u8>)> {
        let mut v: Vec<(PathBuf, Vec<u8>)> = std::fs::read_dir(sdk.join("src")).unwrap().flatten().filter(|e| e.path().is_file()).map(|e| (PathBuf::from("src").join(e.file_name()), std::fs::read(e.path()).unwrap())).collect();
        v.push(("tsconfig.json".into(), std::fs::read(sdk.join("tsconfig.json")).unwrap()));
        v.sort();
        v
    };
    let dst = into.join("sdk-src");
    for _ in 0..20 {
        let files = read();
        if files == read() {
            for (rel, body) in &files {
                std::fs::create_dir_all(dst.join(rel).parent().unwrap()).unwrap();
                std::fs::write(dst.join(rel), body).unwrap();
            }
            std::os::unix::fs::symlink(sdk.join("node_modules"), dst.join("node_modules")).unwrap();
            return dst;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("sdk/app-ts/src kept changing for 10 s");
}

/// A real `node` binary (mise shims need the real HOME; services get the node's own).
fn node_bin() -> Option<PathBuf> {
    for p in ["/opt/homebrew/bin/node", "/usr/local/bin/node", "/usr/bin/node"] {
        if Path::new(p).exists() {
            return Some(p.into());
        }
    }
    None
}

/// The TypeScript SDK's first run on real daemons (f32 note): a node server
/// at home (serve, KV, queue) and a node worker on a devbox whose request
/// crosses the hub + Mac gateway; SIGTERM from the supervisor exits 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ts_sdk_services_request_serve_kv_queue_and_sigterm() {
    let Some(node) = node_bin() else {
        println!("SKIP: no node binary");
        return;
    };
    let dir = stage(Path::new(TS_APP), &[]).unwrap();
    // compile the SDK into the staged copy (sdk/app-ts is left as it is), from a snapshot of its sources (f65)
    let src = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap(); // f65
    let sdk = snapshot_sdk(src.path()); // f65
    let tsc = Path::new(SDK_TS).join("node_modules/typescript/bin/tsc");
    let out = std::process::Command::new(&node)
        .arg(&tsc)
        .args(["-p", &sdk.to_string_lossy(), "--outDir", &dir.path().join("vendor").to_string_lossy(), "--declaration", "false"]) // f65: the snapshot
        .output()
        .expect("tsc");
    assert!(out.status.success(), "tsc: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let toml = std::fs::read_to_string(dir.path().join("app.toml")).unwrap().replace("exec = [\"node\"", &format!("exec = [{:?}", node.to_string_lossy()));
    std::fs::write(dir.path().join("app.toml"), toml).unwrap();

    let f = FakeFleet::start(design()).await.expect("start");
    f.install(dir.path()).await.expect("install");
    f.wait_running("tsapp", LOAD).await.unwrap(); // f65: T
    // the worker's request crossed devboxes hub → mac gateway → Mac relay → atlas
    let reply = until(LOAD, || async { f.out_lines("devbox-7", "tsapp", "worker").await.into_iter().find(|l| l.starts_with("reply ") || l.starts_with("error ")) }).await; // f65: was 300 × 50 ms
    let reply = reply.expect("worker printed nothing");
    let r: Value = serde_json::from_str(reply.strip_prefix("reply ").unwrap_or_else(|| panic!("{reply}"))).unwrap();
    assert_eq!(r, json!({"node": "atlas", "role": "server", "data": {"from": "devbox-7"}}));
    // KV and queue through the TS SDK on the hosting role
    let kv = f.request_as("atlas", "tsapp", "server", "role:tsapp/server", "ts.kv", json!({"v": 1})).await.expect("ts.kv");
    assert_eq!(kv, json!({"rev": 1, "value": {"v": 1}}));
    let q = f.request_as("atlas", "tsapp", "server", "role:tsapp/server", "ts.queue", json!({"job": 1})).await.expect("ts.queue");
    assert_eq!(q["id"], q["again"], "same key, same id: {q}");
    assert_eq!(q["claimed"], json!([q["id"]]));
    assert_eq!(q["stats"], json!({"ready": 0, "leased": 0, "done": 1, "dead": 0}));
    assert_eq!(f.queue_stats("tsapp", "tsq").await.unwrap().done, 1);
    // SIGTERM: placement without the server → the supervisor stops it → exit 0
    let (_, mut p) = f.placement();
    p.apps.get_mut("tsapp").unwrap().roles.get_mut("server").unwrap().nodes.clear();
    f.set_placement(p).await.unwrap();
    let exit = until(LOAD, || async { f.status("atlas", Some("tsapp")).await.unwrap().into_iter().find(|i| i.role == "server" && i.state == InstanceState::Stopped).map(|i| i.last_exit) }).await; // f65: was 200 × 50 ms
    assert_eq!(exit, Some(Some(0)), "the node server exits 0 on SIGTERM");
    f.shutdown().await;
}
