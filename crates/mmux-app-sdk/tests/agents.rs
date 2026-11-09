//! f51: the SDK's agent sessions API (CONTRACTS §17, §18).
//!
//! Part A, against the fake app socket (tests/common): tools are served before anything starts
//! and dispatched by session, a role without `serve = ["agent.tool.*"]` fails clearly, tools come
//! back after a daemon restart without app code, events resume from the last seq (no gap, no
//! dup), `human_has_control` is typed and retried after release, tag filters.
//!
//! Part B, on the fake fleet (in-process daemons, Mac relay) with `fake-claude` as `claude`: a
//! Claude session started with an in-app tool → events → approve → the tool call handled here →
//! wait_done; attach to a detected session; list / watch by tag; human takeover + release; a
//! dropped event stream replayed without gaps or dups; a remote start from another node whose
//! tool call comes back to this node; the TS suite's live half (`node --test`) on the same fleet.
//!
//! ```text
//!  mac ══ Mac relay ══ omarchy (agt/host, agt/plain)   atlas (agt/host, agt/caller)
//!  test = the SDK on an instance's app socket; services are `/bin/sleep` (never connect)
//!  panes: fake-claude (MMUX_CLAUDE_BIN), hooks + MCP bridge = mmuxd (MMUX_HANDOFF_EXE)
//! ```
//!
//! Never a real claude / codex: the fakes run, with temp HOME / CLAUDE_CONFIG_DIR per node.
//! cargo nextest run -p mmux-app-sdk --test agents

mod common;

use std::{
    collections::BTreeSet,
    io::Write,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use common::{Fake, Reply};
use mmux_app_sdk::{AgentError, AgentEvent, App, ErrorCode, EventKind, SessionFilter, StartOpts, Tool, YieldPolicy};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);

fn record(id: &str, extra: Value) -> Value {
    let mut r = json!({"id": id, "node": "atlas", "pane": "01J00000000000000000000000", "address": "t1", "harness": "claude", "cwd": "/w", "argv_hint": "claude", "started_by": {"kind": "app", "app": "demo", "role": "worker"}, "controller": {"app": "demo", "role": "worker", "node": "atlas"}, "mode": "auto", "state": "idle", "tags": {}, "created_ms": 1, "updated_ms": 1, "seq": 0});
    if let (Some(m), Some(e)) = (r.as_object_mut(), extra.as_object()) {
        m.extend(e.clone());
    }
    r
}

const SID: &str = "as-01J0000000000000000000000S";

fn ev(seq: u64, kind: Value) -> String {
    let mut e = json!({"session": SID, "seq": seq, "at": seq, "source": "daemon"});
    e.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
    format!("{e}\n")
}

/// A stream socket server: connection n gets `script(n, since_seq of the latest open)` lines,
/// then EOF (or is held open when the script says so).
struct StreamServer {
    _dir: tempfile::TempDir,
    path: PathBuf,
    since: Arc<Mutex<Vec<u64>>>,
}

fn stream_server(script: impl Fn(usize, u64) -> (Vec<String>, bool) + Send + 'static) -> StreamServer {
    let dir = tempfile::Builder::new().prefix("mas").tempdir_in("/tmp").unwrap();
    let path = dir.path().join("ev.sock");
    let l = UnixListener::bind(&path).unwrap();
    let since: Arc<Mutex<Vec<u64>>> = Arc::default();
    let s2 = since.clone();
    thread::spawn(move || {
        for (n, c) in l.incoming().enumerate() {
            let Ok(mut c) = c else { return };
            let since = s2.lock().unwrap().last().copied().unwrap_or(0);
            let (lines, hold) = script(n, since);
            for l in lines {
                let _ = c.write_all(l.as_bytes());
            }
            if hold {
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(30));
                    drop(c);
                });
            }
        }
    });
    StreamServer { _dir: dir, path, since }
}

// ============================================================ part A: the fake app socket

/// start with tools: `bus.serve(["agent.tool.*"])` first, then `agents.start` with the decls; a
/// call for that session runs its handler here; an Err → error reply; past the timeout → timeout.
#[test]
fn tools_are_served_first_and_dispatched_by_session() {
    let fake = Fake::start(|c| match c.method.as_str() {
        "agents.start" => Reply::Ok(record(SID, json!({}))),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let s2 = seen.clone();
    let note = Tool::new("note", "write a note", move |args, call| {
        s2.lock().unwrap().push((call.session.clone(), args.clone()));
        Ok(json!({"saved": args["text"]}))
    })
    .input(json!({"type": "object", "properties": {"text": {"type": "string"}}}))
    .timeout(Duration::from_secs(5));
    let boom = Tool::new("boom", "fails", |_, _| Err(mmux_app_sdk::AppError::new(ErrorCode::NotFound, "no such bead")));
    let slow = Tool::new("slow", "too slow", |_, _| {
        thread::sleep(Duration::from_secs(3));
        Ok(json!(1))
    })
    .timeout(Duration::from_millis(300));
    let s = app.agents().start(StartOpts::new("claude").prompt("fix it").tag("bead", "7").tool(note).tool(boom).tool(slow)).unwrap();
    assert_eq!(s.id(), SID);
    let calls = fake.calls();
    let serve = calls.iter().position(|c| c.method == "bus.serve").expect("bus.serve");
    let start = calls.iter().position(|c| c.method == "agents.start").expect("agents.start");
    assert!(serve < start, "served before the start: {calls:?}");
    assert_eq!(calls[serve].params["patterns"], json!(["agent.tool.*"]));
    let p = &calls[start].params;
    assert_eq!((p["harness"].as_str(), p["prompt"].as_str(), &p["tags"]), (Some("claude"), Some("fix it"), &json!({"bead": "7"})));
    assert_eq!(p["tools"][0], json!({"name": "note", "description": "write a note", "input_schema": {"type": "object", "properties": {"text": {"type": "string"}}}, "timeout_ms": 5000}));
    assert_eq!(p["tools"].as_array().unwrap().len(), 3);

    fake.push_request("r1", "agent.tool.note", json!({"session": SID, "args": {"text": "hi"}}));
    assert_eq!(fake.response("r1")["ok"], json!({"saved": "hi"}));
    assert_eq!(seen.lock().unwrap().clone(), vec![(SID.to_owned(), json!({"text": "hi"}))]);
    fake.push_request("r2", "agent.tool.boom", json!({"session": SID, "args": {}}));
    assert_eq!(fake.response("r2")["err"]["code"], "not_found");
    let t0 = Instant::now();
    fake.push_request("r3", "agent.tool.slow", json!({"session": SID, "args": {}}));
    let r = fake.response("r3");
    assert_eq!(r["err"]["code"], "timeout", "{r}");
    assert!(t0.elapsed() < Duration::from_secs(2), "the per-tool timeout answers: {:?}", t0.elapsed());
    fake.push_request("r4", "agent.tool.nope", json!({"session": SID, "args": {}}));
    assert_eq!(fake.response("r4")["err"]["code"], "not_found");
}

/// A role without `serve = ["agent.tool.*"]`: start with tools fails InvalidParams
/// `serve_missing` with a message naming the fix, and nothing starts.
#[test]
fn serve_missing_fails_before_anything_starts() {
    let fake = Fake::start(|c| match c.method.as_str() {
        "bus.serve" => Reply::err("invalid_params", None),
        "agents.start" => Reply::Ok(record(SID, json!({}))),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let e = app.agents().start(StartOpts::new("claude").tool(Tool::new("x", "", |_, _| Ok(json!(null))))).unwrap_err();
    assert_eq!(e.code(), ErrorCode::InvalidParams, "{e}");
    assert!(e.has_reason("serve_missing"), "{e:?}");
    assert!(e.to_string().contains("serve = [\"agent.tool.*\"]"), "{e}");
    assert!(fake.calls_of("agents.start").is_empty(), "nothing started");
    // without tools nothing is served and the start goes through
    app.agents().start(StartOpts::new("claude")).unwrap();
}

/// A daemon restart (the app socket closes and comes back): bus.serve and agents.tools.add go out
/// again for every session with tools, on the new connection, without app code.
#[test]
fn tools_come_back_after_a_daemon_restart() {
    let fake = Fake::start(|c| match c.method.as_str() {
        "agents.start" => Reply::Ok(record(SID, json!({}))),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let s = app.agents().start(StartOpts::new("claude").tool(Tool::new("note", "n", |a, _| Ok(a)))).unwrap();
    s.tools_add(vec![Tool::new("more", "m", |_, _| Ok(json!("more")))]).unwrap();
    let first = fake.calls_of("app.hello")[0].conn;
    fake.restart();
    let calls = fake.wait("tools re-added on the new connection", |c| c.iter().any(|c| c.method == "agents.tools.add" && c.conn != first));
    let again: Vec<_> = calls.iter().filter(|c| c.conn != first).collect();
    assert!(again.iter().any(|c| c.method == "bus.serve" && c.params["patterns"] == json!(["agent.tool.*"])), "{again:?}");
    let add = again.iter().find(|c| c.method == "agents.tools.add").unwrap();
    assert_eq!(add.params["session"], SID);
    let names: BTreeSet<&str> = add.params["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, BTreeSet::from(["more", "note"]));
    // and a call on the new connection is handled
    fake.push_request("r1", "agent.tool.more", json!({"session": SID, "args": {}}));
    assert_eq!(fake.response("r1")["ok"], "more");
    // a session that is gone is forgotten (not re-added forever)
    fake.set_handler(|c| match c.method.as_str() {
        "agents.tools.add" => Reply::err("not_found", Some("exited")),
        _ => Reply::Default,
    });
    fake.restart();
    let n = |f: &Fake| f.calls_of("agents.tools.add").len();
    // tools.add: 1 = tools_add, 2 = after the first restart, 3 = this one (refused)
    fake.wait("re-add tried", |c| c.iter().filter(|c| c.method == "agents.tools.add").count() >= 3);
    thread::sleep(Duration::from_millis(200));
    let before = n(&fake);
    fake.set_handler(|_| Reply::Default);
    fake.restart();
    fake.wait("reconnected", |c| c.iter().filter(|c| c.method == "app.hello").count() >= 4);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(n(&fake), before, "an exited session's tools are not re-added");
    drop(s);
}

/// events(): the stream drops after seq 3 (EOF, as a daemon restart) and once more with a
/// `lagged` line; each reopen asks since_seq = the last seq seen, so 1..=7 arrive once, in order.
#[test]
fn events_resume_from_the_last_seq_without_gaps_or_dups() {
    let srv = stream_server(|n, since| {
        let all: Vec<String> = (1..=6).map(|s| ev(s, json!({"kind": "state", "state": "working"}))).chain([ev(7, json!({"kind": "exited", "code": 0}))]).collect();
        let from = |s: u64| all.iter().skip(s as usize).cloned();
        match n {
            0 => (from(since).take(3).collect(), false), // EOF after 3
            1 => (from(since).take(2).chain([format!("{}\n", json!({"error": "lagged"}))]).collect(), true),
            _ => (from(since).collect(), true),
        }
    });
    let (path, since) = (srv.path.to_string_lossy().into_owned(), srv.since.clone());
    let fake = Fake::start(move |c| match c.method.as_str() {
        "agents.events" => {
            since.lock().unwrap().push(c.params["since_seq"].as_u64().unwrap());
            Reply::Ok(json!({"stream": "s", "path": path, "node": "atlas"}))
        }
        "agents.sessions.get" => Reply::Ok(record(SID, json!({"seq": 7}))),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let mut evs = app.agents().session(SID).events(0);
    let got: Vec<u64> = evs.by_ref().map(|e| e.unwrap().seq).collect();
    assert_eq!(got, (1..=7).collect::<Vec<_>>(), "no gap, no dup");
    assert_eq!(*srv.since.lock().unwrap(), vec![0, 3, 5], "each reopen resumes from the last seq");
    assert_eq!((evs.reconnects(), evs.gaps(), evs.last_seq()), (2, 0, 7));
}

/// `busy human_has_control` → AgentError::HumanHasControl; retry_after_release waits for mode
/// auto (from the events) and sends again.
#[test]
fn human_takeover_is_typed_and_retried_after_release() {
    let srv = stream_server(|_, _| (vec![ev(5, json!({"kind": "human_input"})), ev(6, json!({"kind": "mode", "mode": "auto"}))], true));
    let path = srv.path.to_string_lossy().into_owned();
    let sends = Arc::new(AtomicUsize::new(0));
    let n = sends.clone();
    let fake = Fake::start(move |c| match c.method.as_str() {
        "agents.send" if n.fetch_add(1, Ordering::SeqCst) == 0 => Reply::err("busy", Some("human_has_control")),
        "agents.sessions.get" => Reply::Ok(record(SID, json!({"mode": "human", "seq": 4}))),
        "agents.events" => Reply::Ok(json!({"path": path})),
        _ => Reply::Default,
    });
    let app = App::connect(fake.path()).unwrap();
    let s = app.agents().session(SID);
    let e = s.send("go on").unwrap_err();
    let AgentError::HumanHasControl(t) = &e else { panic!("not typed: {e:?}") };
    assert_eq!((t.error.code, t.error.reason.as_deref()), (ErrorCode::Busy, Some("human_has_control")));
    let into: mmux_app_sdk::AppError = e.clone().into();
    assert_eq!(into.code, ErrorCode::Busy, "? into AppError keeps the wire error");
    t.retry_after_release(Some(T)).unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 2);
    let ev_call = &fake.calls_of("agents.events")[0];
    assert_eq!(ev_call.params["since_seq"], 4, "waits from the record's seq");
    let sent: Vec<Value> = fake.calls_of("agents.send").into_iter().map(|c| c.params).collect();
    assert_eq!(sent[1], json!({"session": SID, "text": "go on"}), "the same call again");
}

/// Filters: own tag keys get `<app>/`, keys with `/` and raw tags pass as given.
#[test]
fn filters_namespace_own_tags() {
    let f = SessionFilter::tag("bead", "7").and_tag("other/k", "*");
    let mut f = f;
    f.raw_tags.insert("team".into(), "blue".into());
    f.state = Some("idle".into());
    f.harness = Some("claude".into());
    assert_eq!(f.to_wire("beads-fleet"), json!({"tags": {"beads-fleet/bead": "7", "other/k": "*", "team": "blue"}, "state": "idle", "harness": "claude"}));
    assert_eq!(SessionFilter::default().to_wire("a"), json!({}));
    // events decode, unknown kinds too
    let e: AgentEvent = serde_json::from_str(r#"{"session":"as-x","seq":3,"at":1,"source":"hook","kind":"permission","id":"p1","tool":"Bash","detail":"rm"}"#).unwrap();
    assert_eq!(e.kind, EventKind::Permission { id: "p1".into(), tool: "Bash".into(), detail: "rm".into() });
    let e: AgentEvent = serde_json::from_str(r#"{"session":"as-x","seq":4,"kind":"from_the_future","x":1}"#).unwrap();
    assert_eq!(e.kind, EventKind::Unknown);
}

// ============================================================ part B: the fake fleet

const APP: &str = "agt";
const GRANTS: &str = r#"["agents.read", "agents.spawn", "agents.control", "agents.approve", "agents.tag", "agents.tools", "pane.spawn", "pane.read", "pane.write"]"#;

fn app_toml() -> String {
    format!(
        r#"name = "agt"
version = "0.1.0"

[roles.host]
place = {{ every = true, where = ["label:host"] }}
service = {{ exec = ["/bin/sleep", "3600"] }}
serve = ["agent.tool.*"]
grants = {GRANTS}

[roles.caller]
place = {{ count = 1, where = ["node:atlas"] }}
service = {{ exec = ["/bin/sleep", "3600"] }}
serve = ["agent.tool.*"]

[roles.plain]
place = {{ count = 1, where = ["node:omarchy"] }}
service = {{ exec = ["/bin/sleep", "3600"] }}
grants = ["agents.spawn", "agents.tools"]
"#
    )
}

/// fake-claude and mmuxd, built once per test process into this target dir.
fn bins() -> &'static (PathBuf, PathBuf) {
    static B: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    B.get_or_init(|| {
        let exe = std::env::current_exe().unwrap(); // <target>/<profile>/deps/agents-…
        let profile = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let target = profile.parent().unwrap();
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        c.args(["build", "-q", "-p", "mmux-fakefleet", "--bin", "fake-claude", "-p", "mmuxd", "--bin", "mmuxd", "--target-dir"]).arg(target).current_dir(env!("CARGO_MANIFEST_DIR"));
        match profile.file_name().and_then(|n| n.to_str()) {
            Some("debug") | None => {}
            Some("release") => {
                c.arg("--release");
            }
            Some(p) => {
                c.args(["--profile", p]);
            }
        }
        assert!(c.status().expect("cargo build of the fakes").success(), "cargo build -p mmux-fakefleet --bin fake-claude -p mmuxd --bin mmuxd failed");
        let (claude, mmuxd) = (profile.join("fake-claude"), profile.join("mmuxd"));
        // the first exec of a fresh binary can be slow (macOS checks it): warm the fake up so the
        // daemon's `claude --version` probe answers within its limit
        let _ = Command::new(&claude).arg("--version").env("FAKE_LOG", "/dev/null").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        (claude, mmuxd)
    })
}

fn pgrep(pat: &str) -> String {
    let out = Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Live {
    fleet: Arc<mmux_fakefleet::FakeFleet>,
    log: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Live {
    fn sock(&self, node: &str, role: &str) -> PathBuf { self.fleet.daemon(node).apps.socket_path(APP, role) }

    fn log(&self) -> String { std::fs::read_to_string(&self.log).unwrap_or_default() }

    /// A user's control-socket call on `node`.
    async fn user(&self, node: &str, method: &str, params: Value) -> Value {
        let mut c = self.fleet.client(node).await.unwrap();
        let r = c.call_raw(method, mmux_proto::value::to_value(&params).unwrap()).await.unwrap().unwrap_or_else(|e| panic!("{method}: {e:?}"));
        mmux_proto::value::from_value(&r).unwrap()
    }

    /// A human client types `text` into `pane` on `node`.
    async fn human_types(&self, node: &str, pane: &str, text: &[u8]) {
        use mmux_proto::methods::{m, PaneAttachParams};
        let mut human = self.fleet.client(node).await.unwrap();
        let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
        human.credit(att.channel, human.window).await.unwrap();
        human.input(att.channel, text).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

type Body = Box<dyn FnOnce(Arc<Live>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// Start the fleet with `agt` installed and the fakes as the harnesses, run `body` (a panic is
/// caught), stop everything and prove no fake-claude, bridge or service is left.
async fn with_fleet(script: &str, mcp_call: &str, body: Body) {
    // f43: the fakes read process-wide env (FAKE_SCRIPT / FAKE_MCP_CALL): under `cargo test` (harness/apps/check
    // step 3, one process, tests on threads) two fleets at once would swap scripts, so they take turns
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(()); // f43
    let _one = ONE.lock().await; // f43
    let (claude, mmuxd) = bins().clone();
    let tmp = tempfile::Builder::new().prefix("mat").tempdir_in("/tmp").unwrap();
    let log = tmp.path().join("fake.log");
    // nextest: one process per test, so the env reaches this test's in-process daemons and panes only
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_HANDOFF_EXE", &mmuxd);
    std::env::set_var("FAKE_LOG", &log);
    std::env::set_var("FAKE_SCRIPT", script);
    std::env::set_var("FAKE_MCP_CALL", mcp_call);
    std::env::set_var("MMUX_AGENTS_TTY", "0");
    let src = tempfile::Builder::new().prefix("mas").tempdir_in("/tmp").unwrap();
    std::fs::write(src.path().join("app.toml"), app_toml()).unwrap();
    let dir = mmux_fakefleet::stage(src.path(), &[]).unwrap();
    let spec = mmux_fakefleet::FleetSpec { machines: vec![mmux_fakefleet::MachineSpec::labels("omarchy", &["host"]), mmux_fakefleet::MachineSpec::labels("atlas", &["host"])], network: None, mac: true };
    let fleet = Arc::new(mmux_fakefleet::FakeFleet::start(spec).await.expect("fleet start"));
    let root = fleet.root_dir();
    let live = Arc::new(Live { fleet: fleet.clone(), log, _tmp: tmp });
    let task = tokio::spawn({
        let live = live.clone();
        let dir = dir.path().to_owned();
        async move {
            live.fleet.install(&dir).await.expect("install");
            live.fleet.wait_running(APP, Duration::from_secs(45)).await.expect("running");
            body(live).await;
        }
    });
    let r = task.await;
    let mut pids = BTreeSet::new();
    for n in fleet.nodes() {
        for i in fleet.status(&n, None).await.unwrap_or_default() {
            pids.extend(i.pid);
        }
    }
    fleet.shutdown().await;
    drop(live);
    drop(fleet);
    let left = || (pids.iter().copied().filter(|p| Command::new("/bin/kill").args(["-0", &p.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())).collect::<Vec<_>>(), pgrep(&root.to_string_lossy()));
    let end = Instant::now() + Duration::from_secs(10);
    while (!left().0.is_empty() || !left().1.is_empty()) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Err(e) = r {
        eprintln!("test body failed; left after shutdown: {:?}", left());
        std::panic::resume_unwind(e.into_panic());
    }
    assert_eq!(left(), (vec![], String::new()), "left running after shutdown");
}

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

fn kinds(evs: &[AgentEvent]) -> Vec<String> { evs.iter().map(|e| e.kind.name().to_owned()).collect() }

/// One Claude session on omarchy from agt/host there: start with a tool and a tag → events in
/// order → approve the Bash permission → the agent's MCP call handled by this process → wait_done;
/// list / watch by tag; a dropped event stream replayed; attach to a detected session; human
/// takeover → HumanHasControl → release → retry; serve_missing on a real daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_claude_session_end_to_end() {
    with_fleet(
        "perm:Bash,msg:all done",
        r#"mmux__agt__note:{"text":"from the agent"}"#,
        Box::new(|live| {
            Box::pin(async move {
                let sock = live.sock("omarchy", "host");
                let app = blocking(move || App::connect(&sock).expect("sdk connect")).await;
                assert_eq!((app.node(), app.role()), ("omarchy", "host"));
                let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();

                // ---- start → events → approve → tool → done
                let (a, c2) = (app.clone(), calls.clone());
                let (s, evs, done) = blocking(move || {
                    let note = Tool::new("note", "save a note for the app", move |args, call| {
                        c2.lock().unwrap().push((call.session.clone(), args.clone()));
                        Ok(json!(format!("noted {} bytes", args["text"].as_str().unwrap_or("").len())))
                    })
                    .input(json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}));
                    let s = a.agents().start(StartOpts::new("claude").prompt("clean the build dir").cwd("/tmp").tag("bead", "b-7").tool(note)).expect("agents.start");
                    let rec = s.record();
                    assert_eq!((rec.harness.as_str(), rec.started_by.kind.as_str(), rec.node.as_str()), ("claude", "app", "omarchy"), "{rec:?}");
                    assert_eq!(rec.controller.as_ref().map(|c| (c.app.as_str(), c.role.as_str(), c.node.as_str())), Some(("agt", "host", "omarchy")));
                    assert_eq!(s.own_tags().get("bead").map(String::as_str), Some("b-7"));
                    let mut evs = Vec::new();
                    let mut stream = s.events(0);
                    let end = Instant::now() + T;
                    let mut approved = false;
                    let mut tool_post = false;
                    while !(approved && tool_post && evs.iter().any(|e: &AgentEvent| matches!(&e.kind, EventKind::State { state, .. } if state == "done"))) {
                        let e = stream.next_until(Some(end)).expect("stream open").expect("events in time");
                        if let EventKind::Permission { id, tool, .. } = &e.kind {
                            assert_eq!(tool, "Bash");
                            s.approve(id).expect("approve");
                            approved = true;
                        }
                        if matches!(&e.kind, EventKind::Tool { name, phase, ok: Some(true), .. } if name == "mmux__agt__note" && phase == "post") {
                            tool_post = true;
                        }
                        evs.push(e);
                    }
                    let done = s.wait_done(Some(T)).expect("wait_done");
                    (s, evs, done)
                })
                .await;
                let seqs: Vec<u64> = evs.iter().map(|e| e.seq).collect();
                assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>(), "in order, from 1, no gaps: {:?}", kinds(&evs));
                let k = kinds(&evs);
                assert_eq!(k[0], "started", "{k:?}");
                for want in ["prompt", "permission", "permission_resolved", "tool", "state"] {
                    assert!(k.iter().any(|x| x == want), "{want} in {k:?}");
                }
                let resolved = evs.iter().find_map(|e| match &e.kind {
                    EventKind::PermissionResolved { decision, by, .. } => Some((decision.clone(), by.clone())),
                    _ => None,
                });
                assert_eq!(resolved, Some(("allow".into(), "app".into())));
                assert_eq!(calls.lock().unwrap().clone(), vec![(s.id(), json!({"text": "from the agent"}))], "the agent's tool call ran here, once");
                assert_eq!(done.session.state, "done");
                assert!(done.agent.get("pane").is_some(), "AgentDone shape: {:?}", done.agent);
                let log = live.log();
                assert!(log.contains("approved Bash key=1"), "{log}");
                assert!(log.contains("call mmux__agt__note isError=false text=noted 14 bytes"), "{log}");
                assert!(!log.contains(" -p") && log.contains("interactive=1"), "interactive: {log}");

                // ---- list / watch by tag
                let (a, id) = (app.clone(), s.id());
                blocking(move || {
                    let l = a.agents().sessions_list(&SessionFilter::tag("bead", "b-7")).unwrap();
                    assert_eq!(l.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), vec![id.clone()]);
                    assert!(a.agents().sessions_list(&SessionFilter::tag("bead", "nope")).unwrap().is_empty());
                    let mut w = a.agents().sessions_watch(&SessionFilter::tag("bead", "*"));
                    let first = w.next_until(Some(Instant::now() + T)).unwrap().unwrap();
                    assert_eq!(first.session.id, id, "the snapshot");
                    a.agents().session(&id).tag(&[("step", "review")], &[]).unwrap();
                    let ch = w.next_until(Some(Instant::now() + T)).unwrap().unwrap();
                    assert_eq!(ch.session.tags.get("agt/step").map(String::as_str), Some("review"), "the change: {ch:?}");
                    w.close();
                    // the callback form
                    let got: Arc<Mutex<Vec<String>>> = Arc::default();
                    let g2 = got.clone();
                    let h = a.agents().sessions_watch_with(&SessionFilter::tag("bead", "b-7"), move |c| g2.lock().unwrap().push(c.session.id));
                    let end = Instant::now() + T;
                    while got.lock().unwrap().is_empty() && Instant::now() < end {
                        thread::sleep(Duration::from_millis(20));
                    }
                    h.stop();
                    assert_eq!(got.lock().unwrap().first(), Some(&id));
                })
                .await;

                // ---- a dropped event stream (as a daemon restart) replays without gaps or dups
                let a = app.clone();
                let s2 = s.clone();
                blocking(move || {
                    let mut st = s2.events(0);
                    let end = Some(Instant::now() + T);
                    let mut seqs = Vec::new();
                    let top = s2.refresh().unwrap().seq;
                    while seqs.last().copied().unwrap_or(0) < top {
                        seqs.push(st.next_until(end).unwrap().unwrap().seq);
                    }
                    st.drop_connection();
                    s2.tag(&[("k1", "1")], &[]).unwrap();
                    s2.tag(&[("k2", "2")], &[]).unwrap();
                    while seqs.len() < (top + 2) as usize {
                        seqs.push(st.next_until(end).unwrap().unwrap().seq);
                    }
                    assert_eq!(seqs, (1..=top + 2).collect::<Vec<_>>(), "replayed from the last seq: no gap, no dup");
                    assert_eq!((st.reconnects(), st.gaps()), (1, 0));
                    let _ = a;
                })
                .await;

                // ---- attach to a detected session (an agent started by hand in a pane)
                let a = app.clone();
                let (det, pane) = blocking(move || {
                    let p = a.panes_spawn(&["/bin/sh", "-c", "printf '\\033]7501;state=working:app=handmade\\007'; while IFS= read -r l; do echo got:$l; done"], Default::default()).unwrap();
                    let end = Instant::now() + T;
                    let rec = loop {
                        let l = a.agents().sessions_list(&SessionFilter { started_by: Some("detected".into()), ..Default::default() }).unwrap();
                        if let Some(r) = l.into_iter().find(|r| r.pane == p.pane) {
                            break r;
                        }
                        assert!(Instant::now() < end, "never detected");
                        thread::sleep(Duration::from_millis(50));
                    };
                    assert!(rec.controller.is_none());
                    let s = a.agents().attach(p.pane.as_str(), Some(YieldPolicy::Pause), vec![]).expect("attach");
                    assert_eq!(s.id(), rec.id);
                    assert_eq!(s.record().controller.map(|c| c.app), Some("agt".into()));
                    s.send("hello").unwrap();
                    (s, p.pane)
                })
                .await;

                // ---- human takeover: typed error, release by the user, the same call again
                live.human_types("omarchy", &pane, b"typed by a human\r").await;
                let d2 = det.clone();
                let e = blocking(move || {
                    let end = Instant::now() + T;
                    loop {
                        match d2.send("from the app") {
                            Err(e @ AgentError::HumanHasControl(_)) => return e,
                            r => {
                                assert!(Instant::now() < end, "never refused: {r:?}");
                                thread::sleep(Duration::from_millis(50));
                            }
                        }
                    }
                })
                .await;
                let AgentError::HumanHasControl(t) = e else { unreachable!() };
                let retry = tokio::task::spawn_blocking(move || t.retry_after_release(Some(T)));
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(!retry.is_finished(), "waits for the release");
                let r = live.user("omarchy", "agents.release", json!({"session": det.id()})).await;
                assert_eq!(r["mode"], "auto");
                retry.await.unwrap().expect("sent after the release");
                let a = app.clone();
                let p2 = pane.clone();
                blocking(move || {
                    let end = Instant::now() + T;
                    loop {
                        let t = a.pane_read(&p2).unwrap()["text"].as_str().unwrap_or("").to_owned();
                        if t.contains("got:from the app") {
                            assert!(t.contains("got:typed by a human") && t.contains("got:hello"), "{t}");
                            break;
                        }
                        assert!(Instant::now() < end, "the retried send never arrived: {t}");
                        thread::sleep(Duration::from_millis(50));
                    }
                })
                .await;

                // ---- a role without serve = ["agent.tool.*"] (a real daemon's check)
                let sock = live.sock("omarchy", "plain");
                blocking(move || {
                    let plain = App::connect(&sock).unwrap();
                    let e = plain.agents().start(StartOpts::new("claude").tool(Tool::new("x", "", |_, _| Ok(json!(null))))).unwrap_err();
                    assert!(e.has_reason("serve_missing") && e.code() == ErrorCode::InvalidParams, "{e:?}");
                })
                .await;

                let (s3, d3) = (s.clone(), det.clone());
                blocking(move || {
                    s3.stop().unwrap();
                    d3.stop().unwrap();
                    s3.wait_for(|r, _| r.exited.is_some(), Some(T)).unwrap();
                })
                .await;
            })
        }),
    )
    .await;
}

/// §18: agt/caller on atlas starts a Claude session ON omarchy (`machine("omarchy")`) with a tool;
/// the events come back; the agent's tool call on omarchy is routed to the registering role on
/// atlas and handled here; `machines("*")` lists sessions per node, by tag.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_remote_session_from_another_node() {
    with_fleet(
        "msg:remote done",
        r#"mmux__agt__whoami:{}"#,
        Box::new(|live| {
            Box::pin(async move {
                let sock = live.sock("atlas", "caller");
                let app = blocking(move || App::connect(&sock).expect("sdk connect")).await;
                assert_eq!(app.node(), "atlas");
                let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
                let (a, s2) = (app.clone(), seen.clone());
                let (s, done) = blocking(move || {
                    let who = Tool::new("whoami", "which node answers", move |_, call| {
                        s2.lock().unwrap().push((call.session.clone(), call.from.clone()));
                        Ok(json!({"node": "atlas"}))
                    });
                    let om = a.machine("omarchy").agents();
                    let s = om.start(StartOpts::new("claude").prompt("hello").tag("bead", "r-1").tool(who)).expect("remote agents.start");
                    let rec = s.record();
                    assert_eq!(rec.node, "omarchy", "runs on omarchy");
                    assert_eq!(rec.controller.map(|c| (c.app, c.role, c.node)), Some(("agt".into(), "caller".into(), "atlas".into())), "§18.4: the controller's node is atlas");
                    let done = s.wait_done(Some(T)).expect("remote wait_done");
                    // the tool call (it may land just before or after the turn's end)
                    let end = Instant::now() + T;
                    let mut evs = s.events(0);
                    let mut post = None;
                    while post.is_none() {
                        let e = evs.next_until(Some(end)).unwrap().unwrap();
                        if let EventKind::Tool { name, phase, ok, .. } = &e.kind {
                            if name == "mmux__agt__whoami" && phase == "post" {
                                post = Some(*ok);
                            }
                        }
                    }
                    assert_eq!(post, Some(Some(true)));
                    (s, done)
                })
                .await;
                assert_eq!(done.session.state, "done");
                let seen = seen.lock().unwrap().clone();
                assert_eq!(seen, vec![(s.id(), "omarchy".to_owned())], "handled on atlas, called from omarchy");
                assert!(live.log().contains("call mmux__agt__whoami isError=false"), "{}", live.log());
                // fan-out by tag
                let a = app.clone();
                let id = s.id();
                blocking(move || {
                    let rs = a.machines("*").unwrap().agents_sessions_list(&SessionFilter::tag("bead", "r-1"));
                    let by: Vec<(String, usize)> = rs.iter().map(|r| (r.node.clone(), r.value().and_then(Value::as_array).map_or(usize::MAX, Vec::len))).collect();
                    assert!(by.contains(&("omarchy".into(), 1)) && by.contains(&("atlas".into(), 0)), "{by:?}");
                    let on_om = rs.iter().find(|r| r.node == "omarchy").unwrap().value().unwrap()[0]["id"].as_str().unwrap().to_owned();
                    assert_eq!(on_om, id);
                    // control from atlas
                    a.machine("omarchy").agents().session(&id).stop().unwrap();
                })
                .await;
            })
        }),
    )
    .await;
}

/// The TS SDK's live tests (sdk/app-ts/test/agents.test.mjs with MMUX_AGENTS_LIVE) on this fleet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_ts_suite() {
    let ts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/app-ts");
    assert!(ts.join("dist/index.js").exists(), "build the TS SDK first: cd sdk/app-ts && npm run build");
    with_fleet(
        "perm:Bash,msg:ts done",
        r#"mmux__agt__note:{"text":"ts"}"#,
        Box::new(move |live| {
            Box::pin(async move {
                let cfg = json!({
                    "host": live.sock("omarchy", "host"),
                    "caller": live.sock("atlas", "caller"),
                    "log": live.log,
                });
                let out = tokio::process::Command::new("node")
                    .args(["--test", "--test-concurrency=1", "test/agents.test.mjs"])
                    .current_dir(&ts)
                    .env("MMUX_AGENTS_LIVE", cfg.to_string())
                    .output()
                    .await
                    .expect("node");
                let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                assert!(out.status.success(), "TS live suite failed:\n{text}");
                assert!(text.contains("fail 0") && text.contains("skipped 0") && !text.contains("pass 0\n"), "{text}");
                assert!(text.contains("✔ live: start") && text.contains("✔ live: machine('omarchy')"), "the live tests ran: {text}");
            })
        }),
    )
    .await;
}
