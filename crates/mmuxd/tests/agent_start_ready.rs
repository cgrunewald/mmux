//! f43: the start prompt of a Claude session is typed once the TUI is up (its SessionStart hook,
//! source `hook`), not right after the spawn: a real TUI that is not drawn yet loses what was
//! typed. fake-claude with `FAKE_START_DELAY_MS` starts slowly and drops early input (as such a
//! TUI would), then runs SessionStart.
//!
//! ```text
//!  agents.start{claude, prompt} ─► spawn ─► wait (≤ start_ready_ms; answers after ≤ READY_WAIT) for started/idle{source: hook} ─► paste + Enter
//!  fake-claude: sleep 1.5 s, drop typed bytes (logs dropped-early bytes=N), SessionStart hook, read prompts
//! ```

mod common;

use std::{path::Path, time::Duration};

use common::{fakes::fakes, logcap, start, start_with, Env, T};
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

// ------------------------------------------------------------------ GH #23: wait, confirm, retry
//
//  agents.start{claude, prompt} ─► spawn ─► (≤ READY_WAIT: answer) ─► wait ≤ start_ready_ms for
//  started/idle from a hook ─► type (delivery hook | timeout) ─► no `prompt` from a hook within
//  start_confirm_ms of ready ─► type again (delivery retry), once

/// The fake's env for one test (passed with the start, so tests in one process do not share it).
fn fake_env(log: &Path, extra: &[(&str, &str)]) -> Json {
    let mut e = json!({"FAKE_LOG": log, "FAKE_SCRIPT": "msg:ok", "FAKE_START_DELAY_MS": "0", "FAKE_DROP_PROMPTS": "0", "FAKE_NO_HOOKS": "0"});
    for (k, v) in extra {
        e[*k] = json!(v);
    }
    e
}

async fn claude_env(cfg: impl FnOnce(&mut mmuxd::Config)) -> Env {
    let (claude, _) = fakes().clone();
    let env = start_with(cfg).await;
    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_HANDOFF_EXE", env!("CARGO_BIN_EXE_mmuxd"));
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::remove_var("FAKE_VERSION");
    env
}

/// (source, delivery) of each `prompt` event of `id`.
async fn prompts(c: &mut mmuxd::testclient::TestClient, id: &str) -> Vec<(String, Option<String>)> {
    let r = c.call_raw("agents.events", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    r["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "prompt").map(|e| (e["source"].as_str().unwrap_or_default().to_owned(), e["delivery"].as_str().map(str::to_owned))).collect()
}

async fn wait_prompts(c: &mut mmuxd::testclient::TestClient, id: &str, what: &str, f: impl Fn(&[(String, Option<String>)]) -> bool) -> Vec<(String, Option<String>)> {
    let end = tokio::time::Instant::now() + T;
    loop {
        let p = prompts(c, id).await;
        if f(&p) {
            return p;
        }
        assert!(tokio::time::Instant::now() < end, "never {what}: prompt events {p:?}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn daemon(p: &[(String, Option<String>)]) -> Vec<&str> { p.iter().filter(|(s, _)| s == "daemon").map(|(_, d)| d.as_deref().unwrap_or("-")).collect() }
fn hook(p: &[(String, Option<String>)]) -> usize { p.iter().filter(|(s, _)| s == "hook").count() }

/// The deliverer's last word on session `id` (`start prompt done`, its `outcome`).
async fn outcome(id: &str) -> String {
    let e = logcap::wait_for(T.as_secs(), "start prompt done", |e| e.message == "start prompt done" && e.field("session") == Some(id)).await;
    e.field("outcome").unwrap_or_default().to_owned()
}

/// The issue's case: SessionStart comes later than `agents.start` waits (READY_WAIT, 5 s), and the
/// TUI drops what was typed before it. The prompt is typed once, after SessionStart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_start_prompt_waits_for_a_late_session_start() {
    logcap::install();
    let env = claude_env(|_| {}).await;
    let log = env.dir.path().join("fake.log");
    let mut c = env.client().await;
    let r = c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude", "prompt": "fix the bug", "env": fake_env(&log, &[("FAKE_START_DELAY_MS", "6500")])}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    let l = wait_log(&log, "prompt len=").await;
    assert!(l.contains("dropped-early bytes=0"), "the prompt was typed before SessionStart: {l}");
    assert!(l.contains("prompt len=11 text=fix the bug"), "{l}");
    assert_eq!(outcome(&id).await, "confirmed");
    let p = wait_prompts(&mut c, &id, "a prompt from the hook", |p| hook(p) >= 1).await;
    assert_eq!(daemon(&p), ["hook"], "typed once, after the hook: {p:?}");
    assert_eq!(l.matches("prompt len=").count(), 1, "{l}");
    let _: Json = c.call_raw("agents.stop", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
}

/// The TUI is up (SessionStart) but loses the first submit: no UserPromptSubmit follows, so the
/// prompt is typed again, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_start_prompt_is_retried_once_when_no_prompt_hook_follows() {
    logcap::install();
    let env = claude_env(|c| c.daemon.agent_sessions.start_confirm_ms = 1_500).await;
    let log = env.dir.path().join("fake.log");
    let mut c = env.client().await;
    let r = c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude", "prompt": "fix the bug", "env": fake_env(&log, &[("FAKE_DROP_PROMPTS", "1")])}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    let l = wait_log(&log, "prompt len=11 text=fix the bug").await;
    assert!(l.contains("dropped-prompt len=11"), "{l}");
    assert_eq!(outcome(&id).await, "retried");
    let p = wait_prompts(&mut c, &id, "a prompt from the hook", |p| hook(p) >= 1).await;
    assert_eq!(daemon(&p), ["hook", "retry"], "{p:?}");
    assert_eq!(hook(&p), 1, "{p:?}");
    let _: Json = c.call_raw("agents.stop", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
}

/// No hooks at all (not installed): after `start_ready_ms` the prompt is typed anyway (the old
/// behaviour), recorded as `timeout`, and not retried (nothing could confirm it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_start_prompt_without_hooks_falls_back_after_the_wait() {
    logcap::install();
    let env = claude_env(|c| {
        c.daemon.agent_sessions.start_ready_ms = 2_000;
        c.daemon.agent_sessions.start_confirm_ms = 1_000;
    })
    .await;
    let log = env.dir.path().join("fake.log");
    let mut c = env.client().await;
    let r = c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude", "prompt": "fix the bug", "env": fake_env(&log, &[("FAKE_NO_HOOKS", "1")])}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    let l = wait_log(&log, "prompt len=11 text=fix the bug").await;
    assert!(!l.contains("hook "), "no hooks ran: {l}");
    assert_eq!(outcome(&id).await, "unconfirmed");
    let p = prompts(&mut c, &id).await;
    assert_eq!(daemon(&p), ["timeout"], "{p:?}");
    assert_eq!(hook(&p), 0, "{p:?}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().matches("prompt len=").count(), 1);
    let _: Json = c.call_raw("agents.stop", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
}

/// Claude Code's "trust this folder?" dialog comes before any hook, and its default is "No, exit": a
/// start prompt typed into it after `start_ready_ms` (its paste ends in Enter) used to answer it No and
/// the agent exited before starting (the projects app on a real machine). Now the session reads blocked
/// with `detail` "trust folder", the prompt waits for the human, and `agents.approve` id `trust` answers
/// Yes; the prompt follows the SessionStart that comes then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_trust_dialog_blocks_the_start_prompt_until_approved() {
    logcap::install();
    // the dialog reads blocked once the screen is quiet (quiet_ms 4 s, then a sample): well inside the
    // default start_ready_ms (30 s); 8 s here, so the timeout comes while it waits for the human
    let env = claude_env(|c| {
        c.daemon.agent_sessions.start_ready_ms = 8_000;
        c.daemon.agent_sessions.start_confirm_ms = 1_000;
    })
    .await;
    // the fake as `claude`: the detection table knows Claude Code by its program name, and only a
    // recognised agent's screen is watched (the dialog is read from the screen: no hook runs before it)
    let (fake, _) = fakes().clone();
    let bin = env.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(&fake, bin.join("claude")).unwrap();
    std::env::set_var("MMUX_CLAUDE_BIN", bin.join("claude"));
    let log = env.dir.path().join("fake.log");
    let mut c = env.client().await;
    let r = c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude", "prompt": "fix the bug", "env": fake_env(&log, &[("FAKE_TRUST", "1")])}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    wait_log(&log, "trust dialog").await;
    // blocked, and says on what
    let end = tokio::time::Instant::now() + T;
    loop {
        let s = c.call_raw("agents.sessions.get", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
        if s["state"] == "blocked" && s["detail"] == "trust folder" {
            break;
        }
        assert!(tokio::time::Instant::now() < end, "never blocked on the trust dialog: {s}\n{}", std::fs::read_to_string(&log).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // well past start_ready_ms: nothing typed into the dialog (its Enter would have answered No)
    logcap::wait_for(T.as_secs(), "waiting for the human", |e| e.message.contains("waiting for the human") && e.field("session") == Some(id.as_str())).await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(!l.contains("trust no") && !l.contains("prompt len="), "typed into the dialog: {l}");
    assert!(daemon(&prompts(&mut c, &id).await).is_empty());
    // the human trusts it (the projects page's button): Yes, SessionStart, then the prompt
    let _: Json = c.call_raw("agents.approve", json_to_mp(&json!({"session": id, "id": "trust"}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    let l = wait_log(&log, "prompt len=11 text=fix the bug").await;
    assert!(l.contains("trust yes"), "{l}");
    let hook_at = l.find("hook SessionStart").expect("SessionStart after the trust");
    assert!(l.find("trust yes").unwrap() < hook_at && hook_at < l.find("prompt len=11").unwrap(), "{l}");
    let p = wait_prompts(&mut c, &id, "a prompt from the hook", |p| hook(p) >= 1).await;
    assert_eq!(daemon(&p), ["hook"], "typed once, after SessionStart: {p:?}");
    let s = c.call_raw("agents.sessions.get", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
    assert!(s.get("detail").is_none() || s["detail"].is_null(), "not blocked any more: {s}");
    let _: Json = c.call_raw("agents.stop", json_to_mp(&json!({"session": id}))).await.unwrap().map(|v| mp_to_json(&v)).unwrap();
}
