use mmux_model::command::*;
use mmux_model::layout::{Dir, SplitDir};

fn p(s: &str) -> Command {
    parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

/// Every command form from the §13 command table parses, and Display round-trips.
#[test]
fn every_command_in_the_table() {
    let all = [
        "focus left", "focus down", "focus up", "focus right", "focus next", "focus prev", "focus last",
        // f62: popover / sheet / click commands (CONTRACTS §19)
        "palette close", "palette accept", "palette accept 3", "palette move -1", "palette move +1",
        "picker close", "picker accept", "picker accept 2", "picker move +1", "picker host forge", "picker all",
        "connect cancel", "connect remember on", "connect remember off", "connect submit 'pass word'",
        "toast dismiss 4", "host reconnect forge", "press '<C-s>'", "copy 'mmux relay allow x'", "open README.md", "open src/a.rs --pane forge/01JD7",
        "send-keys --pane forge/01JD7 '<C-c>'", "nvim open hunk --keep-focus", "say --ttl 6000 hello", "notify --system done", "talk 'look at this'",
        "about", "quit", "session open main", "inspector tab 2", "agents focus forge/01JD7", "agents filter all", "agents attach as-01JFXA0000000000000000FAC1 --workspace 2 --background",
        "apps rm gh-prs", "apps panel gh-prs/main", "apps consent approve", "apps consent cancel", "apps consent toggle forge:pane.spawn",
        "plugin reload", "plugin action 2", "gh-prs.refresh", "gh-prs.refresh org/repo",
        "focus pane atlas/01JD7", "focus panel git", "focus agent next", "focus agent prev",
        "move left", "move down", "move up", "move right",
        "swap left", "swap down", "swap up", "swap right",
        "join-with left", "join-with down", "join-with up", "join-with right",
        "split right", "split down", "split right --host forge", "split down --host forge --cmd 'make test'",
        "split left", "split up",
        "resize left 2", "resize down 2", "resize up 2", "resize right 2", "resize smart -50", "resize smart +50", "resize smart-opposite +5",
        "balance-sizes", "zoom", "flatten-tab",
        "layout tiles horizontal vertical", "layout accordion horizontal vertical", "layout tiles", "layout v_accordion",
        "workspace 1", "workspace a", "workspace-back-and-forth", "move-pane-to-workspace 3",
        "tab new", "tab next", "tab prev", "tab close", "tab rename", "tab rename build logs", "tab 3",
        "pane new", "pane new --host forge", "pane new --kind nvim", "pane new --host atlas --kind nvim",
        "pane close", "pane kill", "pane respawn", "pane detach", "pane mark herdr",
        "session new", "session new api --host atlas", "session attach main", "session rename", "session rename web",
        "session select 3", "session switch", "session back-and-forth", "focus pane hints", "focus index 2", // GH #29
        "send-keys '<C-c>'", "send-prefix",
        "worktree new", "worktree new --branch fix-123", "worktree new --branch fix --base main --prompt", "worktree new --prompt",
        "git stage hunk", "git stage file", "git unstage hunk", "git unstage file", "git commit --prompt", "git commit --message 'fix: x'",
        "nvim open", "nvim open hunk", "nvim open file",
        "palette", "panel toggle git", "panel toggle sidebar", "mode resize", "mode main", "reload-config",
        "exec-and-forget open -a Safari", "notify build done", "plugin todo.add milk eggs",
        "inspector toggle", "inspector picker", "inspector next", "inspector prev", "inspector pin", "inspector close",
        "inspector open page forge:~/src/mmux/docs/design.html", "inspector open diff atlas:/src/app",
        "repeat", "talk", "cancel", "say hello world",
        "pair-phone", "pair-phone toggle atlas", "pair-phone label", "pair-phone label 'Work phone'", "pair-phone regenerate", "pair-phone close",
    ];
    for s in all {
        let c = p(s);
        let shown = c.to_string();
        let again = p(&shown);
        assert_eq!(c, again, "{s} -> {shown}");
        assert!(!c.title().is_empty());
        assert!(registry().iter().any(|r| r.name == c.spec_name()), "no registry entry for {s}");
    }
}

#[test]
fn parsed_shapes() {
    assert_eq!(p("focus left"), Command::Focus(FocusTarget::Dir(Dir::Left)));
    assert_eq!(p("split right --host forge"), Command::Split { dir: SplitDir::Right, host: Some("forge".into()), cmd: None });
    assert_eq!(p("split down --cmd=htop"), Command::Split { dir: SplitDir::Down, host: None, cmd: Some("htop".into()) });
    assert_eq!(p("resize smart -50"), Command::Resize { target: ResizeTarget::Smart, amount: -50 });
    assert_eq!(p("resize smart +50"), Command::Resize { target: ResizeTarget::Smart, amount: 50 });
    assert_eq!(p("workspace --position 10"), Command::Workspace("10".into()));
    assert_eq!(p("workspace focus --position 10"), Command::Workspace("10".into()));
}

#[test]
fn pair_phone_shapes() {
    assert_eq!(p("pair-phone"), Command::PairPhone(PairCmd::Open));
    assert_eq!(p("pair-phone toggle prod-box"), Command::PairPhone(PairCmd::Toggle("prod-box".into())));
    assert_eq!(p("pair-phone label"), Command::PairPhone(PairCmd::Label(None)));
    assert_eq!(p("pair-phone label 'Work phone'"), Command::PairPhone(PairCmd::Label(Some("Work phone".into()))));
    assert_eq!(p("pair-phone regenerate"), Command::PairPhone(PairCmd::Regenerate));
    assert_eq!(p("pair-phone close"), Command::PairPhone(PairCmd::Close));
    assert!(parse("pair-phone toggle").is_err());
    assert!(parse("pair-phone fly").is_err());
    assert!(p("pair-phone").in_palette() && p("pair-phone").recordable());
    for s in ["pair-phone toggle atlas", "pair-phone label x", "pair-phone regenerate", "pair-phone close"] {
        assert!(!p(s).in_palette() && !p(s).recordable(), "{s}");
    }
    assert_eq!(p("pair-phone").title(), "Pair a phone…");
}

#[test]
fn aerospace_names_accepted() {
    assert_eq!(p("flatten-workspace-tree"), Command::FlattenTab);
    assert_eq!(p("move-node-to-workspace 2"), Command::MovePaneToWorkspace("2".into()));
}

#[test]
fn herdr_aliases_all_resolve() {
    for a in herdr_aliases() {
        let s = a.expand(Some("3"));
        let c = parse(&s).unwrap_or_else(|e| panic!("alias {} -> {s}: {e}", a.name));
        // the alias name itself is also a command
        let via = if a.takes_arg { parse(&format!("{} 3", a.name)) } else { parse(a.name) };
        assert_eq!(via.unwrap(), c, "{}", a.name);
    }
    assert_eq!(p("switch_workspace 4"), Command::Workspace("4".into()));
    assert_eq!(p("focus_pane_left"), Command::Focus(FocusTarget::Dir(Dir::Left)));
    assert!(parse("switch_workspace").is_err());
}

#[test]
fn registry_examples_parse() {
    for s in registry() {
        assert!(!s.examples.is_empty(), "{} has no examples", s.name);
        for e in s.examples {
            let c = parse(e).unwrap_or_else(|err| panic!("{e}: {err}"));
            assert_eq!(c.spec_name(), s.name, "{e}");
        }
    }
}

#[test]
fn chains() {
    let v = parse_chain("reload-config; mode main").unwrap();
    assert_eq!(v, vec![Command::ReloadConfig, Command::Mode("main".into())]);
    assert!(parse_chain("  ").is_err());
}

#[test]
fn errors() {
    for (s, frag) in [
        ("", "empty"),
        ("fly away", "unknown command"),
        ("focus sideways", "usage"),
        ("split right --bogus x", "unknown flag"),
        ("split right --host", "needs a value"),
        ("resize left", "usage"),
        ("resize left x", "bad amount"),
        ("layout diagonal", "unknown layout"),
        ("tab 0", "usage"),
        ("pane new --kind emacs", "unknown pane kind"),
        ("git push", "usage"),
        ("plugin nodot", "usage"),
        ("inspector open movie x:y", "unknown resource kind"),
        ("zoom please", "unexpected"),
        ("notify 'unterminated", "unterminated"),
        ("send-keys <Q-x>", "send-keys"),
        ("mode", "usage"),
    ] {
        let e = parse(s).unwrap_err();
        assert!(e.message.contains(frag), "{s:?}: {e}");
    }
}

#[test]
fn tokenizer_quotes() {
    assert_eq!(tokenize(r#"a 'b c' "d \"e\"" f\ g"#).unwrap(), vec!["a", "b c", "d \"e\"", "f g"]);
    let c = p(r#"notify "it's done""#);
    assert_eq!(c, Command::Notify("it's done".into()));
    assert_eq!(p(&c.to_string()), c);
}

#[test]
fn groups() {
    assert_eq!(p("focus left").group(), Group::Focus);
    assert_eq!(p("split right").group(), Group::Layout);
    assert_eq!(p("tab new").group(), Group::Tabs);
    assert_eq!(p("inspector toggle").group(), Group::Inspector);
    assert_eq!(p("mode resize").group(), Group::Modes);
}

/// GH #29: the session keys' commands: typed, in the registry, herdr-style action names.
#[test]
fn session_key_commands() {
    assert_eq!(p("session select 3"), Command::Session(SessionCmd::Select(3)));
    assert_eq!(p("session switch"), Command::Session(SessionCmd::Switch));
    assert_eq!(p("session back-and-forth"), Command::Session(SessionCmd::BackAndForth));
    assert_eq!(p("focus pane hints"), Command::Focus(FocusTarget::Hints));
    assert_eq!(p("focus pane atlas/01JD7"), Command::Focus(FocusTarget::Pane("atlas/01JD7".into())));
    assert_eq!(p("focus index 4"), Command::Focus(FocusTarget::Index(4)));
    for bad in ["session select", "session select 0", "session select x", "session select 1 2", "session switch now", "focus index", "focus index 0"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert_eq!(p("select_session 2"), p("session select 2"));
    assert_eq!(p("switch_session"), p("session switch"));
    assert_eq!(p("last_session"), p("session back-and-forth"));
    assert_eq!(p("focus_pane_hints"), p("focus pane hints"));
    for (c, name) in [("session select 1", "session select"), ("session switch", "session switch"), ("session back-and-forth", "session back-and-forth"), ("focus pane hints", "focus pane hints"), ("focus index 1", "focus index")] {
        assert_eq!(p(c).spec_name(), name);
        assert!(registry().iter().any(|r| r.name == name), "{name}");
    }
    let sel = registry().iter().find(|r| r.name == "session select").unwrap();
    assert_eq!(sel.args.len(), 1);
    assert_eq!(sel.args[0].kind, ArgType::Int);
    // a key / row command, not a palette row; the switcher and back-and-forth are
    assert!(!p("session select 1").in_palette() && !p("focus index 1").in_palette());
    assert!(p("session switch").in_palette() && p("session back-and-forth").in_palette() && p("focus pane hints").in_palette());
    // titles don't collide with `tab prev` ("Previous session")
    assert_ne!(p("session back-and-forth").title(), p("tab prev").title());
}
