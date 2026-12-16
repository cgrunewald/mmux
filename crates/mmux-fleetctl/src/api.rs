//! The controller API (CONTRACTS §9.9). Frozen after f01: traits, the
//! [`Controller`] struct, errors, events and reports. Method bodies live in
//! the bead modules (`docs.rs` f27, `stage.rs`/`install.rs`/`push.rs` f28,
//! `status.rs` f29), each with its own state struct inside [`Controller`].

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use mmux_fleet::{AppManifest, ConsentPlan, Diag, FleetError, FleetKey, Grant, Placement, PlanWarning};
use mmux_proto::{
    fleet::{exit, reason, BundleEntry, InstanceStatus},
    ErrorCode, RpcError,
};
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ errors

#[derive(Debug, thiserror::Error)]
pub enum CtlError {
    /// A seam not filled yet (names the bead).
    #[error("not implemented ({0})")]
    NotImplemented(&'static str),
    #[error("{0} is unreachable")]
    Unreachable(String),
    /// A node answered with an error.
    #[error("{node}: {error}")]
    Rpc { node: String, error: RpcError },
    /// The manifest / network.toml / source is invalid.
    #[error("invalid: {}", .0.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<Diag>),
    /// The user declined (reason `consent_required`).
    #[error("consent required")]
    ConsentRequired,
    #[error("{0}")]
    Fleet(#[from] FleetError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

impl CtlError {
    /// The §13 reason, when one applies.
    pub fn reason(&self) -> Option<String> {
        match self {
            CtlError::Rpc { error, .. } => mmux_proto::fleet::reason_of(error).map(str::to_owned),
            CtlError::ConsentRequired => Some(reason::CONSENT_REQUIRED.into()),
            CtlError::Fleet(e) => e.reason().map(str::to_owned),
            _ => None,
        }
    }

    /// CLI exit code (CONTRACTS §13).
    pub fn exit_code(&self) -> i32 {
        match self {
            CtlError::ConsentRequired => exit::CONSENT_DECLINED,
            CtlError::Unreachable(_) => exit::RELAY_DOWN,
            CtlError::Invalid(_) => exit::USAGE,
            CtlError::Fleet(FleetError::BadSignature | FleetError::Unsigned | FleetError::FleetMismatch) => exit::VERIFY,
            CtlError::Rpc { error, .. } => match (error.code, mmux_proto::fleet::reason_of(error)) {
                (_, Some(reason::BUNDLE_SHA | reason::DRIVER_SHA | reason::BAD_SIGNATURE | reason::FLEET_MISMATCH)) => exit::VERIFY, // gh-47m: another fleet's key, as `mmux fleet` documents
                (ErrorCode::PermissionDenied, _) => exit::DENIED,
                (ErrorCode::RelayDown, _) => exit::RELAY_DOWN,
                (ErrorCode::Timeout, _) => exit::TIMEOUT,
                (ErrorCode::NotFound, _) => exit::NO_INSTANCE,
                _ => 1,
            },
            _ => 1,
        }
    }
}

pub type Result<T, E = CtlError> = std::result::Result<T, E>;

// ------------------------------------------------------------------ seams

/// How the controller reaches daemons (f27: `DirectLink`, `BusLink`, `MultiLink`).
#[async_trait]
pub trait FleetLink: Send + Sync {
    /// Call a daemon method by name (msgpack ↔ JSON at the edge).
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError>;
    /// Nodes reachable now.
    fn reachable(&self) -> BTreeSet<String>;
}

/// The fleet signing key (Keychain on the Mac, a `0600` file headless).
pub trait KeyProvider: Send + Sync {
    fn fleet_key(&self) -> Result<FleetKey, CtlError>;
}

/// App secret values on the control node.
pub trait SecretStore: Send + Sync {
    fn get(&self, app: &str, name: &str) -> Option<String>;
    fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError>;
}

// ------------------------------------------------------------------ events + reports

/// What `tick` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CtlEvent {
    /// Placement v+1 with the role fenced (`committed: false`).
    Fenced { app: String, role: String, version: u64, new_holder: String },
    /// Waiting for these hubs to ack the fence.
    WaitingForHubs { app: String, role: String, version: u64, missing: Vec<String> },
    /// v+2 committed; the new holder starts.
    Committed { app: String, role: String, version: u64, holder: String },
    /// Docs pushed to a node that was unreachable before.
    Pushed { node: String, versions: BTreeMap<String, u64> },
    NodeDown { node: String, since_ms: u64 },
    NodeUp { node: String },
}

/// A source copied into the controller cache with its chunks computed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Staged {
    /// As given: a dir or `git+https://…#<sha>`.
    pub source: String,
    /// The cache copy.
    pub dir: PathBuf,
    pub manifest: AppManifest,
    /// Tree sha (CONTRACTS §9.7.2).
    pub tree: String,
    pub files: Vec<BundleEntry>,
    /// Chunk sha → file in the cache.
    pub chunks: BTreeMap<String, PathBuf>,
    pub bytes: u64,
}

/// Plan for an install: placement, consent and warnings. Never mutates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstallPlan {
    pub staged: Staged,
    /// The proposed placement (all apps).
    pub placement: Placement,
    pub consent: ConsentPlan,
    pub warnings: Vec<PlanWarning>,
    /// Nodes that get the bundle.
    pub nodes: Vec<String>,
}

/// The user's answer to the consent sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Approval {
    pub approved: bool,
    /// `(node, grant)` the user unticked.
    pub deselected: Vec<(String, Grant)>,
}

/// One node's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeOutcome {
    pub ok: bool,
    pub error: Option<String>,
    /// §13 reason.
    pub reason: Option<String>,
}

/// Result of `apply` / `rollback` / `rollout`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallReport {
    pub app: String,
    pub version: String,
    pub tree: String,
    pub nodes: BTreeMap<String, NodeOutcome>,
    pub instances: Vec<InstanceStatus>,
    /// Chunks actually sent (0 on a re-install of the same tree).
    pub chunks_sent: u64,
}

/// One node's doc push.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePush {
    /// Kind → version held after the push.
    pub versions: BTreeMap<String, u64>,
    pub error: Option<String>,
    pub reason: Option<String>,
}

/// Result of `push_docs`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PushReport {
    pub nodes: BTreeMap<String, NodePush>,
}

/// App health in [`FleetStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppHealth {
    Running,
    Degraded,
    #[default]
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppStatus {
    pub name: String,
    pub version: String,
    pub tree: String,
    /// Unreachable nodes' instances are kept with state `unknown`.
    pub instances: Vec<InstanceStatus>,
    /// `(role, node)` placed but not reported.
    pub placed_but_missing: Vec<(String, String)>,
    /// GH #12: `(role, why)` of roles placed on no machine (an `every` role nobody matches), e.g. `("worker", "0 machines match label:factory-worker")`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub empty_roles: Vec<(String, String)>,
    pub health: AppHealth,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeStatus {
    pub name: String,
    pub reachable: bool,
    /// No `fleet`/`apps` cap.
    pub old_daemon: bool,
    pub facts_age_ms: Option<u64>,
    /// How the controller reaches it (`relay-mac`, `ws`, …).
    pub link: Option<String>,
}

/// Fleet-wide status (`Controller::status`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetStatus {
    pub apps: Vec<AppStatus>,
    pub nodes: Vec<NodeStatus>,
}

// ------------------------------------------------------------------ controller

/// The control plane. Methods: `enroll`, `push_docs`, `tick`, `set_labels`,
/// `set_network` (docs.rs, f27); `stage` (stage.rs), `plan`, `apply`,
/// `remove`, `rollback`, `rollout` (install.rs, f28); `status`, `logs`,
/// `watch` (status.rs, f29).
pub struct Controller {
    pub(crate) link: Arc<dyn FleetLink>,
    pub(crate) keys: Arc<dyn KeyProvider>,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) state_dir: PathBuf,
    /// f27's state.
    pub(crate) docs: crate::docs::DocsState,
    /// f28's state.
    pub(crate) install: crate::install::InstallState,
    /// f29's state.
    pub(crate) status: crate::status::StatusState,
}

impl Controller {
    /// A controller whose state (signed docs, labels, cache) lives in `state_dir`.
    pub fn new(link: Arc<dyn FleetLink>, keys: Arc<dyn KeyProvider>, secrets: Arc<dyn SecretStore>, state_dir: &Path) -> Result<Controller> {
        std::fs::create_dir_all(state_dir)?;
        Ok(Controller {
            docs: crate::docs::DocsState::load(state_dir)?,
            install: crate::install::InstallState::default(),
            status: crate::status::StatusState::default(),
            link,
            keys,
            secrets,
            state_dir: state_dir.to_owned(),
        })
    }

    pub fn state_dir(&self) -> &Path { &self.state_dir }
    pub fn link(&self) -> &Arc<dyn FleetLink> { &self.link }
    pub fn keys(&self) -> &Arc<dyn KeyProvider> { &self.keys }
    pub fn secrets(&self) -> &Arc<dyn SecretStore> { &self.secrets }
}
