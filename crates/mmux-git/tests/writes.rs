//! G4: stage/unstage (paths + single hunks via `git apply --cached`), commit,
//! checkout, fetch — all through the git CLI.
mod common;
use common::*;
use mmux_proto::{events::EventData, methods::*, model::DiffScope, ErrorCode};

async fn setup() -> (
    Fixture,
    mmux_git::GitService,
    tokio::sync::mpsc::UnboundedReceiver<EventData>,
    mmux_proto::ids::WorktreeId,
) {
    let fx = Fixture::new();
    fx.write("b.txt", &lines(1..=30));
    fx.git(&["add", "b.txt"]);
    fx.git(&["commit", "-qm", "b"]);
    let (svc, rx) = service(false);
    add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    (fx, svc, rx, wt)
}

fn edit_two_hunks(fx: &Fixture) {
    fx.write(
        "b.txt",
        &lines(1..=30)
            .replace("line 2\n", "line two\n")
            .replace("line 28\n", "line 28!\n"),
    );
}

#[tokio::test]
async fn stage_single_hunk_then_unstage() {
    let (fx, svc, _rx, wt) = setup().await;
    edit_two_hunks(&fx);
    let d = svc
        .git_diff(GitDiffParams {
            worktree: wt,
            scope: DiffScope::Unstaged,
            ..Default::default()
        })
        .await
        .unwrap();
    let hunks = &d.files[0].hunks;
    assert_eq!(hunks.len(), 2);

    // Stage only the second hunk.
    svc.git_stage(GitStageParams {
        worktree: wt,
        hunks: vec![hunks[1].id.clone()],
        ..Default::default()
    })
    .await
    .unwrap();
    let cached = fx.git(&["diff", "--cached", "--no-color"]);
    assert!(cached.contains("+line 28!"), "{cached}");
    assert!(!cached.contains("line two"), "{cached}");
    let unstaged = fx.git(&["diff", "--no-color"]);
    assert!(
        unstaged.contains("+line two") && !unstaged.contains("line 28!"),
        "{unstaged}"
    );

    // The remaining unstaged hunk keeps its id (content + header unchanged).
    let d2 = svc
        .git_diff(GitDiffParams {
            worktree: wt,
            scope: DiffScope::Unstaged,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(d2.files[0].hunks, vec![hunks[0].clone()]);

    // Unstage it via the staged-scope hunk id.
    let s = svc
        .git_diff(GitDiffParams {
            worktree: wt,
            scope: DiffScope::Staged,
            ..Default::default()
        })
        .await
        .unwrap();
    svc.git_unstage(GitStageParams {
        worktree: wt,
        hunks: vec![s.files[0].hunks[0].id.clone()],
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(fx.git(&["diff", "--cached"]), "");
    // Worktree content untouched.
    assert!(std::fs::read_to_string(fx.repo.join("b.txt"))
        .unwrap()
        .contains("line 28!"));
}

#[tokio::test]
async fn stage_hunk_of_untracked_file_and_no_eol() {
    let (fx, svc, _rx, wt) = setup().await;
    fx.write("n.txt", "one\ntwo");
    let d = svc
        .git_diff(GitDiffParams {
            worktree: wt,
            scope: DiffScope::Unstaged,
            ..Default::default()
        })
        .await
        .unwrap();
    let f = d.files.iter().find(|f| f.path == "n.txt").unwrap();
    svc.git_stage(GitStageParams {
        worktree: wt,
        hunks: vec![f.hunks[0].id.clone()],
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(fx.git(&["show", ":n.txt"]), "one\ntwo");
    let st = fx.git(&["status", "--porcelain"]);
    assert!(st.contains("A  n.txt"), "{st}");
}

#[tokio::test]
async fn stage_unstage_paths_and_unknown_hunk() {
    let (fx, svc, _rx, wt) = setup().await;
    edit_two_hunks(&fx);
    fx.write("new.txt", "n\n");
    std::fs::remove_file(fx.repo.join("a.txt")).unwrap();
    svc.git_stage(GitStageParams {
        worktree: wt,
        paths: vec!["b.txt".into(), "new.txt".into(), "a.txt".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let st = fx.git(&["status", "--porcelain"]);
    assert!(
        st.contains("M  b.txt") && st.contains("A  new.txt") && st.contains("D  a.txt"),
        "{st}"
    );
    svc.git_unstage(GitStageParams {
        worktree: wt,
        paths: vec!["b.txt".into(), "a.txt".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let st = fx.git(&["status", "--porcelain"]);
    assert!(
        st.contains(" M b.txt") && st.contains(" D a.txt") && st.contains("A  new.txt"),
        "{st}"
    );
    let e = svc
        .git_stage(GitStageParams {
            worktree: wt,
            hunks: vec![mmux_proto::model::HunkId("0000000000000000".into())],
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn commit_amend_and_events() {
    let (fx, svc, mut rx, wt) = setup().await;
    edit_two_hunks(&fx);
    svc.git_stage(GitStageParams {
        worktree: wt,
        paths: vec!["b.txt".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    drain(&mut rx);
    let c = svc
        .git_commit(GitCommitParams {
            worktree: wt,
            message: "edit b\n\nbody".into(),
            amend: false,
        })
        .await
        .unwrap();
    assert_eq!(c.oid, fx.git(&["rev-parse", "HEAD"]).trim());
    assert_eq!(fx.git(&["log", "-1", "--format=%s"]).trim(), "edit b");
    // git.* writes refresh and emit.
    let evs = drain(&mut rx);
    assert!(evs.iter().any(
        |e| matches!(e, EventData::GitChanged(g) if g.worktree == wt && g.summary.staged == 0)
    ));
    assert!(evs.iter().any(|e| matches!(e, EventData::WorktreeChanged(w) if w.worktree.as_ref().is_some_and(|w| w.head_oid == c.oid))));
    let c2 = svc
        .git_commit(GitCommitParams {
            worktree: wt,
            message: "amended".into(),
            amend: true,
        })
        .await
        .unwrap();
    assert_ne!(c2.oid, c.oid);
    assert_eq!(fx.git(&["rev-list", "--count", "HEAD"]).trim(), "3");
    // Nothing to commit -> error with git's message.
    let e = svc
        .git_commit(GitCommitParams {
            worktree: wt,
            message: "empty".into(),
            amend: false,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
}

#[tokio::test]
async fn commit_runs_hooks() {
    let (fx, svc, _rx, wt) = setup().await;
    let hook = fx.repo.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho refused >&2\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    edit_two_hunks(&fx);
    svc.git_stage(GitStageParams {
        worktree: wt,
        paths: vec!["b.txt".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let e = svc
        .git_commit(GitCommitParams {
            worktree: wt,
            message: "x".into(),
            amend: false,
        })
        .await
        .unwrap_err();
    assert!(e.message.contains("refused"), "{e}");
}

#[tokio::test]
async fn checkout_and_fetch() {
    let (fx, svc, _rx, wt) = setup().await;
    svc.git_checkout(GitCheckoutParams {
        worktree: wt,
        target: "topic".into(),
        create: true,
    })
    .await
    .unwrap();
    assert_eq!(fx.git(&["branch", "--show-current"]).trim(), "topic");
    let s = svc.git_status(WorktreeRef { worktree: wt }).await.unwrap();
    assert_eq!(s.branch.as_deref(), Some("topic"));
    svc.git_checkout(GitCheckoutParams {
        worktree: wt,
        target: "main".into(),
        create: false,
    })
    .await
    .unwrap();
    assert!(svc
        .git_checkout(GitCheckoutParams {
            worktree: wt,
            target: "nope".into(),
            create: false
        })
        .await
        .is_err());
    assert!(svc
        .git_checkout(GitCheckoutParams {
            worktree: wt,
            target: "--orphan".into(),
            create: false
        })
        .await
        .is_err());

    // Fetch from a local bare remote updates remote-tracking refs and behind.
    let remote = fx.base.join("remote.git");
    git(
        &fx.base,
        &[
            "clone",
            "-q",
            "--bare",
            fx.repo.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    );
    fx.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    fx.git(&["fetch", "-q", "origin"]);
    fx.git(&["branch", "-q", "--set-upstream-to=origin/main"]);
    let other = fx.base.join("other");
    git(
        &fx.base,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    std::fs::write(other.join("r"), "r").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "remote"]);
    git(&other, &["push", "-q", "origin", "main"]);
    svc.git_fetch(GitFetchParams {
        worktree: wt,
        remote: Some("origin".into()),
    })
    .await
    .unwrap();
    let s = svc.git_status(WorktreeRef { worktree: wt }).await.unwrap();
    assert_eq!(s.behind, 1);
    svc.git_fetch(GitFetchParams {
        worktree: wt,
        remote: None,
    })
    .await
    .unwrap();
    assert!(svc
        .git_fetch(GitFetchParams {
            worktree: wt,
            remote: Some("nope".into())
        })
        .await
        .is_err());
}

#[tokio::test]
async fn log_via_service() {
    let (_fx, svc, _rx, wt) = setup().await;
    let l = svc
        .git_log(GitLogParams {
            worktree: wt,
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(l.commits.len(), 2);
    assert_eq!(l.commits[0].summary, "b");
}

/// Review-2 F5: hunk ids from a diff shown with a non-default context size
/// (0, 1, 5) stage and unstage exactly that hunk.
#[tokio::test]
async fn stage_hunk_from_non_default_context_diff() {
    for ctx in [0u32, 1, 5] {
        let (fx, svc, _rx, wt) = setup().await;
        edit_two_hunks(&fx);
        let d = svc
            .git_diff(GitDiffParams {
                worktree: wt,
                scope: DiffScope::Unstaged,
                context: Some(ctx),
                ..Default::default()
            })
            .await
            .unwrap();
        let hunks = &d.files[0].hunks;
        assert_eq!(hunks.len(), 2, "context {ctx}");
        svc.git_stage(GitStageParams {
            worktree: wt,
            hunks: vec![hunks[1].id.clone()],
            ..Default::default()
        })
        .await
        .unwrap_or_else(|e| panic!("context {ctx}: {e:?}"));
        let cached = fx.git(&["diff", "--cached", "--no-color"]);
        assert!(cached.contains("+line 28!") && !cached.contains("line two"), "context {ctx}: {cached}");

        let s = svc
            .git_diff(GitDiffParams {
                worktree: wt,
                scope: DiffScope::Staged,
                context: Some(ctx),
                ..Default::default()
            })
            .await
            .unwrap();
        svc.git_unstage(GitStageParams {
            worktree: wt,
            hunks: vec![s.files[0].hunks[0].id.clone()],
            ..Default::default()
        })
        .await
        .unwrap_or_else(|e| panic!("context {ctx} unstage: {e:?}"));
        assert_eq!(fx.git(&["diff", "--cached"]), "", "context {ctx}");
        assert!(std::fs::read_to_string(fx.repo.join("b.txt")).unwrap().contains("line 28!"));
    }
}
