//! f50 harness adapters (harness/apps/CONTRACTS.md §17.3, §17.4, §17.5): Claude Code and
//! Codex launched interactively in daemon panes, with per-session hooks / notify and MCP
//! injected by flags and temp files, steered by the adapters' key sequences. The real
//! CLIs never run: `fake-claude` / `fake-codex` (crates/mmux-fakefleet/src/bin) parse the
//! same flags, run the hooks, speak MCP and draw a permission prompt.
//!
//! ```text
//!  control socket (the user) ── agents.start{harness: claude|codex} ──► pane: fake-claude --mcp-config F --settings F
//!     hooks: sh -c '<mmuxd> agent-hook --harness claude --session as-… --event E' ──► agents.hook ──► events (hook)
//!     agents.send / approve / deny / interrupt ──► adapter keys ──► the fake's tty (FAKE_LOG says what it saw)
//!  temp HOME: ~/.claude, ~/.codex pre-filled; must be byte-identical after every session
//! ```
//!
//! nextest runs each test in its own process: the process env set here (`MMUX_*_BIN`,
//! `MMUX_HANDOFF_EXE`, `FAKE_*`) reaches the in-process daemon and its panes only.

mod common;

use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

use common::*;
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agent_session::AgentSession,
    error::ErrorCode,
    methods::{m, PaneAttachParams},
    RpcError,
};
use mmuxd::testclient::TestClient;
use serde_json::{json, Value as Json};

/// The fakes, built once per test process (`cargo build` of mmux-fakefleet into this target dir).
fn fakes() -> &'static (PathBuf, PathBuf) {
    static F: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    F.get_or_init(|| {
        let exe = std::env::current_exe().unwrap(); // <target>/<profile>/deps/agent_harness-…
        let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let target = profile_dir.parent().unwrap();
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        c.args(["build", "-q", "-p", "mmux-fakefleet", "--bin", "fake-claude", "--bin", "fake-codex", "--target-dir"]).arg(target).current_dir(env!("CARGO_MANIFEST_DIR"));
        match profile_dir.file_name().and_then(|n| n.to_str()) {
            Some("debug") => {}
            Some("release") => {
                c.arg("--release");
            }
            Some(p) => {
                c.args(["--profile", p]);
            }
            None => {}
        }
        let st = c.status().expect("cargo build of the fakes");
        assert!(st.success(), "cargo build -p mmux-fakefleet --bin fake-claude --bin fake-codex failed");
        (profile_dir.join("fake-claude"), profile_dir.join("fake-codex"))
    })
}

struct H {
    env: Env,
    c: TestClient,
    log: PathBuf,
    home: PathBuf,
    /// Every file under the temp HOME's harness dirs → contents, before any session ran.
    before: BTreeMap<PathBuf, Vec<u8>>,
}

fn snapshot(home: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(d: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.insert(p.clone(), b"<dir>".to_vec());
                walk(&p, out);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    let mut m = BTreeMap::new();
    for d in [".claude", ".codex", ".claude.json"] {
        let p = home.join(d);
        if p.is_dir() {
            walk(&p, &mut m);
        } else if p.exists() {
            m.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
    m
}

/// A daemon with the fakes as `claude` / `codex`, a temp HOME whose harness dirs hold the
/// user's own (pretend) config.
async fn setup(script: &str) -> H { setup_with(script, |_| {}).await }

async fn setup_with(script: &str, cfg: impl FnOnce(&mut mmuxd::Config)) -> H {
    let (claude, codex) = fakes().clone();
    let env = start_with(cfg).await;
    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".claude/settings.json"), br#"{"hooks": {}, "model": "the user's"}"#).unwrap();
    std::fs::write(home.join(".codex/config.toml"), b"model = \"the user's\"\n").unwrap();
    let log = env.dir.path().join("fake.log");
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_CODEX_BIN", &codex);
    std::env::set_var("MMUX_HANDOFF_EXE", env!("CARGO_BIN_EXE_mmuxd"));
    std::env::set_var("FAKE_LOG", &log);
    std::env::set_var("FAKE_SCRIPT", script);
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    std::env::remove_var("FAKE_VERSION");
    let before = snapshot(&home);
    assert_eq!(before.len(), 2, "{before:?}");
    let c = env.client().await;
    H { env, c, log, home, before }
}

impl H {
    fn untouched(&self) {
        assert_eq!(snapshot(&self.home), self.before, "the temp HOME's ~/.claude / ~/.codex changed");
    }

    fn log(&self) -> String { std::fs::read_to_string(&self.log).unwrap_or_default() }

    async fn wait_log(&self, what: &str) -> String {
        wait_for(&format!("fake log: {what}"), async || {
            let l = self.log();
            l.contains(what).then_some(l)
        })
        .await
    }

    fn session_dir(&self, id: &str) -> PathBuf { mmuxd::agents::harness::session_dir(&self.env.sock, &id.parse().unwrap()) }
}

async fn user(c: &mut TestClient, method: &str, params: Json) -> Result<Json, RpcError> { c.call_raw(method, json_to_mp(&params)).await.unwrap().map(|v| mp_to_json(&v)) }

async fn user_ok(c: &mut TestClient, method: &str, params: Json) -> Json { user(c, method, params).await.unwrap_or_else(|e| panic!("{method}: {e:?}")) }

async fn wait_for<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let end = tokio::time::Instant::now() + T;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn events(c: &mut TestClient, id: &str) -> Vec<Json> {
    let r = user_ok(c, "agents.events", json!({"session": id, "since_seq": 0})).await;
    r["events"].as_array().unwrap().clone()
}

fn label(e: &Json) -> String {
    match e["kind"].as_str().unwrap() {
        "state" => format!("state:{}", e["state"].as_str().unwrap()),
        "tool" => format!("tool:{}:{}", e["phase"].as_str().unwrap(), e["name"].as_str().unwrap()),
        "permission" => format!("permission:{}", e["tool"].as_str().unwrap()),
        "permission_resolved" => format!("resolved:{}:{}", e["decision"].as_str().unwrap(), e["by"].as_str().unwrap()),
        "message" => format!("message:{}", e["role"].as_str().unwrap()),
        k => k.to_owned(),
    }
}

/// Labels of the events from `source`.
fn from(evs: &[Json], source: &str) -> Vec<String> { evs.iter().filter(|e| e["source"] == source).map(label).collect() }

/// Wait until the hook-sourced labels start with `want`.
async fn wait_hook_events(c: &mut TestClient, id: &str, want: &[&str]) -> Vec<Json> {
    let end = tokio::time::Instant::now() + T;
    loop {
        let evs = events(c, id).await;
        let got = from(&evs, "hook");
        if got.len() >= want.len() && got[..want.len()] == *want {
            return evs;
        }
        if tokio::time::Instant::now() >= end {
            panic!("hook events: want prefix {want:?}, have {got:?}");
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn get(c: &mut TestClient, id: &str) -> AgentSession { serde_json::from_value(user_ok(c, "agents.sessions.get", json!({"session": id})).await).unwrap() }

async fn wait_exited(c: &mut TestClient, id: &str) {
    wait_for("exited", async || get(c, id).await.exited.map(|_| ())).await;
}

fn mode(p: &Path) -> u32 { std::fs::metadata(p).unwrap().permissions().mode() & 0o777 }

/// The `start` log line of the fake (the last one).
fn start_line(log: &str) -> String { log.lines().rfind(|l| l.starts_with("start ")).unwrap_or_default().to_owned() }

/// Claude: interactive launch with --settings / --mcp-config in the session dir (0700/0600,
/// gone after exit); hook events in order; approve / deny / interrupt / send reach the
/// fake; the injected MCP server is the bridge; the HOME's harness dirs are untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_hooks_keys_files_and_mcp() {
    let mut h = setup("tool:Read,perm:Bash,sleep:3000,msg:all done").await;
    let rec: AgentSession = serde_json::from_value(user_ok(&mut h.c, "agents.start", json!({"harness": "claude", "prompt": "fix the bug", "model": "sonnet"})).await).unwrap();
    let id = rec.id.to_string();
    assert_eq!(rec.harness, "claude");
    assert!(rec.argv_hint.starts_with("fake-claude --mcp-config --settings --model"), "{}", rec.argv_hint);

    // the per-session files: 0700 dir, 0600 files, hooks → mmuxd agent-hook, MCP → mmuxd mcp-bridge
    let dir = h.session_dir(&id);
    assert_eq!(mode(&dir), 0o700);
    let (sp, mp) = (dir.join("claude-settings.json"), dir.join("claude-mcp.json"));
    assert_eq!((mode(&sp), mode(&mp)), (0o600, 0o600));
    let settings: Json = serde_json::from_slice(&std::fs::read(&sp).unwrap()).unwrap();
    let mmuxd = env!("CARGO_BIN_EXE_mmuxd");
    for ev in ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Notification", "Stop", "SubagentStop", "SessionEnd"] {
        let cmd = settings["hooks"][ev][0]["hooks"][0]["command"].as_str().unwrap_or_else(|| panic!("hook {ev}: {settings}"));
        assert_eq!(cmd, format!("'{mmuxd}' 'agent-hook' '--harness' 'claude' '--session' '{id}' '--event' '{ev}' '--socket' '{}' || true", h.env.sock.display()));
    }
    let mcp: Json = serde_json::from_slice(&std::fs::read(&mp).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["mmux"], json!({"type": "stdio", "command": mmuxd, "args": ["mcp-bridge", "--session", id, "--socket", h.env.sock]}));

    // interactive: a tty, no print mode
    let log = h.wait_log("start fake-claude").await;
    let start = start_line(&log);
    assert!(start.contains("interactive=1 tty=1"), "the harness must run interactively: {start}");
    assert!(!start.contains(" -p") && !start.contains("--print"), "{start}");
    assert!(start.contains("model=sonnet"), "{start}");
    let hs = start.split(" session=").nth(1).unwrap().split(' ').next().unwrap().to_owned();

    // hook events in order, harness_session from SessionStart
    let evs = wait_hook_events(&mut h.c, &id, &["started", "state:idle", "prompt", "state:working", "tool:pre:Read", "tool:post:Read", "tool:pre:Bash", "permission:Bash", "state:blocked"]).await;
    let started = evs.iter().find(|e| e["source"] == "hook" && e["kind"] == "started").unwrap();
    assert_eq!(started["harness_session"], hs);
    assert_eq!(get(&mut h.c, &id).await.harness_session.as_deref(), Some(hs.as_str()));
    let perm = evs.iter().find(|e| e["kind"] == "permission").unwrap();
    assert_eq!(perm["detail"], "Remove the build dir", "the short description, never the command");
    assert!(!serde_json::to_string(&evs).unwrap().contains("rm -rf"), "no tool input in events");
    let log = h.wait_log("prompt len=").await;
    assert!(log.contains("prompt len=11 text=fix the bug"), "the start prompt arrived as one paste + Enter: {log}");
    assert_eq!(get(&mut h.c, &id).await.state.as_str(), "blocked");

    // the MCP server Claude starts is the bridge for this session (f54), and it answers
    h.wait_log(&format!("mcp mmux spawned {mmuxd} mcp-bridge --session {id} --socket {}", h.env.sock.display())).await;
    h.wait_log("mcp mmux tools=").await;

    // approve → the fake's prompt answers "1"; the turn runs on: post, sleep, Stop
    let pid = perm["id"].as_str().unwrap().to_owned();
    user_ok(&mut h.c, "agents.approve", json!({"session": id, "id": pid})).await;
    h.wait_log("approved Bash key=1").await;
    let evs = wait_hook_events(&mut h.c, &id, &["started", "state:idle", "prompt", "state:working", "tool:pre:Read", "tool:post:Read", "tool:pre:Bash", "permission:Bash", "state:blocked", "tool:post:Bash", "state:working", "message:assistant", "state:done"]).await;
    assert!(from(&evs, "daemon").contains(&"resolved:allow:human".to_owned()), "{:?}", from(&evs, "daemon"));
    h.wait_log("turn-done").await;

    // send → a second turn; deny → Esc in the prompt
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "try again"})).await;
    h.wait_log("prompt len=9 text=try again").await;
    wait_for("second permission prompt", async || (h.log().matches("permission Bash").count() >= 2).then_some(())).await;
    user_ok(&mut h.c, "agents.deny", json!({"session": id, "id": "any"})).await;
    h.wait_log("denied Bash").await;

    // a third turn: approve, then interrupt while it works
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "third"})).await;
    wait_for("third permission prompt", async || (h.log().matches("permission Bash").count() >= 3).then_some(())).await;
    user_ok(&mut h.c, "agents.approve", json!({"session": id, "id": "any"})).await;
    wait_for("working", async || (h.log().matches("working").count() >= 2).then_some(())).await;
    user_ok(&mut h.c, "agents.interrupt", json!({"session": id})).await;
    h.wait_log("interrupted").await;
    assert_eq!(h.log().matches("turn-done").count(), 1, "the interrupted turn never finished: {}", h.log());

    // a hook from another pane is refused
    let r = user(&mut h.c, "agents.hook", json!({"session": id, "pane": "p-0000000000", "harness": "claude", "event": "Stop"})).await;
    assert_eq!(r.unwrap_err().code, ErrorCode::PermissionDenied);

    // exit: SessionEnd ran, the files went with the agent, HOME untouched
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;
    let log = wait_for("the fake's exit line", async || {
        let l = h.log();
        l.lines().any(|x| x == "exit").then_some(l)
    })
    .await;
    assert!(log.contains("hook SessionEnd exit=0 stdout=0"), "{log}");
    assert!(log.lines().filter(|l| l.starts_with("hook ")).all(|l| l.contains("exit=0 stdout=0")), "hooks print nothing and exit 0: {log}");
    assert!(!dir.exists(), "session dir removed on exit");
    h.untouched();
}

/// Resume: the exited session's harness_session goes back to the harness (`--resume`); the
/// new session reports the same harness_session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_resume_same_harness_session() {
    let mut h = setup("msg:ok").await;
    let rec = user_ok(&mut h.c, "agents.start", json!({"harness": "claude"})).await;
    let id = rec["id"].as_str().unwrap().to_owned();
    let evs = wait_hook_events(&mut h.c, &id, &["started"]).await;
    let hs = evs.iter().find(|e| e["source"] == "hook").unwrap()["harness_session"].as_str().unwrap().to_owned();
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;

    let new: AgentSession = serde_json::from_value(user_ok(&mut h.c, "agents.resume", json!({"session": id})).await).unwrap();
    assert_ne!(new.id.to_string(), id);
    assert!(new.argv_hint.contains("--resume"), "{}", new.argv_hint);
    let line = wait_for("resumed fake", async || {
        let l = start_line(&h.log());
        l.contains("resume=").then_some(l).filter(|l| !l.contains("resume=-"))
    })
    .await;
    assert!(line.contains(&format!("resume={hs} session={hs}")), "{line}");
    let nid = new.id.to_string();
    wait_hook_events(&mut h.c, &nid, &["state:idle"]).await; // SessionStart(resume): same id → no new `started`
    assert_eq!(get(&mut h.c, &nid).await.harness_session.as_deref(), Some(hs.as_str()));
    user_ok(&mut h.c, "agents.send", json!({"session": nid, "text": "/exit"})).await;
    wait_exited(&mut h.c, &nid).await;
    h.untouched();
}

/// A human keystroke during a permission prompt: human_input + mode human; the prompt
/// ignores it and waits; the user's approve is resolved `by: human`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn human_keystroke_during_permission_prompt() {
    let mut h = setup("perm:Bash,msg:ok").await;
    let rec = user_ok(&mut h.c, "agents.start", json!({"harness": "claude", "prompt": "go"})).await;
    let (id, pane) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());
    h.wait_log("permission Bash").await;
    wait_hook_events(&mut h.c, &id, &["started", "state:idle", "prompt", "state:working", "tool:pre:Bash", "permission:Bash", "state:blocked"]).await;

    let mut human = h.env.client().await;
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
    human.credit(att.channel, human.window).await.unwrap();
    human.input(att.channel, b"x").await.unwrap();
    h.wait_log("key 120").await;
    let evs = wait_for("human_input", async || {
        let e = events(&mut h.c, &id).await;
        e.iter().any(|e| e["kind"] == "human_input").then_some(e)
    })
    .await;
    let k = from(&evs, "daemon");
    assert!(k.contains(&"human_input".to_owned()) && k.contains(&"mode".to_owned()), "{k:?}");
    assert_eq!(get(&mut h.c, &id).await.mode.as_str(), "human");
    assert!(!h.log().contains("approved") && !h.log().contains("denied"), "the prompt still waits");

    user_ok(&mut h.c, "agents.approve", json!({"session": id, "id": "x"})).await;
    h.wait_log("approved Bash key=1").await;
    let evs = events(&mut h.c, &id).await;
    assert!(from(&evs, "daemon").contains(&"resolved:allow:human".to_owned()));
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;
    h.untouched();
}

/// Codex: interactive TUI with notify + MCP as `-c` overrides (no files), approve `y`,
/// deny Esc, notify → hook events (started with the thread id, message, done), resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_notify_keys_mcp_and_resume() {
    let mut h = setup("perm:shell,msg:done").await;
    let rec: AgentSession = serde_json::from_value(user_ok(&mut h.c, "agents.start", json!({"harness": "codex", "prompt": "hello codex"})).await).unwrap();
    let id = rec.id.to_string();
    assert_eq!(rec.argv_hint, "fake-codex -c -c -c");
    let log = h.wait_log("start fake-codex").await;
    let start = start_line(&log);
    assert!(start.contains("interactive=1 tty=1"), "{start}");
    let ts = start.split(" session=").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    let mmuxd = env!("CARGO_BIN_EXE_mmuxd");
    h.wait_log(&format!("mcp mmux spawned {mmuxd} mcp-bridge --session {id} --socket {}", h.env.sock.display())).await;
    h.wait_log("mcp mmux tools=").await;
    let dir = h.session_dir(&id);
    let files: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".json") || n.ends_with(".toml")).collect();
    assert!(files.is_empty(), "codex needs no config files: {files:?}");

    h.wait_log("permission shell").await;
    user_ok(&mut h.c, "agents.approve", json!({"session": id, "id": "any"})).await;
    h.wait_log("approved shell key=y").await;
    h.wait_log("notify exit=0 stdout=0").await;
    let evs = wait_hook_events(&mut h.c, &id, &["started", "message:assistant", "state:done"]).await;
    let started = evs.iter().find(|e| e["source"] == "hook").unwrap();
    assert_eq!(started["harness_session"], ts);
    assert_eq!(get(&mut h.c, &id).await.harness_session.as_deref(), Some(ts.as_str()));

    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "again"})).await;
    wait_for("second prompt", async || (h.log().matches("permission shell").count() >= 2).then_some(())).await;
    user_ok(&mut h.c, "agents.deny", json!({"session": id, "id": "any"})).await;
    h.wait_log("denied shell").await;
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;
    assert!(!dir.exists());

    let new: AgentSession = serde_json::from_value(user_ok(&mut h.c, "agents.resume", json!({"session": id})).await).unwrap();
    let line = wait_for("resumed codex", async || {
        let l = start_line(&h.log());
        (!l.contains("resume=-")).then_some(l)
    })
    .await;
    assert!(line.contains(&format!("resume={ts} session={ts}")), "{line}");
    assert_eq!(new.harness_session.as_deref(), Some(ts.as_str()));
    let nid = new.id.to_string();
    user_ok(&mut h.c, "agents.send", json!({"session": nid, "text": "/exit"})).await;
    wait_exited(&mut h.c, &nid).await;
    h.untouched();
}

/// The fakes speak MCP: `fake-claude` lists and calls a tool on a configured stdio server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fake_speaks_mcp_to_its_configured_server() {
    let mut h = setup("msg:ok").await;
    let (claude, _) = fakes().clone();
    let cfg = h.env.dir.path().join("echo-mcp.json");
    std::fs::write(&cfg, serde_json::to_vec(&json!({"mcpServers": {"echo": {"command": claude, "args": ["--mcp-echo-server"]}}})).unwrap()).unwrap();
    std::env::set_var("FAKE_MCP_CALL", r#"echo:{"x":1}"#);
    let argv = json!([claude, "--mcp-config", cfg]);
    let rec = user_ok(&mut h.c, "agents.start", json!({"harness": "generic", "args": argv, "env": {"FAKE_MCP_CALL": r#"echo:{"x":1}"#}})).await;
    let id = rec["id"].as_str().unwrap().to_owned();
    h.wait_log("mcp echo tools=echo").await;
    h.wait_log(r#"mcp echo call echo isError=false text={"x":1}"#).await;
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;
}

/// Non-interactive modes and the flags mmux injects are refused; an old or missing CLI is
/// refused with a clear reason; nothing is spawned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_args_versions_and_missing_clis() {
    let mut h = setup("msg:ok").await;
    for (harness, args, why) in [
        ("claude", json!(["-p"]), "-p"),
        ("claude", json!(["--print"]), "--print"),
        ("claude", json!(["--settings", "/tmp/x.json"]), "--settings"),
        ("codex", json!(["exec", "do it"]), "exec"),
        ("codex", json!(["-c", "notify=[\"x\"]"]), "notify"),
    ] {
        let e = user(&mut h.c, "agents.start", json!({"harness": harness, "args": args})).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams, "{harness} {args}: {e:?}");
        assert!(e.message.contains(why), "{e:?}");
    }
    let old = h.env.dir.path().join("old-claude");
    std::fs::write(&old, "#!/bin/sh\necho '1.0.3 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("MMUX_CLAUDE_BIN", &old);
    let e = user(&mut h.c, "agents.start", json!({"harness": "claude"})).await.unwrap_err();
    assert!(e.message.contains("Claude Code 1.0.3 is not supported") && e.message.contains("2.0.0"), "{e:?}");
    std::env::set_var("MMUX_CODEX_BIN", h.env.dir.path().join("no-such-codex"));
    let e = user(&mut h.c, "agents.start", json!({"harness": "codex"})).await.unwrap_err();
    assert!(e.message.contains("not an executable"), "{e:?}");
    assert!(user_ok(&mut h.c, "agents.sessions.list", json!({})).await.as_array().unwrap().is_empty(), "nothing was spawned");
    assert!(!h.log.exists(), "no fake ran");
    h.untouched();
}

/// A long HOME / runtime dir: the daemon socket fits (≤ 100 bytes) but `<dir>/agents/<id>/mcp.sock`
/// would not; the session dir moves to a short hashed dir and both the hooks (daemon socket) and
/// the MCP bridge (session socket) work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_runtime_dir_hooks_and_mcp_work() {
    let mut long_sock = PathBuf::new();
    let mut h = setup_with("msg:ok", |c| {
        let base = c.socket.parent().unwrap().parent().unwrap().to_path_buf();
        let room = 100 - base.as_os_str().len() - "/mmuxd.sock".len() - 1;
        c.socket = base.join("r".repeat(room)).join("mmuxd.sock");
        long_sock = c.socket.clone();
    })
    .await;
    assert!(long_sock.as_os_str().len() <= 100 && long_sock.parent().unwrap().join("agents/as-01M9B05KFMDTWRZ0H79NHQGEW8/mcp.sock").as_os_str().len() > 104, "{}", long_sock.display());
    let rec = user_ok(&mut h.c, "agents.start", json!({"harness": "claude", "prompt": "hi"})).await;
    let id = rec["id"].as_str().unwrap().to_owned();
    let dir = h.session_dir(&id);
    assert!(!dir.starts_with(long_sock.parent().unwrap()), "moved to a short dir: {}", dir.display());
    assert!(dir.join("mcp.sock").as_os_str().len() <= 100);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("claude-settings.json")), 0o600);
    wait_hook_events(&mut h.c, &id, &["started", "state:idle", "prompt", "state:working", "message:assistant", "state:done"]).await;
    h.wait_log("mcp mmux tools=").await;
    user_ok(&mut h.c, "agents.send", json!({"session": id, "text": "/exit"})).await;
    wait_exited(&mut h.c, &id).await;
    assert!(!dir.exists(), "session dir removed on exit");
    let _ = std::fs::remove_dir(dir.parent().unwrap());
    h.untouched();
}
