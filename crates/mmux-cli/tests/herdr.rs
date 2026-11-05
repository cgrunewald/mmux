//! h15: `mmux herdr` (seed, list, use, theme, import, add, check) against temp homes. Every run sets
//! `MMUX_HERDR_HOME` and `HOME` to a temp dir (never the real ~/.config); `add` clones local git repos only.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mmux"))
}

fn herdr_crate() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr")
}

fn fixtures() -> PathBuf {
    herdr_crate().join("tests/fixtures")
}

struct T {
    dir: tempfile::TempDir,
}

impl T {
    fn new() -> T {
        T {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("herdr")
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.home().join(rel)
    }
    fn run(&self, args: &[&str], env: &[(&str, String)]) -> Output {
        let mut c = Command::new(bin());
        c.arg("herdr").args(args);
        c.env("MMUX_HERDR_HOME", self.home())
            .env("HOME", self.dir.path())
            .env_remove("HERDR_APP_HOME")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().unwrap()
    }
    /// Runs and asserts the exit code; returns stdout + stderr.
    fn ok(&self, args: &[&str], code: i32) -> String {
        self.ok_env(args, &[], code)
    }
    fn ok_env(&self, args: &[&str], env: &[(&str, String)], code: i32) -> String {
        let o = self.run(args, env);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(o.status.code(), Some(code), "mmux herdr {args:?}:\n{text}");
        text
    }
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Every regular file under `dir`, relative, sorted.
fn tree(dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, d: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.push(p.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn copy_tree(src: &Path, dst: &Path) {
    for rel in tree(src) {
        let to = dst.join(&rel);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(src.join(&rel), to).unwrap();
    }
}

/// `crates/mmux-herdr/defaults/<file>` → where seeding puts it.
fn seeded_path(rel: &Path) -> PathBuf {
    match rel.to_str().unwrap() {
        "LICENSE" | "NOTICE" => Path::new("licenses/herdr-app").join(rel),
        _ => rel.to_path_buf(),
    }
}

#[test]
fn seed_writes_every_default_byte_exact() {
    let t = T::new();
    let out = t.ok(&["seed"], 0);
    assert!(out.contains("seeded 159 default file(s)"), "{out}");
    let defaults = herdr_crate().join("defaults");
    let mut expected: Vec<PathBuf> = tree(&defaults)
        .into_iter()
        .filter(|r| r != Path::new("seed.rs"))
        .map(|r| {
            assert_eq!(
                fs::read(defaults.join(&r)).unwrap(),
                fs::read(t.home().join(seeded_path(&r))).unwrap(),
                "{r:?}"
            );
            seeded_path(&r)
        })
        .collect();
    expected.push(".state/seeded".into());
    expected.sort();
    // nothing in the defaults folder is missing from seed.rs's FILES, and nothing extra is written
    assert_eq!(tree(&t.home()), expected);
    for m in [
        "files",
        "changes",
        "menu",
        "new-menu",
        "machine-add",
        "picker",
        "worktree",
        "prompt",
        "confirm",
        "toast",
    ] {
        assert!(t.p(&format!("mods/{m}/main.js")).is_file(), "{m}");
    }
    assert!(read(&t.p("licenses/herdr-app/LICENSE")).contains("Apache License"));
    assert!(read(&t.p("licenses/herdr-app/NOTICE")).contains("herdr-app"));
    // second run: nothing to do
    assert!(t.ok(&["seed"], 0).contains("already seeded"));
}

#[test]
fn seed_never_overwrites_and_never_resurrects() {
    let t = T::new();
    // a file the person had before the first run
    write(&t.p("keys.json"), "{\"global\": {}}\n");
    let out = t.ok(&["seed"], 0);
    assert!(out.contains("kept your keys.json"), "{out}");
    assert_eq!(read(&t.p("keys.json")), "{\"global\": {}}\n");
    // edited and deleted defaults stay that way on later runs
    write(&t.p("programs.json"), "{}\n");
    fs::remove_file(t.p("mods/toast/main.js")).unwrap();
    t.ok(&["list"], 0);
    t.ok(&["seed"], 0);
    assert_eq!(read(&t.p("programs.json")), "{}\n");
    assert!(!t.p("mods/toast/main.js").exists());
    // a default never offered before (a newer mmux) still arrives
    let seeded = read(&t.p(".state/seeded"));
    write(
        &t.p(".state/seeded"),
        &seeded.replace("layouts/mmux.json\n", ""),
    );
    fs::remove_file(t.p("layouts/mmux.json")).unwrap();
    t.ok(&["seed"], 0);
    assert!(t.p("layouts/mmux.json").is_file());
}

#[test]
fn list_use_and_theme() {
    let t = T::new();
    let out = t.ok(&["list"], 0);
    assert!(out.contains("seeded 159"), "first command seeds: {out}");
    assert!(out.contains("    mmux\n"), "{out}");
    assert!(out.contains("(none in use"), "{out}");
    assert!(out.contains("graphite (built-in)"), "{out}");
    assert!(out.contains("    picker\n"), "{out}");

    // use
    t.ok(&["use", "mmux"], 0);
    assert_eq!(read(&t.p("shared.json")), "{\n  \"layout\": \"mmux\"\n}\n");
    assert!(t.ok(&["list"], 0).contains("  * mmux\n"));
    let out = t.ok(&["use", "nope"], 1);
    assert!(out.contains("no layout \"nope\""), "{out}");
    write(&t.p("layouts/bad.json"), "{\n  \"type\": \"row\",\n  \"children\": [\n    { \"type\": \"block\", \"size\": { \"px\": \"wide\" } }\n  ]\n}\n");
    let out = t.ok(&["use", "bad"], 1);
    assert!(out.contains("layouts/bad.json:4: error"), "{out}");
    assert!(
        read(&t.p("shared.json")).contains("\"mmux\""),
        "a bad layout does not switch"
    );
    t.ok(&["use", "off"], 0);
    assert_eq!(read(&t.p("shared.json")), "{}\n");

    // theme: keeps the other settings and their order
    write(&t.p("settings.json"), "{\"zoom\": 1.25, \"sounds\": {\"enabled\": true}, \"theme\": \"paper\", \"a\": [1, \"x\"]}");
    t.ok(&["theme", "graphite"], 0);
    assert_eq!(
        read(&t.p("settings.json")),
        "{\n  \"zoom\": 1.25,\n  \"sounds\": {\n    \"enabled\": true\n  },\n  \"theme\": \"graphite\",\n  \"a\": [\n    1,\n    \"x\"\n  ]\n}\n"
    );
    copy_tree(&fixtures().join("ref/px/themes"), &t.p("themes"));
    t.ok(&["theme", "pixel-hq"], 0);
    assert!(t.ok(&["list"], 0).contains("  * pixel-hq\n"));
    assert!(t.ok(&["theme", "nope"], 1).contains("no theme \"nope\""));
    write(&t.p("themes/broken.json"), "{\n  \"background\": 7\n}\n");
    assert!(t
        .ok(&["theme", "broken"], 1)
        .contains("themes/broken.json:2: error"));
    assert!(read(&t.p("settings.json")).contains("\"pixel-hq\""));
}

/// A herdr-app home with real files from the fixture corpus.
fn fake_herdr_app(dir: &Path) {
    let d = fixtures().join("ref/app/defaults");
    for f in [
        "layouts/main.json",
        "layouts/win98.json",
        "themes/win98.json",
        "mods/picker/mod.json",
        "keys.json",
    ] {
        write(&dir.join(f), &read(&d.join(f)));
    }
    write(
        &dir.join("mods/picker/main.js"),
        "export default class {}\n",
    );
    write(&dir.join("settings.json"), "{\"zoom\": 1.25}\n");
    write(&dir.join(".state/x.json"), "{}");
    write(&dir.join("shared.json"), "{\"layout\": \"win98\"}");
}

#[test]
fn import_from_a_herdr_app_home() {
    let t = T::new();
    let app = t.dir.path().join("herdr-app");
    fake_herdr_app(&app);
    let env = [("HERDR_APP_HOME", app.display().to_string())];
    let out = t.ok_env(&["import"], &env, 0);
    assert!(out.contains("7 new"), "{out}");
    assert_eq!(
        read(&t.p("mods/picker/main.js")),
        "export default class {}\n",
        "herdr-app's copy wins over the default"
    );
    assert_eq!(read(&t.p("settings.json")), "{\"zoom\": 1.25}\n");
    assert!(t.p("layouts/win98.json").is_file());
    assert!(
        t.p("layouts/mmux.json").is_file(),
        "defaults seeded after the import"
    );
    assert!(
        !t.p(".state/x.json").exists() && !t.p("shared.json").exists(),
        "state is not imported"
    );
    // idempotent
    assert!(t
        .ok_env(&["import"], &env, 0)
        .contains("0 new, 7 unchanged"));
    // a file that differs: refused, then --force
    write(&app.join("settings.json"), "{\"zoom\": 2}\n");
    let out = t.ok_env(&["import"], &env, 1);
    assert!(
        out.contains("differ") && out.contains("settings.json"),
        "{out}"
    );
    assert_eq!(read(&t.p("settings.json")), "{\"zoom\": 1.25}\n");
    assert!(t
        .ok_env(&["import", "--force"], &env, 0)
        .contains("1 replaced"));
    assert_eq!(read(&t.p("settings.json")), "{\"zoom\": 2}\n");
    // --from overrides; a missing folder is an error
    assert!(t
        .ok(&["import", "--from", "/nonexistent/herdr-app"], 1)
        .contains("not a folder"));
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A git repo shaped like a shared layout.
fn layout_repo(dir: &Path, name: &str) {
    write(&dir.join(format!("layouts/{name}.json")), "{\"type\": \"row\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"demo\"}}]}\n");
    write(&dir.join("mods/demo/mod.json"), "{\"place\": \"none\"}\n");
    write(&dir.join("mods/demo/main.js"), "export default class {}\n");
    write(&dir.join("README.md"), "# demo\n");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
}

#[test]
fn add_from_local_git_repos() {
    let t = T::new();
    let base = t.dir.path().join("remote");
    // a git URL
    let repo = base.join("acme/demo");
    layout_repo(&repo, "demo");
    let url = format!("file://{}", repo.display());
    let out = t.ok(&["add", &url], 0);
    assert!(out.contains("3 new"), "{out}");
    assert!(out.contains("layouts now: demo, mmux"), "{out}");
    assert!(
        t.p("mods/demo/main.js").is_file() && !t.p("README.md").exists() && !t.p(".git").exists()
    );
    assert!(t.ok(&["check"], 0).contains("0 error(s)"));

    // same files again: unchanged; a file the person edited: refused, then --force
    assert!(t.ok(&["add", &url], 0).contains("0 new, 3 unchanged"));
    write(&t.p("mods/demo/main.js"), "export default class Mine {}\n");
    let out = t.ok(&["add", &url], 1);
    assert!(
        out.contains("differ") && out.contains("mods/demo/main.js"),
        "{out}"
    );
    assert_eq!(
        read(&t.p("mods/demo/main.js")),
        "export default class Mine {}\n"
    );
    assert!(t.ok(&["add", "--force", &url], 0).contains("1 replaced"));
    assert_eq!(read(&t.p("mods/demo/main.js")), "export default class {}\n");
}

#[test]
fn add_owner_repo_and_failures() {
    let t = T::new();
    let base = t.dir.path().join("remote");
    layout_repo(&base.join("acme/second"), "second");
    // owner/repo → https://github.com/owner/repo, rewritten to the local folder by git's insteadOf: no network
    let env = [
        ("GIT_CONFIG_COUNT", "1".to_string()),
        (
            "GIT_CONFIG_KEY_0",
            format!("url.file://{}/.insteadOf", base.display()),
        ),
        ("GIT_CONFIG_VALUE_0", "https://github.com/".to_string()),
    ];
    let out = t.ok_env(&["add", "acme/second"], &env, 0);
    assert!(
        out.contains("add https://github.com/acme/second"),
        "owner/repo is a GitHub URL: {out}"
    );
    assert!(t.p("layouts/second.json").is_file());
    // a repo that is not there
    let out = t.ok(&["add", &format!("file://{}/nope", base.display())], 1);
    assert!(out.contains("git clone") && out.contains("failed"), "{out}");
    // a repo with nothing to install
    let empty = base.join("empty");
    write(&empty.join("README.md"), "x\n");
    git(&empty, &["init", "-q"]);
    git(&empty, &["add", "."]);
    git(&empty, &["commit", "-qm", "init"]);
    assert!(t
        .ok(&["add", &format!("file://{}", empty.display())], 1)
        .contains("nothing to install"));
}

#[test]
fn px_home_fixture_is_seed_plus_pixel_hq() {
    let t = T::new();
    t.ok(&["seed"], 0);
    let px = fixtures().join("ref/px");
    let out = t.ok(&["add", px.to_str().unwrap()], 0);
    assert!(out.contains("79 new"), "{out}"); // h16: + mods/company-brand/logo.png
    let fixture = fixtures().join("px-home");
    let want: Vec<PathBuf> = tree(&fixture)
        .into_iter()
        .filter(|p| !p.starts_with("licenses/pixel-hq"))
        .collect();
    assert_eq!(
        tree(&t.home()),
        want,
        "regenerate px-home (tests/fixtures/NOTICE)"
    );
    for rel in want {
        assert_eq!(
            fs::read(t.home().join(&rel)).unwrap(),
            fs::read(fixture.join(&rel)).unwrap(),
            "{rel:?}"
        );
    }
    assert_eq!(
        read(&fixture.join("licenses/pixel-hq/LICENSE")),
        read(&px.join("LICENSE"))
    );
}

#[test]
fn check_passes_on_the_px_fixture() {
    let t = T::new();
    copy_tree(&fixtures().join("px-home"), &t.home());
    let before = tree(&t.home());
    let out = t.ok(&["check"], 0);
    assert!(
        out.contains("check: 0 error(s), 0 warning(s) (2 layouts, 1 themes, 20 mods, 29 JS files)"),
        "{out}"
    );
    assert_eq!(tree(&t.home()), before, "check writes nothing");
    // one mod by name, by home-relative folder, by absolute folder
    for m in [
        "company-agents".to_string(),
        "mods/company-agents".into(),
        t.p("mods/company-agents").display().to_string(),
    ] {
        assert!(t.ok(&["check", &m], 0).contains("0 error(s)"), "{m}");
    }
}

#[test]
fn check_fails_with_file_and_line() {
    let t = T::new();
    copy_tree(&fixtures().join("px-home"), &t.home());
    // a JS syntax error on line 3 of a helper module
    write(
        &t.p("mods/company-agents/broken.js"),
        "export const a = 1;\nexport const b = 2;\nexport const = 3;\n",
    );
    // a JS file cut short: reported at its last line
    let main = t.p("mods/company-brand/main.js");
    let text = read(&main);
    let cut: String = text.lines().take(5).collect::<Vec<_>>().join("\n");
    write(&main, &format!("{cut}\nfunction f() {{\n  return 1;\n"));
    // a mod.json error and a layout naming a missing mod
    write(
        &t.p("mods/company-toast/mod.json"),
        "{\n  \"place\": 42\n}\n",
    );
    let layout = read(&t.p("layouts/mmux.json")).replace("\"mmux.inspector\"", "\"no-such-mod\"");
    write(&t.p("layouts/mmux.json"), &layout);
    let line = layout
        .lines()
        .position(|l| l.contains("\"id\": \"inspector\""))
        .unwrap() as u32;

    let out = t.ok(&["check"], 1);
    assert!(
        out.contains("mods/company-agents/broken.js:3: error: SyntaxError"),
        "{out}"
    );
    assert!(
        out.contains("mods/company-brand/main.js:7: error: SyntaxError: abrupt end"),
        "{out}"
    );
    assert!(
        out.contains("mods/company-toast/mod.json:2: error"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "layouts/mmux.json:{line}: error: mod \"no-such-mod\" not found"
        )),
        "{out}"
    );
    assert!(out.contains("check: 4 error(s)"), "{out}");
    // one folder only
    let out = t.ok(&["check", "company-agents"], 1);
    assert!(
        out.contains("broken.js:3") && out.contains("check: 1 error(s)"),
        "{out}"
    );
    assert!(t.ok(&["check", "company-pane"], 0).contains("0 error(s)"));
    assert!(t
        .ok(&["check", "nope"], 1)
        .contains("nope: error: not a mod folder"));
}

#[test]
fn usage_errors() {
    let t = T::new();
    let o = t.run(&["frobnicate"], &[]);
    assert_eq!(o.status.code(), Some(2));
    let o = t.run(&["--help"], &[]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).contains("import"));
    assert!(!t.home().exists(), "usage errors write nothing");
}
