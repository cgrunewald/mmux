//! Repo / worktree discovery (gix) and `git worktree list --porcelain` parsing.

use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use mmux_proto::model::Remote;

use crate::{
    err::{invalid, Ctx, Result},
    status::open,
};

/// What `repo.add` learns about a repository (blocking).
#[derive(Debug, Clone)]
pub struct RepoInfo {
    /// Main worktree path (canonical).
    pub main: PathBuf,
    pub common_dir: PathBuf,
    pub name: String,
    pub remotes: Vec<Remote>,
}

pub fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_owned())
}

pub fn discover_repo(path: &Path) -> Result<RepoInfo> {
    let repo = gix::discover(path)
        .map_err(|e| crate::err::not_found(format!("{}: {e}", path.display())))?;
    let main_repo = repo.main_repo().ctx("main repo")?;
    let main = main_repo.workdir().map(canonical).ok_or_else(|| {
        invalid(format!(
            "{}: bare repositories are not supported",
            path.display()
        ))
    })?;
    let name = main
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut remotes = Vec::new();
    let cfg = main_repo.config_snapshot();
    for rname in main_repo.remote_names() {
        let rname = rname.to_str_lossy().into_owned();
        let url = cfg
            .string(format!("remote.{rname}.url").as_str())
            .map(|u| u.to_str_lossy().into_owned())
            .unwrap_or_default();
        remotes.push(Remote { name: rname, url });
    }
    Ok(RepoInfo {
        main,
        common_dir: canonical(main_repo.common_dir()),
        name,
        remotes,
    })
}

/// One record of `git worktree list --porcelain`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PorcelainWorktree {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

pub fn parse_worktree_list(out: &str) -> Vec<PorcelainWorktree> {
    let mut v = Vec::new();
    let mut cur: Option<PorcelainWorktree> = None;
    for line in out.lines() {
        if line.is_empty() {
            v.extend(cur.take());
            continue;
        }
        let (k, val) = line.split_once(' ').unwrap_or((line, ""));
        if k == "worktree" {
            v.extend(cur.take());
            cur = Some(PorcelainWorktree {
                path: PathBuf::from(val),
                ..Default::default()
            });
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        match k {
            "HEAD" => c.head = val.to_owned(),
            "branch" => c.branch = Some(val.strip_prefix("refs/heads/").unwrap_or(val).to_owned()),
            "bare" => c.bare = true,
            "detached" => c.detached = true,
            "locked" => c.locked = true,
            "prunable" => c.prunable = true,
            _ => {}
        }
    }
    v.extend(cur);
    v
}

/// Private and common git dirs of the worktree at `path` (blocking).
pub fn git_dirs(path: &Path) -> Result<(PathBuf, PathBuf)> {
    let repo = open(path)?;
    Ok((canonical(repo.git_dir()), canonical(repo.common_dir())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_list() {
        let out = "worktree /r\nHEAD abc\nbranch refs/heads/main\n\nworktree /r.wt/x\nHEAD def\ndetached\nlocked reason\n\n\
                   worktree /gone\nHEAD 123\nbranch refs/heads/feat/y\nprunable gitdir file points to non-existent location\n";
        let v = parse_worktree_list(out);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].branch.as_deref(), Some("main"));
        assert!(v[1].detached && v[1].locked && v[1].branch.is_none());
        assert_eq!(v[2].branch.as_deref(), Some("feat/y"));
        assert!(v[2].prunable);
        assert_eq!(v[1].path, PathBuf::from("/r.wt/x"));
    }
}
