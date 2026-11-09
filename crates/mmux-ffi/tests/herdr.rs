//! h13: herdr in the core. A fixture core (three-hosts.json) + the Pixel HQ home (a temp copy of
//! mmux-herdr/tests/fixtures/px-home; never ~/.config): spaces = sessions, frames over the C ABI, a click on a
//! space row focuses that session, `herdr layout|theme` commands.

mod common;

use std::ffi::{CStr, CString};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use mmux_ffi::herdr::{self, Running, StartOptions};
use mmux_herdr::{HerdrData, MonoMeasure};
use serde_json::{json, Value};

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

fn px_home(h: &H) -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr/tests/fixtures/px-home");
    let dst = h.dir.path().join("herdr-home");
    copy_dir(&src, &dst);
    dst.display().to_string()
}

fn start_px(h: &H) -> Arc<Running> {
    let opts = StartOptions {
        home: Some(px_home(h)),
        layout: Some("pixel-hq".into()),
        ..Default::default()
    };
    // offline: Pixel HQ's update check would reach GitHub and toast
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    herdr::start(&h.core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
    let r = herdr::running(&h.core).expect("running");
    r.handle.input(mmux_herdr::Input::Resize {
        w: 1440.0,
        h: 900.0,
        scale: 2.0,
    });
    r
}

fn frame(r: &Running, now: u64) -> Value {
    // a debug-build frame can miss the 50 ms budget; the late one arrives with the next call
    for _ in 0..200 {
        if let Some(j) = r.frame_json(now) {
            return serde_json::from_str(&j).unwrap();
        }
    }
    panic!("no frame")
}

fn sessions(h: &H) -> Vec<(String, String)> {
    h.core.with_state(|a| {
        a.sessions
            .iter()
            .map(|s| (s.id.to_string(), s.name.clone()))
            .collect()
    })
}

fn active_space(r: &Running) -> Option<String> {
    r.bridge
        .snapshot()
        .spaces
        .iter()
        .find(|s| s["active"] == true)
        .and_then(|s| s["name"].as_str().map(str::to_string))
}

fn active_id(r: &Running) -> Option<String> {
    r.bridge
        .snapshot()
        .spaces
        .iter()
        .find(|s| s["active"] == true)
        .and_then(|s| s["id"].as_str().map(str::to_string))
}

#[test]
fn spaces_are_sessions() {
    let h = fixture();
    until("sessions", Duration::from_secs(10), || {
        sessions(&h).len() >= 3
    });
    let r = start_px(&h);
    let snap = r.bridge.snapshot();
    let want = sessions(&h);
    let got: Vec<(String, String)> = snap
        .spaces
        .iter()
        .map(|s| {
            (
                s["id"].as_str().unwrap().to_string(),
                s["name"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(got, want, "one space per session, in order");
    for (i, s) in snap.spaces.iter().enumerate() {
        assert_eq!(s["index"], i + 1);
        let tabs = s["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 1, "one tab per space");
        // creation-ordered, no session-id digits (Threads sorts tabs by the number in their id)
        assert_eq!(tabs[0]["id"], format!("tab{}", i + 1));
    }
    // panes: key ids, t<n> addresses, every pane's tab is a space's tab
    let tabs: Vec<String> = snap
        .spaces
        .iter()
        .map(|s| s["tabs"][0]["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!snap.panes.is_empty());
    for p in &snap.panes {
        let key = p["pane"].as_str().unwrap();
        assert!(key.contains('/'), "pane id = <host>/<pane>: {key}");
        let addr = p["terminal"].as_str().unwrap();
        assert!(
            addr.rsplit('/').next().unwrap().starts_with('t'),
            "address t<n>: {addr}"
        );
        assert!(
            tabs.iter().any(|t| p["tab"] == t.as_str()),
            "pane tab {} is a space tab",
            p["tab"]
        );
        assert!(
            p["status"].is_null()
                || ["working", "blocked", "done", "idle"].contains(&p["status"].as_str().unwrap()),
            "status: an agent's word or null"
        );
    }
    // the focused pane's space is active and its tab carries the split tree
    let active: Vec<&Value> = snap.spaces.iter().filter(|s| s["active"] == true).collect();
    assert_eq!(active.len(), 1, "one active space");
    assert!(active[0]["tabs"][0]["tree"]["root"].is_object());
    assert_eq!(snap.focused.as_ref().unwrap()["space"], active[0]["id"]);
}

#[test]
fn frames_over_json_and_a_space_click_focuses_that_session() {
    let h = fixture();
    until("sessions", Duration::from_secs(10), || {
        sessions(&h).len() >= 3
    });
    let r = start_px(&h);
    let f = frame(&r, 16);
    assert_eq!(f["layout"], "pixel-hq");
    let items = f["items"].as_array().unwrap();
    let slots: Vec<&Value> = items
        .iter()
        .filter(|i| i["t"] == "slot" && i["slot"]["kind"] == "pane")
        .collect();
    assert!(
        !slots.is_empty(),
        "pane slots: {}",
        &f.to_string()[..2000.min(f.to_string().len())]
    );
    assert!(slots[0]["slot"]["padding"].is_array(), "padding [v,h]");
    // svg items carry ids; each id's paths come once in `svgs`
    let svg_ids: Vec<u64> = items
        .iter()
        .filter(|i| i["t"] == "svg")
        .filter_map(|i| i["svg_id"].as_u64())
        .collect();
    assert!(!svg_ids.is_empty(), "pixel hq draws icons");
    for id in &svg_ids {
        assert!(f["svgs"][id.to_string()].is_object(), "svg {id} sent");
    }
    let f2 = frame(&r, 32);
    assert!(
        f2["svgs"].as_object().unwrap().is_empty(),
        "nothing re-sent"
    );
    r.resend_svgs();
    let f3 = frame(&r, 48);
    assert!(!f3["svgs"].as_object().unwrap().is_empty(), "resend_svgs");
    assert!(
        f["diags"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["level"] != "error"),
        "no error diags: {}",
        f["diags"]
    );

    // click the topmost space row that is not the active one (lower rows can sit under the agents panel)
    let before = active_space(&r).expect("an active space");
    let mut rows = Vec::new();
    for sp in r.bridge.snapshot().spaces {
        if sp["active"] == true || sp["tabs"][0]["panes"].as_u64().unwrap_or(0) == 0 {
            continue;
        }
        let id = sp["id"].as_str().unwrap().to_string();
        let q = id.clone();
        let rr = r
            .handle
            .call(
                move |e| e.element_rect("company-spaces", &format!("space-{q}")),
                None,
            )
            .flatten();
        if let Some(rr) = rr {
            rows.push((rr, id, sp["name"].as_str().unwrap().to_string()));
        }
    }
    rows.sort_by(|a, b| a.0.y.partial_cmp(&b.0.y).unwrap());
    let (rect, id, name) = rows.into_iter().next().expect("another space row drawn");
    let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    for ev in [
        json!({"t": "mouse_move", "v": {"x": x, "y": y, "mods": {}}}),
        json!({"t": "mouse_down", "v": {"x": x, "y": y, "button": 0, "clicks": 1, "mods": {}}}),
        json!({"t": "mouse_up", "v": {"x": x, "y": y, "button": 0, "mods": {}}}),
    ] {
        let fx = r.input_json(&ev.to_string()).expect("input");
        assert!(fx.starts_with('['));
    }
    let mut now = 64;
    until(
        &format!("space {name} active (was {before})"),
        Duration::from_secs(10),
        || {
            now += 16;
            let _ = r.frame_json(now);
            active_id(&r).as_deref() == Some(id.as_str())
        },
    );
    assert!(h.core.with_state(|a| a.focused_info().is_some_and(|p| p
        .session_id
        .map(|s| s.to_string())
        .as_deref()
        == Some(id.as_str()))));
}

#[test]
fn herdr_commands_switch_layout_and_theme() {
    let h = fixture();
    until("sessions", Duration::from_secs(10), || {
        sessions(&h).len() >= 3
    });
    let r = start_px(&h);
    let state = |r: &Running| serde_json::from_str::<Value>(&r.state_json()).unwrap();
    assert_eq!(state(&r)["layout"], "pixel-hq");
    h.core.command("herdr theme paper");
    until("theme paper", Duration::from_secs(5), || {
        state(&r)["theme"] == "paper"
    });
    h.core.command("herdr layout off");
    until("layout off", Duration::from_secs(5), || {
        state(&r)["layout"].is_null()
    });
    let f = frame(&r, 16);
    assert!(
        f["items"].as_array().unwrap().is_empty(),
        "off draws nothing"
    );
    h.core.command("herdr layout mmux");
    until("layout mmux", Duration::from_secs(5), || {
        state(&r)["layout"] == "mmux"
    });
    // remembered for the next start: the home's picks.json (shared with `mmux herdr use|theme`)
    let prefs: Value = serde_json::from_str(
        &std::fs::read_to_string(r.home.join(herdr::PICKS_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(prefs["layout"], "mmux");
    assert_eq!(prefs["theme"], "paper");
    h.core.command("herdr layout no-such-layout");
    until("error toast", Duration::from_secs(5), || {
        h.obs
            .rec
            .lock()
            .unwrap()
            .toasts
            .iter()
            .any(|t| t.to_string().contains("herdr layout"))
    });
    assert_eq!(
        state(&r)["layout"],
        "mmux",
        "a bad layout keeps the current one"
    );
    herdr::stop(&h.core);
    assert!(herdr::running(&h.core).is_none());
}

#[test]
fn unmapped_verbs_err_and_mapped_ones_run() {
    let h = fixture();
    until("sessions", Duration::from_secs(10), || {
        sessions(&h).len() >= 3
    });
    let r = start_px(&h);
    assert!(r.bridge.run("session move", json!({})).is_err());
    assert!(r.bridge.run("terminal search", json!({})).is_err());
    assert!(r
        .bridge
        .run("split", json!({"direction": "sideways"}))
        .is_err());
    let target = r
        .bridge
        .snapshot()
        .spaces
        .iter()
        .find(|s| s["active"] != true)
        .cloned()
        .unwrap();
    r.bridge
        .run("session select", json!({"id": target["id"]}))
        .unwrap();
    until("selected", Duration::from_secs(10), || {
        active_id(&r).as_deref() == target["id"].as_str()
    });
    // `tab<n>` ids route back to their session (mods select tabs by the id they were given)
    let other = r
        .bridge
        .snapshot()
        .spaces
        .iter()
        .find(|s| s["active"] != true)
        .cloned()
        .unwrap();
    let tab = other["tabs"][0]["id"].as_str().unwrap().to_string();
    assert!(tab.starts_with("tab"), "{tab}");
    r.bridge.run("tab select", json!({ "id": tab })).unwrap();
    until("tab selected", Duration::from_secs(10), || {
        active_id(&r).as_deref() == other["id"].as_str()
    });
    let again = r.bridge.snapshot();
    let same = again.spaces.iter().find(|s| s["id"] == other["id"]).unwrap();
    assert_eq!(same["tabs"][0]["id"], tab.as_str(), "tab ids stay put across snapshots");
}

fn noop_observer() -> mmux_ffi::capi::MmuxObserver {
    mmux_ffi::capi::MmuxObserver {
        ctx: std::ptr::null_mut(),
        on_state: None,
        on_pane_frame: None,
        on_ctl_request: None,
        on_toast: None,
        on_open_url: None,
        release: None,
    }
}

#[test]
fn c_abi_round_trip() {
    let h = fixture();
    until("sessions", Duration::from_secs(10), || {
        sessions(&h).len() >= 3
    });
    let home = px_home(&h);
    let dir = tempfile::tempdir().unwrap();
    let mode =
        CString::new(json!({"mode": "fixture", "path": fixture_path(), "ctl": false}).to_string())
            .unwrap();
    let cfg = CString::new(dir.path().join("cfg").display().to_string()).unwrap();
    let data = CString::new(dir.path().join("data").display().to_string()).unwrap();
    unsafe {
        let mut err = std::ptr::null_mut();
        let core = mmux_ffi::capi::mmux_core_new(
            cfg.as_ptr(),
            data.as_ptr(),
            mode.as_ptr(),
            noop_observer(),
            &mut err,
        );
        assert!(
            !core.is_null(),
            "core: {}",
            if err.is_null() {
                "?".into()
            } else {
                CStr::from_ptr(err).to_string_lossy()
            }
        );
        let opts =
            CString::new(json!({"home": home, "layout": "pixel-hq", "clock_ms": 1000}).to_string())
                .unwrap();
        let rc = herdr::mmux_herdr_start(core, opts.as_ptr(), None, std::ptr::null_mut(), &mut err);
        assert_eq!(rc, 0);
        let resize = CString::new(
            json!({"t": "resize", "v": {"w": 1200.0, "h": 800.0, "scale": 2.0}}).to_string(),
        )
        .unwrap();
        let fx = herdr::mmux_herdr_input(core, resize.as_ptr());
        assert!(!fx.is_null());
        mmux_ffi::capi::mmux_string_free(fx);
        let mut f = std::ptr::null_mut();
        for _ in 0..200 {
            f = herdr::mmux_herdr_frame(core, 5);
            if !f.is_null() {
                break;
            }
        }
        assert!(!f.is_null());
        let v: Value = serde_json::from_str(CStr::from_ptr(f).to_str().unwrap()).unwrap();
        mmux_ffi::capi::mmux_string_free(f);
        assert!(v["items"].as_array().unwrap().len() > 50);
        let bad = CString::new("nope").unwrap();
        assert_eq!(
            herdr::mmux_herdr_set_layout(core, bad.as_ptr(), &mut err),
            -1
        );
        assert!(!err.is_null());
        mmux_ffi::capi::mmux_string_free(err);
        err = std::ptr::null_mut();
        assert_eq!(
            herdr::mmux_herdr_set_layout(core, std::ptr::null(), &mut err),
            0
        );
        let s = herdr::mmux_herdr_state(core);
        let st: Value = serde_json::from_str(CStr::from_ptr(s).to_str().unwrap()).unwrap();
        mmux_ffi::capi::mmux_string_free(s);
        assert!(st["layout"].is_null() && st["running"] == true);
        assert_eq!(herdr::mmux_herdr_reload(core, &mut err), 0);
        assert_eq!(herdr::mmux_herdr_stop(core), 0);
        assert!(herdr::mmux_herdr_frame(core, 6).is_null(), "stopped");
        assert_eq!(herdr::mmux_herdr_reload(core, &mut err), -3);
        mmux_ffi::capi::mmux_core_shutdown(core);
        mmux_ffi::capi::mmux_core_free(core);
    }
}

/// h16 gap d: every verb in MAPPED_VERBS is implemented (not "not available"), and the verbs with no mmux
/// equivalent are; app actions come back as `app` effects, copy / select-all use the terminal's selection.
#[test]
fn mapped_verbs_cover_run_and_app_actions_come_back_as_effects() {
    let h = fixture();
    until("panes", Duration::from_secs(10), || {
        h.core.with_state(|a| a.focused_pane().is_some())
    });
    let r = start_px(&h);
    for v in herdr::MAPPED_VERBS {
        // only probe verbs that are safe to run here (no args → most fail on args, never "not available")
        if matches!(*v, "app quit" | "window close" | "session close" | "pane close" | "pane kill" | "tab close") {
            continue;
        }
        if let Err(e) = r.bridge.run(v, json!({})) {
            assert!(!e.contains("not available"), "{v}: {e}");
        }
    }
    for v in ["session move", "tab move", "tab settle", "pane pin", "terminal search", "app settings"] {
        let e = r.bridge.run(v, json!({})).unwrap_err();
        assert!(e.contains("not available"), "{v}: {e}");
    }
    r.bridge.take_app_effects();
    r.bridge.run("window minimize", json!({})).unwrap();
    r.bridge.run("app zoom-in", json!({})).unwrap();
    assert_eq!(
        r.bridge.take_app_effects(),
        vec![
            mmux_herdr::Effect::App("minimize".into()),
            mmux_herdr::Effect::App("zoom_in".into())
        ]
    );
    // the app path hands them to Swift with the next input / frame
    r.bridge.run("app hide", json!({})).unwrap();
    let f = frame(&r, 1000);
    assert!(
        f["effects"].as_array().unwrap().iter().any(|e| e["t"] == "app" && e["v"] == "hide"),
        "{:?}",
        f["effects"]
    );
    // select-all then copy → the whole screen goes to the clipboard
    let fx = r.bridge.run("terminal select-all", json!({}));
    assert!(fx.is_ok(), "{fx:?}");
    r.bridge.run("terminal copy", json!({})).unwrap();
    let f = frame(&r, 2000);
    let clip = f["effects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["t"] == "clipboard")
        .and_then(|e| e["v"].as_str().map(str::to_string));
    assert!(clip.is_some_and(|c| !c.trim().is_empty()), "{:?}", f["effects"]);
}

/// h16 gap c: herdr diags (JS errors, bad files) become mmux toasts, at most one per few seconds.
#[test]
fn herdr_diags_toast_rate_limited() {
    use mmux_herdr::{Diag, Level};
    let h = fixture();
    let r = start_px(&h);
    let herdr_toasts = |h: &H| -> Vec<(String, String)> {
        h.core.with_state(|a| {
            a.toasts
                .iter()
                .filter(|t| t.text.starts_with("herdr:"))
                .map(|t| (t.text.clone(), t.level.clone()))
                .collect()
        })
    };
    r.bridge.toast_diags(&[
        Diag::new(Level::Info, "mods/x/main.js", "fine"),
        Diag::new(Level::Warn, "layouts/bad.json", "unknown key"),
        Diag::new(Level::Error, "mods/x/main.js", "TypeError: boom"),
    ]);
    until("a herdr toast", Duration::from_secs(5), || !herdr_toasts(&h).is_empty());
    let t = herdr_toasts(&h);
    assert_eq!(t.len(), 1, "{t:?}");
    assert!(t[0].0.contains("TypeError: boom") && t[0].0.contains("(+1 more)"), "worst first, info skipped: {t:?}");
    assert_eq!(t[0].1, "error");
    // a burst right after: held back (rate limit), not one toast per diag
    for n in 0..20 {
        r.bridge.toast_diags(&[Diag::new(Level::Error, "mods/x/main.js", format!("again {n}"))]);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(herdr_toasts(&h).len(), 1, "rate limited: {:?}", herdr_toasts(&h));
    // after the gap, an engine diag (a keys.json command mmux can't run) arrives through the frame path
    std::thread::sleep(Duration::from_millis(4100));
    r.handle.call(|e| e.api().run("no.such.command", &json!({})), None).unwrap();
    let mut now = 500;
    until("the engine diag toasts", Duration::from_secs(5), || {
        now += 16;
        let _ = r.frame_json(now);
        herdr_toasts(&h).iter().any(|(t, _)| t.contains("no.such.command") || t.contains("again"))
    });
}

/// Gallery layouts (board, pasture, mission, chat, call, code) count `agents()`. three-hosts has a pane waiting
/// for input (`test`) and an agent pane at work (`bench`, `agent: true`): both are agents; a plain program
/// (`nvim`) is not, and its `status` is null (herdr: only a program that reports a status has one).
#[test]
fn agents_are_panes_that_report_a_status() {
    let h = fixture();
    until("panes", Duration::from_secs(10), || {
        h.core.with_state(|a| a.panes.len() >= 3)
    });
    let r = start_px(&h);
    let snap = r.bridge.snapshot();
    let titles = |pred: &dyn Fn(&Value) -> bool| -> Vec<String> {
        let mut v: Vec<String> = snap
            .panes
            .iter()
            .filter(|p| pred(p))
            .map(|p| p["title"].as_str().unwrap().to_string())
            .collect();
        v.sort();
        v
    };
    let mut agents: Vec<(String, String)> = snap
        .agents
        .iter()
        .map(|a| {
            (
                a["title"].as_str().unwrap().to_string(),
                a["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    agents.sort();
    assert_eq!(
        agents,
        vec![
            ("bench".to_string(), "working".to_string()),
            ("cargo test".to_string(), "blocked".to_string())
        ]
    );
    assert_eq!(titles(&|p| p["status"].is_null()), vec!["nvim · fanout.rs".to_string()]);
    for a in &snap.agents {
        let p = snap.panes.iter().find(|p| p["pane"] == a["pane"]).unwrap();
        assert_eq!(p["status"], a["status"], "a pane's status is its agent's");
        assert_eq!(p["program"]["agent"], true);
    }
    // every space has a folder: the session cwd, else its panes' (pty fan-out has no session cwd)
    for s in &snap.spaces {
        let has_panes = snap.panes.iter().any(|p| p["tab"] == s["tabs"][0]["id"]);
        if has_panes {
            assert!(!s["folder"].as_str().unwrap().is_empty(), "space {} has a folder", s["name"]);
        }
    }
}

#[test]
fn local_folders_expand_home() {
    let home = std::env::var("HOME").unwrap();
    assert_eq!(herdr::expand_home("~/src/x"), format!("{}/src/x", home.trim_end_matches('/')));
    assert_eq!(herdr::expand_home("~"), home);
    assert_eq!(herdr::expand_home("/abs/~/x"), "/abs/~/x");
    assert_eq!(herdr::expand_home("~other/x"), "~other/x");
}

fn tree_leaves(n: &Value, out: &mut Vec<String>) {
    if let Some(p) = n["pane"].as_str() {
        out.push(p.to_string());
    }
    for c in n["children"].as_array().into_iter().flatten() {
        tree_leaves(c, out);
    }
}

/// The `{tab:"active"}` slot lays out mmux's current tab, which in three-hosts spans 3 sessions on 3 hosts
/// (test@atlas, nvim@mbp, bench@forge). Every pane in that tree reports the active tab in `panes()[].tab`, and
/// the tab's `panes` count is the number of panes that report it (herdr-critters' pane-collapse mod counts
/// `panes()` by tab: it said "the only pane in this tab" for a 3-pane tab). Every pane reports a tab whose
/// tree shows it; session rows keep their own panes' counts.
#[test]
fn panes_in_a_tab_slot_report_that_tab() {
    let h = fixture();
    until("panes", Duration::from_secs(10), || {
        h.core.with_state(|a| a.panes.len() >= 3 && a.sessions.len() >= 3)
    });
    let r = start_px(&h);
    let snap = r.bridge.snapshot();
    let active = snap.spaces.iter().find(|s| s["active"] == true).expect("an active space");
    let tab = &active["tabs"][0];
    let mut shown = vec![];
    tree_leaves(&tab["tree"]["root"], &mut shown);
    assert_eq!(shown.len(), 3, "the active tab is the 3-pane window tab: {}", tab["tree"]);
    let tab_of = |key: &str| -> Value {
        snap.panes.iter().find(|p| p["pane"] == key).map(|p| p["tab"].clone()).unwrap_or(Value::Null)
    };
    for k in &shown {
        assert_eq!(tab_of(k), tab["id"], "pane {k} in the active tab slot reports the active tab");
    }
    let mut reporting: Vec<String> = snap
        .panes
        .iter()
        .filter(|p| p["tab"] == tab["id"])
        .map(|p| p["pane"].as_str().unwrap().to_string())
        .collect();
    reporting.sort();
    shown.sort();
    assert_eq!(shown, reporting, "the active tab's tree = the panes reporting it");
    assert_eq!(tab["panes"], 3, "active tab pane count");
    for p in &snap.panes {
        let t = snap
            .spaces
            .iter()
            .map(|s| &s["tabs"][0])
            .find(|t| t["id"] == p["tab"])
            .unwrap_or_else(|| panic!("pane {} reports a space tab", p["pane"]));
        let mut leaves = vec![];
        tree_leaves(&t["tree"]["root"], &mut leaves);
        assert!(leaves.iter().any(|l| p["pane"] == l.as_str()), "pane {} is in its tab's tree", p["pane"]);
    }
    // the focused pane is in the active tab; tab<n> numbering is unchanged
    let f = snap.focused.as_ref().expect("focused");
    assert_eq!(f["tab"], tab["id"]);
    assert_eq!(f["space"], active["id"]);
    let idx = active["index"].as_u64().unwrap();
    assert_eq!(tab["id"], format!("tab{idx}"), "tab<n> numbering unchanged");
}
