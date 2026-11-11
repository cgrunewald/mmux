//! mod-audit: `mmux herdr audit | approve | revoke`, the review step of `mmux herdr add`, and the capability
//! listing `mmux herdr check` prints. The scanner, hashes, store and gate live in `mmux_herdr::audit`.
//!
//! ```text
//! mmux herdr audit <owner/repo[/folder]|URL|folder|installed name> [--path P] [--json]
//!                                   list every exec / hc / fetch / file write, linked to its code;
//!                                   a remote repo is cloned to a temp folder and only read (never run)
//! mmux herdr audit --installed [--json]   every bundle in the home and its approval status
//! mmux herdr approve <name> [--yes]       approve a bundle as it is now (prints its audit first)
//! mmux herdr revoke <name>                take an approval back (its calls are blocked)
//! ```
//!
//! Exit codes (`audit`): 0 = no capability use found (or, with `--installed`, everything approved); 3 = capability
//! uses found (or, with `--installed`, some bundle needs review); 1 = error; 2 = usage.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use mmux_herdr::audit::bundle::{self, Contents, Origin};
use mmux_herdr::audit::state::{self, BundleRec, State, Status};
use mmux_herdr::audit::{kind_summary, Finding, Kind};
use mmux_herdr::Home;

use super::{
    clone, defaults, fetch_page, gallery_slug_source, gallery_source, installable,
    installable_children, parse_source, temp_dir, Fetch,
};

/// Exit code when capability uses were found / a bundle needs review.
pub const EXIT_FOUND: i32 = 3;

pub fn embedded() -> BTreeMap<String, String> {
    state::embedded_hashes(defaults::FILES)
}

/// Every `mmux herdr` command but `check` runs this first: grandfathers a home's pre-review contents once
/// (printing the one-time notice) and records unchanged seeded mods as first-party.
pub fn prepare(home: &Home) {
    let p = state::prepare(home.root(), &embedded());
    if let Some(e) = &p.error {
        eprintln!(
            "mmux herdr: mod review: cannot use {e}; only mmux's own mods may run commands until it is fixed"
        );
    }
    if let Some(n) = p.notice() {
        eprintln!("mmux herdr: {n}");
    }
}

fn load_state(home: &Home) -> Result<State> {
    Ok(state::load(home.root())
        .map_err(|e| anyhow!(e))?
        .unwrap_or_else(State::fresh))
}

// ---------------------------------------------------------------------------------------------- reports

/// One bundle's audit.
#[derive(Debug, Clone)]
pub struct Report {
    pub name: String,
    pub origin: Option<Origin>,
    /// Approval status for installed bundles (`approved`, `grandfathered`, `changed`, …); `not installed` for a
    /// review before install.
    pub status: String,
    pub contents: Contents,
    pub summary: String,
    pub findings: Vec<Finding>,
}

impl Report {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "origin": self.origin.as_ref().and_then(|o| serde_json::to_value(o).ok()),
            "status": self.status,
            "contents": serde_json::to_value(&self.contents).unwrap_or_default(),
            "summary": self.summary,
            "findings": serde_json::to_value(&self.findings).unwrap_or_default(),
        })
    }
}

/// Audits the bundle folder `root` (layouts/ mods/ themes/), linking each finding.
pub fn audit_folder(root: &Path, name: &str, origin: Option<Origin>, status: &str) -> Report {
    let contents = bundle::contents(root);
    let mut findings = bundle::audit_mods(root, &contents.mods);
    bundle::link_findings(&mut findings, root, origin.as_ref(), true);
    Report {
        name: name.to_string(),
        origin,
        status: status.to_string(),
        summary: kind_summary(&findings),
        contents,
        findings,
    }
}

/// A single mod folder that is not inside a `mods/` folder: scanned as `mods/<name>/…` under a temp view.
fn audit_mod_folder(dir: &Path) -> Result<Report> {
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{}: not a folder name", dir.display()))?
        .to_string();
    // a mod folder inside some `mods/`: its parent's parent is the root
    if let Some(root) = dir
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "mods"))
        .and_then(Path::parent)
    {
        let mut findings = bundle::audit_mods(root, std::slice::from_ref(&name));
        bundle::link_findings(&mut findings, root, None, false);
        return Ok(Report {
            name: name.clone(),
            origin: Some(Origin::Local {
                path: dir.display().to_string(),
            }),
            status: "not installed".into(),
            summary: kind_summary(&findings),
            contents: Contents {
                mods: vec![name],
                ..Contents::default()
            },
            findings,
        });
    }
    let tmp = temp_dir("audit")?;
    let link = tmp.0.join("mods");
    std::fs::create_dir_all(&link)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.canonicalize()?, link.join(&name))?;
    let mut findings = bundle::audit_mods(&tmp.0, std::slice::from_ref(&name));
    // links to the real files
    for f in &mut findings {
        let rel = f
            .file
            .strip_prefix(&format!("mods/{name}/"))
            .unwrap_or(&f.file)
            .to_string();
        f.link = Some(bundle::file_link(dir, &rel, f.line));
    }
    Ok(Report {
        name: name.clone(),
        origin: Some(Origin::Local {
            path: dir.display().to_string(),
        }),
        status: "not installed".into(),
        summary: kind_summary(&findings),
        contents: Contents {
            mods: vec![name],
            ..Contents::default()
        },
        findings,
    })
}

pub(crate) fn print_report(r: &Report, links: bool) {
    let origin = r
        .origin
        .as_ref()
        .map(|o| format!(" — {}", o.describe()))
        .unwrap_or_default();
    println!("{}{origin} — {}", r.name, r.status);
    let c = &r.contents;
    for (what, v) in [
        ("layouts", &c.layouts),
        ("mods", &c.mods),
        ("themes", &c.themes),
    ] {
        if !v.is_empty() {
            println!("  {what}: {}", v.join(", "));
        }
    }
    if r.findings.is_empty() {
        println!("  no exec, hc, fetch or file writes found");
    } else {
        let w = r
            .findings
            .iter()
            .map(|f| format!("{}:{}:{}", f.file, f.line, f.col).len())
            .max()
            .unwrap_or(0)
            .min(60);
        for f in &r.findings {
            let at = format!("{}:{}:{}", f.file, f.line, f.col);
            let note = f
                .note
                .as_deref()
                .map(|n| format!("  ({n})"))
                .unwrap_or_default();
            let what = if f.kind == Kind::Dynamic {
                format!("{}: {}", f.call, f.detail)
            } else {
                f.detail.clone()
            };
            println!("  {:<8} {at:<w$}  {what}{note}", f.kind.as_str());
            if links {
                if let Some(l) = &f.link {
                    println!("  {:<8} {l}", "");
                }
            }
        }
    }
    println!("  {}: {}", r.name, r.summary);
}

fn print_json(reports: &[Report], extra: serde_json::Value) -> Result<()> {
    let list: Vec<serde_json::Value> = reports.iter().map(Report::to_json).collect();
    let mut v = serde_json::json!({ "bundles": list });
    if let (Some(o), serde_json::Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

// ---------------------------------------------------------------------------------------------- audit

/// `mmux herdr audit`.
pub fn audit(
    home: &Home,
    targets: &[String],
    path: Option<&str>,
    installed: bool,
    json: bool,
    links: bool,
) -> Result<i32> {
    if installed || targets.is_empty() {
        return audit_installed(home, json);
    }
    let mut reports = Vec::new();
    for t in targets {
        reports.extend(audit_target(home, t, path)?);
    }
    if json {
        print_json(&reports, serde_json::json!({}))?;
    } else {
        for r in &reports {
            print_report(r, links);
        }
    }
    let found = reports.iter().any(|r| !r.findings.is_empty());
    Ok(if found { EXIT_FOUND } else { 0 })
}

fn audit_installed(home: &Home, json: bool) -> Result<i32> {
    let st = load_state(home)?;
    let rows = state::rows(home.root(), &st, &embedded());
    let review = rows.iter().any(|r| !r.ok());
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "installed": serde_json::to_value(&rows)?
            }))?
        );
    } else {
        let w = rows.iter().map(|r| r.name.len()).max().unwrap_or(4).max(4);
        println!("{:<w$}  {:<13}  CAPABILITIES / MODS", "NAME", "STATUS");
        for r in &rows {
            let extra = if r.changed.is_empty() {
                String::new()
            } else {
                format!("  changed: {}", r.changed.join(", "))
            };
            println!("{:<w$}  {:<13}  {}{extra}", r.name, r.status, r.summary);
            println!("{:<w$}  {:<13}  mods: {}", "", "", r.mods.join(", "));
            if let Some(o) = &r.origin {
                println!("{:<w$}  {:<13}  from {o}", "", "");
            }
        }
        if review {
            println!("review: mmux herdr audit <name>; then mmux herdr approve <name> (or revoke)");
        }
    }
    Ok(if review { EXIT_FOUND } else { 0 })
}

/// An installed bundle's report: the home's current files, linked to GitHub at the recorded commit while they
/// still match it, else to the files.
fn installed_report(home: &Home, name: &str, rec: &BundleRec, status: &str) -> Report {
    let mods: Vec<String> = rec.mods.keys().cloned().collect();
    let hashes = bundle::mod_hashes(home.root(), &mods);
    let pinned = rec.origin_hash.as_deref() == Some(bundle::bundle_hash(&hashes).as_str());
    let mut findings = bundle::audit_mods(home.root(), &mods);
    bundle::link_findings(&mut findings, home.root(), rec.origin.as_ref(), pinned);
    Report {
        name: name.to_string(),
        origin: rec.origin.clone(),
        status: status.to_string(),
        summary: kind_summary(&findings),
        contents: Contents {
            layouts: rec.layouts.clone(),
            mods,
            themes: rec.themes.clone(),
        },
        findings,
    }
}

/// What `name` is in the home: a bundle, the bundle owning a mod, or an unowned mod.
enum Installed {
    Bundle(String, Box<BundleRec>),
    Unowned(String),
}

fn find_installed(home: &Home, st: &State, name: &str) -> Option<Installed> {
    if let Some(b) = st.bundles.get(name) {
        return Some(Installed::Bundle(name.to_string(), Box::new(b.clone())));
    }
    if let Some((b, rec)) = st.owner(name) {
        return Some(Installed::Bundle(b.clone(), Box::new(rec.clone())));
    }
    if home.mod_dir(name).is_dir() {
        return Some(Installed::Unowned(name.to_string()));
    }
    // a layout: the bundle that installed it
    st.bundles
        .iter()
        .find(|(_, b)| b.layouts.iter().any(|l| l == name))
        .map(|(n, b)| Installed::Bundle(n.clone(), Box::new(b.clone())))
}

fn status_of(home: &Home, rec: &BundleRec) -> String {
    let mods: Vec<String> = rec.mods.keys().cloned().collect();
    let now = bundle::mod_hashes(home.root(), &mods);
    if now != rec.mods && matches!(rec.status, Status::Approved | Status::Grandfathered) {
        "changed since approval".into()
    } else {
        rec.status.as_str().into()
    }
}

fn audit_target(home: &Home, t: &str, path: Option<&str>) -> Result<Vec<Report>> {
    let p = Path::new(t);
    if p.is_dir() && path.is_none() {
        return audit_local(p);
    }
    if path.is_none() && !t.contains('/') && !t.contains(':') {
        let st = load_state(home)?;
        match find_installed(home, &st, t) {
            Some(Installed::Bundle(n, rec)) => {
                let s = status_of(home, &rec);
                return Ok(vec![installed_report(home, &n, &rec, &s)]);
            }
            Some(Installed::Unowned(m)) => {
                let st = load_state(home)?;
                let h = bundle::mod_hash(home.root(), &m).unwrap_or_default();
                let status = if st.is_first_party(&embedded(), &m, &h) {
                    "first-party (seeded by mmux, unchanged)"
                } else {
                    "unapproved (not installed with mmux herdr add)"
                };
                let mut findings = bundle::audit_mods(home.root(), std::slice::from_ref(&m));
                bundle::link_findings(&mut findings, home.root(), None, false);
                return Ok(vec![Report {
                    name: m.clone(),
                    origin: None,
                    status: status.into(),
                    summary: kind_summary(&findings),
                    contents: Contents {
                        mods: vec![m],
                        ..Contents::default()
                    },
                    findings,
                }]);
            }
            None => bail!(
                "{t}: no bundle, mod or layout of that name in {}",
                home.root().display()
            ),
        }
    }
    audit_remote(t, path)
}

fn audit_local(dir: &Path) -> Result<Vec<Report>> {
    let fallback = dir
        .canonicalize()
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "bundle".into());
    let origin = |d: &Path| Origin::Local {
        path: d
            .canonicalize()
            .unwrap_or_else(|_| d.to_path_buf())
            .display()
            .to_string(),
    };
    if installable(dir) {
        let name = bundle::bundle_name(&bundle::contents(dir), &fallback);
        return Ok(vec![audit_folder(
            dir,
            &name,
            Some(origin(dir)),
            "not installed",
        )]);
    }
    let kids = installable_children(dir);
    if !kids.is_empty() {
        return Ok(kids
            .iter()
            .map(|k| {
                let d = dir.join(k);
                let name = bundle::bundle_name(&bundle::contents(&d), k);
                audit_folder(&d, &name, Some(origin(&d)), "not installed")
            })
            .collect());
    }
    Ok(vec![audit_mod_folder(dir)?])
}

/// `git rev-parse HEAD` of a clone.
pub(super) fn head_commit(dir: &Path) -> Option<String> {
    let out = super::git_cmd(&["rev-parse", "HEAD"], Some(dir)).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| s.len() >= 7)
}

/// A remote source: cloned into a temp folder (deleted after), read, never run.
fn audit_remote(t: &str, path: Option<&str>) -> Result<Vec<Report>> {
    let mut src = parse_source(t, |_| false);
    if let Fetch::Gallery { page, owner, slug } = src.fetch.clone() {
        src = fetch_page(&page)
            .ok()
            .and_then(|h| gallery_source(&h, &owner))
            .unwrap_or_else(|| gallery_slug_source(&owner, &slug));
    }
    if let Some(p) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        src.sub = Some(match src.sub.take() {
            Some(s) => format!("{s}/{p}"),
            None => p.to_string(),
        });
    }
    let Fetch::Git { url, rev } = &src.fetch else {
        bail!("{t}: not a folder, an installed name or a git source");
    };
    if let Some(sub) = &src.sub {
        if Path::new(sub)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            bail!("folder {sub:?} must be a plain path inside the source");
        }
    }
    let tmp = temp_dir("audit")?;
    let dest = tmp.0.join("repo");
    clone(url, rev.as_deref(), &dest)?;
    let commit = head_commit(&dest);
    let root = match &src.sub {
        Some(s) => dest.join(s),
        None => dest.clone(),
    };
    if !root.is_dir() {
        bail!("{url}: no folder {:?}", src.sub.as_deref().unwrap_or(""));
    }
    let repo_name = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit('/')
        .next()
        .unwrap_or("bundle")
        .to_string();
    let origin_for = |d: &Path| Origin::Git {
        url: url.clone(),
        commit: commit.clone(),
        sub: d
            .strip_prefix(&dest)
            .ok()
            .map(|r| r.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty()),
    };
    let targets: Vec<(PathBuf, String)> = if installable(&root) {
        let fallback = src
            .sub
            .as_deref()
            .and_then(|s| s.rsplit('/').next())
            .unwrap_or(&repo_name)
            .to_string();
        vec![(root.clone(), fallback)]
    } else {
        installable_children(&root)
            .into_iter()
            .map(|k| (root.join(&k), k))
            .collect()
    };
    if targets.is_empty() {
        bail!("{url}: nothing installable (no layouts/, mods/ or themes/)");
    }
    Ok(targets
        .iter()
        .map(|(d, fallback)| {
            let name = bundle::bundle_name(&bundle::contents(d), fallback);
            audit_folder(d, &name, Some(origin_for(d)), "not installed")
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------- approve

/// Asks on the terminal; `false` (refuse) when stdin is not a terminal.
pub fn confirm(question: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `mmux herdr approve <name> [--yes]`.
pub fn approve(home: &Home, name: &str, yes: bool) -> Result<i32> {
    let mut st = load_state(home)?;
    let (bname, rec) = match find_installed(home, &st, name) {
        Some(Installed::Bundle(n, r)) => (n, Some(*r)),
        Some(Installed::Unowned(m)) => (m, None),
        None => bail!(
            "{name}: no bundle, mod or layout of that name in {}",
            home.root().display()
        ),
    };
    let mods: Vec<String> = match &rec {
        Some(r) => r
            .mods
            .keys()
            .filter(|m| home.mod_dir(m).is_dir())
            .cloned()
            .collect(),
        None => vec![bname.clone()],
    };
    let base = rec.clone().unwrap_or(BundleRec {
        status: Status::Pending,
        origin: None,
        mods: BTreeMap::new(),
        layouts: Vec::new(),
        themes: Vec::new(),
        kinds: Vec::new(),
        hash: String::new(),
        origin_hash: None,
        summary: String::new(),
        at: 0,
    });
    let status = rec
        .as_ref()
        .map(|r| status_of(home, r))
        .unwrap_or_else(|| "unapproved".into());
    let mut report = installed_report(home, &bname, &base, &status);
    report.contents.mods = mods.clone();
    if rec.is_none() {
        report.findings = bundle::audit_mods(home.root(), &mods);
        bundle::link_findings(&mut report.findings, home.root(), None, false);
        report.summary = kind_summary(&report.findings);
    }
    print_report(&report, true);
    if let Some(w) = scope_warning(&bname, &report.findings) {
        println!("{w}");
    }
    if !yes
        && !confirm(&format!(
            "Approve {bname} as it is now ({}): its code may then run these with your environment?",
            report.summary
        ))
    {
        eprintln!(
            "not approved{}: review the list above, then run mmux herdr approve {bname} --yes",
            if std::io::stdin().is_terminal() {
                ""
            } else {
                " (no terminal to ask on)"
            }
        );
        return Ok(EXIT_FOUND);
    }
    let hashes = bundle::mod_hashes(home.root(), &mods);
    st.take_over(&bname, &mods);
    let contents = Contents {
        layouts: base.layouts.clone(),
        mods,
        themes: base.themes.clone(),
    };
    let rec = state::approved_rec(
        base.origin.clone(),
        hashes,
        &contents,
        &report.findings,
        base.origin_hash.clone(),
    );
    st.bundles.insert(bname.clone(), rec);
    state::save(home.root(), &st).map_err(|e| anyhow!(e))?;
    println!("approved {bname} ({})", report.summary);
    Ok(0)
}

/// `mmux herdr revoke <name>`.
pub fn revoke(home: &Home, name: &str) -> Result<i32> {
    let mut st = load_state(home)?;
    let bname = match find_installed(home, &st, name) {
        Some(Installed::Bundle(n, _)) => n,
        Some(Installed::Unowned(m)) => {
            println!("{m} is not approved (nothing to revoke)");
            return Ok(0);
        }
        None => bail!(
            "{name}: no bundle, mod or layout of that name in {}",
            home.root().display()
        ),
    };
    if let Some(b) = st.bundles.get_mut(&bname) {
        b.status = Status::Revoked;
    }
    state::save(home.root(), &st).map_err(|e| anyhow!(e))?;
    println!("revoked {bname}: its exec, hc, fetch and file writes are blocked until mmux herdr approve {bname}");
    Ok(0)
}

// ---------------------------------------------------------------------------------------------- add

/// What `add` will install for one target, reviewed before anything is copied.
pub struct Plan {
    pub name: String,
    pub origin: Option<Origin>,
    pub contents: Contents,
    pub findings: Vec<Finding>,
    /// Mod hashes of the source folder.
    pub hashes: BTreeMap<String, String>,
}

/// Where `add` took a target folder from.
pub fn origin_for(fetch: &Fetch, clone_root: Option<&Path>, dir: &Path) -> Option<Origin> {
    match fetch {
        Fetch::Local(_) => Some(Origin::Local {
            path: dir
                .canonicalize()
                .unwrap_or_else(|_| dir.to_path_buf())
                .display()
                .to_string(),
        }),
        Fetch::Git { url, .. } => {
            let root = clone_root?;
            Some(Origin::Git {
                url: url.clone(),
                commit: head_commit(root),
                sub: dir
                    .strip_prefix(root)
                    .ok()
                    .map(|r| r.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty()),
            })
        }
        Fetch::Gallery { .. } => None,
    }
}

/// Audits every target and asks for approval of their capabilities (all at once). `Ok(Err(code))`: refused,
/// nothing is installed.
/// What an approval of `findings` allows, said loudly when a `dynamic` finding makes it every kind.
pub fn scope_warning(name: &str, findings: &[Finding]) -> Option<String> {
    if !findings.iter().any(|f| f.kind == Kind::Dynamic) {
        return None;
    }
    let (b, r) = if std::io::stdout().is_terminal() {
        ("\x1b[1m", "\x1b[0m")
    } else {
        ("", "")
    };
    Some(format!(
        "{b}!! {name} has `dynamic` calls the audit cannot see through: approving it allows ALL kinds \
         (exec, hc, fetch, file writes), not only the ones listed. Read the dynamic rows' links first. !!{r}"
    ))
}

/// `verb`: the command to repeat with `--approve` (`mmux herdr add <source>`, `mmux herdr import`).
pub fn review_before_add(
    targets: &[(PathBuf, String)],
    origins: Vec<Option<Origin>>,
    approve: bool,
    verb: &str,
) -> Result<std::result::Result<Vec<Plan>, i32>> {
    let mut plans = Vec::new();
    for ((dir, label), origin) in targets.iter().zip(origins) {
        let fallback = label.rsplit([' ', '/']).next().unwrap_or(label).to_string();
        let contents = bundle::contents(dir);
        let name = bundle::bundle_name(&contents, &fallback);
        let r = audit_folder(dir, &name, origin.clone(), "not installed yet");
        plans.push(Plan {
            name,
            origin,
            hashes: bundle::mod_hashes(dir, &contents.mods),
            contents,
            findings: r.findings.clone(),
        });
        if !r.findings.is_empty() {
            print_report(&r, true);
        }
    }
    let with: Vec<&Plan> = plans.iter().filter(|p| !p.findings.is_empty()).collect();
    for p in &with {
        if let Some(w) = scope_warning(&p.name, &p.findings) {
            println!("{w}");
        }
    }
    if with.is_empty() || approve {
        return Ok(Ok(plans));
    }
    let list: Vec<String> = with
        .iter()
        .map(|p| format!("{} ({})", p.name, kind_summary(&p.findings)))
        .collect();
    if confirm(&format!(
        "Approve and install {}? Their code runs these with your environment.",
        list.join(", ")
    )) {
        return Ok(Ok(plans));
    }
    eprintln!(
        "not installed{}: review the calls above, then run {verb} --approve",
        if std::io::stdin().is_terminal() {
            ""
        } else {
            " (no terminal to ask on; never approved without one)"
        }
    );
    Ok(Err(EXIT_FOUND))
}

/// Leaves out of `plan` the mods that are mmux's own seeded mods in the home (an import of a herdr-app home
/// that carries mods of the same name keeps ours): those stay first-party, not part of the imported bundle.
pub fn drop_first_party(home: &Home, plan: &mut Plan) {
    let st = state::load(home.root()).ok().flatten().unwrap_or_default();
    let emb = embedded();
    let ours: Vec<String> = plan
        .contents
        .mods
        .iter()
        .filter(|m| {
            bundle::mod_hash(home.root(), m).is_some_and(|h| st.is_first_party(&emb, m, &h))
        })
        .cloned()
        .collect();
    plan.contents.mods.retain(|m| !ours.contains(m));
    for m in &ours {
        plan.hashes.remove(m);
        let pre = format!("mods/{m}/");
        plan.findings.retain(|f| !f.file.starts_with(&pre));
    }
}

/// After a target was copied in: approve it at the hash of what is now in the home (when that equals what was
/// reviewed; else it stays pending and must be approved after a look).
pub fn record_after_add(home: &Home, plan: &Plan) -> Result<()> {
    let mut st = load_state(home)?;
    let now = bundle::mod_hashes(home.root(), &plan.contents.mods);
    st.take_over(&plan.name, &plan.contents.mods);
    let src_hash = bundle::bundle_hash(&plan.hashes);
    let mut rec = state::approved_rec(
        plan.origin.clone(),
        now.clone(),
        &plan.contents,
        &plan.findings,
        Some(src_hash),
    );
    if now != plan.hashes {
        rec.status = Status::Pending;
        let differ: Vec<&String> = plan
            .hashes
            .iter()
            .filter(|(m, h)| now.get(*m) != Some(*h))
            .map(|(m, _)| m)
            .collect();
        eprintln!(
            "{}: the installed mods differ from what was reviewed ({}: files kept from before?); not approved. \
             Review with mmux herdr audit {0}, then mmux herdr approve {0}",
            plan.name,
            differ
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    } else if !plan.findings.is_empty() {
        println!("approved {} ({})", plan.name, rec.summary);
    }
    st.bundles.insert(plan.name.clone(), rec);
    state::save(home.root(), &st)
        .map_err(|e| anyhow!(e))
        .context("recording the approval")
}

// ---------------------------------------------------------------------------------------------- check

/// `mmux herdr check`'s capability listing (info only: never changes the exit code). `mods`: mods of the home
/// being checked; `outside`: mod folders outside the home.
pub fn check_info(home: &Home, mods: &[String], outside: &[PathBuf]) {
    let st = state::load(home.root()).ok().flatten().unwrap_or_default();
    let emb = embedded();
    let mut lines = Vec::new();
    let mut first_party = 0usize;
    for m in mods {
        let h = bundle::mod_hash(home.root(), m).unwrap_or_default();
        let fs = bundle::audit_mods(home.root(), std::slice::from_ref(m));
        if fs.is_empty() {
            continue;
        }
        if st.is_first_party(&emb, m, &h) {
            first_party += fs.len();
            continue;
        }
        let status = match st.owner(m) {
            Some((b, rec)) if rec.mods.get(m) == Some(&h) => {
                format!("{b}: {}", rec.status.as_str())
            }
            Some((b, _)) => format!("{b}: changed since approval"),
            None => "not approved".into(),
        };
        for f in fs {
            lines.push(format!(
                "{}:{}:{}: info: {} {} [{status}]",
                f.file, f.line, f.col, f.kind, f.detail
            ));
        }
    }
    for d in outside {
        if let Ok(r) = audit_mod_folder(d) {
            for f in r.findings {
                lines.push(format!(
                    "{}:{}:{}: info: {} {} [not installed]",
                    d.join(
                        f.file
                            .rsplit_once(&format!("mods/{}/", r.name))
                            .map(|x| x.1)
                            .unwrap_or(&f.file)
                    )
                    .display(),
                    f.line,
                    f.col,
                    f.kind,
                    f.detail
                ));
            }
        }
    }
    if lines.is_empty() && first_party == 0 {
        return;
    }
    println!("capabilities (info: what the code can run; mmux herdr audit <name> links each to its code):");
    for l in &lines {
        println!("  {l}");
    }
    if first_party > 0 {
        println!("  + {first_party} in mmux's own seeded mods (first-party, not listed)");
    }
}
