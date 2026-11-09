//! f43 (from f39): install-time config overrides. `Controller::stage_with`
//! (`mmux apps install --set k=v`) writes the values into the staged
//! app.toml's `[config]` defaults: they are part of the bundle and reach the
//! service as `MMUX_CONFIG_<NAME>` (§7.1). Unknown keys, wrong types and
//! out-of-range values are `Invalid` (exit 2) and nothing is staged.
//!
//! cargo test -p mmux-fakefleet --test install_set

use std::time::Duration;

use mmux_fakefleet::{FakeFleet, FleetSpec, MachineSpec, T};
use mmux_fleetctl::{Approval, CtlError};

const APP: &str = r#"name = "cfgshow"
version = "0.1.0"

[roles.show]
place = { count = 1, where = ["node:atlas"] }
service = { exec = ["sh", "show.sh"] }

[config]
greeting = { type = "string", default = "hello" }
workers = { type = "int", default = 2, min = 1, max = 8 }
loud = { type = "bool", default = false }
"#;

const SHOW: &str = "echo \"cfg greeting=$MMUX_CONFIG_GREETING workers=$MMUX_CONFIG_WORKERS loud=$MMUX_CONFIG_LOUD\"\nexec sleep 600\n";

fn app_dir() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("mmcfg").tempdir_in("/tmp").unwrap();
    std::fs::write(d.path().join("app.toml"), APP).unwrap();
    std::fs::write(d.path().join("show.sh"), SHOW).unwrap();
    d
}

fn sets(v: &[(&str, &str)]) -> Vec<(String, String)> { v.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect() }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_values_reach_the_service_and_bad_ones_are_refused() {
    let f = FakeFleet::start(FleetSpec { machines: vec![MachineSpec::new("atlas")], network: None, mac: true }).await.expect("start");
    let ctl = f.ctl();
    ctl.set_wait_running(T);
    let dir = app_dir();
    let src = dir.path().to_string_lossy().into_owned();

    // refused: unknown key, wrong type, outside min/max; nothing staged
    for (bad, want) in [
        (sets(&[("nope", "1")]), "has no config `nope`"),
        (sets(&[("workers", "many")]), "`workers` is an int"),
        (sets(&[("loud", "yes")]), "`loud` is a bool"),
        (sets(&[("workers", "99")]), "--set:"),
    ] {
        match ctl.stage_with(&src, &bad).await {
            Err(e @ CtlError::Invalid(_)) => {
                assert_eq!(e.exit_code(), 2, "{bad:?}");
                assert!(e.to_string().contains(want), "{bad:?}: {e}");
            }
            other => panic!("{bad:?}: want Invalid, got {other:?}"),
        }
    }

    // accepted: the staged bundle carries the values; the user's dir is untouched
    let staged = ctl.stage_with(&src, &sets(&[("greeting", "hi there"), ("workers", "5"), ("loud", "true")])).await.expect("stage --set");
    assert_eq!(std::fs::read_to_string(dir.path().join("app.toml")).unwrap(), APP, "the source app.toml is never edited");
    assert_eq!(staged.manifest.config["workers"].default, Some(serde_json::json!(5)));
    let plain = ctl.stage(&src).await.expect("stage");
    assert_ne!(plain.tree, staged.tree, "the overrides are part of the bundle (tree sha)");
    let staged = ctl.stage_with(&src, &sets(&[("greeting", "hi there"), ("workers", "5"), ("loud", "true")])).await.expect("stage --set again");
    let plan = ctl.plan(&staged).await.expect("plan");
    let report = ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.expect("apply");
    assert!(report.nodes.values().all(|o| o.ok), "{report:?}");
    f.wait_running("cfgshow", T).await.expect("running");

    let want = "cfg greeting=hi there workers=5 loud=true";
    let end = tokio::time::Instant::now() + T;
    let lines = loop {
        let l = f.out_lines("atlas", "cfgshow", "show").await;
        if l.iter().any(|x| x == want) || tokio::time::Instant::now() > end {
            break l;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(lines.iter().any(|x| x == want), "service saw {lines:?}");
    f.shutdown().await;
}
