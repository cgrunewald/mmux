//! Wave 8 daemon follow-ups: typed `git.discard` (hunk + file), `layout.put`
//! → `session.changed` to every client (LWW), nvim plugin notifications →
//! `nvim.buffer` / `nvim.cursor` / `nvim.diagnostics`.

mod common;

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use common::*;
use mmux_proto::{
    events::t,
    ids::{PaneId, SessionId},
    methods::{m, Empty, GitDiffParams, GitStageParams, LayoutPutParams, NvimExecParams, PaneSpawnParams, RepoAddParams, SessionRef, WorktreeListParams},
    model::{DiffScope, PaneKind, Size},
    ErrorCode,
};
use mmuxd::testclient::TestClient;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").current_dir(dir).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn lines(n: usize) -> String { (1..=n).map(|i| format!("line {i}\n")).collect() }

fn make_repo(root: &Path) -> PathBuf {
    let r = root.join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    git(&r, &["config", "user.email", "t@example.invalid"]);
    git(&r, &["config", "user.name", "t"]);
    std::fs::write(r.join("a.txt"), lines(30)).unwrap();
    std::fs::write(r.join("b.txt"), lines(5)).unwrap();
    std::fs::write(r.join("c.txt"), lines(5)).unwrap();
    git(&r, &["add", "."]);
    git(&r, &["commit", "-q", "-m", "init"]);
    r.canonicalize().unwrap()
}

// ------------------------------------------------------------ git.discard

#[tokio::test(flavor = "multi_thread")]
async fn git_discard_hunk_and_paths() {
    let env = start().await;
    let mut c = env.client().await;
    let r = make_repo(env.dir.path());
    let repo = c.ok::<m::RepoAdd>(&RepoAddParams { path: r.to_string_lossy().into() }).await;
    let wt = c.ok::<m::WorktreeList>(&WorktreeListParams { repo: repo.id }).await.worktrees.into_iter().find(|w| w.is_main).unwrap().id;

    // a.txt: two unstaged hunks; b.txt: staged + unstaged; new.txt: untracked
    std::fs::write(r.join("a.txt"), lines(30).replace("line 2\n", "line two\n").replace("line 28\n", "line 28!\n")).unwrap();
    std::fs::write(r.join("b.txt"), lines(5).replace("line 1\n", "staged 1\n")).unwrap();
    git(&r, &["add", "b.txt"]);
    std::fs::write(r.join("b.txt"), lines(5).replace("line 1\n", "staged 1\n").replace("line 5\n", "unstaged 5\n")).unwrap();
    std::fs::create_dir_all(r.join("newdir")).unwrap();
    std::fs::write(r.join("newdir/new.txt"), "x\n").unwrap();
    std::fs::write(r.join("keep.txt"), "untracked, not discarded\n").unwrap();

    let dp = GitDiffParams { worktree: wt, scope: DiffScope::Unstaged, base: None, paths: Some(vec!["a.txt".into()]), context: None, cursor: None };
    let d = c.ok::<m::GitDiff>(&dp).await;
    assert_eq!(d.files[0].hunks.len(), 2);
    let second = d.files[0].hunks[1].id.clone();

    // hunk discard via the typed marker (decodes as Call::Unknown on the daemon)
    let _: Empty = c.ok::<m::GitDiscard>(&GitStageParams { worktree: wt, paths: vec![], hunks: vec![second] }).await;
    let a = std::fs::read_to_string(r.join("a.txt")).unwrap();
    assert!(a.contains("line two\n") && a.contains("line 28\n") && !a.contains("line 28!"), "only the 2nd hunk reverted: {a}");
    assert_eq!(c.ok::<m::GitDiff>(&dp).await.files[0].hunks.len(), 1);

    // path discard via a hand-built raw map (wire shape unchanged)
    let v = mmux_proto::value::to_value(&GitStageParams { worktree: wt, paths: vec!["a.txt".into(), "b.txt".into(), "newdir".into()], hunks: vec![] }).unwrap();
    c.call_raw("git.discard", v).await.unwrap().expect("git.discard paths");
    assert_eq!(std::fs::read_to_string(r.join("a.txt")).unwrap(), lines(30), "tracked file restored");
    assert_eq!(std::fs::read_to_string(r.join("b.txt")).unwrap(), lines(5).replace("line 1\n", "staged 1\n"), "restored from the index");
    assert!(git(&r, &["diff", "--cached", "--name-only"]).contains("b.txt"), "staged change kept");
    assert!(!r.join("newdir/new.txt").exists(), "untracked path deleted");
    assert!(r.join("keep.txt").exists(), "unlisted untracked file kept");
    let st = c.ok::<m::GitStatus>(&mmux_proto::methods::WorktreeRef { worktree: wt }).await;
    assert_eq!((st.staged, st.unstaged, st.untracked), (1, 0, 1));

    // errors: unknown hunk, bad params
    let e = c.call::<m::GitDiscard>(&GitStageParams { worktree: wt, paths: vec![], hunks: vec![mmux_proto::model::HunkId("nope".into())] }).await.unwrap().unwrap_err();
    assert_ne!(e.code, ErrorCode::UnknownMethod);
    let e = c.call_raw("git.discard", mmux_proto::Value::from(5)).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
}

// ------------------------------------------------------------ layout.put

fn last_layout(c: &TestClient, s: SessionId) -> Option<Option<Vec<u8>>> {
    c.events
        .iter()
        .rev()
        .filter_map(|e| e.decode::<t::SessionChanged>().ok())
        .find(|d| d.id == s)
        .map(|d| d.session.and_then(|x| x.layout_blob))
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_put_reaches_other_clients_lww() {
    let env = start().await;
    let mut a = env.client().await;
    let mut b = env.client().await;
    subscribe(&mut a, &["session.*"]).await;
    subscribe(&mut b, &["session.*"]).await;
    let s = session(&mut a, None).await;

    // a puts → b adopts the blob from session.changed (no layout.get needed)
    let _: Empty = a.ok::<m::LayoutPut>(&LayoutPutParams { session: s, blob: b"tree-1".to_vec() }).await;
    assert!(b.wait_until(T, |b| last_layout(b, s) == Some(Some(b"tree-1".to_vec()))).await, "b sees a's layout");
    // b answers with its own → a adopts it
    let _: Empty = b.ok::<m::LayoutPut>(&LayoutPutParams { session: s, blob: b"tree-2".to_vec() }).await;
    assert!(a.wait_until(T, |a| last_layout(a, s) == Some(Some(b"tree-2".to_vec()))).await, "a sees b's layout");

    // racing puts: last write wins, and both clients converge on the stored blob
    let pa = LayoutPutParams { session: s, blob: b"race-a".to_vec() };
    let pb = LayoutPutParams { session: s, blob: b"race-b".to_vec() };
    let (ra, rb) = tokio::join!(a.call::<m::LayoutPut>(&pa), b.call::<m::LayoutPut>(&pb));
    ra.unwrap().unwrap();
    rb.unwrap().unwrap();
    let stored = a.ok::<m::LayoutGet>(&SessionRef { session: s }).await.blob.unwrap();
    assert!(stored == b"race-a" || stored == b"race-b");
    for (name, c) in [("a", &mut a), ("b", &mut b)] {
        let want = Some(Some(stored.clone()));
        assert!(c.wait_until(T, |c| last_layout(c, s) == want).await, "{name} converged on {:?}", String::from_utf8_lossy(&stored));
        let n = c.events.iter().filter_map(|e| e.decode::<t::SessionChanged>().ok()).filter(|d| d.id == s && d.session.as_ref().is_some_and(|x| x.layout_blob.is_some())).count();
        assert_eq!(n, 4, "{name}: one session.changed per layout.put");
    }
}

// ------------------------------------------------------------ nvim plugin

fn have_nvim() -> bool {
    static H: OnceLock<bool> = OnceLock::new();
    *H.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("mmuxd-w8-nvim-{}", std::process::id()));
        for k in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
            std::env::set_var(k, d.join(k));
        }
        std::process::Command::new("nvim").arg("--version").output().is_ok_and(|o| o.status.success())
    })
}

fn plugin_dir() -> String { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/nvim").canonicalize().unwrap().to_string_lossy().into_owned() }


#[tokio::test(flavor = "multi_thread")]
async fn nvim_plugin_notifications_become_host_events() {
    if !have_nvim() {
        eprintln!("nvim not installed; skipping");
        return;
    }
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["nvim.*"]).await;
    let dir = env.dir.path().join("w");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("f.lua").canonicalize().unwrap_or_else(|_| {
        std::fs::write(dir.join("f.lua"), "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a\n").unwrap();
        dir.join("f.lua").canonicalize().unwrap()
    });
    let fpath = file.to_string_lossy().into_owned();
    let s = session(&mut c, Some(&dir.to_string_lossy())).await;
    let argv = vec!["nvim".into(), "--headless".into(), "--clean".into(), "--cmd".into(), format!("set rtp^={}", plugin_dir()), fpath.clone()];
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Nvim, argv: Some(argv), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false })
        .await;
    let pane = r.pane.id;
    assert!(c.wait_until(T, |c| has::<t::NvimAttached>(c, pane, |_| true)).await, "nvim.attached");

    // nvim_set_client_info named our channel "mmux"
    let name = c.ok::<m::NvimExec>(&NvimExecParams { pane, cmd: "lua print(#require('mmux').channels())".into() }).await.output;
    assert_eq!(name.trim(), "1", "plugin found the broker channel");

    // snapshot on attach: buffer enter + cursor + diagnostics
    assert!(c.wait_until(T, |c| has::<t::NvimBuffer>(c, pane, |b| b.event == "enter" && b.path.as_deref() == Some(&fpath) && b.filetype == "lua")).await, "nvim.buffer enter");
    assert!(c.wait_until(T, |c| has::<t::NvimCursor>(c, pane, |x| x.path.as_deref() == Some(&fpath) && x.line == 1)).await, "nvim.cursor snapshot");
    assert!(c.wait_until(T, |c| has::<t::NvimDiagnostics>(c, pane, |d| d.counts.error == 0)).await, "nvim.diagnostics snapshot");

    // cursor move (debounced by the plugin) → nvim.cursor
    let _ = c.ok::<m::NvimExec>(&NvimExecParams { pane, cmd: "call cursor(3, 7)".into() }).await;
    assert!(c.wait_until(T, |c| has::<t::NvimCursor>(c, pane, |x| x.line == 3 && x.col == 7)).await, "nvim.cursor after move");

    // diagnostics
    let set = "lua local ns = vim.api.nvim_create_namespace('w8'); vim.diagnostic.set(ns, 0, {{lnum = 1, col = 6, severity = vim.diagnostic.severity.ERROR, message = 'boom', source = 'w8'}, {lnum = 0, col = 0, severity = vim.diagnostic.severity.HINT, message = 'psst'}})";
    let _ = c.ok::<m::NvimExec>(&NvimExecParams { pane, cmd: set.into() }).await;
    assert!(
        c.wait_until(T, |c| has::<t::NvimDiagnostics>(c, pane, |d| d.counts.error == 1
            && d.counts.hint == 1
            && d.items.first().is_some_and(|i| i.severity == "error" && i.line == 2 && i.col == 7 && i.message == "boom" && i.source.as_deref() == Some("w8"))))
            .await,
        "nvim.diagnostics"
    );

    // write → nvim.buffer{event: write}
    let _ = c.ok::<m::NvimExec>(&NvimExecParams { pane, cmd: "write".into() }).await;
    assert!(c.wait_until(T, |c| has::<t::NvimBuffer>(c, pane, |b| b.event == "write" && !b.modified)).await, "nvim.buffer write");
}

/// Payload mapping (no nvim needed): plugin maps → typed events; junk → None.
#[test]
fn nvim_plugin_payload_mapping() {
    use mmux_proto::{events::EventData, Value};
    use mmuxd::nvim::plugin_event;
    let pane = PaneId::new();
    let m = |kv: Vec<(&str, Value)>| vec![Value::Map(kv.into_iter().map(|(k, v)| (Value::from(k), v)).collect())];
    let e = plugin_event(pane, "mmux_buffer", &m(vec![("event", "enter".into()), ("buf", 1.into()), ("path", Value::Nil), ("modified", true.into()), ("filetype", "".into())])).unwrap();
    let EventData::NvimBuffer(b) = e else { panic!("{e:?}") };
    assert_eq!((b.pane, b.path, b.modified), (pane, None, true));
    // a plugin-supplied "pane" is replaced by the broker's
    let e = plugin_event(pane, "mmux_cursor", &m(vec![("pane", "spoof".into()), ("buf", 2.into()), ("line", 4.into()), ("col", 1.into())])).unwrap();
    assert!(matches!(e, EventData::NvimCursor(x) if x.pane == pane && x.line == 4));
    assert!(plugin_event(pane, "other", &m(vec![])).is_none());
    assert!(plugin_event(pane, "mmux_cursor", &[]).is_none());
    assert!(plugin_event(pane, "mmux_cursor", &m(vec![("line", "x".into())])).is_none());
}

// ------------------------------------------------------------ idle CPU

/// Idle panes no longer poll every 100 ms; exit detection for a child that
/// exits after the pane went quiet (and whose grandchild keeps the PTY open,
/// so there is no EOF) comes from SIGCHLD, not the 10 s idle safety net.
#[tokio::test(flavor = "multi_thread")]
async fn idle_pane_exit_detected_by_sigchld() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh("sleep 30 & sleep 4.5; exit 3"), (80, 24)).await;
    let t0 = std::time::Instant::now();
    let id = p.pane.id;
    assert!(c.wait_until(T, |c| has::<t::PaneExited>(c, id, |d| d.status.code == Some(3))).await, "pane.exited");
    let dt = t0.elapsed();
    assert!(dt < std::time::Duration::from_millis(6500), "exit noticed after {dt:?} (idle poll is 10 s)");
}

/// Program detection still works once a quiet pane gets input again.
#[tokio::test(flavor = "multi_thread")]
async fn program_detected_after_idle_input() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, None).await;
    // interactive sh: job control puts `sleep` in its own foreground pgrp
    let p = spawn(&mut c, s, vec!["/bin/sh".into(), "-i".into()], (80, 24)).await;
    tokio::time::sleep(std::time::Duration::from_millis(3500)).await; // past HOT
    c.input(p.channel, b"sleep 30\n").await.unwrap();
    let t0 = std::time::Instant::now();
    let id = p.pane.id;
    assert!(c.wait_until(T, |c| has::<t::PaneProgram>(c, id, |d| d.program.as_deref() == Some("sleep"))).await, "pane.program sleep");
    assert!(t0.elapsed() < std::time::Duration::from_secs(2), "{:?}", t0.elapsed());
}
