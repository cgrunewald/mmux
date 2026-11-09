//! f43 (f40 gap "an OSC-only agent can be dropped when the pane's foreground process changes"):
//! an agent that only speaks OSC 7501 stays while its script runs one child after another, in
//! the three shapes a script runs in (a pane's `sh -c`, beads-fleet's `sh -c 'sh agent.sh …'`, a
//! job of an interactive shell). Regression guards: they pass on the unchanged engine (a script run
//! without job control has no program in front, so nothing anchors; a job's front pid is its group
//! leader, stable while it runs), so the f40 symptom was not reproduced on macOS by these shapes.
//!
//! ```text
//!  pane: sleep 0.5; printf OSC working; 30 × sleep 0.1; printf OSC done; sleep 30
//!     scan every 100 ms, gone after 300 ms: no `gone` before `done`, still listed after it
//! ```

mod common;

use std::time::Duration;

use common::*;
use mmux_proto::{
    agents::{m as am, t as at, AgentConfigureParams, AgentStateEvent, AgentTable, AgentTiming},
    ids::PaneId,
    methods::{m, Empty, PaneKillParams},
};
use mmuxd::testclient::TestClient;

fn trace<S>(c: &TestClient<S>, pane: PaneId) -> Vec<String> {
    c.events
        .iter()
        .filter(|e| e.topic == "agent.state")
        .filter_map(|e| e.decode::<at::AgentStateChanged>().ok())
        .filter(|e: &AgentStateEvent| e.agent.pane == pane)
        .map(|e| format!("{}{}", e.agent.state.as_str(), if e.gone { ":gone" } else { "" }))
        .collect()
}

const SCRIPT: &str = "sleep 0.5; printf '\\033]7501;state=working:app=shagent\\007'; i=0; while [ $i -lt 30 ]; do sleep 0.1; i=$((i+1)); done; printf '\\033]7501;state=done:app=shagent\\007'; exec sleep 30";

#[tokio::test(flavor = "multi_thread")]
async fn osc_agent_of_a_script_survives_its_children() { shape(sh(SCRIPT)).await }

/// beads-fleet's shape: `sh -c 'sh agent.sh …'` (a generic session's argv).
#[tokio::test(flavor = "multi_thread")]
async fn osc_agent_of_a_script_file_survives_its_children() {
    let d = tmpdir();
    let f = d.path().join("agent.sh");
    std::fs::write(&f, SCRIPT).unwrap();
    shape(sh(&format!("sh {}; true", f.display()))).await
}

/// An interactive shell that runs the script as a job (a human starting it at the prompt).
#[tokio::test(flavor = "multi_thread")]
async fn osc_agent_of_a_job_survives_its_children() {
    let d = tmpdir();
    let f = d.path().join("agent.sh");
    std::fs::write(&f, SCRIPT).unwrap();
    shape(vec!["/bin/sh".into(), "-i".into(), "-c".into(), format!("sh {}", f.display())]).await
}

async fn shape(argv: Vec<String>) {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let table = AgentTable { timing: AgentTiming { appear_ms: 200, scan_ms: 100, gone_ms: 300, ..AgentTiming::default() }, ..AgentTable::default() };
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table }).await;
    let s = session(&mut c, None).await;
    let pane = spawn(&mut c, s, argv, (80, 24)).await.pane.id;
    // the script's 3 s of children: ten times gone_ms, thirty scans
    let end = tokio::time::Instant::now() + T;
    loop {
        c.wait_until(Duration::from_millis(100), |c| trace(c, pane).iter().any(|x| x == "done" || x.ends_with(":gone"))).await;
        let t = trace(&c, pane);
        if t.iter().any(|x| x == "done") {
            break;
        }
        assert!(!t.iter().any(|x| x.ends_with(":gone")), "the OSC agent went while its script still ran: {t:?}");
        assert!(tokio::time::Instant::now() < end, "never done: {t:?}");
    }
    let t = trace(&c, pane);
    assert_eq!(t.first().map(String::as_str), Some("working"), "{t:?}");
    let listed = c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().any(|a| a.pane == pane);
    assert!(listed, "the agent is still listed after done: {t:?}");
    let _ = c.ok::<m::PaneKill>(&PaneKillParams { pane, signal: None }).await;
}
