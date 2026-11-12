use mmux_model::config::*;
use mmux_model::keymap::compile;

const HERDR: &str = include_str!("fixtures/herdr_user.toml");
const BAD: &str = include_str!("fixtures/bad.toml");
const CONFLICT: &str = include_str!("fixtures/conflict.toml");

fn check(file: &str, text: &str) -> Vec<Diagnostic> {
    let (c, mut d) = parse_config(file, text);
    if let Some(c) = c {
        let (_, kd) = compile(&default_config(), Some(&c));
        d.extend(kd);
    }
    d
}

fn render(d: &[Diagnostic]) -> String {
    d.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("\n")
}

#[test]
fn defaults_are_clean() {
    let (c, d) = parse_config(DEFAULTS_FILE, DEFAULT_CONFIG);
    assert!(d.is_empty(), "{}", render(&d));
    let (km, d) = compile(&c.unwrap(), None);
    assert!(d.is_empty(), "{}", render(&d));
    assert!(km.modes.contains_key("resize") && km.modes.contains_key("service"));
}

#[test]
fn users_real_herdr_config_is_accepted() {
    let d = check("herdr.toml", HERDR);
    let errs: Vec<_> = d.iter().filter(|x| x.is_error()).collect();
    assert!(errs.is_empty(), "{}", render(&d));
    // herdr-only sections are warnings, not errors
    assert!(d.iter().any(|x| x.message.contains("unknown section `onboarding`")), "{}", render(&d));
    assert!(d.iter().any(|x| x.message.contains("unknown section `experimental`")));
}

#[test]
fn diagnostics_golden() {
    let d = check("bad.toml", BAD);
    let got = render(&d);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bad.expected");
    if std::env::var("MMUX_BLESS").is_ok() {
        std::fs::write(path, format!("{got}\n")).unwrap();
    }
    let want = std::fs::read_to_string(path).unwrap();
    let want = want.trim_end();
    if got != want {
        // print a diff-friendly view
        for (a, b) in got.lines().zip(want.lines()) {
            if a != b {
                eprintln!("got : {a}\nwant: {b}");
            }
        }
    }
    assert_eq!(got, want);
}

#[test]
fn syntax_error_has_line_and_col() {
    let d = check("x.toml", "[keys]\nprefix = \"ctrl+s\"\nfoo = [\n");
    assert_eq!(d.len(), 1);
    assert!(d[0].is_error());
    assert_eq!(d[0].loc.line, 4);
    assert!(d[0].message.starts_with("TOML syntax"));
    let d = check("x.toml", "[keys\n");
    assert_eq!(d[0].loc.line, 1);
}

#[test]
fn conflicts_show_both_locations() {
    let d = check("c.toml", CONFLICT);
    let errs: Vec<_> = d.iter().filter(|x| x.is_error()).collect();
    assert_eq!(errs.len(), 1, "{}", render(&d));
    let s = errs[0].to_string();
    assert_eq!(
        s,
        "c.toml:5:1: error: `ctrl+alt+z` in mode main is bound twice\nc.toml:2:14: note: first bound here to `zoom`"
    );
}

#[test]
fn same_command_twice_is_a_warning() {
    let d = check("w.toml", "[keys]\nzoom_pane = [\"ctrl+alt+z\", \"ctrl+alt+z\"]\n");
    assert!(d.iter().all(|x| !x.is_error()), "{}", render(&d));
    assert!(d.iter().any(|x| x.message.contains("same command")));
}

#[test]
fn when_scoped_bindings_dont_conflict_with_plain() {
    let t = r#"
[[keys.command]]
key = "prefix+g"
type = "mmux"
command = ["panel toggle git", "focus panel git"]
when = "pane.worktree != null"

[[keys.command]]
key = "prefix+g"
type = "mmux"
command = "notify no-worktree"
"#;
    let d = check("w.toml", t);
    assert!(d.iter().all(|x| !x.is_error()), "{}", render(&d));
}

#[test]
fn spec_example_config_parses_clean() {
    // the §13 example verbatim (custom command paths adjusted only by being strings)
    let t = r##"
[keys]
prefix = "ctrl+s"
prefix_timeout_ms = 1500
key_notation = "both"
layout = "qwerty"
focus_pane_left  = ["ctrl+alt+h", "prefix+h"]
focus_pane_down  = ["ctrl+alt+j", "prefix+j"]
focus_pane_up    = ["ctrl+alt+k", "prefix+k"]
focus_pane_right = ["ctrl+alt+l", "prefix+l"]
switch_workspace = "ctrl+alt+1..9"
new_tab          = ["ctrl+alt+t", "prefix+c"]
next_tab         = "prefix+n"
previous_tab     = ["ctrl+alt+p", "prefix+p"]
split_right      = "prefix+backslash"
split_down       = "prefix+minus"
zoom_pane        = "prefix+z"
palette          = "cmd+k"
detach_pane      = "none"

[[keys.command]]
key = "ctrl+alt+q"
type = "shell"
command = "mmux workspace focus --position 10"
description = "switch workspace 10"

[[keys.command]]
key = "prefix+g"
type = "mmux"
command = ["panel toggle git", "focus panel git"]
when = "pane.worktree != null"

[mode.main.binding]
alt-shift-semicolon = "mode service"
prefix-r            = "mode resize"

[mode.resize.binding]
h = "resize left 2"
j = "resize down 2"
k = "resize up 2"
l = "resize right 2"
equal = "balance-sizes"
esc = "mode main"
enter = "mode main"

[mode.service.binding]
esc = ["reload-config", "mode main"]
r   = ["flatten-tab", "mode main"]
w   = ["worktree new --prompt", "mode main"]

[[keys.when]]
when = "pane.kind == 'nvim'"
passthrough = ["ctrl+h", "ctrl+j", "ctrl+k", "ctrl+l"]

[[keys.when]]
when = "focus == 'git-panel'"
binding = { s = "git stage hunk", u = "git unstage hunk", "shift+s" = "git stage file", o = "nvim open hunk" }

[theme]
name = "dracula"
auto = { light = "paper", dark = "graphite" }

[hosts.atlas]
color = "#f0b36a"
ssh = "atlas"
connector = "corp"

[ui]
sidebar_position = "left"
toast = "system"
gaps = 4
focus_follows_mouse = true

[hooks]
after-startup = ["workspace 1"]
on-focus-changed = []
on-worktree-created = ["notify worktree ready"]

[ctl]
enabled = true
require_approval = ["pointer", "send-keys"]

[restore]
anything = { goes = true }

[connectors.corp]
steps = ["vpn", "kinit", "okta"]
"##;
    let d = check("spec.toml", t);
    assert!(d.is_empty(), "{}", render(&d));
    let (c, _) = parse_config("spec.toml", t);
    let c = c.unwrap();
    assert_eq!(c.hosts["atlas"].raw["connector"], "corp");
    assert_eq!(c.connectors["corp"]["steps"][2], "okta");
    assert_eq!(c.restore["anything"]["goes"], true);
    assert_eq!(c.ui.toast, ToastDelivery::System);
    assert_eq!(c.ctl.require_approval, vec!["pointer", "send-keys"]);
    assert_eq!(c.theme.auto, Some(("paper".into(), "graphite".into())));
    let m = merge_settings(&default_config(), &c);
    assert_eq!(m.ui.gaps, 4.0);
    assert_eq!(m.hooks["after-startup"][0].value, "workspace 1");
}

#[test]
fn hooks_and_ctl_validation() {
    let d = check("h.toml", "[hooks]\non-moon = [\"zoom\"]\n[ctl]\nrequire_approval = [\"telepathy\"]\nbogus = 1\n");
    let s = render(&d);
    assert!(s.contains("h.toml:2:1: warning: unknown hook `on-moon`"), "{s}");
    assert!(s.contains("h.toml:4:22: error: unknown approval class `telepathy`"), "{s}");
    assert!(s.contains("warning: unknown key `ctl.bogus`"), "{s}");
}

#[test]
fn workspace_section() {
    let d = check("w.toml", "[workspaces.3]\ncolor = \"#ff0000\"\nname = \"api\"\n[workspaces.10]\n");
    let s = render(&d);
    assert!(s.contains("w.toml:4:13: error: workspace `10`: use 1..9 or a..z"), "{s}");
}

#[test]
fn locations_are_one_based_and_unicode_aware() {
    let sm = SourceMap::new("f", "aé\nbc");
    assert_eq!(sm.loc(0).to_string(), "f:1:1");
    assert_eq!(sm.loc(3).to_string(), "f:1:3");
    assert_eq!(sm.loc(4).to_string(), "f:2:1");
}

#[test]
fn check_api_resolves_themes() {
    let none = |_: &str| -> Option<String> { None };
    assert!(mmux_model::config::check("t.toml", "[theme]\nname = \"dracula\"\n", &none).is_empty());
    let d = mmux_model::config::check("t.toml", "[theme]\nname = \"midnight\"\n", &none);
    assert_eq!(d.len(), 1);
    assert!(d[0].to_string().starts_with("t.toml:1:1: error: theme \"midnight\" not found"), "{}", d[0]);
    let d = mmux_model::config::check("t.toml", "[theme]\nghostty = \"Dracula\"\n", &|n: &str| (n == "ghostty:Dracula").then(|| "background = #282a36\nforeground = #f8f8f2\npalette = 1=#ff5555\n".to_string()));
    assert!(d.is_empty(), "{}", render(&d));
}

#[test]
fn invalid_durations_report_errors_without_overflow() {
    for value in ["18446744073709551615h", "18446744073709551615s1s", "18446744073709551615s"] {
        let text = format!("[ui]\nauto_connect_retry = \"{value}\"\n");
        assert!(check("retry.toml", &text).iter().any(Diagnostic::is_error), "{value}");
    }
    assert!(check("retry.toml", "[ui]\nauto_connect_retry = \"1h30m5s\"").is_empty());
}

#[test]
fn picker_scope_preserves_default_and_can_limit_extra_walks() {
    assert_eq!(default_config().ui.picker_scope.extra_roots("/src"), ["~", "/src"]);
    for (scope, expected) in [
        ("home", vec!["~", "/src"]), ("cwd", vec!["/src"]), ("catalog", vec![]),
    ] {
        let text = format!("[ui]\npicker_scope = \"{scope}\"");
        let (cfg, diagnostics) = parse_config("config.toml", &text);
        assert!(diagnostics.is_empty());
        let merged = merge_settings(&default_config(), &cfg.unwrap());
        assert_eq!(merged.ui.picker_scope.extra_roots("/src"), expected);
    }
    assert_eq!(PickerScope::Home.extra_roots("~/"), ["~"]);
    assert!(PickerScope::Cwd.extra_roots("relative").is_empty());
    assert!(PickerScope::Catalog.extra_roots("~").is_empty());
    assert!(check("config.toml", "[ui]\npicker_scope = \"typo\"").iter().any(Diagnostic::is_error));
}
