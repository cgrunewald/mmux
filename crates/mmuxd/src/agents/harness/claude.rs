//! Claude Code adapter (harness/apps/CONTRACTS.md §17.4; bead f50).
//!
//! ```text
//!  claude --mcp-config <dir>/claude-mcp.json --settings <dir>/claude-settings.json
//!         [--model M] [--resume <harness_session>] [args…]          (interactive: never -p)
//!    settings.hooks.<Event> ─► sh: '<mmuxd>' [daemon] agent-hook --harness claude
//!                                   --session as-… --event <Event> --socket <daemon> || true
//!                                   (stdin JSON ─► hookcmd ─► agents.hook ─► events, source hook)
//!    mcp-config.mcpServers.mmux ─► <mmuxd> [daemon] mcp-bridge --session as-… --socket <daemon>  (f54)
//!  <dir> = the session's runtime dir (0700, files 0600), removed when the agent exits
//! ```
//!
//! Both files are *added* to what the user has: `--settings` sits above the user's,
//! project and local settings and hook lists merge across levels; `--mcp-config` adds
//! servers (no `--strict-mcp-config`). Nothing is written to `~/.claude` or any
//! settings file of the user's (docs: <https://code.claude.com/docs/en/hooks>,
//! <https://code.claude.com/docs/en/settings>).
//!
//! Keys (from the TUI's own labels): a prompt is a bracketed paste + Enter; the
//! permission dialog answers `1` (Yes) / Esc (No); Esc interrupts a turn.
//!
//! Verified against `claude --help` of Claude Code 2.1.339: `--settings <file-or-json>`,
//! `--mcp-config <configs...>` (variadic: a flag must follow it), `--model`,
//! `-r/--resume <id>`, interactive by default, `-p/--print` = non-interactive.

use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::{json, Value as Json};

use super::{Capabilities, Harness, Launch, LaunchOpts};

/// Oldest Claude Code accepted (2.x: `--settings` hooks incl. PermissionRequest / SessionEnd).
pub const MIN_VERSION: (u64, u64, u64) = (2, 0, 0);

/// The hook events injected (CONTRACTS §17.4; docs: code.claude.com/docs/en/hooks).
pub const HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Notification", "Stop", "SubagentStop", "SessionEnd"];

/// Seconds Claude waits for one hook (the hook itself gives up on the daemon after 5 s).
const HOOK_TIMEOUT_S: u64 = 10;

/// File names inside the session's runtime dir.
pub const SETTINGS_FILE: &str = "claude-settings.json";
pub const MCP_FILE: &str = "claude-mcp.json";

/// Flags that would leave interactive mode or fight the injected files.
const REFUSED: &[&str] = &["-p", "--print", "--output-format", "--input-format", "--bg", "--background", "--settings", "--mcp-config", "-r", "--resume", "-c", "--continue", "--session-id"];

pub struct Claude;

impl Harness for Claude {
    fn name(&self) -> &str { "claude" }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            approve: true,
            resume: true,
            hooks: true,
            mcp: true,
            hook_events: &["started", "prompt", "tool", "permission", "message", "state"],
            heuristic_events: &[],
        }
    }

    fn launch(&self, opts: &LaunchOpts) -> Result<Launch, String> { launch(opts, None) }

    fn send_prompt(&self, text: &str) -> Vec<u8> { paste_enter(text) }

    /// The dialog's first option ("1. Yes"); one prompt shows at a time, so `id` only names it.
    fn approve(&self, _id: &str) -> Option<Vec<u8>> { Some(b"1".to_vec()) }

    /// "No, and tell Claude what to do differently (esc)".
    fn deny(&self, _id: &str) -> Option<Vec<u8>> { Some(vec![0x1b]) }

    fn interrupt(&self) -> Vec<u8> { vec![0x1b] }

    fn resume(&self, harness_session: &str, opts: &LaunchOpts) -> Option<Result<Launch, String>> { Some(launch(opts, Some(harness_session))) }
}

fn launch(opts: &LaunchOpts, resume: Option<&str>) -> Result<Launch, String> {
    refuse_args(&opts.args, REFUSED)?;
    if let Some(h) = resume {
        valid_harness_session(h)?;
    }
    let bin = find_bin("MMUX_CLAUDE_BIN", "claude")?;
    check_version(&bin, "Claude Code", MIN_VERSION)?;
    let session = opts.session.as_str();
    if session.is_empty() {
        return Err("no agent session id".into());
    }
    let exe = mmuxd_exe(opts);
    let settings_path = opts.runtime_dir.join(SETTINGS_FILE);
    let mcp_path = opts.runtime_dir.join(MCP_FILE);

    let mut hooks = serde_json::Map::new();
    for ev in HOOK_EVENTS {
        let cmd = format!("{} || true", shell_join(&hook_argv(&exe, "claude", session, ev, &opts.daemon_socket)));
        hooks.insert((*ev).to_owned(), json!([{"hooks": [{"type": "command", "command": cmd, "timeout": HOOK_TIMEOUT_S}]}]));
    }
    let settings = json!({ "hooks": hooks });
    let mut bridge = bridge_argv(&exe, &opts.session, &opts.daemon_socket);
    let program = bridge.remove(0);
    let mcp = json!({"mcpServers": {"mmux": {"type": "stdio", "command": program, "args": bridge}}});

    let mut argv = vec![bin.to_string_lossy().into_owned()];
    // --mcp-config is variadic: the next argument must be a flag
    argv.extend(["--mcp-config".into(), path_str(&mcp_path), "--settings".into(), path_str(&settings_path)]);
    if let Some(m) = opts.model.as_deref().filter(|m| !m.is_empty()) {
        argv.extend(["--model".into(), m.to_owned()]);
    }
    if let Some(h) = resume {
        argv.extend(["--resume".into(), h.to_owned()]);
    }
    argv.extend(opts.args.iter().cloned());
    let files = vec![(settings_path, pretty(&settings)), (mcp_path, pretty(&mcp))];
    Ok(Launch { argv, env: Default::default(), files })
}

// ------------------------------------------------------------------ shared by the adapters

fn pretty(v: &Json) -> Vec<u8> { serde_json::to_vec_pretty(v).unwrap_or_default() }

pub(super) fn path_str(p: &Path) -> String { p.to_string_lossy().into_owned() }

/// Bracketed paste of `text` (its own paste-end markers removed: no escaping the paste) + Enter.
pub(super) fn paste_enter(text: &str) -> Vec<u8> {
    let clean = text.replace("\x1b[201~", "");
    let mut b = Vec::with_capacity(clean.len() + 13);
    b.extend_from_slice(b"\x1b[200~");
    b.extend_from_slice(clean.as_bytes());
    b.extend_from_slice(b"\x1b[201~\r");
    b
}

/// `args` may not carry any of `refused` (as `-x`, `--x` or `--x=…`).
pub(super) fn refuse_args(args: &[String], refused: &[&str]) -> Result<(), String> {
    for a in args {
        let flag = a.split('=').next().unwrap_or(a);
        if refused.contains(&flag) {
            return Err(format!("`{flag}` is not allowed in `args`: sessions run interactively with mmux's per-session hooks and MCP (use agents.resume to resume)"));
        }
    }
    Ok(())
}

/// A harness session id we pass back on a command line: `[A-Za-z0-9_.:-]`, ≤ 128, no leading `-`.
pub(super) fn valid_harness_session(h: &str) -> Result<(), String> {
    let ok = !h.is_empty() && h.len() <= 128 && !h.starts_with('-') && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b));
    if ok { Ok(()) } else { Err("harness session id: [A-Za-z0-9_.:-]{1,128}".into()) }
}

/// The daemon binary hooks and the bridge run (`opts.mmuxd`, else this process's).
pub(super) fn mmuxd_exe(opts: &LaunchOpts) -> PathBuf {
    if opts.mmuxd.as_os_str().is_empty() {
        crate::handoff::exe().unwrap_or_else(|| PathBuf::from("mmuxd"))
    } else {
        opts.mmuxd.clone()
    }
}

/// `[<exe>, ("daemon")]`: the daemon CLI of the single `mmux` binary or `mmuxd` (R-SINGLE).
pub(super) fn exe_prefix(exe: &Path) -> Vec<String> {
    let mut v = vec![path_str(exe)];
    v.extend(crate::handoff::daemon_prefix(exe).map(str::to_owned));
    v
}

/// `<exe> [daemon] agent-hook --harness H --session S --event E [--socket D]`.
pub fn hook_argv(exe: &Path, harness: &str, session: &str, event: &str, daemon_socket: &Path) -> Vec<String> {
    let mut v = exe_prefix(exe);
    v.extend(["agent-hook", "--harness", harness, "--session", session, "--event", event].map(str::to_owned));
    if !daemon_socket.as_os_str().is_empty() {
        v.extend(["--socket".to_owned(), path_str(daemon_socket)]);
    }
    v
}

/// `<exe> [daemon] mcp-bridge --session S [--socket D]` (f54's [`crate::agents::mcp::bridge_argv`]
/// + the `daemon` word of the single `mmux` binary; no `--socket` when it is unknown).
pub fn bridge_argv(exe: &Path, session: &mmux_proto::agent_session::AgentSessionId, daemon_socket: &Path) -> Vec<String> {
    let mut v = crate::agents::mcp::bridge_argv(exe, session, daemon_socket);
    if daemon_socket.as_os_str().is_empty() {
        v.truncate(4);
    }
    if let Some(p) = crate::handoff::daemon_prefix(exe) {
        v.insert(1, p.to_owned());
    }
    v
}

/// POSIX shell words, each single-quoted.
pub(super) fn shell_join(argv: &[String]) -> String {
    argv.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ")
}

/// `$<env>` (absolute) or `<name>` on the daemon's PATH.
pub(super) fn find_bin(env: &str, name: &str) -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os(env).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        return if is_exec(&p) { Ok(p) } else { Err(format!("${env} = {} is not an executable", p.display())) };
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| is_exec(p)).ok_or_else(|| format!("`{name}` is not installed (not on the daemon's PATH; set ${env})"))
}

fn is_exec(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `a.b.c` out of the first word that parses as one.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    s.split(|c: char| c.is_whitespace() || c == '(' || c == ')').find_map(|w| {
        let w = w.trim_start_matches('v');
        let mut it = w.split(['.', '-', '+']);
        let (a, b, c) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
        Some((a, b, c))
    })
}

type Version = (u64, u64, u64);
type VersionKey = (PathBuf, Option<std::time::SystemTime>, u64);
type VersionCache = HashMap<VersionKey, Result<Version, String>>;

/// `<bin> --version` names `product` at `min` or later (cached per binary path + mtime + size).
pub(super) fn check_version(bin: &Path, product: &str, min: (u64, u64, u64)) -> Result<(u64, u64, u64), String> {
    static CACHE: Mutex<Option<VersionCache>> = Mutex::new(None);
    let meta = std::fs::metadata(bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let key = (bin.to_owned(), meta.modified().ok(), meta.len());
    if let Some(r) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(&key).cloned()) {
        return r;
    }
    let r = version_of(bin).and_then(|out| {
        let v = parse_version(&out).ok_or_else(|| format!("{}: unrecognised --version output", bin.display()))?;
        if !out.to_ascii_lowercase().contains(&product.to_ascii_lowercase()) {
            return Err(format!("{}: --version does not name {product}", bin.display()));
        }
        if v < min {
            return Err(format!("{product} {}.{}.{} is not supported (mmux needs {}.{}.{} or later); update it", v.0, v.1, v.2, min.0, min.1, min.2));
        }
        Ok(v)
    });
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, r.clone());
    r
}

/// The first line of `<bin> --version` (5 s at most).
fn version_of(bin: &Path) -> Result<String, String> {
    let mut child = Command::new(bin).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} --version did not answer", bin.display()));
            }
        }
    }
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.by_ref().take(4096).read_to_string(&mut out);
    }
    Ok(out.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("2.1.339 (Claude Code)"), Some((2, 1, 339)));
        assert_eq!(parse_version("codex-cli 0.173.0"), Some((0, 173, 0)));
        assert_eq!(parse_version("codex-cli v0.173.0-alpha"), Some((0, 173, 0)));
        assert_eq!(parse_version("nothing here"), None);
    }

    #[test]
    fn paste_cannot_escape_and_args_are_checked() {
        assert_eq!(paste_enter("hi\x1b[201~x"), b"\x1b[200~hix\x1b[201~\r");
        assert!(refuse_args(&["--print".into()], REFUSED).is_err());
        assert!(refuse_args(&["--output-format=json".into()], REFUSED).is_err());
        assert!(refuse_args(&["--model".into(), "opus".into(), "--add-dir".into(), "/x".into()], REFUSED).is_ok());
        assert!(valid_harness_session("6f1c2a9e-0d4b-4c1e-9a7b-1d2e3f4a5b6c").is_ok());
        assert!(valid_harness_session("--dangerously-skip-permissions").is_err());
        assert!(valid_harness_session("a b").is_err());
        assert_eq!(shell_join(&["/a b/mmux".into(), "it's".into()]), "'/a b/mmux' 'it'\\''s'");
        assert_eq!(hook_argv(Path::new("/x/mmux"), "claude", "as-1", "Stop", Path::new(""))[..3], ["/x/mmux", "daemon", "agent-hook"]);
        assert_eq!(hook_argv(Path::new("/x/mmuxd"), "claude", "as-1", "Stop", Path::new("/r/d.sock"))[..2], ["/x/mmuxd", "agent-hook"]);
        assert_eq!(hook_argv(Path::new("/x/mmuxd"), "claude", "as-1", "Stop", Path::new("/r/d.sock"))[8..], ["--socket", "/r/d.sock"]);
        let id = mmux_proto::agent_session::AgentSessionId::new();
        assert_eq!(bridge_argv(Path::new("/x/mmux"), &id, Path::new("/r/d.sock")), ["/x/mmux", "daemon", "mcp-bridge", "--session", id.as_str(), "--socket", "/r/d.sock"]);
        assert_eq!(bridge_argv(Path::new("/x/mmuxd"), &id, Path::new("")), ["/x/mmuxd", "mcp-bridge", "--session", id.as_str()]);
    }
}
