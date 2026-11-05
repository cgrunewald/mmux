//! herdr compatibility (h10): pane labels, OSC 7501 agent status, pane
//! addresses (`t<n>`, exported to the pane as `$HC_TERMINAL_ID`).
//!
//! ```text
//! pane.label.set/get/list ─▶ Daemon::label_call ─▶ Labels (per pane: n, labels, agent_status)
//! OSC 7501 in the pane ─▶ osc::Mark::AgentStatus ─▶ PaneNote::AgentStatus ─▶ on_agent_status
//!   every change ─▶ journal ext `label/<pane>` (not for private panes) + event
//!   (`pane.labels` / `pane.agent_status`, payload = labels::PaneLabels)
//! start ─▶ load_labels(journal state): entries of panes the journal no longer
//!   has are dropped; a cold restore clears agent status (the program is new),
//!   a handoff keeps it (same processes).
//! ```
//!
//! Addresses are allocated on first use (pane spawn) and never reused while
//! the daemon's journal remembers the pane.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use mmux_proto::{
    error::{ErrorCode, RpcError},
    ids::PaneId,
    labels::{self, AgentState, AgentStatus, LabelCall, PaneLabelListResult, PaneLabelSetParams, PaneLabels, PaneSel},
    methods::Call,
    value::Value,
    Event,
};
use serde::{Deserialize, Serialize};

use crate::{
    daemon::{ok, rpc},
    journal::State,
    Daemon,
};

/// Journal ext key prefix: `label/<pane id>`.
pub const EXT_PREFIX: &str = "label/";

/// One pane's record (also the journaled value).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Address number: the pane is `t<n>`.
    pub n: u32,
    pub labels: BTreeMap<String, String>,
    pub agent_status: Option<AgentStatus>,
}

#[derive(Debug, Default)]
struct Inner {
    panes: HashMap<PaneId, Entry>,
    next: u32,
}

/// The daemon's label store.
#[derive(Debug, Default)]
pub struct Labels {
    inner: Mutex<Inner>,
}

impl Labels {
    fn view(id: PaneId, e: &Entry) -> PaneLabels {
        PaneLabels { pane: id, address: format!("t{}", e.n), labels: e.labels.clone(), agent_status: e.agent_status.clone(), pid: None }
    }
}

/// `t7` → 7.
pub fn parse_address(a: &str) -> Option<u32> {
    let n = a.strip_prefix('t')?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

/// Apply `set` to `labels`, all or nothing.
pub fn apply_set(labels: &BTreeMap<String, String>, set: &BTreeMap<String, Option<String>>) -> Result<BTreeMap<String, String>, RpcError> {
    let mut out = labels.clone();
    for (k, v) in set {
        if !labels::valid_key(k) {
            return Err(rpc(ErrorCode::InvalidParams, format!("label key {k:?}: want [a-z0-9_.-]{{1,{}}}", labels::MAX_KEY)));
        }
        match v.as_deref() {
            None | Some("") => {
                out.remove(k);
            }
            Some(v) if v.len() > labels::MAX_VALUE => {
                return Err(rpc(ErrorCode::InvalidParams, format!("label {k}: value is {} bytes, max {}", v.len(), labels::MAX_VALUE)));
            }
            Some(v) => {
                out.insert(k.clone(), v.to_owned());
            }
        }
    }
    if out.len() > labels::MAX_LABELS {
        return Err(rpc(ErrorCode::InvalidParams, format!("{} labels, max {} per pane", out.len(), labels::MAX_LABELS)));
    }
    Ok(out)
}

impl Daemon {
    /// Load label records from the recovered journal (before restore/adopt).
    pub(crate) fn load_labels(&self, state: &State, handoff: bool) {
        let mut stale = Vec::new();
        {
            let mut g = self.labels.inner.lock().unwrap();
            for (k, v) in &state.ext {
                let Some(id) = k.strip_prefix(EXT_PREFIX) else { continue };
                let parsed = id.parse::<PaneId>().ok().zip(serde_json::from_value::<Entry>(v.clone()).ok());
                match parsed {
                    Some((id, mut e)) if state.panes.contains_key(&id) && e.n > 0 => {
                        if !handoff {
                            e.agent_status = None;
                        }
                        g.next = g.next.max(e.n);
                        g.panes.insert(id, e);
                    }
                    _ => stale.push(k.clone()),
                }
            }
        }
        for k in stale {
            self.journal_ext(k, None);
        }
    }

    fn private_pane(&self, id: PaneId) -> bool { self.pane(id).is_some_and(|h| h.info.lock().unwrap().pane.private) }

    fn journal_label(&self, id: PaneId, e: &Entry, private: bool) {
        if !private {
            self.journal_ext(format!("{EXT_PREFIX}{id}"), serde_json::to_value(e).ok());
        }
    }

    /// `t<n>` for `id`, allocating (and journaling, unless `private`) on first use.
    pub fn pane_address(&self, id: PaneId, private: bool) -> String {
        let (e, new) = {
            let mut g = self.labels.inner.lock().unwrap();
            if let Some(e) = g.panes.get(&id) {
                (e.clone(), false)
            } else {
                g.next += 1;
                let e = Entry { n: g.next, ..Default::default() };
                g.panes.insert(id, e.clone());
                (e, true)
            }
        };
        if new {
            self.journal_label(id, &e, private);
        }
        format!("t{}", e.n)
    }

    /// The pane is gone for good.
    pub(crate) fn forget_labels(&self, id: PaneId) {
        if self.labels.inner.lock().unwrap().panes.remove(&id).is_some() {
            self.journal_ext(format!("{EXT_PREFIX}{id}"), None);
        }
    }

    /// Labels of a live pane.
    pub fn pane_labels(&self, id: PaneId) -> Option<PaneLabels> {
        self.pane(id)?;
        let private = self.private_pane(id);
        self.pane_address(id, private);
        let v = self.labels.inner.lock().unwrap().panes.get(&id).map(|e| Labels::view(id, e));
        v.map(|v| self.with_pid(v))
    }

    /// `v` with its pane's root pid (taken after the label lock is released).
    fn with_pid(&self, mut v: PaneLabels) -> PaneLabels {
        v.pid = self.pane(v.pane).and_then(|h| h.info.lock().unwrap().pane.pid);
        v
    }

    /// OSC 7501 from the pane's output.
    pub(crate) fn on_agent_status(&self, id: PaneId, state: AgentState, app: Option<String>) {
        if self.pane(id).is_none() {
            return;
        }
        self.agents_on_osc(id, state, app.clone());
        let private = self.private_pane(id);
        self.pane_address(id, private);
        let (e, view) = {
            let mut g = self.labels.inner.lock().unwrap();
            let Some(e) = g.panes.get_mut(&id) else { return };
            if e.agent_status.as_ref().is_some_and(|s| s.state == state && s.app == app) {
                return;
            }
            e.agent_status = Some(AgentStatus { state, app, at: crate::now_ms() });
            (e.clone(), Labels::view(id, e))
        };
        let view = self.with_pid(view);
        self.journal_label(id, &e, private);
        if let Ok(ev) = Event::typed::<labels::t::PaneAgentStatus>(&view) {
            let _ = self.events.send(ev);
        }
    }

    fn resolve_pane(&self, pane: PaneId, address: Option<&str>) -> Result<PaneId, RpcError> {
        let id = match address {
            Some(a) => match a.parse::<PaneId>() {
                Ok(id) => id,
                Err(_) => {
                    let n = parse_address(a).ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("bad pane address {a:?} (want t<n>)")))?;
                    let g = self.labels.inner.lock().unwrap();
                    g.panes.iter().find(|(_, e)| e.n == n).map(|(id, _)| *id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {a}")))?
                }
            },
            None => pane,
        };
        self.pane(id).map(|_| id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {id}")))
    }

    fn label_set(&self, p: PaneLabelSetParams) -> Result<PaneLabels, RpcError> {
        let id = self.resolve_pane(p.pane, p.address.as_deref())?;
        let private = self.private_pane(id);
        self.pane_address(id, private);
        let (e, view, changed) = {
            let mut g = self.labels.inner.lock().unwrap();
            let e = g.panes.get_mut(&id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {id}")))?;
            let next = apply_set(&e.labels, &p.set)?;
            let changed = next != e.labels;
            e.labels = next;
            (e.clone(), Labels::view(id, e), changed)
        };
        let view = self.with_pid(view);
        if changed {
            self.journal_label(id, &e, private);
            if let Ok(ev) = Event::typed::<labels::t::PaneLabelsChanged>(&view) {
                let _ = self.events.send(ev);
            }
        }
        Ok(view)
    }

    fn label_list(&self) -> PaneLabelListResult {
        let ids: Vec<(PaneId, bool)> = self.panes.lock().unwrap().values().map(|h| (h.id, h.info.lock().unwrap().pane.private)).collect();
        for (id, private) in &ids {
            self.pane_address(*id, *private);
        }
        let panes: Vec<PaneLabels> = {
            let g = self.labels.inner.lock().unwrap();
            ids.iter().filter_map(|(id, _)| g.panes.get(id).map(|e| Labels::view(*id, e))).collect()
        };
        let mut panes: Vec<PaneLabels> = panes.into_iter().map(|v| self.with_pid(v)).collect();
        panes.sort_by_key(|p| parse_address(&p.address));
        PaneLabelListResult { panes }
    }

    /// `pane.label.*` requests; `None` = not a label method.
    pub(crate) fn label_call(&self, call: &Call) -> Option<Result<Value, RpcError>> {
        let c = match labels::decode(call)? {
            Ok(c) => c,
            Err(e) => return Some(Err(e.to_rpc())),
        };
        Some(match c {
            LabelCall::Set(p) => self.label_set(p).and_then(|v| ok(&v)),
            LabelCall::Get(PaneSel { pane, address }) => self
                .resolve_pane(pane, address.as_deref())
                .and_then(|id| self.pane_labels(id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no pane {id}"))))
                .and_then(|v| ok(&v)),
            LabelCall::List => ok(&self.label_list()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(kv: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> { kv.iter().map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned))).collect() }

    #[test]
    fn addresses() {
        assert_eq!(parse_address("t7"), Some(7));
        assert_eq!(parse_address("t"), None);
        assert_eq!(parse_address("7"), None);
        assert_eq!(parse_address("t-1"), None);
        assert_eq!(parse_address("box/t7"), None);
    }

    #[test]
    fn set_is_all_or_nothing() {
        let base = apply_set(&BTreeMap::new(), &set(&[("a", Some("1")), ("b", Some("2"))])).unwrap();
        assert_eq!(apply_set(&base, &set(&[("a", None), ("b", Some(""))])).unwrap(), BTreeMap::new());
        assert!(apply_set(&base, &set(&[("c", Some("3")), ("BAD", Some("x"))])).is_err());
        let big = "x".repeat(labels::MAX_VALUE + 1);
        assert_eq!(apply_set(&base, &set(&[("c", Some(&big))])).unwrap_err().code, ErrorCode::InvalidParams);
    }
}
