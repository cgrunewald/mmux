//! Fleet control plane (harness/apps/CONTRACTS.md §9): runs on the Mac or
//! headless. Install, consent plan, placement, signing and pushing docs and
//! bundles, status, logs, failover.
//!
//! | module | bead |
//! | --- | --- |
//! | [`api`] (frozen) | f01 |
//! | [`docs`], [`link`], [`keys`] | f27 |
//! | [`stage`], [`install`], [`push`] | f28 |
//! | [`status`] | f29 |
//! | [`secrets`] | f26 |
//! | [`settings`] | live app settings (`mmux apps config`) |

pub mod api;
pub mod docs;
pub mod install;
pub mod keys;
pub mod link;
pub mod push;
pub mod secrets;
pub mod settings;
pub mod stage;
pub mod status;

pub use api::{
    AppHealth, AppStatus, Approval, Controller, CtlError, CtlEvent, FleetLink, FleetStatus, InstallPlan, InstallReport, KeyProvider, NodeOutcome, NodePush, NodeStatus, PushReport,
    SecretStore, Staged,
};
pub use keys::FileKeyProvider;
pub use link::{BusLink, DirectLink, MultiLink};
pub use secrets::FileSecrets;
pub use status::StatusEvent;
