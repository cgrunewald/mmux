//! Agent sessions (harness/apps/CONTRACTS.md §17; bead f49): one coding-agent
//! run (Claude Code, Codex, a generic program) in a daemon pane, its record,
//! tags, ordered events and the `agents.*` methods that start and steer it.
//! Not the mmux Session (Workspace › Session › Pane): an [`AgentSessionId`] is
//! `as-<ULID>`.
//!
//! - Methods: [`METHODS`] (app socket, control socket, `mmux.call`, and the
//!   control node's `mmux.agents.*` bus topics, [`bus_topic`]).
//! - Topics on the control socket: [`TOPIC_EVENT`] ([`AgentEvent`]) and
//!   [`TOPIC_SESSION`] ([`SessionChange`]).
//! - Payload text (prompts, tool args / results, messages) never travels in an
//!   event: lengths only, except `tool.name` and `permission.tool / detail`
//!   (≤ [`crate::agents::MAX_DETAIL`]).
//!
//! Everything decodes as `Call::Unknown` / `EventData::Unknown` (old peers keep
//! working); every struct is `#[serde(default)]` and omits empty optionals.

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use crate::labels::AgentState;
use crate::ids::PaneId;

/// Events kept per session for `since_seq` replay.
pub const RING: usize = 1000;
/// Tags per session.
pub const MAX_TAGS: usize = 32;
/// Bytes per tag key (after the app prefix).
pub const MAX_TAG_KEY: usize = 64;
/// Bytes per tag value.
pub const MAX_TAG_VALUE: usize = 256;
/// A lower event source may not override a higher one's state within this window (§17.4).
pub const PRIORITY_WINDOW_MS: u64 = 2_000;
/// Exited sessions are kept this long by default (`[agents] keep_exited_ms`).
pub const KEEP_EXITED_MS: u64 = 24 * 3_600_000;
/// Human control ends after this long without human input (`[agents] human_idle_ms`).
pub const HUMAN_IDLE_MS: u64 = 30_000;
/// Longest `agents.send` text.
pub const MAX_SEND: usize = 64 * 1024;
/// `ToolDecl.description` bytes.
pub const MAX_TOOL_DESCRIPTION: usize = 1024;

/// Control socket topic: one [`AgentEvent`].
pub const TOPIC_EVENT: &str = "agent.event";
/// Control socket topic: one [`SessionChange`] (record created, changed, removed).
pub const TOPIC_SESSION: &str = "agent.session";
/// Bus topic namespace of the control node's calls (`mmux.agents.send`, …).
pub const BUS_PREFIX: &str = "mmux.";

/// Every `agents.*` session method (§17.5). `agents.list` / `agents.wait` are the older
/// per-pane agent methods (f16) and stay as they are. `agents.release` is the user's
/// (control socket / control node) way to take control back from a human (§17.6).
pub const METHODS: &[&str] = &[
    "agents.start",
    "agents.attach",
    "agents.detach",
    "agents.sessions.list",
    "agents.sessions.get",
    "agents.events",
    "agents.watch",
    "agents.send",
    "agents.approve",
    "agents.deny",
    "agents.interrupt",
    "agents.stop",
    "agents.resume",
    "agents.tag",
    "agents.tools.add",
    "agents.tools.remove",
    "agents.release",
    "agents.tools.list",
    "agents.tools.call",
    "agents.context.set",
    "agents.context.get",
];

/// Methods only the user calls (control socket / control node), never an app: taking control back,
/// and a pane's tools from its shell (`mmux tool`: an agent someone started by hand has no MCP bridge). */
pub const USER_METHODS: &[&str] = &["agents.release", "agents.tools.list", "agents.tools.call", "agents.context.get"];

/// Methods answered with a stream of events (a subscription).
pub const STREAM_METHODS: &[&str] = &["agents.events", "agents.watch"];

/// `mmux.agents.<…>` for `method`.
pub fn bus_topic(method: &str) -> String { format!("{BUS_PREFIX}{method}") }

/// `data.reason` values of the agent session methods (beyond CONTRACTS §13).
pub mod reason {
    /// A control verb from an app that is not the session's controller (§17.5).
    pub const NOT_CONTROLLER: &str = "not_controller";
    /// A control verb from an app while a human has control (§17.6).
    pub const HUMAN_HAS_CONTROL: &str = "human_has_control";
    /// The harness adapter has no such action (generic: approve / deny / resume).
    pub const NOT_SUPPORTED: &str = "not_supported";
    /// The session's agent has exited.
    pub const EXITED: &str = "exited";
    /// `agents.tools.*`: filled by f54.
    pub const TODO_F54: &str = "todo_f54";
    /// A tag key / value / count limit.
    pub const BAD_TAG: &str = "bad_tag";
}

// ------------------------------------------------------------------ id

/// `as-<ULID>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct AgentSessionId(String);

impl AgentSessionId {
    pub const PREFIX: &'static str = "as-";

    pub fn new() -> Self { Self(format!("{}{}", Self::PREFIX, ulid::Ulid::new())) }

    pub fn as_str(&self) -> &str { &self.0 }
}

impl fmt::Display for AgentSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

impl FromStr for AgentSessionId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.strip_prefix(Self::PREFIX) {
            Some(u) if u.parse::<ulid::Ulid>().is_ok() => Ok(Self(s.to_owned())),
            _ => Err(format!("not an agent session id (as-<ULID>): {s:?}")),
        }
    }
}

impl Serialize for AgentSessionId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(&self.0) }
}

impl<'de> Deserialize<'de> for AgentSessionId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            return Ok(Self::default());
        }
        s.parse().map_err(serde::de::Error::custom)
    }
}

// ------------------------------------------------------------------ record

/// Who started the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartedByKind {
    App,
    Human,
    /// Found by the agent detection engine (hand-started in a pane).
    #[default]
    Detected,
}

impl StartedByKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Human => "human",
            Self::Detected => "detected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StartedBy {
    pub kind: StartedByKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// The app instance that controls a session (§18.4: the node is part of it).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Controller {
    pub app: String,
    pub role: String,
    pub node: String,
}

/// Who may drive the session now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Auto,
    Paused,
    /// A human typed into the pane (§17.6).
    Human,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Paused => "paused",
            Self::Human => "human",
        }
    }
}

/// What app control does when a human types (§17.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Yield {
    /// App control verbs are refused until the user releases control or the human goes idle.
    #[default]
    Pause,
    /// Mode is reported; apps keep control.
    Continue,
}

impl Yield {
    fn is_default(&self) -> bool { *self == Self::Pause }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Exited {
    pub code: Option<i32>,
}

/// One agent session (§17.1).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSession {
    pub id: AgentSessionId,
    pub node: String,
    pub pane: PaneId,
    /// `t<n>`.
    pub address: String,
    /// `claude`, `codex`, `generic`, or the detected app.
    pub harness: String,
    /// The harness's own session id (for resume).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    pub cwd: String,
    /// Program name and flags only (never a prompt).
    pub argv_hint: String,
    pub started_by: StartedBy,
    pub controller: Option<Controller>,
    pub mode: Mode,
    pub state: AgentState,
    /// While `state` is blocked: what it waits for, when known (`permission: Bash`; `trust folder`, which
    /// `agents.approve` id `trust` answers). Absent otherwise and from older daemons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exited: Option<Exited>,
    pub tags: BTreeMap<String, String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// The session's last event seq.
    pub seq: u64,
    /// §17.6 policy (absent = `pause`).
    #[serde(rename = "yield", skip_serializing_if = "Yield::is_default")]
    pub yield_policy: Yield,
}

impl AgentSession {
    pub fn live(&self) -> bool { self.exited.is_none() }
}

// ------------------------------------------------------------------ filter

/// `agents.sessions.list` / `agents.watch` filter (§17.2): AND across fields;
/// a tag value `"*"` = the tag is set (any value).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionFilter {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<AgentState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_by: Option<StartedByKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_app: Option<String>,
}

impl SessionFilter {
    pub fn matches(&self, s: &AgentSession) -> bool {
        self.tags.iter().all(|(k, v)| s.tags.get(k).is_some_and(|have| v == "*" || have == v))
            && self.harness.as_ref().is_none_or(|h| *h == s.harness)
            && self.state.is_none_or(|st| st == s.state)
            && self.node.as_ref().is_none_or(|n| *n == s.node)
            && self.started_by.is_none_or(|k| k == s.started_by.kind)
            && self.controller_app.as_ref().is_none_or(|a| s.controller.as_ref().is_some_and(|c| c.app == *a))
    }
}

// ------------------------------------------------------------------ events

/// Where an event came from. Priority for state: hook > mcp > osc > heuristic (§17.4);
/// `daemon` events (started, mode, tags, exit) are facts, not state guesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    Hook,
    Mcp,
    Osc,
    Heuristic,
    #[default]
    Daemon,
}

impl EventSource {
    /// Higher wins.
    pub fn rank(self) -> u8 {
        match self {
            Self::Hook => 4,
            Self::Mcp => 3,
            Self::Osc => 2,
            Self::Heuristic => 1,
            Self::Daemon => 0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Mcp => "mcp",
            Self::Osc => "osc",
            Self::Heuristic => "heuristic",
            Self::Daemon => "daemon",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPhase {
    #[default]
    Pre,
    Post,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedBy {
    #[default]
    App,
    Human,
}

/// #23: `prompt.delivery` of the start prompt `agents.start` types for a harness that reports
/// readiness through hooks (Claude: SessionStart).
pub mod delivery {
    /// Typed after the harness's hook said it is up (`started` / `idle` from a hook).
    pub const HOOK: &str = "hook";
    /// No hook came within the wait (`[agents] start_ready_ms`): typed anyway.
    pub const TIMEOUT: &str = "timeout";
    /// No `prompt` from a hook followed the first typing: typed again, once.
    pub const RETRY: &str = "retry";
    /// An `agents.send` came while the start prompt still waited: typed first, at once.
    pub const BEFORE_SEND: &str = "before_send";
}

/// What happened (§17.3). Lengths, never text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    Started {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness_session: Option<String>,
    },
    Prompt {
        #[serde(default)]
        text_len: u64,
        /// #23: how a daemon-typed start prompt was delivered ([`delivery`]); absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
    },
    Tool {
        #[serde(default)]
        name: String,
        #[serde(default)]
        phase: ToolPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ms: Option<u64>,
    },
    Permission {
        #[serde(default)]
        id: String,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        detail: String,
    },
    PermissionResolved {
        #[serde(default)]
        id: String,
        #[serde(default)]
        decision: String,
        #[serde(default)]
        by: ResolvedBy,
    },
    Message {
        #[serde(default)]
        role: String,
        #[serde(default)]
        len: u64,
    },
    State {
        #[serde(default)]
        state: AgentState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    HumanInput {},
    Mode {
        #[serde(default)]
        mode: Mode,
    },
    Tagged {
        #[serde(default)]
        set: BTreeMap<String, String>,
        #[serde(default)]
        removed: Vec<String>,
    },
    Exited {
        #[serde(default)]
        code: Option<i32>,
    },
}

impl EventKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Prompt { .. } => "prompt",
            Self::Tool { .. } => "tool",
            Self::Permission { .. } => "permission",
            Self::PermissionResolved { .. } => "permission_resolved",
            Self::Message { .. } => "message",
            Self::State { .. } => "state",
            Self::HumanInput {} => "human_input",
            Self::Mode { .. } => "mode",
            Self::Tagged { .. } => "tagged",
            Self::Exited { .. } => "exited",
        }
    }
}

/// One `agent.event` (§17.3): `{session, seq, at, source, kind, ...}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub session: AgentSessionId,
    /// Per session, from 1, no gaps.
    pub seq: u64,
    /// Daemon epoch ms.
    pub at: u64,
    #[serde(default)]
    pub source: EventSource,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// One record change (`agents.watch`, topic [`TOPIC_SESSION`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionChange {
    pub session: AgentSession,
    /// Dropped from the registry (exited longer than `keep_exited_ms`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

// ------------------------------------------------------------------ tools (f54 fills the methods)

/// An app tool injected into the harness as `mmux__<app>__<name>` (§17.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolDecl {
    /// `[a-z0-9_]{1,48}`.
    pub name: String,
    /// ≤ [`MAX_TOOL_DESCRIPTION`] bytes.
    pub description: String,
    /// JSON Schema object.
    pub input_schema: crate::value::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl Default for ToolDecl {
    fn default() -> Self { Self { name: String::new(), description: String::new(), input_schema: crate::value::Value::Map(Vec::new()), timeout_ms: None } }
}

impl ToolDecl {
    pub fn validate(&self) -> Result<(), String> {
        let ok = !self.name.is_empty() && self.name.len() <= 48 && self.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok {
            return Err(format!("tool name {:?}: [a-z0-9_]{{1,48}}", self.name));
        }
        if self.description.len() > MAX_TOOL_DESCRIPTION {
            return Err(format!("tool {}: description over {MAX_TOOL_DESCRIPTION} bytes", self.name));
        }
        if !self.input_schema.is_map() {
            return Err(format!("tool {}: input_schema must be a JSON Schema object", self.name));
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ params / results

/// `agents.start` (§17.5) → [`AgentSession`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StartParams {
    /// Adapter name (`generic`; `claude` / `codex` from f50).
    pub harness: String,
    /// First prompt, sent once the agent runs (never logged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `generic`: the argv as given. Others: extra flags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The mmux Session (id) to put the pane in; default: the caller's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// A session of its own, named `app:<app>/<session_name>` for an app (created when none is
    /// live), instead of the caller's shared one. Ignored with `session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDecl>,
    #[serde(rename = "yield", skip_serializing_if = "Option::is_none")]
    pub yield_policy: Option<Yield>,
}

/// `agents.attach{session | pane}` → [`AgentSession`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<AgentSessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
    #[serde(rename = "yield", skip_serializing_if = "Option::is_none")]
    pub yield_policy: Option<Yield>,
}

/// `{session}`: get, detach, interrupt, stop, resume, release.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRef {
    pub session: AgentSessionId,
}

/// `agents.events{session, since_seq?}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsParams {
    pub session: AgentSessionId,
    pub since_seq: u64,
}

/// `agents.events` on the control socket / control node bus: the replay
/// (`seq > since_seq`, ≤ [`RING`]); live events follow on topic [`TOPIC_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsResult {
    pub events: Vec<AgentEvent>,
    /// The session's last seq when the replay was taken.
    pub seq: u64,
    /// The ring no longer holds `since_seq + 1` (older events were dropped).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gap: bool,
}

/// `agents.send{session, text}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SendParams {
    pub session: AgentSessionId,
    pub text: String,
}

/// `agents.approve` / `agents.deny{session, id}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionParams {
    pub session: AgentSessionId,
    pub id: String,
}

/// `agents.tag{session, set?, remove?}` → [`AgentSession`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TagParams {
    pub session: AgentSessionId,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
}

/// `agents.tools.add{session, tools}` (f54).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsAddParams {
    pub session: AgentSessionId,
    pub tools: Vec<ToolDecl>,
}

/// `agents.tools.remove{session, names}` (f54).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsRemoveParams {
    pub session: AgentSessionId,
    pub names: Vec<String>,
}

// ------------------------------------------------------------------ tags

/// A tag key: `[a-z0-9_.\-/]{1,64}`.
pub fn valid_tag_key(k: &str) -> bool { !k.is_empty() && k.len() <= MAX_TAG_KEY && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-' | b'/')) }

/// The stored key of an app's tag: `<app>/<key>` (§17.2).
pub fn app_tag_key(app: &str, key: &str) -> String { format!("{app}/{key}") }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{from_value, to_value, Value};

    fn ev(kind: EventKind) -> AgentEvent { AgentEvent { session: AgentSessionId::new(), seq: 3, at: 99, source: EventSource::Osc, kind } }

    fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> { v.as_map()?.iter().find(|(kk, _)| kk.as_str() == Some(k)).map(|(_, v)| v) }

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_map().unwrap().iter().map(|(k, _)| k.as_str().unwrap().to_owned()).collect();
        k.sort();
        k
    }

    #[test]
    fn ids_are_as_ulid() {
        let id = AgentSessionId::new();
        assert!(id.as_str().starts_with("as-") && id.as_str().len() == 29, "{id}");
        assert_eq!(id.as_str().parse::<AgentSessionId>().unwrap(), id);
        assert!("as-nope".parse::<AgentSessionId>().is_err());
        assert!("01J0000000000000000000000".parse::<AgentSessionId>().is_err());
        assert!(from_value::<AgentSessionId>(&Value::from("x")).is_err());
    }

    #[test]
    fn events_are_flat_and_round_trip() {
        let all = [
            EventKind::Started { harness_session: Some("h1".into()) },
            EventKind::Prompt { text_len: 12, delivery: None },
            EventKind::Prompt { text_len: 12, delivery: Some(delivery::RETRY.into()) },
            EventKind::Tool { name: "Bash".into(), phase: ToolPhase::Post, ok: Some(true), ms: Some(5) },
            EventKind::Permission { id: "p1".into(), tool: "Bash".into(), detail: "rm".into() },
            EventKind::PermissionResolved { id: "p1".into(), decision: "allow".into(), by: ResolvedBy::Human },
            EventKind::Message { role: "assistant".into(), len: 40 },
            EventKind::State { state: AgentState::Blocked, detail: None },
            EventKind::HumanInput {},
            EventKind::Mode { mode: Mode::Human },
            EventKind::Tagged { set: [("a".into(), "b".into())].into(), removed: vec!["c".into()] },
            EventKind::Exited { code: Some(3) },
        ];
        for k in all {
            let e = ev(k.clone());
            let v = to_value(&e).unwrap();
            assert_eq!(get(&v, "kind").and_then(Value::as_str), Some(k.name()), "{v}");
            assert_eq!(get(&v, "source").and_then(Value::as_str), Some("osc"));
            assert_eq!(from_value::<AgentEvent>(&v).unwrap(), e, "{k:?}");
        }
        let v = to_value(&ev(EventKind::State { state: AgentState::Working, detail: None })).unwrap();
        assert_eq!(keys(&v), ["at", "kind", "seq", "session", "source", "state"]);
    }

    #[test]
    fn records_round_trip_and_omit_defaults() {
        let s = AgentSession { id: AgentSessionId::new(), harness: "generic".into(), tags: [("k".into(), "v".into())].into(), ..Default::default() };
        let v = to_value(&s).unwrap();
        assert!(get(&v, "yield").is_none() && get(&v, "exited").is_none() && get(&v, "harness_session").is_none(), "{v}");
        assert_eq!(get(&v, "mode").and_then(Value::as_str), Some("auto"));
        assert_eq!(from_value::<AgentSession>(&v).unwrap(), s);
        let y = AgentSession { yield_policy: Yield::Continue, ..s.clone() };
        assert_eq!(get(&to_value(&y).unwrap(), "yield").and_then(Value::as_str), Some("continue"));
        // a newer daemon's unknown fields are ignored
        let mut m = v.as_map().unwrap().clone();
        m.push((Value::from("future"), Value::from(1)));
        assert_eq!(from_value::<AgentSession>(&Value::Map(m)).unwrap(), s);
    }

    #[test]
    fn filter_is_and_with_star_tags() {
        let s = AgentSession {
            harness: "claude".into(),
            state: AgentState::Working,
            node: "a".into(),
            tags: [("team".into(), "x".into()), ("app1/k".into(), "1".into())].into(),
            controller: Some(Controller { app: "app1".into(), role: "r".into(), node: "a".into() }),
            ..Default::default()
        };
        let tags = |k: &str, v: &str| SessionFilter { tags: [(k.to_owned(), v.to_owned())].into(), ..Default::default() };
        assert!(SessionFilter::default().matches(&s));
        let all = SessionFilter { tags: [("team".into(), "*".into())].into(), harness: Some("claude".into()), state: Some(AgentState::Working), node: Some("a".into()), started_by: Some(StartedByKind::Detected), controller_app: Some("app1".into()) };
        assert!(all.matches(&s));
        assert!(!tags("team", "y").matches(&s));
        assert!(!tags("missing", "*").matches(&s));
        assert!(tags("app1/k", "1").matches(&s));
        assert!(!SessionFilter { harness: Some("codex".into()), ..Default::default() }.matches(&s));
        assert!(!SessionFilter { state: Some(AgentState::Idle), ..Default::default() }.matches(&s));
        assert!(!SessionFilter { controller_app: Some("app2".into()), ..Default::default() }.matches(&s));
        assert!(!SessionFilter { started_by: Some(StartedByKind::App), ..Default::default() }.matches(&s));
    }

    #[test]
    fn tag_keys_and_tools() {
        for k in ["a", "a.b-c_d/e", &"x".repeat(64)] {
            assert!(valid_tag_key(k), "{k}");
        }
        for k in ["", "A", "a b", &"x".repeat(65), "é"] {
            assert!(!valid_tag_key(k), "{k}");
        }
        let t = |name: &str, schema: Value| ToolDecl { name: name.into(), input_schema: schema, ..Default::default() }.validate();
        assert!(t("run_tests", Value::Map(vec![])).is_ok());
        assert!(t("Run", Value::Map(vec![])).is_err());
        assert!(t("x", Value::Array(vec![])).is_err());
    }
}
