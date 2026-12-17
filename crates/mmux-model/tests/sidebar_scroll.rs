use mmux_model::store::{reduce, AppState, ConnState, Intent, SessionInfo};
use mmux_proto::ids::{HostId, SessionId};

#[test]
fn many_hosts_can_scroll_independently_and_workspace_switch_reveals_selection() {
    let mut state = AppState::new();
    reduce(&mut state, Intent::Viewport { window: 1, w: 1000.0, h: 410.0, cell_w: 8.0, cell_h: 16.0 });
    for index in 1..=10 {
        let host_id = HostId::from_u128(index);
        reduce(&mut state, Intent::HostUpdate {
            host_id, name: format!("host{index}"), state: ConnState::Connected, latency_ms: None, local: false,
        });
        reduce(&mut state, Intent::Command { text: format!("workspace {index}") });
        let workspace = state.ws_index();
        reduce(&mut state, Intent::SessionUpdate { session: SessionInfo {
            host_id, id: SessionId::from_u128(index), name: format!("session{index}"), workspace: Some(workspace), ..Default::default()
        } });
    }
    // GH #28: the hosts are the footer's second tab
    reduce(&mut state, Intent::Command { text: "sidebar footer hosts".into() });
    let vm = state.view();
    assert_eq!(vm.sidebar.groups.len(), 10);
    let mut layout = vm.windows[0].sidebar_scroll;
    assert_eq!(layout.footer_top, 290.0);
    // Header + single line + gap = 57 points. Last session ends 6 pts before the bottom.
    assert_eq!(layout.max_offset, 330.0);
    assert_eq!(layout.offset, 324.0);
    layout.wheel(120.0, 2.0, false);
    assert_eq!(layout.offset, 276.0);
    layout.wheel(120.0, 0.5, true);
    assert_eq!(layout.offset, 275.5);
    layout.wheel(120.0, -1000.0, true);
    assert_eq!(layout.offset, layout.max_offset);
    layout.wheel(330.0, -1000.0, true);
    assert_eq!(layout.host_offset, layout.host_max);
    assert_eq!(layout.offset, layout.max_offset);
    layout.wheel(120.0, 1000.0, true);
    assert_eq!(layout.offset, 0.0);
    reduce(&mut state, Intent::SidebarScroll { window: 1, offset: layout.offset, hosts: layout.host_offset });
    assert_eq!(state.view().windows[0].sidebar_scroll, layout);
    reduce(&mut state, Intent::Command { text: "workspace 1".into() });
    reduce(&mut state, Intent::Command { text: "workspace 10".into() });
    let restored = state.view().windows[0].sidebar_scroll;
    assert_eq!(restored.offset, 324.0);
    assert_eq!(restored.host_offset, layout.host_max);
}
