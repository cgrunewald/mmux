//! GH #3: app panels open as web panes get a sidebar row under their workspace: the panel title,
//! the app's live `[ui] status` text as the second line, the status item's health as the
//! attention marker (like a waiting session), click = focus the web pane. Session rows,
//! keyboard stepping and the JSON shape of session rows are unchanged.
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
    let info = SessionInfo { host_id: MBP, id: SessionId::new(), name: "api".into(), branch: Some("main".into()), status: Status::Idle, workspace: Some("1".into()), ..Default::default() };
    reduce(&mut s, Intent::SessionUpdate { session: info });
    set_app(&mut s, app("running", false));
    (s, t)
}

fn group_rows(s: &AppState, ws: &str) -> Vec<SessionRow> {
    s.view().sidebar.groups.into_iter().find(|g| g.index == ws).map(|g| g.sessions).unwrap_or_default()
}

fn web_rows(s: &AppState, ws: &str) -> Vec<SessionRow> {
    group_rows(s, ws).into_iter().filter(|r| r.kind == SidebarRowKind::Web).collect()
}

fn web_leaves(s: &AppState) -> Vec<PaneRef> {
    s.all_panes().into_iter().filter(|p| p.is_web()).collect()
}

#[test]
fn a_row_appears_and_disappears_with_the_web_pane() {
    let (mut s, _) = state();
    assert!(web_rows(&s, "1").is_empty(), "no web pane, no row");
    run(&mut s, "open app:factory/board");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    let rows = web_rows(&s, "1");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let r = &rows[0];
    assert_eq!(r.name, "Factory", "the panel title");
    assert_eq!(r.id, format!("{SIDEBAR_WEB_ROW}{}", w[0].pane_id));
    assert_eq!(r.app.as_deref(), Some("factory"));
    assert_eq!(r.pane.as_deref(), Some(format!("web/{}", w[0].pane_id).as_str()));
    assert_eq!(r.workspace.as_deref(), Some("1"));
    assert!(r.active, "the web pane is focused");
    assert!(r.host_dots.is_empty() && r.agents.is_none() && !r.pulse);
    // the same row is in the flat list
    assert!(s.view().sidebar.sessions.iter().any(|x| x.id == r.id));
    // close it: the row goes
    run(&mut s, "pane close");
    assert!(web_leaves(&s).is_empty());
    assert!(web_rows(&s, "1").is_empty());
    assert!(!s.view().sidebar.sessions.iter().any(|x| x.kind == SidebarRowKind::Web));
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
fn rows_order_after_the_sessions_and_keyboard_steps_through_them() {
    let (mut s, t) = state();
    run(&mut s, "open app:factory/board");
    run(&mut s, "open app:factory/log --split down");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 2);
    let names: Vec<(String, SidebarRowKind)> = group_rows(&s, "1").into_iter().map(|r| (r.name, r.kind)).collect();
    assert_eq!(
        names,
        vec![("api".into(), SidebarRowKind::Session), ("Factory".into(), SidebarRowKind::Web), ("Factory log".into(), SidebarRowKind::Web)],
        "sessions first, then web panes in layout order"
    );
    // other workspaces get none of them
    run(&mut s, "workspace 2");
    assert!(web_rows(&s, "2").is_empty());
    run(&mut s, "workspace 1");
    // tab next/prev step through the rows: web rows focus their pane
    let focused_row = |s: &AppState| group_rows(s, "1").into_iter().find(|r| r.active).map(|r| r.name);
    run(&mut s, &format!("focus pane web/{}", w[0].pane_id));
    assert_eq!(focused_row(&s).as_deref(), Some("Factory"));
    run(&mut s, "tab next");
    assert_eq!(s.focused_pane(), Some(w[1]));
    assert_eq!(focused_row(&s).as_deref(), Some("Factory log"));
    run(&mut s, "tab prev");
    assert_eq!(s.focused_pane(), Some(w[0]));
    let fx = run(&mut s, "tab prev");
    // `api` has no pane showing it here: stepping onto it attaches it, as before
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionAttach { .. })), "{fx:?}");
    let _ = t;
}

#[test]
fn session_rows_keep_their_json_and_web_rows_add_fields() {
    let (mut s, _) = state();
    run(&mut s, "open app:factory/board");
    let rows = group_rows(&s, "1");
    let session = serde_json::to_value(&rows[0]).unwrap();
    for k in ["kind", "app", "pane"] {
        assert!(session.get(k).is_none(), "session rows don't grow `{k}`: {session}");
    }
    assert_eq!(session["id"], "sidebar.session:api");
    let web = serde_json::to_value(&rows[1]).unwrap();
    assert_eq!(web["kind"], "web");
    assert_eq!(web["app"], "factory");
    assert_eq!(web["name"], "Factory");
    // an old row (no kind) reads back as a session; a web row round-trips
    let old: SessionRow = serde_json::from_value(session).unwrap();
    assert_eq!(old.kind, SidebarRowKind::Session);
    assert_eq!(serde_json::from_value::<SessionRow>(web).unwrap(), rows[1]);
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
