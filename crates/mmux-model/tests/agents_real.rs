//! The agent states of REAL Claude Code, Codex and Gemini CLI runs (scripts/agents-real.sh:
//! the CLIs in mmuxd panes in a container, a mock model API, `mmux agents watch --json` with a
//! timestamp per line) through the app's AgentsModel and its §7 alert policy, on the recorded
//! clock. One needs-you alert per permission prompt, one "finished" per turn that reported
//! done, none for working / idle.
//!
//! Input: `$MMUX_AGENTS_REAL` (a fresh recording), else `fixtures/agents-real.jsonl` (the
//! recording checked in with the fixes it found). Lines: `{"t": <epoch ms>, "ev": <watch line>}`.

use std::collections::BTreeMap;

use mmux_model::store::*;
use mmux_proto::agents::{AgentInfo, AgentSource, AgentState, AgentStateEvent};
use mmux_proto::ids::{HostId, PaneId, SessionId};
use serde_json::Value;

const HOST: HostId = HostId::from_u128(0x0C);

/// Per scenario (drive.sh session names): (needs-you alerts, finished alerts).
///   claude-*: two prompts in the turn, a third answered with Esc
///   codex-hooks / codex-stale-shell: Codex's own "Hooks need review" dialog is a needs-you too
///   screen sources: done when the agent's prompt box comes back after the work (one finished)
///   codex-two-a: the other pane's turn alerts nothing here
///   ssh-*: found by the UI behind a plain `ssh box`; alpine-tty: one `--tty` hook (blocked)
const WANT: &[(&str, usize, usize)] = &[
    ("claude-hooks", 3, 1),
    ("claude-screen", 3, 1),
    ("codex-hooks", 4, 1),
    ("codex-plain", 2, 1),
    ("codex-stale-shell", 1, 0),
    ("codex-stale", 2, 1),
    ("codex-two-a", 0, 0),
    ("codex-two-b", 2, 1),
    ("gemini-screen", 2, 1),
    ("ssh-claude", 2, 1),
    ("ssh-gemini", 2, 1),
    ("ssh-cat", 0, 0),
    ("tmux-ssh", 0, 0),
    ("screen-r", 0, 0),
    ("alpine-tty", 1, 0),
];

fn state(v: &Value) -> Option<AgentState> { v.as_str().and_then(AgentState::parse) }
fn source(v: &Value) -> AgentSource {
    match v.as_str() {
        Some("osc") => AgentSource::Osc,
        Some("hook") => AgentSource::Hook,
        Some("screen") => AgentSource::Screen,
        _ => AgentSource::Process,
    }
}

#[test]
fn real_cli_runs_alert_once_per_prompt_and_once_per_done() {
    let path = std::env::var("MMUX_AGENTS_REAL").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents-real.jsonl").into());
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("no recording at {path} (scripts/agents-real.sh makes one): nothing to replay");
        return;
    };
    let lines: Vec<Value> = text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).expect("a recorded line")).collect();
    assert!(!lines.is_empty(), "{path}: empty");

    let mut s = AppState::new();
    let t0 = lines[0]["t"].as_u64().unwrap();
    reduce(&mut s, Intent::Tick { now_ms: t0 });
    reduce(&mut s, Intent::HostUpdate { host_id: HOST, name: "linux".into(), state: ConnState::Connected, latency_ms: Some(1), local: false });
    s.active.config.agents.alerts.burst = 1000; // count every alert (no summary coalescing)
    let mut sessions: BTreeMap<PaneId, String> = BTreeMap::new();
    let mut alerts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut entered: BTreeMap<String, usize> = BTreeMap::new();
    let count = |fx: Vec<Effect>, sessions: &BTreeMap<PaneId, String>, alerts: &mut BTreeMap<String, (usize, usize)>| {
        for e in fx {
            if let Effect::AgentAlert { pane, state, .. } = e {
                let name = sessions.get(&pane.pane_id).cloned().unwrap_or_else(|| format!("? {pane}"));
                let c = alerts.entry(name).or_default();
                match state {
                    AgentState::Done => c.1 += 1,
                    _ => c.0 += 1,
                }
            }
        }
    };
    for l in &lines {
        let (t, ev) = (l["t"].as_u64().unwrap(), &l["ev"]);
        let pane: PaneId = ev["pane_id"].as_str().and_then(|p| p.parse().ok()).expect("pane_id");
        let session: SessionId = ev["session_id"].as_str().and_then(|p| p.parse().ok()).expect("session_id");
        let name = ev["session"].as_str().unwrap_or_default().to_owned();
        if let std::collections::btree_map::Entry::Vacant(e) = sessions.entry(pane) {
            e.insert(name.clone());
            reduce(&mut s, Intent::SessionUpdate { session: SessionInfo { host_id: HOST, id: session, name: name.clone(), ..Default::default() } });
        }
        let fx = reduce(&mut s, Intent::Tick { now_ms: t });
        count(fx, &sessions, &mut alerts);
        let st = state(&ev["state"]).expect("state");
        let gone = ev["gone"].as_bool().unwrap_or(false);
        if !gone && st == AgentState::Blocked && state(&ev["prev"]) != Some(AgentState::Blocked) {
            *entered.entry(name.clone()).or_default() += 1;
        }
        let agent = AgentInfo {
            pane,
            address: ev["pane"].as_str().unwrap_or_default().into(),
            session,
            app: ev["app"].as_str().unwrap_or_default().into(),
            label: ev["label"].as_str().unwrap_or_default().into(),
            state: st,
            source: source(&ev["source"]),
            detail: ev["detail"].as_str().map(str::to_owned),
            cwd: ev["cwd"].as_str().map(str::to_owned),
            ..Default::default()
        };
        let fx = reduce(&mut s, Intent::AgentEvent { host_id: HOST, ev: AgentStateEvent { agent, prev: state(&ev["prev"]), gone } });
        count(fx, &sessions, &mut alerts);
    }
    let end = lines.last().unwrap()["t"].as_u64().unwrap() + 120_000;
    let fx = reduce(&mut s, Intent::Tick { now_ms: end });
    count(fx, &sessions, &mut alerts);

    let mut bad = Vec::new();
    for (name, needs, done) in WANT {
        let Some(got) = alerts.get(*name).copied().or_else(|| entered.contains_key(*name).then_some((0, 0))) else {
            eprintln!("  alerts {name}: not in this recording");
            continue;
        };
        eprintln!("  alerts {name}: {} needs-you ({} prompts seen), {} finished", got.0, entered.get(*name).copied().unwrap_or(0), got.1);
        if got != (*needs, *done) {
            bad.push(format!("{name}: got {got:?} (needs-you, finished), want {:?}", (*needs, *done)));
        }
    }
    for name in alerts.keys().filter(|n| !WANT.iter().any(|w| w.0 == n.as_str())) {
        bad.push(format!("{name}: alerts for a session no scenario has: {:?}", alerts[name]));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
