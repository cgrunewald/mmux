//! f55 remote calls on the fake fleet (harness/apps/CONTRACTS.md §18): an instance on atlas
//! drives omarchy through the Rust SDK's `machine()` / `machines()`; every call is authorized by
//! the TARGET's daemon from the signed Policy's `Consent.grants[target]`.
//!
//! ```text
//!  mac ══ Mac relay (home: omarchy, atlas) ══ gateway ══ devboxes hub on beads-hub ── devbox-7
//!  atlas rc/caller ── remote.call ── mmux.call ──► omarchy (grants: pane.*, agents.read)
//!                                              ──► devbox-7 (no grant / later: hub down)
//! ```
//!
//! cargo nextest run -p mmux-fakefleet --test remote

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_app_sdk::{App, ErrorCode as SdkCode, RemoteError, Selector, SpawnOpts};
use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_fleet::Grant;
use mmux_fleetctl::docs::DocUpdate;
use mmux_proto::{
    error::ErrorCode,
    fleet::{m as fm, AppTargetParams, InstanceState},
};
use mmuxd::apps::remotecall;
use serde_json::{json, Value};

const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
const NETWORK: &str = include_str!("fixtures/design-network.toml");
const APP: &str = "rc";

/// caller on atlas; host on every `host` machine (omarchy, atlas) with the pane/agents grants.
const APP_TOML: &str = r#"name = "rc"
version = "0.1.0"

[roles.caller]
place = { count = 1, where = ["node:atlas"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]

[roles.host]
place = { every = true, where = ["label:host"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]
grants = ["pane.spawn", "pane.read", "pane.write", "agents.read"]

[talk]
"host -> host" = ["topic:echo.*"]
"#;

fn machines() -> Vec<MachineSpec> {
    vec![MachineSpec::labels("omarchy", &["host"]), MachineSpec::labels("atlas", &["host"]), MachineSpec::labels("beads-hub", &[]), MachineSpec::labels("devbox-7", &["devbox"])]
}

fn alive(pid: u32) -> bool { std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) }

fn pgrep(pat: &str) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

type Body = Box<dyn FnOnce(Arc<FakeFleet>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// Start the design fleet, install rc (running + serving), run `body` (a panic is caught), stop
/// the fleet and prove no instance or anything under the fleet root is left.
async fn with_fleet(body: Body) {
    let src = tempfile::Builder::new().prefix("rcs").tempdir_in("/tmp").unwrap();
    std::fs::write(src.path().join("app.toml"), APP_TOML).unwrap();
    let dir = stage(src.path(), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let f = Arc::new(FakeFleet::start(FleetSpec { machines: machines(), network: Some(NETWORK.to_owned()), mac: true }).await.expect("fleet start"));
    let root = f.root_dir();
    let task = tokio::spawn({
        let f = f.clone();
        let dir = dir.path().to_owned();
        async move {
            f.install(&dir).await.expect("install");
            f.wait_running(APP, Duration::from_secs(45)).await.expect("running");
            for (node, role) in [("atlas", "caller"), ("atlas", "host"), ("omarchy", "host")] {
                assert!(serving(&f, node, role).await, "{role}@{node} never served");
            }
            body(f).await;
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
    let left = || (pids.iter().copied().filter(|p| alive(*p)).collect::<Vec<_>>(), pgrep(&root.to_string_lossy()));
    let gone = wait_for(Duration::from_secs(10), || {
        let l = left();
        l.0.is_empty() && l.1.is_empty()
    })
    .await;
    if let Err(e) = r {
        eprintln!("test body failed; after shutdown gone={gone} left={:?}", left());
        std::panic::resume_unwind(e.into_panic());
    }
    assert!(gone, "left running after shutdown: {:?}", left());
}

/// Until the instance printed "serving echo.*" (its bus.serve is registered).
async fn serving(f: &FakeFleet, node: &str, role: &str) -> bool {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if f.out_lines(node, APP, role).await.iter().any(|l| l.contains("serving echo.*")) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// The Rust SDK as the instance rc/caller on atlas (its app socket).
fn caller(f: &FakeFleet) -> PathBuf { f.daemon("atlas").apps.socket_path(APP, "caller") }

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T { tokio::task::spawn_blocking(f).await.unwrap() }

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    k.sort();
    k
}

/// Change rc's consent (a new Policy version pushed everywhere).
async fn set_consent(f: &FakeFleet, edit: impl FnOnce(&mut mmux_fleet::Consent)) {
    let ctl = f.ctl();
    let mut consent = ctl.policy().expect("policy").1.consent;
    edit(consent.get_mut(APP).expect("rc consent"));
    let r = ctl.update_docs(DocUpdate { consent: Some(consent), ..Default::default() }).await.expect("update docs");
    assert!(r.nodes.values().all(|n| n.error.is_none()), "{r:?}");
    f.sync_relay();
}

/// atlas → omarchy: pane.spawn / pane.read / agents.list like the local calls on omarchy;
/// revoked on omarchy only → grant_missing_on_target there, atlas still works; no grant on
/// devbox-7 → denied; unknown → NotFound; local_only → refused; old daemon → OldDaemon;
/// a log follow arrives in order and closes from either side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn atlas_drives_omarchy() {
    with_fleet(Box::new(|f| {
        Box::pin(async move {
            let sock = caller(&f);
            let app = blocking(move || App::connect(&sock).expect("sdk connect")).await;
            assert_eq!(app.node(), "atlas");

            // ---- the same calls, remote and local
            let a = app.clone();
            let (pane, read) = blocking(move || {
                let m = a.machine("omarchy");
                assert!(!m.is_local());
                let p = m.panes_spawn(&["/bin/sh", "-c", "echo remote-$((40+2))"], SpawnOpts::default()).expect("remote pane.spawn");
                let end = Instant::now() + T;
                loop {
                    let r = m.pane_read(&p.pane).expect("remote pane.read");
                    if r["text"].as_str().is_some_and(|t| t.contains("remote-42")) || Instant::now() > end {
                        return (p, r);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .await;
            assert!(read["text"].as_str().unwrap().contains("remote-42"), "the pane ran on omarchy: {read}");
            let local_spawn = f.app_call("omarchy", APP, "host", "pane.spawn", json!({"argv": ["/bin/sh", "-c", "echo local"]})).await.expect("local pane.spawn");
            assert_eq!(keys(&serde_json::to_value(&pane).unwrap()), keys(&local_spawn), "pane.spawn shape");
            assert_eq!(pane.session, local_spawn["session"].as_str().unwrap(), "same app session on omarchy");
            let local_read = f.app_call("omarchy", APP, "host", "pane.read", json!({"pane": pane.pane})).await.expect("local pane.read");
            assert_eq!(keys(&read), keys(&local_read), "pane.read shape");
            assert_eq!(read["pane"], local_read["pane"]);
            let a = app.clone();
            let remote_agents = blocking(move || a.machine("omarchy").call("agents.list", json!({})).expect("remote agents.list")).await;
            let local_agents = f.app_call("omarchy", APP, "host", "agents.list", json!({})).await.expect("local agents.list");
            assert_eq!(keys(&remote_agents), keys(&local_agents));
            assert_eq!(remote_agents["agents"], local_agents["agents"], "agents.list remote == local on omarchy");

            // ---- authorization at the target
            set_consent(&f, |c| {
                c.revoked.insert(("omarchy".to_owned(), Grant::PaneSpawn));
            })
            .await;
            let a = app.clone();
            let (on_omarchy, on_atlas) = blocking(move || {
                let argv = ["/bin/sh", "-c", "true"];
                let end = Instant::now() + T;
                // the new Policy reaches omarchy asynchronously
                let mut r = a.machine("omarchy").panes_spawn(&argv, SpawnOpts::default());
                while r.is_ok() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                    r = a.machine("omarchy").panes_spawn(&argv, SpawnOpts::default());
                }
                (r, a.machine("atlas").panes_spawn(&argv, SpawnOpts::default()))
            })
            .await;
            assert!(matches!(&on_omarchy, Err(RemoteError::GrantMissingOnTarget { node, .. }) if node == "omarchy"), "{on_omarchy:?}");
            assert!(on_atlas.is_ok(), "pane.spawn still works on atlas: {on_atlas:?}");
            let a = app.clone();
            let still = blocking(move || a.machine("omarchy").agents_list(None)).await;
            assert!(still.is_ok(), "other grants on omarchy still work: {still:?}");
            // devbox-7: the app holds nothing there (the hubs refuse, or the target does)
            let a = app.clone();
            let e = blocking(move || a.machine("devbox-7").agents_list(None).unwrap_err()).await;
            let ae = e.to_app_error();
            assert_eq!(ae.code, SdkCode::PermissionDenied, "{e:?}");
            assert!(matches!(ae.reason.as_deref(), Some("denied" | "grant_missing_on_target")), "{e:?}");
            // unknown and local_only methods (the target's table)
            let a = app.clone();
            let (unknown, local_only) = blocking(move || (a.machine("omarchy").call("pane.explode", json!({})).unwrap_err(), a.machine("omarchy").call("secret.get", json!({"name": "X"})).unwrap_err())).await;
            let (u, l) = (unknown.to_app_error(), local_only.to_app_error());
            assert_eq!((u.code, u.reason.as_deref()), (SdkCode::NotFound, Some("unknown_method")), "{unknown:?}");
            assert_eq!((l.code, l.reason.as_deref()), (SdkCode::PermissionDenied, Some("local_only")), "{local_only:?}");
            // an app may not send mmux.call itself (only remote.call stamps the role)
            let raw = f.app_call("atlas", APP, "caller", "bus.request", json!({"to": "omarchy", "topic": "mmux.call", "data": {"method": "agents.list", "role": "host"}})).await.unwrap_err();
            assert_eq!(raw.code, ErrorCode::InvalidParams, "{raw:?}");
            // a daemon without the mmux.call sink: OldDaemon
            let om = f.daemon("omarchy").clone();
            om.bus.set_sinks(remotecall::SINK_SOURCE, vec![]);
            let a = app.clone();
            let old = blocking(move || a.machine("omarchy").status().unwrap_err()).await;
            assert!(matches!(&old, RemoteError::OldDaemon { node, .. } if node == "omarchy"), "{old:?}");
            remotecall::serve(&om);

            // ---- a stream: follow host's log on omarchy from atlas
            let a = app.clone();
            let mut follow = blocking(move || a.machine("omarchy").logs_follow("host", 0).expect("logs_follow")).await;
            follow.set_read_timeout(Some(T)).unwrap();
            for i in 1..=5 {
                f.request_as("omarchy", APP, "host", "omarchy", &format!("echo.n{i}"), json!(i)).await.expect("echo on omarchy");
            }
            let (follow, got) = blocking(move || {
                let mut got: Vec<String> = Vec::new();
                let mut last_seq = 0;
                while got.len() < 5 {
                    let Some(l) = follow.next() else { break };
                    let seq = l["seq"].as_u64().unwrap();
                    assert!(seq > last_seq, "log seqs increase: {seq} after {last_seq}");
                    last_seq = seq;
                    if let Some(t) = l["text"].as_str().filter(|t| t.starts_with("request echo.n")) {
                        got.push(t.to_owned());
                    }
                }
                (follow, got)
            })
            .await;
            assert_eq!(got, (1..=5).map(|i| format!("request echo.n{i}")).collect::<Vec<_>>(), "omarchy's lines arrive at atlas in order");
            assert_eq!(remotecall::served_subscriptions(&om), 1);
            // the caller stops: the subscription on omarchy goes, and atlas's socket
            follow.close();
            let atlas = f.daemon("atlas").clone();
            assert!(wait_for(T, || remotecall::served_subscriptions(&om) == 0 && remotecall::local_streams(&atlas) == 0).await, "closed by the caller: omarchy {} atlas {}", remotecall::served_subscriptions(&om), remotecall::local_streams(&atlas));
            // the other side stops: host on omarchy stops → EOF at atlas
            let a = app.clone();
            let mut follow = blocking(move || a.machine("omarchy").logs_follow("host", 0).expect("logs_follow")).await;
            follow.set_read_timeout(Some(T)).unwrap();
            f.client("omarchy").await.unwrap().call::<fm::AppStop>(&AppTargetParams { app: APP.into(), role: Some("host".into()) }).await.unwrap().expect("app.stop");
            let t0 = Instant::now();
            let (n, eof) = blocking(move || {
                let mut n = 0;
                for _ in follow.by_ref() {
                    n += 1;
                }
                (n, t0.elapsed())
            })
            .await;
            assert!(eof < T, "EOF after the instance stopped ({eof:?}, {n} lines)");
            assert!(wait_for(T, || remotecall::served_subscriptions(&om) == 0 && remotecall::local_streams(&atlas) == 0).await, "ended on both sides");
            let st = f.status("omarchy", Some(APP)).await.unwrap();
            assert!(st.iter().any(|i| i.role == "host" && i.state == InstanceState::Stopped), "{st:?}");
            app.stop();
        })
    }))
    .await;
}

/// machines("*") with devbox-7's hub down: devbox-7 unreachable, every other node answers, all
/// within the per-node timeout; a node is never dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fan_out_reports_the_unreachable_node() {
    with_fleet(Box::new(|f| {
        Box::pin(async move {
            // agents.read on every roster node
            let nodes: Vec<String> = f.nodes();
            set_consent(&f, |c| {
                for n in &nodes {
                    c.grants.entry(n.clone()).or_default().insert(Grant::AgentsRead);
                }
            })
            .await;
            let sock = caller(&f);
            let app = blocking(move || App::connect(&sock).expect("sdk connect")).await;
            let a = app.clone();
            let all = blocking(move || {
                let ms = a.machines(Selector::All).expect("machines");
                let end = Instant::now() + T;
                loop {
                    let rs = ms.clone().with_timeout(Duration::from_secs(5)).agents_list(None);
                    if rs.iter().all(|r| r.ok()) || Instant::now() > end {
                        return rs;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
            .await;
            let names: Vec<&str> = all.iter().map(|r| r.node.as_str()).collect();
            assert_eq!(names, ["atlas", "beads-hub", "devbox-7", "mac", "omarchy"], "every roster node");
            assert!(all.iter().all(|r| r.ok()), "all answer while up: {:?}", all.iter().map(|r| r.to_json()).collect::<Vec<_>>());

            // devbox-7 loses its hub (its link to the devboxes hub is cut and refused)
            f.block_link("devbox-7", "devboxes");
            let per_node = Duration::from_secs(3);
            let fan = |app: App| async move {
                blocking(move || {
                    let t0 = Instant::now();
                    let rs = app.machines("*").expect("machines").with_timeout(per_node).agents_list(None);
                    (rs, t0.elapsed())
                })
                .await
            };
            let check = |rs: &[mmux_app_sdk::NodeResult], took: Duration, down: &[&str]| {
                assert!(took < per_node + Duration::from_secs(3), "within the per-node timeout: {took:?}");
                assert_eq!(rs.len(), 5, "no node dropped");
                let by: Vec<(String, bool, String)> = rs.iter().map(|r| (r.node.clone(), r.ok(), r.error().map(|e| e.kind().to_owned()).unwrap_or_default())).collect();
                for (node, ok, kind) in &by {
                    if down.contains(&node.as_str()) {
                        assert!(!ok && kind == "unreachable", "{node} is unreachable: {by:?}");
                    } else {
                        assert!(ok, "{node} still answers: {by:?}");
                    }
                }
            };
            let (rs, took) = fan(app.clone()).await;
            check(&rs, took, &["devbox-7"]);
            // the hub itself goes down: its own machine (beads-hub, on that fabric only) goes with it
            f.hub("devboxes").expect("devboxes hub").stop().await;
            let (rs, took) = fan(app.clone()).await;
            check(&rs, took, &["devbox-7", "beads-hub"]);
            // one machine (not a fan-out): the same typed error
            let a = app.clone();
            let e = blocking(move || a.machine("devbox-7").with_timeout(Duration::from_secs(2)).agents_list(None).unwrap_err()).await;
            assert!(matches!(e, RemoteError::Unreachable { .. }), "{e:?}");
            assert_eq!(e.to_app_error().reason.as_deref(), Some("unreachable"));
            app.stop();
        })
    }))
    .await;
}
