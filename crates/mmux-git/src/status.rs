//! gix reads: `GitSummary` (status), head/upstream/ahead-behind, log.
//! Also a `git status --porcelain=v2` parser used by polling mode, where the
//! CLI's fsmonitor / untracked-cache make periodic status cheap.

use std::{collections::BTreeMap, path::Path};

use gix::bstr::ByteSlice;
use mmux_proto::model::{ChangeKind, Commit, FileStatus, GitSummary};

use crate::err::{Ctx, Result};

pub(crate) fn open(path: &Path) -> Result<gix::Repository> {
    gix::open(path).map_err(|e| {
        crate::err::not_found(format!("not a git repository: {}: {e}", path.display()))
    })
}

/// HEAD as seen by this worktree.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeadInfo {
    /// Short branch name; `None` when detached.
    pub branch: Option<String>,
    /// Hex oid; empty on an unborn branch.
    pub oid: String,
    /// Short upstream name (`origin/main`).
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

pub(crate) fn head_info(repo: &gix::Repository) -> Result<HeadInfo> {
    let mut out = HeadInfo::default();
    let head_name = repo.head_name().ctx("head name")?;
    out.branch = head_name
        .as_ref()
        .map(|n| n.shorten().to_str_lossy().into_owned());
    let head_id = repo.head_id().ok().map(|id| id.detach());
    out.oid = head_id.map(|i| i.to_string()).unwrap_or_default();
    let (Some(name), Some(head_id)) = (head_name, head_id) else {
        return Ok(out);
    };
    let Some(Ok(up)) =
        repo.branch_remote_tracking_ref_name(name.as_ref(), gix::remote::Direction::Fetch)
    else {
        return Ok(out);
    };
    out.upstream = Some(up.shorten().to_str_lossy().into_owned());
    let Ok(Some(mut r)) = repo.try_find_reference(up.as_ref()) else {
        return Ok(out);
    };
    let Ok(up_id) = r.peel_to_id() else {
        return Ok(out);
    };
    let up_id = up_id.detach();
    if up_id != head_id {
        out.ahead = count(repo, head_id, up_id)?;
        out.behind = count(repo, up_id, head_id)?;
    }
    Ok(out)
}

/// Commits reachable from `tip` but not from `hidden`.
fn count(repo: &gix::Repository, tip: gix::ObjectId, hidden: gix::ObjectId) -> Result<u32> {
    let walk = repo
        .rev_walk([tip])
        .with_hidden([hidden])
        .all()
        .ctx("rev walk")?;
    let mut n = 0u32;
    for c in walk {
        c.ctx("rev walk")?;
        n += 1;
    }
    Ok(n)
}

/// Collect status entries. `head_tree`: compare the index against this tree
/// instead of `HEAD^{tree}` (used by `git.diff{scope: ref}`).
pub(crate) fn collect(
    repo: &gix::Repository,
    head_tree: Option<gix::ObjectId>,
) -> Result<BTreeMap<String, FileStatus>> {
    use gix::status::{index_worktree::Item as Iw, Item, UntrackedFiles};
    use gix_status_types::*;

    let mut platform = repo
        .status(gix::progress::Discard)
        .ctx("status")?
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled);
    if let Some(t) = head_tree {
        platform = platform.head_tree(t);
    }
    let iter = platform
        .into_iter(Vec::<gix::bstr::BString>::new())
        .ctx("status")?;
    let mut files: BTreeMap<String, FileStatus> = BTreeMap::new();
    fn slot<'a>(files: &'a mut BTreeMap<String, FileStatus>, path: &[u8]) -> &'a mut FileStatus {
        let p = path.to_str_lossy().into_owned();
        files.entry(p.clone()).or_insert_with(|| FileStatus {
            path: p,
            ..Default::default()
        })
    }
    for item in iter {
        let item = item.ctx("status item")?;
        match item {
            Item::TreeIndex(change) => {
                use gix::diff::index::ChangeRef as C;
                let (path, kind, old) = match &change {
                    C::Addition { location, .. } => (location.as_ref(), ChangeKind::Added, None),
                    C::Deletion { location, .. } => (location.as_ref(), ChangeKind::Deleted, None),
                    C::Modification {
                        location,
                        previous_entry_mode,
                        entry_mode,
                        ..
                    } => (
                        location.as_ref(),
                        if mode_kind(*previous_entry_mode) != mode_kind(*entry_mode) {
                            ChangeKind::TypeChanged
                        } else {
                            ChangeKind::Modified
                        },
                        None,
                    ),
                    C::Rewrite {
                        location,
                        source_location,
                        copy,
                        ..
                    } => (
                        location.as_ref(),
                        if *copy {
                            ChangeKind::Copied
                        } else {
                            ChangeKind::Renamed
                        },
                        Some(source_location.to_str_lossy().into_owned()),
                    ),
                };
                let s = slot(&mut files, path);
                if s.index != Some(ChangeKind::Conflicted) {
                    s.index = Some(kind);
                    s.old_path = old;
                }
            }
            Item::IndexWorktree(Iw::Modification {
                rela_path, status, ..
            }) => {
                let kind = match status {
                    EntryStatus::Conflict { .. } => ChangeKind::Conflicted,
                    EntryStatus::IntentToAdd => ChangeKind::Added,
                    EntryStatus::NeedsUpdate(_) => continue,
                    EntryStatus::Change(Change::Removed) => ChangeKind::Deleted,
                    EntryStatus::Change(Change::Type { .. }) => ChangeKind::TypeChanged,
                    EntryStatus::Change(Change::Modification { .. }) => ChangeKind::Modified,
                    EntryStatus::Change(Change::SubmoduleModification(_)) => ChangeKind::Modified,
                };
                let s = slot(&mut files, rela_path.as_ref());
                if kind == ChangeKind::Conflicted {
                    s.index = Some(ChangeKind::Conflicted);
                    s.old_path = None;
                }
                s.worktree = Some(kind);
            }
            Item::IndexWorktree(Iw::DirectoryContents { entry, .. }) => {
                if matches!(entry.status, gix::dir::entry::Status::Untracked) {
                    slot(&mut files, entry.rela_path.as_ref()).worktree =
                        Some(ChangeKind::Untracked);
                }
            }
            Item::IndexWorktree(Iw::Rewrite { .. }) => {}
        }
    }
    Ok(files)
}

fn mode_kind(m: gix::index::entry::Mode) -> u8 {
    use gix::index::entry::Mode;
    if m == Mode::SYMLINK {
        1
    } else if m == Mode::COMMIT {
        2
    } else {
        0
    }
}

mod gix_status_types {
    pub use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
}

/// Build a [`GitSummary`] from collected entries plus head info.
pub(crate) fn summary_from(files: BTreeMap<String, FileStatus>, head: &HeadInfo) -> GitSummary {
    let mut s = GitSummary {
        branch: head.branch.clone(),
        upstream: head.upstream.clone(),
        ahead: head.ahead,
        behind: head.behind,
        ..Default::default()
    };
    for f in files.values() {
        if f.index == Some(ChangeKind::Conflicted) || f.worktree == Some(ChangeKind::Conflicted) {
            s.conflicted += 1;
            continue;
        }
        if f.index.is_some() {
            s.staged += 1;
        }
        match f.worktree {
            Some(ChangeKind::Untracked) => s.untracked += 1,
            Some(_) => s.unstaged += 1,
            None => {}
        }
    }
    s.truncated = files.len() > GitSummary::MAX_FILES;
    s.files = files.into_values().take(GitSummary::MAX_FILES).collect();
    s
}

/// Full status of the worktree at `path` (blocking).
pub fn summarize(path: &Path) -> Result<GitSummary> {
    Ok(snapshot(path)?.0)
}

/// Status plus HEAD info (blocking, gix).
pub fn snapshot(path: &Path) -> Result<(GitSummary, HeadInfo)> {
    let repo = open(path)?;
    let head = head_info(&repo)?;
    let files = collect(&repo, None)?;
    Ok((summary_from(files, &head), head))
}

/// `git.log{limit}` from HEAD, newest first (blocking).
pub fn log(path: &Path, limit: u32) -> Result<Vec<Commit>> {
    let repo = open(path)?;
    let Ok(head) = repo.head_id() else {
        return Ok(Vec::new());
    };
    let walk = repo
        .rev_walk([head.detach()])
        .sorting(gix::revision::walk::Sorting::ByCommitTime(
            Default::default(),
        ))
        .all()
        .ctx("rev walk")?;
    let mut out = Vec::new();
    for info in walk.take(limit as usize) {
        let info = info.ctx("rev walk")?;
        let commit = info.object().ctx("commit")?;
        let summary = commit
            .message()
            .map(|m| m.summary().to_str_lossy().into_owned())
            .unwrap_or_default();
        let (author, time) = match commit.author() {
            Ok(sig) => (
                sig.name.to_str_lossy().into_owned(),
                sig.seconds().max(0) as u64 * 1000,
            ),
            Err(_) => (String::new(), 0),
        };
        out.push(Commit {
            oid: info.id.to_string(),
            summary,
            author,
            time,
            parents: info.parent_ids.iter().map(|p| p.to_string()).collect(),
        });
    }
    Ok(out)
}

// ------------------------------------------------------------ porcelain v2

/// Parse `git status --porcelain=v2 --branch -z` into a [`GitSummary`].
pub fn parse_porcelain_v2(out: &[u8]) -> GitSummary {
    parse_porcelain_v2_head(out).0
}

/// Like [`parse_porcelain_v2`], also returning HEAD info.
pub fn parse_porcelain_v2_head(out: &[u8]) -> (GitSummary, HeadInfo) {
    let mut head = HeadInfo::default();
    let mut files: BTreeMap<String, FileStatus> = BTreeMap::new();
    let mut recs = out.split(|b| *b == 0).peekable();
    let xy = |c: u8| -> Option<ChangeKind> {
        Some(match c {
            b'M' => ChangeKind::Modified,
            b'A' => ChangeKind::Added,
            b'D' => ChangeKind::Deleted,
            b'R' => ChangeKind::Renamed,
            b'C' => ChangeKind::Copied,
            b'T' => ChangeKind::TypeChanged,
            _ => return None,
        })
    };
    while let Some(rec) = recs.next() {
        if rec.is_empty() {
            continue;
        }
        let line = rec.to_str_lossy();
        if let Some(h) = line.strip_prefix("# ") {
            let mut it = h.splitn(2, ' ');
            let (k, v) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
            match k {
                "branch.oid" if v != "(initial)" => head.oid = v.to_owned(),
                "branch.head" if v != "(detached)" => head.branch = Some(v.to_owned()),
                "branch.upstream" => head.upstream = Some(v.to_owned()),
                "branch.ab" => {
                    for part in v.split(' ') {
                        if let Some(a) = part.strip_prefix('+') {
                            head.ahead = a.parse().unwrap_or(0);
                        } else if let Some(b) = part.strip_prefix('-') {
                            head.behind = b.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let (tag, rest) = line.split_at(1);
        let rest = rest.trim_start();
        match tag {
            // 1 XY sub mH mI mW hH hI path
            "1" | "2" => {
                let n = if tag == "1" { 8 } else { 9 };
                let fields: Vec<&str> = rest.splitn(n, ' ').collect();
                let xyb = fields[0].as_bytes();
                let path = fields.last().copied().unwrap_or_default().to_owned();
                let old_path = if tag == "2" {
                    recs.next().map(|p| p.to_str_lossy().into_owned())
                } else {
                    None
                };
                files.insert(
                    path.clone(),
                    FileStatus {
                        path,
                        old_path,
                        index: xy(xyb[0]),
                        worktree: xy(xyb[1]),
                    },
                );
            }
            "u" => {
                let path = rest.splitn(10, ' ').last().unwrap_or_default().to_owned();
                files.insert(
                    path.clone(),
                    FileStatus {
                        path,
                        old_path: None,
                        index: Some(ChangeKind::Conflicted),
                        worktree: Some(ChangeKind::Conflicted),
                    },
                );
            }
            "?" => {
                let path = rest.to_owned();
                files.insert(
                    path.clone(),
                    FileStatus {
                        path,
                        worktree: Some(ChangeKind::Untracked),
                        ..Default::default()
                    },
                );
            }
            _ => {}
        }
    }
    (summary_from(files, &head), head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_v2_records() {
        let mut out = Vec::new();
        for rec in [
            "# branch.oid 0123",
            "# branch.head feat",
            "# branch.upstream origin/feat",
            "# branch.ab +2 -3",
            "1 M. N... 100644 100644 100644 aaa bbb staged.txt",
            "1 .M N... 100644 100644 100644 aaa aaa with space.txt",
            "2 R. N... 100644 100644 100644 aaa aaa R100 new.txt",
            "old.txt",
            "u UU N... 100644 100644 100644 100644 a b c conflict.txt",
            "? untracked.txt",
        ] {
            out.extend_from_slice(rec.as_bytes());
            out.push(0);
        }
        let (s, h) = parse_porcelain_v2_head(&out);
        assert_eq!(h.oid, "0123");
        assert_eq!(s.branch.as_deref(), Some("feat"));
        assert_eq!(s.upstream.as_deref(), Some("origin/feat"));
        assert_eq!((s.ahead, s.behind), (2, 3));
        assert_eq!(
            (s.staged, s.unstaged, s.untracked, s.conflicted),
            (2, 1, 1, 1)
        );
        let r = s.files.iter().find(|f| f.path == "new.txt").unwrap();
        assert_eq!(
            (r.index, r.old_path.as_deref()),
            (Some(ChangeKind::Renamed), Some("old.txt"))
        );
        assert!(s
            .files
            .iter()
            .any(|f| f.path == "with space.txt" && f.worktree == Some(ChangeKind::Modified)));
    }
}
