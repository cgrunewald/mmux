//! mmux-model: the app's brain, as pure deterministic logic (no I/O, no async).
//!
//! mmux-core re-exports this crate and adds the I/O side (connections, file watching,
//! FFI). Everything here is testable without a Mac, a daemon or a clock.
//!
//! - [`store`]: `AppState`, `Intent`, `reduce` → `Effect`s, view model + `StateDiff` (Q1)
//! - [`layout`]: split tree geometry (Q2)
//! - [`command`]: command language, registry, herdr aliases (Q3)
//! - [`config`]: TOML schema, diagnostics, defaults (Q4, K2)
//! - [`keymap`]: keymap compilation + key engine (K1, K4, K5)
//! - [`theme`]: themes, Ghostty import, host colors (T1)
//! - [`element`]: element tree, hit-testing, `find`, marks (Z2)
//! - [`expr`]: `when` / `wait --for` language
//! - [`palette`]: palette ranking (fuzzy + recents/frequency + key lookup)
//! - [`relay`]: the Relay inspector tab, status item and toasts (docs/relay.html)
//! - [`agents`], [`agents_config`]: agents on every machine, `[agents]` (harness/agents/CONTRACTS.md)
//! - [`apps`]: fleet apps: the Apps tab, web panels, status items, consent (harness/apps/CONTRACTS.md §12)
//! - [`paste`]: `[paste]`, path quoting, paste decisions and progress toasts (CONTRACTS §11)

pub mod agent_sessions; // f52: agent sessions on the Agents tab (CONTRACTS §17)
pub mod agents;
pub mod agents_config;
pub mod apps;
pub mod command;
pub mod config;
pub mod diffrows;
pub mod element;
pub mod expr;
pub mod ghostty;
pub mod hooks; // lifecycle hooks: [[hook]], events, the hook sheet (docs/hooks.md)
pub mod keymap;
pub mod keys;
pub mod layout;
pub mod layoutsync;
pub mod pair; // "Pair a phone…" sheet (docs/mobile.md)
pub mod palette;
pub mod paste;
pub mod relay;
pub mod skill;
pub mod pluginview;
pub mod registry; // f62: typed command registry + runtime layer, click routes, field modes (CONTRACTS §19)
pub mod store;
pub mod theme;
pub mod theme_herdr;
pub mod view;

pub use command::Command;
pub use keys::{Chord, KeyEvent, Mods};
pub use keymap::KeyResult;
pub use layout::{LayoutNode, PaneRef};
pub use store::{reduce, AppState, Effect, Intent};
pub use view::{diff, StateDiff, ViewModel};

