//! GH #28: the sidebar footer is a small tabbed panel: Agents (default: every agent session on every machine, where
//! it is on the Mac) and Hosts, with counts; the tab and the dragged height persist with the workspaces. The rows
//! are the inspector Agents tab's (one model: `AgentsModel::footer`), ordered like `focus agent next`; a managed
//! session no workspace shows opens with `agents attach`. `focus panel agents` gives the list the keyboard
//! (`[mode.agents.binding]`: j/k ↑/↓ move, ⏎ opens, esc back).
use mmux_model::agents::AgentFilter;
use mmux_model::command::{self, Command};
use mmux_model::keys::{self, KeyEvent};
use mmux_model::layout::PaneRef;
use mmux_model::registry;
use mmux_model::store::*;
use mmux_model::view::{metrics, SidebarFootTab};
use mmux_proto::agent_session::{AgentSession, Controller, Mode, StartedBy, StartedByKind};
use mmux_proto::agents::{AgentInfo, AgentListResult, AgentSource, AgentState};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use serde_json::json;

const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);
const FACTORY: &str = "as-01JFXA0000000000000000FAC1";

fn p(h: HostId, n: u128) -> PaneRef { PaneRef::new(h, PaneId::from_u128(n)) }

fn run(s: &mut AppState, text: &str) -> Vec<Effect> { reduce(s, Intent::Command { text: text.into() }) }

/// `pane` as the only pane of a tab in the current workspace (its session's layout arrived).
fn show(s: &mut AppState, host: HostId, session: u128, pane: PaneRef) {
    let node = mmux_model::layout::LayoutNode::leaf(pane);
    let l = mmux_model::layoutsync::SessionLayout::new(&node, "", Some(pane.pane_id), 1, "other");
    reduce(s, Intent::SessionLayoutLoaded { host_id: host, session: SessionId::from_u128(session), layout: l });
}

fn agent(pane: u128, session: u128, state: AgentState, age_ms: u64) -> AgentInfo {
    AgentInfo { pane: PaneId::from_u128(pane), address: "t1".into(), session: SessionId::from_u128(session), app: "claude".into(), label: "Claude Code".into(), state, source: AgentSource::Hook, age_ms, ..Default::default() }
}

fn factory_session() -> AgentSession {
    AgentSession {
        id: serde_json::from_value(json!(FACTORY)).unwrap(),
        node: "forge".into(),
        pane: PaneId::from_u128(401),
        harness: "claude".into(),
        started_by: StartedBy { kind: StartedByKind::App, app: Some("factory".into()), role: None },
        controller: Some(Controller { app: "factory".into(), role: "worker".into(), node: "forge".into() }),
        mode: Mode::Auto,
        state: AgentState::Working,
        tags: [("factory/bead", "fx-0d7.3"), ("epic", "auth")].iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        updated_ms: 5,
        ..Default::default()
    }
}

/// Workspace 1 shows atlas `hero` (a working Claude titled by its task); workspace 2 shows forge `main` (blocked).
/// Not on the Mac: an idle atlas agent, a done forge agent, and the factory app's managed session (no agent row).
fn state() -> AppState {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    for (id, name, local) in [(ATLAS, "atlas", true), (FORGE, "forge", false)] {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
    }
    for (h, id, name) in [(ATLAS, 10, "hero"), (FORGE, 11, "main"), (ATLAS, 12, "scratch"), (FORGE, 13, "bench")] {
        reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: h, id: SessionId::from_u128(id), name: name.into(), ..Default::default() } });
    }
    reduce(&mut s, Intent::Tick { now_ms: 600_000 });
    show(&mut s, ATLAS, 10, p(ATLAS, 201));
    run(&mut s, "workspace 2");
    show(&mut s, FORGE, 11, p(FORGE, 301));
    run(&mut s, "workspace 1");
    reduce(&mut s, Intent::PaneUpdate { pane: p(ATLAS, 201), info: PaneInfo { title: "✳ fix PR #3046064".into(), session_id: Some(SessionId::from_u128(10)), session_name: Some("hero".into()), ..Default::default() } });
    reduce(&mut s, Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![agent(201, 10, AgentState::Working, 240_000), agent(202, 12, AgentState::Idle, 60_000)], rev: 1 } });
    let mut blocked = agent(301, 11, AgentState::Blocked, 60_000);
    blocked.detail = Some("permission: Bash".into());
    reduce(&mut s, Intent::AgentsList { host_id: FORGE, list: AgentListResult { agents: vec![blocked, agent(302, 13, AgentState::Done, 30_000)], rev: 1 } });
    reduce(&mut s, Intent::AgentSessions { host_id: FORGE, sessions: vec![factory_session()] });
    s
}

fn keys_of(s: &AppState) -> Vec<String> { s.view().sidebar.foot.agents.iter().map(|r| r.key.clone()).collect() }

/// A key while the Agents list has the keyboard, as mmux-ffi runs it (`[mode.agents.binding]` before the keymap).
fn press(s: &mut AppState, k: &str) -> Vec<Effect> {
    assert!(s.agents_foot_keys(), "the Agents list has the keyboard");
    let ev = KeyEvent::from_chord(keys::parse_ctl_keys(k).unwrap()[0]);
    let commands = registry::field_key_commands(s, "agents", &ev).unwrap_or_else(|| panic!("{k} is bound in mode agents"));
    reduce(s, Intent::Commands { commands })
}

#[test]
fn agents_tab_lists_every_agent_session_with_where_it_is() {
    let s = state();
    let vm = s.view();
    let f = &vm.sidebar.foot;
    assert_eq!(f.tab, SidebarFootTab::Agents, "Agents is the default tab");
    let tabs: Vec<(&str, &str, &str, bool)> = f.tabs.iter().map(|t| (t.id.as_str(), t.label.as_str(), t.count.as_str(), t.active)).collect();
    assert_eq!(tabs, [("sidebar.foot.tab:agents", "Agents", "◆1 ●2 ✓1", true), ("sidebar.foot.tab:hosts", "Hosts", "2", false)]);
    assert_eq!(f.tabs[0].count_state, Some(AgentState::Blocked), "the count wears the top state's colour");
    assert_eq!(f.empty, None);

    // like `focus agent next`: blocked, working, done (unseen), idle; the inspector puts done before working
    let factory = p(FORGE, 401);
    let want = [p(FORGE, 301), p(ATLAS, 201), factory, p(FORGE, 302), p(ATLAS, 202)].map(|x| x.to_string());
    assert_eq!(keys_of(&s), want);
    let insp: Vec<String> = s.agents.view(&s, AgentFilter::All).rows.iter().map(|r| r.key.clone()).collect();
    assert_eq!(insp[..3], [p(FORGE, 301), p(FORGE, 302), p(ATLAS, 201)].map(|x| x.to_string()));
    let (mut a, mut b) = (insp.clone(), keys_of(&s));
    a.sort();
    b.sort();
    assert_eq!(a, b, "one model: the footer and the inspector Agents tab list the same agents");

    let row = |pr: PaneRef| f.agents.iter().find(|r| r.pane == pr).unwrap();
    // line 1: glyph, the task title (Claude's, without its mark), the time in state
    let hero = row(p(ATLAS, 201));
    assert_eq!((hero.id.as_str(), hero.glyph.as_str(), hero.title.as_str(), hero.age.as_str()), (format!("sidebar.foot.agent:{}", p(ATLAS, 201)).as_str(), "●", "fix PR #3046064", "4m"));
    // line 2: the workspace chip (index, its key), the session, the host
    let ws = hero.workspace.as_ref().expect("workspace chip");
    assert_eq!((ws.index.as_str(), ws.key.clone()), ("1", s.active.keymap.display_binding(&Command::Workspace("1".into()))));
    assert_eq!((hero.session.as_str(), hero.machine.as_str(), hero.attach.as_deref()), ("hero", "atlas", None));
    // blocked: the note; no task title: the session name
    let main = row(p(FORGE, 301));
    assert_eq!((main.title.as_str(), main.note.as_deref(), main.workspace.as_ref().map(|w| w.index.as_str())), ("main", Some("permission: Bash"), Some("2")));
    // an agent on a pane no workspace shows (no managed session): no chip, nothing to attach
    let scratch = row(p(ATLAS, 202));
    assert_eq!((scratch.workspace.as_ref(), scratch.attach.as_deref()), (None, None));
    // the factory's managed session with no pane on the Mac: attach it; its app chip from its own tag
    let fac = row(factory);
    assert_eq!((fac.attach.as_deref(), fac.workspace.as_ref(), fac.app_chip.as_deref()), (Some(FACTORY), None, Some("factory · fx-0d7.3")));
    assert_eq!(fac.title, "Claude Code", "no session name: the harness");
}

#[test]
fn the_inspector_tag_filter_does_not_narrow_the_footer() {
    let mut s = state();
    run(&mut s, "agents tagfilter epic=auth");
    assert_eq!(s.agents.view(&s, AgentFilter::All).rows.len(), 1);
    assert_eq!(keys_of(&s).len(), 5);
}

#[test]
fn opening_a_row_focuses_its_pane_or_attaches_the_managed_session() {
    let mut s = state();
    assert_eq!(s.ws_index(), "1");
    // a click on a row (the router: `agents enter <key>`) switches workspace and focuses the pane
    let id = format!("sidebar.foot.agent:{}", p(FORGE, 301));
    let c = registry::route_click(&s, &id, 1).expect("routed");
    assert_eq!(c, command::parse_chain(&format!("agents enter {}", p(FORGE, 301))).unwrap());
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!((s.ws_index(), s.focused_pane()), ("2".to_string(), Some(p(FORGE, 301))));
    // the factory session has no pane on the Mac: `agents attach` into forge's workspace, focused when it lands
    let fx = run(&mut s, &format!("agents enter {}", p(FORGE, 401)));
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionAttach { host_id, name } if *host_id == FORGE && *name == format!("pane:{}", PaneId::from_u128(401)))), "{fx:?}");
    run(&mut s, "workspace 1");
    show(&mut s, FORGE, 14, p(FORGE, 401));
    assert_eq!((s.ws_index(), s.focused_pane()), ("2".to_string(), Some(p(FORGE, 401))));
    let fac = s.view().sidebar.foot.agents.into_iter().find(|r| r.pane == p(FORGE, 401)).unwrap();
    assert_eq!((fac.attach, fac.workspace.map(|w| w.index)), (None, Some("2".into())), "now shown: a chip, no attach");
}

#[test]
fn focus_panel_agents_gives_the_list_the_keyboard() {
    let mut s = state();
    run(&mut s, "sidebar footer hosts; panel toggle sidebar");
    assert!(!s.sidebar_visible);
    run(&mut s, "focus panel agents");
    assert_eq!(s.focus, FocusArea::Agents);
    assert_eq!(s.focus.name(), "agents");
    assert!(s.sidebar_visible && s.sidebar_foot == SidebarFootTab::Agents, "shown, on its tab");
    let all = keys_of(&s);
    let sel = |s: &AppState| {
        let f = s.view().sidebar.foot;
        assert!(f.focused);
        f.selected.map(|id| id.strip_prefix("sidebar.foot.agent:").unwrap().to_owned())
    };
    assert_eq!(sel(&s).as_deref(), Some(all[0].as_str()), "the first row (the one that needs you)");
    press(&mut s, "j");
    assert_eq!(sel(&s).as_deref(), Some(all[1].as_str()));
    press(&mut s, "<down>");
    press(&mut s, "k");
    assert_eq!(sel(&s).as_deref(), Some(all[1].as_str()));
    press(&mut s, "<up>");
    press(&mut s, "<up>");
    assert_eq!(sel(&s).as_deref(), Some(all[4].as_str()), "wraps");
    // ⏎ opens the selected row: hero is in workspace 1
    press(&mut s, "<down>");
    press(&mut s, "<down>");
    assert_eq!(sel(&s).as_deref(), Some(all[1].as_str()));
    run(&mut s, "workspace 2");
    press(&mut s, "<cr>");
    assert_eq!((s.ws_index(), s.focused_pane(), s.focus.clone()), ("1".to_string(), Some(p(ATLAS, 201)), FocusArea::Pane));
    // esc goes back to the pane; `agents select <key>` picks a row
    run(&mut s, "focus panel agents");
    assert_eq!(sel(&s).as_deref(), Some(all[1].as_str()), "keeps its selection");
    run(&mut s, &format!("agents select {}", all[3]));
    assert_eq!(sel(&s).as_deref(), Some(all[3].as_str()));
    press(&mut s, "<esc>");
    assert_eq!(s.focus, FocusArea::Pane);
    assert!(!s.view().sidebar.foot.focused);
    // the Hosts tab takes the keyboard back
    run(&mut s, "focus panel agents; sidebar footer hosts");
    assert_eq!((s.focus.clone(), s.agents_foot_keys()), (FocusArea::Pane, false));
}

#[test]
fn the_tab_and_height_persist_with_the_workspaces() {
    let mut s = state();
    assert!(!s.persist_json().contains("sidebar_foot"), "the defaults leave the state file as it was");
    let c = registry::route_click(&s, "sidebar.foot.tab:hosts", 1).unwrap();
    let fx = reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!(s.view().sidebar.foot.tab, SidebarFootTab::Hosts);
    let json = fx.iter().find_map(|e| if let Effect::Persist { json } = e { Some(json.clone()) } else { None }).expect("persisted");
    assert!(json.contains(r#""sidebar_foot":"hosts""#), "{json}");
    reduce(&mut s, Intent::SidebarFootResize { height: Some(200.0) });
    let mut t = AppState::new();
    reduce(&mut t, Intent::Restore { json: s.persist_json() });
    assert_eq!((t.sidebar_foot, t.sidebar_foot_h), (SidebarFootTab::Hosts, Some(200.0)));
    run(&mut t, "sidebar footer toggle");
    assert_eq!(t.sidebar_foot, SidebarFootTab::Agents);
    assert!(command::parse("sidebar footer elsewhere").is_err());
}

#[test]
fn no_agents_shows_the_empty_line() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    let vm = s.view();
    assert_eq!(vm.sidebar.foot.empty.as_deref(), Some("No agents running"));
    assert_eq!(vm.sidebar.foot.tabs[0].count, "");
    assert_eq!(vm.windows[0].sidebar_scroll.footer_top, 900.0 - metrics::SIDEBAR_FOOT_TABS_H - metrics::SIDEBAR_FOOT_EMPTY_H);
    let ids: Vec<String> = s.element_tree(1).children.iter().find(|e| e.id == "sidebar").unwrap().children.iter().map(|e| e.id.clone()).collect();
    assert!(ids.iter().any(|i| i == "sidebar.foot.empty") && ids.iter().any(|i| i == "sidebar.foot.tab:agents"), "{ids:?}");
}

#[test]
fn the_footer_fits_six_rows_scrolls_after_and_keeps_the_dragged_height() {
    let mut s = state();
    let more: Vec<AgentInfo> = (0..5).map(|i| agent(210 + i, 12, AgentState::Idle, 1_000)).collect();
    reduce(&mut s, Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: [vec![agent(201, 10, AgentState::Working, 240_000)], more].concat(), rev: 2 } });
    let n = keys_of(&s).len();
    assert_eq!(n, 9);
    let (tabs, row) = (metrics::SIDEBAR_FOOT_TABS_H, metrics::SIDEBAR_AGENT_H);
    let l = s.view().windows[0].sidebar_scroll;
    assert_eq!(900.0 - l.footer_top, tabs + 8.0 + 6.0 * row, "about six rows");
    assert_eq!(l.host_max, 3.0 * row, "the rest scrolls");
    // the selected row stays in view while the list has the keyboard
    run(&mut s, "focus panel agents");
    let last = keys_of(&s)[n - 1].clone();
    run(&mut s, &format!("agents select {last}"));
    assert_eq!(s.view().windows[0].sidebar_scroll.host_offset, 3.0 * row);
    // the divider: dragged taller, kept (and clamped to leave the list room); a double click fits again
    reduce(&mut s, Intent::SidebarFootResize { height: Some(500.0) });
    assert_eq!(s.view().windows[0].sidebar_scroll.footer_top, 400.0);
    reduce(&mut s, Intent::SidebarFootResize { height: Some(5_000.0) });
    assert_eq!(s.view().windows[0].sidebar_scroll.footer_top, 50.0 + metrics::SIDEBAR_LIST_MIN_H);
    reduce(&mut s, Intent::SidebarFootResize { height: None });
    assert_eq!(s.view().windows[0].sidebar_scroll.footer_top, l.footer_top);
    // footer elements: tabs and rows (state, selected)
    let side = s.element_tree(1).children.into_iter().find(|e| e.id == "sidebar").unwrap();
    let el = side.children.iter().find(|e| e.id == format!("sidebar.foot.agent:{last}")).expect("row element");
    assert!(el.state.contains(&"idle".to_string()) && el.state.contains(&"selected".to_string()), "{:?}", el.state);
}
