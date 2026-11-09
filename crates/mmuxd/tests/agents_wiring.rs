//! a02b: the wiring between the registry (a02), the engine (a03) and screen
//! sampling (a06) in a real in-process mmuxd, with no OSC and no hooks:
//! a pane that becomes an agent is screen-watched, byte counts reach the
//! engine, typed input turns `done` into `idle`, and a killed pane's agent
//! goes at once.
//!
//! Every wait is a condition wait (no fixed sleeps): the bounds are generous
//! so a loaded machine only makes the test slower, never red.

mod common;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use common::*;
use mmux_proto::{
    agents::{m as am, t as at, AgentConfigureParams, AgentInfo, AgentReportParams, AgentSource, AgentState, AgentStateEvent, AgentTable, AgentTiming},
    ids::PaneId,
    methods::{m, Empty, PaneKillParams, PaneWriteParams},
};
use mmuxd::testclient::{InPane, TestClient, PANE_RUNNER};

/// Upper bound of every condition wait.
const WAIT: Duration = Duration::from_secs(10);

/// `fake-agent.py` linked as `<dir>/bin/<name>` (a symlink, not a copy: macOS assesses every
/// new executable file on its first exec, and right after a rebuild that queue holds every
/// freshly linked test binary, so a per-test copy could wait seconds before it ran at all).
fn fake_agent(dir: &std::path::Path, name: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dst = bin.join(name);
    let _ = std::fs::remove_file(&dst); // a second agent of the same name: relink, as the copy overwrote
    std::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/fake-agent.py"), &dst).unwrap();
    dst
}

async fn agent_of<S: IO>(c: &mut TestClient<S>, pane: PaneId) -> Option<AgentInfo> {
    c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().find(|a| a.pane == pane)
}

/// Poll `agent.list` until `pred` holds for `pane`'s agent (≤ [`WAIT`]).
async fn wait_agent<S: IO>(c: &mut TestClient<S>, pane: PaneId, what: &str, pred: impl Fn(&AgentInfo) -> bool) -> AgentInfo {
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut last = None;
    while tokio::time::Instant::now() < deadline {
        last = agent_of(c, pane).await;
        if let Some(a) = last.as_ref().filter(|a| pred(a)) {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{what}: last {last:?}; events {:?}", trace(c, pane));
}

fn state_events<S>(c: &TestClient<S>, pane: PaneId) -> Vec<AgentStateEvent> {
    c.events.iter().filter(|e| e.topic == "agent.state").filter_map(|e| e.decode::<at::AgentStateChanged>().ok()).filter(|e| e.agent.pane == pane).collect()
}

/// `seq:state:source[:gone]` of every `agent.state` event of `pane`.
fn trace<S>(c: &TestClient<S>, pane: PaneId) -> Vec<String> {
    state_events(c, pane).iter().map(|e| format!("{}:{}:{}{}", e.agent.seq, e.agent.state.as_str(), e.agent.source.as_str(), if e.gone { ":gone" } else { "" })).collect()
}

/// Fast timings so the screen path runs in seconds: scan every 100 ms,
/// appear after 200 ms, 500 ms activity window, quiet after 1.5 s.
fn fast_table() -> AgentTable {
    AgentTable {
        timing: AgentTiming { appear_ms: 200, scan_ms: 100, active_window_ms: 500, quiet_ms: 1500, ..AgentTiming::default() },
        ..AgentTable::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn screen_input_and_exit_reach_the_engine() {
    let env = start().await;
    let claude = fake_agent(env.dir.path(), "claude");
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    // no --osc, no --hook-cmd: presence from the process scan, state from the screen
    let argv = vec![claude.to_string_lossy().into_owned(), "--script".into(), "work:6,ask".into()];
    let spawned = spawn(&mut c, s, argv, (80, 24)).await;
    let pane = spawned.pane.id;

    // (a) prints steadily → working from the screen source; quiet at (y/n) → blocked
    let w = wait_agent(&mut c, pane, "working from the screen", |a| a.state == AgentState::Working).await;
    assert_eq!((w.app.as_str(), w.source), ("claude", AgentSource::Screen), "{w:?}");
    let b = wait_agent(&mut c, pane, "blocked from the screen", |a| a.state == AgentState::Blocked).await;
    assert_eq!((b.app.as_str(), b.source), ("claude", AgentSource::Screen), "{b:?}");
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.agent.state == AgentState::Blocked)).await, "blocked event");
    let evs = state_events(&c, pane);
    let wi = evs.iter().position(|e| e.agent.state == AgentState::Working && e.agent.source == AgentSource::Screen).expect("working event");
    let bi = evs.iter().position(|e| e.agent.state == AgentState::Blocked).expect("blocked event");
    assert!(wi < bi && evs[bi].agent.source == AgentSource::Screen, "{:?}", trace(&c, pane));
    assert_eq!(evs[0].agent.source, AgentSource::Process, "appears from the scan: {:?}", trace(&c, pane));
    assert!(evs.iter().all(|e| !e.gone && e.agent.app == "claude"), "{:?}", trace(&c, pane));

    // (b) done via report → typed input (pane.write) → idle
    let mut c2 = env.client().await;
    let report = AgentReportParams { address: Some(b.address.clone()), state: Some(AgentState::Done), ..Default::default() };
    let r = c2.ok::<am::AgentReport>(&report).await;
    assert_eq!((r.pane, r.state, r.source), (pane, AgentState::Done, AgentSource::Hook), "{r:?}");
    let _: Empty = c2.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: b"y\r".to_vec() }).await;
    let i = wait_agent(&mut c, pane, "idle after pane.write", |a| a.state == AgentState::Idle).await;
    assert!(i.seq > r.seq, "{i:?}");
    //     and again with an INPUT frame on the pane's channel (typing / paste from a client)
    let r = c2.ok::<am::AgentReport>(&report).await;
    assert_eq!(r.state, AgentState::Done, "{r:?}");
    wait_agent(&mut c, pane, "done again", |a| a.state == AgentState::Done).await;
    c.input(spawned.channel, b"\r").await.unwrap();
    let i2 = wait_agent(&mut c, pane, "idle after an INPUT frame", |a| a.state == AgentState::Idle).await;
    assert!(i2.seq > r.seq, "{i2:?}");

    // (c) pane.kill → gone at once (not on the next 250 ms agents tick)
    let t0 = Instant::now();
    let _: Empty = c.ok::<m::PaneKill>(&PaneKillParams { pane, signal: Some(9) }).await;
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.gone)).await, "gone event: {:?}", trace(&c, pane));
    let took = t0.elapsed();
    let all = trace(&c, pane);
    eprintln!("gone after {took:?}; events {all:?}");
    assert!(took < Duration::from_millis(100), "gone took {took:?}: {all:?}");
    let gone = state_events(&c, pane).into_iter().find(|e| e.gone).unwrap();
    assert_eq!((gone.agent.app.as_str(), gone.agent.address.as_str()), ("claude", b.address.as_str()));
    assert!(agent_of(&mut c, pane).await.is_none(), "gone from agent.list");
}

/// Agents started by a launcher that stays in front: `npx`/`npm exec` (npm
/// runs the package bin through `sh -c` as a child in its own process group:
/// Gemini CLI's documented quick start is `npx @google/gemini-cli`), a Python
/// or Node wrapper that runs the agent with `subprocess`, and a pane command
/// `sh -c 'claude …; exec $SHELL'`. The agent is in the pane's foreground
/// process group, just not its leader: it is still detected.
#[tokio::test(flavor = "multi_thread")]
async fn agents_started_by_a_launcher_in_front_are_detected() {
    let env = start().await;
    let claude = fake_agent(env.dir.path(), "claude");
    let gemini = fake_agent(env.dir.path(), "gemini");
    let mut c = env.client().await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let py = ["python3", "/usr/bin/python3", "/opt/homebrew/bin/python3"].into_iter().find(|p| std::process::Command::new(p).arg("-V").output().is_ok()).unwrap();
    // (a) python launcher in front, the agent its child (same process group)
    let launcher = vec![py.to_string(), "-c".into(), "import subprocess, sys; subprocess.run(sys.argv[1:])".into(), claude.to_string_lossy().into_owned(), "--script".into(), "idle".into()];
    let a = spawn(&mut c, s, launcher, (80, 24)).await.pane.id;
    // (b) the pane's shell runs the agent and then something else: it can't exec it
    let b = spawn(&mut c, s, sh(&format!("'{}' --script idle; true", gemini.display())), (80, 24)).await.pane.id;
    let ga = wait_agent(&mut c, a, "claude under a python launcher", |x| x.app == "claude").await;
    assert_ne!(ga.pid, None, "{ga:?}");
    let gb = wait_agent(&mut c, b, "gemini under `sh -c '…; true'`", |x| x.app == "gemini").await;
    assert_eq!(gb.source, AgentSource::Process, "{gb:?}");
}

/// A TUI agent redraws its whole screen on SIGWINCH. Resizing the pane (the
/// app attaching, a split, dragging the window) is not the agent working: an
/// idle agent tracked by the screen heuristic stays idle.
#[tokio::test(flavor = "multi_thread")]
async fn resize_redraw_is_not_work() {
    let env = start().await;
    let bin = env.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agent = bin.join("aider");
    // prints its prompt once, then a full-screen redraw on every SIGWINCH (at once, like a TUI's event loop)
    std::fs::write(
        &agent,
        "#!/bin/sh\n''''exec python3 -I \"$0\" \"$@\" #'''\nimport os, signal, sys, time\n\
         def draw(*_):\n    sys.stdout.write('\\x1b[H\\x1b[2J' + ('~' * 60 + '\\r\\n') * 20 + '> ')\n    sys.stdout.flush()\n\
         signal.signal(signal.SIGWINCH, draw)\ndraw()\nwhile True:\n    signal.pause()\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let pane = spawn(&mut c, s, vec![agent.to_string_lossy().into_owned()], (80, 24)).await.pane.id;
    wait_agent(&mut c, pane, "aider appears", |a| a.app == "aider").await;
    // past the first draw's quiet spell (quiet_ms 1.5 s)
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let before = trace(&c, pane);
    for (i, (cols, rows)) in [(100, 30), (90, 28), (120, 40)].into_iter().enumerate() {
        let _: Empty = c.ok::<m::PaneResize>(&mmux_proto::methods::PaneResizeParams { pane, cols, rows }).await;
        tokio::time::sleep(Duration::from_millis(300 + 400 * i as u64)).await;
    }
    // an activity note comes within active_window_ms (500 ms); give it 2 s
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let a = agent_of(&mut c, pane).await.expect("agent");
    assert_eq!(a.state, AgentState::Idle, "resizes made it {:?}; events before {before:?}, after {:?}", a.state, trace(&c, pane));
    assert!(!trace(&c, pane).iter().any(|e| e.contains(":working:")), "{:?}", trace(&c, pane));
}

/// `pi`, `omp` and `crush` are common names for personal scripts. Their built-in rules have
/// `screen = false`: such a program is an agent by presence only, its state comes only from OSC /
/// hooks, so a script named `pi` that prints a lot and then "(y/n)" never becomes working or
/// needs-you (no alert). The same output from `gemini` (screen on) does.
#[tokio::test(flavor = "multi_thread")]
async fn generic_program_names_get_no_screen_states() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let mut panes = vec![];
    for name in ["gemini", "pi", "omp", "crush"] {
        let bin = fake_agent(env.dir.path(), name);
        let argv = vec![bin.to_string_lossy().into_owned(), "--script".into(), "work:3,ask".into()];
        panes.push((name, spawn(&mut c, s, argv, (80, 24)).await.pane.id));
    }
    let gemini = panes[0].1;
    let b = wait_agent(&mut c, gemini, "gemini blocked from the screen", |a| a.state == AgentState::Blocked).await;
    assert_eq!(b.source, AgentSource::Screen, "{b:?}");
    // the others printed the same "(y/n)" over the same quiet spell, and more
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for (name, pane) in &panes[1..] {
        let a = wait_agent(&mut c, *pane, &format!("{name} present"), |a| a.app == *name).await;
        assert_eq!((a.state, a.source), (AgentState::Idle, AgentSource::Process), "{name}: {a:?}; {:?}", trace(&c, *pane));
        let t = trace(&c, *pane);
        assert!(!t.iter().any(|e| e.contains(":blocked:") || e.contains(":working:")), "{name}: {t:?}");
    }
    // OSC still sets a state for them (here: needs you)
    let osc = fake_agent(env.dir.path(), "pi");
    let p2 = spawn(&mut c, s, vec![osc.to_string_lossy().into_owned(), "--osc".into(), "--script".into(), "ask".into()], (80, 24)).await.pane.id;
    let o = wait_agent(&mut c, p2, "pi blocked by OSC", |a| a.state == AgentState::Blocked).await;
    assert_eq!(o.source, AgentSource::Osc, "{o:?}");
}

/// Real Codex 0.174 (scripts/agents-real.sh): hooks and `notify` run from Codex's shared
/// app-server daemon, which the first Codex started and which outlives it, so `$MMUX_PANE`
/// in a hook names that first pane. A report from outside every pane (this test process is
/// one) that names, by `$MMUX_PANE` only, a pane that doesn't run the app lands on the one
/// pane that does: no phantom `codex` in a shell pane. With an explicit address, or when no
/// or several panes run it, the pane named is used, as before.
#[tokio::test(flavor = "multi_thread")]
async fn report_from_outside_the_panes_goes_to_the_pane_running_the_app() {
    let env = start().await;
    let codex = fake_agent(env.dir.path(), "codex");
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let shell = spawn(&mut c, s, vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()], (80, 24)).await.pane.id;
    let cx = spawn(&mut c, s, vec![codex.to_string_lossy().into_owned()], (80, 24)).await.pane.id;
    wait_agent(&mut c, cx, "codex from the process scan", |a| a.source == AgentSource::Process).await;

    let stale = AgentReportParams { pane: shell, state: Some(AgentState::Blocked), app: Some("codex".into()), detail: Some("permission: Bash".into()), ..Default::default() };
    let r = c.ok::<am::AgentReport>(&stale).await;
    assert_eq!((r.pane, r.state, r.source), (cx, AgentState::Blocked, AgentSource::Hook), "{r:?}");
    assert!(agent_of(&mut c, shell).await.is_none(), "no phantom codex in the shell pane: {:?}", trace(&c, shell));
    // an explicit address is the caller's word
    let addr = AgentReportParams { address: Some(shell.to_string()), ..stale.clone() };
    let r = c.ok::<am::AgentReport>(&addr).await;
    assert_eq!(r.pane, shell, "{r:?}");
}

/// Codex's shared app-server: the first Codex started it in pane A, it was reparented (its parent
/// exited) but stays in A's session, and it runs every later Codex's hooks with A's `$MMUX_PANE`.
/// Its report is about the pane that runs Codex now; a descendant of A's program (the agent's own
/// hook) still reports on A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_from_a_reparented_process_of_a_pane_goes_to_the_pane_running_the_app() {
    if std::process::Command::new("perl").args(["-e", "1"]).status().map_or(true, |s| !s.success()) {
        eprintln!("SKIP: no perl to fork");
        return;
    }
    let env = start().await;
    let codex = fake_agent(env.dir.path(), "codex");
    let mut c = env.client().await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let a = spawn(&mut c, s, sh(PANE_RUNNER), (120, 24)).await;
    assert!(c.wait_until(WAIT, |c| c.text(a.channel).contains("RUNNER-READY")).await, "runner pane");
    let a = a.pane.id;
    let cx = spawn(&mut c, s, vec![codex.to_string_lossy().into_owned()], (80, 24)).await.pane.id;
    wait_agent(&mut c, cx, "codex from the process scan", |x| x.source == AgentSource::Process).await;

    // a process of pane A (wrap: its command prefix)
    async fn from_a(env: &Env, c: &mut TestClient, a: PaneId, name: &str, wrap: &str) -> TestClient<mmuxd::testclient::FifoIo> {
        let inp = InPane::bridge(std::path::Path::new(env!("CARGO_BIN_EXE_mmuxd")), &env.dir.path().join(name)).unwrap();
        let script = std::str::from_utf8(&inp.line).unwrap().trim().to_owned();
        let body = std::fs::read_to_string(&script).unwrap();
        std::fs::write(&script, body.replacen("exec ", &format!("exec {wrap}"), 1)).unwrap();
        let _: Empty = c.ok::<m::PaneWrite>(&PaneWriteParams { pane: a, bytes: inp.line.clone() }).await;
        let mut w = inp.connect(WAIT).await.unwrap();
        w.hello().await.unwrap();
        w
    }
    let report = AgentReportParams { pane: a, state: Some(AgentState::Blocked), app: Some("codex".into()), detail: Some("permission: Bash".into()), ..Default::default() };
    // forked off and its parent gone (the 1 s: before it connects): same session as A, not a
    // descendant of A's shell
    let mut daemon = from_a(&env, &mut c, a, "reparented", "perl -e 'fork and exit; sleep 1; exec @ARGV or die' ").await;
    let r = daemon.ok::<am::AgentReport>(&report).await;
    assert_eq!((r.pane, r.state), (cx, AgentState::Blocked), "{r:?}");
    assert!(agent_of(&mut c, a).await.is_none(), "no phantom codex in pane A: {:?}", trace(&c, a));
    // a descendant of A's program is A's own agent
    let mut hook = from_a(&env, &mut c, a, "child", "").await;
    let r = hook.ok::<am::AgentReport>(&AgentReportParams { state: Some(AgentState::Working), ..report.clone() }).await;
    assert_eq!(r.pane, a, "{r:?}");
}

/// Two Codex panes share one app-server (it is a child of the first Codex), so every hook and
/// `notify` names the first pane in `$MMUX_PANE`. The report goes by what it carries: its
/// session / thread id once matched, the agent's cwd, a new session to the pane that has none
/// yet, else the most recently active Codex pane.
#[tokio::test(flavor = "multi_thread")]
async fn report_with_two_codex_panes_goes_by_session_cwd_and_activity() {
    let env = start().await;
    let codex = fake_agent(env.dir.path(), "codex");
    let (d1, d2) = (env.dir.path().join("w1"), env.dir.path().join("w2"));
    std::fs::create_dir_all(&d1).unwrap();
    std::fs::create_dir_all(&d2).unwrap();
    let (d1, d2) = (d1.canonicalize().unwrap(), d2.canonicalize().unwrap());
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let run = |d: &std::path::Path, script: &str| sh(&format!("cd '{}' && exec '{}' --script {script}", d.display(), codex.display()));
    let a = spawn(&mut c, s, run(&d1, "idle"), (80, 24)).await.pane.id;
    wait_agent(&mut c, a, "codex from the process scan", |x| x.app == "codex").await;
    // B's first hook lands before the scan sees B: it goes to A (the only one) but must not
    // bind B's thread to A
    let early = AgentReportParams {
        pane: a,
        state: Some(AgentState::Idle),
        app: Some("codex".into()),
        cwd: Some(d2.to_string_lossy().into_owned()),
        session: Some("thread-b".into()),
        event: Some("SessionStart".into()),
        ..Default::default()
    };
    assert_eq!(c.ok::<am::AgentReport>(&early).await.pane, a);
    let b = spawn(&mut c, s, run(&d2, "sleep:2,work:2,idle"), (80, 24)).await.pane.id;
    wait_agent(&mut c, b, "codex from the process scan", |x| x.app == "codex").await;
    // B's work makes it the most recently active one
    wait_agent(&mut c, b, "B working on screen", |x| x.state == AgentState::Working).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let rep = |state: AgentState, cwd: Option<&std::path::Path>, session: Option<&str>, event: Option<&str>| AgentReportParams {
        pane: a, // the shared app-server's $MMUX_PANE: always the first Codex's pane
        state: Some(state),
        app: Some("codex".into()),
        cwd: cwd.map(|d| d.to_string_lossy().into_owned()),
        session: session.map(str::to_owned),
        event: event.map(str::to_owned),
        ..Default::default()
    };
    // the agent's cwd: B (the app-server's pane is A)
    let r = c.ok::<am::AgentReport>(&rep(AgentState::Blocked, Some(&d2), Some("thread-b"), Some("PermissionRequest"))).await;
    assert_eq!(r.pane, b, "by cwd: {r:?}");
    // the same thread, no cwd (Codex notify's thread-id): B
    let r = c.ok::<am::AgentReport>(&rep(AgentState::Done, None, Some("thread-b"), None)).await;
    assert_eq!(r.pane, b, "by session: {r:?}");
    // a new session starts: the Codex pane with no session yet
    let r = c.ok::<am::AgentReport>(&rep(AgentState::Idle, None, Some("thread-a"), Some("SessionStart"))).await;
    assert_eq!(r.pane, a, "new session → the pane without one: {r:?}");
    let r = c.ok::<am::AgentReport>(&rep(AgentState::Working, Some(&d2), Some("thread-a"), None)).await;
    assert_eq!(r.pane, a, "a matched session wins over cwd: {r:?}");
    // nothing to go by: the most recently active one
    let r = c.ok::<am::AgentReport>(&rep(AgentState::Working, None, None, None)).await;
    assert_eq!(r.pane, b, "most recently active: {r:?}");
}

/// A daemon that gives its panes a `HOME` of their own (`Config.pane_env`, as every
/// in-process test daemon does) starts a session without a cwd in that `HOME`, not in
/// the daemon's. Before, such panes started in the user's real home with the test's
/// `HOME`: a mise shim on `PATH` (`python3`, which runs `fake-agent.py`) then read
/// `<real home>/.config/mise/config.toml` as an untrusted project config and exited, so
/// the fake agents above never printed and their screen states never came.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_cwd_starts_in_the_panes_home() {
    let env = start().await;
    let home = env.dir.path().join("home");
    let mut c = env.client().await;
    let s = c.ok::<m::SessionCreate>(&mmux_proto::methods::SessionCreateParams { name: "t".into(), worktree: None, cwd: None }).await;
    assert_eq!(s.cwd, home.to_string_lossy(), "{s:?}");
    let out = env.dir.path().join("pwd");
    spawn(&mut c, s.id, sh(&format!("pwd -P > {}.tmp && mv {0}.tmp {0}", out.display())), (80, 24)).await;
    let t0 = Instant::now();
    while !out.exists() {
        assert!(t0.elapsed() < WAIT, "pane never wrote its cwd");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pwd = std::fs::read_to_string(&out).unwrap();
    assert_eq!(pwd.trim_end(), std::fs::canonicalize(&home).unwrap().to_string_lossy(), "pane cwd");
}
