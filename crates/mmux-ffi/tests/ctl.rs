//! ctl socket round trips for every command (Z1/Z3/Z6/K3); UI-forwarded ones are
//! answered by the fake observer like the Swift app would.
mod common;
use common::*;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use mmux_ffi::ctl_client::Client;
use serde_json::{json, Value};

fn call(c: &mut Client, cmd: &str, args: Value) -> Value {
    let r = c.call(cmd, args.clone()).unwrap();
    assert_eq!(r["ok"], true, "{cmd} {args}: {r}");
    r["result"].clone()
}

fn call_err(c: &mut Client, cmd: &str, args: Value) -> String {
    let r = c.call(cmd, args).unwrap();
    assert_eq!(r["ok"], false, "{cmd} should fail: {r}");
    r["error"].as_str().unwrap().to_string()
}

/// Swift reports frames after layout: give every element core knows a rect.
fn report_frames(h: &H) {
    let v = view(h);
    let mut fr = vec![];
    for (i, t) in v["windows"][0]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        fr.push(mmux_ffi::ElementFrame {
            id: t["id"].as_str().unwrap().into(),
            rect: mmux_model::layout::RectF {
                x: 240.0 + i as f64 * 60.0,
                y: 0.0,
                w: 58.0,
                h: 30.0,
            },
        });
    }
    for (i, t) in v["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        fr.push(mmux_ffi::ElementFrame {
            id: t["id"].as_str().unwrap().into(),
            rect: mmux_model::layout::RectF {
                x: 1080.0 + i as f64 * 90.0,
                y: 0.0,
                w: 88.0,
                h: 44.0,
            },
        });
    }
    for (i, w) in v["sidebar"]["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        fr.push(mmux_ffi::ElementFrame {
            id: w["id"].as_str().unwrap().into(),
            rect: mmux_model::layout::RectF {
                x: 8.0,
                y: 50.0 + i as f64 * 120.0,
                w: 216.0,
                h: 24.0,
            },
        });
    }
    h.core.frames(1, fr);
}

#[test]
fn shot_accepts_web_ref_from_run() {
    let h = fixture();
    let mut c = Client::connect(&h.sock()).unwrap();
    let out = h.dir.path().join("web.png");
    let r = call(&mut c, "run", json!({"command":"open app:factory/board --split down"}));
    let pane = r["state_after"]["pane"].as_str().unwrap();
    assert!(pane.starts_with("web/"), "{r}");
    call(&mut c, "shot", json!({"out": out, "el": format!("pane:{pane}")}));
    let crop = h.obs.rec.lock().unwrap().ctl.last().unwrap().1["crop"].clone();
    assert!(crop.is_object());
    call(&mut c, "shot", json!({"out": out, "pane": pane}));
    assert_eq!(h.obs.rec.lock().unwrap().ctl.last().unwrap().1["crop"], crop);
    assert!(call_err(&mut c, "shot", json!({"out": out, "pane":"web/missing"})).contains("no pane"));
}

#[test]
fn socket_is_private_and_every_command_round_trips() {
    let h = fixture();
    report_frames(&h);
    let sock = h.sock();
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "ctl.sock must be 0600");
    let mut c = Client::connect(&sock).unwrap();
    c.agent = "claude".into();
    c.set_timeout(Some(Duration::from_secs(20)));

    // help lists everything
    let help = call(&mut c, "help", json!({}));
    assert!(help.as_array().unwrap().len() >= 21);

    // state / --path
    let st = call(&mut c, "state", json!({}));
    assert_eq!(st["current_workspace"], "1");
    assert_eq!(st["hosts"]["atlas"]["state"], "connected");
    let tabs = call(&mut c, "state", json!({"path": "workspaces.1.tabs"}));
    assert_eq!(tabs.as_array().unwrap().len(), 1);
    assert!(call_err(&mut c, "state", json!({"path": "nope.x"})).contains("nope"));

    // tree / find
    let tree = call(&mut c, "tree", json!({}));
    assert_eq!(tree["role"], "window");
    let vis = call(&mut c, "tree", json!({"visible": true}));
    assert!(
        vis["children"].as_array().unwrap().len() <= tree["children"].as_array().unwrap().len()
    );
    let found = call(&mut c, "find", json!({"query": "role:tab label~=design"}));
    assert_eq!(found[0]["id"], "insp.tab:doc");
    let pf = call(&mut c, "find", json!({"query": "id:pane:*"}));
    assert_eq!(pf.as_array().unwrap().len(), 3);

    // panes / read-pane
    let panes = call(&mut c, "panes", json!({}));
    assert_eq!(panes.as_array().unwrap().len(), 3);
    let atlas = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["host"] == "atlas")
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let short = format!("atlas/{}", &atlas["atlas/".len()..]["".len()..12]);
    let rp = call(&mut c, "read-pane", json!({"pane": short}));
    assert!(
        rp["text"].as_str().unwrap().contains("running 7 tests"),
        "{rp}"
    );
    let rl = call(&mut c, "read-pane", json!({"pane": atlas, "lines": "1-1"}));
    assert!(rl["text"].as_str().unwrap().contains("cargo test -p mmuxd"));

    // run (command language)
    let r = call(&mut c, "run", json!({"command": "workspace 2"}));
    assert_eq!(r["state_after"]["workspace"], "2");
    call(&mut c, "run", json!({"command": "workspace 1"}));

    // keys through the keymap: ⌃S i collapses the inspector to a rail
    let k = call(&mut c, "keys", json!({"keys": "<C-s>i"}));
    assert_eq!(k["results"][0]["result"], "pending");
    assert_eq!(view(&h)["inspector"]["collapsed"], true);
    call(&mut c, "keys", json!({"keys": "<C-s>i"}));
    assert_eq!(view(&h)["inspector"]["collapsed"], false);
    report_frames(&h);

    // type into the palette (native field focus → query)
    call(&mut c, "run", json!({"command": "palette"}));
    let t = call(&mut c, "type", json!({"text": "spl"}));
    assert_eq!(t["hit"], "palette");
    assert_eq!(view(&h)["palette"]["query"], "spl");
    call(&mut c, "keys", json!({"keys": "<Esc>"}));

    // send-keys straight to a pane (fake shell echoes)
    let sk = call(
        &mut c,
        "send-keys",
        json!({"pane": atlas, "keys": "echo hi<CR>"}),
    );
    assert!(sk["bytes"].as_u64().unwrap() >= 8);
    let w = call(
        &mut c,
        "wait",
        json!({"for": format!("pane('{atlas}').text =~ /hi/"), "timeout_ms": 5000}),
    );
    assert_eq!(w["ok"], true);

    // pointer: click --el resolves the center in core, Swift performs it, core reports hit + state_after
    let cl = call(&mut c, "click", json!({"el": "insp.tab:doc"}));
    assert_eq!(cl["hit"], "insp.tab:doc");
    assert!(cl["state_after"].is_object());
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(req["kind"], "click");
    assert_eq!(req["button"], "left");
    // ghost pointer + "claude is driving"
    let v = view(&h);
    assert_eq!(v["driving"]["agent"], "claude");
    assert_eq!(
        v["status"]["driving"],
        "claude is driving · opening design.html from forge esc to stop"
    );
    let cxy = call(
        &mut c,
        "click",
        json!({"x": 20.0, "y": 62.0, "right": true, "double": true, "mods": "cmd,shift"}),
    );
    assert_eq!(cxy["hit"], "sidebar.ws:1");
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(
        (
            req["button"].as_str(),
            req["count"].as_u64(),
            req["mods"].clone()
        ),
        (Some("right"), Some(2), json!(["cmd", "shift"]))
    );
    for (cmd, args, kind) in [
        ("hover", json!({"el": "tab:1"}), "move"),
        ("move", json!({"x": 300.0, "y": 300.0}), "move"),
        (
            "drag",
            json!({"x": 300.0, "y": 300.0, "to_x": 400.0, "to_y": 300.0}),
            "drag",
        ),
        (
            "scroll",
            json!({"x": 300.0, "y": 300.0, "dx": 0.0, "dy": -3.0}),
            "scroll",
        ),
    ] {
        let r = call(&mut c, cmd, args);
        assert!(r.get("hit").is_some(), "{cmd}: {r}");
        assert_eq!(
            h.obs.rec.lock().unwrap().ctl.last().unwrap().1["kind"],
            kind
        );
    }
    assert!(call_err(&mut c, "click", json!({"el": "no.such"})).contains("no element"));

    // shot (+ marks, crop to an element)
    let out = h.dir.path().join("s.png");
    let s = call(&mut c, "shot", json!({"out": out, "marks": true}));
    assert!(std::fs::read(&out).unwrap().starts_with(b"\x89PNG"));
    assert!(!s["marks"].as_object().unwrap().is_empty());
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(req["kind"], "shot");
    assert!(!req["marks"].as_array().unwrap().is_empty());
    call(
        &mut c,
        "shot",
        json!({"out": out, "el": "insp.tab:doc", "scale": 1.0}),
    );
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(req["crop"]["w"], 88.0);
    call(&mut c, "shot", json!({"out": out, "pane": atlas}));

    // wait --for over state, and its timeout
    call(
        &mut c,
        "wait",
        json!({"for": "host('atlas').state == 'connected'"}),
    );
    assert!(call_err(
        &mut c,
        "wait",
        json!({"for": "workspace == '9'", "timeout_ms": 200})
    )
    .contains("timeout"));
    assert!(!call_err(&mut c, "wait", json!({"for": "((("})).is_empty());

    // say / notify
    call(&mut c, "say", json!({"text": "running the tests"}));
    assert_eq!(view(&h)["status"]["say"], "running the tests");
    call(&mut c, "notify", json!({"text": "done"}));
    until("notify toast", Duration::from_secs(2), || {
        h.obs
            .rec
            .lock()
            .unwrap()
            .toasts
            .iter()
            .any(|t| t["level"] == "notify")
    });

    // events (recent) has state + focus events
    let ev = call(&mut c, "events", json!({"topics": ["state"]}));
    assert!(ev.as_array().unwrap().iter().all(|e| e["type"] == "state"));
    assert!(!ev.as_array().unwrap().is_empty());

    // call: a raw request
    c.send_raw(json!({"cmd": "state", "args": {"path": "focus"}}))
        .unwrap();
    let raw = c.read_line().unwrap();
    assert_eq!(raw["result"], "pane");

    // unknown command
    assert!(call_err(&mut c, "frobnicate", json!({})).contains("unknown command"));

    // action log
    let log = std::fs::read_to_string(h.core.data_dir().join("ctl.log")).unwrap();
    assert!(log
        .lines()
        .any(|l| l.contains("\"cmd\":\"click\"") && l.contains("claude")));
    assert!(log.lines().any(|l| l.contains("\"cmd\":\"send-keys\"")));
}

#[test]
fn events_follow_streams() {
    let h = fixture();
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(10)));
    let core = h.core.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        core.command("workspace 3");
    });
    let mut got = vec![];
    c.follow(Some(vec!["focus".into(), "state".into()]), |e| {
        got.push(e.clone());
        !(e["type"] == "state"
            && e["changed"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "windows")))
    })
    .unwrap();
    t.join().unwrap();
    assert!(got
        .iter()
        .all(|e| e["type"] == "focus" || e["type"] == "state"));
}

#[test]
fn wait_message_gets_the_users_message_with_context() {
    let h = fixture();
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(10)));
    let core = h.core.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        // the user presses ⌃S a (Talk) in the app
        core.ctl(json!({"cmd": "message", "args": {"text": "why does this test fail?"}}));
    });
    let m = call(&mut c, "wait-message", json!({"name": "claude"}));
    t.join().unwrap();
    assert_eq!(m["text"], "why does this test fail?");
    assert!(m["pane"].as_str().unwrap().starts_with("atlas/"));
    assert!(m["pane_text"].as_str().unwrap().contains("FAILED"));
    assert_eq!(m["inspector"]["title"], "Changes");
    // a waiter that times out
    assert!(call_err(&mut c, "wait-message", json!({"timeout_ms": 100})).contains("timeout"));
}

#[test]
fn esc_or_real_input_stops_the_agent() {
    let h = fixture();
    report_frames(&h);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.agent = "claude".into();
    call(&mut c, "click", json!({"el": "insp.tab:pr"}));
    assert!(!view(&h)["driving"].is_null());
    // synthetic keys don't take control back
    call(&mut c, "keys", json!({"keys": "<C-s>"}));
    call(&mut c, "keys", json!({"keys": "<Esc>"}));
    assert!(!view(&h)["driving"].is_null());
    // a real Esc does
    let r = h.core.key_event(&mmux_ffi::KeyInput {
        keycode: 53,
        chars: "\u{1b}".into(),
        ..Default::default()
    });
    assert_eq!(r, mmux_ffi::KeyOutcome::Consumed);
    assert!(view(&h)["driving"].is_null());
    until("agent_stopped event", Duration::from_secs(2), || {
        call(&mut c, "events", json!({"topics": ["agent_stopped"]}))
            .as_array()
            .is_some_and(|a| !a.is_empty())
    });
    // real mouse input too
    call(&mut c, "click", json!({"el": "insp.tab:pr"}));
    h.core.mouse_event(&mmux_ffi::MouseInput {
        window: 1,
        x: 5.0,
        y: 5.0,
        kind: mmux_ffi::MouseKind::Down,
        button: mmux_ffi::Button::Left,
        ..Default::default()
    });
    assert!(view(&h)["driving"].is_null());
}

#[test]
fn require_approval_asks_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cfg")).unwrap();
    std::fs::write(
        dir.path().join("cfg/config.toml"),
        "[ctl]\nrequire_approval = [\"pointer\", \"send-keys\"]\n",
    )
    .unwrap();
    let s = sock_path(&dir);
    let h = start(
        mmux_ffi::CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), true),
        dir,
    );
    report_frames(&h);
    let mut c = Client::connect(&h.sock()).unwrap();
    // refused → error, nothing performed
    *h.obs.refuse.lock().unwrap() = true;
    assert!(call_err(&mut c, "click", json!({"el": "tab:1"})).contains("not approved"));
    *h.obs.refuse.lock().unwrap() = false;
    call(&mut c, "click", json!({"el": "tab:1"}));
    call(&mut c, "click", json!({"el": "tab:1"}));
    let kinds: Vec<String> = h
        .obs
        .rec
        .lock()
        .unwrap()
        .ctl
        .iter()
        .map(|(_, r)| r["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        kinds.iter().filter(|k| *k == "approve").count(),
        2,
        "{kinds:?}"
    ); // refused once, approved once
    assert_eq!(kinds.iter().filter(|k| *k == "click").count(), 2);
}

/// Z10: `--os` is refused unless `[ctl] os_input = true`; then the pointer/key request is
/// wrapped in an `os` request for Swift (CGEvents) and the reply keeps hit/rect/state_after.
#[test]
fn os_input_is_off_by_default_and_wraps_requests() {
    let h = fixture();
    report_frames(&h);
    let off = h
        .core
        .ctl(json!({"cmd": "click", "args": {"el": "insp.tab:doc", "os": true}}));
    assert_eq!(off["ok"], false);
    assert!(off["error"].as_str().unwrap().contains("os_input"), "{off}");
    h.core.dispatch(mmux_model::store::Intent::ConfigLoaded {
        file: "test.toml".into(),
        text: "[ctl]\nos_input = true\n".into(),
    });
    let on = h
        .core
        .ctl(json!({"cmd": "click", "args": {"el": "insp.tab:doc", "os": true}}));
    assert_eq!(on["ok"], true, "{on}");
    let r = &on["result"];
    assert_eq!(r["hit"], "insp.tab:doc");
    assert_eq!(r["os"], true);
    assert!(r["rect"].is_object() && r["state_after"].is_object());
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(req["kind"], "os");
    assert_eq!(req["request"]["kind"], "click");
    let k = h
        .core
        .ctl(json!({"cmd": "keys", "args": {"keys": "<D-k>", "os": true}}));
    assert_eq!(k["ok"], true, "{k}");
    let req = h.obs.rec.lock().unwrap().ctl.last().unwrap().1.clone();
    assert_eq!(
        (req["kind"].as_str(), req["request"]["kind"].as_str()),
        (Some("os"), Some("keys"))
    );
    assert_eq!(req["request"]["events"][0]["mods"], 8);
    // without --os the synthetic path is unchanged
    h.core
        .ctl(json!({"cmd": "click", "args": {"el": "insp.tab:doc"}}));
    assert_eq!(
        h.obs.rec.lock().unwrap().ctl.last().unwrap().1["kind"],
        "click"
    );
}
