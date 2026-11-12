//! Store/reducer flows: intents → state + effects → view model / StateDiff.
use mmux_model::command::parse;
use mmux_model::keys::*;
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_model::view::{diff, Status};
use mmux_model::KeyResult;
use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_proto::model::PaneKind;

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
    fn cmd(&mut self, c: &str) -> Vec<Effect> {
        let mut fx = reduce(&mut self.s, Intent::Command { text: c.into() });
        let more = self.complete_spawns(&fx);
        fx.extend(more);
        fx
    }
    /// Answer SpawnPane effects like the daemon would.
    fn complete_spawns(&mut self, fx: &[Effect]) -> Vec<Effect> {
        let mut out = Vec::new();
        for e in fx {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                self.next_pane += 1;
                let p = pane(*host_id, self.next_pane);
                let more = reduce(&mut self.s, Intent::PaneSpawned { request: *request, pane: p });
                let deeper = self.complete_spawns(&more);
                out.extend(more);
                out.extend(deeper);
            }
        }
        out
    }
    fn focused(&self) -> PaneRef {
        self.s.focused_pane().unwrap()
    }
    fn key(&mut self, spec: &str) -> (KeyResult, Vec<Effect>) {
        let s = parse_key_spec(spec, Notation::Both).unwrap();
        let SeqItem::Chord(c) = s.seq[0] else { panic!() };
        self.s.now_ms += 10;
        let now = self.s.now_ms;
        self.s.key_event(&KeyEvent::from_chord(c), now)
    }
}

#[test]
fn first_pane_new_tab_then_splits_across_hosts() {
    let mut h = H::new();
    let fx = h.cmd("tab new");
    let spawn = fx.iter().find(|e| matches!(e, Effect::SpawnPane { .. })).unwrap();
    // local host is the default target
    assert!(matches!(spawn, Effect::SpawnPane { host_id, cols, rows, .. } if *host_id == MBP && *cols > 0 && *rows > 0));
    let a = h.focused();
    h.cmd("split right --host atlas");
    let b = h.focused();
    assert_eq!(b.host_id, ATLAS);
    h.cmd("split down --host forge");
    let c = h.focused();
    assert_eq!(c.host_id, FORGE);
    let t = h.s.tab().unwrap();
    assert_eq!(t.layout.leaves(), vec![a, b, c]);
    // a tab can mix hosts; each pane got a Resize
    let v = h.s.view();
    assert_eq!(v.windows[0].panes.len(), 3);
    let hosts: Vec<_> = v.windows[0].panes.iter().map(|p| p.header.machine.clone()).collect();
    assert_eq!(hosts, vec!["mbp", "atlas", "forge"]);
}

#[test]
fn resize_effects_follow_layout() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    let fx = h.cmd("split right");
    let b = h.focused();
    let rs: Vec<_> = fx.iter().filter_map(|e| if let Effect::Resize { pane, cols, rows } = e { Some((*pane, *cols, *rows)) } else { None }).collect();
    // both panes resized to half width; rows = grid rows - header line
    assert!(rs.iter().any(|r| r.0 == a), "{rs:?}");
    let grid = h.s.grid();
    // PTY size = the padded terminal area of each pane (UX-1 C3), as drawn in the view
    let vm = h.s.view();
    for pv in &vm.windows[0].panes {
        assert_eq!(h.s.sizes[&pv.pane], (pv.cols, pv.rows));
        assert_eq!(pv.cols as f64, ((pv.rect.w - 28.0) / 8.0).floor());
        assert_eq!(pv.rows as f64, ((pv.rect.h - 26.0 - 6.0) / 17.0).floor());
    }
    let total: u16 = h.s.sizes.values().map(|s| s.0).sum();
    assert!((total as i32) < grid.w);
    assert!((h.s.sizes[&b].1 as i32) < grid.h - 1);
    // a no-op command sends no Resize
    let fx = h.cmd("focus left");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Resize { .. })));
    // zoom resizes the zoomed pane to the full grid
    let fx = h.cmd("zoom");
    let full = h.s.view().windows[0].panes[0].cols;
    assert!(full as i32 > grid.w / 2 + 40);
    assert!(fx.iter().any(|e| matches!(e, Effect::Resize { pane, cols, .. } if *pane == a && *cols == full)), "{fx:?}");
    // viewport change resizes
    let fx = reduce(&mut h.s, Intent::Viewport { window: 1, w: 1000.0, h: 700.0, cell_w: 8.0, cell_h: 17.0 });
    assert!(fx.iter().any(|e| matches!(e, Effect::Resize { .. })));
}

#[test]
fn directional_focus_and_mru_through_commands() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    h.cmd("split right");
    let b = h.focused();
    h.cmd("split down");
    let c = h.focused();
    h.cmd("focus left");
    assert_eq!(h.focused(), a);
    // MRU: coming back right lands on c (most recent), not b
    h.cmd("focus right");
    assert_eq!(h.focused(), c);
    h.cmd("focus up");
    assert_eq!(h.focused(), b);
    h.cmd("focus last");
    assert_eq!(h.focused(), c);
    h.cmd("focus next");
    assert_eq!(h.focused(), a);
    h.cmd("focus prev");
    assert_eq!(h.focused(), c);
    let fx = h.cmd("focus up");
    assert!(fx.contains(&Effect::PaneFocused { pane: b }));
}

#[test]
fn layout_commands_via_store() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    h.cmd("split right");
    let w0: Vec<i32> = h.s.tab_rects(0).iter().map(|x| x.1.w).collect();
    h.cmd("resize smart +10");
    let w1: Vec<i32> = h.s.tab_rects(0).iter().map(|x| x.1.w).collect();
    assert_eq!(w1[2], w0[2] + 10);
    h.cmd("balance-sizes");
    let w2: Vec<i32> = h.s.tab_rects(0).iter().map(|x| x.1.w).collect();
    assert!(w2.iter().max().unwrap() - w2.iter().min().unwrap() <= 1);
    h.cmd("layout tiles horizontal vertical"); // first arg that differs: vertical
    let r = h.s.tab_rects(0);
    assert!(r.iter().all(|x| x.1.x == r[0].1.x));
    h.cmd("flatten-tab");
    let r = h.s.tab_rects(0);
    assert!(r.iter().all(|x| x.1.y == r[0].1.y));
    let f = h.focused();
    h.cmd("move left");
    assert_eq!(h.s.tab().unwrap().layout.leaves()[1], f);
    h.cmd("swap left");
    assert_eq!(h.s.tab().unwrap().layout.leaves()[0], f);
    h.cmd("join-with right");
    assert_eq!(h.s.tab().unwrap().layout.leaves().len(), 3);
}

#[test]
fn close_and_exit() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    h.cmd("split right");
    let b = h.focused();
    let fx = h.cmd("pane close");
    assert!(fx.contains(&Effect::ClosePane { pane: b }));
    assert_eq!(h.focused(), a);
    reduce(&mut h.s, Intent::PaneExited { pane: a });
    assert!(h.s.view().windows[0].panes[0].exited);
    reduce(&mut h.s, Intent::PaneClosed { pane: a });
    assert!(h.s.tab().is_none());
}

#[test]
fn workspaces_and_back_and_forth() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("workspace 3");
    assert_eq!(h.s.ws_index(), "3");
    h.cmd("tab new");
    h.cmd("workspace-back-and-forth");
    assert_eq!(h.s.ws_index(), "1");
    h.cmd("workspace 10"); // position 10 → a
    assert_eq!(h.s.ws_index(), "a");
    h.cmd("workspace 1");
    let p = h.focused();
    h.cmd("move-pane-to-workspace 3");
    assert!(h.s.tab().is_none());
    assert!(h.s.workspaces["3"].tabs[0].layout.contains(p));
    let v = h.s.view();
    let idx: Vec<_> = v.sidebar.workspaces.iter().map(|w| w.index.clone()).collect();
    assert_eq!(idx, vec!["1", "3"]);
    // unknown workspace → toast, no panic
    h.cmd("workspace 99");
    assert!(h.s.toasts.last().unwrap().text.contains("no workspace"));
}

#[test]
fn tabs() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("tab new");
    h.cmd("tab new");
    assert_eq!(h.s.workspace().unwrap().active_tab, 2);
    h.cmd("tab next");
    assert_eq!(h.s.workspace().unwrap().active_tab, 0);
    h.cmd("tab prev");
    assert_eq!(h.s.workspace().unwrap().active_tab, 2);
    h.cmd("tab 2");
    assert_eq!(h.s.workspace().unwrap().active_tab, 1);
    h.cmd("tab rename build");
    assert_eq!(h.s.tab().unwrap().name, "build");
    // M10: the palette asks for the name; ⏎ runs `tab rename <text>`
    h.cmd("tab rename");
    assert!(h.s.palette.open && h.s.palette.prompt.is_some());
    reduce(&mut h.s, Intent::PaletteQuery { query: "logs".into() });
    reduce(&mut h.s, Intent::PaletteAccept);
    assert_eq!(h.s.tab().unwrap().name, "logs");
    assert!(!h.s.palette.open);
    let fx = h.cmd("tab close");
    assert_eq!(fx.iter().filter(|e| matches!(e, Effect::ClosePane { .. })).count(), 1);
    assert_eq!(h.s.workspace().unwrap().tabs.len(), 2);
}

#[test]
fn configured_prefix_deadline_runs_after_hints_appear() {
    let mut h = H::new();
    reduce(&mut h.s, Intent::ConfigLoaded {
        file: "config.toml".into(),
        text: "[keys]\nprefix_timeout_ms = 1500\n".into(),
    });
    h.cmd("tab new");
    h.key("ctrl+s");
    let t0 = h.s.now_ms;
    let fx = reduce(&mut h.s, Intent::Tick { now_ms: t0 + 400 });
    assert!(fx.contains(&Effect::ScheduleTick { at_ms: t0 + 1500 }));
    assert!(h.s.view().which_key.is_some());
    reduce(&mut h.s, Intent::Tick { now_ms: t0 + 1500 });
    assert!(h.s.view().which_key.is_none());
    assert!(h.s.view().status.pending.is_none());
}

#[test]
fn keys_drive_the_store() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    let (r, _) = h.key("ctrl+s");
    assert_eq!(r, KeyResult::Pending);
    // status bar shows pending prefix and next keys
    let v = h.s.view();
    assert_eq!(v.status.pending.as_deref(), Some("⌃S"));
    // UX-1 C8: the mock's short set right after the prefix
    let hs: Vec<(String, String)> = v.status.hints.iter().map(|k| (k.key.clone(), k.title.clone())).collect();
    assert_eq!(hs[0], ("h j k l".to_string(), "focus".to_string()), "{hs:?}");
    assert!(v.which_key.is_none());
    let t0 = h.s.now_ms;
    let fx = reduce(&mut h.s, Intent::Tick { now_ms: t0 + 400 });
    assert!(!fx.iter().any(|e| matches!(e, Effect::ScheduleTick { .. })));
    let wk = h.s.view().which_key.expect("which-key after 400ms");
    assert!(wk.groups.iter().any(|g| g.title == "Focus"));
    reduce(&mut h.s, Intent::Tick { now_ms: t0 + 60_000 });
    assert!(h.s.view().which_key.is_some());
    let (r, fx) = h.key("backslash");
    assert!(matches!(r, KeyResult::Consumed { .. }));
    h.complete_spawns(&fx);
    assert_ne!(h.focused(), a);
    // ⌃S ⌃S passes the prefix to the pane
    h.key("ctrl+s");
    assert_eq!(h.key("ctrl+s").0, KeyResult::Passthrough);
    // send-prefix writes ^S
    let fx = h.cmd("send-prefix");
    assert!(fx.contains(&Effect::SendInput { pane: h.focused(), bytes: vec![0x13] }));
}

#[test]
fn resize_mode_status_bar() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    h.key("ctrl+s");
    h.key("r");
    let v = h.s.view();
    assert_eq!(v.status.mode.as_deref(), Some("resize"));
    assert_eq!(v.mode, "resize");
    // short mock set: `h j k l resize · = balance · esc done`
    assert!(v.status.hints.iter().any(|k| k.key == "h j k l" && k.title == "resize"));
    let w0 = h.s.tab_rects(0)[1].1.w;
    h.key("h");
    assert_eq!(h.s.tab_rects(0)[1].1.w, w0 + 2);
    h.key("esc");
    assert!(h.s.view().status.mode.is_none());
}

#[test]
fn nested_mux_status_and_passthrough() {
    let mut h = H::new();
    h.cmd("tab new");
    let p = h.focused();
    reduce(&mut h.s, Intent::PaneUpdate { pane: p, info: PaneInfo { program: Some("tmux".into()), ..Default::default() } });
    assert_eq!(h.s.view().status.keys_to.as_deref(), Some("keys → tmux"));
    assert_eq!(h.key("ctrl+s").0, KeyResult::Passthrough);
    assert!(matches!(h.key("cmd+k").0, KeyResult::Consumed { .. }));
    // pane mark herdr: manual detection across ssh
    reduce(&mut h.s, Intent::PaneUpdate { pane: p, info: PaneInfo { program: Some("ssh".into()), ..Default::default() } });
    assert!(h.s.view().status.keys_to.is_none());
    h.cmd("palette");
    reduce(&mut h.s, Intent::PaletteClose);
    h.cmd("pane mark herdr");
    assert_eq!(h.s.view().status.keys_to.as_deref(), Some("keys → herdr"));
}

#[test]
fn palette_bindings_lookup_and_recents() {
    let mut h = H::new();
    h.cmd("tab new");
    reduce(&mut h.s, Intent::PaletteOpen);
    assert_eq!(h.s.focus, FocusArea::Palette);
    reduce(&mut h.s, Intent::PaletteQuery { query: "split right".into() });
    let top = &h.s.palette.items[0];
    assert_eq!(top.c.search, "split right");
    assert_eq!(top.c.subtitle, "on mbp"); // UX-1 C7: human subtitle
    assert_eq!(top.c.binding.as_deref(), Some("⌃S \\"));
    // chained binding through a mode
    reduce(&mut h.s, Intent::PaletteQuery { query: "resize left 2".into() });
    assert_eq!(h.s.palette.items[0].c.binding.as_deref(), Some("⌃S r then h"));
    // key-sequence lookup
    reduce(&mut h.s, Intent::PaletteQuery { query: "⌃S h".into() });
    assert_eq!(h.s.palette.items[0].c.title, "⌃S h → Focus left");
    // recents/frequency float to the top with an empty query
    reduce(&mut h.s, Intent::PaletteQuery { query: "balance".into() });
    reduce(&mut h.s, Intent::PaletteAccept);
    assert!(!h.s.palette.open);
    reduce(&mut h.s, Intent::PaletteOpen);
    assert_eq!(h.s.palette.items[0].c.search, "balance-sizes");
    // panes appear and focus on accept
    reduce(&mut h.s, Intent::PaletteQuery { query: "mbp".into() });
    let i = h.s.palette.items.iter().position(|x| x.c.kind == mmux_model::palette::ItemKind::Pane).unwrap();
    reduce(&mut h.s, Intent::PaletteMove { delta: i as i32 });
    reduce(&mut h.s, Intent::PaletteAccept);
    assert_eq!(h.s.focus, FocusArea::Pane);
    let v = h.s.view();
    assert!(v.palette.is_none());
}

#[test]
fn repeat_via_store() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    h.cmd("split right");
    let f0 = h.focused();
    h.cmd("focus left");
    let f1 = h.focused();
    assert_ne!(f0, f1);
    h.key("ctrl+s");
    h.key("period");
    let f2 = h.focused();
    assert_ne!(f2, f1);
    assert_eq!(h.s.tab().unwrap().layout.leaves()[0], f2);
}

#[test]
fn inspector_follow_focus_and_pinning() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info: PaneInfo { worktree: Some("/src/app".into()), branch: Some("main".into()), cwd: "/Users/me/src/app".into(), ..Default::default() } });
    h.cmd("split right --host atlas");
    let b = h.focused();
    let fx = reduce(&mut h.s, Intent::PaneUpdate { pane: b, info: PaneInfo { worktree: Some("/srv/api".into()), ..Default::default() } });
    assert!(fx.iter().any(|e| matches!(e, Effect::OpenResource { host_id, kind, uri } if *host_id == ATLAS && kind == "diff" && uri == "/srv/api")));
    let v = h.s.view();
    assert_eq!(v.inspector.tabs.len(), 1);
    assert_eq!(v.inspector.tabs[0].id, "insp.tab:diff");
    assert_eq!(v.inspector.tabs[0].host, "atlas");
    assert!(v.inspector.tabs[0].follow);
    // focusing a follows (close old, open new)
    let fx = h.cmd("focus left");
    assert!(fx.iter().any(|e| matches!(e, Effect::CloseResource { uri, .. } if uri == "/srv/api")));
    assert!(fx.iter().any(|e| matches!(e, Effect::OpenResource { uri, .. } if uri == "/src/app")));
    // pin: stops following
    h.cmd("inspector pin");
    let fx = h.cmd("focus right");
    assert!(!fx.iter().any(|e| matches!(e, Effect::OpenResource { .. })));
    assert_eq!(h.s.view().inspector.tabs[0].uri, "/src/app");
    // open a page from forge; ids: insp.tab:doc
    h.cmd("inspector open page forge:~/src/mmux/docs/design.html");
    let v = h.s.view();
    assert_eq!(v.inspector.tabs[1].id, "insp.tab:doc");
    assert_eq!(v.inspector.tabs[1].title, "design.html");
    assert!(v.inspector.tabs[1].active);
    h.cmd("inspector prev");
    assert!(h.s.view().inspector.tabs[0].active);
    // toggle collapses it to a rail (still shown: it has tabs)
    h.cmd("inspector toggle");
    assert!(h.s.view().inspector.visible && h.s.view().inspector.collapsed);
    h.cmd("inspector toggle");
    let fx = h.cmd("inspector close");
    assert!(fx.iter().any(|e| matches!(e, Effect::CloseResource { .. })));
    // inspector tabs are per workspace
    h.cmd("workspace 2");
    assert!(h.s.view().inspector.tabs.is_empty());
}

#[test]
fn sidebar_rows_status_glyphs_and_host_dots() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    reduce(&mut h.s, Intent::SessionUpdate { session: SessionInfo { host_id: ATLAS, id: SessionId::from_u128(1), name: "api".into(), branch: Some("fix-auth".into()), status: Status::Running, ..Default::default() } });
    reduce(&mut h.s, Intent::SessionUpdate { session: SessionInfo { host_id: FORGE, id: SessionId::from_u128(2), name: "api".into(), branch: None, status: Status::Waiting, ..Default::default() } });
    reduce(&mut h.s, Intent::SessionUpdate { session: SessionInfo { host_id: MBP, id: SessionId::from_u128(3), name: "notes".into(), branch: None, status: Status::Done, ..Default::default() } });
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info: PaneInfo { session_name: Some("notes".into()), ..Default::default() } });
    let v = h.s.view();
    let api = v.sidebar.sessions.iter().find(|r| r.name == "api").unwrap();
    assert_eq!(api.glyph, "◆"); // waiting wins
    assert_eq!(api.status_color, v.theme.token("warn"));
    assert_eq!(api.branch.as_deref(), Some("fix-auth"));
    let dots: Vec<_> = api.host_dots.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(dots, vec!["atlas", "forge"]);
    assert_eq!(api.host_dots[0].color, v.host_colors["atlas"]);
    let notes = v.sidebar.sessions.iter().find(|r| r.name == "notes").unwrap();
    assert_eq!(notes.glyph, "✓");
    assert!(notes.active);
    assert_eq!(v.sidebar.hosts.len(), 3);
    assert_eq!(v.sidebar.hosts[0].latency.as_deref(), Some("12 ms"));
    assert_eq!(Status::Running.glyph(), "●");
    assert_eq!(Status::Idle.glyph(), "○");
}

#[test]
fn machine_color_is_the_focus_cue() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right --host atlas");
    let v = h.s.view();
    let colors = h.s.host_colors();
    let p = &v.windows[0].panes;
    assert_eq!(p[1].focus_line, Some(colors[&ATLAS]));
    assert!(p[0].focus_line.is_none() && p[0].dimmed);
    assert!(!p[1].dimmed);
    assert_eq!(v.status.machine.as_ref().unwrap().name, "atlas");
    assert_eq!(v.status.machine.as_ref().unwrap().color, colors[&ATLAS]);
    // [hosts.atlas] color overrides
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[hosts.atlas]\ncolor = \"#123456\"\n".into() });
    assert_eq!(h.s.view().host_colors["atlas"].to_string(), "#123456");
    // distinct machine colours for the 3 hosts
    let c = h.s.host_colors();
    assert_ne!(c[&MBP], c[&FORGE]);
}

#[test]
fn config_reload_keeps_last_good() {
    let mut h = H::new();
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[keys]\nprefix = \"ctrl+b\"\n[theme]\nname = \"dracula\"\n".into() });
    assert_eq!(h.s.keymap().prefix, Chord::new(Mods::CTRL, Key::Char('b')));
    assert_eq!(h.s.theme().name, "dracula");
    let g = h.s.active.generation;
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[keys]\nprefix = \"ctrl+bogus\"\n".into() });
    assert_eq!(h.s.active.generation, g); // rejected
    assert_eq!(h.s.keymap().prefix, Chord::new(Mods::CTRL, Key::Char('b')));
    // m12: readable — message first, file name and line, no temp path
    let t = h.s.toasts.last().unwrap().text.clone();
    assert!(t.contains("Kept the last good config") && t.contains("c.toml:2"), "{t}");
    assert_eq!(h.s.toasts.iter().filter(|t| t.key.as_deref() == Some("config")).count(), 1);
    assert!(h.s.config_diagnostics.iter().any(|d| d.is_error() && d.loc.line == 2));
    // syntax error too
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[keys\n".into() });
    assert_eq!(h.s.active.generation, g);
    // missing theme file → rejected
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[theme]\nname = \"mine\"\n".into() });
    assert_eq!(h.s.active.generation, g);
    // provide it, then it applies
    let mut src = std::collections::BTreeMap::new();
    src.insert("mine".to_string(), "name = \"mine\"\ninherits = \"paper\"\n".to_string());
    reduce(&mut h.s, Intent::ThemeSources { sources: src });
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[theme]\nname = \"mine\"\n".into() });
    assert_eq!(h.s.active.generation, g + 1);
    assert_eq!(h.s.theme().name, "mine");
    // M14: the valid config cleared the stale "config has errors" toast
    assert!(h.s.toasts.iter().all(|t| t.key.as_deref() != Some("config")), "{:?}", h.s.toasts);
}

#[test]
fn auto_light_dark() {
    let mut h = H::new();
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[theme]\nauto = { light = \"paper\", dark = \"nightfall\" }\n".into() });
    assert_eq!(h.s.theme().name, "nightfall");
    reduce(&mut h.s, Intent::Appearance { appearance: mmux_model::theme::Appearance::Light });
    assert_eq!(h.s.theme().name, "paper");
}

#[test]
fn hooks_run() {
    let mut h = H::new();
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[hooks]\nafter-startup = [\"workspace 4\"]\non-focus-changed = [\"say focus moved\"]\n".into() });
    reduce(&mut h.s, Intent::Startup);
    assert_eq!(h.s.ws_index(), "4");
    h.cmd("tab new");
    h.cmd("split right");
    h.s.say = None;
    h.cmd("focus left");
    assert_eq!(h.s.view().status.say.as_deref(), Some("focus moved"));
}

#[test]
fn notify_delivery() {
    let mut h = H::new();
    h.cmd("notify hi");
    assert_eq!(h.s.toasts.last().unwrap().text, "hi");
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[ui]\ntoast = \"system\"\n".into() });
    let fx = h.cmd("notify there");
    assert!(fx.contains(&Effect::Notify { text: "there".into() }));
    let id = h.s.toasts[0].id;
    reduce(&mut h.s, Intent::ToastDismiss { id });
    assert!(h.s.toasts.iter().all(|t| t.id != id));
}

#[test]
fn agent_driving_and_take_back() {
    let mut h = H::new();
    h.cmd("tab new");
    reduce(&mut h.s, Intent::AgentDriving { agent: "claude".into(), pointer: Some((10.0, 20.0)), click: true });
    let v = h.s.view();
    assert_eq!(v.status.driving.as_deref(), Some("claude is driving · esc to stop"));
    assert_eq!(v.driving.as_ref().unwrap().pointer, Some((10.0, 20.0)));
    let (r, fx) = h.key("esc");
    assert_eq!(r, KeyResult::Consumed { commands: vec![] });
    assert!(fx.contains(&Effect::StopAgent));
    assert!(h.s.view().driving.is_none());
    reduce(&mut h.s, Intent::AgentDriving { agent: "claude".into(), pointer: None, click: false });
    let fx = reduce(&mut h.s, Intent::UserInput);
    assert!(fx.contains(&Effect::StopAgent));
}

#[test]
fn connect_sheet() {
    let mut h = H::new();
    let steps = vec![
        ConnectStep { name: "VPN".into(), state: "done".into(), detail: None },
        ConnectStep { name: "kinit".into(), state: "done".into(), detail: None },
        ConnectStep { name: "Okta".into(), state: "active".into(), detail: None },
    ];
    reduce(&mut h.s, Intent::ConnectProgress { host_id: FORGE, steps, prompt: Some("Okta code".into()), secret: true, digits: None });
    let v = h.s.view();
    let c = v.connect.as_ref().unwrap();
    assert_eq!(c.id, "sheet.connect");
    assert_eq!(c.host, "forge");
    assert_eq!(c.prompt.as_deref(), Some("Okta code"));
    assert_eq!(v.focus, "sheet");
    let fx = reduce(&mut h.s, Intent::ConnectSubmit { text: "123456".into() });
    assert!(fx.contains(&Effect::ConnectAnswer { host_id: FORGE, text: "123456".into(), remember: false }));
    reduce(&mut h.s, Intent::ConnectDone { host_id: FORGE });
    assert!(h.s.view().connect.is_none());
}

#[test]
fn drag_split_intent() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right");
    let v = h.s.view();
    let hd = &v.windows[0].handles[0];
    let target_x = v.windows[0].pane_area.x + 30.0 * 8.0;
    reduce(&mut h.s, Intent::DragSplit { window: 1, path: hd.path.clone(), boundary: hd.boundary, x: target_x, y: 100.0 });
    assert_eq!(h.s.tab_rects(0)[0].1.w, 30);
}

#[test]
fn persistence_roundtrip_and_effect() {
    let mut h = H::new();
    let fx = h.cmd("tab new");
    assert!(fx.iter().any(|e| matches!(e, Effect::Persist { .. })) || h.s.persist_json().contains("tabs"));
    h.cmd("split right --host atlas");
    h.cmd("tab rename work");
    let json = h.s.persist_json();
    let mut s2 = AppState::new();
    reduce(&mut s2, Intent::Restore { json: json.clone() });
    assert_eq!(s2.workspaces, h.s.workspaces);
    assert_eq!(s2.persist_json(), json);
    // focus-only changes still persist (focused pane is saved), viewport changes too
    let fx = h.cmd("focus left");
    assert!(fx.iter().any(|e| matches!(e, Effect::Persist { .. })));
    // a no-op doesn't
    let fx = h.cmd("focus left");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Persist { .. })));
    reduce(&mut s2, Intent::Restore { json: "{garbage".into() });
    assert!(s2.toasts.last().unwrap().text.contains("couldn't restore"));
}

#[test]
fn state_diff_sections() {
    let mut h = H::new();
    h.cmd("tab new");
    // the inspector takes room only with a tab open
    h.cmd("inspector open page forge:~/src/mmux/docs/design.html");
    let v0 = h.s.view();
    let d0 = diff(None, &v0, 1);
    assert!(d0.full && d0.changed.contains_key("windows") && d0.changed.contains_key("theme"));
    h.cmd("inspector toggle");
    let v1 = h.s.view();
    let d1 = diff(Some(&v0), &v1, 2);
    assert!(!d1.full);
    assert!(d1.changed.contains_key("inspector"));
    assert!(d1.changed.contains_key("windows")); // pane area grew (inspector collapsed to a rail)
    assert!(!d1.changed.contains_key("theme"));
    assert!(!d1.changed.contains_key("sidebar"));
    assert!(diff(Some(&v1), &h.s.view(), 3).is_empty());
}

#[test]
fn wait_expressions_over_state() {
    let mut h = H::new();
    h.cmd("tab new");
    h.cmd("split right --host atlas");
    assert!(eval_wait(&h.s, "focus.pane.host == 'atlas'", None).unwrap());
    assert!(eval_wait(&h.s, "host('forge').state == 'connected' && tab.panes == 2", None).unwrap());
    assert!(!eval_wait(&h.s, "palette.open", None).unwrap());
    // pane text / idle come from the I/O layer's context
    let mut ext = mmux_model::expr::MapContext::default();
    ext.set("idle", true);
    assert!(eval_wait(&h.s, "idle", Some(&ext)).unwrap());
    assert!(eval_wait(&h.s, "nonsense ==", None).is_err());
}

#[test]
fn errors_become_toasts_not_panics() {
    let mut h = H::new();
    for c in ["focus left", "zoom", "pane close", "resize smart +5", "swap left", "tab next", "inspector next", "git stage hunk", "send-keys x", "repeat", "focus pane nope/01"] {
        h.cmd(c);
    }
    h.cmd("split right --host nowhere");
    assert!(h.s.toasts.iter().any(|t| t.text.contains("unknown host")));
    h.cmd("this is not a command");
    assert!(h.s.toasts.iter().any(|t| t.text.contains("unknown command")));
    let _ = parse("zoom");
    let _ = PaneKind::Shell;
}

#[test]
fn sidebar_hosts_follow_config_order_and_colors_by_slot() {
    let mut h = H::new();
    // config lists forge before atlas; the unconfigured local mbp stays first
    reduce(&mut h.s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[hosts.forge]\n[hosts.atlas]\n[hosts.prod-box]\nconnector = \"corp\"\n".into() });
    let prod = HostId::from_u128(0x99);
    reduce(&mut h.s, Intent::HostUpdate { host_id: prod, name: "prod-box".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    let vm = h.s.view();
    let names: Vec<&str> = vm.sidebar.hosts.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["mbp", "forge", "atlas", "prod-box"]);
    let labels: Vec<&str> = vm.sidebar.hosts.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["local", "12 ms", "12 ms", "corp · signed out"]);
    assert!(vm.sidebar.hosts[3].off && !vm.sidebar.hosts[0].off);
    // palette slots follow the same order
    let m = &h.s.theme().machine;
    let col: Vec<_> = vm.sidebar.hosts.iter().map(|r| r.color).collect();
    assert_eq!(col, vec![m[0], m[1], m[2], m[3]]);
}

#[test]
fn palette_sections_are_grouped_once_with_chips() {
    let mut h = H::new();
    h.cmd("split right");
    reduce(&mut h.s, Intent::PaletteOpen);
    reduce(&mut h.s, Intent::PaletteQuery { query: "spl".into() });
    let vm = h.s.view();
    let p = vm.palette.unwrap();
    let starts: Vec<&str> = p.items.iter().filter(|r| r.section_start).map(|r| r.section.as_str()).collect();
    let mut dedup = starts.clone();
    dedup.dedup();
    assert_eq!(starts, dedup, "each section once");
    assert_eq!(starts.iter().filter(|s| **s == "Commands").count(), 1);
    let split = p.items.iter().find(|r| r.item.c.title.starts_with("Split right")).expect("split right");
    assert_eq!(split.key_chips.first().map(|s| s.as_str()), Some("⌃S"));
    assert_eq!(split.matches, vec![0, 1, 2]);
}

#[test]
fn a6_pane_state_overlays() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    let pv = |h: &H| h.s.view().windows[0].panes.iter().find(|p| p.pane == a).cloned().unwrap();
    assert_eq!((pv(&h).conn.as_str(), pv(&h).overlay.clone(), pv(&h).content_alpha), ("live", None, 1.0));
    let host = a.host_id;
    let name = h.s.host_name(host);
    for (st, conn, color) in [(ConnState::Reconnecting, "reconnecting", "warn"), (ConnState::Failed, "stale", "muted"), (ConnState::Disconnected, "stale", "muted")] {
        reduce(&mut h.s, Intent::HostUpdate { host_id: host, name: name.clone(), state: st, latency_ms: None, local: false });
        let p = pv(&h);
        assert_eq!(p.conn, conn);
        assert_eq!(p.overlay_color.as_deref(), Some(color));
        assert!(p.overlay.unwrap().contains(&name));
        assert!(p.content_alpha < 0.6);
    }
    reduce(&mut h.s, Intent::HostUpdate { host_id: host, name: name.clone(), state: ConnState::Connected, latency_ms: Some(3), local: false });
    assert_eq!(pv(&h).conn, "live");
    // dead beats the host state; an exit clears dead
    let mut info = h.s.panes.get(&a).cloned().unwrap_or_default();
    info.dead = Some("pane not found".into());
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info: info.clone() });
    assert_eq!((pv(&h).conn.as_str(), pv(&h).overlay.as_deref()), ("dead", Some("pane lost · pane not found")));
    info.dead = None;
    info.exit_code = Some(2);
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info: info.clone() });
    reduce(&mut h.s, Intent::PaneExited { pane: a });
    let p = pv(&h);
    assert_eq!((p.conn.as_str(), p.overlay.as_deref(), p.overlay_color.as_deref(), p.content_alpha), ("exited", Some("exited · status 2"), Some("err"), 0.6));
    // V6: the next step is offered as live keys
    let keys: Vec<String> = p.actions.iter().map(|a| format!("{} {}", a.key, a.title)).collect();
    assert_eq!(keys, vec!["⏎ restart".to_string(), "⌃S x close".to_string()]);
    assert!(p.actions[0].id.starts_with("pane.restart:"));
    info.exit_code = Some(0);
    info.exited = true;
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info: info.clone() });
    assert_eq!((pv(&h).overlay.as_deref(), pv(&h).overlay_color.as_deref()), (Some("exited"), Some("muted")));
    info.exit_signal = Some(9);
    reduce(&mut h.s, Intent::PaneUpdate { pane: a, info });
    assert_eq!(pv(&h).overlay.as_deref(), Some("killed · signal 9"));
}

#[test]
fn inspector_shows_only_with_tabs_and_collapses_to_a_rail() {
    let mut h = H::new();
    h.cmd("tab new");
    let insp = |h: &H| h.s.view().windows[0].inspector_rect;
    // first launch: nothing open, no inspector, panes take the width
    assert!(!h.s.view().inspector.visible);
    assert!(insp(&h).is_none());
    h.cmd("inspector open page forge:~/src/mmux/docs/design.html");
    assert!(h.s.view().inspector.visible && !h.s.view().inspector.collapsed);
    let full = insp(&h).unwrap().w;
    assert!(full > 100.0);
    // collapse: a rail, still on screen
    h.cmd("inspector toggle");
    assert!(h.s.view().inspector.collapsed);
    assert_eq!(insp(&h).unwrap().w, mmux_model::view::metrics::INSPECTOR_RAIL_W);
    // opening a resource expands it again
    h.cmd("inspector open page forge:~/src/mmux/README.md");
    assert!(!h.s.view().inspector.collapsed);
    assert_eq!(insp(&h).unwrap().w, full);
    // the last tab closed: gone again
    h.cmd("inspector close");
    h.cmd("inspector close");
    assert!(insp(&h).is_none());
    assert!(!h.s.view().inspector.visible);
}

/// h16: a herdr layout hosts panes at its own slot rects: their terminal areas (minus padding) set cols/rows,
/// mmux's own layout no longer does; clearing the list gives the layout's sizes back.
#[test]
fn hosted_panes_size_the_pty_from_the_host_rect() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    h.cmd("split right");
    let b = h.focused();
    let own = h.s.sizes[&a];
    assert_ne!(own, (75, 17));
    // a 600×300 pt terminal area at 8×17 pt cells = 75×17; the other pane keeps mmux's layout size
    let hp = HostedPane { pane: a, x: 300.0, y: 100.0, w: 600.0, h: 300.0 };
    let fx = reduce(&mut h.s, Intent::HostedPanes { window: 1, panes: vec![hp] });
    let rs: Vec<_> = fx.iter().filter_map(|e| if let Effect::Resize { pane, cols, rows } = e { Some((*pane, *cols, *rows)) } else { None }).collect();
    assert_eq!(rs, vec![(a, 75, 17)], "only the hosted pane resizes, to its host area");
    assert_eq!(h.s.sizes[&a], (75, 17));
    assert_eq!(hosted_grid(&hp, &Viewport { w: 0.0, h: 0.0, cell_w: 8.0, cell_h: 17.0 }), (75, 17));
    // its mouse goes by the hosted rect
    assert_eq!(h.s.hosted_at(1, 310.0, 110.0).map(|x| x.pane), Some(a));
    assert_eq!(h.s.hosted_at(1, 10.0, 10.0), None);
    // the same list again: no Resize; layout changes don't override a hosted pane
    let fx = reduce(&mut h.s, Intent::HostedPanes { window: 1, panes: vec![hp] });
    assert!(!fx.iter().any(|e| matches!(e, Effect::Resize { .. })), "{fx:?}");
    let fx = reduce(&mut h.s, Intent::Viewport { window: 1, w: 1000.0, h: 700.0, cell_w: 10.0, cell_h: 20.0 });
    assert!(fx.iter().any(|e| matches!(e, Effect::Resize { pane, cols: 60, rows: 15 } if *pane == a)), "cell size change: {fx:?}");
    assert_eq!(h.s.sizes[&a], (60, 15));
    assert_ne!(h.s.sizes[&b], (60, 15), "the other pane still follows mmux's layout");
    // cleared: mmux's layout size again
    reduce(&mut h.s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    let fx = reduce(&mut h.s, Intent::HostedPanes { window: 1, panes: vec![] });
    assert!(fx.iter().any(|e| matches!(e, Effect::Resize { pane, .. } if *pane == a)), "{fx:?}");
    assert_eq!(h.s.sizes[&a], own);
}

#[test]
fn workspace_host_routes_sessions_without_silent_local_fallback() {
    let mut h = H::new();
    let text = r#"
[workspaces.1]
host = "atlas"
[workspaces.a]
host = "unknown"
"#;
    reduce(&mut h.s, Intent::ConfigLoaded { file: "config.toml".into(), text: text.into() });
    assert!(h.s.config_diagnostics.is_empty(), "{:?}", h.s.config_diagnostics);
    assert!(h.s.view().sidebar.workspaces.iter().any(|w| w.index == "a"));
    h.cmd("tab new");
    assert_eq!(h.focused().host_id, ATLAS);
    h.cmd("split right --host forge");
    h.cmd("split down");
    assert_eq!(h.focused().host_id, FORGE);
    let target = |fx: Vec<Effect>| fx.into_iter().find_map(|e| match e {
        Effect::SessionNew { host_id, .. } => Some(host_id),
        _ => None,
    });
    assert_eq!(target(h.cmd("session new")), Some(ATLAS));
    assert_eq!(target(h.cmd("session new other --host forge")), Some(FORGE));
    h.cmd("workspace a");
    assert_eq!(target(h.cmd("session new")), None);
    assert!(h.s.toasts.last().unwrap().text.contains("unknown host"));
    h.cmd("workspace 2");
    assert_eq!(target(h.cmd("session new")), Some(MBP));
}

#[test]
fn workspace_names_follow_config_until_renamed() {
    let mut h = H::new();
    let load = |s: &mut AppState, name: &str| {
        let text = format!("[workspaces.1]\nname = '{name}'\n[workspaces.a]\nname = 'second'");
        reduce(s, Intent::ConfigLoaded { file: "config.toml".into(), text });
    };
    let legacy = h.s.persist_json();
    load(&mut h.s, "hero");
    assert_eq!(h.s.workspaces["1"].name, "hero");
    h.cmd("workspace second");
    assert_eq!(h.s.ws_index(), "a");
    reduce(&mut h.s, Intent::Restore { json: legacy });
    assert_eq!(h.s.workspaces["1"].name, "hero");
    assert_eq!(h.s.workspaces["a"].name, "second");
    h.cmd("tab new");
    load(&mut h.s, "build");
    assert_eq!(h.s.workspaces["1"].name, "build");
    let mut restored = AppState::new();
    reduce(&mut restored, Intent::Restore { json: h.s.persist_json() });
    load(&mut restored, "next");
    assert_eq!(restored.workspaces["1"].name, "next");
    h.cmd("workspace rename custom");
    load(&mut h.s, "next");
    assert_eq!(h.s.workspaces["1"].name, "custom");
    reduce(&mut restored, Intent::Restore { json: h.s.persist_json() });
    assert_eq!(restored.workspaces["1"].name, "custom");
}

#[test]
fn changing_picker_scope_requeries_an_open_picker_and_rejects_invalid_reload() {
    let mut h = H::new();
    h.s.picker = Some(PickerState { selected: 3, ..Default::default() });
    h.s.picker_catalog.push(PickerEntry {
        host_id: ATLAS, kind: "file".into(), uri: "/home/old".into(),
        title: "old".into(), path: "/home".into(),
    });
    let load = |s: &mut AppState, scope: &str| reduce(s, Intent::ConfigLoaded {
        file: "config.toml".into(), text: format!("[ui]\npicker_scope = \"{scope}\""),
    });
    assert!(!load(&mut h.s, "bad").contains(&Effect::ResourcePicker));
    assert_eq!(h.s.picker_catalog.len(), 1);
    assert!(load(&mut h.s, "catalog").contains(&Effect::ResourcePicker));
    assert!(h.s.picker_catalog.is_empty());
    assert_eq!(h.s.picker.as_ref().unwrap().selected, 0);
    assert!(!load(&mut h.s, "catalog").contains(&Effect::ResourcePicker));
}
