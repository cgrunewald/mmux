//! Web panes (docs/apps.md §8): an app web panel as a tile in the pane layout, next to terminals.
//! The leaf shape (a `Leaf` on `layout::WEB_HOST`) and its compat, the commands (`open app:… --split`,
//! `web-pane tile|dock`), layout ops / focus on a web leaf, the one-mount-per-tab rule (GH #27), persistence,
//! the effects filter, session layouts and the view / element tree.
use mmux_model::apps::{AppRow, AppsSnapshot, PanelDecl, APP_PANEL_KIND};
use mmux_model::command::{self, Command, WebPaneCmd};
use mmux_model::layout::{LayoutNode, PaneRef, SplitDir, WEB_HOST};
use mmux_model::store::*;
use mmux_proto::ids::{HostId, PaneId, SessionId};

const MBP: HostId = HostId::from_u128(0x01);
const URI: &str = "app:beads-fleet/board";

fn run(s: &mut AppState, text: &str) -> Vec<Effect> {
    reduce(s, Intent::Command { text: text.into() })
}

/// mbp (local), one terminal pane focused, beads-fleet installed with its `board` panel.
fn state() -> (AppState, PaneRef) {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: Some(1), local: true });
    let fx = run(&mut s, "split right");
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).expect("spawn");
    let t = PaneRef::new(MBP, PaneId::from_u128(7));
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: t });
    let app = AppRow {
        name: "beads-fleet".into(),
        panels: vec![PanelDecl { name: "board".into(), title: "Beads".into(), entry: "web/index.html".into() }],
        ..Default::default()
    };
    reduce(&mut s, Intent::AppsStatus { status: AppsSnapshot { apps: vec![app], ..Default::default() } });
    (s, t)
}

fn web_leaves(s: &AppState) -> Vec<PaneRef> {
    s.tab().map(|t| t.layout.leaves().into_iter().filter(|p| p.is_web()).collect()).unwrap_or_default()
}

#[test]
fn old_saved_layouts_and_state_still_load() {
    // a layout / persisted state written before web panes: no web field anywhere
    let old = r#"{"type":"split","dir":"h","ratios":[0.5,0.5],"children":[
        {"type":"leaf","pane":{"host_id":"0000000000000000000000000A","pane_id":"00000000000000000000000001"}},
        {"type":"leaf","pane":{"host_id":"0000000000000000000000000A","pane_id":"00000000000000000000000002"}}]}"#;
    let l: LayoutNode = serde_json::from_str(old).expect("old layout loads");
    assert_eq!(l.leaves().len(), 2);
    assert!(l.leaves().iter().all(|p| !p.is_web()));
    let p: Persisted = serde_json::from_str(r#"{"version":1,"workspaces":{},"windows":[],"next_id":3}"#).expect("old state loads");
    assert!(p.web_panes.is_empty());
    // and a state without web panes doesn't grow a `web_panes` key
    let (s, _) = state();
    assert!(!s.persist_json().contains("web_panes"));
}

#[test]
fn a_web_leaf_is_an_ordinary_leaf_on_the_web_host() {
    let t = PaneRef::new(MBP, PaneId::from_u128(1));
    let w = PaneRef::new_web();
    assert!(w.is_web() && w.host_id == WEB_HOST && !t.is_web());
    let mut l = LayoutNode::leaf(t);
    assert!(l.split_pane(t, w, SplitDir::Right));
    let json = serde_json::to_string(&l).unwrap();
    assert_eq!(serde_json::from_str::<LayoutNode>(&json).unwrap(), l, "round trip");
    assert!(!json.contains("web"), "same wire shape as a terminal leaf: {json}");
    assert_eq!(l.without_web(), Some(LayoutNode::leaf(t)));
    assert_eq!(LayoutNode::leaf(w).without_web(), None);
}

#[test]
fn commands_parse_and_print() {
    let open = Command::WebPane(WebPaneCmd::Open { uri: URI.into(), dir: SplitDir::Down });
    assert_eq!(command::parse("open app:beads-fleet/board --split down").unwrap(), open);
    assert_eq!(command::parse("web-pane open app:beads-fleet/board --split down").unwrap(), open);
    assert_eq!(command::parse(&open.to_string()).unwrap(), open);
    assert_eq!(command::parse("open app:beads-fleet/board").unwrap(), Command::WebPane(WebPaneCmd::Open { uri: URI.into(), dir: SplitDir::Right }));
    assert_eq!(command::parse("web-pane tile").unwrap(), Command::WebPane(WebPaneCmd::Tile(SplitDir::Right)));
    assert_eq!(command::parse("web-pane tile left").unwrap(), Command::WebPane(WebPaneCmd::Tile(SplitDir::Left)));
    assert_eq!(command::parse("web-pane dock").unwrap(), Command::WebPane(WebPaneCmd::Dock));
    assert!(command::parse("open app:nopanel").is_err());
    assert!(command::parse("open app:a/b --pane mbp/01").is_err());
    assert!(command::parse("open README.md --split right").is_err());
    assert!(command::parse("web-pane open app:a/b --split sideways").is_err());
    // paths and URLs are unchanged
    assert!(matches!(command::parse("open README.md").unwrap(), Command::Open { .. }));
    // typed (JSON) commands round-trip
    let j = serde_json::to_value(&open).unwrap();
    assert_eq!(serde_json::from_value::<Command>(j).unwrap(), open);
}

#[test]
fn open_splits_the_focused_pane_and_focuses_the_web_pane() {
    let (mut s, t) = state();
    let fx = run(&mut s, "open app:beads-fleet/board --split right");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    assert_eq!(s.focused_pane(), Some(w[0]));
    assert_eq!(s.web_panes.get(&w[0].pane_id).map(String::as_str), Some(URI));
    assert_eq!(s.tab().unwrap().layout.leaves(), vec![t, w[0]], "right of the terminal");
    // nothing for a daemon: no spawn, no focus / resize message for the web pane
    assert!(fx.iter().all(|e| !e.targets_web()), "{fx:?}");
    assert!(!fx.iter().any(|e| matches!(e, Effect::SpawnPane { .. })));
    // the view: a pane with the panel, header = app + panel title, focus line
    let v = s.view();
    let pv = v.windows[0].panes.iter().find(|p| p.pane == w[0]).expect("web pane view");
    let web = pv.web.as_ref().expect("web");
    assert_eq!((web.app.as_str(), web.panel.as_str(), web.entry.as_str(), web.title.as_str()), ("beads-fleet", "board", "web/index.html", "Beads"));
    assert!(pv.focused && pv.focus_line.is_some());
    assert_eq!(pv.id, format!("pane:web/{}", w[0].pane_id));
    assert_eq!(pv.header.machine, "beads-fleet");
    let tv = v.windows[0].panes.iter().find(|p| p.pane == t).unwrap();
    assert!(tv.web.is_none() && !tv.focused);
    // the element tree: the pane (state web) and its web view
    let ids: Vec<String> = s.element_tree(1).flatten().iter().map(|e| e.id.clone()).collect();
    assert!(ids.contains(&pv.id) && ids.contains(&"webpane:beads-fleet/board".to_string()), "{ids:?}");
}

#[test]
fn layout_ops_and_focus_treat_a_web_pane_like_a_pane() {
    let (mut s, t) = state();
    run(&mut s, "open app:beads-fleet/board --split right");
    let w = web_leaves(&s)[0];
    run(&mut s, "focus left");
    assert_eq!(s.focused_pane(), Some(t));
    run(&mut s, "focus right");
    assert_eq!(s.focused_pane(), Some(w));
    run(&mut s, "swap left");
    assert_eq!(s.tab().unwrap().layout.leaves(), vec![w, t]);
    run(&mut s, "move right");
    assert_eq!(s.tab().unwrap().layout.leaves(), vec![t, w]);
    run(&mut s, "zoom");
    assert_eq!(s.tab().unwrap().zoomed, Some(w));
    assert_eq!(s.view().windows[0].panes.len(), 1);
    run(&mut s, "zoom");
    let before = s.tab().unwrap().layout.clone();
    run(&mut s, "resize left 5");
    assert_ne!(s.tab().unwrap().layout, before, "resized");
    run(&mut s, "focus pane web/".to_string().as_str()); // a prefix of nothing: no crash
    run(&mut s, &format!("focus pane web/{}", w.pane_id));
    assert_eq!(s.focused_pane(), Some(w));
    // a terminal split from the web pane spawns on a real machine, next to it
    let fx = run(&mut s, "split down");
    assert!(fx.iter().any(|e| matches!(e, Effect::SpawnPane { host_id, .. } if *host_id == MBP)), "{fx:?}");
    // keys and terminal commands aimed at it go nowhere
    let fx = run(&mut s, "send-keys hello");
    assert!(fx.iter().all(|e| !e.targets_web()));
    // close: out of the layout, its record gone, no ClosePane for a daemon
    run(&mut s, &format!("focus pane web/{}", w.pane_id));
    let fx = run(&mut s, "pane close");
    assert!(web_leaves(&s).is_empty());
    assert!(s.web_panes.is_empty());
    assert!(!fx.iter().any(|e| matches!(e, Effect::ClosePane { .. })), "{fx:?}");
}

#[test]
fn one_home_per_workspace_tile_and_dock() {
    let (mut s, _) = state();
    // the panel as an inspector tab first
    run(&mut s, &format!("inspector open {APP_PANEL_KIND} mbp:{URI}"));
    let tabs = |s: &AppState| s.workspace().unwrap().inspector.tabs.iter().filter(|t| t.resource.kind == APP_PANEL_KIND).count();
    assert_eq!(tabs(&s), 1);
    // tile: the tab moves into the layout
    run(&mut s, "web-pane tile right");
    assert_eq!(tabs(&s), 0);
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    // opening it again (pane or inspector) focuses the pane instead of a second copy
    run(&mut s, "focus left");
    run(&mut s, "open app:beads-fleet/board --split down");
    assert_eq!(web_leaves(&s), w);
    assert_eq!(s.focused_pane(), Some(w[0]));
    run(&mut s, "focus left");
    run(&mut s, &format!("inspector open {APP_PANEL_KIND} mbp:{URI}"));
    assert_eq!(tabs(&s), 0);
    assert_eq!(s.focused_pane(), Some(w[0]));
    // dock: back to an inspector tab titled like the panel
    run(&mut s, "web-pane dock");
    assert!(web_leaves(&s).is_empty() && s.web_panes.is_empty());
    let ws = s.workspace().unwrap();
    let t = &ws.inspector.tabs[ws.inspector.active];
    assert_eq!((t.resource.kind.as_str(), t.resource.uri.as_str(), t.title.as_str()), (APP_PANEL_KIND, URI, "Beads"));
    assert!(s.focused_pane().is_some_and(|p| !p.is_web()));
    // dock / tile with nothing to move: a toast, no change
    run(&mut s, "web-pane dock");
    assert!(web_leaves(&s).is_empty());
    run(&mut s, "inspector close");
    run(&mut s, "web-pane tile");
    assert!(web_leaves(&s).is_empty());
}

#[test]
fn web_pane_alone_in_an_empty_workspace_and_tab_close() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    run(&mut s, "open app:gh-prs/list");
    let w = web_leaves(&s);
    assert_eq!(w.len(), 1);
    assert_eq!(s.focused_pane(), Some(w[0]));
    // app list unknown: Loading (empty entry), no "not installed"
    let v = s.view();
    assert_eq!(v.windows[0].panes[0].web.as_ref().unwrap().entry, "");
    assert!(v.windows[0].panes[0].overlay.is_none());
    let fx = run(&mut s, "tab close");
    assert!(s.tab().is_none() && s.web_panes.is_empty());
    assert!(!fx.iter().any(|e| matches!(e, Effect::ClosePane { .. })));
}

#[test]
fn saved_and_restored_with_the_workspace() {
    let (mut s, t) = state();
    run(&mut s, "open app:beads-fleet/board --split down");
    let w = web_leaves(&s)[0];
    let json = s.persist_json();
    assert!(json.contains("web_panes") && json.contains(URI));
    let mut r = AppState::new();
    reduce(&mut r, Intent::Restore { json: json.clone() });
    assert_eq!(r.tab().unwrap().layout, s.tab().unwrap().layout);
    assert_eq!(r.web_panes.get(&w.pane_id).map(String::as_str), Some(URI));
    assert_eq!(r.focused_pane(), Some(w));
    // a web leaf without its record (hand-edited state) leaves the layout on restore
    let mut p: Persisted = serde_json::from_str(&json).unwrap();
    p.web_panes.clear();
    let mut r2 = AppState::new();
    reduce(&mut r2, Intent::Restore { json: serde_json::to_string(&p).unwrap() });
    assert_eq!(r2.tab().unwrap().layout.leaves(), vec![t]);
}

#[test]
fn session_layouts_carry_terminals_only_and_keep_the_web_pane() {
    let (mut s, t) = state();
    let sid = SessionId::from_u128(5);
    reduce(&mut s, Intent::PaneUpdate { pane: t, info: PaneInfo { pane: Some(t), session_id: Some(sid), ..Default::default() } });
    run(&mut s, "open app:beads-fleet/board --split right");
    let w = web_leaves(&s)[0];
    let st = s.session_tabs();
    assert_eq!(st.len(), 1, "a tab with a web pane is still the session's");
    assert_eq!(st[0].4, LayoutNode::leaf(t), "the session layout has no web leaf");
    assert_eq!(st[0].5, t, "focus falls back to a terminal");
    // another client's layout for the session replaces the terminals; the web pane stays
    let t2 = PaneRef::new(MBP, PaneId::from_u128(8));
    let node = LayoutNode::split(mmux_model::layout::Axis::V, vec![LayoutNode::leaf(t), LayoutNode::leaf(t2)]);
    let l = mmux_model::layoutsync::SessionLayout::new(&node, "x", Some(t.pane_id), 1, "other");
    reduce(&mut s, Intent::SessionLayoutLoaded { host_id: MBP, session: sid, layout: l });
    let leaves = s.tab().unwrap().layout.leaves();
    assert!(leaves.contains(&t) && leaves.contains(&t2) && leaves.contains(&w), "{leaves:?}");
}

#[test]
fn palette_offers_each_panel_as_a_pane() {
    let (mut s, _) = state();
    run(&mut s, "palette");
    let c = s.palette_candidates();
    let row = c.iter().find(|c| c.title == "Open Beads as a pane").expect("panel row");
    assert!(matches!(&row.action, mmux_model::palette::PaletteAction::Run { commands } if commands == &vec!["web-pane open app:beads-fleet/board --split right".to_string()]));
    assert!(c.iter().any(|c| c.title == "Move web pane to the inspector"));
    assert!(c.iter().any(|c| c.title == "Move app panel to a pane"));
}

#[test]
fn panel_context_sees_a_web_pane_as_the_panels_home() {
    let (mut s, t) = state();
    reduce(&mut s, Intent::PaneUpdate { pane: t, info: PaneInfo { pane: Some(t), worktree: Some("/src/x".into()), ..Default::default() } });
    run(&mut s, "open app:beads-fleet/board --split right");
    // the web pane itself is focused: "the pane" is the terminal next to it (the tab's last focused terminal)
    assert!(s.focused_pane().is_some_and(|p| p.is_web()));
    let c = mmux_model::apps::panel_context(&s, "beads-fleet", "board");
    assert_eq!(c["workspace"]["id"], "1", "{c}");
    assert_eq!(c["pane"]["pane"], t.pane_id.to_string(), "{c}");
    assert_eq!(c["worktree"]["path"], "/src/x", "{c}");
    assert_eq!(c["panel"]["app"], "beads-fleet");
}

#[test]
fn reload_targets_only_the_focused_web_pane_and_tracks_installed_bundles() {
    let (mut s, terminal) = state();
    run(&mut s, "web-pane reload");
    assert_eq!(s.focused_pane(), Some(terminal));
    assert!(s.toasts.iter().any(|t| t.text.contains("not a web pane")));
    assert!(command::parse("web-pane reload extra").is_err());
    assert_eq!(command::parse("web-pane reload").unwrap().to_string(), "web-pane reload");
    run(&mut s, "open app:beads-fleet/board");
    run(&mut s, "open app:other/board");
    let p = s.focused_pane();
    let panels = |s: &AppState| s.view().windows[0].panes.iter().filter_map(|p| p.web.clone()).collect::<Vec<_>>();
    let before = panels(&s);
    run(&mut s, "web-pane reload");
    let after = panels(&s);
    assert_eq!(s.focused_pane(), p);
    assert_eq!(before[0], after[0]);
    assert_ne!(before[1], after[1]);
    let mut app = s.apps.app("beads-fleet").unwrap().clone();
    app.tree = "new-bundle".into();
    let status = AppsSnapshot { apps: vec![app], ..Default::default() };
    reduce(&mut s, Intent::AppsStatus { status: status.clone() });
    let installed = panels(&s);
    assert_ne!(installed[0], after[0]);
    assert_eq!(installed[1], after[1]);
    reduce(&mut s, Intent::AppsStatus { status });
    assert_eq!(panels(&s), installed);
    run(&mut s, "focus left");
    run(&mut s, "web-pane dock");
    let json = serde_json::to_value(s.view().inspector.content).unwrap();
    assert_eq!(json["revision"], "new-bundle");
}
