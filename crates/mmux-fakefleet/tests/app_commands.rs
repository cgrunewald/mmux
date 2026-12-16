//! f63 apps run and register commands (harness/apps/CONTRACTS.md §19.3, §19.4, §18) on the fake
//! fleet. The UI is a stand-in: a plain client of the Mac's daemon that `bus.listen`s for
//! `mmux.ui.commands.run`, records each run and answers `mmux.ui.commands.done` (the real one is
//! mmux-ffi `app_commands.rs`, tested there with the model). Every check under test runs on the
//! TARGET (the Mac's daemon) from the signed Policy's `Consent.grants[mac]`.
//!
//! ```text
//!  uc/m on mac ── ui.commands.run (local app socket) ─────────────┐
//!  uc/w on devbox-7 ── app.commands() = machine("mac") ── remote.call ── mmux.call ──► mac's mmuxd
//!                                                       grant / allowlist / forbidden ─┤ refused: the UI sees nothing
//!                                                       run ─► fake UI (bus.listen) ─► done ─► {ok, results}
//!  [[commands]] ping ─► declared(manifest) = uc.ping (role w, echo.ping) ─► app.ui.request from the Mac ─► reply
//!  ctl.remove(uc) ─► no manifest, no commands
//! ```
//!
//! cargo nextest run -p mmux-fakefleet --test app_commands

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use mmux_app_sdk::{App, ErrorCode as SdkCode, RemoteError};
use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_fleet::{
    commands::{self as fc, UiDone, UiResult, UiRun},
    Grant,
};
use mmux_fleetctl::docs::DocUpdate;
use mmux_proto::{
    fleet::{m as fm, AppUiRequestParams},
    methods::m,
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams},
    value::{from_value, to_value},
};
use serde_json::json;

const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
const APP: &str = "uc";

/// m on the Mac (local calls), w on devbox-7 (§18 remote calls); grant ui.commands; one
/// registered command `uc.ping` → role w, topic echo.ping.
const APP_TOML: &str = r#"name = "uc"
version = "0.1.0"

[roles.m]
place = { count = 1, where = ["node:mac"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]
grants = ["ui.commands"]

[roles.w]
place = { count = 1, where = ["node:devbox-7"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]

[[commands]]
name = "ping"
title = "Ping the worker"
role = "w"
topic = "echo.ping"
args = [{ name = "n", type = "int", required = false }]

[talk]
"mac -> w" = ["topic:echo.*"]
"#;

fn alive(pid: u32) -> bool { std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) }

fn pgrep(pat: &str) -> String {
    let out = std::process::Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

type Body = Box<dyn FnOnce(Arc<FakeFleet>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// mac + devbox-7, uc installed (running + serving), `body`; then nothing may be left running.
async fn with_fleet(body: Body) {
    let src = tempfile::Builder::new().prefix("ucs").tempdir_in("/tmp").unwrap();
    std::fs::write(src.path().join("app.toml"), APP_TOML).unwrap();
    let dir = stage(src.path(), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    let f = Arc::new(FakeFleet::start(FleetSpec { machines: vec![MachineSpec::labels("devbox-7", &["devbox"])], network: None, mac: true }).await.expect("fleet start"));
    let root = f.root_dir();
    let task = tokio::spawn({
        let f = f.clone();
        let dir = dir.path().to_owned();
        async move {
            f.install(&dir).await.expect("install");
            f.wait_running(APP, Duration::from_secs(45)).await.expect("running");
            for (node, role) in [("mac", "m"), ("devbox-7", "w")] {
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

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

/// The Rust SDK as instance uc/`role` on `node`.
async fn sdk(f: &FakeFleet, node: &str, role: &str) -> App {
    let sock = f.daemon(node).apps.socket_path(APP, role);
    blocking(move || App::connect(&sock).expect("sdk connect")).await
}

/// The stand-in UI on the Mac's daemon.
struct FakeUi {
    runs: Arc<Mutex<Vec<UiRun>>>,
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeUi {
    async fn attach(f: &FakeFleet) -> FakeUi {
        let mut c = f.client("mac").await.expect("client");
        c.call::<m::BusListen>(&BusListenParams { patterns: vec![fc::RUN_TOPIC.to_owned()] }).await.expect("bus.listen").expect("bus.listen");
        let (runs, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (r, s) = (runs.clone(), stop.clone());
        let task = tokio::spawn(async move {
            while !s.load(Ordering::SeqCst) {
                c.wait_until(Duration::from_millis(100), |c| !c.events.is_empty()).await;
                let evs: Vec<_> = c.events.drain(..).collect();
                for e in evs.into_iter().filter(|e| e.topic == "bus.inbound") {
                    let Ok(msg) = from_value::<BusMsg>(&e.data) else { continue };
                    if msg.topic != fc::RUN_TOPIC {
                        continue;
                    }
                    // only the daemon's own run: never relayed, never an app's message
                    assert_eq!((msg.hops, msg.app.as_str(), msg.from.as_str()), (0, "", "mac"), "a run the UI must not trust: {msg:?}");
                    let run: UiRun = from_value(&msg.data).expect("UiRun");
                    let done = UiDone { id: run.id.clone(), ok: true, results: run.commands.iter().map(|c| UiResult { command: c.clone(), ok: true, error: None }).collect(), refused: None };
                    r.lock().unwrap().push(run);
                    let p = BusPublishParams { topic: fc::DONE_TOPIC.to_owned(), kind: BusKind::Request, to: Some("mac".to_owned()), data: to_value(&done).unwrap(), timeout_ms: 5_000, ..Default::default() };
                    c.call::<m::BusPublish>(&p).await.expect("done").expect("done accepted");
                }
            }
        });
        FakeUi { runs, stop, task }
    }

    fn runs(&self) -> Vec<UiRun> { self.runs.lock().unwrap().clone() }

    async fn detach(self) {
        self.stop.store(true, Ordering::SeqCst);
        self.task.await.expect("fake UI task");
    }
}

/// Replace uc's grants on the Mac (a new signed Policy version pushed everywhere), then wait until
/// the Mac's daemon holds it.
async fn mac_grants(f: &FakeFleet, grants: &[Grant]) {
    let ctl = f.ctl();
    let mut consent = ctl.policy().expect("policy").1.consent;
    let c = consent.get_mut(APP).expect("uc consent");
    c.grants.insert("mac".to_owned(), grants.iter().cloned().collect());
    c.revoked.clear();
    let want = c.clone();
    let r = ctl.update_docs(DocUpdate { consent: Some(consent), ..Default::default() }).await.expect("update docs");
    assert!(r.nodes.values().all(|n| n.error.is_none()), "{r:?}");
    f.sync_relay();
    let d = f.daemon("mac").clone();
    assert!(wait_for(T, || d.apps.fleetdocs.policy().is_some_and(|(_, p)| p.consent.get(APP) == Some(&want))).await, "the Mac never got the new consent");
}

fn denied(e: &RemoteError) -> (SdkCode, Option<String>) {
    let a = e.to_app_error();
    (a.code, a.reason)
}

/// Target-side checks: grant, allowlist, forbidden, local and §18 remote; no UI → no_ui.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ui_commands_are_checked_on_the_ui_node() {
    with_fleet(Box::new(|f| {
        Box::pin(async move {
            // the consent plan put ui.commands on the UI node (the control node), not only where the roles run
            let grants = f.ctl().policy().unwrap().1.consent[APP].grants.clone();
            assert!(grants["mac"].contains(&Grant::UiCommands), "ui.commands on mac: {grants:?}");
            let local = sdk(&f, "mac", "m").await;
            let remote = sdk(&f, "devbox-7", "w").await;
            assert_eq!((local.node(), remote.node()), ("mac", "devbox-7"));

            // ---- no UI on the Mac
            let l = local.clone();
            let e = blocking(move || l.commands().run(&["zoom"]).unwrap_err()).await;
            assert_eq!(denied(&e), (SdkCode::NotFound, Some(fc::NO_UI.to_owned())), "{e:?}");

            let ui = FakeUi::attach(&f).await;
            // ---- local (uc/m on mac) and remote (uc/w on devbox-7 → mac, §18), with the grant
            let l = local.clone();
            let r = blocking(move || l.commands().run_with(&["split right; focus left"], json!({"pane": "1"})).expect("local run")).await;
            assert!(r.ok && r.node == "mac" && r.results.len() == 1 && r.results[0].ok, "{r:?}");
            let rm = remote.clone();
            let r = blocking(move || rm.commands().run(&["zoom", "focus right"]).expect("remote run")).await;
            assert!(r.ok && r.results.len() == 2, "{r:?}");
            let runs = ui.runs();
            assert_eq!(runs.len(), 2, "{runs:?}");
            assert_eq!((runs[0].app.as_str(), runs[0].role.as_str(), runs[0].node.as_str()), ("uc", "m", "mac"));
            assert_eq!(runs[0].commands, ["split right; focus left"]);
            assert_eq!(runs[0].context, json!({"pane": "1"}));
            assert_eq!((runs[1].role.as_str(), runs[1].node.as_str()), ("w", "devbox-7"), "the remote caller is named");

            // ---- forbidden even with the grant (and even when allowlisted): refused on the Mac
            for bad in ["install-cli", "exec-and-forget 'touch /tmp/x'", "apps consent approve uc", "press enter", "zoom; send-keys rm", "split right --cmd sh", "other.cmd", "palette"] {
                for (who, app) in [("local", local.clone()), ("remote", remote.clone())] {
                    let e = blocking(move || app.commands().run(&[bad]).unwrap_err()).await;
                    assert_eq!(denied(&e), (SdkCode::PermissionDenied, Some("denied".to_owned())), "{who} {bad}: {e:?}");
                }
            }
            assert_eq!(ui.runs().len(), 2, "the UI never saw a refused run");

            // ---- allowlist: only split and focus
            mac_grants(&f, &[Grant::UiCommands, Grant::UiCommand("split".into()), Grant::UiCommand("focus".into())]).await;
            let rm = remote.clone();
            let ok = blocking(move || rm.commands().run(&["split right; focus left"])).await;
            assert!(ok.as_ref().is_ok_and(|r| r.ok), "{ok:?}");
            for app in [local.clone(), remote.clone()] {
                let e = blocking(move || app.commands().run(&["split down; zoom"]).unwrap_err()).await;
                assert_eq!(denied(&e), (SdkCode::PermissionDenied, Some("denied".to_owned())), "{e:?}");
                assert!(e.to_string().contains("`zoom` is not in uc's ui.commands allowlist"), "{e}");
            }
            let e = blocking({
                let app = remote.clone();
                move || app.commands().run(&["install-cli"]).unwrap_err()
            })
            .await;
            assert_eq!(denied(&e).0, SdkCode::PermissionDenied, "{e:?}");
            assert_eq!(ui.runs().len(), 3);

            // ---- no grant on the Mac: denied there (locally grant_missing, remotely grant_missing_on_target)
            mac_grants(&f, &[]).await;
            let l = local.clone();
            let e = blocking(move || l.commands().run(&["split right"]).unwrap_err()).await;
            assert_eq!(denied(&e), (SdkCode::PermissionDenied, Some("grant_missing".to_owned())), "{e:?}");
            let rm = remote.clone();
            let e = blocking(move || rm.commands().run(&["split right"]).unwrap_err()).await;
            assert!(matches!(&e, RemoteError::GrantMissingOnTarget { node, .. } if node == "mac"), "{e:?}");
            assert_eq!(ui.runs().len(), 3, "the UI never saw a run without the grant");
            ui.detach().await;
        })
    }))
    .await;
}

/// `[[commands]]` → `uc.ping` (role w, topic echo.ping, typed args); running it the way the UI's
/// Handler::Bus does (app.ui.request from the Mac) reaches w; `apps rm` drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_commands_register_run_and_go_with_the_app() {
    with_fleet(Box::new(|f| {
        Box::pin(async move {
            let ms = f.ctl().apps();
            let cmds = fc::declared(&ms[APP]);
            assert_eq!(cmds.len(), 1, "{cmds:?}");
            let c = &cmds[0];
            assert_eq!((c.name.as_str(), c.role.as_str(), c.topic.as_str(), c.title.as_str()), ("uc.ping", "w", "echo.ping", "Ping the worker"));
            assert_eq!((c.args[0].name.as_str(), c.args[0].kind.as_str(), c.args[0].required), ("n", "int", false));
            // the UI's run: app.ui.request on the Mac's daemon, as uc, {args, argv, context}
            let mut client = f.client("mac").await.unwrap();
            let p = AppUiRequestParams { app: APP.into(), role: c.role.clone(), topic: c.topic.clone(), data: to_value(&json!({"args": {"n": 3}, "argv": ["3"], "context": {}})).unwrap(), timeout_ms: 10_000, key: String::new() };
            let reply = client.call::<fm::AppUiRequest>(&p).await.expect("app.ui.request").expect("reply");
            let v: serde_json::Value = from_value(&reply.reply).unwrap();
            assert_eq!((v["node"].as_str(), v["role"].as_str()), (Some("devbox-7"), Some("w")), "the worker answered: {v}");
            assert_eq!(v["data"]["args"]["n"], 3, "{v}");
            // GH #15: the reply can arrive before the worker's stdout line is pumped into its log: wait for it (cap T)
            let end = tokio::time::Instant::now() + T;
            while !f.out_lines("devbox-7", APP, "w").await.iter().any(|l| l.contains("request echo.ping")) {
                assert!(tokio::time::Instant::now() < end, "w ran it");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // apps rm: no manifest, no commands
            f.ctl().remove(APP).await.expect("rm");
            assert!(!f.ctl().apps().contains_key(APP), "uc still registered after rm");
            let gone: Vec<_> = f.ctl().apps().values().flat_map(fc::declared).collect();
            assert!(gone.iter().all(|c| !c.name.starts_with("uc.")), "{gone:?}");
        })
    }))
    .await;
}
