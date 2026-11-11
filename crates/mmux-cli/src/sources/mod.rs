//! `mmux install | sources | update | publish | search`: apps, plugins and skins from GitHub (or any git
//! repo, or a folder) with one command.
//!
//! ```text
//!  install <source> ─► spec::parse ─► remote? store::checkout_dir ─► git::sync (fetch) ─► git::resolve(@ref)
//!                     ─► git::checkout <sha> (detached, kept) ─► detect::pick (mmux.toml | app.toml | plugin.toml | skin)
//!                     ─► app/plugin: `mmux apps install <checkout>/<path> --label owner/repo@<sha>` (consent plan)
//!                        skin:       herdr add_root (audit ─► approve ─► copy into the herdr home)
//!                     ─► store::record (sources.json)
//!  sources          ─► fetch each checkout quietly ─► compare the ref's tip / newest tag with the installed sha
//!  update [<name>|--all] ─► fetch ─► resolve ─► old → new + diff stat ─► checkout new ─► the same pipeline again
//!                     (apps: the consent plan prompts only for new permissions; skins: no prompt when every
//!                      capability was already approved for the old commit) ─► declined: checkout old, exit 7 / 3
//!  publish [<dir>]  ─► publish.rs        search <words> ─► search.rs
//! ```

pub mod detect;
pub mod git;
mod publish;
mod search;
pub mod spec;
pub mod store;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Result};
use detect::{Kind, Package, Pick};
use git::Resolved;
use serde_json::json;
use spec::{Remote, Spec};
use store::Entry;

pub const OK: i32 = 0;
pub const ERROR: i32 = 1;
pub const USAGE: i32 = 2;

pub const USAGE_TEXT: &str = "usage:
  mmux install <source> [--yes] [--all] [--path <sub>] [--set k=v]… [--force] [--headless] [--json]
      <source>: owner/repo[/path][@ref] · https://github.com/owner/repo[/tree/<ref>/<path>] · a git URL[@ref] · a folder
      @ref: a tag (@v1.2.0 pins it), a branch (@main follows it) or a commit; none: the newest v* tag, else the default branch
  mmux sources [--json] [--offline]          what was installed from where, and which have updates
  mmux update [<name>|--all] [--yes] [--headless]   fetch, show old → new, re-run the consent / audit, install
  mmux publish [<dir>] [--version X.Y.Z] [--dry-run]   validate, audit, tag vX.Y.Z, push it, GitHub release (gh)
  mmux search <words>… [--kind app|skin|plugin] [--limit N] [--json]   GitHub repos with the mmux-<kind> topic
checkouts + sources.json: $MMUX_SOURCES_DIR, else $XDG_DATA_HOME/mmux/sources (~/.local/share/mmux/sources)
exit: 0 ok · 1 error · 2 usage / several packages (pick one) · 3 skin capabilities not approved · 7 app consent declined";

/// Flags of the five verbs.
#[derive(Debug, Default, Clone)]
pub struct Opts {
    pub pos: Vec<String>,
    pub yes: bool,
    pub all: bool,
    pub path: Option<String>,
    pub sets: Vec<String>,
    pub force: bool,
    pub headless: bool,
    pub json: bool,
    pub version: Option<String>,
    pub dry_run: bool,
    pub kind: Option<Kind>,
    pub offline: bool,
    pub limit: Option<u32>,
    pub help: bool,
}

pub fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    let mut flags = true;
    while let Some(s) = it.next() {
        if !flags || !s.starts_with('-') || s == "-" {
            o.pos.push(s.clone());
            continue;
        }
        let (flag, inline) = match s.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (s.as_str(), None),
        };
        let mut val = || inline.clone().or_else(|| it.next().cloned()).ok_or_else(|| format!("{flag} needs a value"));
        match flag {
            "--" => flags = false,
            "-y" | "--yes" | "--approve" => o.yes = true,
            "--all" => o.all = true,
            "--path" => o.path = Some(val()?),
            "--set" => {
                let v = val()?;
                mmux_fleetctl::stage::parse_set(&v)?;
                o.sets.push(v);
            }
            "--force" => o.force = true,
            "--headless" => o.headless = true,
            "--json" => o.json = true,
            "--version" => o.version = Some(val()?),
            "--dry-run" | "-n" => o.dry_run = true,
            "--kind" => {
                let v = val()?;
                o.kind = Some(Kind::parse(&v).ok_or_else(|| format!("--kind {v}: app, skin or plugin"))?);
            }
            "--offline" => o.offline = true,
            "--limit" => o.limit = Some(val()?.parse().map_err(|_| "--limit wants a number".to_owned())?),
            "-h" | "--help" => o.help = true,
            f => return Err(format!("unknown flag {f}")),
        }
    }
    Ok(o)
}

/// `mmux <verb> …` (`args[0]` = the verb).
pub fn run(args: &[String]) -> i32 {
    let verb = args.first().map(String::as_str).unwrap_or_default();
    let o = match parse_opts(&args[1..]) {
        Ok(o) => o,
        Err(m) => return usage(verb, &m),
    };
    if o.help {
        println!("{USAGE_TEXT}");
        return OK;
    }
    let r = match verb {
        "install" if o.pos.len() != 1 => return usage(verb, "mmux install <source>"),
        "install" => install(&o.pos[0], &o),
        "sources" if !o.pos.is_empty() => return usage(verb, "mmux sources [--json] [--offline]"),
        "sources" => list(&o),
        "update" if o.pos.len() > 1 || (o.all && !o.pos.is_empty()) => return usage(verb, "mmux update [<name>|--all]"),
        "update" => update(&o),
        "publish" if o.pos.len() > 1 => return usage(verb, "mmux publish [<dir>] [--version X.Y.Z] [--dry-run]"),
        "publish" => publish::run(o.pos.first().map(String::as_str).unwrap_or("."), &o),
        "search" if o.pos.is_empty() => return usage(verb, "mmux search <words>… [--kind app|skin|plugin]"),
        "search" => search::run(&o),
        _ => return usage(verb, "unknown verb"),
    };
    match r {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mmux {verb}: {e:#}");
            ERROR
        }
    }
}

fn usage(verb: &str, msg: &str) -> i32 {
    eprintln!("mmux {verb}: {msg}");
    eprintln!("{USAGE_TEXT}");
    USAGE
}

// ------------------------------------------------------------------ the source on disk

/// A source ready to install from.
struct Src {
    /// What sources.json calls it: `owner/repo`, a git URL, or an absolute folder.
    key: String,
    /// The ref asked for.
    reference: Option<String>,
    /// The folder (a kept checkout at `res.sha`, or the person's folder).
    root: PathBuf,
    remote: Option<Remote>,
    res: Option<Resolved>,
    /// The source as typed (for "run … --path X" hints).
    typed: String,
    /// The command to repeat with `--approve` when a skin's capabilities were refused.
    redo: String,
}

impl Src {
    /// `owner/repo@abc1234 (v1.2.0)`: what consent and audit texts name.
    fn label(&self) -> String {
        match (&self.remote, &self.res) {
            (Some(r), Some(res)) => {
                let what = res.what();
                format!("{}@{}{}", r.display(), git::short(&res.sha), if what.is_empty() { String::new() } else { format!(" ({what})") })
            }
            _ => self.root.display().to_string(),
        }
    }

    fn sha(&self) -> String { self.res.as_ref().map(|r| r.sha.clone()).or_else(|| git::head(&self.root)).unwrap_or_default() }

    fn entry(&self, kind: Kind, name: &str, path: &str) -> Entry {
        Entry {
            source: self.key.clone(),
            reference: self.reference.clone(),
            sha: self.sha(),
            kind: kind.as_str().into(),
            installed_as: name.into(),
            installed_at: store::now_rfc3339(),
            tag: self.res.as_ref().and_then(|r| r.tag.clone()),
            branch: self.res.as_ref().and_then(|r| r.branch.clone()),
            path: path.into(),
            url: self.remote.as_ref().map(|r| r.url.clone()).unwrap_or_default(),
            checkout: if self.remote.is_some() { self.root.display().to_string() } else { String::new() },
        }
    }
}

/// Fetch (or find) the source and check the asked commit out.
fn prepare(spec: Spec, typed: &str) -> Result<Src> {
    match spec {
        Spec::Local(d) => {
            let root = d.canonicalize().map_err(|e| anyhow!("{}: {e}", d.display()))?;
            Ok(Src { key: root.display().to_string(), reference: None, root, remote: None, res: None, typed: typed.into(), redo: format!("mmux install {typed}") })
        }
        Spec::Remote(r) => {
            let dir = store::checkout_dir(&r);
            eprintln!("fetching {} into {}", r.display(), dir.display());
            git::sync(&r.url, &dir)?;
            let res = git::resolve(&dir, &r.display(), r.rev.as_deref())?;
            git::checkout(&dir, &res.sha)?;
            let src = Src { key: r.display(), reference: r.rev.clone(), root: dir, remote: Some(r), res: Some(res), typed: typed.into(), redo: format!("mmux install {typed}") };
            println!("{}", src.label());
            Ok(src)
        }
    }
}

// ------------------------------------------------------------------ install

fn install(source: &str, o: &Opts) -> Result<i32> {
    let spec = spec::parse(source, |p| p.is_dir()).map_err(|e| anyhow!(e))?;
    let _lock = store::lock()?;
    let sub = match (&spec, o.path.as_deref().map(|p| p.trim_matches('/')).filter(|p| !p.is_empty())) {
        (Spec::Remote(r), Some(p)) => Some(r.sub.as_ref().map_or(p.to_owned(), |s| format!("{s}/{p}"))),
        (Spec::Remote(r), None) => r.sub.clone(),
        (Spec::Local(_), p) => p.map(str::to_owned),
    };
    if let Some(s) = &sub {
        if !spec::sub_ok(s) {
            return Ok(usage("install", &format!("--path {s:?}: a plain folder inside the source")));
        }
    }
    let src = prepare(spec, source)?;
    let pkgs = match detect::pick(&src.root, sub.as_deref(), o.all).map_err(|e| anyhow!("{}: {e:#}", src.label()))? {
        Pick::These(p) => p,
        Pick::Choose(p) => {
            eprintln!("{} holds {} packages ({}); pick one with --path, or pass --all:", src.label(), p.len(), detect::INDEX);
            for pk in &p {
                eprintln!("  {:<7} {:<24} mmux install {} --path {}", pk.kind.as_str(), pk.path, src.typed, pk.path);
            }
            return Ok(USAGE);
        }
    };
    let (code, entries) = install_packages(&src, &pkgs, o, false, &|_| false);
    for e in entries {
        store::record(e)?;
    }
    if code == OK {
        if let Some(r) = &src.remote {
            println!("recorded in {} (checkout {})", store::file().display(), src.root.display());
            println!("updates: mmux sources · mmux update {}", r.display());
        }
    }
    Ok(code)
}

/// Install each package (the existing pipelines); the entries of those that went in.
/// `update`: replace differing skin files. `approve_skin(pkg)`: its capabilities were approved already.
fn install_packages(src: &Src, pkgs: &[Package], o: &Opts, update: bool, approve_skin: &dyn Fn(&Package) -> bool) -> (i32, Vec<Entry>) {
    let mut code = OK;
    let mut entries = Vec::new();
    for pk in pkgs {
        let dir = if pk.path.is_empty() { src.root.clone() } else { src.root.join(&pk.path) };
        let c = match pk.kind {
            Kind::App | Kind::Plugin => {
                let mut args: Vec<String> = vec!["install".into(), dir.display().to_string(), "--label".into(), src.label()];
                if o.yes {
                    args.push("--yes".into());
                }
                if o.headless {
                    args.push("--headless".into());
                }
                if o.json {
                    args.push("--json".into());
                }
                for s in &o.sets {
                    args.extend(["--set".into(), s.clone()]);
                }
                let c = crate::apps::run(&args);
                if c == OK {
                    match mmux_fleet::manifest::load_any(&dir) {
                        Ok(m) => entries.push(src.entry(pk.kind, &m.name, &pk.path)),
                        Err(_) => eprintln!("mmux install: {}: installed, but its manifest no longer reads; not recorded", dir.display()),
                    }
                }
                c
            }
            Kind::Skin => match install_skin(src, pk, o, update, approve_skin(pk)) {
                Ok((c, names)) => {
                    if c == OK {
                        for (name, d) in names {
                            let rel = d.strip_prefix(&src.root).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                            entries.push(src.entry(Kind::Skin, &name, &rel));
                        }
                    }
                    c
                }
                Err(e) => {
                    eprintln!("mmux install: {e:#}");
                    ERROR
                }
            },
        };
        code = code.max(c);
    }
    (code, entries)
}

fn install_skin(src: &Src, pk: &Package, o: &Opts, update: bool, approved: bool) -> Result<(i32, Vec<(String, PathBuf)>)> {
    use crate::herdr::{add_root, ready_home, AddReq, Fetch};
    let home = ready_home()?;
    let (fetch, clone_root, shown) = match &src.remote {
        Some(r) => (Fetch::Git { url: r.url.clone(), rev: None }, Some(src.root.as_path()), r.display()),
        None => (Fetch::Local(src.root.clone()), None, src.root.display().to_string()),
    };
    let verb = src.redo.clone();
    let base = pk.path.clone();
    let typed = src.typed.clone();
    let pick = move |k: &str| format!("mmux install {typed} --path {}", if base.is_empty() { k.to_owned() } else { format!("{base}/{k}") });
    if src.remote.is_some() {
        println!("skin from {}", src.label());
    }
    let req = AddReq { all: o.all || update, force: o.force || update, rename: None, approve: o.yes || approved, verb: &verb, pick: &pick };
    let sub = (!pk.path.is_empty()).then_some(pk.path.as_str());
    let added = add_root(&home, &fetch, clone_root, src.root.clone(), shown, sub, &req)?;
    Ok((added.code, added.names))
}

// ------------------------------------------------------------------ sources

/// Where an entry stands against its remote.
#[derive(Debug, Default)]
struct Status {
    latest: Option<Resolved>,
    newer_tag: Option<String>,
    error: Option<String>,
}

impl Status {
    fn update_available(&self, e: &Entry) -> bool { self.latest.as_ref().is_some_and(|l| l.sha != e.sha) }

    fn text(&self, e: &Entry) -> String {
        if e.is_local() {
            return "local folder (mmux update reinstalls it)".into();
        }
        if let Some(err) = &self.error {
            return format!("fetch failed: {err}");
        }
        let Some(l) = &self.latest else { return "not fetched (--offline)".into() };
        let newer = self.newer_tag.as_ref().map(|t| format!(" (newer tag {t}: mmux install {}@{t})", e.source)).unwrap_or_default();
        if l.sha == e.sha {
            format!("up to date{newer}")
        } else {
            let what = l.what();
            format!("update available: {} → {}{}{newer}", git::short(&e.sha), git::short(&l.sha), if what.is_empty() { String::new() } else { format!(" ({what})") })
        }
    }
}

/// Fetch each checkout once (unless `offline`) and resolve each entry's ref again.
fn statuses(entries: &[Entry], offline: bool) -> Vec<Status> {
    let mut fetched: BTreeMap<String, Option<String>> = BTreeMap::new();
    entries
        .iter()
        .map(|e| {
            if e.is_local() || offline {
                return Status::default();
            }
            let dir = PathBuf::from(&e.checkout);
            let err = fetched.entry(e.checkout.clone()).or_insert_with(|| git::sync(&e.url, &dir).err().map(|x| format!("{x:#}"))).clone();
            if let Some(err) = err {
                return Status { error: Some(err), ..Default::default() };
            }
            match git::resolve(&dir, &e.source, e.reference.as_deref()) {
                Ok(l) => {
                    let newest = git::tags(&dir).ok().and_then(|t| git::newest_tag(t.iter().map(String::as_str)));
                    let newer_tag = match (&newest, l.tag.as_deref().and_then(git::semver)) {
                        (Some(n), Some(cur)) if e.reference.is_some() && git::semver(n).is_some_and(|ns| ns > cur) => Some(n.clone()),
                        _ => None,
                    };
                    Status { latest: Some(l), newer_tag, error: None }
                }
                Err(x) => Status { error: Some(format!("{x:#}")), ..Default::default() },
            }
        })
        .collect()
}

fn list(o: &Opts) -> Result<i32> {
    let s = store::load()?;
    let st = statuses(&s.sources, o.offline);
    if o.json {
        let v: Vec<serde_json::Value> = s
            .sources
            .iter()
            .zip(&st)
            .map(|(e, x)| {
                let mut v = serde_json::to_value(e).unwrap_or_default();
                v["latest"] = json!(x.latest.as_ref().map(|l| &l.sha));
                v["latest_ref"] = json!(x.latest.as_ref().map(Resolved::what));
                v["update_available"] = json!(x.update_available(e));
                v["newer_tag"] = json!(x.newer_tag);
                v["error"] = json!(x.error);
                v
            })
            .collect();
        println!("{}", serde_json::Value::Array(v));
        return Ok(OK);
    }
    if s.sources.is_empty() {
        println!("nothing installed with mmux install ({})", store::file().display());
        return Ok(OK);
    }
    let w = s.sources.iter().map(|e| e.installed_as.chars().count()).max().unwrap_or(0).max(4);
    for (e, x) in s.sources.iter().zip(&st) {
        let at = if e.is_local() {
            String::new()
        } else {
            let what = e.tag.clone().or_else(|| e.branch.clone()).unwrap_or_default();
            format!("@{}{}", git::short(&e.sha), if what.is_empty() { String::new() } else { format!(" ({what})") })
        };
        let path = if e.path.is_empty() { String::new() } else { format!(" {}", e.path) };
        println!("{:<w$}  {:<6}  {}{path}{at}  ·  {}", e.installed_as, e.kind, e.source, x.text(e));
    }
    Ok(OK)
}

// ------------------------------------------------------------------ update

fn update(o: &Opts) -> Result<i32> {
    let _lock = store::lock()?;
    let s = store::load()?;
    if s.sources.is_empty() {
        println!("nothing installed with mmux install");
        return Ok(OK);
    }
    let picked: Vec<Entry> = match o.pos.first() {
        Some(n) => s.sources.iter().filter(|e| &e.installed_as == n || &e.source == n).cloned().collect(),
        None if o.all => s.sources.clone(),
        None => {
            eprintln!("mmux update: name one, or pass --all:");
            for e in &s.sources {
                eprintln!("  {:<20} {} {}", e.installed_as, e.kind, e.source);
            }
            return Ok(USAGE);
        }
    };
    if picked.is_empty() {
        eprintln!("mmux update: {} is not installed with mmux install (mmux sources lists them)", o.pos[0]);
        return Ok(USAGE);
    }
    let mut code = OK;
    let mut done = BTreeSet::new();
    for e in &picked {
        // a skin bundle installed with others from one folder updates with them
        if !done.insert((e.source.clone(), e.path.clone(), e.kind.clone())) {
            continue;
        }
        let c = update_one(e, o).unwrap_or_else(|err| {
            eprintln!("mmux update: {}: {err:#}", e.installed_as);
            ERROR
        });
        code = code.max(c);
    }
    Ok(code)
}

fn update_one(e: &Entry, o: &Opts) -> Result<i32> {
    let kind = Kind::parse(&e.kind).ok_or_else(|| anyhow!("unknown kind {:?} in sources.json", e.kind))?;
    let pk = Package { path: e.path.clone(), kind };
    if e.is_local() {
        println!("{} ({}): reinstalling from {}", e.installed_as, e.kind, e.source);
        let mut src = prepare(Spec::Local(PathBuf::from(&e.source)), &e.source)?;
        src.redo = format!("mmux update {}", e.installed_as);
        let (c, entries) = install_packages(&src, &[pk], o, true, &|_| false);
        for x in entries {
            store::record(x)?;
        }
        return Ok(c);
    }
    let dir = PathBuf::from(&e.checkout);
    git::sync(&e.url, &dir)?;
    let res = git::resolve(&dir, &e.source, e.reference.as_deref())?;
    if res.sha == e.sha {
        let what = res.what();
        println!("{}: up to date ({}{})", e.installed_as, git::short(&e.sha), if what.is_empty() { String::new() } else { format!(" {what}") });
        return Ok(OK);
    }
    let what = res.what();
    println!("{} ({}): {} → {}{}", e.installed_as, e.kind, git::short(&e.sha), git::short(&res.sha), if what.is_empty() { String::new() } else { format!(" ({what})") });
    let have_old = git::commit_of(&dir, &e.sha).is_some();
    if have_old {
        println!("{}", git::diff_summary(&dir, &e.sha, &res.sha, &e.path, 12));
    }
    // skins: the capabilities approved for the old commit
    let old_caps = if kind == Kind::Skin && have_old {
        git::checkout(&dir, &e.sha)?;
        Some(skin_caps(&dir.join(&e.path)))
    } else {
        None
    };
    git::checkout(&dir, &res.sha)?;
    let remote = spec::parse(&e.url, |_| false).ok().and_then(|s| match s {
        Spec::Remote(r) => Some(r),
        Spec::Local(_) => None,
    });
    let remote = remote.map(|mut r| {
        r.rev = e.reference.clone();
        r
    });
    let typed = match &e.reference {
        Some(r) => format!("{}@{r}", e.source),
        None => e.source.clone(),
    };
    let src = Src { key: e.source.clone(), reference: e.reference.clone(), root: dir.clone(), remote, res: Some(res), typed, redo: format!("mmux update {}", e.installed_as) };
    let approve_skin = |p: &Package| -> bool {
        let Some(old) = &old_caps else { return false };
        let Ok(home) = crate::herdr::ready_home() else { return false };
        let new = skin_caps(&src.root.join(&p.path));
        let same = !new.is_empty() && new.iter().all(|(name, caps)| crate::herdr::skin_approved(&home, name) && old.get(name).is_some_and(|o| caps.is_subset(o)));
        if same {
            println!("same capabilities as approved for {}: no new approval needed", git::short(&e.sha));
        }
        same
    };
    let (c, entries) = install_packages(&src, &[pk], o, true, &approve_skin);
    if c != OK {
        let _ = git::checkout(&dir, &e.sha);
        eprintln!("{}: not updated; still {}", e.installed_as, git::short(&e.sha));
        return Ok(c);
    }
    for x in entries {
        store::record(x)?;
    }
    Ok(c)
}

/// Each skin bundle under `dir` → its capability calls (kind, call, detail).
fn skin_caps(dir: &Path) -> BTreeMap<String, BTreeSet<String>> {
    crate::herdr::skin_findings(dir).into_iter().map(|(_, name, f)| (name, f.iter().map(|x| format!("{:?}\0{}\0{}", x.kind, x.call, x.detail)).collect())).collect()
}

/// `mmux apps install owner/repo…` (`args` start at `install`): the front door, with the same flags.
pub fn apps_install(args: &[String]) -> i32 { run(args) }
