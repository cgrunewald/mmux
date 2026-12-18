//! apps/projects on the fake fleet: machines work on as many projects at once as they have slots
//! (per machine settings: `slots`, `worktrees`, `worktree_root`), each project in its own git
//! worktree, and only the machines you enable; the agents on them write whatever they want into
//! their own project.
//!
//! ```text
//!  mac ══ Mac relay ══ omarchy (hub + desk)   atlas (desk)   anvil (desk)       (+ the Mac's own desk)
//!  mmux apps config projects slots=2 worktrees=true worktree_root=… --on omarchy   (the controller)
//!  Projects panel (app.ui.request from the Mac) ─► hub: create, enable, add projects to a machine, start agents
//!  desk ── projects.desk.sync (long poll, + its capacity and dirs) ──► hub: "you are on alpha, beta"
//!  desk: git worktree add <root>/alpha -b projects/alpha (and beta); agents start in their worktree
//!  agent (fake-claude, MCP) ── mmux__projects__project_journal ─► desk ─► hub ─► alpha.md
//!  agent started by hand in the beta worktree (SessionStart hook: beta's context) ── `mmux tool …` ─► beta.md
//! ```
//!
//! `mixed_capacity_projects_in_worktrees`: four projects with real git repos; omarchy has 2 slots
//! with worktrees, atlas the default (1 slot, no worktrees), anvil is off. A watcher samples the
//! overview every 100 ms for the whole test: never more projects worked on than Σ slots (3), never
//! an agent tagged with a project on a machine that is not enabled. omarchy works on alpha AND beta
//! at once (two worktrees, distinct dirs, branches projects/alpha and projects/beta), atlas on
//! gamma (its repo). A third project on omarchy (full) and anything on anvil (off) is refused. The
//! agents started in alpha's and beta's worktrees journal (kinds of their choosing, markdown,
//! unicode), keep todos and the status, each into its own project's file only. Hand-started agents
//! on omarchy run the real SessionStart hook (`mmux agents report --from claude`) with their cwd:
//! in beta's worktree they get beta's start context and are adopted for beta, in alpha's alpha's,
//! outside both the machine-wide list (and no tools). atlas keeps the one-project behaviour (a
//! Codex SessionStart there gets gamma's context). Taking beta off omarchy stops its agent and
//! refuses omarchy's writes to beta; disabling omarchy lets go of the hand-started agents.
//!
//! Never a real claude: MMUX_CLAUDE_BIN points at fake-claude; HOME etc. are temp dirs.
//! cargo nextest run -p mmux-fakefleet --test projects

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec};
use mmux_fleet::config::Edit;
use mmux_proto::{
    fleet::{m as fm, AppUiRequestParams},
    methods::{m, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
    value::{from_value, to_value},
};
use serde_json::{json, Value};

const APP: &str = "projects";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/projects");
const TAG: &str = "projects/project";
/// Condition waits (each returns as soon as it holds).
const T: Duration = Duration::from_secs(60);

macro_rules! wait {
    ($what:expr, $body:expr) => {{
        let end = Instant::now() + T;
        loop {
            let r: Option<_> = async { $body }.await;
            if let Some(v) = r {
                break v;
            }
            assert!(Instant::now() < end, "{}: not within {:?}", $what, T);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }};
}

/// fake-claude and the `mmux` binary (hooks, MCP bridge, `mmux tool`), warmed up once. `mmux` is
/// the workspace build's own when it is fresh; only else built here (a test-time `cargo build -p`
/// rebuilds much of the workspace: ~45 s).
fn bins() -> &'static (PathBuf, PathBuf) {
    static B: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    B.get_or_init(|| {
        let claude = PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"));
        let mmux = mmux_testkit::workspace_bin("mmux").unwrap_or_else(build_mmux);
        for b in [&claude, &mmux] {
            let _ = Command::new(b).arg("--version").env("FAKE_LOG", "/dev/null").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        (claude, mmux)
    })
}

/// `cargo build -p mmux-cli --bin mmux` into this test's target dir and profile.
fn build_mmux() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().unwrap().parent().unwrap().to_path_buf();
    let target = profile.parent().unwrap();
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.args(["build", "-q", "-p", "mmux-cli", "--bin", "mmux", "--target-dir"]).arg(target).current_dir(env!("CARGO_MANIFEST_DIR"));
    match profile.file_name().and_then(|n| n.to_str()) {
        Some("debug") | None => {}
        Some("release") => {
            c.arg("--release");
        }
        Some(p) => {
            c.args(["--profile", p]);
        }
    }
    assert!(c.status().expect("cargo build of mmux").success(), "cargo build -p mmux-cli --bin mmux failed");
    profile.join("mmux")
}

/// The app with test timers as its `[config]` defaults (production values asserted first) and its
/// files in `dir`.
fn staged(dir: &Path) -> tempfile::TempDir {
    let st = stage(Path::new(APP_DIR), &[]).expect("stage");
    let toml = st.path().join("app.toml");
    let mut text = std::fs::read_to_string(&toml).unwrap();
    for (key, prod, test) in [("dir", "", dir.to_str().unwrap()), ("poll", "20s", "500ms"), ("rescan", "3s", "300ms")] {
        let line = text.lines().find(|l| l.split('=').next().is_some_and(|k| k.trim() == key)).unwrap_or_else(|| panic!("app.toml has no config {key}")).to_owned();
        let want = format!(r#"default = "{prod}""#);
        assert!(line.contains(&want), "app.toml config {key}: production default is not {prod:?}: {line}");
        text = text.replace(&line, &line.replace(&want, &format!(r#"default = "{test}""#)));
    }
    std::fs::write(&toml, text).unwrap();
    let _ = std::fs::remove_dir_all(st.path().join("test"));
    st
}

struct Live {
    f: Arc<FakeFleet>,
    dir: PathBuf,
    mmux: PathBuf,
    log: PathBuf,
}

impl Live {
    /// What the Projects panel does: `app.ui.request` on the Mac, to role hub.
    async fn panel(&self, topic: &str, data: Value) -> Result<Value, String> {
        let mut c = self.f.client("mac").await.map_err(|e| e.to_string())?;
        let p = AppUiRequestParams { app: APP.into(), role: "hub".into(), topic: topic.into(), data: to_value(&data).unwrap(), timeout_ms: 20_000, key: String::new() };
        match c.call::<fm::AppUiRequest>(&p).await {
            Ok(Ok(r)) => Ok(from_value(&r.reply).unwrap()),
            Ok(Err(e)) => Err(format!("{topic}: {}", e.message)),
            Err(e) => Err(format!("{topic}: {e:?}")),
        }
    }

    async fn ok(&self, topic: &str, data: Value) -> Value { self.panel(topic, data.clone()).await.unwrap_or_else(|e| panic!("{topic} {data}: {e}")) }

    /// A user's control-socket call on `node`.
    async fn user(&self, node: &str, method: &str, params: Value) -> Result<Value, String> {
        let mut c = self.f.client(node).await.map_err(|e| e.to_string())?;
        match c.call_raw(method, to_value(&params).unwrap()).await {
            Ok(Ok(v)) => Ok(from_value(&v).unwrap()),
            Ok(Err(e)) => Err(format!("{method}: {}", e.message)),
            Err(e) => Err(format!("{method}: {e:?}")),
        }
    }

    /// Live sessions on `node` tagged with a project: (session id, project, harness, started_by).
    async fn tagged(&self, node: &str) -> Vec<Value> {
        let v = self.user(node, "agents.sessions.list", json!({"tags": {TAG: "*"}})).await.unwrap_or_default();
        v.as_array().cloned().unwrap_or_default().into_iter().filter(|r| r.get("exited").is_none_or(Value::is_null)).collect()
    }

    /// The project's markdown file on the hub.
    fn md(&self, id: &str) -> String { std::fs::read_to_string(self.dir.join(format!("{id}.md"))).unwrap_or_default() }

    /// A request from `node`'s desk to the hub (what a desk's tool handler sends).
    async fn as_desk(&self, node: &str, topic: &str, data: Value) -> Result<Value, String> { self.f.request_as(node, APP, "desk", &format!("role:{APP}/hub"), topic, data).await.map_err(|e| format!("{topic}: {}", e.message)) }

    /// Start an agent for `project` on `node` from the panel and wait for its session.
    async fn start_agent(&self, node: &str, project: &str, ask: &str) -> Value {
        let r = self.ok("projects.agent.start", json!({"node": node, "project": project, "prompt": ask})).await;
        let req = r["request"].as_str().unwrap().to_owned();
        let res = wait!(format!("agent start on {node}"), {
            let v = self.ok("projects.agent.result", json!({"request": req})).await;
            v.get("session").filter(|s| s.is_string()).map(|_| v.clone()).or_else(|| v.get("error").filter(|e| e.is_string()).map(|e| panic!("start on {node}: {e}")))
        });
        assert_eq!(res["node"], node, "{res}");
        res
    }

    fn fake_log(&self) -> String { std::fs::read_to_string(&self.log).unwrap_or_default() }

    /// The test's temp dir (repos, worktrees, the hand-started agents' outputs).
    fn tmp(&self) -> PathBuf { self.dir.parent().unwrap().to_owned() }

    /// The overview's row of machine `node` (Null while the hub is not serving: it restarts when
    /// omarchy's settings change, its instance there gets them too).
    async fn machine(&self, node: &str) -> Value {
        let v = self.panel("projects.list", json!({})).await.unwrap_or_default();
        v["machines"].as_array().and_then(|l| l.iter().find(|m| m["node"] == node).cloned()).unwrap_or(Value::Null)
    }

    /// An agent started by hand on `node`: a pane in `cwd` whose SessionStart hook (`mmux agents
    /// report --from claude`, as `mmux agents hooks install claude` puts it) runs with that cwd and
    /// prints its start context into `<name>.ctx`; with `journal`, it then waits for its tools,
    /// journals that text and adds a todo through `mmux tool` (outputs in `<name>.out`). → the pane id.
    async fn hand(&self, node: &str, name: &str, cwd: &Path, journal: Option<&str>) -> String {
        let (mmux, cwd_s) = (self.mmux.display().to_string(), cwd.display().to_string());
        let (ctx, out) = (self.tmp().join(format!("{name}.ctx")), self.tmp().join(format!("{name}.out")));
        let start = format!(r#"{{"hook_event_name": "SessionStart", "session_id": "{name}", "source": "startup", "cwd": "{cwd_s}"}}"#);
        let mut sh = format!("printf '%s' '{start}' | '{mmux}' agents report --from claude > '{c}.tmp' 2>/dev/null; mv '{c}.tmp' '{c}'; ", c = ctx.display());
        if let Some(text) = journal {
            sh += &format!(
                "i=0; until '{mmux}' tool 2>/dev/null | grep -q project_journal; do sleep 0.2; i=$((i+1)); [ $i -gt 250 ] && break; done; \
                 '{mmux}' tool project_journal '{{\"kind\": \"note\", \"text\": \"{text}\"}}' > '{o}' 2>&1; echo \"exit=$?\" >> '{o}'; \
                 '{mmux}' tool project_todo '{{\"add\": \"{text} (todo)\"}}' >> '{o}' 2>&1; echo \"exit=$?\" >> '{o}'; ",
                o = out.display()
            );
        }
        sh += "exec cat";
        let mut c = self.f.client(node).await.unwrap();
        let sid = c.ok::<m::SessionCreate>(&SessionCreateParams { name: name.into(), worktree: None, cwd: None }).await.id;
        let pane = c.ok::<m::PaneSpawn>(&PaneSpawnParams { session: sid, kind: PaneKind::Command, argv: Some(vec!["/bin/sh".into(), "-c".into(), sh]), cwd: Some(cwd_s), env: None, size: Size { cols: 100, rows: 30 }, private: false }).await;
        pane.pane.id.to_string()
    }

    /// The start context `<name>`'s SessionStart hook printed (`hookSpecificOutput.additionalContext`).
    async fn printed(&self, name: &str) -> String {
        let f = self.tmp().join(format!("{name}.ctx"));
        let printed = wait!(format!("{name}'s SessionStart hook ran"), std::fs::read_to_string(&f).ok());
        let v: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|e| panic!("{name}: the SessionStart hook printed no JSON ({e}): {printed:?}"));
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart", "{v}");
        v["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default().to_owned()
    }

    /// What `<name>`'s `mmux tool` calls printed, once both ran.
    fn hand_out(&self, name: &str) -> Option<String> { std::fs::read_to_string(self.tmp().join(format!("{name}.out"))).ok().filter(|o| o.matches("exit=").count() == 2) }

    /// The live session record in `pane` on `node`.
    async fn session_in(&self, node: &str, pane: &str) -> Option<Value> {
        let v = self.user(node, "agents.sessions.list", json!({})).await.ok()?;
        v.as_array()?.iter().find(|r| r["pane"] == pane && r.get("exited").is_none_or(Value::is_null)).cloned()
    }

    /// `mmux tool` in `pane` on `node`: what that pane's agent may call.
    async fn tools_in(&self, node: &str, pane: &str) -> String {
        let o = tokio::process::Command::new(&self.mmux).args(["tool", "--pane", pane]).env("MMUXD_SOCKET", self.f.socket(node)).output().await.unwrap();
        format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
    }
}

/// A git repo with one commit in `dir` (what a project's `repo` points at).
fn git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("README.md"), "hi\n").unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "README.md"], &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"]] {
        let st = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t").stdout(Stdio::null()).stderr(Stdio::null()).status().expect("git");
        assert!(st.success(), "git {args:?} in {}", dir.display());
    }
}

fn git_branch(dir: &str) -> String {
    let o = Command::new("git").args(["-C", dir, "branch", "--show-current"]).output().expect("git");
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}


/// `steps` for fake-claude: `mcp:<tool>:<json>` with the JSON's commas and spaces %-encoded.
fn script(steps: &[(&str, Value)]) -> String {
    let enc = |v: &Value| v.to_string().replace('%', "%25").replace(',', "%2C").replace(' ', "%20");
    let s: Vec<String> = steps.iter().map(|(tool, args)| format!("mcp:{tool}:{}", enc(args))).collect();
    format!("fake-script={},msg:done", s.join(","))
}

type Body = Box<dyn FnOnce(Arc<Live>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

async fn with_fleet(body: Body) {
    let (claude, mmux) = bins().clone();
    let tmp = tempfile::Builder::new().prefix("mpj").tempdir_in("/tmp").unwrap();
    let log = tmp.path().join("fake.log");
    let dir = tmp.path().join("projects");
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_HANDOFF_EXE", &mmux);
    std::env::set_var("FAKE_LOG", &log);
    std::env::set_var("FAKE_SCRIPT", "msg:ok");
    std::env::remove_var("FAKE_MCP_CALL");
    std::env::set_var("MMUX_AGENTS_TTY", "0");
    for (k, d) in [("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        std::env::set_var(k, tmp.path().join(d));
    }
    let app = staged(&dir);
    let machines = vec![MachineSpec::labels("omarchy", &["projects-hub"]), MachineSpec::new("atlas"), MachineSpec::new("anvil")];
    let fleet = Arc::new(FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("fleet start"));
    let live = Arc::new(Live { f: fleet.clone(), dir, mmux, log });
    let task = tokio::spawn({
        let live = live.clone();
        let src = app.path().to_owned();
        async move {
            live.f.install(&src).await.expect("install");
            live.f.wait_running(APP, T).await.expect("running");
            body(live).await;
        }
    });
    let r = task.await;
    if r.is_err() {
        let mut out = format!("--- fake log\n{}", live.fake_log());
        for n in fleet.nodes() {
            for role in ["hub", "desk"] {
                if let Ok(l) = fleet.logs(&n, APP, role).await {
                    out += &format!("--- {APP}/{role}@{n}\n");
                    for line in l.lines {
                        out += &format!("{}\n", line.text);
                    }
                }
            }
        }
        eprintln!("{out}");
    }
    fleet.shutdown().await;
    drop(live);
    drop(fleet);
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// The overview's invariants, checked every 100 ms in the background until `stop`: at most `max`
/// projects worked on and never more than the overview's Σ slots, every project-tagged agent on an
/// enabled machine. → the most projects seen worked on at once, and the violations.
fn watch(l: Arc<Live>, max: usize, stop: Arc<AtomicBool>) -> tokio::task::JoinHandle<(usize, Vec<String>)> {
    tokio::spawn(async move {
        let mut most = 0;
        let mut bad = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Ok(v) = l.panel("projects.list", json!({})).await {
                let working: BTreeSet<&str> = v["working"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
                most = most.max(working.len());
                let slots = v["slots"].as_u64().unwrap_or(0) as usize;
                if working.len() > max || working.len() > slots {
                    bad.push(format!("{} projects worked on ({slots} slots): {working:?}", working.len()));
                }
                let enabled: BTreeSet<&str> = v["machines"].as_array().unwrap().iter().filter(|m| m["enabled"] == true).filter_map(|m| m["node"].as_str()).collect();
                for n in l.f.nodes() {
                    for s in l.tagged(&n).await {
                        if !enabled.contains(n.as_str()) && s["controller"]["app"] == APP {
                            bad.push(format!("agent {} tagged {} on {n}, which is not enabled", s["id"], s["tags"][TAG]));
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (most, bad)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_capacity_projects_in_worktrees() {
    with_fleet(Box::new(|l| {
        Box::pin(async move {
            // ---- every machine's desk checks in; nothing is a project machine yet; one slot each
            let list = wait!("four desks checked in", {
                let v = l.ok("projects.list", json!({})).await;
                (v["machines"].as_array()?.len() == 4).then_some(v)
            });
            let nodes: Vec<(&str, bool, u64)> = list["machines"].as_array().unwrap().iter().map(|m| (m["node"].as_str().unwrap(), m["enabled"].as_bool().unwrap(), m["slots"].as_u64().unwrap())).collect();
            assert_eq!(nodes, [("anvil", false, 1), ("atlas", false, 1), ("mac", false, 1), ("omarchy", false, 1)]);

            // ---- four projects, each with a real git repo (the fake fleet's nodes share this disk)
            let tmp = std::fs::canonicalize(l.tmp()).unwrap();
            for (title, prio) in [("Alpha", "p0"), ("Beta", "p1"), ("Gamma", "p2"), ("Delta", "p3")] {
                let id = title.to_lowercase();
                let repo = tmp.join("repos").join(&id);
                git_repo(&repo);
                let r = l.ok("projects.create", json!({"title": title, "priority": prio, "status": "active", "repo": repo, "body": format!("Notes on {title}.")})).await;
                assert_eq!(r["id"], id);
            }
            assert!(l.md("alpha").starts_with("---\ntitle: Alpha\nstatus: active\npriority: p0\n"), "{}", l.md("alpha"));

            // ---- omarchy: 2 slots with worktrees, set like the user does (the controller's
            // `mmux apps config projects … --on omarchy`); its instances restart with the values
            let root = tmp.join("wt");
            let set = Edit { on: Some("omarchy".into()), set: vec![("slots".into(), "2".into()), ("worktrees".into(), "true".into()), ("worktree_root".into(), root.display().to_string())], unset: vec![] };
            let c = l.f.ctl().set_app_config(APP, &set).await.expect("apps config --on omarchy");
            assert_eq!(c.applies.keys().cloned().collect::<Vec<_>>(), ["omarchy"], "{c:?}");
            let om = wait!("omarchy's desk reports 2 slots with worktrees", {
                let m = l.machine("omarchy").await;
                (m["slots"] == 2 && m["capacity"]["worktrees"] == true && m["online"] == true).then_some(m)
            });
            assert_eq!(om["capacity"], json!({"slots": 2, "worktrees": true, "root": root}), "{om}");
            // the hub restarted too (its instance on omarchy got the values): every desk checks in again
            wait!("atlas back, with the defaults", (l.machine("atlas").await["online"] == true).then_some(()));
            assert_eq!((l.machine("atlas").await["slots"].clone(), l.machine("atlas").await["capacity"]["worktrees"].clone()), (json!(1), json!(false)), "atlas keeps the defaults");

            // ---- the watcher: from here on, never more than Σ slots (2 + 1) worked on
            let stop = Arc::new(AtomicBool::new(false));
            let watcher = watch(l.clone(), 3, stop.clone());

            // ---- omarchy on alpha AND beta, atlas on gamma; anvil (off) and a third on omarchy are refused
            let e = l.panel("projects.machine.set", json!({"node": "anvil", "add": "gamma"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");
            l.ok("projects.machine.set", json!({"node": "omarchy", "enabled": true, "add": "alpha"})).await;
            l.ok("projects.machine.set", json!({"node": "omarchy", "add": "beta"})).await;
            l.ok("projects.machine.set", json!({"node": "atlas", "enabled": true, "project": "gamma"})).await;
            let e = l.panel("projects.machine.set", json!({"node": "omarchy", "add": "delta"})).await.unwrap_err();
            assert!(e.contains("omarchy is full: it works on projects alpha, beta (2 slots)") && e.contains("mmux apps config projects slots=3 worktrees=true --on omarchy"), "{e}");
            let e = l.panel("projects.machine.set", json!({"node": "atlas", "add": "delta"})).await.unwrap_err();
            assert!(e.contains("atlas is full") && e.contains("without worktrees") && e.contains("--on atlas"), "{e}");
            let e = l.panel("projects.agent.start", json!({"node": "anvil"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");
            let e = l.as_desk("anvil", "projects.desk.journal", json!({"project": "gamma", "text": "sneaky"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");
            let e = l.as_desk("omarchy", "projects.desk.journal", json!({"project": "gamma", "text": "not mine"})).await.unwrap_err();
            assert!(e.contains("omarchy is on projects alpha, beta, not gamma"), "{e}");
            let e = l.panel("projects.agent.start", json!({"node": "omarchy"})).await.unwrap_err();
            assert!(e.contains("`project` is required: omarchy works on alpha, beta"), "{e}");

            // ---- the desks' working dirs: two worktrees on omarchy (own branches), gamma's repo on atlas
            let om = wait!("omarchy's worktrees", {
                let m = l.machine("omarchy").await;
                (m["dirs"]["alpha"]["dir"].is_string() && m["dirs"]["beta"]["dir"].is_string()).then_some(m)
            });
            let (wa, wb) = (root.join("alpha"), root.join("beta"));
            assert_eq!((om["dirs"]["alpha"]["dir"].as_str(), om["dirs"]["beta"]["dir"].as_str()), (wa.to_str(), wb.to_str()), "{om}");
            assert_eq!((git_branch(wa.to_str().unwrap()), git_branch(wb.to_str().unwrap())), ("projects/alpha".to_owned(), "projects/beta".to_owned()));
            assert!(wa.join("README.md").is_file() && wb.join("README.md").is_file());
            let at = wait!("atlas's dir", {
                let m = l.machine("atlas").await;
                m["dirs"]["gamma"]["dir"].is_string().then_some(m)
            });
            assert_eq!(at["dirs"]["gamma"]["dir"].as_str(), tmp.join("repos/gamma").to_str(), "no worktrees: the repo itself");
            assert!(!root.join("gamma").exists() && !root.join("delta").exists());

            // ---- an agent per project: they journal whatever they want, keep todos and the status
            let alpha_steps = script(&[
                ("project_brief", json!({})),
                ("project_journal", json!({"kind": "update", "text": "Read the brief. Starting with the **schema**."})),
                ("project_todo", json!({"add": ["write the migration", "ask Sam about retries"]})),
                ("project_journal", json!({"kind": "followup", "text": "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys\n- if no: a dead-letter queue"})),
                ("project_journal", json!({"kind": "haiku", "text": "small diffs land soft\ntests hum quietly all night\nthe queue drains to zero ✓"})),
                ("project_todo", json!({"done": "t1"})),
                ("project_status", json!({"summary": "migration written; waiting on Sam", "status": "active"})),
            ]);
            let a1 = l.start_agent("omarchy", "alpha", &format!("Do the migration. {alpha_steps}")).await;
            let beta_steps = script(&[("project_journal", json!({"kind": "decision", "text": "Beta uses SQLite, not Postgres: one file, no server."})), ("project_todo", json!({"add": "set up backups"})), ("project_journal", json!({"kind": "question", "text": "Who owns the backups?"}))]);
            let b1 = l.start_agent("omarchy", "beta", &format!("Pick a database. {beta_steps}")).await;
            let g1 = l.start_agent("atlas", "gamma", &format!("Start gamma. {}", script(&[("project_journal", json!({"kind": "update", "text": "gamma kicked off on atlas"}))]))).await;
            let (a1id, b1id, g1id) = (a1["session"].as_str().unwrap().to_owned(), b1["session"].as_str().unwrap().to_owned(), g1["session"].as_str().unwrap().to_owned());
            // each runs in its project's dir
            for (node, id, dir) in [("omarchy", &a1id, &wa), ("omarchy", &b1id, &wb), ("atlas", &g1id, &tmp.join("repos/gamma"))] {
                let r = l.user(node, "agents.sessions.get", json!({"session": id})).await.unwrap();
                assert_eq!(std::fs::canonicalize(r["cwd"].as_str().unwrap_or("/nowhere")).ok().as_deref(), Some(dir.as_path()), "{r}");
            }

            let alpha = wait!("alpha's agent wrote everything", {
                let md = l.md("alpha");
                md.contains("summary: migration written; waiting on Sam").then_some(md)
            });
            let by = format!("omarchy · claude · {a1id}");
            for (kind, text) in [("update", "Read the brief. Starting with the **schema**."), ("followup", "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys\n- if no: a dead-letter queue"), ("haiku", "small diffs land soft\ntests hum quietly all night\nthe queue drains to zero ✓")] {
                assert!(alpha.contains(&format!(" · {kind} · {by}\n\n{text}\n")), "alpha.md has the {kind} entry by {by}:\n{alpha}");
            }
            assert!(alpha.contains(&format!("- [x] write the migration <!-- t1 · done by {by} -->")), "{alpha}");
            assert!(alpha.contains(&format!("- [ ] ask Sam about retries <!-- t2 · added by {by} -->")), "{alpha}");
            assert!(alpha.contains(&format!(" · status · {by}\n\nstatus → active: migration written; waiting on Sam")), "{alpha}");
            let beta = wait!("beta's agent wrote all three", {
                let md = l.md("beta");
                md.contains("Who owns the backups?").then_some(md)
            });
            let bby = format!("omarchy · claude · {b1id}");
            assert!(beta.contains(&format!(" · decision · {bby}\n\nBeta uses SQLite")), "{beta}");
            assert!(beta.contains(&format!("- [ ] set up backups <!-- t1 · added by {bby} -->")), "{beta}");
            wait!("gamma's journal", l.md("gamma").contains(&format!(" · update · atlas · claude · {g1id}\n\ngamma kicked off on atlas")).then_some(()));
            // two agents on one machine, each only in its own project's file
            let (alpha, beta) = (l.md("alpha"), l.md("beta"));
            assert!(!alpha.contains(&b1id) && !alpha.contains("SQLite") && !alpha.contains("backups"), "nothing of beta's in alpha.md:\n{alpha}");
            assert!(!beta.contains(&a1id) && !beta.contains("migration") && !beta.contains("haiku"), "nothing of alpha's in beta.md:\n{beta}");
            assert!(!l.md("delta").contains("### 2"), "nobody wrote to delta: {}", l.md("delta"));
            // every call went through (the fakes log each MCP result; the file is written before the
            // agent logs the tool's result: wait for the log lines)
            let flog = wait!("eleven tool results in the fakes' log", {
                let f = l.fake_log();
                (f.lines().filter(|x| x.contains("call mmux__projects__")).count() >= 11).then_some(f)
            });
            let calls: Vec<&str> = flog.lines().filter(|x| x.contains("call mmux__projects__")).collect();
            assert_eq!(calls.len(), 11, "{calls:#?}");
            assert!(calls.iter().all(|x| x.contains("isError=false")), "{calls:#?}");
            // the panel's page of alpha reads it back, with where it is worked on
            let p = l.ok("projects.get", json!({"id": "alpha"})).await;
            assert_eq!(p["journal"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["status", "haiku", "followup", "update"]);
            assert_eq!((p["working"].as_bool(), p["machines"].clone(), p["dirs"].clone()), (Some(true), json!(["omarchy"]), json!([{"node": "omarchy", "dir": wa, "error": null}])));

            // ---- three projects worked on, three agents, on the two enabled machines only
            let list = wait!("the three agents reported", {
                let v = l.ok("projects.list", json!({})).await;
                let n: usize = v["projects"].as_array()?.iter().map(|p| p["agents"].as_array().map_or(0, Vec::len)).sum();
                (n == 3).then_some(v)
            });
            assert_eq!((list["working"].clone(), list["slots"].clone()), (json!(["alpha", "beta", "gamma"]), json!(3)), "{list}");
            let per: Vec<(&str, Vec<&str>)> = list["projects"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p["agents"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect())).collect();
            assert_eq!(per, [("alpha", vec![a1id.as_str()]), ("beta", vec![b1id.as_str()]), ("gamma", vec![g1id.as_str()]), ("delta", vec![])], "each project lists its own agents");
            let sum = l.ok("projects.summary", json!({})).await;
            // most urgent first (the agents' open asks: "N need you"), the totals last
            let text = sum.as_str().or_else(|| sum["text"].as_str()).unwrap_or_default();
            assert!(text.ends_with("4 projects · 2 machines"), "{sum}");
            for (n, want) in [("omarchy", vec!["alpha", "beta"]), ("atlas", vec!["gamma"]), ("anvil", vec![]), ("mac", vec![])] {
                let mut got: Vec<String> = l.tagged(n).await.iter().map(|s| s["tags"][TAG].as_str().unwrap().to_owned()).collect();
                got.sort();
                assert_eq!(got, want, "agents on {n}");
            }

            // ---- agents started by hand on omarchy, matched by their cwd. Outside both worktrees: the
            // machine-wide context (the projects and their dirs) and no tools
            let outside = tmp.join("elsewhere");
            std::fs::create_dir_all(&outside).unwrap();
            let p0 = l.hand("omarchy", "hand-0", &outside, None).await;
            let text = l.printed("hand-0").await;
            assert!(text.contains("this machine (omarchy) works on 2 projects at once") && text.contains(&format!("\"Alpha\" (alpha): cd {}", wa.display())) && text.contains(&format!("\"Beta\" (beta): cd {}", wb.display())) && text.contains("no project tools"), "{text}");
            wait!("hand-0's session", l.session_in("omarchy", &p0).await);
            // in beta's worktree: beta's context, adopted for beta, journals into beta
            let pb = l.hand("omarchy", "hand-b", &wb, Some("started by hand in the beta worktree")).await;
            let text = l.printed("hand-b").await;
            assert!(text.contains(&format!("you are in {}, the working dir of the project \"Beta\" (beta) on omarchy", wb.display())) && text.contains("Who owns the backups?") && text.contains("[t1] set up backups") && text.contains("mmux tool project_journal"), "{text}");
            assert!(!text.contains("Alpha") && !text.contains("ask Sam"), "beta's context only: {text}");
            let out = wait!("hand-b journaled", l.hand_out("hand-b"));
            assert!(out.starts_with("journaled (note) on beta at ") && out.contains("exit=0\nadded t2") && !out.contains("exit=1"), "{out}");
            let rb = wait!("hand-b adopted for beta", l.session_in("omarchy", &pb).await.filter(|r| r["tags"][TAG] == "beta"));
            assert_eq!((rb["harness"].as_str(), rb["started_by"]["kind"].as_str(), rb["controller"]["app"].as_str()), (Some("claude"), Some("detected"), Some(APP)), "{rb}");
            let beta = l.md("beta");
            assert!(beta.contains(&format!(" · note · omarchy · claude · {}\n\nstarted by hand in the beta worktree\n", rb["id"].as_str().unwrap())), "{beta}");
            assert!(beta.contains("- [ ] started by hand in the beta worktree (todo) <!-- t2 · added by omarchy · claude · "), "{beta}");
            // in alpha's worktree: alpha's
            let pa = l.hand("omarchy", "hand-a", &wa, Some("started by hand in the alpha worktree")).await;
            let text = l.printed("hand-a").await;
            assert!(text.contains("the working dir of the project \"Alpha\" (alpha)") && text.contains("[t2] ask Sam about retries") && !text.contains("Beta"), "{text}");
            let out = wait!("hand-a journaled", l.hand_out("hand-a"));
            assert!(out.starts_with("journaled (note) on alpha at ") && !out.contains("exit=1"), "{out}");
            let ra = wait!("hand-a adopted for alpha", l.session_in("omarchy", &pa).await.filter(|r| r["tags"][TAG] == "alpha"));
            assert!(l.md("alpha").contains("started by hand in the alpha worktree") && !l.md("beta").contains("the alpha worktree") && !l.md("alpha").contains("the beta worktree"));
            // the one outside: seen by the desk's scans since before hand-b, never adopted
            let r0 = l.session_in("omarchy", &p0).await.expect("hand-0 still runs");
            assert!(r0["controller"].is_null() && r0["tags"].get(TAG).is_none(), "not adopted: {r0}");
            assert!(l.tools_in("omarchy", &p0).await.contains("no app tools"));

            // Codex on atlas (one slot, no worktrees): any cwd gets atlas's project; other events print nothing
            let codex = l.tmp().join("codex.ctx");
            let mmux = l.mmux.display().to_string();
            let cx = format!(
                "printf '%s' '{{\"hook_event_name\": \"SessionStart\", \"session_id\": \"cx-1\", \"source\": \"startup\", \"cwd\": \"/tmp\"}}' | '{mmux}' agents report --from codex > '{c}.tmp' 2>/dev/null; \
                 printf '%s' '{{\"hook_event_name\": \"UserPromptSubmit\", \"session_id\": \"cx-1\", \"cwd\": \"/tmp\", \"prompt\": \"hi\"}}' | '{mmux}' agents report --from codex >> '{c}.tmp' 2>/dev/null; mv '{c}.tmp' '{c}'; exec cat",
                c = codex.display()
            );
            let mut ca = l.f.client("atlas").await.unwrap();
            let asid = ca.ok::<m::SessionCreate>(&SessionCreateParams { name: "codex".into(), worktree: None, cwd: None }).await.id;
            ca.ok::<m::PaneSpawn>(&PaneSpawnParams { session: asid, kind: PaneKind::Command, argv: Some(vec!["/bin/sh".into(), "-c".into(), cx]), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false }).await;
            let printed = wait!("codex's hooks ran", std::fs::read_to_string(&codex).ok());
            assert_eq!(printed.lines().count(), 1, "only SessionStart prints: {printed:?}");
            let v: Value = serde_json::from_str(printed.trim()).unwrap();
            let text = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default();
            assert!(text.contains(r#"this machine (atlas) is working on the project "Gamma" (gamma)"#), "{text}");

            stop.store(true, Ordering::Relaxed);
            let (most, bad) = watcher.await.unwrap();
            assert!(bad.is_empty(), "{bad:#?}");
            assert_eq!(most, 3, "three projects were worked on at once, never more");

            // ---- beta off omarchy: its agent stops, omarchy can't write to beta; the hand-started one
            // in beta's worktree follows the machine's one project (alpha); the per-dir contexts go
            l.ok("projects.machine.set", json!({"node": "omarchy", "remove": "beta"})).await;
            wait!("beta's agent stopped", l.user("omarchy", "agents.sessions.get", json!({"session": b1id})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
            let e = l.as_desk("omarchy", "projects.desk.journal", json!({"project": "beta", "text": "late"})).await.unwrap_err();
            assert!(e.contains("omarchy is on project alpha, not beta"), "{e}");
            assert!(!l.md("beta").contains("late"));
            wait!("hand-b follows to alpha", l.session_in("omarchy", &pb).await.filter(|r| r["tags"][TAG] == "alpha").map(|_| ()));
            let ctx = wait!("one machine-wide context again", {
                let v = l.user("omarchy", "agents.context.get", json!({"cwd": wb})).await.ok()?;
                let t = v["text"].as_str()?.to_owned();
                t.contains(r#"this machine (omarchy) is working on the project "Alpha" (alpha)"#).then_some(t)
            });
            assert!(!ctx.contains("Beta"), "{ctx}");
            assert!(wb.join("README.md").is_file(), "a worktree is never removed");
            assert_eq!(l.ok("projects.list", json!({})).await["working"], json!(["alpha", "gamma"]));

            // ---- disabling omarchy: alpha is not worked on; its agent stops, the hand-started ones are let go
            l.ok("projects.machine.set", json!({"node": "omarchy", "enabled": false})).await;
            wait!("alpha's agent stopped", l.user("omarchy", "agents.sessions.get", json!({"session": a1id})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
            for (pane, r) in [(&pa, &ra), (&pb, &rb)] {
                let hid = r["id"].as_str().unwrap().to_owned();
                let let_go = wait!(format!("{hid} let go"), {
                    let r = l.user("omarchy", "agents.sessions.get", json!({"session": hid})).await.ok()?;
                    r.get("controller").is_none_or(Value::is_null).then_some(r)
                });
                assert!(let_go.get("exited").is_none_or(Value::is_null), "a session you started is never stopped: {let_go}");
                let t = l.tools_in("omarchy", pane).await;
                assert!(t.contains("no app tools"), "mmux tool after let go: {t}");
            }
            assert_eq!(l.ok("projects.list", json!({})).await["working"], json!(["gamma"]));
        })
    }))
    .await;
}
