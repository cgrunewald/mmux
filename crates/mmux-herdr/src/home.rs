//! herdr home dir (`~/.config/mmux/herdr/`, `MMUX_HERDR_HOME` overrides), laid out like herdr-app's home.
//!
//! - Listing: [`Home::layouts`], [`Home::themes`], [`Home::mods`] (sorted names; hidden entries skipped).
//! - Loading: `load_*` read + parse a file; diagnostics carry the path relative to the home.
//! - [`Home::import_from`]: copy a herdr-app home in once (layouts, mods, themes, icons, fonts, settings, keys,
//!   programs; never `.state`). Identical files are skipped, so it is idempotent; a different existing file is a
//!   conflict and nothing is copied unless `force`.
//! - [`Home::add`]: install a shared layout/mod folder (a cloned repo): its `layouts/`, `mods/`, `themes/` are
//!   copied in (RECIPE.md, preview, README stay out), same conflict rule. A `keys.json` fragment is merged into the
//!   home's `keys.json`: new sections and keys are added; a key already bound to something else is kept and
//!   reported (AG:686-687 "ask before replacing"), or replaced with `force`.
//!
//! Symlinks are never followed or copied (reported as skipped). `.git`, `.state` and `.DS_Store` are skipped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::formats::json::{self, J, JV};
use crate::formats::{keys, layout, modjson, programs, settings, theme, ParseResult};
use crate::types::Diag;

/// Env var that overrides the home root. Tests always set it (never touch the real `~/.config`).
pub const HOME_ENV: &str = "MMUX_HERDR_HOME";

/// What `import_from` copies from a herdr-app home (top-level entries).
pub const IMPORT_ENTRIES: &[&str] = &[
    "layouts",
    "mods",
    "themes",
    "icons",
    "fonts",
    "settings.json",
    "keys.json",
    "keys.macos.json",
    "programs.json",
];

/// What `add` copies from a shared layout/mod folder.
pub const ADD_ENTRIES: &[&str] = &["layouts", "mods", "themes"];

const SKIP_NAMES: &[&str] = &[".state", ".git", ".DS_Store"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    root: PathBuf,
}

/// What a copy did; paths are relative to the home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyReport {
    /// New files written.
    pub copied: Vec<PathBuf>,
    /// Existing files with the same bytes (nothing to do).
    pub unchanged: Vec<PathBuf>,
    /// Existing different files replaced (only with `force`).
    pub overwritten: Vec<PathBuf>,
    /// Symlinks and other non-regular files left out.
    pub skipped: Vec<PathBuf>,
    /// keys.json fragment: `(section, keystroke)` added to the home's keys.json.
    pub keys_added: Vec<(String, String)>,
    /// keys.json fragment: `(section, keystroke)` already bound differently; kept unless `force`.
    pub keys_conflicts: Vec<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    #[error("{0}: not a folder")]
    NotADir(PathBuf),
    #[error("{0}: nothing to install (no layouts/, mods/ or themes/)")]
    NothingToAdd(PathBuf),
    #[error("would overwrite {} file(s) that differ (use force): {}", .0.len(), list(.0))]
    Conflicts(Vec<PathBuf>),
    #[error("{path}: {err}")]
    Io { path: PathBuf, err: io::Error },
    #[error("{0}")]
    Parse(Diag),
}

fn list(p: &[PathBuf]) -> String {
    p.iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> HomeError + '_ {
    move |err| HomeError::Io {
        path: path.to_path_buf(),
        err,
    }
}

impl Home {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Home { root: root.into() }
    }

    /// `$MMUX_HERDR_HOME`, else `$HOME/.config/mmux/herdr`. `None` when neither is set.
    pub fn from_env() -> Option<Self> {
        if let Some(p) = std::env::var_os(HOME_ENV).filter(|p| !p.is_empty()) {
            return Some(Home::new(p));
        }
        let home = std::env::var_os("HOME").filter(|p| !p.is_empty())?;
        Some(Home::new(PathBuf::from(home).join(".config/mmux/herdr")))
    }

    /// herdr-app's home: `$HERDR_APP_HOME`, else `$HOME/.config/herdr-app` (the default `import_from` source).
    pub fn herdr_app_home() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("HERDR_APP_HOME").filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(p));
        }
        let home = std::env::var_os("HOME").filter(|p| !p.is_empty())?;
        Some(PathBuf::from(home).join(".config/herdr-app"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn layouts_dir(&self) -> PathBuf {
        self.root.join("layouts")
    }
    pub fn themes_dir(&self) -> PathBuf {
        self.root.join("themes")
    }
    pub fn mods_dir(&self) -> PathBuf {
        self.root.join("mods")
    }
    pub fn layout_path(&self, name: &str) -> PathBuf {
        self.layouts_dir().join(format!("{name}.json"))
    }
    pub fn theme_path(&self, name: &str) -> PathBuf {
        self.themes_dir().join(format!("{name}.json"))
    }
    pub fn mod_dir(&self, name: &str) -> PathBuf {
        self.mods_dir().join(name)
    }

    /// Names of `layouts/*.json`, sorted.
    pub fn layouts(&self) -> Vec<String> {
        json_names(&self.layouts_dir())
    }

    /// Names of `themes/*.json`, sorted (the built-in presets are not files and are not listed).
    pub fn themes(&self) -> Vec<String> {
        json_names(&self.themes_dir())
    }

    /// Folders under `mods/` holding a `mod.json`, `main.js` or `link.js`, sorted.
    pub fn mods(&self) -> Vec<String> {
        let mut out: Vec<String> = read_dir_names(&self.mods_dir())
            .into_iter()
            .filter(|n| {
                let d = self.mod_dir(n);
                d.is_dir()
                    && ["mod.json", "main.js", "link.js"]
                        .iter()
                        .any(|f| d.join(f).is_file())
            })
            .collect();
        out.sort();
        out
    }

    fn load<T>(&self, rel: &str, parse: fn(&str, &str) -> ParseResult<T>) -> ParseResult<T> {
        let path = self.root.join(rel);
        match fs::read_to_string(&path) {
            Ok(text) => parse(rel, &text),
            Err(e) => Err(vec![Diag::error(rel, format!("cannot read: {e}"))]),
        }
    }

    pub fn load_layout(&self, name: &str) -> ParseResult<layout::Layout> {
        self.load(&format!("layouts/{name}.json"), layout::parse)
    }
    pub fn load_theme(&self, name: &str) -> ParseResult<theme::ThemeFile> {
        self.load(&format!("themes/{name}.json"), theme::parse)
    }
    /// A mod folder without `mod.json` gets the defaults (`place: none`).
    pub fn load_mod_json(&self, name: &str) -> ParseResult<modjson::ModJson> {
        let rel = format!("mods/{name}/mod.json");
        if !self.root.join(&rel).exists() && self.mod_dir(name).is_dir() {
            return Ok(crate::formats::Parsed {
                value: modjson::ModJson::default(),
                warnings: Vec::new(),
            });
        }
        self.load(&rel, modjson::parse)
    }
    /// Missing file = defaults.
    pub fn load_settings(&self) -> ParseResult<settings::Settings> {
        self.load_optional("settings.json", settings::parse)
    }
    /// Missing file = no table (the built-in table is the app's).
    pub fn load_programs(&self) -> ParseResult<programs::ProgramsFile> {
        self.load_optional("programs.json", programs::parse)
    }
    /// `keys.json`, then (when `macos`) `keys.macos.json` merged over it. Missing files = empty.
    pub fn load_keys(&self, macos: bool) -> ParseResult<keys::KeysFile> {
        let mut base = self.load_optional("keys.json", keys::parse)?;
        if macos {
            let top = self.load_optional("keys.macos.json", keys::parse)?;
            base.value.merge(&top.value);
            base.warnings.extend(top.warnings);
        }
        Ok(base)
    }

    fn load_optional<T: Default>(
        &self,
        rel: &str,
        parse: fn(&str, &str) -> ParseResult<T>,
    ) -> ParseResult<T> {
        if !self.root.join(rel).exists() {
            return Ok(crate::formats::Parsed {
                value: T::default(),
                warnings: Vec::new(),
            });
        }
        self.load(rel, parse)
    }

    /// Copies a herdr-app home in (see module docs). Refuses (copying nothing) when a file differs, unless `force`.
    pub fn import_from(&self, src: &Path, force: bool) -> Result<CopyReport, HomeError> {
        if !src.is_dir() {
            return Err(HomeError::NotADir(src.to_path_buf()));
        }
        let plan = plan_copy(src, &self.root, IMPORT_ENTRIES)?;
        apply(plan, force)
    }

    /// Installs a shared layout/mod folder (see module docs).
    pub fn add(&self, src: &Path, force: bool) -> Result<CopyReport, HomeError> {
        if !src.is_dir() {
            return Err(HomeError::NotADir(src.to_path_buf()));
        }
        let has_any = ADD_ENTRIES.iter().any(|e| src.join(e).is_dir());
        let keys_src = src.join("keys.json");
        if !has_any && !keys_src.is_file() {
            return Err(HomeError::NothingToAdd(src.to_path_buf()));
        }
        // Parse the keys fragment before copying anything, so a bad fragment leaves the home untouched.
        let fragment = if keys_src.is_file() {
            let text = fs::read_to_string(&keys_src).map_err(io_err(&keys_src))?;
            if let Err(d) = keys::parse("keys.json", &text) {
                return Err(HomeError::Parse(
                    d.into_iter().find(Diag::is_error).expect("an error"),
                ));
            }
            Some(json::parse(&text).expect("parsed above"))
        } else {
            None
        };
        let plan = plan_copy(src, &self.root, ADD_ENTRIES)?;
        let mut report = apply(plan, force)?;
        if let Some(frag) = fragment {
            self.merge_keys(&frag, force, &mut report)?;
        }
        Ok(report)
    }

    /// Merges a keys.json fragment into the home's keys.json (written in file order, 2-space indent).
    fn merge_keys(&self, frag: &J, force: bool, report: &mut CopyReport) -> Result<(), HomeError> {
        let path = self.root.join("keys.json");
        let mut doc = if path.is_file() {
            let text = fs::read_to_string(&path).map_err(io_err(&path))?;
            if let Err(d) = keys::parse("keys.json", &text) {
                return Err(HomeError::Parse(
                    d.into_iter().find(Diag::is_error).expect("an error"),
                ));
            }
            json::parse(&text).expect("parsed above")
        } else {
            J {
                line: 1,
                v: JV::Obj(Vec::new()),
            }
        };
        let JV::Obj(sections) = &mut doc.v else {
            unreachable!("keys.json parsed as an object")
        };
        let mut changed = false;
        for fs_ in frag.members().unwrap_or_default() {
            let Some(fkeys) = fs_.value.members() else {
                continue;
            };
            let idx = match sections.iter().position(|s| s.key == fs_.key) {
                Some(i) => i,
                None => {
                    sections.push(json::Member {
                        key: fs_.key.clone(),
                        line: 0,
                        value: J {
                            line: 0,
                            v: JV::Obj(Vec::new()),
                        },
                    });
                    sections.len() - 1
                }
            };
            let JV::Obj(bindings) = &mut sections[idx].value.v else {
                continue;
            };
            for fk in fkeys {
                match bindings.iter_mut().rev().find(|b| b.key == fk.key) {
                    Some(b) if b.value.to_value() == fk.value.to_value() => {}
                    Some(b) => {
                        report
                            .keys_conflicts
                            .push((fs_.key.clone(), fk.key.clone()));
                        if force {
                            b.value = fk.value.clone();
                            changed = true;
                        }
                    }
                    None => {
                        bindings.push(fk.clone());
                        report.keys_added.push((fs_.key.clone(), fk.key.clone()));
                        changed = true;
                    }
                }
            }
        }
        if changed {
            let mut out = String::new();
            write_json(&doc, 0, &mut out);
            out.push('\n');
            write_atomic(&path, out.as_bytes())?;
        }
        Ok(())
    }
}

fn read_dir_names(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect()
}

fn json_names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = read_dir_names(dir)
        .into_iter()
        .filter(|n| dir.join(n).is_file())
        .filter_map(|n| n.strip_suffix(".json").map(str::to_string))
        .filter(|n| !n.is_empty())
        .collect();
    out.sort();
    out
}

struct Plan {
    /// (source, destination, path relative to the destination root)
    files: Vec<(PathBuf, PathBuf, PathBuf)>,
    skipped: Vec<PathBuf>,
}

fn plan_copy(src: &Path, dst_root: &Path, entries: &[&str]) -> Result<Plan, HomeError> {
    let mut plan = Plan {
        files: Vec::new(),
        skipped: Vec::new(),
    };
    for e in entries {
        walk(&src.join(e), Path::new(e), dst_root, &mut plan)?;
    }
    Ok(plan)
}

fn walk(src: &Path, rel: &Path, dst_root: &Path, plan: &mut Plan) -> Result<(), HomeError> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(src)(e)),
    };
    if rel
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| SKIP_NAMES.contains(&n))
    {
        return Ok(());
    }
    if meta.is_dir() {
        let mut names: Vec<_> = fs::read_dir(src)
            .map_err(io_err(src))?
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for n in names {
            walk(&src.join(&n), &rel.join(&n), dst_root, plan)?;
        }
    } else if meta.is_file() {
        plan.files
            .push((src.to_path_buf(), dst_root.join(rel), rel.to_path_buf()));
    } else {
        plan.skipped.push(rel.to_path_buf());
    }
    Ok(())
}

fn apply(plan: Plan, force: bool) -> Result<CopyReport, HomeError> {
    let mut report = CopyReport {
        skipped: plan.skipped,
        ..CopyReport::default()
    };
    let mut todo = Vec::new();
    let mut conflicts = Vec::new();
    for (src, dst, rel) in plan.files {
        match fs::symlink_metadata(&dst) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => todo.push((src, dst, rel, false)),
            Err(e) => return Err(io_err(&dst)(e)),
            Ok(m) if m.is_file() => {
                let a = fs::read(&src).map_err(io_err(&src))?;
                let b = fs::read(&dst).map_err(io_err(&dst))?;
                if a == b {
                    report.unchanged.push(rel);
                } else {
                    conflicts.push(rel.clone());
                    todo.push((src, dst, rel, true));
                }
            }
            Ok(_) => conflicts.push(rel), // a folder or link where a file goes: never replaced
        }
    }
    let blocked = conflicts.iter().any(|c| !todo.iter().any(|t| &t.2 == c));
    if (!conflicts.is_empty() && !force) || blocked {
        return Err(HomeError::Conflicts(conflicts));
    }
    for (src, dst, rel, existed) in todo {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let bytes = fs::read(&src).map_err(io_err(&src))?;
        write_atomic(&dst, &bytes)?;
        if existed {
            report.overwritten.push(rel);
        } else {
            report.copied.push(rel);
        }
    }
    Ok(report)
}

/// Write to a temp file beside `path`, then rename over it.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), HomeError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(io_err(&tmp))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io_err(path)(e)
    })
}

/// Pretty JSON keeping member order (2-space indent).
fn write_json(j: &J, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match &j.v {
        JV::Obj(m) if m.is_empty() => out.push_str("{}"),
        JV::Obj(m) => {
            out.push_str("{\n");
            for (i, e) in m.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&serde_json::Value::String(e.key.clone()).to_string());
                out.push_str(": ");
                write_json(&e.value, indent + 1, out);
                if i + 1 < m.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
        JV::Arr(a) if a.is_empty() => out.push_str("[]"),
        JV::Arr(a) => {
            out.push_str("[\n");
            for (i, e) in a.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                write_json(e, indent + 1, out);
                if i + 1 < a.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(indent));
            out.push(']');
        }
        _ => out.push_str(&j.to_value().to_string()),
    }
}
