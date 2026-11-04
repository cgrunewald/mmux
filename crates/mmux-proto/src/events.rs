//! Typed events (§6 topics, plus §5 pane.command_started, §9
//! pane.focus_request, §11 resource.changed, §13 pane.program).
//! Events are only sent for topics the client subscribed to (`host.subscribe`),
//! except the bus + relay events (`bus.*`, `relay.*`), which go to one connection.

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::{
    error::ProtoError,
    ids::{PaneId, RepoId, ResourceId, SessionId, WorktreeId},
    methods::{PaneDecorateParams, PaneOpenResult, ResourceContent, Snapshot},
    model::*,
    relay::{BusMsg, RelayAccepted, RelayDetached},
    value::{from_value, to_value, Value},
};

pub trait Topic {
    const NAME: &'static str;
    type Data: Serialize + DeserializeOwned + std::fmt::Debug + Clone + PartialEq;
}

/// Created, renamed, state change, or removed (`session: None`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionChanged {
    pub id: SessionId,
    pub session: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSpawned {
    pub pane: Pane,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneExited {
    pub pane: PaneId,
    pub status: ExitStatus,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneTitle {
    pub pane: PaneId,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneCwd {
    pub pane: PaneId,
    pub cwd: String,
}

/// Payload for topics that only name a pane (bell, focus_request).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneOnly {
    pub pane: PaneId,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneCommandStarted {
    pub pane: PaneId,
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneCommandFinished {
    pub pane: PaneId,
    pub exit: Option<i32>,
    pub command: Option<String>,
}

/// Subscriber lagged; a fresh snapshot follows, DATA resumes at `seq`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneResync {
    pub pane: PaneId,
    pub seq: u64,
    /// Pane channel the resync applies to (the client resets that surface).
    pub channel: crate::ChannelId,
    /// Fresh snapshot; live DATA continues at `snapshot.seq`.
    pub snapshot: Option<Snapshot>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneProgram {
    pub pane: PaneId,
    /// `None` = back at the shell.
    pub program: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeChanged {
    pub repo: RepoId,
    pub id: WorktreeId,
    /// `None` = removed.
    pub worktree: Option<Worktree>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitChanged {
    pub worktree: WorktreeId,
    pub summary: GitSummary,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimAttached {
    pub pane: PaneId,
    pub socket: String,
}

/// `nvim.buffer`: from the mmux.nvim plugin's `mmux_buffer` notification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimBuffer {
    pub pane: PaneId,
    /// `enter` | `write` | `delete`.
    pub event: String,
    pub buf: u64,
    /// Absolute path; `None` for an unnamed buffer.
    pub path: Option<String>,
    pub modified: bool,
    pub filetype: String,
}

/// `nvim.cursor`: from `mmux_cursor` (debounced by the plugin).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimCursor {
    pub pane: PaneId,
    pub buf: u64,
    pub path: Option<String>,
    /// 1-based.
    pub line: u32,
    /// 1-based.
    pub col: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimDiagCounts {
    pub error: u32,
    pub warn: u32,
    pub info: u32,
    pub hint: u32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimDiagnostic {
    pub line: u32,
    pub col: u32,
    /// `error` | `warn` | `info` | `hint`.
    pub severity: String,
    pub message: String,
    pub source: Option<String>,
}

/// `nvim.diagnostics`: from `mmux_diagnostics` (items: most severe first, capped by the plugin).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NvimDiagnostics {
    pub pane: PaneId,
    pub buf: u64,
    pub path: Option<String>,
    pub counts: NvimDiagCounts,
    pub items: Vec<NvimDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginViewUpdated {
    pub plugin: String,
    pub view: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginNotify {
    pub plugin: String,
    pub level: NotifyLevel,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceChanged {
    pub id: ResourceId,
    /// New content; `None` = refetch (`resource.open` again).
    pub content: Option<ResourceContent>,
}

macro_rules! topics {
    ($( $variant:ident = $name:literal : $data:ident; )*) => {
        /// Marker types, one per topic.
        pub mod t {
            $(
                #[derive(Debug, Clone, Copy)]
                pub struct $variant;
                impl super::Topic for $variant {
                    const NAME: &'static str = $name;
                    type Data = super::$data;
                }
            )*
        }

        /// Every topic name this build knows.
        pub const TOPICS: &[&str] = &[$($name),*];

        #[derive(Debug, Clone, PartialEq)]
        pub enum EventData {
            $( $variant($data), )*
            /// Topic unknown to this build; data kept raw.
            Unknown { topic: String, data: Value },
        }

        impl EventData {
            pub fn topic(&self) -> &str {
                match self {
                    $( EventData::$variant(_) => $name, )*
                    EventData::Unknown { topic, .. } => topic,
                }
            }

            pub fn decode(topic: &str, data: &Value) -> Result<EventData, ProtoError> {
                Ok(match topic {
                    $( $name => EventData::$variant(from_value(data)?), )*
                    _ => EventData::Unknown { topic: topic.to_owned(), data: data.clone() },
                })
            }

            pub fn data_value(&self) -> Result<Value, ProtoError> {
                match self {
                    $( EventData::$variant(d) => to_value(d), )*
                    EventData::Unknown { data, .. } => Ok(data.clone()),
                }
            }
        }
    };
}

topics! {
    SessionChanged = "session.changed": SessionChanged;
    PaneSpawned = "pane.spawned": PaneSpawned;
    PaneExited = "pane.exited": PaneExited;
    PaneTitle = "pane.title": PaneTitle;
    PaneCwd = "pane.cwd": PaneCwd;
    PaneBell = "pane.bell": PaneOnly;
    PaneCommandStarted = "pane.command_started": PaneCommandStarted;
    PaneCommandFinished = "pane.command_finished": PaneCommandFinished;
    PaneResync = "pane.resync": PaneResync;
    PaneProgram = "pane.program": PaneProgram;
    PaneFocusRequest = "pane.focus_request": PaneOnly;
    PaneDecorated = "pane.decorated": PaneDecorateParams;
    SnapshotChunk = "snapshot.chunk": SnapshotChunk;
    HostEventsLagged = "host.events_lagged": EventsLagged;
    PaneInputDropped = "pane.input_dropped": InputDropped;
    WorktreeChanged = "worktree.changed": WorktreeChanged;
    GitChanged = "git.changed": GitChanged;
    NvimAttached = "nvim.attached": NvimAttached;
    NvimBuffer = "nvim.buffer": NvimBuffer;
    NvimCursor = "nvim.cursor": NvimCursor;
    NvimDiagnostics = "nvim.diagnostics": NvimDiagnostics;
    PluginViewUpdated = "plugin.view_updated": PluginViewUpdated;
    PluginNotify = "plugin.notify": PluginNotify;
    ResourceChanged = "resource.changed": ResourceChanged;
    // R-OPEN: a pane asked clients to open a page / file / URL (`pane.open`).
    PaneOpen = "pane.open": PaneOpenResult;
    // bus + relay (docs/relay.html): sent to one connection, regardless of `host.subscribe`
    BusOutbound = "bus.outbound": BusMsg;
    BusInbound = "bus.inbound": BusMsg;
    RelayAccepted = "relay.accepted": RelayAccepted;
    RelayDetached = "relay.detached": RelayDetached;
}

/// Remainder of a chunked snapshot (see `Snapshot::chunk_id`). Sent only to the
/// requesting connection, in order, before any DATA on that pane channel.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SnapshotChunk {
    pub chunk_id: u64,
    pub offset: u64,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
    pub last: bool,
}

/// Events were dropped for this (slow) connection; re-list state.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsLagged {
    pub dropped: u64,
}

/// Input refused because the pane's input queue stayed full.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InputDropped {
    pub pane: PaneId,
    pub channel: crate::ChannelId,
    pub bytes: u64,
}
