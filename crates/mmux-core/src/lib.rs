//! mmux-core: all app logic. So far: daemon connections (design.html §6
//! client side), connectors (§7 "Connectors") and per-user bootstrap (§7, §15).
//!
//! - [`conn`]: [`conn::Client`] (one framed connection: request/response
//!   correlation, events, pane channels with CREDIT flow control) and
//!   [`conn::HostConn`] (the §7 connect flow plus reconnect + resume).
//! - [`connector`]: the [`connector::Connector`] trait and the built-in
//!   `local` / `ssh` / `command` / `script` kinds, config (`[hosts.X]`,
//!   `[connectors.X]`), templates, `reauth_on` classification, shared prepare.
//! - [`bootstrap`]: probe, pick a binary from the dist dir, upload with sha256
//!   verify + atomic mv, register a user service.

pub mod bootstrap;
pub mod conn;
pub mod connector;
pub mod hookproc; // lifecycle hooks + mmux.sh.run: one login-shell command in its own process group (docs/hooks.md)

/// Version of this build; the daemon version bootstrap installs/expects.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
