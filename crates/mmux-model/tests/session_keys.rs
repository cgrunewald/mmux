//! GH #29: keys for sessions. `session select <n>` (⌃S 1…9) = the current workspace's Nth sidebar row (the rows
//! `tab next|prev` step: sessions, then app panels with a row of their own; a panel nested under a session row is
//! part of it, GH #27); the rows show their number while the prefix is pending. `session switch` (⌘P, ⌃S s) = the
//! palette over every sidebar row of every workspace, most recently focused first. ⌘K also matches sessions and
//! panels. `session back-and-forth` (⌃S `) = the previously focused row, across workspaces. `focus pane hints`
//! (⌃S q) numbers the tab's panes; a number focuses one.
use mmux_model::apps::{AppRow, AppsSnapshot, InstanceRow, PanelDecl};
use mmux_model::command::{parse, Command, SessionCmd};
use mmux_model::keymap::KeyResult;
use mmux_model::keys::{parse_key_spec, Chord, Key, KeyEvent, Mods, Notation, SeqItem};
use mmux_model::layout::PaneRef;
use mmux_model::palette::ItemKind;
use mmux_model::store::*;
use mmux_model::view::{SessionRow, SidebarRowKind, Status};
use mmux_proto::ids::{HostId, PaneId, SessionId};

const MBP: HostId = HostId::from_u128(0x01);

fn run(s: &mut AppState, text: &str) -> Vec<Effect> {
    reduce(s, Intent::Command { text: text.into() })
}

fn key(s: &mut AppState, spec: &str) -> KeyResult {
    let c = match parse_key_spec(spec, Notation::Both).unwrap().seq[0] {
        SeqItem::Chord(c) => c,
        SeqItem::Prefix => Chord::new(Mods::CTRL, Key::Char('s')),
    };
    let now = s.now_ms + 10;
    s.key_event(&KeyEvent::from_chord(c), now).0
}

/// Session `name` listed in workspace `ws` (created if new) with terminal `t` in it.
fn join(s: &mut AppState, t: PaneRef, name: &str, ws: &str) {
    let id = s.sessions.iter().find(|x| x.name == name).map(|x| x.id).unwrap_or_else(SessionId::new);
    let info = SessionInfo { host_id: MBP, id, name: name.into(), branch: Some(format!("{name}-branch")), status: Status::Idle, workspace: Some(ws.into()), ..Default::default() };
    reduce(s, Intent::SessionUpdate { session: info });
    reduce(s, Intent::PaneUpdate { pane: t, info: PaneInfo { session_id: Some(id), session_name: Some(name.into()), ..Default::default() } });
}

/// Run a command that spawns one pane; the pane arrives as `id`.
fn spawn(s: &mut AppState, text: &str, id: u128) -> PaneRef {
    let fx = run(s, text);
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).expect("spawn");
    let p = PaneRef::new(MBP, PaneId::from_u128(id));
    reduce(s, Intent::PaneSpawned { request: req, pane: p });
    p
}

fn web_leaves(s: &AppState) -> Vec<PaneRef> {
    s.all_panes().into_iter().filter(|p| p.is_web()).collect()
}

fn group_rows(s: &AppState, ws: &str) -> Vec<SessionRow> {
    s.view().sidebar.groups.into_iter().find(|g| g.index == ws).map(|g| g.sessions).unwrap_or_default()
}

struct Fx {
    s: AppState,
    /// workspace 1: `api` (terminal + the nested Factory panel), `db`, the web-only `Factory log` row
    api: PaneRef,
    panel: PaneRef,
    db: PaneRef,
    lone: PaneRef,
    /// workspace 2: `ops`
    ops: PaneRef,
}

fn fixture() -> Fx {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: Some(1), local: true });
    let api = spawn(&mut s, "split right", 7);
    join(&mut s, api, "api", "1");
    let app = AppRow {
        name: "factory".into(),
        panels: vec![
            PanelDecl { name: "board".into(), title: "Factory".into(), entry: "web/index.html".into() },
            PanelDecl { name: "log".into(), title: "Factory log".into(), entry: "web/log.html".into() },
        ],
        instances: vec![InstanceRow { key: "factory/server@mbp".into(), node: "mbp".into(), role: "server".into(), state: "running".into(), ..Default::default() }],
        ..Default::default()
    };
    reduce(&mut s, Intent::AppsStatus { status: AppsSnapshot { apps: vec![app], ..Default::default() } });
    run(&mut s, "open app:factory/board");
    let panel = web_leaves(&s)[0];
    let db = spawn(&mut s, "tab new", 8);
    join(&mut s, db, "db", "1");
    // a web-only tab: a terminal tab whose terminal closes, leaving the panel alone
    let t3 = spawn(&mut s, "tab new", 9);
    run(&mut s, "open app:factory/log");
    let lone = *web_leaves(&s).iter().find(|p| **p != panel).expect("log mount");
    run(&mut s, &format!("focus pane mbp/{}", t3.pane_id));
    run(&mut s, "pane close");
    run(&mut s, "workspace 2");
    let ops = spawn(&mut s, "split right", 10);
    join(&mut s, ops, "ops", "2");
    run(&mut s, "workspace 1");
    let names: Vec<(String, SidebarRowKind, usize)> = group_rows(&s, "1").iter().map(|r| (r.name.clone(), r.kind, r.panels.len())).collect();
    assert_eq!(names, vec![("api".into(), SidebarRowKind::Session, 1), ("db".into(), SidebarRowKind::Session, 0), ("Factory log".into(), SidebarRowKind::Web, 0)]);
    Fx { s, api, panel, db, lone, ops }
}

#[test]
fn session_select_counts_the_sidebar_rows_of_the_workspace() {
    let Fx { mut s, api, panel, db, lone, ops } = fixture();
    run(&mut s, &format!("focus pane web/{}", panel.pane_id));
    // 1 = api: its terminal (the nested panel is part of the row, not a row of its own)
    run(&mut s, "session select 1");
    assert_eq!(s.focused_pane(), Some(api));
    run(&mut s, "session select 2");
    assert_eq!(s.focused_pane(), Some(db), "2 = db, not the nested panel");
    run(&mut s, "session select 3");
    assert_eq!(s.focused_pane(), Some(lone), "3 = the web-only row");
    // past the last row: nothing moves
    run(&mut s, "session select 4");
    assert_eq!(s.focused_pane(), Some(lone));
    // the same rows `tab next` steps through
    run(&mut s, "tab next");
    assert_eq!(s.focused_pane(), Some(api));
    // workspace 2 has its own numbering
    run(&mut s, "workspace 2");
    run(&mut s, "session select 1");
    assert_eq!((s.ws_index().as_str(), s.focused_pane()), ("2", Some(ops)));
}

#[test]
fn prefix_digits_select_rows_and_the_rows_show_their_number_while_the_prefix_is_pending() {
    let Fx { mut s, db, lone, .. } = fixture();
    assert!(group_rows(&s, "1").iter().all(|r| r.key_hint.is_none()), "no chips without the prefix");
    assert_eq!(key(&mut s, "ctrl+s"), KeyResult::Pending);
    let rows = group_rows(&s, "1");
    let hints: Vec<Option<&str>> = rows.iter().map(|r| r.key_hint.as_deref()).collect();
    assert_eq!(hints, vec![Some("1"), Some("2"), Some("3")]);
    assert!(rows[0].panels.iter().all(|p| p.key_hint.is_none()), "a nested panel has no number of its own");
    assert!(group_rows(&s, "2").iter().all(|r| r.key_hint.is_none()), "only the current workspace's rows");
    // the which-key popover folds the nine bindings into one entry
    let wk: Vec<(String, String)> = s.engine.which_key(&s.active.keymap).into_iter().map(|e| (e.key, e.title)).collect();
    assert!(wk.iter().any(|(k, t)| k == "1…9" && t.starts_with("Session 1…9")), "{wk:?}");
    assert!(!wk.iter().any(|(_, t)| t == "Session 2"), "{wk:?}");
    // ⌃S 2 runs `session select 2`; the chips go
    assert_eq!(key(&mut s, "2"), KeyResult::Consumed { commands: vec![Command::Session(SessionCmd::Select(2))] });
    assert_eq!(s.focused_pane(), Some(db));
    assert!(group_rows(&s, "1").iter().all(|r| r.key_hint.is_none()));
    key(&mut s, "ctrl+s");
    key(&mut s, "3");
    assert_eq!(s.focused_pane(), Some(lone));
    // the JSON carries the chip only while pending
    key(&mut s, "ctrl+s");
    let json = serde_json::to_value(&s.view().sidebar.groups).unwrap();
    assert_eq!(json[0]["sessions"][0]["key_hint"], "1", "{json}");
    key(&mut s, "esc");
    let json = serde_json::to_value(&s.view().sidebar.groups).unwrap();
    assert!(json[0]["sessions"][0].get("key_hint").is_none());
}

#[test]
fn default_keys_resolve_to_the_session_commands() {
    let Fx { mut s, .. } = fixture();
    let one = |s: &str| KeyResult::Consumed { commands: vec![parse(s).unwrap()] };
    for (n, k) in (1..=9).zip('1'..='9') {
        key(&mut s, "ctrl+s");
        assert_eq!(key(&mut s, &k.to_string()), one(&format!("session select {n}")));
    }
    key(&mut s, "ctrl+s");
    assert_eq!(key(&mut s, "s"), one("session switch"));
    assert!(s.palette.open && s.palette.sessions);
    run(&mut s, "palette close");
    assert_eq!(key(&mut s, "cmd+p"), one("session switch"));
    assert!(s.palette.open && s.palette.sessions);
    run(&mut s, "palette close");
    key(&mut s, "ctrl+s");
    assert_eq!(key(&mut s, "backtick"), one("session back-and-forth"));
    key(&mut s, "ctrl+s");
    assert_eq!(key(&mut s, "q"), one("focus pane hints"));
    let km = &s.active.keymap;
    assert_eq!(km.display_binding(&parse("session switch").unwrap()).as_deref(), Some("⌘P"));
    assert_eq!(km.display_binding(&parse("session back-and-forth").unwrap()).as_deref(), Some("⌃S `"));
    // the existing prefix keys are untouched
    key(&mut s, "ctrl+s");
    assert_eq!(key(&mut s, "tab"), one("workspace-back-and-forth"));
    key(&mut s, "ctrl+s");
    assert_eq!(key(&mut s, "n"), one("tab next"));
}

#[test]
fn back_and_forth_goes_to_the_previous_session_across_workspaces() {
    let Fx { mut s, api, panel, db, ops, .. } = fixture();
    run(&mut s, &format!("focus pane mbp/{}", api.pane_id));
    run(&mut s, "workspace 2");
    assert_eq!(s.focused_pane(), Some(ops));
    run(&mut s, "session back-and-forth");
    assert_eq!((s.ws_index().as_str(), s.focused_pane()), ("1", Some(api)));
    run(&mut s, "session back-and-forth");
    assert_eq!((s.ws_index().as_str(), s.focused_pane()), ("2", Some(ops)));
    // the pane last focused in the row comes back: api's nested panel
    run(&mut s, &format!("focus pane web/{}", panel.pane_id));
    run(&mut s, &format!("focus pane mbp/{}", db.pane_id));
    run(&mut s, "session back-and-forth");
    assert_eq!(s.focused_pane(), Some(panel), "back to api, on its panel");
    // a pane switch inside one session is not a session change
    run(&mut s, "session back-and-forth");
    assert_eq!(s.focused_pane(), Some(db));
    // a row that is gone is skipped: focus ops, db, then api's panel; db's session ends: the previous one is ops
    run(&mut s, &format!("focus pane mbp/{}", ops.pane_id));
    run(&mut s, &format!("focus pane mbp/{}", db.pane_id));
    run(&mut s, &format!("focus pane web/{}", panel.pane_id));
    let sid = s.sessions.iter().find(|x| x.name == "db").unwrap().id;
    reduce(&mut s, Intent::SessionEnded { host_id: MBP, session: sid });
    assert!(!group_rows(&s, "1").iter().any(|r| r.name == "db"));
    assert_eq!(s.focused_pane(), Some(panel));
    run(&mut s, "session back-and-forth");
    assert_eq!(s.focused_pane(), Some(ops), "db has no row any more");
    // the keys
    key(&mut s, "ctrl+s");
    key(&mut s, "backtick");
    assert_eq!(s.focused_pane(), Some(panel));
}

#[test]
fn the_switcher_lists_every_row_most_recent_first_and_fuzzy_matches() {
    let Fx { mut s, api, panel, db, lone, ops } = fixture();
    for p in [lone, db, ops, api] {
        run(&mut s, &format!("focus pane {}", if p.is_web() { format!("web/{}", p.pane_id) } else { format!("mbp/{}", p.pane_id) }));
    }
    run(&mut s, "session switch");
    assert!(s.palette.open && s.palette.sessions);
    let rows = |s: &AppState| s.palette.items.iter().map(|i| (i.c.title.clone(), i.c.kind)).collect::<Vec<_>>();
    assert_eq!(
        rows(&s),
        vec![
            ("api".into(), ItemKind::Session),
            ("Factory".into(), ItemKind::Web),
            ("ops".into(), ItemKind::Session),
            ("db".into(), ItemKind::Session),
            ("Factory log".into(), ItemKind::Web),
        ],
        "focus order, a nested panel right after its session"
    );
    assert_eq!(s.palette.selected, 2, "⏎ right away goes to the last other session (ops), not api's own panel");
    let v = s.view().palette.unwrap();
    assert_eq!(v.mode, "sessions");
    assert!(v.placeholder.is_some());
    assert!(v.items.iter().all(|r| r.section == "Sessions") && v.items.iter().filter(|r| r.section_start).count() == 1);
    // workspace chip, host dot, subtitle with the workspace
    let ops_row = v.items.iter().find(|r| r.item.c.title == "ops").unwrap();
    assert_eq!(ops_row.item.c.workspace.as_deref(), Some("2"));
    assert_eq!(ops_row.item.c.subtitle, "[2] · mbp · ops-branch");
    assert!(ops_row.color.is_some(), "the host dot");
    let json = serde_json::to_value(&v.items[1]).unwrap();
    assert_eq!((json["kind"].as_str(), json["workspace"].as_str()), (Some("web"), Some("1")), "{json}");
    assert_eq!(json["subtitle"], "[1] · in api · factory");
    // fuzzy: panel title, host, branch
    reduce(&mut s, Intent::PaletteQuery { query: "fact".into() });
    assert_eq!(rows(&s), vec![("Factory".into(), ItemKind::Web), ("Factory log".into(), ItemKind::Web)]);
    reduce(&mut s, Intent::PaletteQuery { query: "db-bra".into() });
    assert_eq!(rows(&s), vec![("db".into(), ItemKind::Session)]);
    reduce(&mut s, Intent::PaletteQuery { query: "mbp".into() });
    assert_eq!(rows(&s).len(), 3, "every session row on mbp: {:?}", rows(&s));
    // ⏎ opens it as a click does
    reduce(&mut s, Intent::PaletteQuery { query: "ops".into() });
    run(&mut s, "palette accept");
    assert!(!s.palette.open);
    assert_eq!((s.ws_index().as_str(), s.focused_pane()), ("2", Some(ops)));
    // the nested panel row focuses that mount
    run(&mut s, "session switch");
    reduce(&mut s, Intent::PaletteQuery { query: "Factory".into() });
    assert_eq!(s.palette.items[0].c.title, "Factory");
    run(&mut s, "palette accept");
    assert_eq!(s.focused_pane(), Some(panel));
    // the switcher's command again closes it
    run(&mut s, "session switch");
    run(&mut s, "session switch");
    assert!(!s.palette.open && !s.palette.sessions);
}

#[test]
fn the_command_palette_matches_session_names_and_app_panels() {
    let Fx { mut s, ops, lone, .. } = fixture();
    run(&mut s, "palette");
    assert!(!s.palette.sessions);
    reduce(&mut s, Intent::PaletteQuery { query: "ops".into() });
    let it = s.palette.items.iter().find(|i| i.c.kind == ItemKind::Session).expect("a session row");
    assert_eq!((it.c.title.as_str(), it.c.subtitle.as_str()), ("ops", "[2] · mbp · ops-branch"));
    reduce(&mut s, Intent::PaletteQuery { query: "factory log".into() });
    let it = s.palette.items.iter().find(|i| i.c.kind == ItemKind::Web).expect("a panel row");
    assert_eq!(it.c.title, "Factory log");
    let v = s.view().palette.unwrap();
    let r = v.items.iter().find(|r| r.item.c.kind == ItemKind::Web).unwrap();
    assert_eq!(r.section, "Panels");
    let i = s.palette.items.iter().position(|i| i.c.kind == ItemKind::Web).unwrap();
    run(&mut s, &format!("palette accept {i}"));
    assert_eq!(s.focused_pane(), Some(lone));
    // `workspace` names show in the chip text
    reduce(&mut s, Intent::Command { text: "workspace 2".into() });
    run(&mut s, "workspace rename devbox");
    run(&mut s, "palette");
    reduce(&mut s, Intent::PaletteQuery { query: "ops".into() });
    let it = s.palette.items.iter().find(|i| i.c.kind == ItemKind::Session).unwrap();
    assert_eq!(it.c.subtitle, "[2] devbox · mbp · ops-branch");
    run(&mut s, "palette accept");
    let _ = ops;
}

#[test]
fn pane_hints_number_the_panes_and_a_number_focuses_one() {
    let Fx { mut s, api, panel, .. } = fixture();
    run(&mut s, &format!("focus pane mbp/{}", api.pane_id));
    assert!(s.view().windows[0].panes.iter().all(|p| p.hint.is_none()));
    key(&mut s, "ctrl+s");
    key(&mut s, "q");
    assert_eq!(s.engine.mode, PANE_HINTS_MODE);
    let hints: Vec<(PaneRef, Option<String>)> = s.view().windows[0].panes.iter().map(|p| (p.pane, p.hint.clone())).collect();
    assert_eq!(hints, vec![(api, Some("1".into())), (panel, Some("2".into()))]);
    assert_eq!(key(&mut s, "2"), KeyResult::Consumed { commands: vec![parse("focus index 2").unwrap()] });
    assert_eq!(s.focused_pane(), Some(panel));
    assert_eq!(s.engine.mode, "main");
    assert!(s.view().windows[0].panes.iter().all(|p| p.hint.is_none()));
    // any other key ends them without moving
    run(&mut s, "focus pane hints");
    assert_eq!(s.engine.mode, PANE_HINTS_MODE);
    key(&mut s, "x");
    assert_eq!((s.engine.mode.as_str(), s.focused_pane()), ("main", Some(panel)));
    // one pane: nothing to number
    run(&mut s, "session select 2");
    run(&mut s, "focus pane hints");
    assert_eq!(s.engine.mode, "main");
}

/// A pane that reports only its session id (a remote daemon's panes do; the name comes from the host's
/// session list): the sidebar row (`session open`), `session select`, `tab prev` and the row's active mark
/// all find it. Before, they matched the pane's own `session_name` only, so after an agent attached in a
/// second tab no row, key or command led back to the first (the projects film).
#[test]
fn rows_find_panes_that_know_only_their_session_id() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, local: true, latency_ms: Some(1) });
    let by_id = |s: &mut AppState, t: PaneRef, name: &str| {
        let id = SessionId::new();
        reduce(s, Intent::SessionUpdate { session: SessionInfo { host_id: MBP, id, name: name.into(), status: Status::Idle, ..Default::default() } });
        reduce(s, Intent::PaneUpdate { pane: t, info: PaneInfo { session_id: Some(id), ..Default::default() } });
    };
    let main = spawn(&mut s, "split right", 7);
    by_id(&mut s, main, "main");
    let agent = spawn(&mut s, "tab new", 8);
    by_id(&mut s, agent, "app:projects");
    assert_eq!(s.focused_pane(), Some(agent));
    let active = |s: &AppState| group_rows(s, "1").into_iter().filter(|r| r.active).map(|r| r.name).collect::<Vec<_>>();
    assert_eq!(active(&s), vec!["app:projects".to_owned()], "the focused pane's row is marked");

    run(&mut s, "session open main");
    assert_eq!(s.focused_pane(), Some(main), "the sidebar row leads back");
    assert_eq!(active(&s), vec!["main".to_owned()]);
    run(&mut s, "session select 2");
    assert_eq!(s.focused_pane(), Some(agent));
    run(&mut s, "tab prev");
    assert_eq!(s.focused_pane(), Some(main), "tab prev steps back");
}
