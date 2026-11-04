//! The Mac-side relay CLI (docs/relay.html "CLI"):
//!
//! ```text
//! mmux relay [run] [--hosts a,b] [--config PATH]   headless relay (foreground)
//! mmux relay allow '<rule>' | deny '<rule>' | list | check <from> <to> <topic|port:N>
//! mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | rm <id> | list
//! mmux push <dir> --hosts a,b
//! ```
//!
//! stub: bead 13 (13-headless).

pub const USAGE: &str = "usage: mmux relay [run] [--hosts a,b] [--config PATH] | relay allow|deny '<rule>' | relay list | relay check <from> <to> <topic|port:N>
       mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | bridge rm <id> | bridge list
       mmux push <dir> --hosts a,b";

/// `args[0]` is the verb (`relay`, `bridge` or `push`): exit code.
pub fn run(_args: &[String]) -> i32 {
    eprintln!("mmux relay: not implemented yet\n{USAGE}"); // stub: bead 13
    2
}
