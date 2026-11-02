//! Fixture mode (Z7) + the key → command → layout path + PaneFrames, headless.
mod common;
use common::*;
use std::time::Duration;

use mmux_ffi::{Button, KeyInput, KeyOutcome, MouseInput, MouseKind};

#[test]
fn fixture_view_model_matches_the_mocks() {
    let h = fixture();
    let v = view(&h);
    // hosts: mbp (local), atlas, forge connected; prod-box behind the corp connect sheet
    let hosts: Vec<(String, String)> = v["sidebar"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["name"].as_str().unwrap().into(),
                x["state"].as_str().unwrap().into(),
            )
        })
        .collect();
    for (n, st) in [
        ("mbp", "connected"),
        ("atlas", "connected"),
        ("forge", "connected"),
        ("prod-box", "disconnected"),
    ] {
        assert!(
            hosts.contains(&(n.into(), st.into())),
            "{n} {st} in {hosts:?}"
        );
    }
    let lat: Vec<_> = v["sidebar"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["latency"].as_str())
        .collect();
    assert!(lat.contains(&"18 ms") && lat.contains(&"41 ms"));
    // workspaces 1..3, sessions with status glyphs
    let ws: Vec<_> = v["sidebar"]["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ws, ["mmux", "ledger-api", "dotfiles"]);
    let sess: Vec<(String, String)> = v["sidebar"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().into(),
                s["glyph"].as_str().unwrap().into(),
            )
        })
        .collect();
    for (n, g) in [
        ("pty fan-out", "●"),
        ("keymap engine", "◆"),
        ("proto codec", "✓"),
        ("main", "○"),
    ] {
        assert!(sess.contains(&(n.into(), g.into())), "{n} {g} in {sess:?}");
    }
    // one window, three panes on three machines, focused = atlas test pane
    let w = &v["windows"][0];
    let panes = w["panes"].as_array().unwrap();
    assert_eq!(panes.len(), 3);
    let machines: Vec<_> = panes
        .iter()
        .map(|p| p["header"]["machine"].as_str().unwrap())
        .collect();
    assert_eq!(machines, ["atlas", "mbp", "forge"]);
    let f = panes.iter().find(|p| p["focused"] == true).unwrap();
    assert_eq!(f["header"]["machine"], "atlas");
    assert_eq!(f["header"]["branch"], "feat/fanout");
    assert!(panes.iter().filter(|p| p["dimmed"] == true).count() == 2);
    assert_eq!(w["handles"].as_array().unwrap().len(), 2);
    // inspector tabs
    let it: Vec<_> = v["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(it, ["Changes", "design.html", "PR #14", "log"]);
    assert_eq!(v["inspector"]["tabs"][0]["follow"], true);
    // connect sheet for prod-box
    assert_eq!(v["connect"]["host"], "prod-box");
    assert_eq!(v["connect"]["prompt"], "Okta verification code");
    assert_eq!(v["connect"]["steps"].as_array().unwrap().len(), 5);
    // status bar: machine + branch of the focused pane
    assert_eq!(v["status"]["machine"]["name"], "atlas");
    assert_eq!(v["status"]["branch"], "feat/fanout");
}

#[test]
fn fixture_panes_render_through_the_emulator() {
    let h = fixture();
    let c = &h.core;
    let atlas = {
        let s: serde_json::Value =
            serde_json::from_str(&c.state_json(Some("focused_pane")).unwrap()).unwrap();
        s.as_str().unwrap().to_string()
    };
    until("test output", Duration::from_secs(5), || {
        c.pane_text(&atlas, 0)
            .is_some_and(|t| t.contains("lagging_client_gets_resync ... FAILED"))
    });
    assert!(c
        .wait_for("pane('forge/').text =~ /16_sub/", Duration::from_secs(5))
        .is_ok());
    // frames: styled runs for the FAILED text
    until("frames", Duration::from_secs(5), || {
        h.obs.rec.lock().unwrap().frames.iter().any(|f| {
            f.lines
                .iter()
                .any(|l| l.runs.iter().any(|r| r.t.contains("FAILED")))
        })
    });
    let r = h.obs.rec.lock().unwrap();
    let f = r
        .frames
        .iter()
        .find(|f| {
            f.lines
                .iter()
                .any(|l| l.runs.iter().any(|r| r.t == "FAILED"))
        })
        .expect("FAILED as its own run");
    let run = f
        .lines
        .iter()
        .flat_map(|l| &l.runs)
        .find(|r| r.t == "FAILED")
        .unwrap();
    assert_eq!(f.styles[run.s as usize].fg.as_deref(), Some("#f3a0a8"));
}

#[test]
fn key_to_command_to_layout_change() {
    let h = fixture();
    let c = &h.core;
    let n0 = view(&h)["windows"][0]["panes"].as_array().unwrap().len();
    // ⌃S then \ (split right) as real key events (macOS keycodes: s=1, \=42)
    let r1 = c.key_event(&KeyInput {
        keycode: 1,
        chars: "s".into(),
        mods: 1,
        ..Default::default()
    });
    assert_eq!(r1, KeyOutcome::Pending);
    assert!(view(&h)["status"]["pending"].as_str().is_some());
    let r2 = c.key_event(&KeyInput {
        keycode: 42,
        chars: "\\".into(),
        ..Default::default()
    });
    assert_eq!(r2, KeyOutcome::Consumed);
    until("split pane spawned", Duration::from_secs(5), || {
        view(&h)["windows"][0]["panes"].as_array().unwrap().len() == n0 + 1
    });
    let v = view(&h);
    let f = v["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["focused"] == true)
        .unwrap()
        .clone();
    assert_eq!(
        f["header"]["machine"], "atlas",
        "split happens on the focused pane's host"
    );
    // typing passes through to the new pane (fake shell echoes)
    for (code, ch) in [(14u16, "e"), (45, "n"), (49, " ")] {
        let _ = c.key_event(&KeyInput {
            keycode: code,
            chars: ch.into(),
            text: Some(ch.into()),
            ..Default::default()
        });
    }
    let out = c.key_event(&KeyInput {
        keycode: 0,
        chars: "a".into(),
        text: Some("a".into()),
        ..Default::default()
    });
    assert_eq!(out, KeyOutcome::Passthrough);
    // workspace switch by key: ctrl+alt+2 isn't default everywhere; use the command path
    c.command("workspace 2");
    assert_eq!(view(&h)["windows"][0]["workspace"], "2");
}

#[test]
fn mouse_focuses_and_drags_split() {
    let h = fixture();
    let c = &h.core;
    let v = view(&h);
    let panes = v["windows"][0]["panes"].as_array().unwrap().clone();
    let bench = panes
        .iter()
        .find(|p| p["header"]["machine"] == "forge")
        .unwrap();
    let r = &bench["term_rect"];
    let (x, y) = (
        r["x"].as_f64().unwrap() + 20.0,
        r["y"].as_f64().unwrap() + 20.0,
    );
    c.mouse_event(&MouseInput {
        window: 1,
        x,
        y,
        kind: MouseKind::Down,
        button: Button::Left,
        ..Default::default()
    });
    c.mouse_event(&MouseInput {
        window: 1,
        x,
        y,
        kind: MouseKind::Up,
        button: Button::Left,
        ..Default::default()
    });
    assert_eq!(view(&h)["status"]["machine"]["name"], "forge");
    // drag the vertical handle 100pt right
    let hd = v["windows"][0]["handles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["axis"] == "h")
        .unwrap()
        .clone();
    let hr = &hd["rect"];
    let (hx, hy) = (
        hr["x"].as_f64().unwrap() + hr["w"].as_f64().unwrap() / 2.0,
        hr["y"].as_f64().unwrap() + 40.0,
    );
    let w0 = panes[0]["rect"]["w"].as_f64().unwrap();
    c.mouse_event(&MouseInput {
        window: 1,
        x: hx,
        y: hy,
        kind: MouseKind::Down,
        button: Button::Left,
        ..Default::default()
    });
    c.mouse_event(&MouseInput {
        window: 1,
        x: hx + 100.0,
        y: hy,
        kind: MouseKind::Drag,
        button: Button::Left,
        ..Default::default()
    });
    c.mouse_event(&MouseInput {
        window: 1,
        x: hx + 100.0,
        y: hy,
        kind: MouseKind::Up,
        button: Button::Left,
        ..Default::default()
    });
    let w1 = view(&h)["windows"][0]["panes"][0]["rect"]["w"]
        .as_f64()
        .unwrap();
    assert!(w1 > w0 + 50.0, "left pane grew: {w0} -> {w1}");
}

#[test]
fn connect_sheet_answer_connects_prod_box() {
    let h = fixture();
    let c = &h.core;
    c.dispatch_json(r#"{"intent":"connect_submit","text":"482913"}"#)
        .unwrap();
    until("prod-box connected", Duration::from_secs(5), || {
        view(&h)["sidebar"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "prod-box" && x["state"] == "connected")
    });
    until("sheet closed", Duration::from_secs(5), || {
        view(&h)["connect"].is_null()
    });
}

/// UX-1 #10/#12/#13/#14/#16: the fixture's sidebar, status bar and Changes tab match docs/mocks.html.
#[test]
fn fixture_ux1_sidebar_status_and_changes_match_the_mock() {
    let h = fixture();
    // the fixture opens on prod-box's connect sheet (mock state `connect`)
    let v0 = view(&h);
    let prod = v0["sidebar"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "prod-box")
        .unwrap()
        .clone();
    assert_eq!(prod["label"], "connecting…");
    h.core
        .dispatch_json(r#"{"intent":"connect_cancel"}"#)
        .unwrap();
    let v = view(&h);
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_string();
    // #13 hosts: spec order, mock colors, right labels
    let hosts = v["sidebar"]["hosts"].as_array().unwrap();
    let rows: Vec<(String, String, String)> = hosts
        .iter()
        .map(|x| (s(&x["name"]), s(&x["color"]), s(&x["label"])))
        .collect();
    assert_eq!(
        rows,
        [
            ("mbp".into(), "#14abeb".into(), "local".into()),
            ("atlas".into(), "#b87750".into(), "18 ms".into()),
            ("forge".into(), "#73a440".into(), "41 ms".into()),
            (
                "prod-box".into(),
                "#cd5ea9".into(),
                "corp · signed out".into()
            )
        ]
    );
    assert_eq!(v["host_colors"]["atlas"], "#b87750");
    // #12 grouping by repo/workspace
    let groups: Vec<(String, Vec<String>)> = v["sidebar"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                s(&g["name"]),
                g["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| s(&r["name"]))
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            (
                "mmux".to_string(),
                vec![
                    "pty fan-out".to_string(),
                    "keymap engine".into(),
                    "proto codec".into()
                ]
            ),
            (
                "ledger-api".into(),
                vec!["migrate invoices".into(), "main".into()]
            ),
            ("dotfiles".into(), vec!["shell".into()])
        ]
    );
    // #14 per-session machine dots + attention text
    let row = |n: &str| {
        v["sidebar"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == n)
            .unwrap()
            .clone()
    };
    let dots = |n: &str| {
        row(n)["host_dots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| s(&d["name"]))
            .collect::<Vec<_>>()
    };
    assert_eq!(dots("pty fan-out"), ["atlas", "mbp"]);
    assert_eq!(dots("keymap engine"), ["mbp"]);
    assert_eq!(dots("proto codec"), ["forge"]);
    assert_eq!(dots("migrate invoices"), ["forge"]);
    assert_eq!(dots("main"), ["atlas"]);
    assert_eq!(dots("shell"), ["mbp"]);
    assert_eq!(row("keymap engine")["detail"], "needs input · feat/keymap");
    assert_eq!(row("keymap engine")["attention"], "needs input");
    assert_eq!(row("shell")["detail"], "~/.config");
    assert_eq!(row("pty fan-out")["active"], true);
    // pane headers (bench is off its session's branch → its title on the right)
    let panes = v["windows"][0]["panes"].as_array().unwrap();
    let right: Vec<String> = panes.iter().map(|p| s(&p["header"]["right"])).collect();
    assert_eq!(right, ["feat/fanout", "", "bench"]);
    // #16 status bar
    assert_eq!(v["status"]["context"], "atlas · feat/fanout · ↑2");
    assert_eq!(v["status"]["machine"]["color"], "#b87750");
    assert_eq!(v["status"]["mode_label"], "main");
    // #10 Changes tab
    let c = &v["inspector"]["content"];
    assert_eq!(c["type"], "diff", "{c}");
    assert_eq!(c["header"], "atlas · feat/fanout");
    assert_eq!(c["summary"], "2 files · +14 −3");
    assert_eq!(c["stage_all_id"], "insp.diff.stage_all");
    let files = c["files"].as_array().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|f| (
                s(&f["path"]),
                f["added"].as_u64().unwrap(),
                f["deleted"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        [
            ("crates/mmuxd/src/pty/fanout.rs".to_string(), 11, 3),
            ("crates/mmuxd/tests/pane.rs".to_string(), 3, 0)
        ]
    );
    let hunks = files[0]["hunks"].as_array().unwrap();
    assert_eq!(
        hunks.iter().map(|h| s(&h["header"])).collect::<Vec<_>>(),
        [
            "@@ -132,13 +132,21 @@ impl Subscriber",
            "@@ -201,6 +209,10 @@ fn drain"
        ]
    );
    let l = |h: &serde_json::Value| {
        h["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                format!(
                    "{}{}",
                    &s(&l["kind"])[..1],
                    l["no"].as_u64().map(|n| n.to_string()).unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        l(&hunks[0]),
        "c134 d a135 c136 c137 d c138 c139 a140 a141 a142"
    );
    assert_eq!(l(&hunks[1]), "c209 d a210 a211 a212 a213 a214");
    assert_eq!(l(&files[1]["hunks"][0]), "a88 a89 a90");
    assert_eq!(
        hunks[0]["lines"][2]["text"],
        "        if self.queued + frame.len() > self.cap {"
    );
}

/// UX-1 round 2 (C1–C10): geometry, frames, picker, palette, prefix hints, connect sheet, agent.
#[test]
fn fixture_ux1_round2_matches_the_mock() {
    let h = fixture();
    let c = &h.core;
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_string();
    // C9 connect sheet: via line + step details
    let v = view(&h);
    assert_eq!(
        v["connect"]["via"],
        "via corp connector · prod-box-17.internal"
    );
    let steps: Vec<(String, String)> = v["connect"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (s(&x["name"]), s(&x["detail"])))
        .collect();
    assert_eq!(
        steps[..3],
        [
            ("VPN connected".into(), "corp-vpn".into()),
            ("Kerberos ticket".into(), "valid 10h".into()),
            ("Okta verification code".into(), "corp-ssh".into())
        ]
    );
    c.dispatch_json(r#"{"intent":"connect_cancel"}"#).unwrap();
    let v = view(&h);
    let w = &v["windows"][0];
    // C1 no tab strip with one tab; C2 full-height sidebar, status bar on the content side
    assert_eq!(w["tabs_rect"]["h"], 0.0);
    assert_eq!(w["pane_area"]["y"], 0.0);
    assert_eq!(w["sidebar_rect"]["h"], 860.0);
    assert_eq!(w["status_rect"]["x"], 232.0);
    assert_eq!(w["status_rect"]["w"], 1480.0 - 232.0);
    // C3 padded terminal area = PTY size
    for p in w["panes"].as_array().unwrap() {
        let (r, t) = (&p["rect"], &p["term_rect"]);
        assert_eq!(t["x"].as_f64().unwrap(), r["x"].as_f64().unwrap() + 14.0);
        assert_eq!(
            t["y"].as_f64().unwrap(),
            r["y"].as_f64().unwrap() + 26.0 + 6.0
        );
        assert_eq!(
            p["cols"].as_u64().unwrap() as f64,
            (t["w"].as_f64().unwrap() / 7.5).floor()
        );
        assert_eq!(
            p["rows"].as_u64().unwrap() as f64,
            (t["h"].as_f64().unwrap() / 18.75).floor()
        );
    }
    // C4 nvim statusline is dim text, not an inverse block; C5 frames carry the theme's term colors
    until("frames", Duration::from_secs(5), || {
        h.obs
            .rec
            .lock()
            .unwrap()
            .frames
            .iter()
            .filter(|f| f.full)
            .count()
            >= 3
    });
    {
        let rec = h.obs.rec.lock().unwrap();
        for f in rec.frames.iter() {
            assert_eq!(
                (f.default_fg.as_str(), f.default_bg.as_str()),
                ("#c9cdd8", "#191b24")
            );
        }
        let nv = rec
            .frames
            .iter()
            .rev()
            .find(|f| {
                f.lines
                    .iter()
                    .any(|l| l.runs.iter().any(|r| r.t.contains("NORMAL")))
            })
            .expect("nvim frame");
        let row = nv
            .lines
            .iter()
            .find(|l| l.runs.iter().any(|r| r.t.contains("NORMAL")))
            .unwrap();
        for r in &row.runs {
            if r.t.trim().is_empty() {
                continue;
            }
            let st = &nv.styles[r.s as usize];
            assert_eq!(st.flags & mmux_ffi::types::style_flags::INVERSE, 0, "{r:?}");
            assert_eq!(st.fg.as_deref(), Some("#5c6274"), "{r:?}");
        }
    }
    // C8 status hints right after ⌃S
    let ctrl_s = KeyInput {
        keycode: 1,
        chars: "s".into(),
        mods: 1,
        ..Default::default()
    };
    assert_eq!(c.key_event(&ctrl_s), KeyOutcome::Pending);
    let v = view(&h);
    let hints: Vec<(String, String)> = v["status"]["hints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (s(&x["key"]), s(&x["title"])))
        .collect();
    assert_eq!(
        hints,
        [
            ("h j k l", "focus"),
            ("c", "session"),
            ("\\", "split"),
            ("o", "open"),
            ("r", "resize")
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    // C6 ⌃S o → picker; typing filters; forge chip active
    let o = KeyInput {
        keycode: 31,
        chars: "o".into(),
        ..Default::default()
    };
    c.key_event(&o);
    for ch in "design".chars() {
        c.key_event(&KeyInput {
            keycode: 0,
            chars: ch.to_string(),
            text: Some(ch.to_string()),
            ..Default::default()
        });
    }
    let v = view(&h);
    let pk = &v["picker"];
    assert_eq!(pk["query"], "design", "{pk}");
    let chips: Vec<(String, bool)> = pk["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (s(&x["name"]), x["active"] == true))
        .collect();
    assert_eq!(
        chips,
        [
            ("mbp".to_string(), false),
            ("atlas".into(), false),
            ("forge".into(), true)
        ]
    );
    let rows: Vec<(String, String, String, String)> = pk["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (s(&x["icon"]), s(&x["title"]), s(&x["path"]), s(&x["kind"])))
        .collect();
    assert_eq!(
        rows,
        [
            ("◧", "design.html", "~/src/mmux/docs", "page"),
            ("≡", "design.md", "~/src/ledger-api/docs", "file"),
            (
                "±",
                "Changes in design-review",
                "ledger-api · worktree",
                "diff"
            ),
            (
                "⊕",
                "localhost:5173/design",
                "dev server, port forwarded",
                "url"
            )
        ]
        .map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), d.to_string()))
    );
    // enter opens it in the inspector
    c.key_event(&KeyInput {
        keycode: 36,
        chars: "\r".into(),
        ..Default::default()
    });
    let v = view(&h);
    assert!(v["picker"].is_null());
    let active = v["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["active"] == true)
        .unwrap()
        .clone();
    assert_eq!(
        (s(&active["title"]), s(&active["host"])),
        ("design.html".into(), "forge".into())
    );
    // C7 palette rows for "spl" exactly as the mock
    c.dispatch_json(r#"{"intent":"palette_open"}"#).unwrap();
    c.dispatch_json(r#"{"intent":"palette_query","query":"spl"}"#)
        .unwrap();
    let v = view(&h);
    let rows: Vec<(String, String, String, String, Vec<String>)> = v["palette"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                s(&x["section"]),
                s(&x["icon"]),
                s(&x["title"]),
                s(&x["subtitle"]),
                x["key_chips"].as_array().unwrap().iter().map(s).collect(),
            )
        })
        .collect();
    let want: Vec<(String, String, String, String, Vec<String>)> = vec![
        (
            "Commands".into(),
            "⫿".into(),
            "Split right".into(),
            "on atlas".into(),
            vec!["⌃S".into(), "\\".into()],
        ),
        (
            "Commands".into(),
            "⊟".into(),
            "Split down".into(),
            "".into(),
            vec!["⌃S".into(), "-".into()],
        ),
        (
            "Commands".into(),
            "⫿".into(),
            "Split right on…".into(),
            "choose a machine".into(),
            vec![],
        ),
        (
            "Panes".into(),
            "".into(),
            "cargo bench".into(),
            "forge · mmux · splice-bench".into(),
            vec![],
        ),
    ];
    assert_eq!(rows, want);
    // "Split right on…" asks for a machine
    c.dispatch_json(r#"{"intent":"palette_move","delta":2}"#)
        .unwrap();
    c.dispatch_json(r#"{"intent":"palette_accept"}"#).unwrap();
    let v = view(&h);
    let titles: Vec<String> = v["palette"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| s(&x["title"]))
        .collect();
    assert_eq!(
        titles,
        [
            "Split right on mbp",
            "Split right on atlas",
            "Split right on forge"
        ]
    );
    c.dispatch_json(r#"{"intent":"palette_close"}"#).unwrap();
    // C10 agent: default name from the fixture + what it is doing
    let tab_id = view(&h)["inspector"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "design.html")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    c.frames(
        1,
        vec![mmux_ffi::ElementFrame {
            id: tab_id.clone(),
            rect: mmux_model::layout::RectF {
                x: 1180.0,
                y: 4.0,
                w: 90.0,
                h: 22.0,
            },
        }],
    );
    let r = c.ctl(serde_json::json!({"cmd": "click", "args": {"el": tab_id}}));
    assert!(r.get("error").is_none() || r["ok"] != false, "{r}");
    let v = view(&h);
    assert_eq!(v["driving"]["agent"], "claude");
    assert_eq!(
        v["status"]["driving"],
        "claude is driving · opening design.html from forge esc to stop"
    );
}

/// Core gaps from the Swift agent: text-field focus routing, fixture page + plugin bodies,
/// core-owned drag selection.
#[test]
fn fixture_text_field_page_plugin_and_selection() {
    let h = fixture();
    let c = &h.core;
    c.dispatch_json(r#"{"intent":"connect_cancel"}"#).unwrap();
    // (a) a focused native text field owns plain keys; ⌃ chords still reach the keymap
    c.dispatch_json(r#"{"intent":"text_field_focus","id":"plugin.field:title"}"#)
        .unwrap();
    let a = KeyInput {
        keycode: 0,
        chars: "a".into(),
        text: Some("a".into()),
        ..Default::default()
    };
    assert_eq!(c.key_event(&a), KeyOutcome::Ignored);
    let ctrl_s = KeyInput {
        keycode: 1,
        chars: "s".into(),
        mods: 1,
        ..Default::default()
    };
    assert_eq!(c.key_event(&ctrl_s), KeyOutcome::Pending);
    c.key_event(&KeyInput {
        keycode: 53,
        chars: "\u{1b}".into(),
        ..Default::default()
    });
    let st: serde_json::Value = serde_json::from_str(&c.state_json(None).unwrap()).unwrap();
    assert_eq!(st["text_field"], "plugin.field:title");
    c.dispatch_json(r#"{"intent":"text_field_focus","id":null}"#)
        .unwrap();
    assert_eq!(c.key_event(&a), KeyOutcome::Passthrough);
    // (b) design.html tab has a page body served over mmux://
    c.dispatch_json(r#"{"intent":"inspector_select","index":1}"#)
        .unwrap();
    let v = view(&h);
    let ct = &v["inspector"]["content"];
    assert_eq!(ct["type"], "page", "{ct}");
    let url = ct["url"].as_str().unwrap().to_string();
    assert_eq!(url, "mmux://forge/~/src/mmux/docs/design.html");
    let r = c.scheme_fetch(&url);
    assert_eq!((r.status, r.mime.as_str()), (200, "text/html"));
    assert!(String::from_utf8_lossy(&r.body).contains("Fan-out &amp; backpressure"));
    // (b) plugin tabs live in workspace 2
    c.command("workspace 2");
    let v = view(&h);
    let ct = &v["inspector"]["content"];
    assert_eq!(ct["type"], "plugin", "{ct}");
    assert!(ct.to_string().contains("Review fan-out PR"), "{ct}");
    c.dispatch_json(r#"{"intent":"inspector_select","index":1}"#)
        .unwrap();
    let ct = view(&h)["inspector"]["content"].clone();
    assert!(ct.to_string().contains("What needs doing?"), "{ct}");
    c.command("workspace 1");
    // (c) drag on the atlas pane selects text in core; frames carry it
    let v = view(&h);
    let p = v["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["header"]["machine"] == "atlas")
        .unwrap()
        .clone();
    let pane = format!(
        "{}/{}",
        p["pane"]["host_id"].as_str().unwrap(),
        p["pane"]["pane_id"].as_str().unwrap()
    );
    let (tx, ty) = (
        p["term_rect"]["x"].as_f64().unwrap(),
        p["term_rect"]["y"].as_f64().unwrap(),
    );
    let at = |col: f64, kind: MouseKind| MouseInput {
        window: 1,
        x: tx + col * 7.5 + 2.0,
        y: ty + 5.0,
        kind,
        button: Button::Left,
        click_count: 1,
        ..Default::default()
    };
    until("atlas output", Duration::from_secs(5), || {
        c.pane_text(&pane, 0)
            .is_some_and(|t| t.contains("cargo test"))
    });
    c.mouse_event(&at(2.0, MouseKind::Down));
    c.mouse_event(&at(11.0, MouseKind::Drag));
    c.mouse_event(&at(11.0, MouseKind::Up));
    assert_eq!(c.selection_text(&pane).as_deref(), Some("cargo test"));
    until("selection frame", Duration::from_secs(5), || {
        h.obs.rec.lock().unwrap().frames.iter().any(|f| {
            f.selection
                .is_some_and(|s| s.start == (2, 0) && s.end == (11, 0))
                && !f.mouse_reporting
        })
    });
    // a plain click clears it
    c.mouse_event(&at(4.0, MouseKind::Down));
    c.mouse_event(&at(4.0, MouseKind::Up));
    assert_eq!(c.selection_text(&pane), None);
}

/// Typed `nvim.buffer/cursor/diagnostics` daemon events drive the editor pane header.
#[test]
fn fixture_nvim_events_update_header_and_diagnostics() {
    use mmux_proto::events::{EventData, NvimBuffer, NvimCursor, NvimDiagCounts, NvimDiagnostics};
    let h = fixture();
    let c = &h.core;
    let v = view(&h);
    let p = v["windows"][0]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            p["header"]["path"]
                .as_str()
                .is_some_and(|s| s.starts_with("nvim"))
        })
        .unwrap()
        .clone();
    let host = p["header"]["machine"].as_str().unwrap().to_string();
    let pid: mmux_proto::ids::PaneId =
        serde_json::from_value(p["pane"]["pane_id"].clone()).unwrap();
    let d = c.fake_daemon(&host).unwrap();
    let hdr = |h: &H| {
        let v = view(h);
        v["windows"][0]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["pane"] == p["pane"])
            .unwrap()["header"]
            .clone()
    };
    d.emit_event(EventData::NvimBuffer(NvimBuffer {
        pane: pid,
        event: "enter".into(),
        buf: 3,
        path: Some("/src/mmux/crates/mmuxd/src/router.rs".into()),
        modified: false,
        filetype: "rust".into(),
    }));
    until("buffer label", Duration::from_secs(5), || {
        hdr(&h)["path"] == "nvim · router.rs"
    });
    assert!(hdr(&h).get("diagnostics").is_none());
    d.emit_event(EventData::NvimDiagnostics(NvimDiagnostics {
        pane: pid,
        buf: 3,
        path: None,
        counts: NvimDiagCounts {
            error: 2,
            warn: 1,
            info: 0,
            hint: 0,
        },
        items: vec![],
    }));
    until("diag badge", Duration::from_secs(5), || {
        hdr(&h)["diagnostics"]["error"] == 2
    });
    assert_eq!(hdr(&h)["diagnostics"]["warn"], 1);
    // diagnostics for another buffer are ignored
    d.emit_event(EventData::NvimDiagnostics(NvimDiagnostics {
        pane: pid,
        buf: 9,
        path: None,
        counts: NvimDiagCounts {
            error: 7,
            ..Default::default()
        },
        items: vec![],
    }));
    // write marks clean; cursor into another buffer switches the label and drops the badge
    d.emit_event(EventData::NvimBuffer(NvimBuffer {
        pane: pid,
        event: "write".into(),
        buf: 3,
        path: Some("/src/mmux/crates/mmuxd/src/router.rs".into()),
        modified: true,
        filetype: "rust".into(),
    }));
    until("modified dot", Duration::from_secs(5), || {
        hdr(&h)["path"] == "nvim · router.rs ●"
    });
    assert_eq!(hdr(&h)["diagnostics"]["error"], 2);
    d.emit_event(EventData::NvimCursor(NvimCursor {
        pane: pid,
        buf: 4,
        path: Some("/src/mmux/fanout.rs".into()),
        line: 140,
        col: 9,
    }));
    until("cursor switch", Duration::from_secs(5), || {
        hdr(&h)["path"] == "nvim · fanout.rs"
    });
    assert!(hdr(&h).get("diagnostics").is_none());
    let st: serde_json::Value = serde_json::from_str(&c.state_json(None).unwrap()).unwrap();
    assert!(
        st.to_string().contains("\"cursor\":[140,9]"),
        "cursor kept in pane state"
    );
    // deleting the current buffer falls back to the title label
    d.emit_event(EventData::NvimBuffer(NvimBuffer {
        pane: pid,
        event: "delete".into(),
        buf: 4,
        ..Default::default()
    }));
    until("delete", Duration::from_secs(5), || {
        c.state_json(None).unwrap().contains("\"cursor\":null,\"diagnostics\":{\"error\":0,\"hint\":0,\"info\":0,\"warn\":0},\"modified\":false,\"path\":null")
    });
    assert_eq!(hdr(&h)["path"], p["header"]["path"]);
}

/// X4: fixture switches open real plugin tabs (tab strip + content from the plugin view).
#[test]
fn fixture_switch_opens_plugin_tabs() {
    let h = fixture();
    for (sw, title, kind) in [
        ("plugin-tree", "todo", "tree"),
        ("plugin-table", "bench", "table"),
        ("plugin-form", "Add todo", "form"),
        ("plugin-md", "about", "markdown"),
        ("plugin-invalid", "lint", "invalid"),
    ] {
        let r = h
            .core
            .ctl(serde_json::json!({"cmd": "fixture", "args": {"switch": sw}}));
        assert_eq!(r["ok"], true, "{sw}: {r}");
        let v = view(&h);
        let tabs: Vec<_> = v["inspector"]["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(tabs, ["Changes", "design.html", "PR #14", title], "{sw}");
        let active = v["inspector"]["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["active"] == true)
            .unwrap();
        assert_eq!(active["title"], title, "{sw}");
        assert_eq!(v["inspector"]["content"]["type"], "plugin", "{sw}");
        assert_eq!(
            v["inspector"]["content"]["model"]["body"]["kind"], kind,
            "{sw}"
        );
        // ctl element tree lists the plugin view's elements (click --el plugin.field:title …)
        let tree = h.core.tree_json(1);
        let want = match kind {
            "tree" => "plugin.item:t1",
            "table" => "plugin.row:2",
            "form" => "plugin.field:title",
            _ => "insp.content",
        };
        assert!(tree.contains(want), "{sw}: {want} not in tree");
        // back to the start-up strip for the next switch
        let n = tabs.len() - 1;
        h.core
            .dispatch(mmux_model::store::Intent::InspectorClose { index: n });
        h.core.dispatch(mmux_model::store::Intent::InspectorOpen {
            host_id: mmux_ffi::core::host_id_for("forge"),
            kind: "log".into(),
            uri: "~/.local/state/mmux/mmuxd.log".into(),
            title: Some("log".into()),
        });
    }
    let bad = h
        .core
        .ctl(serde_json::json!({"cmd": "fixture", "args": {"switch": "nope"}}));
    assert_eq!(bad["ok"], false);
}

/// A6: stale / dead / exited / reconnecting overlays come from core's pane view model.
#[test]
fn fixture_switch_pane_states() {
    let pane = |v: &serde_json::Value, m: &str| {
        v["windows"][0]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["header"]["machine"] == m)
            .unwrap()
            .clone()
    };
    let h = fixture();
    let v = view(&h);
    for m in ["atlas", "mbp", "forge"] {
        let p = pane(&v, m);
        assert_eq!(p["conn"], "live");
        assert!(p["overlay"].is_null());
        assert_eq!(p["content_alpha"], 1.0);
    }
    let cases = [
        (
            "pane-stale",
            "forge",
            "stale",
            "forge offline · last output",
            "muted",
        ),
        (
            "reconnecting",
            "atlas",
            "reconnecting",
            "reconnecting to atlas…",
            "warn",
        ),
        (
            "pane-dead",
            "forge",
            "dead",
            "pane lost · session ended on forge",
            "err",
        ),
        (
            "pane-exited",
            "atlas",
            "exited",
            "exited · status 101",
            "err",
        ),
    ];
    for (sw, m, conn, text, color) in cases {
        let h = fixture();
        assert_eq!(
            h.core
                .ctl(serde_json::json!({"cmd": "fixture", "args": {"switch": sw}}))["ok"],
            true
        );
        let p = pane(&view(&h), m);
        assert_eq!(p["conn"], conn, "{sw}");
        assert_eq!(p["overlay"], text, "{sw}");
        assert_eq!(p["overlay_color"], color, "{sw}");
        let a = p["content_alpha"].as_f64().unwrap();
        // V5: an exited screen is dimmed less than stale / dead ones
        assert!(
            if conn == "exited" { a == 0.6 } else { a < 0.6 },
            "{sw} alpha {a}"
        );
        if conn == "exited" || conn == "dead" {
            let acts: Vec<String> = p["actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| {
                    format!(
                        "{} {}",
                        a["key"].as_str().unwrap(),
                        a["title"].as_str().unwrap()
                    )
                })
                .collect();
            assert_eq!(acts, ["⏎ restart", "⌃S x close"], "{sw}");
        }
    }
}

#[test]
fn nowrap_screens_clip_at_the_pane_width() {
    use mmux_ffi::fixture::clip_nowrap;
    let t = "\x1b[?7l\x1b[1m135\x1b[0m if self.cap {\x1b[0m\nshort";
    assert_eq!(
        clip_nowrap(t, 10),
        "\x1b[?7l\x1b[1m135\x1b[0m if sel\x1b[0m\nshort"
    );
    assert_eq!(
        clip_nowrap("abcdef", 3),
        "abcdef",
        "wrapping screens are left to the emulator"
    );
}

/// R-OPEN: a `pane.open` event from a host opens the tab on THAT host, focuses it,
/// toasts, and url tabs are titled with the remote origin.
#[test]
fn fixture_pane_open_event_opens_and_focuses_tab() {
    use mmux_proto::{events::EventData, methods::PaneOpenResult, model::ResourceKind};
    let h = fixture();
    let c = &h.core;
    let d = c.fake_daemon("forge").unwrap();
    let pid = mmux_proto::ids::PaneId::new();
    d.emit_event(EventData::PaneOpen(PaneOpenResult {
        pane: pid,
        kind: ResourceKind::Url,
        uri: "http://localhost:5173/".into(),
        source: "cli".into(),
    }));
    let active = |h: &H| {
        let v = view(h);
        v["inspector"]["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["active"] == true)
            .cloned()
            .unwrap_or_default()
    };
    until("url tab", Duration::from_secs(5), || {
        active(&h)["title"] == "localhost:5173"
    });
    assert_eq!(active(&h)["kind"], "url");
    let v = view(&h);
    assert_eq!(v["inspector"]["visible"], true);
    assert!(
        h.obs
            .rec
            .lock()
            .unwrap()
            .states
            .iter()
            .any(|s| s.to_string().contains("forge · opening localhost:5173")),
        "toast shown"
    );
    // a page from another pane: new tab, focused; the same one again just refocuses
    d.emit_event(EventData::PaneOpen(PaneOpenResult {
        pane: pid,
        kind: ResourceKind::Page,
        uri: "/home/dev/out/report.html".into(),
        source: "osc".into(),
    }));
    until("page tab", Duration::from_secs(5), || {
        active(&h)["title"] == "report.html"
    });
    let n = view(&h)["inspector"]["tabs"].as_array().unwrap().len();
    d.emit_event(EventData::PaneOpen(PaneOpenResult {
        pane: pid,
        kind: ResourceKind::Url,
        uri: "http://localhost:5173/".into(),
        source: "click".into(),
    }));
    until("refocus", Duration::from_secs(5), || {
        active(&h)["title"] == "localhost:5173"
    });
    assert_eq!(
        view(&h)["inspector"]["tabs"].as_array().unwrap().len(),
        n,
        "no duplicate tab"
    );
}
