//! f43: the start prompt of a Claude session is typed once the TUI is up (its SessionStart hook,
//! source `hook`), not right after the spawn: a real TUI that is not drawn yet loses what was
//! typed. fake-claude with `FAKE_START_DELAY_MS` starts slowly and drops early input (as such a
//! TUI would), then runs SessionStart.
//!
//! ```text
//!  agents.start{claude, prompt} ─► spawn ─► wait (≤ READY_WAIT) for event started{source: hook} ─► paste + Enter
//!  fake-claude: sleep 1.5 s, drop typed bytes (logs dropped-early bytes=N), SessionStart hook, read prompts
//! ```

mod common;

use std::{path::Path, time::Duration};

use common::{fakes::fakes, start, T};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use serde_json::{json, Value as Json};

async fn wait_log(log: &Path, what: &str) -> String {
    let end = tokio::time::Instant::now() + T;
    loop {
        let l = std::fs::read_to_string(log).unwrap_or_default();
        if l.contains(what) {
            return l;
        }
        assert!(tokio::time::Instant::now() < end, "fake log never had {what:?}: {l}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_start_prompt_waits_for_session_start() {
    let (claude, _) = fakes().clone();
    let env = start().await;
    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let log = env.dir.path().join("fake.log");
    // nextest: one process per test, so this env reaches only this daemon and its panes
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_HANDOFF_EXE", env!("CARGO_BIN_EXE_mmuxd"));
    std::env::set_var("FAKE_LOG", &log);
    std::env::set_var("FAKE_SCRIPT", "msg:ok");
    std::env::set_var("FAKE_START_DELAY_MS", "1500");
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::remove_var("FAKE_VERSION");
    let mut c = env.client().await;
    let t = tokio::time::Instant::now();
    let r = c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude", "prompt": "fix the bug"}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let took = t.elapsed();
    let id = r["id"].as_str().unwrap().to_owned();
    let l = wait_log(&log, "prompt len=").await;
    assert!(l.contains("dropped-early bytes=0"), "the prompt was typed before the TUI was up: {l}");
    assert!(l.contains("prompt len=11 text=fix the bug"), "{l}");
    assert!(took >= Duration::from_millis(1000), "agents.start answers after the prompt is typed ({took:?})");
    assert!(took < Duration::from_secs(15), "{took:?}");
    let _: Json = c.call_raw("agents.stop", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    wait_log(&log, "exit").await;
}
