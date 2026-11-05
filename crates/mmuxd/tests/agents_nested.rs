//! Agents behind a tmux or GNU screen client in a pane (docs/agents.md §2
//! "Nested"), with the real `tmux` / `screen` binaries on this machine and the
//! fake agent: the client is the pane's foreground program, the agent runs
//! under the tmux server / the SCREEN process, not under the pane.
//!
//! 1. tmux: presence from the client's server (`list-clients` → active pane →
//!    process scan), then the screen heuristic on the outer pane (working →
//!    blocked), then gone when the server goes.
//! 2. tmux DCS passthrough: OSC 7501 wrapped as hooks wrap it reaches the pane
//!    with `allow-passthrough on`, and not without it.
//! 3. screen: presence through the SCREEN child of the client.
//!
//! Skipped (with a line on stderr) when the binary is not installed.

mod common;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use common::*;
use mmux_proto::{
    agents::{m as am, t as at, AgentConfigureParams, AgentInfo, AgentSource, AgentState, AgentStateEvent, AgentTable, AgentTiming},
    ids::PaneId,
    methods::Empty,
};
use mmuxd::testclient::TestClient;

const WAIT: Duration = Duration::from_secs(20);

/// `fake-agent.py` as `<dir>/bin/<name>`, with an absolute python in its shebang: a
/// tmux / screen server runs it with its own environment, where a version-manager
/// shim on PATH (mise, pyenv) may resolve `python3` differently or not at all.
fn fake_agent(dir: &Path, name: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dst = bin.join(name);
    let py = ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]
        .into_iter()
        .find(|p| std::process::Command::new(p).arg("-c").arg("pass").output().is_ok_and(|o| o.status.success()))
        .expect("a python3");
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/fake-agent.py")).unwrap();
    let body = src.split_once('\n').unwrap().1;
    std::fs::write(&dst, format!("#!{py} -I\n{body}")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
    dst
}

fn which(names: &[&str]) -> Option<String> {
    names.iter().find(|p| std::process::Command::new(p).arg("-V").output().is_ok_and(|o| !o.stdout.is_empty() || !o.stderr.is_empty())).map(|s| (*s).to_owned())
}

async fn agent_of<S: IO>(c: &mut TestClient<S>, pane: PaneId) -> Option<AgentInfo> {
    c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().find(|a| a.pane == pane)
}

async fn wait_agent<S: IO>(c: &mut TestClient<S>, pane: PaneId, what: &str, pred: impl Fn(&AgentInfo) -> bool) -> AgentInfo {
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut last = None;
    while tokio::time::Instant::now() < deadline {
        last = agent_of(c, pane).await;
        if let Some(a) = last.as_ref().filter(|a| pred(a)) {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: last {last:?}; events {:?}", trace(c, pane));
}

fn state_events<S>(c: &TestClient<S>, pane: PaneId) -> Vec<AgentStateEvent> {
    c.events.iter().filter(|e| e.topic == "agent.state").filter_map(|e| e.decode::<at::AgentStateChanged>().ok()).filter(|e| e.agent.pane == pane).collect()
}

fn trace<S>(c: &TestClient<S>, pane: PaneId) -> Vec<String> {
    state_events(c, pane).iter().map(|e| format!("{}:{}:{}{}", e.agent.seq, e.agent.state.as_str(), e.agent.source.as_str(), if e.gone { ":gone" } else { "" })).collect()
}

fn fast_table() -> AgentTable {
    AgentTable { timing: AgentTiming { appear_ms: 200, scan_ms: 200, active_window_ms: 500, quiet_ms: 1500, ..AgentTiming::default() }, ..AgentTable::default() }
}

fn q(s: &str) -> String { format!("'{}'", s.replace('\'', r"'\''")) }

/// Kills a tmux server (by socket) when the test ends, pass or fail.
struct TmuxServer(String, PathBuf);
impl Drop for TmuxServer {
    fn drop(&mut self) { let _ = std::process::Command::new(&self.0).args(["-S"]).arg(&self.1).arg("kill-server").output(); }
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_inside_tmux_is_found_and_read_from_the_outer_screen() {
    let Some(tmux) = which(&["tmux", "/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"]) else {
        eprintln!("SKIP: no tmux");
        return;
    };
    let env = start().await;
    let claude = fake_agent(env.dir.path(), "claude");
    let sock = env.dir.path().join("tm.sock");
    let _server = TmuxServer(tmux.clone(), sock.clone());
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    // the pane runs the tmux *client*; the agent is a child of the tmux server
    let inner = format!("{} --script sleep:3,work:4,ask", claude.display());
    let script = format!("TERM=xterm-256color exec {} -S {} -f /dev/null new-session -s nested {}", q(&tmux), q(&sock.to_string_lossy()), q(&inner));
    let pane = spawn(&mut c, s, sh(&script), (100, 30)).await.pane.id;

    // presence: claude found through the client's server, labelled "tmux", source process
    let a = wait_agent(&mut c, pane, "claude inside tmux", |a| a.app == "claude").await;
    assert_eq!((a.state, a.source, a.detail.as_deref(), a.via.as_deref()), (AgentState::Idle, AgentSource::Process, Some("tmux"), None), "{a:?}");
    let client_pid = env.daemon.pane(pane).and_then(|h| h.info.lock().unwrap().pane.pid);
    assert_ne!(a.pid, client_pid, "the agent's pid, not the tmux client's: {a:?}");
    // the screen heuristic runs on the outer pane (what the tmux client draws)
    let w = wait_agent(&mut c, pane, "working from the outer screen", |a| a.state == AgentState::Working).await;
    assert_eq!(w.source, AgentSource::Screen, "{w:?}");
    let b = wait_agent(&mut c, pane, "blocked from the outer screen", |a| a.state == AgentState::Blocked).await;
    assert_eq!(b.source, AgentSource::Screen, "{b:?}");

    // the server goes (the client exits): the agent goes
    let _ = std::process::Command::new(&tmux).arg("-S").arg(&sock).arg("kill-server").output();
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.gone)).await, "gone: {:?}", trace(&c, pane));
}

/// What `mmux agents hooks install --tty` prints under `$TMUX`: the OSC inside a
/// tmux DCS passthrough. With `allow-passthrough on` it reaches the outer pane
/// (source osc, exact); with tmux's default (off) tmux drops it.
#[tokio::test(flavor = "multi_thread")]
async fn osc_through_tmux_needs_allow_passthrough() {
    let Some(tmux) = which(&["tmux", "/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"]) else {
        eprintln!("SKIP: no tmux");
        return;
    };
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let dcs = r"printf '\033Ptmux;\033\033]7501;state=blocked:app=codex\007\033\\'; sleep 30";
    let mut servers = Vec::new();
    let mut panes = Vec::new();
    for (i, pass) in [true, false].into_iter().enumerate() {
        let sock = env.dir.path().join(format!("p{i}.sock"));
        let conf = env.dir.path().join(format!("p{i}.conf"));
        std::fs::write(&conf, if pass { "set -g allow-passthrough on\n" } else { "" }).unwrap();
        // the OSC is printed only once the client is attached (the server runs it at once otherwise)
        let inner = format!("sleep 1.5; {dcs}");
        let script = format!("TERM=xterm-256color exec {} -S {} -f {} new-session -s p {}", q(&tmux), q(&sock.to_string_lossy()), q(&conf.to_string_lossy()), q(&inner));
        panes.push(spawn(&mut c, s, sh(&script), (100, 30)).await.pane.id);
        servers.push(TmuxServer(tmux.clone(), sock));
    }
    let a = wait_agent(&mut c, panes[0], "OSC through tmux passthrough", |a| a.state == AgentState::Blocked).await;
    assert_eq!((a.app.as_str(), a.source), ("codex", AgentSource::Osc), "{a:?}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(agent_of(&mut c, panes[1]).await, None, "without allow-passthrough tmux drops it: {:?}", trace(&c, panes[1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_inside_gnu_screen_is_found() {
    let Some(screen) = which(&["/usr/bin/screen", "screen"]) else {
        eprintln!("SKIP: no screen");
        return;
    };
    let env = start().await;
    let claude = fake_agent(env.dir.path(), "claude");
    let sdir = env.dir.path().join("screens");
    std::fs::create_dir_all(&sdir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&sdir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let script = format!("export SCREENDIR={} TERM=xterm; exec {} -S mmscr {} --script idle", q(&sdir.to_string_lossy()), q(&screen), q(&claude.to_string_lossy()));
    let pane = spawn(&mut c, s, sh(&script), (100, 30)).await.pane.id;
    let a = wait_agent(&mut c, pane, "claude inside screen", |a| a.app == "claude").await;
    let _ = std::process::Command::new(&screen).args(["-S", "mmscr", "-X", "quit"]).env("SCREENDIR", &sdir).output();
    assert_eq!((a.source, a.detail.as_deref()), (AgentSource::Process, Some("screen")), "{a:?}");
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.gone)).await, "gone: {:?}", trace(&c, pane));
}
