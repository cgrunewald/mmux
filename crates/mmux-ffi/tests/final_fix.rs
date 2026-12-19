//! Final fix round, I/O side (docs/ux/FIXES-final.md, Rust section): the three-hosts
//! fixture driven headless through ctl, like the VM journeys.
mod common;
use common::*;
use std::time::Duration;

use mmux_ffi::{Button, MouseInput, MouseKind};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(5);

fn ctl(h: &H, cmd: &str, args: Value) -> Value {
    h.core.ctl(json!({"cmd": cmd, "args": args}))
}

fn ok(h: &H, cmd: &str, args: Value) -> Value {
    let r = ctl(h, cmd, args.clone());
    assert_eq!(r["ok"], true, "{cmd} {args}: {r}");
    r["result"].clone()
}

fn content(h: &H) -> Value {
    view(h)["inspector"]["content"].clone()
}

fn select_tab(h: &H, title: &str) {
    let i = view(h)["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .position(|t| t["title"] == title)
        .unwrap_or_else(|| panic!("no tab {title}"));
    h.core
        .dispatch(mmux_model::Intent::InspectorSelect { index: i });
}

// ------------------------------------------------------------------ B1 / m2

#[test]
fn b1_fixture_git_actions_work_on_the_changes_tab() {
    let h = fixture();
    select_tab(&h, "Changes");
    until("live diff", T, || content(&h)["type"] == "diff");
    let c = content(&h);
    assert_eq!(c["summary"], "2 files · +14 −3", "fixture line counts kept");
    let hunk = c["files"][0]["hunks"][0]["stage_id"]
        .as_str()
        .unwrap()
        .to_string();
    // stage a hunk → it leaves the unstaged diff, no error toast
    h.core.click(&hunk, 1);
    until("hunk staged", T, || {
        content(&h)["files"][0]["hunks"].as_array().map(|v| v.len()) == Some(1)
    });
    assert!(
        view(&h)["toasts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["level"] != "error"),
        "{}",
        view(&h)["toasts"]
    );
    // stage all → the staged diff with Unstage all
    h.core.click("insp.diff.stage_all", 1);
    until("staged view", T, || content(&h)["staged"] == true);
    assert_eq!(content(&h)["unstage_all_id"], "insp.diff.unstage_all");
    h.core.click("insp.diff.unstage_all", 1);
    until("unstaged again", T, || {
        content(&h)["staged"] == false
            && content(&h)["files"].as_array().map(|f| f.len()) == Some(2)
    });
    // ctl run of a git command answers ok (it works now)
    ok(&h, "run", json!({"command": "git discard hunk"}));
    // hunk click opens nvim on atlas
    let hid = content(&h)["files"][0]["hunks"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.core.click(&hid, 1);
    let d = h.core.fake_daemon("atlas").unwrap();
    until("nvim.open", T, || {
        !d.svc.lock().unwrap().calls_to("nvim.open").is_empty()
    });
}

#[test]
fn m2_changes_for_a_pane_outside_a_worktree_is_quiet() {
    let h = fixture();
    // focus the forge bench pane (cwd ~/src/mmux, no fixture diff)
    let forge = h
        .core
        .with_state(|s| {
            s.panes
                .keys()
                .copied()
                .find(|p| s.host_name(p.host_id) == "forge")
        })
        .unwrap();
    h.core.dispatch(mmux_model::Intent::Focus { pane: forge });
    select_tab(&h, "Changes");
    until("follow forge", T, || {
        content(&h)["type"] == "diff"
            && content(&h)["header"]
                .as_str()
                .is_some_and(|s| s.starts_with("forge"))
    });
    assert_eq!(content(&h)["summary"], "No changes");
}

// ------------------------------------------------------------------ M9 / m1

#[test]
fn m9_pr_and_log_tabs_load_and_m1_picker_file_opens() {
    let h = fixture();
    select_tab(&h, "PR #14");
    until("pr body", T, || content(&h)["type"] == "text");
    assert!(content(&h)["text"]
        .as_str()
        .unwrap()
        .contains("fan out frames"));
    select_tab(&h, "log");
    until("log body", T, || content(&h)["type"] == "text");
    assert!(content(&h)["text"].as_str().unwrap().contains("mmuxd"));
    // picker → design.md on forge
    ok(
        &h,
        "run",
        json!({"command": "inspector open file forge:~/src/ledger-api/docs/design.md"}),
    );
    until("design.md", T, || content(&h)["type"] == "text");
    assert!(content(&h)["text"]
        .as_str()
        .unwrap()
        .contains("Invoices v2"));
}

// ------------------------------------------------------------------ M5 / M6

#[test]
fn m5_run_errors_are_ok_false() {
    let h = fixture();
    let r = ctl(&h, "run", json!({"command": "bogus-command --x"}));
    assert_eq!(r["ok"], false, "{r}");
    let r = ctl(
        &h,
        "run",
        json!({"command": "split right --host nosuchhost"}),
    );
    assert_eq!(r["ok"], false);
    assert!(r["error"].as_str().unwrap().contains("nosuchhost"));
    // a good command is still ok
    ok(&h, "run", json!({"command": "workspace 2"}));
}

#[test]
fn m6_state_after_reports_the_new_pane_and_tab() {
    let h = fixture();
    let before = ok(&h, "state", json!({"path": "focused_pane"}));
    // ⌃S c is New session: the daemon creates it, then its tab opens
    ok(&h, "keys", json!({"keys": "<C-s>c"}));
    let mut tab = json!(null);
    for _ in 0..100 {
        tab = ok(&h, "state", json!({"path": "view.windows.0.tabs"}));
        if tab.as_array().is_some_and(|t| t.len() == 2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(tab.as_array().map(|t| t.len()), Some(2), "{tab}");
    let r = ok(&h, "keys", json!({"keys": "<C-s>\\"}));
    let p = r["state_after"]["pane"].as_str().unwrap().to_string();
    assert_ne!(Some(p.as_str()), before.as_str());
    assert!(!p.is_empty());
}

#[test]
fn m6_type_hit_names_the_receiver() {
    let h = fixture();
    h.core.dispatch(mmux_model::Intent::TextFieldFocus {
        id: Some("sheet.connect.otp".into()),
    });
    let r = ctl(&h, "type", json!({"text": "1"}));
    assert_eq!(r["result"]["hit"], "sheet.connect.otp", "{r}");
    h.core
        .dispatch(mmux_model::Intent::TextFieldFocus { id: None });
    let r = ok(&h, "type", json!({"text": "x"}));
    assert!(r["hit"].as_str().unwrap().starts_with("pane:atlas/"), "{r}");
}

// ------------------------------------------------------------------ M4

#[test]
fn m4_driving_clears_after_the_command_and_say_expires() {
    let h = fixture();
    // hover doesn't claim "opening …"
    ok(&h, "hover", json!({"x": 400.0, "y": 300.0}));
    assert!(view(&h)["status"]["driving"]
        .as_str()
        .unwrap()
        .ends_with("esc to stop"));
    assert!(!view(&h)["status"]["driving"]
        .as_str()
        .unwrap()
        .contains("switching"));
    until("idle", Duration::from_millis(2_500), || {
        view(&h)["driving"].is_null()
    });
    assert!(view(&h)["status"]["driving"].is_null());
    ok(
        &h,
        "say",
        json!({"text": "looking at the bench", "ttl_ms": 200}),
    );
    assert_eq!(view(&h)["status"]["say"], "looking at the bench");
    until("say expires", Duration::from_secs(2), || {
        view(&h)["status"]["say"].is_null()
    });
}

// ------------------------------------------------------------------ approvals / m10

#[test]
fn approve_pre_approves_a_group_in_fixture_mode() {
    let h = fixture();
    ok(&h, "run", json!({"command": "workspace 1"}));
    h.core.dispatch(mmux_model::Intent::ConfigLoaded {
        file: "c.toml".into(),
        text: "[ctl]\nrequire_approval = [\"pointer\"]\n".into(),
    });
    *h.obs.refuse.lock().unwrap() = true; // nobody on screen to approve
    let r = ctl(&h, "click", json!({"x": 400.0, "y": 300.0}));
    assert!(r["error"].as_str().unwrap().contains("not approved"), "{r}");
    ok(&h, "approve", json!({"group": "pointer"}));
    // no approval sheet any more (the UI still refuses the click itself in this harness)
    let n = h
        .obs
        .rec
        .lock()
        .unwrap()
        .ctl
        .iter()
        .filter(|(_, v)| v["kind"] == "approve")
        .count();
    let r = ctl(&h, "click", json!({"x": 400.0, "y": 300.0}));
    assert!(
        !r["error"].as_str().unwrap_or("").contains("not approved"),
        "{r}"
    );
    assert_eq!(
        h.obs
            .rec
            .lock()
            .unwrap()
            .ctl
            .iter()
            .filter(|(_, v)| v["kind"] == "approve")
            .count(),
        n
    );
    *h.obs.refuse.lock().unwrap() = false;
    ok(&h, "click", json!({"x": 400.0, "y": 300.0}));
    assert!(h.core.with_state(|s| s
        .active
        .config
        .ctl
        .require_approval
        .contains(&"pointer".to_string())));
}

#[test]
fn m10_bare_host_and_fixture_keys_resolve_panes() {
    let h = fixture();
    let r = ok(&h, "read-pane", json!({"pane": "atlas"}));
    assert!(r["text"].as_str().unwrap().contains("cargo test"));
    ok(&h, "read-pane", json!({"pane": "bench"}));
    ok(&h, "read-pane", json!({"pane": "focused"}));
    let r = ctl(&h, "read-pane", json!({"pane": "nosuch"}));
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("host/<pane id prefix>"),
        "{r}"
    );
}

// ------------------------------------------------------------------ M7 / M11

#[test]
fn m7_picker_elements_are_in_the_tree() {
    let h = fixture();
    ok(&h, "run", json!({"command": "inspector picker"}));
    let ids: Vec<String> = ok(&h, "find", json!({"query": "id:picker*"}))
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    assert!(ids.contains(&"picker.input".to_string()), "{ids:?}");
    assert!(ids.contains(&"picker.host:atlas".to_string()), "{ids:?}");
    assert!(ids.iter().any(|i| i == "picker.item:0"));
}

#[test]
fn m11_clicking_a_session_without_a_pane_opens_it() {
    let h = fixture();
    h.core.click("sidebar.session:migrate invoices", 1);
    until("attached", T, || {
        view(&h)["windows"][0]["panes"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
            && h.core.with_state(|s| s.ws_index()) == "2"
    });
    let p = &view(&h)["windows"][0]["panes"][0];
    assert_eq!(p["header"]["machine"], "forge");
    // workspace 3 (no session panes yet) shows the empty state
    ok(&h, "run", json!({"command": "workspace 3"}));
    assert!(view(&h)["windows"][0]["empty"]["title"]
        .as_str()
        .unwrap()
        .starts_with("No panes in"));
}

// ------------------------------------------------------------------ M13 / m6

#[test]
fn m13_prefix_in_the_palette_looks_the_key_up() {
    let h = fixture();
    ok(&h, "keys", json!({"keys": "<D-k>"}));
    let r = ok(&h, "keys", json!({"keys": "<C-s>h"}));
    assert_eq!(r["state_after"]["pending_prefix"], Value::Null, "{r}");
    let pal = &view(&h)["palette"];
    assert_eq!(pal["query"], "⌃S h");
    assert!(
        pal["items"][0]["title"]
            .as_str()
            .unwrap()
            .contains("Focus left"),
        "{}",
        pal["items"][0]
    );
    ok(&h, "keys", json!({"keys": "<Esc>"}));
    assert_eq!(ok(&h, "state", json!({"path": "palette.open"})), false);
}

#[test]
fn m6_global_key_and_outside_click_close_the_palette() {
    let h = fixture();
    ok(&h, "keys", json!({"keys": "<D-k>"}));
    ok(&h, "keys", json!({"keys": "<C-A-2>"}));
    assert_eq!(view(&h)["palette"], Value::Null);
    ok(&h, "keys", json!({"keys": "<D-k>"}));
    h.core.mouse_event(&MouseInput {
        window: 1,
        x: 900.0,
        y: 700.0,
        kind: MouseKind::Down,
        button: Button::Left,
        mods: 0,
        click_count: 1,
        dx: 0.0,
        dy: 0.0,
        precise: false,
        synthetic: false,
        element: None,
    });
    assert_eq!(view(&h)["palette"], Value::Null);
}

// ------------------------------------------------------------------ m3

#[test]
fn m3_prod_box_otp_is_six_digits() {
    let h = fixture();
    assert_eq!(view(&h)["connect"]["digits"], 6);
    h.core.dispatch(mmux_model::Intent::ConnectSubmit {
        text: "48abc9".into(),
    });
    assert!(view(&h)["connect"]["error"].as_str().is_some());
    h.core.dispatch(mmux_model::Intent::ConnectSubmit {
        text: "481239".into(),
    });
    // steps advance one at a time (not all at once)
    std::thread::sleep(Duration::from_millis(100));
    let steps = view(&h)["connect"]["steps"].clone();
    assert!(
        steps
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["state"] == "active"),
        "{steps}"
    );
}

// ------------------------------------------------------------------ V1 / V3 / V6

#[test]
fn v1_terminal_colors_follow_the_theme_palette() {
    let h = fixture();
    let red_on = |h: &H| {
        let r = h.obs.rec.lock().unwrap();
        r.frames.iter().rev().find_map(|f| {
            f.lines
                .iter()
                .flat_map(|l| &l.runs)
                .find(|r| r.t == "FAILED")
                .map(|run| f.styles[run.s as usize].fg.clone())
        })
    };
    until("graphite red", T, || {
        red_on(&h).flatten().as_deref() == Some("#f3a0a8")
    });
    h.core.dispatch(mmux_model::Intent::ConfigLoaded {
        file: "c.toml".into(),
        text: "[theme]\nname = \"paper\"\n".into(),
    });
    until("paper red", T, || {
        red_on(&h).flatten().as_deref() == Some("#c63b4c")
    });
}

#[test]
fn v3_nvim_cursor_sits_on_the_buffer_not_the_statusline() {
    let h = fixture();
    let r = ok(&h, "read-pane", json!({"pane": "mbp"}));
    assert_eq!(
        (r["cursor"]["y"].as_u64(), r["cursor"]["x"].as_u64()),
        (Some(6), Some(14)),
        "{r}"
    );
}

#[test]
fn v6_restart_from_the_action_id() {
    let h = fixture();
    ok(&h, "fixture", json!({"switch": "pane-exited"}));
    let p = view(&h)["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["exited"] == true)
        .cloned()
        .unwrap();
    let id = p["actions"][0]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("pane.restart:atlas/"));
    let n0 = view(&h)["windows"][0]["panes"].as_array().unwrap().len();
    h.core.click(&id, 1);
    until("restarted", T, || {
        view(&h)["windows"][0]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["exited"] == false)
    });
    assert_eq!(
        view(&h)["windows"][0]["panes"].as_array().unwrap().len(),
        n0
    );
}

#[test]
fn plugin_switches_chain_without_failing_on_an_already_closed_tab() {
    let h = fixture();
    ok(&h, "fixture", json!({"switch": "plugin-tree"}));
    ok(&h, "fixture", json!({"switch": "plugin-table"}));
    ok(&h, "fixture", json!({"switch": "plugin-form"}));
    assert_eq!(
        ctl(&h, "fixture", json!({"switch": "does-not-exist"}))["ok"],
        false
    );
}

// ------------------------------------------------------------------ Round 2

#[test]
fn r2_small_window_keeps_fixture_panes_usable() {
    let h = fixture();
    h.core.dispatch(mmux_model::Intent::Viewport {
        window: 1,
        w: 700.0,
        h: 450.0,
        cell_w: 7.5,
        cell_h: 18.75,
    });
    let v = view(&h);
    let cols: Vec<u64> = v["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["cols"].as_u64().unwrap())
        .collect();
    eprintln!(
        "cols {cols:?} side {} insp {} area {}",
        v["windows"][0]["sidebar_rect"]["w"],
        v["windows"][0]["inspector_rect"]["w"],
        v["windows"][0]["pane_area"]["w"]
    );
    assert!(
        cols.iter()
            .all(|c| *c >= mmux_model::layout::MIN_COLS as u64),
        "{cols:?}"
    );
}

fn left_down(h: &H, el: &str) {
    h.core.mouse_event(&MouseInput {
        window: 1,
        x: 700.0,
        y: 300.0,
        kind: MouseKind::Down,
        button: Button::Left,
        mods: 0,
        click_count: 1,
        dx: 0.0,
        dy: 0.0,
        precise: false,
        synthetic: false,
        element: Some(el.into()),
    });
    h.core.mouse_event(&MouseInput {
        window: 1,
        x: 700.0,
        y: 300.0,
        kind: MouseKind::Up,
        button: Button::Left,
        mods: 0,
        click_count: 1,
        dx: 0.0,
        dy: 0.0,
        precise: false,
        synthetic: false,
        element: Some(el.into()),
    });
}

#[test]
fn r2_n1_palette_row_click_runs_the_row_and_never_reaches_the_pane() {
    let h = fixture();
    let focus0 = ok(&h, "state", json!({"path": "focused_pane"}));
    ok(&h, "keys", json!({"keys": "<D-k>"}));
    ok(&h, "type", json!({"text": "zoom"}));
    left_down(&h, "palette.item:0");
    assert_eq!(view(&h)["palette"], Value::Null, "palette closed");
    assert_eq!(
        ok(&h, "state", json!({"path": "focused_pane"})),
        focus0,
        "focus did not move to the pane under the row"
    );
    assert_eq!(view(&h)["status"]["zoomed"], true, "{}", view(&h)["status"]);
}

#[test]
fn r2_m6_session_click_state_after_has_the_attached_pane() {
    let h = fixture();
    // ctl click (refused by the harness UI) → drive the same path directly, then read state_after
    *h.obs.refuse.lock().unwrap() = false;
    h.core.click("sidebar.session:migrate invoices", 1);
    let r = ok(&h, "state", json!({}));
    let _ = r;
    let r = ok(&h, "run", json!({"command": "workspace 2"}));
    assert!(
        r["state_after"]["pane"]
            .as_str()
            .is_some_and(|p| p.starts_with("forge/")),
        "{r}"
    );
}

#[test]
fn r2_n4_hunk_single_click_keeps_the_diff_keys() {
    let h = fixture();
    select_tab(&h, "Changes");
    until("live diff", T, || content(&h)["type"] == "diff");
    let n0 = content(&h)["files"][0]["hunks"].as_array().unwrap().len();
    h.core.dispatch(mmux_model::Intent::FocusArea {
        area: mmux_model::store::FocusArea::Inspector("diff".into()),
    });
    let hid = content(&h)["files"][0]["hunks"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.core.click(&hid, 1);
    let d = h.core.fake_daemon("atlas").unwrap();
    until("nvim.open", T, || {
        !d.svc.lock().unwrap().calls_to("nvim.open").is_empty()
    });
    // the nvim pane lands asynchronously; a ctl reply after it settles agrees with the state
    let r = ok(&h, "state", json!({"path": "focus"}));
    std::thread::sleep(Duration::from_millis(300));
    let f = ok(&h, "state", json!({"path": "focus"}));
    assert!(f.as_str().unwrap().starts_with("inspector"), "focus {f}");
    assert_eq!(r, f);
    ok(&h, "keys", json!({"keys": "s"}));
    until("hunk staged by `s`", T, || {
        content(&h)["files"][0]["hunks"].as_array().map(|v| v.len()) == Some(n0 - 1)
    });
}

#[test]
fn r2_n3_prefix_inside_a_prompt_is_a_chord_not_text() {
    let h = fixture();
    ok(&h, "keys", json!({"keys": "<C-s>,"}));
    assert_eq!(view(&h)["palette"]["mode"], "prompt");
    ok(&h, "keys", json!({"keys": "<C-s>"}));
    assert_eq!(view(&h)["palette"], Value::Null, "prompt closed");
    assert!(
        view(&h)["status"]["pending_prefix"].is_string()
            || ok(&h, "state", json!({"path": "pending_prefix"})).is_string(),
        "prefix armed"
    );
    ok(&h, "keys", json!({"keys": ","}));
    ok(&h, "type", json!({"text": "build"}));
    assert_eq!(view(&h)["palette"]["query"], "build");
}

#[test]
fn r2_n8_approve_rejects_an_unknown_group() {
    let h = fixture();
    let r = ctl(&h, "approve", json!({"group": "bogus"}));
    assert_eq!(r["ok"], false);
    assert!(r["error"]
        .as_str()
        .unwrap()
        .contains("unknown approval group"));
}

#[test]
fn r2_n9_signed_out_host_click_reopens_its_connect_sheet() {
    let h = fixture();
    assert!(!view(&h)["connect"].is_null());
    h.core.dispatch(mmux_model::Intent::ConnectCancel);
    assert!(view(&h)["connect"].is_null());
    h.core.click("sidebar.host:prod-box", 1);
    assert_eq!(view(&h)["connect"]["host"], "prod-box");
    h.core.dispatch(mmux_model::Intent::ConnectSubmit {
        text: "481239".into(),
    });
    until("prod-box connects", Duration::from_secs(8), || {
        view(&h)["sidebar"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "prod-box" && x["off"] == false)
    });
}

#[test]
fn r2_m2_clean_worktree_says_no_changes_without_stage_all() {
    let h = fixture();
    let forge = h
        .core
        .with_state(|s| {
            s.panes
                .keys()
                .copied()
                .find(|p| s.host_name(p.host_id) == "forge")
        })
        .unwrap();
    h.core.dispatch(mmux_model::Intent::Focus { pane: forge });
    select_tab(&h, "Changes");
    until("forge diff", T, || {
        content(&h)["type"] == "diff"
            && content(&h)["header"]
                .as_str()
                .is_some_and(|s| s.starts_with("forge"))
    });
    assert_eq!(content(&h)["summary"], "No changes");
    assert_eq!(content(&h)["stage_all_id"], "");
    assert!(ok(&h, "find", json!({"query": "id:insp.diff.stage_all"}))
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn r2_n13_new_panes_have_a_cwd_and_n16_reload_answers() {
    let h = fixture();
    ok(&h, "keys", json!({"keys": "<C-s>\\"}));
    let p = ok(&h, "state", json!({"path": "focused_pane"}));
    // the new pane's cwd comes with its first pane update from the host, not with the split (#33: on a busy
    // runner it wasn't there yet): wait for it, with the load cap
    let cwd = || h.core.with_state(|s| s.focused_info().map(|i| i.cwd.clone())).unwrap_or_default();
    until(&format!("new pane {p} has a cwd"), mmux_testkit::CAP, || !cwd().is_empty());
    ok(&h, "run", json!({"command": "reload-config"}));
    until("reload toast", T, || {
        view(&h)["toasts"].as_array().unwrap().iter().any(|t| {
            t["text"].as_str().unwrap_or("").contains("config")
                || t["text"].as_str().unwrap_or("").contains("toml")
        })
    });
}

// ================================================================== Round 3

#[test]
fn r3_n13_session_click_pane_starts_in_the_session_worktree_on_its_branch() {
    let h = fixture();
    h.core.click("sidebar.session:migrate invoices", 1);
    until("attached", T, || {
        h.core.with_state(|s| {
            s.focused_info()
                .is_some_and(|i| i.session_name.as_deref() == Some("migrate invoices"))
        })
    });
    let info = h.core.with_state(|s| s.focused_info().cloned()).unwrap();
    assert_eq!(info.cwd, "~/src/ledger-api.worktrees/chore-invoices-v2");
    assert_eq!(info.branch.as_deref(), Some("chore/invoices-v2"));
    let p = &view(&h)["windows"][0]["panes"][0]["header"];
    assert_eq!(
        p["cwd"], "~/src/ledger-api.worktrees/chore-invoices-v2",
        "{p}"
    );
}

#[test]
fn r3_n18_new_worktree_path_is_home_relative_without_dotdot() {
    let h = fixture();
    // from the atlas pane (repo ~/src/mmux): sibling `.worktrees` dir, no `..`
    ok(
        &h,
        "run",
        json!({"command": "worktree new --branch feat/qa-x"}),
    );
    until("new pane", T, || {
        h.core.with_state(|s| {
            s.focused_info()
                .is_some_and(|i| i.branch.as_deref() == Some("feat/qa-x"))
        })
    });
    let hdr = view(&h)["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["focused"] == true)
        .unwrap()["header"]
        .clone();
    assert_eq!(hdr["cwd"], "~/src/mmux.worktrees/feat/qa-x", "{hdr}");
    // from a pane in `~` (no repo): a clear refusal, no `~/../~.worktrees` pane
    let h = fixture();
    h.core.command("split right --host forge"); // other host than the focused pane → no inherited cwd
    until("home pane", T, || {
        h.core
            .with_state(|s| s.focused_info().is_some_and(|i| i.cwd == "~"))
    });
    let tabs = h.core.with_state(|s| s.workspace().unwrap().tabs.len());
    h.core.command("worktree new --branch feat/qa-y");
    until("refused", T, || {
        view(&h)["toasts"].as_array().unwrap().iter().any(|t| {
            t["text"]
                .as_str()
                .unwrap_or("")
                .contains("not a git repository")
        })
    });
    assert_eq!(
        h.core.with_state(|s| s.workspace().unwrap().tabs.len()),
        tabs
    );
}

/// No tab bar: a second view of the same session is reached by clicking its sidebar row again.
#[test]
fn clicking_the_active_session_row_again_steps_to_its_other_view() {
    use mmux_model::store::{Intent, PaneInfo};
    let h = fixture();
    let (first, name) = h.core.with_state(|s| {
        let p = s.focused_pane().unwrap();
        (p, s.panes.get(&p).and_then(|i| i.session_name.clone()).expect("fixture pane has a session"))
    });
    ok(&h, "run", json!({"command": "tab new"}));
    until("second view", T, || h.core.with_state(|s| s.focused_pane().is_some_and(|p| p != first)));
    let second = h.core.with_state(|s| s.focused_pane().unwrap());
    let mut info = h.core.with_state(|s| s.panes.get(&second).cloned().unwrap_or_default());
    info.session_name = Some(name.clone());
    h.core.dispatch(Intent::PaneUpdate { pane: second, info: PaneInfo { pane: Some(second), ..info } });
    let row = format!("sidebar.session:{name}");
    h.core.click(&row, 1);
    until("back on the first view", T, || h.core.with_state(|s| s.focused_pane() == Some(first)));
    h.core.click(&row, 1);
    until("on to the second view", T, || h.core.with_state(|s| s.focused_pane() == Some(second)));
}

#[test]
fn sidebar_wheel_routes_rows_and_background_without_stealing_overlays() {
    let h = fixture();
    h.core.viewport(1, 1000.0, 180.0, 8.0, 16.0, 1.0);
    let scroll = || view(&h)["windows"][0]["sidebar_scroll"].clone();
    let before = scroll();
    let mut wheel = MouseInput {
        window: 1,
        x: 50.0,
        y: 80.0,
        kind: MouseKind::Scroll,
        button: Button::Left,
        mods: 0,
        click_count: 1,
        dx: 0.0,
        dy: -1000.0,
        precise: true,
        synthetic: true,
        element: Some("palette.item:0".into()),
    };
    h.core.mouse_event(&wheel);
    assert_eq!(scroll(), before);
    wheel.element = Some("sidebar.ws:1".into());
    h.core.mouse_event(&wheel);
    assert!(scroll()["offset"].as_f64().unwrap() > 0.0);
    assert_eq!(scroll()["offset"], before["max_offset"]);
    wheel.element = Some("sidebar".into());
    wheel.dy = 1000.0;
    h.core.mouse_event(&wheel);
    assert_eq!(scroll()["offset"], 0.0);
}
