//! Keymap engine scenarios, one per §13 rule.
use mmux_model::command::{parse, Command};
use mmux_model::config::{default_config, parse_config};
use mmux_model::expr::MapContext;
use mmux_model::keymap::*;
use mmux_model::keys::*;

fn km(user: &str) -> Keymap {
    let (c, d) = parse_config("u.toml", user);
    assert!(d.iter().all(|x| !x.is_error()), "{d:?}");
    let (k, d) = compile(&default_config(), Some(&c.unwrap()));
    assert!(d.iter().all(|x| !x.is_error()), "{d:?}");
    k
}

fn ctx() -> MapContext {
    let mut c = MapContext::default();
    c.set("focus", "pane").set("pane.kind", "shell").set("mode", "main");
    c
}

fn ev(spec: &str) -> KeyEvent {
    let s = parse_key_spec(spec, Notation::Both).unwrap();
    match s.seq[0] {
        SeqItem::Chord(c) => KeyEvent::from_chord(c),
        SeqItem::Prefix => KeyEvent::from_chord(Chord::new(Mods::CTRL, Key::Char('s'))),
    }
}

fn cmds(v: &[&str]) -> KeyResult {
    KeyResult::Consumed { commands: v.iter().map(|s| parse(s).unwrap()).collect() }
}

struct T {
    k: Keymap,
    e: Engine,
    c: MapContext,
    now: u64,
}

impl T {
    fn new(user: &str) -> T {
        T { k: km(user), e: Engine::new(), c: ctx(), now: 1000 }
    }
    fn press(&mut self, spec: &str) -> KeyResult {
        self.now += 10;
        self.e.key_event(&self.k, &ev(spec), &self.c, self.now)
    }
}

#[test]
fn herdr_defaults_work() {
    let mut t = T::new("");
    assert_eq!(t.press("ctrl+alt+h"), cmds(&["focus left"]));
    assert_eq!(t.press("ctrl+alt+3"), cmds(&["workspace 3"]));
    assert_eq!(t.press("ctrl+alt+t"), cmds(&["session new"]));
    assert_eq!(t.press("ctrl+alt+p"), cmds(&["tab prev"]));
    assert_eq!(t.press("ctrl+alt+m"), cmds(&["focus agent prev"]));
    assert_eq!(t.press("cmd+k"), cmds(&["palette"]));
    // ⌘ alternates (K5)
    assert_eq!(t.press("cmd+alt+l"), cmds(&["focus right"]));
    assert_eq!(t.press("cmd+7"), cmds(&["workspace 7"]));
    assert_eq!(t.press("cmd+t"), cmds(&["session new"]));
    // unbound keys go to the pane
    assert_eq!(t.press("x"), KeyResult::Passthrough);
    assert_eq!(t.press("ctrl+c"), KeyResult::Passthrough);
}

#[test]
fn prefix_sequences() {
    let mut t = T::new("");
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
    assert!(t.e.pending_seq().is_some());
    assert_eq!(t.press("h"), cmds(&["focus left"]));
    assert!(t.e.pending_seq().is_none());
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
    assert_eq!(t.press("backslash"), cmds(&["split right"]));
    // 3-key sequence: prefix+w n
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
    assert_eq!(t.press("w"), KeyResult::Pending);
    assert_eq!(t.press("n"), cmds(&["worktree new --prompt"]));
}

#[test]
fn unbound_after_prefix_cancels() {
    let mut t = T::new("");
    t.press("ctrl+s");
    assert_eq!(t.press("y"), KeyResult::Consumed { commands: vec![] }); // GH #29: ⌃S q is pane hints now
    assert!(t.e.pending_seq().is_none());
    t.press("ctrl+s");
    assert_eq!(t.press("esc"), KeyResult::Consumed { commands: vec![] });
    // next key is normal again
    assert_eq!(t.press("q"), KeyResult::Passthrough);
}

#[test]
fn double_prefix_sends_literal() {
    let mut t = T::new("");
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
    assert_eq!(t.press("ctrl+s"), KeyResult::Passthrough);
    assert!(t.e.pending_seq().is_none());
}

#[test]
fn prefix_timeout_and_which_key() {
    let mut t = T::new("[keys]\nprefix_timeout_ms = 1500\n");
    t.press("ctrl+s");
    let start = t.now;
    assert_eq!(t.e.next_deadline(&t.k), Some(start + 400));
    assert_eq!(t.e.tick(&t.k, start + 399), TickResult::Nothing);
    assert!(!t.e.which_key_visible());
    assert_eq!(t.e.tick(&t.k, start + 400), TickResult::ShowWhichKey);
    assert!(t.e.which_key_visible());
    let wk = t.e.which_key(&t.k);
    assert!(wk.iter().any(|e| e.key == "h" && e.title == "Focus left"));
    assert!(wk.iter().any(|e| e.key == "w" && e.more));
    assert!(wk.iter().any(|e| e.key == "⌃S" && e.title == "Send prefix to pane"));
    assert!(wk.iter().any(|e| e.key == "r" && e.group == mmux_model::command::Group::Modes));
    // grouped/sorted by group
    let groups: Vec<_> = wk.iter().map(|e| e.group).collect();
    let mut sorted = groups.clone();
    sorted.sort();
    assert_eq!(groups, sorted);
    assert_eq!(t.e.next_deadline(&t.k), Some(start + 1500));
    assert_eq!(t.e.tick(&t.k, start + 1500), TickResult::TimedOut(vec![]));
    assert!(t.e.pending_seq().is_none());
}

#[test]
fn default_timeout_waits_forever() {
    let mut t = T::new("");
    assert_eq!(t.k.prefix_timeout_ms, 0);
    t.press("ctrl+s");
    assert_eq!(t.e.tick(&t.k, t.now + 10_000_000), TickResult::ShowWhichKey);
    assert_eq!(t.e.tick(&t.k, t.now + 20_000_000), TickResult::Nothing);
    assert_eq!(t.press("z"), cmds(&["zoom"]));
}

#[test]
fn custom_prefix_moves_prefix_bindings() {
    let mut t = T::new("[keys]\nprefix = \"ctrl+b\"\n");
    assert_eq!(t.press("ctrl+s"), KeyResult::Passthrough);
    assert_eq!(t.press("ctrl+b"), KeyResult::Pending);
    assert_eq!(t.press("h"), cmds(&["focus left"]));
}

#[test]
fn modes_resize_repeat_and_exit() {
    let mut t = T::new("");
    t.press("ctrl+s");
    assert_eq!(t.press("r"), cmds(&["mode resize"]));
    assert_eq!(t.e.mode, "resize");
    assert_eq!(t.press("h"), cmds(&["resize left 2"]));
    assert_eq!(t.press("h"), cmds(&["resize left 2"]));
    assert_eq!(t.e.mode, "resize"); // repeat = true keeps the mode
    // non-main modes don't fall through: main bindings don't apply, and (M2) the key
    // isn't typed into the pane either
    assert_eq!(t.press("ctrl+alt+h"), KeyResult::Consumed { commands: vec![] });
    assert_eq!(t.press("x"), KeyResult::Consumed { commands: vec![] });
    assert_eq!(t.e.mode, "resize");
    assert_eq!(t.press("esc"), cmds(&["mode main"]));
    assert_eq!(t.e.mode, "main");
}

#[test]
fn mode_fallthrough_and_one_shot() {
    let mut t = T::new("[mode.resize]\nfallthrough = true\n[mode.service]\nrepeat = false\n");
    t.e.set_mode("resize");
    assert_eq!(t.press("ctrl+alt+h"), cmds(&["focus left"]));
    assert_eq!(t.e.mode, "resize");
    t.e.set_mode("service");
    // service has repeat=false: after one command it returns to main
    assert_eq!(t.press("z"), cmds(&["zoom", "mode main"]));
    assert_eq!(t.e.mode, "main");
    let mut t = T::new("[mode.service]\nrepeat = false\n[mode.service.binding]\nx = \"balance-sizes\"\n");
    t.e.set_mode("service");
    assert_eq!(t.press("x"), cmds(&["balance-sizes"]));
    assert_eq!(t.e.mode, "main");
}

#[test]
fn aerospace_chain_and_g_g_sequences() {
    let mut t = T::new("[keys]\nprefix_timeout_ms = 1500\n[mode.nav.binding]\n\"g g\" = \"focus prev\"\ng = \"focus next\"\nesc = \"mode main\"\n[mode.main.binding]\nalt-n = \"mode nav\"\n");
    assert_eq!(t.press("alt+n"), cmds(&["mode nav"]));
    // `g` is both a binding and a prefix of `g g`: waits
    assert_eq!(t.press("g"), KeyResult::Pending);
    assert_eq!(t.press("g"), cmds(&["focus prev"]));
    assert_eq!(t.press("g"), KeyResult::Pending);
    // timeout runs the exact match
    let now = t.now;
    assert_eq!(t.e.tick(&t.k, now + 2000), TickResult::TimedOut(vec![Command::Focus(mmux_model::command::FocusTarget::Next)]));
    // service mode chain
    let mut t = T::new("");
    t.e.set_mode("service");
    assert_eq!(t.press("esc"), cmds(&["reload-config", "mode main"]));
    assert_eq!(t.e.mode, "main");
}

#[test]
fn ranges_pass_key_as_argument() {
    let mut t = T::new("[mode.main.binding]\n\"alt-a..c\" = \"workspace {}\"\n\"prefix-1..3\" = \"tab\"\n");
    assert_eq!(t.press("alt+b"), cmds(&["workspace b"]));
    t.press("ctrl+s");
    assert_eq!(t.press("2"), cmds(&["tab 2"]));
}

#[test]
fn when_bindings_most_specific_first() {
    let user = r#"
[[keys.command]]
key = "ctrl+g"
type = "mmux"
command = "notify plain"

[[keys.command]]
key = "ctrl+g"
type = "mmux"
command = "notify nvim"
when = "pane.kind == 'nvim'"

[[keys.command]]
key = "ctrl+g"
type = "mmux"
command = "notify nvim-atlas"
when = "pane.kind == 'nvim' && pane.host == 'atlas'"
"#;
    let mut t = T::new(user);
    assert_eq!(t.press("ctrl+g"), cmds(&["notify plain"]));
    t.c.set("pane.kind", "nvim");
    assert_eq!(t.press("ctrl+g"), cmds(&["notify nvim"]));
    t.c.set("pane.host", "atlas");
    assert_eq!(t.press("ctrl+g"), cmds(&["notify nvim-atlas"]));
}

#[test]
fn when_prefix_binding_does_not_hide_plain_prefix_bindings() {
    let user = "[[keys.command]]\nkey = \"prefix+g\"\ntype = \"mmux\"\ncommand = [\"panel toggle git\", \"focus panel git\"]\nwhen = \"pane.worktree != null\"\n";
    let mut t = T::new(user);
    t.c.set("pane.worktree", "/src/app");
    t.press("ctrl+s");
    assert_eq!(t.press("g"), cmds(&["panel toggle git", "focus panel git"]));
    t.press("ctrl+s");
    assert_eq!(t.press("h"), cmds(&["focus left"]));
    // without a worktree the when-binding is inactive
    t.c.0.remove("pane.worktree");
    t.press("ctrl+s");
    assert_eq!(t.press("g"), KeyResult::Consumed { commands: vec![] });
}

#[test]
fn focus_context_bindings() {
    let mut t = T::new("");
    assert_eq!(t.press("s"), KeyResult::Passthrough);
    t.c.set("focus", "git-panel");
    assert_eq!(t.press("s"), cmds(&["git stage hunk"]));
    assert_eq!(t.press("shift+s"), cmds(&["git stage file"]));
    t.c.set("focus", "inspector:diff");
    assert_eq!(t.press("o"), cmds(&["nvim open hunk"]));
}

#[test]
fn passthrough_lists_for_nvim() {
    let user = "[keys]\nfocus_pane_left = \"ctrl+h\"\n[[keys.when]]\nwhen = \"pane.kind == 'nvim'\"\npassthrough = [\"ctrl+h\", \"ctrl+j\", \"ctrl+k\", \"ctrl+l\"]\n";
    let mut t = T::new(user);
    assert_eq!(t.press("ctrl+h"), cmds(&["focus left"]));
    t.c.set("pane.kind", "nvim");
    assert_eq!(t.press("ctrl+h"), KeyResult::Passthrough);
}

#[test]
fn nested_mux_all_but_cmd() {
    let mut t = T::new("");
    t.c.set("pane.program", "herdr");
    // every ctrl/alt key, ⌃S included, goes to the inner mux
    assert_eq!(t.press("ctrl+s"), KeyResult::Passthrough);
    assert_eq!(t.press("ctrl+alt+h"), KeyResult::Passthrough);
    assert_eq!(t.press("ctrl+alt+1"), KeyResult::Passthrough);
    // ⌘ still reaches mmux
    assert_eq!(t.press("cmd+k"), cmds(&["palette"]));
    assert_eq!(t.press("cmd+alt+h"), cmds(&["focus left"]));
    assert_eq!(t.press("cmd+2"), cmds(&["workspace 2"]));
    assert!(t.e.active_passthrough(&t.k, &t.c).is_some_and(|r| r.label.as_deref() == Some("nested-mux")));
    for prog in ["tmux", "zellij", "screen"] {
        t.c.set("pane.program", prog);
        assert_eq!(t.press("ctrl+s"), KeyResult::Passthrough, "{prog}");
    }
    // ssh devbox → herdr detected by title
    t.c.set("pane.program", "ssh").set("pane.title", "devbox: herdr");
    assert_eq!(t.press("ctrl+alt+l"), KeyResult::Passthrough);
    t.c.set("pane.title", "devbox: zsh");
    assert_eq!(t.press("ctrl+alt+l"), cmds(&["focus right"]));
    assert!(t.e.active_passthrough(&t.k, &t.c).is_none());
}

#[test]
fn nested_mux_rule_can_be_overridden() {
    let user = "[[keys.when]]\nwhen = \"pane.program in ['herdr','tmux','zellij','screen'] || pane.title =~ /herdr/\"\npassthrough = []\n";
    let mut t = T::new(user);
    t.c.set("pane.program", "tmux");
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
}

#[test]
fn none_unbinds_and_user_overrides_default() {
    let mut t = T::new("[keys]\nnew_tab = \"none\"\n[mode.main.binding]\nctrl-alt-h = \"balance-sizes\"\n");
    assert_eq!(t.press("ctrl+alt+t"), KeyResult::Passthrough);
    assert_eq!(t.press("cmd+t"), KeyResult::Passthrough);
    assert_eq!(t.press("ctrl+alt+h"), cmds(&["balance-sizes"]));
    // redefining an action replaces all its default keys (herdr semantics)
    let mut t = T::new("[keys]\nzoom_pane = \"ctrl+alt+z\"\n");
    assert_eq!(t.press("ctrl+alt+z"), cmds(&["zoom"]));
    t.press("ctrl+s");
    assert_eq!(t.press("z"), KeyResult::Consumed { commands: vec![] });
    // mode binding "none" unbinds
    let mut t = T::new("[mode.resize.binding]\nh = \"none\"\n");
    t.e.set_mode("resize");
    // unbound in a mode without fallthrough → swallowed (M2)
    assert_eq!(t.press("h"), KeyResult::Consumed { commands: vec![] });
}

#[test]
fn repeat_last_command() {
    let mut t = T::new("");
    assert_eq!(t.press("ctrl+alt+l"), cmds(&["focus right"]));
    t.press("ctrl+s");
    assert_eq!(t.press("period"), cmds(&["focus right"]));
    // repeat doesn't record itself or mode switches
    t.press("ctrl+s");
    t.press("r");
    t.press("l");
    t.press("esc");
    t.press("ctrl+s");
    assert_eq!(t.press("period"), cmds(&["resize right 2"]));
}

#[test]
fn shell_commands_and_ranges() {
    let user = "[[keys.command]]\nkey = \"ctrl+alt+q\"\ntype = \"shell\"\ncommand = \"~/.config/herdr/focus-workspace-position 10\"\ndescription = \"switch workspace 10\"\n";
    let mut t = T::new(user);
    assert_eq!(
        t.press("ctrl+alt+q"),
        KeyResult::Consumed { commands: vec![Command::ExecAndForget("~/.config/herdr/focus-workspace-position 10".into())] }
    );
}

#[test]
fn char_layout_matches_by_character() {
    let mut t = T::new("[keys]\nlayout = \"char\"\n");
    // dvorak: physical H key (keycode 4) produces 'd'
    let e = KeyEvent { keycode: 4, chars: "d".into(), mods: Mods::CTRL | Mods::ALT, repeat: false };
    // nothing bound to ctrl+alt+d
    assert_eq!(t.e.key_event(&t.k, &e, &t.c, 1), KeyResult::Passthrough);
    let e = KeyEvent { keycode: 38, chars: "h".into(), mods: Mods::CTRL | Mods::ALT, repeat: false };
    assert_eq!(t.e.key_event(&t.k, &e, &t.c, 2), cmds(&["focus left"]));
}

#[test]
fn lookup_and_display_bindings() {
    let k = km("");
    let c = ctx();
    let p = Chord::new(Mods::CTRL, Key::Char('s'));
    let h = Chord::plain(Key::Char('h'));
    assert_eq!(k.lookup(&[p, h], &c), Some(vec![parse("focus left").unwrap()]));
    // through a mode: ⌃S r then h
    let r = Chord::plain(Key::Char('r'));
    assert_eq!(k.lookup(&[p, r, h], &c), Some(vec![parse("mode resize").unwrap(), parse("resize left 2").unwrap()]));
    assert_eq!(k.display_binding(&parse("palette").unwrap()).as_deref(), Some("⌘K"));
    assert_eq!(k.display_binding(&parse("resize left 2").unwrap()).as_deref(), Some("⌃S r then h"));
    assert_eq!(k.display_binding(&parse("focus left").unwrap()).as_deref(), Some("⌃⌥H"));
    assert_eq!(km("[keys]\nfocus_pane_left = [\"prefix+h\"]\n").display_binding(&parse("focus left").unwrap()).as_deref(), Some("⌃S h"));
}

#[test]
fn keys_list_export() {
    let k = km("");
    let l = k.list();
    assert_eq!(l.len(), mmux_model::command::registry().len());
    let focus = l.iter().find(|e| e.name == "focus").unwrap();
    assert!(focus.herdr_aliases.contains(&"focus_pane_left".to_string()));
    assert!(focus.default_bindings.iter().any(|b| b == "ctrl+alt+h → focus left"));
    let ws = l.iter().find(|e| e.name == "workspace").unwrap();
    assert!(ws.herdr_aliases.contains(&"switch_workspace".to_string()));
    assert!(ws.default_bindings.iter().any(|b| b == "cmd+9 → workspace 9"));
    let rz = l.iter().find(|e| e.name == "resize").unwrap();
    assert!(rz.default_bindings.iter().any(|b| b == "h (mode resize) → resize left 2"));
    let js = serde_json::to_string(&l).unwrap();
    assert!(js.contains("\"default_bindings\""));
}

#[test]
fn mode_fallthrough_true_still_reaches_main() {
    let mut t = T::new("[mode.resize]\nfallthrough = true\n");
    t.e.set_mode("resize");
    assert_eq!(t.press("ctrl+alt+t"), cmds(&["session new"]));
}

#[test]
fn prefix_in_a_mode_leaves_it_and_arms_the_prefix() {
    // m9: ⌃S inside resize mode is not ignored
    let mut t = T::new("");
    t.press("ctrl+s");
    t.press("r");
    assert_eq!(t.e.mode, "resize");
    assert_eq!(t.press("ctrl+s"), KeyResult::Pending);
    assert_eq!(t.e.mode, "main");
    assert_eq!(t.press("x"), cmds(&["pane close"]));
}
