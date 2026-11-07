//! G2: live git service — git.changed within 300 ms of an edit, after an
//! external `git commit`, .gitignore respected, budget -> polling fallback.
mod common;
use std::time::{Duration, Instant};

use common::*;
use mmux_git::{Config, GitService, WatchMode};
use mmux_proto::events::EventData;

fn git_changed(
    wt: mmux_proto::ids::WorktreeId,
) -> impl FnMut(&EventData) -> Option<mmux_proto::model::GitSummary> {
    move |e| match e {
        EventData::GitChanged(g) if g.worktree == wt => Some(g.summary.clone()),
        _ => None,
    }
}

async fn watched(
    fx: &Fixture,
    cfg: Config,
) -> (
    GitService,
    tokio::sync::mpsc::UnboundedReceiver<EventData>,
    mmux_proto::ids::WorktreeId,
) {
    let (svc, mut rx) = GitService::new(cfg);
    add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    // Arming can outlast repo.add (WATCH_ARM_WAIT). Before, repo.add itself
    // waited for it with no bound; FSEvents registrations serialize in
    // fseventsd (10–28 s each under build load, ×9 tests in parallel).
    assert!(svc.wait_watching(wt, Duration::from_secs(300)).await, "watcher never armed");
    // Let the native watcher settle, then discard setup events.
    tokio::time::sleep(Duration::from_millis(200)).await;
    drain(&mut rx);
    (svc, rx, wt)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_emits_git_changed_within_300ms() {
    let fx = Fixture::new();
    let (svc, mut rx, wt) = watched(&fx, Config::default()).await;
    assert_eq!(svc.watch_stats(wt).unwrap().mode, WatchMode::Events);
    let mut worst = Duration::ZERO;
    for i in 0..3 {
        let t0 = Instant::now();
        fx.write("a.txt", &format!("edit {i}\n"));
        let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
            .await
            .expect("git.changed");
        let dt = t0.elapsed();
        worst = worst.max(dt);
        assert_eq!(s.unstaged, 1);
        // Next edit must produce a different summary: revert in between.
        fx.git(&["checkout", "--", "a.txt"]);
        wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
            .await
            .expect("revert");
    }
    println!("worst edit->git.changed latency: {worst:?}");
    assert!(worst <= Duration::from_millis(300), "latency {worst:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_commit_emits() {
    let fx = Fixture::new();
    fx.write("a.txt", "dirty\n");
    let (_svc, mut rx, wt) = watched(&fx, Config::default()).await;
    fx.git(&["commit", "-qam", "outside"]);
    let t0 = Instant::now();
    let s = wait_event(&mut rx, Duration::from_secs(3), |e| match e {
        EventData::GitChanged(g) if g.worktree == wt && g.summary.unstaged == 0 => {
            Some(g.summary.clone())
        }
        _ => None,
    })
    .await
    .expect("git.changed after commit");
    println!("commit->git.changed latency: {:?}", t0.elapsed());
    assert_eq!(s.staged + s.unstaged + s.untracked, 0);
    // HEAD moved -> worktree.changed with the new oid.
    let head = fx.git(&["rev-parse", "HEAD"]).trim().to_owned();
    let w = wait_event(&mut rx, Duration::from_secs(1), |e| match e {
        EventData::WorktreeChanged(w) => w.worktree.clone(),
        _ => None,
    })
    .await;
    // It may have been delivered before git.changed in the same refresh.
    if let Some(w) = w {
        assert_eq!(w.head_oid, head);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_switch_from_outside_emits() {
    let fx = Fixture::new();
    let (_svc, mut rx, wt) = watched(&fx, Config::default()).await;
    fx.git(&["checkout", "-qb", "other"]);
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
        .await
        .expect("git.changed");
    assert_eq!(s.branch.as_deref(), Some("other"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gitignored_writes_do_not_refresh() {
    let fx = Fixture::new();
    std::fs::create_dir_all(fx.repo.join("ignored")).unwrap();
    let (svc, mut rx, wt) = watched(&fx, Config::default()).await;
    let before = svc.watch_stats(wt).unwrap();
    for i in 0..5 {
        fx.write(&format!("ignored/f{i}.txt"), "x");
        fx.write(&format!("junk{i}.tmp"), "x");
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after = svc.watch_stats(wt).unwrap();
    assert_eq!(after.refreshes, before.refreshes, "{before:?} -> {after:?}");
    assert!(after.ignored > before.ignored, "{after:?}");
    assert!(
        wait_event(&mut rx, Duration::from_millis(100), git_changed(wt))
            .await
            .is_none()
    );
    // A non-ignored write still triggers.
    fx.write("seen.txt", "x");
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
        .await
        .expect("git.changed");
    assert_eq!(s.untracked, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn burst_is_coalesced() {
    let fx = Fixture::new();
    let (svc, mut rx, wt) = watched(&fx, Config::default()).await;
    let before = svc.watch_stats(wt).unwrap().refreshes;
    for i in 0..30 {
        fx.write(&format!("burst/{i}.txt"), "x");
    }
    let s = wait_event(&mut rx, Duration::from_secs(3), |e| match e {
        EventData::GitChanged(g) if g.worktree == wt && g.summary.untracked == 30 => {
            Some(g.summary.clone())
        }
        _ => None,
    })
    .await
    .expect("final summary");
    assert_eq!(s.untracked, 30);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let refreshes = svc.watch_stats(wt).unwrap().refreshes - before;
    assert!(refreshes <= 4, "30 writes caused {refreshes} refreshes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_budget_falls_back_to_polling() {
    let fx = Fixture::new();
    for i in 0..10 {
        fx.write(&format!("many/{i}.txt"), "x");
    }
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-qm", "many"]);
    let cfg = Config {
        watch_budget: 5,
        poll_interval: Duration::from_millis(400),
        ..Default::default()
    };
    let (svc, mut rx, wt) = watched(&fx, cfg).await;
    let st = svc.watch_stats(wt).unwrap();
    assert_eq!(st.mode, WatchMode::Polling);
    assert_eq!(st.files, 6);
    // Tree is not watched: the edit is found by the poll (CLI status).
    fx.write("many/3.txt", "edited");
    let t0 = Instant::now();
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
        .await
        .expect("polled git.changed");
    assert_eq!(s.unstaged, 1);
    // Two poll intervals plus slack for a loaded host (the full workspace
    // run saw 1.38 s); still well under the 3 s event wait above.
    assert!(
        t0.elapsed() <= Duration::from_millis(2500),
        "{:?}",
        t0.elapsed()
    );
    // The gitdir is still watched: a commit is picked up via events too.
    fx.git(&["commit", "-qam", "x"]);
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt))
        .await
        .expect("after commit");
    assert_eq!(s.unstaged, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linked_worktree_is_watched_separately() {
    let fx = Fixture::new();
    let (svc, mut rx, main) = watched(&fx, Config::default()).await;
    let repo = svc.repo_list().repos[0].id;
    let wt = svc
        .worktree_create(mmux_proto::methods::WorktreeCreateParams {
            repo,
            branch: "lw".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .worktree;
    assert!(svc.wait_watching(wt.id, Duration::from_secs(300)).await, "linked watcher never armed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    drain(&mut rx);
    std::fs::write(
        std::path::Path::new(&wt.path).join("a.txt"),
        "linked edit\n",
    )
    .unwrap();
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt.id))
        .await
        .expect("linked git.changed");
    assert_eq!(s.branch.as_deref(), Some("lw"));
    assert_eq!(s.unstaged, 1);
    // The main worktree's summary didn't change, so no event for it.
    assert!(
        wait_event(&mut rx, Duration::from_millis(400), git_changed(main))
            .await
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_finished_hook_triggers_refresh() {
    let fx = Fixture::new();
    let (svc, mut rx, wt) = watched(&fx, Config::default()).await;
    let before = svc.watch_stats(wt).unwrap().refreshes;
    svc.on_command_finished(&fx.repo.join("sub"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(svc.watch_stats(wt).unwrap().refreshes > before);
    assert!(rx.try_recv().is_err(), "no change -> no event");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_directory_is_watched() {
    let fx = Fixture::new();
    let (_svc, mut rx, wt) = watched(&fx, Config::default()).await;
    std::fs::create_dir_all(fx.repo.join("fresh/nested")).unwrap();
    // Empty dirs don't change git status; give the watcher time to add them.
    tokio::time::sleep(Duration::from_millis(400)).await;
    drain(&mut rx);
    fx.write("fresh/nested/file.txt", "x");
    let s = wait_event(&mut rx, Duration::from_secs(3), git_changed(wt)).await.expect("event from new dir");
    assert_eq!(s.untracked, 1);
}

/// Arming a watcher registers with the OS: on macOS `FSEventStreamStart` is a
/// mach RPC to fseventsd, measured at 10–28 s per stream while cargo builds ran
/// (load 10–14), which made `repo.add` miss 20 s client timeouts. The RPC must
/// not wait for that: it replies within `mmux_git::service::WATCH_ARM_WAIT`
/// and the watcher arms in the background, then refreshes once, so an edit
/// made while it armed is still reported.
#[tokio::test(flavor = "multi_thread")]
async fn repo_add_does_not_wait_for_a_slow_watcher_and_reports_edits_made_meanwhile() {
    let fx = Fixture::new();
    let cfg = Config { watch_arm_delay: Duration::from_secs(6), ..Default::default() };
    let (svc, mut rx) = GitService::new(cfg);
    let t0 = Instant::now();
    add(&svc, &fx.repo).await;
    let took = t0.elapsed();
    assert!(took < Duration::from_secs(4), "repo.add waited {took:?} for the watcher to arm");
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    assert!(svc.watch_stats(wt).is_none(), "still arming");
    drain(&mut rx);
    fx.write("a.txt", "edited while the watcher armed\n");
    // arming = the 6 s delay + the real registration (fseventsd, slow under load)
    let s = wait_event(&mut rx, Duration::from_secs(300), git_changed(wt)).await.expect("the edit made while arming was never reported");
    assert_eq!(s.unstaged, 1);
    assert!(svc.wait_watching(wt, Duration::from_secs(5)).await, "armed");
}

/// Dropping a watcher unregisters it from the OS: notify's `FsEventWatcher`
/// drop joins its runloop thread, which runs `FSEventStreamStop` /
/// `FSEventStreamInvalidate` (fseventsd; seconds under build load). It happens
/// when `repo.remove` / a removed worktree aborts the watch task, i.e. on the
/// async worker; on a current-thread runtime that froze the whole daemon (pane
/// kills, resource.open, cwd → worktree all stalled in the mmuxd tests).
#[tokio::test(flavor = "current_thread")]
async fn removing_a_repo_does_not_block_the_runtime_on_a_slow_watcher_drop() {
    let fx = Fixture::new();
    let cfg = Config { watch_drop_delay: Duration::from_secs(3), ..Default::default() };
    let (svc, _rx) = GitService::new(cfg);
    let repo = add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    assert!(svc.wait_watching(wt, Duration::from_secs(300)).await, "watcher never armed");
    svc.repo_remove(mmux_proto::methods::RepoRemoveParams { id: repo.id }).unwrap();
    // the runtime keeps ticking while the watcher goes away
    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let t = Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        worst = worst.max(t.elapsed());
    }
    assert!(worst < Duration::from_secs(1), "the runtime stalled {worst:?} while a watcher dropped");
}
