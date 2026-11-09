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
            // never the person's running app (`use`/`theme` switch it over its ctl socket)
            .env("MMUX_CTL", self.dir.path().join("no-app.sock"))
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
    assert!(out.contains("seeded 210 default file(s)"), "{out}");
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
    expected.push(".state/approvals.json".into()); // mod-audit: first-party hashes recorded at seed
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
    assert!(out.contains("seeded 210"), "first command seeds: {out}");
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

const DEMO_MAIN: &str =
    "import { View, div } from \"gpui-kit\";\nexport default class extends View { render() { return div(); } }\n";

/// A git repo shaped like a shared layout.
fn layout_repo(dir: &Path, name: &str) {
    write(&dir.join(format!("layouts/{name}.json")), "{\"type\": \"row\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"demo\"}}]}\n");
    write(&dir.join("mods/demo/mod.json"), "{\"place\": \"none\"}\n");
    write(&dir.join("mods/demo/main.js"), DEMO_MAIN);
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
    assert_eq!(read(&t.p("mods/demo/main.js")), DEMO_MAIN);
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
    let out = t.ok(&["add", px.to_str().unwrap(), "--approve"], 0); // mod-audit: no terminal to ask on
    assert!(out.contains("79 new"), "{out}"); // h16: + mods/company-brand/logo.png
    let fixture = fixtures().join("px-home");
    let want: Vec<PathBuf> = tree(&fixture)
        .into_iter()
        .filter(|p| !p.starts_with("licenses/pixel-hq"))
        .collect();
    // mod-audit: the approval store is per home, not part of the fixture
    let got: Vec<PathBuf> = tree(&t.home())
        .into_iter()
        .filter(|p| p != Path::new(".state/approvals.json"))
        .collect();
    assert_eq!(got, want, "regenerate px-home (tests/fixtures/NOTICE)");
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
        out.contains("check: 0 error(s), 0 warning(s) (2 layouts, 1 themes, 25 mods, 34 JS files; loaded 25 mods"),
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
        .contains("nope: error: not a layout or a mod folder"));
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

// ---------------------------------------------------------------- add: repos with layouts in subfolders

/// A repo like herdr-layout-examples: no layouts/ at the top, one home-shaped folder per layout.
fn multi_repo(dir: &Path) {
    for name in ["alpha", "beta"] {
        write(
            &dir.join(format!("{name}/layouts/{name}.json")),
            &format!("{{\"type\": \"row\", \"children\": [{{\"type\": \"block\", \"content\": {{\"mod\": \"{name}\"}}}}]}}\n"),
        );
        write(
            &dir.join(format!("{name}/mods/{name}/main.js")),
            &format!("import {{ View, div }} from \"gpui-kit\";\nexport default class extends View {{ render() {{ return div().child(\"{name}\"); }} }}\n"),
        );
        write(&dir.join(format!("{name}/RECIPE.md")), "# r\n");
    }
    write(&dir.join("docs/README.md"), "not a layout\n");
    write(&dir.join("README.md"), "# examples\n");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
}

/// `https://github.com/` → the local `base` folder (git's insteadOf): GitHub sources without the network.
fn github_to(base: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("GIT_CONFIG_COUNT", "1".to_string()),
        (
            "GIT_CONFIG_KEY_0",
            format!("url.file://{}/.insteadOf", base.display()),
        ),
        ("GIT_CONFIG_VALUE_0", "https://github.com/".to_string()),
    ]
}

#[test]
fn add_a_subfolder_of_a_repo() {
    let t = T::new();
    let base = t.dir.path().join("remote");
    multi_repo(&base.join("acme/examples"));
    let env = github_to(&base);
    // owner/repo/<folder>
    let out = t.ok_env(&["add", "acme/examples/alpha"], &env, 0);
    assert!(
        out.contains("add https://github.com/acme/examples alpha: 2 new"),
        "{out}"
    );
    assert!(t.p("layouts/alpha.json").is_file() && t.p("mods/alpha/main.js").is_file());
    assert!(!t.p("RECIPE.md").exists() && !t.p("layouts/beta.json").exists());
    // a GitHub tree URL: the ref is cloned, the folder installed
    let out = t.ok_env(
        &["add", "https://github.com/acme/examples/tree/main/beta"],
        &env,
        0,
    );
    assert!(
        out.contains("add https://github.com/acme/examples beta: 2 new"),
        "{out}"
    );
    assert!(out.contains("layouts now: alpha, beta, mmux"), "{out}");
    // a ref that is not there
    let out = t.ok_env(
        &["add", "https://github.com/acme/examples/tree/nope/beta"],
        &env,
        1,
    );
    assert!(out.contains("git clone") && out.contains("failed"), "{out}");
    // a folder that is not there: the installable ones are named
    let out = t.ok_env(&["add", "acme/examples/gamma"], &env, 1);
    assert!(
        out.contains("no folder \"gamma\" (installable: alpha, beta)"),
        "{out}"
    );
    // a local folder with --path; `..` is refused
    let local = t.dir.path().join("local");
    multi_repo(&local);
    let t2 = T::new();
    let out = t2.ok(&["add", local.to_str().unwrap(), "--path", "beta"], 0);
    assert!(out.contains("beta: 2 new"), "{out}");
    assert!(t2.p("layouts/beta.json").is_file() && !t2.p("layouts/alpha.json").exists());
    let out = t2.ok(&["add", local.to_str().unwrap(), "--path", "../x"], 1);
    assert!(out.contains("plain path"), "{out}");
}

#[test]
fn add_all_layouts_of_a_repo() {
    let t = T::new();
    let base = t.dir.path().join("remote");
    multi_repo(&base.join("acme/examples"));
    let env = github_to(&base);
    // without --all: the choices, exit 2, nothing installed
    let out = t.ok_env(&["add", "acme/examples"], &env, 2);
    assert!(out.contains("keeps its layouts in 2 subfolders"), "{out}");
    assert!(
        out.contains("alpha            mmux herdr add acme/examples --path alpha"),
        "{out}"
    );
    assert!(
        !out.contains("docs"),
        "folders without layouts/mods/themes are not offered: {out}"
    );
    assert!(!t.p("layouts/alpha.json").exists());
    // --all installs each one
    let out = t.ok_env(&["add", "acme/examples", "--all"], &env, 0);
    assert!(
        out.contains("examples alpha: 2 new") && out.contains("examples beta: 2 new"),
        "{out}"
    );
    assert!(out.contains("layouts now: alpha, beta, mmux"), "{out}");
    assert!(t.ok(&["check"], 0).contains("check: 0 error(s)"));
    // a local folder: same rule
    let out = t.ok(&["add", base.join("acme/examples").to_str().unwrap()], 2);
    assert!(out.contains("examples/alpha"), "{out}");
}

#[test]
fn add_a_herdr_dev_gallery_page() {
    let t = T::new();
    let base = t.dir.path().join("remote");
    multi_repo(&base.join("acme/examples"));
    let mut env = github_to(&base);
    // a fake curl serving a gallery page shaped like herdr.dev's (an avatar link, the repo tree link)
    let bin = t.dir.path().join("bin");
    let page = t.dir.path().join("page.html");
    write(
        &page,
        "<a href=\"https://github.com/acme\"><img src=\"https://github.com/acme.png?size=48\"></a>\n\
         <a href=\"https://github.com/acme/examples/tree/main/beta\">Source</a>\n",
    );
    write(
        &bin.join("curl"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> {log}\ncat {page}\n",
            log = t.dir.path().join("curl.log").display(),
            page = page.display()
        ),
    );
    std::fs::set_permissions(
        bin.join("curl"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    env.push((
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    ));
    let out = t.ok_env(&["add", "https://herdr.dev/layouts/acme/beta/"], &env, 0);
    assert!(
        out.contains("https://herdr.dev/layouts/acme/beta/ → https://github.com/acme/examples at main, folder beta"),
        "{out}"
    );
    assert!(t.p("layouts/beta.json").is_file() && !t.p("layouts/alpha.json").exists());
    assert!(read(&t.dir.path().join("curl.log")).contains("https://herdr.dev/layouts/acme/beta/"));
    // the page has no GitHub link: the slug names the repo (`<repo>--<folder>`)
    write(&page, "<html>nothing here</html>\n");
    let out = t.ok_env(&["add", "herdr.dev/layouts/acme/examples--alpha"], &env, 0);
    assert!(out.contains("examples alpha: 2 new"), "{out}");
}

// ---------------------------------------------------------------- check: a real load

/// A home with one layout showing mod `m` (its main.js given).
fn one_mod_home(t: &T, main: &str) {
    t.ok(&["seed"], 0);
    write(
        &t.p("layouts/one.json"),
        "{\n  \"type\": \"row\",\n  \"children\": [\n    { \"type\": \"block\", \"content\": { \"mod\": \"m\" } }\n  ]\n}\n",
    );
    write(&t.p("mods/m/main.js"), main);
}

#[test]
fn check_catches_a_mod_that_throws_in_render() {
    let t = T::new();
    one_mod_home(
        &t,
        "import { View, div } from \"gpui-kit\";\nimport { checking } from \"herdr\";\n\
         export default class M extends View {\n  init() { this.n = checking() ? 1 : 0; }\n  render() {\n\
         \x20   const s = null;\n    return div().child(s.name);\n  }\n}\n",
    );
    let out = t.ok(&["check"], 1);
    assert!(
        out.contains("mods/m/main.js:7: error: TypeError"),
        "render's throw, at its line: {out}"
    );
    // by layout name and by mod name
    assert!(t
        .ok(&["check", "one"], 1)
        .contains("mods/m/main.js:7: error"));
    assert!(t.ok(&["check", "m"], 1).contains("mods/m/main.js:7: error"));
    assert!(t.ok(&["check", "mmux"], 0).contains("0 error(s)"));
    // a throw that only happens later (a timer 200 ms in): the frames run it
    write(
        &t.p("mods/m/main.js"),
        "import { View, div } from \"gpui-kit\";\n\
         export default class M extends View {\n  init(_p, cx) { cx.spawn(async (cx) => { await cx.sleep(200); this.late = true; cx.notify(); }); }\n\
         \x20 render() {\n    if (this.late) throw new Error(\"late boom\");\n    return div();\n  }\n}\n",
    );
    let out = t.ok(&["check"], 1);
    assert!(
        out.contains("mods/m/main.js:5: error: Error: late boom"),
        "{out}"
    );
}

#[test]
fn check_catches_a_missing_import_and_unused_broken_mods() {
    let t = T::new();
    one_mod_home(
        &t,
        "import { View, div } from \"gpui-kit\";\nimport { helper } from \"./helper.js\";\n\
         export default class M extends View { render() { return div().child(helper()); } }\n",
    );
    let out = t.ok(&["check"], 1);
    assert!(
        out.contains("mods/m/helper.js"),
        "the missing file is named: {out}"
    );
    assert!(out.contains("failed to load: m"), "{out}");
    // a named import the module does not export
    write(&t.p("mods/m/helper.js"), "export const other = 1;\n");
    let out = t.ok(&["check"], 1);
    assert!(out.contains("helper"), "{out}");
    assert!(out.contains("failed to load: m"), "{out}");
    // fixed: passes
    write(
        &t.p("mods/m/helper.js"),
        "export const helper = () => \"ok\";\n",
    );
    assert!(t.ok(&["check"], 0).contains("0 error(s)"));
    // a mod no layout shows is still loaded and rendered once
    write(
        &t.p("mods/unused/main.js"),
        "import { View } from \"gpui-kit\";\nexport default class U extends View {\n  render() { return undefined.x; }\n}\n",
    );
    let out = t.ok(&["check"], 1);
    assert!(
        out.contains("mods/unused/main.js:3: error: TypeError"),
        "{out}"
    );
}

#[test]
fn check_strict_fails_on_warnings() {
    let t = T::new();
    one_mod_home(
        &t,
        "import { View, div } from \"gpui-kit\";\n\
         export default class M extends View { render() { return div().text_size(undefined); } }\n",
    );
    let out = t.ok(&["check"], 0);
    assert!(out.contains("0 error(s), 1 warning(s)"), "{out}");
    assert!(out.contains("text_size(undefined)"), "{out}");
    t.ok(&["check", "--strict"], 1);
}

#[test]
fn check_writes_nothing_and_mods_see_checking() {
    let t = T::new();
    // a mod that writes shared state and a file unless it is checking
    one_mod_home(
        &t,
        "import { View, div } from \"gpui-kit\";\nimport { checking, setShared, writeTextFile, home } from \"herdr\";\n\
         export default class M extends View {\n  init() {\n    setShared(\"x\", 1);\n\
         \x20   if (!checking()) throw new Error(\"not checking\");\n  }\n  render() { return div(); }\n}\n",
    );
    let before = tree(&t.home());
    assert!(t.ok(&["check"], 0).contains("0 error(s)"));
    assert_eq!(tree(&t.home()), before, "shared.json stays untouched");
}

#[test]
fn check_passes_on_every_layout_example() {
    let t = T::new();
    let ex = fixtures().join("ref/ex");
    let out = t.ok(&["add", ex.to_str().unwrap(), "--all", "--approve"], 0); // mod-audit
    assert!(
        out.contains("layouts now: board, call, chat, code, mission, mmux, pasture, threads"),
        "{out}"
    );
    let out = t.ok(&["check"], 0);
    assert!(
        out.contains("check: 0 error(s), 0 warning(s) (8 layouts, 0 themes, 30 mods"),
        "{out}"
    );
    for l in [
        "board", "call", "chat", "code", "mission", "pasture", "threads",
    ] {
        assert!(t.ok(&["check", l], 0).contains("0 error(s)"), "{l}");
    }
    assert!(t.ok(&["check", "tmux-prefix"], 0).contains("0 error(s)"));
}

/// fu bug 1: one theme name set (installed files, the engine's presets, mmux's built-ins) for `theme`, `list`,
/// `check` and the engine. Before: `theme dracula` was accepted (the engine then failed on it) and `theme ink`
/// (an engine preset) was refused.
/// Follow-up: mmux's own built-ins (dracula, nightfall) are engine presets now, so picking one, or a layout
/// naming one, writes no `themes/<name>.json`. Before: `theme dracula` wrote the file on first pick and a picked
/// `nightfall` with no file failed the check.
#[test]
fn theme_names_are_the_engines() {
    let t = T::new();
    let list = t.ok(&["list"], 0);
    for n in ["ink", "moss", "graphite", "dracula", "nightfall"] {
        assert!(list.contains(&format!("    {n} (built-in)\n")), "{n}: {list}");
    }
    t.ok(&["theme", "ink"], 0);
    assert!(read(&t.p("picks.json")).contains("\"theme\": \"ink\""));
    let out = t.ok(&["theme", "dracula"], 0);
    assert!(!out.contains("wrote") && out.contains("theme dracula"), "{out}");
    assert!(!t.p("themes/dracula.json").exists());
    let out = t.ok(&["check"], 0);
    assert!(out.contains("0 error(s)"), "{out}");
    assert!(t.ok(&["list"], 0).contains("  * dracula (built-in)\n"));
    write(&t.p("picks.json"), "{\"theme\": \"nightfall\"}\n");
    assert!(t.ok(&["check"], 0).contains("0 error(s)"));
    // a layout that names one loads with no file written
    write(
        &t.p("layouts/night.json"),
        "{\"type\": \"row\", \"theme\": \"nightfall\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"workspace-status\"}}]}\n",
    );
    let out = t.ok(&["check", "night"], 0);
    assert!(out.contains("0 error(s), 0 warning(s)"), "{out}");
    t.ok(&["use", "night"], 0);
    assert!(!t.p("themes/nightfall.json").exists());
    // a picked name the engine cannot load fails the check
    write(&t.p("picks.json"), "{\"theme\": \"bogus\"}\n");
    assert!(t.ok(&["check"], 1).contains("no theme \"bogus\""));
    assert!(t
        .ok(&["theme", "bogus"], 1)
        .contains("no theme \"bogus\" (have: graphite, ink, moss, paper, dracula, nightfall)"));
}

/// A9: `check <name>` checks the layout even when a mod has the same name (office, hr808 ship both).
#[test]
fn check_name_prefers_the_layout_over_a_same_named_mod() {
    let t = T::new();
    one_mod_home(
        &t,
        "import { View, div } from \"gpui-kit\";\nexport default class M extends View { render() { return undefined.x; } }\n",
    );
    // layout `one` shows the broken mod `m`; a healthy mod is also called `one`
    write(&t.p("mods/one/main.js"), DEMO_MAIN);
    let out = t.ok(&["check", "one"], 1);
    assert!(out.contains("mods/m/main.js:2: error") && out.contains("(1 layouts"), "{out}");
    // the mod: by its folder
    assert!(t.ok(&["check", "mods/one"], 0).contains("0 error(s)"));
}

/// A11: every layout is checked on a fresh engine. Before, one Boa context ran them all, so a layout's JS
/// state leaked into the next (and persona5 then board died with a stack-limit panic, exit 101).
#[test]
fn check_runs_each_layout_on_a_fresh_engine() {
    let t = T::new();
    t.ok(&["seed"], 0);
    for (l, m) in [("a", "ma"), ("b", "mb")] {
        write(
            &t.p(&format!("layouts/{l}.json")),
            &format!("{{\"type\": \"row\", \"children\": [{{\"type\": \"block\", \"content\": {{\"mod\": \"{m}\"}}}}]}}\n"),
        );
    }
    write(&t.p("mods/ma/main.js"), "import { View, div } from \"gpui-kit\";\nexport default class A extends View { init() { globalThis.__fromA = 1; } render() { return div(); } }\n");
    write(&t.p("mods/mb/main.js"), "import { View, div } from \"gpui-kit\";\nexport default class B extends View { init() { if (globalThis.__fromA) throw new Error(\"state from layout a leaked\"); } render() { return div(); } }\n");
    let out = t.ok(&["check", "a", "b"], 0);
    assert!(out.contains("0 error(s)") && out.contains("(2 layouts"), "{out}");
    let out = t.ok(&["check"], 0);
    assert!(!out.contains("leaked"), "{out}");
}

/// Minor: `add --as <name>` installs a layout under another name (layout, preview, its theme, its keys);
/// a repo with exactly one layout folder needs no `--path`.
#[test]
fn add_as_renames_and_a_single_subfolder_installs() {
    let t = T::new();
    let src = t.dir.path().join("src");
    write(&src.join("layouts/board.json"), "{\"type\": \"row\", \"theme\": \"board\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"demo\"}}]}\n");
    write(&src.join("layouts/board.svg"), "<svg/>\n");
    write(&src.join("themes/board.json"), &read(&fixtures().join("ref/px/themes/pixel-hq.json")));
    write(&src.join("mods/demo/main.js"), DEMO_MAIN);
    write(&src.join("keys.json"), "{\"layout:board\": {\"ctrl-shift-j\": \"agent.next\"}}\n");
    let out = t.ok(&["add", src.to_str().unwrap(), "--as", "jk-board"], 0);
    assert!(out.contains("as jk-board"), "{out}");
    assert!(t.p("layouts/jk-board.json").is_file() && t.p("layouts/jk-board.svg").is_file());
    assert!(!t.p("layouts/board.json").exists() && t.p("themes/jk-board.json").is_file());
    assert!(read(&t.p("layouts/jk-board.json")).contains("\"theme\": \"jk-board\""));
    assert!(read(&t.p("keys.json")).contains("\"layout:jk-board\""));
    assert!(t.ok(&["check", "jk-board"], 0).contains("0 error(s)"));
    assert!(read(&src.join("layouts/board.json")).contains("\"board\""), "the source is untouched");
    assert!(t.ok(&["add", src.to_str().unwrap(), "--as", "../x"], 1).contains("not a path"));

    // one candidate subfolder: installed without --path
    let one = t.dir.path().join("one");
    write(&one.join("night-city/layouts/night-city.json"), "{\"type\": \"row\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"demo\"}}]}\n");
    write(&one.join("night-city/mods/demo/main.js"), DEMO_MAIN);
    write(&one.join("README.md"), "# one\n");
    let out = t.ok(&["add", one.to_str().unwrap()], 0);
    assert!(out.contains("installing its one layout folder night-city"), "{out}");
    assert!(t.p("layouts/night-city.json").is_file());
}
