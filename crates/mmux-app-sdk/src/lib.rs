//! Rust SDK for fleet app services (harness/apps/CONTRACTS.md §7). MIT.
//!
//! - [`client`] (real, f01): the app socket, `call`, notifications.
//! - [`App`] (f31): roles, requests with keys and retries, serve, keepAlive,
//!   KV, queue, panes, agents, secrets, streams.
//!
//! ```no_run
//! use mmux_app_sdk::{App, ReqOpts, Target};
//! let app = App::from_env()?;
//! let reply = app.request(&Target::role("server"), "beads.claim", serde_json::json!({}), ReqOpts::default())?;
//! # Ok::<(), mmux_app_sdk::AppError>(())
//! ```

pub mod app;
pub mod client;
pub mod error;

pub use app::{parse_duration, App, AppQueue, InboundMsg, KeepAlive, Kv, ReqOpts, SignalOpts, Target};
pub use client::{Client, Notification};
pub use error::{AppError, ErrorCode};
