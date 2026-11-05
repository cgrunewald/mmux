//! The agent detection table (CONTRACTS §4): built-in programs, merging
//! tables, naming a program from its argv, and matching screen patterns.
//! Pure functions; the daemon (scan), the app (legacy daemons) and the CLI
//! share them.

use crate::agents::{AgentState, AgentTable, ProgramRule};

/// The built-in table: `claude`, `codex`, `gemini`, `aider`, `opencode`,
/// `cursor-agent`, `amp`, `goose`, `hermes`, plus generic screen patterns.
pub fn default_table() -> AgentTable {
    // stub: a05
    AgentTable::default()
}

/// `over` on top of `base`, per app key, field by field; an app with
/// `enabled = false` in `over` is removed.
pub fn merge(base: &AgentTable, over: &AgentTable) -> AgentTable {
    // stub: a05
    let _ = over;
    base.clone()
}

/// `argv` with leading wrappers (`env [opts] [VAR=val…]`, `nohup`) dropped:
/// what the wrapper is about to exec. Port of `mmux-cli` `hc::proc::unwrap_argv`.
pub fn unwrap_argv(argv: &[String]) -> &[String] {
    // stub: a05
    argv
}

/// A program's name: basename of argv[0] (login shell `-` dropped); for a
/// script interpreter, the script's basename without extension. Port of
/// `mmux-cli` `hc::proc::name_of`.
pub fn name_of(argv: &[String]) -> String {
    // stub: a05
    let _ = argv;
    String::new()
}

/// The table key of the app `argv` runs, if any.
pub fn match_app(table: &AgentTable, argv: &[String]) -> Option<String> {
    // stub: a05
    let _ = (table, argv);
    None
}

/// The state the screen tail (last [`crate::agents::SCREEN_LINES`] non-blank
/// lines) shows for `rule`: `blocked` > `working` > `idle` patterns.
pub fn screen_match(rule: &ProgramRule, tail: &[String]) -> Option<AgentState> {
    // stub: a05
    let _ = (rule, tail);
    None
}
