//! Skins: installed herdr bundles that can be turned off and on, removed to a trash and brought back.
//!
//! ```text
//!  skin = a bundle of .state/approvals.json (what one `add` installed, or a grandfathered layout + the mods it
//!         names): its layouts, its mods, its themes (+ themes/<layout>.json)
//!       | a layout no bundle lists (hand-made, or mmux's own seeded `mmux`: first-party): that layout + its theme
//!
//!  .state/skins.json   {"version": 1, "disabled": {"<skin>": {"at": <unix s>}}}   absent = every skin on
//!        │ (merge-on-write: re-read under a lock, change one skin, atomic rename; other keys kept)
//!        ▼
//!  hidden(): a disabled skin's layouts, + its mods / themes that no enabled skin uses
//!        ├─ engine: Runtime::open refuses those mods, Engine::set_layout refuses those layouts,
//!        │          herdr `layouts()` leaves them out
//!        ├─ CLI: `use` / `theme` refuse them, `list` marks them ○
//!        └─ app: palette rows (`herdr enable <skin>` instead of `herdr layout <skin>`)
//!
//!  rm: plan_remove() → files the skin alone uses → .trash/<skin>-<UTC stamp>/ (same relative paths) + skin.json
//!      (files, kept, approval record, enabled) ; restore: the latest trashed copy back, approval record back
//! ```
//!
//! Turning a skin off never touches its approval (`.state/approvals.json`): on again = approved again, as long
//! as its files hash the same.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::api::shared::atomic_write;
use crate::audit::bundle;
use crate::audit::state::{self as approvals, BundleRec, State};

/// The on/off store, next to the approvals.
pub const FILE: &str = ".state/skins.json";
/// Where `rm` moves a skin's files.
pub const TRASH: &str = ".trash";
/// A trashed skin's manifest (inside its trash folder).
pub const MANIFEST: &str = "skin.json";
pub const VERSION: u32 = 1;

// ---------------------------------------------------------------------------------------------- on / off

pub fn path(root: &Path) -> PathBuf {
    root.join(FILE)
}

/// The file's object: missing = empty; a file that is not a JSON object = `Err`.
fn read_obj(p: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(_) => Err(format!("{}: not a JSON object", p.display())),
            Err(e) => Err(format!("{}: {e}", p.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// The disabled skins. A file that does not parse is an error (callers: the CLI fails, the engine keeps every
/// skin on).
pub fn disabled(root: &Path) -> Result<BTreeSet<String>, String> {
    let m = read_obj(&path(root))?;
    Ok(m.get("disabled")
        .and_then(Value::as_object)
        .map(|d| d.keys().cloned().collect())
        .unwrap_or_default())
}

/// A lock file held while one writer re-reads and rewrites the store (two `mmux herdr disable` at once, or the
/// CLI and the app). Stale after [`LOCK_STALE`] (a writer that died).
struct Lock(PathBuf);
const LOCK_STALE: Duration = Duration::from_secs(10);
const LOCK_WAIT: Duration = Duration::from_secs(3);

impl Lock {
    fn take(store: &Path) -> Result<Lock, String> {
        let p = store.with_extension("json.lock");
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let end = Instant::now() + LOCK_WAIT;
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
            {
                Ok(_) => return Ok(Lock(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age > LOCK_STALE);
                    if stale {
                        tracing::debug!(target: "mmux_herdr", lock = %p.display(), "skins store: removing a stale lock");
                        let _ = std::fs::remove_file(&p);
                        continue;
                    }
                    if Instant::now() > end {
                        return Err(format!("{} is held by another writer", p.display()));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(format!("{}: {e}", p.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Turns `skin` on or off. Re-reads the file under a lock and changes only this skin's entry (another writer's
/// skins and any other key are kept); atomic write. Returns whether anything changed.
pub fn set_enabled(root: &Path, skin: &str, on: bool) -> Result<bool, String> {
    let p = path(root);
    let _lock = Lock::take(&p)?;
    let mut m = read_obj(&p)?;
    let had = m
        .get("disabled")
        .and_then(Value::as_object)
        .is_some_and(|d| d.contains_key(skin));
    if had != on {
        return Ok(false);
    }
    m.insert("version".into(), json!(VERSION));
    let d = m
        .entry("disabled")
        .or_insert_with(|| Value::Object(Map::new()));
    if !d.is_object() {
        *d = Value::Object(Map::new());
    }
    let d = d.as_object_mut().expect("an object");
    if on {
        d.remove(skin);
    } else {
        d.insert(skin.into(), json!({ "at": approvals::now_secs() }));
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(m)).map_err(|e| e.to_string())?;
    text.push('\n');
    atomic_write(&p, text.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))?;
    tracing::info!(target: "mmux_herdr", skin, on, "skin turned {}", if on { "on" } else { "off" });
    Ok(true)
}

// ---------------------------------------------------------------------------------------------- skins

/// One installed skin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skin {
    pub name: String,
    pub layouts: Vec<String>,
    pub mods: Vec<String>,
    pub themes: Vec<String>,
    /// Has a record in `.state/approvals.json` (else a layout no bundle lists).
    pub bundle: bool,
    /// mmux's own seeded layout (`mmux`): can be turned off, not removed.
    pub first_party: bool,
    pub enabled: bool,
}

/// Every skin in the home: the approvals store's bundles (what exists of them now), then layouts no bundle
/// lists. `seeded_layouts`: the layouts mmux seeds (first-party).
pub fn skins(
    root: &Path,
    st: &State,
    disabled: &BTreeSet<String>,
    seeded_layouts: &[String],
) -> Vec<Skin> {
    let c = bundle::contents(root);
    let has_layout = |l: &String| c.layouts.contains(l);
    let has_theme = |t: &String| c.themes.contains(t);
    let mut out: Vec<Skin> = Vec::new();
    let mut claimed_layouts: BTreeSet<String> = BTreeSet::new();
    let mut claimed_themes: BTreeSet<String> = BTreeSet::new();
    for (name, rec) in &st.bundles {
        let layouts: Vec<String> = rec
            .layouts
            .iter()
            .filter(|l| has_layout(l))
            .cloned()
            .collect();
        let mods: Vec<String> = rec
            .mods
            .keys()
            .filter(|m| root.join("mods").join(m).is_dir())
            .cloned()
            .collect();
        let mut themes: BTreeSet<String> = rec
            .themes
            .iter()
            .filter(|t| has_theme(t))
            .cloned()
            .collect();
        // a theme named like one of its layouts belongs to it (`add --as` renames them together)
        themes.extend(layouts.iter().filter(|l| has_theme(l)).cloned());
        if layouts.is_empty() && mods.is_empty() && themes.is_empty() {
            continue;
        }
        claimed_layouts.extend(layouts.iter().cloned());
        out.push(Skin {
            name: name.clone(),
            layouts,
            mods,
            themes: themes.into_iter().collect(),
            bundle: true,
            first_party: false,
            enabled: !disabled.contains(name),
        });
    }
    for s in &out {
        claimed_themes.extend(s.themes.iter().cloned());
    }
    for l in &c.layouts {
        if claimed_layouts.contains(l) || out.iter().any(|s| &s.name == l) {
            continue;
        }
        let themes = if has_theme(l) && !claimed_themes.contains(l) {
            vec![l.clone()]
        } else {
            Vec::new()
        };
        out.push(Skin {
            name: l.clone(),
            layouts: vec![l.clone()],
            mods: Vec::new(),
            themes,
            bundle: false,
            first_party: seeded_layouts.contains(l),
            enabled: !disabled.contains(l),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The layouts mmux seeds, from a seed file list (`seed.rs` `FILES`).
pub fn seeded_layouts(files: &[(&str, &[u8])]) -> Vec<String> {
    files
        .iter()
        .filter_map(|(p, _)| p.strip_prefix("layouts/")?.strip_suffix(".json"))
        .filter(|n| !n.contains('/'))
        .map(str::to_string)
        .collect()
}

/// The skin `arg` names. The rule `mmux herdr check` uses: a bare name is the layout when there is one (even
/// if a mod has the same name), then a skin of that name, then the skin that owns a mod of that name;
/// `layouts/<n>[.json]`, `mods/<n>` and `themes/<n>[.json]` say which.
pub fn resolve<'a>(skins: &'a [Skin], arg: &str) -> Result<&'a Skin, String> {
    let arg = arg.trim_end_matches('/');
    let by_layout = |l: &str| skins.iter().find(|s| s.layouts.iter().any(|x| x == l));
    let by_mod = |m: &str| skins.iter().find(|s| s.mods.iter().any(|x| x == m));
    let by_theme = |t: &str| skins.iter().find(|s| s.themes.iter().any(|x| x == t));
    let found = if let Some(l) = arg.strip_prefix("layouts/") {
        by_layout(l.strip_suffix(".json").unwrap_or(l))
    } else if let Some(m) = arg.strip_prefix("mods/") {
        by_mod(m)
    } else if let Some(t) = arg.strip_prefix("themes/") {
        by_theme(t.strip_suffix(".json").unwrap_or(t))
    } else {
        by_layout(arg)
            .or_else(|| skins.iter().find(|s| s.name == arg))
            .or_else(|| by_mod(arg))
    };
    found.ok_or_else(|| {
        let have: Vec<&str> = skins.iter().map(|s| s.name.as_str()).collect();
        format!(
            "no skin {arg:?} (have: {}){}",
            if have.is_empty() {
                "none".into()
            } else {
                have.join(", ")
            },
            if arg.starts_with("mods/") {
                "; a mod outside every skin is mmux's own or was never installed with add"
            } else {
                ""
            }
        )
    })
}

// ---------------------------------------------------------------------------------------------- references

fn collect_strings(v: &Value, f: &mut impl FnMut(&str)) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().for_each(|x| collect_strings(x, f)),
        Value::Object(o) => o.values().for_each(|x| collect_strings(x, f)),
        _ => {}
    }
}

/// Who uses what: for each mod / theme in `mods` / `themes`, the skins (of `users`) whose files name it: a
/// layout's JSON (`{"mod": "x"}`, `"theme": "t"`, any string), a mod's JS naming it (`"x"` / `'x'`), or a mod's
/// JS importing a file of it (`../x/lib.js`).
pub fn used_by(
    root: &Path,
    users: &[&Skin],
    mods: &BTreeSet<String>,
    themes: &BTreeSet<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in users {
        let mut hit = |name: &str| {
            out.entry(name.to_string())
                .or_default()
                .insert(s.name.clone());
        };
        for l in &s.layouts {
            let Ok(t) = std::fs::read_to_string(root.join("layouts").join(format!("{l}.json")))
            else {
                continue;
            };
            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                collect_strings(&v, &mut |x| {
                    if mods.contains(x) || themes.contains(x) {
                        hit(x);
                    }
                });
            }
        }
        for m in &s.mods {
            for (rel, abs) in bundle::mod_files(root, m) {
                // a file of another mod imported by this one
                if let Some(other) = rel.strip_prefix("mods/").and_then(|r| r.split('/').next()) {
                    if other != m && mods.contains(other) {
                        hit(other);
                    }
                }
                if !(rel.ends_with(".js") || rel.ends_with(".mjs") || rel.ends_with(".json")) {
                    continue;
                }
                let Ok(src) = std::fs::read_to_string(abs) else {
                    continue;
                };
                for c in mods.iter().chain(themes.iter()) {
                    if c != m
                        && (src.contains(&format!("\"{c}\"")) || src.contains(&format!("'{c}'")))
                    {
                        hit(c);
                    }
                }
            }
        }
    }
    out
}

/// What disabled skins take out of the engine and the pickers: item → the disabled skin it belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hidden {
    pub layouts: BTreeMap<String, String>,
    pub mods: BTreeMap<String, String>,
    pub themes: BTreeMap<String, String>,
}

impl Hidden {
    pub fn is_empty(&self) -> bool {
        self.layouts.is_empty() && self.mods.is_empty() && self.themes.is_empty()
    }
    pub fn layout(&self, n: &str) -> Option<&str> {
        self.layouts.get(n).map(String::as_str)
    }
    pub fn module(&self, n: &str) -> Option<&str> {
        self.mods.get(n).map(String::as_str)
    }
    pub fn theme(&self, n: &str) -> Option<&str> {
        self.themes.get(n).map(String::as_str)
    }
}

/// A disabled skin's layouts, and its mods and themes no enabled skin uses (a mod another, enabled layout
/// shows keeps loading).
pub fn hidden(root: &Path, skins: &[Skin]) -> Hidden {
    let mut h = Hidden::default();
    let off: Vec<&Skin> = skins.iter().filter(|s| !s.enabled).collect();
    if off.is_empty() {
        return h;
    }
    let on: Vec<&Skin> = skins.iter().filter(|s| s.enabled).collect();
    let mods: BTreeSet<String> = off.iter().flat_map(|s| s.mods.iter().cloned()).collect();
    let themes: BTreeSet<String> = off.iter().flat_map(|s| s.themes.iter().cloned()).collect();
    let used = used_by(root, &on, &mods, &themes);
    for s in off {
        for l in &s.layouts {
            h.layouts.insert(l.clone(), s.name.clone());
        }
        for m in s.mods.iter().filter(|m| !used.contains_key(*m)) {
            h.mods.insert(m.clone(), s.name.clone());
        }
        for t in s.themes.iter().filter(|t| !used.contains_key(*t)) {
            h.themes.insert(t.clone(), s.name.clone());
        }
    }
    h
}

/// [`hidden`] for a home as it is on disk (approvals store + on/off store). Errors read as "nothing hidden".
pub fn hidden_in(root: &Path) -> Hidden {
    let off = match disabled(root) {
        Ok(off) => off,
        Err(e) => {
            tracing::warn!(target: "mmux_herdr", err = %e, "skins store unreadable; every skin stays on");
            return Hidden::default();
        }
    };
    if off.is_empty() {
        return Hidden::default();
    }
    let st = approvals::load(root)
        .inspect_err(|e| tracing::warn!(target: "mmux_herdr", err = %e, "approvals store unreadable while resolving hidden skins"))
        .ok()
        .flatten()
        .unwrap_or_default();
    hidden(root, &skins(root, &st, &off, &[]))
}

/// "skin X is off" for a refused layout / mod / theme.
pub fn off_message(what: &str, skin: &str) -> String {
    format!("{what} is part of skin {skin}, which is off: mmux herdr enable {skin} (palette: herdr enable {skin})")
}

/// The engine's cached view of [`hidden_in`]: recomputed only when `.state/skins.json` or
/// `.state/approvals.json` changed (size or mtime), so a CLI `disable` reaches a running engine at its next
/// layout / mod open without a restart.
#[derive(Debug)]
pub struct Watch {
    root: PathBuf,
    fp: Option<[FileStat; 2]>,
    hidden: Hidden,
}

/// A file's (size, mtime), `None` when missing.
type FileStat = Option<(u64, Option<SystemTime>)>;

fn stat(p: &Path) -> FileStat {
    std::fs::metadata(p)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

impl Watch {
    pub fn new(root: impl Into<PathBuf>) -> Watch {
        Watch {
            root: root.into(),
            fp: None,
            hidden: Hidden::default(),
        }
    }

    pub fn hidden(&mut self) -> &Hidden {
        let fp = [stat(&path(&self.root)), stat(&approvals::path(&self.root))];
        if self.fp != Some(fp) {
            self.fp = Some(fp);
            self.hidden = if fp[0].is_none() {
                Hidden::default()
            } else {
                hidden_in(&self.root)
            };
        }
        &self.hidden
    }
}

// ---------------------------------------------------------------------------------------------- rm / trash

/// What `rm` takes out of the home and what it leaves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovePlan {
    pub skin: String,
    /// Home-relative files and folders that go.
    pub remove: Vec<String>,
    /// Home-relative path → why it stays.
    pub kept: Vec<(String, String)>,
    /// Kept mods another skin uses: mod → that skin (it takes the mod over, with its approved hash).
    #[serde(default)]
    pub handed: Vec<(String, String)>,
    /// Its `layout:<layout>` key sections: (file, section key), taken out of `keys.json` / `keys.macos.json`.
    #[serde(default)]
    pub keys: Vec<(String, String)>,
}

/// The key files `rm` takes a skin's `layout:<name>` sections out of.
pub const KEY_FILES: &[&str] = &["keys.json", "keys.macos.json"];

/// A top-level member of a JSON object text: its key, where its key string starts and where its value ends.
struct Span {
    key: String,
    start: usize,
    /// where its value starts
    value: usize,
    end: usize,
}

/// The top-level members of `text` (a JSON object) and the index of its closing `}`. `None` when it is not an
/// object the scanner can follow (strict JSON: no comments).
fn top_members(text: &str) -> Option<(Vec<Span>, usize)> {
    let b = text.as_bytes();
    let mut i = 0;
    let ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    let string_end = |mut i: usize| -> Option<usize> {
        // b[i] == '"'
        i += 1;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 2,
                b'"' => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    };
    ws(&mut i);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        ws(&mut i);
        match b.get(i)? {
            b'}' => return Some((out, i)),
            b',' => {
                i += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let start = i;
        let kend = string_end(i)?;
        let key: String = serde_json::from_str(&text[start..kend]).ok()?;
        i = kend;
        ws(&mut i);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        ws(&mut i);
        let value = i;
        // the value: a string, or brackets to their match, or a scalar up to , or }
        let mut depth = 0i32;
        loop {
            let c = *b.get(i)?;
            match c {
                b'"' => i = string_end(i)?,
                b'{' | b'[' => {
                    depth += 1;
                    i += 1;
                }
                b'}' | b']' if depth > 0 => {
                    depth -= 1;
                    i += 1;
                }
                b',' | b'}' if depth == 0 => break,
                _ => i += 1,
            }
            if depth == 0 && matches!(c, b'"' | b'}' | b']') {
                break;
            }
        }
        let mut end = i;
        while end > start && b[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        out.push(Span { key, start, value, end });
    }
}

/// Takes top-level member `key` out of a JSON object text, leaving every other byte as it was: returns the new
/// text and the member's value as written. `None` when the key is not there (or the text is not an object).
pub fn take_section(text: &str, key: &str) -> Option<(String, String)> {
    let (m, _) = top_members(text)?;
    let k = m.iter().position(|s| s.key == key)?;
    let s = &m[k];
    let value = text[s.value..s.end].to_string();
    // with the comma (and the line) before it; the first member takes the comma after it instead
    let (from, to) = if k > 0 {
        (m[k - 1].end, s.end)
    } else if let Some(next) = m.get(1) {
        (s.start, next.start)
    } else {
        (s.start, s.end)
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..from]);
    out.push_str(&text[to..]);
    Some((out, value))
}

/// Puts member `key` (value text as [`take_section`] returned it) back at the end of a JSON object text,
/// indented like the other members. `None` when the key is already there or the text is not an object.
pub fn put_section(text: &str, key: &str, value: &str) -> Option<String> {
    let (m, close) = top_members(text)?;
    if m.iter().any(|s| s.key == key) {
        return None;
    }
    let k = serde_json::to_string(key).ok()?;
    let mut out = String::with_capacity(text.len() + value.len() + key.len() + 8);
    match m.last() {
        Some(last) => {
            // the indent of the last member's line
            let line_start = text[..last.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let indent = &text[line_start..last.start];
            let indent = if indent.trim().is_empty() { indent } else { "  " };
            out.push_str(&text[..last.end]);
            out.push_str(&format!(",\n{indent}{k}: {value}"));
            out.push_str(&text[last.end..]);
        }
        None => {
            out.push_str(&text[..close]);
            out.push_str(&format!("\n  {k}: {value}\n"));
            out.push_str(&text[close..]);
        }
    }
    Some(out)
}

/// Plans `rm` of `skin`: its layouts (+ previews, saved sizes), its mods (+ their localStorage) and its themes,
/// except what another installed skin uses (on or off) and mmux's own seeded mods. `embedded`: the defaults'
/// mod hashes ([`approvals::embedded_hashes`]).
pub fn plan_remove(
    root: &Path,
    all: &[Skin],
    skin: &Skin,
    st: &State,
    embedded: &BTreeMap<String, String>,
) -> Result<RemovePlan, String> {
    if skin.first_party {
        return Err(format!(
            "{} is mmux's own layout (seeded); it can be turned off (mmux herdr disable {0}), not removed",
            skin.name
        ));
    }
    let mut p = RemovePlan {
        skin: skin.name.clone(),
        ..RemovePlan::default()
    };
    let others: Vec<&Skin> = all.iter().filter(|s| s.name != skin.name).collect();
    let mods: BTreeSet<String> = skin.mods.iter().cloned().collect();
    let themes: BTreeSet<String> = skin.themes.iter().cloned().collect();
    let used = used_by(root, &others, &mods, &themes);
    let why_used = |n: &str| {
        used.get(n).map(|by| {
            format!(
                "skin {} uses it",
                by.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        })
    };
    for l in &skin.layouts {
        let dir = root.join("layouts");
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_str().map(str::to_string))
                    .filter(|n| {
                        n.strip_prefix(l.as_str())
                            .is_some_and(|r| r.starts_with('.') && !r[1..].contains('.'))
                    })
                    .map(|n| format!("layouts/{n}"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        p.remove.extend(files);
        let saved = format!("layouts/.state/{l}.json");
        if root.join(&saved).is_file() {
            p.remove.push(saved);
        }
    }
    for m in &skin.mods {
        let rel = format!("mods/{m}");
        let first_party =
            bundle::mod_hash(root, m).is_some_and(|h| st.is_first_party(embedded, m, &h));
        if first_party {
            p.kept.push((rel, "mmux's own seeded mod".into()));
        } else if let Some(why) = why_used(m) {
            p.kept.push((rel, why));
            let by = used[m].iter().next().cloned().unwrap_or_default();
            p.handed.push((m.clone(), by));
        } else {
            p.remove.push(rel);
            let storage = root.join(".state/storage");
            if let Ok(rd) = std::fs::read_dir(&storage) {
                let mut v: Vec<String> = rd
                    .filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_str().map(str::to_string))
                    .filter(|n| {
                        n.strip_prefix(m.as_str())
                            .is_some_and(|r| r.starts_with('-'))
                    })
                    .map(|n| format!(".state/storage/{n}"))
                    .collect();
                v.sort();
                p.remove.extend(v);
            }
        }
    }
    for t in &skin.themes {
        let rel = format!("themes/{t}.json");
        match why_used(t) {
            Some(why) => p.kept.push((rel, why)),
            None => p.remove.push(rel),
        }
    }
    for f in KEY_FILES {
        let Ok(text) = std::fs::read_to_string(root.join(f)) else {
            continue;
        };
        let Some((m, _)) = top_members(&text) else {
            continue;
        };
        for l in &skin.layouts {
            let key = format!("layout:{l}");
            if m.iter().any(|s| s.key == key) {
                p.keys.push((f.to_string(), key));
            }
        }
    }
    Ok(p)
}

/// A trashed skin's `skin.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub skin: String,
    /// Unix seconds.
    pub at: u64,
    pub files: Vec<String>,
    #[serde(default)]
    pub kept: Vec<(String, String)>,
    /// Its approval record when it was removed (restored with the files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<BundleRec>,
    pub enabled: bool,
    /// Its key sections as they were written: (file, section key, value text).
    #[serde(default)]
    pub keys: Vec<(String, String, String)>,
}

/// Takes the plan's key sections out of their files (atomic writes; every other byte kept). Returns them.
fn take_keys(root: &Path, plan: &RemovePlan) -> Result<Vec<(String, String, String)>, String> {
    let mut out = Vec::new();
    for (f, key) in &plan.keys {
        let p = root.join(f);
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        if let Some((new, value)) = take_section(&text, key) {
            atomic_write(&p, new.as_bytes()).map_err(|e| format!("{f}: {e}"))?;
            out.push((f.clone(), key.clone(), value));
        }
    }
    Ok(out)
}

/// `YYYYMMDDTHHMMSSZ` for unix seconds `t`.
pub fn stamp(t: u64) -> String {
    let (days, secs) = ((t / 86_400) as i64, t % 86_400);
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Moves `from` to `to` (rename; a copy + delete across file systems).
fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_tree(from, to)?;
            if from.is_dir() {
                std::fs::remove_dir_all(from)
            } else {
                std::fs::remove_file(from)
            }
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn remove_path(p: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        Ok(_) => std::fs::remove_file(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Moves the plan's files to `.trash/<skin>-<stamp>/` (same relative paths) with a [`Manifest`]; returns the
/// folder. `purge`: deletes them instead (returns `None`).
pub fn remove(
    root: &Path,
    plan: &RemovePlan,
    approval: Option<BundleRec>,
    enabled: bool,
    purge: bool,
) -> Result<Option<PathBuf>, String> {
    if purge {
        for rel in &plan.remove {
            remove_path(&root.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
        }
        take_keys(root, plan)?;
        return Ok(None);
    }
    let at = approvals::now_secs();
    let base = root.join(TRASH);
    let mut dir = base.join(format!("{}-{}", plan.skin, stamp(at)));
    let mut n = 1;
    while dir.exists() {
        n += 1;
        dir = base.join(format!("{}-{}-{n}", plan.skin, stamp(at)));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut manifest = Manifest {
        skin: plan.skin.clone(),
        at,
        files: plan.remove.clone(),
        kept: plan.kept.clone(),
        approval,
        enabled,
        keys: Vec::new(),
    };
    // the manifest first: a trash folder always says what it holds
    let write = |m: &Manifest| -> Result<(), String> {
        let text = serde_json::to_string_pretty(m).map_err(|e| e.to_string())?;
        atomic_write(&dir.join(MANIFEST), text.as_bytes()).map_err(|e| e.to_string())
    };
    write(&manifest)?;
    manifest.keys = take_keys(root, plan)?;
    write(&manifest)?;
    for rel in &plan.remove {
        let from = root.join(rel);
        if std::fs::symlink_metadata(&from).is_err() {
            continue;
        }
        move_path(&from, &dir.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
    }
    Ok(Some(dir))
}

/// One trashed skin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Trashed {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

/// Everything in the trash, oldest first (folders without a readable manifest are left out).
pub fn trash(root: &Path) -> Vec<Trashed> {
    let Ok(rd) = std::fs::read_dir(root.join(TRASH)) else {
        return Vec::new();
    };
    let mut v: Vec<Trashed> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|dir| {
            let t = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
            let manifest = serde_json::from_str(&t).ok()?;
            Some(Trashed { dir, manifest })
        })
        .collect();
    v.sort_by(|a, b| (a.manifest.at, &a.dir).cmp(&(b.manifest.at, &b.dir)));
    v
}

/// The latest trashed copy of `skin`.
pub fn latest(root: &Path, skin: &str) -> Option<Trashed> {
    trash(root)
        .into_iter()
        .rev()
        .find(|t| t.manifest.skin == skin)
}

/// What [`restore`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restored {
    pub files: Vec<String>,
    /// The approval record came back (the files hash as approved: they run as before).
    pub approval: Option<String>,
    pub enabled: bool,
    /// Key sections put back: `keys.json [layout:x]`.
    pub keys: Vec<String>,
    /// Key sections left out because the file has that section again now.
    pub keys_kept: Vec<String>,
}

/// Puts the latest trashed copy of `skin` back: refuses (changing nothing) when any of its paths exists in the
/// home now. Its approval record comes back when the store has no bundle of that name (the gate still checks
/// every mod's hash against it); its on/off state too. The trash folder is removed.
pub fn restore(root: &Path, skin: &str) -> Result<Restored, String> {
    let t = latest(root, skin)
        .ok_or_else(|| format!("no {skin} in the trash ({})", root.join(TRASH).display()))?;
    let there: Vec<&String> = t
        .manifest
        .files
        .iter()
        .filter(|rel| t.dir.join(rel).exists() && std::fs::symlink_metadata(root.join(rel)).is_ok())
        .collect();
    if !there.is_empty() {
        return Err(format!(
            "{} already in the home; move them away first: {}",
            if there.len() == 1 {
                "this is"
            } else {
                "these are"
            },
            there
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut out = Restored {
        enabled: t.manifest.enabled,
        ..Restored::default()
    };
    for rel in &t.manifest.files {
        let from = t.dir.join(rel);
        if !from.exists() {
            continue;
        }
        move_path(&from, &root.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
        out.files.push(rel.clone());
    }
    if let Some(rec) = &t.manifest.approval {
        let mut st = approvals::load(root)?.unwrap_or_else(State::fresh);
        if !st.bundles.contains_key(skin) {
            // its mods may have been taken over since (an add of the same names): those stay with the new owner
            let mut rec = rec.clone();
            let owned: Vec<String> = rec
                .mods
                .keys()
                .filter(|m| st.owner(m).is_some())
                .cloned()
                .collect();
            for m in owned {
                rec.mods.remove(&m);
            }
            rec.hash = bundle::bundle_hash(&rec.mods);
            out.approval = Some(rec.status.as_str().to_string());
            st.bundles.insert(skin.to_string(), rec);
            approvals::save(root, &st)?;
        }
    }
    for (f, key, value) in &t.manifest.keys {
        let p = root.join(f);
        let text = std::fs::read_to_string(&p).unwrap_or_else(|_| "{}\n".into());
        let label = format!("{f} [{key}]");
        match put_section(&text, key, value) {
            Some(new) => {
                atomic_write(&p, new.as_bytes()).map_err(|e| format!("{f}: {e}"))?;
                out.keys.push(label);
            }
            None => out.keys_kept.push(label),
        }
    }
    set_enabled(root, skin, t.manifest.enabled)?;
    let _ = std::fs::remove_dir_all(&t.dir);
    Ok(out)
}

/// Empties the trash; returns how many skins went.
pub fn empty_trash(root: &Path) -> Result<usize, String> {
    let n = trash(root).len();
    let dir = root.join(TRASH);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    Ok(n)
}

/// Hands mods `rm` kept (another skin uses them) to that skin's record, at the hash they were approved at, so
/// they keep running for the skin that still uses them. The receiving record gains only the kinds those mods'
/// code uses (and the removed record allowed); its summary is recounted. Only when the removed skin's record
/// allowed them (approved / grandfathered); otherwise they end up in no bundle (as unapproved as before).
pub fn hand_over(
    root: &Path,
    st: &mut State,
    removed: &BundleRec,
    handed: &[(String, String)],
    layouts_of: impl Fn(&str) -> Vec<String>,
) {
    use approvals::Status;
    if !matches!(removed.status, Status::Approved | Status::Grandfathered) {
        return;
    }
    for (m, to) in handed {
        let Some(h) = removed.mods.get(m) else {
            continue;
        };
        let rec = st.bundles.entry(to.clone()).or_insert_with(|| BundleRec {
            status: removed.status,
            origin: None,
            mods: BTreeMap::new(),
            layouts: layouts_of(to),
            themes: Vec::new(),
            kinds: Vec::new(),
            hash: String::new(),
            origin_hash: None,
            summary: String::new(),
            at: approvals::now_secs(),
        });
        rec.mods.insert(m.clone(), h.clone());
        let found = bundle::audit_mods(root, std::slice::from_ref(m));
        for k in approvals::kinds_for(&found) {
            let allowed = removed.kinds.iter().any(|x| x == "*" || *x == k);
            if allowed && !rec.kinds.contains(&k) {
                rec.kinds.push(k);
            }
        }
        rec.hash = bundle::bundle_hash(&rec.mods);
        let mods: Vec<String> = rec.mods.keys().cloned().collect();
        rec.summary = crate::audit::kind_summary(&bundle::audit_mods(root, &mods));
    }
}
