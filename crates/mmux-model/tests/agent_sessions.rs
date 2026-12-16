//! f52: agent sessions on the Agents tab through the reducer (harness/apps/CONTRACTS.md §17):
//! chips on agent rows, rows for sessions no agent row covers, the tag filter, the commands the
//! buttons run (→ Effect::AgentSessionCall), record changes, and the consent sheet's agents rows.
use mmux_model::agent_sessions::Click;
use mmux_model::agents::AgentFilter;
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_proto::agent_session::{AgentSession, Controller, Mode, SessionChange, StartedBy, StartedByKind};
use mmux_proto::agents::{AgentInfo, AgentListResult, AgentSource, AgentState};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use serde_json::json;

const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);

fn state() -> AppState {
    let mut s = AppState::new();
    for (id, name, local) in [(ATLAS, "atlas", true), (FORGE, "forge", false)] {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
    }
    reduce(&mut s, Intent::Tick { now_ms: 1_000 });
    s
}

fn rec(id: &str, pane: u128, mode: Mode, ctl: Option<&str>, tags: &[(&str, &str)]) -> AgentSession {
    AgentSession {
        id: serde_json::from_value(json!(id)).unwrap(),
        node: "atlas".into(),
        pane: PaneId::from_u128(pane),
        harness: "claude".into(),
        started_by: StartedBy { kind: if ctl.is_some() { StartedByKind::App } else { StartedByKind::Detected }, app: ctl.map(Into::into), role: None },
        controller: ctl.map(|a| Controller { app: a.into(), role: "worker".into(), node: "forge".into() }),
        mode,
        state: AgentState::Working,
        tags: tags.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        updated_ms: 5,
        ..Default::default()
    }
}

fn agent(pane: u128) -> AgentInfo {
    AgentInfo { pane: PaneId::from_u128(pane), address: "t1".into(), session: SessionId::from_u128(1), app: "claude".into(), label: "Claude Code".into(), state: AgentState::Working, source: AgentSource::Hook, ..Default::default() }
}

#[test]
fn rows_get_session_chips_and_sessions_without_a_row_are_listed() {
    let mut s = state();
    reduce(&mut s, Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![agent(201)], rev: 1 } });
    reduce(&mut s, Intent::AgentSessions { host_id: ATLAS, sessions: vec![rec("as-01JFXA0000000000000000HMN1", 201, Mode::Human, Some("beads-fleet"), &[("epic", "auth")])] });
    reduce(&mut s, Intent::AgentSessions { host_id: FORGE, sessions: vec![rec("as-01JFXA0000000000000000DTC1", 301, Mode::Auto, None, &[("epic", "billing")])] });
    let v = s.agents.view(&s, AgentFilter::All);
    assert_eq!(v.rows.len(), 2, "the agent row + the forge session's own row: {:?}", v.rows);
    let a = v.rows.iter().find(|r| r.pane == PaneRef::new(ATLAS, PaneId::from_u128(201))).unwrap();
    let cs = a.agent_session.as_ref().unwrap();
    assert_eq!(cs.controller.as_ref().unwrap().id, "insp.agents.controller:as-01JFXA0000000000000000HMN1");
    assert_eq!(cs.human.as_ref().unwrap().release_id, "insp.agents.release:as-01JFXA0000000000000000HMN1");
    assert_eq!(cs.tags[0].id, "insp.agents.tag:as-01JFXA0000000000000000HMN1:epic");
    let f = v.rows.iter().find(|r| r.pane.host_id == FORGE).unwrap();
    assert_eq!((f.label.as_str(), f.machine.as_str()), ("Claude Code", "forge"));
    assert_eq!(f.agent_session.as_ref().unwrap().started_by, "found running");
    // the pane header indicator
    assert_eq!(s.agents.sessions.pane_human(PaneRef::new(ATLAS, PaneId::from_u128(201))).unwrap().release_id, "pane.agentrelease:as-01JFXA0000000000000000HMN1");

    // tag filter: a chip click sets it; only matching rows; the pill clears it
    let Some(Click::TagFilter(Some((k, val)))) = s.agents.sessions.click("insp.agents.tag:as-01JFXA0000000000000000DTC1:epic") else { panic!() };
    reduce(&mut s, Intent::Command { text: format!("agents tagfilter {k}={val}") });
    let v = s.agents.view(&s, AgentFilter::All);
    assert_eq!(v.rows.iter().map(|r| r.pane.host_id).collect::<Vec<_>>(), [FORGE]);
    assert_eq!(v.tag_filter.as_ref().map(|t| (t.id.as_str(), t.label.as_str())), Some(("insp.agents.tagfilter:clear", "tag epic=billing")));
    reduce(&mut s, Intent::Command { text: "agents tagfilter clear".into() });
    assert_eq!(s.agents.view(&s, AgentFilter::All).rows.len(), 2);

    // Release → the control-socket call on the session's machine; the returned record ends human mode
    let fx = reduce(&mut s, Intent::Command { text: "agents release as-01JFXA0000000000000000HMN1".into() });
    let call = fx.iter().find_map(|e| match e {
        Effect::AgentSessionCall { host_id, method, params } => Some((*host_id, method.clone(), params.clone())),
        _ => None,
    });
    assert_eq!(call, Some((ATLAS, "agents.release".into(), json!({"session": "as-01JFXA0000000000000000HMN1"}))));
    let mut r = rec("as-01JFXA0000000000000000HMN1", 201, Mode::Auto, Some("beads-fleet"), &[("epic", "auth")]);
    r.updated_ms = 6;
    reduce(&mut s, Intent::AgentSessionChange { host_id: ATLAS, change: SessionChange { session: r, removed: false } });
    assert!(s.agents.view(&s, AgentFilter::All).rows.iter().all(|r| r.agent_session.as_ref().is_none_or(|c| c.human.is_none())));

    // tags: set / remove / ask
    let fx = reduce(&mut s, Intent::Command { text: "agents tag as-01JFXA0000000000000000HMN1 prio=high".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::AgentSessionCall { method, params, .. } if method == "agents.tag" && params["set"] == json!({"prio": "high"}))), "{fx:?}");
    let fx = reduce(&mut s, Intent::Command { text: "agents untag as-01JFXA0000000000000000HMN1 epic".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::AgentSessionCall { params, .. } if params["remove"] == json!(["epic"]))), "{fx:?}");
    reduce(&mut s, Intent::Command { text: "agents tag as-01JFXA0000000000000000HMN1".into() });
    assert!(s.palette.open && s.palette.prompt.as_ref().is_some_and(|p| p.command == "agents tag as-01JFXA0000000000000000HMN1"), "no tags: the prompt asks");
    // removed record / host gone
    reduce(&mut s, Intent::AgentSessionChange { host_id: FORGE, change: SessionChange { session: rec("as-01JFXA0000000000000000DTC1", 301, Mode::Auto, None, &[]), removed: true } });
    assert_eq!(s.agents.view(&s, AgentFilter::All).rows.len(), 1);
}

#[test]
fn consent_sheet_lists_agents_grants_in_plain_words_and_tool_names() {
    let mut s = state();
    let plan = json!({"app": "beads-fleet", "version": "2.0.0", "machines": {"forge": {
        "roles": ["worker"], "grants": ["agents.spawn", "agents.control", "agents.approve", "agents.tag", "agents.tools"],
        "tools": [{"name": "bead_show", "description": "Show a bead"}, {"name": "bead_close", "description": "Close a bead"}]}}});
    reduce(&mut s, Intent::AppConsent { plan });
    let v = s.apps.consent_view().unwrap();
    let g = |n: &str| v.grants.iter().find(|x| x.grant == n).unwrap().clone();
    assert!(g("agents.approve").powerful && !g("agents.spawn").powerful);
    assert!(g("agents.spawn").meaning.contains("start coding agents"));
    assert_eq!(g("agents.tools").tools.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["bead_show — Show a bead", "bead_close — Close a bead"]);
    assert!(g("agents.tag").tools.is_empty());
}

fn show(s: &mut AppState, host: HostId, session: u128, pane: PaneRef) {
    let node = mmux_model::layout::LayoutNode::leaf(pane);
    let l = mmux_model::layoutsync::SessionLayout::new(&node, "", Some(pane.pane_id), 1, "other");
    reduce(s, Intent::SessionLayoutLoaded { host_id: host, session: SessionId::from_u128(session), layout: l });
}

fn sidebar_names(s: &AppState) -> Vec<String> {
    s.view().sidebar.sessions.iter().map(|r| r.name.clone()).collect()
}

#[test]
fn attach_shows_an_app_agent_in_its_machines_workspace_without_taking_focus() {
    let mut s = state();
    let mine = PaneRef::new(ATLAS, PaneId::from_u128(1));
    show(&mut s, ATLAS, 10, mine);
    reduce(&mut s, Intent::Command { text: "workspace 2".into() });
    show(&mut s, FORGE, 11, PaneRef::new(FORGE, PaneId::from_u128(2)));
    reduce(&mut s, Intent::Command { text: "workspace 1".into() });
    // the app's own session on forge is not listed while no workspace shows it
    reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: FORGE, id: SessionId::from_u128(12), name: "app:factory/fx-1".into(), ..Default::default() } });
    assert!(!sidebar_names(&s).contains(&"app:factory/fx-1".to_string()));

    let sid = "as-01JFXA0000000000000000FAC1";
    let agent = PaneRef::new(FORGE, PaneId::from_u128(301));
    reduce(&mut s, Intent::AgentSessions { host_id: FORGE, sessions: vec![rec(sid, 301, Mode::Auto, Some("factory"), &[])] });
    let fx = reduce(&mut s, Intent::Command { text: format!("agents attach {sid} --background") });
    let want = format!("pane:{}", agent.pane_id);
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionAttach { host_id, name } if *host_id == FORGE && *name == want)), "{fx:?}");

    // the daemon's layout arrives: a tab in forge's workspace, behind the one already there
    show(&mut s, FORGE, 12, agent);
    assert_eq!((s.ws_index(), s.focused_pane()), ("1".to_string(), Some(mine)));
    let w2 = &s.workspaces["2"];
    assert_eq!((w2.tabs.len(), w2.active_tab), (2, 0));
    assert!(w2.tabs[1].layout.contains(agent));
    assert!(sidebar_names(&s).contains(&"app:factory/fx-1".to_string()));

    // in the foreground it brings the pane forward
    reduce(&mut s, Intent::Command { text: format!("agents attach {sid}") });
    assert_eq!((s.ws_index(), s.focused_pane()), ("2".to_string(), Some(agent)));
}
