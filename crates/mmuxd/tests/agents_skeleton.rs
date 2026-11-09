//! a02: one claude-like pane becomes an agent on `agent.list` and
//! `agent.state`, end to end in an in-process mmuxd (CONTRACTS §3).

mod common;

use std::{path::PathBuf, time::Duration};

use common::*;
use mmux_proto::{
    agents::{m as am, t as at, AgentInfo, AgentReportParams, AgentSource, AgentState, AgentStateEvent},
    error::ErrorCode,
    ids::PaneId,
    methods::{m, Empty, PaneKillParams},
};
use mmuxd::testclient::TestClient;

/// Condition waits (CONTRACTS: ≤ 3 s, never fixed sleeps).
const WAIT: Duration = Duration::from_secs(3);

/// `fake-agent.py` linked as `<dir>/bin/<name>` (a symlink, not a copy: macOS assesses every
/// new executable file on its first exec, and right after a rebuild that queue holds every
/// freshly linked test binary, so a per-test copy could wait seconds before it ran at all).
fn fake_agent(dir: &std::path::Path, name: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dst = bin.join(name);
    let _ = std::fs::remove_file(&dst); // a second agent of the same name: relink, as the copy overwrote
    std::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/fake-agent.py"), &dst).unwrap();
    dst
}

async fn agent_of<S: IO>(c: &mut TestClient<S>, pane: PaneId) -> Option<AgentInfo> {
    c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().find(|a| a.pane == pane)
}

/// Poll `agent.list` until `pred` holds for `pane`'s agent (≤ [`WAIT`]).
async fn wait_agent<S: IO>(c: &mut TestClient<S>, pane: PaneId, what: &str, pred: impl Fn(&AgentInfo) -> bool) -> AgentInfo {
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut last = None;
    while tokio::time::Instant::now() < deadline {
        last = agent_of(c, pane).await;
        if let Some(a) = last.as_ref().filter(|a| pred(a)) {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: last {last:?}");
}

fn state_events<S>(c: &TestClient<S>, pane: PaneId) -> Vec<AgentStateEvent> {
    c.events.iter().filter(|e| e.topic == "agent.state").filter_map(|e| e.decode::<at::AgentStateChanged>().ok()).filter(|e| e.agent.pane == pane).collect()
}

fn report(address: &str, state: Option<AgentState>) -> AgentReportParams {
    AgentReportParams { pane: PaneId::default(), address: Some(address.into()), state, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_pane_is_an_agent_end_to_end() {
    let env = start().await;
    let claude = fake_agent(env.dir.path(), "claude");
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let s = session(&mut c, None).await;
    let argv = vec![claude.to_string_lossy().into_owned(), "--osc".into(), "--script".into(), "work:1,ask".into()];
    let pane = spawn(&mut c, s, argv, (80, 24)).await.pane.id;

    // agent.list: working (osc), then blocked
    let w = wait_agent(&mut c, pane, "working", |a| a.state == AgentState::Working).await;
    assert_eq!((w.app.as_str(), w.source, w.address.as_str(), w.session), ("claude", AgentSource::Osc, "t1", s), "{w:?}");
    let b = wait_agent(&mut c, pane, "blocked", |a| a.state == AgentState::Blocked).await;
    assert_eq!((b.app.as_str(), b.source), ("claude", AgentSource::Osc));
    assert!(b.at >= w.at && b.age_ms < 60_000, "{b:?}");

    // the subscriber got working then blocked, in order, with increasing seq
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.agent.state == AgentState::Blocked)).await, "blocked event");
    let evs = state_events(&c, pane);
    let order: Vec<(AgentState, u64, Option<AgentState>)> = evs.iter().map(|e| (e.agent.state, e.agent.seq, e.prev)).collect();
    eprintln!("events: {order:?}");
    let wi = evs.iter().position(|e| e.agent.state == AgentState::Working && e.agent.source == AgentSource::Osc).expect("working event");
    let bi = evs.iter().position(|e| e.agent.state == AgentState::Blocked).expect("blocked event");
    assert!(wi < bi, "working before blocked: {order:?}");
    assert!(evs.windows(2).all(|p| p[0].agent.seq < p[1].agent.seq), "seq strictly increasing in arrival order: {order:?}");
    assert_eq!(evs[bi].prev, Some(AgentState::Working), "{order:?}");
    assert!(evs.iter().all(|e| !e.gone && e.agent.app == "claude"));
    assert!(b.seq > w.seq, "list seq bumps: {} then {}", w.seq, b.seq);

    // agent.report by address from a second connection. On t1 OSC has spoken,
    // so a hook report answers with the agent but leaves its state (§4: Osc > Hook).
    let mut c2 = env.client().await;
    let r = c2.ok::<am::AgentReport>(&report("t1", Some(AgentState::Done))).await;
    assert_eq!((r.pane, r.state, r.source), (pane, AgentState::Blocked, AgentSource::Osc), "osc wins over hook: {r:?}");
    // t2: the same fake claude without --osc; the report updates it
    let hooked = spawn(&mut c, s, vec![claude.to_string_lossy().into_owned()], (80, 24)).await.pane.id;
    let r = c2.ok::<am::AgentReport>(&AgentReportParams { detail: Some("turn complete".into()), app: Some("claude".into()), ..report("t2", Some(AgentState::Done)) }).await;
    assert_eq!((r.pane, r.address.as_str(), r.state, r.source, r.detail.as_deref()), (hooked, "t2", AgentState::Done, AgentSource::Hook, Some("turn complete")), "{r:?}");
    assert_eq!(r.app, "claude", "{r:?}");
    assert!(r.seq > b.seq);
    let d = wait_agent(&mut c, hooked, "done", |a| a.state == AgentState::Done).await;
    assert_eq!((d.seq, d.source), (r.seq, AgentSource::Hook));
    assert!(c.wait_until(WAIT, |c| state_events(c, hooked).iter().any(|e| e.agent.state == AgentState::Done && e.agent.seq == r.seq)).await, "done event");
    let list = c.ok::<am::AgentList>(&Empty {}).await;
    assert_eq!(list.agents.iter().map(|a| (a.address.as_str(), a.state)).collect::<Vec<_>>(), vec![("t1", AgentState::Blocked), ("t2", AgentState::Done)]);
    assert!(list.rev >= r.seq);

    // bad addresses
    assert_eq!(c2.call::<am::AgentReport>(&report("t99", Some(AgentState::Idle))).await.unwrap().unwrap_err().code, ErrorCode::NotFound);
    let by_id = AgentReportParams { pane: PaneId::new(), state: Some(AgentState::Idle), ..Default::default() };
    assert_eq!(c2.call::<am::AgentReport>(&by_id).await.unwrap().unwrap_err().code, ErrorCode::NotFound);

    // 25 reports within a second → at least one Busy
    let t0 = std::time::Instant::now();
    let mut busy = 0;
    for i in 0..25 {
        let st = if i % 2 == 0 { AgentState::Working } else { AgentState::Done };
        match c2.call::<am::AgentReport>(&report("t2", Some(st))).await.unwrap() {
            Ok(_) => {}
            Err(e) if e.code == ErrorCode::Busy => busy += 1,
            Err(e) => panic!("report {i}: {e:?}"),
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(1), "25 reports took {:?}", t0.elapsed());
    assert!(busy >= 1, "no Busy in 25 reports");

    // killing the pane: gone
    let _: Empty = c.ok::<m::PaneKill>(&PaneKillParams { pane, signal: Some(9) }).await;
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.gone)).await, "gone event");
    let gone = state_events(&c, pane).into_iter().find(|e| e.gone).unwrap();
    assert_eq!((gone.agent.address.as_str(), gone.agent.app.as_str()), ("t1", "claude"));
    let last_seq = state_events(&c, pane).iter().map(|e| e.agent.seq).max().unwrap();
    assert_eq!(gone.agent.seq, last_seq, "gone is the last change");
    assert!(agent_of(&mut c, pane).await.is_none(), "gone from agent.list");
    let all: Vec<String> = c.events.iter().filter_map(|e| e.decode::<at::AgentStateChanged>().ok()).map(|e| format!("{}:{}:{}:{}{}", e.agent.seq, e.agent.address, e.agent.state.as_str(), e.agent.source.as_str(), if e.gone { ":gone" } else { "" })).collect();
    eprintln!("all agent.state events: {}", all.join(" "));
}

/// `agent.configure` checks limits and keeps the merged table in memory.
#[tokio::test(flavor = "multi_thread")]
async fn configure_validates_limits() {
    use mmux_proto::agents::{AgentConfigureParams, AgentTable, ProgramRule, MAX_PATTERNS};
    let env = start().await;
    let mut c = env.client().await;
    let mut t = AgentTable::default();
    t.programs.insert("my-agent".into(), ProgramRule { r#match: vec!["my-agent".into()], label: Some("My Agent".into()), ..Default::default() });
    let r = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: t.clone() }).await;
    assert!(r.apps.contains(&"my-agent".to_owned()), "{r:?}");
    t.programs.insert("bad".into(), ProgramRule { blocked: vec!["x".into(); MAX_PATTERNS + 1], ..Default::default() });
    assert_eq!(c.call::<am::AgentConfigure>(&AgentConfigureParams { table: t }).await.unwrap().unwrap_err().code, ErrorCode::InvalidParams);

    // a pane whose agent comes only from agent.report shows the pushed label
    let s = session(&mut c, None).await;
    let pane = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;
    let r = c.ok::<am::AgentReport>(&AgentReportParams { pane, state: Some(AgentState::Working), app: Some("my-agent".into()), ..Default::default() }).await;
    assert_eq!((r.app.as_str(), r.label.as_str(), r.source), ("my-agent", "My Agent", AgentSource::Hook));
    // no app → "agent"
    let p2 = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;
    let r = c.ok::<am::AgentReport>(&AgentReportParams { pane: p2, state: Some(AgentState::Blocked), event: Some("Notification".into()), ..Default::default() }).await;
    assert_eq!((r.app.as_str(), r.detail.as_deref()), ("agent", Some("Notification")));
    let list = c.ok::<am::AgentList>(&Empty {}).await.agents;
    assert_eq!(list.iter().map(|a| a.address.as_str()).collect::<Vec<_>>(), vec!["t1", "t2"], "address order");
    // ended → gone
    let r = c.ok::<am::AgentReport>(&AgentReportParams { pane: p2, ended: true, ..Default::default() }).await;
    assert_eq!(r.pane, p2);
    assert!(agent_of(&mut c, p2).await.is_none());
}
