//! Run the gallery against disposable daemons on loopback. A private JSON-lines
//! interface on stdin/stdout lets integration tests drive AppUiRequest as Mac.
use anyhow::{anyhow, Result};
use mmux_fakefleet::{FakeFleet, FleetSpec, MachineSpec};
use mmux_proto::{
    fleet::{m as fm, AppUiRequestParams},
    value::{from_value, to_value},
};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead},
    path::Path,
    time::Duration,
};

async fn call(f: &FakeFleet, q: Value) -> Result<Value> {
    let app = q["app"].as_str().ok_or_else(|| anyhow!("missing app"))?;
    let role = match app {
        "pinboard" => "board",
        "sonar" => "station",
        "parcel" => "index",
        _ => anyhow::bail!("unknown example"),
    };
    let mut c = f.client("mac").await?;
    if app == "parcel" && q["topic"] == "blob" {
        use mmux_proto::value::Value as Wire;
        let data = to_value(
            &json!({"app":"parcel","id":q["data"]["id"],"offset":q["data"]["offset"],"len":65536}),
        )?;
        let result = c
            .call_raw("blobs.read", data)
            .await?
            .map_err(|e| anyhow!("{e:?}"))?;
        if let Wire::Map(fields) = result {
            for (k, v) in fields {
                if let (Some("bytes"), Wire::Binary(bytes)) = (k.as_str(), v) {
                    return Ok(json!(bytes));
                }
            }
        }
        anyhow::bail!("missing blob bytes");
    }
    let params = AppUiRequestParams {
        app: app.into(),
        role: role.into(),
        topic: q["topic"].as_str().unwrap_or_default().into(),
        data: to_value(&q["data"])?,
        timeout_ms: 8000,
        key: String::new(),
    };
    let result = c
        .call::<fm::AppUiRequest>(&params)
        .await?
        .map_err(|e| anyhow!("{e:?}"))?;
    Ok(from_value(&result.reply)?)
}

async fn run(f: &FakeFleet) -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/apps");
    for name in ["pinboard", "sonar", "parcel"] {
        let r = f.install(&dir.join(name)).await?;
        anyhow::ensure!(r.nodes.values().all(|o| o.ok), "{r:?}");
        f.wait_running(name, Duration::from_secs(45)).await?;
    }
    let mut paths = serde_json::Map::new();
    for node in f.nodes() {
        let apps = &f.daemon(&node).apps;
        let pen = apps.instance_state_dir("pinboard");
        let outbox = apps.instance_state_dir("parcel").join("outbox");
        paths.insert(node, json!({"pen":pen,"outbox":outbox}));
    }
    println!("{}", json!({"ready":paths}));
    for l in io::stdin().lock().lines() {
        let q: Value = serde_json::from_str(&l?)?;
        if q["stop"] == true {
            break;
        }
        let reply = match call(f, q).await {
            Ok(v) => json!({"reply":v}),
            Err(e) => json!({"error":e.to_string()}),
        };
        println!("{reply}");
    }
    Ok(())
}
#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let spec = FleetSpec {
        mac: true,
        network: Some(include_str!("../tests/fixtures/design-network.toml").into()),
        machines: vec![
            MachineSpec::labels("omarchy", &[]),
            MachineSpec::labels("atlas", &[]),
            MachineSpec::labels("beads-hub", &["always-on"]),
            MachineSpec::labels("devbox-7", &["devbox"]),
        ],
    };
    let f = FakeFleet::start(spec).await?;
    let r = run(&f).await;
    f.shutdown().await;
    r
}
