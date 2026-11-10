//! docs/logging.md §8: a node's logs, level and bundle over the bus, for the
//! fleet's control node only, answered by the same handler as the local methods.
//!
//! ```text
//!  test client ── logs.read / logs.level / logs.bundle (local) ──► logs::control_call
//!  relay conn  ── bus.deliver mmux.logs.* from ctl ─► ControlSink ─┘
//!                 from beta / a stranger / an app message ─► PermissionDenied denied
//!  <state>/logs/app.jsonl (fixture) ─► tail · range pages (bounded, in order) · follow (cursor, long poll, rotation)
//! ```

mod common;

use std::{io::Write, path::Path, time::Duration};

use base64::Engine as _;
use common::*;
use mmux_fleet::{signed::sign_doc, DocKind, FleetKey, Machine, MachineKey, Roster};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::ErrorCode,
    fleet::{self, m as fm, reason, topics, FleetEnrollParams, FleetPushParams, MachineIdentity},
    methods::m,
    relay::{BusDeliverParams, BusKind, BusMsg, RelayAttachParams, MAX_BUS_DATA},
    value::Value,
    RpcError,
};
use mmuxd::testclient::TestClient;
use serde_json::{json, Value as Json};

const NODE: &str = "alpha";
const BASE: u64 = 1_765_298_641_000;

fn roster(fk: &FleetKey, me: &MachineIdentity) -> Roster {
    let m = |k: String, control: bool| Machine { sign_pub: k, control, ..Default::default() };
    let key = || MachineKey::generate().unwrap().public().0;
    Roster { fleet: fk.public().0.clone(), machines: [(NODE.to_owned(), m(me.sign_pub.clone(), false)), ("ctl".to_owned(), m(key(), true)), ("beta".to_owned(), m(key(), false))].into() }
}

fn msg(from: &str, topic: &str, data: Json) -> BusMsg {
    BusMsg { id: ulid::Ulid::new().to_string(), topic: topic.into(), kind: BusKind::Request, from: from.into(), to: Some(NODE.into()), data: json_to_mp(&data), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() }
}

type Outcome = Result<Json, (ErrorCode, Option<String>, String)>;

fn outcome(r: Result<Value, RpcError>) -> Outcome { r.map(|v| mp_to_json(&v)).map_err(|e| (e.code, fleet::reason_of(&e).map(str::to_owned), e.message.clone())) }

async fn bus(relay: &mut TestClient, from: &str, topic: &str, data: Json) -> Outcome { outcome(relay.call::<m::BusDeliver>(&BusDeliverParams { msg: msg(from, topic, data) }).await.unwrap().map(|r| r.reply.unwrap_or(Value::Nil))) }

async fn local(c: &mut TestClient, method: &str, data: Json) -> Outcome { outcome(c.call_raw(method, json_to_mp(&data)).await.unwrap()) }

fn rec(ms: u64, level: &str, msg: &str) -> String { format!("{}\n", json!({"ts": mmux_log::time::rfc3339_ms(ms), "level": level, "component": "app", "target": "swift", "msg": msg, "pid": 1, "node": NODE, "version": "0"})) }

fn append(dir: &Path, lines: &[String]) {
    std::fs::create_dir_all(dir).unwrap();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("app.jsonl")).unwrap();
    f.write_all(lines.concat().as_bytes()).unwrap();
}

fn msgs(v: &Json) -> Vec<String> { v["records"].as_array().unwrap().iter().map(|r| r["msg"].as_str().unwrap().to_owned()).collect() }

/// An enrolled daemon with a roster (control node `ctl`, worker `beta`) and an attached relay.
async fn setup() -> (Env, TestClient, TestClient) {
    let env = start().await;
    let mut c = env.client().await;
    let fk = FleetKey::generate().unwrap();
    let me = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: fk.public().0.clone() }).await;
    let mut relay = env.client().await;
    let _ = relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: NODE.into(), fabric: String::new() }).await;
    let ro = sign_doc(DocKind::Roster, 1, &roster(&fk, &me), &fk, 1).unwrap();
    c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![ro.into()] }).await;
    (env, c, relay)
}

fn assert_denied(o: &Outcome, topic: &str, who: &str) {
    let Err((code, why, text)) = o else { panic!("{topic} from {who}: answered {o:?}") };
    assert_eq!((*code, why.as_deref()), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{topic} from {who}: {text}");
}

/// Tail, filters and the identity of the node, the same locally and from the control node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_node_reads_what_the_user_reads() {
    let (env, mut c, mut relay) = setup().await;
    let logs = env.daemon.cfg.state_dir.join("logs");
    append(&logs, &[rec(BASE, "info", "launch"), rec(BASE + 1, "error", "core failed"), rec(BASE + 2, "warn", "decode failed")]);
    let q = json!({"filter": {"components": ["app"], "level": "warn"}, "n": 10});
    let l = local(&mut c, "logs.read", q.clone()).await.unwrap();
    let b = bus(&mut relay, "ctl", topics::LOGS_READ, q).await.unwrap();
    assert_eq!(msgs(&l), ["core failed", "decode failed"]);
    assert_eq!(msgs(&l), msgs(&b), "same records over the bus");
    assert_eq!((b["node"].as_str(), b["host_id"].as_str()), (Some(NODE), Some(env.daemon.host_id.to_string().as_str())));
    // bad filters are the caller's error
    let e = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": {"grep": "("}})).await;
    assert!(matches!(e, Err((ErrorCode::InvalidParams, ..))), "{e:?}");
}

/// beta (a roster worker), a stranger and app messages (even from the control node) are refused
/// every logs topic; nothing changes on refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_control_node_never_apps() {
    let (_env, _c, mut relay) = setup().await;
    let before = mmux_log::filter();
    for t in [topics::LOGS_READ, topics::LOGS_LEVEL, topics::LOGS_BUNDLE] {
        let data = if t == topics::LOGS_LEVEL { json!({"filter": "trace"}) } else { json!({}) };
        for who in ["beta", "stranger"] {
            assert_denied(&bus(&mut relay, who, t, data.clone()).await, t, who);
        }
        let mut app = msg("ctl", t, data.clone());
        app.app = "demo".into();
        assert_denied(&outcome(relay.call::<m::BusDeliver>(&BusDeliverParams { msg: app }).await.unwrap().map(|r| r.reply.unwrap_or(Value::Nil))), t, "demo");
    }
    assert_eq!(mmux_log::filter(), before, "a refused logs.level changed nothing");
    let ok = bus(&mut relay, "ctl", topics::LOGS_LEVEL, json!({"filter": "debug"})).await.unwrap();
    assert_eq!((ok["filter"].as_str(), ok["previous"].as_str(), ok["node"].as_str()), (Some("debug"), Some(before.as_str()), Some(NODE)));
    assert_eq!(mmux_log::filter(), "debug");
    let e = bus(&mut relay, "ctl", topics::LOGS_LEVEL, json!({"filter": "no [ such"})).await;
    assert!(matches!(e, Err((ErrorCode::InvalidParams, ..))), "{e:?}");
    assert_eq!(mmux_log::filter(), "debug");
}

/// A range larger than one reply comes in bounded pages, in order, nothing lost or repeated;
/// every reply fits a bus message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranges_page_within_bus_limits() {
    let (env, _c, mut relay) = setup().await;
    let logs = env.daemon.cfg.state_dir.join("logs");
    let pad = "x".repeat(200);
    append(&logs, &(0..3000).map(|i| rec(BASE + i, "info", &format!("r{i:04} {pad}"))).collect::<Vec<_>>());
    let filter = json!({"components": ["app"], "since": mmux_log::time::rfc3339_ms(BASE + 1000)});
    let mut v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": filter, "from_start": true})).await.unwrap();
    let mut got = Vec::new();
    let mut pages = 0;
    loop {
        assert!(serde_json::to_vec(&v).unwrap().len() < MAX_BUS_DATA, "page {pages} fits a bus reply");
        got.extend(msgs(&v).into_iter().map(|m| m[..5].to_owned()));
        pages += 1;
        if v["more"] != json!(true) {
            break;
        }
        v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": filter, "cursor": v["cursor"]})).await.unwrap();
    }
    assert!(pages > 2, "paged ({pages})");
    assert_eq!(got, (1000..3000).map(|i| format!("r{i:04}")).collect::<Vec<_>>());
    // a tail that would not fit keeps the newest
    let t = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": {"components": ["app"]}, "n": 2000})).await.unwrap();
    assert_eq!(t["truncated"], json!(true));
    assert!(msgs(&t).last().unwrap().starts_with("r2999"));
}

/// Follow: a cursor and `wait_ms` long poll get new records as they are written, across a
/// rotation, nothing twice; a quiet wait returns empty after about `wait_ms`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn follow_by_cursor_and_long_poll() {
    let (env, _c, mut relay) = setup().await;
    let logs = env.daemon.cfg.state_dir.join("logs");
    append(&logs, &[rec(BASE, "info", "first")]);
    let f = json!({"components": ["app"]});
    let v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": f, "n": 5})).await.unwrap();
    assert_eq!(msgs(&v), ["first"]);
    let mut cur = v["cursor"].clone();
    let t = std::time::Instant::now();
    let v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": f, "cursor": cur, "wait_ms": 600})).await.unwrap();
    assert!(msgs(&v).is_empty() && t.elapsed() >= Duration::from_millis(500), "waited {:?}", t.elapsed());
    cur = v["cursor"].clone();
    // a record arrives while the poll waits
    let dir = logs.clone();
    let w = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        append(&dir, &[rec(BASE + 1, "info", "second")]);
    });
    let t = std::time::Instant::now();
    let v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": f, "cursor": cur, "wait_ms": 4000})).await.unwrap();
    w.await.unwrap();
    assert_eq!(msgs(&v), ["second"]);
    assert!(t.elapsed() < Duration::from_millis(3000), "answered when it came: {:?}", t.elapsed());
    cur = v["cursor"].clone();
    // rotation: the tail of the old file, then the new one
    append(&logs, &[rec(BASE + 2, "info", "old-tail")]);
    std::fs::rename(logs.join("app.jsonl"), logs.join("app.jsonl.1")).unwrap();
    append(&logs, &[rec(BASE + 3, "info", "new-head")]);
    let v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": f, "cursor": cur})).await.unwrap();
    assert_eq!(msgs(&v), ["old-tail", "new-head"]);
    let v = bus(&mut relay, "ctl", topics::LOGS_READ, json!({"filter": f, "cursor": v["cursor"]})).await.unwrap();
    assert!(msgs(&v).is_empty(), "nothing twice");
}

/// A bundle is built on the node and fetched in chunks that fit the bus; ids are checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bundle_in_chunks() {
    let (env, _c, mut relay) = setup().await;
    let logs = env.daemon.cfg.state_dir.join("logs");
    // incompressible bytes so the archive spans several chunks
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let noise: String = (0..300_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b'a' + (x % 26) as u8)
        })
        .collect();
    append(&logs, &[rec(BASE, "info", &noise)]);
    let v = bus(&mut relay, "ctl", topics::LOGS_BUNDLE, json!({"op": "create"})).await.unwrap();
    let (id, size) = (v["id"].as_str().unwrap().to_owned(), v["size"].as_u64().unwrap());
    assert!(size > 96 * 1024, "{size}");
    let mut bytes = Vec::new();
    loop {
        let c = bus(&mut relay, "ctl", topics::LOGS_BUNDLE, json!({"op": "chunk", "id": id, "offset": bytes.len()})).await.unwrap();
        assert!(serde_json::to_vec(&c).unwrap().len() < MAX_BUS_DATA);
        bytes.extend(base64::engine::general_purpose::STANDARD.decode(c["data"].as_str().unwrap()).unwrap());
        if c["eof"] == json!(true) {
            break;
        }
    }
    assert_eq!(bytes.len() as u64, size);
    let out = env.dir.path().join("got.tar.gz");
    std::fs::write(&out, &bytes).unwrap();
    let list = std::process::Command::new("tar").arg("-tzf").arg(&out).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(list.contains("logs/app.jsonl") && list.contains("version.txt") && list.contains("net-status.json"), "{list}");
    assert!(bus(&mut relay, "ctl", topics::LOGS_BUNDLE, json!({"op": "delete", "id": id})).await.is_ok());
    let gone = bus(&mut relay, "ctl", topics::LOGS_BUNDLE, json!({"op": "chunk", "id": id, "offset": 0})).await;
    assert!(matches!(gone, Err((ErrorCode::NotFound, ..))), "{gone:?}");
    let bad = bus(&mut relay, "ctl", topics::LOGS_BUNDLE, json!({"op": "chunk", "id": "../../etc/passwd", "offset": 0})).await;
    assert!(matches!(bad, Err((ErrorCode::InvalidParams, ..))), "{bad:?}");
}
