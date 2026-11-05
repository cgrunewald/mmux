//! herdr compatibility (h10): pane labels and agent status.
//!
//! - Labels: a small string map per pane, set by `hc label` / scripts, kept by
//!   the daemon across handoff and restore. Limits: [`MAX_LABELS`] per pane,
//!   key `[a-z0-9_.-]{1,64}` ([`valid_key`]), value ≤ [`MAX_VALUE`] bytes.
//! - Agent status: the last OSC `7501;state=<s>:app=<name>` the pane printed.
//! - Address: `t<n>`, a small per-daemon number for the pane (stable for the
//!   pane's life, across handoff and restore). The pane sees it as
//!   `$HC_TERMINAL_ID`; remote clients prefix it with the machine name.
//!
//! The methods and topics here are typed but decode as `Call::Unknown` /
//! `EventData::Unknown` (like [`crate::methods::raw`]), so older peers keep
//! working: use [`m`] with `Request::typed` / `TestClient::ok`, [`decode`] on the
//! server, and [`t`] with `Event::decode`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{ids::PaneId, methods::Empty};

/// Labels per pane.
pub const MAX_LABELS: usize = 64;
/// Key length in bytes.
pub const MAX_KEY: usize = 64;
/// Value length in bytes.
pub const MAX_VALUE: usize = 1024;

/// `[a-z0-9_.-]{1,64}`.
pub fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_KEY && k.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

/// OSC 7501 `state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Working,
    Blocked,
    #[default]
    Idle,
    Done,
}

impl AgentState {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "idle" => Self::Idle,
            "done" => Self::Done,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
            Self::Done => "done",
        }
    }
}

/// What the pane's program last reported over OSC 7501.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentStatus {
    pub state: AgentState,
    /// `app=` (e.g. `claude`, `codex`); `None` if the sequence had none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Daemon clock (ms since the epoch) when it was reported.
    pub at: u64,
}

/// Selects a pane by id, or by its address (`t7`) when `pane` is the nil id.
/// `address` wins when both are given.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSel {
    pub pane: PaneId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

/// `pane.label.set{pane | address, set: {k: v | null}}`. `null` or `""`
/// removes the key. All-or-nothing: any bad key/value, or more than
/// [`MAX_LABELS`] labels afterwards → `invalid_params` and nothing changes.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneLabelSetParams {
    pub pane: PaneId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub set: BTreeMap<String, Option<String>>,
}

/// One pane's labels, agent status and address: the result of
/// `pane.label.get` / `pane.label.set`, an entry of `pane.label.list`, and
/// the payload of the `pane.labels` and `pane.agent_status` events.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneLabels {
    pub pane: PaneId,
    /// `t<n>`.
    pub address: String,
    pub labels: BTreeMap<String, String>,
    pub agent_status: Option<AgentStatus>,
    /// The pane's root process (its shell), when the daemon knows it. `hc` reads it for
    /// pid/foreground on macOS, which hides other processes' environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// `pane.label.list{}`: every live pane on this daemon, by address order.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneLabelListResult {
    pub panes: Vec<PaneLabels>,
}

/// Method markers (they decode as `Call::Unknown`; see [`decode`]).
pub mod m {
    use super::*;
    use crate::methods::Method;

    #[derive(Debug, Clone, Copy)]
    pub struct PaneLabelSet;
    impl Method for PaneLabelSet {
        const NAME: &'static str = "pane.label.set";
        type Params = PaneLabelSetParams;
        type Result = PaneLabels;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct PaneLabelGet;
    impl Method for PaneLabelGet {
        const NAME: &'static str = "pane.label.get";
        type Params = PaneSel;
        type Result = PaneLabels;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct PaneLabelList;
    impl Method for PaneLabelList {
        const NAME: &'static str = "pane.label.list";
        type Params = Empty;
        type Result = PaneLabelListResult;
    }
}

/// Every method name in this module.
pub const METHODS: &[&str] = &["pane.label.set", "pane.label.get", "pane.label.list"];

/// Topic markers (they decode as `EventData::Unknown`; use `Event::decode::<t::X>`).
pub mod t {
    use super::*;
    use crate::events::Topic;

    /// Labels changed (set, cleared).
    #[derive(Debug, Clone, Copy)]
    pub struct PaneLabelsChanged;
    impl Topic for PaneLabelsChanged {
        const NAME: &'static str = "pane.labels";
        type Data = PaneLabels;
    }

    /// The pane printed an OSC 7501 agent status.
    #[derive(Debug, Clone, Copy)]
    pub struct PaneAgentStatus;
    impl Topic for PaneAgentStatus {
        const NAME: &'static str = "pane.agent_status";
        type Data = PaneLabels;
    }
}

/// Every topic name in this module.
pub const TOPICS: &[&str] = &["pane.labels", "pane.agent_status"];

/// A decoded label request.
#[derive(Debug, Clone, PartialEq)]
pub enum LabelCall {
    Set(PaneLabelSetParams),
    Get(PaneSel),
    List,
}

/// `None` = not a label method; `Some(Err)` = label method with bad params.
pub fn decode(call: &crate::methods::Call) -> Option<Result<LabelCall, crate::error::ProtoError>> {
    use crate::methods::raw;
    if let Some(r) = raw::decode::<m::PaneLabelSet>(call) {
        return Some(r.map(LabelCall::Set));
    }
    if let Some(r) = raw::decode::<m::PaneLabelGet>(call) {
        return Some(r.map(LabelCall::Get));
    }
    raw::decode::<m::PaneLabelList>(call).map(|r| r.map(|_| LabelCall::List))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{envelope::Request, methods::Call, value::to_value};

    #[test]
    fn keys() {
        assert!(valid_key("agent.state") && valid_key("a-b_c.9") && valid_key(&"k".repeat(64)));
        assert!(!valid_key("") && !valid_key("Agent") && !valid_key("a b") && !valid_key(&"k".repeat(65)) && !valid_key("é"));
    }

    #[test]
    fn round_trip_as_unknown() {
        let mut set = BTreeMap::new();
        set.insert("agent.model".to_owned(), Some("opus".to_owned()));
        set.insert("gone".to_owned(), None);
        let p = PaneLabelSetParams { pane: PaneId::from_u128(7), address: None, set };
        let req = Request::typed::<m::PaneLabelSet>(1, &p).unwrap();
        let call = req.call().unwrap();
        assert!(matches!(call, Call::Unknown { .. }));
        assert_eq!(decode(&call).unwrap().unwrap(), LabelCall::Set(p));
        let by_addr = Call::Unknown { method: "pane.label.get".into(), params: to_value(&PaneSel { pane: PaneId::default(), address: Some("t3".into()) }).unwrap() };
        assert_eq!(decode(&by_addr).unwrap().unwrap(), LabelCall::Get(PaneSel { pane: PaneId::default(), address: Some("t3".into()) }));
        let other = Call::Unknown { method: "pane.labelz".into(), params: to_value(&Empty {}).unwrap() };
        assert!(decode(&other).is_none());
    }

    #[test]
    fn states() {
        for s in ["working", "blocked", "idle", "done"] {
            assert_eq!(AgentState::parse(s).unwrap().as_str(), s);
        }
        assert_eq!(AgentState::parse("busy"), None);
    }
}
