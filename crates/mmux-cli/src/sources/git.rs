//! git for `mmux install | sources | update | publish`: the kept checkout, ref resolution.
//!
//! ```text
//!  sync:    <checkout>/.git? ── no ─► git init + remote add origin <url>
//!           git fetch --force --tags origin +refs/heads/*:refs/remotes/origin/*  ─► remote set-head origin --auto
//!  resolve: none   ─► newest stable v* semver tag ─► else origin/HEAD (the default branch)
//!           @<ref> ─► refs/tags/<ref> ─► refs/remotes/origin/<ref> ─► a commit (fetched by id when 40 hex)
//!  checkout: checkout --force --detach <sha> ─► clean -ffdx ─► HEAD == sha
//! ```
//! Every git runs with the person's own config and credentials (gh / ssh helpers), never prompts
//! (`GIT_TERMINAL_PROMPT=0`, stdin /dev/null), and ends within [`timeout`].

use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context as _, Result};

/// One git command's bound (`MMUX_GIT_TIMEOUT=<seconds>`, default 300).
pub fn timeout() -> Duration {
    let s = std::env::var("MMUX_GIT_TIMEOUT").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|s| *s > 0).unwrap_or(300);
    Duration::from_secs(s)
}

/// Run `git <args>` in `dir`: stdout (trimmed) on success, else an error with git's stderr.
pub fn git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let out = run(dir, args)?;
    if !out.0 {
        let err: String = out.2.trim().chars().take(600).collect();
        bail!("git {}: {}", args.iter().find(|a| !a.starts_with('-')).unwrap_or(&""), if err.is_empty() { "failed".into() } else { err });
    }
    Ok(out.1.trim().to_owned())
}

/// `git <args>`: (success, stdout, stderr).
pub fn run(dir: Option<&Path>, args: &[&str]) -> Result<(bool, String, String)> {
    let mut c = Command::new("git");
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.args(args).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never").env("GIT_ASKPASS", "").env("SSH_ASKPASS", "").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // ssh never asks either (BatchMode), unless the person set their own GIT_SSH_COMMAND
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let mut child = c.spawn().context("running git (is it installed?)")?;
    let (mut so, mut se) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let limit = timeout();
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("git {} took longer than {} s (MMUX_GIT_TIMEOUT)", args.first().unwrap_or(&""), limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let (o, e) = (t_out.join().unwrap_or_default(), t_err.join().unwrap_or_default());
    Ok((status.success(), o, e))
}

/// The checkout at `dir` follows `url`: created on first use, then fetched (branches, tags).
pub fn sync(url: &str, dir: &Path) -> Result<()> {
    let fresh = !dir.join(".git").exists();
    if fresh {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        git(Some(dir), &["init", "--quiet"])?;
        git(Some(dir), &["remote", "add", "origin", url])?;
    } else if git(Some(dir), &["remote", "get-url", "origin"]).ok().as_deref() != Some(url) {
        git(Some(dir), &["remote", "set-url", "origin", url])?;
    }
    if let Err(e) = git(Some(dir), &["fetch", "--quiet", "--force", "--tags", "--prune", "origin", "+refs/heads/*:refs/remotes/origin/*"]) {
        if fresh {
            let _ = std::fs::remove_dir_all(dir); // nothing came: no empty checkout left behind
        }
        return Err(e.context(format!("fetching {url}")));
    }
    let _ = run(Some(dir), &["remote", "set-head", "origin", "--auto"]);
    Ok(())
}

/// A `vX.Y.Z` tag (`v1`, `v1.2` count as `.0`; `-pre` releases are kept apart).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Semver {
    pub nums: [u64; 3],
    /// A release, not a `-pre` (sorts after its prereleases).
    pub stable: bool,
    pub pre: String,
}

pub fn semver(tag: &str) -> Option<Semver> {
    let v = tag.strip_prefix('v')?;
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, p.to_owned()),
        None => (v.split('+').next().unwrap_or(v), String::new()),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (i, p) in parts.iter().enumerate() {
        nums[i] = p.parse().ok()?;
    }
    Some(Semver { nums, stable: pre.is_empty(), pre })
}

/// The newest stable `v*` tag among `tags`.
pub fn newest_tag<'a>(tags: impl IntoIterator<Item = &'a str>) -> Option<String> {
    tags.into_iter().filter_map(|t| semver(t).filter(|s| s.stable).map(|s| (s, t))).max().map(|(_, t)| t.to_owned())
}

/// The checkout's `v*` tags.
pub fn tags(dir: &Path) -> Result<Vec<String>> { Ok(git(Some(dir), &["tag", "-l", "v*"])?.lines().map(str::to_owned).collect()) }

/// The commit `rev` names, or `None`.
pub fn commit_of(dir: &Path, rev: &str) -> Option<String> {
    let r = run(Some(dir), &["rev-parse", "--quiet", "--verify", &format!("{rev}^{{commit}}")]).ok()?;
    r.0.then(|| r.1.trim().to_owned()).filter(|s| s.len() == 40)
}

/// The remote's default branch (origin/HEAD; else main, else master).
pub fn default_branch(dir: &Path) -> Option<String> {
    if let Ok(s) = git(Some(dir), &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if let Some(b) = s.strip_prefix("origin/") {
            return Some(b.to_owned());
        }
    }
    ["main", "master"].into_iter().find(|b| commit_of(dir, &format!("refs/remotes/origin/{b}")).is_some()).map(str::to_owned)
}

/// What a ref resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub sha: String,
    /// The tag it is (asked for, or the newest one).
    pub tag: Option<String>,
    /// The branch it follows.
    pub branch: Option<String>,
}

impl Resolved {
    /// `v1.2.0`, `main`, or nothing (an exact commit).
    pub fn what(&self) -> String { self.tag.clone().or_else(|| self.branch.clone()).unwrap_or_default() }
}

/// `rev` → a commit. `None`: the newest stable `v*` tag, else the default branch.
pub fn resolve(dir: &Path, url: &str, rev: Option<&str>) -> Result<Resolved> {
    let Some(rev) = rev else {
        if let Some(t) = newest_tag(tags(dir)?.iter().map(String::as_str)) {
            let sha = commit_of(dir, &format!("refs/tags/{t}")).ok_or_else(|| anyhow!("{url}: tag {t} names no commit"))?;
            return Ok(Resolved { sha, tag: Some(t), branch: None });
        }
        let b = default_branch(dir).ok_or_else(|| anyhow!("{url}: no v* tag and no default branch (an empty repo?)"))?;
        let sha = commit_of(dir, &format!("refs/remotes/origin/{b}")).ok_or_else(|| anyhow!("{url}: branch {b} names no commit"))?;
        return Ok(Resolved { sha, tag: None, branch: Some(b) });
    };
    if let Some(sha) = commit_of(dir, &format!("refs/tags/{rev}")) {
        return Ok(Resolved { sha, tag: Some(rev.to_owned()), branch: None });
    }
    if let Some(sha) = commit_of(dir, &format!("refs/remotes/origin/{rev}")) {
        return Ok(Resolved { sha, tag: None, branch: Some(rev.to_owned()) });
    }
    let hex = rev.len() >= 7 && rev.len() <= 40 && rev.bytes().all(|b| b.is_ascii_hexdigit());
    if hex {
        let rev = rev.to_ascii_lowercase();
        if rev.len() == 40 && commit_of(dir, &rev).is_none() {
            // a commit no branch or tag reaches (GitHub serves those by id)
            let _ = run(Some(dir), &["fetch", "--quiet", "origin", &rev]);
        }
        if let Some(sha) = commit_of(dir, &rev).filter(|s| s.starts_with(&rev)) {
            return Ok(Resolved { sha, tag: None, branch: None });
        }
    }
    bail!("{url}: no tag, branch or commit `{rev}`")
}

/// Check `sha` out detached, nothing else in the tree; HEAD verified.
pub fn checkout(dir: &Path, sha: &str) -> Result<()> {
    git(Some(dir), &["-c", "advice.detachedHead=false", "checkout", "--quiet", "--force", "--detach", sha])?;
    git(Some(dir), &["clean", "-ffdxq"])?;
    let head = git(Some(dir), &["rev-parse", "HEAD"])?;
    if head != sha {
        bail!("{}: HEAD is {head}, not {sha}", dir.display());
    }
    Ok(())
}

/// HEAD of the repo at `dir`, if it is one.
pub fn head(dir: &Path) -> Option<String> { commit_of(dir, "HEAD") }

/// `git diff --shortstat` + the first changed files between two commits, under `sub`.
pub fn diff_summary(dir: &Path, old: &str, new: &str, sub: &str, max_files: usize) -> String {
    let path = if sub.is_empty() { "." } else { sub };
    let stat = git(Some(dir), &["diff", "--shortstat", old, new, "--", path]).unwrap_or_default();
    let files = git(Some(dir), &["diff", "--name-status", old, new, "--", path]).unwrap_or_default();
    let lines: Vec<&str> = files.lines().collect();
    let mut out = if stat.is_empty() { "  no file changes".to_owned() } else { format!("  {stat}") };
    for l in lines.iter().take(max_files) {
        out.push_str(&format!("\n    {}", l.replace('\t', "  ")));
    }
    if lines.len() > max_files {
        out.push_str(&format!("\n    … {} more", lines.len() - max_files));
    }
    out
}

/// The first 7 of a sha.
pub fn short(sha: &str) -> &str { &sha[..sha.len().min(7)] }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_tags() {
        assert_eq!(newest_tag(["v1.2.0", "v1.10.0", "v1.9.9", "v2.0.0-rc1", "release", "v0.9"]), Some("v1.10.0".into()));
        assert_eq!(newest_tag(["v2.0.0-rc1", "x"]), None);
        assert_eq!(newest_tag(["v1", "v1.0.1"]), Some("v1.0.1".into()));
        assert!(semver("v1.2.3.4").is_none() && semver("1.2.3").is_none() && semver("vx").is_none());
        assert!(semver("v1.2.3-rc1").unwrap() < semver("v1.2.3").unwrap());
    }
}
