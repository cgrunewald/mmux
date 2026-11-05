//! a06: pane actor activity + screen-tail notes for the agents heuristic
//! source (harness/agents/CONTRACTS.md §4). Real PTY children, the real pane
//! actor and emulator, in process; the actor's note channel is the test's.

mod common;

use std::{sync::Arc, time::Duration};

use mmux_proto::{agents::SCREEN_LINES, ids::PaneId, model::Size};
use mmuxd::{
    agents::screen::Watch,
    pane::{self, PaneHandle, PaneInfo, PaneNote, StartOpts},
    pty,
};
use tokio::{sync::mpsc, time::Instant};

const W: Watch = Watch { active_window_ms: 1000, quiet_ms: 1500 };
const PROMPT: &str = "Do you want to proceed? (y/n)";

/// A pane running `sh -c script` on a real PTY, with its own note channel.
fn pane(script: &str) -> (Arc<PaneHandle>, mpsc::UnboundedReceiver<PaneNote>) {
    let child = pty::spawn(&pty::SpawnSpec {
        argv: common::sh(script),
        arg0: None,
        cwd: "/".into(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into()), ("TERM".into(), "xterm-256color".into())],
        cols: 80,
        rows: 24,
    })
    .unwrap();
    let mut info = PaneInfo::default();
    info.pane.id = PaneId::new();
    info.pane.size = Size { cols: 80, rows: 24 };
    let (notes, rx) = mpsc::unbounded_channel();
    let h = pane::start(info, child, StartOpts::default(), tokio::sync::broadcast::channel(64).0, notes).unwrap();
    (h, rx)
}

struct Got {
    /// (ms since start, active, last_output_ms, tail, received epoch ms)
    notes: Vec<(u64, bool, u64, Vec<String>, u64)>,
}

impl Got {
    fn active(&self) -> Vec<u64> { self.notes.iter().filter(|n| n.1).map(|n| n.0).collect() }
    fn screen(&self) -> Vec<&(u64, bool, u64, Vec<String>, u64)> { self.notes.iter().filter(|n| !n.1).collect() }
}

/// Every `AgentScreen` note for `dur`.
async fn collect(rx: &mut mpsc::UnboundedReceiver<PaneNote>, dur: Duration) -> Got {
    let t0 = Instant::now();
    let mut notes = Vec::new();
    while let Ok(Some(n)) = tokio::time::timeout_at(t0 + dur, rx.recv()).await {
        if let PaneNote::AgentScreen { active, last_output_ms, tail, .. } = n {
            notes.push((t0.elapsed().as_millis() as u64, active, last_output_ms, tail, mmuxd::now_ms()));
        }
    }
    Got { notes }
}

/// Prints a line every 200 ms for ~3 s, then the prompt, then waits.
fn busy_then_prompt() -> String {
    format!("i=0; while [ $i -lt 15 ]; do echo \"working on step $i of the plan\"; i=$((i+1)); sleep 0.2; done; printf '{PROMPT}'; sleep 30")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watched_pane_rate_limits_activity_then_samples_the_prompt_once() {
    let (h, mut rx) = pane(&busy_then_prompt());
    assert!(h.agent_watch(Some(W)));
    let got = collect(&mut rx, Duration::from_millis(3_000 + 1_500 + 2_500)).await;

    let active = got.active();
    assert!(active.len() >= 2, "a pane printing every 200 ms is active: {active:?}");
    for p in active.windows(2) {
        // the actor ticks every 100 ms; allow scheduling jitter below the window
        assert!(p[1] - p[0] >= W.active_window_ms - 100, "≤ 1 activity note per window: {active:?}");
    }
    let screen = got.screen();
    assert_eq!(screen.len(), 1, "one screen note after the output stops: {:?}", got.notes);
    let (_, _, last_out, tail, recv) = screen[0];
    assert_eq!(tail.last().map(String::as_str), Some(PROMPT), "{tail:?}");
    assert!(tail.len() <= SCREEN_LINES && tail.iter().all(|l| !l.trim().is_empty()), "{tail:?}");
    assert!(tail.iter().any(|l| l.starts_with("working on step 14")), "{tail:?}");
    let quiet = recv - last_out;
    assert!((W.quiet_ms..=W.quiet_ms + 600).contains(&quiet), "sampled ~quiet_ms after the last output: {quiet} ms");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unwatched_pane_costs_nothing() {
    let (_h, mut rx) = pane(&busy_then_prompt());
    let got = collect(&mut rx, Duration::from_millis(3_000 + 2_000)).await;
    assert!(got.notes.is_empty(), "an unwatched pane sends no agent notes: {:?}", got.notes.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unwatch_stops_notes() {
    let (h, mut rx) = pane(&busy_then_prompt());
    assert!(h.agent_watch(Some(W)));
    let got = collect(&mut rx, Duration::from_millis(1_200)).await;
    assert!(!got.active().is_empty(), "watched: activity notes");
    assert!(h.agent_watch(None));
    tokio::time::sleep(Duration::from_millis(150)).await;
    while rx.try_recv().is_ok() {}
    let got = collect(&mut rx, Duration::from_millis(1_800 + 2_000)).await;
    assert!(got.notes.is_empty(), "unwatched again: no notes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alt_screen_is_what_is_sampled() {
    let script = "echo MAIN SCREEN TEXT; echo more main text; sleep 0.3; \
                  printf '\\033[?1049h\\033[2J\\033[Hfull screen agent\\r\\nALT PROMPT (y/n)'; sleep 30";
    let (h, mut rx) = pane(script);
    assert!(h.agent_watch(Some(W)));
    let got = collect(&mut rx, Duration::from_millis(400 + 1_500 + 1_500)).await;
    let screen = got.screen();
    assert_eq!(screen.len(), 1, "{:?}", got.notes);
    let tail = &screen[0].3;
    assert_eq!(tail, &vec!["full screen agent".to_string(), "ALT PROMPT (y/n)".into()]);
}

/// The registry reaches panes the in-process daemon spawned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_panes_take_the_watch() {
    let env = common::start().await;
    let mut c = env.client().await;
    let s = common::session(&mut c, None).await;
    let r = common::spawn(&mut c, s, common::sh("sleep 30"), (80, 24)).await;
    let h = env.daemon.pane(r.pane.id).expect("pane handle");
    assert!(h.agent_watch(Some(Watch::default())));
    assert!(h.agent_watch(Some(W)), "retime");
    assert!(h.agent_watch(None));
}
