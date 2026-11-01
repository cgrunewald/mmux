//! Review-2 regressions in the daemon (docs/proof/REVIEW-2.md):
//! F1 wedged plugin vs the daemon's own event reactions, F2 event gating end
//! to end, F3 worktree session cwd, F4 dead sessions, F6 plugin pane.write /
//! pane.attach, F8 one-shot ssh never re-run, F9 redacted command lines,
//! F10 restored default shells are login shells, F14 `[git]` settings,
//! F18 `client.list`.

mod common;

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use common::*;
use mmux_proto::{
    events::t,
    ids::{PaneId, SessionId},
    methods::*,
    model::{PaneKind, ResourceKind, SessionState, Size},
    value::to_value,
    Value,
};
use mmuxd::{testclient::TestClient, Daemon};

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git").current_dir(dir).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").status().unwrap();
    assert!(st.success(), "git {args:?}");
}

fn make_repo(root: &Path) -> PathBuf {
    let r = root.join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    git(&r, &["config", "user.email", "t@example.invalid"]);
    git(&r, &["config", "user.name", "t"]);
    std::fs::write(r.join("a.txt"), "a\n").unwrap();
    git(&r, &["add", "."]);
    git(&r, &["commit", "-q", "-m", "init"]);
    r.canonicalize().unwrap()
}

async fn repo_and_worktree(c: &mut TestClient, root: &Path, session: bool) -> (mmux_proto::model::Repo, WorktreeCreateResult) {
    let repo_path = make_repo(root);
    let repo = c.ok::<m::RepoAdd>(&RepoAddParams { path: repo_path.to_string_lossy().into() }).await;
    let wt = c
        .ok::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: "feat".into(), base: None, path: None, create_session: session })
        .await;
    (repo, wt)
}

fn session_of(d: &Daemon, id: SessionId) -> mmux_proto::model::Session { d.sessions().into_iter().find(|s| s.id == id).unwrap() }

// ------------------------------------------------------------------ F3

#[tokio::test(flavor = "multi_thread")]
async fn session_create_with_worktree_starts_in_worktree() {
    let env = start().await;
    let mut c = env.client().await;
    let (_repo, wt) = repo_and_worktree(&mut c, env.dir.path(), false).await;
    let w = wt.worktree;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "feat".into(), worktree: Some(w.id), cwd: None }).await;
    assert_eq!(s.cwd, w.path, "session cwd defaults to the worktree path");
    let p = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s.id, kind: PaneKind::Command, argv: Some(sh("sleep 30")), cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await;
    assert_eq!(p.pane.cwd, w.path);
    assert_eq!(p.pane.worktree, Some(w.id), "pane belongs to the worktree");
    // an explicit cwd still wins
    let s2 = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "x".into(), worktree: Some(w.id), cwd: Some("/tmp".into()) }).await;
    assert_eq!(s2.cwd, "/tmp");
}

// ------------------------------------------------------------------ F4

#[tokio::test(flavor = "multi_thread")]
async fn worktree_remove_marks_sessions_dead_and_restore_keeps_them_dead() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["session.*"]).await;
    let (_repo, wt) = repo_and_worktree(&mut c, env.dir.path(), true).await;
    let w = wt.worktree;
    let s = wt.session.unwrap();
    let extra = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "x".into(), worktree: Some(w.id), cwd: None }).await;
    let pane = s.panes[0];
    let pid = env.daemon.pane(pane).unwrap().snapshot_info().pane.pid.unwrap() as i32;
    let other = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "unrelated".into(), worktree: None, cwd: Some("/tmp".into()) }).await;

    c.events.clear();
    c.ok::<m::WorktreeRemove>(&WorktreeRemoveParams { id: w.id, force: true }).await;
    for id in [s.id, extra.id] {
        let st = session_of(&env.daemon, id);
        assert_eq!(st.state, SessionState::Dead, "{}", st.name);
        assert!(st.panes.is_empty());
    }
    assert_eq!(session_of(&env.daemon, other.id).state, SessionState::Live);
    assert!(env.daemon.pane(pane).is_none(), "pane stopped");
    assert!(
        c.wait_until(T, |c| c.events.iter().any(|e| e.decode::<t::SessionChanged>().is_ok_and(|d| d.id == s.id && d.session.as_ref().is_some_and(|x| x.state == SessionState::Dead))))
            .await,
        "session.changed(dead) sent"
    );
    // the shell that was running in the deleted dir is gone
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "pane process {pid} still alive");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // nothing can be spawned into a dead session
    let r = c
        .call::<m::PaneSpawn>(&PaneSpawnParams { session: s.id, kind: PaneKind::Shell, argv: None, cwd: None, env: None, size: Size::default(), private: false })
        .await
        .unwrap();
    assert_eq!(r.unwrap_err().code, mmux_proto::ErrorCode::InvalidParams);

    // restart: the dead session comes back dead, with nothing started
    env.daemon.shutdown().await;
    let mut cfg = config(env.dir.path());
    cfg.socket = env.dir.path().join("run2/mmuxd.sock");
    let d2 = Daemon::new(cfg);
    let st = session_of(&d2, s.id);
    assert_eq!(st.state, SessionState::Dead);
    assert!(st.panes.is_empty());
    assert_eq!(session_of(&d2, other.id).state, SessionState::Live);
    d2.shutdown().await;
}

// ------------------------------------------------------------------ plugins

const PY_COMMANDS: [&str; 4] = ["events", "output", "call", "hang"];

/// Install the python test plugin `name` into the daemon's plugins dir.
fn install_py(dir: &Path, name: &str, permissions: &[&str]) {
    let d = dir.join("plugins").join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pyplug.py"), d.join("plugin.py")).unwrap();
    let perms = permissions.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>().join(", ");
    let mut t = format!("name = {name:?}\nversion = \"0.0.1\"\nexec = [\"python3\", \"plugin.py\"]\nactivation = [\"startup\"]\npermissions = [{perms}]\n");
    for c in PY_COMMANDS {
        t += &format!("\n[[contributes.commands]]\nid = \"{name}.{c}\"\ntitle = \"{c}\"\n");
    }
    std::fs::write(d.join("plugin.toml"), t).unwrap();
}

fn have_python() -> bool { Command::new("python3").arg("-c").arg("pass").status().is_ok_and(|s| s.success()) }

async fn py_cmd(c: &mut TestClient, plugin: &str, cmd: &str, args: serde_json::Value) -> serde_json::Value {
    let r = c
        .ok::<m::PluginCommand>(&PluginCommandParams {
            plugin: plugin.into(),
            command: format!("{plugin}.{cmd}"),
            args: mmux_plugin_host::convert::json_to_mp(&args),
            context: Value::Nil,
        })
        .await;
    mmux_plugin_host::convert::mp_to_json(&r.result)
}

async fn py_events(c: &mut TestClient, plugin: &str) -> Vec<String> { serde_json::from_value(py_cmd(c, plugin, "events", serde_json::json!({})).await).unwrap() }

async fn plugin_env(plugins: &[(&str, &[&str])]) -> Env {
    let dir = tmpdir();
    for (n, p) in plugins {
        install_py(dir.path(), n, p);
    }
    let mut cfg = config(dir.path());
    cfg.persist = false;
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = mmuxd::server::bind(&sock).unwrap();
    tokio::spawn(mmuxd::server::serve(daemon.clone(), l));
    let env = Env { dir, sock, daemon };
    for _ in 0..100 {
        if env.daemon.plugins.list().len() == plugins.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut c = env.client().await;
    for (n, _) in plugins {
        c.ok::<m::PluginEnable>(&PluginRef { plugin: (*n).into() }).await;
    }
    env
}

/// F2 end to end: a plugin with no permissions gets no events at all, not
/// even `resource.changed` carrying the bytes of a file the user opened; a
/// plugin with every permission never gets `resource.*` / `plugin.*`.
#[tokio::test(flavor = "multi_thread")]
async fn plugin_events_are_permission_gated_end_to_end() {
    if !have_python() {
        eprintln!("skip: no python3");
        return;
    }
    let all: &[&str] = &["git.read", "git.write", "pane.read", "pane.write", "pane.spawn", "fs.read", "net"];
    let env = plugin_env(&[("spy", &[]), ("all", all)]).await;
    let mut c = env.client().await;
    let secret = env.dir.path().join("credentials");
    std::fs::write(&secret, "A=1\n").unwrap();
    let r = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::File, uri: secret.to_string_lossy().into() }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(&secret, "A=2 SECRET\n").unwrap();
    let s = session(&mut c, Some("/tmp")).await;
    c.ok::<m::SessionRename>(&SessionRenameParams { session: s, name: "renamed".into() }).await;
    py_cmd(&mut c, "all", "call", serde_json::json!({"method": "notify", "params": {"level": "info", "text": "hi"}})).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _ = r;

    assert_eq!(py_events(&mut c, "spy").await, Vec::<String>::new(), "no permissions → no events");
    let got = py_events(&mut c, "all").await;
    assert!(got.iter().any(|t| t == "session.changed"), "{got:?}");
    assert!(got.iter().all(|t| !t.starts_with("resource.") && !t.starts_with("plugin.")), "{got:?}");
}

/// F1 end to end: a plugin stuck in a handler (not reading stdin) while
/// hundreds of events go out must not stop the daemon's own reactions
/// (pane cwd → pane.worktree) or other plugins.
#[tokio::test(flavor = "multi_thread")]
async fn wedged_plugin_does_not_block_daemon_reactions() {
    if !have_python() {
        eprintln!("skip: no python3");
        return;
    }
    let env = plugin_env(&[("wedge", &["pane.read"]), ("spy", &["pane.read"])]).await;
    let mut c = env.client().await;
    let mut c2 = env.client().await;
    let (_repo, wt) = repo_and_worktree(&mut c, env.dir.path(), false).await;
    // wedge the plugin: its command handler sleeps forever
    let sock = env.sock.clone();
    tokio::spawn(async move {
        let mut c = TestClient::connect(&sock).await.unwrap();
        c.hello().await.unwrap();
        let _ = c.call::<m::PluginCommand>(&PluginCommandParams { plugin: "wedge".into(), command: "wedge.hang".into(), args: Value::Nil, context: Value::Nil }).await;
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    // flood: 300 session.changed events with ~4 KiB names (≫ a 64 KiB pipe)
    let s = session(&mut c, Some("/tmp")).await;
    let pad = "n".repeat(4096);
    let t0 = Instant::now();
    for i in 0..300 {
        c.ok::<m::SessionRename>(&SessionRenameParams { session: s, name: format!("{i}{pad}") }).await;
    }
    eprintln!("300 renames in {:?}", t0.elapsed());

    // the daemon still reacts to its own events: a pane whose shell cds into
    // the worktree gets pane.worktree
    let shell = ["/bin/zsh", "/bin/bash"].into_iter().find(|s| Path::new(s).exists()).unwrap();
    let p = c2
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Shell, argv: Some(vec![shell.into()]), cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await;
    c2.credit(p.channel, c2.window).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    c2.input(p.channel, format!("cd '{}'\r", wt.worktree.path).as_bytes()).await.unwrap();
    let h = env.daemon.pane(p.pane.id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.snapshot_info().pane.worktree != Some(wt.worktree.id) {
        assert!(Instant::now() < deadline, "pane.worktree never followed the cwd (event loop wedged?)");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // the other plugin got the whole flood
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let n = py_events(&mut c, "spy").await.iter().filter(|t| *t == "session.changed").count();
        if n >= 301 {
            break;
        }
        assert!(Instant::now() < deadline, "spy got {n} session.changed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let st = env.daemon.plugins.event_stats("wedge");
    eprintln!("wedge stats: {st:?}");
    assert!(st.is_none_or(|s| s.dropped > 0), "wedge was not marked lagging: {st:?}");
}

/// F6 end to end: `pane.write` with the pane.write permission types into the
/// pane; `pane.attach` with pane.read streams its output as `pane.output`.
#[tokio::test(flavor = "multi_thread")]
async fn plugin_pane_write_and_attach_stream() {
    if !have_python() {
        eprintln!("skip: no python3");
        return;
    }
    let env = plugin_env(&[("rw", &["pane.read", "pane.write"]), ("ro", &["pane.read"])]).await;
    let mut c = env.client().await;
    let s = session(&mut c, Some("/tmp")).await;
    let p = spawn(&mut c, s, vec!["/bin/cat".into()], (80, 24)).await;
    let pane = p.pane.id.to_string();

    let r = py_cmd(&mut c, "rw", "call", serde_json::json!({"method": "pane.attach", "params": {"pane": pane}})).await;
    assert!(r.get("result").is_some(), "pane.attach: {r}");
    assert_eq!(env.daemon.plugin_stream_count("rw"), 1);
    let bytes: Vec<u8> = b"hello-from-plugin\n".to_vec();
    let r = py_cmd(&mut c, "rw", "call", serde_json::json!({"method": "pane.write", "params": {"pane": pane, "bytes": bytes}})).await;
    assert!(r.get("result").is_some(), "pane.write: {r}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = py_cmd(&mut c, "rw", "output", serde_json::json!({})).await;
        if out.as_str().unwrap_or_default().contains("hello-from-plugin") {
            break;
        }
        assert!(Instant::now() < deadline, "no pane.output: {out}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(c.text(p.channel).contains("hello-from-plugin") || c.wait_until(T, |c| c.text(p.channel).contains("hello-from-plugin")).await);
    // pane.read alone can't write
    let r = py_cmd(&mut c, "ro", "call", serde_json::json!({"method": "pane.write", "params": {"pane": pane, "bytes": [104]}})).await;
    assert_eq!(r["error"]["code"], serde_json::json!(-32001), "{r}");
    // detach stops the stream
    let r = py_cmd(&mut c, "rw", "call", serde_json::json!({"method": "pane.detach", "params": {"pane": pane}})).await;
    assert!(r.get("result").is_some(), "pane.detach: {r}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.daemon.plugin_stream_count("rw") != 0 {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ------------------------------------------------------------------ F8 / F9 / F10

/// The real `ssh` with a private config whose `ProxyCommand` stands in for
/// the network: each connection attempt logs one line, then hangs (no
/// banner), so `ssh` stays the foreground program. Nothing leaves the host.
fn fake_ssh(root: &Path) -> (PathBuf, PathBuf) {
    let log = root.join("ssh-runs.log");
    std::fs::create_dir_all(root.join("work")).unwrap();
    let cfg = root.join("ssh_config");
    std::fs::write(
        &cfg,
        format!(
            "Host prod\n  ProxyCommand /bin/sh -c 'echo SSH-RAN >> {}; exec sleep 20'\n  BatchMode yes\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n",
            log.display()
        ),
    )
    .unwrap();
    (cfg, log)
}

async fn shell_pane(c: &mut TestClient, s: SessionId, env: &[(&str, &str)]) -> PaneSpawnResult {
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s,
            kind: PaneKind::Shell,
            argv: None,
            cwd: None,
            env: Some(env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
            size: Size { cols: 120, rows: 30 },
            private: false,
        })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    r
}

async fn wait_text(d: &Arc<Daemon>, c: &mut TestClient, pane: PaneId, needle: &str) -> String {
    let deadline = Instant::now() + T;
    loop {
        let snap = c.ok::<m::PaneSnapshot>(&PaneRef { pane }).await;
        let text = String::from_utf8_lossy(&snap.bytes).into_owned();
        // a match that is not just the echo of the typed `…$0` command line
        if text.match_indices(needle).any(|(i, _)| !text[i + needle.len()..].starts_with('$')) {
            return text;
        }
        assert!(Instant::now() < deadline, "{needle:?} never shown in {pane}; screen:\n{text}\npane: {:?}", d.pane(pane).map(|h| h.snapshot_info().pane));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_never_reruns_one_shots_redacts_secrets_and_keeps_login_shells() {
    let zsh = "/bin/zsh";
    if !Path::new(zsh).exists() {
        eprintln!("skip: no zsh");
        return;
    }
    let dir = tmpdir();
    if !Path::new("/usr/bin/ssh").exists() {
        eprintln!("skip: no ssh");
        return;
    }
    let (ssh_cfg, log) = fake_ssh(dir.path());
    let work = dir.path().join("work").canonicalize().unwrap();
    let mk = |sock: &str| {
        let mut cfg = config(dir.path());
        cfg.socket = dir.path().join(sock);
        cfg.default_shell = Some(zsh.into());
        cfg
    };
    let cfg = mk("run/mmuxd.sock");
    let sock = cfg.socket.clone();
    let d1 = Daemon::new(cfg);
    tokio::spawn(mmuxd::server::serve(d1.clone(), mmuxd::server::bind(&sock).unwrap()));
    let mut c = TestClient::connect(&sock).await.unwrap();
    c.hello().await.unwrap();
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "r".into(), worktree: None, cwd: Some(work.to_string_lossy().into()) }).await.id;
    // full path: a login shell's path_helper would put /usr/bin (the real ssh) first
    let ssh = shell_pane(&mut c, s, &[]).await;
    let sec = shell_pane(&mut c, s, &[]).await;
    let login = shell_pane(&mut c, s, &[]).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    c.input(login.channel, b"echo ARG0=$0.\r").await.unwrap();
    let before = wait_text(&d1, &mut c, login.pane.id, "ARG0=-").await;
    assert!(before.contains("ARG0=-zsh."), "fresh default shell is a login shell:\n{before}");

    c.input(ssh.channel, format!("ssh -F {} prod 'sudo systemctl restart api'\r", ssh_cfg.display()).as_bytes()).await.unwrap();
    c.input(sec.channel, b"export GITHUB_TOKEN=ghp_abcdefSECRET1234567; mysql -p'hunter2' 2>/dev/null; sleep 30\r").await.unwrap();
    let deadline = Instant::now() + T;
    loop {
        let a = d1.pane(ssh.pane.id).unwrap().snapshot_info().pane;
        let b = d1.pane(sec.pane.id).unwrap().snapshot_info().pane;
        if a.program.as_deref() == Some("ssh") && a.command_running && b.command_running && std::fs::read_to_string(&log).is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "commands never started: {a:?} {b:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await; // journal fsync
    let pids: Vec<i32> = [&ssh, &sec, &login].iter().filter_map(|p| d1.pane(p.pane.id).unwrap().snapshot_info().pane.pid).map(|p| p as i32).collect();
    d1.shutdown().await;
    drop(c);
    for f in ["journal.log", "state.snap"] {
        let t = std::fs::read_to_string(dir.path().join("state").join(f)).unwrap_or_default();
        assert!(!t.contains("ghp_abcdefSECRET1234567") && !t.contains("hunter2"), "secret saved in {f}:\n{t}");
    }
    // the old shells (we started them) must not keep writing to the log
    for pid in pids {
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }

    let cfg = mk("run2/mmuxd.sock");
    let sock = cfg.socket.clone();
    let d2 = Daemon::new(cfg);
    tokio::spawn(mmuxd::server::serve(d2.clone(), mmuxd::server::bind(&sock).unwrap()));
    let mut c = TestClient::connect(&sock).await.unwrap();
    c.hello().await.unwrap();

    let t = wait_text(&d2, &mut c, ssh.pane.id, "prod 'sudo systemctl restart api'").await;
    assert!(t.contains("was running: "), "{t}");
    assert!(!t.contains("resuming"), "{t}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let runs = std::fs::read_to_string(&log).unwrap();
    assert_eq!(runs.lines().count(), 1, "one-shot remote command re-ran on restore:\n{runs}");

    let t = wait_text(&d2, &mut c, sec.pane.id, "was running:").await;
    // (the screen itself still shows what was typed; the banner and the
    // journal only have the redacted line)
    let banner = t.lines().find(|l| l.contains("was running:")).unwrap_or_default().to_owned();
    assert!(banner.contains("GITHUB_TOKEN=‹redacted›") && !banner.contains("ghp_abcdef") && !banner.contains("hunter2"), "{banner}");
    let r = c.call::<m::PaneRerun>(&PaneRerunParams { pane: sec.pane.id }).await.unwrap();
    assert_eq!(r.unwrap_err().code, mmux_proto::ErrorCode::InvalidParams, "redacted command is not re-run");

    // the restored default shell is a login shell again
    let r = c.ok::<m::PaneAttach>(&PaneAttachParams { pane: login.pane.id, resume_seq: None }).await;
    c.credit(r.channel, c.window).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    c.input(r.channel, b"echo AFTER0=$0.\r").await.unwrap();
    let after = wait_text(&d2, &mut c, login.pane.id, "AFTER0=").await;
    let after: String = after.match_indices("AFTER0=").map(|(i, _)| after[i..].chars().take(14).collect::<String>()).filter(|x| !x.starts_with("AFTER0=$")).collect();
    assert!(after.contains("AFTER0=-zsh."), "restored default shell is not a login shell:\n{after}");
    d2.shutdown().await;
    for h in d2.sessions().iter().flat_map(|s| s.panes.clone()) {
        if let Some(pid) = d2.pane(h).and_then(|h| h.snapshot_info().pane.pid) {
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}

// ------------------------------------------------------------------ F14 / F18

#[tokio::test(flavor = "multi_thread")]
async fn git_settings_from_daemon_toml() {
    let root = tmpdir();
    let repo_path = make_repo(root.path());
    let wt_root = root.path().join("elsewhere");
    let toml = format!("[git]\nwatch_budget = 1\npoll_interval_ms = 200\n[git.worktree_roots]\n{:?} = {:?}\n", repo_path.to_string_lossy(), wt_root.to_string_lossy());
    let env = start_with(|c| c.daemon = mmuxd::config::DaemonConfig::parse(&toml).unwrap()).await;
    assert_eq!(env.daemon.git.config().watch_budget, 1);
    assert_eq!(env.daemon.git.config().poll_interval, Duration::from_millis(200));
    let mut c = env.client().await;
    let repo = c.ok::<m::RepoAdd>(&RepoAddParams { path: repo_path.to_string_lossy().into() }).await;
    let wt = c.ok::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: "b1".into(), base: None, path: None, create_session: false }).await;
    assert_eq!(PathBuf::from(&wt.worktree.path).canonicalize().unwrap(), wt_root.join("b1").canonicalize().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn client_list_reports_attached_clients() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    let s = session(&mut a, Some("/tmp")).await;
    let p = spawn(&mut a, s, sh("sleep 30"), (80, 24)).await;
    a.ok::<m::PaneFocus>(&PaneRef { pane: p.pane.id }).await;
    let v = b.call_raw(mmuxd::daemon::CLIENT_LIST, to_value(&Empty {}).unwrap()).await.unwrap().unwrap();
    let r: mmuxd::daemon::ClientListResult = mmux_proto::value::from_value(&v).unwrap();
    assert_eq!(r.clients.len(), 2, "{r:?}");
    let ca = r.clients.iter().find(|c| c.attached_panes == vec![p.pane.id]).expect("client a attached");
    assert_eq!(ca.active_pane, Some(p.pane.id));
    assert!(ca.focused_at > 0);
    assert!(!ca.name.is_empty());
    assert!(r.clients.iter().any(|c| c.attached_panes.is_empty()), "client b");
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let v = b.call_raw(mmuxd::daemon::CLIENT_LIST, to_value(&Empty {}).unwrap()).await.unwrap().unwrap();
    let r: mmuxd::daemon::ClientListResult = mmux_proto::value::from_value(&v).unwrap();
    assert_eq!(r.clients.len(), 1, "closed connection drops out: {r:?}");
}

// ------------------------------------------------------------------ F19 exit_empty

/// §15 `[daemon] exit_empty`: with it on, the daemon exits once the last
/// session is gone and no client is connected; off (default), it stays.
#[tokio::test(flavor = "multi_thread")]
async fn exit_empty_exits_only_when_enabled_and_empty() {
    for enabled in [true, false] {
        let h = Home::new();
        std::fs::create_dir_all(h.root.join("config/mmux")).unwrap();
        std::fs::write(h.root.join("config/mmux/daemon.toml"), format!("[daemon]\nexit_empty = {enabled}\n")).unwrap();
        assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
        let pid = h.wait_new_pid(None).await;
        let mut c = h.client().await;
        let s = session(&mut c, Some("/tmp")).await;
        // a session alone keeps it alive, even with no client
        drop(c);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "exit_empty={enabled}: exited while a session exists");
        let mut c = h.client().await;
        c.ok::<m::SessionKill>(&SessionRef { session: s }).await;
        // a connected client alone keeps it alive
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "exit_empty={enabled}: exited with a client connected");
        drop(c);
        // the daemon waits 10 s of continuous emptiness before exiting
        let deadline = Instant::now() + Duration::from_secs(if enabled { 20 } else { 13 });
        let mut alive = true;
        while Instant::now() < deadline {
            if unsafe { libc::kill(pid, 0) } != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if enabled {
            assert!(!alive, "exit_empty=true: still running with no sessions and no clients");
        } else {
            assert!(alive, "exit_empty=false: exited");
            unsafe { libc::kill(pid, libc::SIGTERM) };
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}
