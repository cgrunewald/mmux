//! f52: agent sessions on the Agents tab (harness/apps/CONTRACTS.md §17): the records each
//! machine's daemon keeps (`agents.sessions.list`, topic `agent.session`), drawn as chips on the
//! Agents rows: harness, who started it, the controlling app, tags, and the "you have control"
//! indicator (with Release) on the row and on the pane header.
//!
//! ```text
//!  mmux-ffi ── Intent::AgentSessions{host_id, sessions} ──► AgentSessions::apply_list
//!           ── Intent::AgentSessionChange{host_id, change} ► AgentSessions::apply_change
//!  AgentsModel::view ─► decorate(view)  (rows gain `agent_session`; live sessions with no agent
//!                                        row get their own row; tag filter)
//!  click id ─► click() ─► a command (`agents release|tag|untag <sid> …`) or the tag filter
//!  command  ─► call()  ─► Effect::AgentSessionCall{host_id, method, params} (ffi: control socket)
//! ```
//!
//! Element ids (`<sid>` = the `as-…` session id, stable across reconnects):
//! `insp.agents.controller:<sid>` (badge), `insp.agents.human:<sid>` (indicator),
//! `insp.agents.release:<sid>` (button), `insp.agents.tag:<sid>:<k>` (chip: filter by it),
//! `insp.agents.tagrm:<sid>:<k>` (×), `insp.agents.tagadd:<sid>` (+ tag),
//! `insp.agents.tagfilter:clear` (the active tag filter pill), `pane.agenthuman:<sid>` and
//! `pane.agentrelease:<sid>` (pane header).

use std::collections::BTreeMap;

use mmux_proto::{
    agent_session::{valid_tag_key, AgentSession, Mode, SessionChange, StartedByKind, MAX_TAG_VALUE},
    agents::AgentState,
    ids::HostId,
};
use serde::{Deserialize, Serialize};

use crate::{
    agents::{AgentRowView, AgentsView},
    layout::PaneRef,
    store::{AppState, Effect},
    view::EmptyView,
};

/// Every machine's agent session records (live ones are shown; exited ones are kept for lookups).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSessions {
    /// host → session id → record.
    pub hosts: BTreeMap<HostId, BTreeMap<String, AgentSession>>,
    /// The Agents tab's tag filter `(key, value)` (`"*"` = any value).
    pub tag_filter: Option<(String, String)>,
}

/// A session's chips on its Agents row.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRowView {
    /// `as-…`.
    pub id: String,
    /// `claude`, `codex`, `generic`, …
    pub harness: String,
    /// `started by beads-fleet` · `started by you` · `found running`.
    pub started_by: String,
    /// `auto` | `paused` | `human`.
    pub mode: String,
    /// The controlling app's badge (`insp.agents.controller:<sid>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller: Option<ChipView>,
    /// A human has control (`insp.agents.human:<sid>` + Release `insp.agents.release:<sid>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub human: Option<HumanView>,
    pub tags: Vec<TagChipView>,
    /// `insp.agents.tagadd:<sid>`.
    pub tag_add_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChipView {
    pub id: String,
    /// `beads-fleet`
    pub label: String,
    /// `beads-fleet/worker@forge controls it`
    pub tooltip: String,
}

/// "You have control" + Release (row and pane header).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HumanView {
    pub id: String,
    /// `you have control`
    pub label: String,
    /// `beads-fleet paused`
    pub detail: String,
    pub release_id: String,
    pub release_label: String,
}

/// One tag chip (`insp.agents.tag:<sid>:<k>`, its × `insp.agents.tagrm:<sid>:<k>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TagChipView {
    pub id: String,
    pub rm_id: String,
    pub key: String,
    pub value: String,
    /// `epic=auth` (an app's tag keeps its `<app>/` prefix).
    pub label: String,
    /// It is the active tag filter.
    pub active: bool,
}

/// The active tag filter pill (`insp.agents.tagfilter:clear`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TagFilterView {
    pub id: String,
    /// `tag epic=auth`
    pub label: String,
    pub key: String,
    pub value: String,
    /// Rows that match.
    pub count: u32,
}

/// What a click on one of this module's ids does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// Run this command (`agents release <sid>` …).
    Command(String),
    /// Set (`Some`) or clear the tag filter.
    TagFilter(Option<(String, String)>),
}

fn harness_label(h: &str) -> String {
    match h {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "generic" => "Agent".into(),
        x => {
            let mut c = x.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

impl AgentSessions {
    pub fn is_empty(&self) -> bool { self.hosts.is_empty() && self.tag_filter.is_none() }

    /// `agents.sessions.list` from `host` replaces its records.
    pub fn apply_list(&mut self, host: HostId, list: Vec<AgentSession>) {
        let m = self.hosts.entry(host).or_default();
        m.clear();
        for s in list {
            m.insert(s.id.as_str().to_owned(), s);
        }
    }

    /// One `agent.session` change: newer records win (`updated_ms`, then `seq`).
    pub fn apply_change(&mut self, host: HostId, c: SessionChange) {
        let m = self.hosts.entry(host).or_default();
        let id = c.session.id.as_str().to_owned();
        if c.removed {
            m.remove(&id);
            return;
        }
        if m.get(&id).is_some_and(|o| (o.updated_ms, o.seq) > (c.session.updated_ms, c.session.seq)) {
            return;
        }
        m.insert(id, c.session);
    }

    pub fn host_gone(&mut self, host: HostId) { self.hosts.remove(&host); }

    /// The session by id, with its host.
    pub fn find(&self, sid: &str) -> Option<(HostId, &AgentSession)> { self.hosts.iter().find_map(|(h, m)| m.get(sid).map(|s| (*h, s))) }

    /// The newest live session in `pane`.
    pub fn for_pane(&self, p: PaneRef) -> Option<&AgentSession> {
        self.hosts.get(&p.host_id)?.values().filter(|s| s.live() && s.pane == p.pane_id).max_by_key(|s| s.created_ms)
    }

    fn matches_filter(&self, s: &AgentSession) -> bool {
        self.tag_filter.as_ref().is_none_or(|(k, v)| s.tags.get(k).is_some_and(|have| v == "*" || have == v))
    }

    fn human(s: &AgentSession, pane: bool) -> Option<HumanView> {
        (s.mode == Mode::Human).then(|| {
            let sid = s.id.as_str();
            let (id, release_id) = if pane {
                (format!("pane.agenthuman:{sid}"), format!("pane.agentrelease:{sid}"))
            } else {
                (format!("insp.agents.human:{sid}"), format!("insp.agents.release:{sid}"))
            };
            let detail = match &s.controller {
                Some(c) => format!("{} paused", c.app),
                None => "apps wait for you".into(),
            };
            HumanView { id, label: "you have control".into(), detail, release_id, release_label: "Release".into() }
        })
    }

    /// The chips of session `s`.
    pub fn row_view(&self, s: &AgentSession) -> SessionRowView {
        let sid = s.id.as_str();
        let started_by = match s.started_by.kind {
            StartedByKind::App => format!("started by {}", s.started_by.app.clone().unwrap_or_else(|| "an app".into())),
            StartedByKind::Human => "started by you".into(),
            StartedByKind::Detected => "found running".into(),
        };
        let controller = s.controller.as_ref().map(|c| ChipView {
            id: format!("insp.agents.controller:{sid}"),
            label: c.app.clone(),
            tooltip: format!("{}/{}@{} controls it", c.app, c.role, c.node),
        });
        let tags = s
            .tags
            .iter()
            .map(|(k, v)| TagChipView {
                id: format!("insp.agents.tag:{sid}:{k}"),
                rm_id: format!("insp.agents.tagrm:{sid}:{k}"),
                key: k.clone(),
                value: v.clone(),
                label: if v.is_empty() { k.clone() } else { format!("{k}={v}") },
                active: self.tag_filter.as_ref().is_some_and(|(fk, fv)| fk == k && (fv == "*" || fv == v)),
            })
            .collect();
        SessionRowView {
            id: sid.to_owned(),
            harness: s.harness.clone(),
            started_by,
            mode: s.mode.as_str().into(),
            controller,
            human: Self::human(s, false),
            tags,
            tag_add_id: format!("insp.agents.tagadd:{sid}"),
        }
    }

    /// GH #28: an app-started session's chip on the sidebar footer: the controlling app (else the one that
    /// started it) and the value of that app's own tag (`<app>/…`): `factory · fx-0d7.3`.
    pub fn app_chip(s: &AgentSession) -> Option<String> {
        let app = s.controller.as_ref().map(|c| c.app.clone()).or_else(|| (s.started_by.kind == StartedByKind::App).then(|| s.started_by.app.clone()).flatten())?;
        let ns = format!("{app}/");
        let tag = s.tags.iter().find(|(k, v)| k.starts_with(&ns) && !v.is_empty()).map(|(_, v)| v.clone());
        Some(match tag {
            Some(v) => format!("{app} · {v}"),
            None => app,
        })
    }

    /// The pane header's "you have control" + Release for `p`.
    pub fn pane_human(&self, p: PaneRef) -> Option<HumanView> { self.for_pane(p).and_then(|s| Self::human(s, true)) }

    /// Agents tab: chips on rows with a live session; live sessions with no agent row get one;
    /// the tag filter (when `use_tag_filter`; GH #28: the sidebar footer shows every row) narrows the rows.
    /// `pass` = the tab's state filter.
    pub fn decorate(&self, v: &mut AgentsView, app: &AppState, use_tag_filter: bool, pass: impl Fn(AgentState) -> bool) {
        let tag_filter = self.tag_filter.as_ref().filter(|_| use_tag_filter);
        if self.hosts.values().all(|m| m.is_empty()) && tag_filter.is_none() {
            return;
        }
        let mut seen: Vec<String> = Vec::new();
        for r in &mut v.rows {
            if let Some(s) = self.for_pane(r.pane) {
                seen.push(s.id.as_str().to_owned());
                r.agent_session = Some(self.row_view(s));
                r.app_chip = Self::app_chip(s);
            }
        }
        let mut extra = Vec::new();
        for (h, m) in &self.hosts {
            for s in m.values().filter(|s| s.live() && !seen.iter().any(|x| x == s.id.as_str())) {
                // a live session no agent row covers (an app-started harness before detection, a
                // session on a machine whose agent list is older): its own row
                let p = PaneRef { host_id: *h, pane_id: s.pane };
                let info = app.panes.get(&p);
                let machine = app.host_name(*h);
                let session = info.and_then(|i| i.session_name.clone()).unwrap_or_default();
                let place = info.and_then(|i| i.branch.clone()).unwrap_or_else(|| s.cwd.clone());
                let detail = [session.as_str(), machine.as_str(), place.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
                let word = match s.state {
                    AgentState::Blocked => "needs you",
                    AgentState::Working => "working",
                    AgentState::Done => "done",
                    AgentState::Idle => "idle",
                };
                // the record's times are the daemon's clock: no time-in-state until the agent row has one
                let age = String::new();
                let title = if session.is_empty() { harness_label(&s.harness) } else { session.clone() };
                extra.push(AgentRowView {
                    id: format!("insp.agents.row:{p}"),
                    key: p.to_string(),
                    pane: p,
                    host: machine.clone(),
                    label: harness_label(&s.harness),
                    state: s.state,
                    status: word.into(),
                    detail,
                    glyph: match s.state {
                        AgentState::Blocked => "◆",
                        AgentState::Working => "●",
                        AgentState::Done => "✓",
                        AgentState::Idle => "○",
                    }
                    .into(),
                    session,
                    machine,
                    place,
                    title,
                    age,
                    agent_session: Some(self.row_view(s)),
                    app_chip: Self::app_chip(s),
                    ..Default::default()
                });
            }
        }
        let total_before = v.rows.len() + extra.len();
        v.rows.extend(extra.into_iter().filter(|r| pass(r.state)));
        if let Some((k, val)) = tag_filter {
            let ok = |r: &AgentRowView| r.agent_session.as_ref().and_then(|s| self.find(&s.id)).is_some_and(|(_, s)| self.matches_filter(s));
            v.rows.retain(ok);
            let label = if val == "*" { format!("tag {k}") } else { format!("tag {k}={val}") };
            v.tag_filter = Some(TagFilterView { id: "insp.agents.tagfilter:clear".into(), label, key: k.clone(), value: val.clone(), count: v.rows.len() as u32 });
        }
        if total_before > 0 && v.empty.as_ref().is_some_and(|e| e.title == "No agents yet") && !v.rows.is_empty() {
            v.empty = None;
        }
        if v.rows.is_empty() && tag_filter.is_some() {
            v.empty = Some(EmptyView { title: "No agents with this tag".into(), detail: "click the tag pill to clear the filter".into(), hints: Vec::new() });
        } else if !v.rows.is_empty() {
            v.empty = None;
        }
    }

    /// A click on one of this module's ids.
    pub fn click(&self, id: &str) -> Option<Click> {
        if let Some(sid) = id.strip_prefix("insp.agents.release:").or_else(|| id.strip_prefix("pane.agentrelease:")) {
            return Some(Click::Command(format!("agents release {sid}")));
        }
        if id == "insp.agents.tagfilter:clear" {
            return Some(Click::TagFilter(None));
        }
        if let Some(rest) = id.strip_prefix("insp.agents.tagrm:") {
            let (sid, k) = rest.split_once(':')?;
            return Some(Click::Command(format!("agents untag {sid} {k}")));
        }
        if let Some(sid) = id.strip_prefix("insp.agents.tagadd:") {
            return Some(Click::Command(format!("agents tag {sid}")));
        }
        if let Some(rest) = id.strip_prefix("insp.agents.tag:") {
            let (sid, k) = rest.split_once(':')?;
            let (_, s) = self.find(sid)?;
            let v = s.tags.get(k)?.clone();
            // clicking the active filter's chip clears it
            let on = self.tag_filter.as_ref().is_some_and(|(fk, fv)| fk == k && fv == &v);
            return Some(Click::TagFilter((!on).then(|| (k.to_owned(), v))));
        }
        None
    }

    /// `agents release|tag|untag <sid> …` → the control-socket call on the session's machine.
    pub fn call(&self, sid: &str, method: &str, params: serde_json::Value) -> Result<Effect, String> {
        let (host_id, _) = self.find(sid).ok_or_else(|| format!("no agent session {sid}"))?;
        Ok(Effect::AgentSessionCall { host_id, method: method.into(), params })
    }

    /// `k=v` words → the tags to set (a bare `k` = an empty value).
    pub fn parse_tags(words: &[String]) -> Result<BTreeMap<String, String>, String> {
        let mut set = BTreeMap::new();
        for w in words.iter().flat_map(|w| w.split_whitespace()) {
            let (k, v) = w.split_once('=').unwrap_or((w, ""));
            if !valid_tag_key(k) {
                return Err(format!("bad tag key `{k}` (want [a-z0-9_.-/], 1–64)"));
            }
            if v.len() > MAX_TAG_VALUE {
                return Err(format!("tag `{k}`: value over {MAX_TAG_VALUE} bytes"));
            }
            set.insert(k.to_owned(), v.to_owned());
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use mmux_proto::{
        agent_session::{AgentSessionId, Controller, StartedBy},
        ids::PaneId,
    };

    use super::*;

    fn rec(id: &str, pane: PaneId, mode: Mode, tags: &[(&str, &str)], ctl: Option<&str>) -> AgentSession {
        AgentSession {
            id: serde_json::from_value(serde_json::json!(id)).unwrap(),
            node: "atlas".into(),
            pane,
            address: "t1".into(),
            harness: "claude".into(),
            started_by: StartedBy { kind: if ctl.is_some() { StartedByKind::App } else { StartedByKind::Detected }, app: ctl.map(Into::into), role: None },
            controller: ctl.map(|a| Controller { app: a.into(), role: "worker".into(), node: "forge".into() }),
            mode,
            state: AgentState::Working,
            tags: tags.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            updated_ms: 10,
            seq: 3,
            ..Default::default()
        }
    }

    #[test]
    fn chips_ids_and_human_mode() {
        let h = HostId::new();
        let pane = PaneId::new();
        let mut m = AgentSessions::default();
        m.apply_list(h, vec![rec("as-01JFXA0000000000000000AB01", pane, Mode::Human, &[("epic", "auth"), ("beads-fleet/bead", "mr-4kq")], Some("beads-fleet"))]);
        let s = m.find("as-01JFXA0000000000000000AB01").unwrap().1.clone();
        let v = m.row_view(&s);
        assert_eq!(v.controller.as_ref().map(|c| (c.id.as_str(), c.label.as_str())), Some(("insp.agents.controller:as-01JFXA0000000000000000AB01", "beads-fleet")));
        assert_eq!(v.started_by, "started by beads-fleet");
        let hv = v.human.unwrap();
        assert_eq!((hv.id.as_str(), hv.release_id.as_str()), ("insp.agents.human:as-01JFXA0000000000000000AB01", "insp.agents.release:as-01JFXA0000000000000000AB01"));
        assert_eq!(v.tags.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["beads-fleet/bead=mr-4kq", "epic=auth"]);
        let p = PaneRef { host_id: h, pane_id: pane };
        assert_eq!(m.pane_human(p).map(|x| x.release_id), Some("pane.agentrelease:as-01JFXA0000000000000000AB01".to_owned()));
        // release → mode auto (a newer record): indicator gone
        let mut r = s.clone();
        r.mode = Mode::Auto;
        r.updated_ms = 11;
        m.apply_change(h, SessionChange { session: r, removed: false });
        assert!(m.pane_human(p).is_none());
        // an older record does not win
        m.apply_change(h, SessionChange { session: s, removed: false });
        assert!(m.pane_human(p).is_none(), "older record replaced a newer one");
    }

    #[test]
    fn clicks_map_to_commands_and_the_tag_filter() {
        let h = HostId::new();
        let mut m = AgentSessions::default();
        m.apply_list(h, vec![rec("as-01JFXA0000000000000000AB02", PaneId::new(), Mode::Auto, &[("epic", "auth")], None)]);
        assert_eq!(m.click("insp.agents.release:as-01JFXA0000000000000000AB02"), Some(Click::Command("agents release as-01JFXA0000000000000000AB02".into())));
        assert_eq!(m.click("pane.agentrelease:as-01JFXA0000000000000000AB02"), Some(Click::Command("agents release as-01JFXA0000000000000000AB02".into())));
        assert_eq!(m.click("insp.agents.tagrm:as-01JFXA0000000000000000AB02:epic"), Some(Click::Command("agents untag as-01JFXA0000000000000000AB02 epic".into())));
        assert_eq!(m.click("insp.agents.tagadd:as-01JFXA0000000000000000AB02"), Some(Click::Command("agents tag as-01JFXA0000000000000000AB02".into())));
        assert_eq!(m.click("insp.agents.tag:as-01JFXA0000000000000000AB02:epic"), Some(Click::TagFilter(Some(("epic".into(), "auth".into())))));
        m.tag_filter = Some(("epic".into(), "auth".into()));
        assert_eq!(m.click("insp.agents.tag:as-01JFXA0000000000000000AB02:epic"), Some(Click::TagFilter(None)), "the active chip clears");
        assert_eq!(m.click("insp.agents.tagfilter:clear"), Some(Click::TagFilter(None)));
        assert_eq!(m.click("insp.agents.row:x"), None);
        match m.call("as-01JFXA0000000000000000AB02", "agents.release", serde_json::json!({"session": "as-01JFXA0000000000000000AB02"})).unwrap() {
            Effect::AgentSessionCall { host_id, method, .. } => assert_eq!((host_id, method.as_str()), (h, "agents.release")),
            e => panic!("{e:?}"),
        }
        assert!(m.call("as-nope", "agents.release", serde_json::json!({})).is_err());
        assert_eq!(AgentSessions::parse_tags(&["a=1 b".into()]).unwrap(), [("a".to_owned(), "1".to_owned()), ("b".to_owned(), String::new())].into());
        assert!(AgentSessions::parse_tags(&["Bad=1".into()]).is_err());
        let _ = AgentSessionId::new();
    }
}
