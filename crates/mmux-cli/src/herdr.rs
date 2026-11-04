//! `mmux herdr …`: the herdr home from the command line (h15).
//!
//! ```text
//! mmux herdr list                         layouts, themes, mods in the home (* = in use)
//! mmux herdr use <layout|off>             pick the layout the app shows (shared.json "layout")
//! mmux herdr theme <name>                 pick the theme (settings.json "theme"): a themes/ file or a built-in
//! mmux herdr import [--force] [--from D]  copy a herdr-app home in (default $HERDR_APP_HOME or ~/.config/herdr-app)
//! mmux herdr add <git-url|owner/repo|dir> [--force]   install a shared layout (owner/repo = GitHub)
//! mmux herdr check [mod folder…]          parse every file (and every mod's JS) headless; exit 1 on errors
//! mmux herdr seed                         write the shipped defaults (every command but check does this first)
//! ```
//!
//! The home is `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`. Seeding never overwrites a file (see
//! `crates/mmux-herdr/defaults/seed.rs`). `check` never writes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Parser, Subcommand};
use mmux_herdr::formats::json::{self, Member, J, JV};
use mmux_herdr::formats::layout::{Content, Layout};
use mmux_herdr::formats::{modjson, ParseResult, Parsed};
use mmux_herdr::home::HomeError;
use mmux_herdr::layout::builtin::BUILTIN_BLOCKS;
use mmux_herdr::{Diag, Home};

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
    /// Layouts, themes and mods in the home (* = in use).
    List,
    /// Show this layout (`off` = mmux's own UI).
    Use { layout: String },
    /// Use this theme (a themes/<name>.json or a built-in mmux theme).
    Theme { name: String },
    /// Copy a herdr-app home in (layouts, mods, themes, icons, fonts, settings, keys, programs).
    Import {
        /// Replace files that differ.
        #[arg(long)]
        force: bool,
        /// herdr-app home (default $HERDR_APP_HOME, else ~/.config/herdr-app).
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Install a shared layout: a git URL, owner/repo (GitHub) or a local folder.
    Add {
        source: String,
        /// Replace files (and key bindings) that differ.
        #[arg(long)]
        force: bool,
    },
    /// Parse every layout, theme, mod, settings, keys and programs file; exit 1 on errors.
    Check {
        /// Only these mod folders (default: the whole home).
        mods: Vec<PathBuf>,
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
        HerdrCmd::Check { mods } => return Ok(check(&home, &mods)),
        HerdrCmd::Import { force, from } => return import(&home, force, from),
        _ => {}
    }
    let seeded = seed(&home)?;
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
        HerdrCmd::List => list(&home),
        HerdrCmd::Use { layout } => use_layout(&home, &layout),
        HerdrCmd::Theme { name } => theme(&home, &name),
        HerdrCmd::Add { source, force } => add(&home, &source, force),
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

/// `shared.json` "layout": the layout the app shows.
fn current_layout(home: &Home) -> Option<String> {
    top_str(&home.root().join("shared.json"), "layout")
}

/// `settings.json` "theme" (a plain name only).
fn current_theme(home: &Home) -> Option<String> {
    top_str(&home.root().join("settings.json"), "theme")
}

fn top_str(path: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    json::parse(&text)
        .ok()?
        .get(key)?
        .as_str()
        .map(str::to_owned)
}

fn list(home: &Home) -> Result<i32> {
    let mark = |cur: &Option<String>, n: &str| if cur.as_deref() == Some(n) { "*" } else { " " };
    println!("home {}", home.root().display());
    let layout = current_layout(home);
    println!(
        "layouts{}",
        if layout.is_none() {
            " (none in use: mmux's own UI)"
        } else {
            ""
        }
    );
    for l in home.layouts() {
        println!("  {} {l}", mark(&layout, &l));
    }
    let theme = current_theme(home);
    println!("themes");
    for t in home.themes() {
        println!("  {} {t}", mark(&theme, &t));
    }
    for t in mmux_model::theme::BUILTIN_THEMES {
        println!("  {} {t} (built-in)", mark(&theme, t));
    }
    println!("mods");
    for m in home.mods() {
        println!("    {m}");
    }
    Ok(0)
}

fn print_diags(ds: &[Diag]) {
    for d in ds {
        eprintln!("{d}");
    }
}

fn use_layout(home: &Home, name: &str) -> Result<i32> {
    let path = home.root().join("shared.json");
    if name == "off" {
        set_top_key(&path, "layout", None)?;
        println!("layout off (mmux's own UI)");
        return Ok(0);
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
    set_top_key(
        &path,
        "layout",
        Some(serde_json::Value::String(name.into())),
    )?;
    println!("layout {name}");
    Ok(0)
}

fn theme(home: &Home, name: &str) -> Result<i32> {
    let builtin = mmux_model::theme::BUILTIN_THEMES.contains(&name);
    if home.theme_path(name).is_file() {
        match home.load_theme(name) {
            Ok(p) => print_diags(&p.warnings),
            Err(ds) => {
                print_diags(&ds);
                eprintln!("themes/{name}.json has errors; not switching");
                return Ok(1);
            }
        }
    } else if !builtin {
        let mut have = home.themes();
        have.extend(
            mmux_model::theme::BUILTIN_THEMES
                .iter()
                .map(|s| s.to_string()),
        );
        bail!("no theme {name:?} (have: {})", have.join(", "));
    }
    set_top_key(
        &home.root().join("settings.json"),
        "theme",
        Some(serde_json::Value::String(name.into())),
    )?;
    println!("theme {name}");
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
fn import(home: &Home, force: bool, from: Option<PathBuf>) -> Result<i32> {
    let src = from
        .or_else(Home::herdr_app_home)
        .ok_or_else(|| anyhow!("no herdr-app home: pass --from or set HERDR_APP_HOME"))?;
    let code = copy_result(
        &format!("import {}", src.display()),
        home.import_from(&src, force),
    )?;
    seed(home)?;
    Ok(code)
}

/// `owner/repo` → the GitHub URL; a URL (or `user@host:path`) stays as it is.
pub fn git_url(source: &str) -> String {
    let parts: Vec<&str> = source.split('/').collect();
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    if parts.len() == 2
        && !source.contains(':')
        && parts.iter().all(|p| plain(p))
        && !source.starts_with('.')
    {
        format!("https://github.com/{source}")
    } else {
        source.to_string()
    }
}

/// A temp folder removed on drop.
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn add(home: &Home, source: &str, force: bool) -> Result<i32> {
    let local = Path::new(source);
    if local.is_dir() {
        return copy_result(&format!("add {source}"), home.add(local, force));
    }
    let url = git_url(source);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = TempDir(
        std::env::temp_dir().join(format!("mmux-herdr-add-{}-{nanos}", std::process::id())),
    );
    std::fs::create_dir_all(&tmp.0).with_context(|| format!("creating {}", tmp.0.display()))?;
    let dest = tmp.0.join("repo");
    let out = Command::new("git")
        .args(["clone", "--depth", "1", "--quiet", "--", &url])
        .arg(&dest)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("running git (is it installed?)")?;
    if !out.status.success() {
        bail!(
            "git clone {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let code = copy_result(&format!("add {url}"), home.add(&dest, force))?;
    if code == 0 {
        println!("layouts now: {}", home.layouts().join(", "));
    }
    Ok(code)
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

/// `mmux herdr check`: exit 1 when any error was found. Diags print as `file:line: level: msg`.
fn check(home: &Home, mods: &[PathBuf]) -> i32 {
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
    if mods.is_empty() {
        check_home(home, &mut c, js);
    } else {
        for m in mods {
            // a folder (from here or from the home), or the name of a mod in the home
            let dir = [
                m.clone(),
                home.root().join(m),
                home.mod_dir(&m.to_string_lossy()),
            ]
            .into_iter()
            .find(|d| d.is_dir())
            .unwrap_or_else(|| m.clone());
            if !dir.is_dir() {
                c.diags
                    .push(Diag::error(m.display().to_string(), "not a mod folder"));
                continue;
            }
            let shown = dir
                .strip_prefix(home.root())
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| dir.clone());
            check_mod(&dir, &shown, &mut c, js);
        }
    }
    for d in &c.diags {
        println!("{d}");
    }
    let errors = c.diags.iter().filter(|d| d.is_error()).count();
    let warnings = c.diags.len() - errors;
    eprintln!(
        "check: {errors} error(s), {warnings} warning(s) ({} layouts, {} themes, {} mods, {} JS files)",
        c.layouts, c.themes, c.mods, c.js
    );
    i32::from(errors > 0)
}

fn check_home(home: &Home, c: &mut Checked, js: &mut JsParse<'_>) {
    c.take(home.load_settings());
    c.take(home.load_programs());
    c.take(home.load_keys(true));
    let mods = home.mods();
    for name in home.layouts() {
        c.layouts += 1;
        if let Some(l) = c.take(home.load_layout(&name)) {
            let file = format!("layouts/{name}.json");
            for (m, line) in mod_refs(&l) {
                if !mods.contains(&m) && !BUILTIN_BLOCKS.contains(&m.as_str()) {
                    c.diags
                        .push(Diag::error(&file, format!("mod {m:?} not found in mods/")).at(line));
                }
            }
        }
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

/// One mod folder: `mod.json` (if any) and every `.js` file under it.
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
    // TODO(h05/h06/h09): a full load, like herdr-app check — `mmux_herdr::js::runtime::Runtime::new(home)` +
    // `load_mod(name)` + `open` + one `render` with `checking() === true` — once the `gpui-kit`, `gpui-base` and
    // `herdr` native modules are registered (today a real mod's imports cannot resolve). Until then: syntax only.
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
