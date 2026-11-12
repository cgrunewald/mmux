//! Final fix round (docs/ux/FIXES-final.md, Rust section): one test per model-side fix.
use mmux_model::element;
use mmux_model::keys::*;
use mmux_model::layout::PaneRef;
use mmux_model::palette::PaletteAction;
use mmux_model::store::*;
use mmux_model::layout::RectF;
use mmux_model::KeyResult;
use mmux_proto::ids::{HostId, PaneId, SessionId};

const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);
const MBP: HostId = HostId::from_u128(0x01);

fn pane(h: HostId, n: u128) -> PaneRef {
    PaneRef::new(h, PaneId::from_u128(n))
}

struct H {
    s: AppState,
    next_pane: u128,
}

impl H {
    fn new() -> H {
        let mut s = AppState::new();
        for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false), (FORGE, "forge", false)] {
            reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
        }
        reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
        H { s, next_pane: 100 }
    }
    fn run(&mut self, i: Intent) -> Vec<Effect> {
        let fx = reduce(&mut self.s, i);
        let more = self.complete(&fx);
        fx.into_iter().chain(more).collect()
    }
    fn cmd(&mut self, c: &str) -> Vec<Effect> {
        self.run(Intent::Command { text: c.into() })
    }
    fn complete(&mut self, fx: &[Effect]) -> Vec<Effect> {
        let mut out = Vec::new();
        for e in fx {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                self.next_pane += 1;
                let p = pane(*host_id, self.next_pane);
                let more = reduce(&mut self.s, Intent::PaneSpawned { request: *request, pane: p });
                let deeper = self.complete(&more);
                out.extend(more);
                out.extend(deeper);
            }
        }
        out
    }
    fn key(&mut self, spec: &str) -> (KeyResult, Vec<Effect>) {
        let s = parse_key_spec(spec, Notation::Both).unwrap();
        let SeqItem::Chord(c) = s.seq[0] else { panic!() };
        self.s.now_ms += 10;
        let now = self.s.now_ms;
        let (r, fx) = self.s.key_event(&KeyEvent::from_chord(c), now);
        let more = self.complete(&fx);
        (r, fx.into_iter().chain(more).collect())
    }
    fn palette(&mut self, q: &str) {
        self.run(Intent::Command { text: "palette".into() });
        self.run(Intent::PaletteQuery { query: q.into() });
    }
    fn panes(&self) -> usize {
        self.s.tab().map(|t| t.layout.leaves().len()).unwrap_or(0)
    }
}

fn first_title(s: &AppState) -> String {
    s.palette.items.first().map(|i| i.c.title.clone()).unwrap_or_default()
}

// ------------------------------------------------------------------ B2

#[test]
fn b2_close_ranks_close_pane_first_and_close_tab_asks() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right --host atlas");
    h.cmd("split down --host forge");
    h.palette("close");
    assert_eq!(first_title(&h.s), "Close pane");
    // choose "Close session": the first ⏎ only asks
    let i = h.s.palette.items.iter().position(|i| i.c.title == "Close session").expect("close tab row");
    h.run(Intent::PaletteMove { delta: i as i32 });
    h.run(Intent::PaletteAccept);
    assert_eq!(h.panes(), 3, "nothing closed yet");
    assert!(h.s.palette.open && h.s.palette.confirm.is_some());
    let v = h.s.view().palette.unwrap();
    assert_eq!(v.mode, "confirm");
    assert!(v.items[0].item.c.title.contains("and its 3 panes"), "{}", v.items[0].item.c.title);
    assert_eq!(v.items[1].item.c.title, "Cancel");
    // second ⏎ on the confirm row closes it
    let fx = h.run(Intent::PaletteAccept);
    assert_eq!(fx.iter().filter(|e| matches!(e, Effect::ClosePane { .. })).count(), 3);
    assert!(h.s.tab().is_none());
    // the empty workspace says what to do (M11 / B2 "goes blank")
    let w = &h.s.view().windows[0];
    let e = w.empty.as_ref().expect("empty state");
    assert!(e.title.starts_with("No panes in"));
    assert!(e.hints.iter().any(|k| k.title == "split"));
}

#[test]
fn b2_cancel_and_esc_keep_everything() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    h.palette("close session");
    let i = h.s.palette.items.iter().position(|i| i.c.title == "Close session").unwrap();
    h.run(Intent::PaletteMove { delta: i as i32 - h.s.palette.selected as i32 });
    h.run(Intent::PaletteAccept);
    h.run(Intent::PaletteMove { delta: 1 }); // Cancel
    let fx = h.run(Intent::PaletteAccept);
    assert!(fx.iter().all(|e| !matches!(e, Effect::ClosePane { .. })));
    assert_eq!(h.panes(), 2);
    assert!(!h.s.palette.open);
}

#[test]
fn m5_late_exit_does_not_resurrect_a_closed_pane() {
    let mut h = H::new();
    h.cmd("tab new");
    let p = h.s.focused_pane().unwrap();
    h.run(Intent::PaneClosed { pane: p });
    h.run(Intent::PaneExited { pane: p });
    assert!(!h.s.panes.contains_key(&p));
}

// ------------------------------------------------------------------ M1

#[test]
fn m1_split_refused_when_panes_would_go_below_minimum() {
    let mut h = H::new();
    h.cmd("tab new");
    let mut n = 1;
    for _ in 0..40 {
        h.cmd("split right");
        if h.panes() == n {
            break;
        }
        n = h.panes();
    }
    assert!(n < 40, "splits stopped");
    assert!(h.s.toasts.iter().any(|t| t.text.contains("no room to split")));
    let g = h.s.grid();
    for (_, r) in h.s.tab_rects(0) {
        assert!(r.w >= mmux_model::layout::MIN_COLS && r.h >= mmux_model::layout::MIN_ROWS, "{r:?} in {g:?}");
    }
    // balance keeps them usable too
    h.cmd("balance-sizes");
    for (_, r) in h.s.tab_rects(0) {
        assert!(r.w >= mmux_model::layout::MIN_COLS);
    }
}

// ------------------------------------------------------------------ M3

#[test]
fn m3_press_point_avoids_a_covering_sibling() {
    use mmux_model::element::Element;
    // vertical handle 0..20 × 0..100, horizontal handle drawn later across its middle
    let el = |id: &str, r: RectF| Element { id: id.into(), role: "splitter".into(), label: String::new(), rect: Some(r), state: vec![], children: vec![] };
    let mut root = el("root", RectF { x: 0.0, y: 0.0, w: 200.0, h: 200.0 });
    root.children = vec![el("handle:-0", RectF { x: 0.0, y: 0.0, w: 20.0, h: 100.0 }), el("handle:1-0", RectF { x: 0.0, y: 40.0, w: 200.0, h: 20.0 })];
    assert_eq!(element::hit_test(&root, 10.0, 50.0).unwrap().id, "handle:1-0"); // the centre is covered
    let (x, y) = element::press_point(&root, "handle:-0").unwrap();
    assert_eq!(element::hit_test(&root, x, y).unwrap().id, "handle:-0");
}

// ------------------------------------------------------------------ M4

#[test]
fn m4_agent_idle_clears_driving_without_stopping_and_user_input_still_stops() {
    let mut h = H::new();
    h.run(Intent::AgentDriving { agent: "claude".into(), pointer: Some((1.0, 1.0)), click: true });
    assert!(h.s.view().driving.is_some());
    let fx = h.run(Intent::AgentIdle { agent: "claude".into() });
    assert!(h.s.driving.is_none());
    assert!(!fx.iter().any(|e| matches!(e, Effect::StopAgent)));
    assert!(h.s.view().status.driving.is_none());
    // another agent's idle doesn't clear this one
    h.run(Intent::AgentDriving { agent: "claude".into(), pointer: None, click: false });
    h.run(Intent::AgentIdle { agent: "other".into() });
    assert!(h.s.driving.is_some());
}

// ------------------------------------------------------------------ M10

#[test]
fn m10_worktree_new_asks_for_the_branch_in_the_palette() {
    let mut h = H::new();
    h.cmd("tab new");
    let fx = h.cmd("worktree new --prompt");
    assert!(!fx.iter().any(|e| matches!(e, Effect::PromptText { .. })));
    let v = h.s.view().palette.unwrap();
    assert_eq!(v.mode, "prompt");
    assert_eq!(v.placeholder.as_deref(), Some("Branch for the new worktree"));
    h.run(Intent::PaletteQuery { query: "feat/x".into() });
    let PaletteAction::Run { commands } = &h.s.palette.items[0].c.action else { panic!() };
    assert_eq!(commands, &vec!["worktree new --branch feat/x".to_string()]);
    // ⏎ with nothing typed does nothing; esc cancels
    h.run(Intent::PaletteQuery { query: "".into() });
    h.run(Intent::PaletteAccept);
    assert!(h.s.palette.open);
    h.run(Intent::PaletteClose);
    assert!(!h.s.palette.open && h.s.palette.prompt.is_none());
}

#[test]
fn m10_session_rename_and_commit_prompt_too() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("session rename");
    assert_eq!(h.s.palette.prompt.as_ref().unwrap().command, "session rename");
    h.run(Intent::PaletteClose);
    h.cmd("git commit --prompt");
    assert_eq!(h.s.palette.prompt.as_ref().unwrap().command, "git commit --message");
}

// ------------------------------------------------------------------ M11 / m4

#[test]
fn m11_empty_workspace_lists_its_sessions_and_m4_phantom_is_dropped() {
    let mut h = H::new();
    h.cmd("tab new");
    let sid = mmux_proto::ids::SessionId::new();
    h.run(Intent::SessionUpdate { session: SessionInfo { host_id: FORGE, id: sid, name: "migrate invoices".into(), workspace: Some("2".into()), ..Default::default() } });
    h.cmd("workspace 2");
    let e = h.s.view().windows[0].empty.clone().unwrap();
    assert!(e.detail.contains("migrate invoices"), "{}", e.detail);
    // ⌃⌥9 → leave → no "9" left behind
    h.cmd("workspace 9");
    assert!(h.s.workspaces.contains_key("9"));
    h.cmd("workspace 1");
    assert!(!h.s.workspaces.contains_key("9"));
    // a workspace with a session stays
    assert!(h.s.workspaces.contains_key("2"));
}

// ------------------------------------------------------------------ M14 / m12

#[test]
fn m14_identical_toasts_replace_each_other() {
    let mut h = H::new();
    for _ in 0..4 {
        h.cmd("focus pane nosuch");
        h.cmd("workspace ???");
    }
    let n = h.s.toasts.len();
    assert!(n <= 2, "{:?}", h.s.toasts);
    assert_eq!(toast_ttl_ms("error"), 8_000);
    assert_eq!(toast_ttl_ms("info"), 4_000);
}

// ------------------------------------------------------------------ m3

#[test]
fn m3_otp_must_be_exactly_n_digits() {
    let mut h = H::new();
    h.run(Intent::ConnectProgress { host_id: FORGE, steps: vec![], prompt: Some("Okta code".into()), secret: false, digits: Some(6) });
    let fx = h.run(Intent::ConnectSubmit { text: "48abc9".into() });
    assert!(!fx.iter().any(|e| matches!(e, Effect::ConnectAnswer { .. })));
    assert_eq!(h.s.view().connect.unwrap().error.as_deref(), Some("Enter the 6-digit code (digits only)"));
    let fx = h.run(Intent::ConnectSubmit { text: "1234567".into() });
    assert!(!fx.iter().any(|e| matches!(e, Effect::ConnectAnswer { .. })));
    let fx = h.run(Intent::ConnectSubmit { text: "123456".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::ConnectAnswer { text, .. } if text == "123456")));
}

// ------------------------------------------------------------------ m8 / m14

#[test]
fn m8_zoom_shows_in_the_status_bar_and_m14_idle_main_has_hints() {
    let mut h = H::new();
    h.cmd("tab new");
    let st = h.s.view().status;
    assert!(!st.zoomed);
    assert!(st.hints.iter().any(|k| k.title == "commands"), "{:?}", st.hints);
    h.cmd("split right");
    h.cmd("zoom");
    let st = h.s.view().status;
    assert!(st.zoomed);
    assert!(st.hints.iter().any(|k| k.title == "unzoom"));
    // after a prefix times out the hints come back
    h.key("ctrl+s");
    h.s.now_ms += 60_000;
    let now = h.s.now_ms;
    h.run(Intent::Tick { now_ms: now });
    assert!(!h.s.view().status.hints.is_empty());
}

// ------------------------------------------------------------------ m9

#[test]
fn m9_follow_tab_goes_with_the_last_pane_and_focus_leaves_an_empty_inspector() {
    let mut h = H::new();
    h.cmd("tab new");
    let p = h.s.focused_pane().unwrap();
    let mut info = h.s.panes.get(&p).cloned().unwrap();
    info.worktree = Some("~/src/x".into());
    h.run(Intent::PaneUpdate { pane: p, info });
    h.cmd("split right");
    h.cmd("focus left");
    assert!(h.s.workspace().unwrap().inspector.tabs.iter().any(|t| t.follow));
    h.run(Intent::FocusArea { area: FocusArea::Inspector("diff".into()) });
    h.cmd("tab close");
    assert!(h.s.workspace().unwrap().inspector.tabs.is_empty());
    assert_eq!(h.s.focus, FocusArea::Pane);
    assert!(h.s.view().inspector.empty.is_some());
}

// ------------------------------------------------------------------ m13

#[test]
fn m13_plugin_text_field_is_plugin_focus() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("inspector open plugin:todo.add forge:todo/add");
    h.run(Intent::TextFieldFocus { id: Some("plugin.field:title".into()) });
    assert_eq!(h.s.focus.name(), "plugin:todo");
    h.run(Intent::TextFieldFocus { id: None });
    assert_eq!(h.s.focus.name(), "pane");
}

// ------------------------------------------------------------------ V6 / M2

#[test]
fn v6_enter_restarts_an_exited_pane_in_place_and_other_keys_are_ignored() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right --host atlas");
    let p = h.s.focused_pane().unwrap();
    h.run(Intent::PaneExited { pane: p });
    let (r, fx) = h.key("x");
    assert_eq!(r, KeyResult::Consumed { commands: vec![] });
    assert!(!fx.iter().any(|e| matches!(e, Effect::SendInput { .. })));
    let (_, fx) = h.key("enter");
    assert!(fx.iter().any(|e| matches!(e, Effect::SpawnPane { host_id, .. } if *host_id == ATLAS)));
    assert!(fx.iter().any(|e| matches!(e, Effect::ClosePane { pane } if *pane == p)));
    let n = h.s.focused_pane().unwrap();
    assert_ne!(n, p);
    assert_eq!(n.host_id, ATLAS);
    assert_eq!(h.panes(), 2, "same slot, not a new split");
    // the view offers the actions as clickable ids
    h.run(Intent::PaneExited { pane: n });
    let v = h.s.view();
    let pv = v.windows[0].panes.iter().find(|x| x.pane == n).unwrap();
    assert!(pv.actions[0].id.starts_with("pane.restart:atlas/"));
}

#[test]
fn m2_resize_mode_swallows_unbound_keys() {
    let mut h = H::new();
    h.cmd("tab new");
    h.key("ctrl+s");
    h.key("r");
    assert_eq!(h.s.engine.mode, "resize");
    let (r, _) = h.key("x");
    assert_eq!(r, KeyResult::Consumed { commands: vec![] });
    assert_eq!(h.s.engine.mode, "resize");
}

// ------------------------------------------------------------------ V7 / V24

#[test]
fn v7_off_host_color_is_dimmed_everywhere_but_the_host_row() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right --host atlas");
    let full = h.s.host_color(ATLAS);
    h.run(Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Reconnecting, latency_ms: None, local: false });
    let v = h.s.view();
    let pv = v.windows[0].panes.iter().find(|p| p.pane.host_id == ATLAS).unwrap();
    assert_ne!(pv.header.machine_color, full);
    let row = v.sidebar.hosts.iter().find(|r| r.name == "atlas").unwrap();
    assert_eq!(row.color, full);
    assert!(row.off);
    assert_eq!(v.status.machine.as_ref().unwrap().color, pv.header.machine_color);
    assert!(v.status.machine.as_ref().unwrap().off);
}

// ------------------------------------------------------------------ V12

#[test]
fn v12_ghostty_padding_changes_the_pty_size() {
    let mut h = H::new();
    h.cmd("tab new");
    let p = h.s.focused_pane().unwrap();
    let before = h.s.view().windows[0].panes.iter().find(|x| x.pane == p).map(|x| (x.cols, x.term_rect)).unwrap();
    h.run(Intent::GhosttyConfig { path: Some("ghostty/config".into()), text: Some("window-padding-x = 40\nwindow-padding-y = 20\n".into()) });
    let after = h.s.view().windows[0].panes.iter().find(|x| x.pane == p).map(|x| (x.cols, x.term_rect)).unwrap();
    assert!(after.0 < before.0, "{before:?} → {after:?}");
    assert_eq!(after.1.x - before.1.x, 40.0 - mmux_model::view::metrics::PANE_PAD_X);
}

// ------------------------------------------------------------------ M12 (core geometry)

#[test]
fn m12_small_window_gives_the_panes_room_and_the_mock_size_is_unchanged() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    reduce(&mut h.s, Intent::Viewport { window: 1, w: 1480.0, h: 860.0, cell_w: 7.5, cell_h: 18.75 });
    let w = h.s.view().windows[0].clone();
    assert_eq!(w.sidebar_rect.unwrap().w, 232.0);
    reduce(&mut h.s, Intent::Viewport { window: 1, w: 700.0, h: 450.0, cell_w: 7.5, cell_h: 18.75 });
    let w = h.s.view().windows[0].clone();
    let side = w.sidebar_rect.unwrap().w;
    let insp = w.inspector_rect.map(|r| r.w).unwrap_or(0.0);
    assert!(side < 232.0);
    assert!(w.pane_area.w >= 700.0 * 0.4, "panes {} sidebar {side} inspector {insp}", w.pane_area.w);
    for p in &w.panes {
        assert!(p.cols >= mmux_model::layout::MIN_COLS as u16 - 2, "{} cols", p.cols);
    }
}

// ================================================================== Round 2

/// Collect SpawnPane requests without completing them (a burst before any pane lands).
fn spawns(fx: &[Effect]) -> Vec<(u64, HostId)> {
    fx.iter().filter_map(|e| if let Effect::SpawnPane { request, host_id, .. } = e { Some((*request, *host_id)) } else { None }).collect()
}

#[test]
fn r2_m1_burst_of_horizontal_splits_waits_for_each_pane_and_stops_at_the_minimum() {
    let mut h = H::new();
    h.cmd("tab new");
    // ten `split right` before any spawn completes (one `keys` call / a fast typist)
    let mut pending = Vec::new();
    for _ in 0..10 {
        pending.extend(spawns(&reduce(&mut h.s, Intent::Command { text: "split right".into() })));
    }
    assert_eq!(pending.len(), 1, "later splits wait for the first pane");
    assert_eq!(h.s.deferred.len(), 9);
    // land them one by one; each landing releases the next split
    while let Some((req, host)) = pending.pop() {
        h.next_pane += 1;
        let fx = reduce(&mut h.s, Intent::PaneSpawned { request: req, pane: pane(host, h.next_pane) });
        pending.extend(spawns(&fx));
    }
    assert!(h.s.deferred.is_empty());
    assert!(h.s.toasts.iter().any(|t| t.text.contains("no room to split")), "refused at the limit");
    let cg = h.s.chrome(0).0;
    for (_, r) in h.s.tab_rects(0) {
        let (_, _, _, cols, rows) = h.s.pane_geom_t(&cg, r);
        assert!(cols as i32 >= mmux_model::layout::MIN_COLS && rows as i32 >= mmux_model::layout::MIN_ROWS, "{cols}x{rows}");
    }
}

#[test]
fn r2_m1_vertical_splits_also_stop_at_the_minimum() {
    let mut h = H::new();
    h.cmd("tab new");
    for _ in 0..30 {
        h.cmd("split down");
    }
    assert!(h.s.toasts.iter().any(|t| t.text.contains("no room to split")));
    let cg = h.s.chrome(0).0;
    for (_, r) in h.s.tab_rects(0) {
        let (_, _, _, _, rows) = h.s.pane_geom_t(&cg, r);
        assert!(rows as i32 >= mmux_model::layout::MIN_ROWS, "{rows} rows");
    }
}

#[test]
fn r2_n2_burst_in_an_empty_workspace_makes_one_tab() {
    let mut h = H::new();
    let mut pending = Vec::new();
    for _ in 0..8 {
        pending.extend(spawns(&reduce(&mut h.s, Intent::Command { text: "split right".into() })));
    }
    assert_eq!(pending.len(), 1);
    while let Some((req, host)) = pending.pop() {
        h.next_pane += 1;
        let fx = reduce(&mut h.s, Intent::PaneSpawned { request: req, pane: pane(host, h.next_pane) });
        pending.extend(spawns(&fx));
    }
    let ws = h.s.workspaces.get(&h.s.ws_index()).unwrap();
    assert_eq!(ws.tabs.len(), 1, "one tab, not one per split");
    assert!(h.panes() >= 2);
}

#[test]
fn r2_n12_prefix_close_tab_with_several_panes_asks_first() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    h.cmd("split down");
    assert_eq!(h.panes(), 3);
    h.key("ctrl+s");
    h.key("shift+x");
    assert!(h.s.palette.open && h.s.palette.confirm.is_some(), "confirm dialog");
    assert_eq!(h.panes(), 3, "nothing closed yet");
    assert!(first_title(&h.s).contains("3 panes"), "{}", first_title(&h.s));
    h.run(Intent::PaletteAccept);
    assert_eq!(h.s.tab().map(|t| t.layout.leaves().len()).unwrap_or(0), 0);
    // a one-pane tab closes right away (nothing to lose but the pane the user sees)
    h.cmd("tab new");
    h.key("ctrl+s");
    h.key("shift+x");
    assert!(!h.s.palette.open);
}

#[test]
fn r2_m12_multiline_config_error_toast_keeps_file_line_and_outcome() {
    let mut h = H::new();
    h.run(Intent::ConfigLoaded { file: "/tmp/x/config.toml".into(), text: "[ui\nfoo = 1\n".into() });
    let t = h.s.toasts.iter().find(|t| t.key.as_deref() == Some("config")).expect("config toast");
    assert!(!t.text.contains('\n'), "{:?}", t.text);
    assert!(t.text.contains("config.toml:") && t.text.ends_with("Kept the last good config."), "{}", t.text);
}

#[test]
fn r2_n2_connect_sheet_uses_the_full_machine_color_with_readable_label() {
    let mut h = H::new();
    let prod = HostId::from_u128(0x0B);
    reduce(&mut h.s, Intent::HostUpdate { host_id: prod, name: "prod-box".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    reduce(&mut h.s, Intent::ConnectProgress { host_id: prod, steps: vec![], prompt: Some("code".into()), secret: false, digits: Some(6) });
    let v = h.s.view();
    let full = v.host_colors["prod-box"];
    let c = v.connect.unwrap();
    assert_eq!(c.color, full, "sheet = real machine color");
    assert!(c.color.contrast(&c.on_color.unwrap()) >= 4.5);
    // connecting is not "off" anywhere
    reduce(&mut h.s, Intent::HostUpdate { host_id: prod, name: "prod-box".into(), state: ConnState::Connecting, latency_ms: None, local: false });
    assert!(!h.s.host_off(prod));
}

// ================================================================== Round 3

#[test]
fn r3_n18_paths_display_home_relative_and_normalized() {
    use mmux_model::store::{normalize_path, tilde};
    assert_eq!(tilde("/Users/a/src/mmux/../mmux.worktrees/feat/qa-x"), "~/src/mmux.worktrees/feat/qa-x");
    assert_eq!(tilde("/home/a/./src//x/"), "~/src/x");
    assert_eq!(tilde("~/src/mmux/../mmux.worktrees/b"), "~/src/mmux.worktrees/b");
    assert_eq!(tilde("/Users/a"), "~");
    assert_eq!(normalize_path("~/.."), "~");
    assert_eq!(normalize_path("/a/b/../../.."), "/");
    assert_eq!(normalize_path("a/../../b"), "../b");
}

// ------------------------------------------------------------------ first-run dry run

/// A remote shell is reachable from the palette: typing a machine name lists
/// "New session / Split right / Split down on <machine>", and each runs with --host.
#[test]
fn palette_offers_new_session_and_splits_per_machine() {
    let mut h = H::new();
    h.cmd("tab new");
    let titles = |h: &H| -> Vec<String> { h.s.palette.items.iter().map(|i| i.c.title.clone()).collect() };
    h.palette("atlas");
    let t = titles(&h);
    for want in ["New session on atlas", "Split right on atlas", "Split down on atlas"] {
        assert!(t.iter().any(|x| x == want), "{want} in {t:?}");
    }
    h.palette("new session oma");
    assert!(!titles(&h).iter().any(|x| x.ends_with(" on atlas")), "only machines the query names");
    h.palette("split");
    assert!(!titles(&h).iter().any(|x| x.ends_with(" on atlas")), "no machine named, no per-machine rows");
    h.palette("new session forge");
    assert_eq!(first_title(&h.s), "New session on forge");
    let fx = h.run(Intent::PaletteAccept);
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionNew { host_id, .. } if *host_id == FORGE)), "{fx:?}");
    // no machine named: the "on…" chooser asks for one
    h.palette("new session");
    let t = titles(&h);
    assert!(t.iter().any(|x| x == "New session on…") && !t.iter().any(|x| x.ends_with(" on atlas")), "{t:?}");
}

/// Workspace › Session › Pane: no tab strip, New session gets a free name, workspaces
/// and sessions rename from the palette.
#[test]
fn workspace_session_pane_model() {
    let mut h = H::new();
    h.cmd("tab new");
    let w = &h.s.view().windows[0];
    assert_eq!(w.tabs_rect.h, 0.0, "no tab strip");
    // ⌃S c / ⌘T / palette New session: `session new` with the first free name
    let fx = h.cmd("session new");
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionNew { name: Some(n), .. } if n == "shell")), "{fx:?}");
    h.run(Intent::SessionUpdate { session: SessionInfo { host_id: MBP, id: SessionId::from_u128(7), name: "shell".into(), ..Default::default() } });
    let fx = h.cmd("session new");
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionNew { name: Some(n), .. } if n == "shell 2")), "{fx:?}");
    // workspace rename: prompt, then the name; empty goes back to "Workspace 1"
    h.cmd("workspace rename");
    assert_eq!(h.s.palette.prompt.as_ref().map(|p| p.command.as_str()), Some("workspace rename"));
    reduce(&mut h.s, Intent::PaletteQuery { query: "demo".into() });
    reduce(&mut h.s, Intent::PaletteAccept);
    assert_eq!(h.s.workspaces[&h.s.ws_index()].name, "demo");
    assert_eq!(h.s.view().sidebar.groups[0].name, "demo");
    h.cmd("workspace rename \"\"");
    assert_eq!(h.s.workspaces[&h.s.ws_index()].name, "1");
    // `tab rename` asks for the session's name
    h.cmd("tab rename");
    assert_eq!(h.s.palette.prompt.as_ref().map(|p| p.title.as_str()), Some("Rename session"));
}

/// Next / previous session walk the sidebar's session rows, opening one that has no view yet.
#[test]
fn next_session_walks_the_sidebar_rows() {
    let mut h = H::new();
    h.cmd("tab new");
    let p = h.s.focused_pane().unwrap();
    let (a, b) = (SessionId::from_u128(0xA), SessionId::from_u128(0xB));
    for (id, name) in [(a, "alpha"), (b, "beta")] {
        h.run(Intent::SessionUpdate { session: SessionInfo { host_id: p.host_id, id, name: name.into(), workspace: Some(h.s.ws_index()), ..Default::default() } });
    }
    h.run(Intent::PaneUpdate { pane: p, info: PaneInfo { pane: Some(p), session_id: Some(a), session_name: Some("alpha".into()), ..Default::default() } });
    let fx = h.cmd("tab next");
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionAttach { name, .. } if *name == b.to_string())), "beta has no view: attach it · {fx:?}");
    // two rows: previous wraps to beta too
    let fx = h.cmd("tab prev");
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionAttach { name, .. } if *name == b.to_string())), "{fx:?}");
    // a row that has a view is focused, not attached: beta gets a pane in a second view
    h.cmd("tab new");
    let q = h.s.focused_pane().unwrap();
    h.run(Intent::PaneUpdate { pane: q, info: PaneInfo { pane: Some(q), session_id: Some(b), session_name: Some("beta".into()), ..Default::default() } });
    let fx = h.cmd("tab next");
    assert!(!fx.iter().any(|e| matches!(e, Effect::SessionAttach { .. })), "{fx:?}");
    assert_eq!(h.s.focused_pane(), Some(p), "back on alpha's view");
}

/// Drawn controls are elements: the active inspector tab's × and the status bar's hints.
#[test]
fn close_x_and_status_hints_are_elements() {
    let mut h = H::new();
    h.cmd("tab new");
    reduce(&mut h.s, Intent::InspectorOpen { host_id: MBP, kind: "page".into(), uri: "/r.html".into(), title: None });
    let t = h.s.element_tree(1);
    assert_eq!(t.get("insp.close").map(|e| e.role.as_str()), Some("button"));
    let hints = &h.s.view().status.hints;
    let i = hints.iter().position(|k| k.title == "commands").expect("⌘K commands hint");
    assert_eq!(hints[i].command.as_deref(), Some("palette"));
    assert!(t.get(&format!("status.hint:{i}")).is_some());
    let k = hints.iter().position(|k| k.title == "keys").unwrap();
    assert_eq!(hints[k].command.as_deref(), Some("@prefix"));
}

#[test]
fn inspector_toggle_with_nothing_open_offers_the_picker_and_typing_searches_the_machines() {
    let mut h = H::new();
    h.cmd("tab new");
    assert!(h.s.workspace().unwrap().inspector.tabs.is_empty());
    let fx = h.cmd("inspector toggle");
    assert!(h.s.picker.is_some(), "with no tabs, show-inspector opens the picker");
    assert!(fx.iter().any(|e| matches!(e, Effect::ResourcePicker)));
    let fx = h.run(Intent::PickerQuery { query: "report".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::ResourcePicker)), "a new query asks the machines again");
    // with the picker closed, the status bar offers the way back (no "+" without a tab strip)
    h.run(Intent::PickerClose);
    let hints = h.s.view().status.hints;
    let i = hints.iter().find(|k| k.title == "inspector").expect("an inspector hint");
    assert_eq!(i.command.as_deref(), Some("inspector picker"));
}

/// With no query the picker leads with the focused machine's Changes and pages; ports go last.
#[test]
fn picker_ranks_this_machines_changes_before_ports() {
    let mut h = H::new();
    h.cmd("tab new");
    let here = h.s.focused_pane().unwrap().host_id;
    let other = if here == ATLAS { FORGE } else { ATLAS };
    let e = |host_id, kind: &str, title: &str| PickerEntry { host_id, kind: kind.into(), uri: title.into(), title: title.into(), path: String::new() };
    let entries = vec![e(other, "url", ":1234"), e(here, "url", ":3000"), e(other, "diff", "main"), e(here, "diff", "main"), e(here, "page", "report.html"), e(here, "diff", "title-fix")];
    h.run(Intent::PickerCatalog { entries });
    let p = h.s.focused_pane().unwrap();
    h.run(Intent::PaneUpdate { pane: p, info: PaneInfo { pane: Some(p), worktree: Some("title-fix".into()), ..Default::default() } });
    h.cmd("inspector picker");
    let got: Vec<String> = h.s.picker_items().iter().map(|e| e.title.clone()).collect();
    assert_eq!(got, ["title-fix", "main", "report.html", ":3000", "main", ":1234"], "the focused pane's worktree leads");
}

/// A closed inspector tab is offered back by the picker (gitignored build output like
/// `out/report.html` is never in a machine's file list).
#[test]
fn picker_offers_closed_tabs_back() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("inspector open page forge:~/src/demo/out/report.html");
    h.cmd("inspector close");
    h.cmd("inspector picker");
    let items = h.s.picker_items();
    assert_eq!(items.first().map(|e| e.uri.as_str()), Some("~/src/demo/out/report.html"));
    h.run(Intent::PickerAccept);
    assert_eq!(h.s.workspace().unwrap().inspector.tabs.len(), 1, "accepting reopens it");
}

/// A machine's connect sheet closes when the machine comes up, even on the reconnect path
/// (no ConnectDone), instead of sitting there with a failed step and a Verify button.
#[test]
fn connect_sheet_closes_when_its_machine_connects() {
    let mut h = H::new();
    h.run(Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Reconnecting, latency_ms: None, local: false });
    let step = |name: &str, state: &str| ConnectStep { name: name.into(), state: state.into(), detail: None };
    h.run(Intent::ConnectProgress { host_id: ATLAS, steps: vec![step("Sign in (ssh)", "failed")], prompt: None, secret: false, digits: None });
    assert!(h.s.connect.is_some(), "a step opens the sheet");
    h.run(Intent::HostUpdate { host_id: FORGE, name: "forge".into(), state: ConnState::Connected, latency_ms: None, local: false });
    assert!(h.s.connect.is_some(), "another machine connecting leaves it");
    h.run(Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: None, local: false });
    assert!(h.s.connect.is_none());
    // a late step for the connected machine doesn't bring it back
    h.run(Intent::ConnectProgress { host_id: ATLAS, steps: vec![step("atlas: reconnected", "done")], prompt: None, secret: false, digits: None });
    assert!(h.s.connect.is_none());
}

#[test]
fn picker_fuzzy_files_precede_exact_ports_unless_url_filter_is_explicit() {
    let mut h = H::new();
    h.cmd("tab new");
    let host_id = h.s.focused_pane().unwrap().host_id;
    let entry = |kind: &str, title: &str| PickerEntry {
        host_id, kind: kind.into(), title: title.into(), uri: title.into(), path: String::new(),
    };
    h.run(Intent::PickerCatalog { entries: vec![entry("url", ":3000"), entry("file", "a3b000.txt")] });
    h.cmd("inspector picker");
    h.run(Intent::PickerQuery { query: "3000".into() });
    assert_eq!(h.s.picker_items()[0].kind, "file");
    h.run(Intent::PickerQuery { query: "url:3000".into() });
    let got: Vec<_> = h.s.picker_items().iter().map(|e| e.title.as_str()).collect();
    assert_eq!(got, [":3000"]);
}
