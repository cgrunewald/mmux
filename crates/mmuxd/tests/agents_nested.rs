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

/// `screen -r` to a session started earlier (`screen -dmS old`, not by this
/// pane): the client has no SCREEN child; the session's socket in `$SCREENDIR`
/// names the server's pid, whose windows run the agent.
#[tokio::test(flavor = "multi_thread")]
async fn agent_in_an_older_screen_session_is_found_on_reattach() {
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
    let quit = |name: &str| {
        let _ = std::process::Command::new(&screen).args(["-S", name, "-X", "quit"]).env("SCREENDIR", &sdir).output();
    };
    // two detached sessions: the other one runs no agent
    for (name, cmd) in [("other", "sleep 60".to_owned()), ("old", format!("{} --script idle", claude.display()))] {
        let st = std::process::Command::new("sh").arg("-c").arg(format!("exec {} -dmS {name} {cmd}", q(&screen))).env("SCREENDIR", &sdir).env("TERM", "xterm").status().unwrap();
        assert!(st.success());
    }
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    // typed at the shell (not exec'd): macOS's screen client wipes its own environment, the
    // shell that started it still says where the sockets are
    let script = format!("export SCREENDIR={} TERM=xterm; {} -r old; sleep 30", q(&sdir.to_string_lossy()), q(&screen));
    let pane = spawn(&mut c, s, sh(&script), (100, 30)).await.pane.id;
    let found = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(a) = agent_of(&mut c, pane).await.filter(|a| a.app == "claude") {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    quit("old");
    quit("other");
    let a = found.unwrap_or_else(|_| panic!("claude in the reattached session: events {:?}", trace(&c, pane)));
    assert_eq!((a.source, a.detail.as_deref()), (AgentSource::Process, Some("screen")), "{a:?}");
    assert!(c.wait_until(WAIT, |c| state_events(c, pane).iter().any(|e| e.gone)).await, "gone: {:?}", trace(&c, pane));
}

/// A local tmux in front of `ssh box claude`: the remote hooks' OSC needs this tmux's
/// passthrough. With `allow-passthrough` off the row says so once, naming the exact line
/// (`tmux set -g allow-passthrough on`); mmuxd never changes the setting. With it on: no hint.
#[tokio::test(flavor = "multi_thread")]
async fn tmux_without_passthrough_in_front_of_ssh_to_an_agent_hints_once() {
    let Some(tmux) = which(&["tmux", "/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"]) else {
        eprintln!("SKIP: no tmux");
        return;
    };
    let env = start().await;
    // a stand-in `ssh` (it only has to be in front with this command line)
    let ssh = fake_agent(env.dir.path(), "ssh");
    let body = std::fs::read_to_string(&ssh).unwrap();
    std::fs::write(&ssh, format!("{}\nimport time\ntime.sleep(60)\n", body.lines().next().unwrap())).unwrap();
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let mut servers = Vec::new();
    let mut panes = Vec::new();
    for (i, pass) in [false, true].into_iter().enumerate() {
        let sock = env.dir.path().join(format!("h{i}.sock"));
        let conf = env.dir.path().join(format!("h{i}.conf"));
        std::fs::write(&conf, if pass { "set -g allow-passthrough on\n" } else { "" }).unwrap();
        let inner = format!("{} box claude", ssh.display());
        let script = format!("TERM=xterm-256color exec {} -S {} -f {} new-session -s h {}", q(&tmux), q(&sock.to_string_lossy()), q(&conf.to_string_lossy()), q(&inner));
        panes.push(spawn(&mut c, s, sh(&script), (100, 30)).await.pane.id);
        servers.push((TmuxServer(tmux.clone(), sock.clone()), conf));
    }
    let off = wait_agent(&mut c, panes[0], "claude on box through tmux, hinted", |a| a.detail.as_deref().is_some_and(|d| d.contains("tmux set -g allow-passthrough on"))).await;
    assert_eq!((off.app.as_str(), off.via.as_deref()), ("claude", Some("box")), "{off:?}");
    assert!(off.detail.as_deref().unwrap().starts_with("tmux › ssh box"), "{off:?}");
    let on = wait_agent(&mut c, panes[1], "claude on box through tmux", |a| a.app == "claude").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let on = agent_of(&mut c, panes[1]).await.unwrap_or(on);
    assert!(!on.detail.as_deref().unwrap_or_default().contains("allow-passthrough"), "passthrough on: no hint: {on:?}");
    // the user's tmux config is untouched
    let o = std::process::Command::new(&tmux).arg("-S").arg(&servers[0].0 .1).args(["show-options", "-gv", "allow-passthrough"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "off");
    assert_eq!(std::fs::read_to_string(&servers[0].1).unwrap(), "");
}

/// Nothing on the command line names an agent (a plain `ssh box`, here a local tmux running a
/// program with another name): the screen shows Claude Code's layout (rule, `❯` line, rule,
/// footer), so the pane has a claude agent, source screen, with working → done from the same
/// screen. A file that only *talks* about Claude Code, `cat`-ed, is no agent; neither is the
/// layout with `fingerprint = false` for claude.
#[tokio::test(flavor = "multi_thread")]
async fn agent_ui_on_the_screen_behind_tmux_is_found_by_its_layout() {
    let Some(tmux) = which(&["tmux", "/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"]) else {
        eprintln!("SKIP: no tmux");
        return;
    };
    let env = start().await;
    // "remote-ui": draws Claude Code's idle screen, 1.5 s later 4 s of work, then idle again
    let ui = fake_agent(env.dir.path(), "remote-ui");
    let py = std::fs::read_to_string(&ui).unwrap().lines().next().unwrap().to_owned();
    std::fs::write(
        &ui,
        format!(
            "{py}\nimport sys, time\nR = '─' * 70\ndef box(foot, above):\n    sys.stdout.write('\\033[2J\\033[H' + above + '\\r\\n' + R + '\\r\\n❯ \\r\\n' + R + '\\r\\n  ⏸ manual mode on · ' + foot + '\\r\\n'); sys.stdout.flush()\nbox('? for shortcuts', ' ▝▝   ▝▝   ~/work')\ntime.sleep(1.5)\nend = time.time() + 4\nwhile time.time() < end:\n    box('esc to interrupt', '✽ Finagling… %d' % int(time.time() * 10)); time.sleep(0.1)\nbox('? for shortcuts', '● Done: created the files.')\ntime.sleep(60)\n"
        ),
    )
    .unwrap();
    let notes = env.dir.path().join("notes.md");
    std::fs::write(&notes, "Claude Code v2.1\n❯ the input box\n? for shortcuts · esc to interrupt\n────\n").unwrap();
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: fast_table() }).await;
    let s = session(&mut c, None).await;
    let mut servers = Vec::new();
    let mut start_in_tmux = |name: &str, cmd: String| {
        let sock = env.dir.path().join(format!("{name}.sock"));
        servers.push(TmuxServer(tmux.clone(), sock.clone()));
        sh(&format!("TERM=xterm-256color exec {} -S {} -f /dev/null new-session -s {name} {}", q(&tmux), q(&sock.to_string_lossy()), q(&cmd)))
    };
    let ui_argv = start_in_tmux("ui", format!("{}", ui.display()));
    let cat_argv = start_in_tmux("cat", format!("cat {}; sleep 60", notes.display()));
    let p = spawn(&mut c, s, ui_argv, (100, 30)).await.pane.id;
    let neg = spawn(&mut c, s, cat_argv, (100, 30)).await.pane.id;
    let a = wait_agent(&mut c, p, "claude by its UI", |a| a.app == "claude").await;
    assert_eq!((a.source, a.detail.as_deref()), (AgentSource::Screen, Some("tmux")), "{a:?}");
    wait_agent(&mut c, p, "working by the screen", |a| a.state == AgentState::Working).await;
    let d = wait_agent(&mut c, p, "done: the prompt box back after the work", |a| a.state == AgentState::Done).await;
    assert_eq!(d.source, AgentSource::Screen);
    assert!(agent_of(&mut c, neg).await.is_none(), "cat of a file about Claude Code: {:?}", trace(&c, neg));

    // opted out
    let mut t = fast_table();
    t.programs.insert("claude".into(), mmux_proto::agents::ProgramRule { fingerprint: Some(false), ..Default::default() });
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table: t }).await;
    let argv = start_in_tmux("ui2", format!("{}", ui.display()));
    let p2 = spawn(&mut c, s, argv, (100, 30)).await.pane.id;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(agent_of(&mut c, p2).await.is_none(), "fingerprint = false: {:?}", trace(&c, p2));
}
