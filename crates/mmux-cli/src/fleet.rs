//! `mmux fleet …` (harness/apps/CONTRACTS.md §0 planner 1, §9.2, §9.8; bead f30).
//!
//! ```text
//! mmux fleet enroll <node>              pin the fleet key on a machine, add it to the roster
//! mmux fleet label <node> <label>…      set a machine's labels (placement selectors)
//! mmux fleet network [check|push]       validate / distribute network.toml
//! ```

pub const VERBS: &[&str] = &["enroll", "label", "network"];

pub const USAGE: &str = "usage: mmux fleet enroll|label|network …";

/// `mmux fleet <verb> …` (`args` start after `fleet`).
pub fn run(args: &[String]) -> i32 {
    // stub: f30
    crate::apps::stub("fleet", VERBS, USAGE, args)
}
