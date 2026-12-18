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
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value as Json};

use super::{Capabilities, Harness, Launch, LaunchOpts};

/// Oldest Claude Code accepted (2.x: `--settings` hooks incl. PermissionRequest / SessionEnd).
pub const MIN_VERSION: (u64, u64, u64) = (2, 0, 0);

/// The hook events injected (CONTRACTS §17.4; docs: code.claude.com/docs/en/hooks).
pub const HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Notification", "Stop", "SubagentStop", "SessionEnd"];

/// Seconds Claude waits for one hook (the hook itself gives up on the daemon 2 s before:
/// [`crate::agents::hookcmd::DAEMON_WAIT`]).
pub const HOOK_TIMEOUT_S: u64 = 10;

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
    /// "trust this folder?": ❯ No, exit / Yes, I trust this folder → down to Yes, Enter.
    fn trust(&self) -> Option<(Vec<u8>, Vec<u8>)> { Some((b"\x1b[B".to_vec(), b"\r".to_vec())) }

    fn interrupt(&self) -> Vec<u8> { vec![0x1b] }

    fn resume(&self, harness_session: &str, opts: &LaunchOpts) -> Option<Result<Launch, String>> { Some(launch(opts, Some(harness_session))) }

    fn waits_for_started_hook(&self) -> bool { true } // f43: SessionStart = the TUI is up
}

fn launch(opts: &LaunchOpts, resume: Option<&str>) -> Result<Launch, String> {
    refuse_args(&opts.args, REFUSED)?;
    if let Some(h) = resume {
        valid_harness_session(h)?;
    }
    let bin = find_bin("MMUX_CLAUDE_BIN", "claude")?;
    check_version(&bin, "Claude Code", MIN_VERSION, &opts.node)?; // f65: node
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
    let mut settings = json!({ "hooks": hooks });
    let allow = allow_rules(&opts.allow_tools); // f43: pre-allowed app tools (this session's settings only)
    if !allow.is_empty() { // f43
        settings["permissions"] = json!({ "allow": allow }); // f43
    } // f43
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

/// f43: Claude Code permission rules for the session's pre-allowed tools: `mcp__<server>__<tool>` // f43
/// with server `mmux` (docs: <https://code.claude.com/docs/en/permissions>, "MCP": "To match one // f43
/// tool, write its full name, `mcp__<server>__<tool>`"). Allow rules from `--settings` merge with // f43
/// the user's (<https://code.claude.com/docs/en/settings>); deny rules elsewhere still win. // f43
pub fn allow_rules(tools: &[String]) -> Vec<String> { // f43
    tools.iter().filter(|t| bare_name(t)).map(|t| format!("mcp__mmux__{t}")).collect() // f43
} // f43

/// f43: `[A-Za-z0-9_-]+`: safe as a permission rule and as a bare TOML key (codex `-c`). // f43
pub(super) fn bare_name(t: &str) -> bool { !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') } // f43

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
type VersionCache = HashMap<VersionKey, Version>; // f65: successes only

/// Deadlines of the `--version` probe's tries. A first exec under load (macOS assesses a // f65
/// new binary; a busy machine) can pass 5 s; the next try is usually fast. Total (15.25 s) // f65
/// stays well under what a client waits for `agents.start` (CLI 30 s, test client 20 s). // f65
const PROBE_DEADLINES: &[Duration] = &[Duration::from_secs(10), Duration::from_secs(5)]; // f65
/// Pause before try n+1 (doubles each time). // f65
const PROBE_BACKOFF: Duration = Duration::from_millis(250); // f65

/// `<bin> --version` names `product` at `min` or later. Only a success is cached (per binary // f65
/// path + mtime + size): a probe that failed (slow, busy, too old) is run again next start. // f65
pub(super) fn check_version(bin: &Path, product: &str, min: (u64, u64, u64), node: &str) -> Result<(u64, u64, u64), String> { // f65: + node
    check_version_with(bin, product, min, node, PROBE_DEADLINES) // f65
}

fn check_version_with(bin: &Path, product: &str, min: Version, node: &str, deadlines: &[Duration]) -> Result<Version, String> { // f65
    static CACHE: Mutex<Option<VersionCache>> = Mutex::new(None);
    let on = if node.is_empty() { String::new() } else { format!(" on {node}") }; // f65
    let meta = std::fs::metadata(bin).map_err(|e| format!("{product}{on}: {}: {e}", bin.display()))?;
    let key = (bin.to_owned(), meta.modified().ok(), meta.len());
    if let Some(v) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(&key).copied()) {
        return Ok(v);
    }
    let out = off_runtime(|| shared_probe(&key, bin, deadlines)).map_err(|e| format!("{product}{on}: {e}"))?; // f65
    let v = parse_version(&out).ok_or_else(|| format!("{product}{on}: {}: unrecognised --version output", bin.display()))?;
    if !out.to_ascii_lowercase().contains(&product.to_ascii_lowercase()) {
        return Err(format!("{product}{on}: {}: --version does not name {product}", bin.display()));
    }
    if v < min {
        return Err(format!("{product} {}.{}.{} is not supported{on} (mmux needs {}.{}.{} or later); update it", v.0, v.1, v.2, min.0, min.1, min.2));
    }
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, v); // f65: successes only
    Ok(v)
}

/// Run blocking `f` without holding up the daemon's runtime: on a multi-thread tokio worker // f65
/// (`agents.start` runs `launch` inside a request task) the worker hands its other tasks to // f65
/// the runtime first (`block_in_place`); elsewhere (tests, a current-thread runtime) plain. // f65
fn off_runtime<T>(f: impl FnOnce() -> T) -> T { // f65
    match tokio::runtime::Handle::try_current() { // f65
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f), // f65
        _ => f(), // f65
    } // f65
} // f65

/// One in-flight probe per binary (path + mtime + size): concurrent `agents.start`s of the // f65
/// same harness wait for it and share its answer (success or failure) instead of each // f65
/// exec'ing `--version`. // f65
#[derive(Default)] // f65
struct Flight { // f65
    done: Mutex<Option<Result<String, String>>>, // f65
    cv: Condvar, // f65
} // f65

fn shared_probe(key: &VersionKey, bin: &Path, deadlines: &[Duration]) -> Result<String, String> { // f65
    static FLIGHTS: Mutex<Option<HashMap<VersionKey, Arc<Flight>>>> = Mutex::new(None); // f65
    let (flight, leader) = { // f65
        let mut m = FLIGHTS.lock().unwrap(); // f65
        let m = m.get_or_insert_with(HashMap::new); // f65
        match m.get(key) { // f65
            Some(f) => (f.clone(), false), // f65
            None => { // f65
                let f = Arc::new(Flight::default()); // f65
                m.insert(key.clone(), f.clone()); // f65
                (f, true) // f65
            } // f65
        } // f65
    }; // f65
    if !leader { // f65
        let mut g = flight.done.lock().unwrap(); // f65
        while g.is_none() { // f65
            g = flight.cv.wait(g).unwrap(); // f65
        } // f65
        return g.clone().unwrap(); // f65
    } // f65
    let r = probe(bin, deadlines); // f65
    *flight.done.lock().unwrap() = Some(r.clone()); // f65
    FLIGHTS.lock().unwrap().as_mut().map(|m| m.remove(key)); // f65: the next start (after a failure) probes again
    flight.cv.notify_all(); // f65
    r // f65
} // f65

/// [`version_of`] with one try per deadline and a backoff between them (a spawn error or a // f65
/// timeout is retried; an answer, even a wrong one, is final). // f65
fn probe(bin: &Path, deadlines: &[Duration]) -> Result<String, String> { // f65
    let mut pause = PROBE_BACKOFF; // f65
    let mut last = String::new(); // f65
    for (i, &limit) in deadlines.iter().enumerate() { // f65
        if i > 0 { // f65
            std::thread::sleep(pause); // f65
            pause *= 2; // f65
        } // f65
        match version_of(bin, limit) { // f65
            Ok(out) => return Ok(out), // f65
            Err(e) => last = e, // f65
        } // f65
    } // f65
    let total: Duration = deadlines.iter().sum(); // f65
    Err(format!("{last} ({} tries, {:.0} s; the machine may be busy: try again)", deadlines.len(), total.as_secs_f64())) // f65
} // f65

/// The first line of `<bin> --version` (`limit` at most).
fn version_of(bin: &Path, limit: Duration) -> Result<String, String> { // f65: limit
    let mut child = Command::new(bin).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
    let end = Instant::now() + limit; // f65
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

    /// A fake `--version` (warmed once: no first-exec assessment inside the probe) that answers // f65
    /// only once `<dir>/ready` exists and is slow (`exec sleep 30`) before that; with `once`, // f65
    /// its first probe creates `ready` itself before sleeping (slow exactly once). // f65
    fn slow_fake(once: bool) -> (tempfile::TempDir, PathBuf, PathBuf) { // f65
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new().prefix("mmf65").tempdir_in("/tmp").unwrap();
        let (bin, ready) = (dir.path().join("fake-claude"), dir.path().join("ready"));
        let r = ready.display();
        let first = if once { format!(": > '{r}'; ") } else { String::new() };
        std::fs::write(&bin, format!("#!/bin/sh\n[ -n \"$WARM\" ] && exit 0\n[ -e '{r}' ] || {{ {first}exec sleep 30; }}\necho '2.1.0 (Claude Code)'\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Command::new(&bin).env("WARM", "1").status().unwrap().success());
        (dir, bin, ready)
    }

    /// f65: a probe slow once (a busy machine) is retried within the same start. // f65
    #[test]
    fn f65_slow_once_probe_is_retried() {
        let (_dir, bin, _) = slow_fake(true);
        let t = Instant::now();
        let r = check_version_with(&bin, "Claude Code", MIN_VERSION, "n1", &[Duration::from_secs(2), Duration::from_secs(30)]);
        assert_eq!(r, Ok((2, 1, 0)), "second try answers");
        assert!(t.elapsed() >= Duration::from_secs(2), "the first try timed out: {:?}", t.elapsed());
    }

    /// f65: a failed probe is not cached for the daemon's life; the error names harness + node. // f65
    #[test]
    fn f65_failed_probe_is_not_cached() {
        let (_dir, bin, ready) = slow_fake(false);
        let short = [Duration::from_millis(300), Duration::from_millis(300)];
        let e = check_version_with(&bin, "Claude Code", MIN_VERSION, "n1", &short).unwrap_err();
        assert!(e.starts_with("Claude Code on n1: ") && e.contains("--version did not answer") && e.contains("2 tries"), "{e}");
        std::fs::write(&ready, "").unwrap();
        assert_eq!(check_version_with(&bin, "Claude Code", MIN_VERSION, "n1", &[Duration::from_secs(30)]), Ok((2, 1, 0)), "the next start probes again");
        std::fs::remove_file(&ready).unwrap(); // a probe now would sleep past 300 ms
        assert_eq!(check_version_with(&bin, "Claude Code", MIN_VERSION, "n1", &short), Ok((2, 1, 0)), "a success is cached");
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

    #[test]
    fn f43_allow_rules_name_the_mmux_server_and_skip_odd_names() { // f43
        assert_eq!(allow_rules(&["mmux__beads-fleet__bead_done".into(), "mmux__a__x y".into(), "".into()]), ["mcp__mmux__mmux__beads-fleet__bead_done"]); // f43
    } // f43
}
