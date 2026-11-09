//! a03: the pure agent state machine (CONTRACTS §4): presence debounce,
//! source precedence, Screen heuristics and coalescing. Fake clock: every
//! case is a list of `(t_ms, step)`; the runner ticks every 250 ms like the
//! daemon's agents task and records every emitted change.

use std::collections::BTreeMap;

use mmux_proto::{
    agents::{AgentSource, AgentState, AgentTable, ProgramRule},
    ids::PaneId,
};
use mmuxd::agents::engine::{Change, Engine, Obs};

use AgentSource::{Hook, Osc, Process, Screen};
use AgentState::{Blocked, Done, Idle, Working};

const P: PaneId = PaneId::from_u128(7);
/// Base time: daemon clocks are epoch ms, never near 0.
const T: u64 = 1_000_000;
const TICK: u64 = 250;

#[derive(Clone)]
enum Step {
    O(Obs),
    /// The pane died.
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    S(AgentState, AgentSource),
    Gone,
}

struct Case {
    name: &'static str,
    table: AgentTable,
    steps: Vec<(u64, Step)>,
    /// Keep ticking until this time after the last step.
    until: u64,
    want: Vec<(u64, Want)>,
}

fn table() -> AgentTable {
    let claude = ProgramRule { r#match: vec!["claude".into()], blocked: vec!["(y/n)".into()], idle: vec!["^> ".into()], ..ProgramRule::default() };
    AgentTable { programs: BTreeMap::from([("claude".to_owned(), claude)]), ..AgentTable::default() }
}

fn proc_(app: Option<&str>, pid: u32) -> Step { Step::O(Obs::Process { app: app.map(str::to_owned), pid: Some(pid), parents: Vec::new() }) }
fn claude(pid: u32) -> Step { proc_(Some("claude"), pid) }
fn none() -> Step { proc_(None, 1) }
fn osc(state: AgentState) -> Step { Step::O(Obs::Osc { state, app: Some("claude".into()) }) }
fn hook(state: AgentState) -> Step { Step::O(Obs::Report { state: Some(state), ended: false, app: Some("claude".into()), detail: None }) }
fn ended() -> Step { Step::O(Obs::Report { state: None, ended: true, app: None, detail: None }) }
fn input() -> Step { Step::O(Obs::Input) }
/// Active output: 200 B, last at `last_out`.
fn active(last_out: u64) -> Step { screen(200, last_out, 0, &["⠋ Thinking…"]) }
/// No output since `last_out`, the screen shows `tail`.
fn quiet(last_out: u64, tail: &[&str]) -> Step { screen(0, last_out, 0, tail) }
fn screen(output_bytes: u64, last_output_ms: u64, last_input_ms: u64, tail: &[&str]) -> Step {
    Step::O(Obs::Screen { output_bytes, last_output_ms, last_input_ms, tail: tail.iter().map(|s| (*s).to_owned()).collect() })
}

/// The agent appears from the process scan: claude pid 1 at T and T+500.
fn appear() -> Vec<(u64, Step)> { vec![(T, claude(1)), (T + 500, claude(1))] }
const APPEARED: (u64, Want) = (T + 500, Want::S(Idle, Process));

/// Runs a case; returns every emitted change with its time.
fn run(table: AgentTable, steps: Vec<(u64, Step)>, until: u64) -> Vec<(u64, Change)> {
    let mut e = Engine::new(table);
    let mut out = Vec::new();
    let mut next_tick = T - T % TICK + TICK;
    let end = steps.last().map_or(T, |s| s.0) + until;
    let mut tick_upto = |e: &mut Engine, t: u64, out: &mut Vec<(u64, Change)>| {
        while next_tick <= t {
            out.extend(e.tick(next_tick).into_iter().map(|c| (next_tick, c)));
            next_tick += TICK;
        }
    };
    for (t, step) in steps {
        tick_upto(&mut e, t, &mut out);
        let c = match step {
            Step::O(obs) => e.observe(P, obs, t),
            Step::Remove => e.remove(P),
        };
        out.extend(c.map(|c| (t, c)));
    }
    tick_upto(&mut e, end, &mut out);
    out
}

fn summarize(got: &[(u64, Change)]) -> Vec<(u64, Want)> {
    got.iter().map(|(t, c)| (*t, if c.gone { Want::Gone } else { Want::S(c.agent.state, c.agent.source) })).collect()
}

/// 10 Osc observations 20 ms apart starting at `t0`, alternating working/idle
/// (or `mid` at index 4).
fn flips(t0: u64, mid: Option<AgentState>) -> Vec<(u64, Step)> {
    (0..10u64)
        .map(|i| {
            let s = match (i, mid) {
                (4, Some(m)) => m,
                _ if i % 2 == 0 => Working,
                _ => Idle,
            };
            (t0 + i * 20, osc(s))
        })
        .collect()
}

fn cases() -> Vec<Case> {
    let no_heur = AgentTable { heuristics: false, ..table() };
    let disabled = AgentTable { enabled: false, ..table() };
    vec![
        Case { name: "flicker_claude_version_never_appears", table: table(), steps: vec![(T, claude(1)), (T + 300, none())], until: 5000, want: vec![] },
        Case { name: "process_held_appear_ms_appears_idle", table: table(), steps: appear(), until: 3000, want: vec![APPEARED] },
        Case { name: "single_sighting_never_confirmed", table: table(), steps: vec![(T, claude(1))], until: 5000, want: vec![] },
        Case {
            name: "pid_change_while_pending_restarts_appear",
            table: table(),
            steps: vec![(T, claude(1)), (T + 400, claude(2)), (T + 800, claude(2)), (T + 900, claude(2))],
            until: 1000,
            want: vec![(T + 900, Want::S(Idle, Process))],
        },
        Case {
            name: "process_gone_after_gone_ms",
            table: table(),
            steps: [appear(), vec![(T + 1000, none())]].concat(),
            until: 3000,
            want: vec![APPEARED, (T + 2000, Want::Gone)],
        },
        Case {
            // fu-agents: the agent (pid 1) gave the terminal to its own job (pid 7, parent 1) for
            // 3 × gone_ms: still there; then a program that is not its child: gone after gone_ms
            name: "own_child_in_front_keeps_agent",
            table: table(),
            steps: [appear(), vec![(T + 1000, Step::O(Obs::Process { app: None, pid: Some(7), parents: vec![1] })), (T + 4000, Step::O(Obs::Process { app: None, pid: Some(7), parents: vec![1] })), (T + 5000, claude(1)), (T + 6000, Step::O(Obs::Process { app: None, pid: Some(9), parents: vec![3] }))]].concat(),
            until: 3000,
            want: vec![APPEARED, (T + 7000, Want::Gone)],
        },
        Case {
            name: "process_blip_shorter_than_gone_ms_keeps_agent",
            table: table(),
            steps: [appear(), vec![(T + 1000, none()), (T + 1500, claude(1))]].concat(),
            until: 5000,
            want: vec![APPEARED],
        },
        Case { name: "osc_creates_at_once", table: table(), steps: vec![(T + 10, osc(Working))], until: 1000, want: vec![(T + 10, Want::S(Working, Osc))] },
        Case {
            name: "report_creates_at_once_and_ended_goes_at_once",
            table: table(),
            steps: vec![(T + 10, hook(Working)), (T + 60, ended())],
            until: 1000,
            want: vec![(T + 10, Want::S(Working, Hook)), (T + 60, Want::Gone)],
        },
        Case {
            name: "osc_blocked_then_screen_working_stays_blocked",
            table: table(),
            steps: [appear(), vec![(T + 1000, osc(Blocked)), (T + 2000, active(T + 2000)), (T + 7000, quiet(T + 2000, &["> "]))]].concat(),
            until: 3000,
            want: vec![APPEARED, (T + 1000, Want::S(Blocked, Osc))],
        },
        Case {
            name: "hook_working_then_osc_idle_then_hook_ignored",
            table: table(),
            steps: vec![(T + 10, hook(Working)), (T + 1000, osc(Idle)), (T + 2000, hook(Working)), (T + 3000, hook(Blocked))],
            until: 2000,
            want: vec![(T + 10, Want::S(Working, Hook)), (T + 1000, Want::S(Idle, Osc))],
        },
        Case {
            name: "hook_working_then_screen_idle_stays_working",
            table: table(),
            steps: vec![(T + 10, hook(Working)), (T + 1000, active(T + 1000)), (T + 6000, quiet(T + 1000, &["> "]))],
            until: 5000,
            want: vec![(T + 10, Want::S(Working, Hook))],
        },
        Case {
            name: "screen_only_working_then_quiet_yn_blocked",
            table: table(),
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 5000, quiet(T + 1000, &["Run the tests?", "(y/n)"]))]].concat(),
            until: 3000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen))],
        },
        Case {
            name: "screen_quiet_before_quiet_ms_stays_working",
            table: table(),
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 4900, quiet(T + 1000, &["(y/n)"]))]].concat(),
            until: 0,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen))],
        },
        Case {
            name: "screen_long_work_then_prompt_is_done",
            table: table(),
            steps: [
                appear(),
                vec![(T + 1000, active(T + 1000)), (T + 2000, active(T + 2000)), (T + 3000, active(T + 3000)), (T + 4000, active(T + 4000)), (T + 8000, quiet(T + 4000, &["> "]))],
            ]
            .concat(),
            until: 3000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 8000, Want::S(Done, Screen))],
        },
        Case {
            name: "screen_short_work_then_prompt_is_idle",
            table: table(),
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 5000, quiet(T + 1000, &["> "]))]].concat(),
            until: 3000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Idle, Screen))],
        },
        Case {
            name: "screen_quiet_tail_read_by_tick",
            table: table(),
            steps: [appear(), vec![(T + 1000, screen(2000, T + 1000, 0, &["Allow? (y/n)"]))]].concat(), // a burst, not a trickle
            until: 6000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen))],
        },
        Case {
            // no pattern: working for 3 × quiet_ms of quiet, then idle (never done)
            name: "screen_quiet_no_pattern_stays_working_until_3_quiet_ms",
            table: table(),
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 3000, active(T + 3000)), (T + 4500, active(T + 4500)), (T + 8500, quiet(T + 4500, &["Compiling mmuxd"]))]].concat(),
            until: 10000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 16_500, Want::S(Idle, Screen))],
        },
        Case {
            name: "echo_within_300ms_ignored",
            table: table(),
            steps: [appear(), vec![(T + 1300, screen(40, T + 1250, T + 1000, &["$ ls"])), (T + 3000, screen(40, T + 2900, T + 2500, &["output"]))]].concat(),
            until: 0,
            want: vec![APPEARED, (T + 3000, Want::S(Working, Screen))],
        },
        Case {
            name: "small_output_under_16_bytes_ignored",
            table: table(),
            steps: [appear(), vec![(T + 1000, screen(15, T + 1000, 0, &["x"]))]].concat(),
            until: 1000,
            want: vec![APPEARED],
        },
        Case {
            name: "done_input_idle_whatever_the_tier",
            table: table(),
            steps: vec![(T + 10, osc(Done)), (T + 1000, input())],
            until: 1000,
            want: vec![(T + 10, Want::S(Done, Osc)), (T + 1000, Want::S(Idle, Osc))],
        },
        Case {
            name: "input_leaves_working_and_blocked",
            table: table(),
            steps: vec![(T + 10, osc(Working)), (T + 1000, input()), (T + 2000, osc(Blocked)), (T + 3000, input())],
            until: 1000,
            want: vec![(T + 10, Want::S(Working, Osc)), (T + 2000, Want::S(Blocked, Osc))],
        },
        Case {
            name: "ten_flips_in_200ms_coalesce_to_one_change",
            table: table(),
            steps: [vec![(T + 10, osc(Idle))], flips(T + 1000, None)].concat(),
            until: 1000,
            // First flip leads (nothing emitted for 990 ms); the other 9 coalesce
            // into the latest (idle), flushed by the first tick ≥ 250 ms later.
            want: vec![(T + 10, Want::S(Idle, Osc)), (T + 1000, Want::S(Working, Osc)), (T + 1250, Want::S(Idle, Osc))],
        },
        Case {
            name: "blocked_in_the_middle_of_flips_emits_at_once",
            table: table(),
            steps: [vec![(T + 10, osc(Idle))], flips(T + 1000, Some(Blocked))].concat(),
            until: 1000,
            want: vec![(T + 10, Want::S(Idle, Osc)), (T + 1000, Want::S(Working, Osc)), (T + 1080, Want::S(Blocked, Osc)), (T + 1500, Want::S(Idle, Osc))],
        },
        Case {
            name: "heuristics_off_screen_ignored",
            table: no_heur,
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 5000, quiet(T + 1000, &["(y/n)"]))]].concat(),
            until: 3000,
            want: vec![APPEARED],
        },
        Case {
            name: "pid_change_resets_tiers",
            table: table(),
            steps: [appear(), vec![(T + 1000, osc(Blocked)), (T + 2000, claude(2)), (T + 3000, active(T + 3000))]].concat(),
            until: 0,
            want: vec![APPEARED, (T + 1000, Want::S(Blocked, Osc)), (T + 2000, Want::S(Idle, Process)), (T + 3000, Want::S(Working, Screen))],
        },
        Case {
            name: "osc_agent_without_a_process_stays",
            table: table(),
            steps: vec![(T + 10, osc(Working)), (T + 1000, none()), (T + 3000, none())],
            until: 5000,
            want: vec![(T + 10, Want::S(Working, Osc))],
        },
        Case {
            name: "osc_agent_goes_when_its_process_leaves",
            table: table(),
            steps: vec![(T + 10, osc(Working)), (T + 1000, claude(9)), (T + 2000, none()), (T + 2500, none())],
            until: 3000,
            want: vec![(T + 10, Want::S(Working, Osc)), (T + 3000, Want::Gone)],
        },
        Case {
            name: "pane_removed_goes_at_once",
            table: table(),
            steps: vec![(T + 10, osc(Working)), (T + 60, Step::Remove)],
            until: 1000,
            want: vec![(T + 10, Want::S(Working, Osc)), (T + 60, Want::Gone)],
        },
        Case { name: "disabled_table_ignores_processes", table: disabled, steps: appear(), until: 3000, want: vec![] },
    ]
}

#[test]
fn table_driven_cases() {
    let cases = cases();
    assert!(cases.len() >= 15);
    let mut failed = Vec::new();
    for c in cases {
        let got = summarize(&run(c.table, c.steps, c.until));
        if got != c.want {
            failed.push(format!("{}:\n  want {:?}\n  got  {:?}", c.name, c.want, got));
        } else {
            println!("ok {}", c.name);
        }
    }
    assert!(failed.is_empty(), "{} case(s) failed:\n{}", failed.len(), failed.join("\n"));
}

#[test]
fn prev_tracks_the_last_emitted_state_and_gone_carries_the_agent() {
    let steps = vec![(T + 10, osc(Working)), (T + 20, osc(Idle)), (T + 30, osc(Blocked)), (T + 40, ended())];
    let got = run(table(), steps, 0);
    let prevs: Vec<_> = got.iter().map(|(_, c)| (c.prev, c.gone)).collect();
    // working at once, idle pending then superseded by blocked (at once), gone.
    assert_eq!(prevs, vec![(None, false), (Some(Working), false), (Some(Blocked), true)]);
    let gone = &got[2].1;
    assert_eq!((gone.agent.app.as_str(), gone.agent.state), ("claude", Blocked));
}

#[test]
fn report_detail_kept_and_default_app_is_agent() {
    let mut e = Engine::new(table());
    let c = e.observe(P, Obs::Report { state: Some(Blocked), ended: false, app: None, detail: Some("permission: Bash".into()) }, T).expect("created");
    assert_eq!((c.agent.app.as_str(), c.agent.detail.as_deref(), c.agent.source), ("agent", Some("permission: Bash"), Hook));
    // Osc outranks the hook from now on; a later hook neither changes state nor detail.
    e.observe(P, Obs::Osc { state: Working, app: Some("codex".into()) }, T + 1000);
    assert!(e.observe(P, Obs::Report { state: Some(Idle), ended: false, app: None, detail: Some("x".into()) }, T + 2000).is_none());
    let a = e.get(P).expect("agent");
    assert_eq!((a.app.as_str(), a.state, a.detail.as_deref()), ("codex", Working, Some("permission: Bash")));
    assert_eq!(e.agents().count(), 1);
}

/// OSC through `ssh box` (or a tmux client): the agent is created while an
/// unmatched program (pid 42) is in front, and goes `gone_ms` after that program
/// leaves the front, not never. A pane whose shell was in front when the OSC came
/// (no anchor) keeps the old rule: it stays until ended.
#[test]
fn osc_agent_behind_ssh_goes_when_ssh_leaves() {
    let ssh = |t| (t, proc_(None, 42));
    let shell = |t| (t, Step::O(Obs::Process { app: None, pid: None, parents: Vec::new() }));
    let steps = vec![ssh(T), (T + 100, osc(Working)), ssh(T + 1000), ssh(T + 2000), shell(T + 3000), shell(T + 4000), shell(T + 5000)];
    assert_eq!(summarize(&run(table(), steps, 0)), vec![(T + 100, Want::S(Working, Osc)), (T + 4000, Want::Gone)]);
    // the OSC comes after a few ticks with no agent (the pane state must remember what is in front)
    let steps = vec![ssh(T), ssh(T + 400), (T + 1100, osc(Working)), shell(T + 2000), shell(T + 3000)];
    assert_eq!(summarize(&run(table(), steps, 0)), vec![(T + 1100, Want::S(Working, Osc)), (T + 3000, Want::Gone)]);
    // still in front: stays (and back in front within gone_ms: stays)
    let steps = vec![ssh(T), (T + 100, osc(Working)), shell(T + 1000), ssh(T + 1500), ssh(T + 3000), ssh(T + 6000)];
    assert_eq!(summarize(&run(table(), steps, 0)), vec![(T + 100, Want::S(Working, Osc))]);
    // no anchor: the shell was in front
    let steps = vec![shell(T), (T + 100, osc(Working)), (T + 1000, proc_(None, 7)), shell(T + 2000), shell(T + 9000)];
    assert_eq!(summarize(&run(table(), steps, 0)), vec![(T + 100, Want::S(Working, Osc))]);
}

/// A second agent behind the same ssh after the first one's SessionEnd (`ended=1`)
/// is anchored to ssh too, also when its OSC comes before the next scan.
#[test]
fn osc_agent_after_an_ended_one_is_anchored_too() {
    let ssh = |t| (t, proc_(None, 42));
    let shell = |t| (t, Step::O(Obs::Process { app: None, pid: None, parents: Vec::new() }));
    let mut steps = vec![ssh(T), (T + 100, osc(Working)), ssh(T + 200), (T + 300, ended())];
    for i in 0..10 {
        steps.push(ssh(T + 400 + i * 200));
    }
    steps.extend([(T + 2500, osc(Idle)), ssh(T + 2600), shell(T + 3000), shell(T + 4200)]);
    let got = summarize(&run(table(), steps, 0));
    assert_eq!(got.last(), Some(&(T + 4000, Want::Gone)), "{got:?}");
    // the next agent's OSC comes before the next scan after the first one ended: still anchored
    let steps = vec![ssh(T), (T + 100, osc(Working)), ssh(T + 200), (T + 300, ended()), (T + 320, osc(Idle)), shell(T + 600), shell(T + 1700)];
    let got = summarize(&run(table(), steps, 0));
    assert_eq!(got.last(), Some(&(T + 1700, Want::Gone)), "{got:?}");
}

// ---- found with the real CLIs (scripts/agents-real.sh) ----------------------------------

fn interrupt() -> Step { Step::O(Obs::Interrupt) }

/// Gemini CLI's auth dialog and Claude Code's onboarding screens: drawn (working), then a
/// quiet screen no pattern knows. A draw (< min_work_ms of output) is idle after quiet_ms;
/// real work after QUIET_IDLE × quiet_ms (4 s × 3) of quiet. Never `done`.
#[test]
fn quiet_screen_with_no_pattern_goes_idle() {
    let dialog = ["│   ● 2. Use Gemini API Key   │", "│   (Use Enter to select)   │"];
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 5000, quiet(T + 1000, &dialog)));
    let got = summarize(&run(table(), steps, 20_000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Idle, Screen))], "a draw");
    let mut steps = appear();
    for t in [1000, 2500, 4000, 5000] {
        steps.push((T + t, active(T + t)));
    }
    steps.push((T + 9000, quiet(T + 5000, &dialog)));
    let got = summarize(&run(table(), steps, 20_000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 17_000, Want::S(Idle, Screen))], "after 4 s of work");
}

/// Claude Code's "Do you want to use this API key?" answered: the redraw is short or echo,
/// so no working; the next quiet sample shows the prompt line, no pattern → idle.
#[test]
fn screen_blocked_goes_idle_when_the_prompt_leaves() {
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 5000, quiet(T + 1000, &["Do you want to use this API key? (y/n)"])));
    steps.push((T + 8000, input()));
    steps.push((T + 10_100, screen(0, T + 8100, T + 8000, &["❯", "⏸ manual mode on · ? for shortcuts"])));
    let got = summarize(&run(table(), steps, 3000));
    // quiet_ms after the answer (keys at +8000): idle at the first tick after +12_000
    let idle = got.last().map(|w| w.0).unwrap_or_default();
    assert_eq!(got[..3], [APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen))]);
    assert!(got.last().is_some_and(|w| w.1 == Want::S(Idle, Screen)) && (T + 12_000..=T + 13_000).contains(&idle), "{got:?}");
}

/// Real Gemini CLI: Enter on its boxed "Allow execution" prompt redraws inside the echo window
/// (that output doesn't count), so the pane still looks quiet with the prompt gone; its spinner
/// starts ~300 ms later. Answering is not idle: blocked → working, nothing in between.
#[test]
fn answering_a_screen_prompt_is_not_idle_before_the_work_resumes() {
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 5000, quiet(T + 1000, &["│ Allow execution of [Shell]? (y/n) │", "│ ● 1. Allow once │"])));
    steps.push((T + 8000, input()));
    steps.push((T + 8200, screen(0, T + 8100, T + 8000, &["│ ✓ Shell touch /tmp/x │"])));
    steps.push((T + 9000, active(T + 9000)));
    let got = summarize(&run(table(), steps, 1000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen)), (T + 9000, Want::S(Working, Screen))]);
}

/// Claude Code with hooks: Esc rejects a permission prompt or interrupts a turn and no hook
/// runs (Stop doesn't on interrupts). The quiet screen after it, without a prompt, is idle.
#[test]
fn interrupt_then_quiet_screen_without_prompt_is_idle_for_hooks_and_osc() {
    for (src, step) in [(Hook, hook as fn(AgentState) -> Step), (Osc, osc)] {
        for from in [Working, Blocked] {
            let steps = vec![
                (T + 10, step(from)),
                (T + 2000, input()),
                (T + 2000, interrupt()),
                (T + 6200, screen(0, T + 2200, T + 2000, &["● Bash(touch /tmp/x)", "⎿  Interrupted · What should Claude do instead?", "❯"])),
            ];
            let got = summarize(&run(table(), steps, 1000));
            assert_eq!(got, vec![(T + 10, Want::S(from, src)), (T + 6200, Want::S(Idle, src))], "{src:?} {from:?}");
        }
    }
}

#[test]
fn interrupt_needs_a_quiet_screen_without_a_prompt_after_it() {
    // still a prompt on screen (Esc only closed a menu): stays blocked
    let got = summarize(&run(table(), vec![(T + 10, hook(Blocked)), (T + 2000, interrupt()), (T + 6200, screen(0, T + 2200, T + 2000, &["Continue? (y/n)"]))], 1000));
    assert_eq!(got, vec![(T + 10, Want::S(Blocked, Hook))]);
    // no interrupt: a quiet hook-working screen is the hook's business (precedence)
    let got = summarize(&run(table(), vec![(T + 10, hook(Working)), (T + 6200, screen(0, T + 2200, T + 2000, &["❯"]))], 20_000));
    assert_eq!(got, vec![(T + 10, Want::S(Working, Hook))]);
    // a report after the interrupt settles it (the agent went on): the screen doesn't
    let steps = vec![(T + 10, hook(Working)), (T + 2000, interrupt()), (T + 2100, hook(Working)), (T + 6200, screen(0, T + 2200, T + 2000, &["❯"]))];
    assert_eq!(summarize(&run(table(), steps, 1000)), vec![(T + 10, Want::S(Working, Hook))]);
    // a screen sampled before the interrupt doesn't count
    let steps = vec![(T + 10, hook(Working)), (T + 9000, interrupt()), (T + 9100, screen(0, T + 2200, T + 2000, &["❯"]))];
    assert_eq!(summarize(&run(table(), steps, 1000)), vec![(T + 10, Want::S(Working, Hook))]);
    // an interrupt in an idle pane is nothing
    let steps = vec![(T + 10, hook(Idle)), (T + 2000, interrupt()), (T + 6200, screen(0, T + 2200, T + 2000, &["❯"]))];
    assert_eq!(summarize(&run(table(), steps, 1000)), vec![(T + 10, Want::S(Idle, Hook))]);
}

/// Real Claude Code 2.1, screen only: at a permission prompt it blinks the waiting tool's `●`
/// (64 B every 600 ms), so the pane is never quiet. A trickle with a prompt on screen is
/// blocked; real output (a spinner, 400+ B/s) with the same tail is still working.
#[test]
fn a_trickle_with_a_prompt_on_screen_is_blocked() {
    let prompt = ["● Creating file 1", "Do you want to proceed? (y/n)", "❯ 1. Yes"];
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    for (i, t) in (3000..9000).step_by(2000).enumerate() {
        steps.push((T + t, screen(130 + i as u64, T + t - 100, 0, &prompt)));
    }
    let got = summarize(&run(table(), steps, 1000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 3000, Want::S(Blocked, Screen))]);
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 3000, screen(1500, T + 2900, 0, &prompt)));
    let got = summarize(&run(table(), steps, 1000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen))], "a spinner is work");
    // Claude Code's spinner in a 100×30 pane: 199–209 B/s (rates.py), here 200 B/s over the
    // 2 s window with a prompt line still in the tail: work, not a blink (≤ 110 B/s)
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 3000, screen(400, T + 2900, 0, &prompt)));
    let got = summarize(&run(table(), steps, 1000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen))], "the slowest real spinner is work");
}

/// Real Claude Code, screen only: at a permission prompt it sometimes redraws more than a
/// blink (a burst above the trickle rate) with the prompt still on screen. No key was sent:
/// still blocked (it went working, cutting the needs-you short of heuristic_confirm_ms).
/// After the answer the same burst is work.
#[test]
fn a_burst_under_an_unanswered_screen_prompt_stays_blocked() {
    let prompt = ["● Bash(touch /tmp/x)", "Do you want to proceed? (y/n)", "❯ 1. Yes"];
    let mut steps = appear();
    steps.push((T + 1000, active(T + 1000)));
    steps.push((T + 5000, quiet(T + 1000, &prompt)));
    steps.push((T + 7000, screen(1500, T + 6900, 0, &prompt)));
    steps.push((T + 9000, screen(1500, T + 8900, 0, &prompt)));
    steps.push((T + 10_000, input()));
    steps.push((T + 11_000, screen(1500, T + 10_900, T + 10_000, &["⠋ Running…"])));
    let got = summarize(&run(table(), steps, 1000));
    assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen)), (T + 11_000, Want::S(Working, Screen))]);
}

// ---- known UIs on the screen (agents::fingerprint; screens of the real CLIs) -------------

const RULE: &str = "────────────────────────────────────────────────────────────────────────────────";

fn claude_tail(footer: &str, above: &str) -> Vec<String> { vec![above.into(), RULE.into(), "❯".into(), RULE.into(), format!("  ⏸ manual mode on · {footer}")] }
fn gemini_tail(spinner: &str) -> Vec<String> {
    vec![spinner.into(), "▄".repeat(80), " >   Type your message or @path/to/file".into(), "▀".repeat(80), " ~/work   no sandbox   Auto".into()]
}
fn scr(bytes: u64, last_out: u64, tail: &[String]) -> Step { Step::O(Obs::Screen { output_bytes: bytes, last_output_ms: last_out, last_input_ms: 0, tail: tail.to_vec() }) }
fn real_table() -> AgentTable { mmux_proto::agents_match::default_table() }

/// Screen-only Claude Code / Gemini CLI: real work (≥ min_work_ms, its working indicator on
/// screen), then a quiet screen with the prompt box back and no indicator → done (once). A
/// short draw or an Esc during the work → idle. Without the fingerprint: idle, never done.
#[test]
fn known_ui_ready_after_real_work_is_done() {
    let claude_work = claude_tail("esc to interrupt", "✽ Finagling…");
    let claude_ready = claude_tail("? for shortcuts", "● Done: created the files.");
    let gemini_work = gemini_tail(" ⠴ Thinking... (esc to cancel, 0s)");
    let gemini_ready = gemini_tail("✦ Done: created the files.");
    for (app, work, ready) in [("claude", &claude_work, &claude_ready), ("gemini", &gemini_work, &gemini_ready)] {
        let appear = vec![(T, proc_(Some(app), 1)), (T + 500, proc_(Some(app), 1))];
        let mut steps = appear.clone();
        for t in [1000, 2500, 4000, 5000] {
            steps.push((T + t, scr(600, T + t, work)));
        }
        steps.push((T + 9000, scr(0, T + 5000, ready)));
        steps.push((T + 12_000, scr(0, T + 5000, ready)));
        let got = summarize(&run(real_table(), steps.clone(), 20_000));
        assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 9000, Want::S(Done, Screen))], "{app}: done once");
        // opted out: the old rule (no pattern → idle after QUIET_IDLE × quiet_ms, never done)
        let mut t = real_table();
        t.programs.get_mut(app).unwrap().fingerprint = Some(false);
        let got = summarize(&run(t, steps, 20_000));
        assert_eq!(got, vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 17_000, Want::S(Idle, Screen))], "{app}: opted out");
        // interrupted (Esc) during the work: idle, not done
        let mut steps = appear.clone();
        for t in [1000, 2500, 4000] {
            steps.push((T + t, scr(600, T + t, work)));
        }
        steps.push((T + 4500, input()));
        steps.push((T + 4500, interrupt()));
        steps.push((T + 9000, scr(0, T + 4000, ready)));
        let got = summarize(&run(real_table(), steps, 20_000));
        assert_eq!(got.last(), Some(&(T + 9000, Want::S(Idle, Screen))), "{app}: interrupted");
        // a blocked dialog on screen wins
        let mut steps = appear;
        for t in [1000, 2500, 4000, 5000] {
            steps.push((T + t, scr(600, T + t, work)));
        }
        let mut dialog = ready.clone();
        dialog.push("Do you want to proceed?".into());
        steps.push((T + 9000, scr(0, T + 5000, &dialog)));
        let got = summarize(&run(real_table(), steps, 20_000));
        assert_eq!(got.last(), Some(&(T + 9000, Want::S(Blocked, Screen))), "{app}: prompt");
    }
}

/// Claude Code redraws its footer ~9 s after launch (and Gemini its clock): output, but the
/// screen shows the prompt box with no working indicator. That is not work (no 4 s
/// "working" on screen-only panes). The same bytes with the indicator are.
#[test]
fn known_ui_redraw_without_working_indicator_is_not_work() {
    let ready = claude_tail("? for shortcuts", " ▝▝   ▝▝   ~/work");
    let mut steps = appear();
    steps.push((T + 9000, scr(900, T + 9000, &ready)));
    steps.push((T + 9300, scr(400, T + 9300, &ready)));
    steps.push((T + 14_000, scr(0, T + 9300, &ready)));
    assert_eq!(summarize(&run(real_table(), steps, 20_000)), vec![APPEARED], "a redraw");
    let work = claude_tail("esc to interrupt", "✽ Finagling…");
    let mut steps = appear();
    steps.push((T + 9000, scr(900, T + 9000, &work)));
    assert_eq!(summarize(&run(real_table(), steps, 0)), vec![APPEARED, (T + 9000, Want::S(Working, Screen))], "work");
}

/// A plain `ssh box` (no hooks there, nothing on its command line): the screen shows Claude
/// Code's UI → the agent is there (source screen), states follow the screen; it goes when its
/// UI has left a quiet screen for QUIET_IDLE-ish × quiet_ms, or when ssh leaves the front.
#[test]
fn ui_seen_behind_ssh_is_present_until_it_leaves() {
    let ssh = |t| (t, proc_(None, 42));
    let shell = |t| (t, Step::O(Obs::Process { app: None, pid: None, parents: Vec::new() }));
    let seen = |t| (t, Step::O(Obs::Seen { app: "claude".into() }));
    let idle = claude_tail("? for shortcuts", " ▝▝   ▝▝   ~/work");
    let work = claude_tail("esc to interrupt", "✽ Finagling…");
    let prompt: Vec<String> = vec!["dev@box:~$ exit".into(), "dev@box:~$".into()];
    let mut steps = vec![ssh(T), seen(T + 100), (T + 100, scr(800, T + 100, &idle)), ssh(T + 1000)];
    for t in [2000, 3500, 5000, 6000] {
        steps.push((T + t, scr(600, T + t, &work)));
    }
    steps.push((T + 10_000, scr(0, T + 6000, &idle)));
    steps.push((T + 11_000, ssh(T + 11_000).1));
    // claude exits on box: the shell prompt, quiet; ssh still in front
    steps.push((T + 20_000, scr(300, T + 20_000, &prompt)));
    steps.push((T + 25_000, scr(0, T + 20_000, &prompt)));
    let got = summarize(&run(real_table(), steps, 20_000));
    assert_eq!(
        got,
        vec![(T + 100, Want::S(Idle, Screen)), (T + 2000, Want::S(Working, Screen)), (T + 10_000, Want::S(Done, Screen)), (T + 37_000, Want::Gone)],
        "UI-found agent"
    );
    // ssh leaves the front: gone after gone_ms
    let steps = vec![ssh(T), seen(T + 100), (T + 100, scr(800, T + 100, &idle)), shell(T + 2000), shell(T + 3000)];
    assert_eq!(summarize(&run(real_table(), steps, 0)), vec![(T + 100, Want::S(Idle, Screen)), (T + 3000, Want::Gone)]);
}

/// Real Claude Code, screen only: the last prompt answered, the tool and the final answer take
/// ~1.5 s, so the next activity note may already show the prompt box back (no spinner). After
/// an answered prompt that output is the turn going on (not a redraw), and the quiet ready
/// screen is done: the turn's work counts from its start, not from the answer.
#[test]
fn work_after_an_answered_prompt_ends_done() {
    let work = claude_tail("esc to interrupt", "✽ Finagling…");
    let ready = claude_tail("? for shortcuts", "● Done: created the files.");
    let mut dialog = work.clone();
    dialog.push("Do you want to proceed?".into());
    let mut steps = appear();
    for t in [1000, 2500] {
        steps.push((T + t, scr(600, T + t, &work)));
    }
    steps.push((T + 7000, scr(0, T + 2500, &dialog)));
    steps.push((T + 10_000, input()));
    steps.push((T + 11_000, Step::O(Obs::Screen { output_bytes: 900, last_output_ms: T + 11_000, last_input_ms: T + 10_000, tail: ready.clone() })));
    steps.push((T + 15_500, Step::O(Obs::Screen { output_bytes: 0, last_output_ms: T + 11_000, last_input_ms: T + 10_000, tail: ready.clone() })));
    let got = summarize(&run(real_table(), steps, 5000));
    assert_eq!(
        got,
        vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 7000, Want::S(Blocked, Screen)), (T + 11_000, Want::S(Working, Screen)), (T + 15_500, Want::S(Done, Screen))]
    );
}
