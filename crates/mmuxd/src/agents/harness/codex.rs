//! Codex adapter (harness/apps/CONTRACTS.md §17.4; bead f50).
//!
//! ```text
//!  codex -c notify=["<mmuxd>",("daemon"),"agent-hook","--harness","codex","--session","as-…","--event","notify","--socket","<daemon>"]
//!        -c mcp_servers.mmux.command="<mmuxd>" -c mcp_servers.mmux.args=[("daemon"),"mcp-bridge","--session","as-…","--socket","<daemon>"]
//!        [-m M] [args…]                                     (interactive TUI: never `exec`)
//!  codex resume -c … -c … <harness_session>                 (resume)
//!    notify: Codex runs the argv with one JSON argument appended (type agent-turn-complete,
//!            thread-id, turn-id, cwd, input-messages, last-assistant-message) ─► hookcmd
//! ```
//!
//! Everything goes in `-c` overrides on the command line: no files, nothing written to
//! `~/.codex` (docs: <https://developers.openai.com/codex/config-reference>,
//! <https://developers.openai.com/codex/config-advanced>). The user's own config.toml and
//! MCP servers still load (`-c` overrides single keys).
//!
//! Hook-sourced (notify): the harness session id, turn complete (message + state done).
//! Everything else (working, blocked on approval, tool use, human prompts) is left to the
//! detection heuristics / OSC: Codex lifecycle hooks need the user to trust them
//! (`/hooks`), which a per-session `-c` cannot do without bypassing that review.
//!
//! Keys (from the TUI's approval labels): prompt = bracketed paste + Enter; approve `y`;
//! deny Esc ("No, and tell Codex what to do differently"); interrupt Esc.
//!
//! Verified against `codex --help` / `codex resume --help` of codex-cli 0.173.0:
//! `-c key=value` (TOML value), `-m/--model`, `codex resume [SESSION_ID]` takes `-c` too,
//! `codex exec` = non-interactive.

use mmux_proto::agent_session::AgentSessionId;

use super::{
    claude::{bridge_argv, check_version, find_bin, mmuxd_exe, paste_enter, refuse_args, valid_harness_session},
    Capabilities, Harness, Launch, LaunchOpts,
};

/// Oldest codex-cli accepted (`resume <id>`, `-c mcp_servers.*`, notify argv + JSON).
pub const MIN_VERSION: (u64, u64, u64) = (0, 50, 0);

/// Subcommands that are not the interactive TUI (or that we drive ourselves).
const SUBCOMMANDS: &[&str] = &["exec", "e", "review", "resume", "fork", "apply", "a", "mcp", "mcp-server", "login", "logout", "app-server", "cloud", "sandbox", "debug", "completion", "proto"];

/// Flags we own.
const REFUSED: &[&str] = &["--json", "--remote"];

pub struct Codex;

impl Harness for Codex {
    fn name(&self) -> &str { "codex" }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            approve: true,
            resume: true,
            hooks: true,
            mcp: true,
            hook_events: &["started", "message", "state"],
            heuristic_events: &["prompt", "tool", "permission", "state"],
        }
    }

    fn launch(&self, opts: &LaunchOpts) -> Result<Launch, String> { launch(opts, None) }

    fn send_prompt(&self, text: &str) -> Vec<u8> { paste_enter(text) }

    /// "Yes, proceed (y)"; one approval shows at a time, so `id` only names it.
    fn approve(&self, _id: &str) -> Option<Vec<u8>> { Some(b"y".to_vec()) }

    fn deny(&self, _id: &str) -> Option<Vec<u8>> { Some(vec![0x1b]) }

    fn interrupt(&self) -> Vec<u8> { vec![0x1b] }

    fn resume(&self, harness_session: &str, opts: &LaunchOpts) -> Option<Result<Launch, String>> { Some(launch(opts, Some(harness_session))) }
}

/// A TOML basic string.
pub fn toml_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn toml_array(v: &[String]) -> String { format!("[{}]", v.iter().map(|s| toml_str(s)).collect::<Vec<_>>().join(",")) }

/// The `-c` overrides that inject notify + the MCP bridge for `session`.
pub fn overrides(exe: &std::path::Path, session: &AgentSessionId, daemon_socket: &std::path::Path) -> Vec<String> {
    let notify = super::claude::hook_argv(exe, "codex", session.as_str(), "notify", daemon_socket);
    let mut bridge = bridge_argv(exe, session, daemon_socket);
    let program = bridge.remove(0);
    vec![
        "-c".into(),
        format!("notify={}", toml_array(&notify)),
        "-c".into(),
        format!("mcp_servers.mmux.command={}", toml_str(&program)),
        "-c".into(),
        format!("mcp_servers.mmux.args={}", toml_array(&bridge)),
    ]
}

/// f43: `-c mcp_servers.mmux.tools.<tool>.approval_mode="approve"` per pre-allowed tool (docs: // f43
/// <https://developers.openai.com/codex/config-reference> `mcp_servers.<id>.tools.<tool>.approval_mode` // f43
/// `auto | prompt | writes | approve`, "Per-tool approval behavior override for one MCP tool"; // f43
/// <https://developers.openai.com/codex/mcp> shows `approval_mode = "approve"` beside a server default // f43
/// of `"prompt"`). Neither page defines the values; `approve` is the one its example sets for a // f43
/// tool that is not to prompt (USER-CHECKLIST: confirm on a real codex). // f43
pub fn allow_overrides(tools: &[String]) -> Vec<String> { // f43
    tools.iter().filter(|t| super::claude::bare_name(t)).flat_map(|t| ["-c".to_owned(), format!("mcp_servers.mmux.tools.{t}.approval_mode=\"approve\"")]).collect() // f43
} // f43

fn launch(opts: &LaunchOpts, resume: Option<&str>) -> Result<Launch, String> {
    if let Some(first) = opts.args.first().filter(|a| SUBCOMMANDS.contains(&a.as_str())) {
        return Err(format!("`{first}` is not allowed in `args`: sessions run the interactive TUI (use agents.resume to resume)"));
    }
    refuse_args(&opts.args, REFUSED)?;
    if opts.args.iter().any(|a| a.starts_with("notify=") || a.starts_with("mcp_servers.mmux.")) {
        return Err("`notify` and `mcp_servers.mmux` are set per session by mmux".into());
    }
    if let Some(h) = resume {
        valid_harness_session(h)?;
    }
    let bin = find_bin("MMUX_CODEX_BIN", "codex")?;
    check_version(&bin, "codex", MIN_VERSION, &opts.node)?; // f65: node
    if opts.session.as_str().is_empty() {
        return Err("no agent session id".into());
    }
    let mut argv = vec![bin.to_string_lossy().into_owned()];
    if resume.is_some() {
        argv.push("resume".into());
    }
    argv.extend(overrides(&mmuxd_exe(opts), &opts.session, &opts.daemon_socket));
    argv.extend(allow_overrides(&opts.allow_tools)); // f43: pre-allowed app tools
    if let Some(m) = opts.model.as_deref().filter(|m| !m.is_empty()) {
        argv.extend(["-m".into(), m.to_owned()]);
    }
    argv.extend(opts.args.iter().cloned());
    if let Some(h) = resume {
        argv.push(h.to_owned());
    }
    Ok(Launch { argv, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_values_escape() {
        assert_eq!(toml_str("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(toml_array(&["x".into(), "y z".into()]), "[\"x\",\"y z\"]");
        let id = AgentSessionId::new();
        let o = overrides(std::path::Path::new("/opt/mmux"), &id, std::path::Path::new("/r/d.sock"));
        assert_eq!(o[1], format!("notify=[\"/opt/mmux\",\"daemon\",\"agent-hook\",\"--harness\",\"codex\",\"--session\",\"{id}\",\"--event\",\"notify\",\"--socket\",\"/r/d.sock\"]"));
        assert_eq!(o[3], "mcp_servers.mmux.command=\"/opt/mmux\"");
        assert_eq!(o[5], format!("mcp_servers.mmux.args=[\"daemon\",\"mcp-bridge\",\"--session\",\"{id}\",\"--socket\",\"/r/d.sock\"]"));
    }

    #[test]
    fn f43_allow_overrides_per_tool() { // f43
        assert_eq!(allow_overrides(&["mmux__b-f__done".into(), "mmux__x__a.b".into()]), ["-c", "mcp_servers.mmux.tools.mmux__b-f__done.approval_mode=\"approve\""]); // f43
    } // f43

    #[test]
    fn non_interactive_subcommands_are_refused() {
        for bad in [vec!["exec".to_owned()], vec!["resume".into(), "x".into()], vec!["--json".into()], vec!["-c".into(), "notify=[\"x\"]".into()]] {
            assert!(launch(&LaunchOpts { args: bad.clone(), ..Default::default() }, None).is_err(), "{bad:?}");
        }
    }
}
