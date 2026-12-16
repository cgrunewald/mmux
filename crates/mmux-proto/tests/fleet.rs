//! f01: fleet apps wire types (harness/apps/CONTRACTS.md §6.1, §7.2, §9, §13).
//! Every new type round-trips through msgpack (bytes, value and a real CTRL
//! frame); every method / topic decodes as `Call::Unknown` /
//! `EventData::Unknown` (old peers never break); an old-shape `BusMsg` /
//! `BusPublishParams` / `RelayAttachParams` decodes and re-encodes
//! byte-identical (no empty fields on the wire).
//!
//! JSON round trip of the same types: `crates/mmux-fleet/tests/stubs.rs`
//! (mmux-proto has no serde_json dev-dependency).

use std::{collections::BTreeSet, fmt::Debug};

use mmux_proto::{
    envelope::{Envelope, Event, Request, Response},
    error::{ErrorCode, RpcError},
    events::{EventData, Topic},
    fleet::{self, m, t, *},
    frame::Frame,
    handshake::caps,
    methods::{Call, Empty, Method},
    relay::{BusDeliverResult, BusKind, BusMsg, BusPublishParams, RelayAttachParams},
    value::{from_msgpack, from_value, to_msgpack, to_value, Value},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

fn through_frame(env: &Envelope) -> Envelope {
    let f = Frame::ctrl(env).unwrap();
    let wire = f.to_bytes().unwrap();
    use tokio_util::codec::Decoder;
    let back = mmux_proto::FrameCodec.decode(&mut bytes::BytesMut::from(&wire[..])).unwrap().unwrap();
    back.envelope().unwrap()
}

fn rt<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: T) {
    let bytes = to_msgpack(&v).unwrap();
    assert_eq!(from_msgpack::<T>(&bytes).unwrap(), v, "msgpack bytes");
    let val = to_value(&v).unwrap();
    assert_eq!(from_value::<T>(&val).unwrap(), v, "msgpack value");
    // canonical: encode → decode → encode is byte-identical
    assert_eq!(to_msgpack(&from_msgpack::<T>(&bytes).unwrap()).unwrap(), bytes, "canonical");
}

/// Params go out as a request that decodes as `Call::Unknown` and comes back
/// through [`fleet::decode`]; the result comes back through a response.
fn call_rt<M: Method>(params: M::Params, result: M::Result, want: FleetCall) {
    rt(params.clone());
    rt(result.clone());
    let req = Request::typed::<M>(9, &params).unwrap();
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    assert_eq!(back, req);
    let call = back.call().unwrap();
    assert!(matches!(call, Call::Unknown { .. }), "{} must decode as Unknown for old peers", M::NAME);
    assert_eq!(call.method(), M::NAME);
    assert_eq!(fleet::decode(&call).unwrap().unwrap(), want, "{}", M::NAME);
    let resp = Response::ok::<M>(9, &result).unwrap();
    let Envelope::Response(back) = through_frame(&Envelope::Response(resp)) else { panic!() };
    assert_eq!(back.decode::<M>().unwrap().unwrap(), result, "{} result", M::NAME);
}

fn data() -> Value {
    Value::Map(vec![(Value::from("n"), Value::from(1)), (Value::from("blob"), Value::Binary(vec![0, 255, 7]))])
}

fn msg() -> BusMsg {
    BusMsg {
        id: "01JD7Z5Q8M3W9X2R4T6Y8A0B1C".into(),
        topic: "beads.claim".into(),
        kind: BusKind::Request,
        from: "devbox-7".into(),
        to: Some("role:beads-fleet/server".into()),
        data: data(),
        ttl_ms: 30_000,
        sent_ms: 1_700_000_000_123,
        hops: 1,
        app: "beads-fleet".into(),
        key: "01JD7Z5Q8M3W9X2R4T6Y8A0B1D".into(),
        sig: "ed25519:AAAA".into(),
        route: vec!["beads-hub".into()],
        pv: 7,
        ..Default::default()
    }
}

fn instance() -> InstanceStatus {
    InstanceStatus {
        app: "beads-fleet".into(),
        role: "worker".into(),
        node: "forge".into(),
        version: "3f2a91c0".into(),
        state: InstanceState::Backoff,
        pid: Some(4242),
        since_ms: 1_700_000_000_000,
        restarts: 3,
        last_exit: Some(-9),
        reason: Some(reason::CRASH_LOOP.into()),
        health_ms: Some(12),
        job: None,
    }
}

fn doc() -> SignedDocWire {
    SignedDocWire { kind: "placement".into(), version: 4, issued_ms: 1_700_000_000_000, body: vec![0x80, 0, 255], signer: "sha256:00112233445566778899aabbccddeeff".into(), sig: "ed25519:AAAA".into() }
}

fn fabric() -> FabricStatus {
    FabricStatus {
        fabric: "devboxes".into(),
        link: "ws".into(),
        hub: "wss://beads-hub:8443/bus".into(),
        state: "up".into(),
        since_ms: 5,
        attached: Some(true),
        attached_since_ms: 7,
        rtt_ms: Some(61),
        retry_in_ms: None,
        describe: "ws wss://beads-hub:8443/bus via proxy:3128".into(),
        queued: 2,
        last_error: None,
    }
}

fn hops() -> Vec<PathHop> {
    vec![
        PathHop { node: "omarchy".into(), via: "relay-mac".into(), fabric: "home".into() },
        PathHop { node: "mac".into(), via: "gateway".into(), fabric: "home".into() },
        PathHop { node: "mac".into(), via: "ws".into(), fabric: "devboxes".into() },
        PathHop { node: "beads-hub".into(), via: String::new(), fabric: "devboxes".into() },
    ]
}

#[test]
fn every_method_round_trips_and_decodes_as_unknown() {
    let id = MachineIdentity { node: "atlas".into(), sign_pub: "AAAA".into(), fingerprint: "sha256:0011".into(), version: "0.1.0".into(), caps: vec!["fleet".into()], fleet: Some("sha256:ff".into()) };
    call_rt::<m::FleetIdentity>(Empty {}, id.clone(), FleetCall::Identity);
    let enroll = FleetEnrollParams { node: "atlas".into(), fleet_pub: "BBBB".into() };
    call_rt::<m::FleetEnroll>(enroll.clone(), id, FleetCall::Enroll(enroll));
    let push = FleetPushParams { docs: vec![doc(), SignedDocWire::default()] };
    let pushed = FleetPushResult {
        docs: vec![
            DocPushOutcome { kind: "placement".into(), version: 4, changed: true, error: None },
            DocPushOutcome { kind: "roster".into(), version: 9, changed: false, error: Some(reason::FLEET_MISMATCH.into()) },
        ],
    };
    call_rt::<m::FleetPush>(push.clone(), pushed, FleetCall::Push(push));
    let held = FleetDocsResult { fleet: Some("sha256:ff".into()), docs: vec![DocVersion { kind: "roster".into(), version: 3, issued_ms: 1, sha: "ab".into() }] };
    call_rt::<m::FleetDocs>(Empty {}, held, FleetCall::Docs);
    let get = FleetGetParams { kind: "network".into() };
    call_rt::<m::FleetGet>(get.clone(), FleetGetResult { doc: Some(doc()) }, FleetCall::Get(get));
    let facts = Facts {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpus: 16,
        mem_bytes: 64 << 30,
        disk_free_bytes: 1 << 40,
        gpu: vec!["nvidia rtx 4090".into()],
        power: Power::Ac,
        tailscale: Some("atlas.ts.net".into()),
        mmuxd: "0.1.0".into(),
        caps: vec!["apps".into()],
    };
    call_rt::<m::FleetFacts>(Empty {}, facts, FleetCall::Facts);
    let st = AppStatusParams { app: Some("beads-fleet".into()) };
    call_rt::<m::AppStatus>(st.clone(), AppStatusResult { instances: vec![instance(), InstanceStatus::default()] }, FleetCall::AppStatus(st));
    let logs = AppLogsParams { app: "beads-fleet".into(), role: "worker".into(), since_seq: 10, max_bytes: 4096, run: None };
    let lines = AppLogsResult {
        lines: vec![
            LogLine { seq: 11, t_ms: 1, stream: LogStream::Out, text: "claimed bd-142".into() },
            LogLine { seq: 12, t_ms: 2, stream: LogStream::Sup, text: "exit 1, restart in 2 s".into() },
        ],
        next_seq: 12,
        truncated: true,
        run: None,
    };
    call_rt::<m::AppLogs>(logs.clone(), lines, FleetCall::AppLogs(logs));
    // scheduled jobs: a run's stored output, and the history
    let stored = AppLogsParams { app: "nightly".into(), role: "backup".into(), run: Some("last".into()), ..Default::default() };
    let rec = JobRun { id: "01JF".into(), result: "ok".into(), trigger: "manual".into(), role: "backup".into(), node: "atlas".into(), log: Some("01JF.log".into()), log_bytes: 12, ..Default::default() };
    call_rt::<m::AppLogs>(stored.clone(), AppLogsResult { run: Some(rec.clone()), ..Default::default() }, FleetCall::AppLogs(stored));
    let h = AppJobRunsParams { app: "nightly".into(), role: Some("backup".into()), limit: 5 };
    call_rt::<m::AppJobRuns>(h.clone(), AppJobRunsResult { runs: vec![rec] }, FleetCall::AppJobRuns(h));
    let target = AppTargetParams { app: "beads-fleet".into(), role: Some("server".into()) };
    call_rt::<m::AppRestart>(target.clone(), Empty {}, FleetCall::AppRestart(target.clone()));
    call_rt::<m::AppStart>(target.clone(), Empty {}, FleetCall::AppStart(target.clone()));
    call_rt::<m::AppStop>(target.clone(), Empty {}, FleetCall::AppStop(target));
    let ui = AppUiRequestParams { app: "beads-fleet".into(), role: "server".into(), topic: "beads.summary".into(), data: data(), timeout_ms: 5000, key: "k1".into() };
    call_rt::<m::AppUiRequest>(ui.clone(), AppUiRequestResult { reply: Value::from("12 ready · 3 running") }, FleetCall::AppUiRequest(ui));
    let have = BundleHaveParams { chunks: vec!["aa".into(), "bb".into()] };
    call_rt::<m::BundleHave>(have.clone(), BundleHaveResult { missing: vec!["bb".into()] }, FleetCall::BundleHave(have));
    let put = BundlePutParams { sha: "bb".into(), bytes: vec![1, 2, 3, 0, 255] };
    call_rt::<m::BundlePut>(put.clone(), Empty {}, FleetCall::BundlePut(put));
    let info = BundleInfo { app: "beads-fleet".into(), version: "0.1.0".into(), tree: "3f2a91c0aa".into(), active: true, files: 3, bytes: 3 << 20, committed_ms: 9 };
    let commit = BundleCommitParams {
        app: "beads-fleet".into(),
        version: "0.1.0".into(),
        files: vec![BundleEntry { path: "worker.mjs".into(), mode: 0o644, size: 5, chunks: vec!["aa".into()] }],
        tree: "3f2a91c0aa".into(),
    };
    call_rt::<m::BundleCommit>(commit.clone(), info.clone(), FleetCall::BundleCommit(commit));
    let act = BundleActivateParams { app: "beads-fleet".into(), tree: "3f2a91c0aa".into() };
    call_rt::<m::BundleActivate>(act.clone(), info.clone(), FleetCall::BundleActivate(act));
    let list = BundleListParams { app: None };
    call_rt::<m::BundleList>(list.clone(), BundleListResult { bundles: vec![info] }, FleetCall::BundleList(list));
    let rm = BundleRemoveParams { app: "beads-fleet".into(), tree: Some("3f2a91c0aa".into()) };
    call_rt::<m::BundleRemove>(rm.clone(), Empty {}, FleetCall::BundleRemove(rm));
    let fwd = BusForwardParams { msg: msg(), fabric: "devboxes".into() };
    call_rt::<m::BusForward>(fwd.clone(), BusDeliverResult { handlers: 1, duplicate: false, reply: Some(Value::from("ok")) }, FleetCall::BusForward(fwd));
    let net = NetStatus { node: "omarchy".into(), fabrics: vec![fabric(), FabricStatus::default()], queued: 2, network_version: 3 };
    call_rt::<m::NetStatus>(Empty {}, net, FleetCall::NetStatus);
    let path = NetPathParams { from: Some("omarchy".into()), to: "beads-hub".into() };
    let got = NetPath { hops: hops(), text: "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms".into(), ms: Some(61) };
    call_rt::<m::NetPath>(path.clone(), got, FleetCall::NetPath(path));
}

#[test]
fn method_and_topic_lists_are_complete_and_new() {
    let want = [
        "fleet.identity",
        "fleet.enroll",
        "fleet.replace_key",
        "fleet.push",
        "fleet.docs",
        "fleet.get",
        "fleet.facts",
        "app.status",
        "app.logs",
        "app.restart",
        "app.start",
        "app.stop",
        "app.run",
        "app.job_runs",
        "app.ui.request",
        "bundle.have",
        "bundle.put",
        "bundle.commit",
        "bundle.activate",
        "bundle.list",
        "bundle.remove",
        "bus.forward",
        "net.status",
        "net.path",
    ];
    assert_eq!(fleet::METHODS, want);
    assert_eq!(fleet::TOPICS, ["app.instance", "net.link", "fleet.docs"]);
    assert_eq!(unique(fleet::METHODS), fleet::METHODS.len());
    for name in fleet::METHODS {
        assert!(!mmux_proto::methods::METHODS.contains(name), "{name} must not be a typed Call");
        assert!(!mmux_proto::agents::METHODS.contains(name), "{name} clashes with agents");
    }
    for name in fleet::TOPICS {
        assert!(!mmux_proto::events::TOPICS.contains(name), "{name} must not be a typed EventData");
    }
    // a non-fleet unknown method is not ours
    let other = Call::Unknown { method: "agent.list".into(), params: Value::Nil };
    assert!(fleet::decode(&other).is_none());
    // a fleet method with bad params is ours, and an error
    let bad = Call::Unknown { method: "fleet.enroll".into(), params: Value::from(7) };
    assert!(fleet::decode(&bad).unwrap().is_err());
}

#[test]
fn every_topic_round_trips_as_unknown() {
    fn ev<T: Topic>(data: T::Data, name: &str) {
        rt(data.clone());
        let e = Event::typed::<T>(&data).unwrap();
        let Envelope::Event(back) = through_frame(&Envelope::Event(e.clone())) else { panic!() };
        assert_eq!(back, e);
        assert_eq!(back.topic, name);
        assert!(matches!(back.data().unwrap(), EventData::Unknown { .. }), "{name} must decode as Unknown");
        assert_eq!(back.decode::<T>().unwrap(), data);
    }
    ev::<t::AppInstance>(instance(), "app.instance");
    ev::<t::NetLink>(fabric(), "net.link");
    ev::<t::FleetDocs>(FleetDocsChanged { doc: DocVersion { kind: "policy".into(), version: 2, issued_ms: 3, sha: "cd".into() } }, "fleet.docs");
}

/// `BusMsg` as it was before f01 (copied from relay.rs at a5c52b6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OldBusMsg {
    id: String,
    topic: String,
    kind: BusKind,
    from: String,
    to: Option<String>,
    data: Value,
    durable: bool,
    ttl_ms: u64,
    sent_ms: u64,
    hops: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_done: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OldPublish {
    topic: String,
    kind: BusKind,
    to: Option<String>,
    data: Value,
    durable: bool,
    ttl_ms: u64,
    timeout_ms: u64,
    hops: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_done: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OldAttach {
    relay: String,
    node: String,
}

#[test]
fn old_shapes_decode_and_reencode_byte_identical() {
    let olds = [
        OldBusMsg { id: "01J".into(), topic: "deploy.done".into(), kind: BusKind::Request, from: "atlas".into(), to: Some("forge".into()), data: data(), durable: true, ttl_ms: 5, sent_ms: 7, hops: 2, local_done: true },
        OldBusMsg { id: String::new(), topic: String::new(), kind: BusKind::Signal, from: String::new(), to: None, data: Value::Nil, durable: false, ttl_ms: 0, sent_ms: 0, hops: 0, local_done: false },
    ];
    for old in olds {
        let bytes = to_msgpack(&old).unwrap();
        let new: BusMsg = from_msgpack(&bytes).unwrap();
        assert_eq!((new.app.as_str(), new.key.as_str(), new.sig.as_str(), new.route.len(), new.pv), ("", "", "", 0, 0));
        assert_eq!(to_msgpack(&new).unwrap(), bytes, "an old-shape BusMsg must re-encode byte-identical (no empty fleet fields)");
        // and an old peer reads a new message
        let back: OldBusMsg = from_msgpack(&to_msgpack(&msg()).unwrap()).unwrap();
        assert_eq!((back.id.as_str(), back.hops), ("01JD7Z5Q8M3W9X2R4T6Y8A0B1C", 1));
    }
    let old = OldPublish { topic: "a.b".into(), kind: BusKind::Signal, to: None, data: data(), durable: true, ttl_ms: 1, timeout_ms: 2, hops: 3, local_done: false };
    let bytes = to_msgpack(&old).unwrap();
    let new: BusPublishParams = from_msgpack(&bytes).unwrap();
    assert_eq!(new.key, "");
    assert_eq!(to_msgpack(&new).unwrap(), bytes, "old-shape BusPublishParams");
    let old = OldAttach { relay: "mac".into(), node: "atlas".into() };
    let bytes = to_msgpack(&old).unwrap();
    let new: RelayAttachParams = from_msgpack(&bytes).unwrap();
    assert_eq!(new.fabric, "");
    assert_eq!(to_msgpack(&new).unwrap(), bytes, "old-shape RelayAttachParams");
}

#[test]
fn new_bus_fields_round_trip() {
    rt(msg());
    rt(BusMsg { pv: 1, ..Default::default() });
    rt(BusPublishParams { topic: "beads.claim".into(), key: "k-1".into(), ..Default::default() });
    rt(RelayAttachParams { relay: "beads-hub".into(), node: "devbox-7".into(), fabric: "devboxes".into() });
}

fn unique(xs: &[&str]) -> usize { xs.iter().collect::<BTreeSet<_>>().len() }

#[test]
fn reasons_topics_and_caps_are_unique_and_named() {
    assert_eq!(reason::ALL.len(), 26, "§13 lists 26 reasons");
    assert_eq!(unique(reason::ALL), reason::ALL.len(), "reasons unique");
    assert!(reason::ALL.iter().all(|r| r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')));
    assert_eq!(unique(topics::ALL), topics::ALL.len(), "reserved topics unique");
    assert_eq!(unique(topics::PREFIXES), topics::PREFIXES.len());
    for t in topics::ALL {
        assert!(mmux_proto::relay::topic_valid(t), "{t} is a valid topic");
        assert!(is_reserved(t), "{t} is reserved");
    }
    for p in topics::PREFIXES {
        assert!(is_reserved(p));
        assert!(mmux_proto::relay::pattern_valid(&format!("{p}.**")));
    }
    assert_eq!(topics::BUNDLE_PUT, "mmux.bundle.put");
    assert_eq!(topics::queue("work", "claim"), "mmux.queue.work.claim");
    assert_eq!(topics::for_method("fleet.push"), topics::FLEET_PUSH);
    for t in topics::QUEUE_OPS {
        assert!(is_reserved(&topics::queue("work", t)));
    }
    for (t, want) in [("mmux", true), ("mmux.kv.get", true), ("mmux.**", true), ("mmuxer.x", false), ("beads.mmux", false), ("app.mmux.x", false), ("", false)] {
        assert_eq!(is_reserved(t), want, "{t}");
    }
    assert_eq!(unique(panel_err::ALL), panel_err::ALL.len());
    assert_eq!(appsock::METHODS.len(), 28, "§7.2 lists 28 app socket methods");
    assert_eq!(unique(appsock::METHODS), appsock::METHODS.len());
    assert_eq!(unique(appsock::NOTIFICATIONS), appsock::NOTIFICATIONS.len());
    let caps = [caps::FLEET, caps::APPS, caps::BUNDLES2, caps::NET];
    assert_eq!(caps, ["fleet", "apps", "bundles2", "net"]);
}

#[test]
fn fleet_errors_carry_a_reason() {
    let e = fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, "no instance of role:beads-fleet/server");
    assert_eq!(reason_of(&e), Some("no_instance"));
    rt(e.clone());
    assert_eq!(reason_of(&RpcError::new(ErrorCode::Busy, "x")), None);
}

#[test]
fn role_targets_and_keys() {
    assert_eq!(role_target("beads-fleet", "server"), "role:beads-fleet/server");
    assert_eq!(parse_role_target("role:beads-fleet/server"), Some(("beads-fleet", "server")));
    for bad in ["role:", "role:a", "role:/b", "role:a/", "role:a/b/c", "atlas", "mac"] {
        assert_eq!(parse_role_target(bad), None, "{bad}");
    }
    assert!(key_valid("01JD7Z5Q8M3W9X2R4T6Y8A0B1C") && key_valid("a.b_c:d-e"));
    assert!(!key_valid("") && !key_valid("has space") && !key_valid(&"k".repeat(65)));
}

/// `attached` is additive: a `net.status` entry from an older daemon (no such key) decodes as
/// `None` (unknown), never as "not attached"; an old peer reading a new entry ignores the keys.
#[test]
fn fabric_status_attached_is_additive() {
    #[derive(Serialize, Deserialize, PartialEq, Debug, Default)]
    #[serde(default)]
    struct Old {
        fabric: String,
        state: String,
        since_ms: u64,
    }
    let old = from_msgpack::<FabricStatus>(&to_msgpack(&Old { fabric: "devboxes".into(), state: "up".into(), since_ms: 5 }).unwrap()).unwrap();
    assert_eq!((old.state.as_str(), old.attached, old.attached_since_ms), ("up", None, 0));
    let new = fabric();
    let seen = from_msgpack::<Old>(&to_msgpack(&new).unwrap()).unwrap();
    assert_eq!(seen, Old { fabric: "devboxes".into(), state: "up".into(), since_ms: 5 });
}
