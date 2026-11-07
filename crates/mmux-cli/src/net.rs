//! `mmux net …` (harness/apps/CONTRACTS.md §0 planner 1, §6.6.4; bead f30).
//!
//! ```text
//! mmux net status [--json]      link state per fabric on this machine (net.status)
//! mmux net path <a> <b>         omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms
//! ```

pub const VERBS: &[&str] = &["status", "path"];

pub const USAGE: &str = "usage: mmux net status|path …";

/// `mmux net <verb> …` (`args` start after `net`).
pub fn run(args: &[String]) -> i32 {
    // stub: f30
    crate::apps::stub("net", VERBS, USAGE, args)
}
