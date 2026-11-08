//! f55 remote calls (harness/apps/CONTRACTS.md §18): the `mmux.call` sink on the TARGET
//! daemon. One in-process daemon is `omarchy`; the test holds the machine keys of `atlas`
//! and `devbox-7` and delivers signed `mmux.call` messages as their daemons would.
//!
//! ```text
//!  relay conn ── bus.deliver mmux.call{op: call, method, params, role} from atlas ──► RemoteSink
//!     signature (atlas key) · caller role placed on atlas · method table · Consent.grants[omarchy]
//!     ──► appsock::handle with {app, role, node: atlas} ── the local result
//!  app socket demo/host on omarchy ── the same method locally ── compare
//! ```

mod common;

use std::{sync::Arc, time::Duration};

use common::*;
use mmux_app_sdk::Client;
use mmux_fleet::{msgsig::sign_msg, signed::sign_doc, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, MachineKey, Placement, RolePlacement, Roster, Service, SignedDoc};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::ErrorCode,
    fleet::{m as fm, reason_of, FleetEnrollParams, FleetPushParams, FleetPushResult, MachineIdentity},
    methods::m,
    relay::{BusDeliverParams, BusKind, BusMsg, RelayAttachParams},
    RpcError,
};
use mmuxd::{
    apps::{
        appsock::{method_meta, AppIdent, AppSocket},
        remotecall::{self, reasons, TOPIC},
        supervisor::InstanceSpec,
    },
    testclient::TestClient,
};
use serde_json::{json, Value as Json};

const ME: &str = "omarchy";
const APP: &str = "demo";

/// Signed docs + the caller machines' keys.
struct Fleet {
    fk: FleetKey,
    atlas: MachineKey,
    devbox: MachineKey,
    roster: Roster,
}

impl Fleet {
    fn doc<T: serde::Serialize>(&self, kind: DocKind, v: u64, body: &T) -> SignedDoc { sign_doc(kind, v, body, &self.fk, v).unwrap() }
}

/// demo: caller on atlas + devbox-7, host on omarchy. other: caller on atlas (no grants anywhere).
fn placement() -> Placement {
    let rp = |n: &[&str]| RolePlacement { nodes: n.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true };
    let demo = AppPlacement { roles: [("caller".to_owned(), rp(&["atlas", "devbox-7"])), ("host".to_owned(), rp(&[ME]))].into(), ..Default::default() };
    let other = AppPlacement { roles: [("caller".to_owned(), rp(&["atlas"]))].into(), ..Default::default() };
    Placement { apps: [(APP.to_owned(), demo), ("other".to_owned(), other)].into(), ..Default::default() }
}

/// demo holds pane.spawn/read/write + agents.read on omarchy and on atlas; `revoked` on omarchy only.
fn policy(revoked: &[Grant]) -> FleetPolicy {
    let gs: std::collections::BTreeSet<Grant> = [Grant::PaneSpawn, Grant::PaneRead, Grant::PaneWrite, Grant::AgentsRead].into();
    let consent = Consent {
        app: APP.into(),
        version: "1".into(),
        grants: [(ME.to_owned(), gs.clone()), ("atlas".to_owned(), gs)].into(),
        revoked: revoked.iter().map(|g| (ME.to_owned(), g.clone())).collect(),
        ..Default::default()
    };
    FleetPolicy { rules: vec![], consent: [(APP.to_owned(), consent)].into() }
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

async fn setup() -> Setup {
    let env = start().await;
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
    let f = Fleet { fk, atlas, devbox, roster };
    push(&mut c, &[f.doc(DocKind::Roster, 1, &f.roster), f.doc(DocKind::Placement, 1, &placement()), f.doc(DocKind::Policy, 1, &policy(&[]))]).await;
    Setup { env, c, relay, f }
}

/// A `mmux.call` as `from`'s daemon would emit it, signed with `key`.
fn call_msg(from: &str, key: &MachineKey, app: &str, role: &str, data: Json) -> BusMsg {
    let mut data = data;
    if data.get("op").is_none() {
        data["op"] = json!("call");
    }
    if data.get("role").is_none() {
        data["role"] = json!(role);
    }
    let mut msg = BusMsg { id: ulid::Ulid::new().to_string(), app: app.into(), topic: TOPIC.into(), kind: BusKind::Request, from: from.into(), to: Some(ME.into()), data: json_to_mp(&data), sent_ms: mmuxd::now_ms(), ttl_ms: 10_000, ..Default::default() };
    sign_msg(&mut msg, key);
    msg
}

fn call(method: &str, params: Json) -> Json { json!({"method": method, "params": params}) }

async fn deliver(relay: &mut TestClient, msg: BusMsg) -> Result<Json, RpcError> { relay.call::<m::BusDeliver>(&BusDeliverParams { msg }).await.unwrap().map(|r| r.reply.as_ref().map(mp_to_json).unwrap_or(Json::Null)) }

/// The `{ok}` of a call (panics on an error).
async fn ok(s: &mut Setup, method: &str, params: Json) -> Json {
    let msg = call_msg("atlas", &s.f.atlas, APP, "caller", call(method, params));
    let r = deliver(&mut s.relay, msg).await.unwrap_or_else(|e| panic!("{method}: {e:?}"));
    r.get("ok").cloned().unwrap_or_else(|| panic!("{method}: no ok in {r}"))
}

fn why(r: &Result<Json, RpcError>) -> (ErrorCode, Option<String>) {
    match r {
        Ok(v) => panic!("expected an error, got {v}"),
        Err(e) => (e.code, reason_of(e).map(str::to_owned)),
    }
}

fn keys(v: &Json) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    k.sort();
    k
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T { tokio::task::spawn_blocking(f).await.unwrap() }

/// The local app socket of demo/host on omarchy (for the same calls, locally).
fn host_socket(env: &Env) -> AppSocket {
    let ident = AppIdent { app: APP.into(), role: "host".into(), node: ME.into(), version: "abcd1234".into(), ..Default::default() };
    AppSocket::bind(Arc::downgrade(&env.daemon), ident, &env.daemon.apps.socket_path(APP, "host")).unwrap()
}

async fn wait_until(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    f()
}

/// pane.spawn / pane.read / agents.list from atlas answer what the same calls
/// answer on omarchy's own app socket (same shape; agents identical).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_calls_answer_like_local_calls() {
    let mut s = setup().await;
    let sock = host_socket(&s.env);
    let path = sock.path().to_owned();
    let local = |method: &'static str, params: Json| {
        let path = path.clone();
        blocking(move || Client::connect(&path).unwrap().call(method, params).unwrap())
    };

    let argv = json!(["/bin/sh", "-c", "echo remote-$((40+2))"]);
    let r_spawn = ok(&mut s, "pane.spawn", json!({"argv": argv})).await;
    let l_spawn = local("pane.spawn", json!({"argv": ["/bin/sh", "-c", "echo local-$((40+2))"]})).await;
    assert_eq!(keys(&r_spawn), keys(&l_spawn), "pane.spawn shape: {r_spawn} vs {l_spawn}");
    assert_eq!(r_spawn["session"], l_spawn["session"], "both in the app's own session app:demo on omarchy");
    let (rp, lp) = (r_spawn["pane"].as_str().unwrap().to_owned(), l_spawn["pane"].as_str().unwrap().to_owned());
    assert_ne!(rp, lp);

    // the remote pane really runs on omarchy: its screen shows the output
    let mut last = Json::Null;
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        last = ok(&mut s, "pane.read", json!({"pane": rp})).await;
        if last["text"].as_str().is_some_and(|t| t.contains("remote-42")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(last["text"].as_str().is_some_and(|t| t.contains("remote-42")), "pane.read over mmux.call: {last}");
    let l_read = local("pane.read", json!({"pane": lp})).await;
    assert_eq!(keys(&last), keys(&l_read), "pane.read shape");
    // reading the local pane remotely and the remote pane locally: the same panes on the same daemon
    let cross = ok(&mut s, "pane.read", json!({"pane": lp})).await;
    assert_eq!(cross["pane"], l_read["pane"]);

    let r_agents = ok(&mut s, "agents.list", json!({})).await;
    let l_agents = local("agents.list", json!({})).await;
    assert_eq!(keys(&r_agents), vec!["agents", "rev"]);
    assert_eq!(r_agents["agents"], l_agents["agents"], "agents.list remote == local");

    // a grant-free method of the app's own: its instances on omarchy
    let st = ok(&mut s, "app.status", json!({})).await;
    assert_eq!(st["node"], ME);
    assert_eq!(keys(&st), keys(&local("app.status", json!({})).await));
    drop(sock);
}

/// Authorization is the target's: revoked on omarchy → grant_missing_on_target (atlas's grants do
/// not count); no grant at all → denied; forged or unsigned `from`, non-app messages, a role not
/// placed on `from` → denied; unknown method → NotFound; local_only methods → refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_target_authorizes() {
    let mut s = setup().await;
    // revoke pane.spawn on omarchy only (atlas keeps it)
    let v2 = s.f.doc(DocKind::Policy, 2, &policy(&[Grant::PaneSpawn]));
    push(&mut s.c, &[v2]).await;
    let spawn = call("pane.spawn", json!({"argv": ["/bin/sh", "-c", "true"]}));
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", spawn.clone())).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some(reasons::GRANT_MISSING_ON_TARGET.into())), "{r:?}");
    assert!(r.unwrap_err().message.contains("on omarchy"));
    // other grants on omarchy still work
    assert!(ok(&mut s, "agents.list", json!({})).await["agents"].is_array());

    // an app with no grant on omarchy at all
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, "other", "caller", call("agents.list", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some(reasons::GRANT_MISSING_ON_TARGET.into())), "{r:?}");
    // ... nor a role there: grant-free methods are refused too
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, "other", "caller", call("app.status", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some("denied".into())), "{r:?}");

    // forged from: devbox-7 signs a message claiming atlas → the bus refuses it
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.devbox, APP, "caller", call("agents.list", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some("bad_signature".into())), "{r:?}");
    // unsigned (a legacy fabric lets it through the bus): the sink refuses it
    let mut unsigned = call_msg("atlas", &s.f.atlas, APP, "caller", call("agents.list", json!({})));
    unsigned.sig.clear();
    let r = deliver(&mut s.relay, unsigned).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some("unsigned".into())), "{r:?}");
    // a non-app message
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, "", "caller", call("agents.list", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some("denied".into())), "{r:?}");
    // a role that does not run on the caller's node (host is placed on omarchy only)
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "host", call("agents.list", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some("denied".into())), "{r:?}");
    // devbox-7 hosts the caller role and signs as itself: allowed (grants are omarchy's)
    let r = deliver(&mut s.relay, call_msg("devbox-7", &s.f.devbox, APP, "caller", call("agents.list", json!({})))).await;
    assert!(r.is_ok(), "{r:?}");

    // unknown method
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", call("pane.explode", json!({})))).await;
    assert_eq!(why(&r), (ErrorCode::NotFound, Some(reasons::UNKNOWN_METHOD.into())), "{r:?}");
    // local_only methods: never over mmux.call
    for (method, params) in [("secret.get", json!({"name": "DB"})), ("bus.serve", json!({"patterns": ["x.*"]})), ("kv.get", json!({"key": "a"})), ("log", json!({"msg": "x"})), ("remote.call", json!({"node": ME, "method": "agents.list"}))] {
        assert!(method_meta(method, &params).is_some_and(|m| m.local_only), "{method} is local_only in the table");
        let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", call(method, params))).await;
        assert_eq!(why(&r), (ErrorCode::PermissionDenied, Some(reasons::LOCAL_ONLY.into())), "{method}: {r:?}");
    }
    // a new Policy version restores it at once
    let v3 = s.f.doc(DocKind::Policy, 3, &policy(&[]));
    push(&mut s.c, &[v3]).await;
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", spawn)).await;
    assert!(r.is_ok(), "{r:?}");
}

/// app.logs{follow} from atlas: a subscription on omarchy, pulled in order; the caller's close
/// drops it; the instance stopping ends the other one (end: true, then gone).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn log_follow_is_an_ordered_subscription() {
    let mut s = setup().await;
    let d = s.env.daemon.clone();
    let spec = InstanceSpec {
        app: APP.into(),
        role: "host".into(),
        version: "abcd1234".into(),
        dir: s.env.dir.path().to_owned(),
        service: Service { exec: sh("i=0; while [ $i -lt 400 ]; do echo line-$i; i=$((i+1)); sleep 0.02; done; exec sleep 30"), ..Default::default() },
        socket: d.apps.socket_path(APP, "host"),
        state_dir: d.apps.instance_state_dir(APP),
        ..Default::default()
    };
    d.apps.supervisor.ensure(spec).await.unwrap();

    let sub_of = |r: Json| r["sub"].as_str().unwrap_or_else(|| panic!("no sub: {r}")).to_owned();
    let follow = call("app.logs", json!({"role": "host", "follow": true}));
    let sub = sub_of(deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", follow.clone())).await.unwrap());
    assert_eq!(remotecall::served_subscriptions(&d), 1);
    // pull until line-30, in order, no gaps, after = last seq acknowledges
    let (mut after, mut lines) = (0u64, Vec::<String>::new());
    while !lines.iter().any(|l| l == "line-30") {
        let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", json!({"op": "next", "sub": sub, "after": after, "wait_ms": 2000}))).await.unwrap();
        assert_eq!(r["end"], false, "{r}");
        for ev in r["events"].as_array().unwrap() {
            assert_eq!(ev["seq"].as_u64().unwrap(), after + 1, "event seqs are contiguous");
            after += 1;
            if ev["data"]["stream"] == "out" {
                lines.push(ev["data"]["text"].as_str().unwrap().to_owned());
            }
        }
    }
    let want: Vec<String> = (0..lines.len()).map(|i| format!("line-{i}")).collect();
    assert_eq!(lines, want, "lines arrive in order");
    // a retried pull (same after) gets nothing it already acknowledged
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", json!({"op": "next", "sub": sub, "after": after, "wait_ms": 500}))).await.unwrap();
    assert!(r["events"].as_array().unwrap().iter().all(|e| e["seq"].as_u64().unwrap() > after));
    // only its owner may pull or close it
    let r = deliver(&mut s.relay, call_msg("devbox-7", &s.f.devbox, APP, "caller", json!({"op": "next", "sub": sub, "after": 0}))).await;
    assert_eq!(why(&r).0, ErrorCode::NotFound, "{r:?}");
    // the caller closes: gone on omarchy
    deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", json!({"op": "close", "sub": sub}))).await.unwrap();
    assert_eq!(remotecall::served_subscriptions(&d), 0, "closed by the caller");

    // the serving side stops: the instance stops → the stream ends (end: true) and is gone
    let sub = sub_of(deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", follow)).await.unwrap());
    d.apps.supervisor.stop(APP, "host").await.unwrap();
    let mut after = 0;
    let end = tokio::time::Instant::now() + T;
    let ended = loop {
        assert!(tokio::time::Instant::now() < end, "the follow did not end after the instance stopped");
        let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", json!({"op": "next", "sub": sub, "after": after, "wait_ms": 2000}))).await.unwrap();
        after += r["events"].as_array().unwrap().len() as u64;
        if r["end"] == true {
            break r;
        }
    };
    assert!(ended.get("error").is_none(), "a clean end: {ended}");
    assert!(wait_until(|| remotecall::served_subscriptions(&d) == 0).await, "ended subscriptions are dropped");
    // a follow of an instance that is not here
    let r = deliver(&mut s.relay, call_msg("atlas", &s.f.atlas, APP, "caller", call("app.logs", json!({"role": "nope", "follow": true})))).await;
    assert_eq!(why(&r), (ErrorCode::NotFound, Some("no_instance".into())), "{r:?}");
}
