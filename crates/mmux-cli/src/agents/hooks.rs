//! `mmux agents hooks install|uninstall|status [claude|codex] [--dry-run]`
//! and the hook event → agent state map (harness/agents/CONTRACTS.md §0, §4
//! Hook tier). Formats come from the agents' public docs only:
//!
//! - Claude Code hooks: <https://code.claude.com/docs/en/hooks> (settings.json
//!   `hooks` → event → `[{matcher?, hooks: [{type: "command", command, timeout}]}]`,
//!   hook JSON on stdin with `hook_event_name`); config dir
//!   <https://code.claude.com/docs/en/env-vars> (`CLAUDE_CONFIG_DIR`, default `~/.claude`).
//! - Codex `notify` (argv program, one JSON argument, only `agent-turn-complete`):
//!   <https://learn.chatgpt.com/docs/config-file/config-advanced>; lifecycle hooks
//!   (`[[hooks.<Event>]]` in config.toml or `hooks.json`, same three levels as
//!   Claude Code): <https://learn.chatgpt.com/docs/hooks>; `CODEX_HOME` default `~/.codex`.
//!
//! Ours are marked by the exact command string ([`claude_cmd`], [`codex_cmd`],
//! [`codex_notify`]; program = this binary's absolute path). Install merges (every other hook is kept, bytes outside
//! `hooks` untouched), is idempotent, and backs the file up once to
//! `<file>.mmux-bak`. Uninstall removes only ours; when the result equals the
//! backup it puts the backup's exact bytes back.

use std::path::{Path, PathBuf};

use mmux_proto::agents::{AgentReportParams, MAX_DETAIL};
use mmux_proto::labels::AgentState;
use serde_json::{json, Map, Value};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

/// The running `mmux`, absolute: hooks run with the agent's PATH, which may
/// not have it (a14: the installer writes this path, not bare `mmux`).
pub fn exe() -> String {
    std::env::current_exe().ok().filter(|p| p.is_absolute()).map_or_else(|| "mmux".into(), |p| p.to_string_lossy().into_owned())
}
/// `w` as one POSIX shell word.
fn sh_word(w: &str) -> String {
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._+-@:,=%".contains(&b)) {
        return w.to_string();
    }
    format!("'{}'", w.replace('\'', "'\\''"))
}
/// The command Claude Code runs (hook JSON on stdin).
pub fn claude_cmd() -> String { format!("{} agents report --from claude", sh_word(&exe())) }
/// The command Codex lifecycle hooks run (hook JSON on stdin).
pub fn codex_cmd() -> String { format!("{} agents report --from codex", sh_word(&exe())) }
/// Codex `notify` argv; Codex appends the JSON payload as one more argument.
pub fn codex_notify() -> Vec<String> { [exe().as_str(), "agents", "report", "--from", "codex"].map(String::from).to_vec() }
/// Seconds; the report verb exits within 300 ms even with no daemon. Codex caps
/// SessionEnd/Interrupt at 3.
const TIMEOUT_S: i64 = 3;
/// Exit code: Codex `notify` already set to another program.
pub const EXIT_FOREIGN: i32 = 3;

/// Claude Code events we hook (all documented in the hooks reference).
pub const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
/// Codex lifecycle events we hook (documented at learn.chatgpt.com/docs/hooks).
pub const CODEX_EVENTS: &[&str] =
    &["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop", "Interrupt", "SessionEnd"];

const USAGE: &str = "usage: mmux agents hooks install|uninstall|status [claude|codex] [--dry-run]";

/// `args` start after `hooks`. Exit code.
pub fn run(args: &[String]) -> i32 {
    let mut verb = None;
    let mut apps = Vec::new();
    let mut dry = false;
    for a in args {
        match a.as_str() {
            "--dry-run" | "-n" => dry = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "install" | "uninstall" | "status" if verb.is_none() => verb = Some(a.clone()),
            "claude" | "codex" => apps.push(a.clone()),
            _ => {
                eprintln!("mmux agents hooks: unexpected `{a}`\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(verb) = verb else {
        eprintln!("{USAGE}");
        return 2;
    };
    if apps.is_empty() {
        if verb != "status" {
            eprintln!("mmux agents hooks {verb}: name the agent (claude or codex)\n{USAGE}");
            return 2;
        }
        apps = vec!["claude".into(), "codex".into()];
    }
    let paths = match Paths::from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mmux agents hooks: {e}");
            return 1;
        }
    };
    let mut code = 0;
    for app in &apps {
        let r = match (verb.as_str(), app.as_str()) {
            ("status", "claude") => Ok(status_claude(&paths)).map(|s| {
                println!("claude: {s}");
                0
            }),
            ("status", _) => Ok(status_codex(&paths)).map(|s| {
                println!("codex: {s}");
                0
            }),
            ("install", "claude") => install_claude(&paths, dry),
            ("install", _) => install_codex(&paths, dry),
            ("uninstall", "claude") => uninstall_claude(&paths, dry),
            (_, _) => uninstall_codex(&paths, dry),
        };
        match r {
            Ok(c) => code = code.max(c),
            Err(e) => {
                eprintln!("mmux agents hooks {verb} {app}: {e}");
                code = code.max(1);
            }
        }
    }
    code
}

// ---------------------------------------------------------------- event map

/// One hook payload from `app` (`claude`, `codex`) → the report to send, or
/// None for events that don't change state. `pane` is left default: the
/// report verb fills it from `$MMUX_PANE`.
pub fn map_event(app: &str, payload: &Value) -> Option<AgentReportParams> {
    let s = |k: &str| payload.get(k).and_then(Value::as_str);
    let report = |state: Option<AgentState>, ended: bool, event: &str, detail: Option<String>| AgentReportParams {
        state,
        ended,
        app: Some(app.to_string()),
        event: Some(event.to_string()),
        detail: detail.map(|d| clip(&d)),
        ..Default::default()
    };
    let st = |state, event: &str, detail| Some(report(Some(state), false, event, detail));
    match app {
        "claude" | "codex" => {}
        _ => return None,
    }
    // Codex `notify`: {"type": "agent-turn-complete", ...}, no hook_event_name.
    if app == "codex" && payload.get("hook_event_name").is_none() {
        return match s("type")? {
            "agent-turn-complete" => st(AgentState::Done, "agent-turn-complete", Some("turn complete".into())),
            _ => None,
        };
    }
    let ev = s("hook_event_name")?;
    let tool = || s("tool_name").map(str::to_string);
    match ev {
        "SessionStart" => st(AgentState::Idle, ev, s("source").map(|x| format!("session start: {x}"))),
        "UserPromptSubmit" => st(AgentState::Working, ev, None),
        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => {
            st(AgentState::Working, ev, tool().map(|t| format!("tool: {t}")))
        }
        "PermissionRequest" => st(AgentState::Blocked, ev, Some(format!("permission: {}", tool().unwrap_or_default()))),
        "Stop" => st(AgentState::Done, ev, Some("turn complete".into())),
        "SessionEnd" => Some(report(None, true, ev, s("reason").map(|r| format!("session end: {r}")))),
        // Claude Code only
        "Notification" if app == "claude" => {
            let kind = s("notification_type").unwrap_or_default();
            let detail = s("message").map(str::to_string);
            match kind {
                "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" => {
                    st(AgentState::Blocked, ev, detail)
                }
                "idle_prompt" => st(AgentState::Idle, ev, detail),
                _ => None,
            }
        }
        "StopFailure" if app == "claude" => {
            st(AgentState::Done, ev, Some(format!("error: {}", s("error").unwrap_or("unknown"))))
        }
        // Codex only
        "Interrupt" if app == "codex" => st(AgentState::Idle, ev, Some("interrupted".into())),
        _ => None,
    }
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_DETAIL {
        return s.to_string();
    }
    let mut end = MAX_DETAIL;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

// ---------------------------------------------------------------- paths

struct Paths {
    claude_settings: PathBuf,
    codex_dir: PathBuf,
}

impl Paths {
    fn from_env() -> Result<Paths, String> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
        let dir = |var: &str, dflt: &str| -> Result<PathBuf, String> {
            match std::env::var_os(var).filter(|v| !v.is_empty()) {
                Some(d) => Ok(PathBuf::from(d)),
                None => home.as_ref().map(|h| h.join(dflt)).ok_or_else(|| format!("neither {var} nor HOME is set")),
            }
        };
        Ok(Paths { claude_settings: dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"), codex_dir: dir("CODEX_HOME", ".codex")? })
    }
    fn codex_config(&self) -> PathBuf {
        self.codex_dir.join("config.toml")
    }
    fn codex_hooks_json(&self) -> PathBuf {
        self.codex_dir.join("hooks.json")
    }
}

fn bak(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".mmux-bak");
    PathBuf::from(s)
}

fn read(p: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(p) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// One pending file change.
struct Change {
    path: PathBuf,
    old: Option<String>,
    /// None: delete the file.
    new: Option<String>,
}

/// Apply (or print, with `dry`) the changes. Backs each existing file up once.
/// `true`: something changed (or would, with `dry`).
fn commit(changes: Vec<Change>, dry: bool) -> Result<bool, String> {
    let changes: Vec<Change> = changes.into_iter().filter(|c| c.old != c.new).collect();
    if changes.is_empty() {
        println!("no change");
        return Ok(false);
    }
    for c in &changes {
        if dry {
            print!("{}", diff(&c.path, c.old.as_deref().unwrap_or(""), c.new.as_deref().unwrap_or("")));
            continue;
        }
        let b = bak(&c.path);
        if let Some(old) = &c.old {
            if !b.exists() {
                std::fs::write(&b, old).map_err(|e| format!("{}: {e}", b.display()))?;
            }
        }
        match &c.new {
            Some(new) => {
                // a symlink (dotfile managers): write the file it points to, keep the link
                let path = std::fs::canonicalize(&c.path).unwrap_or_else(|_| c.path.clone());
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                }
                let tmp = path.with_extension("mmux-tmp");
                std::fs::write(&tmp, new).map_err(|e| format!("{}: {e}", tmp.display()))?;
                if let Ok(meta) = std::fs::metadata(&path) {
                    let _ = std::fs::set_permissions(&tmp, meta.permissions());
                }
                std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            None => std::fs::remove_file(&c.path).map_err(|e| format!("{}: {e}", c.path.display()))?,
        }
        println!("updated {}", c.path.display());
    }
    Ok(true)
}

/// Minimal line diff (LCS) for `--dry-run`.
fn diff(path: &Path, a: &str, b: &str) -> String {
    let a: Vec<&str> = a.lines().collect();
    let b: Vec<&str> = b.lines().collect();
    let (n, m) = (a.len(), b.len());
    let mut l = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            l[i][j] = if a[i] == b[j] { l[i + 1][j + 1] + 1 } else { l[i + 1][j].max(l[i][j + 1]) };
        }
    }
    let mut out = format!("--- {}\n+++ {} (mmux)\n", path.display(), path.display());
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || l[i][j + 1] >= l[i + 1][j]) {
            out += &format!("+{}\n", b[j]);
            j += 1;
        } else {
            out += &format!("-{}\n", a[i]);
            i += 1;
        }
    }
    out
}

/// When `new` means the same as the backup, the backup's exact bytes.
fn restore_json(path: &Path, new: String) -> String {
    let Ok(Some(b)) = read(&bak(path)) else { return new };
    match (serde_json::from_str::<Value>(&b), serde_json::from_str::<Value>(&new)) {
        (Ok(x), Ok(y)) if x == y => b,
        _ => new,
    }
}

// ---------------------------------------------------------------- JSON hooks (Claude Code settings.json, Codex hooks.json)

fn our_handler(cmd: &str) -> Value {
    json!({"type": "command", "command": cmd, "timeout": TIMEOUT_S})
}

fn is_ours(h: &Value, cmd: &str) -> bool {
    h.get("command").and_then(Value::as_str) == Some(cmd)
}

/// Groups of `event` in a hooks object.
fn groups<'a>(hooks: &'a Map<String, Value>, event: &str) -> impl Iterator<Item = &'a Value> {
    hooks.get(event).and_then(Value::as_array).into_iter().flatten()
}

fn event_has(hooks: &Map<String, Value>, event: &str, cmd: &str) -> bool {
    groups(hooks, event)
        .any(|g| g.get("hooks").and_then(Value::as_array).is_some_and(|hs| hs.iter().any(|h| is_ours(h, cmd))))
}

/// Commands that look like a report hook but aren't exactly ours.
fn json_foreign(hooks: &Map<String, Value>, cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for gs in hooks.values().filter_map(Value::as_array) {
        for g in gs {
            for h in g.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                if let Some(c) = h.get("command").and_then(Value::as_str) {
                    if c != cmd && c.contains("agents report") && !out.iter().any(|o| o == c) {
                        out.push(c.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Parse a JSON settings file → its `hooks` object (empty when absent).
fn json_hooks(text: Option<&str>, path: &Path) -> Result<Map<String, Value>, String> {
    let Some(t) = text.filter(|t| !t.trim().is_empty()) else { return Ok(Map::new()) };
    let v: Value = serde_json::from_str(t).map_err(|e| format!("{}: not valid JSON ({e}); left unchanged", path.display()))?;
    let obj = v.as_object().ok_or_else(|| format!("{}: not a JSON object; left unchanged", path.display()))?;
    match obj.get("hooks") {
        None => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err(format!("{}: `hooks` is not an object; left unchanged", path.display())),
    }
}

fn json_add(hooks: &mut Map<String, Value>, events: &[&str], cmd: &str) {
    for ev in events {
        if event_has(hooks, ev, cmd) {
            continue;
        }
        let entry = hooks.entry(ev.to_string()).or_insert_with(|| Value::Array(vec![]));
        if !entry.is_array() {
            *entry = Value::Array(vec![]);
        }
        if let Value::Array(a) = entry {
            a.push(json!({"hooks": [our_handler(cmd)]}));
        }
    }
}

fn json_remove(hooks: &mut Map<String, Value>, cmd: &str) {
    for gs in hooks.values_mut() {
        let Value::Array(gs) = gs else { continue };
        gs.retain_mut(|g| {
            let Some(Value::Array(hs)) = g.get_mut("hooks") else { return true };
            let before = hs.len();
            hs.retain(|h| !is_ours(h, cmd));
            // drop a group only when it held ours and nothing else is left
            !(hs.is_empty() && before > 0)
        });
    }
    hooks.retain(|_, gs| !matches!(gs, Value::Array(a) if a.is_empty()));
}

/// Install (`add`) or remove our hooks in a JSON settings file. Bytes outside
/// the top-level `hooks` value are kept exactly.
fn json_edit(path: &Path, events: &[&str], cmd: &str, add: bool) -> Result<Change, String> {
    let old = read(path)?;
    let mut hooks = json_hooks(old.as_deref(), path)?;
    let before = hooks.clone();
    if add {
        json_add(&mut hooks, events, cmd);
    } else {
        json_remove(&mut hooks, cmd);
    }
    if hooks == before {
        return Ok(Change { path: path.into(), new: old.clone(), old });
    }
    let text = old.as_deref().filter(|t| !t.trim().is_empty());
    let new = match text {
        None => Some(splice_hooks("{}\n", Some(&hooks))),
        Some(t) => Some(splice_hooks(t, if hooks.is_empty() { None } else { Some(&hooks) })),
    };
    let new = if add {
        new
    } else {
        let n = new.map(|n| restore_json(path, n));
        // we created the file and nothing else is in it: remove it
        match (&n, bak(path).exists()) {
            (Some(n), false) if serde_json::from_str::<Value>(n).ok() == Some(json!({})) => None,
            _ => n,
        }
    };
    Ok(Change { path: path.into(), old, new })
}

/// One top-level entry: (key, key_start, value_start, value_end).
type Entry = (String, usize, usize, usize);

/// Top-level object entries, plus
/// the `{` and `}` offsets. `t` must be a valid JSON object.
fn scan_object(t: &str) -> (usize, usize, Vec<Entry>) {
    let b = t.as_bytes();
    let ws = |mut i: usize| {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    let skip_str = |mut i: usize| {
        i += 1;
        while b[i] != b'"' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        i + 1
    };
    let skip_val = |i: usize| -> usize {
        match b[i] {
            b'"' => skip_str(i),
            b'{' | b'[' => {
                let mut d = 0usize;
                let mut k = i;
                loop {
                    match b[k] {
                        b'"' => {
                            k = skip_str(k);
                            continue;
                        }
                        b'{' | b'[' => d += 1,
                        b'}' | b']' => {
                            d -= 1;
                            if d == 0 {
                                return k + 1;
                            }
                        }
                        _ => {}
                    }
                    k += 1;
                }
            }
            _ => {
                let mut k = i;
                while k < b.len() && !matches!(b[k], b',' | b'}' | b']') && !b[k].is_ascii_whitespace() {
                    k += 1;
                }
                k
            }
        }
    };
    let open = ws(0);
    let mut i = ws(open + 1);
    let mut entries = Vec::new();
    while b[i] != b'}' {
        let ks = i;
        let ke = skip_str(i);
        let key: String = serde_json::from_str(&t[ks..ke]).unwrap_or_default();
        i = ws(ke) + 1; // ':'
        let vs = ws(i);
        let ve = skip_val(vs);
        entries.push((key, ks, vs, ve));
        i = ws(ve);
        if b[i] == b',' {
            i = ws(i + 1);
        }
    }
    (open, i, entries)
}

/// Replace (Some) or delete (None) the top-level `hooks` value of `t`.
fn splice_hooks(t: &str, hooks: Option<&Map<String, Value>>) -> String {
    let (open, close, entries) = scan_object(t);
    let line_indent = |pos: usize| -> String {
        let ls = t[..pos].rfind('\n').map_or(0, |p| p + 1);
        let ind: String = t[ls..pos].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        if ls <= open {
            "  ".into()
        } else {
            ind
        }
    };
    let render = |ind: &str, h: &Map<String, Value>| -> String {
        let s = serde_json::to_string_pretty(&Value::Object(h.clone())).unwrap_or_else(|_| "{}".into());
        s.replace('\n', &format!("\n{ind}"))
    };
    let at = entries.iter().position(|e| e.0 == "hooks");
    match (hooks, at) {
        (Some(h), Some(k)) => {
            let (_, ks, vs, ve) = &entries[k];
            let ind = line_indent(*ks);
            format!("{}{}{}", &t[..*vs], render(&ind, h), &t[*ve..])
        }
        (Some(h), None) => match entries.last() {
            None => {
                let body = format!("{{\n  \"hooks\": {}\n}}", render("  ", h));
                format!("{}{}{}", &t[..open], body, &t[close + 1..])
            }
            Some((_, _, _, ve)) => {
                let ind = line_indent(entries[0].1);
                format!("{},\n{ind}\"hooks\": {}{}", &t[..*ve], render(&ind, h), &t[*ve..])
            }
        },
        (None, Some(k)) => {
            let n = entries.len();
            if n == 1 {
                format!("{}{{}}{}", &t[..open], &t[close + 1..])
            } else if k > 0 {
                format!("{}{}", &t[..entries[k - 1].3], &t[entries[k].3..])
            } else {
                format!("{}{}", &t[..entries[0].1], &t[entries[1].1..])
            }
        }
        (None, None) => t.to_string(),
    }
}

// ---------------------------------------------------------------- Claude Code

fn install_claude(p: &Paths, dry: bool) -> Result<i32, String> {
    let c = json_edit(&p.claude_settings, CLAUDE_EVENTS, &claude_cmd(), true)?;
    commit(vec![c], dry)?;
    Ok(0)
}

fn uninstall_claude(p: &Paths, dry: bool) -> Result<i32, String> {
    let c = json_edit(&p.claude_settings, CLAUDE_EVENTS, &claude_cmd(), false)?;
    commit(vec![c], dry)?;
    Ok(0)
}

fn status_claude(p: &Paths) -> String {
    let path = &p.claude_settings;
    let text = match read(path) {
        Ok(t) => t,
        Err(e) => return format!("unreadable: {e}"),
    };
    let hooks = match json_hooks(text.as_deref(), path) {
        Ok(h) => h,
        Err(e) => return format!("unreadable: {e}"),
    };
    let cmd = claude_cmd();
    let have = CLAUDE_EVENTS.iter().filter(|e| event_has(&hooks, e, &cmd)).count();
    let foreign = json_foreign(&hooks, &cmd);
    let base = state_word(have, CLAUDE_EVENTS.len(), path);
    if foreign.is_empty() {
        base
    } else {
        format!("{base}; foreign entry: {}", foreign.join(", "))
    }
}

fn state_word(have: usize, of: usize, path: &Path) -> String {
    match have {
        0 => format!("not installed ({})", path.display()),
        n if n == of => format!("installed ({})", path.display()),
        n => format!("partly installed: {n}/{of} events ({}); run install again", path.display()),
    }
}

// ---------------------------------------------------------------- Codex

fn parse_toml(text: Option<&str>, path: &Path) -> Result<DocumentMut, String> {
    text.unwrap_or("").parse::<DocumentMut>().map_err(|e| format!("{}: not valid TOML ({e}); left unchanged", path.display()))
}

fn notify_of(doc: &DocumentMut) -> Option<Vec<String>> {
    let a = doc.get("notify")?.as_array()?;
    Some(a.iter().map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).collect())
}

fn notify_is_ours(n: &[String]) -> bool {
    n == codex_notify().as_slice()
}

fn toml_hooks_mut<'a>(doc: &'a mut DocumentMut, path: &Path) -> Result<&'a mut Table, String> {
    if doc.get("hooks").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("hooks", Item::Table(t));
    }
    doc["hooks"].as_table_mut().ok_or_else(|| format!("{}: `hooks` is not a table; edit it by hand", path.display()))
}

fn toml_group_has(g: &Table, cmd: &str) -> bool {
    g.get("hooks")
        .and_then(Item::as_array_of_tables)
        .is_some_and(|hs| hs.iter().any(|h| h.get("command").and_then(Item::as_str) == Some(cmd)))
}

fn toml_event_has(hooks: &Table, ev: &str, cmd: &str) -> bool {
    hooks.get(ev).and_then(Item::as_array_of_tables).is_some_and(|gs| gs.iter().any(|g| toml_group_has(g, cmd)))
}

fn toml_add(hooks: &mut Table, events: &[&str], cmd: &str) -> Result<(), String> {
    for ev in events {
        if toml_event_has(hooks, ev, cmd) {
            continue;
        }
        if hooks.get(ev).is_none() {
            hooks.insert(ev, Item::ArrayOfTables(ArrayOfTables::new()));
        }
        let gs = hooks[*ev].as_array_of_tables_mut().ok_or_else(|| format!("hooks.{ev} is not an array of tables; edit it by hand"))?;
        let mut h = Table::new();
        h.insert("type", toml_edit::value("command"));
        h.insert("command", toml_edit::value(cmd));
        h.insert("timeout", toml_edit::value(TIMEOUT_S));
        let mut inner = ArrayOfTables::new();
        inner.push(h);
        let mut g = Table::new();
        g.insert("hooks", Item::ArrayOfTables(inner));
        gs.push(g);
    }
    Ok(())
}

fn toml_remove(doc: &mut DocumentMut, cmd: &str) {
    let Some(hooks) = doc.get_mut("hooks").and_then(Item::as_table_mut) else { return };
    for (_, gs) in hooks.iter_mut() {
        let Some(gs) = gs.as_array_of_tables_mut() else { continue };
        gs.retain(|g| !toml_group_has(g, cmd) || {
            // keep the group if it also holds someone else's handlers
            g.get("hooks").and_then(Item::as_array_of_tables).is_some_and(|hs| {
                hs.iter().any(|h| h.get("command").and_then(Item::as_str) != Some(cmd))
            })
        });
        for g in gs.iter_mut() {
            if let Some(hs) = g.get_mut("hooks").and_then(Item::as_array_of_tables_mut) {
                hs.retain(|h| h.get("command").and_then(Item::as_str) != Some(cmd));
            }
        }
    }
    hooks.retain(|_, gs| !gs.as_array_of_tables().is_some_and(ArrayOfTables::is_empty));
    if hooks.is_empty() {
        doc.remove("hooks");
    }
}

fn install_codex(p: &Paths, dry: bool) -> Result<i32, String> {
    let path = p.codex_config();
    let old = read(&path)?;
    let mut doc = parse_toml(old.as_deref(), &path)?;
    match notify_of(&doc) {
        Some(n) if !notify_is_ours(&n) => {
            eprintln!(
                "codex: `notify` in {} is already set to {:?}; mmux leaves it alone and changed nothing.\n\
                 To chain, have that program also run (Codex passes the JSON payload as the last argument):\n  \
                 mmux agents report --from codex \"$JSON\"\n\
                 then run `mmux agents hooks install codex` again after removing `notify`, or keep chaining.",
                path.display(),
                n
            );
            return Ok(EXIT_FOREIGN);
        }
        Some(_) => {}
        None if doc.get("notify").is_some() => {
            eprintln!("codex: `notify` in {} is not an array; changed nothing", path.display());
            return Ok(EXIT_FOREIGN);
        }
        None => {
            let mut a = toml_edit::Array::new();
            for s in codex_notify() {
                a.push(s);
            }
            doc.insert("notify", toml_edit::value(a));
        }
    }
    let mut changes = Vec::new();
    // Codex loads both hooks.json and inline [hooks] (and warns); use the one already there.
    let hj = p.codex_hooks_json();
    if hj.exists() && doc.get("hooks").is_none() {
        changes.push(json_edit(&hj, CODEX_EVENTS, &codex_cmd(), true)?);
    } else {
        let hooks = toml_hooks_mut(&mut doc, &path)?;
        toml_add(hooks, CODEX_EVENTS, &codex_cmd())?;
    }
    let new = doc.to_string();
    changes.insert(0, Change { path, new: Some(new), old });
    if commit(changes, dry)? && !dry {
        // public docs (learn.chatgpt.com/docs/hooks): "Non-managed hooks must be reviewed and
        // trusted before they run"; until then Codex skips them silently (only `notify` runs)
        println!("codex: open Codex and run /hooks to review and trust the mmux hooks; until then Codex skips them (only `notify` reports, at turn end)");
    }
    Ok(0)
}

fn uninstall_codex(p: &Paths, dry: bool) -> Result<i32, String> {
    let path = p.codex_config();
    let mut changes = Vec::new();
    if let Some(old) = read(&path)? {
        let mut doc = parse_toml(Some(&old), &path)?;
        if notify_of(&doc).is_some_and(|n| notify_is_ours(&n)) {
            doc.remove("notify");
        }
        toml_remove(&mut doc, &codex_cmd());
        let mut new = Some(doc.to_string());
        if new.as_deref() != Some(old.as_str()) {
            match read(&bak(&path)) {
                Ok(Some(b)) if parse_toml(Some(&b), &path).map(|d| d.to_string()).ok() == new => new = Some(b),
                Ok(None) if new.as_deref().is_some_and(|n| n.trim().is_empty()) => new = None,
                _ => {}
            }
        }
        changes.push(Change { path, old: Some(old), new });
    }
    let hj = p.codex_hooks_json();
    if hj.exists() {
        changes.push(json_edit(&hj, CODEX_EVENTS, &codex_cmd(), false)?);
    }
    commit(changes, dry)?;
    Ok(0)
}

fn status_codex(p: &Paths) -> String {
    let path = p.codex_config();
    let doc = match read(&path).and_then(|t| parse_toml(t.as_deref(), &path)) {
        Ok(d) => d,
        Err(e) => return format!("unreadable: {e}"),
    };
    let notify = notify_of(&doc);
    let mut have = doc.get("hooks").and_then(Item::as_table).map_or(0, |h| {
        CODEX_EVENTS.iter().filter(|e| toml_event_has(h, e, &codex_cmd())).count()
    });
    let hj = p.codex_hooks_json();
    if let Ok(h) = read(&hj).and_then(|t| json_hooks(t.as_deref(), &hj)) {
        have = have.max(CODEX_EVENTS.iter().filter(|e| event_has(&h, e, &codex_cmd())).count());
    }
    let n_ours = notify.as_deref().is_some_and(notify_is_ours);
    let base = match (n_ours, have) {
        (false, 0) => format!("not installed ({})", path.display()),
        (true, n) if n == CODEX_EVENTS.len() => format!("installed ({})", path.display()),
        (o, n) => format!(
            "partly installed: notify {}, {n}/{} hook events ({}); run install again",
            if o { "yes" } else { "no" },
            CODEX_EVENTS.len(),
            path.display()
        ),
    };
    match notify {
        Some(n) if !n_ours => format!("{base}; foreign entry: notify = {n:?}"),
        _ => base,
    }
}
