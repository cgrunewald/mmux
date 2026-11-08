//! Harness adapters (harness/apps/CONTRACTS.md §17.4; trait + `generic` by
//! f49, `claude` / `codex` by f50): how to launch one coding agent in a pane
//! (interactive mode only, never a print / `-p` mode), and the PTY key
//! sequences that steer it.
//!
//! ```text
//!  agents.start{harness, args, prompt?, env?, cwd?, model?, tools?}
//!     └─ adapter(harness).launch(LaunchOpts) ─► Launch{argv, env, files}
//!          files: written 0600 under the session's runtime dir (0700), never in the
//!                 user's ~/.claude, ~/.codex or any harness config file
//!          argv/env: the pane's program (env also gets MMUX_AGENT_SESSION)
//!  agents.send      ─► send_prompt(text)   (generic: text + Enter)
//!  agents.interrupt ─► interrupt()         (generic: Ctrl-C)
//!  agents.approve   ─► approve(id)         (generic: None = not supported)
//!  agents.resume    ─► resume(harness_session, opts) ─► Launch
//! ```

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use mmux_proto::agent_session::{AgentSessionId, ToolDecl};

/// What an adapter can do (shown to callers; verbs it lacks answer `not_supported`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct Capabilities {
    /// approve / deny a permission prompt by id.
    pub approve: bool,
    /// resume an exited session from its `harness_session`.
    pub resume: bool,
    /// per-session hooks injected (events with source `hook`).
    pub hooks: bool,
    /// per-session MCP injected (f54 tools).
    pub mcp: bool,
}

/// Inputs of one launch.
#[derive(Debug, Clone, Default)]
pub struct LaunchOpts {
    pub session: AgentSessionId,
    /// The session's runtime dir (exists, `0700`); per-session files go here.
    pub runtime_dir: PathBuf,
    pub cwd: Option<String>,
    pub model: Option<String>,
    /// `generic`: the argv; others: extra flags.
    pub args: Vec<String>,
    pub tools: Vec<ToolDecl>,
    /// The `mmuxd` binary (hook / bridge commands point at it).
    pub mmuxd: PathBuf,
}

/// The pane's program, its extra env and the files it needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Absolute paths inside [`LaunchOpts::runtime_dir`] → contents (written `0600`).
    pub files: Vec<(PathBuf, Vec<u8>)>,
}

/// One harness (§17.4).
pub trait Harness: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    /// Interactive launch.
    fn launch(&self, opts: &LaunchOpts) -> Result<Launch, String>;
    /// Bytes that type `text` as a prompt and submit it.
    fn send_prompt(&self, text: &str) -> Vec<u8>;
    /// Bytes that approve permission request `id`; `None` = not supported.
    fn approve(&self, id: &str) -> Option<Vec<u8>>;
    /// Bytes that deny permission request `id`; `None` = not supported.
    fn deny(&self, id: &str) -> Option<Vec<u8>>;
    /// Bytes that interrupt the current turn.
    fn interrupt(&self) -> Vec<u8>;
    /// A launch that resumes `harness_session`; `None` = not supported.
    fn resume(&self, harness_session: &str, opts: &LaunchOpts) -> Option<Result<Launch, String>>;
    /// A short program + flags string for the record (never a prompt).
    fn argv_hint(&self, launch: &Launch) -> String {
        let mut it = launch.argv.iter();
        let prog = it.next().map(|p| p.rsplit('/').next().unwrap_or(p).to_owned()).unwrap_or_default();
        let flags: Vec<&str> = it.filter(|a| a.starts_with('-')).map(String::as_str).take(8).collect();
        let mut s = prog;
        for f in flags {
            s.push(' ');
            s.push_str(f.split('=').next().unwrap_or(f));
        }
        s
    }
}

/// `generic`: the argv as given; state from heuristics / OSC only; send = text + Enter;
/// interrupt = Ctrl-C; no approve / deny / resume.
pub struct Generic;

impl Harness for Generic {
    fn name(&self) -> &str { "generic" }

    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    fn launch(&self, opts: &LaunchOpts) -> Result<Launch, String> {
        if opts.args.first().is_none_or(|a| a.is_empty()) {
            return Err("generic: `args` is the argv to run (empty)".into());
        }
        Ok(Launch { argv: opts.args.clone(), ..Default::default() })
    }

    fn send_prompt(&self, text: &str) -> Vec<u8> {
        let mut b = text.as_bytes().to_vec();
        b.push(b'\r');
        b
    }

    fn approve(&self, _id: &str) -> Option<Vec<u8>> { None }

    fn deny(&self, _id: &str) -> Option<Vec<u8>> { None }

    fn interrupt(&self) -> Vec<u8> { vec![0x03] }

    fn resume(&self, _harness_session: &str, _opts: &LaunchOpts) -> Option<Result<Launch, String>> { None }
}

/// The adapter named `name` (`generic`; f50 adds `claude` / `codex` here).
pub fn adapter(name: &str) -> Option<Arc<dyn Harness>> {
    match name {
        "generic" => Some(Arc::new(Generic)),
        _ => None, // stub: f50 (claude, codex)
    }
}

/// Every adapter name (for error messages).
pub fn names() -> Vec<&'static str> { vec!["generic"] }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_is_argv_as_given() {
        let g = adapter("generic").unwrap();
        let l = g.launch(&LaunchOpts { args: vec!["/bin/sh".into(), "-c".into(), "x".into()], ..Default::default() }).unwrap();
        assert_eq!(l.argv, ["/bin/sh", "-c", "x"]);
        assert!(l.env.is_empty() && l.files.is_empty());
        assert!(g.launch(&LaunchOpts::default()).is_err());
        assert_eq!(g.send_prompt("hi"), b"hi\r");
        assert_eq!(g.interrupt(), [3]);
        assert!(g.approve("p").is_none() && g.deny("p").is_none() && g.resume("h", &LaunchOpts::default()).is_none());
        assert_eq!(g.capabilities(), Capabilities::default());
        assert!(adapter("nope").is_none());
    }

    #[test]
    fn argv_hint_keeps_program_and_flag_names_only() {
        let l = Launch { argv: vec!["/usr/bin/claude".into(), "--model=opus".into(), "write the secret plan".into(), "-c".into()], ..Default::default() };
        assert_eq!(Generic.argv_hint(&l), "claude --model -c");
    }
}
