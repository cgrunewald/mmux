//! G1: repo / worktree model.
mod common;
use common::*;
use mmux_proto::{events::EventData, methods::*, ErrorCode};

#[tokio::test]
async fn repo_add_is_idempotent_and_lists_main() {
    let fx = Fixture::new();
    let (svc, _rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    assert_eq!(r.path, fx.repo.to_string_lossy());
    assert_eq!(r.name, "repo");
    // Adding a subdirectory resolves to the same repo.
    std::fs::create_dir(fx.repo.join("sub")).unwrap();
    let r2 = add(&svc, &fx.repo.join("sub")).await;
    assert_eq!(r.id, r2.id);
    assert_eq!(svc.repo_list().repos.len(), 1);
    let wts = svc
        .worktree_list(WorktreeListParams { repo: r.id })
        .await
        .unwrap()
        .worktrees;
    assert_eq!(wts.len(), 1);
    assert!(wts[0].is_main);
    assert_eq!(wts[0].branch.as_deref(), Some("main"));
    assert_eq!(wts[0].head_oid, fx.git(&["rev-parse", "HEAD"]).trim());
    assert!(!wts[0].dirty);
}

#[tokio::test]
async fn repo_add_rejects_non_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let (svc, _rx) = service(false);
    let e = svc
        .repo_add(RepoAddParams {
            path: tmp.path().to_string_lossy().into(),
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn repo_remotes_are_reported() {
    let fx = Fixture::new();
    fx.git(&["remote", "add", "origin", "https://example.com/x.git"]);
    let (svc, _rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    assert_eq!(r.remotes.len(), 1);
    assert_eq!(r.remotes[0].name, "origin");
    assert_eq!(r.remotes[0].url, "https://example.com/x.git");
}

#[tokio::test]
async fn worktree_create_default_path_and_events() {
    let fx = Fixture::new();
    let (svc, mut rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    drain(&mut rx);
    let res = svc
        .worktree_create(WorktreeCreateParams {
            repo: r.id,
            branch: "feat/x".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let wt = res.worktree;
    assert!(res.session.is_none());
    assert_eq!(
        wt.path,
        fx.base.join("repo.worktrees/feat/x").to_string_lossy()
    );
    assert_eq!(wt.branch.as_deref(), Some("feat/x"));
    assert!(!wt.is_main);
    assert!(fx.base.join("repo.worktrees/feat/x/a.txt").exists());
    let evs = drain(&mut rx);
    assert!(evs.iter().any(
        |e| matches!(e, EventData::WorktreeChanged(c) if c.id == wt.id && c.worktree.is_some())
    ));
    let list = svc
        .worktree_list(WorktreeListParams { repo: r.id })
        .await
        .unwrap()
        .worktrees;
    assert_eq!(list.len(), 2);
    assert!(list[0].is_main);

    // Explicit path + base, and an existing branch is checked out (no -b).
    fx.git(&["branch", "existing"]);
    let p = fx.base.join("elsewhere");
    let res2 = svc
        .worktree_create(WorktreeCreateParams {
            repo: r.id,
            branch: "existing".into(),
            path: Some(p.to_string_lossy().into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(res2.worktree.branch.as_deref(), Some("existing"));
    let base_c = svc
        .worktree_create(WorktreeCreateParams {
            repo: r.id,
            branch: "from-base".into(),
            base: Some("HEAD".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        base_c.worktree.head_oid,
        fx.git(&["rev-parse", "HEAD"]).trim()
    );
}

#[tokio::test]
async fn worktree_remove_refuses_dirty_and_live_panes_unless_forced() {
    let fx = Fixture::new();
    let (svc, mut rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    let wt = svc
        .worktree_create(WorktreeCreateParams {
            repo: r.id,
            branch: "t1".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .worktree;
    let wpath = std::path::PathBuf::from(&wt.path);

    // Live panes -> busy.
    let e = svc
        .worktree_remove(
            WorktreeRemoveParams {
                id: wt.id,
                force: false,
            },
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);

    // Dirty (untracked file) -> permission_denied.
    std::fs::write(wpath.join("new.txt"), "x").unwrap();
    let e = svc
        .worktree_remove(
            WorktreeRemoveParams {
                id: wt.id,
                force: false,
            },
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e}");
    assert!(wpath.exists());

    // Dirty (modified tracked) also refused.
    std::fs::remove_file(wpath.join("new.txt")).unwrap();
    std::fs::write(wpath.join("a.txt"), "changed\n").unwrap();
    assert_eq!(
        svc.worktree_remove(
            WorktreeRemoveParams {
                id: wt.id,
                force: false
            },
            false
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::PermissionDenied
    );

    // Force removes despite dirt and panes.
    drain(&mut rx);
    svc.worktree_remove(
        WorktreeRemoveParams {
            id: wt.id,
            force: true,
        },
        true,
    )
    .await
    .unwrap();
    assert!(!wpath.exists());
    let evs = drain(&mut rx);
    assert!(evs.iter().any(
        |e| matches!(e, EventData::WorktreeChanged(c) if c.id == wt.id && c.worktree.is_none())
    ));
    assert_eq!(
        svc.worktree_list(WorktreeListParams { repo: r.id })
            .await
            .unwrap()
            .worktrees
            .len(),
        1
    );
}

#[tokio::test]
async fn worktree_remove_clean_and_main_refused() {
    let fx = Fixture::new();
    let (svc, _rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    let wt = svc
        .worktree_create(WorktreeCreateParams {
            repo: r.id,
            branch: "clean".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .worktree;
    svc.worktree_remove(
        WorktreeRemoveParams {
            id: wt.id,
            force: false,
        },
        false,
    )
    .await
    .unwrap();
    assert!(!std::path::Path::new(&wt.path).exists());
    let main = svc
        .worktree_list(WorktreeListParams { repo: r.id })
        .await
        .unwrap()
        .worktrees[0]
        .clone();
    let e = svc
        .worktree_remove(
            WorktreeRemoveParams {
                id: main.id,
                force: true,
            },
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
}

#[tokio::test]
async fn worktree_added_outside_mmux_is_discovered() {
    let fx = Fixture::new();
    let (svc, _rx) = service(false);
    let r = add(&svc, &fx.repo).await;
    let p = fx.base.join("ext");
    fx.git(&["worktree", "add", "-q", "-b", "ext", p.to_str().unwrap()]);
    let list = svc
        .worktree_list(WorktreeListParams { repo: r.id })
        .await
        .unwrap()
        .worktrees;
    assert_eq!(list.len(), 2);
    assert!(svc.worktree_containing(&p.join("sub/dir")).is_some());
    fx.git(&["worktree", "remove", p.to_str().unwrap()]);
    assert_eq!(
        svc.worktree_list(WorktreeListParams { repo: r.id })
            .await
            .unwrap()
            .worktrees
            .len(),
        1
    );
    svc.repo_remove(RepoRemoveParams { id: r.id }).unwrap();
    assert!(svc.repo_list().repos.is_empty());
}
