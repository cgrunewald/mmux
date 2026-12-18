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

pub mod claude; // f50: Claude Code adapter
pub mod codex; // f50: Codex adapter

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
    /// Event kinds this harness reports through its injected hooks (source `hook`). // f50
    pub hook_events: &'static [&'static str], // f50
    /// Event kinds left to the screen / process heuristics and OSC (source `heuristic` / `osc`). // f50
    pub heuristic_events: &'static [&'static str], // f50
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
    /// The daemon's socket (hooks and the MCP bridge get it as `--socket`). // f50
    pub daemon_socket: PathBuf, // f50
    /// This node's name (errors name it: a probe failed on which machine). // f65
    pub node: String, // f65
    /// f43: exposed names (`mmux__<app>__<tool>`) the harness may call without asking: tools the // f43
    /// starting app's role declares (`[[agent_tools]]`) while the app holds `agents.approve` // f43
    /// (§17.7); written into this session's own launch only (claude `--settings`, codex `-c`). // f43
    pub allow_tools: Vec<String>, // f43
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
    /// Keys that answer "trust this folder?" Yes (`agents.approve` id `trust`), if the harness has the
    /// dialog: (move to Yes, confirm), typed apart as a person would (one write can arrive as one
    /// unknown sequence in a TUI's key parser).
    fn trust(&self) -> Option<(Vec<u8>, Vec<u8>)> { None }
    /// Bytes that interrupt the current turn.
    fn interrupt(&self) -> Vec<u8>;
    /// A launch that resumes `harness_session`; `None` = not supported.
    fn resume(&self, harness_session: &str, opts: &LaunchOpts) -> Option<Result<Launch, String>>;
    /// f43: the start prompt waits (up to [`READY_WAIT`]) for this harness's hook-sourced `started` // f43
    /// (Claude: its SessionStart hook) before it is typed: a TUI that is not drawn yet can lose it. // f43
    fn waits_for_started_hook(&self) -> bool { false } // f43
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

/// f43: the longest the start prompt waits for [`Harness::waits_for_started_hook`]; then it is typed // f43
/// anyway (the old behaviour). Kept short: `agents.start` answers after the prompt is typed. // f43
pub const READY_WAIT: std::time::Duration = std::time::Duration::from_secs(5); // f43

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

/// Longest unix socket path we put in a session dir (macOS `sun_path` is 104 bytes). // f50
pub const MAX_SOCKET_PATH: usize = 100; // f50
/// The longest file name a session dir holds a socket under (`mcp.sock`). // f50
const LONGEST_SOCKET_NAME: usize = 16; // f50

/// The runtime dir of agent session `id` (launch files, the MCP socket; 0700): // f50
/// `<daemon socket dir>/agents/<id>`, or, when a socket in there would pass // f50
/// [`MAX_SOCKET_PATH`] (a long HOME), `$TMPDIR/mmux-<uid>-<hash(socket dir)>/<hash(id)>`. // f50
pub fn session_dir(daemon_socket: &std::path::Path, id: &AgentSessionId) -> PathBuf { // f50
    let base = daemon_socket.parent().map(std::path::Path::to_path_buf).unwrap_or_else(crate::paths::runtime_dir); // f50
    let dir = base.join("agents").join(id.as_str()); // f50
    if dir.as_os_str().len() + 1 + LONGEST_SOCKET_NAME <= MAX_SOCKET_PATH { // f50
        return dir; // f50
    } // f50
    let hash = |b: &[u8]| { use sha2::Digest; let d = sha2::Sha256::digest(b); d[..6].iter().map(|x| format!("{x:02x}")).collect::<String>() }; // f50
    let uid = unsafe { libc::geteuid() }; // f50
    let short = std::env::temp_dir().join(format!("mmux-{uid}-{}", hash(base.as_os_str().as_encoded_bytes()))); // f50
    // a shared TMPDIR (/tmp): the dir must be ours, 0700, not a link; else keep the long path (bind says why) // f50
    let ours = crate::paths::ensure_private_dir(&short).is_ok() && std::fs::symlink_metadata(&short).is_ok_and(|m| { use std::os::unix::fs::MetadataExt; m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0 }); // f50
    if ours { short.join(hash(id.as_str().as_bytes())) } else { dir } // f50
} // f50

/// The adapter named `name` (`generic`, `claude`, `codex`).
pub fn adapter(name: &str) -> Option<Arc<dyn Harness>> {
    match name {
        "generic" => Some(Arc::new(Generic)),
        "claude" => Some(Arc::new(claude::Claude)), // f50
        "codex" => Some(Arc::new(codex::Codex)),    // f50
        _ => None,
    }
}

/// Every adapter name (for error messages).
pub fn names() -> Vec<&'static str> { vec!["generic", "claude", "codex"] } // f50: claude, codex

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
    fn session_dirs_stay_short() { // f50
        let id = AgentSessionId::new(); // f50
        assert_eq!(session_dir(std::path::Path::new("/run/mmux/mmuxd.sock"), &id), std::path::Path::new("/run/mmux/agents").join(id.as_str())); // f50
        let long = std::path::PathBuf::from(format!("/tmp/{}/mmuxd.sock", "h".repeat(70))); // f50
        let d = session_dir(&long, &id); // f50
        assert!(d.join("mcp.sock").as_os_str().len() <= MAX_SOCKET_PATH, "{}", d.display()); // f50
        assert_eq!(d, session_dir(&long, &id), "stable"); // f50
        let _ = std::fs::remove_dir(d.parent().unwrap()); // f50
    } // f50

    #[test]
    fn argv_hint_keeps_program_and_flag_names_only() {
        let l = Launch { argv: vec!["/usr/bin/claude".into(), "--model=opus".into(), "write the secret plan".into(), "-c".into()], ..Default::default() };
        assert_eq!(Generic.argv_hint(&l), "claude --model -c");
    }
}
