//! Typed methods (§6 methods table, plus §8 git, §9 nvim, §10 plugin, §11 resource).
//!
//! Each method has a marker type in [`m`] implementing [`Method`] (name ↔
//! Params ↔ Result) and a variant of [`Call`] (server-side dispatch).
//! [`Call::Unknown`] keeps the raw msgpack params of methods this build
//! doesn't know.

use std::collections::BTreeMap;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::{
    channel::ChannelId,
    error::ProtoError,
    handshake::{Hello, Welcome},
    ids::{PaneId, RepoId, ResourceId, SessionId, WorktreeId},
    model::*,
    relay::{
        BusAckParams, BusDeliverParams, BusDeliverResult, BusListenParams, BusPublishParams, BusPublishResult, BusReplyParams, HookInfo, HookInstallParams,
        HookListResult, HookRemoveParams, RelayAttachParams, RelayAttachResult, RelayListenParams, RelayListenResult, RelayUnlistenParams,
    },
    value::{from_params, to_value, Value},
};

/// A CTRL method: wire name plus typed params and result.
pub trait Method {
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned + std::fmt::Debug + Clone + PartialEq;
    type Result: Serialize + DeserializeOwned + std::fmt::Debug + Clone + PartialEq;
}

/// `{}` params or result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Empty {}

// ------------------------------------------------------------------ host

/// `host.subscribe{topics}`. Replaces the connection's previous set.
///
/// Each entry is either an exact topic (`git.changed`) or a trailing-glob
/// prefix: `pane.*` matches every topic starting with `pane.`, and `*`
/// matches everything. No other wildcard positions. See [`topic_matches`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HostSubscribeParams {
    pub topics: Vec<String>,
}

impl HostSubscribeParams {
    /// True if any pattern matches `topic`.
    pub fn matches(&self, topic: &str) -> bool { self.topics.iter().any(|p| topic_matches(p, topic)) }
}

/// Subscription pattern match: exact, `prefix.*` (trailing glob), or `*`.
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => topic.starts_with(prefix),
        None => pattern == topic,
    }
}

// ------------------------------------------------------- repo / worktree

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoListResult {
    pub repos: Vec<Repo>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RepoAddParams {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RepoRemoveParams {
    pub id: RepoId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorktreeListParams {
    pub repo: RepoId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeListResult {
    pub worktrees: Vec<Worktree>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorktreeCreateParams {
    pub repo: RepoId,
    pub branch: String,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// Also create a session with one terminal (§8 "new task" flow).
    #[serde(default)]
    pub create_session: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeCreateResult {
    pub worktree: Worktree,
    pub session: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorktreeRemoveParams {
    pub id: WorktreeId,
    #[serde(default)]
    pub force: bool,
}

// --------------------------------------------------------------- session

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionListResult {
    pub sessions: Vec<Session>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionCreateParams {
    pub name: String,
    #[serde(default)]
    pub worktree: Option<WorktreeId>,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionRenameParams {
    pub session: SessionId,
    pub name: String,
}

/// `session.kill`, `session.respawn`, `layout.get`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionRef {
    pub session: SessionId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutGetResult {
    #[serde(with = "serde_bytes")]
    pub blob: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LayoutPutParams {
    pub session: SessionId,
    #[serde(with = "serde_bytes")]
    pub blob: Vec<u8>,
}

// ------------------------------------------------------------------ pane

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneSpawnParams {
    pub session: SessionId,
    pub kind: PaneKind,
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    pub size: Size,
    /// Never persisted (scrollback, cwd, command) — §15 privacy.
    #[serde(default)]
    pub private: bool,
}

/// `{pane, channel}`. The new pane is already attached for the caller.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSpawnResult {
    pub pane: Pane,
    pub channel: ChannelId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneAttachParams {
    pub pane: PaneId,
    /// Resume from this byte offset if still in the replay buffer.
    #[serde(default)]
    pub resume_seq: Option<u64>,
}

/// VT byte stream that rebuilds the screen (§5). Live DATA continues at `seq`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub seq: u64,
    pub size: Size,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
    /// Chunked snapshot (> 512 KiB): full length; remaining bytes follow as
    /// `snapshot.chunk` events with this `chunk_id`. Absent = complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_len: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<u64>,
}

/// `pane.set_private`: private panes are never written to disk (§15).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSetPrivateParams {
    pub pane: PaneId,
    pub private: bool,
}

/// `session.set_restore`: per-session scrollback persistence opt-out (§15).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionSetRestoreParams {
    pub session: SessionId,
    pub scrollback: bool,
}

/// How an attach starts: `{"snapshot": {...}}` or `{"resumed": {seq}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachStart {
    /// Reset the surface and feed `bytes`; DATA follows from `seq`.
    Snapshot(Snapshot),
    /// DATA frames replay from `seq` (= the requested `resume_seq`).
    Resumed { seq: u64 },
}

impl Default for AttachStart {
    fn default() -> Self { AttachStart::Resumed { seq: 0 } }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneAttachResult {
    pub channel: ChannelId,
    pub start: AttachStart,
}

/// `pane.detach`, `pane.focus`, `pane.snapshot`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneRef {
    pub pane: PaneId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneResizeParams {
    pub pane: PaneId,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneKillParams {
    pub pane: PaneId,
    /// Defaults to SIGHUP on the daemon.
    #[serde(default)]
    pub signal: Option<i32>,
}

// ------------------------------------------------------------------- git

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorktreeRef {
    pub worktree: WorktreeId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitDiffParams {
    pub worktree: WorktreeId,
    pub scope: DiffScope,
    /// Ref to diff against when `scope == ref`.
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// Context lines (default 3).
    #[serde(default)]
    pub context: Option<u32>,
    /// Paging cursor from a previous `next_cursor` (responses ≤256 KiB).
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitDiffResult {
    pub files: Vec<FileDiff>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitLogParams {
    pub worktree: WorktreeId,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitLogResult {
    pub commits: Vec<Commit>,
}

/// `git.stage` / `git.unstage` / `git.discard`: whole paths and/or individual
/// hunks. `git.discard` drops unstaged changes: paths are restored from the
/// index (untracked paths are deleted), hunks are reverse-applied from the
/// unstaged diff.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitStageParams {
    pub worktree: WorktreeId,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub hunks: Vec<HunkId>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitCommitParams {
    pub worktree: WorktreeId,
    pub message: String,
    #[serde(default)]
    pub amend: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitCommitResult {
    pub oid: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitCheckoutParams {
    pub worktree: WorktreeId,
    /// Branch, tag or oid.
    pub target: String,
    /// `-b`: create the branch.
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitFetchParams {
    pub worktree: WorktreeId,
    #[serde(default)]
    pub remote: Option<String>,
}

// ------------------------------------------------------------------ open (R-OPEN)

/// `pane.open{pane, target, cwd?}`: a program in `pane` asks attached clients
/// to show `target` in an inspector tab on this host (`mmux open <path|url>`
/// inside a remote pane, the private OSC `1337;MmuxOpen=<uri>`, or a client's
/// ⌘-click hit-test). The daemon resolves `target`: an `http(s)://` URL stays a
/// URL (`url` kind; loopback URLs are port-forwarded by the client); anything
/// else is a path resolved against `cwd` (else the pane's cwd) that must exist
/// (`page` for `.html`/`.htm`, else `file`). It then emits `pane.open`.
/// Unknown pane → `not_found`; rate-limited per pane (`busy`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneOpenParams {
    pub pane: PaneId,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `cli` | `osc` | `click` (shown in the client's toast; informational).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// What `pane.open` resolved `target` to (also the `pane.open` event payload).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneOpenResult {
    pub pane: PaneId,
    /// `page` | `file` | `url`.
    pub kind: ResourceKind,
    /// Absolute path on the host, or the URL.
    pub uri: String,
    pub source: String,
}

// ------------------------------------------------------------------ nvim

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NvimOpenParams {
    pub worktree: WorktreeId,
    pub path: String,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub col: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimOpenResult {
    /// The nvim pane used (spawned if none existed). `pane.focus_request` follows.
    pub pane: PaneId,
    pub spawned: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NvimExecParams {
    pub pane: PaneId,
    pub cmd: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimExecResult {
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimInstance {
    pub pane: PaneId,
    pub session: SessionId,
    pub worktree: Option<WorktreeId>,
    pub socket: String,
    pub attached: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimListResult {
    pub instances: Vec<NvimInstance>,
}

// ---------------------------------------------------------------- plugin

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginListResult {
    pub plugins: Vec<PluginInfo>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginInstallParams {
    /// Path, git URL, or archive URL.
    pub source: String,
}

/// `plugin.enable` / `plugin.disable`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginRef {
    pub plugin: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginCommandParams {
    pub plugin: String,
    pub command: String,
    #[serde(default = "crate::value::nil")]
    pub args: Value,
    /// Invocation context (focused pane/worktree/host, selection…), passed through to the plugin.
    #[serde(default = "crate::value::nil")]
    pub context: Value,
}

/// `pane.write`: write bytes to a pane's PTY (plugins with `pane.write`, `mmux ctl send-keys`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneWriteParams {
    pub pane: PaneId,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

/// `pane.decorate`: attach (or clear with `badge: None`) a small badge to a pane, owned by `source`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneDecorateParams {
    pub pane: PaneId,
    pub source: String,
    pub badge: Option<String>,
}

/// `pane.rerun`: re-run the command that was running before a restore (§15).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneRerunParams {
    pub pane: PaneId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginCommandResult {
    #[serde(default = "crate::value::nil")]
    pub result: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginViewParams {
    pub plugin: String,
    pub view: String,
    /// Context passed to `view.render` (focused worktree etc).
    #[serde(default = "crate::value::nil")]
    pub context: Value,
}

// -------------------------------------------------------------- resource

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResourceListParams {
    /// Search files under just this remote directory (absolute or ~).
    /// Absent for the normal worktree/log/port catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default)]
    pub kind: Option<ResourceKind>,
    #[serde(default)]
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceEntry {
    pub resource: Resource,
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceListResult {
    pub resources: Vec<ResourceEntry>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResourceOpenParams {
    pub kind: ResourceKind,
    pub uri: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    /// DATA frames (log follow).
    #[default]
    Data,
    /// FETCH frames (pages: path -> bytes).
    Fetch,
    /// PORTFWD frames (dev-server URL).
    Portfwd,
}

/// `content | stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceContent {
    Inline {
        mime: String,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// Structured content (diff resources reuse [`GitDiffResult`]).
    Diff(GitDiffResult),
    Stream { channel: ChannelId, kind: StreamKind },
}

impl Default for ResourceContent {
    fn default() -> Self { ResourceContent::Inline { mime: String::new(), bytes: Vec::new() } }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceOpenResult {
    pub id: ResourceId,
    pub content: ResourceContent,
}

/// `resource.portfwd.open{resource | port}`: exactly one of the two.
/// One PORTFWD channel per forwarded TCP connection; the client calls this
/// once per accepted local socket. The daemon connects to `127.0.0.1:<port>`
/// (the port of a `url` resource, or `port` directly). PORTFWD channels use
/// the same CREDIT flow control as pane DATA channels.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PortFwdOpenParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<ResourceId>,
    /// Host-local port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Resolved [`PortFwdOpenParams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortFwdTarget {
    Resource(ResourceId),
    Port(u16),
}

impl PortFwdOpenParams {
    pub fn resource(id: ResourceId) -> Self { Self { resource: Some(id), port: None } }
    pub fn port(port: u16) -> Self { Self { resource: None, port: Some(port) } }

    /// `Err(invalid_params)` unless exactly one of `resource` / `port` is set.
    pub fn target(&self) -> Result<PortFwdTarget, crate::error::RpcError> {
        match (self.resource, self.port) {
            (Some(r), None) => Ok(PortFwdTarget::Resource(r)),
            (None, Some(p)) => Ok(PortFwdTarget::Port(p)),
            _ => Err(crate::error::RpcError::new(
                crate::error::ErrorCode::InvalidParams,
                "resource.portfwd.open needs exactly one of resource, port",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PortFwdOpenResult {
    /// New PORTFWD channel; CLOSE on either side ends the TCP connection.
    pub channel: ChannelId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResourceRef {
    pub id: ResourceId,
}

/// `client.list` result: the §4 `Client` model per attached connection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientListResult {
    pub clients: Vec<crate::model::Client>,
}

/// `pane.list` result ([`raw::PaneList`]).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneListResult {
    pub panes: Vec<Pane>,
}

// ------------------------------------------------------------- registry

macro_rules! methods {
    ($( $(#[$doc:meta])* $variant:ident = $name:literal : $params:ident => $result:ident; )*) => {
        /// Marker types, one per method.
        pub mod m {
            $(
                $(#[$doc])*
                #[derive(Debug, Clone, Copy)]
                pub struct $variant;
                impl super::Method for $variant {
                    const NAME: &'static str = $name;
                    type Params = super::$params;
                    type Result = super::$result;
                }
            )*
        }

        /// Every method name this build knows.
        pub const METHODS: &[&str] = &[$($name),*];

        /// A decoded request.
        #[derive(Debug, Clone, PartialEq)]
        pub enum Call {
            $( $(#[$doc])* $variant($params), )*
            /// Method unknown to this build; params kept raw.
            Unknown { method: String, params: Value },
        }

        impl Call {
            pub fn method(&self) -> &str {
                match self {
                    $( Call::$variant(_) => $name, )*
                    Call::Unknown { method, .. } => method,
                }
            }

            pub fn decode(method: &str, params: &Value) -> Result<Call, ProtoError> {
                Ok(match method {
                    $( $name => Call::$variant(from_params(params)?), )*
                    _ => Call::Unknown { method: method.to_owned(), params: params.clone() },
                })
            }

            pub fn params_value(&self) -> Result<Value, ProtoError> {
                match self {
                    $( Call::$variant(p) => to_value(p), )*
                    Call::Unknown { params, .. } => Ok(params.clone()),
                }
            }
        }
    };
}

methods! {
    /// Handshake; must be the first request on a connection.
    Hello = "hello": Hello => Welcome;

    HostInfo = "host.info": Empty => HostInfo;
    HostSubscribe = "host.subscribe": HostSubscribeParams => Empty;

    RepoList = "repo.list": Empty => RepoListResult;
    RepoAdd = "repo.add": RepoAddParams => Repo;
    RepoRemove = "repo.remove": RepoRemoveParams => Empty;
    WorktreeList = "worktree.list": WorktreeListParams => WorktreeListResult;
    WorktreeCreate = "worktree.create": WorktreeCreateParams => WorktreeCreateResult;
    WorktreeRemove = "worktree.remove": WorktreeRemoveParams => Empty;

    SessionList = "session.list": Empty => SessionListResult;
    /// Attached clients (§4 `Client`).
    ClientList = "client.list": Empty => ClientListResult;
    SessionCreate = "session.create": SessionCreateParams => Session;
    SessionRename = "session.rename": SessionRenameParams => Empty;
    SessionKill = "session.kill": SessionRef => Empty;
    SessionRespawn = "session.respawn": SessionRef => Session;
    LayoutGet = "layout.get": SessionRef => LayoutGetResult;
    LayoutPut = "layout.put": LayoutPutParams => Empty;

    PaneSpawn = "pane.spawn": PaneSpawnParams => PaneSpawnResult;
    PaneAttach = "pane.attach": PaneAttachParams => PaneAttachResult;
    PaneDetach = "pane.detach": PaneRef => Empty;
    PaneResize = "pane.resize": PaneResizeParams => Empty;
    PaneFocus = "pane.focus": PaneRef => Empty;
    PaneKill = "pane.kill": PaneKillParams => Empty;
    PaneSnapshot = "pane.snapshot": PaneRef => Snapshot;
    PaneWrite = "pane.write": PaneWriteParams => Empty;
    PaneDecorate = "pane.decorate": PaneDecorateParams => Empty;
    PaneRerun = "pane.rerun": PaneRerunParams => Empty;
    PaneSetPrivate = "pane.set_private": PaneSetPrivateParams => Empty;
    SessionSetRestore = "session.set_restore": SessionSetRestoreParams => Empty;
    SessionForget = "session.forget": SessionRef => Empty;

    GitStatus = "git.status": WorktreeRef => GitSummary;
    GitDiff = "git.diff": GitDiffParams => GitDiffResult;
    GitLog = "git.log": GitLogParams => GitLogResult;
    GitStage = "git.stage": GitStageParams => Empty;
    GitUnstage = "git.unstage": GitStageParams => Empty;
    /// Drop unstaged changes (paths and/or hunks; wire shape = `git.stage`).
    GitDiscard = "git.discard": GitStageParams => Empty;
    GitCommit = "git.commit": GitCommitParams => GitCommitResult;
    GitCheckout = "git.checkout": GitCheckoutParams => Empty;
    GitFetch = "git.fetch": GitFetchParams => Empty;

    /// Ask attached clients to open a path / URL from this pane (R-OPEN).
    PaneOpen = "pane.open": PaneOpenParams => PaneOpenResult;

    NvimOpen = "nvim.open": NvimOpenParams => NvimOpenResult;
    NvimExec = "nvim.exec": NvimExecParams => NvimExecResult;
    NvimList = "nvim.list": Empty => NvimListResult;

    PluginList = "plugin.list": Empty => PluginListResult;
    PluginInstall = "plugin.install": PluginInstallParams => PluginInfo;
    PluginEnable = "plugin.enable": PluginRef => Empty;
    PluginDisable = "plugin.disable": PluginRef => Empty;
    PluginCommand = "plugin.command": PluginCommandParams => PluginCommandResult;
    PluginView = "plugin.view": PluginViewParams => PluginViewContent;

    ResourceList = "resource.list": ResourceListParams => ResourceListResult;
    ResourceOpen = "resource.open": ResourceOpenParams => ResourceOpenResult;
    ResourceClose = "resource.close": ResourceRef => Empty;
    /// Open one PORTFWD channel (one per forwarded TCP connection).
    ResourcePortfwdOpen = "resource.portfwd.open": PortFwdOpenParams => PortFwdOpenResult;

    // bus + relay (docs/relay.html; types in [`crate::relay`])
    BusPublish = "bus.publish": BusPublishParams => BusPublishResult;
    BusDeliver = "bus.deliver": BusDeliverParams => BusDeliverResult;
    BusReply = "bus.reply": BusReplyParams => Empty;
    BusAck = "bus.ack": BusAckParams => Empty;
    BusListen = "bus.listen": BusListenParams => Empty;
    RelayAttach = "relay.attach": RelayAttachParams => RelayAttachResult;
    RelayListen = "relay.listen": RelayListenParams => RelayListenResult;
    RelayUnlisten = "relay.unlisten": RelayUnlistenParams => Empty;
    HookList = "hook.list": Empty => HookListResult;
    HookInstall = "hook.install": HookInstallParams => HookInfo;
    HookRemove = "hook.remove": HookRemoveParams => Empty;
}

/// Typed methods that still decode as [`Call::Unknown`], so peers that match
/// them by name keep working. Use `raw::X` with `Request::typed`, and
/// [`raw::decode`] on the receiving side. Promote a method into the main table
/// once every matcher uses its `Call` variant (`git.discard` was promoted to
/// [`Call::GitDiscard`] this way).
pub mod raw {
    use super::{Empty, Method, PaneListResult};

    /// `pane.list {}` → every pane on the daemon with its title, cwd, size and
    /// state (mobile clients: one call instead of following `pane.*` events).
    /// Older daemons answer `unknown_method`; fall back to `session.list` ids.
    #[derive(Debug, Clone, Copy)]
    pub struct PaneList;
    impl Method for PaneList {
        const NAME: &'static str = "pane.list";
        type Params = Empty;
        type Result = PaneListResult;
    }

    /// Every method name in this module.
    pub const METHODS: &[&str] = &["pane.list"];

    /// Typed params of `M` if `call` is an unknown-to-`Call` request for it.
    /// `None` = a different method; `Some(Err)` = right method, bad params.
    pub fn decode<M: Method>(call: &super::Call) -> Option<Result<M::Params, crate::error::ProtoError>> {
        match call {
            super::Call::Unknown { method, params } if method == M::NAME => Some(crate::value::from_value(params)),
            _ => None,
        }
    }
}
