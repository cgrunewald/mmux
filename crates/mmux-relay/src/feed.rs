//! What the relay reports (docs/relay.html "UI"): [`RelayEvent`]s on a
//! broadcast channel, and a [`RelayState`] snapshot whose `feed` is the last
//! [`FEED_LEN`] events ([`Feed`]).
//!
//! mmux-model mirrors these types as `RelaySnapshot` (field names identical so
//! `serde_json` converts); renaming a field here breaks the app.

use std::collections::VecDeque;

use mmux_proto::relay::BusKind;
use serde::{Deserialize, Serialize};

/// Feed ring length.
pub const FEED_LEN: usize = 200;

/// One thing the relay did or refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayEvent {
    /// One delivery attempt (`ms` = relay-measured latency). `resolved` = the
    /// node a `role:<app>/<role>` target resolved to (`None` for plain targets).
    Routed {
        id: String,
        topic: String,
        kind: BusKind,
        from: String,
        to: String,
        ok: bool,
        ms: u32,
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        /// The gateway node it was handed to with `bus.forward` (f23), `None` = delivered directly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>, // f23
    },
    /// The policy (or the signature check) refused an edge. `what` =
    /// `topic:deploy.done` | `port:5432`; `allow_hint` = `mmux relay allow
    /// 'atlas -> forge topic:deploy.done'` or a `[talk]` line; `reason` = the
    /// CONTRACTS §13 reason (`denied`, `app_scope`, `unsigned`, …).
    Denied {
        id: String,
        from: String,
        to: String,
        what: String,
        allow_hint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    NodeAttached { node: String, queued: u32 },
    NodeDetached { node: String },
    BridgeUp { id: String },
    BridgeDown { id: String, reason: String },
    Pushed { node: String, name: String, sha256: String },
    PushFailed { node: String, name: String, error: String },
    ConfigLoaded { rules: usize, bridges: usize },
    ConfigError { message: String },
}

/// `Relay::state()`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayState {
    pub nodes: Vec<NodeState>,
    pub bridges: Vec<BridgeState>,
    /// Oldest first, at most [`FEED_LEN`].
    pub feed: Vec<FeedEntry>,
    /// Rule texts as written in `relay.toml`.
    pub rules: Vec<String>,
    pub config_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeState {
    pub name: String,
    pub attached: bool,
    /// Durable messages the node reported queued at attach.
    pub queued: u32,
    /// The Mac's own daemon.
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeState {
    pub id: String,
    /// `atlas:5432`
    pub from: String,
    /// `forge:5432`
    pub to: String,
    pub up: bool,
    /// Open connections.
    pub active: u32,
    /// Connections since the bridge came up.
    pub total: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedEntry {
    pub t_ms: u64,
    pub event: RelayEvent,
}

/// Ring of the last [`FEED_LEN`] events.
#[derive(Debug, Clone, Default)]
pub struct Feed {
    entries: VecDeque<FeedEntry>,
}

impl Feed {
    pub fn new() -> Self { Self::default() }

    /// Append; the oldest entry falls off past [`FEED_LEN`].
    pub fn push(&mut self, t_ms: u64, event: RelayEvent) {
        if self.entries.len() == FEED_LEN {
            self.entries.pop_front();
        }
        self.entries.push_back(FeedEntry { t_ms, event });
    }

    /// Oldest first.
    pub fn entries(&self) -> Vec<FeedEntry> { self.entries.iter().cloned().collect() }

    pub fn len(&self) -> usize { self.entries.len() }

    pub fn is_empty(&self) -> bool { self.entries.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_the_newest_feed_len() {
        let mut f = Feed::new();
        for i in 0..(FEED_LEN as u64 + 5) {
            f.push(i, RelayEvent::NodeDetached { node: format!("n{i}") });
        }
        let e = f.entries();
        assert_eq!(e.len(), FEED_LEN);
        assert_eq!(e[0].t_ms, 5);
        assert_eq!(e.last().unwrap().t_ms, FEED_LEN as u64 + 4);
    }

    #[test]
    fn events_are_tagged_snake_case() {
        let v = serde_json::to_value(RelayEvent::Routed {
            id: "1".into(),
            topic: "deploy.done".into(),
            kind: BusKind::Signal,
            from: "atlas".into(),
            to: "forge".into(),
            ok: true,
            ms: 3,
            error: None,
            resolved: None,
            via: None, // f23
        })
        .unwrap();
        assert_eq!(v["type"], "routed");
        assert_eq!(v["kind"], "signal");
        let back: RelayEvent = serde_json::from_value(v).unwrap();
        assert!(matches!(back, RelayEvent::Routed { ms: 3, .. }));
        let v = serde_json::to_value(RelayEvent::ConfigError { message: "x".into() }).unwrap();
        assert_eq!(v["type"], "config_error");
    }

    #[test]
    fn new_fields_default_when_absent_and_are_omitted_when_none() {
        // an older feed (no `reason` / `resolved`) still decodes
        let old = serde_json::json!({"type": "denied", "id": "1", "from": "a", "to": "b", "what": "topic:x", "allow_hint": "h"});
        let RelayEvent::Denied { reason, .. } = serde_json::from_value(old).unwrap() else { panic!() };
        assert_eq!(reason, None);
        let ev = RelayEvent::Denied { id: "1".into(), from: "a".into(), to: "b".into(), what: "topic:x".into(), allow_hint: "h".into(), reason: Some("app_scope".into()) };
        assert_eq!(serde_json::to_value(&ev).unwrap()["reason"], "app_scope");
        let v = serde_json::to_value(RelayEvent::Routed { id: "1".into(), topic: "t".into(), kind: BusKind::Request, from: "a".into(), to: "b".into(), ok: true, ms: 0, error: None, resolved: None, via: None }).unwrap(); // f23
        assert!(v.get("resolved").is_none(), "{v}");
    }
}
