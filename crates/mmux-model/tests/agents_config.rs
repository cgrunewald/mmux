//! `[agents]` in config.toml (harness/agents/CONTRACTS.md §4 "Config", §7, §3 limits).

use mmux_model::agents_config::{AgentsConfig, AlertsConfig};
use mmux_model::config::{parse_config, Diagnostic, Severity};
use mmux_proto::agents::{AgentState, AgentTable, AgentTiming, ProgramRule};

fn parse(text: &str) -> (AgentsConfig, Vec<Diagnostic>) {
    let (c, d) = parse_config("config.toml", text);
    (c.expect("toml parses").agents, d)
}

fn render(d: &[Diagnostic]) -> String {
    d.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("\n")
}

fn errors(d: &[Diagnostic]) -> Vec<&Diagnostic> {
    d.iter().filter(|x| x.is_error()).collect()
}

/// The §4 example, verbatim.
const EXAMPLE: &str = r#"[agents]
enabled = true
heuristics = true                 # source (d); false = only process/OSC/hooks

[agents.alerts]
enabled = true
on = ["blocked", "done"]          # transitions that alert
sound = "blocked"                 # none | blocked | all
dock_badge = "needs"              # needs | needs+done | off
per_pane_ms = 1000                # back in an alerted state within this long of leaving it: flapping, no new alert
burst = 3                         # global: 3 per minute, rest coalesced into one summary
when_focused = false              # alert even if the pane is focused in the key window
heuristic_confirm_ms = 5000       # Screen-sourced states alert only after this long unchanged

[agents.timing]                   # AgentTiming (pushed to daemons)
quiet_ms = 4000

[agents.programs.claude]          # override / extend the built-in table
blocked = ["Do you want to proceed?"]
[agents.programs.my-agent]
match = ["my-agent"]
label = "My Agent"
[agents.programs.goose]
enabled = false
"#;

#[test]
fn contract_example_parses_to_the_expected_struct() {
    let (a, d) = parse(EXAMPLE);
    assert!(d.is_empty(), "{}", render(&d));
    let mut programs = std::collections::BTreeMap::new();
    programs.insert("claude".to_string(), ProgramRule { blocked: vec!["Do you want to proceed?".into()], ..ProgramRule::default() });
    programs.insert(
        "my-agent".to_string(),
        ProgramRule { r#match: vec!["my-agent".into()], label: Some("My Agent".into()), ..ProgramRule::default() },
    );
    programs.insert("goose".to_string(), ProgramRule { enabled: false, ..ProgramRule::default() });
    let want = AgentsConfig {
        enabled: true,
        heuristics: true,
        alerts: AlertsConfig {
            enabled: true,
            on: vec![AgentState::Blocked, AgentState::Done],
            sound: "blocked".into(),
            dock_badge: "needs".into(),
            per_pane_ms: 1_000,
            burst: 3,
            when_focused: false,
            heuristic_confirm_ms: 5_000,
        },
        timing: AgentTiming { quiet_ms: 4000, ..AgentTiming::default() },
        programs: programs.clone(),
    };
    assert_eq!(a, want);
    // the pushed table carries the table part, nothing of alerts
    assert_eq!(a.table(), AgentTable { enabled: true, heuristics: true, programs, timing: a.timing });
}

#[test]
fn empty_file_and_empty_section_are_the_defaults() {
    // Spelled out (not `AgentsConfig::default()`) so a wrong default fails here.
    let want = AgentsConfig {
        enabled: true,
        heuristics: true,
        alerts: AlertsConfig {
            enabled: true,
            on: vec![AgentState::Blocked, AgentState::Done],
            sound: "blocked".into(),
            dock_badge: "needs".into(),
            per_pane_ms: 1_000,
            burst: 3,
            when_focused: false,
            heuristic_confirm_ms: 5_000,
        },
        timing: AgentTiming { appear_ms: 500, gone_ms: 1000, scan_ms: 1000, active_window_ms: 2000, quiet_ms: 4000, min_work_ms: 3000, coalesce_ms: 250 },
        programs: Default::default(),
    };
    for text in ["", "[agents]\n", "[agents]\n[agents.alerts]\n[agents.timing]\n[agents.programs]\n"] {
        let (a, d) = parse(text);
        assert!(d.is_empty(), "{text:?}: {}", render(&d));
        assert_eq!(a, want, "{text:?}");
        let t = a.table();
        assert!(t.enabled && t.heuristics && t.programs.is_empty());
        assert_eq!(t.timing, want.timing);
    }
}

#[test]
fn every_key_overrides_its_default() {
    let (a, d) = parse(
        r#"[agents]
enabled = false
heuristics = false
[agents.alerts]
enabled = false
on = ["working", "idle"]
sound = "all"
dock_badge = "needs+done"
per_pane_ms = 1
burst = 9
when_focused = true
heuristic_confirm_ms = 2
[agents.timing]
appear_ms = 1
gone_ms = 2
scan_ms = 3
active_window_ms = 4
quiet_ms = 5
min_work_ms = 6
coalesce_ms = 7
[agents.programs.aider]
match = "python3"
argv = ["-m aider"]
idle = ["^> "]
working = ["Thinking$"]
[agents.programs.claude]
fingerprint = false
"#,
    );
    assert!(d.is_empty(), "{}", render(&d));
    assert!(!a.enabled && !a.heuristics);
    assert_eq!(
        a.alerts,
        AlertsConfig {
            enabled: false,
            on: vec![AgentState::Working, AgentState::Idle],
            sound: "all".into(),
            dock_badge: "needs+done".into(),
            per_pane_ms: 1,
            burst: 9,
            when_focused: true,
            heuristic_confirm_ms: 2,
        }
    );
    assert_eq!(a.timing, AgentTiming { appear_ms: 1, gone_ms: 2, scan_ms: 3, active_window_ms: 4, quiet_ms: 5, min_work_ms: 6, coalesce_ms: 7 });
    let r = &a.programs["aider"];
    assert_eq!(r.r#match, vec!["python3"]);
    assert_eq!(r.argv, vec!["-m aider"]);
    assert_eq!(r.idle, vec!["^> "]);
    assert_eq!(r.working, vec!["Thinking$"]);
    assert_eq!(a.programs["claude"].fingerprint, Some(false));
    assert_eq!(a.programs["aider"].fingerprint, None);
    let t = a.table();
    assert!(!t.enabled && !t.heuristics);
    assert_eq!(t.timing.coalesce_ms, 7);
}

#[test]
fn bad_sound_is_an_error_at_its_line_and_the_default_stays() {
    let (a, d) = parse("[agents]\n[agents.alerts]\nburst = 5\nsound = \"loud\"\n");
    let e = errors(&d);
    assert_eq!(e.len(), 1, "{}", render(&d));
    assert_eq!(e[0].severity, Severity::Error);
    assert_eq!((e[0].loc.file.as_str(), e[0].loc.line, e[0].loc.col), ("config.toml", 4, 9), "{}", render(&d));
    assert!(e[0].message.contains("sound") && e[0].message.contains("loud") && e[0].message.contains("none|blocked|all"), "{}", e[0]);
    assert_eq!(a.alerts.sound, "blocked");
    // the rest of the section still applies
    assert_eq!(a.alerts.burst, 5);
}

#[test]
fn bad_types_and_enums_error_and_keep_defaults() {
    let (a, d) = parse(
        r#"[agents]
enabled = "yes"
[agents.alerts]
dock_badge = "always"
per_pane_ms = -1
burst = 99999999999
on = ["blocked", "angry"]
[agents.timing]
quiet_ms = "4s"
"#,
    );
    let e = errors(&d);
    let lines: Vec<usize> = e.iter().map(|x| x.loc.line).collect();
    assert_eq!(lines, vec![2, 4, 5, 6, 7, 9], "{}", render(&d));
    assert!(e[5].message.contains("agents.timing.quiet_ms"), "{}", e[5]);
    assert!(e[4].message.contains("angry"), "{}", e[4]);
    assert_eq!(a, AgentsConfig::default());
}

#[test]
fn program_match_of_the_wrong_type_is_an_error() {
    let (a, d) = parse("[agents.programs.x]\nmatch = 3\nlabel = \"X\"\n");
    let e = errors(&d);
    assert_eq!(e.len(), 1, "{}", render(&d));
    assert_eq!(e[0].loc.line, 2);
    assert!(e[0].message.contains("agents.programs.x.match"), "{}", e[0]);
    // the rule still exists with its other keys; match keeps its default
    assert!(a.programs["x"].r#match.is_empty());
    assert_eq!(a.programs["x"].label.as_deref(), Some("X"));

    let (_, d) = parse("[agents.programs.x]\nmatch = [\"a\", 1]\n");
    assert_eq!(errors(&d).len(), 1, "{}", render(&d));
    let (_, d) = parse("[agents.programs]\nx = 3\n");
    assert!(errors(&d)[0].message.contains("[agents.programs.x] must be a table"), "{}", render(&d));
}

#[test]
fn unknown_keys_and_tables_warn_with_line_and_col() {
    let (a, d) = parse("[agents]\nenabled = false\n\n[agents.alertz]\nsound = \"all\"\n[agents.programs.x]\nmatches = [\"x\"]\n[agents.timing]\nquiet = 1\n");
    assert!(errors(&d).is_empty(), "{}", render(&d));
    let w: Vec<String> = d.iter().map(|x| format!("{}:{} {}", x.loc.line, x.loc.col, x.message)).collect();
    assert_eq!(
        w,
        vec![
            "4:9 unknown key `agents.alertz`".to_string(),
            "7:1 unknown key `agents.programs.x.matches`".to_string(),
            "9:1 unknown key `agents.timing.quiet`".to_string(),
        ]
    );
    assert!(d.iter().all(|x| x.severity == Severity::Warning));
    // known keys around them still apply
    assert!(!a.enabled);
}

#[test]
fn seventeen_patterns_is_an_error_naming_the_list() {
    let pats: Vec<String> = (0..17).map(|i| format!("\"p{i}\"")).collect();
    let text = format!("[agents.programs.claude]\nidle = [\"ok\"]\nblocked = [{}]\n", pats.join(", "));
    let (a, d) = parse(&text);
    let e = errors(&d);
    assert_eq!(e.len(), 1, "{}", render(&d));
    assert_eq!(e[0].loc.line, 3);
    assert!(e[0].message.contains("agents.programs.claude.blocked") && e[0].message.contains("17"), "{}", e[0]);
    assert!(a.programs["claude"].blocked.is_empty());
    assert_eq!(a.programs["claude"].idle, vec!["ok"]);

    // 16 is fine
    let text = format!("[agents.programs.claude]\nblocked = [{}]\n", pats[..16].join(", "));
    let (a, d) = parse(&text);
    assert!(d.is_empty(), "{}", render(&d));
    assert_eq!(a.programs["claude"].blocked.len(), 16);
}

#[test]
fn pattern_and_program_limits() {
    let long = "x".repeat(129);
    let ok = "y".repeat(128);
    let (a, d) = parse(&format!("[agents.programs.a]\nworking = [\"{ok}\"]\nidle = [\"{long}\"]\nargv = [\"\"]\n"));
    let e = errors(&d);
    assert_eq!(e.len(), 2, "{}", render(&d));
    assert!(e[0].message.contains("129 bytes") && e[0].loc.line == 3, "{}", e[0]);
    assert!(e[1].message.contains("empty pattern") && e[1].loc.line == 4, "{}", e[1]);
    assert_eq!(a.programs["a"].working, vec![ok]);
    assert!(a.programs["a"].idle.is_empty());

    let mut text = String::from("[agents.programs]\n");
    for i in 0..65 {
        text.push_str(&format!("p{i:02} = {{ match = [\"p{i}\"] }}\n"));
    }
    let (a, d) = parse(&text);
    let e = errors(&d);
    assert_eq!(e.len(), 1, "{}", render(&d));
    assert!(e[0].message.contains("65 programs") && e[0].message.contains("64"), "{}", e[0]);
    assert_eq!(a.programs.len(), 64);
    assert!(!a.programs.contains_key("p64"));
}

#[test]
fn whole_config_still_loads_around_agent_errors() {
    let (c, d) = parse_config("config.toml", "[agents]\nheuristics = 1\n[ui]\nsidebar_position = \"right\"\n");
    let c = c.unwrap();
    assert_eq!(errors(&d).len(), 1, "{}", render(&d));
    assert!(c.agents.heuristics);
    assert!(c.ui_set.iter().any(|k| k == "sidebar_position"));
}

/// `screen = false|true` per program (presence only / back on); `(?i)` patterns; a pattern that is
/// only markers (`^`, `(?i)$`) is empty here as it is in the daemon's `validate`.
#[test]
fn program_screen_flag_and_pattern_markers() {
    let (a, d) = parse("[agents.programs.pi]\nscreen = true\n[agents.programs.my-pi]\nmatch = [\"pi2\"]\nscreen = false\nblocked = [\"(?i)press enter\"]\n");
    assert!(d.is_empty(), "{}", render(&d));
    assert_eq!(a.programs["pi"].screen, Some(true));
    assert_eq!((a.programs["my-pi"].screen, a.programs["my-pi"].blocked.clone()), (Some(false), vec!["(?i)press enter".to_string()]));
    let merged = mmux_proto::agents_match::try_merge(&mmux_proto::agents_match::default_table(), &a.table()).unwrap();
    assert!(merged.programs["pi"].screen_on() && !merged.programs["my-pi"].screen_on());
    assert!(!merged.programs["omp"].screen_on(), "built-in off stays off");

    let (a, d) = parse("[agents.programs.x]\nmatch = [\"x\"]\nscreen = \"no\"\nidle = [\"^\", \"(?i)$\", \"ok\"]\n");
    let e = errors(&d);
    assert_eq!(e.len(), 3, "{}", render(&d));
    assert!(e[0].message.contains("agents.programs.x.screen") && e[0].loc.line == 3, "{}", e[0]);
    assert!(e[1].message.contains("empty pattern") && e[2].message.contains("empty pattern"), "{}", render(&d));
    assert_eq!((a.programs["x"].screen, a.programs["x"].idle.is_empty()), (None, true));
}
