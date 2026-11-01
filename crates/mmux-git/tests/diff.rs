//! G3: structured diffs, stable hunk ids, paging.
mod common;
use common::*;
use mmux_git::diff::{self, DiffRequest, PAGE_BUDGET};
use mmux_proto::{
    methods::GitDiffParams,
    model::{ChangeKind, DiffScope, HunkId, LineKind},
};

fn two_hunk_edit(fx: &Fixture) {
    // 30 lines; change line 2 and line 28 -> two separate hunks.
    fx.write("b.txt", &lines(1..=30));
    fx.git(&["add", "b.txt"]);
    fx.git(&["commit", "-qm", "b"]);
    let mut s = lines(1..=30)
        .replace("line 2\n", "line two\n")
        .replace("line 28\n", "line 28a\nline 28b\n");
    s.push_str("tail\n");
    fx.write("b.txt", &s);
}

#[test]
fn unstaged_hunks_lines_and_ids() {
    let fx = Fixture::new();
    two_hunk_edit(&fx);
    let files = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    assert_eq!(files.len(), 1);
    let f = &files[0].diff;
    assert_eq!(f.path, "b.txt");
    assert_eq!(f.status, ChangeKind::Modified);
    assert!(!f.binary);
    assert_eq!(f.hunks.len(), 2);
    let h = &f.hunks[0];
    assert_eq!(h.header, "@@ -1,5 +1,5 @@");
    assert_eq!(
        (h.old_start, h.old_lines, h.new_start, h.new_lines),
        (1, 5, 1, 5)
    );
    let dels: Vec<_> = h.lines.iter().filter(|l| l.kind == LineKind::Del).collect();
    let adds: Vec<_> = h.lines.iter().filter(|l| l.kind == LineKind::Add).collect();
    assert_eq!(dels[0].text, "line 2");
    assert_eq!(dels[0].old_no, Some(2));
    assert_eq!(adds[0].text, "line two");
    assert_eq!(adds[0].new_no, Some(2));
    // Ids are the mmux-proto FNV-1a scheme.
    for h in &f.hunks {
        assert_eq!(h.id, HunkId::compute("b.txt", &h.header, &h.lines));
    }
    // Same output as git's own unified diff headers.
    let git_headers: Vec<String> = fx
        .git(&["diff", "-U3", "--no-color", "b.txt"])
        .lines()
        .filter(|l| l.starts_with("@@"))
        .map(|l| l.split(" @@").next().unwrap().to_owned() + " @@")
        .collect();
    let ours: Vec<_> = f.hunks.iter().map(|h| h.header.clone()).collect();
    assert_eq!(ours, git_headers);
}

#[test]
fn hunk_ids_stable_across_unrelated_edits() {
    let fx = Fixture::new();
    two_hunk_edit(&fx);
    let a = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    fx.write("other.txt", "unrelated\n");
    let b = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    let b_file = b.iter().find(|f| f.diff.path == "b.txt").unwrap();
    assert_eq!(a[0].diff.hunks, b_file.diff.hunks);
}

#[test]
fn staged_and_ref_scopes() {
    let fx = Fixture::new();
    fx.write("a.txt", &lines(1..=10).replace("line 5\n", "five\n"));
    fx.git(&["add", "a.txt"]);
    fx.write(
        "a.txt",
        &lines(1..=10)
            .replace("line 5\n", "five\n")
            .replace("line 9\n", "nine\n"),
    );
    let staged = diff::compute(
        &fx.repo,
        &DiffRequest {
            scope: DiffScope::Staged,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(staged.len(), 1);
    let s_adds: Vec<_> = staged[0]
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.kind == LineKind::Add)
        .map(|l| &l.text)
        .collect();
    assert_eq!(s_adds, vec!["five"]);
    let unstaged = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    let u_adds: Vec<_> = unstaged[0]
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.kind == LineKind::Add)
        .map(|l| &l.text)
        .collect();
    assert_eq!(u_adds, vec!["nine"]);
    let r = diff::compute(
        &fx.repo,
        &DiffRequest {
            scope: DiffScope::Ref,
            base: Some("HEAD".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let r_adds: Vec<_> = r[0]
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.kind == LineKind::Add)
        .map(|l| l.text.clone())
        .collect();
    assert_eq!(r_adds, vec!["five", "nine"]);
    // ref needs base
    assert!(diff::compute(
        &fx.repo,
        &DiffRequest {
            scope: DiffScope::Ref,
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn ref_scope_against_older_commit_and_deletions() {
    let fx = Fixture::new();
    let first = fx.git(&["rev-parse", "HEAD"]).trim().to_owned();
    fx.write("c.txt", "c\n");
    fx.git(&["add", "c.txt"]);
    fx.git(&["commit", "-qm", "c"]);
    std::fs::remove_file(fx.repo.join(".gitignore")).unwrap();
    let r = diff::compute(
        &fx.repo,
        &DiffRequest {
            scope: DiffScope::Ref,
            base: Some(first),
            ..Default::default()
        },
    )
    .unwrap();
    let st: Vec<_> = r
        .iter()
        .map(|f| (f.diff.path.as_str(), f.diff.status))
        .collect();
    assert_eq!(
        st,
        vec![
            (".gitignore", ChangeKind::Deleted),
            ("c.txt", ChangeKind::Added)
        ]
    );
}

#[test]
fn untracked_new_file_and_binary_and_no_eol() {
    let fx = Fixture::new();
    fx.write("n.txt", "one\ntwo");
    std::fs::write(fx.repo.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
    let files = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    let n = files.iter().find(|f| f.diff.path == "n.txt").unwrap();
    assert_eq!(n.diff.status, ChangeKind::Untracked);
    assert_eq!(n.diff.hunks[0].header, "@@ -0,0 +1,2 @@");
    assert_eq!(n.no_eol[0], vec![false, true]);
    let b = files.iter().find(|f| f.diff.path == "bin.dat").unwrap();
    assert!(b.diff.binary);
    assert!(b.diff.hunks.is_empty());
    let patch = diff::patch_for(n, &[0]);
    assert!(patch.contains("new file mode 100644\n--- /dev/null\n+++ b/n.txt\n"));
    assert!(patch.ends_with("+two\n\\ No newline at end of file\n"));
}

#[test]
fn paths_filter_and_context() {
    let fx = Fixture::new();
    fx.write("a.txt", &lines(1..=10).replace("line 5\n", "five\n"));
    fx.write("d/x.txt", "x\n");
    let only = diff::compute(
        &fx.repo,
        &DiffRequest {
            paths: Some(vec!["d".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].diff.path, "d/x.txt");
    let c0 = diff::compute(
        &fx.repo,
        &DiffRequest {
            paths: Some(vec!["a.txt".into()]),
            context: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(c0[0].diff.hunks[0].header, "@@ -5 +5 @@");
    assert_eq!(c0[0].diff.hunks[0].lines.len(), 2);
}

#[test]
fn paging_small_budget_roundtrips() {
    let fx = Fixture::new();
    for i in 0..20 {
        fx.write(&format!("p/f{i:02}.txt"), &lines(1..=40));
    }
    let all = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    let full: Vec<_> = all.iter().map(|f| f.diff.clone()).collect();
    let mut cursor = None;
    let mut got = Vec::new();
    let mut pages = 0;
    loop {
        let page = diff::page(all.clone(), cursor.as_deref(), 2000).unwrap();
        assert!(
            rmp_serde::to_vec_named(&page).unwrap().len() <= 2000 + 64,
            "page too big"
        );
        pages += 1;
        for f in page.files {
            match got.last_mut() {
                Some(prev) if prev_path(prev) == f.path => extend(prev, f),
                _ => got.push(f),
            }
        }
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert!(pages > 5, "expected several pages, got {pages}");
    assert_eq!(got, full);
}

fn prev_path(f: &mmux_proto::model::FileDiff) -> String {
    f.path.clone()
}
fn extend(prev: &mut mmux_proto::model::FileDiff, f: mmux_proto::model::FileDiff) {
    prev.hunks.extend(f.hunks)
}

#[test]
fn split_hunks_within_one_file_across_pages() {
    let fx = Fixture::new();
    // One file, many hunks.
    let base: String = (1..=400).map(|i| format!("row {i}\n")).collect();
    fx.write("big.txt", &base);
    fx.git(&["add", "big.txt"]);
    fx.git(&["commit", "-qm", "big"]);
    let edited: String = (1..=400)
        .map(|i| {
            if i % 10 == 0 {
                format!("ROW {i}\n")
            } else {
                format!("row {i}\n")
            }
        })
        .collect();
    fx.write("big.txt", &edited);
    let all = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    assert_eq!(all[0].diff.hunks.len(), 40);
    let p1 = diff::page(all.clone(), None, 3000).unwrap();
    let c = p1.next_cursor.clone().unwrap();
    assert!(c.ends_with(":big.txt"), "{c}");
    let p2 = diff::page(all.clone(), Some(&c), 3000).unwrap();
    assert_eq!(p2.files[0].path, "big.txt");
    assert_eq!(
        p2.files[0].hunks[0],
        all[0].diff.hunks[p1.files[0].hunks.len()]
    );
    assert!(diff::page(all, Some("garbage"), 3000).is_err());
}

#[tokio::test]
async fn git_diff_pages_at_256k() {
    let fx = Fixture::new();
    // ~600 KiB of new content in 6 files.
    let chunk: String = (0..2000)
        .map(|i| format!("{i:08} the quick brown fox jumps over the lazy dog\n"))
        .collect();
    for i in 0..6 {
        fx.write(&format!("big{i}.txt"), &chunk);
    }
    let (svc, _rx) = service(false);
    add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    let mut cursor = None;
    let mut files = 0;
    let mut pages = 0;
    loop {
        let r = svc
            .git_diff(GitDiffParams {
                worktree: wt,
                scope: DiffScope::Unstaged,
                cursor: cursor.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        let len = rmp_serde::to_vec_named(&r).unwrap().len();
        assert!(len <= 256 * 1024, "page {len} > 256 KiB");
        assert!(len <= PAGE_BUDGET);
        pages += 1;
        files += r
            .files
            .iter()
            .filter(|f| {
                f.hunks
                    .first()
                    .is_some_and(|h| h.lines[0].new_no == Some(1))
            })
            .count();
        if r.next_cursor.is_none() {
            break;
        }
        cursor = r.next_cursor;
    }
    assert!(pages >= 3, "pages={pages}");
    assert_eq!(files, 6);
}

#[test]
fn oversized_single_hunk_is_flagged() {
    let fx = Fixture::new();
    let chunk: String = (0..20000)
        .map(|i| format!("{i:08} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"))
        .collect();
    fx.write("huge.txt", &chunk);
    let all = diff::compute(&fx.repo, &DiffRequest::default()).unwrap();
    let p = diff::page(all, None, PAGE_BUDGET).unwrap();
    assert!(p.files[0].binary);
    assert!(p.files[0].hunks.is_empty());
    assert!(p.next_cursor.is_none());
}
