//! Plugin protocol (design §10): method names, params/results, permissions.
//!
//! Host → plugin: `initialize`, `event` (notification), `command`, `view.render`,
//! `bus.request`, `shutdown`.
//! Plugin → host: any daemon method its grants allow (same names as §6, incl.
//! `bus.publish` with the `bus.publish` permission), plus the host-local
//! `view.update`, `notify`, `pane.decorate`, `subscribe`, `fs.read`.
//!
//! Bus (docs/relay.html "Plugin bus"):
//!
//! ```text
//!  bus signal  ─► event{topic:"bus.message", data: BusMsg}   (manifest `activation = ["signal:<pattern>"]`)
//!  bus request ─► request bus.request{msg: BusMsg} → reply   (manifest `[bus] serve = ["<pattern>"]`)
//!  plugin      ─► request bus.publish{topic, kind, to, data, durable, ttl_ms, timeout_ms, hops} → PublishResult
//! ```

use std::fmt;
use std::str::FromStr;

pub use mmux_proto::model::{NotifyLevel, ViewKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Protocol version sent in `initialize.api_version`.
pub const API_VERSION: u32 = 1;

pub mod method {
    // host -> plugin
    pub const INITIALIZE: &str = "initialize";
    pub const EVENT: &str = "event";
    pub const COMMAND: &str = "command";
    pub const VIEW_RENDER: &str = "view.render";
    pub const SHUTDOWN: &str = "shutdown";
    /// A bus request for a pattern in the manifest's `[bus] serve`; the result is the reply.
    pub const BUS_REQUEST: &str = "bus.request";
    // plugin -> host (host-local)
    pub const VIEW_UPDATE: &str = "view.update";
    pub const NOTIFY: &str = "notify";
    pub const PANE_DECORATE: &str = "pane.decorate";
    pub const SUBSCRIBE: &str = "subscribe";
    pub const FS_READ: &str = "fs.read";
    // plugin -> daemon (needs `bus.publish`)
    pub const BUS_PUBLISH: &str = "bus.publish";
}

/// `event` topic carrying a bus signal (data = [`BusMsg`]).
pub const BUS_MESSAGE_TOPIC: &str = "bus.message";

/// A grantable permission (`plugin.toml` `permissions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Permission {
    #[serde(rename = "git.read")]
    GitRead,
    #[serde(rename = "git.write")]
    GitWrite,
    #[serde(rename = "pane.read")]
    PaneRead,
    #[serde(rename = "pane.write")]
    PaneWrite,
    #[serde(rename = "pane.spawn")]
    PaneSpawn,
    /// Read files, limited to worktree roots.
    #[serde(rename = "fs.read")]
    FsRead,
    /// Advisory in v1 (no sandbox): shown to the user, not enforced.
    #[serde(rename = "net")]
    Net,
    /// Publish signals and requests on the bus (`bus.publish`).
    #[serde(rename = "bus.publish")]
    BusPublish,
}

impl Permission {
    pub const ALL: [Permission; 8] = [
        Permission::GitRead,
        Permission::GitWrite,
        Permission::PaneRead,
        Permission::PaneWrite,
        Permission::PaneSpawn,
        Permission::FsRead,
        Permission::Net,
        Permission::BusPublish,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::GitRead => "git.read",
            Permission::GitWrite => "git.write",
            Permission::PaneRead => "pane.read",
            Permission::PaneWrite => "pane.write",
            Permission::PaneSpawn => "pane.spawn",
            Permission::FsRead => "fs.read",
            Permission::Net => "net",
            Permission::BusPublish => "bus.publish",
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for Permission {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Permission::ALL.into_iter().find(|p| p.as_str() == s).ok_or_else(|| format!("unknown permission `{s}`"))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HostInfo {
    pub name: String,
    pub version: String,
}

/// `initialize` params.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InitializeParams {
    pub host: HostInfo,
    pub api_version: u32,
    /// The plugin's own name (from its manifest).
    pub plugin: String,
    /// Permissions the user granted (subset of the manifest's).
    pub permissions: Vec<Permission>,
}

/// `initialize` result.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InitializeResult {
    /// Event topic patterns (`git.changed`, `pane.*`, `*`) to receive. Empty = the
    /// topics implied by the manifest's `event:` / `worktree:` activation entries.
    pub subscriptions: Vec<String>,
}

/// UI/daemon context passed with `command` and `view.render`.
/// Every field is optional; unknown keys are kept in `extra`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Context {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `event` notification params.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventParams {
    pub topic: String,
    pub data: Value,
}

/// `command` params.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandParams {
    pub id: String,
    pub args: Value,
    pub context: Context,
}

/// `view.render` params. Result: a [`crate::view::View`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewRenderParams {
    pub id: String,
    pub context: Context,
}

/// `view.update{id}`: the view's content changed; the app re-renders it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewUpdateParams {
    pub id: String,
}

/// `notify{level, text}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyParams {
    pub level: NotifyLevel,
    pub text: String,
}

/// `pane.decorate{pane, badge}`; `badge: null` clears it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneDecorateParams {
    pub pane: String,
    pub badge: Option<String>,
}

/// `subscribe{topics}`: replace the plugin's event subscriptions.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeParams {
    pub topics: Vec<String>,
}

/// `fs.read{path}` (needs `fs.read`; path must be inside a worktree root).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FsReadParams {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FsReadResult {
    pub content: String,
    pub size: u64,
    /// True if the file was larger than the read cap (1 MiB) and was cut.
    pub truncated: bool,
}

pub use mmux_proto::relay::BusKind;

/// A bus message as a plugin sees it: `mmux_proto::relay::BusMsg` with `data`
/// as JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusMsg {
    pub id: String,
    pub topic: String,
    pub kind: BusKind,
    /// The node it came from (set by the relay).
    pub from: String,
    pub to: Option<String>,
    pub data: Value,
    pub durable: bool,
    pub ttl_ms: u64,
    pub sent_ms: u64,
    pub hops: u8,
}

/// `bus.request{msg}` params.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusRequestParams {
    pub msg: BusMsg,
}

/// Options for `bus.publish` (everything but topic and data).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PublishOpts {
    /// `Request` waits for one reply (needs `to`).
    pub kind: BusKind,
    /// Target node; `None` = broadcast (signals only).
    pub to: Option<String>,
    /// Signals only: keep in the daemon's queue until the relay acks it.
    pub durable: bool,
    /// 0 = default.
    pub ttl_ms: u64,
    /// Requests: 0 = default (30 s).
    pub timeout_ms: u64,
    /// Causality hop count (see `mmux_proto::relay::BusPublishParams::hops`).
    /// [`crate::Ctx::publish`] fills it from the message being handled.
    pub hops: u8,
}

/// `bus.publish` params (the daemon's `BusPublishParams` in JSON).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PublishParams {
    pub topic: String,
    pub data: Value,
    #[serde(flatten)]
    pub opts: PublishOpts,
}

/// `bus.publish` result.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PublishResult {
    pub id: String,
    /// Queued durably because no relay was attached.
    pub queued: bool,
    /// Requests: the reply.
    pub reply: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_strings() {
        for p in Permission::ALL {
            assert_eq!(p.as_str().parse::<Permission>().unwrap(), p);
            assert_eq!(serde_json::to_value(p).unwrap(), json!(p.as_str()));
        }
        assert!("git.admin".parse::<Permission>().is_err());
        assert_eq!("bus.publish".parse::<Permission>().unwrap(), Permission::BusPublish);
    }

    #[test]
    fn publish_params_are_the_daemon_shape() {
        let p = PublishParams {
            topic: "db.migrate".into(),
            data: json!({"v": 3}),
            opts: PublishOpts { kind: BusKind::Request, to: Some("forge".into()), timeout_ms: 500, ..Default::default() },
        };
        let j = serde_json::to_value(&p).unwrap();
        assert_eq!(
            j,
            json!({"topic": "db.migrate", "data": {"v": 3}, "kind": "request", "to": "forge", "durable": false, "ttl_ms": 0, "timeout_ms": 500, "hops": 0})
        );
        let m: BusMsg = serde_json::from_value(json!({"id": "1", "topic": "a.b", "kind": "signal", "data": [1]})).unwrap();
        assert_eq!((m.kind, m.data), (BusKind::Signal, json!([1])));
    }

    #[test]
    fn context_keeps_extra() {
        let c: Context = serde_json::from_value(json!({"worktree": "W", "custom": 5})).unwrap();
        assert_eq!(c.worktree.as_deref(), Some("W"));
        assert_eq!(c.extra["custom"], json!(5));
        assert_eq!(serde_json::to_value(&c).unwrap(), json!({"worktree": "W", "custom": 5}));
    }
}
