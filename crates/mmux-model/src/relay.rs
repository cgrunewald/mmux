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
//! Events fold into the snapshot (feed + node/bridge state) so the tab stays live
//! between snapshots; the next snapshot replaces everything. Times print as
//! `14:02:11` in the app's zone ([`RelaySnapshot::utc_offset_min`], set by mmux-ffi).
//!
//! Two clocks: the store's `now_ms` is the app clock (ms since start, driven by
//! `Intent::Tick`); feed times are wall clock (unix ms). Each snapshot carries
//! [`RelaySnapshot::clock_offset_ms`] (wall − app, read by mmux-ffi at the same
//! instant), so `wall = now + offset` between snapshots, and the 5-minute status
//! window, event rows and the denial dedupe all run on wall time.
//!
//! ```text
//!  Relay · 3 nodes · 2 bridges
//!  ● forge  attached · 2 queued        ● atlas:5432 → forge:5432   up
//!                                        2 open · 18 total · ↑1.2 MB ↓4.0 MB   [kill]
//!  14:02:11  forge → atlas  deploy.done  12 ms      ok
//!  14:02:09  atlas → forge  port 5432    denied     denied  (allow hint)
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    command::{Command, RelayCmd},
    theme::Color,
    view::EmptyView,
};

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
    /// Not in `RelayState`: the app's UTC offset (minutes) for feed times; mmux-ffi
    /// sets it on every snapshot (serde default 0 = UTC).
    pub utc_offset_min: i32,
    /// Not in `RelayState`: wall clock − app clock (ms) when mmux-ffi took the
    /// snapshot (`unix_ms − Inner::now_ms()`). 0 (serde default) = the two clocks are
    /// treated as one (fixtures, tests).
    pub clock_offset_ms: i64,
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
    /// `attached · 2 queued` | `off`
    pub detail: String,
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
    /// Element id of the kill button (`insp.relay.kill:<id>`; empty when down) …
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

/// The feed ring length (mirrors `mmux_relay::FEED_LEN`).
pub const FEED_LEN: usize = 200;
/// `StatusView.relay` counts messages routed in this window.
pub const STATUS_WINDOW_MS: u64 = 5 * 60_000;
/// One denial toast per (from, to, what) per this window.
pub const DENY_TOAST_MS: u64 = 60_000;

/// What the app knows about its relay.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayModel {
    pub snapshot: RelaySnapshot,
    /// Denial toast dedupe: `from\0to\0what` → when it last toasted (ms).
    #[serde(skip)]
    denied_at: BTreeMap<String, u64>,
    /// The config error last toasted (cleared by `ConfigLoaded`).
    #[serde(skip)]
    config_error_shown: Option<String>,
}

/// A toast the store should show: `(text, level)`.
pub type RelayToast = (String, String);

fn s<'a>(e: &'a Value, k: &str) -> &'a str {
    e.get(k).and_then(Value::as_str).unwrap_or("")
}
fn n(e: &Value, k: &str) -> u64 {
    e.get(k).and_then(Value::as_u64).unwrap_or(0)
}
fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `topic:deploy.done` → `deploy.done`; `port:5432` → `port 5432`.
fn what_label(what: &str) -> String {
    match what.split_once(':') {
        Some(("topic", t)) => t.into(),
        Some(("port", p)) => format!("port {p}"),
        _ => what.into(),
    }
}

/// `14:02:11` from unix ms shifted by `utc_offset_min`.
pub fn clock(t_ms: u64, utc_offset_min: i32) -> String {
    let secs = (t_ms / 1000) as i64 + utc_offset_min as i64 * 60;
    let d = secs.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", d / 3600, d / 60 % 60, d % 60)
}

/// `512 B`, `1.2 KB`, `4.0 MB`, `1.1 GB` (decimal units, like Finder).
pub fn bytes(b: u64) -> String {
    const U: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if b < 1000 {
        return format!("{b} B");
    }
    let mut v = b as f64 / 1000.0;
    let mut i = 0;
    while v >= 999.95 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

impl RelayModel {
    /// Nothing known yet (skipped when the state is serialized).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `Intent::Relay`: the relay's full state replaces ours (it is authoritative;
    /// events applied since are already in its feed).
    pub fn apply_snapshot(&mut self, snapshot: RelaySnapshot) {
        self.snapshot = snapshot;
        self.trim_feed();
    }

    fn trim_feed(&mut self) {
        let f = &mut self.snapshot.feed;
        if f.len() > FEED_LEN {
            f.drain(..f.len() - FEED_LEN);
        }
    }

    /// `Intent::RelayEvent`: fold one `RelayEvent` into the snapshot (feed, node
    /// and bridge state) so the tab is live between snapshots, and return the
    /// toasts to show:
    /// - `Denied` → warn `forge → atlas deploy.done blocked · <allow_hint>`, one per
    ///   (from, to, what) per [`DENY_TOAST_MS`];
    /// - `ConfigError` → error `relay.toml: <message>`, once per distinct message;
    /// - `BridgeDown` with a reason → info `bridge pg down · <reason>`.
    ///
    /// `now_ms` is the app clock; rows and the dedupe use [`Self::wall_ms`].
    pub fn apply_event(&mut self, event: &Value, now_ms: u64) -> Vec<RelayToast> {
        let now_ms = self.wall_ms(now_ms);
        let mut toasts = Vec::new();
        let snap = &mut self.snapshot;
        match s(event, "type") {
            "denied" => {
                let (from, to, what) = (s(event, "from"), s(event, "to"), s(event, "what"));
                // a wall clock that jumped back expires the entry too (no stuck dedupe)
                self.denied_at.retain(|_, t| *t <= now_ms && now_ms - *t < DENY_TOAST_MS);
                let key = format!("{from}\0{to}\0{what}");
                if let std::collections::btree_map::Entry::Vacant(v) = self.denied_at.entry(key) {
                    v.insert(now_ms);
                    toasts.push((format!("{from} → {to} {} blocked · {}", what_label(what), s(event, "allow_hint")), "warn".into()));
                }
            }
            "config_error" => {
                let m = s(event, "message").to_string();
                snap.config_error = Some(m.clone());
                if self.config_error_shown.as_deref() != Some(m.as_str()) {
                    toasts.push((format!("relay.toml: {m}"), "error".into()));
                    self.config_error_shown = Some(m);
                }
            }
            "config_loaded" => {
                snap.config_error = None;
                self.config_error_shown = None;
            }
            "bridge_down" => {
                let (id, reason) = (s(event, "id"), s(event, "reason"));
                if let Some(b) = snap.bridges.iter_mut().find(|b| b.id == id) {
                    b.up = false;
                    b.active = 0;
                    b.error = (!reason.is_empty()).then(|| reason.to_string());
                }
                if !reason.is_empty() {
                    toasts.push((format!("bridge {id} down · {reason}"), "info".into()));
                }
            }
            "bridge_up" => {
                if let Some(b) = snap.bridges.iter_mut().find(|b| b.id == s(event, "id")) {
                    b.up = true;
                    b.error = None;
                }
            }
            "node_attached" | "node_detached" => {
                let (node, on) = (s(event, "node"), s(event, "type") == "node_attached");
                match snap.nodes.iter_mut().find(|x| x.name == node) {
                    Some(x) => {
                        x.attached = on;
                        if on {
                            x.queued = n(event, "queued") as u32;
                        }
                    }
                    None => snap.nodes.push(RelayNodeSnapshot { name: node.into(), attached: on, queued: n(event, "queued") as u32, local: false }),
                }
            }
            _ => {}
        }
        self.snapshot.feed.push(RelayFeedSnapshot { t_ms: now_ms, event: event.clone() });
        self.trim_feed();
        toasts
    }

    /// The Relay tab body; `color` maps a node name to its host color.
    pub fn view(&self, color: &dyn Fn(&str) -> Color, _now_ms: u64) -> RelayView {
        let snap = &self.snapshot;
        let mut header = format!("Relay · {}", plural(snap.nodes.len() as u64, "node", "nodes"));
        if !snap.bridges.is_empty() {
            header += &format!(" · {}", plural(snap.bridges.len() as u64, "bridge", "bridges"));
        }
        let nodes = snap
            .nodes
            .iter()
            .map(|x| {
                let mut detail = if x.attached { "attached".to_string() } else { "off".to_string() };
                if x.queued > 0 {
                    detail += &format!(" · {} queued", x.queued);
                }
                RelayNodeRow { name: x.name.clone(), color: color(&x.name), attached: x.attached, queued: x.queued, local: x.local, detail }
            })
            .collect();
        let bridges = snap
            .bridges
            .iter()
            .map(|b| {
                let node = b.from.rsplit_once(':').map(|(h, _)| h).unwrap_or(&b.from);
                RelayBridgeRow {
                    id: format!("insp.relay.bridge:{}", b.id),
                    bridge: b.id.clone(),
                    title: format!("{} → {}", b.from, b.to),
                    color: color(node),
                    up: b.up,
                    stats: format!("{} open · {} total · ↑{} ↓{}", b.active, b.total, bytes(b.bytes_up), bytes(b.bytes_down)),
                    error: b.error.clone().filter(|e| !e.is_empty()),
                    // nothing live to kill on a down bridge → no button
                    kill_id: if b.up { format!("insp.relay.kill:{}", b.id) } else { String::new() },
                    kill_command: Command::Relay(RelayCmd::KillBridge(b.id.clone())).to_string(),
                }
            })
            .collect();
        let feed = snap.feed.iter().rev().take(FEED_LEN).enumerate().map(|(i, f)| feed_row(i, f, snap.utc_offset_min, color)).collect();
        let empty = (snap.rules.is_empty() && snap.bridges.is_empty() && snap.config_error.is_none()).then(|| EmptyView {
            title: "No relay rules yet".into(),
            detail: "every message is denied until a rule allows it · mmux relay allow 'forge -> atlas topic:deploy.**'".into(),
            hints: vec![],
        });
        RelayView { header, nodes, bridges, feed, rules: snap.rules.clone(), config_error: snap.config_error.clone(), empty }
    }

    /// Wall clock (unix ms) at app-clock `now_ms`, from the last snapshot's offset.
    pub fn wall_ms(&self, now_ms: u64) -> u64 {
        (now_ms as i64).saturating_add(self.snapshot.clock_offset_ms).max(0) as u64
    }

    /// Messages routed (ok or failed) in the last [`STATUS_WINDOW_MS`] of wall time
    /// before app-clock `now_ms`.
    pub fn routed_since(&self, now_ms: u64) -> usize {
        let since = self.wall_ms(now_ms).saturating_sub(STATUS_WINDOW_MS);
        self.snapshot.feed.iter().filter(|f| f.t_ms >= since && s(&f.event, "type") == "routed").count()
    }

    /// `StatusView.relay`: `⇄ 2 bridges · 14 msgs` (msgs = routed in the last 5 min),
    /// `⇄ 3 rules` when configured but idle, `!` suffix on a config error; None when
    /// idle and unconfigured.
    pub fn status(&self, now_ms: u64) -> Option<String> {
        let snap = &self.snapshot;
        let msgs = self.routed_since(now_ms) as u64;
        let mut parts = Vec::new();
        if !snap.bridges.is_empty() {
            parts.push(plural(snap.bridges.len() as u64, "bridge", "bridges"));
        }
        if msgs > 0 {
            parts.push(plural(msgs, "msg", "msgs"));
        }
        if parts.is_empty() && !snap.rules.is_empty() {
            parts.push(plural(snap.rules.len() as u64, "rule", "rules"));
        }
        let err = snap.config_error.is_some();
        if parts.is_empty() && !err {
            return None;
        }
        if parts.is_empty() {
            parts.push("relay".into());
        }
        Some(format!("⇄ {}{}", parts.join(" · "), if err { " !" } else { "" }))
    }
}

/// One feed row (`i` = position newest first → element id `insp.relay.feed:<i>`).
fn feed_row(i: usize, f: &RelayFeedSnapshot, offset: i32, color: &dyn Fn(&str) -> Color) -> RelayFeedRow {
    let e = &f.event;
    let edge = |a: &str, b: &str| format!("{a} → {b}");
    let (who, edge, topic, detail, level, allow_hint): (String, String, String, String, &str, Option<String>) = match s(e, "type") {
        "routed" => {
            let ok = e.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let err = s(e, "error");
            let detail = if ok || err.is_empty() { format!("{} ms", n(e, "ms")) } else { err.into() };
            (s(e, "from").into(), edge(s(e, "from"), s(e, "to")), s(e, "topic").into(), detail, if ok { "ok" } else { "failed" }, None)
        }
        "denied" => (s(e, "from").into(), edge(s(e, "from"), s(e, "to")), what_label(s(e, "what")), "denied".into(), "denied", Some(s(e, "allow_hint").into()).filter(|h: &String| !h.is_empty())),
        "node_attached" => {
            let q = n(e, "queued");
            (s(e, "node").into(), s(e, "node").into(), "attached".into(), if q > 0 { format!("{q} queued") } else { String::new() }, "info", None)
        }
        "node_detached" => (s(e, "node").into(), s(e, "node").into(), "detached".into(), String::new(), "info", None),
        "bridge_up" => (String::new(), format!("bridge {}", s(e, "id")), "up".into(), String::new(), "info", None),
        "bridge_down" => (String::new(), format!("bridge {}", s(e, "id")), "down".into(), s(e, "reason").into(), "info", None),
        "pushed" => (s(e, "node").into(), s(e, "node").into(), format!("push {}", s(e, "name")), s(e, "sha256").chars().take(8).collect(), "ok", None),
        "push_failed" => (s(e, "node").into(), s(e, "node").into(), format!("push {}", s(e, "name")), s(e, "error").into(), "failed", None),
        "config_loaded" => {
            let detail = format!("{} · {}", plural(n(e, "rules"), "rule", "rules"), plural(n(e, "bridges"), "bridge", "bridges"));
            (String::new(), "relay.toml".into(), "loaded".into(), detail, "info", None)
        }
        "config_error" => (String::new(), "relay.toml".into(), "error".into(), s(e, "message").into(), "failed", None),
        other => (String::new(), String::new(), other.into(), String::new(), "info", None),
    };
    RelayFeedRow { id: format!("insp.relay.feed:{i}"), time: clock(f.t_ms, offset), edge, color: color(&who), topic, detail, level: level.into(), allow_hint }
}
