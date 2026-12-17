//! apps/projects on the fake fleet: machines work on one project at a time, and only the machines
//! you enable; the agents on them write whatever they want into their project.
//!
//! ```text
//!  mac ══ Mac relay ══ omarchy (hub + desk)   atlas (desk)   anvil (desk)       (+ the Mac's own desk)
//!  Projects panel (app.ui.request from the Mac) ─► hub: create, enable, point a machine at a project, start agents
//!  desk ── projects.desk.sync (long poll) ──► hub: "you are on alpha"; "start an agent"
//!  agent (fake-claude, MCP) ── mmux__projects__project_journal ─► desk ─► hub ─► alpha.md
//!  agent started by hand (OSC 7501 app=claude in a pane) ── `mmux tool project_journal …` ─► same path
//! ```
//!
//! `three_machines_two_enabled_two_projects_at_a_time`: three projects, three machines (and the
//! Mac), two enabled. A watcher samples the overview every 100 ms for the whole test: never more
//! than two projects worked on, never an agent tagged with a project on a machine that is not
//! enabled. Pointing the third machine at a project is refused, so is starting an agent there and
//! journaling from it. Agents on the two machines journal several kinds of their own choosing
//! (markdown, newlines, unicode), add and finish todos and set the status; it is all in the
//! projects' markdown files. Moving atlas from beta to gamma stops beta's agent, beta stops being
//! worked on, gamma starts; atlas can no longer write to beta. An agent started by hand in a pane on
//! omarchy runs the real SessionStart hook (`mmux agents report --from claude`) and gets the
//! project's start context (agents.context.set by the desk, refreshed as the project changes), is
//! adopted and journals through `mmux tool`; a Codex SessionStart on atlas gets gamma's; disabling
//! omarchy lets go of the hand-started agent.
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

/// fake-claude and the `mmux` binary (hooks, MCP bridge, `mmux tool`), warmed up once.
fn bins() -> &'static (PathBuf, PathBuf) {
    static B: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    B.get_or_init(|| {
        let claude = PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"));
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
        let mmux = profile.join("mmux");
        for b in [&claude, &mmux] {
            let _ = Command::new(b).arg("--version").env("FAKE_LOG", "/dev/null").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        (claude, mmux)
    })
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

    /// Start an agent on `node` from the panel and wait for its session.
    async fn start_agent(&self, node: &str, ask: &str) -> Value {
        let r = self.ok("projects.agent.start", json!({"node": node, "prompt": ask})).await;
        let req = r["request"].as_str().unwrap().to_owned();
        let res = wait!(format!("agent start on {node}"), {
            let v = self.ok("projects.agent.result", json!({"request": req})).await;
            v.get("session").filter(|s| s.is_string()).map(|_| v.clone()).or_else(|| v.get("error").filter(|e| e.is_string()).map(|e| panic!("start on {node}: {e}")))
        });
        assert_eq!(res["node"], node, "{res}");
        res
    }

    fn fake_log(&self) -> String { std::fs::read_to_string(&self.log).unwrap_or_default() }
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

/// The overview's invariants, checked every 100 ms in the background until `stop`: at most
/// `max` projects worked on, every project-tagged agent on an enabled machine. → the most
/// projects seen worked on at once, and the violations.
fn watch(l: Arc<Live>, max: usize, stop: Arc<AtomicBool>) -> tokio::task::JoinHandle<(usize, Vec<String>)> {
    tokio::spawn(async move {
        let mut most = 0;
        let mut bad = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Ok(v) = l.panel("projects.list", json!({})).await {
                let working: BTreeSet<&str> = v["working"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
                most = most.max(working.len());
                if working.len() > max {
                    bad.push(format!("{} projects worked on: {working:?}", working.len()));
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
async fn three_machines_two_enabled_two_projects_at_a_time() {
    with_fleet(Box::new(|l| {
        Box::pin(async move {
            // ---- every machine's desk checks in; nothing is a project machine yet
            let list = wait!("four desks checked in", {
                let v = l.ok("projects.list", json!({})).await;
                (v["machines"].as_array()?.len() == 4).then_some(v)
            });
            let nodes: Vec<(&str, bool)> = list["machines"].as_array().unwrap().iter().map(|m| (m["node"].as_str().unwrap(), m["enabled"].as_bool().unwrap())).collect();
            assert_eq!(nodes, [("anvil", false), ("atlas", false), ("mac", false), ("omarchy", false)]);

            // ---- three projects
            for (title, prio) in [("Alpha", "p0"), ("Beta", "p1"), ("Gamma", "p2")] {
                let r = l.ok("projects.create", json!({"title": title, "priority": prio, "status": "active", "body": format!("Notes on {title}.")})).await;
                assert_eq!(r["id"], title.to_lowercase());
            }
            assert!(l.md("alpha").starts_with("---\ntitle: Alpha\nstatus: active\npriority: p0\n"), "{}", l.md("alpha"));

            // ---- the watcher: from here on, never more than two projects worked on
            let stop = Arc::new(AtomicBool::new(false));
            let watcher = watch(l.clone(), 2, stop.clone());

            // ---- two of the three machines are project machines; the third is refused
            let e = l.panel("projects.machine.set", json!({"node": "anvil", "project": "gamma"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");
            l.ok("projects.machine.set", json!({"node": "omarchy", "enabled": true, "project": "alpha"})).await;
            l.ok("projects.machine.set", json!({"node": "atlas", "enabled": true, "project": "beta"})).await;
            let e = l.panel("projects.agent.start", json!({"node": "anvil"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");
            let e = l.as_desk("anvil", "projects.desk.journal", json!({"project": "gamma", "text": "sneaky"})).await.unwrap_err();
            assert!(e.contains("anvil is not a project machine"), "{e}");

            // ---- an agent on each: they journal whatever they want, keep todos and the status
            let alpha_steps = script(&[
                ("project_brief", json!({})),
                ("project_journal", json!({"kind": "update", "text": "Read the brief. Starting with the **schema**."})),
                ("project_todo", json!({"add": ["write the migration", "ask Sam about retries"]})),
                ("project_journal", json!({"kind": "followup", "text": "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys\n- if no: a dead-letter queue"})),
                ("project_journal", json!({"kind": "haiku", "text": "small diffs land soft\ntests hum quietly all night\nthe queue drains to zero ✓"})),
                ("project_todo", json!({"done": "t1"})),
                ("project_status", json!({"summary": "migration written; waiting on Sam", "status": "active"})),
            ]);
            let a1 = l.start_agent("omarchy", &format!("Do the migration. {alpha_steps}")).await;
            let beta_steps = script(&[("project_journal", json!({"kind": "decision", "text": "Beta uses SQLite, not Postgres: one file, no server."})), ("project_journal", json!({"kind": "question", "text": "Who owns the backups?"}))]);
            let b1 = l.start_agent("atlas", &format!("Pick a database. {beta_steps}")).await;

            let alpha = wait!("alpha's agent wrote everything", {
                let md = l.md("alpha");
                md.contains("summary: migration written; waiting on Sam").then_some(md)
            });
            let by = format!("omarchy · claude · {}", a1["session"].as_str().unwrap());
            for (kind, text) in [("update", "Read the brief. Starting with the **schema**."), ("followup", "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys\n- if no: a dead-letter queue"), ("haiku", "small diffs land soft\ntests hum quietly all night\nthe queue drains to zero ✓")] {
                assert!(alpha.contains(&format!(" · {kind} · {by}\n\n{text}\n")), "alpha.md has the {kind} entry by {by}:\n{alpha}");
            }
            assert!(alpha.contains(&format!("- [x] write the migration <!-- t1 · done by {by} -->")), "{alpha}");
            assert!(alpha.contains(&format!("- [ ] ask Sam about retries <!-- t2 · added by {by} -->")), "{alpha}");
            assert!(alpha.contains(&format!(" · status · {by}\n\nstatus → active: migration written; waiting on Sam")), "{alpha}");
            let beta = wait!("beta's agent wrote both", {
                let md = l.md("beta");
                md.contains("Who owns the backups?").then_some(md)
            });
            assert!(beta.contains(&format!(" · decision · atlas · claude · {}\n\nBeta uses SQLite", b1["session"].as_str().unwrap())), "{beta}");
            assert!(!l.md("gamma").contains("### 2"), "nobody wrote to gamma: {}", l.md("gamma"));
            // every call went through (the fakes log each MCP result)
            // (the file is written before the agent logs the tool's result: wait for the log line)
            let flog = wait!("nine tool results in the fakes' log", {
                let f = l.fake_log();
                (f.lines().filter(|x| x.contains("call mmux__projects__")).count() >= 9).then_some(f)
            });
            let calls: Vec<&str> = flog.lines().filter(|x| x.contains("call mmux__projects__")).collect();
            assert_eq!(calls.len(), 9, "{calls:#?}");
            assert!(calls.iter().all(|x| x.contains("isError=false")), "{calls:#?}");
            // the panel's page of alpha reads it back
            let p = l.ok("projects.get", json!({"id": "alpha"})).await;
            assert_eq!(p["journal"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["status", "haiku", "followup", "update"]);
            assert_eq!((p["working"].as_bool(), p["machines"].clone()), (Some(true), json!(["omarchy"])));

            // ---- two projects worked on, two agents, on the two enabled machines only
            let list = wait!("both agents reported", {
                let v = l.ok("projects.list", json!({})).await;
                let n: usize = v["projects"].as_array()?.iter().map(|p| p["agents"].as_array().map_or(0, Vec::len)).sum();
                (n == 2).then_some(v)
            });
            assert_eq!(list["working"], json!(["alpha", "beta"]), "{list}");
            let working: Vec<(&str, bool)> = list["projects"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p["working"].as_bool().unwrap())).collect();
            assert_eq!(working, [("alpha", true), ("beta", true), ("gamma", false)]);
            assert_eq!(l.ok("projects.summary", json!({})).await, json!("2 working · 3 projects · 2 machines · 2 agents"));
            for (n, want) in [("omarchy", vec!["alpha"]), ("atlas", vec!["beta"]), ("anvil", vec![]), ("mac", vec![])] {
                let got: Vec<String> = l.tagged(n).await.iter().map(|s| s["tags"][TAG].as_str().unwrap().to_owned()).collect();
                assert_eq!(got, want, "agents on {n}");
            }

            // ---- atlas moves to gamma: beta's agent stops, beta is not worked on, gamma is
            l.ok("projects.machine.set", json!({"node": "atlas", "project": "gamma"})).await;
            let b1id = b1["session"].as_str().unwrap().to_owned();
            wait!("beta's agent stopped", l.user("atlas", "agents.sessions.get", json!({"session": b1id})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
            let e = l.as_desk("atlas", "projects.desk.journal", json!({"project": "beta", "text": "late"})).await.unwrap_err();
            assert!(e.contains("atlas is on project gamma, not beta"), "{e}");
            let g1 = l.start_agent("atlas", &format!("Start gamma. {}", script(&[("project_journal", json!({"kind": "update", "text": "gamma kicked off on atlas"}))]))).await;
            wait!("gamma's journal", l.md("gamma").contains("gamma kicked off on atlas").then_some(()));
            let list = l.ok("projects.list", json!({})).await;
            assert_eq!(list["working"], json!(["alpha", "gamma"]), "{list}");
            assert!(!l.md("beta").contains("late"), "{}", l.md("beta"));
            assert_eq!(l.tagged("atlas").await.iter().map(|s| s["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>(), [g1["session"].as_str().unwrap()]);

            // ---- an agent started by hand on omarchy: adopted, journals through `mmux tool`
            let out = l.dir.parent().unwrap().join("hand.out");
            let mmux = l.mmux.display().to_string();
            // the agent starts: its SessionStart hook (what `mmux agents hooks install claude` puts in
            // settings.json) reports it and prints the project's start context for Claude
            let ctx = l.dir.parent().unwrap().join("hand.ctx");
            let start = r#"{"hook_event_name": "SessionStart", "session_id": "hand-1", "source": "startup", "cwd": "/tmp"}"#;
            let sh = format!(
                "printf '%s' '{start}' | '{mmux}' agents report --from claude > '{c}' 2>/dev/null; i=0; until '{mmux}' tool 2>/dev/null | grep -q project_journal; do sleep 0.2; i=$((i+1)); [ $i -gt 250 ] && break; done; \
                 '{mmux}' tool project_journal '{{\"kind\": \"note\", \"text\": \"started by hand, journaling from the shell\"}}' > '{o}' 2>&1; echo \"exit=$?\" >> '{o}'; \
                 '{mmux}' tool project_todo '{{\"add\": \"from the shell\"}}' >> '{o}' 2>&1; echo \"exit=$?\" >> '{o}'; exec cat",
                o = out.display(),
                c = ctx.display()
            );
            let mut c = l.f.client("omarchy").await.unwrap();
            let sid = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "hand".into(), worktree: None, cwd: None }).await.id;
            let pane = c.ok::<m::PaneSpawn>(&PaneSpawnParams { session: sid, kind: PaneKind::Command, argv: Some(vec!["/bin/sh".into(), "-c".into(), sh]), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false }).await;
            let hand = wait!("the hand-started agent journaled", {
                let o = std::fs::read_to_string(&out).unwrap_or_default();
                (o.matches("exit=").count() == 2).then_some(o)
            });
            let printed = std::fs::read_to_string(&ctx).unwrap_or_default();
            let v: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|e| panic!("the SessionStart hook printed no JSON ({e}): {printed:?}"));
            assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart", "{v}");
            let text = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default();
            assert!(text.contains(r#"this machine (omarchy) is working on the project "Alpha" (alpha)"#) && text.contains("mmux tool project_journal") && text.contains("[t2] ask Sam about retries"), "{text}");
            assert!(hand.starts_with("journaled (note) on alpha at ") && hand.contains("exit=0\nadded t3") && !hand.contains("exit=1"), "{hand}");
            let rec = wait!("the adopted session", l.tagged("omarchy").await.into_iter().find(|s| s["pane"] == pane.pane.id.to_string()));
            assert_eq!((rec["harness"].as_str(), rec["started_by"]["kind"].as_str(), rec["controller"]["app"].as_str(), rec["tags"][TAG].as_str()), (Some("claude"), Some("detected"), Some(APP), Some("alpha")), "{rec}");
            let alpha = l.md("alpha");
            assert!(alpha.contains(&format!(" · note · omarchy · claude · {}\n\nstarted by hand, journaling from the shell\n", rec["id"].as_str().unwrap())), "{alpha}");
            assert!(alpha.contains("- [ ] from the shell <!-- t3 · added by omarchy · claude · "), "{alpha}");

            // Codex on atlas: its SessionStart hook gets atlas's project (gamma); a report of any other event prints nothing
            let codex = l.dir.parent().unwrap().join("codex.ctx");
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
            assert_eq!(most, 2, "two projects were worked on at once, never more");

            // ---- disabling omarchy: alpha is not worked on; its agents are stopped / let go
            l.ok("projects.machine.set", json!({"node": "omarchy", "enabled": false})).await;
            let a1id = a1["session"].as_str().unwrap().to_owned();
            wait!("alpha's agent stopped", l.user("omarchy", "agents.sessions.get", json!({"session": a1id})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
            let hid = rec["id"].as_str().unwrap().to_owned();
            let let_go = wait!("the hand-started agent let go", {
                let r = l.user("omarchy", "agents.sessions.get", json!({"session": hid})).await.ok()?;
                r.get("controller").is_none_or(Value::is_null).then_some(r)
            });
            assert!(let_go.get("exited").is_none_or(Value::is_null), "a session you started is never stopped: {let_go}");
            let o = tokio::process::Command::new(&l.mmux).args(["tool", "--pane", &pane.pane.id.to_string()]).env("MMUXD_SOCKET", l.f.socket("omarchy")).output().await.unwrap();
            assert!(String::from_utf8_lossy(&o.stdout).contains("no app tools"), "mmux tool after let go: {:?} {} {}", o.status, String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            assert_eq!(l.ok("projects.list", json!({})).await["working"], json!(["gamma"]));
        })
    }))
    .await;
}
