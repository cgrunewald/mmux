//! mmux-git: worktrees, live git status, structured diffs, hunk staging and
//! inspector resources for the daemon (design §8, §11).
//!
//! - Reads (status, diff, log, refs, ahead/behind) use gix.
//! - Writes (worktree add/remove, stage/unstage, commit, checkout, fetch) run
//!   the `git` CLI so hooks and config apply.
//! - [`GitService`] owns the registry, per-worktree watchers and open
//!   resources; its request functions map 1:1 to protocol methods and its
//!   events (`git.changed`, `worktree.changed`, `resource.changed`) arrive on
//!   the receiver returned by [`GitService::new`].

pub mod cli;
pub mod diff;
pub mod err;
pub mod ports;
pub mod resource;
pub mod service;
pub mod status;
pub mod watch;
pub mod worktree;

pub use resource::{FetchServer, OpenedResource, ResourceStream};
pub use service::{Config, GitService};
pub use watch::{WatchMode, WatchStatsSnapshot};
