//! a01: agent tracking wire types (CONTRACTS §3). Every type round-trips
//! through a real CTRL frame (msgpack), decodes as `Call::Unknown` /
//! `EventData::Unknown` (old peers never break), and fills defaults for
//! missing fields / ignores unknown ones.
//!
//! JSON round trip of the same types: `mmux-model/src/agents.rs` tests
//! (mmux-proto has no serde_json dev-dependency).

use std::collections::BTreeMap;

use mmux_proto::{
    agents::{self, m, t, *},
    envelope::{Envelope, Event, Request, Response},
    events::{EventData, Topic},
    frame::Frame,
    handshake::caps,
    ids::{PaneId, SessionId},
    labels::{AgentStatus, PaneLabels},
    methods::{Call, Empty, Method},
    value::{from_msgpack, to_msgpack, to_value, Value},
};

fn through_frame(env: &Envelope) -> Envelope {
    let f = Frame::ctrl(env).unwrap();
    let wire = f.to_bytes().unwrap();
    use tokio_util::codec::Decoder;
    let back = mmux_proto::FrameCodec.decode(&mut bytes::BytesMut::from(&wire[..])).unwrap().unwrap();
    back.envelope().unwrap()
}

/// Params go out as a request that decodes as `Call::Unknown` and comes back
/// through [`agents::decode`]; the result comes back through a response.
fn rt<M: Method>(params: M::Params, result: M::Result, want: AgentCall)
where
    M::Params: PartialEq,
    M::Result: PartialEq,
{
    let req = Request::typed::<M>(9, &params).unwrap();
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    assert_eq!(back, req);
    let call = back.call().unwrap();
    assert!(matches!(call, Call::Unknown { .. }), "{} must decode as Unknown for old peers", M::NAME);
    assert_eq!(call.method(), M::NAME);
    assert_eq!(agents::decode(&call).unwrap().unwrap(), want);

    let resp = Response::ok::<M>(9, &result).unwrap();
    let Envelope::Response(back) = through_frame(&Envelope::Response(resp)) else { panic!() };
    assert_eq!(back.decode::<M>().unwrap().unwrap(), result, "{} result", M::NAME);
}

fn info() -> AgentInfo {
    AgentInfo {
        pane: PaneId::from_u128(7),
        address: "t7".into(),
        session: SessionId::from_u128(3),
        app: "claude".into(),
        label: "Claude Code".into(),
        state: AgentState::Blocked,
        source: AgentSource::Hook,
        at: 1_700_000_000_000,
        age_ms: 95_000,
        pid: Some(4242),
        cwd: Some("/src/mmux".into()),
        detail: Some("permission: Bash".into()),
        seq: 12,
        via: None,
    }
}

fn table() -> AgentTable {
    let mut programs = BTreeMap::new();
    programs.insert(
        "my-agent".to_owned(),
        ProgramRule {
            enabled: true,
            r#match: vec!["my-agent".into()],
            argv: vec!["-m my_agent".into()],
            label: Some("My Agent".into()),
            blocked: vec!["Do you want to proceed?".into()],
            idle: vec!["^> $".into()],
            working: vec!["esc to interrupt".into()],
            screen: Some(false),
            fingerprint: Some(false),
        },
    );
    programs.insert("goose".to_owned(), ProgramRule { enabled: false, ..Default::default() });
    AgentTable { enabled: true, heuristics: false, programs, timing: AgentTiming { quiet_ms: 9000, ..Default::default() } }
}

#[test]
fn methods_round_trip_as_unknown() {
    rt::<m::AgentList>(Empty {}, AgentListResult { agents: vec![info(), AgentInfo::default()], rev: 4 }, AgentCall::List);
    let report = AgentReportParams {
        pane: PaneId::default(),
        address: Some("t7".into()),
        state: Some(AgentState::Blocked),
        ended: false,
        app: Some("claude".into()),
        event: Some("Notification".into()),
        detail: Some("permission: Bash".into()),
        cwd: Some("/home/dev/work".into()),
        session: Some("01a2485c".into()),
    };
    rt::<m::AgentReport>(report.clone(), info(), AgentCall::Report(report));
    let ended = AgentReportParams { pane: PaneId::from_u128(7), ended: true, ..Default::default() };
    rt::<m::AgentReport>(ended.clone(), AgentInfo::default(), AgentCall::Report(ended));
    let conf = AgentConfigureParams { table: table() };
    rt::<m::AgentConfigure>(conf.clone(), AgentConfigureResult { apps: vec!["claude".into(), "my-agent".into()] }, AgentCall::Configure(conf));
}

#[test]
fn names_are_frozen() {
    assert_eq!(m::AgentList::NAME, "agent.list");
    assert_eq!(m::AgentReport::NAME, "agent.report");
    assert_eq!(m::AgentConfigure::NAME, "agent.configure");
    assert_eq!(agents::METHODS, &["agent.list", "agent.report", "agent.configure"]);
    assert_eq!(t::AgentStateChanged::NAME, "agent.state");
    assert_eq!(agents::TOPICS, &["agent.state"]);
    assert_eq!(caps::AGENTS, "agents");
    for name in agents::METHODS {
        assert!(!mmux_proto::methods::METHODS.contains(name), "{name} must not be a typed Call");
    }
}

#[test]
fn state_event_round_trips_as_unknown() {
    for ev in [
        AgentStateEvent { agent: info(), prev: Some(AgentState::Working), gone: false },
        AgentStateEvent { agent: info(), prev: None, gone: true },
    ] {
        let e = Event::typed::<t::AgentStateChanged>(&ev).unwrap();
        let Envelope::Event(back) = through_frame(&Envelope::Event(e.clone())) else { panic!() };
        assert_eq!(back, e);
        assert_eq!(back.topic, "agent.state");
        assert!(matches!(back.data().unwrap(), EventData::Unknown { .. }));
        assert_eq!(back.decode::<t::AgentStateChanged>().unwrap(), ev);
    }
}

#[test]
fn other_methods_and_bad_params() {
    let other = Call::Unknown { method: "agent.lisst".into(), params: to_value(&Empty {}).unwrap() };
    assert!(agents::decode(&other).is_none());
    let bad = Call::Unknown { method: "agent.report".into(), params: Value::from("nope") };
    assert!(agents::decode(&bad).unwrap().is_err());
    // labels' decoder doesn't claim agent methods, and the other way round
    let list = Call::Unknown { method: "agent.list".into(), params: to_value(&Empty {}).unwrap() };
    assert!(mmux_proto::labels::decode(&list).is_none());
    let labels = Call::Unknown { method: "pane.label.list".into(), params: to_value(&Empty {}).unwrap() };
    assert!(agents::decode(&labels).is_none());
}

#[test]
fn every_type_round_trips_msgpack() {
    fn mp<T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(v: T) {
        assert_eq!(from_msgpack::<T>(&to_msgpack(&v).unwrap()).unwrap(), v);
    }
    mp(info());
    mp(AgentListResult { agents: vec![info()], rev: 1 });
    mp(AgentStateEvent { agent: info(), prev: Some(AgentState::Idle), gone: false });
    mp(AgentReportParams { pane: PaneId::from_u128(1), state: Some(AgentState::Done), ..Default::default() });
    mp(AgentConfigureParams { table: table() });
    mp(AgentConfigureResult { apps: vec!["claude".into()] });
    mp(table());
    mp(ProgramRule::default());
    mp(AgentTiming::default());
    for s in [AgentSource::Osc, AgentSource::Hook, AgentSource::Screen, AgentSource::Process] {
        mp(s);
        assert_eq!(from_msgpack::<String>(&to_msgpack(&s).unwrap()).unwrap(), s.as_str());
    }
}

#[test]
fn defaults_match_contract() {
    let t = AgentTiming::default();
    assert_eq!(
        (t.appear_ms, t.gone_ms, t.scan_ms, t.active_window_ms, t.quiet_ms, t.min_work_ms, t.coalesce_ms),
        (500, 1000, 1000, 2000, 4000, 3000, 250)
    );
    let table = AgentTable::default();
    assert!(table.enabled && table.heuristics && table.programs.is_empty());
    assert!(ProgramRule::default().enabled, "a rule is on unless it says enabled = false");
    assert_eq!((MAX_PROGRAMS, MAX_PATTERNS, MAX_PATTERN, MAX_DETAIL, REPORT_RATE, SCREEN_LINES), (64, 16, 128, 256, 20, 8));
}

#[test]
fn missing_and_unknown_fields() {
    // a newer daemon adds fields; an older one leaves some out
    let mut map = vec![
        (Value::from("app"), Value::from("codex")),
        (Value::from("state"), Value::from("working")),
        (Value::from("from_the_future"), Value::from(1)),
    ];
    let a: AgentInfo = from_msgpack(&to_msgpack(&Value::Map(map.clone())).unwrap()).unwrap();
    assert_eq!((a.app.as_str(), a.state, a.source, a.seq, a.pid), ("codex", AgentState::Working, AgentSource::Process, 0, None));
    // a partial timing keeps the other defaults
    map = vec![(Value::from("quiet_ms"), Value::from(9000))];
    let t: AgentTiming = from_msgpack(&to_msgpack(&Value::Map(map)).unwrap()).unwrap();
    assert_eq!(t, AgentTiming { quiet_ms: 9000, ..Default::default() });
    let r: ProgramRule = from_msgpack(&to_msgpack(&Value::Map(vec![])).unwrap()).unwrap();
    assert!(r.enabled);
}

#[test]
fn old_shape_pane_labels_still_decode() {
    // h10 daemons: no pid, agent_status without app
    let status = Value::Map(vec![(Value::from("state"), Value::from("blocked")), (Value::from("at"), Value::from(5u64))]);
    let old = Value::Map(vec![
        (Value::from("pane"), to_value(&PaneId::from_u128(7)).unwrap()),
        (Value::from("address"), Value::from("t7")),
        (Value::from("labels"), Value::Map(vec![(Value::from("agent.model"), Value::from("opus"))])),
        (Value::from("agent_status"), status),
    ]);
    let p: PaneLabels = from_msgpack(&to_msgpack(&old).unwrap()).unwrap();
    assert_eq!(p.address, "t7");
    assert_eq!(p.pid, None);
    assert_eq!(p.agent_status, Some(AgentStatus { state: AgentState::Blocked, app: None, at: 5 }));
    assert_eq!(p.labels.get("agent.model").map(String::as_str), Some("opus"));
    // the h10 topics are unchanged
    assert_eq!(mmux_proto::labels::TOPICS, &["pane.labels", "pane.agent_status"]);
}
