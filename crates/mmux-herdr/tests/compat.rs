//! herdr-app compatibility gaps found by running third-party layouts (herdr-office, estro, middle-earth,
//! critters, herdr-lumiere, code-garden, Herdr-Roundup, persona5, hr808, project-pals). Each test drives a
//! minimal mmux-written fixture (tests/fixtures/compat, see its README) through the real engine, headless,
//! in a temp home (never ~/.config).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mmux_herdr::check::{load_check, CheckData, CheckPlan};
use mmux_herdr::{DisplayItem, Engine, Home, Input, Level, Mods, MonoMeasure, Rect};
use serde_json::json;
use tempfile::TempDir;

/// The shipped defaults, as `mmux herdr seed` writes them.
mod defaults {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/defaults/seed.rs"));
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compat")
}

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

/// A temp home: the seeded defaults plus the compat fixtures.
fn home() -> TempDir {
    let dir = TempDir::new().unwrap();
    defaults::seed(dir.path()).unwrap();
    copy_dir(&fixtures(), dir.path());
    dir
}

fn diag_lines(diags: &[mmux_herdr::Diag], level: Option<Level>) -> Vec<String> {
    diags
        .iter()
        .filter(|d| level.is_none_or(|l| d.level == l))
        .map(|d| d.to_string())
        .collect()
}

/// The engine over `home`, showing one mod alone in the window.
struct Fx {
    e: Engine,
    now: u64,
}

impl Fx {
    fn new(home: &Path, m: &str) -> Fx {
        let mut e = Engine::new(
            Home::new(home),
            Arc::new(CheckData::default()),
            Arc::new(MonoMeasure),
        );
        e.runtime().set_watch_interval(0);
        e.runtime().set_offline(true);
        e.input(Input::Resize {
            w: 1440.0,
            h: 900.0,
            scale: 2.0,
        });
        e.set_layout_tree(
            &format!("compat-{m}"),
            &json!({"type": "block", "content": {"mod": m}}),
        )
        .unwrap_or_else(|d| panic!("{m}: {d:?}"));
        let mut fx = Fx { e, now: 0 };
        fx.frames(2);
        fx
    }
    fn frames(&mut self, n: usize) -> mmux_herdr::Frame {
        let mut f = None;
        for _ in 0..n {
            self.now += 16;
            self.e.input(Input::Tick { now_ms: self.now });
            f = Some(self.e.frame(self.now));
        }
        f.unwrap()
    }
    /// Runs host time forward `ms` in frames.
    fn run_ms(&mut self, ms: u64) -> mmux_herdr::Frame {
        self.frames((ms / 16 + 1) as usize)
    }
    fn texts(&mut self) -> Vec<String> {
        self.frames(1)
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
    fn diags(&self, level: Option<Level>) -> Vec<String> {
        diag_lines(&self.e.diags(), level)
    }
    fn rect(&self, m: &str, id: &str) -> Option<Rect> {
        self.e.element_rect(m, id)
    }
    fn move_to(&mut self, r: Rect) {
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.e.input(Input::MouseMove {
            x,
            y,
            mods: Mods::default(),
        });
    }
    fn click(&mut self, r: Rect) {
        self.move_to(r);
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let mods = Mods::default();
        self.e.input(Input::MouseDown {
            x,
            y,
            button: 0,
            clicks: 1,
            mods,
        });
        self.e.input(Input::MouseUp {
            x,
            y,
            button: 0,
            mods,
        });
    }
    fn key(&mut self, key: &str) {
        self.e.input(Input::Key {
            key: key.into(),
            chars: None,
            mods: Mods::default(),
            held: false,
        });
    }
}

// ------------------------------------------------------------------------------------------------ A1

/// herdr-office & co. place herdr-app's built-in chrome mods; `mmux herdr seed` must ship them.
#[test]
fn a1_builtin_chrome_mods_are_seeded_and_load() {
    for m in ["workspace-chrome", "spaces", "tabs", "workspace-status"] {
        for f in ["main.js", "mod.json"] {
            let rel = format!("mods/{m}/{f}");
            assert!(
                defaults::FILES.iter().any(|(p, _)| *p == rel),
                "{rel} is not in the seeded defaults"
            );
        }
    }
    let dir = home();
    let plan = CheckPlan {
        layouts: vec!["chrome".into()],
        mods: Vec::new(),
    };
    let r = load_check(&Home::new(dir.path()), &[], &plan, Arc::new(MonoMeasure));
    assert!(
        r.failed_mods.is_empty(),
        "failed: {:?}\n{:#?}",
        r.failed_mods,
        diag_lines(&r.diags, None)
    );
    for m in ["workspace-chrome", "spaces", "tabs", "workspace-status"] {
        assert!(
            r.loaded_mods.iter().any(|l| l == m),
            "{m} not loaded: {:?}",
            r.loaded_mods
        );
    }
    let errs = diag_lines(&r.diags, Some(Level::Error));
    assert!(errs.is_empty(), "{errs:#?}");
}

/// A mod folder the person already has under a default's name stays theirs; a folder we seeded before
/// (workspace-chrome's icons) gets the files added later.
#[test]
fn a1_seed_fills_our_mod_folders_and_leaves_the_persons_alone() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    // an older mmux seeded only workspace-chrome's icons
    std::fs::create_dir_all(root.join("mods/workspace-chrome")).unwrap();
    std::fs::create_dir_all(root.join(".state")).unwrap();
    std::fs::write(root.join("mods/workspace-chrome/x.svg"), "<svg/>").unwrap();
    std::fs::write(root.join(".state/seeded"), "mods/workspace-chrome/x.svg\n").unwrap();
    // the person's own `tabs` mod
    std::fs::create_dir_all(root.join("mods/tabs")).unwrap();
    std::fs::write(root.join("mods/tabs/link.js"), "export default {};").unwrap();
    let r = defaults::seed(root).unwrap();
    assert!(
        r.written
            .iter()
            .any(|p| p == "mods/workspace-chrome/main.js"),
        "{:?}",
        r.written
    );
    assert!(root.join("mods/workspace-chrome/main.js").is_file());
    assert!(
        !root.join("mods/tabs/main.js").exists(),
        "default written into the person's mod"
    );
    assert!(!root.join("mods/tabs/win-close.svg").exists());
    assert!(
        r.kept.iter().any(|p| p == "mods/tabs/main.js"),
        "{:?}",
        r.kept
    );
    assert!(r.written.iter().any(|p| p == "mods/spaces/main.js"));
    // and a second seed changes nothing
    let again = defaults::seed(root).unwrap();
    assert!(
        again.written.is_empty() && again.kept.is_empty(),
        "{again:?}"
    );
}

// ------------------------------------------------------------------------------------------------ A3

#[test]
fn a3_gpui_base_popup_and_textarea() {
    let dir = home();
    let mut fx = Fx::new(dir.path(), "c-base");
    let m = "c-base";
    assert!(fx.diags(None).is_empty(), "{:#?}", fx.diags(None));

    // Popup (top_left): its content hangs below the trigger, left edges aligned, out of the flow
    let trig = fx.rect(m, "pop-trigger").expect("popup trigger drawn");
    let body = fx.rect(m, "pop-body").expect("popup content drawn");
    assert_eq!(
        (body.x, body.y),
        (trig.x, trig.y + trig.h),
        "anchored top_left under the trigger"
    );
    let next = fx.rect(m, "next").unwrap();
    assert_eq!(
        next.y,
        trig.y + trig.h + 40.0,
        "the popup's content takes no room in the column"
    );

    // Textarea: `rows: 3` makes it three lines tall; Enter inserts a line
    let area = fx.rect(m, "area").expect("textarea drawn");
    assert!(area.h > next.h * 2.0, "three rows tall: {area:?}");
    fx.click(area);
    for (key, chars) in [("x", Some("x")), ("enter", None), ("y", Some("y"))] {
        fx.e.input(Input::Key {
            key: key.into(),
            chars: chars.map(str::to_string),
            mods: Mods::default(),
            held: false,
        });
    }
    let t = fx.texts();
    assert!(t.iter().any(|t| t == r#"value "x\ny""#), "{t:?}");
    let errs = fx.diags(Some(Level::Error));
    assert!(errs.is_empty(), "{errs:#?}");
}

// ------------------------------------------------------------------------------------------------ A10

#[test]
fn a10_surface_and_style_methods() {
    let dir = home();
    let mut fx = Fx::new(dir.path(), "c-surfaces");
    let m = "c-surfaces";
    assert!(
        fx.diags(None).is_empty(),
        "no errors, no unknown-method warnings: {:#?}",
        fx.diags(None)
    );

    // Popover (anchor top_left): controlled, closed → no content; a press on the trigger asks to open,
    // a press in the content does nothing, Escape and a press outside ask to close
    let menu = fx.rect(m, "menu-trigger").unwrap();
    assert!(
        fx.rect(m, "menu-body").is_none(),
        "a closed popover draws no content"
    );
    fx.click(menu);
    fx.frames(2);
    let open = fx
        .rect(m, "menu-body")
        .expect("opened by on_open_change(true)");
    assert_eq!((open.x, open.y), (menu.x, menu.y + menu.h));
    assert!(
        fx.texts().iter().any(|t| t == "changes true"),
        "{:?}",
        fx.texts()
    );
    fx.click(open);
    fx.frames(2);
    assert!(
        fx.rect(m, "menu-body").is_some(),
        "a press inside the content keeps it open"
    );
    fx.key("escape");
    fx.frames(2);
    assert!(fx.rect(m, "menu-body").is_none(), "Escape closed it");
    fx.click(menu);
    fx.frames(2);
    fx.click(fx.rect(m, "boxed").unwrap());
    fx.frames(2);
    assert!(
        fx.rect(m, "menu-body").is_none(),
        "a press outside closed it"
    );
    assert!(
        fx.texts()
            .iter()
            .any(|t| t == "changes true,false,true,false"),
        "{:?}",
        fx.texts()
    );

    // HoverCard (anchor top_right): shown while hovered; never calls on_open_change (as in herdr-app)
    let card = fx.rect(m, "card-trigger").unwrap();
    assert!(fx.rect(m, "card-body").is_none(), "hidden until hovered");
    fx.move_to(card);
    fx.frames(2);
    let shown = fx.rect(m, "card-body").expect("shown while hovered");
    assert_eq!(
        shown.x + shown.w,
        card.x + card.w,
        "right edges aligned (top_right)"
    );
    assert_eq!(shown.y, card.y + card.h);
    fx.move_to(Rect::new(1400.0, 880.0, 1.0, 1.0));
    fx.frames(2);
    assert!(fx.rect(m, "card-body").is_none(), "hidden again");
    assert!(!fx.texts().iter().any(|t| t.contains("hovercard")));

    // .border_3() and .shadow_xs() are real style ops
    use mmux_herdr::kit::builders::zero_arg_ops;
    use mmux_herdr::kit::style::{Sides, StyleOp};
    assert_eq!(
        zero_arg_ops("border_3"),
        Some(vec![StyleOp::BorderWidth(Sides::ALL, 3.0)])
    );
    assert!(
        matches!(zero_arg_ops("shadow_xs").as_deref(), Some([StyleOp::Shadows(s)]) if s.len() == 1)
    );
    let errs = fx.diags(Some(Level::Error));
    assert!(errs.is_empty(), "{errs:#?}");
}

// ------------------------------------------------------------------------------------------------ A4

#[test]
fn a4_buffer_and_crypto_modules() {
    let dir = home();
    let mut fx = Fx::new(dir.path(), "c-node");
    assert!(fx.diags(None).is_empty(), "{:#?}", fx.diags(None));
    assert!(
        fx.texts().iter().any(|t| t == "node ok"),
        "{:?}",
        fx.texts()
    );
}

// ------------------------------------------------------------------------------------------------ A5

#[test]
fn a5_cx_new_mounts_a_retained_nested_view() {
    let dir = home();
    let mut fx = Fx::new(dir.path(), "c-nested");
    assert!(fx.diags(None).is_empty(), "{:#?}", fx.diags(None));
    let has = |fx: &mut Fx, s: &str| fx.texts().iter().any(|t| t == s);
    assert!(has(&mut fx, "tick 0"), "{:?}", fx.texts());
    assert!(
        has(&mut fx, "refused in render"),
        "cx.new during render throws"
    );
    fx.run_ms(220);
    assert!(
        has(&mut fx, "tick 2"),
        "the child's own timer re-renders it: {:?}",
        fx.texts()
    );
    fx.run_ms(800);
    let t = fx.texts();
    assert!(
        t.iter().any(|s| s.starts_with("tock ")),
        "set_props ran update(): {t:?}"
    );
    assert!(
        fx.rect("c-nested", "ticker").is_some(),
        "the child's elements are in the tree"
    );
    let errs = fx.diags(Some(Level::Error));
    assert!(errs.is_empty(), "{errs:#?}");
}

// ------------------------------------------------------------------------------------------------ A6

#[test]
fn a6_window_viewport_size() {
    let dir = home();
    let mut fx = Fx::new(dir.path(), "c-viewport");
    assert!(fx.diags(None).is_empty(), "{:#?}", fx.diags(None));
    assert!(
        fx.texts().iter().any(|t| t == "viewport 1440x900"),
        "{:?}",
        fx.texts()
    );
    fx.e.input(Input::Resize {
        w: 1000.0,
        h: 700.0,
        scale: 2.0,
    });
    fx.e.runtime().invalidate_all();
    assert!(
        fx.texts().iter().any(|t| t == "viewport 1000x700"),
        "{:?}",
        fx.texts()
    );
}

// ------------------------------------------------------------------------------------------------ A7

#[test]
fn a7_fs_writes_stay_in_the_app_home() {
    let outer = TempDir::new().unwrap();
    let dir = home();
    let root = dir.path();
    let outside = outer.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outer.path().join("c-fs-keep.txt"), "keep").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link-out")).unwrap();
        std::os::unix::fs::symlink(outer.path().join("nowhere.txt"), root.join("dangling"))
            .unwrap();
    }
    // `${home}/../x` must land next to the home: put the home one level down inside `outer`
    let nested = outer.path().join("home");
    std::fs::rename(root, &nested).unwrap();
    let mut fx = Fx::new(&nested, "c-fs");
    fx.run_ms(200);
    let errs = fx.diags(None);
    assert!(errs.is_empty(), "{errs:#?}");
    assert!(fx.texts().iter().any(|t| t == "fs ok"), "{:?}", fx.texts());
    // the writes happened in the home, the escapes did not
    assert_eq!(
        std::fs::read_to_string(nested.join("cache/c-fs/relative.txt")).unwrap(),
        "rel"
    );
    assert!(nested.join("cache/c-fs").is_dir() && !nested.join("cache/c-fs/deep").exists());
    for p in ["c-fs-escape.txt", "c-fs-escape-dir", "nowhere.txt"] {
        assert!(
            !outer.path().join(p).exists(),
            "{p} written outside the home"
        );
    }
    assert!(!Path::new("/tmp/c-fs-escape.txt").exists());
    assert_eq!(
        std::fs::read_dir(&outside).unwrap().count(),
        0,
        "nothing through the symlink"
    );
    assert_eq!(
        std::fs::read_to_string(outer.path().join("c-fs-keep.txt")).unwrap(),
        "keep"
    );
    std::fs::rename(&nested, root).unwrap(); // TempDir cleans up
}
