//! Wave 7 core wiring against the headless core (fixture mode: in-process fake daemons
//! speaking mmux-proto). Never launches the app.
//!
//! live diffs + G8 hunk actions, N3 nvim open, I3 pages over FETCH (mmux://), X4 plugin
//! views/actions, Y3 worktree root + per-host settings + Ghostty passthrough, Y4 session
//! layouts, Z8 selection in wait-message, F7 approval groups.
mod common;

use std::time::Duration;

use common::*;
use mmux_core::conn::fake::FakeDaemon;
use mmux_model::layout::{Axis, LayoutNode, PaneRef};
use mmux_model::layoutsync::SessionLayout;
use mmux_model::store::{FocusArea, Intent};
use mmux_proto::events::{self as ev, EventData};
use mmux_proto::ids::{PaneId, RepoId, WorktreeId};
use mmux_proto::methods::GitDiffResult;
use mmux_proto::model::{
    ChangeKind, DiffLine, FileDiff, Hunk, HunkId, LineKind, PaneKind, Repo, ViewKind, Worktree,
};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(10);

struct W7 {
    h: H,
    d: FakeDaemon,
    wt: WorktreeId,
    a: PaneRef,
}

fn start_w7(extra_config: &str) -> W7 {
    let dir = tempfile::tempdir().unwrap();
    let wt = WorktreeId::new();
    let ghostty = dir.path().join("ghostty.conf");
    std::fs::write(
        &ghostty,
        "font-family = Iosevka\nfont-size = 14\ncursor-style = underline\n",
    )
    .unwrap();
    let config = format!(
        "ghostty_config = \"{}\"\n[repos.\"/src/app\"]\nworktree_root = \"/wt/app\"\n[hosts.forge]\nshell = \"/bin/cat\"\n[hosts.forge.env]\nMMUX_TEST = \"1\"\n{extra_config}",
        ghostty.display()
    );
    let fx = json!({
        "viewport": {"w": 1400, "h": 860, "cell_w": 7.5, "cell_h": 18.75},
        "config": config,
        "hosts": [{"name": "atlas", "local": true}, {"name": "forge", "latency_ms": 20}],
        "sessions": [{"host": "atlas", "name": "work"}],
        "panes": {"a": {"host": "atlas", "session": "work", "cwd": "/src/app", "branch": "feat/x", "worktree": wt.to_string(), "output": "$ "}},
        "workspaces": [{"index": "1", "name": "app", "tabs": [{"name": "main", "focused": "a", "layout": {"pane": "a"}}]}],
        "focus": "a"
    });
    let p = dir.path().join("fx.json");
    std::fs::write(&p, fx.to_string()).unwrap();
    let s = sock_path(&dir);
    let h = start(
        mmux_ffi::CoreMode::fixture(p.display().to_string()).with_ctl(Some(s), true),
        dir,
    );
    let d = h.core.fake_daemon("atlas").expect("fake atlas");
    let a = h
        .core
        .with_state(|s| s.focused_pane())
        .expect("focused pane");
    // the fixture reports pane info before its layout is restored; re-report it the way a
    // live daemon would so the Changes tab follows the focused pane
    let info = h.core.with_state(|s| s.panes[&a].clone());
    h.core.dispatch(Intent::PaneUpdate { pane: a, info });
    W7 { h, d, wt, a }
}

fn line(kind: LineKind, old: Option<u32>, new: Option<u32>, t: &str) -> DiffLine {
    DiffLine {
        kind,
        old_no: old,
        new_no: new,
        text: format!("{t}\n"),
    }
}

fn hunk(id: &str, start: u32, lines: Vec<DiffLine>) -> Hunk {
    Hunk {
        id: HunkId(id.into()),
        header: format!("@@ -{start},2 +{start},2 @@"),
        old_start: start,
        old_lines: 2,
        new_start: start,
        new_lines: 2,
        lines,
    }
}

fn diff() -> GitDiffResult {
    GitDiffResult {
        files: vec![
            FileDiff {
                path: "src/a.rs".into(),
                status: ChangeKind::Modified,
                hunks: vec![
                    hunk(
                        "h1",
                        3,
                        vec![
                            line(LineKind::Ctx, Some(3), Some(3), "a"),
                            line(LineKind::Del, Some(4), None, "old"),
                            line(LineKind::Add, None, Some(4), "new"),
                        ],
                    ),
                    hunk(
                        "h2",
                        20,
                        vec![
                            line(LineKind::Ctx, Some(20), Some(20), "b"),
                            line(LineKind::Add, None, Some(21), "more"),
                        ],
                    ),
                ],
                ..Default::default()
            },
            FileDiff {
                path: "src/b.rs".into(),
                status: ChangeKind::Added,
                hunks: vec![hunk("h3", 1, vec![line(LineKind::Add, None, Some(1), "b")])],
                ..Default::default()
            },
        ],
        next_cursor: None,
    }
}

/// Give atlas a repo + worktree + diff and let the core (re)load the Changes tab.
fn seed_git(w: &W7) {
    {
        let mut g = w.d.svc.lock().unwrap();
        let repo = Repo {
            id: RepoId::new(),
            path: "/src/app".into(),
            name: "app".into(),
            remotes: vec![],
        };
        g.worktrees.push(Worktree {
            id: w.wt,
            repo_id: repo.id,
            path: "/src/app".into(),
            branch: Some("feat/x".into()),
            is_main: true,
            ..Default::default()
        });
        g.repos.push(repo);
        g.diffs.insert(w.wt, (diff(), GitDiffResult::default()));
    }
    w.d.emit_event(EventData::GitChanged(ev::GitChanged {
        worktree: w.wt,
        summary: Default::default(),
    }));
    until("live diff", T, || {
        content(&w.h)["type"] == "diff"
            && content(&w.h)["files"].as_array().map(|f| f.len()) == Some(2)
    });
}

fn content(h: &H) -> Value {
    view(h)["inspector"]["content"].clone()
}

fn calls(d: &FakeDaemon, m: &str) -> Vec<Value> {
    d.svc.lock().unwrap().calls_to(m)
}

#[test]
fn live_diff_from_git_diff_and_hunk_actions_go_to_the_daemon() {
    let w = start_w7("");
    // the Changes tab follows the focused pane's worktree id
    let tabs = view(&w.h)["inspector"]["tabs"].clone();
    assert_eq!(tabs[0]["kind"], "diff");
    assert_eq!(tabs[0]["uri"], w.wt.to_string());
    seed_git(&w);
    let c = content(&w.h);
    assert_eq!(c["header"], "atlas · feat/x");
    assert_eq!(c["summary"], "2 files · +3 −1");
    assert!(!calls(&w.d, "git.diff").is_empty());
    assert_eq!(calls(&w.d, "git.diff")[0]["worktree"], w.wt.to_string());

    // Stage-hunk button → git.stage{hunks:[h1]} → reload: h1 gone
    w.h.core.click("insp.diff.stage:h1", 1);
    until("git.stage", T, || calls(&w.d, "git.stage").len() == 1);
    assert_eq!(calls(&w.d, "git.stage")[0]["hunks"], json!(["h1"]));
    until("reload after stage", T, || {
        content(&w.h)["files"][0]["hunks"]
            .as_array()
            .map(|h| h.len())
            == Some(1)
    });
    // discard a hunk (raw git.discard), stage a whole file
    w.h.core.click("insp.diff.discard:h3", 1);
    until("git.discard", T, || calls(&w.d, "git.discard").len() == 1);
    assert_eq!(calls(&w.d, "git.discard")[0]["hunks"], json!(["h3"]));
    until("reload after discard", T, || {
        content(&w.h)["files"].as_array().map(|f| f.len()) == Some(1)
    });
    w.h.core.click("insp.diff.file_stage:src/a.rs", 1);
    until("git.stage file", T, || calls(&w.d, "git.stage").len() == 2);
    assert_eq!(calls(&w.d, "git.stage")[1]["paths"], json!(["src/a.rs"]));
    // nothing unstaged left → the staged diff with "Unstage all"
    until("staged view", T, || content(&w.h)["staged"] == true);
    w.h.core.click("insp.diff.unstage_all", 1);
    until("git.unstage", T, || calls(&w.d, "git.unstage").len() == 1);
    until("back to unstaged", T, || {
        content(&w.h)["staged"] == false
            && content(&w.h)["files"].as_array().map(|f| f.len()) == Some(1)
    });
    // split layout rows come through the FFI view model
    w.h.core.command("inspector layout split");
    until("split rows", T, || {
        content(&w.h)["layout"] == "split"
            && content(&w.h)["files"][0]["hunks"][0]["rows"]
                .as_array()
                .is_some_and(|r| !r.is_empty())
    });
}

#[test]
fn hunk_click_opens_nvim_on_the_diffs_host_and_splits_it_in() {
    let w = start_w7("");
    seed_git(&w);
    w.h.core.click("insp.diff.hunk:h2", 1);
    until("nvim.open", T, || calls(&w.d, "nvim.open").len() == 1);
    let c = &calls(&w.d, "nvim.open")[0];
    assert_eq!(
        (
            c["path"].as_str(),
            c["line"].as_u64(),
            c["worktree"].as_str()
        ),
        (Some("src/a.rs"), Some(21), Some(w.wt.to_string().as_str()))
    );
    until("nvim pane focused", T, || {
        w.h.core.with_state(|s| {
            s.focused_pane().is_some_and(|p| {
                p != w.a && s.panes.get(&p).is_some_and(|i| i.kind == PaneKind::Nvim)
            })
        })
    });
    let leaves = w.h.core.with_state(|s| s.tab().unwrap().layout.leaves());
    assert_eq!(
        leaves.len(),
        2,
        "inserted as a split next to the focused pane"
    );
    assert!(leaves.contains(&w.a));
    // double-click a file: same nvim pane, no new split
    w.h.core.dispatch(Intent::Focus { pane: w.a });
    w.h.core.click("insp.diff.file:src/b.rs", 2);
    until("nvim.open file", T, || calls(&w.d, "nvim.open").len() == 2);
    assert_eq!(calls(&w.d, "nvim.open")[1]["path"], "src/b.rs");
    assert!(calls(&w.d, "nvim.open")[1]["line"].is_null());
    until("refocused", T, || {
        w.h.core.with_state(|s| s.focused_pane() != Some(w.a))
    });
    assert_eq!(
        w.h.core
            .with_state(|s| s.tab().unwrap().layout.leaves().len()),
        2
    );
    // single click on a file only selects it
    w.h.core.click("insp.diff.file:src/a.rs", 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(calls(&w.d, "nvim.open").len(), 2);
    assert_eq!(content(&w.h)["cursor"], "file:src/a.rs");
}

#[test]
fn pages_and_mmux_scheme_over_fetch() {
    let w = start_w7("");
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut g = w.d.svc.lock().unwrap();
        g.files.insert(
            "/docs/index.html".into(),
            ("text/html".into(), b"<link href=css/app.css>".to_vec()),
        );
        g.files.insert(
            "/docs/css/app.css".into(),
            ("text/css".into(), b"body{}".to_vec()),
        );
        g.files.insert(
            "/docs/big.bin".into(),
            ("application/octet-stream".into(), big.clone()),
        );
    }
    w.h.core
        .command("inspector open page atlas:/docs/index.html");
    until("page tab", T, || content(&w.h)["type"] == "page");
    assert_eq!(content(&w.h)["url"], "mmux://atlas/docs/index.html");
    let r = w.h.core.scheme_fetch("mmux://atlas/docs/css/app.css");
    assert_eq!(
        (r.status, r.mime.as_str(), r.body.as_slice()),
        (200, "text/css", &b"body{}"[..])
    );
    let r = w.h.core.scheme_fetch("mmux://atlas/docs/index.html");
    assert_eq!(r.status, 200);
    let r = w.h.core.scheme_fetch("mmux://atlas/docs/big.bin");
    assert_eq!(r.status, 200);
    assert_eq!(r.body, big, "multi-response bodies are reassembled");
    assert_eq!(
        w.h.core.scheme_fetch("mmux://atlas/docs/nope.png").status,
        404
    );
    assert_eq!(
        w.h.core
            .scheme_fetch("mmux://atlas/docs/../etc/passwd")
            .status,
        403
    );
    assert_eq!(w.h.core.scheme_fetch("mmux://nohost/x").status, 502);
    // one page resource (one FETCH channel) serves the whole directory
    assert_eq!(calls(&w.d, "resource.open").len(), 1);
    // a page outside any open directory opens its own resource
    w.d.svc
        .lock()
        .unwrap()
        .files
        .insert("/other/x.html".into(), ("text/html".into(), b"x".to_vec()));
    assert_eq!(
        w.h.core.scheme_fetch("mmux://atlas/other/x.html").status,
        200
    );
    // closing the tab closes the daemon resource
    w.h.core.command("inspector close");
    until("resource.close", T, || {
        !calls(&w.d, "resource.close").is_empty()
    });
}

#[test]
fn plugin_view_tab_normalized_and_actions_call_the_plugin() {
    let w = start_w7("");
    w.d.svc.lock().unwrap().plugin_views.insert(
        "pr.panel".into(),
        (
            ViewKind::Tree,
            json!({"title": "PR", "items": [{"id": "ci", "label": "ci", "action": {"command": "pr.open", "args": {"n": 12}}}],
                   "actions": [{"command": "pr.refresh"}]}),
        ),
    );
    w.h.core
        .command("inspector open plugin:pr.panel atlas:/src/app");
    until("plugin model", T, || {
        content(&w.h)["type"] == "plugin" && content(&w.h)["model"]["body"]["kind"] == "tree"
    });
    let c = content(&w.h);
    assert_eq!(c["view"]["kind"], "tree", "declared kind filled in");
    assert_eq!(c["model"]["body"]["rows"][0]["id"], "plugin.item:ci");
    assert_eq!(
        calls(&w.d, "plugin.view")[0]["context"]["resource"],
        "/src/app"
    );
    w.h.core.click("plugin.item:ci", 1);
    until("plugin.command", T, || {
        calls(&w.d, "plugin.command").len() == 1
    });
    let pc = &calls(&w.d, "plugin.command")[0];
    assert_eq!(
        (pc["plugin"].as_str(), pc["command"].as_str()),
        (Some("pr"), Some("pr.open"))
    );
    assert_eq!(pc["args"], json!({"n": 12}));
    w.h.core.click("plugin.act:0", 1);
    until("toolbar action", T, || {
        calls(&w.d, "plugin.command").len() == 2
    });
    assert_eq!(calls(&w.d, "plugin.command")[1]["command"], "pr.refresh");
    // plugin.view_updated → reload
    w.d.svc.lock().unwrap().plugin_views.insert(
        "pr.panel".into(),
        (ViewKind::Markdown, json!({"text": "# done"})),
    );
    w.d.emit_event(EventData::PluginViewUpdated(ev::PluginViewUpdated {
        plugin: "pr".into(),
        view: "pr.panel".into(),
    }));
    until("view updated", T, || {
        content(&w.h)["model"]["body"]["kind"] == "markdown"
    });
    let ev = view(&w.h);
    assert_eq!(
        ev["inspector"]["content"]["model"]["body"]["text"],
        "# done"
    );
}

#[test]
fn worktree_new_uses_repo_root_and_opens_a_session_tab() {
    let w = start_w7("");
    seed_git(&w);
    let tabs0 = w.h.core.with_state(|s| s.workspace().unwrap().tabs.len());
    w.h.core.command("worktree new --branch feat-y");
    until("worktree.create", T, || {
        calls(&w.d, "worktree.create").len() == 1
    });
    let c = &calls(&w.d, "worktree.create")[0];
    assert_eq!(
        c["path"], "/wt/app/feat-y",
        "[repos.\"/src/app\"] worktree_root"
    );
    assert_eq!(c["create_session"], true);
    assert_eq!(calls(&w.d, "repo.add")[0]["path"], "/src/app");
    until("new tab", T, || {
        w.h.core.with_state(|s| s.workspace().unwrap().tabs.len()) == tabs0 + 1
    });
    let info = w.h.core.with_state(|s| s.focused_info().cloned()).unwrap();
    assert_eq!(info.branch.as_deref(), Some("feat-y"));
    assert_eq!(info.session_name.as_deref(), Some("feat-y"));
    assert!(info.worktree.is_some());
    // --prompt without a branch asks for one
    w.h.core.command("worktree new --prompt");
    // M10: the palette asks for the branch (no `prompt_text` event Swift never handled)
    until("prompt", T, || view(&w.h)["palette"]["mode"] == "prompt");
    assert_eq!(
        view(&w.h)["palette"]["placeholder"],
        "Branch for the new worktree"
    );
    w.h.core.dispatch(Intent::PaletteQuery {
        query: "feat-z".into(),
    });
    w.h.core.dispatch(Intent::PaletteAccept);
    until("worktree.create feat-z", T, || {
        calls(&w.d, "worktree.create").len() == 2
    });
    assert_eq!(calls(&w.d, "worktree.create")[1]["branch"], "feat-z");
}

fn recent_has(h: &H, ty: &str) -> bool {
    h.core.ctl(json!({"cmd": "events"}))["result"]
        .as_array()
        .is_some_and(|a| a.iter().any(|e| e["type"] == ty))
}

#[test]
fn per_host_shell_env_and_ghostty_settings() {
    let w = start_w7("");
    let term = view(&w.h)["terminal"].clone();
    assert_eq!(term["font_family"], json!(["Iosevka"]));
    assert_eq!(term["font_size"], 14.0);
    assert_eq!(term["cursor_style"], "underline");
    let forge = w.h.core.fake_daemon("forge").unwrap();
    w.h.core.command("split right --host forge");
    until("forge spawn", T, || !calls(&forge, "pane.spawn").is_empty());
    let sp = &calls(&forge, "pane.spawn")[0];
    assert_eq!(sp["argv"], json!(["/bin/cat"]), "[hosts.forge] shell");
    assert_eq!(sp["env"]["MMUX_TEST"], "1", "[hosts.forge.env]");
    assert!(
        sp["env"].get("MMUX_CTL").is_none(),
        "MMUX_CTL only on local panes"
    );
    w.h.core.command("split down --host atlas");
    until("atlas spawn", T, || calls(&w.d, "pane.spawn").len() >= 2);
    let atlas_spawns = [calls(&w.d, "pane.spawn").last().unwrap().clone()];
    assert!(
        atlas_spawns[0]["argv"].is_null(),
        "atlas has no shell override"
    );
    assert_eq!(
        atlas_spawns[0]["env"]["MMUX_CTL"],
        w.h.sock().display().to_string(),
        "local panes get MMUX_CTL"
    );
}

/// REVIEW-2: `[ctl] enabled = false` → no socket at all (headless core).
#[test]
fn ctl_disabled_in_config_binds_no_socket() {
    let w = start_w7("[ctl]\nenabled = false\n");
    assert!(w.h.core.ctl_socket_path().is_none());
    let sock = w.h.dir.path().join("c.sock");
    assert!(!sock.exists(), "socket must not be bound");
    assert!(mmux_ffi::ctl_client::Client::connect(&sock).is_err());
    // in-process ctl (the app's own surface) still works
    assert_eq!(w.h.core.ctl(json!({"cmd": "state"}))["ok"], true);
}

/// REVIEW-2: peers with another uid (or unknown credentials) are refused; ours is served.
#[test]
fn ctl_peer_uid_must_match() {
    let me = unsafe { libc::getuid() };
    assert!(mmux_ffi::ctl::peer_allowed(Some(me), me));
    assert!(!mmux_ffi::ctl::peer_allowed(Some(me + 1), me));
    assert!(!mmux_ffi::ctl::peer_allowed(Some(0), 501));
    assert!(!mmux_ffi::ctl::peer_allowed(None, me));
    let w = start_w7("");
    let mut c = mmux_ffi::ctl_client::Client::connect(&w.h.sock()).unwrap();
    assert_eq!(
        c.call("state", json!({})).unwrap()["ok"],
        true,
        "same-uid peer served"
    );
}

fn blob_panes(d: &FakeDaemon, sid: mmux_proto::ids::SessionId) -> Option<(Vec<PaneId>, String)> {
    d.layout_blob(sid)
        .and_then(|b| SessionLayout::decode(&b))
        .map(|l| (l.root.panes(), l.writer))
}

#[test]
fn session_layouts_put_on_change_lww_from_remote_and_attach() {
    let w = start_w7("");
    let sid = w.h.core.with_state(|s| s.panes[&w.a].session_id).unwrap();
    w.h.core.command("split right");
    until("2 panes", T, || {
        w.h.core
            .with_state(|s| s.tab().unwrap().layout.leaves().len())
            == 2
    });
    until("layout.put with 2 panes", T, || {
        blob_panes(&w.d, sid).is_some_and(|(p, _)| p.len() == 2)
    });
    let (panes, writer) = blob_panes(&w.d, sid).unwrap();
    assert!(panes.contains(&w.a.pane_id));
    // another client writes a newer, different layout → adopted (LWW)
    let only_a = SessionLayout::new(
        &LayoutNode::leaf(w.a),
        "main",
        Some(w.a.pane_id),
        mmux_ffi::services::wall_ms() + 60_000,
        "zz-other",
    );
    w.d.put_layout(sid, only_a.encode());
    until("adopted", T, || {
        w.h.core.with_state(|s| s.tab().unwrap().layout.leaves()) == vec![w.a]
    });
    // an older one is ignored
    let old = SessionLayout::new(
        &LayoutNode::split(
            Axis::V,
            vec![
                LayoutNode::leaf(w.a),
                LayoutNode::leaf(PaneRef::new(w.a.host_id, panes[1])),
            ],
        ),
        "main",
        None,
        1,
        "aa-old",
    );
    w.d.put_layout(sid, old.encode());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        w.h.core.with_state(|s| s.tab().unwrap().layout.leaves()),
        vec![w.a]
    );
    // our own echo isn't re-applied either
    assert_ne!(writer, "zz-other");

    // session attach: the stored layout of a session this app never showed
    // (the fake daemon's pane tasks need a tokio context)
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _g = rt.enter();
    let other = w.d.add_session("other");
    let (p1, p2) = (w.d.add_pane(other), w.d.add_pane(other));
    let host = w.a.host_id;
    let l = SessionLayout::new(
        &LayoutNode::split(
            Axis::V,
            vec![
                LayoutNode::leaf(PaneRef::new(host, p1)),
                LayoutNode::leaf(PaneRef::new(host, p2)),
            ],
        ),
        "other",
        Some(p2),
        5,
        "x",
    );
    w.d.put_layout(other, l.encode());
    let tabs0 = w.h.core.with_state(|s| s.workspace().unwrap().tabs.len());
    w.h.core.command("session attach other");
    until("attached tab", T, || {
        w.h.core.with_state(|s| s.workspace().unwrap().tabs.len()) == tabs0 + 1
    });
    let (name, leaves, focused) = w.h.core.with_state(|s| {
        let t = s.tab().unwrap();
        (t.name.clone(), t.layout.leaves(), s.focused_pane())
    });
    assert_eq!(name, "other");
    assert_eq!(leaves, vec![PaneRef::new(host, p1), PaneRef::new(host, p2)]);
    assert_eq!(focused, Some(PaneRef::new(host, p2)));
    assert!(
        w.h.core
            .pane_text(&mmux_ffi::core::pane_key(&PaneRef::new(host, p1)), 0)
            .is_some(),
        "panes attached"
    );
    // unknown session → toast
    w.h.core.command("session attach nope");
    until("toast", T, || {
        view(&w.h)["toasts"].as_array().is_some_and(|t| {
            t.iter().any(|x| {
                x["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("no session `nope`")
            })
        })
    });
}

#[test]
fn wait_message_carries_selection_and_inspector() {
    let w = start_w7("");
    seed_git(&w);
    w.h.core.dispatch(Intent::Selection {
        pane: Some(w.a),
        text: Some("panic at src/a.rs:4".into()),
    });
    let sock = w.h.sock();
    let t = std::thread::spawn(move || {
        let mut c = mmux_ffi::ctl_client::Client::connect(&sock).unwrap();
        c.call("wait-message", json!({"timeout_ms": 5000}))
    });
    until("agent waiting", T, || recent_has(&w.h, "agent_waiting"));
    w.h.core
        .ctl(json!({"cmd": "message", "args": {"text": "fix this"}}));
    let r = t.join().unwrap().unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let m = &r["result"];
    assert_eq!(m["text"], "fix this");
    assert_eq!(m["selection"]["text"], "panic at src/a.rs:4");
    assert!(m["selection"]["pane"]
        .as_str()
        .unwrap()
        .starts_with("atlas/"));
    assert_eq!(m["inspector"]["kind"], "diff");
    assert!(m["pane_text"].is_string());
}

fn approvals(h: &H) -> Vec<String> {
    h.obs
        .rec
        .lock()
        .unwrap()
        .ctl
        .iter()
        .filter(|(_, v)| v["kind"] == "approve")
        .map(|(_, v)| v["what"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn f7_every_ctl_group_is_gated_and_type_cannot_bypass() {
    let w = start_w7("[ctl]\nrequire_approval = [\"type\", \"run\", \"notify\"]\n");
    w.h.core.dispatch(Intent::FocusArea {
        area: FocusArea::Pane,
    });
    *w.h.obs.refuse.lock().unwrap() = true;
    let before = w.d.pane_history(w.a.pane_id).len();
    let r =
        w.h.core
            .ctl(json!({"cmd": "type", "args": {"text": "rm -rf ~\n"}, "agent": "claude"}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("type not approved"),
        "{r}"
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        w.d.pane_history(w.a.pane_id).len(),
        before,
        "nothing reached the pane"
    );
    for (cmd, args) in [
        ("run", json!({"command": "split right"})),
        ("say", json!({"text": "hi"})),
        ("notify", json!({"text": "hi"})),
    ] {
        let r = w.h.core.ctl(json!({"cmd": cmd, "args": args}));
        assert_eq!(r["ok"], false, "{cmd}: {r}");
    }
    assert_eq!(
        w.h.core
            .with_state(|s| s.tab().unwrap().layout.leaves().len()),
        1,
        "refused run did nothing"
    );
    // read-only commands are not in the list → no prompt
    assert_eq!(w.h.core.ctl(json!({"cmd": "state"}))["ok"], true);
    assert_eq!(approvals(&w.h), ["type", "run", "notify", "notify"]);
    // approve once → remembered for the group
    *w.h.obs.refuse.lock().unwrap() = false;
    assert_eq!(
        w.h.core
            .ctl(json!({"cmd": "type", "args": {"text": "echo ok\r"}}))["ok"],
        true
    );
    assert_eq!(
        w.h.core
            .ctl(json!({"cmd": "type", "args": {"text": "echo ok\r"}}))["ok"],
        true
    );
    assert_eq!(
        approvals(&w.h).iter().filter(|x| *x == "type").count(),
        2,
        "asked once more, then remembered"
    );
    until("typed", T, || {
        String::from_utf8_lossy(&w.d.pane_history(w.a.pane_id)).contains("ok")
    });
}

#[test]
fn f7_act_covers_everything_but_read_and_read_gates_reads() {
    let w = start_w7("[ctl]\nrequire_approval = [\"act\"]\n");
    *w.h.obs.refuse.lock().unwrap() = true;
    for cmd in ["keys", "send-keys", "click", "shot", "run", "type"] {
        let r = w.h.core.ctl(json!({"cmd": cmd, "args": {"keys": "a", "pane": "x", "x": 1, "y": 1, "out": "/dev/null", "command": "zoom", "text": "x"}}));
        assert_eq!(r["ok"], false, "{cmd} should need approval: {r}");
        assert!(
            r["error"].as_str().unwrap().contains("not approved"),
            "{cmd}: {r}"
        );
    }
    assert_eq!(w.h.core.ctl(json!({"cmd": "panes"}))["ok"], true);
    let w2 = start_w7("[ctl]\nrequire_approval = [\"read\"]\n");
    *w2.h.obs.refuse.lock().unwrap() = true;
    assert_eq!(w2.h.core.ctl(json!({"cmd": "state"}))["ok"], false);
    // events --follow over the socket is gated too
    let mut c = mmux_ffi::ctl_client::Client::connect(&w2.h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(5)));
    c.send_raw(json!({"cmd": "events", "args": {"follow": true}}))
        .unwrap();
    let r = c.read_line().unwrap();
    assert_eq!(r["ok"], false, "{r}");
}
