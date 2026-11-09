//! fu-agents: an agent stays while ITS OWN child holds the terminal (UX-pass gap "OSC fg drop not
//! reproduced"; f40 "an OSC-only agent can be dropped when the fg pid changes").
//!
//! The repro: an agent that runs a command with job control (bash `set -m`: the command gets its
//! own process group and the terminal, as a shell or a harness running an interactive child does).
//! The pane's foreground group is then the child's, not the agent's; the engine took that as "the
//! agent left" after `gone_ms`: `agent.state` gone, the detected agent session exited, and when the
//! child ended the agent came back as a NEW session (another id). OSC 7 / OSC 133 marks are printed
//! too (a shell-integrated agent does): they are not the cause.
//!
//! ```text
//!  pane: <tmp>/<name> -c SCRIPT     (<name> = a symlink to bash: `claude` matches the table by
//!                                    name; `agentx` matches nothing, so OSC 7501 creates it)
//!    sleep 0.8 ─ OSC 7 · 133;A/B/C · 7501 working ─ set -m; sleep 1.5 (own pgrp, in front) ─
//!    set +m ─ 7501 done · 133;D ─ sleep 30
//!  scan every 100 ms, gone after 300 ms: 1.5 s of child in front = 5 × gone_ms
//!  want: no `gone` before `done`, one agent session for the pane, never exited
//! ```

mod common;

use std::{path::Path, time::Duration};

use common::*;
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agents::{m as am, t as at, AgentConfigureParams, AgentStateEvent, AgentTable, AgentTiming},
    ids::PaneId,
    methods::{m, PaneKillParams},
};
use mmuxd::testclient::TestClient;
use serde_json::{json, Value as Json};

fn trace<S>(c: &TestClient<S>, pane: PaneId) -> Vec<String> {
    c.events
        .iter()
        .filter(|e| e.topic == "agent.state")
        .filter_map(|e| e.decode::<at::AgentStateChanged>().ok())
        .filter(|e: &AgentStateEvent| e.agent.pane == pane)
        .map(|e| format!("{}{}", e.agent.state.as_str(), if e.gone { ":gone" } else { "" }))
        .collect()
}

fn script(app: &str) -> String {
    format!(
        "sleep 0.8; \
         printf '\\033]7;file://localhost/tmp\\007\\033]133;A\\007$ \\033]133;B\\007\\033]133;C\\007'; \
         printf '\\033]7501;state=working:app={app}\\007'; \
         set -m; sleep 1.5; set +m; \
         printf '\\033]7501;state=done:app={app}\\007\\033]133;D;0\\007'; \
         sleep 30"
    )
}

/// A program named `name` that is bash (argv[0] keeps the name: `ps`, the process scan and the
/// agent table see `name`, not a shell).
fn agent_bin(dir: &Path, name: &str) -> String {
    let p = dir.join(name);
    std::os::unix::fs::symlink("/bin/bash", &p).unwrap();
    p.to_string_lossy().into_owned()
}

/// The agent sessions (§17) of `pane`: (id, exited).
async fn sessions_of(c: &mut TestClient, pane: PaneId) -> Vec<(String, bool)> {
    let v = mp_to_json(&c.call_raw("agents.sessions.list", json_to_mp(&json!({}))).await.unwrap().unwrap());
    v.as_array().cloned().unwrap_or_default().iter().filter(|s| s["pane"] == json!(pane)).map(|s: &Json| (s["id"].as_str().unwrap_or_default().to_owned(), !s["exited"].is_null())).collect()
}

async fn shape(name: &str, app: &str) {
    let dir = tmpdir();
    let bin = agent_bin(dir.path(), name);
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["agent.state"]).await;
    let table = AgentTable { timing: AgentTiming { appear_ms: 200, scan_ms: 100, gone_ms: 300, ..AgentTiming::default() }, ..AgentTable::default() };
    let _ = c.ok::<am::AgentConfigure>(&AgentConfigureParams { table }).await;
    let s = session(&mut c, None).await;
    let pane = spawn(&mut c, s, vec![bin, "-c".into(), script(app)], (80, 24)).await.pane.id;
    let end = tokio::time::Instant::now() + T;
    loop {
        c.wait_until(Duration::from_millis(100), |c| trace(c, pane).iter().any(|x| x == "done" || x.ends_with(":gone"))).await;
        let t = trace(&c, pane);
        assert!(!t.iter().any(|x| x.ends_with(":gone")), "{name}: the agent went while its own child held the terminal: {t:?}");
        if t.iter().any(|x| x == "done") {
            break;
        }
        assert!(tokio::time::Instant::now() < end, "{name}: never done: {t:?}");
    }
    let ss = sessions_of(&mut c, pane).await;
    assert_eq!(ss.len(), 1, "{name}: one agent session for the pane, not one per return: {ss:?} (trace {:?})", trace(&c, pane));
    assert!(!ss[0].1, "{name}: the agent session exited: {ss:?}");
    let _ = c.ok::<m::PaneKill>(&PaneKillParams { pane, signal: None }).await;
}

/// The agent matched by the table (`claude`): process presence, OSC states.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_agent_stays_while_its_job_holds_the_terminal() { shape("claude", "claude").await }

/// An agent only OSC 7501 knows (`agentx`, not in the table): anchored to the program in front.
#[tokio::test(flavor = "multi_thread")]
async fn an_osc_agent_stays_while_its_job_holds_the_terminal() { shape("agentx", "agentx").await }
