//! `mmux install | sources | update | publish` against local bare repos (`file://`, and `owner/repo` /
//! GitHub links rewritten to them with git's `insteadOf`): no network. Apps go through a stand-in for the
//! running app's ctl socket (it answers `apps.plan` with a consent plan whose `needs_prompt` the test sets,
//! and records `apps.install`); skins go into a temp herdr home. Nothing touches the real HOME.
//!
//! `MMUX_NET=1 cargo test -p mmux-cli --test sources_cli real_github` also runs one test against GitHub.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use serde_json::{json, Value};

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmsrc").tempdir_in("/tmp").unwrap() }

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// `git` with a fixed identity and no user / system config.
fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "init.defaultBranch=main"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

/// A work tree at `work` pushing to a bare repo at `bare` (`main`).
fn repo(work: &Path, bare: &Path) {
    std::fs::create_dir_all(work).unwrap();
    git(work, &["init", "-q"]);
    std::fs::create_dir_all(bare).unwrap();
    git(bare, &["init", "-q", "--bare"]);
    git(work, &["remote", "add", "origin", &bare.display().to_string()]);
}

fn commit(work: &Path, msg: &str) -> String {
    git(work, &["add", "-A"]);
    git(work, &["commit", "-qm", msg]);
    git(work, &["push", "-q", "origin", "HEAD:main", "--tags"]);
    git(work, &["rev-parse", "HEAD"])
}

fn tag(work: &Path, t: &str) {
    git(work, &["tag", t]);
    git(work, &["push", "-q", "origin", t]);
}

fn app_toml(name: &str, version: &str, grants: &str) -> String {
    format!("name = \"{name}\"\nversion = \"{version}\"\n[roles.main]\nplace = {{ count = 1 }}\nservice = {{ exec = [\"sh\", \"run.sh\"] }}\ngrants = [{grants}]\n")
}

const LAYOUT: &str = "{\"type\": \"row\", \"children\": [{\"type\": \"block\", \"content\": {\"mod\": \"demo\"}}]}\n";

fn skin_files(dir: &Path, name: &str, body: &str) {
    write(&dir.join(format!("layouts/{name}.json")), &LAYOUT.replace("demo", &format!("{name}-mod")));
    write(&dir.join(format!("mods/{name}-mod/mod.json")), "{\"place\": \"none\"}\n");
    write(&dir.join(format!("mods/{name}-mod/main.js")), &format!("import {{ View, div }} from \"gpui-kit\";\nimport {{ exec }} from \"herdr\";\nexport default class extends View {{ init() {{ {body} }} render() {{ return div(); }} }}\n"));
}

/// A stand-in for the running app's ctl socket.
struct Stub {
    sock: PathBuf,
    needs_prompt: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Stub {
    fn start(dir: &Path) -> Stub {
        let sock = dir.join("ctl.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let needs_prompt = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (np, s2) = (needs_prompt.clone(), seen.clone());
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(c) = c else { return };
                let mut line = String::new();
                if BufReader::new(&c).read_line(&mut line).unwrap_or(0) == 0 {
                    continue; // the CLI's probe
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let cmd = req["cmd"].as_str().unwrap_or_default().to_owned();
                s2.lock().unwrap().push(json!({"cmd": cmd, "args": req["args"]}));
                let src = req["args"]["source"].as_str().unwrap_or_default().to_owned();
                let result = if cmd == "apps.plan" {
                    let name = std::fs::read_to_string(Path::new(&src).join("app.toml")).ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("name = \"").map(|n| n.trim_end_matches('"').to_owned()))).unwrap_or_default();
                    json!({"app": name, "tree": "t1", "source": src, "consent": {"needs_prompt": np.load(Ordering::SeqCst)}})
                } else {
                    json!({"approved": true})
                };
                let mut w = &c;
                let _ = writeln!(w, "{}", json!({"id": 1, "ok": true, "result": result}));
            }
        });
        Stub { sock, needs_prompt, seen }
    }

    fn installs(&self) -> Vec<Value> { self.seen.lock().unwrap().iter().filter(|r| r["cmd"] == "apps.install").cloned().collect() }

    fn plans(&self) -> Vec<Value> { self.seen.lock().unwrap().iter().filter(|r| r["cmd"] == "apps.plan").cloned().collect() }
}

/// A temp HOME / XDG / herdr home; `remotes` is where `https://github.com/<owner>/<repo>` points.
struct Env {
    t: tempfile::TempDir,
    ctl: Option<PathBuf>,
}

impl Env {
    fn new() -> Env { Env { t: tmp(), ctl: None } }
    fn p(&self, rel: &str) -> PathBuf { self.t.path().join(rel) }
    fn remotes(&self) -> PathBuf { self.p("remotes") }
    fn sources(&self) -> PathBuf { self.p("h/d/mmux/sources") }
    fn herdr(&self) -> PathBuf { self.p("h/herdr") }

    fn run(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
        c.args(args).env_clear().stdin(Stdio::null());
        let h = self.p("h");
        c.env("PATH", "/usr/bin:/bin").env("HOME", &h).env("MMUX_AGENTS_TTY", "0").env("MMUX_HERDR_HOME", self.herdr());
        for (k, d) in [("XDG_CONFIG_HOME", "c"), ("XDG_DATA_HOME", "d"), ("XDG_STATE_HOME", "s"), ("XDG_CACHE_HOME", "k"), ("XDG_RUNTIME_DIR", "r")] {
            c.env(k, h.join(d));
        }
        c.env("MMUX_CTL", self.ctl.clone().unwrap_or_else(|| self.p("no-app.sock")));
        c.env("MMUX_GH", "/nonexistent/gh");
        c.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
        c.env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@example.com").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@example.com");
        c.env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_0", format!("url.file://{}/.insteadOf", self.remotes().display()))
            .env("GIT_CONFIG_VALUE_0", "https://github.com/")
            .env("GIT_CONFIG_KEY_1", "commit.gpgsign")
            .env("GIT_CONFIG_VALUE_1", "false")
            .env("GIT_CONFIG_KEY_2", "tag.gpgsign")
            .env("GIT_CONFIG_VALUE_2", "false");
        c.output().unwrap()
    }

    /// Run; assert the exit code; stdout + stderr.
    fn ok(&self, args: &[&str], code: i32) -> String {
        let o = self.run(args);
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!(o.status.code(), Some(code), "mmux {args:?}:\n{text}");
        text
    }

    fn entries(&self) -> Vec<Value> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(self.sources().join("sources.json")).unwrap()).unwrap();
        v["sources"].as_array().unwrap().clone()
    }

    fn entry(&self, name: &str) -> Value { self.entries().into_iter().find(|e| e["installed_as"] == name).unwrap_or_else(|| panic!("no entry {name}: {:?}", self.entries())) }
}

/// Ref resolution (newest tag, branch, tag, sha, short sha, no tags, unknown), the kept checkout, the
/// consent plan naming repo@sha, sources.json.
#[test]
fn install_resolves_refs_and_keeps_the_checkout() {
    let mut e = Env::new();
    let stub = Stub::start(e.t.path());
    e.ctl = Some(stub.sock.clone());
    let (work, bare) = (e.p("work/hello"), e.p("bare/hello.git"));
    repo(&work, &bare);
    write(&work.join("app.toml"), &app_toml("hello", "0.1.0", ""));
    write(&work.join("run.sh"), "exec sleep 100\n");
    let c1 = commit(&work, "one");
    tag(&work, "v0.1.0");
    write(&work.join("run.sh"), "exec sleep 200\n");
    let c2 = commit(&work, "two");
    tag(&work, "v0.10.0"); // semver, not string order: newer than v0.9.0
    write(&work.join("run.sh"), "exec sleep 250\n");
    let c25 = commit(&work, "two and a half");
    tag(&work, "v0.9.0");
    tag(&work, "v1.0.0-rc1"); // a prerelease is never the default
    write(&work.join("run.sh"), "exec sleep 300\n");
    let c3 = commit(&work, "three");
    let url = format!("file://{}", bare.display());

    // no ref: the newest stable v* tag
    let out = e.ok(&["install", &url, "--yes"], 0);
    let checkout = e.sources().join("local").join(bare.strip_prefix("/").unwrap().with_extension(""));
    assert!(checkout.join(".git").is_dir(), "kept checkout at {}: {out}", checkout.display());
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), c2);
    assert!(out.contains(&format!("@{} (v0.10.0)", &c2[..7])), "{out}");
    let plan = stub.plans().pop().unwrap();
    assert_eq!(plan["args"]["source"].as_str(), Some(checkout.to_str().unwrap()), "stages from the checkout");
    assert!(out.contains(&format!("\"source\": \"{url}@{} (v0.10.0)\"", &c2[..7])), "the plan names repo@sha (tag): {out}");
    let en = e.entry("hello");
    assert_eq!((en["source"].as_str(), &en["ref"], en["sha"].as_str(), en["kind"].as_str(), en["tag"].as_str()), (Some(url.as_str()), &Value::Null, Some(c2.as_str()), Some("app"), Some("v0.10.0")));
    assert_eq!((en["checkout"].as_str(), en["path"].as_str(), en["url"].as_str()), (checkout.to_str(), Some(""), Some(url.as_str())));
    assert!(en["installed_at"].as_str().unwrap().ends_with('Z'));
    std::fs::write(checkout.join(".git/mmux-test-marker"), "kept").unwrap();

    // a branch follows its tip, a tag pins, a (short) sha is exact
    for (r, sha, what) in [("main", &c3, "main"), ("v0.1.0", &c1, "v0.1.0"), (&c25[..10], &c25, ""), (c1.as_str(), &c1, "")] {
        let out = e.ok(&["install", &format!("{url}@{r}"), "--yes"], 0);
        assert_eq!(&git(&checkout, &["rev-parse", "HEAD"]), sha, "@{r}: {out}");
        let en = e.entry("hello");
        assert_eq!((en["ref"].as_str(), en["sha"].as_str()), (Some(r), Some(sha.as_str())), "@{r}");
        assert_eq!(en["tag"].as_str().or(en["branch"].as_str()).unwrap_or(""), what, "@{r}");
    }
    assert!(checkout.join(".git/mmux-test-marker").is_file(), "the same checkout is fetched into, not cloned again");
    assert_eq!(e.entries().len(), 1, "one entry per installed app");

    // unknown refs
    let out = e.ok(&["install", &format!("{url}@nope"), "--yes"], 1);
    assert!(out.contains("no tag, branch or commit `nope`"), "{out}");
    // a repo without tags: the default branch
    let (w2, b2) = (e.p("work/notags"), e.p("bare/notags.git"));
    repo(&w2, &b2);
    write(&w2.join("app.toml"), &app_toml("notags", "0.1.0", ""));
    let n1 = commit(&w2, "one");
    let out = e.ok(&["install", &format!("file://{}", b2.display()), "--yes"], 0);
    assert!(out.contains(&format!("@{} (main)", &n1[..7])), "{out}");
    assert_eq!(e.entry("notags")["branch"].as_str(), Some("main"));
    // without --yes and no terminal: the consent exit code, nothing recorded
    let (w3, b3) = (e.p("work/shy"), e.p("bare/shy.git"));
    repo(&w3, &b3);
    write(&w3.join("app.toml"), &app_toml("shy", "0.1.0", "\"net\""));
    commit(&w3, "one");
    let before = stub.installs().len();
    let out = e.ok(&["install", &format!("file://{}", b3.display())], 7);
    assert!(out.contains("consent required"), "{out}");
    assert_eq!(stub.installs().len(), before, "declined: no apps.install");
    assert!(!e.entries().iter().any(|x| x["installed_as"] == "shy"));
    // a source that is nothing
    assert!(e.ok(&["install", "./no/such/dir"], 1).contains("no such folder"));
    assert!(e.ok(&["install"], 2).contains("usage"));
}

/// `mmux update`: same permissions → no prompt; new permissions → refused without a terminal (exit 7,
/// checkout and record unchanged), then `--yes`. `mmux sources` says what is behind.
#[test]
fn update_reruns_consent() {
    let mut e = Env::new();
    let stub = Stub::start(e.t.path());
    e.ctl = Some(stub.sock.clone());
    let (work, bare) = (e.p("remotes/acme/hello"), e.p("remotes/acme/hello.git"));
    repo(&work, &bare);
    write(&work.join("app.toml"), &app_toml("hello", "0.1.0", ""));
    let c1 = commit(&work, "one");
    // `owner/repo@main` → https://github.com/acme/hello → (insteadOf) the bare repo; `apps install` is the same door
    e.ok(&["apps", "install", "acme/hello@main", "--yes"], 0);
    let checkout = e.sources().join("github.com/acme/hello");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), c1);
    let en = e.entry("hello");
    assert_eq!((en["source"].as_str(), en["ref"].as_str(), en["url"].as_str()), (Some("acme/hello"), Some("main"), Some("https://github.com/acme/hello")));
    assert!(e.ok(&["update", "hello"], 0).contains("up to date"));

    write(&work.join("run.sh"), "echo two\n");
    let c2 = commit(&work, "two");
    let out = e.ok(&["sources"], 0);
    assert!(out.contains(&format!("update available: {} → {} (main)", &c1[..7], &c2[..7])), "{out}");
    let js: Value = serde_json::from_str(e.ok(&["sources", "--json"], 0).trim()).unwrap();
    assert_eq!((js[0]["update_available"].as_bool(), js[0]["latest"].as_str()), (Some(true), Some(c2.as_str())));
    let offline: Value = serde_json::from_str(e.ok(&["sources", "--json", "--offline"], 0).trim()).unwrap();
    assert_eq!(offline[0]["latest"], Value::Null);

    // same permissions: no prompt, no --yes needed
    stub.needs_prompt.store(false, Ordering::SeqCst);
    let out = e.ok(&["update", "hello"], 0);
    assert!(out.contains(&format!("hello (app): {} → {}", &c1[..7], &c2[..7])) && out.contains("1 file changed") && out.contains("run.sh"), "{out}");
    assert!(out.contains("no new permissions"), "{out}");
    assert_eq!(e.entry("hello")["sha"].as_str(), Some(c2.as_str()));
    assert!(out.contains(&format!("acme/hello@{} (main)", &c2[..7])), "{out}");

    // new permissions: asks; no terminal and no --yes → exit 7, nothing changes
    write(&work.join("app.toml"), &app_toml("hello", "0.2.0", "\"net\""));
    let c3 = commit(&work, "three");
    stub.needs_prompt.store(true, Ordering::SeqCst);
    let before = stub.installs().len();
    let out = e.ok(&["update", "--all"], 7);
    assert!(out.contains("consent required") && out.contains("not updated"), "{out}");
    assert_eq!(stub.installs().len(), before);
    assert_eq!(e.entry("hello")["sha"].as_str(), Some(c2.as_str()));
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), c2, "checkout back at the installed commit");
    e.ok(&["update", "hello", "--yes"], 0);
    assert_eq!(e.entry("hello")["sha"].as_str(), Some(c3.as_str()));
    assert_eq!(stub.installs().len(), before + 1);

    // a tag pin stays put, and says a newer tag exists
    tag(&work, "v0.2.0");
    e.ok(&["install", "acme/hello@v0.2.0", "--yes"], 0);
    write(&work.join("run.sh"), "echo four\n");
    commit(&work, "four");
    tag(&work, "v0.3.0");
    let out = e.ok(&["sources"], 0);
    assert!(out.contains("up to date (newer tag v0.3.0: mmux install acme/hello@v0.3.0)"), "{out}");
    assert!(e.ok(&["update", "hello"], 0).contains("up to date"));
    assert!(e.ok(&["update"], 2).contains("name one, or pass --all"));
    assert!(e.ok(&["update", "nope"], 2).contains("not installed"));
}

/// Skins: a GitHub tree link (sub folder), audit + approval, copy into the herdr home; update with the same
/// capabilities needs no approval, a new capability is refused without a terminal (exit 3).
#[test]
fn skins_install_and_update_through_the_audit() {
    let e = Env::new();
    let (work, bare) = (e.p("remotes/acme/skins"), e.p("remotes/acme/skins.git"));
    repo(&work, &bare);
    skin_files(&work.join("dark"), "dark", "exec(\"git\", [\"status\"]);");
    write(&work.join("README.md"), "skins\n");
    let s1 = commit(&work, "one");
    let link = "https://github.com/acme/skins/tree/main/dark";
    let out = e.ok(&["install", link], 3);
    assert!(out.contains("exec") && out.contains("mmux install https://github.com/acme/skins/tree/main/dark --approve"), "{out}");
    assert!(!e.herdr().join("layouts/dark.json").exists());
    let out = e.ok(&["install", link, "--approve"], 0);
    assert!(out.contains(&format!("skin from acme/skins@{} (main)", &s1[..7])), "{out}");
    assert!(out.contains("approved dark (1 exec)"), "{out}");
    assert!(e.herdr().join("layouts/dark.json").is_file() && !e.herdr().join("README.md").exists());
    assert!(!std::fs::symlink_metadata(e.herdr().join("mods/dark-mod/main.js")).unwrap().file_type().is_symlink(), "copied, never linked");
    let en = e.entry("dark");
    assert_eq!((en["kind"].as_str(), en["path"].as_str(), en["ref"].as_str(), en["source"].as_str()), (Some("skin"), Some("dark"), Some("main"), Some("acme/skins")));

    // same capabilities: no prompt
    write(&work.join("dark/layouts/dark.json"), &LAYOUT.replace("demo", "dark-mod").replace("row", "column"));
    let s2 = commit(&work, "two");
    let out = e.ok(&["update", "dark"], 0);
    assert!(out.contains("same capabilities as approved") && out.contains("1 replaced"), "{out}");
    assert!(std::fs::read_to_string(e.herdr().join("layouts/dark.json")).unwrap().contains("column"));
    assert_eq!(e.entry("dark")["sha"].as_str(), Some(s2.as_str()));
    // a new capability: refused without a terminal, nothing copied
    skin_files(&work.join("dark"), "dark", "exec(\"git\", [\"status\"]); fetch(\"https://x.invalid/\");");
    commit(&work, "three");
    let out = e.ok(&["update", "dark"], 3);
    assert!(out.contains("fetch") && out.contains("mmux update dark --approve") && out.contains("not updated"), "{out}");
    assert!(!std::fs::read_to_string(e.herdr().join("mods/dark-mod/main.js")).unwrap().contains("fetch"));
    assert_eq!(e.entry("dark")["sha"].as_str(), Some(s2.as_str()));
    e.ok(&["update", "dark", "--approve"], 0);
    assert!(std::fs::read_to_string(e.herdr().join("mods/dark-mod/main.js")).unwrap().contains("fetch"));
}

/// `mmux.toml` with several packages: listed + exit 2; `--path` picks one; `--all` installs each.
#[test]
fn index_lists_packages_and_installs_them() {
    let mut e = Env::new();
    let stub = Stub::start(e.t.path());
    stub.needs_prompt.store(false, Ordering::SeqCst);
    e.ctl = Some(stub.sock.clone());
    let (work, bare) = (e.p("remotes/acme/kit"), e.p("remotes/acme/kit.git"));
    repo(&work, &bare);
    write(&work.join("mmux.toml"), "[[package]]\npath = \"apps/hello\"\nkind = \"app\"\n\n[[package]]\npath = \"skins/calm\"\nkind = \"skin\"\n");
    write(&work.join("apps/hello/app.toml"), &app_toml("hello", "0.1.0", ""));
    skin_files(&work.join("skins/calm"), "calm", "");
    commit(&work, "one");
    tag(&work, "v1.0.0");
    let out = e.ok(&["install", "acme/kit"], 2);
    assert!(out.contains("holds 2 packages") && out.contains("mmux install acme/kit --path apps/hello") && out.contains("mmux install acme/kit --path skins/calm"), "{out}");
    assert!(!e.sources().join("sources.json").exists());
    e.ok(&["install", "acme/kit", "--path", "skins/calm"], 0);
    assert!(e.herdr().join("layouts/calm.json").is_file());
    assert_eq!(e.entries().len(), 1);
    assert!(stub.plans().is_empty());
    e.ok(&["install", "acme/kit", "--all"], 0);
    let kinds: Vec<(String, String)> = e.entries().iter().map(|x| (x["installed_as"].as_str().unwrap().to_owned(), x["path"].as_str().unwrap().to_owned())).collect();
    assert_eq!(kinds, vec![("calm".to_owned(), "skins/calm".to_owned()), ("hello".to_owned(), "apps/hello".to_owned())]);
    assert_eq!(e.entry("hello")["tag"].as_str(), Some("v1.0.0"));
    // a bad index
    write(&work.join("mmux.toml"), "[[package]]\npath = \"../x\"\nkind = \"app\"\n");
    commit(&work, "bad");
    assert!(e.ok(&["install", "acme/kit@main"], 1).contains("plain folder"));
}

/// `mmux publish`: validation failures, a dirty / unpushed tree, `--dry-run`, then a real tag (no gh: the
/// tag is pushed and the release explained), a version bump commit, a tag that exists.
#[test]
fn publish_validates_and_tags() {
    let e = Env::new();
    let (work, bare) = (e.p("pub/hello"), e.p("pub/hello.git"));
    repo(&work, &bare);
    write(&work.join("app.toml"), "name = \"hello\"\nversion = 1\n");
    commit(&work, "one");
    git(&work, &["branch", "-q", "--set-upstream-to=origin/main"]);
    let w = work.to_str().unwrap();
    // invalid manifest
    let out = e.ok(&["publish", w, "--dry-run"], 1);
    assert!(out.contains("invalid"), "{out}");
    write(&work.join("app.toml"), &app_toml("hello", "0.1.0", "\"net\""));
    write(&work.join("run.sh"), "echo\n");
    // dirty
    assert!(e.ok(&["publish", w, "--dry-run"], 1).contains("uncommitted changes"));
    // not pushed
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "fix"]);
    assert!(e.ok(&["publish", w, "--dry-run"], 1).contains("not pushed"));
    git(&work, &["push", "-q", "origin", "HEAD:main"]);
    // dry run: every check, nothing tagged
    let out = e.ok(&["publish", w, "--dry-run"], 0);
    assert!(out.contains("app .: hello 0.1.0") && out.contains("grants net") && out.contains("would tag v0.1.0"), "{out}");
    assert!(git(&bare, &["tag", "-l"]).is_empty());
    assert!(e.ok(&["publish", w, "--version", "v1"], 2).contains("want X.Y.Z"));
    // the real thing, with a version bump
    let out = e.ok(&["publish", w, "--version", "0.2.0"], 0);
    assert!(out.contains("tagged v0.2.0") && out.contains("gh release create v0.2.0"), "{out}");
    assert_eq!(git(&bare, &["tag", "-l"]), "v0.2.0");
    assert!(git(&bare, &["show", "main:app.toml"]).contains("version = \"0.2.0\""), "the bump is committed and pushed");
    assert_eq!(git(&bare, &["rev-parse", "v0.2.0^{commit}"]), git(&bare, &["rev-parse", "main"]));
    // the tag is taken now
    assert!(e.ok(&["publish", w], 1).contains("tag v0.2.0 exists"));
    // a skin has no version: --version required
    let (sw, sb) = (e.p("pub/skin"), e.p("pub/skin.git"));
    repo(&sw, &sb);
    skin_files(&sw, "calm", "");
    commit(&sw, "one");
    git(&sw, &["branch", "-q", "--set-upstream-to=origin/main"]);
    assert!(e.ok(&["publish", sw.to_str().unwrap(), "--dry-run"], 2).contains("pass --version"));
    let out = e.ok(&["publish", sw.to_str().unwrap(), "--dry-run", "--version", "1.0.0"], 0);
    assert!(out.contains("skin calm: no exec") && out.contains("would tag v1.0.0"), "{out}");
    // not a repo
    let plain = e.p("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(e.ok(&["publish", plain.to_str().unwrap()], 1).contains("not in a git repo"));
}

/// Opt-in (`MMUX_NET=1`): a real public GitHub repo, fetched with the person's git.
#[test]
fn real_github_repo() {
    if std::env::var("MMUX_NET").as_deref() != Ok("1") {
        eprintln!("skipped: set MMUX_NET=1 to run against github.com");
        return;
    }
    let e = Env::new();
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    let h = e.p("h");
    c.args(["install", "octocat/Hello-World"]).env_clear().env("PATH", "/usr/bin:/bin:/opt/homebrew/bin").env("HOME", &h).env("XDG_DATA_HOME", h.join("d")).env("MMUX_HERDR_HOME", e.herdr()).env("MMUX_CTL", e.p("no.sock")).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").stdin(Stdio::null());
    let o = c.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.status.code(), Some(1), "{text}");
    assert!(text.contains("nothing to install"), "{text}");
    let checkout = e.sources().join("github.com/octocat/Hello-World");
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    let remote = git(e.t.path(), &["ls-remote", "https://github.com/octocat/Hello-World", "HEAD"]);
    assert!(remote.starts_with(&head), "{head} vs {remote}");
    let o = Command::new(env!("CARGO_BIN_EXE_mmux")).args(["search", "terminal", "--limit", "3"]).env("MMUX_GH", "/nonexistent/gh").output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
