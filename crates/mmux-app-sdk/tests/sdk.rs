//! The SDK against an in-process fake app socket server (tests/common):
//! retry rules and keys, handler errors and panics, keepAlive, reconnect,
//! and the KV / queue / pane / agent / secret / stream / expose mappings.

mod common;

use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use common::{Call, Fake, Reply};
use mmux_app_sdk::{App, AppError, ErrorCode, KvEvent, PutOpts, ReqOpts, SpawnOpts, Target};
use serde_json::{json, Value};

fn requests(f: &Fake) -> Vec<Call> { f.calls_of("bus.request") }

#[test]
fn retries_reuse_the_key() {
    let n = Arc::new(AtomicUsize::new(0));
    let fake = Fake::start({
        let n = n.clone();
        move |c| {
            if c.method != "bus.request" {
                return Reply::Default;
            }
            match n.fetch_add(1, Ordering::SeqCst) % 4 {
                0 => Reply::err("relay_down", Some("no_route")),
                1 => Reply::err("busy", Some("rate")),
                2 => Reply::err("timeout", None),
                _ => Reply::Ok(json!({"reply": {"bead": 7}})),
            }
        }
    });
    let app = App::connect(fake.path()).unwrap();
    let t0 = Instant::now();
    let r = app.request(&Target::role("server"), "beads.claim", json!({"max": 1}), ReqOpts::default()).unwrap();
    assert_eq!(r, json!({"bead": 7}));
    let calls = requests(&fake);
    assert_eq!(calls.len(), 4, "3 retryable failures, then the reply");
    let key = calls[0].params["key"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 26, "a ULID key is minted: {key}");
    for c in &calls {
        assert_eq!(c.params["key"], key, "every attempt carries the same key");
        assert_eq!(c.params["to"], "role:demo/server");
        assert_eq!(c.params["topic"], "beads.claim");
    }
    // backoff 200 ms, 400 ms, 800 ms between attempts
    let gaps: Vec<u128> = calls.windows(2).map(|w| (w[1].at - w[0].at).as_millis()).collect();
    assert!(gaps[0] >= 190 && gaps[1] >= 390 && gaps[2] >= 790, "{gaps:?}");
    assert!(t0.elapsed() < Duration::from_secs(5));
    // the daemon-side timeout shrinks with the deadline
    let ts: Vec<u64> = calls.iter().map(|c| c.params["timeout_ms"].as_u64().unwrap()).collect();
    assert!(ts[0] <= 30_000 && ts.windows(2).all(|w| w[1] < w[0]), "{ts:?}");

    // a key the caller gives is the one used, on every attempt
    let r = app.request(&Target::node("beta"), "beads.claim", json!({}), ReqOpts::default().key("claim-42")).unwrap();
    assert_eq!(r, json!({"bead": 7}));
    let calls = requests(&fake);
    assert_eq!(calls.len(), 8);
    assert!(calls[4..].iter().all(|c| c.params["key"] == "claim-42" && c.params["to"] == "beta"), "{calls:#?}");
    // and a new request gets a new key
    assert_ne!(key, "claim-42");
}

#[test]
fn non_retryable_errors_return_at_once() {
    for (code, reason, want) in [
        ("permission_denied", Some("grant_missing"), ErrorCode::PermissionDenied),
        ("not_found", Some("no_instance"), ErrorCode::NotFound),
        ("invalid_params", Some("too_large"), ErrorCode::InvalidParams),
        ("internal", None, ErrorCode::Internal),
        ("unknown_method", None, ErrorCode::UnknownMethod),
    ] {
        let fake = Fake::start(move |c| if c.method == "bus.request" { Reply::err(code, reason) } else { Reply::Default });
        let app = App::connect(fake.path()).unwrap();
        let t0 = Instant::now();
        let e = app.request(&Target::Mac, "x.y", Value::Null, ReqOpts::default()).unwrap_err();
        assert_eq!((e.code, e.reason.as_deref()), (want, reason), "{code}");
        assert_eq!(requests(&fake).len(), 1, "{code}: tried once");
        assert!(t0.elapsed() < Duration::from_millis(150), "{code}: no backoff ({:?})", t0.elapsed());
        assert_eq!(requests(&fake)[0].params["to"], "mac");
    }
}

#[test]
fn retries_stop_at_the_deadline() {
    let fake = Fake::start(|c| if c.method == "bus.request" { Reply::err("busy", Some("stale_placement")) } else { Reply::Default });
    let app = App::connect(fake.path()).unwrap();
    let t0 = Instant::now();
    let e = app.request(&Target::role("server"), "x.y", Value::Null, ReqOpts::timeout(Duration::from_millis(1200))).unwrap_err();
    let took = t0.elapsed();
    assert_eq!((e.code, e.reason.as_deref()), (ErrorCode::Busy, Some("stale_placement")));
    assert!(took >= Duration::from_millis(1100) && took < Duration::from_millis(2500), "{took:?}");
    let calls = requests(&fake);
    assert!(calls.len() >= 3, "{}", calls.len());
    assert!(calls.iter().all(|c| c.params["key"] == calls[0].params["key"]));
}

#[test]
fn handler_errors_and_panics_become_error_replies() {
    let fake = Fake::start(|_| Reply::Default);
    let app = App::connect(fake.path()).unwrap();
    app.serve("demo.*", |m| match m.topic.as_str() {
        "demo.panic" => panic!("boom in the handler"),
        "demo.err" => Err(AppError::new(ErrorCode::NotFound, "no such bead").with_reason("no_instance")),
        _ => Ok(json!({"echo": m.data, "from": m.from})),
    })
    .unwrap();
    app.serve("demo.exact", |_| Ok(json!("exact"))).unwrap();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    app.on("note.*", move |m| tx.lock().unwrap().send(m).unwrap()).unwrap();
    let serves = fake.calls_of("bus.serve");
    assert_eq!(serves.last().unwrap().params["patterns"], json!(["demo.*", "demo.exact"]), "the whole list each time");
    assert_eq!(fake.calls_of("bus.on")[0].params["patterns"], json!(["note.*"]));

    fake.push_request("r1", "demo.panic", json!(1));
    let r1 = fake.response("r1");
    assert_eq!(r1["err"]["code"], "internal", "{r1}");
    assert!(r1["err"]["message"].as_str().unwrap().contains("boom in the handler"), "{r1}");

    fake.push_request("r2", "demo.err", json!(2));
    assert_eq!(fake.response("r2")["err"], json!({"code": "not_found", "message": "no such bead", "reason": "no_instance"}));

    // the service is still alive after the panic
    fake.push_request("r3", "demo.hi", json!({"n": 3}));
    assert_eq!(fake.response("r3")["ok"], json!({"echo": {"n": 3}, "from": "beta"}));
    // the most specific handler wins
    fake.push_request("r4", "demo.exact", json!(null));
    assert_eq!(fake.response("r4")["ok"], "exact");
    // nothing serves it here
    fake.push_request("r5", "other.topic", json!(null));
    assert_eq!(fake.response("r5")["err"]["code"], "not_found");

    fake.notify("bus.signal", json!({"msg": {"id": "s1", "topic": "note.hi", "from": "beta", "app": "demo", "data": {"x": 1}}}));
    let m = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((m.topic.as_str(), m.from.as_str(), &m.data), ("note.hi", "beta", &json!({"x": 1})));

    // a pattern the role does not serve: the daemon's InvalidParams comes back, nothing kept
    fake.set_handler(|c| if c.method == "bus.serve" && c.params["patterns"].as_array().unwrap().len() > 2 { Reply::err("invalid_params", None) } else { Reply::Default });
    assert_eq!(app.serve("mmux.kv.get", |_| Ok(Value::Null)).unwrap_err().code, ErrorCode::InvalidParams);
    app.serve("demo.more", |_| Ok(Value::Null)).unwrap_err(); // still 3 > 2: proves the bad one was dropped, list is [demo.*, demo.exact, demo.more]
    assert_eq!(fake.calls_of("bus.serve").last().unwrap().params["patterns"], json!(["demo.*", "demo.exact", "demo.more"]));
}

#[test]
fn handlers_run_at_most_eight_at_once() {
    let fake = Fake::start(|_| Reply::Default);
    let app = App::connect(fake.path()).unwrap();
    let (now, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    {
        let (now, peak) = (now.clone(), peak.clone());
        app.serve("slow.*", move |_| {
            let n = now.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(n, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(100));
            now.fetch_sub(1, Ordering::SeqCst);
            Ok(json!(true))
        })
        .unwrap();
    }
    for i in 0..20 {
        fake.push_request(&format!("q{i}"), "slow.job", Value::Null);
    }
    fake.wait("20 responses", |c| c.iter().filter(|c| c.method == "bus.respond").count() == 20);
    assert_eq!(peak.load(Ordering::SeqCst), 8, "the pool runs 8 at once, no more");
}

#[test]
fn keep_alive_beats_at_the_interval_and_stops() {
    let fake = Fake::start(|c| if c.method == "bus.request" { Reply::Ok(json!({"reply": {"ok": true}})) } else { Reply::Default });
    let app = App::connect(fake.path()).unwrap();
    let t0 = Instant::now();
    let ka = app.keep_alive(Target::role("server"), "beads.renew", json!({"id": "bd-12"}), Duration::from_millis(150)).unwrap();
    let calls = fake.wait("4 beats", |c| c.iter().filter(|c| c.method == "bus.request").count() >= 4);
    let beats: Vec<&Call> = calls.iter().filter(|c| c.method == "bus.request").collect();
    assert!(beats[0].at - t0 >= Duration::from_millis(140), "the first beat waits one interval");
    for w in beats.windows(2) {
        let gap = w[1].at - w[0].at;
        assert!(gap >= Duration::from_millis(140) && gap < Duration::from_millis(600), "{gap:?}");
    }
    assert!(beats.iter().all(|c| c.params["topic"] == "beads.renew" && c.params["data"] == json!({"id": "bd-12"}) && c.params["to"] == "role:demo/server"));
    ka.stop();
    let n = requests(&fake).len();
    thread::sleep(Duration::from_millis(600)); // 4 intervals: no beat may come
    assert!(requests(&fake).len() <= n + 1, "at most the beat already in flight");
    let n = requests(&fake).len();
    thread::sleep(Duration::from_millis(400));
    assert_eq!(requests(&fake).len(), n, "stopped");
    assert!(ka.is_stopped());

    // dropping it stops it too
    let ka = app.keep_alive(Target::role("server"), "beads.renew", json!({}), Duration::from_millis(100)).unwrap();
    fake.wait("a beat", |c| c.iter().filter(|c| c.method == "bus.request").count() > n);
    drop(ka);
    thread::sleep(Duration::from_millis(200));
    let m = requests(&fake).len();
    thread::sleep(Duration::from_millis(400));
    assert_eq!(requests(&fake).len(), m, "stopped on drop");
}

#[test]
fn keep_alive_reports_lease_lost_once_and_ends() {
    let n = Arc::new(AtomicUsize::new(0));
    let fake = Fake::start({
        let n = n.clone();
        move |c| match (c.method.as_str(), n.load(Ordering::SeqCst)) {
            ("bus.request", k) => {
                n.fetch_add(1, Ordering::SeqCst);
                if k < 2 {
                    Reply::Ok(json!({"reply": {}}))
                } else {
                    Reply::err("not_found", Some("lease_lost"))
                }
            }
            _ => Reply::Default,
        }
    });
    let app = App::connect(fake.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let ka = app.keep_alive_with(Target::role("server"), "beads.renew", json!({}), Duration::from_millis(100), move |e| tx.send(e).unwrap()).unwrap();
    let e = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((e.code, e.reason.as_deref()), (ErrorCode::NotFound, Some("lease_lost")));
    assert_eq!(ka.lost().unwrap().reason.as_deref(), Some("lease_lost"));
    thread::sleep(Duration::from_millis(400));
    assert_eq!(requests(&fake).len(), 3, "no beat after lease_lost");
    assert!(ka.is_stopped());
    assert!(rx.try_recv().is_err(), "reported once");
}

#[test]
fn reconnect_re_registers_and_retries_in_flight_requests() {
    let fake = Arc::new(Fake::start(|c| match c.method.as_str() {
        // the first attempt is in flight when the daemon goes away
        "bus.request" if c.conn == 1 => Reply::Hold,
        "bus.request" => Reply::Ok(json!({"reply": "claimed"})),
        _ => Reply::Default,
    }));
    let app = App::connect(fake.path()).unwrap();
    app.serve("demo.*", |m| Ok(json!({"served": m.topic}))).unwrap();
    app.on("note.*", |_| {}).unwrap();
    app.kv().watch("cfg/", |_| {}).unwrap();
    app.fleet_kv().watch("fleet/", |_| {}).unwrap();
    let req = {
        let app = app.clone();
        thread::spawn(move || app.request(&Target::role("server"), "beads.claim", json!({}), ReqOpts::timeout(Duration::from_secs(15))))
    };
    fake.wait("the first attempt", |c| c.iter().any(|c| c.method == "bus.request"));
    let t0 = Instant::now();
    fake.restart();

    let calls = fake.wait("re-registration on the new connection", |c| {
        let on2 = |m: &str| c.iter().any(|c| c.conn > 1 && c.method == m);
        on2("app.hello") && on2("bus.serve") && on2("bus.on") && c.iter().filter(|c| c.conn > 1 && c.method == "kv.watch").count() == 2
    });
    let new: Vec<&Call> = calls.iter().filter(|c| c.conn > 1).collect();
    assert_eq!(new[0].method, "app.hello", "hello first");
    assert_eq!(new.iter().find(|c| c.method == "bus.serve").unwrap().params["patterns"], json!(["demo.*"]));
    assert_eq!(new.iter().find(|c| c.method == "bus.on").unwrap().params["patterns"], json!(["note.*"]));
    let watches: Vec<(&Value, &Value)> = new.iter().filter(|c| c.method == "kv.watch").map(|c| (&c.params["prefix"], &c.params["scope"])).collect();
    assert_eq!(watches, vec![(&json!("cfg/"), &json!("local")), (&json!("fleet/"), &json!("fleet"))]);

    // the in-flight request failed RelayDown and was retried with its key on the new connection
    assert_eq!(req.join().unwrap().unwrap(), json!("claimed"));
    assert!(t0.elapsed() < Duration::from_secs(10));
    let reqs = requests(&fake);
    assert!(reqs.len() >= 2 && reqs[0].conn == 1 && reqs.last().unwrap().conn > 1);
    assert!(reqs.iter().all(|c| c.params["key"] == reqs[0].params["key"]), "same key across the restart");
    assert_eq!(app.reconnects(), 1);

    // inbound requests on the new connection reach the handler
    fake.push_request("after", "demo.back", Value::Null);
    let r = fake.response("after");
    assert_eq!(r["ok"], json!({"served": "demo.back"}));
    assert!(fake.calls().iter().any(|c| c.method == "bus.respond" && c.conn > 1));

    // the socket stays down for a while: reconnect keeps trying with backoff
    fake.kill();
    thread::sleep(Duration::from_millis(1500));
    fake.restart();
    fake.wait("second reconnect", |c| c.iter().filter(|c| c.method == "app.hello").count() == 3);
    fake.wait("re-serve after second reconnect", |c| c.iter().filter(|c| c.method == "bus.serve").count() == 3);
    let end = Instant::now() + Duration::from_secs(10);
    while app.reconnects() < 2 && Instant::now() < end {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(app.reconnects(), 2);
}

#[test]
fn kv_and_queue_map_onto_the_socket_and_the_bus() {
    let fake = Fake::start(|c| {
        let p = &c.params;
        match c.method.as_str() {
            "kv.get" if p["key"] == "missing" => Reply::Ok(Value::Null),
            "kv.get" => Reply::Ok(json!({"key": p["key"], "value": {"n": 1}, "rev": 3, "updated_ms": 99})),
            "kv.put" if p["if_rev"] == 1 => Reply::Err { n: -32602, code: "invalid_params", reason: Some("conflict"), message: "rev is 3, not 1".into() },
            "kv.put" => Reply::Ok(json!({"rev": 4})),
            "kv.del" => Reply::Ok(json!({"deleted": true})),
            "kv.list" => Reply::Ok(json!([{"key": "a/1", "value": 1, "rev": 1, "updated_ms": 5}, {"key": "a/2", "value": 2, "rev": 2, "updated_ms": 6}])),
            "queue.put" => Reply::Ok(json!({"id": "it-1"})),
            "queue.claim" => Reply::Ok(json!([{"id": "it-1", "data": {"bead": "bd-1"}, "lease": "L1", "expires_ms": 1000, "attempt": 2}])),
            "queue.heartbeat" => Reply::err("not_found", Some("lease_lost")),
            "queue.ack" | "queue.nack" => Reply::Ok(json!({})),
            "queue.stats" => Reply::Ok(json!({"ready": 5, "leased": 2, "done": 14, "dead": 0})),
            "queue.list" => Reply::Ok(json!([{"id": "it-1", "state": "ready"}])),
            "bus.request" => Reply::Ok(json!({"reply": match p["topic"].as_str().unwrap() {
                "mmux.kv.get" => json!({"key": "x", "value": "remote", "rev": 1, "updated_ms": 1}),
                "mmux.queue.work.claim" => json!([]),
                "mmux.queue.work.put" => json!({"id": "it-9"}),
                _ => Value::Null,
            }})),
            _ => Reply::Default,
        }
    });
    let app = App::connect(fake.path()).unwrap();

    let e = app.kv().get("cfg/a").unwrap().unwrap();
    assert_eq!((e.key.as_str(), e.rev, &e.value), ("cfg/a", 3, &json!({"n": 1})));
    assert_eq!(app.kv().get("missing").unwrap(), None);
    assert_eq!(app.fleet_kv().put("x", json!([1]), None).unwrap(), 4);
    let c = app.fleet_kv().put("x", "v", Some(1)).unwrap_err();
    assert_eq!((c.code, c.reason.as_deref()), (ErrorCode::InvalidParams, Some("conflict")));
    assert!(c.message.contains("rev is 3"));
    assert!(app.kv().del("x", Some(4)).unwrap());
    assert_eq!(app.kv().list("a/", Some("a/0"), Some(10)).unwrap().len(), 2);
    let kv = fake.calls().into_iter().filter(|c| c.method.starts_with("kv.")).map(|c| (c.method, c.params)).collect::<Vec<_>>();
    assert_eq!(kv[0], ("kv.get".into(), json!({"key": "cfg/a", "scope": "local"})));
    assert_eq!(kv[2], ("kv.put".into(), json!({"key": "x", "value": [1], "scope": "fleet"})));
    assert_eq!(kv[3].1, json!({"key": "x", "value": "v", "if_rev": 1, "scope": "fleet"}));
    assert_eq!(kv[4], ("kv.del".into(), json!({"key": "x", "if_rev": 4, "scope": "local"})));
    assert_eq!(kv[5].1, json!({"prefix": "a/", "after": "a/0", "limit": 10, "scope": "local"}));

    let q = app.queue("work");
    assert_eq!(q.put(json!({"bead": "bd-1"}), Some("bd-1")).unwrap(), "it-1");
    assert_eq!(q.put_with(json!(2), PutOpts { priority: 5, not_before_ms: Some(7), ..PutOpts::default() }).unwrap(), "it-1");
    let leases = q.claim(4, Duration::from_secs(60)).unwrap();
    assert_eq!((leases[0].lease.as_str(), leases[0].attempt), ("L1", 2));
    assert_eq!(leases[0].data_as::<Value>().unwrap()["bead"], "bd-1");
    let lost = q.heartbeat("L1", Some(Duration::from_secs(30))).unwrap_err();
    assert_eq!((lost.code, lost.reason.as_deref()), (ErrorCode::NotFound, Some("lease_lost")));
    q.ack("L1", Some(json!({"summary": "ok"}))).unwrap();
    q.nack("L2", Some(Duration::from_secs(5))).unwrap();
    assert_eq!(q.stats().unwrap().done, 14);
    assert_eq!(q.list(Some("ready"), None).unwrap().len(), 1);
    let qc = fake.calls().into_iter().filter(|c| c.method.starts_with("queue.")).map(|c| (c.method, c.params)).collect::<Vec<_>>();
    assert_eq!(qc[0], ("queue.put".into(), json!({"data": {"bead": "bd-1"}, "priority": 0, "key": "bd-1", "queue": "work"})));
    assert_eq!(qc[1].1, json!({"data": 2, "priority": 5, "not_before_ms": 7, "queue": "work"}));
    assert_eq!(qc[2], ("queue.claim".into(), json!({"max": 4, "lease_ms": 60_000, "queue": "work"})));
    assert_eq!(qc[3].1, json!({"lease": "L1", "lease_ms": 30_000, "queue": "work"}));
    assert_eq!(qc[4], ("queue.ack".into(), json!({"lease": "L1", "result": {"summary": "ok"}, "queue": "work"})));
    assert_eq!(qc[5], ("queue.nack".into(), json!({"lease": "L2", "retry_in_ms": 5000, "queue": "work"})));

    // another role's store: bus requests to the hosting role
    assert_eq!(app.fleet_kv_at("server").get("x").unwrap().unwrap().value, "remote");
    assert!(app.queue_at("work", "server").claim(1, Duration::from_secs(60)).unwrap().is_empty());
    assert_eq!(app.queue_at("work", "server").put(json!(1), Some("k")).unwrap(), "it-9");
    let bus: Vec<(Value, Value, Value)> = requests(&fake).into_iter().map(|c| (c.params["to"].clone(), c.params["topic"].clone(), c.params["data"].clone())).collect();
    assert_eq!(bus[0], (json!("role:demo/server"), json!("mmux.kv.get"), json!({"key": "x"})));
    assert_eq!(bus[1], (json!("role:demo/server"), json!("mmux.queue.work.claim"), json!({"max": 1, "lease_ms": 60_000})));
    assert_eq!(bus[2].1, json!("mmux.queue.work.put"));
    assert_eq!(app.fleet_kv_at("server").watch("x", |_| {}).unwrap_err().code, ErrorCode::InvalidParams);

    // watch: kv.changed by scope and prefix
    let (tx, rx) = mpsc::channel();
    let tx2 = Mutex::new(tx.clone());
    let tx = Mutex::new(tx);
    app.kv().watch("cfg/", move |e| tx.lock().unwrap().send(("local", e)).unwrap()).unwrap();
    app.fleet_kv().watch("", move |e| tx2.lock().unwrap().send(("fleet", e)).unwrap()).unwrap();
    fake.notify("kv.changed", json!({"key": "cfg/a", "rev": 5, "value": 1, "scope": "local"}));
    fake.notify("kv.changed", json!({"key": "other", "rev": 1, "value": 1, "scope": "local"})); // no local watcher
    fake.notify("kv.changed", json!({"key": "cfg/a", "rev": 6, "value": null, "scope": "local"}));
    fake.notify("kv.changed", json!({"key": "f", "rev": 2, "value": "x", "scope": "fleet"}));
    fake.notify("kv.changed", json!({"lagged": 7, "prefix": "cfg/", "scope": "local"}));
    let got: Vec<(&str, KvEvent)> = (0..4).map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
    assert_eq!(
        got,
        vec![
            ("local", KvEvent::Changed { key: "cfg/a".into(), rev: 5, value: Some(json!(1)) }),
            ("local", KvEvent::Changed { key: "cfg/a".into(), rev: 6, value: None }),
            ("fleet", KvEvent::Changed { key: "f".into(), rev: 2, value: Some(json!("x")) }),
            ("local", KvEvent::Lagged { prefix: "cfg/".into(), missed: 7 }),
        ]
    );
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn panes_agents_secrets_and_exposes() {
    let fake = Fake::start(|c| match c.method.as_str() {
        "pane.spawn" => Reply::Ok(json!({"pane": "01JPANE", "address": "t4", "session": "01JSESS"})),
        "agents.wait" => Reply::Ok(json!({"agent": {"pane": c.params["pane"], "state": "done", "detail": "turn complete"}})),
        "secret.get" if c.params["name"] == "DB_TOKEN" => Reply::Ok(json!({"value": "s3cret"})),
        "secret.get" => Reply::err("permission_denied", Some("grant_missing")),
        "bus.request" if c.params["topic"] == "mmux.expose.open" => Reply::Ok(json!({"reply": {"port": 41234, "node": "atlas"}})),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let mut o = SpawnOpts::cwd("/repo");
    o.env.insert("BEAD".into(), "bd-1".into());
    let p = app.panes_spawn(&["claude", "do it"], o).unwrap();
    assert_eq!((p.pane.as_str(), p.address.as_str()), ("01JPANE", "t4"));
    assert_eq!(fake.calls_of("pane.spawn")[0].params, json!({"argv": ["claude", "do it"], "cwd": "/repo", "env": {"BEAD": "bd-1"}}));
    let a = app.agents_wait_done(&p.pane, None).unwrap();
    assert_eq!(a["state"], "done");
    let w = &fake.calls_of("agents.wait")[0].params;
    assert_eq!((&w["pane"], &w["states"]), (&json!("01JPANE"), &json!(["done"])));
    assert_eq!(w["timeout_ms"], 3_600_000, "no limit = the daemon's 1 h cap, chained");
    assert_eq!(app.secrets_get("DB_TOKEN").unwrap(), "s3cret");
    let e = app.secrets_get("OTHER").unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (ErrorCode::PermissionDenied, Some("grant_missing")));
    let x = app.exposes_open("web").unwrap();
    assert_eq!((x.port, x.node.as_str()), (41234, "atlas"));
    let r = &requests(&fake)[0].params;
    assert_eq!((&r["to"], &r["data"]), (&json!("mac"), &json!({"name": "web"})));
    // identity and config from app.hello
    assert_eq!((app.app(), app.role(), app.node(), app.version()), ("demo", "worker", "atlas", "3f2a91c0"));
    #[derive(serde::Deserialize)]
    struct Cfg {
        max_agents: u32,
    }
    assert_eq!(app.config_as::<Cfg>().unwrap().max_agents, 2);
    assert_eq!(app.grants(), vec!["pane.spawn".to_string()]);
}

#[test]
fn streams_open_and_accept_hand_over_connected_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let (p1, p2) = (dir.path().join("st1.sock"), dir.path().join("st2.sock"));
    let (l1, l2) = (UnixListener::bind(&p1).unwrap(), UnixListener::bind(&p2).unwrap());
    let fake = Fake::start({
        let (p1, p2) = (p1.to_string_lossy().into_owned(), p2.to_string_lossy().into_owned());
        move |c| match c.method.as_str() {
            "stream.open" => Reply::Ok(json!({"stream": "stream:1", "path": p1})),
            "stream.accept" => Reply::Ok(json!({"stream": c.params["stream"], "path": p2})),
            _ => Reply::Default,
        }
    });
    let app = App::connect(fake.path()).unwrap();
    let mut s = app.streams_open(&Target::role("server"), "logs").unwrap();
    assert_eq!(fake.calls_of("stream.open")[0].params, json!({"to": "role:demo/server", "name": "logs"}));
    s.write_all(b"ping").unwrap();
    let (mut peer, _) = l1.accept().unwrap();
    let mut buf = [0u8; 4];
    peer.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");

    // nothing incoming yet
    let e = app.streams_accept(None, Some(Duration::from_millis(200))).unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    let p2s = p2.to_string_lossy().into_owned();
    fake.notify("stream.incoming", json!({"stream": "stream:a", "name": "other", "from": "beta", "role": "server", "path": p2s}));
    fake.notify("stream.incoming", json!({"stream": "stream:b", "name": "logs", "from": "beta", "role": "server", "path": p2s}));
    let st = app.streams_accept(Some("logs"), Some(Duration::from_secs(10))).unwrap();
    assert_eq!((st.info.stream.as_str(), st.info.from.as_str(), st.info.role.as_str()), ("stream:b", "beta", "server"));
    assert_eq!(fake.calls_of("stream.accept")[0].params, json!({"stream": "stream:b"}));
    let (mut peer, _) = l2.accept().unwrap();
    peer.write_all(b"pong").unwrap();
    let mut sock = st.socket;
    sock.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"pong");
    // the other one stayed queued
    assert_eq!(app.streams_accept(None, Some(Duration::from_secs(5))).unwrap().info.name, "other");
}

#[test]
fn signals_retry_relay_down_with_one_key() {
    let n = Arc::new(AtomicUsize::new(0));
    let fake = Fake::start({
        let n = n.clone();
        move |c| match c.method.as_str() {
            "bus.signal" if n.fetch_add(1, Ordering::SeqCst) == 0 => Reply::err("relay_down", None),
            "bus.signal" => Reply::Ok(json!({"id": "m1", "queued": true})),
            _ => Reply::Default,
        }
    });
    let app = App::connect(fake.path()).unwrap();
    let s = app.signal(Some(&Target::role("server")), "beads.ping", json!(1), mmux_app_sdk::SignalOpts { durable: true, ttl: Some(Duration::from_secs(60)), key: None }).unwrap();
    assert_eq!((s.id.as_str(), s.queued), ("m1", true));
    let calls = fake.calls_of("bus.signal");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].params["key"], calls[1].params["key"]);
    assert_eq!(calls[0].params["durable"], true);
    assert_eq!(calls[0].params["ttl_ms"], 60_000);
    // broadcast: no `to`
    app.signal(None, "beads.ping", json!(1), Default::default()).unwrap();
    assert!(fake.calls_of("bus.signal")[2].params.get("to").is_none());
}
