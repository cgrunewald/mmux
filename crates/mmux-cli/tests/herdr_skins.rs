//! Skins on / off / removed: `mmux herdr enable | disable | toggle | rm | restore | trash | list`. Every run
//! sets `MMUX_HERDR_HOME`, `HOME` and `TMPDIR` to temp dirs (never the real home), `MMUX_CTL` to a socket that
//! does not exist (no app), and stdin is never a terminal. The live-app test runs a headless core (mmux-ffi
//! fixture mode) on its own ctl socket.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mmux"))
}

struct T {
    dir: tempfile::TempDir,
}

impl T {
    fn new() -> T {
        let t = T {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(t.dir.path().join("tmp")).unwrap();
        t
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("herdr")
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.home().join(rel)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(bin())
            .arg("herdr")
            .args(args)
            .env("MMUX_HERDR_HOME", self.home())
            .env("HOME", self.dir.path())
            .env("TMPDIR", self.dir.path().join("tmp"))
            .env("MMUX_CTL", "/nonexistent/ctl.sock")
            .env("MMUX_CONFIG", "/nonexistent/config.toml")
            .env_remove("HERDR_APP_HOME")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str], code: i32) -> String {
        let o = self.run(args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(o.status.code(), Some(code), "mmux herdr {args:?}:\n{text}");
        text
    }
    fn json(&self, rel: &str) -> Value {
        fs::read_to_string(self.p(rel))
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap_or(Value::Null)
    }
    fn list(&self) -> Value {
        let o = self.run(&["list", "--json"]);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn skin(&self, name: &str) -> Value {
        self.list()["skins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .cloned()
            .unwrap_or(Value::Null)
    }
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            fs::copy(e.path(), t).unwrap();
        }
    }
}

fn px_home(t: &T) {
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr/tests/fixtures/px-home"),
        &t.home(),
    );
}

const VIEW: &str = "import { View, div } from 'gpui-kit';\nexport default class V extends View { render(cx) { return div(); } }\n";
const THEME: &str = r##"{"background":"#101010","foreground":"#e0e0e0","selection":"#303030","cursor":"#ffffff","ansi":["#000000","#cc0000","#00cc00","#cccc00","#0000cc","#cc00cc","#00cccc","#cccccc","#555555","#ff5555","#55ff55","#ffff55","#5555ff","#ff55ff","#55ffff","#ffffff"]}"##;

/// The pre-review Pixel HQ home: the first command grandfathers `pixel-hq` (its layout + company-* mods).
#[test]
fn enable_disable_round_trip_keeps_the_approval_and_hides_the_layout() {
    let t = T::new();
    px_home(&t);
    // existing homes: everything on
    let s = t.skin("pixel-hq");
    assert_eq!(s["enabled"], true, "{s}");
    assert_eq!(s["status"], "grandfathered", "{s}");
    assert!(
        s["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "company-agents"),
        "{s}"
    );
    let mmux = t.skin("mmux");
    assert_eq!(mmux["enabled"], true);
    assert_eq!(mmux["status"], "first-party");
    let approvals = fs::read(t.p(".state/approvals.json")).unwrap();

    let out = t.ok(&["disable", "pixel-hq"], 0);
    assert!(out.contains("pixel-hq off"), "{out}");
    assert_eq!(t.skin("pixel-hq")["enabled"], false);
    assert!(t.json(".state/skins.json")["disabled"]["pixel-hq"].is_object());
    // off ≠ revoked: the approvals store is untouched
    assert_eq!(fs::read(t.p(".state/approvals.json")).unwrap(), approvals);
    // hidden from `use` (and from the layout list), with the way back in the message
    let out = t.ok(&["use", "pixel-hq"], 1);
    assert!(out.contains("mmux herdr enable pixel-hq"), "{out}");
    let l = t.list();
    let layout = l["layouts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "pixel-hq")
        .unwrap()
        .clone();
    assert_eq!(layout["off"], true, "{l}");
    let theme = l["themes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "pixel-hq")
        .unwrap()
        .clone();
    assert_eq!(theme["off"], true, "{l}");
    let out = t.ok(&["theme", "pixel-hq"], 1);
    assert!(out.contains("mmux herdr enable pixel-hq"), "{out}");
    let text = t.ok(&["list"], 0);
    assert!(text.contains("○   pixel-hq"), "{text}");
    assert!(text.contains("●   mmux"), "{text}");
    // the check still checks it (turned off ≠ gone)
    t.ok(&["check", "pixel-hq"], 0);

    // a mod of the skin names it too (`mods/<name>`), and toggle flips
    let out = t.ok(&["toggle", "mods/company-agents"], 0);
    assert!(out.contains("pixel-hq on"), "{out}");
    assert_eq!(t.skin("pixel-hq")["enabled"], true);
    assert_eq!(
        fs::read(t.p(".state/approvals.json")).unwrap(),
        approvals,
        "on again: same approval"
    );
    t.ok(&["toggle", "pixel-hq"], 0);
    // enabling never shows it; --use does
    t.ok(&["enable", "pixel-hq"], 0);
    assert_ne!(t.json("picks.json")["layout"], "pixel-hq");
    t.ok(&["disable", "pixel-hq"], 0);
    let out = t.ok(&["enable", "pixel-hq", "--use"], 0);
    assert!(out.contains("layout pixel-hq"), "{out}");
    assert_eq!(t.json("picks.json")["layout"], "pixel-hq");
    let s = t.skin("pixel-hq");
    assert_eq!(
        (s["enabled"].clone(), s["showing"].clone()),
        (json!(true), json!(true)),
        "{s}"
    );
    assert!(t.ok(&["list"], 0).contains("● * pixel-hq"));
    // unknown names list what there is
    let out = t.ok(&["disable", "nope"], 1);
    assert!(
        out.contains("no skin \"nope\"") && out.contains("pixel-hq"),
        "{out}"
    );
}

#[test]
fn disabling_the_showing_skin_falls_back_to_mmuxs_own_ui() {
    let t = T::new();
    px_home(&t);
    t.ok(&["use", "pixel-hq"], 0);
    assert_eq!(t.json("shared.json")["layout"], "pixel-hq");
    let out = t.ok(&["disable", "pixel-hq"], 0);
    assert!(
        out.contains("was showing") && out.contains("mmux's own UI"),
        "{out}"
    );
    // `use off` semantics: the pick says off, shared.json has no layout
    assert_eq!(t.json("picks.json")["layout"], "off");
    assert!(t.json("shared.json").get("layout").is_none());
    assert!(t.list()["layout"].is_null());
    // a picked theme of the skin goes too (the next layout's own theme applies)
    t.ok(&["enable", "pixel-hq", "--use"], 0);
    t.ok(&["theme", "pixel-hq"], 0);
    t.ok(&["disable", "pixel-hq"], 0);
    assert!(
        t.json("picks.json").get("theme").is_none(),
        "{}",
        t.json("picks.json")
    );
    t.ok(&["check"], 0);
}

/// A name that is both a layout and a mod: the bare name is the layout's skin (check's rule), `mods/<n>` the mod's.
#[test]
fn a_bare_name_is_the_layout() {
    let t = T::new();
    write(
        &t.p("layouts/hq.json"),
        r#"{"id":"root","type":"row","children":[{"id":"a","type":"block","content":{"mod":"desk"}}]}"#,
    );
    write(&t.p("mods/desk/main.js"), VIEW);
    write(&t.p("mods/hq/main.js"), VIEW);
    t.ok(&["seed"], 0);
    let mut a = t.json(".state/approvals.json");
    // (grandfathering grouped the stray mod `hq` with layout hq; say it came with a `tools` bundle instead)
    a["bundles"]["hq"]["mods"]
        .as_object_mut()
        .unwrap()
        .remove("hq");
    a["bundles"]["tools"] =
        json!({"status": "approved", "mods": {"hq": "sha256:x"}, "layouts": [], "kinds": []});
    write(&t.p(".state/approvals.json"), &a.to_string());
    t.ok(&["disable", "hq"], 0);
    assert_eq!(t.skin("hq")["enabled"], false);
    assert_eq!(t.skin("tools")["enabled"], true);
    t.ok(&["disable", "mods/hq"], 0);
    assert_eq!(t.skin("tools")["enabled"], false);
}

/// Skin `office` installed with `add` (layout + preview, mods desk + lobby, themes office + shared-t); layout
/// `plain` (another skin) uses lobby and shared-t; office's record also lists mmux's seeded `toast`.
fn office_home(t: &T) {
    let src = t.dir.path().join("src");
    write(
        &src.join("layouts/office.json"),
        r#"{"id":"root","type":"row","theme":"office","children":[
        {"id":"a","type":"block","content":{"mod":"desk"}},{"id":"b","type":"block","content":{"mod":"lobby"}}]}"#,
    );
    write(&src.join("layouts/office.svg"), "<svg/>");
    write(&src.join("mods/desk/main.js"), "import { exec } from 'herdr';\nimport { View, div } from 'gpui-kit';\nexport default class V extends View { init() { exec('true', []); } render(cx) { return div(); } }\n");
    write(&src.join("mods/desk/run.sh"), "echo hi\n");
    write(&src.join("mods/lobby/main.js"), VIEW);
    write(&src.join("themes/office.json"), THEME);
    write(&src.join("themes/shared-t.json"), THEME);
    t.ok(&["add", src.to_str().unwrap(), "--approve"], 0);
    write(
        &t.p("layouts/plain.json"),
        r#"{"id":"root","type":"row","theme":"shared-t","children":[{"id":"b","type":"block","content":{"mod":"lobby"}}]}"#,
    );
    write(&t.p("layouts/.state/office.json"), "{}");
    let mut a = t.json(".state/approvals.json");
    let h = mmux_herdr::audit::bundle::mod_hash(&t.home(), "toast").unwrap();
    a["bundles"]["office"]["mods"]["toast"] = json!(h);
    write(&t.p(".state/approvals.json"), &a.to_string());
}

fn files_under(root: &Path) -> Vec<String> {
    fn walk(root: &Path, d: &Path, out: &mut Vec<String>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.push(p.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut v = Vec::new();
    if root.is_dir() {
        walk(root, root, &mut v);
    }
    v.sort();
    v
}

#[test]
fn rm_trashes_only_the_skins_own_files_and_restore_brings_them_back() {
    let t = T::new();
    office_home(&t);
    t.ok(&["use", "office"], 0);
    let before: Vec<(String, Vec<u8>)> = [
        "layouts/office.json",
        "layouts/office.svg",
        "mods/desk/main.js",
        "mods/desk/run.sh",
        "themes/office.json",
    ]
    .iter()
    .map(|r| (r.to_string(), fs::read(t.p(r)).unwrap()))
    .collect();
    let rec = t.json(".state/approvals.json")["bundles"]["office"].clone();
    assert_eq!(rec["status"], "approved");

    // no terminal, no --yes: refused, nothing moved, what would go is listed
    let out = t.ok(&["rm", "office"], 3);
    assert!(out.contains("--yes") && out.contains("mods/desk"), "{out}");
    assert!(t.p("mods/desk").is_dir() && !t.p(".trash").exists());

    let out = t.ok(&["uninstall", "office", "--yes"], 0);
    // what stays and why
    assert!(
        out.contains("kept mods/lobby") && out.contains("plain"),
        "{out}"
    );
    assert!(out.contains("kept themes/shared-t.json"), "{out}");
    assert!(
        out.contains("kept mods/toast") && out.contains("mmux's own"),
        "{out}"
    );
    for (r, _) in &before {
        assert!(!t.p(r).exists(), "{r} should be in the trash");
    }
    assert!(!t.p("layouts/.state/office.json").exists());
    for keep in [
        "mods/lobby/main.js",
        "themes/shared-t.json",
        "mods/toast/main.js",
        "layouts/plain.json",
        "layouts/mmux.json",
    ] {
        assert!(t.p(keep).exists(), "{keep} must stay");
    }
    let trash = fs::read_dir(t.p(".trash"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect::<Vec<_>>();
    assert_eq!(trash.len(), 1);
    assert!(trash[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("office-"));
    let inside = files_under(&trash[0]);
    for (r, _) in &before {
        assert!(inside.contains(r), "{r} not in {inside:?}");
    }
    // approval, on/off and the pick go; the kept mod lobby now belongs to plain at its approved hash
    let a = t.json(".state/approvals.json");
    assert!(a["bundles"].get("office").is_none(), "{a}");
    assert_eq!(
        a["bundles"]["plain"]["mods"]["lobby"], rec["mods"]["lobby"],
        "{a}"
    );
    // ...and only for what lobby's own code does (nothing): office's `exec` approval does not travel with it
    assert_eq!(a["bundles"]["plain"]["kinds"], json!([]), "{a}");
    assert_eq!(a["bundles"]["plain"]["summary"], "none", "{a}");
    assert_eq!(t.json("picks.json")["layout"], "off");
    t.ok(&["audit", "--installed"], 0);
    let out = t.ok(&["trash"], 0);
    assert!(out.contains("office"), "{out}");
    t.ok(&["check"], 0);

    // restore: the same bytes back, the approval record back (office's own mods still hash as approved)
    let out = t.ok(&["restore", "office"], 0);
    assert!(out.contains("restored office"), "{out}");
    for (r, bytes) in &before {
        assert_eq!(&fs::read(t.p(r)).unwrap(), bytes, "{r}");
    }
    assert!(t.p("layouts/.state/office.json").is_file());
    let a = t.json(".state/approvals.json");
    assert_eq!(a["bundles"]["office"]["status"], "approved");
    assert_eq!(a["bundles"]["office"]["mods"]["desk"], rec["mods"]["desk"]);
    assert_eq!(t.skin("office")["status"], "approved");
    t.ok(&["audit", "--installed"], 0);
    assert!(!t.p(".trash").exists() || files_under(&t.p(".trash")).is_empty());
    let out = t.ok(&["restore", "office"], 1);
    assert!(out.contains("no office in the trash"), "{out}");
    t.ok(&["use", "office"], 0);

    // --purge: gone for good, nothing in the trash
    t.ok(&["rm", "office", "--purge", "--yes"], 0);
    assert!(!t.p("mods/desk").exists() && files_under(&t.p(".trash")).is_empty());
    // mmux's own layout is not removable
    let out = t.ok(&["rm", "mmux", "--yes"], 1);
    assert!(out.contains("mmux's own"), "{out}");
    // trash --empty
    t.ok(&["rm", "plain", "--yes"], 0);
    assert!(t.ok(&["trash"], 0).contains("plain"));
    t.ok(&["trash", "--empty"], 3);
    t.ok(&["trash", "--empty", "--yes"], 0);
    assert!(files_under(&t.p(".trash")).is_empty());
}

/// `rm` takes the skin's `layout:<name>` key sections out of keys.json (every other byte kept), keeps them in the
/// trash entry, and `restore` puts them back byte for byte; `--purge` drops them.
#[test]
fn rm_moves_the_skins_key_sections_and_restore_puts_them_back() {
    let t = T::new();
    let src = t.dir.path().join("src");
    write(&src.join("layouts/office.json"), r#"{"id":"root","type":"row","children":[{"id":"a","type":"block","content":{"mod":"desk"}}]}"#);
    write(&src.join("mods/desk/main.js"), VIEW);
    write(&src.join("keys.json"), r#"{"layout:office": {"ctrl-shift-o": "agent.next"}}"#);
    t.ok(&["add", src.to_str().unwrap(), "--approve"], 0);
    // another skin's section after it, so office's sits in the middle of the file
    let mut keys = fs::read_to_string(t.p("keys.json")).unwrap();
    assert!(keys.contains("\"layout:office\""), "{keys}");
    let at = keys.rfind('}').unwrap();
    keys.insert_str(at, ",\n  \"layout:plain\": {\n    \"ctrl-shift-p\": \"agent.prev\"\n  }\n");
    let keys = keys.replace("}\n,\n", "},\n");
    write(&t.p("keys.json"), &keys);
    let before: Value = serde_json::from_str(&keys).unwrap();

    let out = t.ok(&["rm", "office", "--yes"], 0);
    assert!(out.contains("keys.json [layout:office]"), "{out}");
    let after_text = fs::read_to_string(t.p("keys.json")).unwrap();
    let after: Value = serde_json::from_str(&after_text).expect("keys.json still parses");
    let mut want = before.clone();
    want.as_object_mut().unwrap().remove("layout:office");
    assert_eq!(after, want, "only layout:office went");
    // every other line is the same text, in the same order
    let mut lines = keys.lines();
    for l in after_text.lines() {
        assert!(lines.any(|b| b == l), "line {l:?} changed:\n{after_text}");
    }
    let trash = fs::read_dir(t.p(".trash")).unwrap().flatten().next().unwrap().path();
    let m: Value = serde_json::from_str(&fs::read_to_string(trash.join("skin.json")).unwrap()).unwrap();
    assert_eq!(m["keys"][0][0], "keys.json");
    assert_eq!(m["keys"][0][1], "layout:office");

    let out = t.ok(&["restore", "office"], 0);
    assert!(out.contains("key section back: keys.json [layout:office]"), "{out}");
    let back: Value = serde_json::from_str(&fs::read_to_string(t.p("keys.json")).unwrap()).unwrap();
    assert_eq!(back, before);

    // --purge: dropped, kept nowhere
    t.ok(&["rm", "office", "--yes", "--purge"], 0);
    let gone: Value = serde_json::from_str(&fs::read_to_string(t.p("keys.json")).unwrap()).unwrap();
    assert_eq!(gone, want);
    assert!(files_under(&t.p(".trash")).is_empty());
}

// ------------------------------------------------------------------------------------------------ live app

use mmux_ffi::herdr::{self, StartOptions};
use mmux_ffi::{Core, CoreMode, Observer};

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn palette(core: &Core) -> Vec<String> {
    core.with_state(|s| {
        s.palette_candidates()
            .into_iter()
            .filter_map(|c| match c.action {
                mmux_model::palette::PaletteAction::Run { commands } => commands.first().cloned(),
                _ => None,
            })
            .collect()
    })
}

/// A running app takes a CLI `disable` / `enable` at once (its ctl socket, like `use`): the showing skin goes
/// back to mmux's own UI, the palette offers `herdr enable` instead of `herdr layout`, and its own palette
/// commands do the same.
#[test]
fn a_running_app_takes_cli_enable_disable_live() {
    let t = T::new();
    px_home(&t);
    let fx = json!({
        "hosts": [{"name": "atlas", "local": true}],
        "sessions": [{"host": "atlas", "name": "work"}],
        "panes": {"a": {"host": "atlas", "session": "work", "cwd": "/tmp"}},
        "workspaces": [{"index": "1", "name": "w", "tabs": [{"name": "main", "focused": "a", "layout": {"pane": "a"}}]}],
        "focus": "a"
    });
    let fxp = t.dir.path().join("fx.json");
    fs::write(&fxp, fx.to_string()).unwrap();
    let sock = format!("/tmp/mmux-skins-test-{}.sock", std::process::id());
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    let core = Core::new(
        t.dir.path().join("cfg"),
        t.dir.path().join("data"),
        CoreMode::fixture(fxp.display().to_string()).with_ctl(Some(sock.clone()), true),
        Arc::new(Quiet),
    )
    .unwrap();
    let opts = StartOptions {
        home: Some(t.home().display().to_string()),
        layout: Some("pixel-hq".into()),
        ..Default::default()
    };
    herdr::start(&core, opts, Arc::new(mmux_herdr::MonoMeasure)).expect("herdr starts");
    let state = || -> Value {
        serde_json::from_str(&herdr::running(&core).expect("running").state_json()).unwrap()
    };
    until("pixel-hq showing", || state()["layout"] == "pixel-hq");
    until("palette lists the skins", || {
        palette(&core).iter().any(|c| c == "herdr disable pixel-hq")
    });

    let cli = |args: &[&str]| -> String {
        let o = Command::new(bin())
            .arg("herdr")
            .args(args)
            .env("MMUX_HERDR_HOME", t.home())
            .env("HOME", t.dir.path())
            .env("TMPDIR", t.dir.path().join("tmp"))
            .env("MMUX_CTL", &sock)
            .env("MMUX_CONFIG", "/nonexistent/config.toml")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let out = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(o.status.success(), "mmux herdr {args:?}: {out}");
        out
    };
    let out = cli(&["disable", "pixel-hq"]);
    assert!(out.contains("running app: herdr disable pixel-hq"), "{out}");
    until("the app drops the disabled skin", || {
        state()["layout"].is_null()
    });
    until("palette offers enable", || {
        let p = palette(&core);
        p.iter().any(|c| c == "herdr enable pixel-hq")
            && !p.iter().any(|c| c == "herdr layout pixel-hq")
    });
    // the app refuses it too while it is off
    core.command("herdr layout pixel-hq");
    std::thread::sleep(Duration::from_millis(300));
    assert!(state()["layout"].is_null());

    let out = cli(&["enable", "pixel-hq"]);
    assert!(out.contains("running app: herdr enable pixel-hq"), "{out}");
    until("palette offers the layout again", || {
        palette(&core).iter().any(|c| c == "herdr layout pixel-hq")
    });
    assert!(
        state()["layout"].is_null(),
        "enable never shows it by itself"
    );
    core.command("herdr layout pixel-hq");
    until("shown again", || state()["layout"] == "pixel-hq");

    // the palette's own toggle writes the same store the CLI reads
    core.command("herdr toggle pixel-hq");
    until("app toggle off", || state()["layout"].is_null());
    assert!(t.json(".state/skins.json")["disabled"]["pixel-hq"].is_object());
    assert_eq!(t.json("picks.json")["layout"], "off");
    core.command("herdr enable pixel-hq");
    until("app enable", || {
        t.json(".state/skins.json")["disabled"]
            .as_object()
            .is_some_and(|d| d.is_empty())
    });
    herdr::stop(&core);
    core.shutdown();
}
