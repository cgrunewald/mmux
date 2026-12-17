//! a08: AgentsModel through the reducer (CONTRACTS §6–§8): rows per host, badges,
//! the Agents tab, "seen", and the §7 alert policy, on the app clock (`Intent::Tick`).
use mmux_model::agents::{AgentFilter, Support, SUMMARY_KEY};
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_model::view::Status;
use mmux_proto::agents::{AgentInfo, AgentListResult, AgentSource, AgentState, AgentStateEvent};
use mmux_proto::ids::{HostId, PaneId, SessionId};

/// App clock start (ms).
const T0: u64 = 1_700_000_000_000;
const MBP: HostId = HostId::from_u128(0x01);
const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);

use AgentState::{Blocked, Done, Idle, Working};

struct H {
    s: AppState,
    next_pane: u128,
}

impl H {
    fn new() -> H {
        let mut s = AppState::new();
        for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false), (FORGE, "forge", false)] {
            reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
        }
        reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
        for (h, n, name) in [(MBP, 1, "mmux"), (ATLAS, 2, "ledger-api"), (FORGE, 3, "migrate")] {
            reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: h, id: SessionId::from_u128(n), name: name.into(), ..Default::default() } });
        }
        let mut h = H { s, next_pane: 100 };
        h.at(T0);
        h
    }
    fn run(&mut self, i: Intent) -> Vec<Effect> { reduce(&mut self.s, i) }
    /// Advance the app clock to `ms` (Intent::Tick); returns the tick's effects.
    fn at(&mut self, ms: u64) -> Vec<Effect> { self.run(Intent::Tick { now_ms: ms }) }
    fn now(&self) -> u64 { self.s.now_ms }
    fn cmd(&mut self, c: &str) -> Vec<Effect> {
        let fx = self.run(Intent::Command { text: c.into() });
        for e in &fx {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                self.next_pane += 1;
                let p = PaneRef::new(*host_id, PaneId::from_u128(self.next_pane));
                self.run(Intent::PaneSpawned { request: *request, pane: p });
            }
        }
        fx
    }
    fn focused(&self) -> PaneRef { self.s.focused_pane().unwrap() }
    fn ev(&mut self, host: HostId, pane: u128, state: AgentState, source: AgentSource) -> Vec<Effect> {
        self.run(Intent::AgentEvent { host_id: host, ev: AgentStateEvent { agent: info(pane, state, source, 0), prev: None, gone: false } })
    }
    fn ev_on(&mut self, p: PaneRef, state: AgentState) -> Vec<Effect> { self.ev(p.host_id, p.pane_id.0 .0, state, AgentSource::Hook) }
}

fn session_of(pane: u128) -> SessionId {
    // panes 1xx → session 1 (mmux), 2xx → 2, 3xx → 3
    SessionId::from_u128(pane / 100)
}

fn info(pane: u128, state: AgentState, source: AgentSource, age_ms: u64) -> AgentInfo {
    AgentInfo {
        pane: PaneId::from_u128(pane),
        address: format!("t{pane}"),
        session: session_of(pane),
        app: "claude".into(),
        label: "Claude Code".into(),
        state,
        source,
        age_ms,
        cwd: Some("/src/mmux".into()),
        ..Default::default()
    }
}

fn alerts(fx: &[Effect]) -> Vec<(String, String, String, AgentState, bool)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::AgentAlert { key, title, body, state, sound, .. } => Some((key.clone(), title.clone(), body.clone(), *state, *sound)),
            _ => None,
        })
        .collect()
}

fn dock(fx: &[Effect]) -> Option<Option<String>> {
    fx.iter().rev().find_map(|e| match e {
        Effect::DockBadge { text } => Some(text.clone()),
        _ => None,
    })
}

fn key(h: HostId, pane: u128) -> String { PaneRef::new(h, PaneId::from_u128(pane)).to_string() }

// ------------------------------------------------------------------ alerts

#[test]
fn alert_on_working_to_blocked_with_contract_content() {
    let mut h = H::new();
    assert!(alerts(&h.ev(ATLAS, 201, Working, AgentSource::Hook)).is_empty(), "working never alerts");
    h.at(T0 + 10_000);
    let mut i = info(201, Blocked, AgentSource::Hook, 0);
    i.detail = Some("permission: Bash".into());
    let fx = h.run(Intent::AgentEvent { host_id: ATLAS, ev: AgentStateEvent { agent: i, prev: Some(Working), gone: false } });
    let a = alerts(&fx);
    assert_eq!(a, vec![(key(ATLAS, 201), "Claude Code needs you".into(), "ledger-api · atlas · permission: Bash".into(), Blocked, true)]);
    assert_eq!(dock(&fx), Some(Some("1".into())), "dock badge on change");
    // the same state again (detail update) is not a transition
    assert!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).is_empty());
    // done only alerts from working; body falls back to cwd; sound = blocked only
    h.at(T0 + 100_000);
    h.ev(FORGE, 301, Working, AgentSource::Osc);
    let a = alerts(&h.ev(FORGE, 301, Done, AgentSource::Osc));
    assert_eq!(a, vec![(key(FORGE, 301), "Claude Code finished".into(), "migrate · forge · /src/mmux".into(), Done, false)]);
    h.ev(FORGE, 302, Idle, AgentSource::Osc);
    assert!(alerts(&h.ev(FORGE, 302, Done, AgentSource::Osc)).is_empty(), "idle → done is not a finish");
    // alerts off (palette command) silences; on again re-enables
    h.cmd("agents alerts off");
    h.ev(MBP, 101, Working, AgentSource::Hook);
    assert!(alerts(&h.ev(MBP, 101, Blocked, AgentSource::Hook)).is_empty());
    h.cmd("agents alerts toggle");
    assert!(h.s.agents.alerts_enabled());
}

#[test]
fn no_alert_when_focused_in_the_key_window() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    h.run(Intent::AppActive { active: true });
    h.ev_on(a, Working);
    assert!(alerts(&h.ev_on(a, Blocked)).is_empty(), "focused + key window: no alert");
    // app in the background: the same pane alerts
    h.run(Intent::AppActive { active: false });
    h.at(T0 + 100_000);
    h.ev_on(a, Working);
    assert_eq!(alerts(&h.ev_on(a, Blocked)).len(), 1);
    // when_focused = true alerts even in the key window
    h.s.active.config.agents.alerts.when_focused = true;
    h.run(Intent::AppActive { active: true });
    h.at(T0 + 200_000);
    h.ev_on(a, Working);
    h.at(T0 + 202_000); // the next tool's prompt (back at once would be flapping)
    assert_eq!(alerts(&h.ev_on(a, Blocked)).len(), 1);
}

#[test]
fn second_prompt_after_leaving_blocked_alerts_again() {
    // real Claude Code (hooks, mock model): blocked → approve → working → the next tool's
    // prompt ~2 s later; each prompt is one needs-you alert
    let mut h = H::new();
    let t0 = h.now();
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    assert_eq!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).len(), 1);
    h.at(t0 + 5_000);
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    h.at(t0 + 7_000);
    assert_eq!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).len(), 1, "a second prompt 7 s after the first");
    // and the turn's end still says finished
    h.at(t0 + 9_000);
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    h.at(t0 + 11_000);
    assert_eq!(alerts(&h.ev(ATLAS, 201, Done, AgentSource::Hook)).len(), 1, "done after two prompts");
}

#[test]
fn flapping_back_to_blocked_within_per_pane_ms_is_one_alert() {
    let mut h = H::new();
    let t0 = h.now();
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    assert_eq!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).len(), 1);
    h.at(t0 + 10_000);
    h.ev(ATLAS, 201, Working, AgentSource::Hook); // a late report races in
    h.at(t0 + 10_400);
    assert!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).is_empty(), "back within 1 s: the same prompt");
    // still the same alert: a later flap is measured from this leave
    h.at(t0 + 20_000);
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    h.at(t0 + 22_000);
    assert_eq!(alerts(&h.ev(ATLAS, 201, Blocked, AgentSource::Hook)).len(), 1, "away 2 s: a new prompt");
    // another pane is independent
    h.ev(ATLAS, 202, Working, AgentSource::Hook);
    assert_eq!(alerts(&h.ev(ATLAS, 202, Blocked, AgentSource::Hook)).len(), 1);
}

#[test]
fn burst_of_five_blocks_gives_three_alerts_and_one_summary() {
    let mut h = H::new();
    let t0 = h.now();
    let mut sent = Vec::new();
    for (i, p) in (201..=205).enumerate() {
        h.at(t0 + i as u64 * 2_000);
        h.ev(ATLAS, p, Working, AgentSource::Hook);
        sent.extend(alerts(&h.ev(ATLAS, p, Blocked, AgentSource::Hook)));
    }
    assert_eq!(sent.iter().map(|a| a.0.clone()).collect::<Vec<_>>(), vec![key(ATLAS, 201), key(ATLAS, 202), key(ATLAS, 203)]);
    assert!(alerts(&h.at(t0 + 59_000)).is_empty(), "summary waits for the window end");
    let s = alerts(&h.at(t0 + 60_000));
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!((s[0].0.as_str(), s[0].1.as_str(), s[0].3), (SUMMARY_KEY, "2 agents need you", Blocked));
    assert_eq!(s[0].2, "Claude Code · atlas, Claude Code · atlas");
    assert!(alerts(&h.at(t0 + 120_000)).is_empty(), "one summary only");
    // clicking the summary focuses the most urgent row
    h.cmd("tab new");
    assert!(h.s.agents.alert_clicked(SUMMARY_KEY).is_some());
}

#[test]
fn screen_sourced_blocked_alerts_only_after_holding_5s() {
    let mut h = H::new();
    let t0 = h.now();
    h.ev(FORGE, 301, Working, AgentSource::Screen);
    assert!(alerts(&h.ev(FORGE, 301, Blocked, AgentSource::Screen)).is_empty(), "heuristic: not yet");
    assert!(alerts(&h.at(t0 + 4_000)).is_empty());
    let a = alerts(&h.at(t0 + 5_000));
    assert_eq!(a.len(), 1, "fires from tick once held");
    assert_eq!(a[0].0, key(FORGE, 301));
    assert!(alerts(&h.at(t0 + 6_000)).is_empty(), "once");
    // a heuristic blocked that flips back before 5 s never alerts
    h.ev(FORGE, 302, Working, AgentSource::Screen);
    h.ev(FORGE, 302, Blocked, AgentSource::Screen);
    h.at(t0 + 8_000);
    h.ev(FORGE, 302, Working, AgentSource::Screen);
    assert!(alerts(&h.at(t0 + 20_000)).is_empty());
    // explicit sources alert at once
    h.ev(FORGE, 303, Working, AgentSource::Osc);
    assert_eq!(alerts(&h.ev(FORGE, 303, Blocked, AgentSource::Osc)).len(), 1);
}

// -------------------------------------------------------------- seen, dock

#[test]
fn done_unseen_then_focus_renders_idle_and_drops_dock_badge() {
    let mut h = H::new();
    h.s.active.config.agents.alerts.dock_badge = "needs+done".into();
    h.cmd("tab new");
    let a = h.focused();
    h.cmd("split right");
    let b = h.focused();
    h.run(Intent::AppActive { active: true });
    h.ev_on(a, Working);
    let fx = h.ev_on(a, Done);
    assert_eq!(alerts(&fx).len(), 1, "a is not focused");
    assert_eq!(dock(&fx), Some(Some("1".into())));
    assert_eq!(h.s.agents.pane_badge(a).unwrap().top, Done);
    assert_eq!(h.s.agents.status().as_deref(), Some("✓ 1 done"));
    assert_eq!(h.s.panes[&a].status, Status::Done);
    // focus a in the key window: seen → idle, dock badge clears
    let fx = h.run(Intent::Focus { pane: a });
    assert_eq!(dock(&fx), Some(None), "{fx:?}");
    let r = h.s.agents.rows.get(&a.to_string()).unwrap();
    assert!(r.seen);
    assert_eq!(r.shown(), Idle);
    let v = h.s.agents.view(&h.s, AgentFilter::All);
    assert_eq!((v.rows[0].glyph.as_str(), v.rows[0].state, v.rows[0].seen), ("○", Idle, true));
    assert_eq!(h.s.agents.pane_badge(a).unwrap().text, "claude · idle · 0s");
    assert_eq!(h.s.panes[&a].status, Status::Idle);
    assert_eq!(h.s.agents.dock_badge(), None);
    // b stays the focus target for nothing; a done on b while focused is seen at once
    h.ev_on(b, Working);
    assert_eq!(h.s.agents.dock_badge(), None);
    // needs mode counts blocked only; off never shows
    h.ev_on(a, Blocked);
    assert_eq!(h.s.agents.dock_badge().as_deref(), Some("1"));
    h.s.active.config.agents.alerts.dock_badge = "off".into();
    let fx = h.at(h.now() + 1);
    assert_eq!(dock(&fx), Some(None));
}

#[test]
fn alert_click_focuses_the_pane_and_marks_it_seen() {
    let mut h = H::new();
    h.cmd("tab new");
    let a = h.focused();
    h.cmd("split right");
    let b = h.focused();
    h.ev_on(a, Working);
    h.ev_on(a, Done);
    assert_ne!(h.focused(), a);
    h.run(Intent::AgentAlertClicked { key: a.to_string() });
    assert_eq!(h.focused(), a);
    assert!(h.s.agents.rows[&a.to_string()].seen);
    // `agents next`: blocked first, then unseen done; `focus agent next` sees derived PaneInfo.agent
    h.ev_on(b, Blocked);
    h.cmd("agents next");
    assert_eq!(h.focused(), b);
    assert!(h.s.panes[&b].agent && h.s.panes[&a].agent);
    assert_eq!(h.s.panes[&b].status, Status::Waiting);
    h.cmd("focus agent next");
    assert_eq!(h.focused(), a);
    // the agent goes: PaneInfo.agent resets
    h.run(Intent::AgentEvent { host_id: b.host_id, ev: AgentStateEvent { agent: info(b.pane_id.0 .0, Idle, AgentSource::Process, 0), prev: None, gone: true } });
    assert!(!h.s.panes[&b].agent);
    assert_eq!(h.s.panes[&b].status, Status::Idle);
}

// ------------------------------------------------------------ rows, hosts

#[test]
fn list_since_ms_host_gone_and_legacy_banner() {
    let mut h = H::new();
    let now = h.now();
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(201, Blocked, AgentSource::Hook, 95_000), info(202, Working, AgentSource::Screen, 4_000)], rev: 1 } });
    let r = &h.s.agents.rows[&key(ATLAS, 201)];
    assert_eq!((r.since_ms, r.host.as_str(), r.session_name.as_str(), r.legacy), (now - 95_000, "atlas", "ledger-api", false));
    // a list replaces only that host's rows
    h.run(Intent::AgentsList { host_id: FORGE, list: AgentListResult { agents: vec![info(301, Idle, AgentSource::Process, 0)], rev: 1 } });
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(202, Working, AgentSource::Screen, 9_000)], rev: 2 } });
    assert_eq!(h.s.agents.rows().len(), 2);
    assert_eq!(h.s.agents.rows[&key(ATLAS, 202)].since_ms, now - 4_000, "same state keeps its start");
    // legacy host: rows marked, one banner per host
    h.run(Intent::AgentsSupport { host_id: FORGE, support: Support::Legacy });
    assert!(h.s.agents.rows[&key(FORGE, 301)].legacy);
    let v = h.s.agents.view(&h.s, AgentFilter::All);
    assert_eq!(v.legacy.len(), 1);
    assert_eq!((v.legacy[0].id.as_str(), v.legacy[0].text.as_str()), ("insp.agents.legacy:forge", "forge: limited detection · update mmuxd"));
    assert!(v.rows.iter().find(|r| r.key == key(FORGE, 301)).unwrap().legacy);
    // host gone: its rows and banner go
    h.s.agents.host_gone(FORGE);
    let v = h.s.agents.view(&h.s, AgentFilter::All);
    assert!(v.legacy.is_empty());
    assert_eq!(v.rows.len(), 1);
    h.s.agents.host_gone(ATLAS);
    let v = h.s.agents.view(&h.s, AgentFilter::All);
    let e = v.empty.unwrap();
    assert_eq!((v.header.as_str(), e.title.as_str(), e.detail.as_str()), ("Agents", "No agents yet", "run claude in any pane"));
    assert_eq!(h.s.agents.status(), None);
}

/// Five agents on three machines, one of each shown state plus a seen done.
fn five(h: &mut H) {
    let now = h.now();
    let mut d = info(201, Blocked, AgentSource::Hook, 95_000);
    d.detail = Some("permission: Bash".into());
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![d, info(202, Working, AgentSource::Screen, 12_000)], rev: 1 } });
    let mut c = info(301, Done, AgentSource::Osc, 240_000);
    c.app = "codex".into();
    c.label = "Codex".into();
    h.run(Intent::AgentsList { host_id: FORGE, list: AgentListResult { agents: vec![c, info(302, Done, AgentSource::Osc, 30_000)], rev: 1 } });
    h.run(Intent::AgentsList { host_id: MBP, list: AgentListResult { agents: vec![info(101, Idle, AgentSource::Process, 7_200_000)], rev: 1 } });
    h.s.agents.rows.get_mut(&key(FORGE, 302)).unwrap().seen = true;
    assert_eq!(h.now(), now);
}

#[test]
fn rows_order_blocked_done_unseen_working_idle_then_age() {
    let mut h = H::new();
    five(&mut h);
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(201, Blocked, AgentSource::Hook, 95_000), info(202, Working, AgentSource::Screen, 12_000), info(203, Blocked, AgentSource::Hook, 200_000)], rev: 2 } });
    let order: Vec<String> = h.s.agents.rows().iter().map(|r| r.key.clone()).collect();
    assert_eq!(
        order,
        vec![
            key(ATLAS, 203), // blocked, longest
            key(ATLAS, 201), // blocked
            key(FORGE, 301), // done unseen
            key(ATLAS, 202), // working
            key(MBP, 101),   // idle, 2h
            key(FORGE, 302), // seen done = idle, 30s
        ]
    );
}

#[test]
fn badges_status_and_session_badge() {
    let mut h = H::new();
    assert_eq!(h.s.agents.status(), None);
    h.ev(ATLAS, 201, Blocked, AgentSource::Hook);
    h.ev(ATLAS, 202, Working, AgentSource::Hook);
    h.ev(ATLAS, 203, Working, AgentSource::Hook);
    h.ev(ATLAS, 204, Working, AgentSource::Hook);
    h.ev(ATLAS, 204, Done, AgentSource::Hook);
    h.ev(ATLAS, 205, Idle, AgentSource::Hook);
    let b = h.s.agents.session_badge((ATLAS, SessionId::from_u128(2))).unwrap();
    assert_eq!((b.text.as_str(), b.top, b.blocked, b.working, b.done, b.idle), ("◆1 ●2 ✓1", Blocked, 1, 2, 1, 1));
    assert_eq!(h.s.agents.session_badge((FORGE, SessionId::from_u128(3))), None);
    assert_eq!(h.s.agents.status().as_deref(), Some("◆ 1 needs you · ● 2 working · ✓ 1 done"));
    // top: working beats unseen done
    h.ev(ATLAS, 201, Idle, AgentSource::Hook);
    assert_eq!(h.s.agents.session_badge((ATLAS, SessionId::from_u128(2))).unwrap().top, Working);
    // the sidebar row carries it
    let v = h.s.view();
    assert_eq!(v.sidebar.sessions.iter().find(|r| r.name == "ledger-api").and_then(|r| r.agents.as_ref()).map(|b| b.text.as_str()), Some("●2 ✓1"));
}

#[test]
fn view_golden_json() {
    let mut h = H::new();
    five(&mut h);
    let v = h.s.agents.view(&h.s, AgentFilter::All);
    assert_eq!(v.header, "Agents · 5 on 3 machines");
    let got = serde_json::to_string_pretty(&v).unwrap();
    assert_eq!(got, GOLDEN.trim(), "view JSON changed; new golden:\n{got}");
    // filter: needs
    let n = h.s.agents.view(&h.s, AgentFilter::Needs);
    assert_eq!(n.rows.iter().map(|r| r.key.clone()).collect::<Vec<_>>(), vec![key(ATLAS, 201)]);
    assert!(n.filters.iter().any(|f| f.id == "insp.agents.filter:needs" && f.active && f.label == "Needs you 1"));
    let d = h.s.agents.view(&h.s, AgentFilter::Done);
    assert_eq!(d.rows.len(), 1, "seen done is idle");
}

/// `AgentsView` JSON for [`five`] (the Agents tab contract with a11).
const GOLDEN: &str = r#"
{
  "header": "Agents · 5 on 3 machines",
  "filter": "all",
  "filters": [
    {
      "id": "insp.agents.filter:all",
      "filter": "all",
      "label": "All 5",
      "count": 5,
      "active": true
    },
    {
      "id": "insp.agents.filter:needs",
      "filter": "needs",
      "label": "Needs you 1",
      "count": 1,
      "active": false
    },
    {
      "id": "insp.agents.filter:working",
      "filter": "working",
      "label": "Working 1",
      "count": 1,
      "active": false
    },
    {
      "id": "insp.agents.filter:done",
      "filter": "done",
      "label": "Done 1",
      "count": 1,
      "active": false
    },
    {
      "id": "insp.agents.filter:idle",
      "filter": "idle",
      "label": "Idle 2",
      "count": 2,
      "active": false
    }
  ],
  "rows": [
    {
      "id": "insp.agents.row:0000000000000000000000000A/00000000000000000000000069",
      "key": "0000000000000000000000000A/00000000000000000000000069",
      "pane": {
        "host_id": "0000000000000000000000000A",
        "pane_id": "00000000000000000000000069"
      },
      "host": "atlas",
      "label": "Claude Code",
      "state": "blocked",
      "status": "needs you · 1m",
      "detail": "ledger-api · atlas · /src/mmux",
      "seen": false,
      "heuristic": false,
      "legacy": false,
      "glyph": "◆",
      "session": "ledger-api",
      "machine": "atlas",
      "place": "/src/mmux",
      "age": "1m",
      "note": "permission: Bash",
      "title": "ledger-api"
    },
    {
      "id": "insp.agents.row:0000000000000000000000000F/0000000000000000000000009D",
      "key": "0000000000000000000000000F/0000000000000000000000009D",
      "pane": {
        "host_id": "0000000000000000000000000F",
        "pane_id": "0000000000000000000000009D"
      },
      "host": "forge",
      "label": "Codex",
      "state": "done",
      "status": "done · 4m",
      "detail": "migrate · forge · /src/mmux",
      "seen": false,
      "heuristic": false,
      "legacy": false,
      "glyph": "✓",
      "session": "migrate",
      "machine": "forge",
      "place": "/src/mmux",
      "age": "4m",
      "note": null,
      "title": "migrate"
    },
    {
      "id": "insp.agents.row:0000000000000000000000000A/0000000000000000000000006A",
      "key": "0000000000000000000000000A/0000000000000000000000006A",
      "pane": {
        "host_id": "0000000000000000000000000A",
        "pane_id": "0000000000000000000000006A"
      },
      "host": "atlas",
      "label": "Claude Code",
      "state": "working",
      "status": "working · 12s",
      "detail": "ledger-api · atlas · /src/mmux",
      "seen": false,
      "heuristic": true,
      "legacy": false,
      "glyph": "●",
      "session": "ledger-api",
      "machine": "atlas",
      "place": "/src/mmux",
      "age": "12s",
      "note": null,
      "title": "ledger-api"
    },
    {
      "id": "insp.agents.row:00000000000000000000000001/00000000000000000000000035",
      "key": "00000000000000000000000001/00000000000000000000000035",
      "pane": {
        "host_id": "00000000000000000000000001",
        "pane_id": "00000000000000000000000035"
      },
      "host": "mbp",
      "label": "Claude Code",
      "state": "idle",
      "status": "idle · 2h",
      "detail": "mmux · mbp · /src/mmux",
      "seen": false,
      "heuristic": false,
      "legacy": false,
      "glyph": "○",
      "session": "mmux",
      "machine": "mbp",
      "place": "/src/mmux",
      "age": "2h",
      "note": null,
      "title": "mmux"
    },
    {
      "id": "insp.agents.row:0000000000000000000000000F/0000000000000000000000009E",
      "key": "0000000000000000000000000F/0000000000000000000000009E",
      "pane": {
        "host_id": "0000000000000000000000000F",
        "pane_id": "0000000000000000000000009E"
      },
      "host": "forge",
      "label": "Claude Code",
      "state": "idle",
      "status": "idle · 30s",
      "detail": "migrate · forge · /src/mmux",
      "seen": true,
      "heuristic": false,
      "legacy": false,
      "glyph": "○",
      "session": "migrate",
      "machine": "forge",
      "place": "/src/mmux",
      "age": "30s",
      "note": null,
      "title": "migrate"
    }
  ],
  "legacy": [],
  "empty": null
}
"#;

/// A link blip (laptop sleep, Wi-Fi) drops a host's rows and its next
/// `agent.list` brings the same agents back. A `done` the user already looked
/// at must not come back as unseen (✓ badge, dock badge, `agents next`); a
/// newer `done` of that pane (a later turn) is unseen again.
#[test]
fn seen_done_survives_a_reconnect() {
    let mut h = H::new();
    h.s.active.config.agents.alerts.dock_badge = "needs+done".into();
    h.run(Intent::AppActive { active: true });
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(201, Done, AgentSource::Hook, 10_000)], rev: 3 } });
    let p = PaneRef::new(ATLAS, PaneId::from_u128(201));
    h.s.agents.focused(p, true, h.now());
    assert!(h.s.agents.rows[&key(ATLAS, 201)].seen);
    // the link drops for 20 s and comes back: the same done (20 s older)
    h.s.agents.host_gone(ATLAS);
    h.at(T0 + 20_000);
    h.s.agents.unfocused();
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(201, Done, AgentSource::Hook, 30_000)], rev: 1 } });
    let r = &h.s.agents.rows[&key(ATLAS, 201)];
    assert!(r.seen, "seen done came back unseen after a reconnect: {r:?}");
    assert_eq!(h.s.agents.dock_badge(), None);
    // a later turn's done (it finished 1 s ago) is new
    h.s.agents.host_gone(ATLAS);
    h.run(Intent::AgentsList { host_id: ATLAS, list: AgentListResult { agents: vec![info(201, Done, AgentSource::Hook, 1_000)], rev: 1 } });
    assert!(!h.s.agents.rows[&key(ATLAS, 201)].seen, "a newer done is unseen");
}

/// The same agent twice: a local pane runs `ssh atlas claude` (mbp's row, `via`
/// atlas) and atlas, connected too, reports that claude itself. atlas's row is the
/// one listed, counted and alerted; mbp's comes back when atlas's goes. A `via`
/// to a machine that is not connected (or runs another app) stays listed.
#[test]
fn agent_seen_through_ssh_and_by_its_own_machine_is_listed_once() {
    let mut h = H::new();
    let mut through = info(101, Working, AgentSource::Osc, 0);
    through.via = Some("Atlas.lan".into());
    h.run(Intent::AgentEvent { host_id: MBP, ev: AgentStateEvent { agent: through.clone(), prev: None, gone: false } });
    let keys = |h: &H| h.s.agents.rows().iter().map(|r| r.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&h), vec![key(MBP, 101)], "alone: listed");
    h.ev(ATLAS, 201, Working, AgentSource::Hook);
    assert_eq!(keys(&h), vec![key(ATLAS, 201)], "atlas reports it: atlas's row only");
    h.at(T0 + 10_000);
    through.state = Blocked;
    let fx = h.run(Intent::AgentEvent { host_id: MBP, ev: AgentStateEvent { agent: through.clone(), prev: Some(Working), gone: false } });
    assert!(alerts(&fx).is_empty(), "the hidden copy never alerts: {fx:?}");
    assert_eq!(h.s.agents.dock_badge(), None, "nor counts");
    let fx = h.ev(ATLAS, 201, Blocked, AgentSource::Hook);
    assert_eq!(alerts(&fx).len(), 1, "atlas's row alerts once");
    // another app on atlas does not hide it
    h.run(Intent::AgentEvent { host_id: ATLAS, ev: AgentStateEvent { agent: info(201, Blocked, AgentSource::Hook, 0), prev: None, gone: true } });
    assert_eq!(keys(&h), vec![key(MBP, 101)], "atlas's row gone: mbp's is back");
    let mut codex = info(202, Idle, AgentSource::Hook, 0);
    codex.app = "codex".into();
    h.run(Intent::AgentEvent { host_id: ATLAS, ev: AgentStateEvent { agent: codex, prev: None, gone: false } });
    assert_eq!(h.s.agents.rows().len(), 2);
}
