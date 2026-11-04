//! UX-1 core items: host order/colors/labels (#13), sidebar grouping (#12), session dots +
//! attention (#14), status bar context (#16), palette sections (#17), Changes diff view (#10).
use std::collections::BTreeMap;

use mmux_model::store::*;
use mmux_model::view::{InspectorContentView, Status};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_proto::methods::GitDiffResult;
use mmux_proto::model::{ChangeKind, DiffLine, FileDiff, Hunk, HunkId, LineKind};

// ids deliberately sort opposite to the spec order (prod-box < forge < atlas < mbp)
const PROD: HostId = HostId::from_u128(0x01);
const FORGE: HostId = HostId::from_u128(0x02);
const ATLAS: HostId = HostId::from_u128(0x03);
const MBP: HostId = HostId::from_u128(0x04);

fn state() -> AppState {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1480.0, h: 860.0, cell_w: 7.5, cell_h: 18.75 });
    let hosts = [(MBP, "mbp", true, Some(0), ConnState::Connected), (ATLAS, "atlas", false, Some(18), ConnState::Connected), (FORGE, "forge", false, Some(41), ConnState::Connected), (PROD, "prod-box", false, None, ConnState::Disconnected)];
    for (i, (id, name, local, lat, st)) in hosts.into_iter().enumerate() {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: st, latency_ms: lat, local });
        reduce(&mut s, Intent::HostMeta { host_id: id, connector: (name == "prod-box").then(|| "corp".into()), order: Some(i as u32), address: None });
    }
    s
}

fn sess(s: &mut AppState, host: HostId, name: &str, branch: Option<&str>, status: Status, ws: Option<&str>, cwd: Option<&str>) -> SessionId {
    let id = SessionId::new();
    let info = SessionInfo { host_id: host, id, name: name.into(), branch: branch.map(Into::into), status, workspace: ws.map(Into::into), cwd: cwd.map(Into::into), ..Default::default() };
    reduce(s, Intent::SessionUpdate { session: info });
    id
}

fn add_workspaces(s: &mut AppState) {
    let mut p = s.persisted();
    if let Some(w) = p.workspaces.get_mut("1") {
        w.name = "mmux".into();
    }
    if !p.workspaces.contains_key("1") {
        p.workspaces.insert("1".into(), Workspace { index: "1".into(), name: "mmux".into(), tabs: vec![], active_tab: 0, last_focused: 0, inspector: Default::default() });
    }
    for (i, n) in [("2", "ledger-api"), ("3", "dotfiles")] {
        p.workspaces.insert(i.into(), Workspace { index: i.into(), name: n.into(), tabs: vec![], active_tab: 0, last_focused: 0, inspector: Default::default() });
    }
    reduce(s, Intent::Restore { json: serde_json::to_string(&p).unwrap() });
}

#[test]
fn hosts_follow_spec_order_not_id_order_with_mock_colors_and_labels() {
    let mut s = state();
    // a later reconnect must keep the sidebar metadata
    reduce(&mut s, Intent::HostUpdate { host_id: PROD, name: "prod-box".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    let vm = s.view();
    let names: Vec<&str> = vm.sidebar.hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["mbp", "atlas", "forge", "prod-box"]);
    let labels: Vec<&str> = vm.sidebar.hosts.iter().map(|h| h.label.as_str()).collect();
    assert_eq!(labels, ["local", "18 ms", "41 ms", "corp · signed out"]);
    assert!(vm.sidebar.hosts[3].off);
    // graphite: mbp blue, atlas orange, forge cyan, prod-box violet (V8: none shares a hue with ok/err/warn)
    let cols: Vec<String> = vm.sidebar.hosts.iter().map(|h| serde_json::to_value(h.color).unwrap().as_str().unwrap().to_string()).collect();
    assert_eq!(cols, ["#14abeb", "#b87750", "#73a440", "#cd5ea9"]);
    assert_eq!(serde_json::to_value(vm.host_colors["atlas"]).unwrap(), "#b87750");
}

#[test]
fn hosts_without_meta_put_local_first_then_name_order() {
    let mut s = AppState::new();
    for (id, name, local) in [(PROD, "zeta", false), (FORGE, "alpha", false), (ATLAS, "mid", true)] {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: None, local });
    }
    let names: Vec<String> = s.view().sidebar.hosts.into_iter().map(|h| h.name).collect();
    assert_eq!(names, ["mid", "alpha", "zeta"]);
}

#[test]
fn sidebar_groups_sessions_by_workspace_like_the_mock() {
    let mut s = state();
    add_workspaces(&mut s);
    sess(&mut s, ATLAS, "pty fan-out", Some("feat/fanout"), Status::Running, Some("1"), None);
    sess(&mut s, MBP, "keymap engine", Some("feat/keymap"), Status::Waiting, Some("1"), None);
    sess(&mut s, FORGE, "proto codec", Some("feat/proto"), Status::Done, Some("1"), None);
    sess(&mut s, FORGE, "migrate invoices", Some("chore/invoices-v2"), Status::Running, Some("2"), None);
    sess(&mut s, ATLAS, "main", Some("main"), Status::Idle, Some("2"), None);
    // no explicit workspace: the repo name in its cwd picks `dotfiles`
    sess(&mut s, MBP, "shell", None, Status::Idle, None, Some("/Users/me/src/dotfiles"));
    let vm = s.view();
    let g: Vec<(&str, Vec<&str>)> = vm.sidebar.groups.iter().map(|g| (g.name.as_str(), g.sessions.iter().map(|r| r.name.as_str()).collect())).collect();
    assert_eq!(
        g,
        vec![("mmux", vec!["pty fan-out", "keymap engine", "proto codec"]), ("ledger-api", vec!["migrate invoices", "main"]), ("dotfiles", vec!["shell"])]
    );
    let keys: Vec<Option<&str>> = vm.sidebar.groups.iter().map(|g| g.key.as_deref()).collect();
    assert!(keys.iter().all(|k| k.is_some()), "⌃⌥N chips: {keys:?}");
}

#[test]
fn session_rows_show_pane_machine_dots_and_attention() {
    let mut s = state();
    add_workspaces(&mut s);
    sess(&mut s, ATLAS, "pty fan-out", Some("feat/fanout"), Status::Running, Some("1"), None);
    sess(&mut s, MBP, "keymap engine", Some("feat/keymap"), Status::Waiting, Some("1"), None);
    sess(&mut s, MBP, "shell", None, Status::Idle, Some("3"), Some("~/.config"));
    // panes of `pty fan-out` on atlas and mbp
    for (h, n) in [(ATLAS, 1u128), (MBP, 2)] {
        let p = mmux_model::layout::PaneRef::new(h, PaneId::from_u128(n));
        reduce(&mut s, Intent::PaneUpdate { pane: p, info: PaneInfo { session_name: Some("pty fan-out".into()), ..Default::default() } });
    }
    let vm = s.view();
    let row = |n: &str| vm.sidebar.sessions.iter().find(|r| r.name == n).unwrap().clone();
    let fan = row("pty fan-out");
    assert_eq!(fan.host_dots.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["atlas", "mbp"]);
    assert_eq!(fan.host_dots[0].color, s.host_color(ATLAS));
    assert_eq!((fan.glyph.as_str(), fan.pulse, fan.detail.as_str()), ("●", true, "feat/fanout"));
    let km = row("keymap engine");
    assert_eq!(km.attention.as_deref(), Some("needs input"));
    assert_eq!(km.detail, "needs input · feat/keymap");
    assert_eq!(km.glyph, "◆");
    assert!(km.status_color.is_some());
    assert_eq!(row("shell").detail, "~/.config");
    // explicit attention text wins
    let id = sess(&mut s, FORGE, "review", None, Status::Waiting, Some("1"), None);
    reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: FORGE, id, name: "review".into(), status: Status::Waiting, attention: Some("needs approval".into()), ..Default::default() } });
    let r = s.view().sidebar.sessions.into_iter().find(|r| r.name == "review").unwrap();
    assert_eq!(r.detail, "needs approval");
}

#[test]
fn status_bar_context_has_branch_and_ahead_and_mode_label() {
    let mut s = state();
    let mut fx = reduce(&mut s, Intent::Command { text: "pane new --host atlas".into() });
    let req = fx.drain(..).find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(request) } else { None }).expect("spawn");
    let p = mmux_model::layout::PaneRef::new(ATLAS, PaneId::from_u128(7));
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: p });
    reduce(&mut s, Intent::PaneUpdate { pane: p, info: PaneInfo { branch: Some("feat/fanout".into()), ahead: Some(2), behind: Some(0), ..Default::default() } });
    let st = s.view().status;
    assert_eq!(st.context.as_deref(), Some("atlas · feat/fanout · ↑2"));
    assert_eq!(st.machine.as_ref().map(|m| m.color), Some(s.host_color(ATLAS)));
    assert_eq!(st.ahead, Some(2));
    assert_eq!(st.behind, None);
    assert_eq!(st.mode_label, "main");
    assert_eq!(st.mode, None);
}

#[test]
fn palette_sections_appear_once_for_empty_query_too() {
    let mut s = state();
    for q in ["", "s", "focus", "spl"] {
        reduce(&mut s, Intent::PaletteOpen);
        reduce(&mut s, Intent::PaletteQuery { query: q.into() });
        let p = s.view().palette.unwrap();
        let starts: Vec<String> = p.items.iter().filter(|r| r.section_start).map(|r| r.section.clone()).collect();
        let mut uniq = starts.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(starts.len(), uniq.len(), "query {q:?}: {starts:?}");
        // rows of a section are contiguous
        let mut seen: Vec<&str> = Vec::new();
        for r in &p.items {
            if seen.last() != Some(&r.section.as_str()) {
                assert!(!seen.contains(&r.section.as_str()), "query {q:?}: section {} split", r.section);
                seen.push(&r.section);
            }
        }
        reduce(&mut s, Intent::PaletteClose);
    }
}

fn line(kind: LineKind, no: Option<u32>, t: &str) -> DiffLine {
    DiffLine { kind, old_no: None, new_no: no, text: t.into() }
}

fn hunk(path: &str, header: &str, lines: Vec<DiffLine>) -> Hunk {
    Hunk { id: HunkId::compute(path, header, &lines), header: header.into(), lines, ..Default::default() }
}

#[test]
fn changes_tab_builds_the_diff_view_model() {
    let mut s = state();
    let mut p = s.persisted();
    let uri = "~/src/mmux.worktrees/feat-fanout";
    if !p.workspaces.contains_key("1") {
        p.workspaces.insert("1".into(), Workspace { index: "1".into(), name: "mmux".into(), tabs: vec![], active_tab: 0, last_focused: 0, inspector: Default::default() });
    }
    p.workspaces.get_mut("1").unwrap().inspector = InspectorState {
        active: 0,
        tabs: vec![InspectorTab { resource: Resource { host_id: ATLAS, kind: "diff".into(), uri: uri.into() }, title: "Changes".into(), pinned: false, follow: false, cursor: None }],
        diff_layout: String::new(),
    };
    reduce(&mut s, Intent::Restore { json: serde_json::to_string(&p).unwrap() });
    // loading first
    assert!(matches!(s.view().inspector.content, Some(InspectorContentView::Loading { .. })));
    let f1 = "crates/mmuxd/src/pty/fanout.rs";
    let f2 = "crates/mmuxd/tests/pane.rs";
    let diff = GitDiffResult {
        files: vec![
            FileDiff {
                path: f1.into(),
                status: ChangeKind::Modified,
                hunks: vec![hunk(
                    f1,
                    "@@ -132,13 +132,21 @@ impl Subscriber",
                    vec![line(LineKind::Ctx, Some(134), "    fn push(&mut self, frame: Frame) {"), line(LineKind::Del, None, "        if self.queued > self.cap {"), line(LineKind::Add, Some(135), "        if self.queued + frame.len() > self.cap {\n")],
                )],
                ..Default::default()
            },
            FileDiff { path: f2.into(), status: ChangeKind::Modified, hunks: vec![hunk(f2, "@@ -88,0 +88,3 @@", vec![line(LineKind::Add, Some(88), "a"), line(LineKind::Add, Some(89), "b"), line(LineKind::Add, Some(90), "c")])], ..Default::default() },
        ],
        next_cursor: None,
    };
    let mut stats = BTreeMap::new();
    stats.insert(f1.to_string(), (11u32, 3u32));
    reduce(&mut s, Intent::ResourceLoaded { host_id: ATLAS, kind: "diff".into(), uri: uri.into(), body: ResourceBody::Diff { diff, branch: Some("feat/fanout".into()), staged: false, stats } });
    let vm = s.view();
    let Some(InspectorContentView::Diff(d)) = vm.inspector.content else { panic!("{:?}", vm.inspector.content) };
    assert_eq!(d.header, "atlas · feat/fanout");
    assert_eq!(d.machine.color, s.host_color(ATLAS));
    assert_eq!(d.summary, "2 files · +14 −3");
    assert_eq!((d.files_count, d.added, d.deleted), (2, 14, 3));
    assert_eq!(d.stage_all_id, "insp.diff.stage_all");
    assert_eq!((d.files[0].added, d.files[0].deleted), (11, 3));
    assert_eq!((d.files[1].added, d.files[1].deleted), (3, 0), "counted from lines when no stat");
    let h = &d.files[0].hunks[0];
    assert_eq!(h.header, "@@ -132,13 +132,21 @@ impl Subscriber");
    assert!(h.stage_id.starts_with("insp.diff.stage:") && h.id.starts_with("insp.diff.hunk:"));
    let rows: Vec<(&str, Option<u32>)> = h.lines.iter().map(|l| (l.kind.as_str(), l.no)).collect();
    assert_eq!(rows, [("ctx", Some(134)), ("del", None), ("add", Some(135))]);
    assert!(!h.lines[2].text.ends_with('\n'));
    // tab strip: machine-colored Changes tab
    assert_eq!(vm.inspector.tabs[0].title, "Changes");
    assert_eq!(vm.inspector.tabs[0].color, s.host_color(ATLAS));
    // diff tint tokens exist in every built-in theme
    for t in ["add", "del", "addfg", "delfg"] {
        assert!(s.theme().token(t).is_some(), "{t}");
    }
}

#[test]
fn daemon_session_updates_keep_sidebar_fields_and_explicit_workspace_wins() {
    let mut s = state();
    add_workspaces(&mut s);
    let id = sess(&mut s, ATLAS, "main", Some("main"), Status::Idle, Some("2"), Some("~/src/ledger-api"));
    // a second same-named session without a workspace (another host's default) must not pull it into mmux
    sess(&mut s, FORGE, "main", None, Status::Idle, None, None);
    // the daemon re-reports the session without app-side fields
    reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: ATLAS, id, name: "main".into(), branch: Some("main".into()), ..Default::default() } });
    let x = s.sessions.iter().find(|x| x.id == id).unwrap();
    assert_eq!((x.workspace.as_deref(), x.cwd.as_deref()), (Some("2"), Some("~/src/ledger-api")));
    let vm = s.view();
    let g = vm.sidebar.groups.iter().find(|g| g.name == "ledger-api").unwrap();
    assert_eq!(g.sessions.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["main"]);
}

// ---------------------------------------------------------------- round 2 (C1–C10)

#[test]
fn no_tab_strip_and_status_spans_content_side() {
    let mut s = state();
    let mut fx = reduce(&mut s, Intent::Command { text: "pane new --host atlas".into() });
    let req = fx.drain(..).find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(request) } else { None }).unwrap();
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: mmux_model::layout::PaneRef::new(ATLAS, PaneId::from_u128(1)) });
    let w = &s.view().windows[0];
    assert_eq!((w.tabs_rect.h, w.pane_area.y), (0.0, 0.0));
    assert_eq!(w.sidebar_rect.unwrap().h, 860.0);
    assert_eq!((w.status_rect.x, w.status_rect.w), (232.0, 1480.0 - 232.0));
    let p = &w.panes[0];
    assert_eq!((p.header_rect.h, p.term_rect.x - p.rect.x, p.term_rect.y - p.rect.y), (26.0, 14.0, 32.0));
    let mut fx = reduce(&mut s, Intent::Command { text: "pane new --host forge".into() });
    let req = fx.drain(..).find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(request) } else { None }).unwrap();
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: mmux_model::layout::PaneRef::new(FORGE, PaneId::from_u128(2)) });
    let w = &s.view().windows[0];
    // Workspace › Session › Pane: sessions switch from the sidebar, never a tab strip
    assert_eq!((w.tabs_rect.h, w.pane_area.y), (0.0, 0.0));
    // sidebar on the right: status bar from 0 to the sidebar
    reduce(&mut s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[ui]\nsidebar_position = \"right\"\n".into() });
    let w = &s.view().windows[0];
    assert_eq!((w.status_rect.x, w.status_rect.w), (0.0, 1480.0 - 232.0));
}

#[test]
fn strong_match_rejects_scattered_subsequences() {
    use mmux_model::palette::strong_match;
    assert!(strong_match("spl", "Split right"));
    assert!(strong_match("spl", "forge · mmux · splice-bench"));
    assert!(strong_match("sr", "Split right"));
    assert!(!strong_match("spl", "Focus pane atlas/01JD7"));
    assert!(!strong_match("spl", "Show or hide inspector"));
    assert!(strong_match("", "anything"));
}

fn picker_state() -> AppState {
    let mut s = state();
    let e = |h, k: &str, t: &str, p: &str| PickerEntry { host_id: h, kind: k.into(), uri: t.into(), title: t.into(), path: p.into() };
    reduce(
        &mut s,
        Intent::PickerCatalog { entries: vec![e(FORGE, "page", "design.html", "~/src/mmux/docs"), e(FORGE, "url", "localhost:5173/design", "dev server"), e(ATLAS, "file", "fanout.rs", "~/src"), e(PROD, "log", "design.log", "offline host")] },
    );
    reduce(&mut s, Intent::Command { text: "inspector picker".into() });
    s
}

#[test]
fn picker_filters_by_query_and_machine_and_opens_the_resource() {
    let mut s = picker_state();
    let p = s.view().picker.expect("picker open");
    assert_eq!(p.placeholder, "Open a diff, file, page or log…");
    // offline hosts offer nothing and get no chip
    assert_eq!(p.hosts.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["mbp", "atlas", "forge"]);
    assert_eq!(p.items.len(), 3);
    reduce(&mut s, Intent::PickerQuery { query: "design".into() });
    let p = s.view().picker.unwrap();
    assert_eq!(p.items.iter().map(|i| (i.icon.as_str(), i.title.as_str())).collect::<Vec<_>>(), [("◧", "design.html"), ("⊕", "localhost:5173/design")]);
    assert_eq!(p.hosts.iter().find(|h| h.active).unwrap().name, "forge", "chip follows the selected row");
    reduce(&mut s, Intent::PickerHost { host: Some("atlas".into()) });
    assert!(s.view().picker.unwrap().items.is_empty());
    reduce(&mut s, Intent::PickerHost { host: None });
    reduce(&mut s, Intent::PickerMove { delta: 1 });
    reduce(&mut s, Intent::PickerAccept);
    let vm = s.view();
    assert!(vm.picker.is_none());
    assert_eq!(s.focus, FocusArea::Pane);
    let t = vm.inspector.tabs.iter().find(|t| t.active).unwrap();
    assert_eq!((t.title.as_str(), t.host.as_str(), t.kind.as_str()), ("localhost:5173/design", "forge", "url"));
    // escape closes; focus elsewhere hides it
    reduce(&mut s, Intent::Command { text: "inspector picker".into() });
    reduce(&mut s, Intent::PickerClose);
    assert!(s.view().picker.is_none());
}

#[test]
fn connect_sheet_has_via_line_and_details_and_host_shows_connecting() {
    let mut s = state();
    reduce(&mut s, Intent::HostMeta { host_id: PROD, connector: Some("corp".into()), order: Some(3), address: Some("prod-box-17.internal".into()) });
    let steps = vec![ConnectStep { name: "VPN connected".into(), state: "done".into(), detail: Some("corp-vpn".into()) }];
    reduce(&mut s, Intent::ConnectProgress { host_id: PROD, steps, prompt: Some("Okta verification code".into()), secret: false, digits: None });
    let vm = s.view();
    let c = vm.connect.unwrap();
    assert_eq!(c.via.as_deref(), Some("via corp connector · prod-box-17.internal"));
    assert_eq!(c.steps[0].detail.as_deref(), Some("corp-vpn"));
    assert_eq!(vm.sidebar.hosts[3].label, "connecting…");
    reduce(&mut s, Intent::ConnectCancel);
    assert_eq!(s.view().sidebar.hosts[3].label, "corp · signed out");
}

#[test]
fn driving_line_says_what_the_agent_is_doing() {
    let mut s = state();
    let mut p = s.persisted();
    p.workspaces.entry("1".into()).or_insert_with(|| Workspace { index: "1".into(), name: "mmux".into(), tabs: vec![], active_tab: 0, last_focused: 0, inspector: Default::default() }).inspector = InspectorState {
        active: 0,
        tabs: vec![InspectorTab { resource: Resource { host_id: FORGE, kind: "page".into(), uri: "~/src/mmux/docs/design.html".into() }, title: "design.html".into(), pinned: false, follow: false, cursor: None }],
        ..Default::default()
    };
    reduce(&mut s, Intent::Restore { json: serde_json::to_string(&p).unwrap() });
    let what = s.describe_element("insp.tab:doc");
    assert_eq!(what.as_deref(), Some("opening design.html from forge"));
    reduce(&mut s, Intent::AgentDriving { agent: "claude".into(), pointer: Some((1.0, 2.0)), click: true });
    reduce(&mut s, Intent::AgentDoing { text: what });
    assert_eq!(s.view().status.driving.as_deref(), Some("claude is driving · opening design.html from forge esc to stop"));
    // pointer moves keep the text
    reduce(&mut s, Intent::AgentDriving { agent: "claude".into(), pointer: Some((3.0, 4.0)), click: false });
    assert!(s.view().status.driving.unwrap().contains("design.html"));
    reduce(&mut s, Intent::AgentDoing { text: None });
    assert_eq!(s.view().status.driving.as_deref(), Some("claude is driving · esc to stop"));
}

#[test]
fn resize_mode_hints_are_the_mock_short_set() {
    let mut s = state();
    // (m9: `mode resize` with no pane is refused; the hints are what this test is about)
    s.engine.set_mode("resize");
    let st = s.view().status;
    let h: Vec<(String, String)> = st.hints.into_iter().map(|k| (k.key, k.title)).collect();
    assert_eq!(h, [("h j k l", "resize"), ("=", "balance"), ("esc", "done")].map(|(a, b)| (a.to_string(), b.to_string())));
    assert_eq!(st.mode.as_deref(), Some("resize"));
}

#[test]
fn nvim_state_tracks_current_buffer_and_its_diagnostics() {
    use mmux_model::store::NvimState;
    use mmux_model::view::DiagBadge;
    let mut n = NvimState::default();
    n.on_buffer("enter", 1, Some("/a/b/fanout.rs".into()), false);
    assert_eq!(n.file_name(), Some("fanout.rs"));
    n.on_diagnostics(1, DiagBadge { error: 2, ..Default::default() });
    n.on_diagnostics(5, DiagBadge { error: 9, ..Default::default() });
    assert_eq!(n.diagnostics.error, 2);
    n.on_cursor(1, None, 140, 9);
    assert_eq!((n.cursor, n.diagnostics.error), (Some((140, 9)), 2));
    n.on_buffer("delete", 7, None, false);
    assert_eq!(n.file_name(), Some("fanout.rs"));
    n.on_buffer("enter", 2, Some("/x/router.rs".into()), true);
    assert_eq!((n.file_name(), n.diagnostics.error, n.modified), (Some("router.rs"), 0, true));
    n.on_buffer("delete", 2, None, false);
    assert_eq!(n, NvimState::default());
}

#[test]
fn resize_mode_is_refused_with_no_panes() {
    let mut s = state();
    reduce(&mut s, Intent::Command { text: "mode resize".into() });
    assert_eq!(s.engine.mode, "main");
    assert!(s.toasts.iter().any(|t| t.text == "no panes to resize"));
}

/// R-PORTFWD: url tabs show the remote origin (`localhost:5173`), not a scheme or the
/// Mac's forwarded loopback port.
#[test]
fn url_display_is_the_remote_origin() {
    use mmux_model::store::display_uri;
    assert_eq!(display_uri("url", "http://localhost:5173/"), "localhost:5173");
    assert_eq!(display_uri("url", "http://127.0.0.1:5173/"), "localhost:5173");
    assert_eq!(display_uri("url", "http://0.0.0.0:3000/app?x=1"), "localhost:3000/app?x=1");
    assert_eq!(display_uri("url", "http://[::1]:4000"), "localhost:4000");
    assert_eq!(display_uri("url", "https://example.com/docs"), "example.com/docs");
    assert_eq!(display_uri("page", "/home/dev/out/report.html"), "/home/dev/out/report.html");
}
