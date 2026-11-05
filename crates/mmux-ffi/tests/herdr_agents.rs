//! a16: herdr's agent API reads `AgentsModel::rows()` and nothing else (harness/agents/CONTRACTS.md §6).
//! A fixture core (three-hosts.json: `test` on atlas, `nvim` on mbp, `bench` on forge) gives the store its
//! hosts, sessions and panes; agent rows go in through the same intents the per-host feed uses.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use mmux_ffi::herdr::{self, build_snapshot, LabelRow, Running, StartOptions, TabNums};
use mmux_herdr::formats::programs::ProgramsFile;
use mmux_herdr::{HerdrData, MonoMeasure};
use mmux_model::layout::PaneRef;
use mmux_model::store::{reduce, AppState, Intent};
use mmux_proto::agents::{AgentInfo, AgentListResult, AgentSource, AgentStateEvent};
use mmux_proto::labels::AgentState;
use serde_json::Value;

const PX: &str = "../mmux-herdr/tests/fixtures/px-home";

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn programs() -> ProgramsFile {
    mmux_herdr::Home::new(Path::new(env!("CARGO_MANIFEST_DIR")).join(PX))
        .load_programs()
        .unwrap()
        .value
}

/// The fixture store once its three panes are in.
fn store(h: &H) -> AppState {
    until("panes", Duration::from_secs(10), || {
        h.core.with_state(|a| a.panes.len() >= 3)
    });
    h.core.with_state(|a| a.clone())
}

/// The pane on host `host`.
fn pane_on(app: &AppState, host: &str) -> PaneRef {
    *app.panes
        .keys()
        .find(|p| app.hosts.get(&p.host_id).is_some_and(|h| h.name == host))
        .unwrap_or_else(|| panic!("no pane on {host}"))
}

fn agent(app: &AppState, p: PaneRef, name: &str, state: AgentState, source: AgentSource, age_ms: u64) -> AgentInfo {
    AgentInfo {
        pane: p.pane_id,
        address: "t1".into(),
        session: app.panes[&p].session_id.unwrap_or_default(),
        app: name.into(),
        label: name.into(),
        state,
        source,
        age_ms,
        seq: 1,
        ..AgentInfo::default()
    }
}

fn snap(app: &AppState, labels: &HashMap<PaneRef, LabelRow>, base: u64) -> mmux_herdr::DataSnapshot {
    let mut tabs = TabNums::default();
    tabs.see(app);
    build_snapshot(app, labels, &programs(), &tabs, 1, base).0
}

fn space<'a>(s: &'a mmux_herdr::DataSnapshot, name: &str) -> &'a Value {
    s.spaces.iter().find(|x| x["name"] == name).unwrap_or_else(|| panic!("space {name}"))
}

/// Rows from two machines, no labels at all → both are herdr agents, every field from the row.
#[test]
fn rows_from_two_machines_are_the_agents() {
    let h = fixture();
    let mut app = store(&h);
    let (atlas, forge) = (pane_on(&app, "atlas"), pane_on(&app, "forge"));
    let now = 50_000;
    reduce(&mut app, Intent::Tick { now_ms: now });
    let a = agent(&app, atlas, "claude", AgentState::Working, AgentSource::Osc, 3_000);
    let f = agent(&app, forge, "codex", AgentState::Blocked, AgentSource::Process, 7_000);
    reduce(&mut app, Intent::AgentsList { host_id: atlas.host_id, list: AgentListResult { agents: vec![a], rev: 1 } });
    reduce(&mut app, Intent::AgentsList { host_id: forge.host_id, list: AgentListResult { agents: vec![f], rev: 1 } });
    let base = 1_700_000_000_000;
    let s = snap(&app, &HashMap::new(), base);

    assert_eq!(s.agents.len(), 2, "{:#?}", s.agents);
    let keys = [
        "address", "pane", "space", "space_name", "tab", "tab_index", "tab_name", "status", "since", "app",
        "program", "title", "pane_name", "seq", "pinned", "focused",
    ];
    for x in &s.agents {
        let o = x.as_object().unwrap();
        for k in keys {
            assert!(o.contains_key(k), "agent has `{k}`: {x:#}");
        }
        assert_eq!(o.len(), keys.len(), "herdr AgentInfo shape: {x:#}");
    }
    let by = |m: &str| {
        s.agents
            .iter()
            .find(|x| x["address"].as_str().unwrap().starts_with(&format!("{m}/")))
            .unwrap_or_else(|| panic!("agent on {m}: {:#?}", s.agents))
    };
    let (ca, cf) = (by("atlas"), by("forge"));
    assert_eq!((ca["status"].as_str(), ca["app"].as_str()), (Some("working"), Some("claude")));
    assert_eq!((cf["status"].as_str(), cf["app"].as_str()), (Some("blocked"), Some("codex")));
    // since = the row's since_ms (app clock) on the wall clock
    assert_eq!(ca["since"], base + now - 3_000);
    assert_eq!(cf["since"], base + now - 7_000);
    assert_eq!(ca["program"]["key"], "claude");
    assert_eq!(cf["program"]["key"], "codex");
    assert_eq!(ca["program"]["agent"], true);
    // the space names / tabs are the sessions'
    for (x, p) in [(ca, atlas), (cf, forge)] {
        let sess = app.panes[&p].session_id.unwrap().to_string();
        assert_eq!(x["space"], sess.as_str());
        assert_eq!(x["pane"], format!("{}/{}", p.host_id, p.pane_id));
    }
    // panes / terminals agree with the rows; the third pane (mbp nvim) has no row: no status
    for p in &s.panes {
        let want = s.agents.iter().find(|a| a["pane"] == p["pane"]).map(|a| a["status"].clone());
        assert_eq!(p["status"], want.unwrap_or(Value::Null), "pane {}", p["title"]);
    }
    let term = |m: &str| s.terminals.iter().find(|t| t["machine"] == m).unwrap();
    assert_eq!(term("atlas")["report"], "working", "OSC: the agent's own report");
    assert!(term("forge")["report"].is_null(), "process-detected: no report");
    assert_eq!(term("forge")["status"], "blocked");
    assert_eq!(term("forge")["status_at"], base + now - 7_000);
    assert_eq!(term("forge")["agent"], "codex");
    // space status = its most urgent agent; spaces without agents have none
    let forge_space = app.sessions.iter().find(|x| Some(x.id) == app.panes[&forge].session_id).unwrap();
    assert_eq!(space(&s, &forge_space.name)["status"], "blocked");
    assert_eq!(space(&s, &forge_space.name)["tabs"][0]["status"], "blocked");
    assert!(space(&s, "shell")["status"].is_null(), "no agents, no status");
}

/// Single source: a pane with an OSC label (`state`/`app` from `pane.label.list`) but no row is not an
/// agent; nor is one the old pane flags mark (`agent: true`, `waiting` in three-hosts).
#[test]
fn a_label_without_a_row_is_not_an_agent() {
    let h = fixture();
    let app = store(&h);
    assert!(app.agents.rows().is_empty());
    let mut labels = HashMap::new();
    for p in app.panes.keys() {
        labels.insert(
            *p,
            LabelRow {
                address: "t9".into(),
                labels: [("agent.context".to_string(), "42".to_string())].into(),
                state: Some("working".into()),
                app: Some("claude".into()),
                at: Some(123),
                pid: Some(7),
            },
        );
    }
    let s = snap(&app, &labels, 0);
    assert!(s.agents.is_empty(), "no row, no agent: {:#?}", s.agents);
    for p in &s.panes {
        assert!(p["status"].is_null() && p["app"].is_null(), "pane {p:#}");
        assert_eq!(p["program"]["agent"], false);
        assert_eq!(p["labels"]["agent.context"], "42", "labels still reach herdr");
    }
    for t in &s.terminals {
        assert!(t["status"].is_null() && t["report"].is_null() && t["agent"].is_null(), "terminal {t:#}");
        assert!(t["address"].as_str().unwrap().ends_with("t9"), "address from labels");
    }
    for sp in &s.spaces {
        assert!(sp["status"].is_null(), "space {}", sp["name"]);
    }
    assert!(s.focused.as_ref().unwrap()["agent"].is_null());
}

fn start_px(h: &H) -> Arc<Running> {
    let dst = h.dir.path().join("herdr-home");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join(PX), &dst);
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    let opts = StartOptions { home: Some(dst.display().to_string()), layout: Some("pixel-hq".into()), ..Default::default() };
    herdr::start(&h.core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
    herdr::running(&h.core).expect("running")
}

/// A row going blocked (an `agent.state` event) flips its space to `blocked` and bumps the snapshot generation.
#[test]
fn a_row_going_blocked_flips_the_space_and_bumps_generation() {
    let h = fixture();
    let app = store(&h);
    let forge = pane_on(&app, "forge");
    let sname = app.sessions.iter().find(|x| Some(x.id) == app.panes[&forge].session_id).unwrap().name.clone();
    let r = start_px(&h);
    // fixture mode: three-hosts' `bench` (forge, agent: true, running) is a working agent
    let s0 = r.bridge.snapshot();
    assert_eq!(space(&s0, &sname)["status"], "working", "{:#?}", s0.spaces);
    let g0 = s0.generation;
    let mut a = agent(&app, forge, "codex", AgentState::Blocked, AgentSource::Hook, 0);
    a.detail = Some("permission: Bash".into());
    h.core.dispatch(Intent::AgentEvent {
        host_id: forge.host_id,
        ev: AgentStateEvent { agent: a, prev: Some(AgentState::Working), gone: false },
    });
    until("space blocked", Duration::from_secs(5), || space(&r.bridge.snapshot(), &sname)["status"] == "blocked");
    let s1 = r.bridge.snapshot();
    assert!(s1.generation > g0, "generation {g0} -> {}", s1.generation);
    let ag = s1.agents.iter().find(|x| x["space_name"] == sname.as_str()).unwrap();
    assert_eq!(ag["status"], "blocked");
    assert_eq!(ag["app"], "codex");
    // nothing else changed: the next snapshot keeps the generation
    assert_eq!(r.bridge.snapshot().generation, s1.generation);
    herdr::stop(&h.core);
}

/// a18: rows synthesized for a fixture without an `agents` list all have an app (matched program key, else
/// the pane's program, else `agent`), so no pane chip reads ` · needs you · 2s`.
#[test]
fn fixture_rows_always_have_an_app() {
    let h = fixture();
    let app = store(&h);
    let (atlas, forge) = (pane_on(&app, "atlas"), pane_on(&app, "forge"));
    let _r = start_px(&h);
    // three-hosts: `test` (atlas, cargo, waiting) and `bench` (forge, cargo, agent: true)
    until("fixture rows", Duration::from_secs(5), || h.core.with_state(|s| s.agents.rows().len() >= 2));
    h.core.with_state(|s| {
        for r in s.agents.rows() {
            assert!(!r.app.trim().is_empty(), "row {} has no app: {r:#?}", r.key);
            assert!(!r.label.trim().is_empty(), "row {} has no label: {r:#?}", r.key);
            let chip = s.agents.pane_badge(r.pane).expect("chip").text;
            assert!(!chip.starts_with(" · ") && !chip.starts_with('·'), "chip {chip:?}");
            assert!(chip.starts_with(&format!("{} · ", r.app)), "chip {chip:?}");
        }
        // `cargo` is a px-home programs.json key: the matched key
        for p in [atlas, forge] {
            assert_eq!(s.agents.pane_badge(p).expect("chip").text.split(" · ").next(), Some("cargo"));
        }
    });
    herdr::stop(&h.core);
}
