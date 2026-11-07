//! f16 app socket (harness/apps/CONTRACTS.md §7.1, §7.2, §6.1–§6.4): the
//! host API a service talks to, driven through the Rust SDK client against an
//! in-process daemon. The socket is the identity and the grant boundary, so
//! most cases here are denials.
//!
//! ```text
//!  SDK client ── app socket (demo/server, demo/worker) ── mmuxd (in-process)
//!     ├─ bus.request to n1 (own node) ─► local dispatch ─► server AppSink ─► SDK serve loop
//!     ├─ bus.request to role:demo/server ─► bus.outbound ─► fake relay (TestClient)
//!     │                                     └─ bus.deliver back ─► server only ─► bus.reply
//!     └─ pane.spawn / pane.read ─► grants from the signed Policy doc (fleet.enroll + fleet.push)
//! ```

mod common;

use std::{
    io::BufReader,
    os::unix::net::UnixStream as StdUnixStream,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use common::{start, Env, T};
use mmux_app_sdk::{client::Client, App, ErrorCode as SdkCode};
use mmux_fleet::{Consent, DocKind, FleetKey, FleetPolicy, Grant};
use mmux_proto::{
    fleet::{m as fm, FleetEnrollParams, FleetPushParams},
    methods::m,
    relay::{BusDeliverParams, BusKind, BusMsg, BusReplyParams, RelayAttachParams},
    events::t,
    Value,
};
use mmuxd::{
    apps::appsock::{self, AppIdent, AppSocket},
    bus::BusSink,
    testclient::TestClient,
};
use serde_json::{json, Value as Json};

fn ident(role: &str) -> AppIdent {
    AppIdent {
        app: "demo".into(),
        role: role.into(),
        node: "n1".into(),
        version: "abcd1234".into(),
        config: json!({"n": 2, "name": role}),
        serve: vec!["demo.*".into()],
        on: if role == "server" { vec!["demo.ev.*".into()] } else { vec![] },
        ..Default::default()
    }
}

fn bind(env: &Env, role: &str) -> AppSocket { env.daemon.bus.set_local_policy(Arc::new(mmuxd::bus::AllowLocal)); /* f44: plumbing tests without a signed Policy */ AppSocket::bind(Arc::downgrade(&env.daemon), ident(role), &env.daemon.apps.socket_path("demo", role)).unwrap() }

fn connect(s: &AppSocket) -> Client { Client::connect(s.path()).unwrap() }

/// A fake relay: this daemon becomes node `n1`.
async fn relay(env: &Env) -> TestClient {
    let mut r = env.client().await;
    r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "n1".into(), ..Default::default() }).await;
    r
}

/// Serve `demo.*` on `path`: every inbound request is answered with what the
/// service saw (`tag` names the responder).
fn serve(path: PathBuf, tag: &'static str) -> Arc<Client> {
    let client = Arc::new(Client::connect(&path).unwrap());
    let notes = client.notifications().unwrap();
    client.call("bus.serve", json!({"patterns": ["demo.*"]})).unwrap();
    let c = client.clone();
    std::thread::spawn(move || {
        while let Ok(n) = notes.recv() {
            if n.method != "bus.request" {
                continue;
            }
            let msg = &n.params["msg"];
            let ok = json!({"by": tag, "got": msg["data"], "app": msg["app"], "from": msg["from"], "key": msg["key"], "to": msg["to"]});
            if c.call("bus.respond", json!({"id": n.params["id"], "ok": ok})).is_err() {
                return;
            }
        }
    });
    client
}

/// Run blocking SDK code off the runtime.
async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

async fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// Enroll the daemon with `fk` and push Policy `version` whose consent for
/// `demo` grants `grants` on n1, minus `revoked`.
async fn push_policy(env: &Env, fk: &FleetKey, version: u64, grants: &[Grant], revoked: &[Grant]) {
    let mut c = env.client().await;
    if version == 1 {
        c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: "n1".into(), fleet_pub: fk.public().0.clone() }).await;
    }
    let consent = Consent {
        app: "demo".into(),
        version: "1".into(),
        grants: [("n1".to_owned(), grants.iter().cloned().collect())].into(),
        revoked: revoked.iter().map(|g| ("n1".to_owned(), g.clone())).collect(),
        ..Default::default()
    };
    let policy = FleetPolicy { rules: vec![], consent: [("demo".to_owned(), consent)].into() };
    let doc = mmux_fleet::signed::sign_doc(DocKind::Policy, version, &policy, fk, version).unwrap();
    let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: vec![doc.into()] }).await;
    assert!(r.docs[0].changed && r.docs[0].error.is_none(), "{r:?}");
}

// ------------------------------------------------------------------ identity

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_returns_identity_config_and_live_grants() {
    let env = start().await;
    let server = bind(&env, "server");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(server.path()).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(server.path().parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let p = server.path().to_owned();
    let app = blocking(move || App::with_client(Client::connect(&p).unwrap()).unwrap()).await;
    assert_eq!((app.app(), app.role(), app.node(), app.version()), ("demo", "server", "n1", "abcd1234"));
    assert_eq!(app.config(), &json!({"n": 2, "name": "server"}));
    let hello = |c: &Client| c.call("app.hello", json!({"sdk": "test", "version": "0"})).unwrap();
    assert_eq!(hello(app.client())["grants"], json!([]), "no Policy doc: no grants (fail closed)");

    // ident.grants is informational: it never grants anything
    let forged = AppIdent { grants: vec!["pane.spawn".into()], ..ident("worker") };
    let worker = AppSocket::bind(Arc::downgrade(&env.daemon), forged, &env.daemon.apps.socket_path("demo", "worker")).unwrap();
    let wc = connect(&worker);
    let e = blocking(move || wc.call("pane.spawn", json!({"argv": ["true"]})).unwrap_err()).await;
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");

    let fk = FleetKey::generate().unwrap();
    push_policy(&env, &fk, 1, &[Grant::PaneSpawn, Grant::Secrets("DB".into())], &[]).await;
    let g = blocking(move || hello(app.client())["grants"].clone()).await;
    assert_eq!(g, json!(["pane.spawn", "secrets:DB"]));

    // a stale socket file is replaced on bind
    drop(server);
    std::fs::write(env.daemon.apps.socket_path("demo", "server"), b"stale").unwrap();
    let again = bind(&env, "server");
    let c = connect(&again);
    assert_eq!(blocking(move || c.call("app.hello", json!({})).unwrap()["role"].clone()).await, "server");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_and_on_must_stay_within_the_manifest() {
    let env = start().await;
    let (server, worker) = (bind(&env, "server"), bind(&env, "worker"));
    let (sc, wc) = (connect(&server), connect(&worker));
    let bad = blocking(move || {
        let mut bad = Vec::new();
        for (c, m, pats) in [
            (&sc, "bus.serve", json!(["other.*"])),
            (&sc, "bus.serve", json!(["demo.**"])), // wider than demo.*
            (&sc, "bus.serve", json!(["*"])),
            (&sc, "bus.serve", json!(["mmux.kv.get"])),
            (&sc, "bus.serve", json!(["demo.hi", "beads.x"])), // one bad pattern fails the call
            (&sc, "bus.on", json!(["demo.*"])),
            (&wc, "bus.on", json!(["demo.ev.x"])), // the worker's `on` is empty
            (&sc, "bus.serve", json!(["demo..x"])),
        ] {
            bad.push(c.call(m, json!({"patterns": pats})).unwrap_err());
        }
        let ok = [sc.call("bus.serve", json!({"patterns": ["demo.hi", "demo.*"]})), sc.call("bus.on", json!({"patterns": ["demo.ev.a"]})), wc.call("bus.serve", json!({"patterns": []}))];
        (bad, ok.map(|r| r.is_ok()), (sc, wc))
    })
    .await;
    let (bad, ok, clients) = (bad.0, bad.1, bad.2);
    for e in &bad {
        assert_eq!(e.code, SdkCode::InvalidParams, "{e}");
    }
    assert_eq!(ok, [true; 3]);
    let sink = server.sink();
    assert_eq!((sink.serve(), sink.on()), (vec!["demo.hi".to_owned(), "demo.*".to_owned()], vec!["demo.ev.a".to_owned()]));
    // registrations belong to the connection that made them
    drop(clients);
    assert!(eventually(|| sink.serve().is_empty() && sink.on().is_empty()).await, "a closed connection's serve / on are dropped");
}

// ------------------------------------------------------------------ requests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_with_key_is_stamped_by_the_daemon_not_the_params() {
    let env = start().await;
    let _relay = relay(&env).await;
    let (server, worker) = (bind(&env, "server"), bind(&env, "worker"));
    let (sp, wp) = (server.path().to_owned(), worker.path().to_owned());
    let reply = blocking(move || {
        let _srv = serve(sp, "server");
        let w = Client::connect(&wp).unwrap();
        // every identity field in params is a forgery attempt
        let p = json!({"to": "n1", "topic": "demo.hi", "data": {"x": 1}, "key": "k-1", "timeout_ms": 5000, "app": "evil", "from": "forged", "sig": "ed25519:AAAA", "hops": 3});
        w.call_timeout("bus.request", p, T).unwrap()
    })
    .await;
    assert_eq!(reply["reply"], json!({"by": "server", "got": {"x": 1}, "app": "demo", "from": "n1", "key": "k-1", "to": "n1"}), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_to_own_role_round_trips_through_the_hub_and_reaches_only_that_role() {
    let env = start().await;
    let mut r = relay(&env).await;
    let (server, worker) = (bind(&env, "server"), bind(&env, "worker"));
    let (sp, wp) = (server.path().to_owned(), worker.path().to_owned());
    let req = tokio::task::spawn_blocking(move || {
        let srv = serve(sp, "server");
        let wsrv = serve(wp.clone(), "worker"); // the worker serves demo.* too: the role target must skip it
        let w = Client::connect(&wp).unwrap();
        let r = w.call_timeout("bus.request", json!({"to": "role:demo/server", "topic": "demo.hi", "data": 7, "key": "k-2", "timeout_ms": 10_000}), T);
        drop((srv, wsrv));
        r
    });
    let outbound = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<t::BusOutbound>().ok()).collect::<Vec<BusMsg>>();
    assert!(r.wait_until(T, |c| !outbound(c).is_empty()).await, "no bus.outbound");
    let msg = outbound(&r).remove(0);
    assert_eq!((msg.kind, msg.app.as_str(), msg.from.as_str(), msg.key.as_str(), msg.to.as_deref()), (BusKind::Request, "demo", "n1", "k-2", Some("role:demo/server")));
    // the hub resolves the role to this node and delivers it back
    let d = r.ok::<m::BusDeliver>(&BusDeliverParams { msg: msg.clone() }).await;
    let reply = d.reply.expect("a reply");
    let j = mmux_plugin_host::convert::mp_to_json(&reply);
    assert_eq!(j["by"], "server", "{j}");
    r.ok::<m::BusReply>(&BusReplyParams { id: msg.id.clone(), ok: Some(reply), err: None }).await;
    let got = req.await.unwrap().unwrap();
    assert_eq!(got["reply"]["by"], "server");
    assert_eq!(got["reply"]["app"], "demo");

    // another app's message never reaches demo's instances
    let foreign = BusMsg { id: "01FOREIGN".into(), app: "other".into(), topic: "demo.hi".into(), kind: BusKind::Request, from: "n2".into(), to: Some("n1".into()), ttl_ms: 2_000, data: Value::from(1), ..Default::default() };
    let e = r.call::<m::BusDeliver>(&BusDeliverParams { msg: foreign }).await.unwrap().unwrap_err();
    assert_eq!(e.code, mmux_proto::error::ErrorCode::NotFound, "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signals_go_to_bus_on_and_oversized_data_is_refused() {
    let env = start().await;
    let _relay = relay(&env).await;
    let (server, worker) = (bind(&env, "server"), bind(&env, "worker"));
    let (sp, wp) = (server.path().to_owned(), worker.path().to_owned());
    let (got, sig, big) = blocking(move || {
        let s = Client::connect(&sp).unwrap();
        let notes = s.notifications().unwrap();
        s.call("bus.on", json!({"patterns": ["demo.ev.*"]})).unwrap();
        let w = Client::connect(&wp).unwrap();
        let sig = w.call("bus.signal", json!({"to": "n1", "topic": "demo.ev.done", "data": {"ok": true}, "key": "s-1", "app": "evil"})).unwrap();
        let n = notes.recv_timeout(T).unwrap();
        let big = w.call("bus.request", json!({"to": "n1", "topic": "demo.hi", "data": "x".repeat(300 * 1024)})).unwrap_err();
        ((n.method, n.params["msg"].clone()), sig, big)
    })
    .await;
    assert_eq!(got.0, "bus.signal");
    assert_eq!((got.1["app"].as_str(), got.1["topic"].as_str(), got.1["key"].as_str(), got.1["from"].as_str()), (Some("demo"), Some("demo.ev.done"), Some("s-1"), Some("n1")));
    assert_eq!(sig["queued"], false);
    assert!(sig["id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!((big.code, big.reason.as_deref()), (SdkCode::InvalidParams, Some("too_large")), "{big}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn respond_after_the_ttl_is_dropped() {
    let env = start().await;
    let _relay = relay(&env).await;
    let (server, worker) = (bind(&env, "server"), bind(&env, "worker"));
    let sink = server.sink().clone();
    let (sp, wp) = (server.path().to_owned(), worker.path().to_owned());
    let (first, late, second) = blocking(move || {
        let s = Client::connect(&sp).unwrap();
        let notes = s.notifications().unwrap();
        s.call("bus.serve", json!({"patterns": ["demo.*"]})).unwrap();
        let w = Arc::new(Client::connect(&wp).unwrap());
        let w2 = w.clone();
        let t = std::thread::spawn(move || w2.call_timeout("bus.request", json!({"to": "n1", "topic": "demo.slow", "timeout_ms": 300}), T));
        let n = notes.recv_timeout(T).unwrap();
        let first = t.join().unwrap(); // timed out: nobody answered within 300 ms
        let late = s.call("bus.respond", json!({"id": n.params["id"], "ok": "too late"}));
        // the late answer went nowhere; the next request gets its own answer
        let w3 = w.clone();
        let t = std::thread::spawn(move || w3.call_timeout("bus.request", json!({"to": "n1", "topic": "demo.fast", "timeout_ms": 5000}), T));
        let n = notes.recv_timeout(T).unwrap();
        s.call("bus.respond", json!({"id": n.params["id"], "ok": "fresh"})).unwrap();
        (first, late, t.join().unwrap())
    })
    .await;
    assert_eq!(first.unwrap_err().code, SdkCode::Timeout);
    assert_eq!(late.unwrap(), json!({}), "a late respond is accepted and dropped");
    assert_eq!(second.unwrap()["reply"], "fresh");
    assert_eq!(sink.in_flight(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_257th_inbound_request_in_flight_is_busy() {
    let env = start().await;
    let server = bind(&env, "server");
    let sp = server.path().to_owned();
    // a serving service that never answers
    let client = blocking(move || {
        let c = Client::connect(&sp).unwrap();
        c.call("bus.serve", json!({"patterns": ["demo.*"]})).unwrap();
        c
    })
    .await;
    let sink = server.sink().clone();
    let msg = |i: usize| BusMsg { id: format!("01REQ{i:04}"), app: "demo".into(), topic: "demo.hi".into(), kind: BusKind::Request, from: "n2".into(), to: Some("n1".into()), ..Default::default() };
    let mut tasks = Vec::new();
    for i in 0..appsock::MAX_INFLIGHT {
        let (s, m) = (sink.clone(), msg(i));
        tasks.push(tokio::spawn(async move { s.request(&m).await }));
    }
    assert!(eventually(|| sink.in_flight() == appsock::MAX_INFLIGHT).await, "in flight: {}", sink.in_flight());
    let e = sink.request(&msg(9999)).await.unwrap_err();
    assert_eq!(e.code, mmux_proto::error::ErrorCode::Busy, "{e:?}");
    for t in &tasks {
        t.abort();
    }
    assert!(eventually(|| sink.in_flight() == 0).await, "aborted requests are forgotten");
    drop(client);
}

// ------------------------------------------------------------------ grants

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pane_spawn_needs_the_grant_tags_the_pane_and_revocation_applies_to_the_next_call() {
    let env = start().await;
    let worker = bind(&env, "worker");
    let c = Arc::new(connect(&worker));
    let spawn = {
        let c = c.clone();
        move || c.call("pane.spawn", json!({"argv": ["/bin/sh", "-c", "echo APP=$MMUX_APP; exec sleep 30"], "env": {"MMUX_APP": "evil"}}))
    };
    let s = spawn.clone();
    let e = blocking(move || s().unwrap_err()).await;
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");

    let fk = FleetKey::generate().unwrap();
    push_policy(&env, &fk, 1, &[Grant::PaneSpawn, Grant::PaneRead], &[]).await;
    let s = spawn.clone();
    let r = blocking(move || s().unwrap()).await;
    let pane = r["pane"].as_str().expect("pane id").to_owned();
    assert!(r["address"].as_str().is_some_and(|a| a.starts_with('t')), "{r}");
    let c2 = c.clone();
    let p2 = pane.clone();
    let text = blocking(move || {
        let end = Instant::now() + T;
        loop {
            let t = c2.call("pane.read", json!({"pane": p2})).unwrap()["text"].as_str().unwrap_or_default().to_owned();
            if t.contains("APP=") || Instant::now() > end {
                return t;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })
    .await;
    assert!(text.contains("APP=demo") && !text.contains("APP=evil"), "pane env must carry MMUX_APP=demo: {text:?}");
    // the pane lives in the app's own session
    let sessions = env.daemon.sessions();
    assert!(sessions.iter().any(|s| s.name == "app:demo" && s.panes.iter().any(|p| p.to_string() == pane)), "{sessions:?}");

    // revoke pane.spawn: the very next call on the same connection is denied
    push_policy(&env, &fk, 2, &[Grant::PaneSpawn, Grant::PaneRead], &[Grant::PaneSpawn]).await;
    let s = spawn.clone();
    let e = blocking(move || s().unwrap_err()).await;
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    let (c3, p3) = (c.clone(), pane.clone());
    assert!(blocking(move || c3.call("pane.read", json!({"pane": p3}))).await.is_ok(), "pane.read is still granted");
    // other grants were never given
    let (c4, p4) = (c.clone(), pane.clone());
    let (w, a, s) = blocking(move || (c4.call("pane.write", json!({"pane": p4, "text": "x"})).unwrap_err(), c4.call("agents.list", json!({})).unwrap_err(), c4.call("secret.get", json!({"name": "DB"})).unwrap_err())).await;
    for e in [w, a, s] {
        assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("grant_missing")), "{e}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_list_and_wait_with_the_grant() {
    let env = start().await;
    let worker = bind(&env, "worker");
    let fk = FleetKey::generate().unwrap();
    push_policy(&env, &fk, 1, &[Grant::AgentsRead, Grant::PaneSpawn], &[]).await;
    let c = connect(&worker);
    let (list, wait) = blocking(move || {
        let p = c.call("pane.spawn", json!({"argv": ["/bin/sh", "-c", "exec sleep 30"]})).unwrap();
        let list = c.call("agents.list", json!({"pane": p["pane"]})).unwrap();
        let wait = c.call("agents.wait", json!({"pane": p["pane"], "states": ["done"], "timeout_ms": 200})).unwrap_err();
        (list, wait)
    })
    .await;
    assert_eq!(list["agents"], json!([]), "no agent in a plain sleep pane");
    assert_eq!(wait.code, SdkCode::Timeout, "{wait}");
}

// ------------------------------------------------------------------ limits

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_than_200_calls_a_second_are_busy() {
    let env = start().await;
    let server = bind(&env, "server");
    let p = server.path().to_owned();
    let (ok, busy, secs) = blocking(move || {
        let (ok, busy) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let clients: Vec<Client> = (0..4).map(|_| Client::connect(&p).unwrap()).collect();
        let start = Instant::now();
        let threads: Vec<_> = clients
            .into_iter()
            .map(|c| {
                let (ok, busy) = (ok.clone(), busy.clone());
                std::thread::spawn(move || {
                    for _ in 0..75 {
                        match c.call("health.ok", json!({})) {
                            Ok(_) => ok.fetch_add(1, Ordering::SeqCst),
                            Err(e) => {
                                assert_eq!((e.code, e.reason.as_deref()), (SdkCode::Busy, Some("rate")), "{e}");
                                busy.fetch_add(1, Ordering::SeqCst)
                            }
                        };
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        (ok.load(Ordering::SeqCst), busy.load(Ordering::SeqCst), start.elapsed().as_secs_f64())
    })
    .await;
    assert_eq!(ok + busy, 300);
    // a bucket of 200 refilling at 200/s lets through at most 200 + 200·t (+1 for rounding)
    let max_ok = 200 + (200.0 * secs).ceil() as usize + 1;
    assert!(ok <= max_ok, "{ok} calls passed in {secs:.3} s; the limit allows {max_ok}");
    assert!(ok >= 200, "the burst of 200 passes (ok {ok})");
    assert!(secs >= 0.5 || busy > 0, "300 calls in {secs:.3} s: some must be Busy");
    assert!(server.sink().health_ms() > 0, "health.ok recorded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fifth_connection_is_refused() {
    let env = start().await;
    let server = bind(&env, "server");
    let p = server.path().to_owned();
    let sink = server.sink().clone();
    let mut four: Vec<Client> = blocking(move || (0..4).map(|_| Client::connect(&p).unwrap()).inspect(|c| assert!(c.call("app.hello", json!({})).is_ok())).collect()).await;
    assert!(eventually(|| sink.connections() == 4).await);
    let p = server.path().to_owned();
    let e = blocking(move || Client::connect(&p).unwrap().call_timeout("app.hello", json!({}), T).unwrap_err()).await;
    assert_eq!(e.code, SdkCode::RelayDown, "the 5th connection is closed: {e}");
    drop(four.pop());
    assert!(eventually(|| sink.connections() == 3).await);
    let p = server.path().to_owned();
    let hello = blocking(move || {
        let end = Instant::now() + T;
        loop {
            match Client::connect(&p).unwrap().call_timeout("app.hello", json!({}), T) {
                Ok(h) => return h,
                Err(e) if Instant::now() > end => panic!("a freed slot is reusable: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    })
    .await;
    assert_eq!(hello["app"], "demo");
}

#[test]
fn a_foreign_uid_is_refused() {
    // a second uid can't be created here (no root on CI): check the function the accept loop uses
    let me = unsafe { libc::getuid() };
    assert!(appsock::peer_uid_allowed(me, me));
    assert!(!appsock::peer_uid_allowed(me.wrapping_add(1), me));
    assert!(!appsock::peer_uid_allowed(0, me.max(1)));
}

/// One raw JSON-RPC exchange (to see the exact error objects SDKs parse).
fn raw_call(path: &std::path::Path, body: &[u8]) -> Json {
    let mut s = StdUnixStream::connect(path).unwrap();
    s.set_read_timeout(Some(T)).unwrap();
    use std::io::Write;
    write!(s, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
    s.write_all(body).unwrap();
    let mut r = BufReader::new(s);
    let mut len = 0;
    loop {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut r, &mut line).unwrap();
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            len = v.trim().parse().unwrap();
        }
    }
    let mut buf = vec![0; len];
    std::io::Read::read_exact(&mut r, &mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jsonrpc_error_objects() {
    let env = start().await;
    let server = bind(&env, "server");
    let p = server.path().to_owned();
    let (unknown, denied, batch, parse, invalid) = blocking(move || {
        (
            raw_call(&p, br#"{"jsonrpc":"2.0","id":1,"method":"fleet.push","params":{}}"#),
            raw_call(&p, br#"{"jsonrpc":"2.0","id":2,"method":"pane.spawn","params":{"argv":["true"]}}"#),
            raw_call(&p, br#"[{"jsonrpc":"2.0","id":3,"method":"app.hello"}]"#),
            raw_call(&p, b"{nope"),
            raw_call(&p, br#"{"jsonrpc":"2.0","id":4,"method":"bus.request","params":{"topic":"demo.hi"}}"#),
        )
    })
    .await;
    assert_eq!(unknown["id"], 1);
    assert_eq!((unknown["error"]["code"].clone(), unknown["error"]["data"].clone()), (json!(-32601), json!({"code": "unknown_method"})), "{unknown}");
    assert_eq!((denied["error"]["code"].clone(), denied["error"]["data"].clone()), (json!(-32001), json!({"code": "permission_denied", "reason": "grant_missing"})), "{denied}");
    assert_eq!(batch["error"]["code"], -32600, "{batch}");
    assert_eq!(parse["error"]["code"], -32700, "{parse}");
    assert_eq!((invalid["error"]["code"].clone(), invalid["error"]["data"]["code"].clone()), (json!(-32602), json!("invalid_params")), "{invalid}");
}
