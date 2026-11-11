//! `mmux herdr …`: the herdr home from the command line (h15).
//!
//! ```text
//! mmux herdr list                         layouts, themes, mods in the home (* = in use)
//! mmux herdr use <layout|off>             pick the layout the app shows (picks.json + shared.json "layout");
//!                                         a running app switches now (its ctl socket), else at its next start
//! mmux herdr theme <name>                 pick the theme (picks.json + settings.json "theme"): a themes/ file, an
//!                                         engine preset, or an mmux built-in (written to themes/<name>.json)
//! mmux herdr import [--force] [--from D]  copy a herdr-app home in (default $HERDR_APP_HOME or ~/.config/herdr-app)
//! mmux herdr add <source> [--path P] [--all] [--force] [--as NAME]  install a shared layout: owner/repo[/folder], a GitHub
//!                                         tree URL, a herdr.dev gallery page, a git URL or a folder; --all
//!                                         installs every layout of a repo that keeps them in subfolders
//! mmux herdr check [--strict] [layout|mod folder…]  parse every file, then load every layout and mod headless
//!                                         (init, 60 frames, checking() true); exit 1 on errors (--strict: warnings)
//! mmux herdr seed                         write the shipped defaults (every command but check does this first)
//! mmux herdr audit <source|name> [--json]  list a bundle's exec/hc/fetch/file writes, linked to the code (mod-audit)
//! mmux herdr approve <name> [--yes] / revoke <name>   approve / take back a bundle's capabilities
//! mmux herdr enable|disable|toggle <skin>   turn a skin (an installed bundle) on / off (approval kept)
//! mmux herdr rm|uninstall <skin> [--yes] [--purge] / restore <skin> / trash [--empty]   remove to the trash
//! ```
//!
//! The home is `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`. Seeding never overwrites a file (see
//! `crates/mmux-herdr/defaults/seed.rs`). `check` never writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Parser, Subcommand};
use mmux_herdr::check::{load_check, CheckPlan};
use mmux_herdr::formats::json::{self, Member, J, JV};
use mmux_herdr::formats::layout::{Content, Layout};
use mmux_herdr::formats::{modjson, ParseResult, Parsed};
use mmux_herdr::home::HomeError;
use mmux_herdr::layout::builtin::BUILTIN_BLOCKS;
use mmux_herdr::{Diag, Home, MonoMeasure};

mod audit; // mod-audit
mod skins; // skins on/off, rm/restore

/// The shipped defaults (`FILES`, `seed`), embedded from `crates/mmux-herdr/defaults/`.
pub mod defaults {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../mmux-herdr/defaults/seed.rs"
    ));
}

#[derive(Parser)]
#[command(
    name = "mmux herdr",
    about = "herdr-app layouts, themes and mods for mmux"
)]
struct HerdrCli {
    #[command(subcommand)]
    cmd: HerdrCmd,
}

#[derive(Subcommand)]
enum HerdrCmd {
    /// Skins (● on, ○ off, * showing, approval), layouts, themes and mods in the home (* = in use).
    List {
        #[arg(long)]
        json: bool,
    },
    /// Turn a skin back on (its layouts are offered again, its mods load). Never shows it: `--use` does.
    Enable {
        skin: String,
        /// Show it too (`use <its layout>`).
        #[arg(long = "use")]
        show: bool,
    },
    /// Turn a skin off: its layouts are hidden, its mods do not load, its themes are not offered. Its approval
    /// stays. The showing skin goes back to mmux's own UI.
    Disable { skin: String },
    /// Turn a skin on when it is off, off when it is on.
    Toggle { skin: String },
    /// Remove a skin: its own files (not ones another skin uses, not mmux's seeded mods) go to
    /// <home>/.trash/<skin>-<time>/. Asks first; without a terminal needs --yes.
    #[command(visible_alias = "uninstall")]
    Rm {
        skin: String,
        #[arg(long, short = 'y')]
        yes: bool,
        /// Delete for good instead of moving to the trash.
        #[arg(long)]
        purge: bool,
    },
    /// Bring the latest trashed copy of a skin back.
    Restore { skin: String },
    /// List the trash (`--empty`: delete it for good).
    Trash {
        #[arg(long)]
        empty: bool,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Show this layout (`off` = mmux's own UI).
    Use { layout: String },
    /// Use this theme (a themes/<name>.json or a built-in mmux theme).
    Theme { name: String },
    /// Copy a herdr-app home in (layouts, mods, themes, icons, fonts, settings, keys, programs).
    Import {
        /// Replace files that differ.
        #[arg(long)]
        force: bool,
        /// Approve the imported mods' capabilities without asking (required without a terminal). // mod-audit
        #[arg(long, visible_alias = "yes")]
        approve: bool,
        /// herdr-app home (default $HERDR_APP_HOME, else ~/.config/herdr-app).
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Install a shared layout: owner/repo[/folder], a GitHub (…/tree/<ref>/<folder>) or herdr.dev gallery
    /// link, a git URL or a local folder.
    Add {
        source: String,
        /// A folder inside the source that is laid out like a herdr home.
        #[arg(long)]
        path: Option<String>,
        /// The source holds several layouts in subfolders: install every one.
        #[arg(long)]
        all: bool,
        /// Replace files (and key bindings) that differ.
        #[arg(long)]
        force: bool,
        /// Install the (single) layout under this name: renames layouts/<name>.json and its preview, a theme
        /// named like it, and its `layout:<name>` keys (for a name you already have).
        #[arg(long = "as", value_name = "NAME")]
        rename: Option<String>,
        /// Approve the capabilities `add` lists (exec, hc, fetch, file writes) without asking. Without it `add`
        /// asks on the terminal, and refuses when there is none. // mod-audit
        #[arg(long, visible_alias = "yes")]
        approve: bool,
    },
    /// List every exec, hc, fetch and file write a bundle's code makes, each linked to its line: a repo
    /// (owner/repo[/folder], URL; cloned to a temp folder and only read), a folder, or an installed name.
    /// Exit 0 = none found, 3 = found. No target / --installed: every installed bundle and its approval.
    Audit {
        targets: Vec<String>,
        /// A folder inside the source that is laid out like a herdr home.
        #[arg(long)]
        path: Option<String>,
        /// Status of everything installed (exit 3 when something needs review).
        #[arg(long)]
        installed: bool,
        #[arg(long)]
        json: bool,
        /// Leave out the links.
        #[arg(long)]
        no_links: bool,
    },
    /// Approve an installed bundle's capabilities as its files are now (prints its audit first).
    Approve {
        name: String,
        /// Don't ask (required without a terminal).
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Take an approval back: the bundle's exec, hc, fetch and file writes are blocked.
    Revoke { name: String },
    /// Parse every layout, theme, mod, settings, keys and programs file, then load every layout and mod headless
    /// (init + 60 frames, `checking()` true); exit 1 on errors.
    Check {
        /// Only these layouts (by name) or mod folders (default: the whole home).
        targets: Vec<PathBuf>,
        /// Warnings fail the check too.
        #[arg(long)]
        strict: bool,
    },
    /// Write the shipped defaults (never overwrites).
    Seed,
}

/// `mmux herdr <args…>` (args after `herdr`). Returns the exit code.
pub fn cli(args: &[String]) -> i32 {
    let argv = std::iter::once("mmux herdr".to_string()).chain(args.iter().cloned());
    let parsed = match HerdrCli::try_parse_from(argv) {
        Ok(p) => p,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    match run(parsed.cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("mmux herdr: {e:#}");
            1
        }
    }
}

fn home() -> Result<Home> {
    Home::from_env().ok_or_else(|| anyhow!("no herdr home: set MMUX_HERDR_HOME or HOME"))
}

fn run(cmd: HerdrCmd) -> Result<i32> {
    let home = home()?;
    match cmd {
        HerdrCmd::Check { targets, strict } => return Ok(check(&home, &targets, strict)),
        HerdrCmd::Import {
            force,
            from,
            approve,
        } => {
            audit::prepare(&home); // mod-audit: grandfather what was there before the import
            return import(&home, force, from, approve);
        }
        _ => {}
    }
    let seeded = seed(&home)?;
    audit::prepare(&home); // mod-audit
    match cmd {
        HerdrCmd::Seed => {
            if seeded.written.is_empty() && seeded.kept.is_empty() {
                println!("defaults already seeded in {}", home.root().display());
            }
            for k in &seeded.kept {
                println!("kept your {k}");
            }
            Ok(0)
        }
        HerdrCmd::List { json } => skins::list(&home, json),
        HerdrCmd::Enable { skin, show } => skins::set(&home, &skin, Some(true), show),
        HerdrCmd::Disable { skin } => skins::set(&home, &skin, Some(false), false),
        HerdrCmd::Toggle { skin } => skins::set(&home, &skin, None, false),
        HerdrCmd::Rm { skin, yes, purge } => skins::rm(&home, &skin, yes, purge),
        HerdrCmd::Restore { skin } => skins::restore(&home, &skin),
        HerdrCmd::Trash { empty, yes } => skins::trash(&home, empty, yes),
        HerdrCmd::Use { layout } => use_layout(&home, &layout),
        HerdrCmd::Theme { name } => theme(&home, &name),
        HerdrCmd::Add {
            source,
            path,
            all,
            force,
            rename,
            approve,
        } => add(
            &home,
            &source,
            path.as_deref(),
            all,
            force,
            rename.as_deref(),
            approve,
        ),
        HerdrCmd::Audit {
            targets,
            path,
            installed,
            json,
            no_links,
        } => audit::audit(&home, &targets, path.as_deref(), installed, json, !no_links),
        HerdrCmd::Approve { name, yes } => audit::approve(&home, &name, yes),
        HerdrCmd::Revoke { name } => audit::revoke(&home, &name),
        HerdrCmd::Check { .. } | HerdrCmd::Import { .. } => unreachable!("handled above"),
    }
}

fn seed(home: &Home) -> Result<defaults::SeedReport> {
    let r = defaults::seed(home.root())
        .with_context(|| format!("seeding {}", home.root().display()))?;
    if !r.written.is_empty() {
        eprintln!(
            "seeded {} default file(s) into {}",
            r.written.len(),
            home.root().display()
        );
    }
    Ok(r)
}

// ---------------------------------------------------------------- list / use / theme

/// `<home>/picks.json`: the last explicit layout / theme choice, written by `mmux herdr use|theme` and by the
/// app's `herdr layout|theme` (mmux-ffi `herdr::PICKS_FILE`). Last writer wins; the app reads it at start.
pub const PICKS_FILE: &str = "picks.json";

/// The layout the app shows next: the pick (`"off"` = none), else herdr-app's `shared.json` "layout".
fn current_layout(home: &Home) -> Option<String> {
    match top_str(&home.root().join(PICKS_FILE), "layout") {
        Some(l) => Some(l).filter(|l| l != "off"),
        None => top_str(&home.root().join("shared.json"), "layout"),
    }
}

/// The picked theme, else `settings.json` "theme" (a plain name only).
fn current_theme(home: &Home) -> Option<String> {
    top_str(&home.root().join(PICKS_FILE), "theme")
        .or_else(|| top_str(&home.root().join("settings.json"), "theme"))
}

fn top_str(path: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    json::parse(&text)
        .ok()?
        .get(key)?
        .as_str()
        .map(str::to_owned)
}

/// Where a herdr theme name comes from. The one rule shared by `theme`, `list`, `check` and the engine
/// (`Engine::load_theme_file`: `themes/<name>.json`, else a preset). mmux's own built-in themes are engine
/// presets (`mmux_herdr::derive::PRESETS`), so every name here loads with no file written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSource {
    /// `themes/<name>.json` in the home.
    File,
    /// A herdr engine preset (`mmux_herdr::derive::PRESETS`, mmux's built-ins included).
    Preset,
}

/// Every herdr theme name: installed files, then engine presets (sorted files, presets in their order).
pub fn theme_names(home: &Home) -> Vec<(String, ThemeSource)> {
    let files = home.themes();
    let mut out: Vec<(String, ThemeSource)> =
        files.iter().map(|n| (n.clone(), ThemeSource::File)).collect();
    for p in mmux_herdr::derive::PRESETS {
        if !files.iter().any(|f| f == p) {
            out.push((p.to_string(), ThemeSource::Preset));
        }
    }
    out
}

fn print_diags(ds: &[Diag]) {
    for d in ds {
        eprintln!("{d}");
    }
}

/// Also switches the running app, if there is one (its ctl socket answers): the app runs the same
/// `herdr layout|theme` command its palette runs. No app = nothing to do; the pick applies at its next start.
fn tell_app(cmd: &str) {
    let sock = crate::app::default_socket();
    if !sock.exists() {
        return;
    }
    match crate::app::ctl_call(&sock, "run", serde_json::json!({ "command": cmd })) {
        Ok(_) => println!("running app: {cmd}"),
        Err(e) => eprintln!("running app not switched ({e}); it applies at the next start"),
    }
}

fn use_layout(home: &Home, name: &str) -> Result<i32> {
    let path = home.root().join("shared.json");
    let picks = home.root().join(PICKS_FILE);
    if name == "off" {
        set_top_key(&path, "layout", None)?;
        set_top_key(&picks, "layout", Some(serde_json::Value::String("off".into())))?;
        println!("layout off (mmux's own UI)");
        tell_app("herdr layout off");
        return Ok(0);
    }
    if let Some(code) = skins::refuse_hidden(home, Some(name), None) {
        return Ok(code);
    }
    if !home.layout_path(name).is_file() {
        bail!(
            "no layout {name:?} in {} (have: {})",
            home.layouts_dir().display(),
            home.layouts().join(", ")
        );
    }
    match home.load_layout(name) {
        Ok(p) => print_diags(&p.warnings),
        Err(ds) => {
            print_diags(&ds);
            eprintln!("layouts/{name}.json has errors; not switching");
            return Ok(1);
        }
    }
    let v = Some(serde_json::Value::String(name.into()));
    set_top_key(&path, "layout", v.clone())?;
    set_top_key(&picks, "layout", v)?;
    println!("layout {name}");
    tell_app(&format!("herdr layout {}", crate::app::quote(name)));
    Ok(0)
}

fn theme(home: &Home, name: &str) -> Result<i32> {
    let names = theme_names(home);
    if !names.iter().any(|(n, _)| n == name) {
        let have: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
        bail!("no theme {name:?} (have: {})", have.join(", "));
    }
    if let Some(code) = skins::refuse_hidden(home, None, Some(name)) {
        return Ok(code);
    }
    if home.theme_path(name).is_file() {
        match home.load_theme(name) {
            Ok(p) => print_diags(&p.warnings),
            Err(ds) => {
                print_diags(&ds);
                eprintln!("themes/{name}.json has errors; not switching");
                return Ok(1);
            }
        }
    }
    let v = Some(serde_json::Value::String(name.into()));
    set_top_key(&home.root().join("settings.json"), "theme", v.clone())?;
    set_top_key(&home.root().join(PICKS_FILE), "theme", v)?;
    println!("theme {name}");
    tell_app(&format!("herdr theme {}", crate::app::quote(name)));
    Ok(0)
}

// ---------------------------------------------------------------- import / add

fn print_report(what: &str, r: &mmux_herdr::home::CopyReport) {
    println!(
        "{what}: {} new, {} unchanged, {} replaced, {} skipped",
        r.copied.len(),
        r.unchanged.len(),
        r.overwritten.len(),
        r.skipped.len()
    );
    for p in &r.skipped {
        println!("  skipped {} (not a regular file)", p.display());
    }
    for (s, k) in &r.keys_added {
        println!("  key added: [{s}] {k}");
    }
    for (s, k) in &r.keys_conflicts {
        println!("  key kept (yours differs; --force replaces): [{s}] {k}");
    }
}

/// `Err(HomeError::Conflicts)` → message + exit 1; other errors bubble up.
fn copy_result(what: &str, r: Result<mmux_herdr::home::CopyReport, HomeError>) -> Result<i32> {
    match r {
        Ok(rep) => {
            print_report(what, &rep);
            Ok(0)
        }
        Err(HomeError::Conflicts(paths)) => {
            eprintln!(
                "{what}: {} file(s) differ from yours; nothing copied (use --force to replace):",
                paths.len()
            );
            for p in paths {
                eprintln!("  {}", p.display());
            }
            Ok(1)
        }
        Err(e) => Err(e.into()),
    }
}

/// Import first, then seed: what herdr-app had wins over the shipped defaults.
fn import(home: &Home, force: bool, from: Option<PathBuf>, approve: bool) -> Result<i32> {
    let src = from
        .or_else(Home::herdr_app_home)
        .ok_or_else(|| anyhow!("no herdr-app home: pass --from or set HERDR_APP_HOME"))?;
    // mod-audit: the same review as `add`: the imported mods' calls are listed and approved before the copy
    let targets = vec![(src.clone(), "herdr-app".to_string())];
    let origins = vec![audit::origin_for(&Fetch::Local(src.clone()), None, &src)];
    let verb = format!("mmux herdr import --from {}", src.display());
    let plans = match audit::review_before_add(&targets, origins, approve, &verb)? {
        Ok(p) => p,
        Err(code) => return Ok(code),
    };
    let code = copy_result(
        &format!("import {}", src.display()),
        home.import_from(&src, force),
    )?;
    seed(home)?;
    if code == 0 {
        let mut plan = plans.into_iter().next().expect("one target");
        audit::drop_first_party(home, &mut plan);
        audit::record_after_add(home, &plan)?; // mod-audit
    }
    Ok(code)
}

/// Where `add` gets files from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetch {
    /// A folder on this Mac.
    Local(PathBuf),
    /// A git repo, at `rev` (a branch, tag or commit) when given.
    Git { url: String, rev: Option<String> },
    /// A herdr.dev gallery page (`https://herdr.dev/layouts/<owner>/<slug>/`): its GitHub link says where.
    Gallery {
        page: String,
        owner: String,
        slug: String,
    },
}

/// A parsed `add` source: where, plus the folder inside it that is laid out like a herdr home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub fetch: Fetch,
    pub sub: Option<String>,
}

fn plain(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// `a/b/c` from path segments (`None` when empty).
fn join_sub(parts: &[&str]) -> Option<String> {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `github.com/owner/repo[.git][/tree|blob/<ref>[/<sub…>]]` (scheme already stripped) → a GitHub source.
fn github_path(rest: &str) -> Option<Source> {
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').collect();
    let (owner, repo) = (parts.first()?, parts.get(1)?);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !plain(owner) || !plain(repo) {
        return None;
    }
    let url = format!("https://github.com/{owner}/{repo}");
    let (rev, sub) = match parts.get(2).copied() {
        Some("tree" | "blob") if parts.len() > 3 => (
            Some(parts[3].to_string()).filter(|r| !r.is_empty()),
            join_sub(&parts[4..]),
        ),
        _ => (None, join_sub(&parts[2..])),
    };
    Some(Source {
        fetch: Fetch::Git { url, rev },
        sub,
    })
}

/// Parses an `add` source (see [`add`]). `exists` says whether a local path is there (a folder wins over every
/// other reading).
pub fn parse_source(source: &str, exists: impl Fn(&Path) -> bool) -> Source {
    if exists(Path::new(source)) {
        return Source {
            fetch: Fetch::Local(PathBuf::from(source)),
            sub: None,
        };
    }
    let bare = source
        .strip_prefix("https://")
        .or_else(|| source.strip_prefix("http://"))
        .unwrap_or(source);
    let bare = bare.strip_prefix("www.").unwrap_or(bare);
    if let Some(rest) = bare.strip_prefix("herdr.dev/") {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if let [kind, owner, slug, ..] = parts.as_slice() {
            if ["layouts", "mods", "themes"].contains(kind) && plain(owner) && plain(slug) {
                return Source {
                    fetch: Fetch::Gallery {
                        page: format!("https://herdr.dev/{kind}/{owner}/{slug}/"),
                        owner: owner.to_string(),
                        slug: slug.to_string(),
                    },
                    sub: None,
                };
            }
        }
    }
    if let Some(rest) = bare.strip_prefix("github.com/") {
        if let Some(s) = github_path(rest) {
            return s;
        }
    }
    // owner/repo[/sub…]: GitHub shorthand
    let parts: Vec<&str> = source.split('/').collect();
    if parts.len() >= 2
        && !source.contains(':')
        && !source.starts_with('.')
        && !source.starts_with('/')
        && parts.iter().all(|p| plain(p))
    {
        return Source {
            fetch: Fetch::Git {
                url: format!("https://github.com/{}/{}", parts[0], parts[1]),
                rev: None,
            },
            sub: join_sub(&parts[2..]),
        };
    }
    Source {
        fetch: Fetch::Git {
            url: source.to_string(),
            rev: None,
        },
        sub: None,
    }
}

/// The GitHub source a herdr.dev gallery page links to: its first `github.com/<owner>/<repo>/tree/<ref>/<sub>`
/// link (the page owner's first), else a plain repo link of the owner.
pub fn gallery_source(html: &str, owner: &str) -> Option<Source> {
    let mut trees = Vec::new();
    let mut repos = Vec::new();
    for (i, _) in html.match_indices("github.com/") {
        let rest = &html[i + "github.com/".len()..];
        let end = rest
            .find(|c: char| c == '"' || c == '\'' || c == '<' || c == '>' || c.is_whitespace())
            .unwrap_or(rest.len());
        let link = &rest[..end];
        if link.contains(".png") || link.split('/').count() < 2 {
            continue;
        }
        let Some(src) = github_path(link) else {
            continue;
        };
        let same = link
            .split('/')
            .next()
            .is_some_and(|o| o.eq_ignore_ascii_case(owner));
        if link.split('/').nth(2) == Some("tree") {
            trees.push((same, src));
        } else if same {
            repos.push(src);
        }
    }
    let first_owned = trees.iter().position(|(same, _)| *same);
    match first_owned {
        Some(i) => Some(trees.swap_remove(i).1),
        None => trees
            .into_iter()
            .map(|t| t.1)
            .next()
            .or_else(|| repos.into_iter().next()),
    }
}

/// Without the page: a gallery slug is `<repo>` or `<repo>--<sub>--<sub>` (e.g. `herdr-blackx--release--blackx`).
pub fn gallery_slug_source(owner: &str, slug: &str) -> Source {
    let mut parts = slug.split("--");
    let repo = parts.next().unwrap_or(slug);
    let sub: Vec<&str> = parts.collect();
    Source {
        fetch: Fetch::Git {
            url: format!("https://github.com/{owner}/{repo}"),
            rev: None,
        },
        sub: join_sub(&sub),
    }
}

/// A temp folder removed on drop.
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(what: &str) -> Result<TempDir> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = TempDir(
        std::env::temp_dir().join(format!("mmux-herdr-{what}-{}-{nanos}", std::process::id())),
    );
    std::fs::create_dir_all(&tmp.0).with_context(|| format!("creating {}", tmp.0.display()))?;
    Ok(tmp)
}

fn git_cmd(args: &[&str], dir: Option<&Path>) -> Result<std::process::Output> {
    let mut c = Command::new("git");
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("running git (is it installed?)")
}

/// Shallow clone of `url` (at `rev`) into `dest`. A commit id that is not a branch or tag is fetched by id.
fn clone(url: &str, rev: Option<&str>, dest: &Path) -> Result<()> {
    let d = dest.to_string_lossy();
    let mut args = vec!["clone", "--depth", "1", "--quiet"];
    if let Some(r) = rev {
        args.extend(["--branch", r]);
    }
    args.extend(["--", url, &d]);
    let out = git_cmd(&args, None)?;
    if out.status.success() {
        return Ok(());
    }
    let first = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let is_commit = rev.is_some_and(|r| r.len() >= 7 && r.chars().all(|c| c.is_ascii_hexdigit()));
    if let (true, Some(r)) = (is_commit, rev) {
        let _ = std::fs::remove_dir_all(dest);
        std::fs::create_dir_all(dest)?;
        let steps: [&[&str]; 4] = [
            &["init", "--quiet"],
            &["remote", "add", "origin", url],
            &["fetch", "--depth", "1", "--quiet", "origin", r],
            &["checkout", "--quiet", "FETCH_HEAD"],
        ];
        for s in steps {
            let o = git_cmd(s, Some(dest))?;
            if !o.status.success() {
                bail!(
                    "git clone {url} at {r} failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
        }
        return Ok(());
    }
    bail!("git clone {url} failed: {first}")
}

/// `curl` a gallery page (≤ 20 s).
fn fetch_page(url: &str) -> Result<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "20", "--", url])
        .output()
        .context("running curl")?;
    if !out.status.success() {
        bail!(
            "fetching {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Something `Home::add` takes: `layouts/`, `mods/`, `themes/` or a `keys.json`.
fn installable(dir: &Path) -> bool {
    mmux_herdr::home::ADD_ENTRIES
        .iter()
        .any(|e| dir.join(e).is_dir())
        || dir.join("keys.json").is_file()
}

/// Immediate subfolders of `dir` that are installable, sorted.
fn installable_children(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .filter(|n| !n.starts_with('.') && installable(&dir.join(n)))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// `mmux herdr add <source> [--path <sub>] [--all] [--force]`.
///
/// 1. Source: a local folder; `owner/repo[/<sub>]` (GitHub); `https://github.com/owner/repo[/tree/<ref>/<sub>]`;
///    a herdr.dev gallery page (`https://herdr.dev/layouts/<owner>/<slug>/`, resolved through the GitHub link
///    on the page, else the slug); any other git URL. `--path` names a folder inside the source.
/// 2. That folder is laid out like a herdr home: installed. Otherwise, when its immediate subfolders are (a repo
///    of several layouts, like herdr-layout-examples): `--all` installs each one; without it the choices print
///    and the exit code is 2.
fn add(
    home: &Home,
    source: &str,
    path: Option<&str>,
    all: bool,
    force: bool,
    rename: Option<&str>,
    approve: bool,
) -> Result<i32> {
    if let Some(n) = rename {
        if all {
            bail!("--as names one layout; it does not go with --all");
        }
        if n.is_empty() || n.starts_with('.') || n.contains(['/', '\\']) {
            bail!("--as {n:?}: a layout name, not a path");
        }
    }
    let mut src = parse_source(source, |p| p.is_dir());
    if let Fetch::Gallery { page, owner, slug } = src.fetch.clone() {
        let resolved = match fetch_page(&page) {
            Ok(html) => gallery_source(&html, &owner),
            Err(e) => {
                eprintln!("{e:#}; guessing the repo from the address");
                None
            }
        };
        src = resolved.unwrap_or_else(|| gallery_slug_source(&owner, &slug));
        if let Fetch::Git { url, rev } = &src.fetch {
            eprintln!(
                "{page} → {url}{}{}",
                rev.as_deref()
                    .map(|r| format!(" at {r}"))
                    .unwrap_or_default(),
                src.sub
                    .as_deref()
                    .map(|s| format!(", folder {s}"))
                    .unwrap_or_default()
            );
        }
    }
    if let Some(p) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        src.sub = Some(match src.sub.take() {
            Some(s) => format!("{s}/{p}"),
            None => p.to_string(),
        });
    }
    if let Some(sub) = &src.sub {
        if Path::new(sub)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            bail!("folder {sub:?} must be a plain path inside the source");
        }
    }
    let _tmp;
    let mut clone_root = None; // mod-audit: the commit the files come from
    let (root, shown) = match &src.fetch {
        Fetch::Local(p) => (p.clone(), p.display().to_string()),
        Fetch::Git { url, rev } => {
            let tmp = temp_dir("add")?;
            let dest = tmp.0.join("repo");
            clone(url, rev.as_deref(), &dest)?;
            clone_root = Some(dest.clone());
            _tmp = tmp;
            (dest, url.clone())
        }
        Fetch::Gallery { .. } => unreachable!("resolved above"),
    };
    let verb = format!(
        "mmux herdr add {source}{}{}",
        path.map(|p| format!(" --path {p}")).unwrap_or_default(),
        rename.map(|n| format!(" --as {n}")).unwrap_or_default()
    );
    let fetch = src.fetch.clone();
    let pick = |k: &str| match &fetch {
        Fetch::Local(p) => format!("mmux herdr add {}", p.join(k).display()),
        _ => format!("mmux herdr add {source} --path {k}"),
    };
    let req = AddReq { all, force, rename, approve, verb: &verb, pick: &pick };
    Ok(add_root(home, &src.fetch, clone_root.as_deref(), root, shown, src.sub.as_deref(), &req)?.code)
}

/// What [`add_root`] does besides the folder: flags, the command to repeat with `--approve`, and how to name
/// one of several layout folders (`pick(<sub>)` = the command that installs it).
pub(crate) struct AddReq<'a> {
    pub all: bool,
    pub force: bool,
    pub rename: Option<&'a str>,
    pub approve: bool,
    pub verb: &'a str,
    pub pick: &'a dyn Fn(&str) -> String,
}

/// [`add_root`]'s result: the exit code and the bundles it reviewed (name, the folder it came from).
pub(crate) struct Added {
    pub code: i32,
    pub names: Vec<(String, PathBuf)>,
}

/// `add` once the source is on disk: `root` (a local folder or a clone at `clone_root`), `sub` inside it. The
/// folder is laid out like a herdr home: installed; else its installable subfolders (one: installed; several:
/// `--all`, or the choices print and the code is 2). Each bundle is audited and approved before it is copied.
pub(crate) fn add_root(home: &Home, fetch: &Fetch, clone_root: Option<&Path>, root: PathBuf, shown: String, sub: Option<&str>, req: &AddReq<'_>) -> Result<Added> {
    let (all, force, rename, approve) = (req.all, req.force, req.rename, req.approve);
    let (root, shown) = match sub {
        Some(sub) => {
            let d = root.join(sub);
            if !d.is_dir() {
                let have = installable_children(&root);
                bail!(
                    "{shown}: no folder {sub:?}{}",
                    if have.is_empty() {
                        String::new()
                    } else {
                        format!(" (installable: {})", have.join(", "))
                    }
                );
            }
            (d, format!("{shown} {sub}"))
        }
        None => (root, shown),
    };
    let targets: Vec<(PathBuf, String)> = if installable(&root) {
        vec![(root.clone(), shown.clone())]
    } else {
        let kids = installable_children(&root);
        if kids.is_empty() {
            // Home::add says "nothing to install"
            vec![(root.clone(), shown.clone())]
        } else if kids.len() == 1 {
            // one candidate: nothing to choose
            let k = &kids[0];
            eprintln!("{shown}: installing its one layout folder {k}");
            vec![(root.join(k), format!("{shown} {k}"))]
        } else if !all {
            eprintln!(
                "{shown} keeps its layouts in {} subfolders; pick one or pass --all:",
                kids.len()
            );
            for k in &kids {
                eprintln!("  {k:<16} {}", (req.pick)(k));
            }
            return Ok(Added { code: 2, names: Vec::new() });
        } else {
            kids.into_iter()
                .map(|k| (root.join(&k), format!("{shown} {k}")))
                .collect()
        }
    };
    // mod-audit: where each target came from (before a rename moves it to a temp folder)
    let origins = targets
        .iter()
        .map(|(d, _)| audit::origin_for(fetch, clone_root, d))
        .collect();
    let mut code = 0;
    let dirs: Vec<PathBuf> = targets.iter().map(|(d, _)| d.clone()).collect();
    let _renamed;
    let targets = match rename {
        Some(n) => {
            let (dir, label) = targets.into_iter().next().expect("one target");
            let tmp = temp_dir("as")?;
            renamed_copy(&dir, &tmp.0, n)?;
            let d = tmp.0.clone();
            _renamed = tmp;
            vec![(d, format!("{label} as {n}"))]
        }
        None => targets,
    };
    // mod-audit: list each bundle's capabilities (under its final name) and get them approved before anything
    // is copied
    let plans = match audit::review_before_add(&targets, origins, approve, req.verb)? {
        Ok(p) => p,
        Err(code) => return Ok(Added { code, names: Vec::new() }),
    };
    for ((dir, label), plan) in targets.into_iter().zip(&plans) {
        let c = copy_result(&format!("add {label}"), home.add(&dir, force))?;
        if c == 0 {
            audit::record_after_add(home, plan)?; // mod-audit
        }
        code = code.max(c);
    }
    if code == 0 {
        println!("layouts now: {}", home.layouts().join(", "));
    }
    Ok(Added { code, names: plans.iter().map(|p| p.name.clone()).zip(dirs).collect() })
}

/// The herdr home, seeded and prepared for review, as every `mmux herdr` command but `check` has it
/// (`mmux install` of a skin uses this).
pub(crate) fn ready_home() -> Result<Home> {
    let home = home()?;
    seed(&home)?;
    audit::prepare(&home);
    Ok(home)
}

/// Whether `dir` holds a skin: laid out like a herdr home, or its immediate subfolders are (`mmux install`).
pub(crate) fn is_skin(dir: &Path) -> bool {
    installable(dir) || !installable_children(dir).is_empty()
}

/// `mmux herdr check` on a bundle folder laid out like a home (`mmux publish`): exit 0 when it loads.
pub(crate) fn check_bundle(dir: &Path) -> i32 {
    check(&Home::new(dir), &[], false)
}

/// The skin bundles under `dir` (itself, or its installable subfolders) and the capability findings of each:
/// (folder, name, findings). For `mmux update` (same capabilities as approved: no prompt) and `mmux publish`.
pub(crate) fn skin_findings(dir: &Path) -> Vec<(PathBuf, String, Vec<mmux_herdr::audit::Finding>)> {
    let dirs: Vec<PathBuf> = if installable(dir) { vec![dir.to_path_buf()] } else { installable_children(dir).into_iter().map(|k| dir.join(k)).collect() };
    dirs.into_iter()
        .map(|d| {
            let fallback = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let contents = mmux_herdr::audit::bundle::contents(&d);
            let name = mmux_herdr::audit::bundle::bundle_name(&contents, &fallback);
            let r = audit::audit_folder(&d, &name, None, "not installed yet");
            (d, name, r.findings)
        })
        .collect()
}

/// Whether the installed bundle `name` is approved (by the person; not grandfathered, pending or revoked).
pub(crate) fn skin_approved(home: &Home, name: &str) -> bool {
    mmux_herdr::audit::state::load(home.root()).ok().flatten().and_then(|st| st.bundles.get(name).map(|r| r.status == mmux_herdr::audit::state::Status::Approved)).unwrap_or(false)
}

/// Print a bundle's audit (the review `add` shows).
pub(crate) fn print_skin_audit(dir: &Path, name: &str) -> usize {
    let r = audit::audit_folder(dir, name, None, "not installed yet");
    if !r.findings.is_empty() {
        audit::print_report(&r, true);
    }
    r.findings.len()
}

/// Copies the installable parts of `src` to `dst` with its one layout renamed to `new`: `layouts/<old>.*`
/// (the JSON and its preview images), `themes/<old>.json` (a theme named like the layout belongs to it; the
/// layout's `"theme"` follows), and the `layout:<old>` section of `keys.json`.
fn renamed_copy(src: &Path, dst: &Path, new: &str) -> Result<()> {
    fn copy(from: &Path, to: &Path) -> Result<()> {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let name = e.file_name();
            if name == ".git" {
                continue;
            }
            let t = e.file_type()?;
            if t.is_dir() {
                copy(&e.path(), &to.join(&name))?;
            } else if t.is_file() {
                std::fs::copy(e.path(), to.join(&name))?;
            }
        }
        Ok(())
    }
    for e in mmux_herdr::home::ADD_ENTRIES {
        if src.join(e).is_dir() {
            copy(&src.join(e), &dst.join(e))?;
        }
    }
    if src.join("keys.json").is_file() {
        std::fs::copy(src.join("keys.json"), dst.join("keys.json"))?;
    }
    let tmp_home = Home::new(dst);
    let layouts = tmp_home.layouts();
    let old = match layouts.as_slice() {
        [one] => one.clone(),
        [] => bail!("--as: {} has no layout", src.display()),
        many => bail!("--as renames one layout; {} has {} ({})", src.display(), many.len(), many.join(", ")),
    };
    if old == new {
        return Ok(());
    }
    let ldir = dst.join("layouts");
    for e in std::fs::read_dir(&ldir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(ext) = name.strip_prefix(&format!("{old}.")) {
            std::fs::rename(e.path(), ldir.join(format!("{new}.{ext}")))?;
        }
    }
    let lpath = tmp_home.layout_path(new);
    let theme_old = tmp_home.theme_path(&old);
    if theme_old.is_file() {
        std::fs::rename(&theme_old, tmp_home.theme_path(new))?;
        if top_str(&lpath, "theme").as_deref() == Some(old.as_str()) {
            set_top_key(&lpath, "theme", Some(serde_json::Value::String(new.into())))?;
        }
    }
    let kpath = dst.join("keys.json");
    if let Ok(text) = std::fs::read_to_string(&kpath) {
        if let Ok(J { v: JV::Obj(mut members), line }) = json::parse(&text) {
            let from = format!("layout:{old}");
            if members.iter().any(|m| m.key == from) {
                for m in members.iter_mut().filter(|m| m.key == from) {
                    m.key = format!("layout:{new}");
                }
                let mut out = String::new();
                write_j(&J { line, v: JV::Obj(members) }, 0, &mut out);
                out.push('\n');
                std::fs::write(&kpath, out)?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- check

/// Everything `check` found, plus counts for the summary line.
#[derive(Default)]
struct Checked {
    diags: Vec<Diag>,
    layouts: usize,
    themes: usize,
    mods: usize,
    js: usize,
    /// Mods a layout names that the home does not have (already reported; the load's errors about them are not).
    missing: Vec<String>,
}

impl Checked {
    fn take<T>(&mut self, r: ParseResult<T>) -> Option<T> {
        match r {
            Ok(Parsed { value, warnings }) => {
                self.diags.extend(warnings);
                Some(value)
            }
            Err(ds) => {
                self.diags.extend(ds);
                None
            }
        }
    }
}

/// A `check` argument: a layout of the home, or a mod folder (`dir` on disk, `name` its folder name, `shown` how
/// its paths print).
enum Target {
    Layout(String),
    Mod {
        dir: PathBuf,
        name: String,
        shown: PathBuf,
    },
}

fn resolve_target(home: &Home, arg: &Path) -> Option<Target> {
    let s = arg.to_string_lossy();
    // a bare name is the layout when there is one, even if a mod has the same name (a layout's own mod often
    // does: office, hr808); that mod is `mods/<name>`
    if !s.contains('/') && home.layout_path(&s).is_file() {
        return Some(Target::Layout(s.into_owned()));
    }
    if let Some(l) = s
        .strip_prefix("layouts/")
        .and_then(|l| l.strip_suffix(".json"))
    {
        if home.layout_path(l).is_file() {
            return Some(Target::Layout(l.to_string()));
        }
    }
    // a folder (from here or from the home), or the name of a mod in the home
    let dir = [arg.to_path_buf(), home.root().join(arg), home.mod_dir(&s)]
        .into_iter()
        .find(|d| d.is_dir())?;
    let dir = dir.canonicalize().unwrap_or(dir);
    let root = home
        .root()
        .canonicalize()
        .unwrap_or_else(|_| home.root().to_path_buf());
    let shown = dir
        .strip_prefix(&root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| arg.to_path_buf());
    let name = dir.file_name()?.to_string_lossy().into_owned();
    Some(Target::Mod { dir, name, shown })
}

/// `mmux herdr check`: the files' syntax and formats, then a real headless load of every layout and mod
/// (`mmux_herdr::check`). Exit 1 when any error was found (or any warning, with `strict`). Diags print as
/// `file:line: level: msg`.
fn check(home: &Home, args: &[PathBuf], strict: bool) -> i32 {
    let mut c = Checked::default();
    let loader = Rc::new(mmux_herdr::js::loader::MemLoader::new());
    let mut ctx = match mmux_herdr::js::runtime::new_context(loader.clone()) {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("mmux herdr check: JS engine: {e}");
            return 1;
        }
    };
    let mut parse = |path: &Path, src: String| {
        loader.insert(path, src);
        loader.load(path, &mut ctx).err().map(|e| e.to_string())
    };
    let js: &mut JsParse<'_> = &mut parse;
    let home_mods = home.mods();
    let mut plan = CheckPlan::default();
    let mut outside: Vec<PathBuf> = Vec::new();
    // `mods/<name>` in the check's copy of the home → how it prints (a folder outside the home)
    let mut renames: Vec<(String, String)> = Vec::new();
    if args.is_empty() {
        check_home(home, &mut c, js);
        plan.layouts = home.layouts();
        plan.mods = home_mods.clone();
    } else {
        for a in args {
            match resolve_target(home, a) {
                Some(Target::Layout(name)) => {
                    let refs = check_layout(home, &name, &home_mods, &mut c);
                    plan.mods
                        .extend(refs.into_iter().filter(|m| home_mods.contains(m)));
                    plan.layouts.push(name);
                }
                Some(Target::Mod { dir, name, shown }) => {
                    check_mod(&dir, &shown, &mut c, js);
                    let in_home = shown == Path::new("mods").join(&name);
                    if !in_home {
                        outside.push(dir.clone());
                        renames.push((format!("mods/{name}"), shown.display().to_string()));
                    }
                    plan.mods.push(name);
                }
                None => c.diags.push(Diag::error(
                    a.display().to_string(),
                    "not a layout or a mod folder",
                )),
            }
        }
    }
    plan.mods.sort();
    plan.mods.dedup();

    // the real load; a file the syntax pass already failed is not reported twice
    let bad_files: std::collections::HashSet<String> = c
        .diags
        .iter()
        .filter(|d| d.is_error())
        .map(|d| d.file.clone())
        .collect();
    // a fresh engine per layout; a crash is an error line, never exit 101 (mmux_herdr::check)
    let r = load_check(home, &outside, &plan, Arc::new(MonoMeasure));
    for mut d in r.diags {
        for (from, to) in &renames {
            if let Some(rest) = d.file.strip_prefix(from.as_str()) {
                d.file = format!("{to}{rest}");
            }
        }
        let about_missing = c.missing.iter().any(|m| {
            d.msg.contains(&format!("mods/{m}/")) || d.file.starts_with(&format!("mods/{m}"))
        });
        // a parse error the syntax pass already reported (with its file and line)
        let reparsed = d.msg.starts_with("SyntaxError")
            && c.diags
                .iter()
                .any(|s| s.is_error() && d.msg.ends_with(&s.msg));
        if bad_files.contains(&d.file) || about_missing || reparsed || c.diags.contains(&d) {
            continue;
        }
        c.diags.push(d);
    }

    for d in &c.diags {
        println!("{d}");
    }
    audit::check_info(home, &plan.mods, &outside); // mod-audit: info only, never the exit code
    let errors = c.diags.iter().filter(|d| d.is_error()).count();
    let warnings = c.diags.len() - errors;
    let failed: Vec<&String> = r
        .failed_mods
        .iter()
        .filter(|m| !c.missing.contains(m))
        .collect();
    if !failed.is_empty() {
        let names: Vec<&str> = failed.iter().map(|s| s.as_str()).collect();
        eprintln!("failed to load: {}", names.join(", "));
    }
    eprintln!(
        "check: {errors} error(s), {warnings} warning(s) ({} layouts, {} themes, {} mods, {} JS files; loaded {} mods, {} frames)",
        c.layouts,
        c.themes,
        c.mods,
        c.js,
        r.loaded_mods.len(),
        r.frames
    );
    i32::from(errors > 0 || (strict && warnings > 0))
}

fn check_home(home: &Home, c: &mut Checked, js: &mut JsParse<'_>) {
    // the picked theme must be one the engine can load (same rule as `mmux herdr theme`)
    let names = theme_names(home);
    for file in [PICKS_FILE, "settings.json"] {
        let Some(t) = top_str(&home.root().join(file), "theme") else { continue };
        if !names.iter().any(|(n, _)| *n == t) {
            let have: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
            c.diags.push(Diag::error(file, format!("no theme {t:?} (have: {})", have.join(", "))));
        }
    }
    c.take(home.load_settings());
    c.take(home.load_programs());
    c.take(home.load_keys(true));
    let mods = home.mods();
    for name in home.layouts() {
        check_layout(home, &name, &mods, c);
    }
    for name in home.themes() {
        c.themes += 1;
        c.take(home.load_theme(&name));
    }
    for name in &mods {
        let rel = PathBuf::from("mods").join(name);
        check_mod(&home.mod_dir(name), &rel, c, js);
    }
}

/// One layout's format and mod references; returns the mods it names.
fn check_layout(home: &Home, name: &str, mods: &[String], c: &mut Checked) -> Vec<String> {
    c.layouts += 1;
    let Some(l) = c.take(home.load_layout(name)) else {
        return Vec::new();
    };
    let file = format!("layouts/{name}.json");
    let refs = mod_refs(&l);
    for (m, line) in &refs {
        if !mods.contains(m) && !BUILTIN_BLOCKS.contains(&m.as_str()) {
            c.diags
                .push(Diag::error(&file, format!("mod {m:?} not found in mods/")).at(*line));
            c.missing.push(m.clone());
        }
    }
    refs.into_iter().map(|(m, _)| m).collect()
}

/// Every mod a layout names, with the line it is named on (0 when the parser kept no line).
fn mod_refs(l: &Layout) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    l.root.walk(&mut |n| {
        match &n.content {
            Some(Content::Mod(m)) => out.push((m.name.clone(), n.line)),
            Some(Content::Tab { pane: Some(p), .. }) => {
                if let Some(h) = &p.header {
                    out.push((h.content.name.clone(), n.line));
                }
            }
            _ => {}
        }
        if let Some(h) = n.header.as_deref().filter(|h| *h != "tabs") {
            out.push((h.to_string(), n.line));
        }
        for f in &n.floating {
            out.push((f.content.name.clone(), f.line));
        }
    });
    if let Some(t) = &l.toast {
        out.push((t.clone(), l.root.line));
    }
    out
}

/// One mod folder's syntax: `mod.json` (if any) and every `.js` file under it (the load comes later).
fn check_mod(dir: &Path, shown: &Path, c: &mut Checked, js: &mut JsParse<'_>) {
    c.mods += 1;
    let mj = dir.join("mod.json");
    if mj.is_file() {
        let file = shown.join("mod.json").display().to_string();
        match std::fs::read_to_string(&mj) {
            Ok(text) => {
                c.take(modjson::parse(&file, &text));
            }
            Err(e) => c.diags.push(Diag::error(file, format!("cannot read: {e}"))),
        }
    }
    let mut files = Vec::new();
    js_files(dir, &mut files);
    for f in files {
        c.js += 1;
        let rel = f.strip_prefix(dir).unwrap_or(&f);
        let file = shown.join(rel).display().to_string();
        if let Some(d) = js_diag(js, &f, &file) {
            c.diags.push(d);
        }
    }
}

fn js_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            js_files(&p, out);
        } else if meta.is_file() && p.extension().is_some_and(|e| e == "js" || e == "mjs") {
            out.push(p);
        }
    }
}

/// Parses one ES module with Boa (syntax only; imports are not resolved or run): `(path, source)` → the error
/// text, `None` when it parses. A closure because the Boa `Context` type is not nameable from this crate.
type JsParse<'a> = dyn FnMut(&Path, String) -> Option<String> + 'a;

/// Reads and parses one JS file; `file` is how the path is shown.
fn js_diag(parse: &mut JsParse<'_>, path: &Path, file: &str) -> Option<Diag> {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return Some(Diag::error(file, format!("cannot read: {e}"))),
    };
    let last_line = src.lines().count().max(1) as u32;
    let msg = parse(path, src)?;
    let mut d = Diag::error(file, strip_location(&msg));
    // Boa reports an unexpected end of input without a position: it is at the end of the file
    d.line = line_of(&msg).or_else(|| msg.contains("abrupt end").then_some(last_line));
    Some(d)
}

/// `… at line 3, col 7` / `…:3:7` → 3.
fn line_of(msg: &str) -> Option<u32> {
    if let Some(i) = msg.find("line ") {
        let n: String = msg[i + 5..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        return n.parse().ok();
    }
    None
}

fn strip_location(msg: &str) -> String {
    let first = msg.lines().next().unwrap_or(msg).trim();
    let first = first.strip_suffix(" (native)").unwrap_or(first);
    match first.rfind(" at line ") {
        Some(i) => first[..i].to_string(),
        None => first.to_string(),
    }
}

// ---------------------------------------------------------------- JSON edits that keep the file's order

/// Sets (or with `None` removes) a top-level key of a JSON object file, keeping every other member and the
/// member order (serde_json here has no `preserve_order`). A missing file starts as `{}`. Atomic write.
fn set_top_key(path: &Path, key: &str, value: Option<serde_json::Value>) -> Result<()> {
    let mut members = match std::fs::read_to_string(path) {
        Ok(text) => match json::parse(&text) {
            Ok(J { v: JV::Obj(m), .. }) => m,
            Ok(_) => bail!("{}: not a JSON object; fix it first", path.display()),
            Err(e) => bail!("{}:{}: {}; fix it first", path.display(), e.line, e.msg),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    match value {
        None => members.retain(|m| m.key != key),
        Some(v) => {
            // replaces every copy of the key (the last was the effective one) at the first one's place
            let at = members
                .iter()
                .position(|m| m.key == key)
                .unwrap_or(members.len());
            members.retain(|m| m.key != key);
            members.insert(
                at,
                Member {
                    key: key.into(),
                    line: 0,
                    value: to_j(&v),
                },
            );
        }
    }
    let mut out = String::new();
    write_j(
        &J {
            line: 0,
            v: JV::Obj(members),
        },
        0,
        &mut out,
    );
    out.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, out).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn to_j(v: &serde_json::Value) -> J {
    use serde_json::Value as V;
    let v = match v {
        V::Null => JV::Null,
        V::Bool(b) => JV::Bool(*b),
        V::Number(n) => JV::Num(n.clone()),
        V::String(s) => JV::Str(s.clone()),
        V::Array(a) => JV::Arr(a.iter().map(to_j).collect()),
        V::Object(o) => JV::Obj(
            o.iter()
                .map(|(k, v)| Member {
                    key: k.clone(),
                    line: 0,
                    value: to_j(v),
                })
                .collect(),
        ),
    };
    J { line: 0, v }
}

/// Pretty JSON, two-space indent.
fn write_j(j: &J, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match &j.v {
        JV::Null => out.push_str("null"),
        JV::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JV::Num(n) => out.push_str(&n.to_string()),
        JV::Str(s) => out.push_str(&serde_json::to_string(s).expect("strings serialize")),
        JV::Arr(a) if a.is_empty() => out.push_str("[]"),
        JV::Arr(a) => {
            out.push_str("[\n");
            for (i, e) in a.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                write_j(e, indent + 1, out);
                out.push_str(if i + 1 < a.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push(']');
        }
        JV::Obj(m) if m.is_empty() => out.push_str("{}"),
        JV::Obj(m) => {
            out.push_str("{\n");
            for (i, e) in m.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&serde_json::to_string(&e.key).expect("strings serialize"));
                out.push_str(": ");
                write_j(&e.value, indent + 1, out);
                out.push_str(if i + 1 < m.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
    }
}
