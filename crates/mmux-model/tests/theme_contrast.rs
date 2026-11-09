//! fu-ui: WCAG 2.2 AA for every built-in theme, computed from the theme tables (crates/mmux-model/src/theme.rs,
//! mirrored by app/Sources/MmuxUI/Theme.swift). A token change that drops a pair below its threshold fails here.
//!
//! - text tokens ([`TEXT_TOKENS`]) ≥ 4.5:1 on every surface text is drawn on ([`text_surfaces`]);
//!   `addfg` / `delfg` also on their diff-line tints (`add` / `del` over `insp`);
//! - `input` (control outlines: fields, Cancel buttons, checkboxes, OTP boxes, panel form controls) ≥ 3:1
//!   against the surface it is drawn on;
//! - `faint`, `line`, `line2` are decorative and carry no threshold (the Swift side keeps `faint` off text:
//!   app/Tests/MmuxUITests/ContrastTests.swift).

use mmux_model::theme::{builtin, over, text_surfaces, Color, BUILTIN_THEMES, TEXT_TOKENS};

fn tok(t: &mmux_model::theme::Theme, k: &str) -> Color {
    t.token(k).unwrap_or_else(|| panic!("{} has no {k}", t.name))
}

#[test]
fn every_text_token_is_aa_on_every_surface_in_every_theme() {
    let mut fails = Vec::new();
    for name in BUILTIN_THEMES {
        let t = builtin(name).unwrap();
        let surfaces = text_surfaces(&t);
        let insp = surfaces[1].1;
        for k in TEXT_TOKENS {
            let c = tok(&t, k);
            let mut on: Vec<(&str, Color)> = surfaces.clone();
            if k == "addfg" {
                on.push(("add/insp", over(tok(&t, "add"), insp)));
            }
            if k == "delfg" {
                on.push(("del/insp", over(tok(&t, "del"), insp)));
            }
            for (s, bg) in on {
                let r = c.contrast(&bg);
                if r < 4.5 {
                    fails.push(format!("{name}: {k} {} on {s} {}: {r:.2}:1 (< 4.5)", c.hex6(), bg.hex6()));
                }
            }
        }
    }
    assert!(fails.is_empty(), "text contrast below WCAG AA:\n{}", fails.join("\n"));
}

#[test]
fn control_outlines_are_3_to_1_in_every_theme() {
    let mut fails = Vec::new();
    for name in BUILTIN_THEMES {
        let t = builtin(name).unwrap();
        let input = tok(&t, "input");
        // the surfaces a control sits on: pane / status bar, inspector, sidebar, popover / sheet
        for (s, bg) in text_surfaces(&t).into_iter().filter(|(s, _)| matches!(*s, "term" | "insp" | "side/term" | "pop/term" | "pop/scrim" | "pop/insp")) {
            let r = over(input, bg).contrast(&bg);
            if r < 3.0 {
                fails.push(format!("{name}: input on {s} {}: {r:.2}:1 (< 3)", bg.hex6()));
            }
        }
    }
    assert!(fails.is_empty(), "control outline contrast below 3:1:\n{}", fails.join("\n"));
}

/// The test above is a real check: the pre-fu-ui tokens fail it (faint as text, line2 as an outline).
#[test]
fn the_old_tokens_would_fail() {
    let t = builtin("graphite").unwrap();
    let term = text_surfaces(&t)[0].1;
    let faint = tok(&t, "faint");
    assert!(faint.contrast(&term) < 4.5, "faint is decorative: below text contrast by design");
    let line2 = tok(&t, "line2");
    assert!(over(line2, term).contrast(&term) < 3.0, "line2 is a hairline, not a control outline");
    let paper = builtin("paper").unwrap();
    let side = text_surfaces(&paper)[2].1;
    assert!("#22956c".parse::<Color>().unwrap().contrast(&side) < 4.5, "paper's old ok green failed on the sidebar");
}

/// A theme file / Ghostty import gets an `input` token too (derived), so the Mac never falls back to `fg`.
#[test]
fn derived_themes_have_input() {
    let g = mmux_model::theme::parse_ghostty_theme("background = #1e1e1e\nforeground = #d4d4d4\n").unwrap();
    let t = mmux_model::theme::theme_from_ghostty("x", &g, None);
    let bg = tok(&t, "term");
    assert!(over(tok(&t, "input"), bg).contrast(&bg) >= 3.0);
}
