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
//!
//! Two kinds of hook command ([`Mode`]):
//!
//! ```text
//! report (default)  <abs mmux> agents report --from claude      → this machine's mmuxd (agent.report),
//!                                                                 else OSC 7501 to the agent's terminal
//! --tty             printf '\033]7501;state=working:app=claude\007' > the agent's terminal   (POSIX sh +
//!                   /proc or ps only: for machines without mmux, e.g. at the other end of `ssh`; one command per
//!                   event, the state is in the command; tmux DCS passthrough when $TMUX is set, screen
//!                   DCS when $STY is set)
//! --ssh HOST        --tty, installed on HOST over plain ssh (same merge and symlink rules; diff first)
//! ```
//!
//! "The agent's terminal": `/dev/tty` when the hook has one, else the tty of its
//! nearest ancestor that has one. Claude Code runs command hooks "in their own
//! session without a controlling terminal" (code.claude.com/docs/en/hooks), so
//! `/dev/tty` fails there and the ancestor (Claude Code itself) is the one; its
//! `terminalSequence` output only allows OSC 0/1/2/9/99/777, not 7501.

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
/// Ends every `--tty` hook command: how status / uninstall know ours.
pub const TTY_MARK: &str = "#mmux-agents";

/// Which hook commands to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `<mmux> agents report --from <app>` (the binary maps the hook JSON).
    Report,
    /// Dependency-free `printf … > tty`, one command per event.
    Tty,
}

/// OSC 7501 for `state` (`ended`: the session ended) as raw bytes, wrapped for
/// tmux (`$TMUX`: DCS passthrough, every ESC doubled; needs
/// `set -g allow-passthrough on`) or GNU screen (`$STY`: DCS).
pub fn osc_bytes(state: AgentState, app: &str, ended: bool, tmux: bool, screen: bool) -> Vec<u8> {
    let end = if ended { ":ended=1" } else { "" };
    let osc = format!("\x1b]7501;state={}:app={app}{end}\x07", state.as_str());
    let s = if tmux {
        format!("\x1bPtmux;{}\x1b\\", osc.replace('\x1b', "\x1b\x1b"))
    } else if screen {
        format!("\x1bP{osc}\x1b\\")
    } else {
        osc
    };
    s.into_bytes()
}

/// The `--tty` command for one event: OSC 7501 `state` (or `ended`) of `app`
/// to the agent's terminal, POSIX `sh` only, silent, always exit 0. The
/// ancestors' ttys come from `/proc/<pid>/fd/{0,1,2}` and the ppid from
/// `/proc/<pid>/stat` where there is a `/proc` (Linux, also BusyBox, whose `ps`
/// has no `-p`), else from `ps -o tty= / ppid= -p` (macOS, BSD).
pub fn tty_cmd(app: &str, state: AgentState, ended: bool) -> String {
    let end = if ended { ":ended=1" } else { "" };
    let body = format!("\\033]7501;state={}:app={app}{end}\\007", state.as_str());
    let tmux = format!("\\033Ptmux;{}\\033\\\\", body.replace("\\033", "\\033\\033"));
    let screen = format!("\\033P{body}\\033\\\\");
    format!(
        "o='{body}';[ -n \"$TMUX\" ]&&o='{tmux}'||{{ [ -n \"$STY\" ]&&o='{screen}'; }};\
         {{ printf \"$o\" >/dev/tty||{{ p=$PPID;while [ \"$p\" -gt 1 ];do \
         if [ -r /proc/$p/stat ];then t=;for f in 0 1 2;do l=$(readlink /proc/$p/fd/$f);\
         case $l in /dev/pts/*|/dev/tty?*)t=$l;break;;esac;done;s=$(cat /proc/$p/stat);s=${{s##*) }};set -- $s;n=$2;\
         else t=$(ps -o tty= -p \"$p\"|tr -d ' ');n=$(ps -o ppid= -p \"$p\"|tr -d ' ');fi;\
         case $t in ''|'?'|'??');;*)printf \"$o\" >\"/dev/${{t#/dev/}}\"&&break;;esac;\
         p=$n;done;}};}} 2>/dev/null;exit 0 {TTY_MARK}"
    )
}

/// One hook entry to install: (event, matcher, command).
pub type Planned = (&'static str, Option<&'static str>, String);

/// The Claude Code hooks of `mode`. `--tty` can't read the hook JSON, so the
/// Notification event gets two groups by `notification_type` matcher (documented
/// values; `|` = a list of exact strings).
pub fn claude_plan(mode: Mode) -> Vec<Planned> {
    if mode == Mode::Report {
        return CLAUDE_EVENTS.iter().map(|e| (*e, None, claude_cmd())).collect();
    }
    let t = |s| tty_cmd("claude", s, false);
    CLAUDE_EVENTS
        .iter()
        .flat_map(|e| -> Vec<Planned> {
            match *e {
                "SessionStart" => vec![(e, None, t(AgentState::Idle))],
                "PermissionRequest" => vec![(e, None, t(AgentState::Blocked))],
                "Notification" => vec![
                    (e, Some("permission_prompt|elicitation_dialog|elicitation_url_dialog"), t(AgentState::Blocked)),
                    (e, Some("idle_prompt"), t(AgentState::Idle)),
                ],
                "Stop" | "StopFailure" => vec![(e, None, t(AgentState::Done))],
                "SessionEnd" => vec![(e, None, tty_cmd("claude", AgentState::Idle, true))],
                _ => vec![(e, None, t(AgentState::Working))],
            }
        })
        .collect()
}

/// The Codex lifecycle hooks of `mode`.
pub fn codex_plan(mode: Mode) -> Vec<Planned> {
    if mode == Mode::Report {
        return CODEX_EVENTS.iter().map(|e| (*e, None, codex_cmd())).collect();
    }
    let t = |s| tty_cmd("codex", s, false);
    CODEX_EVENTS
        .iter()
        .map(|e| -> Planned {
            match *e {
                "SessionStart" | "Interrupt" => (e, None, t(AgentState::Idle)),
                "PermissionRequest" => (e, None, t(AgentState::Blocked)),
                "Stop" => (e, None, t(AgentState::Done)),
                "SessionEnd" => (e, None, tty_cmd("codex", AgentState::Idle, true)),
                _ => (e, None, t(AgentState::Working)),
            }
        })
        .collect()
}

/// Codex `notify` of `mode` (`--tty`: `sh -c`, Codex's JSON argument is ignored).
pub fn codex_notify_of(mode: Mode) -> Vec<String> {
    match mode {
        Mode::Report => codex_notify(),
        Mode::Tty => vec!["sh".into(), "-c".into(), tty_cmd("codex", AgentState::Done, false), "mmux-agents".into()],
    }
}

/// A hook command of ours for `app`, either kind.
pub fn is_our_cmd(c: &str, app: &str) -> bool {
    let report = if app == "claude" { claude_cmd() } else { codex_cmd() };
    c == report || (c.ends_with(TTY_MARK) && c.contains(&format!(":app={app}")))
}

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

const USAGE: &str = "\
usage: mmux agents hooks install|uninstall|status [claude|codex] [--dry-run] [--tty] [--ssh HOST [--yes]]
  --tty        dependency-free hooks: POSIX printf of OSC 7501 to the agent's terminal (no mmux needed)
  --ssh HOST   on HOST over ssh (implies --tty); shows the diff first, asks when stdin is a terminal";

/// `args` start after `hooks`. Exit code.
pub fn run(args: &[String]) -> i32 {
    let mut verb = None;
    let mut apps = Vec::new();
    let mut dry = false;
    let (mut mode, mut ssh, mut yes) = (Mode::Report, None::<String>, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dry-run" | "-n" => dry = true,
            "--tty" => mode = Mode::Tty,
            "--yes" | "-y" => yes = true,
            "--ssh" => match it.next() {
                Some(h) if !h.starts_with('-') => ssh = Some(h.clone()),
                _ => {
                    eprintln!("mmux agents hooks: --ssh needs a host\n{USAGE}");
                    return 2;
                }
            },
            x if x.starts_with("--ssh=") => ssh = Some(x["--ssh=".len()..].to_string()),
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
    let (paths, fs): (Paths, Box<dyn Fs>) = match &ssh {
        None => match Paths::from_env() {
            Ok(p) => (p, Box::new(LocalFs)),
            Err(e) => {
                eprintln!("mmux agents hooks: {e}");
                return 1;
            }
        },
        Some(host) => {
            // the other machine has no mmux (or not this one): only --tty hooks make sense there
            mode = Mode::Tty;
            match RemoteFs::fetch(host, yes) {
                Ok((p, r)) => (p, Box::new(r)),
                Err(e) => {
                    eprintln!("mmux agents hooks: {host}: {e}");
                    return 1;
                }
            }
        }
    };
    let fs = fs.as_ref();
    let mut code = 0;
    for app in &apps {
        let r = match (verb.as_str(), app.as_str()) {
            ("status", "claude") => Ok(status_claude(fs, &paths)).map(|s| {
                println!("claude: {s}");
                0
            }),
            ("status", _) => Ok(status_codex(fs, &paths)).map(|s| {
                println!("codex: {s}");
                0
            }),
            ("install", "claude") => install_claude(fs, &paths, mode, dry),
            ("install", _) => install_codex(fs, &paths, mode, dry),
            ("uninstall", "claude") => uninstall_claude(fs, &paths, dry),
            (_, _) => uninstall_codex(fs, &paths, dry),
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
    let short = |v: Option<&str>| v.filter(|v| !v.is_empty() && v.len() <= 4096).map(str::to_owned);
    let report = |state: Option<AgentState>, ended: bool, event: &str, detail: Option<String>| AgentReportParams {
        state,
        ended,
        app: Some(app.to_string()),
        event: Some(event.to_string()),
        detail: detail.map(|d| clip(&d)),
        cwd: short(s("cwd")),
        session: short(s("session_id").or_else(|| s("thread-id"))),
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

/// Where the config files are: this machine, or another over ssh.
trait Fs {
    /// The file's text; `None` = no such file.
    fn read(&self, p: &Path) -> Result<Option<String>, String>;
    fn exists(&self, p: &Path) -> bool { matches!(self.read(p), Ok(Some(_))) }
    /// Apply (or print, with `dry`) the changes; `true`: something changed (or would).
    fn commit(&self, changes: Vec<Change>, dry: bool) -> Result<bool, String>;
}

struct LocalFs;

impl Fs for LocalFs {
    fn read(&self, p: &Path) -> Result<Option<String>, String> { read(p) }
    fn exists(&self, p: &Path) -> bool { p.exists() }
    fn commit(&self, changes: Vec<Change>, dry: bool) -> Result<bool, String> { commit(changes, dry) }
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
fn restore_json(fs: &dyn Fs, path: &Path, new: String) -> String {
    let Ok(Some(b)) = fs.read(&bak(path)) else { return new };
    match (serde_json::from_str::<Value>(&b), serde_json::from_str::<Value>(&new)) {
        (Ok(x), Ok(y)) if x == y => b,
        _ => new,
    }
}

// ---------------------------------------------------------------- JSON hooks (Claude Code settings.json, Codex hooks.json)

fn our_handler(cmd: &str) -> Value {
    json!({"type": "command", "command": cmd, "timeout": TIMEOUT_S})
}

fn cmd_of(h: &Value) -> &str { h.get("command").and_then(Value::as_str).unwrap_or_default() }

/// Groups of `event` in a hooks object.
fn groups<'a>(hooks: &'a Map<String, Value>, event: &str) -> impl Iterator<Item = &'a Value> {
    hooks.get(event).and_then(Value::as_array).into_iter().flatten()
}

/// A group of `event` with this matcher holds this exact command.
fn group_has(hooks: &Map<String, Value>, event: &str, matcher: Option<&str>, cmd: &str) -> bool {
    groups(hooks, event).any(|g| {
        g.get("matcher").and_then(Value::as_str) == matcher && g.get("hooks").and_then(Value::as_array).is_some_and(|hs| hs.iter().any(|h| cmd_of(h) == cmd))
    })
}

/// `event` has a command of ours for `app` (either kind).
fn event_has(hooks: &Map<String, Value>, event: &str, app: &str) -> bool {
    groups(hooks, event).any(|g| g.get("hooks").and_then(Value::as_array).is_some_and(|hs| hs.iter().any(|h| is_our_cmd(cmd_of(h), app))))
}

/// Which kind of ours is installed (the first seen).
fn json_mode(hooks: &Map<String, Value>, app: &str) -> Option<Mode> {
    let c = hooks.values().filter_map(Value::as_array).flatten().filter_map(|g| g.get("hooks")?.as_array()).flatten().map(cmd_of).find(|c| is_our_cmd(c, app))?;
    Some(if c.ends_with(TTY_MARK) { Mode::Tty } else { Mode::Report })
}

/// Commands that look like a report hook but aren't exactly ours.
fn json_foreign(hooks: &Map<String, Value>, cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for gs in hooks.values().filter_map(Value::as_array) {
        for g in gs {
            for h in g.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                if let Some(c) = h.get("command").and_then(Value::as_str) {
                    if c != cmd && c.contains("agents report") && !c.ends_with(TTY_MARK) && !out.iter().any(|o| o == c) {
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

fn json_add(hooks: &mut Map<String, Value>, plan: &[Planned]) {
    for (ev, matcher, cmd) in plan {
        if group_has(hooks, ev, *matcher, cmd) {
            continue;
        }
        let entry = hooks.entry(ev.to_string()).or_insert_with(|| Value::Array(vec![]));
        if !entry.is_array() {
            *entry = Value::Array(vec![]);
        }
        if let Value::Array(a) = entry {
            a.push(match matcher {
                Some(m) => json!({"matcher": m, "hooks": [our_handler(cmd)]}),
                None => json!({"hooks": [our_handler(cmd)]}),
            });
        }
    }
}

/// Remove our handlers for which `drop(command)` holds.
fn json_remove(hooks: &mut Map<String, Value>, drop: impl Fn(&str) -> bool) {
    for gs in hooks.values_mut() {
        let Value::Array(gs) = gs else { continue };
        gs.retain_mut(|g| {
            let Some(Value::Array(hs)) = g.get_mut("hooks") else { return true };
            let before = hs.len();
            hs.retain(|h| !drop(cmd_of(h)));
            // drop a group only when it held ours and nothing else is left
            !(hs.is_empty() && before > 0)
        });
    }
    hooks.retain(|_, gs| !matches!(gs, Value::Array(a) if a.is_empty()));
}

/// Install `plan` (`add`; ours that aren't in it, e.g. the other mode's, go) or
/// remove all of `app`'s in a JSON settings file. Bytes outside the top-level
/// `hooks` value are kept exactly.
fn json_edit(fs: &dyn Fs, path: &Path, app: &str, plan: &[Planned], add: bool) -> Result<Change, String> {
    let old = fs.read(path)?;
    let mut hooks = json_hooks(old.as_deref(), path)?;
    let before = hooks.clone();
    if add {
        json_remove(&mut hooks, |c| is_our_cmd(c, app) && !plan.iter().any(|p| p.2 == c));
        json_add(&mut hooks, plan);
    } else {
        json_remove(&mut hooks, |c| is_our_cmd(c, app));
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
        let n = new.map(|n| restore_json(fs, path, n));
        // we created the file and nothing else is in it: remove it
        match (&n, fs.exists(&bak(path))) {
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

fn install_claude(fs: &dyn Fs, p: &Paths, mode: Mode, dry: bool) -> Result<i32, String> {
    let c = json_edit(fs, &p.claude_settings, "claude", &claude_plan(mode), true)?;
    fs.commit(vec![c], dry)?;
    Ok(0)
}

fn uninstall_claude(fs: &dyn Fs, p: &Paths, dry: bool) -> Result<i32, String> {
    let c = json_edit(fs, &p.claude_settings, "claude", &[], false)?;
    fs.commit(vec![c], dry)?;
    Ok(0)
}

fn status_claude(fs: &dyn Fs, p: &Paths) -> String {
    let path = &p.claude_settings;
    let text = match fs.read(path) {
        Ok(t) => t,
        Err(e) => return format!("unreadable: {e}"),
    };
    let hooks = match json_hooks(text.as_deref(), path) {
        Ok(h) => h,
        Err(e) => return format!("unreadable: {e}"),
    };
    let cmd = claude_cmd();
    let have = CLAUDE_EVENTS.iter().filter(|e| event_has(&hooks, e, "claude")).count();
    let foreign = json_foreign(&hooks, &cmd);
    let base = state_word(have, CLAUDE_EVENTS.len(), path) + mode_word(json_mode(&hooks, "claude"));
    if foreign.is_empty() {
        base
    } else {
        format!("{base}; foreign entry: {}", foreign.join(", "))
    }
}

fn mode_word(m: Option<Mode>) -> &'static str {
    match m {
        Some(Mode::Tty) => " [--tty]",
        _ => "",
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
    n == codex_notify().as_slice() || (n.len() == 4 && n[0] == "sh" && n[1] == "-c" && is_our_cmd(&n[2], "codex"))
}

fn toml_hooks_mut<'a>(doc: &'a mut DocumentMut, path: &Path) -> Result<&'a mut Table, String> {
    if doc.get("hooks").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("hooks", Item::Table(t));
    }
    doc["hooks"].as_table_mut().ok_or_else(|| format!("{}: `hooks` is not a table; edit it by hand", path.display()))
}

fn toml_group_has(g: &Table, is: &dyn Fn(&str) -> bool) -> bool {
    g.get("hooks")
        .and_then(Item::as_array_of_tables)
        .is_some_and(|hs| hs.iter().any(|h| h.get("command").and_then(Item::as_str).is_some_and(is)))
}

fn toml_event_has(hooks: &Table, ev: &str, is: &dyn Fn(&str) -> bool) -> bool {
    hooks.get(ev).and_then(Item::as_array_of_tables).is_some_and(|gs| gs.iter().any(|g| toml_group_has(g, is)))
}

fn toml_add(hooks: &mut Table, plan: &[Planned]) -> Result<(), String> {
    for (ev, _, cmd) in plan {
        if toml_event_has(hooks, ev, &|c| c == cmd) {
            continue;
        }
        if hooks.get(ev).is_none() {
            hooks.insert(ev, Item::ArrayOfTables(ArrayOfTables::new()));
        }
        let gs = hooks[*ev].as_array_of_tables_mut().ok_or_else(|| format!("hooks.{ev} is not an array of tables; edit it by hand"))?;
        let mut h = Table::new();
        h.insert("type", toml_edit::value("command"));
        h.insert("command", toml_edit::value(cmd.as_str()));
        h.insert("timeout", toml_edit::value(TIMEOUT_S));
        let mut inner = ArrayOfTables::new();
        inner.push(h);
        let mut g = Table::new();
        g.insert("hooks", Item::ArrayOfTables(inner));
        gs.push(g);
    }
    Ok(())
}

/// Remove our handlers for which `drop(command)` holds.
fn toml_remove(doc: &mut DocumentMut, drop: &dyn Fn(&str) -> bool) {
    let Some(hooks) = doc.get_mut("hooks").and_then(Item::as_table_mut) else { return };
    let is = |h: &Table| h.get("command").and_then(Item::as_str).is_some_and(drop);
    for (_, gs) in hooks.iter_mut() {
        let Some(gs) = gs.as_array_of_tables_mut() else { continue };
        gs.retain(|g| !toml_group_has(g, drop) || {
            // keep the group if it also holds someone else's handlers
            g.get("hooks").and_then(Item::as_array_of_tables).is_some_and(|hs| hs.iter().any(|h| !is(h)))
        });
        for g in gs.iter_mut() {
            if let Some(hs) = g.get_mut("hooks").and_then(Item::as_array_of_tables_mut) {
                hs.retain(|h| !is(h));
            }
        }
    }
    hooks.retain(|_, gs| !gs.as_array_of_tables().is_some_and(ArrayOfTables::is_empty));
    if hooks.is_empty() {
        doc.remove("hooks");
    }
}

fn install_codex(fs: &dyn Fs, p: &Paths, mode: Mode, dry: bool) -> Result<i32, String> {
    let path = p.codex_config();
    let old = fs.read(&path)?;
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
        Some(n) if n == codex_notify_of(mode) => {}
        Some(_) => {
            // ours, the other mode: switch
            let mut a = toml_edit::Array::new();
            for s in codex_notify_of(mode) {
                a.push(s);
            }
            doc.insert("notify", toml_edit::value(a));
        }
        None if doc.get("notify").is_some() => {
            eprintln!("codex: `notify` in {} is not an array; changed nothing", path.display());
            return Ok(EXIT_FOREIGN);
        }
        None => {
            let mut a = toml_edit::Array::new();
            for s in codex_notify_of(mode) {
                a.push(s);
            }
            doc.insert("notify", toml_edit::value(a));
        }
    }
    let plan = codex_plan(mode);
    let mut changes = Vec::new();
    // Codex loads both hooks.json and inline [hooks] (and warns); use the one already there.
    let hj = p.codex_hooks_json();
    if fs.exists(&hj) && doc.get("hooks").is_none() {
        changes.push(json_edit(fs, &hj, "codex", &plan, true)?);
    } else {
        toml_remove(&mut doc, &|c| is_our_cmd(c, "codex") && !plan.iter().any(|p| p.2 == c));
        let hooks = toml_hooks_mut(&mut doc, &path)?;
        toml_add(hooks, &plan)?;
    }
    let new = doc.to_string();
    changes.insert(0, Change { path, new: Some(new), old });
    if fs.commit(changes, dry)? && !dry {
        // public docs (learn.chatgpt.com/docs/hooks): "Non-managed hooks must be reviewed and
        // trusted before they run"; until then Codex skips them silently (only `notify` runs)
        println!("codex: open Codex and run /hooks to review and trust the mmux hooks; until then Codex skips them (only `notify` reports, at turn end)");
    }
    Ok(0)
}

fn uninstall_codex(fs: &dyn Fs, p: &Paths, dry: bool) -> Result<i32, String> {
    let path = p.codex_config();
    let mut changes = Vec::new();
    if let Some(old) = fs.read(&path)? {
        let mut doc = parse_toml(Some(&old), &path)?;
        if notify_of(&doc).is_some_and(|n| notify_is_ours(&n)) {
            doc.remove("notify");
        }
        toml_remove(&mut doc, &|c| is_our_cmd(c, "codex"));
        let mut new = Some(doc.to_string());
        if new.as_deref() != Some(old.as_str()) {
            match fs.read(&bak(&path)) {
                Ok(Some(b)) if parse_toml(Some(&b), &path).map(|d| d.to_string()).ok() == new => new = Some(b),
                Ok(None) if new.as_deref().is_some_and(|n| n.trim().is_empty()) => new = None,
                _ => {}
            }
        }
        changes.push(Change { path, old: Some(old), new });
    }
    let hj = p.codex_hooks_json();
    if fs.exists(&hj) {
        changes.push(json_edit(fs, &hj, "codex", &[], false)?);
    }
    fs.commit(changes, dry)?;
    Ok(0)
}

fn status_codex(fs: &dyn Fs, p: &Paths) -> String {
    let path = p.codex_config();
    let doc = match fs.read(&path).and_then(|t| parse_toml(t.as_deref(), &path)) {
        Ok(d) => d,
        Err(e) => return format!("unreadable: {e}"),
    };
    let notify = notify_of(&doc);
    let ours = |c: &str| is_our_cmd(c, "codex");
    let mut have = doc.get("hooks").and_then(Item::as_table).map_or(0, |h| CODEX_EVENTS.iter().filter(|e| toml_event_has(h, e, &ours)).count());
    let hj = p.codex_hooks_json();
    if let Ok(h) = fs.read(&hj).and_then(|t| json_hooks(t.as_deref(), &hj)) {
        have = have.max(CODEX_EVENTS.iter().filter(|e| event_has(&h, e, "codex")).count());
    }
    let n_ours = notify.as_deref().is_some_and(notify_is_ours);
    let tty = notify.as_deref().is_some_and(|n| n.first().is_some_and(|a| a == "sh"));
    let base = match (n_ours, have) {
        (false, 0) => format!("not installed ({})", path.display()),
        (true, n) if n == CODEX_EVENTS.len() => format!("installed ({}){}", path.display(), mode_word(tty.then_some(Mode::Tty))),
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

// ---------------------------------------------------------------- --ssh HOST

/// The config files of another machine, read once over ssh (`ssh HOST sh -s`,
/// script on stdin, so the remote login shell may be anything), written back
/// with one more ssh after the diff was shown. Same rules as [`commit`]: a
/// backup once, a symlink is written where it points, temp file + rename.
struct RemoteFs {
    host: String,
    files: std::collections::HashMap<PathBuf, Option<String>>,
    /// Apply without asking (else: ask when stdin is a terminal).
    yes: bool,
}

/// `s` as one single-quoted POSIX shell word.
fn sq(s: &str) -> String { format!("'{}'", s.replace('\'', "'\\''")) }

/// `ssh HOST sh -s` with `script` on stdin: stdout, or why not.
fn ssh_sh(host: &str, script: &str) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let ssh = std::env::var("MMUX_HOOKS_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into());
    let mut child = std::process::Command::new(&ssh)
        .args(["-T", "--", host, "sh", "-s"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{ssh}: {e}"))?;
    child.stdin.take().ok_or("ssh: no stdin")?.write_all(script.as_bytes()).map_err(|e| format!("ssh: {e}"))?;
    let out = child.wait_with_output().map_err(|e| format!("ssh: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ssh failed ({}): {}", out.status, err.trim()));
    }
    Ok(out.stdout)
}

impl RemoteFs {
    /// The remote's `$CLAUDE_CONFIG_DIR` / `$CODEX_HOME` (else `~/.claude`, `~/.codex`)
    /// and every file install / uninstall / status may read, with their backups.
    fn fetch(host: &str, yes: bool) -> Result<(Paths, RemoteFs), String> {
        let script = r#"c=${CLAUDE_CONFIG_DIR:-$HOME/.claude}; x=${CODEX_HOME:-$HOME/.codex}
printf '%s\n%s\n' "$c" "$x"
for f in "$c/settings.json" "$c/settings.json.mmux-bak" "$x/config.toml" "$x/config.toml.mmux-bak" "$x/hooks.json" "$x/hooks.json.mmux-bak"; do
  if [ -f "$f" ]; then printf '%s\n' "$(wc -c <"$f" | tr -d ' ')"; cat "$f"; else echo -; fi
done
"#;
        let out = ssh_sh(host, script)?;
        let mut rest = &out[..];
        fn line(rest: &mut &[u8]) -> Result<String, String> {
            let i = rest.iter().position(|&b| b == b'\n').ok_or("short answer from the remote script")?;
            let l = String::from_utf8_lossy(&rest[..i]).into_owned();
            *rest = &rest[i + 1..];
            Ok(l)
        }
        let (c, x) = (PathBuf::from(line(&mut rest)?), PathBuf::from(line(&mut rest)?));
        if !c.is_absolute() || !x.is_absolute() {
            return Err("the remote has no HOME".into());
        }
        let paths = Paths { claude_settings: c.join("settings.json"), codex_dir: x };
        let all = [paths.claude_settings.clone(), paths.codex_config(), paths.codex_hooks_json()];
        let mut files = std::collections::HashMap::new();
        for p in all {
            for f in [p.clone(), bak(&p)] {
                let n = line(&mut rest)?;
                let text = match n.as_str() {
                    "-" => None,
                    n => {
                        let n: usize = n.parse().map_err(|_| format!("bad size {n:?} from the remote script"))?;
                        if rest.len() < n {
                            return Err("short answer from the remote script".into());
                        }
                        let t = String::from_utf8(rest[..n].to_vec()).map_err(|_| format!("{}: not UTF-8; left unchanged", f.display()))?;
                        rest = &rest[n..];
                        Some(t)
                    }
                };
                files.insert(f, text);
            }
        }
        Ok((paths, RemoteFs { host: host.into(), files, yes }))
    }
}

impl Fs for RemoteFs {
    fn read(&self, p: &Path) -> Result<Option<String>, String> {
        self.files.get(p).cloned().ok_or_else(|| format!("{}: not fetched from {}", p.display(), self.host))
    }

    fn commit(&self, changes: Vec<Change>, dry: bool) -> Result<bool, String> {
        let changes: Vec<Change> = changes.into_iter().filter(|c| c.old != c.new).collect();
        if changes.is_empty() {
            println!("{}: no change", self.host);
            return Ok(false);
        }
        // the diff first, always
        for c in &changes {
            print!("{}", diff(&c.path, c.old.as_deref().unwrap_or(""), c.new.as_deref().unwrap_or("")).replacen("--- ", &format!("--- {}:", self.host), 1).replacen("+++ ", &format!("+++ {}:", self.host), 1));
        }
        if dry {
            return Ok(true);
        }
        if !self.yes && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            use std::io::Write;
            print!("apply to {}? [y/N] ", self.host);
            let _ = std::io::stdout().flush();
            let mut a = String::new();
            let _ = std::io::stdin().read_line(&mut a);
            if !matches!(a.trim(), "y" | "Y" | "yes") {
                println!("nothing changed");
                return Ok(false);
            }
        }
        let mut script = String::from("set -u\numask 077\n");
        for c in &changes {
            let f = sq(&c.path.to_string_lossy());
            script += &format!("f={f}\n");
            match &c.new {
                Some(new) => {
                    // a symlink (dotfile managers): write the file it points to, keep the link
                    script += "t=$f; n=0\nwhile [ -L \"$t\" ] && [ $n -lt 16 ]; do l=$(readlink \"$t\"); case $l in /*) t=$l;; *) t=$(dirname \"$t\")/$l;; esac; n=$((n+1)); done\n";
                    script += "if [ -e \"$f\" ] && [ ! -e \"$f.mmux-bak\" ]; then cat \"$f\" > \"$f.mmux-bak\" || exit 1; fi\n";
                    script += "mkdir -p \"$(dirname \"$t\")\" || exit 1\n";
                    script += "rm -f \"$t.mmux-tmp\"; if [ -e \"$t\" ]; then cp -p \"$t\" \"$t.mmux-tmp\" || exit 1; fi\n";
                    script += &format!("printf '%s' {} > \"$t.mmux-tmp\" && mv -f \"$t.mmux-tmp\" \"$t\" || exit 1\n", sq(new));
                }
                None => script += "rm -f \"$f\" || exit 1\n",
            }
        }
        script += "echo mmux-hooks-ok\n";
        let out = ssh_sh(&self.host, &script)?;
        if !String::from_utf8_lossy(&out).contains("mmux-hooks-ok") {
            return Err("the remote script did not finish".into());
        }
        for c in &changes {
            println!("updated {}:{}", self.host, c.path.display());
        }
        Ok(true)
    }
}
