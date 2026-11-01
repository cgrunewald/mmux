//! G2: GitSummary via gix (cross-checked against `git status --porcelain=v2`).
mod common;
use common::*;
use mmux_git::status::{parse_porcelain_v2, summarize};
use mmux_proto::model::{ChangeKind, GitSummary};

fn cli_summary(dir: &std::path::Path) -> GitSummary {
    let out = std::process::Command::new("git")
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ])
        .current_dir(dir)
        .output()
        .unwrap();
    parse_porcelain_v2(&out.stdout)
}

/// gix and the CLI agree (paths, kinds, counts, branch, upstream, ahead/behind).
fn assert_agree(dir: &std::path::Path) -> GitSummary {
    let g = summarize(dir).unwrap();
    let c = cli_summary(dir);
    assert_eq!(g, c, "gix vs git status disagree");
    g
}

fn kind(s: &GitSummary, path: &str) -> (Option<ChangeKind>, Option<ChangeKind>) {
    let f = s
        .files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("{path} not in {s:?}"));
    (f.index, f.worktree)
}

#[test]
fn clean_repo() {
    let fx = Fixture::new();
    let s = assert_agree(&fx.repo);
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert!(s.files.is_empty());
    assert_eq!(
        (s.staged, s.unstaged, s.untracked, s.conflicted),
        (0, 0, 0, 0)
    );
}

#[test]
fn edits_untracked_staged_deleted() {
    let fx = Fixture::new();
    fx.write("a.txt", "changed\n");
    fx.write("new.txt", "n\n");
    fx.write("dir/deep.txt", "d\n");
    fx.write("ignored/x.txt", "ignored\n");
    fx.write("junk.tmp", "ignored\n");
    let s = assert_agree(&fx.repo);
    assert_eq!(kind(&s, "a.txt"), (None, Some(ChangeKind::Modified)));
    assert_eq!(kind(&s, "new.txt"), (None, Some(ChangeKind::Untracked)));
    assert_eq!(
        kind(&s, "dir/deep.txt"),
        (None, Some(ChangeKind::Untracked))
    );
    assert!(!s
        .files
        .iter()
        .any(|f| f.path.contains("ignored") || f.path.ends_with(".tmp")));
    assert_eq!((s.staged, s.unstaged, s.untracked), (0, 1, 2));

    fx.git(&["add", "new.txt", "a.txt"]);
    fx.write("a.txt", "changed again\n");
    let s = assert_agree(&fx.repo);
    assert_eq!(
        kind(&s, "a.txt"),
        (Some(ChangeKind::Modified), Some(ChangeKind::Modified))
    );
    assert_eq!(kind(&s, "new.txt"), (Some(ChangeKind::Added), None));
    assert_eq!((s.staged, s.unstaged, s.untracked), (2, 1, 1));

    fx.git(&["rm", "-q", ".gitignore"]);
    let s = assert_agree(&fx.repo);
    assert_eq!(kind(&s, ".gitignore"), (Some(ChangeKind::Deleted), None));
    std::fs::remove_file(fx.repo.join("a.txt")).unwrap();
    let s = assert_agree(&fx.repo);
    assert_eq!(
        kind(&s, "a.txt"),
        (Some(ChangeKind::Modified), Some(ChangeKind::Deleted))
    );
}

#[test]
fn after_commit_is_clean() {
    let fx = Fixture::new();
    fx.write("a.txt", "changed\n");
    fx.git(&["commit", "-qam", "two"]);
    let s = assert_agree(&fx.repo);
    assert!(s.files.is_empty());
}

#[test]
fn upstream_ahead_behind() {
    let fx = Fixture::new();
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
    let s = assert_agree(&fx.repo);
    assert_eq!(s.upstream.as_deref(), Some("origin/main"));
    assert_eq!((s.ahead, s.behind), (0, 0));

    // Remote gets 2 commits, we get 1.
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
    for i in 0..2 {
        std::fs::write(other.join(format!("r{i}")), "r").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-qm", "remote"]);
    }
    git(&other, &["push", "-q", "origin", "main"]);
    fx.write("local.txt", "l");
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-qm", "local"]);
    fx.git(&["fetch", "-q", "origin"]);
    let s = assert_agree(&fx.repo);
    assert_eq!((s.ahead, s.behind), (1, 2));
}

#[test]
fn detached_head() {
    let fx = Fixture::new();
    fx.git(&["checkout", "-q", "--detach"]);
    let s = assert_agree(&fx.repo);
    assert_eq!(s.branch, None);
}

#[test]
fn merge_conflict_counts() {
    let fx = Fixture::new();
    fx.git(&["checkout", "-qb", "side"]);
    fx.write("a.txt", "side\n");
    fx.git(&["commit", "-qam", "side"]);
    fx.git(&["checkout", "-q", "main"]);
    fx.write("a.txt", "main\n");
    fx.git(&["commit", "-qam", "main"]);
    assert!(!git_ok(&fx.repo, &["merge", "-q", "side"]));
    let s = assert_agree(&fx.repo);
    assert_eq!(s.conflicted, 1);
    assert_eq!(
        kind(&s, "a.txt"),
        (Some(ChangeKind::Conflicted), Some(ChangeKind::Conflicted))
    );
}

#[test]
fn rebase_in_progress_with_conflict() {
    let fx = Fixture::new();
    fx.git(&["checkout", "-qb", "topic"]);
    fx.write("a.txt", "topic\n");
    fx.git(&["commit", "-qam", "topic"]);
    fx.git(&["checkout", "-q", "main"]);
    fx.write("a.txt", "main\n");
    fx.write("b.txt", "b\n");
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-qm", "main"]);
    fx.git(&["checkout", "-q", "topic"]);
    assert!(!git_ok(&fx.repo, &["rebase", "main"]));
    let s = assert_agree(&fx.repo);
    assert_eq!(s.conflicted, 1);
    // Detached during the rebase.
    assert_eq!(s.branch, None);
    fx.git(&["rebase", "--abort"]);
    let s = assert_agree(&fx.repo);
    assert_eq!(s.branch.as_deref(), Some("topic"));
    assert_eq!(s.conflicted, 0);
}

#[test]
fn unborn_branch() {
    isolate();
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(tmp.path().join("x"), "x").unwrap();
    git(tmp.path(), &["add", "x"]);
    let s = assert_agree(tmp.path());
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.staged, 1);
}

#[test]
fn files_capped_at_2000() {
    let fx = Fixture::new();
    for i in 0..2005 {
        fx.write(&format!("many/f{i}"), "x");
    }
    let s = summarize(&fx.repo).unwrap();
    assert_eq!(s.untracked, 2005);
    assert_eq!(s.files.len(), GitSummary::MAX_FILES);
    assert!(s.truncated);
}

#[test]
fn log_newest_first() {
    let fx = Fixture::new();
    fx.write("a.txt", "2\n");
    fx.git(&["commit", "-qam", "second"]);
    let log = mmux_git::status::log(&fx.repo, 10).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].summary, "second");
    assert_eq!(log[0].oid, fx.git(&["rev-parse", "HEAD"]).trim());
    assert_eq!(log[0].parents, vec![log[1].oid.clone()]);
    assert_eq!(log[0].author, "Test");
    assert!(log[0].time > 1_600_000_000_000);
    assert_eq!(mmux_git::status::log(&fx.repo, 1).unwrap().len(), 1);
}
