//! GH #3 follow-up (g09): an app's `[ui] status` reply may flag attention (`{text, attention: true}`).
//! The flag marks the app's status-bar item (`StatusItem.attention`) and its web panes' sidebar rows (like
//! a waiting session); a plain string reply is unchanged. herdr skins list the same web rows as spaces
//! (`kind: "web"`, same title / status text / attention, `status: "blocked"` when marked), and
//! `space.select` on one focuses the web pane.
//!
//! The reply goes through `mmux_ffi::apps::status_reply`, the function the `[ui] status` poll applies
//! (`Intent::AppStatus`); the herdr side through `build_snapshot` and a running pixel-hq skin.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::*;
use mmux_ffi::apps::status_reply;
use mmux_ffi::herdr::{self, build_snapshot, Running, StartOptions, TabNums};
use mmux_herdr::formats::programs::ProgramsFile;
use mmux_herdr::{HerdrData, MonoMeasure};
use mmux_model::apps::{AppRow, AppsSnapshot, InstanceRow, PanelDecl};
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_model::view::{SessionRow, SidebarRowKind, Status};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_testkit::{wait_until, CAP};
use serde_json::{json, Value};

const PX: &str = "../mmux-herdr/tests/fixtures/px-home";
const MBP: HostId = HostId::from_u128(0x01);

fn factory() -> AppRow {
    AppRow {
        name: "factory".into(),
        panels: vec![PanelDecl { name: "board".into(), title: "Factory".into(), entry: "web/index.html".into() }],
        instances: vec![InstanceRow {
            key: "factory/server@mbp".into(),
            node: "mbp".into(),
            role: "server".into(),
            state: "running".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn install(s: &mut AppState) {
    reduce(s, Intent::AppsStatus { status: AppsSnapshot { apps: vec![factory()], ..Default::default() } });
}

/// What the `[ui] status` poll does with a reply.
fn reply(s: &mut AppState, v: Value) {
    let (text, attention) = status_reply(&v);
    reduce(s, Intent::AppStatus { app: "factory".into(), text, attention });
}

/// mbp (local), a terminal pane whose session `api` is in workspace 1, `factory` installed and running,
/// and its board open as a web pane.
fn state() -> (AppState, PaneRef) {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: Some(1), local: true });
    let fx = reduce(&mut s, Intent::Command { text: "split right".into() });
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).expect("spawn");
    let t = PaneRef::new(MBP, PaneId::from_u128(7));
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: t });
    let info = SessionInfo { host_id: MBP, id: SessionId::new(), name: "api".into(), branch: Some("main".into()), status: Status::Idle, workspace: Some("1".into()), ..Default::default() };
    reduce(&mut s, Intent::SessionUpdate { session: info });
    install(&mut s);
    reduce(&mut s, Intent::Command { text: "open app:factory/board".into() });
    assert_eq!(s.all_panes().into_iter().filter(|p| p.is_web()).count(), 1, "the board is open");
    (s, t)
}

fn web_row(s: &AppState) -> SessionRow {
    let rows: Vec<SessionRow> = s.view().sidebar.sessions.into_iter().filter(|r| r.kind == SidebarRowKind::Web).collect();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    rows.into_iter().next().unwrap()
}

fn item(s: &AppState) -> Value {
    let items = s.apps.status_items();
    assert_eq!(items.len(), 1, "{items:#?}");
    serde_json::to_value(&items[0]).unwrap()
}

fn programs() -> ProgramsFile {
    mmux_herdr::Home::new(Path::new(env!("CARGO_MANIFEST_DIR")).join(PX)).load_programs().unwrap().value
}

fn spaces(app: &AppState) -> Vec<Value> {
    let mut tabs = TabNums::default();
    tabs.see(app);
    build_snapshot(app, &Default::default(), &programs(), &tabs, 1, 0).0.spaces
}

fn web_spaces(sp: &[Value]) -> Vec<Value> {
    sp.iter().filter(|x| x["kind"] == "web").cloned().collect()
}

#[test]
fn status_reply_shapes() {
    assert_eq!(status_reply(&json!({"text": "2 need you", "attention": true})), (Some("2 need you".into()), true));
    assert_eq!(status_reply(&json!({"text": "0 need you", "attention": false})), (Some("0 need you".into()), false));
    assert_eq!(status_reply(&json!("3 in flight")), (Some("3 in flight".into()), false), "a plain string");
    assert_eq!(status_reply(&json!({"text": "3 in flight"})), (Some("3 in flight".into()), false));
    assert_eq!(status_reply(&json!({"attention": true})), (None, true), "attention without text");
    assert_eq!(status_reply(&json!(5)), (Some("5".into()), false), "other shapes: compact JSON as before");
    assert_eq!(status_reply(&Value::Null), (None, false));
}

#[test]
fn attention_marks_the_status_item_and_the_sidebar_row() {
    let (mut s, _) = state();
    reply(&mut s, json!({"text": "2 need you · 3 in flight", "attention": true}));
    // status bar item
    let it = item(&s);
    assert_eq!(it["label"], "2 need you · 3 in flight");
    assert_eq!(it["attention"], true, "{it}");
    assert_eq!(it["state"], "running", "health is unchanged");
    // sidebar row: marked like a waiting session, the status text is the attention (not twice)
    let r = web_row(&s);
    assert_eq!(r.name, "Factory");
    assert_eq!(r.status, Status::Waiting);
    assert_eq!(r.glyph, Status::Waiting.glyph());
    assert_eq!(r.attention.as_deref(), Some("2 need you · 3 in flight"));
    assert_eq!(r.detail, "2 need you · 3 in flight");
    assert_eq!(r.status_color, s.active.theme.token("warn"), "the waiting colour");
    // the flag goes with the next reply that doesn't set it
    reply(&mut s, json!({"text": "0 need you · 5 in flight", "attention": false}));
    assert!(item(&s).get("attention").is_none());
    let r = web_row(&s);
    assert_eq!((r.status, r.attention.clone(), r.detail.as_str()), (Status::Running, None, "0 need you · 5 in flight"));
    // attention without text: the item is hidden (no text), the row still says so
    reply(&mut s, json!({"attention": true}));
    assert!(s.apps.status_items().is_empty());
    let r = web_row(&s);
    assert_eq!((r.status, r.attention.as_deref(), r.detail.as_str()), (Status::Waiting, Some("needs you"), "needs you"));
}

#[test]
fn a_plain_string_reply_is_unchanged() {
    let (mut s, _) = state();
    reply(&mut s, json!({"text": "2 need you", "attention": true}));
    reply(&mut s, json!("3 in flight"));
    let it = item(&s);
    assert_eq!(it["label"], "3 in flight");
    assert!(it.get("attention").is_none(), "no attention key for a plain reply: {it}");
    assert_eq!(
        it,
        json!({"id": "status.app:factory", "app": "factory", "label": "3 in flight", "command": "apps open", "tooltip": "factory · running", "state": "running"}),
        "the same JSON as before GH #3"
    );
    let r = web_row(&s);
    assert_eq!(r.status, Status::Running);
    assert_eq!(r.glyph, "●");
    assert_eq!(r.attention, None);
    assert_eq!(r.detail, "3 in flight");
    // the old intent clears the flag too
    reply(&mut s, json!({"text": "2 need you", "attention": true}));
    reduce(&mut s, Intent::AppStatusText { app: "factory".into(), text: Some("1 in flight".into()) });
    assert!(item(&s).get("attention").is_none());
    assert_eq!(web_row(&s).attention, None);
}

#[test]
fn health_still_outranks_and_an_uninstalled_app_drops_the_flag() {
    let (mut s, _) = state();
    reply(&mut s, json!({"text": "2 need you", "attention": true}));
    let mut f = factory();
    f.instances[0].state = "failed".into();
    reduce(&mut s, Intent::AppsStatus { status: AppsSnapshot { apps: vec![f], ..Default::default() } });
    let r = web_row(&s);
    assert_eq!(r.attention.as_deref(), Some("failed"), "the health word leads");
    assert_eq!(r.detail, "failed · 2 need you");
    // removed: the flag goes with it, and doesn't come back with a reinstall
    reduce(&mut s, Intent::AppsStatus { status: AppsSnapshot::default() });
    assert!(s.apps.status_attention.is_empty());
    install(&mut s);
    assert!(!s.apps.status_needs_user("factory"));
}

#[test]
fn herdr_spaces_list_the_web_row() {
    let (mut s, _) = state();
    reply(&mut s, json!("3 in flight"));
    let sp = spaces(&s);
    let n_sessions = s.sessions.len();
    assert_eq!(sp.len(), n_sessions + 1, "{sp:#?}");
    let w = web_spaces(&sp);
    assert_eq!(w.len(), 1, "{sp:#?}");
    let w = &w[0];
    let row = web_row(&s);
    assert_eq!(w["id"], row.pane.clone().unwrap().as_str(), "id = web/<pane>");
    assert_eq!(w["index"], n_sessions + 1, "after the sessions");
    assert_eq!(w["name"], "Factory");
    assert_eq!(w["detail"], "3 in flight");
    assert_eq!(w["app"], "factory");
    assert_eq!(w["workspace"], "1");
    assert_eq!(w["active"], true, "the web pane is focused");
    assert!(w["status"].is_null() && w["attention"].is_null());
    assert_eq!(w["tabs"], json!([]));
    assert_eq!(w["folder"], "");
    // the session spaces keep their shape (no web fields)
    assert!(sp.iter().filter(|x| x["kind"] != "web").all(|x| x.get("kind").is_none() && x["tabs"].as_array().is_some_and(|t| t.len() == 1)));
    // attention: the same text, and the space says it needs you
    reply(&mut s, json!({"text": "2 need you", "attention": true}));
    let w = web_spaces(&spaces(&s)).remove(0);
    assert_eq!(w["status"], "blocked");
    assert_eq!(w["attention"], "2 need you");
    assert_eq!(w["detail"], "2 need you");
    // closed: gone
    reduce(&mut s, Intent::Command { text: "pane close".into() });
    assert!(web_spaces(&spaces(&s)).is_empty());
}

/// GH #27: a panel in a session's tab is part of that session: no space of its own but an entry of the
/// session space's `panels` (same fields), that space is the active one while the panel is focused, and
/// `space.select` by its id still finds it (`web_space_of`).
#[test]
fn herdr_nests_a_panel_in_its_session_space() {
    let (mut s, t) = state();
    let api = s.sessions.iter().find(|x| x.name == "api").map(|x| x.id).unwrap();
    reduce(&mut s, Intent::PaneUpdate { pane: t, info: PaneInfo { session_id: Some(api), session_name: Some("api".into()), ..Default::default() } });
    reply(&mut s, json!("3 in flight"));
    let sp = spaces(&s);
    assert!(web_spaces(&sp).is_empty(), "no web space: {sp:#?}");
    assert_eq!(sp.len(), s.sessions.len());
    let space = sp.iter().find(|x| x["name"] == "api").expect("api space");
    let panels = space["panels"].as_array().expect("panels");
    assert_eq!(panels.len(), 1, "{space:#}");
    let w = s.all_panes().into_iter().find(|p| p.is_web()).unwrap();
    assert_eq!(panels[0]["id"], format!("web/{}", w.pane_id));
    assert_eq!((panels[0]["name"].as_str(), panels[0]["kind"].as_str(), panels[0]["detail"].as_str()), (Some("Factory"), Some("web"), Some("3 in flight")));
    assert_eq!(panels[0]["active"], true);
    assert_eq!(space["active"], true, "the focused panel's session space is the active one");
    // the terminal focused: still active, the panel isn't
    reduce(&mut s, Intent::Command { text: format!("focus pane mbp/{}", t.pane_id) });
    let sp = spaces(&s);
    let space = sp.iter().find(|x| x["name"] == "api").unwrap();
    assert_eq!((space["active"].as_bool(), space["panels"][0]["active"].as_bool()), (Some(true), Some(false)));
    // a session space without panels keeps its shape
    reduce(&mut s, Intent::Command { text: format!("focus pane web/{}", w.pane_id) });
    reduce(&mut s, Intent::Command { text: "pane close".into() });
    assert!(spaces(&s).iter().all(|x| x.get("panels").is_none()));
}

fn herdr_layout(r: &Running) -> String {
    serde_json::from_str::<Value>(&r.state_json()).unwrap()["layout"].as_str().unwrap_or_default().to_owned()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn start_skin(h: &H, layout: &str) -> Arc<Running> {
    let dst = h.dir.path().join("herdr-home");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join(PX), &dst);
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    let opts = StartOptions { home: Some(dst.display().to_string()), layout: Some(layout.into()), ..Default::default() };
    herdr::start(&h.core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
    herdr::running(&h.core).expect("running")
}

#[test]
fn pixel_hq_shows_and_selects_the_web_space() {
    running_skin("pixel-hq", true);
}

/// The built-in `mmux` layout: its sidebar is mmux's own (`mmux.sidebar`, the model's web rows), but its
/// `tabs` / status mods read the active space, which is the web one while the web pane is focused.
#[test]
fn the_mmux_layout_selects_the_web_space() {
    running_skin("mmux", false);
}

/// A running skin on the three-hosts fixture core: the web row is a space, marked live when the reply
/// flags attention, the skin keeps drawing frames without new errors, and `space.select` on it focuses
/// the web pane.
fn running_skin(layout: &str, draws_spaces: bool) {
    let h = fixture();
    assert!(wait_until(CAP, || h.core.with_state(|a| a.panes.len() >= 3)), "fixture panes");
    let r = start_skin(&h, layout);
    assert!(wait_until(CAP, || herdr_layout(&r) == layout), "layout {layout}: {}", r.state_json());
    h.core.dispatch(Intent::AppsStatus { status: AppsSnapshot { apps: vec![factory()], ..Default::default() } });
    // GH #27: in a tab of its own (an empty workspace): a panel in a session's tab is part of that space
    h.core.dispatch(Intent::Command { text: "workspace 5".into() });
    h.core.dispatch(Intent::Command { text: "open app:factory/board".into() });
    let web = |h: &H| h.core.with_state(|a| a.all_panes().into_iter().find(|p| p.is_web()));
    assert!(wait_until(CAP, || web(&h).is_some()), "web pane open");
    let wp = web(&h).unwrap();
    let wid = format!("web/{}", wp.pane_id);
    let find = |r: &Running| r.bridge.snapshot().spaces.into_iter().find(|x| x["id"] == wid.as_str());
    assert!(wait_until(CAP, || find(&r).is_some()), "web space in the skin's data");
    assert_eq!(find(&r).unwrap()["name"], "Factory");
    let (text, attention) = status_reply(&json!({"text": "2 need you", "attention": true}));
    h.core.dispatch(Intent::AppStatus { app: "factory".into(), text, attention });
    assert!(wait_until(CAP, || find(&r).is_some_and(|w| w["status"] == "blocked")), "{:#?}", find(&r));
    assert_eq!(find(&r).unwrap()["attention"], "2 need you");
    // the skin still draws with a web space in its data (a debug-build frame can miss its budget: ask again)
    r.handle.input(mmux_herdr::Input::Resize { w: 1440.0, h: 900.0, scale: 2.0 });
    let mut now = 1_000;
    let mut diags = Vec::new();
    let mut frames = 0;
    let mut drawn = false;
    assert!(
        wait_until(CAP, || {
            now += 16;
            if let Some(j) = r.frame_json(now) {
                let v: Value = serde_json::from_str(&j).unwrap();
                diags.extend(v["diags"].as_array().cloned().unwrap_or_default());
                drawn |= j.contains("Factory");
                frames += 1;
            }
            frames >= 5 && (drawn || !draws_spaces)
        }),
        "{layout}: frames {frames}, the web space's title drawn: {drawn}"
    );
    let errors: Vec<&Value> = diags.iter().filter(|d| d["level"] == "error").collect();
    assert!(errors.is_empty(), "{layout}: {errors:#?}");
    // focus a terminal, then select the web space: the web pane gets focus
    let term = h.core.with_state(|a| *a.panes.keys().next().unwrap());
    h.core.dispatch(Intent::Focus { pane: term });
    assert!(wait_until(CAP, || h.core.with_state(|a| a.focused_pane() == Some(term))), "terminal focused");
    r.bridge.run("session select", json!({"id": wid})).expect("select by id");
    assert!(wait_until(CAP, || h.core.with_state(|a| a.focused_pane() == Some(wp))), "web pane focused by id");
    // by index (after the sessions)
    h.core.dispatch(Intent::Focus { pane: term });
    assert!(wait_until(CAP, || h.core.with_state(|a| a.focused_pane() == Some(term))), "terminal focused");
    let idx = find(&r).unwrap()["index"].as_u64().unwrap();
    r.bridge.run("session select", json!({"index": idx})).expect("select by index");
    assert!(wait_until(CAP, || h.core.with_state(|a| a.focused_pane() == Some(wp))), "web pane focused by index");
    herdr::stop(&h.core);
}
