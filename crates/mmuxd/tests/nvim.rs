//! N1/N2: nvim panes with `--listen`, the msgpack-rpc broker, nvim.attached,
//! nvim.open routing + focus_request, nvim.exec, nvim.list, :mksession and
//! restore with `-S`. Needs a real `nvim` on PATH (skips otherwise).

mod common;

use std::{sync::OnceLock, time::Duration};

use common::*;
use mmux_proto::{
    events::t,
    ids::{PaneId, WorktreeId},
    methods::{m, Empty, NvimExecParams, NvimOpenParams, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::testclient::TestClient;

fn have_nvim() -> bool {
    static H: OnceLock<bool> = OnceLock::new();
    *H.get_or_init(|| {
        // isolate from the user's nvim config/state (this test binary only)
        let d = std::env::temp_dir().join(format!("mmuxd-nvim-{}", std::process::id()));
        for k in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
            std::env::set_var(k, d.join(k));
        }
        std::process::Command::new("nvim").arg("--version").output().is_ok_and(|o| o.status.success())
    })
}

async fn exec(c: &mut TestClient, pane: PaneId, cmd: &str) -> String {
    c.ok::<m::NvimExec>(&NvimExecParams { pane, cmd: cmd.into() }).await.output
}

#[tokio::test(flavor = "multi_thread")]
async fn nvim_broker_open_exec_list_mksession_restore() {
    if !have_nvim() {
        eprintln!("nvim not installed; skipping");
        return;
    }
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["nvim.*", "pane.focus_request"]).await;
    let wt = WorktreeId::new();
    let wt2 = WorktreeId::new();
    let dir = env.dir.path().join("wt");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("f.txt");
    std::fs::write(&file, "one\ntwo\nthree has words\nfour\n").unwrap();
    let cwd = dir.to_string_lossy().into_owned();
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "a".into(), worktree: Some(wt), cwd: Some(cwd.clone()) }).await.id;
    let s2 = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "b".into(), worktree: Some(wt2), cwd: Some(cwd.clone()) }).await.id;

    // N1: pane.spawn{kind: nvim} → nvim --listen <runtime>/nvim-<pane>.sock
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Nvim, argv: None, cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    let pane = r.pane.id;
    assert!(r.pane.argv[0].ends_with("nvim"));
    assert!(c.wait_until(T, |c| has::<t::NvimAttached>(c, pane, |a| a.socket.ends_with(&format!("nvim-{pane}.sock")))).await, "nvim.attached");
    let sock = env.sock.parent().unwrap().join(format!("nvim-{pane}.sock"));
    assert!(sock.exists());

    // nvim.exec
    assert_eq!(exec(&mut c, pane, "echo 40 + 2").await.trim(), "42");

    // N2: nvim.open routes to this pane, :drop + cursor, focus_request
    let o = c.ok::<m::NvimOpen>(&NvimOpenParams { worktree: wt, path: file.to_string_lossy().into(), line: Some(3), col: Some(7) }).await;
    assert_eq!(o.pane, pane);
    assert!(!o.spawned);
    assert_eq!(exec(&mut c, pane, "echo expand('%:t') . ':' . line('.') . ':' . col('.')").await.trim(), "f.txt:3:7");
    assert!(c.wait_until(T, |c| has::<t::PaneFocusRequest>(c, pane, |_| true)).await, "pane.focus_request");
    // the screen shows the file
    assert!(c.wait_until(T, |c| c.text(r.channel).contains("three has words")).await);

    // other worktree: no nvim there → spawn one in its session
    let o2 = c.ok::<m::NvimOpen>(&NvimOpenParams { worktree: wt2, path: file.to_string_lossy().into(), line: Some(2), col: None }).await;
    assert!(o2.spawned);
    assert_ne!(o2.pane, pane);
    assert_eq!(exec(&mut c, o2.pane, "echo line('.')").await.trim(), "2");
    let sess2 = c.ok::<m::SessionList>(&Empty {}).await.sessions.into_iter().find(|x| x.id == s2).unwrap();
    assert!(sess2.panes.contains(&o2.pane));

    // nvim.list
    let l = c.ok::<m::NvimList>(&Empty {}).await.instances;
    assert_eq!(l.len(), 2);
    let me = l.iter().find(|i| i.pane == pane).unwrap();
    assert!(me.attached && me.worktree == Some(wt) && me.session == s);

    // :mksession on idle → <state>/nvim/<pane>.vim
    let vim = env.dir.path().join("state/nvim").join(format!("{pane}.vim"));
    for _ in 0..100 {
        if vim.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(vim.exists(), "session file written on idle");
    assert!(std::fs::read_to_string(&vim).unwrap().contains("f.txt"));

    // restore: a new daemon on the same state dir runs `nvim -S <session>`
    env.daemon.shutdown().await;
    let mut cfg = config(env.dir.path());
    cfg.socket = env.dir.path().join("run2/mmuxd.sock");
    let d2 = mmuxd::Daemon::new(cfg);
    let h = d2.pane(pane).expect("nvim pane restored");
    let argv = h.snapshot_info().pane.argv;
    assert!(argv.windows(2).any(|w| w[0] == "-S" && w[1].ends_with(&format!("{pane}.vim"))), "{argv:?}");
}

fn git(dir: &std::path::Path, args: &[&str]) {
    assert!(std::process::Command::new("git").current_dir(dir).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").status().unwrap().success());
}

/// N2: routing by worktree membership of the pane's cwd; a worktree with no
/// session gets a session + nvim pane.
#[tokio::test(flavor = "multi_thread")]
async fn nvim_open_routes_by_worktree_cwd() {
    if !have_nvim() {
        return;
    }
    use mmux_proto::methods::{RepoAddParams, WorktreeCreateParams};
    let env = start().await;
    let mut c = env.client().await;
    let r = env.dir.path().join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    std::fs::write(r.join("a.txt"), "a\nb\nc\n").unwrap();
    git(&r, &["add", "."]);
    git(&r, &["-c", "user.email=t@x", "-c", "user.name=t", "commit", "-q", "-m", "i"]);
    let repo = c.ok::<m::RepoAdd>(&RepoAddParams { path: r.to_string_lossy().into() }).await;
    let w1 = c.ok::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: "one".into(), base: None, path: None, create_session: false }).await.worktree;
    let w2 = c.ok::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: "two".into(), base: None, path: None, create_session: false }).await.worktree;
    // a session with no worktree, whose nvim pane runs inside w1
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "plain".into(), worktree: None, cwd: Some(w1.path.clone()) }).await.id;
    let p = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Nvim, argv: None, cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await;
    assert_eq!(env.daemon.pane(p.pane.id).unwrap().snapshot_info().pane.worktree, Some(w1.id));
    let f1 = format!("{}/a.txt", w1.path);
    let o = c.ok::<m::NvimOpen>(&NvimOpenParams { worktree: w1.id, path: f1, line: Some(2), col: None }).await;
    assert_eq!((o.pane, o.spawned), (p.pane.id, false));
    // w2: no session, no nvim → session for w2 + nvim in it
    let f2 = format!("{}/a.txt", w2.path);
    let o2 = c.ok::<m::NvimOpen>(&NvimOpenParams { worktree: w2.id, path: f2, line: Some(3), col: None }).await;
    assert!(o2.spawned);
    let sess = c.ok::<m::SessionList>(&Empty {}).await.sessions;
    let s2 = sess.iter().find(|x| x.panes.contains(&o2.pane)).unwrap();
    assert_eq!(s2.worktree_id, Some(w2.id));
    assert_eq!(exec(&mut c, o2.pane, "echo line('.') . ' ' . getcwd()").await.trim(), format!("3 {}", w2.path));
}
