//! `mmux publish [<dir>] [--version X.Y.Z] [--dry-run]`.
//!
//! ```text
//!  packages (mmux.toml at the repo root, else the folder) ─► each parses: app.toml / plugin.toml (manifest
//!  load + validate) · skin (herdr check of the bundle) ─► the install audit (grants per role / skin
//!  capability calls) ─► git: a clean tree, pushed to its upstream, tag vX.Y.Z not taken (here or there)
//!  ─► --dry-run: stop, say what would happen
//!  ─► --version differs from the manifests: write it, commit "release vX.Y.Z", push
//!  ─► tag -a vX.Y.Z ─► push the tag ─► gh release create (no gh: how to make the release)
//! ```

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context as _, Result};

use super::{
    detect::{self, Kind, Package, Pick},
    git::{self, git},
    Opts, ERROR, OK,
};

/// `gh` (`$MMUX_GH` overrides; tests point it nowhere) if it runs.
pub fn gh() -> Option<PathBuf> {
    let p = std::env::var_os("MMUX_GH").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("gh"));
    std::process::Command::new(&p).arg("--version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().ok().filter(|s| s.success()).map(|_| p)
}

fn manifest_file(dir: &Path, kind: Kind) -> Option<PathBuf> {
    match kind {
        Kind::App => Some(dir.join(mmux_fleet::manifest::APP_TOML)),
        Kind::Plugin => Some(dir.join(mmux_fleet::manifest::PLUGIN_TOML)),
        Kind::Skin => None,
    }
}

/// A semver `X.Y.Z` (optional `-pre`), no leading `v`.
fn version_ok(v: &str) -> bool { !v.starts_with('v') && git::semver(&format!("v{v}")).is_some() && v.split(['-', '+']).next().is_some_and(|c| c.split('.').count() == 3) }

/// Validate + audit one package; `Some(version)` for apps and plugins.
fn check_package(root: &Path, pk: &Package) -> Result<Option<String>, String> {
    let dir = root.join(&pk.path);
    let shown = if pk.path.is_empty() { ".".to_owned() } else { pk.path.clone() };
    match pk.kind {
        Kind::App | Kind::Plugin => {
            let m = mmux_fleet::manifest::load_any(&dir).map_err(|ds| format!("{shown}: {}", ds.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")))?;
            println!("{} {shown}: {} {}", pk.kind.as_str(), m.name, m.version);
            for (role, r) in &m.roles {
                let grants = if r.grants.is_empty() { "none".to_owned() } else { r.grants.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ") };
                println!("  role {role}: grants {grants}");
            }
            if !m.secrets.is_empty() {
                println!("  secrets: {}", m.secrets.iter().map(|s| s.name.clone()).collect::<Vec<_>>().join(", "));
            }
            Ok(Some(m.version))
        }
        Kind::Skin => {
            if crate::herdr::check_bundle(&dir) != 0 {
                return Err(format!("{shown}: the skin does not load (mmux herdr check above)"));
            }
            for (d, name, findings) in crate::herdr::skin_findings(&dir) {
                if findings.is_empty() {
                    println!("skin {name}: no exec / hc / fetch / file writes");
                } else {
                    println!("skin {name}: {} (installers are asked to approve these)", mmux_herdr::audit::kind_summary(&findings));
                    crate::herdr::print_skin_audit(&d, &name);
                }
            }
            Ok(None)
        }
    }
}

/// Write `version = "<v>"` into a manifest, keeping its formatting.
fn set_version(file: &Path, v: &str) -> Result<()> {
    let text = std::fs::read_to_string(file)?;
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("{}", file.display()))?;
    doc["version"] = toml_edit::value(v);
    std::fs::write(file, doc.to_string())?;
    Ok(())
}

pub fn run(dir: &str, o: &Opts) -> Result<i32> {
    let dir = Path::new(dir).canonicalize().map_err(|e| anyhow!("{dir}: {e}"))?;
    let top = PathBuf::from(git(Some(&dir), &["rev-parse", "--show-toplevel"]).map_err(|_| anyhow!("{}: not in a git repo (publish tags a commit)", dir.display()))?);
    let top = top.canonicalize().unwrap_or(top);
    if let Some(v) = &o.version {
        if !version_ok(v) {
            eprintln!("mmux publish: --version {v}: want X.Y.Z (no leading v)");
            return Ok(super::USAGE);
        }
    }
    // the packages: the repo's index when publishing the repo root, else this folder
    let (root, pkgs) = if dir == top && top.join(detect::INDEX).is_file() {
        match detect::pick(&top, None, true)? {
            Pick::These(p) | Pick::Choose(p) => (top.clone(), p),
        }
    } else {
        match detect::detect(&dir) {
            Some(kind) => (dir.clone(), vec![Package { path: String::new(), kind }]),
            None => {
                eprintln!("mmux publish: {}: nothing to publish (no app.toml, plugin.toml, herdr layouts/ mods/ themes/ or {})", dir.display(), detect::INDEX);
                return Ok(ERROR);
            }
        }
    };
    let mut errors = Vec::new();
    let mut versions = Vec::new();
    for pk in &pkgs {
        match check_package(&root, pk) {
            Ok(Some(v)) => versions.push((pk.clone(), v)),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("mmux publish: invalid: {e}");
        }
        return Ok(ERROR);
    }
    // the version
    let version = match &o.version {
        Some(v) => v.clone(),
        None => {
            let mut vs: Vec<&String> = versions.iter().map(|(_, v)| v).collect();
            vs.dedup();
            match vs.as_slice() {
                [] => {
                    eprintln!("mmux publish: skins carry no version: pass --version X.Y.Z");
                    return Ok(super::USAGE);
                }
                [v] if version_ok(v) => (*v).clone(),
                [v] => {
                    eprintln!("mmux publish: manifest version {v:?} is not X.Y.Z: pass --version X.Y.Z");
                    return Ok(ERROR);
                }
                _ => {
                    eprintln!("mmux publish: the manifests differ in version ({}): pass --version X.Y.Z to set them all", versions.iter().map(|(p, v)| format!("{} {v}", if p.path.is_empty() { "." } else { &p.path })).collect::<Vec<_>>().join(", "));
                    return Ok(ERROR);
                }
            }
        }
    };
    let tag = format!("v{version}");
    let bump: Vec<PathBuf> = versions.iter().filter(|(_, v)| *v != version).filter_map(|(p, _)| manifest_file(&root.join(&p.path), p.kind)).collect();
    // git state
    let mut problems = Vec::new();
    let dirty = git(Some(&top), &["status", "--porcelain"])?;
    if !dirty.is_empty() {
        problems.push(format!("uncommitted changes (commit or stash them first):\n{}", dirty.lines().take(10).map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")));
    }
    let upstream = git::run(Some(&top), &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])?;
    let upstream = upstream.0.then(|| upstream.1.trim().to_owned()).filter(|u| !u.is_empty());
    let remote = match &upstream {
        None => {
            problems.push("the branch has no upstream: push it first (git push -u origin <branch>)".into());
            "origin".to_owned()
        }
        Some(u) => {
            let ahead = git(Some(&top), &["rev-list", "--count", &format!("{u}..HEAD")])?;
            if ahead != "0" {
                problems.push(format!("{ahead} commit(s) not pushed to {u}: git push"));
            }
            u.split('/').next().unwrap_or("origin").to_owned()
        }
    };
    if git::commit_of(&top, &format!("refs/tags/{tag}")).is_some() {
        problems.push(format!("tag {tag} exists already: pick another --version"));
    } else if upstream.is_some() {
        match git::run(Some(&top), &["ls-remote", "--tags", &remote, &format!("refs/tags/{tag}")]) {
            Ok((true, out, _)) if !out.trim().is_empty() => problems.push(format!("tag {tag} exists on {remote} already: pick another --version")),
            Ok((true, ..)) => {}
            _ => eprintln!("mmux publish: could not ask {remote} for its tags; checked the local ones only"),
        }
    }
    if !problems.is_empty() {
        for p in &problems {
            eprintln!("mmux publish: {p}");
        }
        return Ok(ERROR);
    }
    let head = git(Some(&top), &["rev-parse", "HEAD"])?;
    let url = git(Some(&top), &["remote", "get-url", &remote]).unwrap_or_default();
    let on_github = url.contains("github.com");
    let kinds: std::collections::BTreeSet<&str> = pkgs.iter().map(|p| p.kind.as_str()).collect();
    if o.dry_run {
        println!("dry run: all checks passed");
        for f in &bump {
            println!("  would set version = \"{version}\" in {} and commit + push \"release {tag}\"", f.strip_prefix(&top).unwrap_or(f).display());
        }
        println!("  would tag {tag} at {} and push it to {remote}", if bump.is_empty() { git::short(&head).to_owned() } else { "the release commit".into() });
        println!("  would create the GitHub release {tag}{}", if on_github && gh().is_some() { " (gh release create)" } else { " (no gh / not GitHub: would say how)" });
        return Ok(OK);
    }
    if !bump.is_empty() {
        for f in &bump {
            set_version(f, &version)?;
            git(Some(&top), &["add", "--", &f.display().to_string()])?;
        }
        git(Some(&top), &["commit", "--quiet", "-m", &format!("release {tag}")])?;
        git(Some(&top), &["push", "--quiet", &remote, "HEAD"]).context("pushing the release commit")?;
        println!("set version {version} ({} file(s)), committed and pushed", bump.len());
    }
    git(Some(&top), &["tag", "-a", &tag, "-m", &tag])?;
    if let Err(e) = git(Some(&top), &["push", "--quiet", &remote, &format!("refs/tags/{tag}")]) {
        let _ = git(Some(&top), &["tag", "-d", &tag]);
        return Err(e.context(format!("pushing tag {tag} (deleted it here again)")));
    }
    println!("tagged {tag} and pushed it to {remote}");
    let gh = if on_github { gh() } else { None };
    match gh {
        Some(gh) => {
            let st = std::process::Command::new(&gh).current_dir(&top).args(["release", "create", &tag, "--title", &tag, "--generate-notes", "--verify-tag"]).status();
            if !st.is_ok_and(|s| s.success()) {
                eprintln!("mmux publish: gh release create {tag} failed; the tag is pushed: retry it, or make the release on GitHub");
                return Ok(ERROR);
            }
        }
        None => println!("make the release: gh release create {tag} --generate-notes (or on GitHub: Releases → Draft a new release → {tag})"),
    }
    if on_github {
        let topics: Vec<String> = kinds.iter().map(|k| format!("--add-topic mmux-{k}")).collect();
        println!("make it findable (mmux search): gh repo edit {}", topics.join(" "));
    }
    let name = url.trim_end_matches(".git").rsplit(['/', ':']).take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("/");
    println!("install: mmux install {}@{tag}", if on_github { name } else { url });
    Ok(OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(version_ok("1.2.3") && version_ok("0.1.0-rc.1"));
        assert!(!version_ok("v1.2.3") && !version_ok("1.2") && !version_ok("x") && !version_ok("1.2.3.4"));
    }

    #[test]
    fn bumps_keep_formatting() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("app.toml");
        std::fs::write(&f, "# my app\nname = \"x\"\nversion = \"0.1.0\" # bump me\n[roles.a]\n").unwrap();
        set_version(&f, "0.2.0").unwrap();
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.starts_with("# my app\nname = \"x\"\nversion = \"0.2.0\""), "{t}");
        assert!(t.contains("[roles.a]"), "{t}");
    }
}
