//! `mmux agents hooks install|uninstall|status claude|codex` against temp
//! HOME / CLAUDE_CONFIG_DIR / CODEX_HOME (never the real ones), plus the hook
//! event → state table (harness/agents/beads/a13-hooks.md).

#[allow(dead_code)]
#[path = "../src/agents/hooks.rs"]
mod hooks;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use mmux_proto::labels::AgentState;
use serde_json::{json, Value};

/// The installer writes the absolute path of the running `mmux` (a14).
const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
fn claude_cmd() -> String { format!("{MMUX} agents report --from claude") }
fn codex_cmd() -> String { format!("{MMUX} agents report --from codex") }

/// Files under the real `$HOME` a buggy installer would touch; snapshot of
/// their (exists, mtime) before the test, compared after.
struct RealHome {
    home: Option<PathBuf>,
    snap: Vec<(PathBuf, Option<SystemTime>)>,
}

impl RealHome {
    fn snapshot() -> RealHome {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut snap = Vec::new();
        if let Some(h) = &home {
            for rel in [
                ".claude/settings.json",
                ".claude/settings.json.mmux-bak",
                ".codex/config.toml",
                ".codex/config.toml.mmux-bak",
                ".codex/hooks.json",
                ".codex/hooks.json.mmux-bak",
            ] {
                let p = h.join(rel);
                let m = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                snap.push((p, m));
            }
        }
        RealHome { home, snap }
    }
    fn check(&self) {
        for (p, m) in &self.snap {
            let now = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            assert_eq!(&now, m, "real {} was touched", p.display());
        }
    }
}

struct Env {
    dir: tempfile::TempDir,
    real: RealHome,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Env {
    fn new() -> Env {
        let real = RealHome::snapshot();
        let dir = tempfile::tempdir().unwrap();
        for d in ["home", "claude", "codex", "xdg-config", "xdg-cache"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        if let Some(h) = &real.home {
            assert!(!dir.path().starts_with(h), "temp dir must not live under the real HOME");
        }
        Env { dir, real }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    fn settings(&self) -> PathBuf {
        self.p("claude/settings.json")
    }
    fn codex(&self) -> PathBuf {
        self.p("codex/config.toml")
    }
    fn run(&self, args: &[&str]) -> Out {
        let o = Command::new(env!("CARGO_BIN_EXE_mmux"))
            .args(["agents", "hooks"])
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.p("home"))
            .env("XDG_CONFIG_HOME", self.p("xdg-config"))
            .env("XDG_CACHE_HOME", self.p("xdg-cache"))
            .env("CLAUDE_CONFIG_DIR", self.p("claude"))
            .env("CODEX_HOME", self.p("codex"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let out = Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into(),
            stderr: String::from_utf8_lossy(&o.stderr).into(),
        };
        // grep: no path under the real $HOME shows up in what the installer did
        if let Some(h) = &self.real.home {
            let h = h.display().to_string();
            // the installed command names this binary, which may live under $HOME (a14)
            let (so, se) = (out.stdout.replace(MMUX, "<mmux>"), out.stderr.replace(MMUX, "<mmux>"));
            assert!(!so.contains(&h) && !se.contains(&h), "real HOME in output: {so} {se}");
        }
        out
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.real.check();
        }
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn bak(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.mmux-bak", p.display()))
}

/// Events in a hooks object whose groups hold `cmd`.
fn json_events_with(hooks: &Value, cmd: &str) -> Vec<String> {
    let mut v: Vec<String> = hooks
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, gs)| {
            gs.as_array().unwrap().iter().any(|g| g["hooks"].as_array().unwrap().iter().any(|h| h["command"] == cmd))
        })
        .map(|(k, _)| k.clone())
        .collect();
    v.sort();
    v
}

fn sorted(events: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = events.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

const USER_SETTINGS: &str = r#"{
    "model": "opus",
    "permissions": { "allow": ["Bash(ls)"],   "deny": [] },
    "hooks": {
        "PreToolUse": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "/usr/local/bin/guard.sh" } ] } ],
        "Stop": [ { "hooks": [ { "type": "command", "command": "say done" } ] } ]
    },
    "env": {"A": "1"}
}
"#;

#[test]
fn claude_install_into_empty_dir() {
    let e = Env::new();
    let o = e.run(&["install", "claude"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&read(&e.settings())).unwrap();
    assert_eq!(json_events_with(&v["hooks"], &claude_cmd()), sorted(hooks::CLAUDE_EVENTS));
    let h = &v["hooks"]["Stop"][0]["hooks"][0];
    assert_eq!(h["type"], "command");
    assert!(h["timeout"].as_i64().unwrap() <= 5);
    assert!(!bak(&e.settings()).exists(), "nothing to back up");
    // CLAUDE_CONFIG_DIR wins over HOME/.claude
    assert!(!e.p("home/.claude").exists());
    assert!(e.run(&["status", "claude"]).stdout.starts_with("claude: installed"));
    // uninstall of a file we created removes it
    assert_eq!(e.run(&["uninstall", "claude"]).code, 0);
    assert!(!e.settings().exists());
    assert!(e.run(&["status", "claude"]).stdout.starts_with("claude: not installed"));
}

#[test]
fn claude_user_hooks_kept() {
    let e = Env::new();
    std::fs::write(e.settings(), USER_SETTINGS).unwrap();
    let o = e.run(&["install", "claude"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let new = read(&e.settings());
    // byte-identical outside `hooks`
    let pre = &USER_SETTINGS[..USER_SETTINGS.find("\"hooks\": ").unwrap() + 9];
    let post = &USER_SETTINGS[USER_SETTINGS.find(",\n    \"env\"").unwrap()..];
    assert!(new.starts_with(pre), "prefix changed:\n{new}");
    assert!(new.ends_with(post), "suffix changed:\n{new}");
    let v: Value = serde_json::from_str(&new).unwrap();
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "/usr/local/bin/guard.sh");
    assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Bash");
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
    assert_eq!(json_events_with(&v["hooks"], &claude_cmd()), sorted(hooks::CLAUDE_EVENTS));
    assert_eq!(read(&bak(&e.settings())), USER_SETTINGS, "backup = the original");

    // uninstall restores the user's file exactly
    assert_eq!(e.run(&["uninstall", "claude"]).code, 0);
    assert_eq!(read(&e.settings()), USER_SETTINGS);

    // the user adds a hook while ours are installed: uninstall keeps both of theirs
    assert_eq!(e.run(&["install", "claude"]).code, 0);
    let mut v: Value = serde_json::from_str(&read(&e.settings())).unwrap();
    v["hooks"]["Notification"].as_array_mut().unwrap().push(json!({"hooks": [{"type": "command", "command": "notify-send hi"}]}));
    std::fs::write(e.settings(), serde_json::to_string_pretty(&v).unwrap()).unwrap();
    assert_eq!(e.run(&["uninstall", "claude"]).code, 0);
    let v: Value = serde_json::from_str(&read(&e.settings())).unwrap();
    assert_eq!(json_events_with(&v["hooks"], &claude_cmd()), Vec::<String>::new());
    assert_eq!(v["hooks"]["Notification"][0]["hooks"][0]["command"], "notify-send hi");
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "/usr/local/bin/guard.sh");
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
    assert_eq!(v["model"], "opus");
    assert_eq!(read(&bak(&e.settings())), USER_SETTINGS, "backup written once");
}

#[test]
fn claude_install_twice_is_no_change_and_dry_run_writes_nothing() {
    let e = Env::new();
    std::fs::write(e.settings(), USER_SETTINGS).unwrap();
    let d = e.run(&["install", "claude", "--dry-run"]);
    assert_eq!(d.code, 0, "{}", d.stderr);
    assert!(d.stdout.contains("\n+") && d.stdout.contains(&claude_cmd()), "{}", d.stdout);
    assert_eq!(read(&e.settings()), USER_SETTINGS, "dry run wrote");
    assert!(!bak(&e.settings()).exists());

    assert_eq!(e.run(&["install", "claude"]).code, 0);
    let once = read(&e.settings());
    let o = e.run(&["install", "claude"]);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("no change"), "{}", o.stdout);
    assert_eq!(read(&e.settings()), once);
}

#[test]
fn claude_bad_json_left_alone_and_foreign_entry_reported() {
    let e = Env::new();
    std::fs::write(e.settings(), "{ \"hooks\": ").unwrap();
    let o = e.run(&["install", "claude"]);
    assert_eq!(o.code, 1);
    assert_eq!(read(&e.settings()), "{ \"hooks\": ");

    let foreign = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "/opt/old/mmux agents report --from claude"}]}]}}"#;
    std::fs::write(e.settings(), foreign).unwrap();
    let s = e.run(&["status", "claude"]);
    assert!(s.stdout.contains("not installed") && s.stdout.contains("foreign entry"), "{}", s.stdout);
    // install keeps the foreign one (not ours)
    assert_eq!(e.run(&["install", "claude"]).code, 0);
    let v: Value = serde_json::from_str(&read(&e.settings())).unwrap();
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "/opt/old/mmux agents report --from claude");
}

const USER_TOML: &str = r#"# my codex config
model = "gpt-5" # inline comment

[profiles.fast]
# fast profile
model = "gpt-5-mini"
"#;

#[test]
fn codex_install_keeps_comments_and_uninstalls_cleanly() {
    let e = Env::new();
    std::fs::write(e.codex(), USER_TOML).unwrap();
    let o = e.run(&["install", "codex"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let new = read(&e.codex());
    for line in USER_TOML.lines() {
        assert!(new.contains(line), "lost `{line}`:\n{new}");
    }
    let doc: toml_edit::DocumentMut = new.parse().unwrap();
    let notify: Vec<&str> = doc["notify"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(notify, [MMUX, "agents", "report", "--from", "codex"]);
    let h = doc["hooks"].as_table().unwrap();
    for ev in hooks::CODEX_EVENTS {
        let g = &h[*ev].as_array_of_tables().unwrap().get(0).unwrap()["hooks"];
        let t = g.as_array_of_tables().unwrap().get(0).unwrap();
        assert_eq!(t["command"].as_str(), Some(codex_cmd().as_str()), "{ev}");
        assert_eq!(t["type"].as_str(), Some("command"));
    }
    assert_eq!(doc["profiles"]["fast"]["model"].as_str(), Some("gpt-5-mini"));
    assert!(e.run(&["status", "codex"]).stdout.starts_with("codex: installed"));

    let o = e.run(&["install", "codex"]);
    assert!(o.stdout.contains("no change"), "{}", o.stdout);
    assert_eq!(read(&e.codex()), new);

    assert_eq!(e.run(&["uninstall", "codex"]).code, 0);
    assert_eq!(read(&e.codex()), USER_TOML);
    assert!(e.run(&["status", "codex"]).stdout.starts_with("codex: not installed"));
}

#[test]
fn codex_foreign_notify_exits_3_and_changes_nothing() {
    let e = Env::new();
    let cfg = format!("notify = [\"python3\", \"/home/me/notify.py\"]\n{USER_TOML}");
    std::fs::write(e.codex(), &cfg).unwrap();
    let o = e.run(&["install", "codex"]);
    assert_eq!(o.code, 3, "{} {}", o.stdout, o.stderr);
    assert!(o.stderr.contains("chain") && o.stderr.contains("mmux agents report --from codex"), "{}", o.stderr);
    assert_eq!(read(&e.codex()), cfg);
    assert!(!bak(&e.codex()).exists());
    assert!(e.run(&["status", "codex"]).stdout.contains("foreign entry"));
}

#[test]
fn codex_into_empty_dir_and_existing_hooks_json() {
    let e = Env::new();
    assert_eq!(e.run(&["install", "codex"]).code, 0);
    assert!(read(&e.codex()).contains("[[hooks.Stop]]"));
    assert_eq!(e.run(&["uninstall", "codex"]).code, 0);
    assert!(!e.codex().exists(), "we created it, uninstall removes it");

    // a hooks.json already there: ours go in it, not inline (Codex warns on both)
    let hj = e.p("codex/hooks.json");
    let user = "{\n  \"hooks\": {\n    \"PreToolUse\": [{\"matcher\": \"^Bash$\", \"hooks\": [{\"type\": \"command\", \"command\": \"policy.py\"}]}]\n  }\n}\n";
    std::fs::write(&hj, user).unwrap();
    assert_eq!(e.run(&["install", "codex"]).code, 0);
    assert!(!read(&e.codex()).contains("hooks."));
    let v: Value = serde_json::from_str(&read(&hj)).unwrap();
    assert_eq!(json_events_with(&v["hooks"], &codex_cmd()), sorted(hooks::CODEX_EVENTS));
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "policy.py");
    assert!(e.run(&["status", "codex"]).stdout.starts_with("codex: installed"));
    assert_eq!(e.run(&["uninstall", "codex"]).code, 0);
    assert_eq!(read(&hj), user);
}

#[test]
fn usage_errors() {
    let e = Env::new();
    assert_eq!(e.run(&[]).code, 2);
    assert_eq!(e.run(&["install"]).code, 2);
    assert_eq!(e.run(&["install", "gemini"]).code, 2);
    let s = e.run(&["status"]);
    assert_eq!(s.code, 0);
    assert!(s.stdout.contains("claude: not installed") && s.stdout.contains("codex: not installed"), "{}", s.stdout);
}

#[test]
fn map_event_table() {
    use AgentState::*;
    let m = |app: &str, v: Value| hooks::map_event(app, &v);
    let st = |app: &str, v: Value| m(app, v).and_then(|r| r.state);
    let ev = |name: &str| json!({"session_id": "s", "cwd": "/w", "hook_event_name": name, "tool_name": "Bash"});
    let note = |kind: &str| json!({"hook_event_name": "Notification", "message": "Claude needs your permission", "notification_type": kind});

    // Claude Code (code.claude.com/docs/en/hooks)
    for (name, want) in [
        ("SessionStart", Idle),
        ("UserPromptSubmit", Working),
        ("PreToolUse", Working),
        ("PostToolUse", Working),
        ("PostToolUseFailure", Working),
        ("PermissionRequest", Blocked),
        ("Stop", Done),
        ("StopFailure", Done),
    ] {
        let r = m("claude", ev(name)).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(r.state, Some(want), "{name}");
        assert!(!r.ended);
        assert_eq!(r.app.as_deref(), Some("claude"));
        assert_eq!(r.event.as_deref(), Some(name));
    }
    assert_eq!(m("claude", ev("PermissionRequest")).unwrap().detail.as_deref(), Some("permission: Bash"));
    assert_eq!(m("claude", ev("Stop")).unwrap().detail.as_deref(), Some("turn complete"));
    for (kind, want) in [
        ("permission_prompt", Some(Blocked)),
        ("elicitation_dialog", Some(Blocked)),
        ("elicitation_url_dialog", Some(Blocked)),
        ("idle_prompt", Some(Idle)),
        ("auth_success", None),
        ("plugin_notification", None),
    ] {
        assert_eq!(st("claude", note(kind)), want, "{kind}");
    }
    assert_eq!(m("claude", note("permission_prompt")).unwrap().detail.as_deref(), Some("Claude needs your permission"));
    let end = m("claude", json!({"hook_event_name": "SessionEnd", "reason": "prompt_input_exit"})).unwrap();
    assert!(end.ended && end.state.is_none());
    assert_eq!(end.detail.as_deref(), Some("session end: prompt_input_exit"));
    for name in ["SubagentStop", "PreCompact", "CwdChanged", "Interrupt", "Bogus"] {
        assert!(m("claude", ev(name)).is_none(), "{name}");
    }
    assert!(m("claude", json!({"no": "event"})).is_none());

    // Codex lifecycle hooks (learn.chatgpt.com/docs/hooks)
    for (name, want) in [
        ("SessionStart", Idle),
        ("UserPromptSubmit", Working),
        ("PreToolUse", Working),
        ("PostToolUse", Working),
        ("PermissionRequest", Blocked),
        ("Stop", Done),
        ("Interrupt", Idle),
    ] {
        let r = m("codex", ev(name)).unwrap_or_else(|| panic!("codex {name}"));
        assert_eq!(r.state, Some(want), "codex {name}");
        assert_eq!(r.app.as_deref(), Some("codex"));
    }
    assert!(m("codex", json!({"hook_event_name": "SessionEnd", "reason": "other"})).unwrap().ended);
    for name in ["PreModelRequest", "PostModelRequest", "SubagentStop", "PreCompact", "Notification"] {
        assert!(m("codex", ev(name)).is_none(), "codex {name}");
    }
    // Codex notify (learn.chatgpt.com/docs/config-file/config-advanced)
    let n = m("codex", json!({"type": "agent-turn-complete", "thread-id": "t", "turn-id": "1", "cwd": "/w",
        "input-messages": ["hi"], "last-assistant-message": "ok"}))
    .unwrap();
    assert_eq!(n.state, Some(Done));
    assert_eq!(n.event.as_deref(), Some("agent-turn-complete"));
    assert!(m("codex", json!({"type": "something-else"})).is_none());

    // unknown app; long detail clipped to MAX_DETAIL on a char boundary
    assert!(m("gemini", ev("Stop")).is_none());
    let long = "é".repeat(300);
    let d = m("claude", json!({"hook_event_name": "Notification", "notification_type": "idle_prompt", "message": long}))
        .unwrap()
        .detail
        .unwrap();
    assert!(d.len() <= mmux_proto::agents::MAX_DETAIL && d.chars().all(|c| c == 'é'));
}

/// Dotfile managers (stow, chezmoi symlink mode, home-manager) keep
/// `settings.json` / `config.toml` as symlinks into a repo: install and
/// uninstall edit the file the link points to and keep the link.
#[test]
fn symlinked_config_files_are_edited_through_the_link() {
    let e = Env::new();
    std::fs::create_dir_all(e.p("dotfiles")).unwrap();
    let (claude_real, codex_real) = (e.p("dotfiles/settings.json"), e.p("dotfiles/config.toml"));
    std::fs::write(&claude_real, USER_SETTINGS).unwrap();
    std::fs::write(&codex_real, "model = \"o3\"\n").unwrap();
    std::os::unix::fs::symlink(&claude_real, e.settings()).unwrap();
    std::os::unix::fs::symlink(&codex_real, e.codex()).unwrap();
    for app in ["claude", "codex"] {
        let o = e.run(&["install", app]);
        assert_eq!(o.code, 0, "{}", o.stderr);
    }
    for (link, real) in [(e.settings(), &claude_real), (e.codex(), &codex_real)] {
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "{} is no longer a symlink", link.display());
        assert_eq!(std::fs::read_link(&link).unwrap(), *real);
    }
    let v: Value = serde_json::from_str(&read(&claude_real)).unwrap();
    assert_eq!(json_events_with(&v["hooks"], &claude_cmd()), sorted(hooks::CLAUDE_EVENTS));
    assert!(read(&codex_real).contains(&codex_cmd()), "{}", read(&codex_real));
    for app in ["claude", "codex"] {
        assert_eq!(e.run(&["uninstall", app]).code, 0);
    }
    assert!(std::fs::symlink_metadata(e.settings()).unwrap().file_type().is_symlink());
    assert!(std::fs::symlink_metadata(e.codex()).unwrap().file_type().is_symlink());
    assert_eq!(read(&claude_real), USER_SETTINGS);
    assert_eq!(read(&codex_real), "model = \"o3\"\n");
}

/// Codex runs non-managed hooks only after the user reviews and trusts them
/// (`/hooks` in the Codex TUI; public docs, observed with codex-cli 0.174: an
/// untrusted `[[hooks.UserPromptSubmit]]` never runs). A fresh install must
/// say so, or Codex silently reports nothing but `notify`.
#[test]
fn codex_install_says_to_trust_the_hooks() {
    let e = Env::new();
    let o = e.run(&["install", "codex"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let all = format!("{}{}", o.stdout, o.stderr);
    assert!(all.contains("/hooks") && all.contains("trust"), "no trust step in the install output: {all}");
    // nothing to say when nothing changed
    let again = e.run(&["install", "codex"]);
    assert!(again.stdout.contains("no change"), "{}", again.stdout);
}
