//! Agents on the app side (CONTRACTS §3 "Versioning", §6, a09): the per-host
//! feed, the legacy path for old daemons, `ctl agents`, and fixture agents.
//!
//! ```text
//! host connected ─▶ on_connect: one feed task per HostHandle (reads the host's event stream itself,
//!                   so the list/event order is decided in one place)
//!   caps has `agents`  ─▶ Full:   agent.configure{config.toml table} ─▶ agent.list ─▶ Intent::AgentsList
//!                                 agent.state (seq > list rev) ─▶ Intent::AgentEvent
//!   pane.label.list ok ─▶ Legacy: agent_status (Osc) + pane.program ∘ agents_match (Process, idle)
//!   neither            ─▶ Legacy: program names only            ─▶ synthesized list, then diffs as events
//!   state Reconnecting/Failed/Closed ─▶ AgentsModel::host_gone;  Connected again ─▶ the whole setup again
//!   config_reloaded (table changed) ─▶ agent.configure again (Full) / re-match (Legacy)
//! Effect::AgentAlert ─▶ Out::AgentAlert(json) + ctl event {"type":"agent_alert",…} + record_alert (last 20)
//! Effect::DockBadge ─▶ Out::DockBadge;  Effect::AgentConfigure{host} ─▶ configure_host
//! ```
//!
//! Every intent is preceded by `Intent::Tick{now}` so the store clock (`since_ms`) is current; a 1 s
//! ticker runs while any agent row exists (heuristic confirm, burst summary, ages).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use mmux_model::agents::Support;
use mmux_model::layout::PaneRef;
use mmux_model::store::Intent;
use mmux_proto::agents::{
    m as am, AgentConfigureParams, AgentInfo, AgentListResult, AgentSource, AgentState, AgentStateEvent, AgentTable,
};
use mmux_proto::agents_match;
use mmux_proto::events::EventData;
use mmux_proto::handshake::caps;
use mmux_proto::ids::{HostId, PaneId};
use mmux_proto::labels::{self, PaneLabels};
use mmux_proto::methods::Empty;
use serde_json::{json, Value};

use crate::core::{HostHandle, Inner};

/// Alerts kept for `ctl agents`.
pub const KEEP_ALERTS: usize = 20;
/// Ticker period while agents exist.
pub const TICK: Duration = Duration::from_secs(1);

// ------------------------------------------------------------ per-core state

/// Per-core runtime bits that have no field in `Inner` (kept here, keyed by the core).
#[derive(Default)]
struct Rt {
    alerts: VecDeque<Value>,
    ticker: bool,
}

#[allow(clippy::type_complexity)]
static RT: Mutex<Vec<(Weak<Inner>, Rt)>> = Mutex::new(Vec::new());

fn with_rt<R>(i: &Arc<Inner>, f: impl FnOnce(&mut Rt) -> R) -> R {
    let mut all = RT.lock().unwrap();
    all.retain(|(w, _)| w.strong_count() > 0);
    let k = match all.iter().position(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(i))) {
        Some(k) => k,
        None => {
            all.push((Arc::downgrade(i), Rt::default()));
            all.len() - 1
        }
    };
    f(&mut all[k].1)
}

/// `Effect::AgentAlert` went out (core.rs): keep it for `ctl agents` (last [`KEEP_ALERTS`]).
pub fn record_alert(i: &Arc<Inner>, alert: &Value) {
    with_rt(i, |rt| {
        rt.alerts.push_back(alert.clone());
        while rt.alerts.len() > KEEP_ALERTS {
            rt.alerts.pop_front();
        }
    });
}

/// Start the 1 s ticker once per core.
fn ensure_ticker(i: &Arc<Inner>) {
    if with_rt(i, |rt| std::mem::replace(&mut rt.ticker, true)) {
        return;
    }
    let w = Arc::downgrade(i);
    i.spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            let Some(i) = w.upgrade() else { return };
            let any = !i.st.lock().unwrap().app.agents.rows.is_empty();
            if any {
                tick(&i);
            }
        }
    });
}

fn tick(i: &Arc<Inner>) {
    i.apply(Intent::Tick { now_ms: i.now_ms() });
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ------------------------------------------------------------ per-host feed

#[derive(Default)]
struct Feed {
    support: Support,
    /// Set up since the last (re)connect.
    up: bool,
    /// Table last pushed with `agent.configure` (Full).
    sent: Option<AgentTable>,
    /// Full: `agent.list` rev; events with `seq <= rev` are already in the list.
    rev: u64,
    /// Legacy: `pane.label.list` answered (false = neither: program names only).
    labels_ok: bool,
    /// Legacy: last labels per pane.
    labels: BTreeMap<PaneId, PaneLabels>,
    /// Legacy: foreground program per pane.
    programs: HashMap<PaneId, String>,
    /// Legacy: an OSC status at or before this time is stale (the agent's program went away).
    ended: HashMap<PaneId, u64>,
    /// Legacy: what we last told the model.
    synth: BTreeMap<PaneId, AgentInfo>,
}

/// `h` just connected (after the standard subscribe, which includes `agent.state`).
pub fn on_connect(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    if h.fake.is_some() {
        return; // fixture host: `load_fixture` feeds its agents
    }
    ensure_ticker(i);
    let w = Arc::downgrade(i);
    let h = h.clone();
    i.spawn(async move { run(w, h).await });
}

/// One daemon event the generic handler didn't take. The feed task reads the
/// host's event stream itself (see the module doc), so nothing happens here.
pub fn on_event(i: &Arc<Inner>, h: &HostHandle, d: &EventData) {
    let _ = (i, h, d);
}

fn current(i: &Inner, h: &Arc<HostHandle>) -> bool {
    i.host(&h.id).is_some_and(|cur| Arc::ptr_eq(&cur, h))
}

async fn run(w: Weak<Inner>, h: Arc<HostHandle>) {
    let Some(i) = w.upgrade() else { return };
    let mut st = h.conn.state();
    let mut ev = h.conn.events();
    let mut core_ev = i.events.subscribe();
    let mut f = Feed::default();
    setup(&i, &h, &mut f).await;
    drop(i);
    loop {
        tokio::select! {
            r = st.changed() => {
                let Some(i) = w.upgrade() else { return };
                if !current(&i, &h) {
                    return; // a newer connection speaks for the host
                }
                let s = st.borrow_and_update().clone();
                match (r.is_ok(), s) {
                    (true, mmux_core::conn::ConnState::Connected(_)) => {
                        if !f.up {
                            setup(&i, &h, &mut f).await;
                        }
                    }
                    (true, mmux_core::conn::ConnState::Connecting) => {}
                    (ok, s) => {
                        if f.up {
                            gone(&i, h.id);
                            f = Feed { sent: f.sent.take(), ..Feed::default() };
                        }
                        if !ok || matches!(s, mmux_core::conn::ConnState::Closed) {
                            return;
                        }
                    }
                }
            }
            e = ev.recv() => {
                let Some(i) = w.upgrade() else { return };
                match e {
                    Ok(e) => {
                        if f.up && current(&i, &h) {
                            host_event(&i, &h, &mut f, &e).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if f.up && current(&i, &h) {
                            relist(&i, &h, &mut f).await;
                        }
                    }
                    Err(_) => return,
                }
            }
            e = core_ev.recv() => {
                let Some(i) = w.upgrade() else { return };
                let reload = match e {
                    Ok(v) => v["type"] == "config_reloaded",
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(_) => false,
                };
                if reload && f.up && current(&i, &h) {
                    config_changed(&i, &h, &mut f).await;
                }
            }
        }
    }
}

fn config_table(i: &Inner) -> AgentTable {
    i.st.lock().unwrap().app.active.config.agents.table()
}

/// (Re)connect: caps → Full or Legacy, then the first list.
async fn setup(i: &Arc<Inner>, h: &Arc<HostHandle>, f: &mut Feed) {
    let Ok(c) = h.conn.wait_client(Duration::from_secs(10)).await else { return };
    let full = c.welcome().is_some_and(|w| w.has_cap(caps::AGENTS));
    f.up = true;
    if full {
        f.support = Support::Full;
        i.apply(Intent::AgentsSupport { host_id: h.id, support: Support::Full });
        configure(i, h, f, config_table(i)).await;
        relist(i, h, f).await;
        crate::agent_sessions::relist(i, h).await; // f52: agent session records
    } else {
        f.support = Support::Legacy;
        i.apply(Intent::AgentsSupport { host_id: h.id, support: Support::Legacy });
        // seed programs from what the app knows about this host's panes
        {
            let s = i.st.lock().unwrap();
            for (p, info) in s.app.panes.iter().filter(|(p, _)| p.host_id == h.id) {
                if let Some(prog) = &info.program {
                    f.programs.insert(p.pane_id, prog.clone());
                }
            }
        }
        relist(i, h, f).await;
    }
}

/// What to send a host whose welcome has `icase` ([`caps::AGENTS_ICASE`]): `table` as is; else
/// [`agents_match::for_old_daemon`] (it would read `(?i)` as literal text) and, if variants had to
/// be dropped, the warning to show once.
fn table_for(host: &str, icase: bool, table: &AgentTable) -> (AgentTable, Option<String>) {
    if icase {
        return (table.clone(), None);
    }
    let (t, dropped) = agents_match::for_old_daemon(table);
    if t != *table {
        tracing::info!(host, "agent.configure: mmuxd predates (?i) patterns; sending case variants instead");
    }
    let warn = (!dropped.is_empty()).then(|| format!("{host}: mmuxd predates (?i) patterns; some case variants of {} were left out (update with `mmux host test {host}`)", dropped.join(", ")));
    (t, warn)
}

/// `agent.configure` with `table`; remembered so a reload only re-sends a changed table.
async fn configure(i: &Arc<Inner>, h: &HostHandle, f: &mut Feed, table: AgentTable) {
    let icase = h.conn.client().and_then(|c| c.welcome()).is_some_and(|w| w.has_cap(caps::AGENTS_ICASE));
    let (send, warn) = table_for(&h.name, icase, &table);
    if let Some(w) = warn {
        tracing::warn!(host = %h.name, "{w}");
        i.toast_pub(w, "warn");
    }
    let r = h.conn.call::<am::AgentConfigure>(&AgentConfigureParams { table: send }).await;
    if let Err(e) = r {
        tracing::warn!(host = %h.name, "agent.configure: {e}");
        i.toast_pub(format!("{}: [agents] not applied: {e}", h.name), "warn");
    }
    f.sent = Some(table);
}

/// Full: `agent.list` → `Intent::AgentsList`. Legacy: re-read labels, re-synthesize as a list.
async fn relist(i: &Arc<Inner>, h: &HostHandle, f: &mut Feed) {
    match f.support {
        Support::Full => match h.conn.call::<am::AgentList>(&Empty {}).await {
            Ok(l) => {
                f.rev = l.rev;
                tick(i);
                i.apply(Intent::AgentsList { host_id: h.id, list: l });
            }
            Err(e) => tracing::warn!(host = %h.name, "agent.list: {e}"),
        },
        _ => {
            read_labels(h, f).await;
            let now = synthesize(i, h.id, f);
            f.synth = now.clone();
            tick(i);
            i.apply(Intent::AgentsList { host_id: h.id, list: AgentListResult { agents: now.into_values().collect(), rev: 0 } });
        }
    }
}

async fn read_labels(h: &HostHandle, f: &mut Feed) {
    match h.conn.call::<labels::m::PaneLabelList>(&Empty {}).await {
        Ok(r) => {
            f.labels_ok = true;
            f.labels = r.panes.into_iter().map(|p| (p.pane, p)).collect();
        }
        Err(_) => {
            f.labels_ok = false;
            f.labels.clear();
        }
    }
}

async fn config_changed(i: &Arc<Inner>, h: &Arc<HostHandle>, f: &mut Feed) {
    let t = config_table(i);
    match f.support {
        Support::Full => {
            if f.sent.as_ref() != Some(&t) {
                configure(i, h, f, t).await;
            }
        }
        _ => {
            if f.sent.as_ref() != Some(&t) {
                f.sent = Some(t);
                resync(i, h.id, f);
            }
        }
    }
}

async fn host_event(i: &Arc<Inner>, h: &Arc<HostHandle>, f: &mut Feed, e: &mmux_proto::envelope::Event) {
    if crate::agent_sessions::on_event(i, h, e) { // f52: topic agent.session
        return; // f52
    } // f52
    if f.support == Support::Full {
        if let Ok(ev) = e.decode::<mmux_proto::agents::t::AgentStateChanged>() {
            if f.rev > 0 && ev.agent.seq <= f.rev {
                return; // already in the list we applied
            }
            tick(i);
            i.apply(Intent::AgentEvent { host_id: h.id, ev });
        } else if e.topic == mmux_core::conn::host::REFRESH_TOPIC {
            relist(i, h, f).await;
            crate::agent_sessions::relist(i, h).await; // f52
        }
        return;
    }
    // Legacy
    if let Ok(l) = e.decode::<labels::t::PaneAgentStatus>() {
        f.labels.insert(l.pane, l);
        resync(i, h.id, f);
        return;
    }
    if e.topic == mmux_core::conn::host::REFRESH_TOPIC {
        relist(i, h, f).await;
        return;
    }
    match e.data() {
        Ok(EventData::PaneProgram(x)) => {
            let table = legacy_table(i, f);
            let was = f.programs.get(&x.pane).and_then(|p| agents_match::match_app(&table, std::slice::from_ref(p)));
            let is = x.program.as_ref().and_then(|p| agents_match::match_app(&table, std::slice::from_ref(p)));
            if was.is_some() && is.is_none() {
                // the agent's program went away: its last OSC status is stale
                f.ended.insert(x.pane, epoch_ms());
            }
            match x.program {
                Some(p) => f.programs.insert(x.pane, p),
                None => f.programs.remove(&x.pane),
            };
            resync(i, h.id, f);
        }
        Ok(EventData::PaneExited(x)) => {
            f.programs.remove(&x.pane);
            f.labels.remove(&x.pane);
            resync(i, h.id, f);
        }
        Ok(EventData::PaneSpawned(x)) => {
            if let Some(p) = x.pane.program {
                f.programs.insert(x.pane.id, p);
                resync(i, h.id, f);
            }
        }
        _ => {}
    }
}

fn legacy_table(i: &Inner, f: &Feed) -> AgentTable {
    let over = f.sent.clone().unwrap_or_else(|| config_table(i));
    agents_match::merge(&agents_match::default_table(), &over)
}

/// Legacy: agents per pane from OSC status (Osc) and program names (Process, idle).
fn synthesize(i: &Inner, host: HostId, f: &Feed) -> BTreeMap<PaneId, AgentInfo> {
    let table = legacy_table(i, f);
    let s = i.st.lock().unwrap();
    let now = epoch_ms();
    let mut panes: Vec<PaneId> = f.labels.keys().copied().collect();
    panes.extend(f.programs.keys().filter(|p| !f.labels.contains_key(p)).copied());
    let mut out = BTreeMap::new();
    for pane in panes {
        let l = f.labels.get(&pane);
        let prog_app = f.programs.get(&pane).and_then(|p| agents_match::match_app(&table, std::slice::from_ref(p)));
        let status = l.and_then(|l| l.agent_status.clone()).filter(|st| f.ended.get(&pane).is_none_or(|e| st.at > *e));
        let (app, state, source, at) = match (status, prog_app) {
            (Some(st), p) => (st.app.or(p).unwrap_or_else(|| "agent".into()), st.state, AgentSource::Osc, st.at),
            (None, Some(app)) => (app, AgentState::Idle, AgentSource::Process, 0),
            (None, None) => continue,
        };
        let info = s.app.panes.get(&PaneRef::new(host, pane));
        let label = table.programs.get(&app).and_then(|r| r.label.clone()).unwrap_or_else(|| app.clone());
        out.insert(
            pane,
            AgentInfo {
                pane,
                address: l.map(|l| l.address.clone()).unwrap_or_default(),
                session: info.and_then(|x| x.session_id).unwrap_or_default(),
                app,
                label,
                state,
                source,
                at,
                age_ms: if at > 0 { now.saturating_sub(at) } else { 0 },
                pid: l.and_then(|l| l.pid),
                cwd: info.map(|x| x.cwd.clone()).filter(|c| !c.is_empty()),
                detail: None,
                seq: 0,
                via: None,
            },
        );
    }
    out
}

/// Legacy: diff the synthesized set against what the model has → `agent.state`-like events.
fn resync(i: &Arc<Inner>, host: HostId, f: &mut Feed) {
    let now = synthesize(i, host, f);
    let mut evs = Vec::new();
    for (p, a) in &now {
        let old = f.synth.get(p);
        if old.is_none_or(|o| (o.state, &o.app, o.source) != (a.state, &a.app, a.source)) {
            evs.push(AgentStateEvent { agent: a.clone(), prev: old.map(|o| o.state), gone: false });
        }
    }
    for (p, o) in &f.synth {
        if !now.contains_key(p) {
            evs.push(AgentStateEvent { agent: o.clone(), prev: Some(o.state), gone: true });
        }
    }
    f.synth = now;
    if evs.is_empty() {
        return;
    }
    tick(i);
    for ev in evs {
        i.apply(Intent::AgentEvent { host_id: host, ev });
    }
}

/// The host disconnected: its rows go (and the dock badge / pane info follow).
fn gone(i: &Arc<Inner>, host: HostId) {
    let fx = i.mutate(|s| {
        s.agents.host_gone(host);
        let mut fx = Vec::new();
        mmux_model::agents::sync(s, &mut fx);
        fx
    });
    i.run_effects(fx);
}

/// `Effect::AgentConfigure{host_id}`: push the config.toml table to that host now (Full only).
pub fn configure_host(i: &Arc<Inner>, host_id: HostId) {
    let Some(h) = i.host(&host_id) else { return };
    let full = h.conn.client().and_then(|c| c.welcome()).is_some_and(|w| w.has_cap(caps::AGENTS));
    if !full {
        return;
    }
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let Some(i) = w.upgrade() else { return };
        let mut f = Feed::default();
        configure(&i, &h, &mut f, config_table(&i)).await;
    });
}

// ------------------------------------------------------------ ctl

/// `ctl agents [--json]`: `{agents: [rows], badge, status, alerts: [last 20], hosts: {name: support}}`.
pub fn ctl_agents(i: &Arc<Inner>, a: &Value) -> Value {
    let _ = a;
    let alerts: Vec<Value> = with_rt(i, |rt| rt.alerts.iter().cloned().collect());
    let s = i.st.lock().unwrap();
    let m = &s.app.agents;
    let rows: Vec<Value> = m.rows().into_iter().map(|r| serde_json::to_value(r).unwrap_or_default()).collect();
    let hosts: serde_json::Map<String, Value> =
        m.support.iter().map(|(h, sp)| (s.app.host_name(*h), serde_json::to_value(sp).unwrap_or_default())).collect();
    json!({"agents": rows, "badge": m.dock_badge(), "status": m.status(), "alerts": alerts, "hosts": hosts})
}

// ------------------------------------------------------------ fixture

#[derive(Debug, Clone, serde::Deserialize)]
struct FxAgent {
    pane: String,
    #[serde(default = "default_app")]
    app: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    state: AgentState,
    #[serde(default)]
    source: Option<AgentSource>,
    #[serde(default)]
    age_ms: u64,
    #[serde(default)]
    detail: Option<String>,
}

fn default_app() -> String {
    "claude".into()
}

#[derive(Debug, Clone, serde::Deserialize)]
struct FxStep {
    after_ms: u64,
    pane: String,
    #[serde(default)]
    state: Option<AgentState>,
    #[serde(default)]
    source: Option<AgentSource>,
    #[serde(default)]
    detail: Option<String>,
    /// The agent leaves the pane.
    #[serde(default)]
    gone: bool,
}

/// Fixture mode: the fixture's agents (CONTRACTS §6 schema; see fixture.rs) fed through the same
/// intents: `AgentsSupport` per connected host (`legacy_hosts` → Legacy), one `AgentsList` per host,
/// then each `script` step as an `AgentEvent` at `after_ms`. `panes` = fixture pane key → pane.
pub fn load_fixture(i: &Arc<Inner>, agents: Option<&Value>, script: &[Value], legacy_hosts: &[String], panes: &BTreeMap<String, PaneRef>) {
    let Some(agents) = agents else { return };
    let list: Vec<FxAgent> = match serde_json::from_value(agents.clone()) {
        Ok(l) => l,
        Err(e) => {
            i.toast_pub(format!("fixture agents: {e}"), "error");
            return;
        }
    };
    ensure_ticker(i);
    let table = agents_match::default_table();
    let now = epoch_ms();
    let mut seq = 0u64;
    let mut infos: BTreeMap<String, (HostId, AgentInfo)> = BTreeMap::new();
    {
        let s = i.st.lock().unwrap();
        for a in list {
            let Some(p) = panes.get(&a.pane) else { continue };
            let info = s.app.panes.get(p);
            seq += 1;
            let label = a.label.or_else(|| table.programs.get(&a.app).and_then(|r| r.label.clone())).unwrap_or_else(|| a.app.clone());
            let ai = AgentInfo {
                pane: p.pane_id,
                address: format!("t{seq}"),
                session: info.and_then(|x| x.session_id).unwrap_or_default(),
                app: a.app,
                label,
                state: a.state,
                source: a.source.unwrap_or(AgentSource::Osc),
                at: now.saturating_sub(a.age_ms),
                age_ms: a.age_ms,
                pid: None,
                cwd: info.map(|x| x.cwd.clone()).filter(|c| !c.is_empty()),
                detail: a.detail,
                seq,
                via: None,
            };
            infos.insert(a.pane, (p.host_id, ai));
        }
    }
    let hosts: Vec<(HostId, String)> = i.hosts.lock().unwrap().values().map(|h| (h.id, h.name.clone())).collect();
    tick(i);
    for (hid, name) in &hosts {
        let support = if legacy_hosts.iter().any(|l| l == name) { Support::Legacy } else { Support::Full };
        i.apply(Intent::AgentsSupport { host_id: *hid, support });
        let agents: Vec<AgentInfo> = infos.values().filter(|(h, _)| h == hid).map(|(_, a)| a.clone()).collect();
        i.apply(Intent::AgentsList { host_id: *hid, list: AgentListResult { agents, rev: seq } });
    }
    let steps: Vec<FxStep> = script.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
    if steps.is_empty() {
        return;
    }
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let mut infos = infos;
        let mut seq = seq;
        let t0 = tokio::time::Instant::now();
        for st in steps {
            tokio::time::sleep_until(t0 + Duration::from_millis(st.after_ms)).await;
            let Some(i) = w.upgrade() else { return };
            let Some((hid, a)) = infos.get_mut(&st.pane) else { continue };
            let prev = a.state;
            seq += 1;
            if let Some(s) = st.state {
                a.state = s;
            }
            if let Some(s) = st.source {
                a.source = s;
            }
            if st.detail.is_some() {
                a.detail = st.detail.clone();
            }
            a.age_ms = 0;
            a.at = epoch_ms();
            a.seq = seq;
            let ev = AgentStateEvent { agent: a.clone(), prev: Some(prev), gone: st.gone };
            let hid = *hid;
            tick(&i);
            i.apply(Intent::AgentEvent { host_id: hid, ev });
        }
    });
}

#[cfg(test)]
mod tests {
    use mmux_proto::agents::{AgentTable, ProgramRule, MAX_PATTERNS};

    use super::table_for;

    fn t(blocked: Vec<String>) -> AgentTable { AgentTable { programs: [("claude".to_owned(), ProgramRule { blocked, ..ProgramRule::default() })].into(), ..AgentTable::default() } }

    /// A host without `agents-icase` gets case variants instead of `(?i)` (it would match the
    /// literal text "(?i)…"), a warning only when variants didn't fit; a current host gets the table.
    #[test]
    fn old_daemon_gets_case_variants_not_ignore_case() {
        let mine = t(vec!["(?i)approve?".into()]);
        assert_eq!(table_for("atlas", true, &mine), (mine.clone(), None));
        let (old, warn) = table_for("atlas", false, &mine);
        assert_eq!(old.programs["claude"].blocked, ["approve?", "APPROVE?", "Approve?"]);
        assert_eq!(warn, None);
        let full = t((0..MAX_PATTERNS).map(|i| format!("(?i)p{i}x")).collect());
        let (old, warn) = table_for("atlas", false, &full);
        assert!(old.programs["claude"].blocked.iter().all(|p| !p.starts_with("(?i)")));
        let w = warn.expect("a warning");
        assert!(w.starts_with("atlas: mmuxd predates (?i) patterns") && w.contains("programs.claude.blocked"), "{w}");
    }
}
