//! `mmux agents` (harness/agents/CONTRACTS.md §6, a13/a14).
//!
//! ```text
//! mmux agents ls [--json]                 the app's aggregate when it answers, else each host directly
//! mmux agents watch [--json]              agent.state as it happens
//! mmux agents report <state> [--app A] [--event E] [--detail D] [--ended]   (inside a pane) agent.report
//! mmux agents hooks install|uninstall|status claude|codex
//! ```

pub mod hooks;

/// `args` start after `agents`. Exit code.
pub fn run(args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("hooks") {
        return hooks::run(&args[1..]);
    }
    // stub: a13 (ls / watch / report)
    eprintln!("mmux agents: not implemented yet");
    2
}
