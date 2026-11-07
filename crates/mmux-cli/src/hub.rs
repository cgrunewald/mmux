//! `mmux hub run` (harness/apps/CONTRACTS.md §0 decision 2; bead f21): a
//! headless accept-mode hub on any box.
//!
//! ```text
//! mmux hub run --fabric F --listen wss://0.0.0.0:8443/bus [--tls-cert F --tls-key F | --self-signed DIR] [--json]
//! ```

pub const VERBS: &[&str] = &["run"];

pub const USAGE: &str = "usage: mmux hub run --fabric F --listen wss://HOST:PORT/bus [--tls-cert F --tls-key F | --self-signed DIR] [--json]";

/// `mmux hub <verb> …` (`args` start after `hub`).
pub fn run(args: &[String]) -> i32 {
    // stub: f21
    crate::apps::stub("hub", VERBS, USAGE, args)
}
