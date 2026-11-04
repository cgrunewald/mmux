//! The Relay inspector tab, status item and toasts (docs/relay.html "UI").
//!
//! ```text
//!  mmux-ffi ── Intent::Relay{snapshot} ──► RelayModel::apply_snapshot
//!           ── Intent::RelayEvent{event} ─► RelayModel::apply_event ─► toasts
//!  store ─► InspectorContentView::Relay(RelayModel::view(..))   (tab kind "relay", uri "relay:")
//!        ─► StatusView.relay = RelayModel::status(..)           (`⇄ 2 bridges · 14 msgs`)
//! ```
//!
//! [`RelaySnapshot`] mirrors `mmux_relay::RelayState` (mmux-model cannot depend
//! on mmux-relay): field names are identical so `serde_json` converts; feed
//! events stay raw JSON (`mmux_relay::RelayEvent`, tagged by `type`).
//!
//! stub: bead 14 (14-app-model) owns the view logic; the types and hooks below
//! are the seam the store, mmux-ffi and Swift use.

use serde::{Deserialize, Serialize};

use crate::{theme::Color, view::EmptyView};

/// The relay inspector tab's resource kind and uri.
pub const RELAY_KIND: &str = "relay";
pub const RELAY_URI: &str = "relay:";

// ------------------------------------------------------------- snapshot

/// Mirror of `mmux_relay::RelayState`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelaySnapshot {
    pub nodes: Vec<RelayNodeSnapshot>,
    pub bridges: Vec<RelayBridgeSnapshot>,
    /// Oldest first.
    pub feed: Vec<RelayFeedSnapshot>,
    pub rules: Vec<String>,
    pub config_error: Option<String>,
}

/// Mirror of `mmux_relay::NodeState`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayNodeSnapshot {
    pub name: String,
    pub attached: bool,
    pub queued: u32,
    pub local: bool,
}

/// Mirror of `mmux_relay::BridgeState`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayBridgeSnapshot {
    pub id: String,
    pub from: String,
    pub to: String,
    pub up: bool,
    pub active: u32,
    pub total: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub error: Option<String>,
}

/// Mirror of `mmux_relay::FeedEntry`; `event` is a `RelayEvent` as JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayFeedSnapshot {
    pub t_ms: u64,
    pub event: serde_json::Value,
}

// ----------------------------------------------------------------- view

/// `InspectorContentView::Relay` body.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayView {
    /// `Relay · 3 nodes · 2 bridges`
    pub header: String,
    pub nodes: Vec<RelayNodeRow>,
    pub bridges: Vec<RelayBridgeRow>,
    /// Newest first.
    pub feed: Vec<RelayFeedRow>,
    pub rules: Vec<String>,
    pub config_error: Option<String>,
    /// Nothing configured yet.
    pub empty: Option<EmptyView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayNodeRow {
    pub name: String,
    /// Host color.
    pub color: Color,
    pub attached: bool,
    pub queued: u32,
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayBridgeRow {
    /// Element id `insp.relay.bridge:<id>`.
    pub id: String,
    pub bridge: String,
    /// `atlas:5432 → forge:5432`
    pub title: String,
    /// From-node host color.
    pub color: Color,
    pub up: bool,
    /// `2 open · 18 total · ↑1.2 MB ↓4.0 MB`
    pub stats: String,
    pub error: Option<String>,
    /// Element id of the kill button (`insp.relay.kill:<id>`) …
    pub kill_id: String,
    /// … and the command it runs (`relay kill-bridge <id>`).
    pub kill_command: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayFeedRow {
    /// Element id `insp.relay.feed:<n>`.
    pub id: String,
    /// `14:02:11`
    pub time: String,
    /// `forge → atlas`
    pub edge: String,
    /// From-node host color.
    pub color: Color,
    pub topic: String,
    /// `12 ms` or the error.
    pub detail: String,
    /// `ok` | `denied` | `failed` | `info`
    pub level: String,
    /// Denials: the exact allow command.
    pub allow_hint: Option<String>,
}

// ---------------------------------------------------------------- model

/// What the app knows about its relay.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayModel {
    pub snapshot: RelaySnapshot,
}

/// A toast the store should show: `(text, level)`.
pub type RelayToast = (String, String);

impl RelayModel {
    /// Nothing known yet (skipped when the state is serialized).
    pub fn is_empty(&self) -> bool { *self == Self::default() }

    /// `Intent::Relay`.
    pub fn apply_snapshot(&mut self, snapshot: RelaySnapshot) {
        self.snapshot = snapshot; // stub: bead 14
    }

    /// `Intent::RelayEvent`: returns the toasts to show (deduped by the model).
    pub fn apply_event(&mut self, _event: &serde_json::Value, _now_ms: u64) -> Vec<RelayToast> {
        Vec::new() // stub: bead 14
    }

    /// The Relay tab body; `color` maps a node name to its host color.
    pub fn view(&self, _color: &dyn Fn(&str) -> Color, _now_ms: u64) -> RelayView {
        RelayView { header: "Relay".into(), ..Default::default() } // stub: bead 14
    }

    /// `StatusView.relay`; None when idle and unconfigured.
    pub fn status(&self, _now_ms: u64) -> Option<String> {
        None // stub: bead 14
    }
}
