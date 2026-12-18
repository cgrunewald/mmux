//! GH #3: app panels open as web panes get a sidebar row under their workspace: the panel title,
//! the app's live `[ui] status` text as the second line, the status item's health as the
//! attention marker (like a waiting session), click = focus the web pane. Session rows,
//! keyboard stepping and the JSON shape of session rows are unchanged.
//!
//! GH #27: a panel is part of the session whose tab it is mounted in (the tab owner: its last focused
//! terminal's session): it has no row of its own but is listed under that session's row (`panels`), and
//! focusing it marks the session row. A panel in a tab without terminals keeps its own row. One panel can be
//! mounted once per tab (several session tabs of one workspace), and a split from a panel joins the owner
//! session (or starts a new one that then owns a web-only tab).
use mmux_model::apps::{AppRow, AppsSnapshot, InstanceRow, PanelDecl};
use mmux_model::layout::PaneRef;
use mmux_model::registry;
use mmux_model::store::*;
use mmux_model::view::{SessionRow, SidebarRowKind, Status, SIDEBAR_WEB_ROW};
use mmux_proto::ids::{HostId, PaneId, SessionId};

const MBP: HostId = HostId::from_u128(0x01);

fn run(s: &mut AppState, text: &str) -> Vec<Effect> {
    reduce(s, Intent::Command { text: text.into() })
}

fn app(state: &str, needs_consent: bool) -> AppRow {
    AppRow {
        name: "factory".into(),
        panels: vec![
            PanelDecl { name: "board".into(), title: "Factory".into(), entry: "web/index.html".into() },
            PanelDecl { name: "log".into(), title: "Factory log".into(), entry: "web/log.html".into() },
        ],
        instances: vec![InstanceRow { key: "factory/server@mbp".into(), node: "mbp".into(), role: "server".into(), state: state.into(), ..Default::default() }],
        needs_consent,
        ..Default::default()
    }
}

fn set_app(s: &mut AppState, a: AppRow) {
    reduce(s, Intent::AppsStatus { status: AppsSnapshot { apps: vec![a], ..Default::default() } });
}

/// mbp (local), one terminal pane in workspace 1 whose session `api` is listed there, and the
/// `factory` app installed and running with two panels.
fn state() -> (AppState, PaneRef) {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: Some(1), local: true });
    let fx = run(&mut s, "split right");
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).expect("spawn");
    let t = PaneRef::new(MBP, PaneId::from_u128(7));
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: t });
    join(&mut s, t, "api");
    set_app(&mut s, app("running", false));
    (s, t)
}

/// Session `name` (listed in workspace 1, created if new) with terminal `t` in it.
fn join(s: &mut AppState, t: PaneRef, name: &str) -> SessionId {
    let id = s.sessions.iter().find(|x| x.name == name).map(|x| x.id).unwrap_or_else(SessionId::new);
    let info = SessionInfo { host_id: MBP, id, name: name.into(), branch: Some("main".into()), status: Status::Idle, workspace: Some("1".into()), ..Default::default() };
    reduce(s, Intent::SessionUpdate { session: info });
    reduce(s, Intent::PaneUpdate { pane: t, info: PaneInfo { session_id: Some(id), session_name: Some(name.into()), ..Default::default() } });
    id
}

/// Run a command that spawns one pane; the pane arrives as `id`. Returns the spawn's session.
fn spawn(s: &mut AppState, text: &str, id: u128) -> (PaneRef, Option<String>) {
    let fx = run(s, text);
    let (req, session) = fx.iter().find_map(|e| if let Effect::SpawnPane { request, session, .. } = e { Some((*request, session.clone())) } else { None }).expect("spawn");
    let p = PaneRef::new(MBP, PaneId::from_u128(id));
    reduce(s, Intent::PaneSpawned { request: req, pane: p });
    (p, session)
}

fn group_rows(s: &AppState, ws: &str) -> Vec<SessionRow> {
    s.view().sidebar.groups.into_iter().find(|g| g.index == ws).map(|g| g.sessions).unwrap_or_default()
}

/// Every web row of the group: its own rows and the panels nested under session rows.
fn web_rows(s: &AppState, ws: &str) -> Vec<SessionRow> {
    group_rows(s, ws).into_iter().flat_map(|r| std::iter::once(r.clone()).chain(r.panels)).filter(|r| r.kind == SidebarRowKind::Web).collect()
}

fn row<'a>(rows: &'a [SessionRow], name: &str) -> &'a SessionRow {
    rows.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("no row {name}: {rows:#?}"))
}

fn web_leaves(s: &AppState) -> Vec<PaneRef> {
    s.all_panes().into_iter().filter(|p| p.is_web()).collect()
}

#[test]
fn a_panel_in_a_session_tab_is_listed_under_the_session_row() {
    let (mut s, t) = state();
    assert!(web_rows(&s, "1").is_empty(), "no web pane, no row");
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    // GH #27: no row of its own: one row (`api`), the panel nested under it
    let rows = group_rows(&s, "1");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let api = &rows[0];
    assert_eq!((api.name.as_str(), api.kind), ("api", SidebarRowKind::Session));
    assert_eq!(api.panels.len(), 1);
    let r = &api.panels[0];
    assert_eq!(r.name, "Factory", "the panel title");
    assert_eq!(r.kind, SidebarRowKind::Web);
    assert_eq!(r.id, format!("{SIDEBAR_WEB_ROW}{}", w[0].pane_id));
    assert_eq!(r.app.as_deref(), Some("factory"));
    assert_eq!(r.pane.as_deref(), Some(format!("web/{}", w[0].pane_id).as_str()));
    assert_eq!(r.workspace.as_deref(), Some("1"));
    assert!(r.active, "the web pane is focused");
    assert!(api.active, "a focused panel marks its session's row");
    assert!(r.host_dots.is_empty() && r.agents.is_none() && !r.pulse && r.panels.is_empty());
    // the flat list has the session row with it, no web row of its own
    let flat = s.view().sidebar.sessions;
    assert!(!flat.iter().any(|x| x.kind == SidebarRowKind::Web), "{flat:#?}");
    assert_eq!(flat.iter().find(|x| x.name == "api").map(|x| x.panels.len()), Some(1));
    // the terminal focused: the session row stays active, the panel isn't
    run(&mut s, &format!("focus pane mbp/{}", t.pane_id));
    let api = group_rows(&s, "1").remove(0);
    assert!(api.active && !api.panels[0].active);
    // the element tree has the nested row as a clickable element of its own
    let el = mmux_model::element::build(&s.view(), 1, &Default::default());
    let json = serde_json::to_string(&el).unwrap();
    assert!(json.contains(&format!("\"{SIDEBAR_WEB_ROW}{}\"", w[0].pane_id)), "{json}");
    // close it: the panel goes
    run(&mut s, &format!("focus pane web/{}", w[0].pane_id));
    run(&mut s, "pane close");
    assert!(web_leaves(&s).is_empty());
    assert!(web_rows(&s, "1").is_empty());
    assert!(group_rows(&s, "1")[0].panels.is_empty());
}

#[test]
fn a_panel_in_a_tab_without_terminals_keeps_its_own_row() {
    let (mut s, _) = state();
    // workspace 3 is empty: the panel opens in a tab of its own
    run(&mut s, "workspace 3");
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    let rows = group_rows(&s, "3");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!((rows[0].name.as_str(), rows[0].kind, rows[0].active), ("Factory", SidebarRowKind::Web, true));
    assert_eq!(rows[0].id, format!("{SIDEBAR_WEB_ROW}{}", w[0].pane_id));
    // `api` (workspace 1) has no panels
    assert!(group_rows(&s, "1")[0].panels.is_empty());
    // the same row is in the flat list
    assert!(s.view().sidebar.sessions.iter().any(|x| x.id == rows[0].id));
}

#[test]
fn a_terminal_without_a_session_yet_does_not_own_the_tab() {
    let (mut s, t) = state();
    // the terminal's session isn't known yet (no record): the panel keeps a row of its own meanwhile
    reduce(&mut s, Intent::PaneUpdate { pane: t, info: PaneInfo::default() });
    run(&mut s, "open app:factory/board");
    let names: Vec<(String, SidebarRowKind)> = group_rows(&s, "1").into_iter().map(|r| (r.name, r.kind)).collect();
    assert_eq!(names, vec![("api".into(), SidebarRowKind::Session), ("Factory".into(), SidebarRowKind::Web)]);
    // the session arrives: the panel folds under it
    join(&mut s, t, "api");
    let rows = group_rows(&s, "1");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].panels.len(), 1);
}

#[test]
fn the_second_line_is_the_live_status_text() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board");
    // no status text yet: the app's name
    assert_eq!(web_rows(&s, "1")[0].detail, "factory");
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: Some("2 need you · 3 in flight".into()) });
    assert_eq!(web_rows(&s, "1")[0].detail, "2 need you · 3 in flight");
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: Some("0 need you · 5 in flight".into()) });
    assert_eq!(web_rows(&s, "1")[0].detail, "0 need you · 5 in flight");
    // the status item carries the same text
    assert_eq!(s.apps.status_items()[0].label, "0 need you · 5 in flight");
    // cleared: back to the name
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: None });
    assert_eq!(web_rows(&s, "1")[0].detail, "factory");
}

#[test]
fn attention_follows_the_status_items_health() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board");
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: Some("3 in flight".into()) });
    let ok = s.theme().token("ok");
    let warn = s.theme().token("warn");
    let err = s.theme().token("err");
    let r = web_rows(&s, "1").remove(0);
    assert_eq!((r.attention.as_deref(), r.status, r.glyph.as_str(), r.status_color), (None, Status::Running, "●", ok), "running: the health dot, no marker");

    set_app(&mut s, app("running", true));
    let r = web_rows(&s, "1").remove(0);
    assert_eq!(s.apps.status_items()[0].state, "consent");
    assert_eq!(r.attention.as_deref(), Some("needs consent"));
    assert_eq!((r.status, r.glyph.as_str(), r.status_color), (Status::Waiting, "◆", warn), "marked like a waiting session");
    assert_eq!(r.detail, "needs consent · 3 in flight", "attention leads, like a session's `needs input · branch`");

    set_app(&mut s, app("failed", false));
    let r = web_rows(&s, "1").remove(0);
    assert_eq!((r.attention.as_deref(), r.status, r.status_color), (Some("failed"), Status::Waiting, err));

    set_app(&mut s, app("backoff", false));
    assert_eq!(web_rows(&s, "1")[0].attention.as_deref(), Some("degraded"));

    set_app(&mut s, app("running", false));
    assert_eq!(web_rows(&s, "1")[0].attention, None);
}

#[test]
fn click_focuses_the_web_pane_even_from_another_workspace() {
    let (mut s, t) = state();
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s)[0];
    run(&mut s, &format!("focus pane mbp/{}", t.pane_id));
    assert_eq!(s.focused_pane(), Some(t));
    let id = web_rows(&s, "1")[0].id.clone();
    assert!(!web_rows(&s, "1")[0].active);
    let c = registry::route_click(&s, &id, 1).expect("the row routes");
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!(s.focused_pane(), Some(w));
    assert!(web_rows(&s, "1")[0].active);
    assert_eq!(s.describe_element(&id).as_deref(), Some("focusing Factory"));
    // from workspace 2: the click switches back and focuses it
    run(&mut s, "workspace 2");
    assert_eq!(s.ws_index(), "2");
    let c = registry::route_click(&s, &id, 1).expect("the row routes");
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!((s.ws_index().as_str(), s.focused_pane()), ("1", Some(w)));
    // a double click (session rename) does not offer to rename a session the web pane hasn't
    let c = registry::route_click(&s, &id, 2).expect("routes");
    reduce(&mut s, Intent::Commands { commands: c });
    assert!(s.palette.prompt.is_none(), "no rename prompt for a web pane");
    // a stale row (pane gone) does nothing
    run(&mut s, "pane close");
    let c = registry::route_click(&s, &id, 1).unwrap();
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!(s.focused_pane(), Some(t));
}

#[test]
fn panels_nest_in_layout_order_and_keyboard_steps_over_them_with_their_session() {
    let (mut s, t) = state();
    run(&mut s, "open app:factory/board");
    run(&mut s, "open app:factory/log --split down");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 2);
    let rows = group_rows(&s, "1");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let panels: Vec<String> = rows[0].panels.iter().map(|r| r.name.clone()).collect();
    assert_eq!(panels, vec!["Factory", "Factory log"], "nested under api, in layout order");
    // other workspaces get none of them
    run(&mut s, "workspace 2");
    assert!(web_rows(&s, "2").is_empty());
    run(&mut s, "workspace 1");
    // a web-only tab in workspace 1: a terminal tab whose terminal then closes, leaving the panel alone
    let (t2, _) = spawn(&mut s, "tab new", 8);
    run(&mut s, "open app:factory/log");
    let lone = *web_leaves(&s).iter().find(|p| !w.contains(p)).expect("a second log mount");
    run(&mut s, &format!("focus pane mbp/{}", t2.pane_id));
    run(&mut s, "pane close");
    assert_eq!(s.focused_pane(), Some(lone));
    let rows = group_rows(&s, "1");
    let names: Vec<(String, SidebarRowKind, usize)> = rows.iter().map(|r| (r.name.clone(), r.kind, r.panels.len())).collect();
    assert_eq!(names, vec![("api".into(), SidebarRowKind::Session, 2), ("Factory log".into(), SidebarRowKind::Web, 0)], "sessions, then own web rows");
    // tab next/prev step through the rows: a nested panel is part of its session row (not a step of its own)
    let focused_row = |s: &AppState| group_rows(s, "1").into_iter().find(|r| r.active).map(|r| r.name);
    run(&mut s, &format!("focus pane web/{}", w[0].pane_id));
    assert_eq!(focused_row(&s).as_deref(), Some("api"), "the focused panel marks its session row");
    run(&mut s, "tab next");
    assert_eq!(s.focused_pane(), Some(lone), "from api's panel to the next row: the web-only tab's panel");
    assert_eq!(focused_row(&s).as_deref(), Some("Factory log"));
    run(&mut s, "tab next");
    assert_eq!(s.focused_pane(), Some(t), "back to api: its terminal");
    assert_eq!(focused_row(&s).as_deref(), Some("api"));
    run(&mut s, "tab prev");
    assert_eq!(s.focused_pane(), Some(lone));
    // clicking the nested row still focuses that mount
    let c = registry::route_click(&s, &format!("{SIDEBAR_WEB_ROW}{}", w[1].pane_id), 1).expect("routes");
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!(s.focused_pane(), Some(w[1]));
}

#[test]
fn one_panel_mounts_once_per_tab_in_several_session_tabs() {
    let (mut s, t) = state();
    run(&mut s, "open app:factory/board");
    let first = web_leaves(&s)[0];
    // a second session's tab in the same workspace
    let (t2, _) = spawn(&mut s, "tab new", 8);
    join(&mut s, t2, "db");
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 2, "mounted again in the other tab");
    let second = *w.iter().find(|p| **p != first).unwrap();
    assert_eq!(s.focused_pane(), Some(second));
    // once per tab: opening it again here focuses this tab's mount
    run(&mut s, &format!("focus pane mbp/{}", t2.pane_id));
    run(&mut s, "open app:factory/board --split down");
    assert_eq!(web_leaves(&s).len(), 2);
    assert_eq!(s.focused_pane(), Some(second));
    // nor does it become an inspector tab while it is a pane here: this tab's mount is focused
    run(&mut s, &format!("focus pane mbp/{}", t2.pane_id));
    run(&mut s, &format!("inspector open {} mbp:app:factory/board", mmux_model::apps::APP_PANEL_KIND));
    assert_eq!(s.focused_pane(), Some(second));
    assert!(s.workspace().unwrap().inspector.tabs.is_empty());
    // each session row lists its own mount, with its own id
    let rows = group_rows(&s, "1");
    assert_eq!(rows.len(), 2, "{rows:#?}");
    assert_eq!(row(&rows, "api").panels.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), vec![format!("{SIDEBAR_WEB_ROW}{}", first.pane_id)]);
    assert_eq!(row(&rows, "db").panels.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), vec![format!("{SIDEBAR_WEB_ROW}{}", second.pane_id)]);
    assert!(row(&rows, "db").active && !row(&rows, "api").active);
    // a click on api's panel focuses that mount (in the first tab)
    let c = registry::route_click(&s, &format!("{SIDEBAR_WEB_ROW}{}", first.pane_id), 1).expect("routes");
    reduce(&mut s, Intent::Commands { commands: c });
    assert_eq!(s.focused_pane(), Some(first));
    assert!(row(&group_rows(&s, "1"), "api").active);
    let _ = t;
}

#[test]
fn split_from_a_panel_joins_the_session_that_owns_the_tab() {
    let (mut s, t) = state();
    // another session on the host (a default the daemon might pick): not used
    let (other, _) = spawn(&mut s, "tab new", 9);
    join(&mut s, other, "hero");
    run(&mut s, "tab 1");
    assert_eq!(s.focused_pane(), Some(t));
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s)[0];
    assert_eq!(s.focused_pane(), Some(w));
    let fx = run(&mut s, "split right");
    let sp: Vec<(HostId, Option<String>)> = fx.iter().filter_map(|e| if let Effect::SpawnPane { host_id, session, .. } = e { Some((*host_id, session.clone())) } else { None }).collect();
    assert_eq!(sp, vec![(MBP, Some("api".into()))], "the tab owner's session on its host");
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).unwrap();
    let n = PaneRef::new(MBP, PaneId::from_u128(10));
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: n });
    assert!(s.tab().unwrap().layout.contains(n));
    // `pane new` from the panel too; the new terminal (its session not reported yet) doesn't take the tab over
    run(&mut s, &format!("focus pane web/{}", w.pane_id));
    let (_, session) = spawn(&mut s, "pane new", 11);
    assert_eq!(session.as_deref(), Some("api"));
    // the owner is the last focused terminal with a session: once `hero`'s pane is focused here, it is hero's tab
    join(&mut s, n, "hero");
    run(&mut s, &format!("focus pane mbp/{}", n.pane_id));
    // a focused terminal: the old rule, its own session
    let fx = run(&mut s, "split down");
    assert!(fx.iter().any(|e| matches!(e, Effect::SpawnPane { session: Some(n), .. } if n == "hero")), "{fx:?}");
    run(&mut s, &format!("focus pane web/{}", w.pane_id));
    let rows = group_rows(&s, "1");
    assert_eq!(row(&rows, "hero").panels.len(), 1, "{rows:#?}");
    assert!(row(&rows, "api").panels.is_empty());
}

#[test]
fn split_from_a_web_only_tab_starts_a_session_that_then_owns_the_tab() {
    let (mut s, _) = state();
    // `shell` is taken: the first free name is `shell 2`
    let (sh, _) = spawn(&mut s, "tab new", 9);
    join(&mut s, sh, "shell");
    run(&mut s, "workspace 3");
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s)[0];
    assert_eq!(group_rows(&s, "3")[0].kind, SidebarRowKind::Web);
    let (t3, session) = spawn(&mut s, "split right", 10);
    assert_eq!(session.as_deref(), Some("shell 2"), "a new session, named like `session new`");
    assert!(s.tab().unwrap().layout.contains(t3), "in the panel's tab");
    // the session comes up with the pane in it: the tab is its tab, the panel folds under its row
    join(&mut s, t3, "shell 2");
    let rows = s.view().sidebar.sessions;
    let sh2 = row(&rows, "shell 2");
    assert_eq!(sh2.panels.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), vec![format!("{SIDEBAR_WEB_ROW}{}", w.pane_id)]);
    assert!(group_rows(&s, "3").iter().all(|r| r.kind != SidebarRowKind::Web), "no own row any more");
    // a split from a focused terminal keeps the old rule: its own session
    let fx = run(&mut s, "split down");
    assert!(fx.iter().any(|e| matches!(e, Effect::SpawnPane { session: Some(n), .. } if n == "shell 2")), "{fx:?}");
}

#[test]
fn session_rows_keep_their_json_and_web_rows_add_fields() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board");
    let rows = group_rows(&s, "1");
    let mut session = serde_json::to_value(&rows[0]).unwrap();
    // GH #27: the panel is nested (`panels`); without panels a session row's JSON is unchanged
    let panels = session.as_object_mut().unwrap().remove("panels").expect("panels");
    for k in ["kind", "app", "pane", "panels"] {
        assert!(session.get(k).is_none(), "session rows don't grow `{k}`: {session}");
    }
    assert_eq!(session["id"], "sidebar.session:api");
    let web = panels[0].clone();
    assert_eq!(web["kind"], "web");
    assert_eq!(web["app"], "factory");
    assert_eq!(web["name"], "Factory");
    assert!(web.get("panels").is_none());
    // an old row (no kind, no panels) reads back as a session; a web row and a row with panels round-trip
    let old: SessionRow = serde_json::from_value(session).unwrap();
    assert_eq!(old.kind, SidebarRowKind::Session);
    assert!(old.panels.is_empty());
    assert_eq!(serde_json::from_value::<SessionRow>(web).unwrap(), rows[0].panels[0]);
    assert_eq!(serde_json::from_value::<SessionRow>(serde_json::to_value(&rows[0]).unwrap()).unwrap(), rows[0]);
}

/// GH #26: a terminal and a web pane side by side get the same header text line (core's one rule),
/// in the top row and in a lower row.
#[test]
fn terminal_and_web_headers_line_up_in_a_split() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board --split right");
    let v = s.view();
    let top: Vec<(bool, f64, f64)> = v.windows[0].panes.iter().map(|p| (p.pane.is_web(), p.header_rect.y, p.header_mid)).collect();
    assert!(top.iter().any(|t| t.0) && top.iter().any(|t| !t.0), "a terminal and a web pane: {top:?}");
    let y0 = top[0].1;
    assert!(top.iter().all(|t| t.1 == y0), "all in the top row: {top:?}");
    assert!(top.iter().all(|t| t.2 == y0 + mmux_model::view::metrics::PANE_HEADER_TEXT_Y), "one header line: {top:?}");
    // a lower row: split the web pane down, then the web pane below a terminal
    run(&mut s, "split down");
    let v = s.view();
    for p in &v.windows[0].panes {
        assert_eq!(p.header_mid, mmux_model::view::header_mid(&p.header_rect), "{:?}", p.pane);
        assert!(p.header_mid > p.header_rect.y && p.header_mid <= p.header_rect.y + p.header_rect.h + 2.0);
    }
}

/// An app's agent attached into the tab (its session `app:<app>`, focused when it arrives) doesn't take
/// the tab's panels from the person's own session: they stay nested under `api`. The app's status text
/// is the same for each of its panels: the first of them shows it, the next ones only their title.
#[test]
fn an_app_agent_in_the_tab_does_not_take_its_panels_and_the_status_shows_once() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board");
    run(&mut s, "open app:factory/log --split down");
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: Some("2 need you".into()) });
    // the agent's pane: split off, in the app's own session, and the focused pane
    let (agent, _) = spawn(&mut s, "split right", 9);
    join(&mut s, agent, "app:factory");
    run(&mut s, &format!("focus pane mbp/{}", agent.pane_id));
    let rows = group_rows(&s, "1");
    let nest: Vec<(String, Vec<String>)> = rows.iter().map(|r| (r.name.clone(), r.panels.iter().map(|p| p.name.clone()).collect())).collect();
    assert_eq!(
        nest,
        vec![("api".to_string(), vec!["Factory".to_string(), "Factory log".to_string()]), ("app:factory".to_string(), vec![])],
        "{rows:#?}"
    );
    let api = &rows[0];
    let details: Vec<&str> = api.panels.iter().map(|p| p.detail.as_str()).collect();
    assert_eq!(details, vec!["2 need you", ""], "the app's status once, not on every panel");
    // a split from a panel still joins the person's session, not the agent's
    let w = web_leaves(&s);
    run(&mut s, &format!("focus pane web/{}", w[0].pane_id));
    let (_, session) = spawn(&mut s, "split right", 10);
    assert_eq!(session.as_deref(), Some("api"));
    // with only the agent's terminal in a tab, it owns it (better than a row of their own)
}
