//! Live app settings (`mmux apps config`, docs/apps.md "Settings") across a fake fleet: values
//! live in the signed placement (`AppPlacement.config` / `config_on`), each mmuxd computes its
//! instances' values and restarts only those whose values change; a job takes them at its next
//! run; a bad key or value changes nothing; the values survive a controller and a daemon restart.
//!
//! cargo test -p mmux-fakefleet --test app_config

use std::{collections::BTreeMap, time::Duration};

use mmux_fakefleet::{FakeFleet, FleetSpec, MachineSpec, T};
use mmux_fleet::config::Edit;
use mmux_fleetctl::CtlError;
use serde_json::{json, Value};

const APP: &str = r#"name = "cfgapp"
version = "0.1.0"

[roles.show]
place = { every = true, where = ["label:cfg"] }
service = { exec = ["sh", "show.sh"] }

[roles.tick]
place = { every = true, where = ["label:cfg"] }
schedule = { cron = "0 3 * * *", tz = "UTC" }
run = { exec = ["sh", "tick.sh"] }

[config]
greeting = { type = "string", default = "hello", description = "What it says" }
workers = { type = "int", default = 2, min = 1, max = 8, per_machine = true }
mode = { type = "string", default = "fast", enum = ["fast", "safe"] }
"#;

const SHOW: &str = "echo \"cfg greeting=$MMUX_CONFIG_GREETING workers=$MMUX_CONFIG_WORKERS mode=$MMUX_CONFIG_MODE\"\nexec sleep 600\n";
const TICK: &str = "echo \"tick workers=$MMUX_CONFIG_WORKERS\"\n";
const NODES: [&str; 3] = ["atlas", "forge", "gamma"];

fn app_dir() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("mmlive").tempdir_in("/tmp").unwrap();
    std::fs::write(d.path().join("app.toml"), APP).unwrap();
    std::fs::write(d.path().join("show.sh"), SHOW).unwrap();
    std::fs::write(d.path().join("tick.sh"), TICK).unwrap();
    d
}

fn line(greeting: &str, workers: u32, mode: &str) -> String { format!("cfg greeting={greeting} workers={workers} mode={mode}") }

fn set(on: Option<&str>, kv: &[(&str, &str)]) -> Edit { Edit { on: on.map(str::to_owned), set: kv.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(), unset: Vec::new() } }
fn unset(on: Option<&str>, keys: &[&str]) -> Edit { Edit { on: on.map(str::to_owned), set: Vec::new(), unset: keys.iter().map(|k| (*k).to_owned()).collect() } }

async fn pid(f: &FakeFleet, node: &str) -> Option<u32> { f.status(node, Some("cfgapp")).await.ok()?.into_iter().find(|i| i.role == "show").and_then(|i| i.pid) }

async fn pids(f: &FakeFleet) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for n in NODES {
        out.insert(n.to_owned(), pid(f, n).await.unwrap_or_else(|| panic!("no show pid on {n}")));
    }
    out
}

/// Until the newest `show` process on `node` (a pid other than `not`) printed `want`; its pid.
async fn wait_line(f: &FakeFleet, node: &str, not: Option<u32>, want: &str) -> u32 {
    let end = tokio::time::Instant::now() + T;
    loop {
        let p = pid(f, node).await;
        let lines = f.out_lines(node, "cfgapp", "show").await;
        if let Some(p) = p.filter(|p| Some(*p) != not) {
            if lines.last().is_some_and(|l| l == want) {
                return p;
            }
        }
        assert!(tokio::time::Instant::now() < end, "{node}: want {want:?} from a pid other than {not:?}; pid {p:?}, lines {lines:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// `node` holds placement ≥ `v` and has reconciled it (a reconcile pass after the doc arrived).
async fn settled(f: &FakeFleet, node: &str, v: u64) {
    let d = f.daemon(node).clone();
    let end = tokio::time::Instant::now() + T;
    while d.apps.fleetdocs.placement().map_or(0, |p| p.0) < v {
        assert!(tokio::time::Instant::now() < end, "{node} never got placement v{v}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    d.apps.reconcile_now(&d).await; // serialized with the one the doc started: after it, nothing is pending
}

/// `app.hello`'s `config` as the instance on `node` gets it. A loaded machine can be between a reconcile's
/// socket drop and rebind for a moment: retried until the cap, the last error in the panic.
async fn hello(f: &FakeFleet, node: &str, role: &str) -> Value {
    let end = tokio::time::Instant::now() + T;
    loop {
        match f.app_call(node, "cfgapp", role, "app.hello", json!({})).await {
            Ok(v) => return v["config"].clone(),
            Err(e) if tokio::time::Instant::now() >= end => panic!("app.hello as cfgapp/{role} on {node}: {e:?}"),
            Err(e) => eprintln!("app.hello as cfgapp/{role} on {node}: {e:?}; again"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_settings_restart_only_what_changes_and_survive_restarts() {
    let machines = NODES.iter().map(|n| MachineSpec::labels(n, &["cfg"])).collect();
    let mut f = FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("start");
    f.ctl().set_wait_running(T);
    let dir = app_dir();
    f.install(dir.path()).await.expect("install");
    f.wait_running("cfgapp", T).await.expect("running");
    let mut p = BTreeMap::new();
    for n in NODES {
        p.insert(n.to_owned(), wait_line(&f, n, None, &line("hello", 2, "fast")).await);
    }
    assert_eq!(hello(&f, "atlas", "show").await, json!({"greeting": "hello", "workers": 2, "mode": "fast"}));

    // app-wide: every instance restarts with it (env and hello)
    let ctl = f.ctl();
    let c = ctl.set_app_config("cfgapp", &set(None, &[("greeting", "hi there")])).await.expect("set greeting");
    assert!(c.changed && c.version > 0, "{c:?}");
    assert_eq!(c.applies.keys().cloned().collect::<Vec<_>>(), NODES.to_vec(), "{c:?}");
    assert_eq!(c.applies["forge"], vec!["greeting hello → hi there".to_owned()]);
    for n in NODES {
        let new = wait_line(&f, n, Some(p[n]), &line("hi there", 2, "fast")).await;
        p.insert(n.to_owned(), new);
    }
    assert_eq!(hello(&f, "gamma", "show").await["greeting"], json!("hi there"));
    let sup: Vec<String> = f.logs("atlas", "cfgapp", "show").await.unwrap().lines.into_iter().filter(|l| l.stream == mmux_proto::fleet::LogStream::Sup).map(|l| l.text).collect();
    assert!(sup.iter().any(|l| l == "settings changed: greeting hello → hi there; restarting"), "{sup:?}");

    // per machine: only forge restarts; atlas and gamma keep their process
    let c = ctl.set_app_config("cfgapp", &set(Some("forge"), &[("workers", "6")])).await.expect("set workers on forge");
    assert_eq!(c.applies.keys().cloned().collect::<Vec<_>>(), vec!["forge".to_owned()], "{c:?}");
    let forge = wait_line(&f, "forge", Some(p["forge"]), &line("hi there", 6, "fast")).await;
    for n in ["atlas", "gamma"] {
        settled(&f, n, c.version).await;
        assert_eq!(pid(&f, n).await, Some(p[n]), "{n} restarted for a value of forge's");
        assert_eq!(f.out_lines(n, "cfgapp", "show").await.last().map(String::as_str), Some(line("hi there", 2, "fast").as_str()));
    }
    p.insert("forge".into(), forge);
    let v = ctl.app_config("cfgapp").unwrap();
    let w = v.fields.iter().find(|x| x.key == "workers").unwrap();
    assert_eq!((w.on.get("forge"), w.effective.get("forge"), w.effective.get("atlas")), (Some(&json!(6)), Some(&json!(6)), Some(&json!(2))));
    assert!(w.per_machine);

    // the job is not restarted: its next run has the values (hello too)
    let run = ctl.run_job("cfgapp", "tick", "forge").await.expect("apps run");
    assert_eq!(run.outcome, "started", "{run:?}");
    let end = tokio::time::Instant::now() + T;
    while !f.out_lines("forge", "cfgapp", "tick").await.iter().any(|l| l == "tick workers=6") {
        assert!(tokio::time::Instant::now() < end, "forge's job run: {:?}", f.out_lines("forge", "cfgapp", "tick").await);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(hello(&f, "forge", "tick").await["workers"], json!(6));
    assert_eq!(hello(&f, "atlas", "tick").await["workers"], json!(2));

    // refused, nothing changed: an unknown key, a bad type, out of range, not in the enum, an unknown machine
    let before = f.placement().0;
    for (e, want) in [
        (set(None, &[("nope", "1")]), "has no config `nope`"),
        (set(None, &[("workers", "many")]), "`workers` is an int"),
        (set(Some("atlas"), &[("workers", "99")]), "above max"),
        (set(None, &[("mode", "turbo")]), "not one of"),
        (set(None, &[("greeting", "ok"), ("workers", "0")]), "below min"),
        (set(Some("nowhere"), &[("workers", "3")]), "nowhere is not enrolled"),
    ] {
        match ctl.set_app_config("cfgapp", &e).await {
            Err(err @ CtlError::Invalid(_)) => {
                assert_eq!(err.exit_code(), 2, "{e:?}");
                assert!(err.to_string().contains(want), "{e:?}: {err}");
            }
            other => panic!("{e:?}: want Invalid, got {other:?}"),
        }
    }
    assert_eq!(f.placement().0, before, "a refused change signs nothing");
    assert_eq!(f.placement().1.apps["cfgapp"].config, BTreeMap::from([("greeting".to_owned(), json!("hi there"))]), "all or nothing: greeting=ok was not kept");
    let same = ctl.set_app_config("cfgapp", &set(None, &[("greeting", "hi there")])).await.unwrap();
    assert!(!same.changed && same.applies.is_empty() && f.placement().0 == before, "{same:?}");

    // unset: forge back to the app-wide value, then everyone back to the default
    let c = ctl.set_app_config("cfgapp", &unset(Some("forge"), &["workers"])).await.unwrap();
    assert_eq!(c.applies.keys().cloned().collect::<Vec<_>>(), vec!["forge".to_owned()]);
    let forge = wait_line(&f, "forge", Some(p["forge"]), &line("hi there", 2, "fast")).await;
    p.insert("forge".into(), forge);
    ctl.set_app_config("cfgapp", &unset(None, &["greeting"])).await.unwrap();
    for n in NODES {
        let new = wait_line(&f, n, Some(p[n]), &line("hello", 2, "fast")).await;
        p.insert(n.to_owned(), new);
    }
    assert!(f.placement().1.apps["cfgapp"].config.is_empty() && f.placement().1.apps["cfgapp"].config_on.is_empty());

    // persisted: a controller restart keeps them, a re-install keeps them, a daemon restart applies them from its own copy
    ctl.set_app_config("cfgapp", &set(None, &[("mode", "safe")])).await.unwrap();
    let c = ctl.set_app_config("cfgapp", &set(Some("gamma"), &[("workers", "3")])).await.unwrap();
    for n in NODES {
        settled(&f, n, c.version).await;
    }
    drop(ctl);
    f.mac_down().await;
    f.mac_up().await.expect("mac up");
    let ctl = f.ctl();
    let v = ctl.app_config("cfgapp").unwrap();
    let get = |k: &str| v.fields.iter().find(|x| x.key == k).unwrap().clone();
    assert_eq!((get("mode").app, get("workers").on.get("gamma").cloned()), (Some(json!("safe")), Some(json!(3))));
    f.install(dir.path()).await.expect("re-install");
    assert_eq!(f.placement().1.apps["cfgapp"].config_on["gamma"]["workers"], json!(3), "a re-install keeps the settings");
    let before = pids(&f).await;
    f.restart_node("gamma").await.expect("restart gamma");
    let new = wait_line(&f, "gamma", Some(before["gamma"]), &line("hello", 3, "safe")).await;
    assert_ne!(new, before["gamma"]);
    assert_eq!(hello(&f, "gamma", "show").await, json!({"greeting": "hello", "workers": 3, "mode": "safe"}));
    f.shutdown().await;
}
