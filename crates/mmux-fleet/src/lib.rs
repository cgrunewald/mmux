//! Fleet apps, pure types and logic (harness/apps/CONTRACTS.md). No I/O beyond
//! key and doc files; no clocks (`now_ms` args); no async.
//!
//! | module | what | bead |
//! | --- | --- | --- |
//! | [`types`], [`error`] | every shared shape (frozen) | f01 |
//! | [`manifest`] | app.toml parse/validate, plugin.toml compat | f03 |
//! | [`keys`], [`signed`], [`roster`], [`msgsig`] | keys, signed docs, roster, message signatures | f04 |
//! | [`network`], [`route`] | network.toml, topology, paths, route table | f05 |
//! | [`placement`], [`selector`] | selectors, solver, role resolution, failover rule | f06 |
//! | [`talk`], [`consent`] | `[talk]` → fleet rules, policy check, consent plans | f07 |
//! | [`seal`] | sealed secrets (ephemeral X25519 + HKDF + ChaCha20-Poly1305) | f26 |
//! | [`secretfile`] | the control node's secrets.json store + `mmux.secret.get` handler | f46 |

pub mod commands; // f63: app commands (§19.3 ui.commands checks, §19.4 [[commands]])
pub mod config; // live settings: effective [config] values per machine (`mmux apps config`)
pub mod consent;
pub mod error;
pub mod keys;
pub mod manifest;
pub mod msgsig;
pub mod network;
pub mod placement;
pub mod roster;
pub mod route;
pub mod schedule; // scheduled jobs: cron grammar, next fire in a zone, jitter, plain words
pub mod seal;
pub mod secretfile; // f46: FileSecrets + the mmux.secret.get handler, shared by mmux-fleetctl and mmuxd
pub mod selector;
pub mod signed;
pub mod talk;
pub mod types;

pub use error::{Diag, FleetError, Result};
pub use keys::{FleetKey, MachineKey, PublicKey};
pub use signed::{Accepted, DocStore};
pub use types::*;
