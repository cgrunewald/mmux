//! Bus + relay wire contract (docs/relay.html "Wire additions"; harness/CONTRACTS.md).

use std::fmt::Debug;

use mmux_proto::{
    envelope::{Envelope, Request},
    error::{ErrorCode, RpcError},
    events::{t, EventData, Topic},
    frame::Frame,
    handshake::caps,
    methods::{m, Call, Method},
    relay::*,
    value::{from_msgpack, from_value, to_msgpack, to_value, Value},
    ChannelId,
};
use serde::{de::DeserializeOwned, Serialize};

fn rt<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: T) {
    let bytes = to_msgpack(&v).unwrap();
    assert_eq!(from_msgpack::<T>(&bytes).unwrap(), v, "msgpack bytes");
    let val = to_value(&v).unwrap();
    assert_eq!(from_value::<T>(&val).unwrap(), v, "msgpack value");
}

fn data() -> Value {
    Value::Map(vec![
        (Value::from("n"), Value::from(1)),
        (Value::from("tags"), Value::Array(vec![Value::from("a"), Value::from(true), Value::Nil])),
        (Value::from("blob"), Value::Binary(vec![0, 255, 7])),
    ])
}

fn msg() -> BusMsg {
    BusMsg {
        id: "01JD7Z5Q8M3W9X2R4T6Y8A0B1C".into(),
        topic: "deploy.done".into(),
        kind: BusKind::Request,
        from: "atlas".into(),
        to: Some("forge".into()),
        data: data(),
        durable: true,
        ttl_ms: 60_000,
        sent_ms: 1_700_000_000_123,
        hops: 2,
        ..Default::default()
    }
}

fn files() -> Vec<BundleFile> {
    vec![
        BundleFile { path: "hook.toml".into(), mode: 0o644, bytes: b"name = \"notify\"\non = [\"deploy.**\"]\n".to_vec() },
        BundleFile { path: "bin/notify.sh".into(), mode: 0o755, bytes: b"#!/bin/sh\ncat\n".to_vec() },
        BundleFile { path: "empty".into(), mode: 0o600, bytes: vec![] },
    ]
}

#[test]
fn every_type_roundtrips() {
    rt(msg());
    rt(BusMsg::default());
    rt(BusKind::Signal);
    rt(BusKind::Request);
    rt(BusPublishParams { topic: "db.migrate".into(), kind: BusKind::Request, to: Some("forge".into()), data: data(), durable: false, ttl_ms: 5, timeout_ms: 1500, hops: 2, local_done: true, ..Default::default() });
    rt(BusPublishParams::default());
    rt(BusPublishResult { id: "x".into(), queued: false, reply: Some(data()) });
    rt(BusPublishResult { id: "x".into(), queued: true, reply: None });
    rt(BusDeliverParams { msg: msg() });
    rt(BusDeliverResult { handlers: 3, duplicate: true, reply: Some(Value::from("ok")) });
    rt(BusReplyParams { id: "x".into(), ok: Some(data()), err: None });
    rt(BusReplyParams { id: "x".into(), ok: None, err: Some(RpcError::new(ErrorCode::PermissionDenied, "atlas -> forge topic:db.migrate")) });
    rt(BusAckParams { ids: vec!["a".into(), "b".into()] });
    rt(BusListenParams { patterns: vec!["deploy.*".into(), "**".into()] });
    rt(RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() });
    rt(RelayAttachResult { queued: 7 });
    rt(RelayListenParams { id: "pg".into(), port: 0 });
    rt(RelayListenResult { port: 54321 });
    rt(RelayUnlistenParams { id: "pg".into() });
    rt(BundleFile { path: "a/b".into(), mode: 0o755, bytes: vec![1, 2, 3] });
    rt(BundleKind::Hook);
    rt(BundleKind::Plugin);
    rt(HookInstallParams { name: "notify".into(), kind: BundleKind::Plugin, sha256: bundle_sha256(&files()), files: files() });
    rt(HookInfo { name: "db".into(), kind: BundleKind::Hook, sha256: "00".into(), on: vec!["deploy.**".into()], serve: vec!["db.migrate".into()] });
    rt(HookListResult { hooks: vec![HookInfo::default(), HookInfo { name: "x".into(), ..Default::default() }] });
    rt(HookRemoveParams { name: "x".into() });
    rt(RelayAccepted { listener: "pg".into(), channel: ChannelId(9), port: 5432 });
    rt(RelayDetached { by: "mac".into() });
}

#[test]
fn wire_shapes() {
    // enums are snake_case strings; bundle bytes are msgpack bin, not an array
    assert_eq!(&to_msgpack(&BusKind::Request).unwrap()[1..], b"request");
    assert_eq!(&to_msgpack(&BundleKind::Plugin).unwrap()[1..], b"plugin");
    let v = to_value(&BundleFile { path: "p".into(), mode: 1, bytes: vec![1, 2] }).unwrap();
    let bytes = v.as_map().unwrap().iter().find(|(k, _)| k.as_str() == Some("bytes")).unwrap().1.clone();
    assert_eq!(bytes, Value::Binary(vec![1, 2]));
    // every field is optional on the wire (older / newer peers)
    let empty = Value::Map(vec![]);
    assert_eq!(from_value::<BusMsg>(&empty).unwrap(), BusMsg::default());
    assert_eq!(from_value::<BusPublishParams>(&empty).unwrap(), BusPublishParams::default());
    let minimal = Value::Map(vec![(Value::from("topic"), Value::from("a.b"))]);
    let p: BusPublishParams = from_value(&minimal).unwrap();
    assert_eq!((p.topic.as_str(), p.kind, p.data), ("a.b", BusKind::Signal, Value::Nil));
    // new error codes and the cap
    assert_eq!(&to_msgpack(&ErrorCode::RelayDown).unwrap()[1..], b"relay_down");
    assert_eq!(&to_msgpack(&ErrorCode::Timeout).unwrap()[1..], b"timeout");
    assert_eq!(caps::RELAY, "relay");
}

#[test]
fn ttl_defaults() {
    let s = BusMsg::default();
    assert_eq!(s.effective_ttl_ms(), SIGNAL_TTL_MS);
    assert_eq!(BusMsg { durable: true, ..Default::default() }.effective_ttl_ms(), DEFAULT_TTL_MS);
    assert_eq!(BusMsg { kind: BusKind::Request, ..Default::default() }.effective_ttl_ms(), DEFAULT_REQUEST_TIMEOUT_MS);
    assert_eq!(BusMsg { ttl_ms: 5, durable: true, ..Default::default() }.effective_ttl_ms(), 5);
}

fn call_rt<M: Method>(params: M::Params) -> Call {
    let req = Request::typed::<M>(1, &params).unwrap();
    let back = match Frame::ctrl(&Envelope::Request(req)).unwrap().envelope().unwrap() {
        Envelope::Request(r) => r,
        _ => panic!(),
    };
    back.call().unwrap()
}

#[test]
fn methods_and_events_are_registered() {
    assert!(matches!(call_rt::<m::BusPublish>(BusPublishParams { topic: "a".into(), ..Default::default() }), Call::BusPublish(p) if p.topic == "a"));
    assert!(matches!(call_rt::<m::BusDeliver>(BusDeliverParams { msg: msg() }), Call::BusDeliver(p) if p.msg == msg()));
    assert!(matches!(call_rt::<m::RelayAttach>(RelayAttachParams::default()), Call::RelayAttach(_)));
    assert!(matches!(call_rt::<m::HookRemove>(HookRemoveParams::default()), Call::HookRemove(_)));
    let names = [
        (m::BusPublish::NAME, "bus.publish"),
        (m::BusDeliver::NAME, "bus.deliver"),
        (m::BusReply::NAME, "bus.reply"),
        (m::BusAck::NAME, "bus.ack"),
        (m::BusListen::NAME, "bus.listen"),
        (m::RelayAttach::NAME, "relay.attach"),
        (m::RelayListen::NAME, "relay.listen"),
        (m::RelayUnlisten::NAME, "relay.unlisten"),
        (m::HookList::NAME, "hook.list"),
        (m::HookInstall::NAME, "hook.install"),
        (m::HookRemove::NAME, "hook.remove"),
    ];
    for (a, b) in names {
        assert_eq!(a, b);
        assert!(mmux_proto::methods::METHODS.contains(&b));
    }
    for (a, b) in [
        (t::BusOutbound::NAME, "bus.outbound"),
        (t::BusInbound::NAME, "bus.inbound"),
        (t::RelayAccepted::NAME, "relay.accepted"),
        (t::RelayDetached::NAME, "relay.detached"),
    ] {
        assert_eq!(a, b);
        assert!(mmux_proto::events::TOPICS.contains(&b));
    }
    let d = EventData::decode("bus.inbound", &to_value(&msg()).unwrap()).unwrap();
    assert_eq!(d, EventData::BusInbound(msg()));
}

#[test]
fn topic_grammar() {
    for ok in ["a", "deploy.done", "a-b_c.d9", "x.y.z.a.b.c.d.e", &"a".repeat(32), &format!("{}.{}.{}.b", "a".repeat(32), "b".repeat(32), "c".repeat(32))] {
        assert!(topic_valid(ok), "{ok} should be valid");
    }
    let s128 = format!("{}.{}.{}.{}", "a".repeat(32), "b".repeat(32), "c".repeat(32), "d".repeat(29));
    assert_eq!(s128.len(), 128);
    assert!(topic_valid(&s128));
    let s129 = format!("{}.{}.{}.{}", "a".repeat(32), "b".repeat(32), "c".repeat(32), "d".repeat(30));
    assert_eq!(s129.len(), 129);
    let bad: &[&str] = &[
        "",
        "a.b.c.d.e.f.g.h.i", // 9 segments
        "Deploy.done",       // uppercase
        "deploy..done",      // empty segment
        ".deploy",
        "deploy.",
        "deploy.*", // patterns are not topics
        "deploy.**",
        "a b",
        "dé.ploy",
        &"a".repeat(33),
        &s129,
    ];
    for b in bad {
        assert!(!topic_valid(b), "{b:?} should be invalid");
    }
    // patterns
    for ok in ["*", "**", "deploy.*", "deploy.**", "a.*.c", "a.*.**"] {
        assert!(pattern_valid(ok), "{ok}");
    }
    for b in ["", "**.a", "a.**.b", "a..b", "A.*", "a.***", "a.b.c.d.e.f.g.h.*"] {
        assert!(!pattern_valid(b), "{b:?}");
    }
}

#[test]
fn pattern_table() {
    let table: &[(&str, &str, bool)] = &[
        ("*", "deploy", true),
        ("*", "deploy.done", false),
        ("deploy.*", "deploy.done", true),
        ("deploy.*", "deploy.a.b", false),
        ("deploy.*", "deploy", false),
        ("deploy.*", "deployx.done", false),
        ("deploy.**", "deploy.done", true),
        ("deploy.**", "deploy.a.b", true),
        ("deploy.**", "deploy", false), // ** is one or more
        ("deploy.**", "other.done", false),
        ("a.*.c", "a.b.c", true),
        ("a.*.c", "a.b.d", false),
        ("a.*.c", "a.c", false),
        ("a.*.c", "a.b.c.d", false),
        ("**", "a", true),
        ("**", "a.b.c", true),
        ("deploy.done", "deploy.done", true),
        ("deploy.done", "deploy.done.x", false),
        ("deploy.done", "deploy", false),
        ("a.**.c", "a.b.c", false), // ** only last
    ];
    for (p, t, want) in table {
        assert_eq!(topic_matches(p, t), *want, "{p} vs {t}");
    }
}

#[test]
fn specificity_orders_handlers() {
    assert_eq!(pattern_specificity("db.migrate"), (2, 2));
    assert_eq!(pattern_specificity("db.*"), (1, 2));
    assert_eq!(pattern_specificity("db.**"), (1, 2));
    assert_eq!(pattern_specificity("**"), (0, 1));
    let mut ps = ["**", "db.*", "db.migrate", "*.migrate"];
    ps.sort_by_key(|p| std::cmp::Reverse(pattern_specificity(p)));
    assert_eq!(ps[0], "db.migrate");
    assert_eq!(*ps.last().unwrap(), "**");
}

#[test]
fn sha256_vectors() {
    let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(hex(sha256::digest(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(hex(sha256::digest(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(
        hex(sha256::digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // streaming across block boundaries == one shot
    let big: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
    let mut h = sha256::Sha256::new();
    for c in big.chunks(37) {
        h.update(c);
    }
    assert_eq!(h.finish(), sha256::digest(&big));
    assert_eq!(hex(sha256::digest(&[b'a'; 1_000_000])), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
}

#[test]
fn bundle_sha256_is_stable_and_sensitive() {
    let base = bundle_sha256(&files());
    assert_eq!(base.len(), 64);
    assert!(base.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    // order independent
    let mut rev = files();
    rev.reverse();
    assert_eq!(bundle_sha256(&rev), base);
    // the documented encoding: sorted by path, path \0 mode \0 len \0 bytes
    let mut manual = Vec::new();
    let mut sorted = files();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for f in &sorted {
        manual.extend_from_slice(format!("{}\0{}\0{}\0", f.path, f.mode, f.bytes.len()).as_bytes());
        manual.extend_from_slice(&f.bytes);
    }
    assert_eq!(base, sha256::digest(&manual).iter().map(|x| format!("{x:02x}")).collect::<String>());
    // sensitive to mode, path and bytes
    let mut m = files();
    m[1].mode = 0o644;
    assert_ne!(bundle_sha256(&m), base);
    let mut p = files();
    p[1].path = "bin/notify2.sh".into();
    assert_ne!(bundle_sha256(&p), base);
    let mut b = files();
    b[0].bytes.push(b'\n');
    assert_ne!(bundle_sha256(&b), base);
    // moving a byte between path and content must not collide
    let a = vec![BundleFile { path: "ab".into(), mode: 1, bytes: b"c".to_vec() }];
    let c = vec![BundleFile { path: "a".into(), mode: 1, bytes: b"bc".to_vec() }];
    assert_ne!(bundle_sha256(&a), bundle_sha256(&c));
    assert_ne!(bundle_sha256(&[]), base);
}
