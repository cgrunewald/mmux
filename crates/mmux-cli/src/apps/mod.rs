//! `mmux apps …` (harness/apps/CONTRACTS.md §0 planner 1; bead f30): fleet
//! apps from the command line.
//!
//! ```text
//! mmux apps new <name> [--dir D]               scaffold an app (app.toml + service)
//! mmux apps dev <dir>                          run an app on the local fake fleet, reload on change
//! mmux apps install <dir|git+…#sha> [--yes]    stage, plan, consent, push, activate
//! mmux apps status [<app>] [--json]            instances on every machine
//! mmux apps logs <app> [<role>] [--on N] [-f]  instance logs
//! mmux apps rollout <app> --on <node>…         canary a new version on some nodes
//! mmux apps rollback <app> [<tree>]            activate an older version
//! mmux apps rm <app>                           stop and remove everywhere
//! mmux apps revoke <app> <grant> --on <node>   withdraw a granted permission
//! ```

/// The verbs, in usage order.
pub const VERBS: &[&str] = &["new", "dev", "install", "status", "logs", "rollout", "rollback", "rm", "revoke"];

/// Usage text.
pub const USAGE: &str = "usage: mmux apps new|dev|install|status|logs|rollout|rollback|rm|revoke …";

/// `mmux apps <verb> …` (`args` start after `apps`).
pub fn run(args: &[String]) -> i32 {
    // stub: f30
    stub("apps", VERBS, USAGE, args)
}

/// Not implemented yet: `--help` prints `usage` (exit 0); a known verb exits
/// 2 "not implemented"; anything else exits 2 with the usage.
pub fn stub(noun: &str, verbs: &[&str], usage: &str, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            println!("{usage}");
            0
        }
        Some(v) if verbs.contains(&v) => {
            eprintln!("mmux {noun} {v}: not implemented yet");
            2
        }
        Some(v) => {
            eprintln!("mmux {noun}: unknown verb {v:?}\n{usage}");
            2
        }
    }
}
