//! h01: core types that are fully implemented (Rgba, Rect, MonoMeasure, Diag), the Boa smoke, and the
//! EngineHandle thread round-trip.

use std::sync::Arc;

use mmux_herdr::js::runtime::eval_module_smoke;
use mmux_herdr::*;
use serde_json::{json, Value};
use tokio::sync::oneshot;

#[test]
fn rgba_parse_table() {
    let ok: &[(&str, Rgba)] = &[
        ("#000", Rgba(0, 0, 0, 255)),
        ("#fff", Rgba(255, 255, 255, 255)),
        ("#f80", Rgba(0xff, 0x88, 0x00, 255)),
        ("#1a2", Rgba(0x11, 0xaa, 0x22, 255)),
        ("#ABC", Rgba(0xaa, 0xbb, 0xcc, 255)),
        ("#000000", Rgba(0, 0, 0, 255)),
        ("#1e1e2e", Rgba(0x1e, 0x1e, 0x2e, 255)),
        ("#FfA07a", Rgba(0xff, 0xa0, 0x7a, 255)),
        ("#11223344", Rgba(0x11, 0x22, 0x33, 0x44)),
        ("#ffffff00", Rgba(255, 255, 255, 0)),
        ("#0000007F", Rgba(0, 0, 0, 0x7f)),
    ];
    for (s, want) in ok {
        assert_eq!(Rgba::parse(s), Ok(*want), "{s}");
        assert_eq!(s.parse::<Rgba>(), Ok(*want), "FromStr {s}");
    }
    let bad = [
        "",
        "#",
        "fff",
        "#ff",
        "#ffff",
        "#fffff",
        "#fffffff",
        "#fffffffff",
        "#ggg",
        "#12345g",
        " #fff",
        "#fff ",
        "red",
        "rgb(0,0,0)",
        "#+12",
        "#１２３",
    ];
    for s in bad {
        let e = Rgba::parse(s).expect_err(s);
        assert_eq!(e.0, s);
    }
}

#[test]
fn rgba_hex_round_trip() {
    assert_eq!(Rgba(0x1e, 0x1e, 0x2e, 255).to_hex(), "#1e1e2e");
    assert_eq!(Rgba(1, 2, 3, 4).to_string(), "#01020304");
    for s in ["#1e1e2e", "#01020304", "#ffffff"] {
        assert_eq!(Rgba::parse(s).unwrap().to_hex(), s);
    }
    assert_eq!(
        Rgba(10, 20, 30, 200).with_alpha_mul(0.5),
        Rgba(10, 20, 30, 100)
    );
}

#[test]
fn rect_ops() {
    let r = Rect::new(10.0, 20.0, 100.0, 50.0);
    assert_eq!((r.right(), r.bottom()), (110.0, 70.0));
    assert!(r.contains(10.0, 20.0));
    assert!(r.contains(109.9, 69.9));
    assert!(!r.contains(110.0, 30.0), "right edge is outside");
    assert!(!r.contains(50.0, 70.0), "bottom edge is outside");
    assert!(!r.contains(9.9, 30.0));
    let o = Rect::new(60.0, 0.0, 100.0, 40.0);
    assert_eq!(r.intersect(&o), Some(Rect::new(60.0, 20.0, 50.0, 20.0)));
    assert_eq!(
        r.intersect(&Rect::new(110.0, 20.0, 5.0, 5.0)),
        None,
        "touching edges do not overlap"
    );
    assert_eq!(r.union(&o), Rect::new(10.0, 0.0, 150.0, 70.0));
    assert_eq!(r.union(&Rect::ZERO), r);
    assert_eq!(Rect::ZERO.union(&r), r);
    assert_eq!(r.translate(-10.0, 5.0), Rect::new(0.0, 25.0, 100.0, 50.0));
    assert_eq!(r.inset(5.0), Rect::new(15.0, 25.0, 90.0, 40.0));
    assert_eq!(r.inset(40.0).h, 0.0, "inset clamps at zero");
    assert!(Rect::new(0.0, 0.0, 0.0, 5.0).is_empty());
}

#[test]
fn mono_measure() {
    let m = MonoMeasure;
    let f = FontSpec::new("JetBrains Mono", 10.0);
    // 0.6 * 10 = 6 per char, 1.25 * 10 = 12.5 per line
    assert_eq!(m.measure("abcd", &f, None), (24.0, 12.5));
    assert_eq!(m.measure("", &f, None), (0.0, 12.5));
    assert_eq!(
        m.measure("héllo", &f, None),
        (30.0, 12.5),
        "chars, not bytes"
    );
    assert_eq!(m.measure("ab\nabcdef", &f, None), (36.0, 25.0));
    // wrap: 20 / 6 → 3 chars per row; 7 chars → 3 rows
    assert_eq!(m.measure("abcdefg", &f, Some(20.0)), (18.0, 37.5));
    // narrower than one char still places one char per row
    assert_eq!(m.measure("ab", &f, Some(1.0)), (6.0, 25.0));
    // fits: unchanged
    assert_eq!(m.measure("abc", &f, Some(100.0)), (18.0, 12.5));
}

#[test]
fn diag_display_and_levels() {
    let d = Diag::error("mods/x/main.js", "boom").at(12);
    assert_eq!(d.to_string(), "mods/x/main.js:12: error: boom");
    assert!(d.is_error());
    let w = Diag::warn("layouts/a.json", "unknown key \"foo\"");
    assert_eq!(
        w.to_string(),
        "layouts/a.json: warning: unknown key \"foo\""
    );
    assert!(!w.is_error());
    assert_eq!(Diag::info("f", "m").level, Level::Info);
    assert!(Level::Error > Level::Warn && Level::Warn > Level::Info);
    let j = serde_json::to_value(&d).unwrap();
    assert_eq!(
        j,
        json!({"file": "mods/x/main.js", "line": 12, "msg": "boom", "level": "error"})
    );
}

#[test]
fn display_items_serialize() {
    let item = DisplayItem::Rect {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        fill: Some(Paint::Solid(Rgba(1, 2, 3, 255))),
        radius: Corners::all(2.0),
        border: None,
        shadow: None,
        opacity: 1.0,
    };
    let j = serde_json::to_value(&item).unwrap();
    assert_eq!(j["t"], "rect");
    assert_eq!(j["fill"], json!({"solid": [1, 2, 3, 255]}));
    let back: DisplayItem = serde_json::from_value(j).unwrap();
    assert_eq!(back, item);
    let svg = DisplayItem::Svg {
        rect: Rect::ZERO,
        paths: Arc::new(SvgPaths::default()),
        tint: None,
        rotate_deg: 0.0,
        opacity: 1.0,
    };
    let back: DisplayItem = serde_json::from_str(&serde_json::to_string(&svg).unwrap()).unwrap();
    assert_eq!(back, svg);
    for ev in [Input::WindowActive(true), Input::Tick { now_ms: 5 }] {
        let s = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<Input>(&s).unwrap(), ev);
    }
    let e = Effect::PlaySound("a.wav".into());
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"t": "play_sound", "v": "a.wav"})
    );
}

#[test]
fn boa_module_smoke() {
    let r = eval_module_smoke().expect("smoke module evaluates");
    assert!(r.pending_before_jobs, "await must defer to the job queue");
    assert_eq!(r.value, json!({"answer": 42, "missing": true}));
}

struct FakeData;
impl HerdrData for FakeData {
    fn snapshot(&self) -> DataSnapshot {
        DataSnapshot {
            generation: 7,
            ..Default::default()
        }
    }
    fn run(&self, _cmd: &str, _args: Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn exec(&self, _req: ExecReq) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult::default());
        rx
    }
    fn hc(&self, _args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        oneshot::channel().1
    }
}

#[test]
fn engine_handle_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let h = EngineHandle::spawn(
        Home::new(dir.path()),
        Arc::new(FakeData),
        Arc::new(MonoMeasure),
    )
    .unwrap();
    // an empty home has no layouts: unknown names fail, off (None) always works
    assert!(h.set_layout(Some("pixel-hq".into())).is_err());
    assert_eq!(h.set_layout(None), Ok(()));
    assert_eq!(h.set_theme("graphite".into()), Ok(()));
    assert!(h
        .input(Input::Resize {
            w: 800.0,
            h: 600.0,
            scale: 2.0
        })
        .is_empty());
    h.data_changed();
    assert_eq!(h.frame(0), Some(Frame::default()));
    // only the failed set_layout above
    assert!(h.diags().iter().all(|d| d.to_string().contains("pixel-hq")), "{:?}", h.diags());
    let (layout, generation) = h
        .call(
            |e| {
                (
                    e.layout_name().map(str::to_string),
                    e.data().snapshot().generation,
                )
            },
            None,
        )
        .unwrap();
    assert_eq!((layout.as_deref(), generation), (None, 7));
    // The engine's JS context is live on its thread.
    let v = h
        .call(
            |e| {
                e.js()
                    .eval(boa_engine::Source::from_bytes("1 + 2"))
                    .map(|v| v.as_number())
                    .ok()
                    .flatten()
            },
            None,
        )
        .unwrap();
    assert_eq!(v, Some(3.0));
}

#[test]
fn home_from_env_override() {
    // Only reads the var we set; never touches the real ~/.config.
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var(home::HOME_ENV, dir.path());
    assert_eq!(Home::from_env().unwrap().root(), dir.path());
}
