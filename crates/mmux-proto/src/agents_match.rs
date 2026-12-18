//! The agent detection table (CONTRACTS §4): built-in programs, merging
//! tables, naming a program from its argv, and matching screen patterns.
//! Pure functions; the daemon (scan), the app (legacy daemons) and the CLI
//! share them.

use crate::agents::{AgentState, AgentTable, AgentTiming, ProgramRule, MAX_PATTERN, MAX_PATTERNS, MAX_PROGRAMS, SCREEN_LINES};

/// Generic "needs you" screen patterns every built-in app gets (CONTRACTS §4.2),
/// all ignoring case (Codex prints "Press enter"); `Allow ` only at a line's
/// start, so prose that says "allow" isn't a prompt. App-specific strings are
/// added only when confirmed from public docs.
pub const GENERIC_BLOCKED: &[&str] = &["(?i)(y/n)", "(?i)[Y/n]", "(?i)Do you want to", "(?i)^Allow ", "(?i)Press Enter", "(?i)Enter to confirm"];

/// Pattern prefix: ignore ASCII case.
pub const IGNORE_CASE: &str = "(?i)";

/// Built-in apps whose program names personal scripts also use: no screen
/// heuristic ([`ProgramRule::screen`] = false), presence only unless OSC / hooks speak.
pub const NO_SCREEN: &[&str] = &["crush", "omp", "pi"];

/// Built-in apps: (table key, program names, label).
const BUILTINS: &[(&str, &[&str], &str)] = &[
    ("aider", &["aider"], "Aider"),
    ("amp", &["amp"], "Amp"),
    ("antigravity", &["agy"], "Antigravity"),
    ("claude", &["claude"], "Claude Code"),
    ("codex", &["codex"], "Codex"),
    ("copilot", &["copilot", "github-copilot"], "Copilot"),
    ("crush", &["crush"], "Crush"),
    ("cursor-agent", &["cursor-agent"], "Cursor Agent"),
    ("dsh-tui", &["dsh-tui"], "DeepSeek Harness"),
    ("gemini", &["gemini"], "Gemini CLI"),
    ("goose", &["goose"], "Goose"),
    ("grok", &["grok", "grok-build"], "Grok"),
    ("hermes", &["hermes"], "Hermes"),
    ("kimi", &["kimi", "kimi-code", "kimicodecli"], "Kimi"),
    ("kiro", &["kiro-cli"], "Kiro"),
    ("omp", &["omp", "oh-my-pi"], "oh-my-pi"),
    ("opencode", &["opencode"], "OpenCode"),
    ("pi", &["pi"], "Pi"),
    ("pig", &["pig"], "PiG"),
    ("qoder", &["qodercli"], "Qoder"),
];

fn strings(s: &[&str]) -> Vec<String> { s.iter().map(|x| (*x).to_owned()).collect() }

/// The built-in table: every entry of [`BUILTINS`] (the agents herdr's
/// programs.json lists, plus aider and hermes), each with the generic blocked
/// screen patterns; [`NO_SCREEN`] apps with the screen heuristic off.
pub fn default_table() -> AgentTable {
    let programs = BUILTINS
        .iter()
        .map(|(key, names, label)| {
            let screen = NO_SCREEN.contains(key).then_some(false);
            let rule = ProgramRule { r#match: strings(names), label: Some((*label).to_owned()), blocked: strings(GENERIC_BLOCKED), screen, ..ProgramRule::default() };
            ((*key).to_owned(), rule)
        })
        .collect();
    AgentTable { programs, ..AgentTable::default() }
}

/// `over` on top of `base`, per app key, field by field; an app with
/// `enabled = false` in `over` is removed.
///
/// A field counts as set in `over` when it differs from its default: a
/// non-empty list, a `Some` label or `screen`, a non-default timing value,
/// `enabled` / `heuristics` = false (so any layer can turn them off; `screen`
/// both ways). An app only in
/// `over` is added as is. Limits are not checked here: see [`try_merge`].
pub fn merge(base: &AgentTable, over: &AgentTable) -> AgentTable {
    let mut out = base.clone();
    out.enabled = base.enabled && over.enabled;
    out.heuristics = base.heuristics && over.heuristics;
    out.timing = merge_timing(&base.timing, &over.timing);
    for (key, o) in &over.programs {
        if !o.enabled {
            out.programs.remove(key);
            continue;
        }
        match out.programs.get_mut(key) {
            Some(r) => merge_rule(r, o),
            None => {
                out.programs.insert(key.clone(), o.clone());
            }
        }
    }
    out
}

/// [`merge`], then [`validate`] the result.
pub fn try_merge(base: &AgentTable, over: &AgentTable) -> Result<AgentTable, String> {
    let t = merge(base, over);
    validate(&t)?;
    Ok(t)
}

fn merge_rule(r: &mut ProgramRule, o: &ProgramRule) {
    r.enabled = true;
    for (dst, src) in [(&mut r.r#match, &o.r#match), (&mut r.argv, &o.argv), (&mut r.blocked, &o.blocked), (&mut r.idle, &o.idle), (&mut r.working, &o.working)] {
        if !src.is_empty() {
            dst.clone_from(src);
        }
    }
    if o.label.is_some() {
        r.label.clone_from(&o.label);
    }
    if o.screen.is_some() {
        r.screen = o.screen;
    }
    if o.fingerprint.is_some() {
        r.fingerprint = o.fingerprint;
    }
}

fn merge_timing(b: &AgentTiming, o: &AgentTiming) -> AgentTiming {
    let d = AgentTiming::default();
    let pick = |b: u64, o: u64, d: u64| if o != d { o } else { b };
    AgentTiming {
        appear_ms: pick(b.appear_ms, o.appear_ms, d.appear_ms),
        gone_ms: pick(b.gone_ms, o.gone_ms, d.gone_ms),
        scan_ms: pick(b.scan_ms, o.scan_ms, d.scan_ms),
        active_window_ms: pick(b.active_window_ms, o.active_window_ms, d.active_window_ms),
        quiet_ms: pick(b.quiet_ms, o.quiet_ms, d.quiet_ms),
        min_work_ms: pick(b.min_work_ms, o.min_work_ms, d.min_work_ms),
        coalesce_ms: pick(b.coalesce_ms, o.coalesce_ms, d.coalesce_ms),
    }
}

/// Check the §3 limits: ≤ [`MAX_PROGRAMS`] apps, ≤ [`MAX_PATTERNS`] per list,
/// patterns non-empty (after `(?i)`, `^`, `$`) and ≤ [`MAX_PATTERN`] bytes. The error
/// names the offending key, e.g. `programs.claude.blocked: 17 patterns (max 16)`.
pub fn validate(t: &AgentTable) -> Result<(), String> {
    if t.programs.len() > MAX_PROGRAMS {
        let key = t.programs.keys().nth(MAX_PROGRAMS).map_or("", String::as_str);
        return Err(format!("programs: {} apps (max {MAX_PROGRAMS}); first over the limit: {key}", t.programs.len()));
    }
    for (key, r) in &t.programs {
        if key.is_empty() {
            return Err("programs: empty app key".to_owned());
        }
        for (field, list) in [("match", &r.r#match), ("argv", &r.argv), ("blocked", &r.blocked), ("idle", &r.idle), ("working", &r.working)] {
            if list.len() > MAX_PATTERNS {
                return Err(format!("programs.{key}.{field}: {} patterns (max {MAX_PATTERNS})", list.len()));
            }
            for p in list {
                if p.len() > MAX_PATTERN {
                    return Err(format!("programs.{key}.{field}: pattern of {} bytes (max {MAX_PATTERN})", p.len()));
                }
                if pattern_text(p).is_empty() {
                    return Err(format!("programs.{key}.{field}: empty pattern"));
                }
            }
        }
    }
    Ok(())
}

/// The table for an mmuxd without [`crate::handshake::caps::AGENTS_ICASE`], which reads `(?i)` as
/// literal text: each `(?i)` pattern becomes its case variants (as written, lower, UPPER,
/// Capitalized; `^` / `$` kept, ASCII only). Every pattern as written comes first, then the other
/// spellings, ≤ [`MAX_PATTERNS`] per list; `.1` names the lists (`programs.<app>.<list>`) that
/// lost variants to that limit. Mixed spellings ("aPProve") still don't match there.
pub fn for_old_daemon(t: &AgentTable) -> (AgentTable, Vec<String>) {
    let mut out = t.clone();
    let mut dropped = Vec::new();
    for (key, r) in out.programs.iter_mut() {
        for (field, list) in [("blocked", &mut r.blocked), ("idle", &mut r.idle), ("working", &mut r.working)] {
            if !list.iter().any(|p| p.starts_with(IGNORE_CASE)) {
                continue;
            }
            let rows: Vec<Vec<String>> = list.iter().map(|p| case_variants(p)).collect();
            let mut new: Vec<String> = Vec::new();
            let mut lost = false;
            for i in 0..4 {
                for p in rows.iter().filter_map(|r| r.get(i)) {
                    if new.contains(p) {
                        continue;
                    }
                    if new.len() == MAX_PATTERNS {
                        lost = true;
                        break;
                    }
                    new.push(p.clone());
                }
            }
            if lost {
                dropped.push(format!("programs.{key}.{field}"));
            }
            *list = new;
        }
    }
    (out, dropped)
}

/// `p` without `(?i)` (just `p` when it has none), then its lower, UPPER and Capitalized spellings.
fn case_variants(p: &str) -> Vec<String> {
    let Some(text) = p.strip_prefix(IGNORE_CASE) else { return vec![p.to_owned()] };
    let lower = text.to_ascii_lowercase();
    let mut cap = lower.clone();
    if let Some(i) = cap.find(|c: char| c.is_ascii_alphabetic()) {
        cap[i..=i].make_ascii_uppercase();
    }
    let mut v: Vec<String> = Vec::new();
    for s in [text.to_owned(), lower, text.to_ascii_uppercase(), cap] {
        if !v.contains(&s) {
            v.push(s);
        }
    }
    v
}

/// What a screen pattern matches, without its `(?i)` / `^` / `$` markers
/// (empty = an invalid pattern; [`validate`] and the config parser refuse it).
pub fn pattern_text(p: &str) -> &str { p.strip_prefix(IGNORE_CASE).unwrap_or(p).trim_start_matches('^').trim_end_matches('$') }

fn base(s: &str) -> &str { s.rsplit('/').next().unwrap_or(s) }

/// `argv` with leading wrappers (`env [opts] [VAR=val…]`, `nohup`) dropped:
/// what the wrapper is about to exec. Port of `mmux-cli` `hc::proc::unwrap_argv`.
pub fn unwrap_argv(mut argv: &[String]) -> &[String] {
    loop {
        let rest = match argv.first().map(|a| base(a)) {
            Some("env") => {
                let mut i = 1;
                while let Some(a) = argv.get(i) {
                    match a.as_str() {
                        "--" => {
                            i += 1;
                            break;
                        }
                        "-u" | "-C" | "-P" | "--unset" | "--chdir" => i += 2,
                        a if a.starts_with('-') || a.contains('=') => i += 1,
                        _ => break,
                    }
                }
                &argv[i.min(argv.len())..]
            }
            Some("nohup") => argv[1..].strip_prefix(&["--".to_owned()][..]).unwrap_or(&argv[1..]),
            _ => return argv,
        };
        if rest.is_empty() {
            // a bare `env` (prints the environment) is itself the program
            return argv;
        }
        argv = rest;
    }
}

/// A program's name: basename of argv[0] (login shell `-` dropped); for a
/// script interpreter, the script's basename without extension. Port of
/// `mmux-cli` `hc::proc::name_of`.
pub fn name_of(argv: &[String]) -> String {
    let Some(a0) = argv.first() else { return String::new() };
    let exe = base(a0.trim_start_matches('-'));
    // npm ships native CLIs as `<name>.exe` on every OS (claude-code 2.x: bin/claude.exe)
    let exe = match exe.len().checked_sub(4).filter(|&n| n > 0 && exe.is_char_boundary(n)) {
        Some(n) if exe[n..].eq_ignore_ascii_case(".exe") => &exe[..n],
        _ => exe,
    };
    let lower = exe.to_ascii_lowercase();
    let interp = ["python", "node", "bun", "deno", "ruby", "perl"].iter().any(|i| lower.strip_prefix(i).is_some_and(|r| r.chars().all(|c| c.is_ascii_digit() || c == '.')));
    if interp {
        if let Some(script) = argv[1..].iter().find(|a| !a.starts_with('-')) {
            let s = base(script);
            return s.rsplit_once('.').filter(|(n, e)| !n.is_empty() && matches!(*e, "py" | "js" | "mjs" | "cjs" | "ts" | "rb" | "pl")).map_or(s, |(n, _)| n).to_owned();
        }
    }
    exe.to_owned()
}

fn rule_matches(rule: &ProgramRule, name: &str, joined: &str) -> bool {
    if !rule.enabled || (rule.r#match.is_empty() && rule.argv.is_empty()) {
        return false;
    }
    (rule.r#match.is_empty() || rule.r#match.iter().any(|m| m == name)) && rule.argv.iter().all(|a| joined.contains(a.as_str()))
}

/// The table key of the app `argv` runs, if any: a rule matches when one of
/// its `match` names equals `name_of(unwrap_argv(argv))` (no `match` = any
/// name) and every `argv` substring occurs in the unwrapped argv joined by
/// spaces. The first enabled matching rule in key order wins; a disabled
/// table matches nothing.
pub fn match_app(table: &AgentTable, argv: &[String]) -> Option<String> {
    if !table.enabled {
        return None;
    }
    let argv = unwrap_argv(argv);
    let name = name_of(argv);
    let joined = argv.join(" ");
    table.programs.iter().find(|(_, r)| rule_matches(r, &name, &joined)).map(|(k, _)| k.clone())
}

/// A screen pattern against one line: literal, case-sensitive substring; a
/// leading `(?i)` ignores ASCII case, then a leading `^` anchors to the line
/// start, a trailing `$` to the line end (trailing blanks of line and pattern ignored).
/// A dialog's frame doesn't count for the anchors: `│ Allow execution …  │`
/// (Gemini CLI's permission box) starts with `Allow ` (plain indentation does count).
fn pattern_matches(pat: &str, line: &str) -> bool {
    if let Some(p) = pat.strip_prefix(IGNORE_CASE) {
        return pattern_matches_exact(&p.to_ascii_lowercase(), &line.to_ascii_lowercase());
    }
    pattern_matches_exact(pat, line)
}

fn pattern_matches_exact(pat: &str, line: &str) -> bool {
    let (start, p) = match pat.strip_prefix('^') {
        Some(p) => (true, p),
        None => (false, pat),
    };
    let (end, p) = match p.strip_suffix('$') {
        Some(p) => (true, p),
        None => (false, p),
    };
    if p.is_empty() {
        return false;
    }
    // the terminal pads lines with blanks: `$` means "last non-blank"
    let (line, p) = if end { (line.trim_end(), p.trim_end()) } else { (line, p) };
    let line = if start { unframe_start(line) } else { line };
    let line = if end { unframe_end(line) } else { line };
    match (start, end) {
        (true, true) => line == p,
        (true, false) => line.starts_with(p),
        (false, true) => line.ends_with(p),
        (false, false) => line.contains(p),
    }
}

/// A box-drawing frame character (U+2500–U+257F) or an ASCII `|`.
fn frame(c: char) -> bool { ('\u{2500}'..='\u{257f}').contains(&c) || c == '|' }

/// `line` after a leading frame (`  │ x` → `x`); unchanged without one.
fn unframe_start(line: &str) -> &str {
    let t = line.trim_start();
    if t.starts_with(frame) {
        t.trim_start_matches(|c: char| frame(c) || c.is_whitespace())
    } else {
        line
    }
}

/// `line` without a trailing frame (`x  │` → `x`); unchanged without one.
fn unframe_end(line: &str) -> &str {
    let t = line.trim_end();
    if t.ends_with(frame) {
        t.trim_end_matches(|c: char| frame(c) || c.is_whitespace())
    } else {
        line
    }
}

/// The state the screen tail (last [`SCREEN_LINES`] non-blank lines) shows
/// for `rule`: `blocked` patterns are checked first, then `idle`, then
/// `working`.
pub fn screen_match(rule: &ProgramRule, tail: &[String]) -> Option<AgentState> {
    let lines: Vec<&str> = tail.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).collect();
    let lines = &lines[lines.len().saturating_sub(SCREEN_LINES)..];
    let hit = |pats: &[String]| pats.iter().any(|p| lines.iter().any(|l| pattern_matches(p, l)));
    if hit(&rule.blocked) {
        Some(AgentState::Blocked)
    } else if hit(&rule.idle) {
        Some(AgentState::Idle)
    } else if hit(&rule.working) {
        Some(AgentState::Working)
    } else {
        None
    }
}
