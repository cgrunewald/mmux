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

fn proc_(app: Option<&str>, pid: u32) -> Step { Step::O(Obs::Process { app: app.map(str::to_owned), pid: Some(pid) }) }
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
            steps: [appear(), vec![(T + 1000, screen(200, T + 1000, 0, &["Allow? (y/n)"]))]].concat(),
            until: 6000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen)), (T + 5000, Want::S(Blocked, Screen))],
        },
        Case {
            name: "screen_quiet_no_pattern_stays_working",
            table: table(),
            steps: [appear(), vec![(T + 1000, active(T + 1000)), (T + 5000, quiet(T + 1000, &["Compiling mmuxd"]))]].concat(),
            until: 10000,
            want: vec![APPEARED, (T + 1000, Want::S(Working, Screen))],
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
