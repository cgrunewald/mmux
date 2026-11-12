//! mmux-git + mmux-plugin-host wired into the daemon, end to end over the
//! socket with a real temp repo: worktree → session, git.changed latency,
//! git.diff + hunk staging, resources (inline, DATA, FETCH), PORTFWD to a
//! local http server, journal restore of repos, OSC 133 D refresh, plugins
//! (hello-world command + notify, pr-status view via plugin→daemon git.status),
//! pane.decorate / pane.write, F23 unknown frame kinds.

mod common;

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use common::*;
use mmux_proto::{
    events::t,
    frame::{Frame, FrameKind},
    methods::*,
    model::{DiffScope, PaneKind, ResourceKind, Size},
    stream::FetchMsg,
    value::to_value,
    Value,
};
use mmuxd::testclient::TestClient;

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git").current_dir(dir).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").status().unwrap();
    assert!(st.success(), "git {args:?}");
}

/// `<tmp>/repo` with one commit on `main` (notes.txt, 20 lines).
fn make_repo(root: &Path) -> PathBuf {
    let r = root.join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    git(&r, &["config", "user.email", "t@example.invalid"]);
    git(&r, &["config", "user.name", "t"]);
    let body: String = (1..=20).map(|i| format!("line {i}\n")).collect();
    std::fs::write(r.join("notes.txt"), body).unwrap();
    git(&r, &["add", "."]);
    git(&r, &["commit", "-q", "-m", "init"]);
    r.canonicalize().unwrap()
}

async fn setup(c: &mut TestClient, root: &Path) -> (PathBuf, mmux_proto::model::Repo, WorktreeCreateResult) {
    let repo_path = make_repo(root);
    let repo = c.ok::<m::RepoAdd>(&RepoAddParams { path: repo_path.to_string_lossy().into() }).await;
    let wt = c
        .ok::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: "feature".into(), base: None, path: None, create_session: true })
        .await;
    (repo_path, repo, wt)
}

#[tokio::test(flavor = "multi_thread")]
async fn git_worktree_session_changed_diff_stage() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["git.*", "worktree.*", "session.*", "resource.*"]).await;
    let (_repo_path, repo, wt) = setup(&mut c, env.dir.path()).await;
    let w = wt.worktree.clone();
    assert_eq!(w.branch.as_deref(), Some("feature"));
    let wt_path = PathBuf::from(&w.path);
    assert!(wt_path.join("notes.txt").exists());

    // worktree.create{create_session} → session with one shell in the worktree
    let s = wt.session.clone().expect("session created");
    assert_eq!(s.worktree_id, Some(w.id));
    assert_eq!(s.panes.len(), 1);
    let h = env.daemon.pane(s.panes[0]).unwrap();
    let info = h.snapshot_info().pane;
    assert_eq!(info.worktree, Some(w.id), "pane.worktree from cwd");
    assert_eq!(PathBuf::from(&info.cwd), wt_path);
    let list = c.ok::<m::WorktreeList>(&WorktreeListParams { repo: repo.id }).await;
    assert_eq!(list.worktrees.len(), 2);

    // edit a file → git.changed over the socket within 300 ms
    // The watcher may still be arming (repo.add / worktree.create wait at most
    // mmux_git::service::WATCH_ARM_WAIT for it; FSEvents registration took up to
    // 28 s under build load), then let FSEvents settle.
    assert!(env.daemon.git.wait_watching(w.id, Duration::from_secs(300)).await, "watcher never armed");
    tokio::time::sleep(Duration::from_millis(400)).await;
    c.events.clear();
    let body = std::fs::read_to_string(wt_path.join("notes.txt")).unwrap().replace("line 3\n", "line 3 changed\n").replace("line 18\n", "line 18 changed\n");
    let t0 = Instant::now();
    std::fs::write(wt_path.join("notes.txt"), body).unwrap();
    assert!(c.wait_until(Duration::from_secs(3), |c| c.events.iter().any(|e| e.decode::<t::GitChanged>().is_ok_and(|g| g.worktree == w.id && g.summary.unstaged == 1))).await);
    let dt = t0.elapsed();
    eprintln!("git.changed after {dt:?}");
    assert!(dt <= Duration::from_millis(300), "git.changed took {dt:?}");

    // git.diff over the wire: two hunks
    let d = c.ok::<m::GitDiff>(&GitDiffParams { worktree: w.id, scope: DiffScope::Unstaged, base: None, paths: None, context: None, cursor: None }).await;
    assert_eq!(d.files.len(), 1);
    assert_eq!(d.files[0].hunks.len(), 2, "{:?}", d.files[0].hunks);
    // stage only the first hunk
    let first = d.files[0].hunks[0].id.clone();
    c.ok::<m::GitStage>(&GitStageParams { worktree: w.id, paths: vec![], hunks: vec![first] }).await;
    let st = c.ok::<m::GitStatus>(&WorktreeRef { worktree: w.id }).await;
    assert_eq!((st.staged, st.unstaged), (1, 1));
    let staged = c.ok::<m::GitDiff>(&GitDiffParams { worktree: w.id, scope: DiffScope::Staged, base: None, paths: None, context: None, cursor: None }).await;
    assert_eq!(staged.files[0].hunks.len(), 1);
    assert!(format!("{:?}", staged.files[0].hunks[0].lines).contains("line 3 changed"), "first hunk staged");

    // live pane blocks worktree.remove (busy) unless forced
    let r = c.call::<m::WorktreeRemove>(&WorktreeRemoveParams { id: w.id, force: false }).await.unwrap();
    assert_eq!(r.unwrap_err().code, mmux_proto::ErrorCode::Busy);
}

#[tokio::test(flavor = "multi_thread")]
async fn resource_picker_nonrepo_root() {
    let env = start().await;
    let mut c = env.client().await;
    let dir = env.dir.path().join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("small.txt"), "tiny").unwrap();
    // A non-repo cwd arrives over the wire. Open the fuzzy result verbatim.
    let list = c.ok::<m::ResourceList>(&ResourceListParams {
        root: Some(dir.to_string_lossy().into()),
        kind: None,
        query: "smltxt".into(),
    }).await;
    assert_eq!(list.resources.len(), 1);
    let file = &list.resources[0].resource;
    assert_eq!(file.uri, dir.join("small.txt").to_string_lossy());
    assert_eq!(file.kind, ResourceKind::File);
    let r = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: file.kind.clone(), uri: file.uri.clone() }).await;
    let ResourceContent::Inline { bytes, .. } = r.content else { panic!("inline") };
    assert_eq!(bytes, b"tiny");
}

#[tokio::test(flavor = "multi_thread")]
async fn resources_inline_data_fetch_and_portfwd() {
    let env = start().await;
    let mut c = env.client().await;
    let dir = env.dir.path().join("site");
    std::fs::create_dir_all(dir.join("css")).unwrap();
    std::fs::write(dir.join("index.html"), "<html><link href=css/a.css></html>").unwrap();
    std::fs::write(dir.join("css/a.css"), "body{color:red}").unwrap();
    std::fs::write(dir.join("small.txt"), "tiny").unwrap();
    let big: Vec<u8> = (0..600_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    std::fs::write(dir.join("big.log"), &big).unwrap();

    // inline file
    let r = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::File, uri: dir.join("small.txt").to_string_lossy().into() }).await;
    let ResourceContent::Inline { bytes, .. } = r.content else { panic!("inline") };
    assert_eq!(bytes, b"tiny");

    // big file → DATA stream with credit
    let r = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::File, uri: dir.join("big.log").to_string_lossy().into() }).await;
    let ResourceContent::Stream { channel, kind } = r.content else { panic!("stream") };
    assert_eq!(kind, StreamKind::Data);
    c.credit(channel, c.window).await.unwrap();
    assert!(c.wait_until(T, |c| c.chan(channel).data.len() >= big.len()).await);
    assert_eq!(c.chan(channel).data, big);
    assert_eq!(c.chan(channel).gaps, 0);
    c.ok::<m::ResourceClose>(&ResourceRef { id: r.id }).await;

    // page → FETCH server rooted at the page's dir
    let r = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::Page, uri: dir.join("index.html").to_string_lossy().into() }).await;
    let ResourceContent::Stream { channel, kind } = r.content else { panic!("stream") };
    assert_eq!(kind, StreamKind::Fetch);
    for (req, path) in [(1u32, "css/a.css"), (2, "../small.txt"), (3, "nope.js")] {
        c.send(Frame::fetch(channel, &FetchMsg::Request { req, path: path.into() }).unwrap()).await.unwrap();
    }
    assert!(c.wait_until(T, |c| c.chan(channel).raw.iter().filter(|f| f.kind == FrameKind::Fetch).count() >= 3).await);
    let mut got = std::collections::BTreeMap::new();
    for f in c.chan(channel).raw.iter().filter(|f| f.kind == FrameKind::Fetch) {
        if let FetchMsg::Response { req, status, body, .. } = f.fetch_msg().unwrap() {
            got.insert(req, (status, body));
        }
    }
    assert_eq!(got[&1], (200, b"body{color:red}".to_vec()));
    assert_eq!(got[&2].0, 403, "escape refused");
    assert_eq!(got[&3].0, 404);

    // portfwd to a local http server
    let Ok(py) = which("python3") else {
        eprintln!("python3 missing; portfwd part skipped");
        return;
    };
    let port = free_port();
    let mut srv = tokio::process::Command::new(py)
        .args(["-m", "http.server", &port.to_string(), "--bind", "127.0.0.1"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // python's start is seconds on a loaded machine: wait for it, capped
    assert!(mmux_testkit::wait_until_async(mmux_testkit::CAP, || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()).await, "http.server never listened");
    let url = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::Url, uri: format!(":{port}") }).await;
    for target in [PortFwdOpenParams::port(port), PortFwdOpenParams::resource(url.id)] {
        let pf = c.ok::<m::ResourcePortfwdOpen>(&target).await;
        let ch = pf.channel;
        c.credit(ch, c.window).await.unwrap();
        c.send(Frame::portfwd(ch, b"GET /big.log HTTP/1.0\r\nHost: x\r\n\r\n".to_vec())).await.unwrap();
        assert!(c.wait_until(T, |c| c.chan(ch).closed.is_some()).await, "server closes after the response");
        let data = c.chan(ch).data;
        let text = String::from_utf8_lossy(&data[..200.min(data.len())]).into_owned();
        assert!(text.starts_with("HTTP/1.0 200"), "{text}");
        assert!(data.len() > big.len(), "whole body forwarded ({} bytes)", data.len());
        assert!(c.chan(ch).raw.iter().any(|f| f.kind == FrameKind::Credit), "daemon grants PORTFWD credit");
    }
    // nothing listening → error, connection fine
    let r = c.call::<m::ResourcePortfwdOpen>(&PortFwdOpenParams::port(free_port())).await.unwrap();
    assert!(r.is_err());
    let _ = srv.kill().await;
}

fn which(cmd: &str) -> Result<String, ()> {
    let o = Command::new("sh").args(["-c", &format!("command -v {cmd}")]).output().map_err(|_| ())?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    if s.is_empty() { Err(()) } else { Ok(s) }
}

/// A free port below the ephemeral range, for a port the code under test binds from config
/// ([`mmux_testkit::free_port`]: never a just-released `:0` port a parallel `connect` can take).
fn free_port() -> u16 { mmux_testkit::free_port() }

/// Repos + worktree ids survive a restart (journal); sessions still point at them.
#[tokio::test(flavor = "multi_thread")]
async fn repos_restored_with_same_ids() {
    let env = start().await;
    let mut c = env.client().await;
    let (_p, repo, wt) = setup(&mut c, env.dir.path()).await;
    let sid = wt.session.unwrap().id;
    env.daemon.shutdown().await;
    let mut cfg = config(env.dir.path());
    cfg.socket = env.dir.path().join("run2/mmuxd.sock");
    let sock = cfg.socket.clone();
    let d2 = mmuxd::Daemon::new(cfg);
    let l = mmuxd::server::bind(&sock).unwrap();
    tokio::spawn(mmuxd::server::serve(d2.clone(), l));
    let mut c2 = TestClient::connect(&sock).await.unwrap();
    c2.hello().await.unwrap();
    let mut repos = Vec::new();
    for _ in 0..100 {
        repos = c2.ok::<m::RepoList>(&Empty {}).await.repos;
        if !repos.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].id, repo.id);
    let wts = c2.ok::<m::WorktreeList>(&WorktreeListParams { repo: repo.id }).await.worktrees;
    assert!(wts.iter().any(|w| w.id == wt.worktree.id), "worktree id stable");
    let s = c2.ok::<m::SessionList>(&Empty {}).await.sessions.into_iter().find(|s| s.id == sid).unwrap();
    assert_eq!(s.worktree_id, Some(wt.worktree.id));
    // restored pane derives its worktree again
    let p = d2.pane(s.panes[0]).unwrap();
    for _ in 0..50 {
        if p.snapshot_info().pane.worktree.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(p.snapshot_info().pane.worktree, Some(wt.worktree.id));
}

/// G7: with the watcher off, OSC 133;D (command finished) in a worktree
/// pane still refreshes git status.
#[tokio::test(flavor = "multi_thread")]
async fn command_finished_refreshes_git() {
    let shell = ["/bin/zsh", "/usr/bin/zsh", "/bin/bash"].into_iter().find(|s| Path::new(s).exists()).unwrap();
    let env = start_with(|c| c.git_watch = false).await;
    let mut c = env.client().await;
    subscribe(&mut c, &["git.*", "pane.*"]).await;
    let (_p, _repo, wt) = setup(&mut c, env.dir.path()).await;
    let s = wt.session.unwrap();
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Shell,
            argv: Some(vec![shell.into()]),
            cwd: None,
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    // the shell's first prompt (its precmd sends OSC 7): hooks are in, the line runs under them
    assert!(c.wait_until(T, |c| has::<t::PaneCwd>(c, r.pane.id, |_| true)).await, "first prompt (OSC 7): {:?}", c.text(r.channel));
    c.events.clear();
    c.input(r.channel, b"echo x >> notes.txt\r").await.unwrap();
    assert!(
        c.wait_until(Duration::from_secs(5), |c| c.events.iter().any(|e| e.decode::<t::GitChanged>().is_ok_and(|g| g.worktree == wt.worktree.id && g.summary.unstaged == 1)))
            .await,
        "git.changed from OSC 133 D without a watcher"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pane_decorate_write_and_unknown_frames() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, Some("/tmp")).await;
    let r = spawn(&mut c, s, vec!["/bin/cat".into()], (80, 24)).await;
    c.ok::<m::PaneWrite>(&PaneWriteParams { pane: r.pane.id, bytes: b"written-by-api\r".to_vec() }).await;
    assert!(c.wait_until(T, |c| c.text(r.channel).contains("written-by-api")).await);
    c.ok::<m::PaneDecorate>(&PaneDecorateParams { pane: r.pane.id, source: "pr-status".into(), badge: Some("#42".into()) }).await;
    assert!(c.wait_until(T, |c| has::<t::PaneDecorated>(c, r.pane.id, |d| d.badge.as_deref() == Some("#42"))).await);
    assert_eq!(env.daemon.pane(r.pane.id).unwrap().snapshot_info().pane.badges.get("pr-status").map(String::as_str), Some("#42"));
    // F23: a frame of an unknown kind is skipped; the connection keeps working
    use futures::SinkExt;
    let raw = bytes::Bytes::from_static(&[0, 0, 0, 8, 42, 0, 0, 0, 1, 1, 2, 3]);
    let io = c.io.get_mut();
    tokio::io::AsyncWriteExt::write_all(io, &raw).await.unwrap();
    let _ = SinkExt::<Frame>::flush(&mut c.io).await;
    let _ = c.ok::<m::HostInfo>(&Empty {}).await;
}

// ------------------------------------------------------------- plugins

fn repo_root() -> PathBuf {
    if let Some(r) = std::env::var_os("MMUX_REPO_ROOT") {
        return PathBuf::from(r);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// hello-world binary: `MMUX_HELLO_WORLD_BIN`, else built with cargo.
fn hello_world_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_HELLO_WORLD_BIN") {
        return PathBuf::from(p);
    }
    let root = repo_root();
    let target = root.join("target/plugin-examples");
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--quiet", "--manifest-path"])
        .arg(root.join("plugins/examples/hello-world/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .unwrap();
    assert!(st.success());
    target.join("debug/hello-world")
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(from, to).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn plugins_hello_world_and_pr_status() {
    let ex = repo_root().join("plugins/examples");
    // pr-status reads its PR data from this fixture (plugins inherit the daemon env)
    std::env::set_var("MMUX_PR_FIXTURE", ex.join("pr-status/fixtures/prs.json"));
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["plugin.*"]).await;

    let src = env.dir.path().join("hello-src");
    copy(&ex.join("hello-world/plugin.toml"), &src.join("plugin.toml"));
    copy(&hello_world_bin(), &src.join("bin/hello-world"));
    let info = c.ok::<m::PluginInstall>(&PluginInstallParams { source: src.to_string_lossy().into() }).await;
    assert_eq!(info.name, "hello-world");
    assert!(env.dir.path().join("plugins/hello-world/plugin.toml").exists(), "installed into the plugins dir");
    c.ok::<m::PluginEnable>(&PluginRef { plugin: "hello-world".into() }).await;
    let r = c
        .ok::<m::PluginCommand>(&PluginCommandParams { plugin: "hello-world".into(), command: "hello-world.greet".into(), args: to_value(&serde_json_map("name", "Ada")).unwrap(), context: Value::Nil })
        .await;
    assert_eq!(r.result.as_map().and_then(|m| m.iter().find(|(k, _)| k.as_str() == Some("greeting"))).and_then(|(_, v)| v.as_str()), Some("Hello, Ada!"));
    assert!(c.wait_until(T, |c| c.events.iter().any(|e| e.topic == "plugin.notify")).await, "plugin.notify reaches subscribers");
    let list = c.ok::<m::PluginList>(&Empty {}).await.plugins;
    assert!(list.iter().any(|p| p.name == "hello-world" && p.enabled && p.running));

    // pr-status (node): view for a worktree on branch "feature"; the plugin asks
    // the daemon for git.status (plugin→daemon request path)
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node missing; pr-status part skipped");
        return;
    }
    let (_p, _repo, wt) = setup(&mut c, env.dir.path()).await;
    let src = env.dir.path().join("pr-src");
    for f in ["plugin.toml", "dist/main.mjs", "dist/mmux-sdk.mjs"] {
        copy(&ex.join("pr-status").join(f), &src.join(f));
    }
    c.ok::<m::PluginInstall>(&PluginInstallParams { source: src.to_string_lossy().into() }).await;
    c.ok::<m::PluginEnable>(&PluginRef { plugin: "pr-status".into() }).await;
    let ctx = to_value(&serde_json_map("worktree", &wt.worktree.id.to_string())).unwrap();
    let v = c.ok::<m::PluginView>(&PluginViewParams { plugin: "pr-status".into(), view: "pr-status.panel".into(), context: ctx }).await;
    let j = format!("{:?}", v.content);
    assert!(j.contains("#42 Extend notes with feature work"), "{j}");
}

fn serde_json_map(k: &str, v: &str) -> std::collections::BTreeMap<String, String> { [(k.to_owned(), v.to_owned())].into_iter().collect() }
