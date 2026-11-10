//! docs/logging.md §8 across a fake fleet: the controller reads, follows, re-levels and
//! bundles the logs of a hub-only machine entirely over the bus (no direct link), and a
//! machine that is not the control node is refused.
//!
//! ```text
//!  Controller ── MultiLink ── BusLink ── Mac daemon bus ══ Mac relay ═ gateway ═ beads-hub ══ devbox-7
//!      mmux.logs.read{filter, n | cursor + wait_ms} · mmux.logs.level · mmux.logs.bundle ──► ControlSink ─► logs
//!  atlas (not control) ── bus.publish mmux.logs.read → devbox-7 ──► PermissionDenied
//! ```

use std::{io::Write, path::Path, time::Duration};

use mmux_fakefleet::{FakeFleet, FleetSpec, MachineSpec};
use mmux_proto::{
    error::ErrorCode,
    methods::m,
    relay::{BusKind, BusPublishParams},
    value::Value,
};
use serde_json::{json, Value as Json};

const NETWORK: &str = include_str!("fixtures/design-network.toml");
const BASE: u64 = 1_765_298_641_000;

fn design() -> FleetSpec {
    FleetSpec {
        machines: vec![MachineSpec::new("omarchy"), MachineSpec::new("atlas"), MachineSpec::new("beads-hub"), MachineSpec::labels("devbox-7", &["devbox"])],
        network: Some(NETWORK.to_owned()),
        mac: true,
    }
}

fn rec(ms: u64, level: &str, msg: &str) -> String {
    let ts = mmux_log::time::rfc3339_ms(ms);
    format!("{}\n", json!({"ts": ts, "level": level, "component": "mmuxd", "target": "mmuxd::apps", "msg": msg, "pid": 1, "node": "devbox-7", "version": "0"}))
}

fn append(dir: &Path, lines: &[String]) {
    std::fs::create_dir_all(dir).unwrap();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("mmuxd.jsonl")).unwrap();
    f.write_all(lines.concat().as_bytes()).unwrap();
}

fn msgs(v: &Json) -> Vec<String> { v["records"].as_array().unwrap().iter().map(|r| r["msg"].as_str().unwrap().to_owned()).filter(|m| m.starts_with("fx-")).collect() }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_only_machine_logs_over_the_bus() {
    let f = FakeFleet::start(design()).await.expect("start");
    f.via_bus("devbox-7").await.expect("devbox-7 over the bus");
    assert!(f.direct().conn("devbox-7").is_none());
    let logs = f.daemon("devbox-7").cfg.state_dir.join("logs");
    append(&logs, &[rec(BASE, "info", "fx-start"), rec(BASE + 1, "error", "fx-crash loop jobs/worker")]);
    let link = f.ctl().link().clone();
    let filter = json!({"components": ["mmuxd"], "grep": "^fx-"});

    // tail
    let v = link.call("devbox-7", "logs.read", json!({"filter": filter, "n": 10})).await.expect("logs.read over the bus");
    assert_eq!(msgs(&v), ["fx-start", "fx-crash loop jobs/worker"]);
    assert_eq!(v["node"], "devbox-7");
    let v2 = link.call("devbox-7", "logs.read", json!({"filter": {"components": ["mmuxd"], "grep": "^fx-", "level": "error"}, "n": 10})).await.unwrap();
    assert_eq!(msgs(&v2), ["fx-crash loop jobs/worker"]);

    // follow: a long poll answered by a record written meanwhile
    let mut cur = v["cursor"].clone();
    let dir = logs.clone();
    let w = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        append(&dir, &[rec(BASE + 2, "warn", "fx-late")]);
    });
    let mut got = Vec::new();
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    while got.is_empty() && tokio::time::Instant::now() < end {
        let v = link.call("devbox-7", "logs.read", json!({"filter": filter, "cursor": cur, "wait_ms": 2000})).await.unwrap();
        got.extend(msgs(&v));
        cur = v["cursor"].clone();
    }
    w.await.unwrap();
    assert_eq!(got, ["fx-late"]);

    // level: devbox-7's daemon filter (this process's, for in-process daemons)
    let l = link.call("devbox-7", "logs.level", json!({"filter": "info,mmuxd::net=debug"})).await.unwrap();
    assert_eq!((l["filter"].as_str(), l["node"].as_str()), (Some("info,mmuxd::net=debug"), Some("devbox-7")));
    assert_eq!(mmux_log::filter(), "info,mmuxd::net=debug");

    // bundle: built on devbox-7, pulled in chunks over the bus
    let b = link.call("devbox-7", "logs.bundle", json!({"op": "create"})).await.unwrap();
    let (id, size) = (b["id"].as_str().unwrap().to_owned(), b["size"].as_u64().unwrap());
    let mut off = 0u64;
    loop {
        let c = link.call("devbox-7", "logs.bundle", json!({"op": "chunk", "id": id, "offset": off})).await.unwrap();
        off += c["len"].as_u64().unwrap();
        if c["eof"] == json!(true) {
            break;
        }
    }
    assert_eq!(off, size);
    link.call("devbox-7", "logs.bundle", json!({"op": "delete", "id": id})).await.unwrap();

    // atlas is a roster machine but not the control node: refused
    let mut atlas = f.client("atlas").await.unwrap();
    let p = BusPublishParams { topic: "mmux.logs.read".into(), kind: BusKind::Request, to: Some("devbox-7".into()), data: Value::Map(vec![]), timeout_ms: 5_000, ..Default::default() };
    let e = atlas.call::<m::BusPublish>(&p).await.unwrap().expect_err("only the control node reads another machine's logs");
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    f.shutdown().await;
}
