//! f49 agent sessions (harness/apps/CONTRACTS.md §17.1–17.3, 17.5, 17.6, §18): the
//! registry, tags, ordered events, human takeover, grants and remote control, on an
//! in-process daemon (`omarchy`) with temp HOME/XDG dirs. Agents are `sh` scripts that
//! emit OSC 7501; no real harness ever runs.
//!
//! ```text
//!  app socket demo/host ── agents.start{generic, args: [sh, -c, …]} ──► pane ── OSC 7501 ──► engine
//!  control socket (the user) ── agents.events / tag / release / pane.attach + INPUT frames
//!  "atlas" / "devbox-7" (machine keys held by the test) ── signed mmux.call ──► omarchy's sink
//! ```

mod common;

use std::{
    io::{BufRead, BufReader},
    os::unix::net::UnixStream,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::*;
use mmux_app_sdk::{AppError, Client, ErrorCode as AppCode};
use mmux_fleet::{msgsig::sign_msg, signed::sign_doc, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, MachineKey, Placement, RolePlacement, Roster, SignedDoc};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agent_session::{AgentEvent, AgentSession},
    error::ErrorCode,
    fleet::{m as fm, reason_of, FleetEnrollParams, FleetPushParams, FleetPushResult, MachineIdentity},
    methods::{m, PaneAttachParams},
    relay::{BusDeliverParams, BusKind, BusMsg, RelayAttachParams},
    RpcError,
};
use mmuxd::{
    apps::{
        appsock::{AppIdent, AppSocket},
        remotecall::TOPIC,
    },
    testclient::TestClient,
};
use serde_json::{json, Value as Json};

const ME: &str = "omarchy";
const APP: &str = "demo";

/// Every agent session grant (+ pane.read / pane.write to look at and type into panes).
fn all_grants() -> std::collections::BTreeSet<Grant> { [Grant::AgentsRead, Grant::AgentsSpawn, Grant::AgentsControl, Grant::AgentsApprove, Grant::AgentsTag, Grant::AgentsTools, Grant::PaneRead, Grant::PaneWrite].into() }

struct Fleet {
    fk: FleetKey,
    atlas: MachineKey,
    devbox: MachineKey,
}

impl Fleet {
    fn doc<T: serde::Serialize>(&self, kind: DocKind, v: u64, body: &T) -> SignedDoc { sign_doc(kind, v, body, &self.fk, v).unwrap() }
}

/// demo: host + worker on omarchy, caller on atlas and devbox-7.
fn placement() -> Placement {
    let rp = |n: &[&str]| RolePlacement { nodes: n.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true };
    let demo = AppPlacement { roles: [("caller".to_owned(), rp(&["atlas", "devbox-7"])), ("host".to_owned(), rp(&[ME])), ("worker".to_owned(), rp(&[ME]))].into(), ..Default::default() };
    let other = AppPlacement { roles: [("caller".to_owned(), rp(&["atlas"])), ("host".to_owned(), rp(&[ME]))].into(), ..Default::default() };
    Placement { apps: [(APP.to_owned(), demo), ("other".to_owned(), other)].into(), ..Default::default() }
}

/// demo holds every agents grant on omarchy (minus `revoked`); `other` holds only agents.read.
fn policy(revoked: &[Grant]) -> FleetPolicy {
    let demo = Consent {
        app: APP.into(),
        version: "1".into(),
        grants: [(ME.to_owned(), all_grants()), ("atlas".to_owned(), all_grants())].into(),
        revoked: revoked.iter().map(|g| (ME.to_owned(), g.clone())).collect(),
        ..Default::default()
    };
    let other = Consent { app: "other".into(), version: "1".into(), grants: [(ME.to_owned(), [Grant::AgentsRead].into())].into(), ..Default::default() };
    FleetPolicy { rules: vec![], consent: [(APP.to_owned(), demo), ("other".to_owned(), other)].into() }
}

async fn push(c: &mut TestClient, docs: &[SignedDoc]) {
    let r: FleetPushResult = c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.iter().map(|d| d.clone().into()).collect() }).await;
    assert!(r.docs.iter().all(|o| o.changed && o.error.is_none()), "push: {r:?}");
}

struct Setup {
    env: Env,
    c: TestClient,
    relay: TestClient,
    f: Fleet,
}

async fn setup_with(cfg: impl FnOnce(&mut mmuxd::Config)) -> Setup {
    let env = start_with(cfg).await;
    let mut c = env.client().await;
    let fk = FleetKey::generate().unwrap();
    let me: MachineIdentity = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: ME.into(), fleet_pub: fk.public().0.clone() }).await;
    let mut relay = env.client().await;
    let _ = relay.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: ME.into(), fabric: String::new() }).await;
    let (atlas, devbox) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let mach = |k: String, control: bool| Machine { sign_pub: k, control, ..Default::default() };
    let roster = Roster {
        fleet: fk.public().0.clone(),
        machines: [
            (ME.to_owned(), mach(me.sign_pub.clone(), false)),
            ("atlas".to_owned(), mach(atlas.public().0.clone(), false)),
            ("devbox-7".to_owned(), mach(devbox.public().0.clone(), false)),
            ("ctl".to_owned(), mach(MachineKey::generate().unwrap().public().0, true)),
        ]
        .into(),
    };
    let f = Fleet { fk, atlas, devbox };
    push(&mut c, &[f.doc(DocKind::Roster, 1, &roster), f.doc(DocKind::Placement, 1, &placement()), f.doc(DocKind::Policy, 1, &policy(&[]))]).await;
    Setup { env, c, relay, f }
}

async fn setup() -> Setup { setup_with(|_| {}).await }

/// An app socket on omarchy.
fn socket(env: &Env, app: &str, role: &str) -> AppSocket {
    let ident = AppIdent { app: app.into(), role: role.into(), node: ME.into(), version: "abcd1234".into(), ..Default::default() };
    AppSocket::bind(Arc::downgrade(&env.daemon), ident, &env.daemon.apps.socket_path(app, role)).unwrap()
}

/// One call on an app socket (the blocking SDK client on a blocking thread).
async fn app(sock: &AppSocket, method: &str, params: Json) -> Result<Json, AppError> {
    let (path, method) = (sock.path().to_owned(), method.to_owned());
    tokio::task::spawn_blocking(move || Client::connect(&path)?.call(&method, params)).await.unwrap()
}

async fn app_ok(sock: &AppSocket, method: &str, params: Json) -> Json { app(sock, method, params).await.unwrap_or_else(|e| panic!("{method}: {e}")) }

fn app_err(r: Result<Json, AppError>) -> (AppCode, Option<String>) {
    match r {
        Ok(v) => panic!("expected an error, got {v}"),
        Err(e) => (e.code, e.reason),
    }
}

/// One control-socket call (the user).
async fn user(c: &mut TestClient, method: &str, params: Json) -> Result<Json, RpcError> { c.call_raw(method, json_to_mp(&params)).await.unwrap().map(|v| mp_to_json(&v)) }

async fn user_ok(c: &mut TestClient, method: &str, params: Json) -> Json { user(c, method, params).await.unwrap_or_else(|e| panic!("{method}: {e:?}")) }

fn rpc_why(r: &Result<Json, RpcError>) -> (ErrorCode, Option<String>) {
    match r {
        Ok(v) => panic!("expected an error, got {v}"),
        Err(e) => (e.code, reason_of(e).map(str::to_owned)),
    }
}

/// A signed `mmux.call` from `from` (as its daemon would emit it).
fn call_msg(from: &str, key: &MachineKey, method: &str, params: Json) -> BusMsg {
    let data = json!({"op": "call", "role": "caller", "method": method, "params": params});
    let mut msg = BusMsg { id: ulid::Ulid::new().to_string(), app: APP.into(), topic: TOPIC.into(), kind: BusKind::Request, from: from.into(), to: Some(ME.into()), data: json_to_mp(&data), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() };
    sign_msg(&mut msg, key);
    msg
}

/// `{ok}` of a remote call, or its error.
async fn remote(relay: &mut TestClient, msg: BusMsg) -> Result<Json, RpcError> {
    let r = relay.call::<m::BusDeliver>(&BusDeliverParams { msg }).await.unwrap()?;
    let v = r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null);
    Ok(v.get("ok").cloned().unwrap_or(v))
}

/// A sh "agent": reports `state` over OSC 7501 then echoes what it is sent until EOF.
fn agent_argv(states: &[&str]) -> Json {
    let mut s = String::new();
    for st in states {
        s.push_str(&format!("printf '\\033]7501;state={st}:app=shagent\\007'; sleep 0.4; "));
    }
    s.push_str("while IFS= read -r l; do echo \"got:$l\"; done");
    json!(["/bin/sh", "-c", s])
}

async fn wait_for<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let end = tokio::time::Instant::now() + T;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// The user's replay of a session's events.
async fn events(c: &mut TestClient, id: &str, since: u64) -> Vec<AgentEvent> {
    let r = user_ok(c, "agents.events", json!({"session": id, "since_seq": since})).await;
    serde_json::from_value(r["events"].clone()).unwrap()
}

fn kinds(evs: &[AgentEvent]) -> Vec<String> {
    evs.iter()
        .map(|e| {
            let j = serde_json::to_value(e).unwrap();
            match j["kind"].as_str().unwrap() {
                "state" => format!("state:{}:{}", j["state"].as_str().unwrap(), j["source"].as_str().unwrap()),
                "mode" => format!("mode:{}", j["mode"].as_str().unwrap()),
                k => k.to_owned(),
            }
        })
        .collect()
}

/// An NDJSON stream socket from the daemon (`{stream, path}`), read on a blocking thread.
struct Lines(Arc<Mutex<BufReader<UnixStream>>>);

impl Lines {
    fn open(path: &str) -> Lines {
        let s = UnixStream::connect(Path::new(path)).unwrap();
        s.set_read_timeout(Some(T)).unwrap();
        Lines(Arc::new(Mutex::new(BufReader::new(s))))
    }

    async fn next(&self) -> Json {
        let r = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            let n = r.lock().unwrap().read_line(&mut line).expect("stream line within the timeout");
            assert!(n > 0, "stream ended");
            serde_json::from_str::<Json>(&line).unwrap()
        })
        .await
        .unwrap()
    }

    async fn take(&self, n: usize) -> Vec<Json> {
        let mut v = Vec::new();
        for _ in 0..n {
            v.push(self.next().await);
        }
        v
    }
}

fn seqs(v: &[Json]) -> Vec<u64> { v.iter().map(|e| e["seq"].as_u64().unwrap()).collect() }

/// start → record + `started` + state events in order (sources: daemon, osc); a replay
/// from since_seq; two stream subscribers see the same events in the same order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_events_replay_and_two_subscribers() {
    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let rec: AgentSession = serde_json::from_value(app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&["working", "done"]), "tags": {"job": "7"}})).await).unwrap();
    assert!(rec.id.as_str().starts_with("as-"), "{rec:?}");
    assert_eq!((rec.harness.as_str(), rec.node.as_str(), rec.started_by.kind.as_str()), ("generic", ME, "app"));
    assert_eq!(rec.controller.as_ref().map(|c| (c.app.as_str(), c.role.as_str(), c.node.as_str())), Some((APP, "host", ME)));
    assert_eq!(rec.tags.get("demo/job").map(String::as_str), Some("7"), "app tags are namespaced: {:?}", rec.tags);
    assert_eq!(rec.argv_hint, "sh -c", "program + flags only");
    let id = rec.id.to_string();

    let evs = wait_for("started, working, done", async || {
        let e = events(&mut s.c, &id, 0).await;
        (e.len() >= 3).then_some(e)
    })
    .await;
    assert_eq!(kinds(&evs)[..3], ["started", "state:working:osc", "state:done:osc"], "{evs:?}");
    assert_eq!(evs.iter().map(|e| e.seq).collect::<Vec<_>>()[..3], [1, 2, 3]);
    let got = user_ok(&mut s.c, "agents.sessions.get", json!({"session": id})).await;
    assert_eq!((got["state"].as_str(), got["seq"].as_u64()), (Some("done"), Some(3)), "{got}");
    // replay from since_seq
    assert_eq!(events(&mut s.c, &id, 2).await.iter().map(|e| e.seq).collect::<Vec<_>>(), [3]);

    // two stream subscribers (app socket agents.events): replay from 1, then live, same order
    let a = app_ok(&host, "agents.events", json!({"session": id, "since_seq": 1})).await;
    let b = app_ok(&host, "agents.events", json!({"session": id, "since_seq": 1})).await;
    let (la, lb) = (Lines::open(a["path"].as_str().unwrap()), Lines::open(b["path"].as_str().unwrap()));
    assert_eq!(seqs(&la.take(2).await), [2, 3]);
    assert_eq!(seqs(&lb.take(2).await), [2, 3]);
    // live: tags from two callers, interleaved
    let worker = socket(&s.env, APP, "worker");
    let (h, w) = (host.path().to_owned(), worker.path().to_owned());
    let id2 = id.clone();
    let writers = tokio::task::spawn_blocking(move || {
        let (ch, cw) = (Client::connect(&h).unwrap(), Client::connect(&w).unwrap());
        for i in 0..10 {
            ch.call("agents.tag", json!({"session": id2, "set": {format!("h{i}"): "1"}})).unwrap();
            cw.call("agents.tag", json!({"session": id2, "set": {format!("w{i}"): "1"}})).unwrap();
        }
    });
    let (ea, eb) = (la.take(20).await, lb.take(20).await);
    writers.await.unwrap();
    assert_eq!(seqs(&ea), (4..24).collect::<Vec<u64>>(), "contiguous, in order");
    assert_eq!(ea, eb, "both subscribers saw the same events in the same order");
    assert!(ea.iter().all(|e| e["kind"] == "tagged" && e["source"] == "daemon"));
    drop((host, worker));
}

/// A hand-started agent is listed as `detected`; user and app tags (namespaced); an app
/// can't remove the user's or another app's tags; filters; tags survive a daemon restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn detected_sessions_tags_filters_and_restart() {
    let mut s = setup().await;
    let sid = session(&mut s.c, None).await;
    let script = "printf '\\033]7501;state=working:app=handmade\\007'; exec cat";
    let pane = spawn(&mut s.c, sid, sh(script), (80, 24)).await.pane.id;
    let rec = wait_for("a detected session", async || {
        let l = user_ok(&mut s.c, "agents.sessions.list", json!({})).await;
        serde_json::from_value::<Vec<AgentSession>>(l).unwrap().into_iter().find(|r| r.pane == pane && r.state.as_str() == "working")
    })
    .await;
    assert_eq!((rec.started_by.kind.as_str(), rec.harness.as_str(), rec.controller.is_none()), ("detected", "handmade", true), "{rec:?}");
    let id = rec.id.to_string();

    // the user tags (bare keys, even one that looks like another app's namespace)
    let t = user_ok(&mut s.c, "agents.tag", json!({"session": id, "set": {"team": "blue", "other/k": "x"}})).await;
    assert_eq!(t["tags"], json!({"team": "blue", "other/k": "x"}));
    // the app tags: prefixed; its removes only touch its own namespace
    let host = socket(&s.env, APP, "host");
    let t = app_ok(&host, "agents.tag", json!({"session": id, "set": {"k": "1"}, "remove": ["team", "other/k"]})).await;
    assert_eq!(t["tags"], json!({"team": "blue", "other/k": "x", "demo/k": "1"}), "user and other-app tags stay");
    let t = app_ok(&host, "agents.tag", json!({"session": id, "remove": ["k"]})).await;
    assert_eq!(t["tags"], json!({"team": "blue", "other/k": "x"}));
    app_ok(&host, "agents.tag", json!({"session": id, "set": {"k": "2"}})).await;
    // bad keys
    let (code, why) = app_err(app(&host, "agents.tag", json!({"session": id, "set": {"Bad Key": "1"}})).await);
    assert_eq!((code, why.as_deref()), (AppCode::InvalidParams, Some("bad_tag")));
    // the user removes anything
    let t = user_ok(&mut s.c, "agents.tag", json!({"session": id, "remove": ["other/k"]})).await;
    assert_eq!(t["tags"], json!({"team": "blue", "demo/k": "2"}));

    // filters (AND), from the app and from the user
    let ids = |v: Json| -> Vec<String> { v.as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect() };
    assert_eq!(ids(app_ok(&host, "agents.sessions.list", json!({"tags": {"demo/k": "*"}})).await), vec![id.clone()]);
    assert_eq!(ids(app_ok(&host, "agents.sessions.list", json!({"tags": {"team": "blue"}, "harness": "handmade", "state": "working", "started_by": "detected", "node": ME})).await), vec![id.clone()]);
    assert!(ids(app_ok(&host, "agents.sessions.list", json!({"tags": {"team": "red"}})).await).is_empty());
    assert!(ids(user_ok(&mut s.c, "agents.sessions.list", json!({"harness": "claude"})).await).is_empty());
    assert!(ids(user_ok(&mut s.c, "agents.sessions.list", json!({"state": "idle", "tags": {"team": "*"}})).await).is_empty());
    assert!(ids(user_ok(&mut s.c, "agents.sessions.list", json!({"controller_app": APP})).await).is_empty());
    drop(host);

    // restart: a second daemon on the same state dir reads the record back
    let mut cfg = config(s.env.dir.path());
    cfg.socket = s.env.dir.path().join("run/mmuxd2.sock");
    cfg.persist = false; // no pane journal: the first daemon's panes are not restored here
    let sock2 = cfg.socket.clone();
    let d2 = mmuxd::Daemon::new(cfg);
    let l = mmuxd::server::bind(&sock2).unwrap();
    tokio::spawn(mmuxd::server::serve(d2.clone(), l));
    let mut c2 = TestClient::connect(&sock2).await.unwrap();
    c2.hello().await.unwrap();
    let back = user_ok(&mut c2, "agents.sessions.get", json!({"session": id})).await;
    assert_eq!(back["tags"], json!({"team": "blue", "demo/k": "2"}), "tags survive a restart: {back}");
    assert_eq!(back["started_by"]["kind"], "detected");
    // its pane is not on the new daemon: the session ends there
    let exited = wait_for("the restored session is exited", async || {
        let r = user_ok(&mut c2, "agents.sessions.get", json!({"session": id})).await;
        r.get("exited").is_some().then_some(r)
    })
    .await;
    assert_eq!(exited["tags"], json!({"team": "blue", "demo/k": "2"}));
}

/// The terminal's own replies (focus in/out once the agent asks for focus reports, a cursor position
/// report, a colour reply) are not a person typing: the session stays the app's. Showing an agent's
/// pane (it gains focus: `CSI I`) used to take it over, so the app could no longer answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_reports_are_not_a_human_takeover() {
    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let (id, pane) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());
    let mut human = s.env.client().await;
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
    human.credit(att.channel, human.window).await.unwrap();
    for b in [&b"\x1b[I"[..], b"\x1b[O\x1b[I", b"\x1b[24;80R", b"\x1b]11;rgb:1e1e/2020/2a2a\x07"] {
        human.input(att.channel, b).await.unwrap();
    }
    // a marker the agent echoes, so every report above has reached the daemon
    app_ok(&host, "agents.send", json!({"session": id, "text": "after the reports"})).await;
    let r = user_ok(&mut s.c, "agents.sessions.get", json!({"session": id})).await;
    assert_eq!(r["mode"], "auto", "{r}");
    let k = kinds(&events(&mut s.c, &id, 0).await);
    assert!(!k.iter().any(|k| k == "human_input" || k == "mode:human"), "{k:?}");
    // a real key still is
    human.input(att.channel, b"x").await.unwrap();
    wait_for("mode human", async || (user_ok(&mut s.c, "agents.sessions.get", json!({"session": id})).await["mode"] == "human").then_some(())).await;
}

/// Human keystroke → human_input + mode human; app send → Busy human_has_control; the user
/// releases → app send works; yield = continue keeps app control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn human_takeover_and_release() {
    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let (id, pane) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());
    app_ok(&host, "agents.send", json!({"session": id, "text": "one"})).await;

    // a human client attaches and types
    let mut human = s.env.client().await;
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
    human.credit(att.channel, human.window).await.unwrap();
    human.input(att.channel, b"typed by a human\r").await.unwrap();
    let r = wait_for("mode human", async || {
        let r = user_ok(&mut s.c, "agents.sessions.get", json!({"session": id})).await;
        (r["mode"] == "human").then_some(r)
    })
    .await;
    assert_eq!(r["mode"], "human");
    let k = kinds(&events(&mut s.c, &id, 0).await);
    let (hi, mi) = (k.iter().position(|k| k == "human_input").expect("human_input"), k.iter().position(|k| k == "mode:human").expect("mode"));
    assert!(hi < mi, "{k:?}");
    assert!(k.contains(&"prompt".to_owned()), "the app's send is a prompt event: {k:?}");

    // the app is refused while the human has control
    let (code, why) = app_err(app(&host, "agents.send", json!({"session": id, "text": "two"})).await);
    assert_eq!((code, why.as_deref()), (AppCode::Busy, Some("human_has_control")));
    let (code, why) = app_err(app(&host, "agents.interrupt", json!({"session": id})).await);
    assert_eq!((code, why.as_deref()), (AppCode::Busy, Some("human_has_control")));
    // apps cannot release; the user can
    let (code, _) = app_err(app(&host, "agents.release", json!({"session": id})).await);
    assert_eq!(code, AppCode::UnknownMethod, "agents.release is not an app socket method");
    let r = user_ok(&mut s.c, "agents.release", json!({"session": id})).await;
    assert_eq!(r["mode"], "auto");
    app_ok(&host, "agents.send", json!({"session": id, "text": "three"})).await;
    let k = kinds(&events(&mut s.c, &id, 0).await);
    assert_eq!(k.iter().filter(|k| *k == "prompt").count(), 2, "{k:?}");
    assert!(k.ends_with(&["mode:auto".into(), "prompt".into()]), "{k:?}");
    // the pane got the app's lines and the human's
    let text = wait_for("the agent echoed", async || {
        let t = app_ok(&host, "pane.read", json!({"pane": pane})).await.get("text").and_then(Json::as_str).map(str::to_owned).unwrap_or_default();
        (t.contains("got:one") && t.contains("got:typed by a human") && t.contains("got:three")).then_some(t)
    })
    .await;
    assert!(!text.contains("got:two"));

    // yield = continue: the human's mode is reported, the app keeps control
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[]), "yield": "continue"})).await;
    let (id2, pane2) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());
    assert_eq!(rec["yield"], "continue");
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane2.parse().unwrap(), resume_seq: None }).await;
    human.credit(att.channel, human.window).await.unwrap();
    human.input(att.channel, b"x\r").await.unwrap();
    wait_for("mode human (continue)", async || (user_ok(&mut s.c, "agents.sessions.get", json!({"session": id2})).await["mode"] == "human").then_some(())).await;
    app_ok(&host, "agents.send", json!({"session": id2, "text": "still mine"})).await;
    // app pane.write is not human input
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let id3 = rec["id"].as_str().unwrap().to_owned();
    app_ok(&host, "pane.write", json!({"pane": rec["pane"], "text": "from the app\r"})).await;
    app_ok(&host, "agents.send", json!({"session": id3, "text": "ok"})).await;
    assert_eq!(user_ok(&mut s.c, "agents.sessions.get", json!({"session": id3})).await["mode"], "auto");
    // stop ends the agent: exited{code} (the pane was the session's)
    app_ok(&host, "agents.stop", json!({"session": id3})).await;
    let r = wait_for("exited", async || {
        let r = user_ok(&mut s.c, "agents.sessions.get", json!({"session": id3})).await;
        r.get("exited").is_some().then_some(r)
    })
    .await;
    assert!(r["exited"].is_object(), "{r}");
    let (code, why) = app_err(app(&host, "agents.send", json!({"session": id3, "text": "late"})).await);
    assert_eq!((code, why.as_deref()), (AppCode::NotFound, Some("exited")));
}

/// After `agents.human_idle_ms` without human input (and the agent not working) control goes back to auto.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn human_idle_gives_control_back() {
    let mut s = setup_with(|c| c.daemon.agent_sessions.human_idle_ms = 300).await;
    let host = socket(&s.env, APP, "host");
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let (id, pane) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());
    let mut human = s.env.client().await;
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
    human.input(att.channel, b"hi\r").await.unwrap();
    wait_for("mode human then auto", async || {
        let k = kinds(&events(&mut s.c, &id, 0).await);
        k.ends_with(&["mode:human".into(), "mode:auto".into()]).then_some(())
    })
    .await;
    app_ok(&host, "agents.send", json!({"session": id, "text": "back to the app"})).await;
}

/// Only the controller {app, role, node} steers a session; grants are checked; another node
/// lists and controls sessions here through mmux.call (and is denied without the grant here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn controllers_grants_and_remote_control() {
    let mut s = setup().await;
    let (host, worker, other) = (socket(&s.env, APP, "host"), socket(&s.env, APP, "worker"), socket(&s.env, "other", "host"));
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let id = rec["id"].as_str().unwrap().to_owned();

    // same app, another role: not the controller
    for (method, params) in [("agents.send", json!({"session": id, "text": "x"})), ("agents.interrupt", json!({"session": id})), ("agents.stop", json!({"session": id})), ("agents.detach", json!({"session": id})), ("agents.attach", json!({"session": id}))] {
        let (code, why) = app_err(app(&worker, method, params).await);
        assert_eq!((code, why.as_deref()), (AppCode::PermissionDenied, Some("not_controller")), "{method}");
    }
    // generic has no approve key; the controller gets not_supported
    let (code, why) = app_err(app(&host, "agents.approve", json!({"session": id, "id": "p1"})).await);
    assert_eq!((code, why.as_deref()), (AppCode::InvalidParams, Some("not_supported")));
    app_ok(&host, "agents.tools.add", json!({"session": id, "tools": []})).await; // f54: agents.tools.* filled (was todo_f54)
    assert_eq!(app_err(app(&worker, "agents.tools.add", json!({"session": id, "tools": []})).await).1.as_deref(), Some("not_controller")); // f54
    // `other` holds agents.read only
    assert!(app_ok(&other, "agents.sessions.list", json!({})).await.as_array().is_some_and(|a| !a.is_empty()));
    let (code, why) = app_err(app(&other, "agents.start", json!({"harness": "generic", "args": ["true"]})).await);
    assert_eq!((code, why.as_deref()), (AppCode::PermissionDenied, Some("grant_missing")));
    let (code, why) = app_err(app(&other, "agents.tag", json!({"session": id, "set": {"a": "b"}})).await);
    assert_eq!((code, why.as_deref()), (AppCode::PermissionDenied, Some("grant_missing")));
    // detach hands it over: the worker attaches and steers
    app_ok(&host, "agents.detach", json!({"session": id})).await;
    let r = app_ok(&worker, "agents.attach", json!({"session": id})).await;
    assert_eq!(r["controller"], json!({"app": APP, "role": "worker", "node": ME}));
    app_ok(&worker, "agents.send", json!({"session": id, "text": "hi"})).await;
    let (code, why) = app_err(app(&host, "agents.send", json!({"session": id, "text": "x"})).await);
    assert_eq!((code, why.as_deref()), (AppCode::PermissionDenied, Some("not_controller")));

    // atlas lists and controls sessions on omarchy through mmux.call
    let list = remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.sessions.list", json!({}))).await.unwrap();
    assert!(list.as_array().unwrap().iter().any(|r| r["id"] == id.as_str()), "{list}");
    let r = remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.start", json!({"harness": "generic", "args": agent_argv(&["working"])}))).await.unwrap();
    let rid = r["id"].as_str().unwrap().to_owned();
    assert_eq!(r["controller"], json!({"app": APP, "role": "caller", "node": "atlas"}), "the controller's node is the caller's");
    assert_eq!(r["node"], ME, "the session runs here");
    remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.send", json!({"session": rid, "text": "from atlas"}))).await.unwrap();
    // same app and role on another node: not the controller
    let r = remote(&mut s.relay, call_msg("devbox-7", &s.f.devbox, "agents.send", json!({"session": rid, "text": "x"}))).await;
    assert_eq!(rpc_why(&r), (ErrorCode::PermissionDenied, Some("not_controller".into())));
    // nor may atlas steer the worker's session
    let r = remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.send", json!({"session": id, "text": "x"}))).await;
    assert_eq!(rpc_why(&r), (ErrorCode::PermissionDenied, Some("not_controller".into())));
    // a remote subscription: replay of the atlas session, pulled in order
    let sub = remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.events", json!({"session": rid}))).await.unwrap();
    let sub = sub["sub"].as_str().unwrap_or_else(|| panic!("no sub: {sub}")).to_owned();
    let got = wait_for("remote events", async || {
        let data = json!({"op": "next", "sub": sub, "after": 0, "wait_ms": 500});
        let mut msg = call_msg("atlas", &s.f.atlas, "", json!({}));
        msg.data = json_to_mp(&data);
        msg.sig.clear();
        sign_msg(&mut msg, &s.f.atlas);
        let r = remote(&mut s.relay, msg).await.unwrap();
        let k: Vec<String> = r["events"].as_array().unwrap().iter().map(|e| e["data"]["kind"].as_str().unwrap().to_owned()).collect();
        k.contains(&"prompt".to_owned()).then_some(k)
    })
    .await;
    assert_eq!(got[0], "started", "{got:?}");

    // revoke agents.control on omarchy: denied locally and from atlas (checked here)
    let v2 = s.f.doc(DocKind::Policy, 2, &policy(&[Grant::AgentsControl]));
    push(&mut s.c, &[v2]).await;
    let (code, why) = app_err(app(&worker, "agents.send", json!({"session": id, "text": "x"})).await);
    assert_eq!((code, why.as_deref()), (AppCode::PermissionDenied, Some("grant_missing")));
    let r = remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.send", json!({"session": rid, "text": "x"}))).await;
    assert_eq!(rpc_why(&r), (ErrorCode::PermissionDenied, Some("grant_missing_on_target".into())));
    // reading still works
    assert!(remote(&mut s.relay, call_msg("atlas", &s.f.atlas, "agents.sessions.get", json!({"session": rid}))).await.is_ok());
    // the user always may (control socket)
    user_ok(&mut s.c, "agents.send", json!({"session": rid, "text": "the user"})).await;
    drop((host, worker, other));
}

/// The control node (the user, remotely) uses `mmux.agents.<method>`; anyone else is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_node_topics_are_the_users() {
    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&[])})).await;
    let id = rec["id"].as_str().unwrap().to_owned();
    let msg = |from: &str, app: &str, topic: &str, data: Json| BusMsg { id: ulid::Ulid::new().to_string(), app: app.into(), topic: topic.into(), kind: BusKind::Request, from: from.into(), to: Some(ME.into()), data: json_to_mp(&data), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() };
    let deliver = async |relay: &mut TestClient, m: BusMsg| relay.call::<m::BusDeliver>(&BusDeliverParams { msg: m }).await.unwrap().map(|r| r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null));
    // relay-mac: unsigned messages are accepted with `from` = the arrival node... so the control
    // node is "ctl" only when it really is: from atlas → refused
    let r = deliver(&mut s.relay, msg("atlas", "", "mmux.agents.sessions.list", json!({}))).await;
    assert_eq!(rpc_why(&r).0, ErrorCode::PermissionDenied, "{r:?}");
    let r = deliver(&mut s.relay, msg("ctl", APP, "mmux.agents.sessions.list", json!({}))).await;
    assert_eq!(rpc_why(&r).0, ErrorCode::PermissionDenied, "apps use mmux.call: {r:?}");
    let l = deliver(&mut s.relay, msg("ctl", "", "mmux.agents.sessions.list", json!({}))).await.unwrap();
    assert!(l.as_array().unwrap().iter().any(|r| r["id"] == id.as_str()), "{l}");
    deliver(&mut s.relay, msg("ctl", "", "mmux.agents.send", json!({"session": id, "text": "from the mac"}))).await.unwrap();
    drop(host);
}

/// No prompt, sent text or tag value reaches any log line at debug, nor any event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_prompt_or_tool_text_in_logs() {
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let buf = Buf::default();
    let w = buf.clone();
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_ansi(false).with_writer(move || w.clone()).finish();
    tracing::subscriber::set_global_default(sub).expect("the only subscriber in this test process");

    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let rec = app_ok(&host, "agents.start", json!({"harness": "generic", "args": agent_argv(&["working"]), "prompt": "SECRET-PROMPT-1", "tags": {"t": "SECRET-TAG-3"}})).await;
    let id = rec["id"].as_str().unwrap().to_owned();
    app_ok(&host, "agents.send", json!({"session": id, "text": "SECRET-SEND-2"})).await;
    user_ok(&mut s.c, "agents.send", json!({"session": id, "text": "SECRET-SEND-4"})).await;
    let evs = wait_for("prompt events and the agent's echo", async || {
        let e = events(&mut s.c, &id, 0).await;
        let t = app_ok(&host, "pane.read", json!({"pane": rec["pane"]})).await["text"].as_str().unwrap_or_default().to_owned();
        (e.iter().filter(|e| matches!(e.kind, mmux_proto::agent_session::EventKind::Prompt { .. })).count() == 3 && t.contains("got:SECRET-SEND-4")).then_some(e)
    })
    .await;
    let lens: Vec<u64> = evs.iter().filter_map(|e| if let mmux_proto::agent_session::EventKind::Prompt { text_len, .. } = e.kind { Some(text_len) } else { None }).collect();
    assert_eq!(lens, [15, 13, 13], "lengths only");
    assert!(!serde_json::to_string(&evs).unwrap().contains("SECRET-PROMPT") && !serde_json::to_string(&evs).unwrap().contains("SECRET-SEND"));
    let logs = String::from_utf8_lossy(&buf.0.lock().unwrap()).into_owned();
    assert!(logs.contains("agent.event") && logs.contains("agent session started"), "debug lines were captured: {} bytes", logs.len());
    for secret in ["SECRET-PROMPT-1", "SECRET-SEND-2", "SECRET-TAG-3", "SECRET-SEND-4"] {
        assert!(!logs.contains(secret), "{secret} in a log line:\n{}", logs.lines().filter(|l| l.contains(secret)).collect::<Vec<_>>().join("\n"));
    }
    drop(host);
}

/// GH #20: an app's per-job session (`agents.start({session_name})` → `app:<app>/<name>`) ends
/// when its last pane exits (on its own or by `agents.stop`), with the same `session.changed`
/// (no session) as `session.kill`; the app's shared `app:<app>` session and a user session keep
/// their exited pane and stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_session_ends_with_its_last_pane() {
    let mut s = setup().await;
    let mut ev = s.env.client().await;
    subscribe(&mut ev, &["session.changed", "pane.exited"]).await;
    let host = socket(&s.env, APP, "host");
    let dir = tmpdir();
    // an agent that exits once the test creates `<dir>/<name>`
    let until = |name: &str| {
        let f = dir.path().join(name);
        json!(["/bin/sh", "-c", format!("while [ ! -e '{}' ]; do sleep 0.05; done", f.display())])
    };
    let start = async |params: Json| -> AgentSession { serde_json::from_value(app_ok(&host, "agents.start", params).await).unwrap() };
    let job = start(json!({"harness": "generic", "args": until("job-1"), "session_name": "job-1"})).await;
    let job2 = start(json!({"harness": "generic", "args": agent_argv(&[]), "session_name": "job-2"})).await;
    let shared = start(json!({"harness": "generic", "args": until("shared")})).await;
    let mine = session(&mut s.c, None).await;
    let my_pane = spawn(&mut s.c, mine, sh("exit 0"), (80, 24)).await.pane.id;
    let list = async |c: &mut TestClient| c.ok::<m::SessionList>(&mmux_proto::methods::Empty {}).await.sessions;
    let by_name = |l: &[mmux_proto::model::Session], n: &str| l.iter().find(|x| x.name == n).cloned();
    let l = list(&mut s.c).await;
    let job_sid = by_name(&l, "app:demo/job-1").unwrap_or_else(|| panic!("the job's session: {l:?}")).id;
    assert!(by_name(&l, "app:demo/job-2").is_some_and(|x| x.panes == [job2.pane]), "{l:?}");
    let shared_sid = by_name(&l, "app:demo").unwrap_or_else(|| panic!("the app's shared session: {l:?}")).id;

    // the job's agent exits on its own: its session goes, and clients hear it ended
    std::fs::write(dir.path().join("job-1"), "").unwrap();
    wait_for("the job's session to end", async || by_name(&list(&mut s.c).await, "app:demo/job-1").is_none().then_some(())).await;
    assert!(ev.wait_until(T, |c| c.has_event("session.changed", |e| e.decode::<mmux_proto::events::t::SessionChanged>().is_ok_and(|d| d.id == job_sid && d.session.is_none()))).await, "session.changed without a session for {job_sid}");
    let got = user_ok(&mut s.c, "agents.sessions.get", json!({"session": job.id.to_string()})).await;
    assert!(got["exited"].is_object(), "the agent session is exited: {got}");
    // stopping the other job's agent (its pane is removed) ends that session too
    app_ok(&host, "agents.stop", json!({"session": job2.id.to_string()})).await;
    wait_for("the second job's session to end", async || by_name(&list(&mut s.c).await, "app:demo/job-2").is_none().then_some(())).await;

    // the shared session and the user's session keep their exited panes
    std::fs::write(dir.path().join("shared"), "").unwrap();
    wait_for("the shared agent's exit", async || (user_ok(&mut s.c, "agents.sessions.get", json!({"session": shared.id.to_string()})).await["exited"].is_object()).then_some(())).await;
    use mmux_proto::events::t::PaneExited;
    assert!(ev.wait_until(T, |c| has::<PaneExited>(c, my_pane, |_| true) && has::<PaneExited>(c, shared.pane, |_| true)).await, "the user's and the shared agent's panes exited");
    let l = list(&mut s.c).await;
    assert!(l.iter().any(|x| x.id == shared_sid && x.panes == [shared.pane]), "the shared session stays: {l:?}");
    assert!(l.iter().any(|x| x.id == mine && x.panes == [my_pane]), "the user's session stays: {l:?}");
    drop(host);
}

/// Start-of-session context: an app with `agents.tools` sets what a new agent on this machine should
/// know; the user's hooks read it (`agents.context.get`); an app without the grant can't set it, an
/// app can't read it, the user can't set it; "" clears; too long is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_context_is_set_by_apps_and_read_by_the_hooks() {
    let mut s = setup().await;
    let host = socket(&s.env, APP, "host");
    let get = |v: Json| v["text"].as_str().unwrap_or_default().to_owned();
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({})).await), "", "nothing set yet");
    app_ok(&host, "agents.context.set", json!({"text": "  this machine works on project Alpha  "})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({})).await), "this machine works on project Alpha");
    // `other` holds only agents.read: refused by the method table
    let other = socket(&s.env, "other", "host");
    let (code, _) = app_err(app(&other, "agents.context.set", json!({"text": "x"})).await);
    assert_eq!(code, AppCode::PermissionDenied);
    // apps never read it (it is the user's hooks'); the user never sets it
    let (code, _) = app_err(app(&host, "agents.context.get", json!({})).await);
    assert!(matches!(code, AppCode::PermissionDenied | AppCode::UnknownMethod | AppCode::NotFound), "{code:?}");
    assert!(user(&mut s.c, "agents.context.set", json!({"text": "x"})).await.is_err());
    // too long: refused, the old text stays
    let (code, _) = app_err(app(&host, "agents.context.set", json!({"text": "y".repeat(4001)})).await);
    assert_eq!(code, AppCode::InvalidParams);
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({})).await), "this machine works on project Alpha");
    // "" clears
    app_ok(&host, "agents.context.set", json!({"text": ""})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({})).await), "");

    // per dir: an app may also hold one entry per dir (e.g. a git worktree per project); a session
    // gets, per app, the entry with the longest dir holding its cwd, else the app's machine-wide one
    let tmp = tempfile::Builder::new().prefix("ctx").tempdir_in("/tmp").unwrap();
    let (alpha, beta) = (tmp.path().join("wt/alpha"), tmp.path().join("wt/beta"));
    for d in [&alpha, &beta, &alpha.join("src/deep")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let at = |p: &std::path::Path| json!({"cwd": p.to_str().unwrap()});
    app_ok(&host, "agents.context.set", json!({"text": "demo: this machine works on alpha and beta; cd into one"})).await;
    app_ok(&host, "agents.context.set", json!({"text": "demo: you are in alpha", "cwd": alpha.to_str().unwrap()})).await;
    app_ok(&host, "agents.context.set", json!({"text": "demo: you are in beta", "cwd": format!("{}/", beta.display())})).await;
    app_ok(&host, "agents.context.set", json!({"text": "demo: alpha's src", "cwd": alpha.join("src").to_str().unwrap()})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({})).await), "demo: this machine works on alpha and beta; cd into one", "no cwd: machine-wide");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&alpha)).await), "demo: you are in alpha");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&alpha.join("src/deep"))).await), "demo: alpha's src", "the longest dir wins");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&beta)).await), "demo: you are in beta", "a trailing / is the same dir");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(tmp.path())).await), "demo: this machine works on alpha and beta; cd into one", "outside every dir: machine-wide");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", json!({"cwd": format!("{}/wt/alphabet", tmp.path().display())})).await), "demo: this machine works on alpha and beta; cd into one", "a name prefix is not a parent");
    // the same dir by another path (/tmp is /private/tmp on macOS): canonical on both sides
    if let Ok(real) = std::fs::canonicalize(&beta) {
        assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&real)).await), "demo: you are in beta");
    }
    let (code, _) = app_err(app(&host, "agents.context.set", json!({"text": "x", "cwd": "relative/dir"})).await);
    assert_eq!(code, AppCode::InvalidParams);
    // another app with the grant: its own entries, joined after demo's; demo's keys don't touch it
    let mut pol = policy(&[]);
    pol.consent.get_mut("other").unwrap().grants.insert(ME.to_owned(), [Grant::AgentsRead, Grant::AgentsTools].into());
    push(&mut s.c, &[s.f.doc(DocKind::Policy, 2, &pol)]).await;
    app_ok(&other, "agents.context.set", json!({"text": "other: beta notes", "cwd": beta.to_str().unwrap()})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&beta)).await), "demo: you are in beta\n\nother: beta notes");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&alpha)).await), "demo: you are in alpha", "other has no entry for alpha and no machine-wide one");
    // "" clears one key: beta's entry goes, demo falls back to its machine-wide one there
    app_ok(&host, "agents.context.set", json!({"text": "", "cwd": beta.to_str().unwrap()})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&beta)).await), "demo: this machine works on alpha and beta; cd into one\n\nother: beta notes");
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&alpha)).await), "demo: you are in alpha", "the other keys stay");
    // at most 32 entries per app (machine-wide included); a key it holds can still change
    for i in 0..29 {
        let d = tmp.path().join(format!("many/{i}"));
        app_ok(&host, "agents.context.set", json!({"text": format!("n{i}"), "cwd": d.to_str().unwrap()})).await;
    }
    let (code, _) = app_err(app(&host, "agents.context.set", json!({"text": "one too many", "cwd": tmp.path().join("many/x").to_str().unwrap()})).await);
    assert_eq!(code, AppCode::InvalidParams);
    app_ok(&host, "agents.context.set", json!({"text": "demo: alpha again", "cwd": alpha.to_str().unwrap()})).await;
    app_ok(&other, "agents.context.set", json!({"text": "other: machine-wide"})).await;
    assert_eq!(get(user_ok(&mut s.c, "agents.context.get", at(&alpha)).await), "demo: alpha again\n\nother: machine-wide");
}
