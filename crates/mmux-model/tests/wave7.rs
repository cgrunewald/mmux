//! Wave 7 model parts: G8 diff rows + cursor + hunk actions, N3 nvim open from the diff,
//! I3 follow toggle, X4 plugin view normalization + actions, Y3 Ghostty passthrough,
//! Y4 session layouts (LWW), F7 approval groups, Z8 selection + SKILL.md.
use mmux_model::diffrows::{hunk_open_line, split_rows};
use mmux_model::ghostty;
use mmux_model::layout::{Axis, LayoutNode, PaneRef};
use mmux_model::layoutsync::{adopt_remote, lww_cmp, SessionLayout, SyncNode};
use mmux_model::pluginview::{self, PluginBody};
use mmux_model::store::*;
use mmux_model::view::InspectorContentView;
use mmux_proto::ids::{HostId, PaneId, SessionId};
use mmux_proto::methods::GitDiffResult;
use mmux_proto::model::{ChangeKind, DiffLine, FileDiff, Hunk, HunkId, LineKind, PaneKind};
use serde_json::json;

const ATLAS: HostId = HostId::from_u128(0x0A);
const MBP: HostId = HostId::from_u128(0x01);

fn pane(h: HostId, n: u128) -> PaneRef {
    PaneRef::new(h, PaneId::from_u128(n))
}

fn l(kind: LineKind, old: Option<u32>, new: Option<u32>, t: &str) -> DiffLine {
    DiffLine { kind, old_no: old, new_no: new, text: format!("{t}\n") }
}

fn hunk(id: &str, new_start: u32, lines: Vec<DiffLine>) -> Hunk {
    Hunk { id: HunkId(id.into()), header: format!("@@ -{new_start} +{new_start} @@"), old_start: new_start, old_lines: 3, new_start, new_lines: 3, lines }
}

fn sample_diff() -> GitDiffResult {
    GitDiffResult {
        files: vec![
            FileDiff {
                path: "src/a.rs".into(),
                status: ChangeKind::Modified,
                hunks: vec![
                    hunk(
                        "h1",
                        10,
                        vec![
                            l(LineKind::Ctx, Some(10), Some(10), "fn a() {"),
                            l(LineKind::Del, Some(11), None, "  old1"),
                            l(LineKind::Del, Some(12), None, "  old2"),
                            l(LineKind::Add, None, Some(11), "  new1"),
                            l(LineKind::Ctx, Some(13), Some(12), "}"),
                        ],
                    ),
                    hunk("h2", 40, vec![l(LineKind::Ctx, Some(40), Some(40), "x"), l(LineKind::Add, None, Some(41), "y"), l(LineKind::Add, None, Some(42), "z")]),
                ],
                ..Default::default()
            },
            FileDiff { path: "my dir/b.rs".into(), status: ChangeKind::Added, hunks: vec![hunk("h3", 1, vec![l(LineKind::Add, None, Some(1), "b")])], ..Default::default() },
        ],
        next_cursor: None,
    }
}

/// atlas + mbp, one atlas pane focused in a tab, Changes tab with a loaded diff.
fn with_diff() -> (AppState, PaneRef, String) {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false)] {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(5), local });
    }
    let fx = reduce(&mut s, Intent::Command { text: "split right --host atlas".into() });
    let req = fx.iter().find_map(|e| if let Effect::SpawnPane { request, .. } = e { Some(*request) } else { None }).unwrap();
    let p = pane(ATLAS, 7);
    reduce(&mut s, Intent::PaneSpawned { request: req, pane: p });
    let wt = "01JWT00000000000000000000A".to_string();
    reduce(&mut s, Intent::PaneUpdate { pane: p, info: PaneInfo { pane: Some(p), worktree: Some(wt.clone()), session_id: Some(SessionId::from_u128(5)), ..Default::default() } });
    reduce(&mut s, Intent::ResourceLoaded { host_id: ATLAS, kind: "diff".into(), uri: wt.clone(), body: ResourceBody::Diff { diff: sample_diff(), branch: Some("feat/x".into()), staged: false, stats: Default::default() } });
    (s, p, wt)
}

fn diff_view(s: &AppState) -> mmux_model::view::DiffView {
    match s.view().inspector.content {
        Some(InspectorContentView::Diff(d)) => d,
        o => panic!("not a diff: {o:?}"),
    }
}

#[test]
fn split_rows_pair_dels_with_adds_and_keep_context_on_both_sides() {
    let h = &sample_diff().files[0].hunks[0];
    let r = split_rows(&h.lines);
    assert_eq!(r.len(), 4, "ctx, del/add pair, del/filler, ctx");
    assert_eq!((r[0].left.as_ref().unwrap().no, r[0].right.as_ref().unwrap().no), (Some(10), Some(10)));
    assert_eq!(r[1].left.as_ref().unwrap().text, "  old1");
    assert_eq!(r[1].right.as_ref().unwrap().text, "  new1");
    assert_eq!(r[1].left.as_ref().unwrap().kind, "del");
    assert_eq!(r[1].right.as_ref().unwrap().kind, "add");
    assert!(r[2].right.is_none() && r[2].left.as_ref().unwrap().no == Some(12), "longer del run leaves a filler on the right");
    assert_eq!((r[3].left.as_ref().unwrap().no, r[3].right.as_ref().unwrap().no), (Some(13), Some(12)));
    // pure additions: left fillers
    let r2 = split_rows(&sample_diff().files[0].hunks[1].lines);
    assert!(r2[1].left.is_none() && r2[2].left.is_none());
    assert_eq!(r2[2].right.as_ref().unwrap().no, Some(42));
}

#[test]
fn hunk_open_line_is_the_first_changed_line() {
    let d = sample_diff();
    assert_eq!(hunk_open_line(&d.files[0].hunks[0]), 11, "deletion after ctx 10 → line 11");
    assert_eq!(hunk_open_line(&d.files[0].hunks[1]), 41);
    assert_eq!(hunk_open_line(&d.files[1].hunks[0]), 1);
}

#[test]
fn diff_cursor_layout_and_selected_flags() {
    let (mut s, _, _) = with_diff();
    let d = diff_view(&s);
    assert_eq!(d.layout, "unified");
    assert!(d.files[0].hunks[0].rows.is_empty(), "rows only in split layout");
    assert_eq!(d.files[0].hunks[0].lines[1].old_no, Some(11));
    reduce(&mut s, Intent::Command { text: "inspector layout split".into() });
    let d = diff_view(&s);
    assert_eq!(d.layout, "split");
    assert_eq!(d.files[0].hunks[0].rows.len(), 4);
    reduce(&mut s, Intent::Command { text: "inspector layout toggle".into() });
    assert_eq!(diff_view(&s).layout, "unified");
    // cursor walks file, hunks, next file
    for want in ["file:src/a.rs", "hunk:h1", "hunk:h2", "file:my dir/b.rs", "hunk:h3", "hunk:h3"] {
        reduce(&mut s, Intent::Command { text: "inspector select next".into() });
        assert_eq!(diff_view(&s).cursor.as_deref(), Some(want));
    }
    reduce(&mut s, Intent::Command { text: "inspector select prev".into() });
    assert_eq!(diff_view(&s).cursor.as_deref(), Some("file:my dir/b.rs"));
    assert!(diff_view(&s).files[1].selected);
    reduce(&mut s, Intent::Command { text: "inspector select hunk:h2".into() });
    let d = diff_view(&s);
    assert!(d.files[0].hunks[1].selected && !d.files[0].hunks[0].selected && !d.files[1].selected);
    assert_eq!(d.files[0].hunks[1].discard_id, "insp.diff.discard:h2");
    assert_eq!(d.files[1].stage_id, "insp.diff.file_stage:my dir/b.rs");
    // the diff layout + cursor persist with the workspace
    reduce(&mut s, Intent::Command { text: "inspector layout split".into() });
    let p: Persisted = serde_json::from_str(&s.persist_json()).unwrap();
    let insp = &p.workspaces[&s.ws_index()].inspector;
    assert_eq!(insp.diff_layout, "split");
    assert_eq!(insp.tabs[insp.active].cursor.as_deref(), Some("hunk:h2"));
}

#[test]
fn hunk_actions_become_git_apply_effects_on_the_diffs_host() {
    let (mut s, _, wt) = with_diff();
    // focus in a pane: the plain git event (no diff context)
    let fx = reduce(&mut s, Intent::Command { text: "git stage hunk".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::Git { .. })));
    assert!(!fx.iter().any(|e| matches!(e, Effect::GitApply { .. })));
    reduce(&mut s, Intent::FocusArea { area: FocusArea::Inspector("diff".into()) });
    // no cursor: first hunk
    let fx = reduce(&mut s, Intent::Command { text: "git stage hunk".into() });
    assert_eq!(fx, vec![Effect::GitApply { host_id: ATLAS, worktree: wt.clone(), op: "stage".into(), paths: vec![], hunks: vec!["h1".into()] }]);
    reduce(&mut s, Intent::Command { text: "inspector select hunk:h3".into() });
    let fx = reduce(&mut s, Intent::Command { text: "git discard hunk".into() });
    assert_eq!(fx, vec![Effect::GitApply { host_id: ATLAS, worktree: wt.clone(), op: "discard".into(), paths: vec![], hunks: vec!["h3".into()] }]);
    // file unit on a hunk cursor → that hunk's file
    let fx = reduce(&mut s, Intent::Command { text: "git unstage file".into() });
    assert_eq!(fx, vec![Effect::GitApply { host_id: ATLAS, worktree: wt.clone(), op: "unstage".into(), paths: vec!["my dir/b.rs".into()], hunks: vec![] }]);
    // stage all works from anywhere
    reduce(&mut s, Intent::FocusArea { area: FocusArea::Pane });
    let fx = reduce(&mut s, Intent::Command { text: "git stage all".into() });
    assert_eq!(fx, vec![Effect::GitApply { host_id: ATLAS, worktree: wt, op: "stage".into(), paths: vec!["src/a.rs".into(), "my dir/b.rs".into()], hunks: vec![] }]);
    // round trip of the new command forms
    for c in ["git discard file", "git unstage all", "inspector follow", "inspector select 'file:my dir/b.rs'", "inspector layout split"] {
        let cmd = mmux_model::command::parse(c).unwrap();
        assert_eq!(mmux_model::command::parse(&cmd.to_string()).unwrap(), cmd, "{c}");
    }
}

#[test]
fn nvim_open_from_the_diff_and_the_opened_pane_is_focused_or_split_in() {
    let (mut s, p, wt) = with_diff();
    reduce(&mut s, Intent::FocusArea { area: FocusArea::Inspector("diff".into()) });
    reduce(&mut s, Intent::Command { text: "inspector select hunk:h1".into() });
    let fx = reduce(&mut s, Intent::Command { text: "nvim open hunk".into() });
    assert_eq!(fx, vec![Effect::NvimOpenPath { host_id: ATLAS, worktree: wt.clone(), path: "src/a.rs".into(), line: Some(11) }]);
    reduce(&mut s, Intent::Command { text: "inspector select 'file:my dir/b.rs'".into() });
    let fx = reduce(&mut s, Intent::Command { text: "nvim open file".into() });
    assert_eq!(fx, vec![Effect::NvimOpenPath { host_id: ATLAS, worktree: wt, path: "my dir/b.rs".into(), line: None }]);
    // a new nvim pane is inserted right of the focused pane and focused
    let nv = pane(ATLAS, 99);
    let before = s.tab().unwrap().layout.leaves().len();
    reduce(&mut s, Intent::NvimOpened { host_id: ATLAS, pane: nv.pane_id, spawned: true });
    assert_eq!(s.tab().unwrap().layout.leaves().len(), before + 1);
    assert_eq!(s.focused_pane(), Some(nv));
    assert_eq!(s.panes[&nv].kind, PaneKind::Nvim);
    // already in the layout: just focus it (no second copy)
    reduce(&mut s, Intent::Focus { pane: p });
    reduce(&mut s, Intent::NvimOpened { host_id: ATLAS, pane: nv.pane_id, spawned: false });
    assert_eq!(s.focused_pane(), Some(nv));
    assert_eq!(s.tab().unwrap().layout.leaves().len(), before + 1);
}

#[test]
fn inspector_follow_toggle_unpins() {
    let (mut s, _, _) = with_diff();
    reduce(&mut s, Intent::Command { text: "inspector pin".into() });
    assert!(s.view().inspector.tabs[0].pinned);
    reduce(&mut s, Intent::Command { text: "inspector follow".into() });
    let t = &s.view().inspector.tabs[0];
    assert!(t.follow && !t.pinned);
    reduce(&mut s, Intent::Command { text: "inspector follow".into() });
    let v = s.view().inspector;
    assert_eq!(v.tabs.len(), 1, "freezing doesn't add another Changes tab");
    assert!(!v.tabs[0].follow && v.tabs[0].pinned);
}

fn pr_tree() -> serde_json::Value {
    json!({"kind": "tree", "title": "PR #12", "actions": [{"command": "pr.refresh", "title": "Refresh"}],
           "items": [{"id": "checks", "label": "Checks", "expanded": true, "badge": "2",
                      "children": [{"id": "ci", "label": "ci", "icon": "check", "action": {"command": "pr.open", "args": {"url": "u"}}},
                                   {"id": "lint", "label": "lint", "children": [{"id": "deep", "label": "hidden"}]}]},
                     {"id": "files", "label": "Files", "children": [{"id": "f", "label": "f"}]}]})
}

#[test]
fn plugin_views_normalize_to_rows_with_action_ids() {
    let m = pluginview::normalize("pr", "pr.panel", &pr_tree(), None);
    assert_eq!(m.title.as_deref(), Some("PR #12"));
    assert_eq!(m.toolbar, ["plugin.act:0"]);
    let PluginBody::Tree { rows } = &m.body else { panic!() };
    let ids: Vec<(&str, usize)> = rows.iter().map(|r| (r.id.as_str(), r.depth)).collect();
    assert_eq!(ids, [("plugin.item:checks", 0), ("plugin.item:ci", 1), ("plugin.item:lint", 1), ("plugin.item:files", 0)], "collapsed subtrees omitted");
    assert!(rows[2].has_children && !rows[2].expanded);
    assert_eq!(rows[1].action.as_deref(), Some("plugin.act:1"));
    assert_eq!(m.actions[1].command, "pr.open");
    assert_eq!(m.actions[0].title, "Refresh");
    // deterministic ids
    assert_eq!(pluginview::normalize("pr", "pr.panel", &pr_tree(), None), m);

    let t = pluginview::normalize("p", "p.t", &json!({"kind": "table", "columns": [{"id": "a", "title": "A"}, {"id": "b", "align": "right"}],
        "rows": [{"id": "r1", "cells": ["1"]}, {"id": "r2", "cells": ["1", "2", "3"], "action": {"command": "p.x"}}]}), None);
    let PluginBody::Table { columns, rows } = &t.body else { panic!() };
    assert_eq!(columns[1].align, "right");
    assert_eq!(columns[1].title, "b");
    assert_eq!(rows[0].cells, ["1", ""]);
    assert_eq!(rows[1].cells, ["1", "2"]);
    assert_eq!(rows[1].action.as_deref(), Some("plugin.act:0"));

    let md = pluginview::normalize("p", "p.m", &json!({"text": "# hi"}), Some("markdown"));
    assert_eq!(md.body, PluginBody::Markdown { text: "# hi".into() });
    let l = pluginview::normalize("p", "p.l", &json!({"kind": "list", "items": [{"id": "x", "label": "X", "description": "d"}]}), None);
    let PluginBody::List { rows } = &l.body else { panic!() };
    assert_eq!(rows[0].description.as_deref(), Some("d"));

    let f = pluginview::normalize("p", "p.f", &json!({"kind": "form", "fields": [
        {"id": "title", "label": "Title", "type": "text", "required": true},
        {"id": "n", "label": "N", "type": "number", "value": 3, "min": 1},
        {"id": "ok", "label": "OK", "type": "checkbox"},
        {"id": "pick", "label": "Pick", "type": "select", "options": ["a", {"value": "b", "label": "Bee"}]}],
        "submit": {"command": "p.create", "args": {"draft": true}}}), None);
    let PluginBody::Form { fields, submit } = &f.body else { panic!() };
    assert_eq!(fields.iter().map(|x| x.input.as_str()).collect::<Vec<_>>(), ["text", "number", "checkbox", "select"]);
    assert_eq!(fields[0].value, json!(""));
    assert_eq!(fields[2].value, json!(false));
    assert_eq!(fields[3].options[1], json!({"value": "b", "label": "Bee"}));
    assert_eq!(submit.as_deref(), Some("plugin.act:0"));
    assert_eq!(pluginview::action_args(&f.actions[0], Some(&json!({"title": "t"}))), json!({"draft": true, "values": {"title": "t"}}));

    for (bad, msg) in [(json!({"kind": "tree"}), "items"), (json!({"kind": "chart"}), "unknown view kind"), (json!({}), "no `kind`"), (json!({"kind": "table", "columns": []}), "columns")] {
        let PluginBody::Invalid { message } = pluginview::normalize("p", "p.v", &bad, None).body else { panic!("{bad}") };
        assert!(message.contains(msg), "{message}");
    }
    assert_eq!(pluginview::split_kind("plugin:pr-status.panel"), Some(("pr-status".into(), "pr-status.panel".into())));
}

#[test]
fn plugin_action_intent_runs_the_command_with_form_values() {
    let (mut s, _, _) = with_diff();
    reduce(&mut s, Intent::Command { text: "inspector open plugin:pr.panel atlas:/src/app".into() });
    reduce(&mut s, Intent::ResourceLoaded { host_id: ATLAS, kind: "plugin:pr.panel".into(), uri: "/src/app".into(), body: ResourceBody::Plugin { view: pr_tree() } });
    let Some(InspectorContentView::Plugin { model: Some(m), .. }) = s.view().inspector.content else { panic!("no model") };
    assert_eq!(m.plugin, "pr");
    let fx = reduce(&mut s, Intent::PluginAction { action: 1, values: None });
    let [Effect::PluginCall { host_id, plugin, command, args, context }] = fx.as_slice() else { panic!("{fx:?}") };
    assert_eq!((*host_id, plugin.as_str(), command.as_str()), (Some(ATLAS), "pr", "pr.open"));
    assert_eq!(args, &json!({"url": "u"}));
    assert_eq!(context["view"], "pr.panel");
    assert_eq!(context["resource"], "/src/app");
    // out of range → toast, no effect
    let fx = reduce(&mut s, Intent::PluginAction { action: 9, values: None });
    assert!(fx.iter().all(|e| !matches!(e, Effect::PluginCall { .. })));
    // `plugin <id>.<cmd>` → plugin.command with the full declared id
    let fx = reduce(&mut s, Intent::Command { text: "plugin todo.add milk".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::PluginCall { command, plugin, .. } if command == "todo.add" && plugin == "todo")));
}

#[test]
fn ghostty_config_passthrough_and_font_override() {
    let g = "# comment\nfont-family = \"JetBrains Mono\"\nfont-family = Symbols Nerd Font\nfont-size = 13.5\ncursor-style = bar\ncursor-style-blink = false\nwindow-padding-x = 4,8\nbackground-opacity = 0.9\nmacos-option-as-alt = true\n";
    let m = ghostty::parse(g);
    assert_eq!(m["font-family"], ["JetBrains Mono", "Symbols Nerd Font"]);
    let t = ghostty::settings(Some(("~/.config/ghostty/config", g)), &json!(null));
    assert_eq!(t.font_family, ["JetBrains Mono", "Symbols Nerd Font"]);
    assert_eq!(t.font_size, Some(13.5));
    assert_eq!(t.cursor_style.as_deref(), Some("bar"));
    assert_eq!(t.cursor_blink, Some(false));
    assert_eq!(t.window_padding_x, Some(4.0));
    assert_eq!(t.background_opacity, Some(0.9));
    assert_eq!(t.options["macos-option-as-alt"], "true", "unknown keys pass through");
    // empty value resets a repeatable key
    assert!(ghostty::parse("font-family = A\nfont-family =\n")["font-family"].is_empty());
    // [font] wins
    let t2 = ghostty::settings(Some(("g", g)), &json!({"family": "Berkeley Mono", "size": 15}));
    assert_eq!((t2.font_family.clone(), t2.font_size), (vec!["Berkeley Mono".to_string()], Some(15.0)));
    // through the store into the view model
    let mut s = AppState::new();
    reduce(&mut s, Intent::GhosttyConfig { path: Some("~/.config/ghostty/config".into()), text: Some(g.into()) });
    assert_eq!(s.view().terminal.font_size, Some(13.5));
    reduce(&mut s, Intent::ConfigLoaded { file: "c.toml".into(), text: "[font]\nsize = 16\n".into() });
    assert_eq!(s.view().terminal.font_size, Some(16.0));
    assert_eq!(s.view().terminal.ghostty_config.as_deref(), Some("~/.config/ghostty/config"));
}

#[test]
fn per_host_and_repo_settings_parse() {
    let (c, d) = mmux_model::config::parse_config(
        "c.toml",
        "ghostty_config = \"~/.config/ghostty/config\"\n[hosts.atlas]\nshell = \"/bin/zsh\"\ndefault_session = \"work\"\n[hosts.atlas.env]\nEDITOR = \"nvim\"\n[repos.\"~/src/app\"]\nworktree_root = \"~/wt/app\"\n[hooks]\non-worktree-created = [\"notify made\"]\n",
    );
    assert!(d.is_empty(), "{d:?}");
    let c = c.unwrap();
    assert_eq!(c.hosts["atlas"].shell.as_deref(), Some("/bin/zsh"));
    assert_eq!(c.hosts["atlas"].env["EDITOR"], "nvim");
    assert_eq!(c.hosts["atlas"].default_session.as_deref(), Some("work"));
    assert_eq!(c.repos["~/src/app"].worktree_root.as_deref(), Some("~/wt/app"));
    assert_eq!(c.ghostty_config.as_deref(), Some("~/.config/ghostty/config"));
}

#[test]
fn approval_groups_cover_every_ctl_group() {
    let (c, d) = mmux_model::config::parse_config("c.toml", "[ctl]\nrequire_approval = [\"type\", \"keys\", \"run\", \"shot\", \"notify\", \"apps\", \"read\", \"act\", \"pointer\", \"send-keys\"]\n");
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(c.unwrap().ctl.require_approval.len(), 10);
    let (_, d) = mmux_model::config::parse_config("c.toml", "[ctl]\nrequire_approval = [\"typo\"]\n");
    assert!(d.iter().any(|x| x.message.contains("unknown approval class `typo`")), "{d:?}");
}

fn tree3() -> LayoutNode {
    LayoutNode::Split { dir: Axis::H, ratios: vec![0.5, 0.5], children: vec![LayoutNode::leaf(pane(ATLAS, 1)), LayoutNode::split(Axis::V, vec![LayoutNode::leaf(pane(ATLAS, 2)), LayoutNode::leaf(pane(ATLAS, 3))])], accordion: false }
}

#[test]
fn session_layout_blob_round_trip_rebind_and_lww() {
    let l = SessionLayout::new(&tree3(), "work", Some(PaneId::from_u128(2)), 1000, "A");
    let back = SessionLayout::decode(&l.encode()).unwrap();
    assert_eq!(back, l);
    assert_eq!(back.root.panes(), [PaneId::from_u128(1), PaneId::from_u128(2), PaneId::from_u128(3)]);
    // rebinding to another host id (host ids are app-local)
    let n = back.root.to_node(MBP, None).unwrap();
    assert!(n.leaves().iter().all(|p| p.host_id == MBP));
    // dead panes drop out; a split with one child collapses; ratios renormalize
    let alive = [PaneId::from_u128(1), PaneId::from_u128(3)];
    let n = back.root.to_node(ATLAS, Some(&alive)).unwrap();
    let LayoutNode::Split { children, ratios, .. } = &n else { panic!() };
    assert_eq!(children[1], LayoutNode::leaf(pane(ATLAS, 3)));
    assert!((ratios.iter().sum::<f64>() - 1.0).abs() < 1e-9);
    assert!(back.root.to_node(ATLAS, Some(&[])).is_none());
    assert!(SessionLayout::decode(b"not json").is_none());
    assert!(SessionLayout::decode(&serde_json::to_vec(&json!({"v": 99, "updated_ms": 1, "writer": "x", "root": {"t": "leaf", "pane": PaneId::from_u128(1)}})).unwrap()).is_none(), "newer blob versions are ignored");
    // LWW
    let older = SessionLayout::new(&LayoutNode::leaf(pane(ATLAS, 1)), "work", None, 900, "Z");
    let tie = SessionLayout::new(&LayoutNode::leaf(pane(ATLAS, 1)), "work", None, 1000, "B");
    assert_eq!(lww_cmp(&l, &older), std::cmp::Ordering::Greater);
    assert_eq!(lww_cmp(&tie, &l), std::cmp::Ordering::Greater, "tie → greater writer");
    assert!(adopt_remote(Some(&l), Some(&tie)));
    assert!(!adopt_remote(Some(&l), Some(&older)));
    assert!(adopt_remote(None, Some(&older)));
    assert!(!adopt_remote(Some(&l), None));
    let same_newer = SessionLayout::new(&tree3(), "work", None, 5000, "Q");
    assert!(!adopt_remote(Some(&l), Some(&same_newer)), "same arrangement: nothing to do");
    assert!(matches!(SyncNode::from_node(&tree3()), SyncNode::Split { .. }));
}

#[test]
fn session_tabs_and_loaded_layouts() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: None, local: false });
    let sid = SessionId::from_u128(77);
    let l = SessionLayout::new(&tree3(), "work", Some(PaneId::from_u128(3)), 10, "other");
    reduce(&mut s, Intent::SessionLayoutLoaded { host_id: ATLAS, session: sid, layout: l.clone() });
    let t = s.tab().unwrap().clone();
    assert_eq!(t.name, "work");
    assert_eq!(t.layout, tree3());
    assert_eq!(s.focused_pane(), Some(pane(ATLAS, 3)));
    let st = s.session_tabs();
    assert_eq!(st.len(), 1);
    assert_eq!((st[0].0, st[0].1, st[0].2), (ATLAS, sid, t.id));
    // a newer remote layout replaces the same tab (no second tab)
    let l2 = SessionLayout::new(&LayoutNode::split(Axis::V, vec![LayoutNode::leaf(pane(ATLAS, 3)), LayoutNode::leaf(pane(ATLAS, 1))]), "work", None, 20, "other");
    reduce(&mut s, Intent::SessionLayoutLoaded { host_id: ATLAS, session: sid, layout: l2 });
    let ws = s.workspace().unwrap();
    assert_eq!(ws.tabs.len(), 1);
    assert_eq!(ws.tabs[0].layout.leaves(), [pane(ATLAS, 3), pane(ATLAS, 1)]);
    assert!(ws.tabs[0].layout.contains(ws.tabs[0].focused));
    // mixed-session tabs are not session-scoped
    reduce(&mut s, Intent::PaneUpdate { pane: pane(ATLAS, 1), info: PaneInfo { session_id: Some(SessionId::from_u128(1)), ..Default::default() } });
    assert!(s.session_tabs().is_empty());
}

#[test]
fn selection_is_kept_for_messages() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::Selection { pane: Some(pane(ATLAS, 1)), text: Some("error: boom".into()) });
    assert_eq!(s.selection, Some((Some(pane(ATLAS, 1)), "error: boom".to_string())));
    reduce(&mut s, Intent::Selection { pane: None, text: Some(String::new()) });
    assert_eq!(s.selection, None);
}

#[test]
fn skill_md_covers_the_registry_and_ctl() {
    let md = mmux_model::skill::skill_md("9.9.9");
    assert!(md.starts_with("---\nname: mmux\n"));
    assert!(md.contains("version: 9.9.9"));
    for (c, _) in mmux_model::skill::CTL_COMMANDS {
        assert!(md.contains(&format!("- `{c}` — ")), "ctl {c}");
    }
    for spec in mmux_model::command::registry() {
        assert!(md.contains(spec.usage), "registry {}", spec.name);
    }
    assert!(md.contains("wait-message") && md.contains("selection"));
}
