use mmux_model::expr::*;

fn ctx() -> MapContext {
    let mut c = MapContext::default();
    c.set("focus", "pane")
        .set("pane.kind", "nvim")
        .set("pane.program", "herdr")
        .set("pane.title", "herdr — main")
        .set("pane.host", "atlas")
        .set("pane.alt_screen", true)
        .set("mode", "main")
        .set("workspace", "2")
        .set("pane(atlas/01JD7).text", "running…\ntest result: ok")
        .set("host(prod-box).state", "connected")
        .set("idle", true);
    c.0.insert("count".into(), Value::Num(3.0));
    c
}

fn t(src: &str) -> bool {
    let e = parse(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    eval_bool(&e, &ctx())
}

#[test]
fn comparisons() {
    assert!(t("pane.kind == 'nvim'"));
    assert!(t("pane.kind != \"shell\""));
    assert!(!t("pane.kind == 'shell'"));
    assert!(t("focus == 'pane' && mode == 'main'"));
    assert!(t("focus == 'sidebar' || pane.host == 'atlas'"));
    assert!(t("!(focus == 'sidebar')"));
    assert!(t("not (focus == 'sidebar') and workspace == 2"));
    assert!(t("pane.worktree == null"));
    assert!(t("pane.alt_screen"));
    assert!(t("pane.alt_screen == true"));
    assert!(t("count >= 3 && count < 4 && count > 2.5 && count <= 3"));
}

#[test]
fn in_and_regex() {
    assert!(t("pane.program in ['herdr','tmux','zellij','screen']"));
    assert!(!t("pane.kind in ['herdr','tmux']"));
    assert!(t("pane.title =~ /herdr/"));
    assert!(t("pane.title =~ /HERDR/i"));
    assert!(!t("pane.title =~ /^tmux/"));
    assert!(t("pane.title !~ /^tmux/"));
    assert!(t("pane.program in ['herdr','tmux','zellij','screen'] || pane.title =~ /herdr/"));
    // regex never matches null
    assert!(!t("pane.worktree =~ /.*/"));
}

#[test]
fn wait_style_calls() {
    assert!(t("pane('atlas/01JD7').text =~ /test result/"));
    assert!(t("host('prod-box').state == 'connected'"));
    assert!(t("idle"));
    assert!(!t("host('nope').state == 'connected'"));
}

#[test]
fn precedence() {
    // && binds tighter than ||
    assert!(t("focus == 'x' && false || true"));
    assert!(!t("focus == 'x' && (false || true)"));
}

#[test]
fn parse_errors_have_offsets() {
    let e = parse("pane.kind == ").unwrap_err();
    assert!(e.message.contains("end of expression"), "{e}");
    let e = parse("pane.kind = 'x'").unwrap_err();
    assert_eq!(e.offset, 10);
    let e = parse("pane.kind == 'x").unwrap_err();
    assert!(e.message.contains("unterminated string"));
    let e = parse("a =~ /[/").unwrap_err();
    assert!(e.message.contains("bad regex"));
    let e = parse("a b").unwrap_err();
    assert!(e.message.contains("after expression"));
    assert!(parse("a in 3").is_err());
    assert!(parse("a =~ 3").is_err());
    assert!(parse("").is_err());
    assert!(parse("a & b").is_err());
    assert!(parse("/x/q").is_err());
}

#[test]
fn schema_check_at_load() {
    let s = Schema::when();
    assert!(compile("pane.kind == 'nvim'", &s).is_ok());
    assert!(compile("focus == 'git-panel'", &s).is_ok());
    assert!(compile("focus == 'plugin:todo'", &s).is_ok());
    assert!(compile("focus == 'inspector:diff'", &s).is_ok());
    let e = compile("pane.kidn == 'nvim'", &s).unwrap_err();
    assert!(e.message.contains("unknown field `pane.kidn`"), "{e}");
    let e = compile("focus == 'gitpanel'", &s).unwrap_err();
    assert!(e.message.contains("focus is never"), "{e}");
    assert!(compile("idle", &s).is_err());
    assert!(compile("idle && pane('a/b').text =~ /x/ && host('h').state == 'connected'", &Schema::wait()).is_ok());
    assert!(compile("focus.pane.host == 'atlas'", &Schema::wait()).is_ok());
}

#[test]
fn specificity_orders() {
    let a = parse("pane.kind == 'nvim'").unwrap();
    let b = parse("pane.kind == 'nvim' && focus == 'pane'").unwrap();
    let c = parse("pane.kind == 'nvim' || focus == 'pane'").unwrap();
    assert!(specificity(&b) > specificity(&a));
    assert_eq!(specificity(&c), 1);
}

#[test]
fn display_roundtrip() {
    for src in [
        "pane.program in ['herdr', 'tmux'] || pane.title =~ /herdr/",
        "!(focus == 'pane') && mode != 'resize'",
        "pane('atlas/01').text =~ /ok/",
    ] {
        let e = parse(src).unwrap();
        let again = parse(&e.to_string()).unwrap();
        assert_eq!(e, again, "{src} -> {e}");
    }
}
