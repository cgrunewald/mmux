//! `mmux signal` / `mmux listen` (docs/relay.html "CLI"), on any node, against
//! `$MMUXD_SOCKET` (see [`crate::open::cli_socket`]).
//!
//! ```text
//! mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]
//!     exit 0 ok (prints the reply JSON with --wait); 3 denied, 4 relay down, 5 timeout, 6 no handler, 2 usage
//! mmux listen <pattern>... [--once] [--json]     # JSON lines: {"id","topic","from","kind","data"}
//! ```
//!
//! stub: bead 02 (skeleton) then 03 (bus-daemon).

pub const SIGNAL_USAGE: &str = "usage: mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]";
pub const LISTEN_USAGE: &str = "usage: mmux listen <pattern>... [--once] [--json]";

/// `mmux signal …` (args after `signal`): exit code.
pub fn signal(_args: &[String]) -> i32 {
    eprintln!("mmux signal: not implemented yet\n{SIGNAL_USAGE}"); // stub: bead 02/03
    2
}

/// `mmux listen …` (args after `listen`): exit code.
pub fn listen(_args: &[String]) -> i32 {
    eprintln!("mmux listen: not implemented yet\n{LISTEN_USAGE}"); // stub: bead 02/03
    2
}
