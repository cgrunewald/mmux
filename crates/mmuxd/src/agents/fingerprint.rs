//! Known agent UIs by their screen layout (docs/agents.md §2.2): an agent on
//! the other end of a plain `ssh box` (no hooks there, nothing on the command
//! line) is found by what its UI draws, and the screen heuristic of every
//! known UI reads "ready" (prompt box back, no working indicator) and "busy".
//!
//! ```text
//! Claude Code  ────────────────   rule (≥ 20 ─, both the same width)
//!              ❯ <input>          (older: ╭───╮ │ > │ ╰───╯)
//!              ────────────────
//!                ⏸ … · ? for shortcuts | esc to interrupt      ← busy
//! Codex        ────────────────
//!              › <input>
//!              ────────────────
//!              • Working (3s • esc to interrupt)  (above the box) ← busy
//! Gemini CLI   ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄   (≥ 20 ▄, then ▀ of the same width)
//!               > <input>
//!              ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
//!              ⠴ Thinking... (esc to cancel, 0s)              ← busy
//!              (no truecolor, e.g. over ssh: the ▄/▀ rows are blank rows
//!              with a 256-colour background, so the text shows)
//!              ────────────────   rule
//!               Shift+Tab to accept edits   (at most one line)
//!               > <input>         (no rule right after: not Claude's box)
//! ```
//!
//! A layout, never a word: `cat`-ing a file that says "Claude Code" draws no
//! prompt box. Taken from the screens of the real CLIs (scripts/agents-real:
//! Claude Code 2.1, Codex 0.174, Gemini CLI 0.72). Opt out per app with
//! `[agents.programs.<app>] fingerprint = false` (all of it: presence, ready,
//! busy), or every heuristic with `heuristics = false`.

use mmux_proto::agents::{AgentTable, ProgramRule};

/// The apps whose UI is known, in the order [`identify`] tries them.
pub const KNOWN: [&str; 3] = ["claude", "codex", "gemini"];

/// Rule lines are at least this wide (a narrow pane still draws ≥ 20).
const MIN_RULE: usize = 20;

/// The fingerprint applies to `app` under `rule` (a known UI, screen on, not opted out).
pub fn on(app: &str, rule: &ProgramRule) -> bool { KNOWN.contains(&app) && rule.screen_on() && rule.fingerprint != Some(false) }

/// The known app whose prompt box the screen tail shows (presence), if any and
/// the table lets it (heuristics on, the app's rule there and [`on`]).
pub fn identify(table: &AgentTable, tail: &[String]) -> Option<String> {
    if !table.enabled || !table.heuristics {
        return None;
    }
    KNOWN.iter().find(|app| table.programs.get(**app).is_some_and(|r| on(app, r)) && shows(app, tail)).map(|a| (*a).to_owned())
}

/// `line` is `c` repeated ≥ [`MIN_RULE`] times (trailing blanks trimmed by the
/// tail): its width, else `None`.
fn rule_of(line: &str, c: char) -> Option<usize> {
    let l = line.trim();
    let n = l.chars().count();
    (n >= MIN_RULE && l.chars().all(|x| x == c)).then_some(n)
}

/// `top` rule, 1–4 input lines (the first starting with one of `marks`), `bottom` rule of the same width.
fn boxed(tail: &[String], top: char, bottom: char, marks: &[&str]) -> bool {
    tail.iter().enumerate().any(|(i, l)| {
        let Some(w) = rule_of(l, top) else { return false };
        let Some(first) = tail.get(i + 1) else { return false };
        let t = first.trim_start();
        if !marks.iter().any(|m| t.starts_with(m)) {
            return false;
        }
        tail.iter().skip(i + 2).take(4).any(|b| rule_of(b, bottom) == Some(w))
    })
}

/// Gemini CLI's box without truecolor: its ▄/▀ rows are blank background-colour
/// rows, so the text is a `─` rule, at most one hint line, then ` > ` (one space)
/// with no rule right after it (that would be Claude's `─`/`> `/`─` box).
fn gemini_256(tail: &[String]) -> bool {
    tail.iter().enumerate().any(|(i, l)| {
        rule_of(l, '─').is_some()
            && (i + 1..=i + 2).any(|j| {
                tail.get(j).is_some_and(|p| [" > ", " * ", " ! "].iter().any(|m| p.starts_with(m)))
                    && tail.get(j + 1).is_none_or(|n| rule_of(n, '─').is_none())
                    && (j == i + 1 || tail.get(i + 1).is_some_and(|h| rule_of(h, '─').is_none() && !h.trim_start().starts_with('>')))
            })
    })
}

/// Claude Code's older framed box: `╭──╮` / `│ > … │` / `╰──╯`.
fn framed(tail: &[String]) -> bool {
    tail.windows(3).any(|w| {
        let (a, b, c) = (w[0].trim(), w[1].trim(), w[2].trim());
        let edge = |s: &str, l: char, r: char| s.chars().count() >= MIN_RULE && s.starts_with(l) && s.ends_with(r) && s.chars().skip(1).take(s.chars().count() - 2).all(|x| x == '─');
        edge(a, '╭', '╮') && b.starts_with("│ >") && b.ends_with('│') && edge(c, '╰', '╯')
    })
}

/// The tail shows `app`'s prompt box.
pub fn shows(app: &str, tail: &[String]) -> bool {
    match app {
        "claude" => boxed(tail, '─', '─', &["❯", "> "]) || framed(tail),
        "codex" => boxed(tail, '─', '─', &["›"]),
        "gemini" => boxed(tail, '▄', '▀', &[">", "*", "!"]) || gemini_256(tail),
        _ => false,
    }
}

/// The tail shows `app`'s working indicator (its spinner line's interrupt hint).
pub fn busy(app: &str, tail: &[String]) -> bool {
    let hint = match app {
        "claude" | "codex" => "esc to interrupt",
        "gemini" => "esc to cancel",
        _ => return false,
    };
    tail.iter().any(|l| l.contains(hint))
}

/// The prompt box is back and nothing says it is working: the turn is over (or
/// nothing started: a redraw).
pub fn ready(app: &str, tail: &[String]) -> bool { shows(app, tail) && !busy(app, tail) }

/// `detail` of an agent blocked on Claude Code's "trust this folder?" dialog (before its first prompt,
/// default "No, exit"); `agents.approve` with id [`TRUST_ID`] answers it Yes.
pub const TRUST: &str = "trust folder";
/// The permission id that answers [`TRUST`].
pub const TRUST_ID: &str = "trust";

/// What a known UI blocked on screen asks that a key answers: [`TRUST`], else `None`. The option line
/// of the real CLI's dialog (Claude Code 2.1), the menu that follows the folder it names.
pub fn asks(app: &str, tail: &[String]) -> Option<&'static str> {
    (app == "claude" && tail.iter().any(|l| l.contains("Yes, I trust this folder"))).then_some(TRUST)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Vec<String> { s.lines().map(str::to_owned).collect() }

    const RULE: &str = "────────────────────────────────────────────────────────────────────────────────";

    #[test]
    fn claude_box_not_a_word() {
        let idle = t(&format!(" ▝▝   ▝▝   ~/work\n{RULE}\n❯\n{RULE}\n  ⏸ manual mode on · ? for shortcuts"));
        assert!(shows("claude", &idle) && ready("claude", &idle));
        let work = t(&format!("❯ create the files\n✽ Finagling…\n{RULE}\n❯\n{RULE}\n  ⏸ manual mode on · esc to interrupt"));
        assert!(shows("claude", &work) && busy("claude", &work) && !ready("claude", &work));
        // cat of a file that talks about Claude Code, its prompt and its footer
        let cat = t("$ cat notes.md\nClaude Code v2.1 shows ❯ in its input box\n? for shortcuts · esc to interrupt\n────\n❯ hi\n────\n$");
        assert!(!shows("claude", &cat), "words and short rules are not the layout");
        // rules of different widths: not one box
        let uneven = t(&format!("{RULE}\n❯ x\n{}", &RULE[..RULE.len() / 2]));
        assert!(!shows("claude", &uneven));
        assert!(!shows("codex", &idle), "❯ is Claude's, › is Codex's");
        let old = t("╭──────────────────────────────────────╮\n│ > try \"fix lint errors\"             │\n╰──────────────────────────────────────╯\n  ? for shortcuts");
        assert!(shows("claude", &old));
    }

    #[test]
    fn codex_and_gemini() {
        let codex = t(&format!("› create the files\n• Working (1s • esc to interrupt)\n{RULE}\n› Ask Codex to do anything\n{RULE}\n  mock-model default · ~/work"));
        assert!(shows("codex", &codex) && busy("codex", &codex));
        assert!(!shows("claude", &codex));
        let up = "▄".repeat(80);
        let down = "▀".repeat(80);
        let g = t(&format!(" ⠴ Thinking... (esc to cancel, 0s)   ? for shortcuts\n{RULE}\n Shift+Tab to accept edits\n{up}\n >   Type your message or @path/to/file\n{down}\n workspace (/directory)   sandbox   /model"));
        assert!(shows("gemini", &g) && busy("gemini", &g));
        let done = t(&format!("✦ Done: created the files.\n{up}\n >   Type your message or @path/to/file\n{down}\n ~/work  no sandbox  Auto"));
        assert!(ready("gemini", &done));
        assert!(!shows("claude", &done) && !shows("codex", &done));
        // no truecolor (over ssh): the ▄/▀ rows are blank, the tail drops them
        let ssh = t(&format!("4. Be specific for the best results\n                     ? for shortcuts\n{RULE}\n Shift+Tab to accept edits\n >   Type your message or @path/to/file\n workspace (/directory)   sandbox   /model\n ~/work  no sandbox  Auto"));
        assert!(shows("gemini", &ssh) && ready("gemini", &ssh));
        assert!(!shows("claude", &ssh) && !shows("codex", &ssh));
        // Claude's ─ / > / ─ box is not Gemini's; a quote under a rule in a file is not either
        let claude = t(&format!("{RULE}\n > hi\n{RULE}\n  ? for shortcuts"));
        assert!(!shows("gemini", &claude));
        let md = t(&format!("$ cat notes.md\n{RULE}\nsome text\nmore text\n > a quote\n$"));
        assert!(!shows("gemini", &md));
    }

    #[test]
    fn identify_respects_the_table() {
        let mut table = mmux_proto::agents_match::default_table();
        let idle = t(&format!("{RULE}\n❯\n{RULE}\n  ? for shortcuts"));
        assert_eq!(identify(&table, &idle).as_deref(), Some("claude"));
        table.programs.get_mut("claude").unwrap().fingerprint = Some(false);
        assert_eq!(identify(&table, &idle), None, "opted out");
        let mut table = mmux_proto::agents_match::default_table();
        table.heuristics = false;
        assert_eq!(identify(&table, &idle), None, "heuristics off");
    }
}
