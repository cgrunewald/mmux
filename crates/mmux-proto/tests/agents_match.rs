//! The detection table (CONTRACTS §4): built-ins, argv naming, matching,
//! merging with limits, and screen patterns.

use mmux_proto::{
    agents::{AgentState, AgentTable, ProgramRule, MAX_PATTERNS, MAX_PROGRAMS},
    agents_match::{default_table, match_app, merge, name_of, screen_match, try_merge, unwrap_argv, validate, GENERIC_BLOCKED},
};

fn v(s: &[&str]) -> Vec<String> { s.iter().map(|x| (*x).to_owned()).collect() }

fn table(rules: &[(&str, ProgramRule)]) -> AgentTable {
    AgentTable { programs: rules.iter().map(|(k, r)| ((*k).to_owned(), r.clone())).collect(), ..AgentTable::default() }
}

#[test]
fn builtins_have_every_app_a_label_and_the_generic_patterns() {
    let t = default_table();
    let keys: Vec<&str> = t.programs.keys().map(String::as_str).collect();
    assert_eq!(keys, ["aider", "amp", "antigravity", "claude", "codex", "copilot", "crush", "cursor-agent", "dsh-tui", "gemini", "goose", "grok", "hermes", "kimi", "kiro", "omp", "opencode", "pi", "pig", "qoder"]);
    assert_eq!(t.programs["claude"].label.as_deref(), Some("Claude Code"));
    assert_eq!(t.programs["codex"].label.as_deref(), Some("Codex"));
    for (k, r) in &t.programs {
        assert!(r.enabled && r.label.is_some(), "{k}");
        assert_eq!(r.blocked, v(GENERIC_BLOCKED), "{k}");
        for name in &r.r#match {
            assert_eq!(match_app(&t, &v(&[name])).as_deref(), Some(k.as_str()), "{k} matches its program {name}");
        }
    }
    assert!(t.enabled && t.heuristics);
    validate(&t).unwrap();
}

// ported from mmux-cli hc::proc tests (same behavior)
#[test]
fn names() {
    assert_eq!(name_of(&v(&["/usr/bin/vim", "x"])), "vim");
    assert_eq!(name_of(&v(&["-zsh"])), "zsh");
    assert_eq!(name_of(&v(&["/usr/bin/python3", "-u", "/home/u/.local/bin/hermes", "--tui"])), "hermes");
    assert_eq!(name_of(&v(&["python3.12", "agent.py"])), "agent");
    assert_eq!(name_of(&v(&["node", "/x/cli.mjs"])), "cli");
    assert_eq!(name_of(&v(&["nodemon", "a.js"])), "nodemon");
    assert_eq!(name_of(&v(&["python3"])), "python3");
    assert_eq!(name_of(&v(&["/Library/Frameworks/Python.framework/Versions/3.13/Resources/Python.app/Contents/MacOS/Python", "/x/hermes"])), "hermes");
    assert_eq!(name_of(&[]), "");
}

#[test]
fn wrappers_are_skipped() {
    assert_eq!(unwrap_argv(&v(&["/usr/bin/env", "python3", "/x/bin/hermes"])), v(&["python3", "/x/bin/hermes"]));
    assert_eq!(unwrap_argv(&v(&["env", "-i", "-u", "X", "A=1", "--", "nohup", "--", "claude", "-c"])), v(&["claude", "-c"]));
    assert_eq!(unwrap_argv(&v(&["env", "-C", "/tmp", "vim"])), v(&["vim"]));
    assert_eq!(unwrap_argv(&v(&["env"])), v(&["env"]));
    assert_eq!(unwrap_argv(&v(&["env", "A=1"])), v(&["env", "A=1"]));
    assert_eq!(unwrap_argv(&v(&["vim", "env"])), v(&["vim", "env"]));
}

#[test]
fn match_app_names_interpreters_wrappers_and_argv_rules() {
    let t = default_table();
    assert_eq!(match_app(&t, &v(&["node", "/x/bin/claude"])).as_deref(), Some("claude"));
    assert_eq!(match_app(&t, &v(&["env", "-i", "A=1", "codex"])).as_deref(), Some("codex"));
    assert_eq!(match_app(&t, &v(&["/usr/bin/env", "python3", "/x/bin/hermes"])).as_deref(), Some("hermes"));
    assert_eq!(match_app(&t, &v(&["vim", "claude.md"])), None);
    assert_eq!(match_app(&t, &v(&["-zsh"])), None);
    assert_eq!(match_app(&t, &[]), None);

    // `python3 -m aider`: name_of skips `-m` and names it `aider`, so the built-in matches
    assert_eq!(match_app(&t, &v(&["python3", "-m", "aider"])).as_deref(), Some("aider"));
    // a rule with only argv substrings: all must occur in the joined argv
    let t = table(&[("aider", ProgramRule { argv: v(&["-m aider"]), ..ProgramRule::default() })]);
    assert_eq!(match_app(&t, &v(&["python3", "-m", "aider", "--model", "x"])).as_deref(), Some("aider"));
    assert_eq!(match_app(&t, &v(&["python3", "-m", "http.server"])), None, "argv substring required");
    // match names and argv together
    let t = table(&[("aider", ProgramRule { r#match: v(&["aider"]), argv: v(&["-m aider", "--model"]), ..ProgramRule::default() })]);
    assert_eq!(match_app(&t, &v(&["python3", "-m", "aider", "--model", "x"])).as_deref(), Some("aider"));
    assert_eq!(match_app(&t, &v(&["python3", "-m", "aider"])), None, "every argv substring required");
    assert_eq!(match_app(&t, &v(&["ruby", "-m aider --model"])), None, "match name required (name_of = ruby)");
    // a rule with neither never matches
    assert_eq!(match_app(&table(&[("y", ProgramRule::default())]), &v(&["tool"])), None);
}

#[test]
fn first_enabled_rule_in_key_order_wins() {
    let r = || ProgramRule { r#match: v(&["agent"]), ..ProgramRule::default() };
    let t = table(&[("b", r()), ("a", ProgramRule { enabled: false, ..r() }), ("c", r())]);
    assert_eq!(match_app(&t, &v(&["agent"])).as_deref(), Some("b"));
    let off = AgentTable { enabled: false, ..t };
    assert_eq!(match_app(&off, &v(&["agent"])), None, "disabled table matches nothing");
}

#[test]
fn disabled_goose_never_matches() {
    let over = table(&[("goose", ProgramRule { enabled: false, ..ProgramRule::default() })]);
    let t = merge(&default_table(), &over);
    assert!(!t.programs.contains_key("goose"));
    assert_eq!(match_app(&t, &v(&["goose", "session"])), None);
    // disabled in place (not merged away) is skipped too
    let mut t = default_table();
    t.programs.get_mut("goose").unwrap().enabled = false;
    assert_eq!(match_app(&t, &v(&["/usr/local/bin/goose"])), None);
    assert_eq!(match_app(&t, &v(&["claude"])).as_deref(), Some("claude"));
}

#[test]
fn user_rule_overrides_one_field_and_keeps_the_rest() {
    let over = table(&[
        ("claude", ProgramRule { blocked: v(&["Do you want to proceed?"]), ..ProgramRule::default() }),
        ("my-agent", ProgramRule { r#match: v(&["my-agent"]), label: Some("My Agent".into()), ..ProgramRule::default() }),
    ]);
    let t = merge(&default_table(), &over);
    let c = &t.programs["claude"];
    assert_eq!(c.blocked, v(&["Do you want to proceed?"]), "overridden field");
    assert_eq!(c.r#match, v(&["claude"]), "kept field");
    assert_eq!(c.label.as_deref(), Some("Claude Code"), "kept field");
    assert!(c.enabled);
    assert_eq!(t.programs["codex"], default_table().programs["codex"], "untouched app");
    assert_eq!(match_app(&t, &v(&["my-agent"])).as_deref(), Some("my-agent"));
    assert_eq!(t.programs.len(), 21);

    // three layers: builtin < daemon.toml < configure, still field by field
    let top = table(&[("claude", ProgramRule { label: Some("CC".into()), ..ProgramRule::default() })]);
    let t2 = merge(&t, &top);
    assert_eq!((t2.programs["claude"].label.as_deref(), &t2.programs["claude"].blocked), (Some("CC"), &v(&["Do you want to proceed?"])));
}

#[test]
fn table_scalars_and_timing_merge_field_by_field() {
    let mut over = AgentTable { heuristics: false, ..AgentTable::default() };
    over.timing.quiet_ms = 9000;
    let mut base = default_table();
    base.timing.appear_ms = 700;
    let t = merge(&base, &over);
    assert!(t.enabled && !t.heuristics);
    assert_eq!((t.timing.quiet_ms, t.timing.appear_ms, t.timing.gone_ms), (9000, 700, 1000));
    // a later layer that does not mention heuristics keeps it off
    assert!(!merge(&t, &AgentTable::default()).heuristics);
}

#[test]
fn limits_are_enforced_naming_the_key() {
    let many: Vec<(String, ProgramRule)> =
        (0..=MAX_PROGRAMS).map(|i| (format!("p{i:02}"), ProgramRule { r#match: vec![format!("p{i}")], ..ProgramRule::default() })).collect();
    assert_eq!(many.len(), 65);
    let over = AgentTable { programs: many.into_iter().collect(), ..AgentTable::default() };
    let err = try_merge(&AgentTable::default(), &over).unwrap_err();
    assert!(err.contains("65") && err.contains("p64"), "{err}");
    // 64 is fine
    let mut ok = over.clone();
    ok.programs.remove("p64");
    assert_eq!(try_merge(&AgentTable::default(), &ok).unwrap().programs.len(), 64);
    // the 20 built-ins + 45 new = 65
    let mut ok2 = ok.clone();
    ok2.programs.retain(|k, _| k.as_str() < "p45");
    let err = try_merge(&default_table(), &ok2).unwrap_err();
    assert!(err.contains("65"), "{err}");

    let long = table(&[("claude", ProgramRule { blocked: vec!["x".repeat(129)], ..ProgramRule::default() })]);
    let err = try_merge(&default_table(), &long).unwrap_err();
    assert!(err.contains("programs.claude.blocked") && err.contains("129"), "{err}");
    let lots = table(&[("codex", ProgramRule { idle: (0..=MAX_PATTERNS).map(|i| format!("i{i}")).collect(), ..ProgramRule::default() })]);
    let err = try_merge(&default_table(), &lots).unwrap_err();
    assert!(err.contains("programs.codex.idle") && err.contains("17"), "{err}");
    let empty = table(&[("amp", ProgramRule { working: v(&["^$"]), ..ProgramRule::default() })]);
    assert!(try_merge(&default_table(), &empty).unwrap_err().contains("programs.amp.working"));
}

#[test]
fn anchors_match_line_start_and_end_only() {
    let rule = ProgramRule { blocked: v(&["^Allow"]), idle: v(&["> $"]), ..ProgramRule::default() };
    assert_eq!(screen_match(&rule, &v(&["Allow Bash(ls)?"])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["  Allow Bash(ls)?"])), None, "not at line start");
    assert_eq!(screen_match(&rule, &v(&["Do not Allow"])), None);
    assert_eq!(screen_match(&rule, &v(&["prompt > ", "   "])), Some(AgentState::Idle), "trailing blanks ignored for $");
    assert_eq!(screen_match(&rule, &v(&["a > b"])), None, "not at line end");
    let exact = ProgramRule { working: v(&["^esc to interrupt$"]), ..ProgramRule::default() };
    assert_eq!(screen_match(&exact, &v(&["esc to interrupt"])), Some(AgentState::Working));
    assert_eq!(screen_match(&exact, &v(&["(esc to interrupt)"])), None);
    // plain patterns are case-sensitive substrings
    let plain = ProgramRule { blocked: v(&["(y/n)"]), ..ProgramRule::default() };
    assert_eq!(screen_match(&plain, &v(&["Continue? (y/n)"])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&plain, &v(&["Continue? (Y/N)"])), None);
}

#[test]
fn blocked_wins_over_idle_wins_over_working() {
    let rule = ProgramRule { blocked: v(&["Do you want to"]), idle: v(&["^>"]), working: v(&["thinking"]), ..ProgramRule::default() };
    let tail = v(&["thinking", "Do you want to run ls?", "> "]);
    assert_eq!(screen_match(&rule, &tail), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["thinking", "> "])), Some(AgentState::Idle));
    assert_eq!(screen_match(&rule, &v(&["thinking"])), Some(AgentState::Working));
    assert_eq!(screen_match(&rule, &v(&["nothing"])), None);
    // the built-in generic set
    let claude = &default_table().programs["claude"];
    assert_eq!(screen_match(claude, &v(&["Do you want to make this edit?", " 1. Yes"])), Some(AgentState::Blocked));
}

#[test]
fn only_the_last_screen_lines_non_blank_lines_count() {
    let rule = ProgramRule { blocked: v(&["[Y/n]"]), ..ProgramRule::default() };
    let mut tail = v(&["Proceed? [Y/n]"]);
    tail.extend((0..8).map(|i| format!("line {i}")));
    assert_eq!(screen_match(&rule, &tail), None, "9th line back is out of view");
    // blank lines don't take a slot
    let mut tail = v(&["Proceed? [Y/n]"]);
    for i in 0..7 {
        tail.push(String::new());
        tail.push(format!("line {i}"));
    }
    tail.push("   ".into());
    assert_eq!(screen_match(&rule, &tail), Some(AgentState::Blocked));
}

/// `npm i -g @anthropic-ai/claude-code` (2.x) installs a native binary named
/// `claude.exe` and links `bin/claude` to it: run by its real path (an alias,
/// a launcher, `readlink -f`), argv[0] ends in `claude.exe`.
#[test]
fn exe_suffix_is_not_part_of_the_name() {
    let t = default_table();
    let real = "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe";
    assert_eq!(name_of(&v(&[real])), "claude");
    assert_eq!(match_app(&t, &v(&[real, "--continue"])).as_deref(), Some("claude"));
    assert_eq!(name_of(&v(&["CODEX.EXE"])), "CODEX");
    assert_eq!(name_of(&v(&[".exe"])), ".exe", "nothing before the suffix: kept");
    assert_eq!(match_app(&t, &v(&["vim", "claude.exe"])), None);
}

/// Tester finding: Codex prints "Press enter to …" (lower case), and ordinary prose with "Allow "
/// in the middle of a line ("We Allow cookies") is not a permission prompt.
#[test]
fn generic_blocked_patterns_ignore_case_and_allow_is_at_line_start() {
    let codex = &default_table().programs["codex"];
    for line in ["Press enter to continue", "press ENTER to confirm", "Continue? (Y/N)", "Proceed? [y/N]", "do you want to run this?", "Allow Bash(ls)?", "allow edits to src/?"] {
        assert_eq!(screen_match(codex, &v(&[line])), Some(AgentState::Blocked), "{line:?}");
    }
    for line in ["We Allow cookies on this site", "  Allow Bash(ls)?", "Allowed: 3 files", "This tool will allow you to"] {
        assert_eq!(screen_match(codex, &v(&[line])), None, "{line:?}");
    }
}

/// `(?i)` in front of a pattern ignores ASCII case; it combines with `^` / `$`; without it a pattern is case-sensitive.
#[test]
fn ignore_case_prefix() {
    let rule = ProgramRule { blocked: v(&["(?i)approve?", "(?i)^ok$"]), ..ProgramRule::default() };
    assert_eq!(screen_match(&rule, &v(&["APPROVE? y"])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["Ok  "])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["not ok"])), None);
    let empty = table(&[("amp", ProgramRule { blocked: v(&["(?i)^"]), ..ProgramRule::default() })]);
    assert!(try_merge(&default_table(), &empty).unwrap_err().contains("programs.amp.blocked: empty pattern"));
}

/// `pi`, `omp`, `crush`: generic names a personal script also has. Built in with `screen = false`;
/// a layer can turn it back on (`screen = true`) or off for any app; an unset field inherits.
#[test]
fn generic_names_have_the_screen_heuristic_off() {
    let t = default_table();
    for (k, r) in &t.programs {
        let off = ["pi", "omp", "crush"].contains(&k.as_str());
        assert_eq!((r.screen, r.screen_on()), if off { (Some(false), false) } else { (None, true) }, "{k}");
    }
    let label_only = table(&[("pi", ProgramRule { label: Some("My Pi".into()), ..ProgramRule::default() })]);
    assert!(!merge(&t, &label_only).programs["pi"].screen_on(), "unset inherits off");
    let on = table(&[("pi", ProgramRule { screen: Some(true), ..ProgramRule::default() }), ("gemini", ProgramRule { screen: Some(false), ..ProgramRule::default() })]);
    let m = try_merge(&t, &on).unwrap();
    assert!(m.programs["pi"].screen_on() && !m.programs["gemini"].screen_on());
    // wire (msgpack): absent = None (an older peer's rule), None isn't sent, false round-trips
    use mmux_proto::value::{from_msgpack, to_msgpack};
    #[derive(serde::Serialize)]
    struct Old {
        r#match: Vec<String>,
    }
    let r: ProgramRule = from_msgpack(&to_msgpack(&Old { r#match: v(&["pi"]) }).unwrap()).unwrap();
    assert_eq!((r.screen, r.r#match), (None, v(&["pi"])));
    let short = to_msgpack(&ProgramRule::default()).unwrap();
    assert!(!short.windows(6).any(|w| w == b"screen"), "None isn't sent");
    let back: ProgramRule = from_msgpack(&to_msgpack(&t.programs["pi"]).unwrap()).unwrap();
    assert_eq!(back.screen, Some(false));
}

/// An mmuxd without `caps::AGENTS_ICASE` reads `(?i)` as literal text. The app sends such a host
/// [`for_old_daemon`]: no `(?i)` left, each such pattern as its case variants (as written, lower,
/// UPPER, Capitalized), `^` / `$` kept, deduped; every pattern as written first, then the other
/// spellings, ≤ MAX_PATTERNS per list (lists that lost variants are named).
#[test]
fn ignore_case_becomes_case_variants_for_an_old_daemon() {
    use mmux_proto::agents_match::for_old_daemon;
    let t = table(&[("claude", ProgramRule { blocked: v(&["(?i)approve?", "(?i)^ok$", "Exact"]), idle: v(&["(?i)[Y/n]"]), ..ProgramRule::default() })]);
    let (old, dropped) = for_old_daemon(&t);
    assert!(dropped.is_empty(), "{dropped:?}");
    let r = &old.programs["claude"];
    assert!(r.blocked.iter().chain(&r.idle).all(|p| !p.contains("(?i)")), "{r:?}");
    assert_eq!(r.blocked, v(&["approve?", "^ok$", "Exact", "APPROVE?", "^OK$", "Approve?", "^Ok$"]));
    assert_eq!(r.idle, v(&["[Y/n]", "[y/n]", "[Y/N]"]));
    // literal, case-sensitive matching (what an old daemon does) now finds the usual spellings
    let plain = |p: &str| !p.contains("(?i)");
    assert!(r.blocked.iter().all(|p| plain(p)));
    for line in ["APPROVE? y", "Approve? y", "approve? y", "OK", "ok  ", "Ok"] {
        assert_eq!(screen_match(r, &v(&[line])), Some(AgentState::Blocked), "{line}");
    }
    assert_eq!(screen_match(r, &v(&["exact"])), None, "a pattern without (?i) stays case-sensitive");
    // a full list: variants past the limit are dropped and named
    let full = table(&[("amp", ProgramRule { working: (0..MAX_PATTERNS).map(|i| format!("(?i)w{i}x")).collect(), ..ProgramRule::default() })]);
    let (old, dropped) = for_old_daemon(&full);
    assert_eq!(old.programs["amp"].working, (0..MAX_PATTERNS).map(|i| format!("w{i}x")).collect::<Vec<_>>(), "each pattern as written first");
    assert!(validate(&old).is_ok());
    assert_eq!(dropped, v(&["programs.amp.working"]));
    // a table without (?i) is sent as is
    assert_eq!(for_old_daemon(&default_table_plain()).0, default_table_plain());
}

fn default_table_plain() -> AgentTable { table(&[("x", ProgramRule { blocked: v(&["Allow?"]), ..ProgramRule::default() })]) }

/// Real Gemini CLI 0.72 (scripts/agents-real.sh): its permission prompt is drawn in a box, so
/// the line starts with the frame, not "Allow". A frame doesn't count for `^` / `$`; plain
/// indentation still does (prose continuation lines are indented).
#[test]
fn anchors_skip_a_dialog_frame() {
    let gemini = &default_table().programs["gemini"];
    let prompt = [
        "│ ? Shell  touch /tmp/mmux-real-1                                              │",
        "│ Allow execution of [Shell]?                                                  │",
        "│ ● 1. Allow once                                                              │",
        "╰──────────────────────────────────────────────────────────────────────────────╯",
    ];
    assert_eq!(screen_match(gemini, &v(&prompt)), Some(AgentState::Blocked));
    for line in ["  Allow Bash(ls)?", "│ We allow cookies │", "│ ⎿  allowed │"] {
        assert_eq!(screen_match(gemini, &v(&[line])), None, "{line:?}");
    }
    let rule = ProgramRule { blocked: v(&["^ok$"]), ..ProgramRule::default() };
    assert_eq!(screen_match(&rule, &v(&["  │  ok  │  "])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["| ok |"])), Some(AgentState::Blocked));
    assert_eq!(screen_match(&rule, &v(&["  ok"])), None);
}
