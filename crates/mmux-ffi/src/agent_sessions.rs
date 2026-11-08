//! f52: agent session records into the model (harness/apps/CONTRACTS.md §17), and the
//! Agents tab's session buttons out to the daemons.
//!
//! ```text
//!  connect (agents cap) ── agents.sessions.list (control socket = the user) ─► Intent::AgentSessions
//!                          old daemon: UnknownMethod → nothing (no sessions)
//!  topic agent.session ────────────────────────────────────────────────────► Intent::AgentSessionChange
//!  Effect::AgentSessionCall{host, agents.release|agents.tag, params} ── call_raw ─► the returned
//!       record as Intent::AgentSessionChange (error → toast)
//!  fixture hosts: the same effect is played on the model's copy of the record (stderr line
//!       `agents <method> (fixture) {json}` for ui-test checks)
//! ```

use std::{collections::BTreeMap, sync::Arc};

use mmux_model::{agent_sessions::Click, layout::PaneRef, Intent};
use mmux_proto::{
    agent_session::{AgentSession, Mode, SessionChange, TOPIC_SESSION},
    error::ErrorCode,
    ids::HostId,
};
use serde_json::{json, Value};

use crate::core::{HostHandle, Inner};

/// `agents.sessions.list` on `h` → the model (no-op for daemons without agent sessions).
pub async fn relist(i: &Arc<Inner>, h: &HostHandle) {
    let params = match mmux_proto::value::to_value(&json!({})) {
        Ok(p) => p,
        Err(_) => return,
    };
    match h.conn.call_raw("agents.sessions.list", params).await {
        Ok(v) => match mmux_proto::value::from_value::<Vec<AgentSession>>(&v) {
            Ok(sessions) => i.apply(Intent::AgentSessions { host_id: h.id, sessions }),
            Err(e) => tracing::warn!(host = %h.name, "agents.sessions.list: {e}"),
        },
        Err(mmux_core::conn::ConnError::Rpc(e)) if e.code == ErrorCode::UnknownMethod => {}
        Err(e) => tracing::debug!(host = %h.name, "agents.sessions.list: {e}"),
    }
}

/// A host event: `agent.session` → the model. True = taken.
pub fn on_event(i: &Arc<Inner>, h: &HostHandle, e: &mmux_proto::envelope::Event) -> bool {
    if e.topic != TOPIC_SESSION {
        return false;
    }
    match mmux_proto::value::from_value::<SessionChange>(&e.data) {
        Ok(change) => i.apply(Intent::AgentSessionChange { host_id: h.id, change }),
        Err(err) => tracing::debug!(host = %h.name, "agent.session: {err}"),
    }
    true
}

/// A click on a session chip / button (`insp.agents.release:` …, `pane.agentrelease:`). True = taken.
pub fn click(i: &Arc<Inner>, id: &str) -> bool {
    let c = i.st.lock().unwrap().app.agents.sessions.click(id);
    match c {
        Some(Click::Command(text)) => i.apply(Intent::Command { text }),
        Some(Click::TagFilter(t)) => {
            let text = match t {
                Some((k, v)) => format!("agents tagfilter {k}={v}"),
                None => "agents tagfilter clear".into(),
            };
            i.apply(Intent::Command { text });
        }
        None => return false,
    }
    true
}

/// `Effect::AgentSessionCall`: the control-socket call; its record back into the model.
pub fn call(i: &Arc<Inner>, host_id: HostId, method: String, params: Value) {
    let Some(h) = i.host(&host_id) else {
        i.toast_pub(format!("{method}: that machine is not connected"), "error");
        return;
    };
    if h.fake.is_some() {
        fixture_call(i, host_id, &method, &params);
        return;
    }
    let i2 = i.clone();
    i.spawn(async move {
        let p = match mmux_proto::value::to_value(&params) {
            Ok(p) => p,
            Err(e) => return i2.toast_pub(format!("{method}: {e}"), "error"),
        };
        match h.conn.call_raw(&method, p).await {
            Ok(v) => {
                if let Ok(session) = mmux_proto::value::from_value::<AgentSession>(&v) {
                    if !session.id.as_str().is_empty() {
                        i2.apply(Intent::AgentSessionChange { host_id, change: SessionChange { session, removed: false } });
                    }
                }
            }
            Err(e) => i2.toast_pub(format!("{method}: {e}"), "error"),
        }
    });
}

/// Fixture hosts have no daemon: play the call on the model's copy (what the daemon would return).
fn fixture_call(i: &Arc<Inner>, host_id: HostId, method: &str, params: &Value) {
    let sid = params.get("session").and_then(Value::as_str).unwrap_or_default().to_owned();
    let rec = i.st.lock().unwrap().app.agents.sessions.find(&sid).map(|(_, s)| s.clone());
    let Some(mut s) = rec else {
        i.toast_pub(format!("{method}: no agent session {sid}"), "error");
        return;
    };
    match method {
        "agents.release" => s.mode = Mode::Auto,
        "agents.tag" => {
            if let Some(Value::Object(set)) = params.get("set") {
                for (k, v) in set {
                    s.tags.insert(k.clone(), v.as_str().unwrap_or_default().to_owned());
                }
            }
            if let Some(Value::Array(rm)) = params.get("remove") {
                for k in rm.iter().filter_map(Value::as_str) {
                    s.tags.remove(k);
                }
            }
        }
        _ => {}
    }
    s.updated_ms += 1;
    s.seq += 1;
    eprintln!("agents {method} (fixture) {}", json!({"session": sid, "mode": s.mode.as_str(), "tags": s.tags}));
    i.apply(Intent::AgentSessionChange { host_id, change: SessionChange { session: s, removed: false } });
}

/// Fixture `agent_sessions`: `[{id, pane: "<fixture pane key>", harness, mode?, state?, started_by?,
/// controller?, tags?}]` (the `AgentSession` JSON with a fixture pane key) → one list per host.
pub fn load_fixture(i: &Arc<Inner>, list: Option<&Value>, panes: &BTreeMap<String, PaneRef>) {
    let Some(Value::Array(list)) = list else { return };
    let mut by_host: BTreeMap<HostId, Vec<AgentSession>> = BTreeMap::new();
    let hosts: Vec<(HostId, String)> = i.hosts.lock().unwrap().values().map(|h| (h.id, h.name.clone())).collect();
    for v in list {
        let Some(p) = v.get("pane").and_then(Value::as_str).and_then(|k| panes.get(k)) else { continue };
        let mut v = v.clone();
        v["pane"] = json!(p.pane_id);
        if v.get("node").is_none() {
            v["node"] = json!(hosts.iter().find(|(h, _)| *h == p.host_id).map(|(_, n)| n.clone()).unwrap_or_default());
        }
        match serde_json::from_value::<AgentSession>(v) {
            Ok(s) => by_host.entry(p.host_id).or_default().push(s),
            Err(e) => i.toast_pub(format!("fixture agent_sessions: {e}"), "error"),
        }
    }
    for (host_id, sessions) in by_host {
        i.apply(Intent::AgentSessions { host_id, sessions });
    }
}
