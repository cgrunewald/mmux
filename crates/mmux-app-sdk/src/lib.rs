//! Rust SDK for fleet app services (harness/apps/CONTRACTS.md §7). MIT.
//! Synchronous: std threads, no async runtime.
//!
//! - [`client`]: the app socket (JSON-RPC 2.0, Content-Length framing), `call`, notifications.
//! - [`App`]: identity and config, [`App::request`] with idempotency keys and
//!   retries, [`App::signal`], [`App::serve`] / [`App::on`] handlers on a
//!   pool of ≤ 8 threads (panics become error replies), [`App::keep_alive`],
//!   [`App::kv`] / [`App::fleet_kv`] / [`App::queue`], panes, agents,
//!   secrets, streams, exposes, [`App::blobs`] (content-addressed, fleet-wide), [`App::run`] / [`App::run_loop`] with a
//!   graceful SIGTERM stop, and reconnect after a daemon restart.
//! - [`AppError`]: `{code, reason, message}` (CONTRACTS §13); the JSON-RPC
//!   mapping is in [`error`].
//!
//! The design's worker loop:
//!
//! ```no_run
//! use std::time::Duration;
//! use mmux_app_sdk::{App, ReqOpts, SpawnOpts, Target};
//! use serde_json::json;
//!
//! let app = App::from_env()?;
//! let server = Target::role("server");
//! app.run_loop(move |app| {
//!     let bead = app.request(&server, "beads.claim", json!({"worker": app.node(), "max": app.config()["max_agents"]}),
//!         ReqOpts::timeout(Duration::from_secs(30)).key(app.new_key()))?; // idempotent
//!     if bead.is_null() {
//!         app.sleep(Duration::from_secs(10));
//!         return Ok(());
//!     }
//!     let lease = app.keep_alive(server.clone(), "beads.renew", json!({"id": bead["id"]}), Duration::from_secs(60))?;
//!     let pane = app.panes_spawn(&["claude", bead["prompt"].as_str().unwrap_or_default()], SpawnOpts::cwd(bead["repo"].as_str().unwrap_or(".")))?;
//!     let out = app.agents_wait_done(&pane.pane, None)?;
//!     lease.stop();
//!     app.request(&server, "beads.done", json!({"id": bead["id"], "summary": out["detail"]}), ReqOpts::default().durable())?;
//!     Ok(())
//! })?;
//! # Ok::<(), mmux_app_sdk::AppError>(())
//! ```

pub mod agents; // f51
pub mod app;
pub mod blobs; // fleet blobs (docs/apps.md §16)
pub mod client;
pub mod commands; // f63: ui.commands.run (§19.3)
pub mod error;
pub mod keepalive;
mod pool;
pub mod remote; // f55
pub mod services;
pub mod state;
pub mod streams;
pub mod term;

pub use agents::{AgentError, AgentEvent, AgentSession, Agents, AttachTarget, EventKind, EventStream, SessionChange, SessionDone, SessionFilter, SessionRecord, SessionWatch, StartOpts, Takeover, Tool, ToolCall, WatchHandle, YieldPolicy}; // f51
pub use app::{new_key, parse_duration, App, InboundMsg, ReqOpts, Sent, SignalOpts, Target, BACKOFF_MAX, BACKOFF_MIN, DEFAULT_TIMEOUT, SDK_NAME, STOP_GRACE};
pub use blobs::{BlobInfo, BlobList, BlobReader, Blobs, PutOpts as BlobPutOpts};
pub use client::{Client, Notification};
pub use commands::{CommandResult, Commands, RunResult, StatusReply}; // f63; StatusReply: GH #3
pub use error::{AppError, ErrorCode};
pub use keepalive::KeepAlive;
pub use pool::{pattern_specificity, topic_matches, MAX_WORKERS};
pub use remote::{LogFollow, Machine, Machines, NodeResult, RemoteError, Selector}; // f55
pub use services::{Exposed, Pane, SpawnOpts};
pub use state::{AppQueue, Kv, KvEntry, KvEvent, Lease, PutOpts, QueueStats};
pub use streams::{Incoming, Stream};
pub use term::{install_term_handler, term_requested};
