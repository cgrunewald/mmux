//! Agents at the other end of a real `ssh` (docs/agents.md §2 "Nested"), against
//! a throwaway sshd container (`mmux-e2e-machine`, temp key, temp ssh config; the
//! real ~/.ssh, ~/.claude are never used) and an in-process mmuxd here:
//!
//! 1. `mmux agents hooks install claude --ssh box` writes the dependency-free
//!    (`--tty`) hooks into the container's ~/.claude/settings.json through its
//!    dotfiles symlink, keeps the user's hook and keys, backs up once, shows a
//!    diff, is idempotent; `status --ssh` says installed.
//! 2. A pane runs `ssh -tt box …/claude …`: presence from the ssh command line
//!    (process, via box) before any hook ran; then the remote hooks — run
//!    without a controlling terminal, like Claude Code runs them — print OSC
//!    7501 through ssh: working → blocked from the osc source.
//! 3. Interactive `ssh box`, agent started at the remote prompt: the OSC creates
//!    it (via box); the SessionEnd hook (`ended=1`) ends it; a second one goes
//!    when ssh leaves the front.
//! 4. The agent inside tmux on the remote (`allow-passthrough on`): the hook
//!    wraps the OSC in tmux's DCS passthrough; it arrives.
//! 5. No hooks at all: presence from the command line, state from the screen
//!    heuristic on the outer pane (working → blocked).
//!
//! Needs docker and the `mmux-e2e-machine` image (scripts/e2e-up.sh builds it);
//! without them the test prints SKIP and passes. The container is removed at
//! the end, pass or fail.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use mmux_proto::{
    agents::{m as am, t as at, AgentConfigureParams, AgentInfo, AgentSource, AgentState, AgentStateEvent, AgentTable, AgentTiming},
    ids::{PaneId, SessionId},
    methods::{m, Empty, HostSubscribeParams, PaneSpawnParams, PaneWriteParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::{server, testclient::TestClient, Config, Daemon};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
const IMAGE: &str = "mmux-e2e-machine:latest";
const WAIT: Duration = Duration::from_secs(25);

fn docker_bin() -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let cands = [std::env::var("MMUX_DOCKER").unwrap_or_default(), "docker".into(), format!("{home}/.rd/bin/docker"), "/usr/local/bin/docker".into()];
    cands.into_iter().filter(|c| !c.is_empty()).find(|c| Command::new(c).args(["image", "inspect", IMAGE]).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()))
}

struct Box_ {
    docker: String,
    id: String,
}

impl Box_ {
    fn exec(&self, user: &str, script: &str) -> String {
        let o = Command::new(&self.docker).args(["exec", "-u", user, &self.id, "sh", "-c", script]).output().unwrap();
        assert!(o.status.success(), "docker exec {script}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }
    fn put(&self, path: &str, body: &str, mode: &str) {
        let mut c = Command::new(&self.docker).args(["exec", "-i", "-u", "dev", &self.id, "sh", "-c", &format!("mkdir -p \"$(dirname {path})\" && cat > {path} && chmod {mode} {path}")]).stdin(Stdio::piped()).spawn().unwrap();
        use std::io::Write;
        c.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success(), "put {path}");
    }
}

impl Drop for Box_ {
    fn drop(&mut self) { let _ = Command::new(&self.docker).args(["rm", "-f", &self.id]).output(); }
}

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// The container, a key for it, and `<dir>/bin/ssh`: real ssh with a temp config (host `box`).
fn up(dir: &Path) -> Option<(Box_, PathBuf)> {
    let docker = docker_bin()?;
    let name = format!("mmux-agents-ssh-{}", std::process::id());
    let o = Command::new(&docker).args(["run", "-d", "--rm", "--name", &name, "-p", "127.0.0.1::22", "-e", "DEV_SHELL=bash", IMAGE]).output().unwrap();
    assert!(o.status.success(), "docker run: {}", String::from_utf8_lossy(&o.stderr));
    let b = Box_ { docker: docker.clone(), id: String::from_utf8_lossy(&o.stdout).trim().to_string() };
    let key = dir.join("key");
    assert!(Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", ""]).arg("-f").arg(&key).status().unwrap().success());
    let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    b.put("/home/dev/.ssh/authorized_keys", &pubkey, "600");
    let port = String::from_utf8_lossy(&Command::new(&docker).args(["port", &b.id, "22"]).output().unwrap().stdout).trim().rsplit(':').next().unwrap().to_string();
    let cfg = dir.join("ssh_config");
    std::fs::write(
        &cfg,
        format!(
            "Host box\n  HostName 127.0.0.1\n  Port {port}\n  User dev\n  IdentityFile {}\n  IdentitiesOnly yes\n  IdentityAgent none\n  StrictHostKeyChecking no\n  UserKnownHostsFile {}\n  LogLevel ERROR\n  ControlMaster no\n  ControlPath none\n",
            key.display(),
            dir.join("known_hosts").display()
        ),
    )
    .unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ssh = bin.join("ssh");
    std::fs::write(&ssh, format!("#!/bin/sh\nexec /usr/bin/ssh -F {} \"$@\"\n", cfg.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..60 {
        if Command::new(&ssh).args(["box", "true"]).stdin(Stdio::null()).output().is_ok_and(|o| o.status.success()) {
            return Some((b, ssh));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("sshd in {} never answered", b.id);
}

/// The hooks Claude Code would run, for the fake agent's `--hook-cmd`: the
/// installed command of the event for that state, started in its own session
/// with no controlling terminal (Claude Code: "command hooks run in their own
/// session without a controlling terminal").
const HOOK: &str = r##"#!/usr/bin/python3 -I
import json, os, subprocess, sys
ev = {"working": "UserPromptSubmit", "blocked": "PermissionRequest", "done": "Stop", "idle": "SessionStart", "end": "SessionEnd"}[sys.argv[1]]
d = json.load(open(os.path.expanduser("~/.claude/settings.json")))
for g in d["hooks"][ev]:
    for h in g["hooks"]:
        if h["command"].endswith("#mmux-agents"):
            subprocess.run(["sh", "-c", h["command"]], input=b'{"hook_event_name": "' + ev.encode() + b'"}', start_new_session=True, check=True)
"##;

struct D {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
}

fn daemon() -> D {
    let dir = tmp("mas");
    let sock = dir.path().join("d.sock");
    let mut cfg = Config::new(sock.clone());
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("plugins"));
    let daemon = Daemon::new(cfg);
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    D { _dir: dir, sock, _daemon: daemon }
}

async fn client(d: &D) -> TestClient {
    let mut c = TestClient::connect(&d.sock).await.unwrap();
    c.hello().await.unwrap();
    let _: Empty = c.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: vec!["agent.state".into()] }).await;
    let table = AgentTable { timing: AgentTiming { appear_ms: 200, scan_ms: 200, active_window_ms: 500, quiet_ms: 1500, ..AgentTiming::default() }, ..AgentTable::default() };
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table }).await;
    c
}

async fn spawn(c: &mut TestClient, s: SessionId, script: &str) -> PaneId {
    let argv = vec!["/bin/sh".into(), "-c".into(), script.into()];
    let r = c.ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Command, argv: Some(argv), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false }).await;
    c.credit(r.channel, c.window).await.unwrap();
    r.pane.id
}

async fn agent_of(c: &mut TestClient, pane: PaneId) -> Option<AgentInfo> { c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().find(|a| a.pane == pane) }

fn events(c: &TestClient, pane: PaneId) -> Vec<AgentStateEvent> {
    c.events.iter().filter(|e| e.topic == "agent.state").filter_map(|e| e.decode::<at::AgentStateChanged>().ok()).filter(|e| e.agent.pane == pane).collect()
}

fn trace(c: &TestClient, pane: PaneId) -> Vec<String> {
    events(c, pane).iter().map(|e| format!("{}:{}:{}:{:?}{}", e.agent.app, e.agent.state.as_str(), e.agent.source.as_str(), e.agent.via, if e.gone { ":gone" } else { "" })).collect()
}

async fn wait_agent(c: &mut TestClient, pane: PaneId, what: &str, pred: impl Fn(&AgentInfo) -> bool) -> AgentInfo {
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

async fn wait_gone(c: &mut TestClient, pane: PaneId, what: &str) {
    assert!(c.wait_until(WAIT, |c| events(c, pane).iter().any(|e| e.gone)).await, "{what}: {:?}", trace(c, pane));
}

async fn write(c: &mut TestClient, pane: PaneId, s: &str) { let _: Empty = c.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: s.as_bytes().to_vec() }).await; }

fn mmux(dir: &Path, ssh: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(MMUX)
        .args(args)
        .env("HOME", dir.join("home"))
        .env("MMUX_HOOKS_SSH", ssh)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_through_real_ssh() {
    let dir = tmp("mss");
    let Some((b, ssh)) = up(dir.path()) else {
        eprintln!("SKIP: no docker or no {IMAGE} (scripts/e2e-up.sh builds it)");
        return;
    };
    std::fs::create_dir_all(dir.path().join("home")).unwrap();

    // ---- 1. install over ssh, through a dotfiles symlink, keeping the user's hook
    let mine = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"echo mine\"\n          }\n        ]\n      }\n    ]\n  }\n}\n";
    b.put("/home/dev/dotfiles/claude.json", mine, "644");
    b.exec("dev", "mkdir -p ~/.claude && ln -s ../dotfiles/claude.json ~/.claude/settings.json");
    let (code, out, err) = mmux(dir.path(), &ssh, &["agents", "hooks", "install", "claude", "--ssh", "box", "--yes"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("--- box:/home/dev/.claude/settings.json") && out.contains("+") && out.contains("updated box:/home/dev/.claude/settings.json"), "diff then update: {out}");
    assert_eq!(b.exec("dev", "readlink ~/.claude/settings.json").trim(), "../dotfiles/claude.json", "the link stays");
    let target: serde_json::Value = serde_json::from_str(&b.exec("dev", "cat ~/dotfiles/claude.json")).unwrap();
    assert_eq!(target["model"], "opus");
    let stop: Vec<&str> = target["hooks"]["Stop"].as_array().unwrap().iter().flat_map(|g| g["hooks"].as_array().unwrap()).map(|h| h["command"].as_str().unwrap()).collect();
    assert_eq!(stop.len(), 2, "{stop:?}");
    assert_eq!(stop[0], "echo mine");
    assert!(stop[1].contains("7501;state=done:app=claude") && stop[1].ends_with("#mmux-agents") && !stop[1].contains("mmux agents"), "{stop:?}");
    assert_eq!(b.exec("dev", "cat ~/.claude/settings.json.mmux-bak"), mine, "backup of the original, once");
    let (code, out, _) = mmux(dir.path(), &ssh, &["agents", "hooks", "install", "claude", "--ssh", "box"]);
    assert_eq!((code, out.trim()), (0, "box: no change"), "idempotent");
    let (_, out, _) = mmux(dir.path(), &ssh, &["agents", "hooks", "status", "claude", "--ssh", "box"]);
    assert!(out.starts_with("claude: installed (/home/dev/.claude/settings.json) [--tty]"), "{out}");
    let (_, out, _) = mmux(dir.path(), &ssh, &["agents", "hooks", "uninstall", "claude", "--ssh", "box", "--dry-run"]);
    assert!(out.contains("-") && out.contains("#mmux-agents"), "dry-run uninstall shows the diff: {out}");
    assert_eq!(b.exec("dev", "grep -c mmux-agents ~/dotfiles/claude.json").trim(), "11", "dry run wrote nothing");

    // the agent and the hook runner on the box; tmux with passthrough
    let agent = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../mmuxd/tests/fixtures/agents/fake-agent.py")).unwrap();
    let agent = format!("#!/usr/bin/python3 -I\n{}", agent.split_once('\n').unwrap().1);
    b.put("/home/dev/.local/bin/claude", &agent, "755");
    b.put("/home/dev/hook", HOOK, "755");
    b.put("/home/dev/tmux.conf", "set -g allow-passthrough on\n", "644");
    let claude = "/home/dev/.local/bin/claude";

    let d = daemon();
    let mut c = client(&d).await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "ssh".into(), worktree: None, cwd: None }).await.id;
    let ssh_cmd = ssh.display().to_string();

    // ---- 2. `ssh -tt box claude …`: presence from the command line, then OSC from the remote hooks
    let p2 = spawn(&mut c, s, &format!("exec {ssh_cmd} -tt box {claude} --hook-cmd /home/dev/hook --script sleep:4,work:2,ask")).await;
    let a = wait_agent(&mut c, p2, "presence from `ssh box claude`", |a| a.app == "claude").await;
    assert_eq!((a.state, a.source, a.via.as_deref(), a.detail.as_deref(), a.cwd.as_deref()), (AgentState::Idle, AgentSource::Process, Some("box"), Some("ssh box"), None), "{a:?}");
    let w = wait_agent(&mut c, p2, "working from the remote hook", |a| a.state == AgentState::Working).await;
    assert_eq!((w.source, w.via.as_deref()), (AgentSource::Osc, Some("box")), "{w:?}");
    let bl = wait_agent(&mut c, p2, "blocked from the remote hook", |a| a.state == AgentState::Blocked).await;
    assert_eq!(bl.source, AgentSource::Osc, "{bl:?}");

    // ---- 3. interactive ssh, agent at the remote prompt: OSC creates it; SessionEnd ends it; ssh leaving ends the next
    let p3 = spawn(&mut c, s, &format!("{ssh_cmd} -tt box; sleep 60")).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    write(&mut c, p3, &format!("{claude} --hook-cmd /home/dev/hook --script work:1,done\r")).await;
    let dn = wait_agent(&mut c, p3, "done over interactive ssh", |a| a.state == AgentState::Done).await;
    assert_eq!((dn.app.as_str(), dn.source, dn.via.as_deref()), ("claude", AgentSource::Osc, Some("box")), "{dn:?}");
    write(&mut c, p3, "\x04").await; // EOF: the fake agent exits; Claude Code would run SessionEnd
    write(&mut c, p3, "/home/dev/hook end\r").await;
    wait_gone(&mut c, p3, "SessionEnd (ended=1) through ssh").await;
    assert!(agent_of(&mut c, p3).await.is_none());
    write(&mut c, p3, &format!("{claude} --hook-cmd /home/dev/hook --script idle\r")).await;
    let again = wait_agent(&mut c, p3, "a second agent", |a| a.source == AgentSource::Osc).await;
    let gone_before = events(&c, p3).iter().filter(|e| e.gone).count();
    write(&mut c, p3, "\x04").await;
    write(&mut c, p3, "exit\r").await; // ssh leaves the front: `sleep 60` is in front now
    assert!(c.wait_until(WAIT, |c| events(c, p3).iter().filter(|e| e.gone).count() > gone_before).await, "gone when ssh left: {again:?} {:?}", trace(&c, p3));

    // ---- 4. the agent inside tmux on the box: DCS passthrough
    let p4 = spawn(&mut c, s, &format!("exec {ssh_cmd} -tt box tmux -f /home/dev/tmux.conf new-session {claude} --hook-cmd /home/dev/hook --script sleep:2,work:1,ask")).await;
    let t = wait_agent(&mut c, p4, "blocked through remote tmux", |a| a.state == AgentState::Blocked).await;
    assert_eq!((t.app.as_str(), t.source, t.via.as_deref()), ("claude", AgentSource::Osc, Some("box")), "{t:?}");

    // ---- 5. no hooks: command line presence + the screen heuristic on the outer pane
    let p5 = spawn(&mut c, s, &format!("exec {ssh_cmd} -tt box {claude} --script sleep:3,work:4,ask")).await;
    let w = wait_agent(&mut c, p5, "working from the screen", |a| a.state == AgentState::Working).await;
    assert_eq!((w.source, w.via.as_deref()), (AgentSource::Screen, Some("box")), "{w:?}");
    let bl = wait_agent(&mut c, p5, "blocked from the screen", |a| a.state == AgentState::Blocked).await;
    assert_eq!(bl.source, AgentSource::Screen, "{bl:?}");
    eprintln!("traces:\n 2 {:?}\n 3 {:?}\n 4 {:?}\n 5 {:?}", trace(&c, p2), trace(&c, p3), trace(&c, p4), trace(&c, p5));
    let _ = b.exec("dev", "tmux kill-server 2>/dev/null; true");
}
