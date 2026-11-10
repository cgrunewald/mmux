//! mmux-ffi: the Mac app's Rust side (design.html §11, D16) behind a hand-written C ABI
//! (include/mmux_core.h; Swift wrapper in swift/; packaged by scripts/build-xcframework.sh).
//!
//! - [`core`]: `Core` — tokio runtime, AppState store, effect executor, per-pane
//!   libghostty-vt terminals → `PaneFrame`s, observer emitter thread.
//! - [`hosts`]: HostConn per host (Live config / Fixture fakes), connect sheet UI.
//! - [`fixture`]: Fixture mode (Z7).
//! - [`agents`]: agents per host, legacy daemons, `ctl agents` (harness/agents/CONTRACTS.md §6).
//! - [`apps`]: fleet apps, `ctl apps`, fixture apps; [`webpanel`]: the web panel bridge (harness/apps/CONTRACTS.md §12).
//! - [`config_watch`]: config load, watch, hot reload.
//! - [`journal`]: app journal (Y8).
//! - [`ctl`] / [`ctl_client`]: `mmux ctl` server + client (Z1/Z3/Z6/K3).
//! - [`scheme`]: `mmux://` (I3 app side).
//! - [`capi`]: `extern "C"` functions (the ABI); [`types`]: records crossing it.

pub mod agent_sessions; // f52: agent session records + the Agents tab session buttons
pub mod agents;
pub mod app_commands; // f63: ui.commands.run in the UI, app / plugin commands in the registry
pub mod apps;
pub mod autoconnect;
pub mod capi;
pub mod clip;
pub mod config_watch;
pub mod core;
pub mod ctl;
pub mod ctl_cli;
pub mod ctl_client;
pub mod fixture;
pub mod herdr;
pub mod hooks; // lifecycle hooks: [[hook]] events, runner, sheet, connect gate (docs/hooks.md)
pub mod hosts;
pub mod install;
pub mod journal;
pub mod js; // f64: the JS engine for key bindings (CONTRACTS §19.5)
pub mod pair; // the "Pair a phone…" sheet: tokens → QR (docs/mobile.md)
pub mod panes;
pub mod paste;
pub mod relay;
pub mod scheme;
pub mod services;
pub mod types;
pub mod webpanel;

pub use crate::core::{Core, Observer};
pub use types::*;
