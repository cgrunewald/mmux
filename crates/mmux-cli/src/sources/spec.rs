//! `mmux install <source>`: what the source names.
//!
//! ```text
//!  ./dir | /abs/dir (exists)                         ─► Local
//!  owner/repo[/path…][@ref]                          ─► github.com/owner/repo
//!  [https://]github.com/owner/repo[.git][/tree/<ref>/<path…>][@ref]
//!  https://host/a/b/repo[.git][@ref|#ref]  ssh://…  git@host:a/repo[.git][@ref]  file:///…/repo[.git][@ref]
//!  git+https://…#<ref>  (the `mmux apps install` form)
//! ```
//! `@ref` is a tag, a branch or a commit; it ends the source (`owner/repo/sub@v1.2`, `…/repo@feature/x`).

use std::path::{Path, PathBuf};

/// A parsed install source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    Local(PathBuf),
    Remote(Remote),
}

/// A git repo somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    /// What `git fetch` gets.
    pub url: String,
    /// `github.com`, `gitlab.example.com`, `local` (file://).
    pub host: String,
    /// The path on the host, `.git` dropped: `owner/repo`, `group/sub/repo`, `tmp/x/repo`.
    pub path: Vec<String>,
    /// The asked ref (tag, branch, commit), if any.
    pub rev: Option<String>,
    /// A folder inside the repo.
    pub sub: Option<String>,
}

impl Remote {
    pub fn is_github(&self) -> bool { self.host == "github.com" && self.path.len() == 2 }

    /// `owner/repo` on GitHub, else the URL.
    pub fn display(&self) -> String {
        if self.is_github() {
            self.path.join("/")
        } else {
            self.url.clone()
        }
    }
}

/// A file or folder name a source may use as is.
fn plain(s: &str) -> bool { !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) }

/// A ref git takes as an argument (never an option, no ref-name tricks).
pub fn ref_ok(r: &str) -> bool {
    !r.is_empty() && !r.starts_with('-') && !r.contains("..") && !r.ends_with('/') && !r.ends_with(".lock") && r.chars().all(|c| c.is_ascii_alphanumeric() || "-_./+".contains(c))
}

/// A folder inside a repo: plain relative segments.
pub fn sub_ok(s: &str) -> bool { s.split('/').all(|p| !p.is_empty() && p != "." && p != "..") && !s.starts_with('/') }

/// Split a trailing `@ref` off: the last `@` after the repo path started (not a `user@` before the host).
fn split_at_ref(s: &str) -> (&str, Option<&str>) {
    match s.rfind('@') {
        Some(i) if s[..i].split_once("://").map_or(&s[..i], |(_, r)| r).contains('/') => (&s[..i], Some(&s[i + 1..])),
        _ => (s, None),
    }
}

fn segs(p: &str) -> Vec<String> { p.split('/').filter(|s| !s.is_empty()).map(str::to_owned).collect() }

fn strip_git(v: &mut [String]) {
    if let Some(last) = v.last_mut() {
        if let Some(s) = last.strip_suffix(".git") {
            *last = s.to_owned();
        }
    }
}

fn with_rev(mut r: Remote, rev: Option<&str>) -> Result<Remote, String> {
    if let Some(rev) = rev {
        if !ref_ok(rev) {
            return Err(format!("`{rev}` is not a tag, branch or commit name"));
        }
        r.rev = Some(rev.to_owned());
    }
    if let Some(sub) = &r.sub {
        if !sub_ok(sub) {
            return Err(format!("folder {sub:?} must be a plain path inside the repo"));
        }
    }
    if r.path.is_empty() || r.path.iter().any(|p| p == "." || p == "..") {
        return Err(format!("{}: no repo path", r.url));
    }
    Ok(r)
}

/// `github.com/` already stripped: `owner/repo[.git][/tree|blob/<ref>[/<sub…>]][/<sub…>]`.
fn github(rest: &str, rev: Option<&str>) -> Result<Remote, String> {
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let (Some(owner), Some(repo)) = (parts.first(), parts.get(1)) else { return Err(format!("github.com/{rest}: want github.com/<owner>/<repo>")) };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !plain(owner) || !plain(repo) {
        return Err(format!("github.com/{rest}: not an owner/repo"));
    }
    let (tree_rev, sub) = match parts.get(2).copied() {
        Some("tree" | "blob") if parts.len() > 3 => (Some(parts[3]), parts[4..].join("/")),
        _ => (None, parts[2..].join("/")),
    };
    if tree_rev.is_some() && rev.is_some() {
        return Err("give the ref once: in the /tree/<ref>/ URL or as @ref".into());
    }
    let r = Remote {
        url: format!("https://github.com/{owner}/{repo}"),
        host: "github.com".into(),
        path: vec![owner.to_string(), repo.to_owned()],
        rev: None,
        sub: (!sub.is_empty()).then_some(sub),
    };
    with_rev(r, rev.or(tree_rev))
}

/// Parse `source`. `exists` says whether a local folder is there (a folder wins over every other reading).
pub fn parse(source: &str, exists: impl Fn(&Path) -> bool) -> Result<Spec, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("empty source".into());
    }
    if exists(Path::new(source)) {
        return Ok(Spec::Local(PathBuf::from(source)));
    }
    // git+https://…#<ref> (mmux apps install) → https://…@<ref>
    let s = source.strip_prefix("git+").unwrap_or(source);
    let (s, frag) = match s.rsplit_once('#') {
        Some((a, f)) if s.contains("://") => (a, Some(f)),
        _ => (s, None),
    };
    let (s, at) = split_at_ref(s);
    if frag.is_some() && at.is_some() {
        return Err("give the ref once: #ref or @ref".into());
    }
    let rev = frag.or(at);
    if let Some(rest) = s.strip_prefix("file://") {
        if !rest.starts_with('/') {
            return Err(format!("{source}: file:// URLs take an absolute path"));
        }
        let mut path = segs(rest);
        strip_git(&mut path);
        return Ok(Spec::Remote(with_rev(Remote { url: s.to_owned(), host: "local".into(), path, rev: None, sub: None }, rev)?));
    }
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            let rest_nouser = rest.split_once('@').filter(|(u, _)| !u.contains('/')).map_or(rest, |(_, r)| r);
            let host_port = rest_nouser.split('/').next().unwrap_or_default();
            let host = host_port.split(':').next().unwrap_or_default().to_ascii_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
            if host == "github.com" && scheme != "ssh://" {
                return github(&rest_nouser[host_port.len()..], rev).map(Spec::Remote);
            }
            if host.is_empty() || !plain(&host) {
                return Err(format!("{source}: no host"));
            }
            let mut path = segs(&rest_nouser[host_port.len()..]);
            strip_git(&mut path);
            return Ok(Spec::Remote(with_rev(Remote { url: s.to_owned(), host, path, rev: None, sub: None }, rev)?));
        }
    }
    if let Some(rest) = s.strip_prefix("github.com/").or_else(|| s.strip_prefix("www.github.com/")) {
        return github(rest, rev).map(Spec::Remote);
    }
    // scp-like ssh: git@host:owner/repo(.git)
    if let Some((userhost, path)) = s.split_once(':') {
        if !userhost.contains('/') && !path.starts_with("//") {
            let host = userhost.rsplit('@').next().unwrap_or(userhost).to_ascii_lowercase();
            if !plain(&host) {
                return Err(format!("{source}: no host"));
            }
            let mut p = segs(path);
            strip_git(&mut p);
            return Ok(Spec::Remote(with_rev(Remote { url: s.to_owned(), host, path: p, rev: None, sub: None }, rev)?));
        }
    }
    // owner/repo[/sub…]: GitHub shorthand
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() >= 2 && !s.starts_with('.') && !s.starts_with('/') && parts.iter().all(|p| plain(p)) {
        return github(s, rev).map(Spec::Remote);
    }
    if s.starts_with('.') || s.starts_with('/') || s.starts_with('~') {
        return Err(format!("{source}: no such folder"));
    }
    Err(format!("{source}: not a folder, owner/repo, GitHub link or git URL"))
}

/// Looks like something `mmux install` fetches (not a folder, not an `apps install` `git+…#<sha>` pin):
/// `mmux apps install owner/repo` goes to the front door.
pub fn is_remote_shorthand(source: &str) -> bool {
    if Path::new(source).exists() || source.starts_with("git+") || source.starts_with("file://") {
        return false;
    }
    matches!(parse(source, |_| false), Ok(Spec::Remote(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Remote {
        match parse(s, |_| false) {
            Ok(Spec::Remote(r)) => r,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn shorthand_urls_and_refs() {
        let a = r("acme/tools");
        assert_eq!((a.url.as_str(), a.host.as_str(), a.path.join("/"), a.rev.clone(), a.sub.clone()), ("https://github.com/acme/tools", "github.com", "acme/tools".into(), None, None));
        assert_eq!(a.display(), "acme/tools");
        let b = r("acme/tools/skins/dark@v1.2");
        assert_eq!((b.rev.as_deref(), b.sub.as_deref()), (Some("v1.2"), Some("skins/dark")));
        let c = r("acme/tools@main");
        assert_eq!((c.rev.as_deref(), c.sub), (Some("main"), None));
        let d = r("https://github.com/acme/tools/tree/v2.0.0/apps/gh-prs");
        assert_eq!((d.url.as_str(), d.rev.as_deref(), d.sub.as_deref()), ("https://github.com/acme/tools", Some("v2.0.0"), Some("apps/gh-prs")));
        let e = r("github.com/acme/tools.git");
        assert_eq!((e.url.as_str(), e.rev), ("https://github.com/acme/tools", None));
        let f = r("https://www.github.com/acme/tools/blob/main/skin");
        assert_eq!((f.rev.as_deref(), f.sub.as_deref()), (Some("main"), Some("skin")));
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let g = r(&format!("git+https://github.com/acme/tools.git#{sha}"));
        assert_eq!((g.url.as_str(), g.rev.as_deref()), ("https://github.com/acme/tools", Some(sha)));
        let h = r("git@github.com:acme/tools.git@v1");
        assert_eq!((h.url.as_str(), h.host.as_str(), h.path.join("/"), h.rev.as_deref()), ("git@github.com:acme/tools.git", "github.com", "acme/tools".into(), Some("v1")));
        let i = r("https://gitlab.example.com/grp/sub/proj.git@feature/x");
        assert_eq!((i.host.as_str(), i.path.join("/"), i.rev.as_deref(), i.display()), ("gitlab.example.com", "grp/sub/proj".into(), Some("feature/x"), "https://gitlab.example.com/grp/sub/proj.git".into()));
        let j = r("file:///tmp/fx/app.git@v1.0.0");
        assert_eq!((j.url.as_str(), j.host.as_str(), j.path.join("/"), j.rev.as_deref()), ("file:///tmp/fx/app.git", "local", "tmp/fx/app".into(), Some("v1.0.0")));
        let k = r("ssh://git@host.example:2222/team/repo.git#main");
        assert_eq!((k.host.as_str(), k.path.join("/"), k.rev.as_deref()), ("host.example", "team/repo".into(), Some("main")));
        let l = r("https://user@git.example.com/a/b");
        assert_eq!((l.host.as_str(), l.path.join("/")), ("git.example.com", "a/b".into()));
    }

    #[test]
    fn folders_win_and_bad_sources_fail() {
        assert_eq!(parse("acme/tools", |p| p == Path::new("acme/tools")).unwrap(), Spec::Local("acme/tools".into()));
        for bad in ["", "./missing", "/no/such", "acme/tools@-x", "acme/tools@a..b", "github.com/acme", "https://github.com/acme/tools/tree/v1/x@v2", "file://rel/x", "acme"] {
            assert!(parse(bad, |_| false).is_err(), "{bad:?} parsed");
        }
        assert!(is_remote_shorthand("acme/tools@v1"));
        assert!(!is_remote_shorthand("git+https://h/r#0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_remote_shorthand("file:///tmp/x"));
    }
}
