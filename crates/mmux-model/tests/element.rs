use mmux_model::element::*;
use mmux_model::layout::{PaneRef, RectF};
use mmux_model::store::*;
use mmux_proto::ids::{HostId, PaneId};

const ATLAS: HostId = HostId::from_u128(0x0A);
const MBP: HostId = HostId::from_u128(0x01);

fn state() -> AppState {
    let mut s = AppState::new();
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: None, local: true });
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: Some(20), local: false });
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    let mut n = 0x100;
    for c in ["tab new", "split right --host atlas"] {
        let fx = reduce(&mut s, Intent::Command { text: c.into() });
        for e in fx {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                n += 1;
                reduce(&mut s, Intent::PaneSpawned { request, pane: PaneRef::new(host_id, PaneId::from_u128(n)) });
            }
        }
    }
    reduce(&mut s, Intent::InspectorOpen { host_id: ATLAS, kind: "page".into(), uri: "/src/docs/design.html".into(), title: None });
    s
}

#[test]
fn semantic_ids_roles_labels() {
    let s = state();
    let t = s.element_tree(1);
    let ids: Vec<&str> = t.flatten().iter().map(|e| e.id.as_str()).collect();
    let p = PaneId::from_u128(0x102);
    assert!(ids.contains(&format!("pane:atlas/{p}").as_str()), "{ids:?}");
    assert!(ids.contains(&"insp.tab:doc"));
    assert!(ids.contains(&"sidebar.ws:1"));
    assert!(ids.contains(&"sidebar.host:atlas"));
    assert!(ids.contains(&"status"));
    assert!(ids.contains(&"tab:1"));
    let pane = t.get(&format!("pane:atlas/{p}")).unwrap();
    assert_eq!(pane.role, "pane");
    assert!(pane.label.starts_with("atlas"));
    assert!(pane.state.contains(&"focused".to_string()));
    assert!(pane.rect.is_some());
    // stable across rebuilds
    assert_eq!(s.element_tree(1), t);
}

#[test]
fn frames_and_hit_testing() {
    let mut s = state();
    reduce(&mut s, Intent::Frames { window: 1, frames: vec![("insp.tab:doc".into(), RectF { x: 1100.0, y: 4.0, w: 120.0, h: 24.0 }), ("sidebar.ws:1".into(), RectF { x: 8.0, y: 40.0, w: 200.0, h: 22.0 })] });
    let t = s.element_tree(1);
    assert_eq!(hit_test(&t, 1150.0, 10.0).unwrap().id, "insp.tab:doc");
    assert_eq!(hit_test(&t, 20.0, 50.0).unwrap().id, "sidebar.ws:1");
    // inside the sidebar but not on a row: the sidebar itself
    assert_eq!(hit_test(&t, 20.0, 500.0).unwrap().id, "sidebar");
    // a pane (core-computed rect)
    let v = s.view();
    let (cx, cy) = v.windows[0].panes[0].rect.center();
    assert!(hit_test(&t, cx, cy).unwrap().id.starts_with("pane:mbp/"));
    // status bar
    assert_eq!(hit_test(&t, 700.0, 890.0).unwrap().id, "status");
    assert_eq!(center(&t, "insp.tab:doc"), Some((1160.0, 16.0)));
    // outside the window
    assert!(hit_test(&t, -5.0, -5.0).is_none());
}

#[test]
fn popovers_are_on_top() {
    let mut s = state();
    reduce(&mut s, Intent::PaletteOpen);
    reduce(&mut s, Intent::Frames { window: 1, frames: vec![("palette".into(), RectF { x: 400.0, y: 100.0, w: 600.0, h: 400.0 }), ("palette.item:0".into(), RectF { x: 400.0, y: 150.0, w: 600.0, h: 30.0 })] });
    let t = s.element_tree(1);
    // over a pane, but the palette is on top
    assert_eq!(hit_test(&t, 500.0, 160.0).unwrap().id, "palette.item:0");
    assert_eq!(hit_test(&t, 500.0, 300.0).unwrap().id, "palette");
}

#[test]
fn find_queries() {
    let s = state();
    let t = s.element_tree(1);
    let r = find(&t, "role:tab label~=design");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].id, "insp.tab:doc");
    let r = find(&t, "id:pane:*");
    assert_eq!(r.len(), 2);
    let r = find(&t, "id:pane:atlas/*");
    assert_eq!(r.len(), 1);
    let r = find(&t, "state:focused");
    assert_eq!(r.len(), 1);
    let r = find(&t, "atlas");
    assert!(r.iter().any(|e| e.id == "sidebar.host:atlas"));
    assert!(find(&t, "role:tab label=\"nothing here\"").is_empty());
    assert!(glob("a*c", "abbbc") && glob("*", "") && !glob("a?c", "ac"));
}

#[test]
fn marks_label_visible_elements() {
    let mut s = state();
    reduce(&mut s, Intent::Frames { window: 1, frames: vec![("insp.tab:doc".into(), RectF { x: 1100.0, y: 4.0, w: 120.0, h: 24.0 })] });
    let t = s.element_tree(1);
    let m = marks(&t);
    assert!(m.iter().any(|(_, id)| id == "insp.tab:doc"));
    assert!(m.iter().all(|(_, id)| id != "panes" && !id.starts_with("window:")));
    // numbered 1..n in order
    for (i, (n, _)) in m.iter().enumerate() {
        assert_eq!(*n, i + 1);
    }
    // elements without frames are not marked
    assert!(m.iter().all(|(_, id)| id != "sidebar.ws:1"));
}

#[test]
fn connect_sheet_and_whichkey_elements() {
    let mut s = state();
    reduce(&mut s, Intent::ConnectProgress { host_id: ATLAS, steps: vec![ConnectStep { name: "Okta".into(), state: "active".into(), detail: None }], prompt: Some("Okta code".into()), secret: true, digits: None });
    let t = s.element_tree(1);
    assert!(t.get("sheet.connect").is_some());
    assert_eq!(t.get("sheet.connect.otp").unwrap().role, "textfield");
    reduce(&mut s, Intent::ConnectCancel);
    let ev = mmux_model::keys::KeyEvent::from_chord(mmux_model::keys::Chord::new(mmux_model::keys::Mods::CTRL, mmux_model::keys::Key::Char('s')));
    s.key_event(&ev, 10);
    reduce(&mut s, Intent::Tick { now_ms: 500 });
    let t = s.element_tree(1);
    assert!(t.get("whichkey").is_some());
    assert!(t.get("whichkey.item:0").is_some());
}
