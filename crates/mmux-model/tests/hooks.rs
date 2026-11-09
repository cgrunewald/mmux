//! Lifecycle hooks, the pure side (docs/hooks.md): `[[hook]]` parsing and validation, resume
//! detection (threshold + one fire per return, fake clock), `when` scoping, the sheet's view /
//! element / route, and the old `[hooks]` lists still firing.

use mmux_model::command::{parse, Command, HooksCmd};
use mmux_model::config::{parse_config, Severity};
use mmux_model::hooks::{self, Blocks, Dismiss, HookAction, HookEvent, HookSheetView, HookUi, OutputTail, Presence, Raised, SheetButton, Signal};
use mmux_model::store::{reduce, AppState, Effect, Intent};

const STRIPE: &str = r#"
[[hook]]
name       = "security-key"
on         = "resume"
idle_after = "2h"
title      = "Touch your security key"
message    = "Tap the key when it blinks"
run        = "ssh-add -K"
ui         = "sheet"
dismiss    = "on-success"
timeout    = "90s"
blocks     = "connect"
then       = ["say key ready"]
on_fail    = ["say key not unlocked"]

[[hook]]
on    = ["startup", "wake"]
title = "Refresh tickets!"
js    = "await mmux.sh.run('kinit -R')"

[[hook]]
on    = "host-connect"
when  = "host =~ /stripe/"
run   = "true"
blocks = "connect"
"#;

fn hooks_of(text: &str) -> (Vec<hooks::HookSpec>, Vec<mmux_model::config::Diagnostic>) {
    let (c, d) = parse_config("config.toml", text);
    (c.map(|c| c.hook).unwrap_or_default(), d)
}

#[test]
fn stripe_example_parses_with_defaults() {
    let (h, d) = hooks_of(STRIPE);
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(h.len(), 3);
    let k = &h[0];
    assert_eq!(k.name, "security-key");
    assert_eq!(k.on, vec![HookEvent::Resume]);
    assert_eq!(k.idle_after, Some(7200));
    assert_eq!(k.action, HookAction::Run("ssh-add -K".into()));
    assert_eq!((k.ui, k.dismiss, k.timeout, k.blocks), (HookUi::Sheet, Dismiss::OnSuccess, 90, Blocks::Connect));
    assert_eq!(k.then[0].value, "say key ready");
    assert_eq!(k.on_fail[0].value, "say key not unlocked");
    assert_eq!(k.loc.line, 2);
    // name from the title; a JS hook draws its own UI (ui none by default); timeout default 2 min
    assert_eq!(h[1].name, "refresh-tickets");
    assert_eq!(h[1].on, vec![HookEvent::Startup, HookEvent::Wake]);
    assert_eq!((h[1].ui, h[1].timeout), (HookUi::None, hooks::DEFAULT_TIMEOUT_S));
    // no name, no title → <event>-<n>; a run hook shows the sheet by default
    assert_eq!(h[2].name, "host-connect-3");
    assert_eq!(h[2].ui, HookUi::Sheet);
    assert!(h[2].pre_connect());
    // resume without idle_after waits 1 h; wake / unlock fire at once
    assert_eq!(h[1].away_needed(HookEvent::Wake), 0);
    let (r, _) = hooks_of("[[hook]]\non = \"resume\"\nrun = \"x\"\n");
    assert_eq!(r[0].away_needed(HookEvent::Resume), 3600);
}

#[test]
fn bad_hooks_are_errors_with_file_line() {
    let text = r#"
[[hook]]
on = "resume"
run = "a"
js = "b"

[[hook]]
on = "lunch"
run = "a"

[[hook]]
on = "startup"
run = "a"
timeout = "soon"

[[hook]]
on = "startup"
title = "nothing"

[[hook]]
name = "dup"
on = "startup"
run = "a"

[[hook]]
name = "dup"
on = "wake"
run = "b"

[[hook]]
on = "startup"
run = "a"
when = "host =~ /x/ and nonsense.field == 1"

[[hook]]
on = "startup"
then = ["frobnicate now"]

[[hook]]
on = "host-disconnect"
run = "a"
blocks = "connect"

[[hook]]
on = "startup"
run = "a"
colour = "red"
"#;
    let (h, d) = hooks_of(text);
    let errs: Vec<String> = d.iter().filter(|x| x.severity == Severity::Error).map(|x| format!("{}:{} {}", x.loc.line, x.loc.col, x.message)).collect();
    let has = |line: usize, frag: &str| errs.iter().any(|e| e.starts_with(&format!("{line}:")) && e.contains(frag));
    assert!(has(5, "mutually exclusive"), "{errs:#?}");
    assert!(has(8, "unknown hook event `lunch`"), "{errs:#?}");
    assert!(has(14, "hook.timeout"), "{errs:#?}");
    assert!(has(16, "does nothing"), "{errs:#?}");
    assert!(has(25, "duplicate hook name `dup`"), "{errs:#?}");
    assert!(has(33, "unknown field `nonsense.field`"), "{errs:#?}");
    assert!(has(37, "hook command `frobnicate now`"), "{errs:#?}");
    assert!(has(42, "host-disconnect"), "{errs:#?}");
    // unknown keys warn, and that hook is kept
    assert!(d.iter().any(|x| x.severity == Severity::Warning && x.loc.line == 47 && x.message.contains("hook.colour")), "{d:?}");
    // only the valid hooks survive: the first `dup` and the one with the unknown key
    assert_eq!(h.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), vec!["dup", "startup-10"]);
    // the error's file is the config file (config check prints file:line:col)
    assert!(d.iter().all(|x| x.loc.file == "config.toml"));
}

#[test]
fn old_hooks_lists_parse_and_fire_unchanged() {
    let mut s = AppState::new();
    let fx = reduce(&mut s, Intent::ConfigLoaded { file: "config.toml".into(), text: "[hooks]\nafter-startup = [\"say booted\"]\n\n[[hook]]\non = \"startup\"\nrun = \"true\"\n".into() });
    assert!(s.config_diagnostics.is_empty(), "{:?}", s.config_diagnostics);
    drop(fx);
    reduce(&mut s, Intent::Startup);
    assert_eq!(s.say.as_deref(), Some("booted"), "[hooks] after-startup still runs its commands");
    assert_eq!(s.active.config.hook.len(), 1);
}

fn spec(text: &str) -> Vec<hooks::HookSpec> {
    let (h, d) = hooks_of(text);
    assert!(d.iter().all(|x| !x.is_error()), "{d:?}");
    h
}

const H: u64 = 3_600_000;

#[test]
fn resume_fires_after_the_threshold_once_per_return() {
    let hs = spec("[[hook]]\nname = \"key\"\non = \"resume\"\nidle_after = \"2h\"\nrun = \"x\"\n\n[[hook]]\nname = \"short\"\non = \"resume\"\nidle_after = \"10m\"\nrun = \"y\"\n");
    let mut p = Presence::default();
    let fire = |p: &mut Presence, sig: Signal, now: u64| -> Vec<String> {
        let mut out = vec![];
        for r in p.observe(sig) {
            if r.event == HookEvent::Resume {
                out.extend(p.due(&hs, r, now));
            }
        }
        out
    };
    let mut now = 10 * H;
    // idle 30 min: only the 10 min hook
    assert_eq!(fire(&mut p, Signal::Active { idle_ms: H / 2 }, now), vec!["short"]);
    // 1 h of sleep, then the first key press (idle covers the sleep): one return, nothing new
    now += H;
    assert_eq!(fire(&mut p, Signal::Wake { slept_ms: H }, now), vec!["short"]);
    assert!(fire(&mut p, Signal::Active { idle_ms: H + 5_000 }, now + 5_000).is_empty(), "debounce: same return");
    // locked, slept 3 h: wake while locked fires nothing; the unlock is the return (both hooks, once)
    now += 4 * H;
    assert!(fire(&mut p, Signal::Lock, now - 3 * H - 60_000).is_empty());
    assert!(fire(&mut p, Signal::Wake { slept_ms: 3 * H }, now).is_empty(), "screen still locked");
    assert_eq!(fire(&mut p, Signal::Unlock { locked_ms: 3 * H + 60_000 }, now + 10_000), vec!["key", "short"]);
    assert!(fire(&mut p, Signal::Active { idle_ms: 3 * H }, now + 12_000).is_empty(), "debounce: the key press after unlock");
    // input while locked never counts
    assert!(fire(&mut p, Signal::Lock, now + H).is_empty());
    assert!(fire(&mut p, Signal::Active { idle_ms: 5 * H }, now + 2 * H).is_empty());
    assert_eq!(fire(&mut p, Signal::Unlock { locked_ms: 2 * H + H / 2 }, now + 3 * H + H / 2), vec!["key", "short"]);
    // leaving again (a short break) is a new return for the short hook only
    now += 4 * H;
    assert_eq!(fire(&mut p, Signal::Active { idle_ms: 20 * 60_000 }, now), vec!["short"]);
    // below every threshold: nothing
    assert!(fire(&mut p, Signal::Active { idle_ms: 60_000 }, now + 2 * H).is_empty());
}

#[test]
fn wake_and_unlock_hooks_fire_per_event() {
    let hs = spec("[[hook]]\nname = \"w\"\non = \"wake\"\nrun = \"x\"\n\n[[hook]]\nname = \"u\"\non = \"unlock\"\nidle_after = \"5m\"\nrun = \"y\"\n");
    let mut p = Presence::default();
    let raised = p.observe(Signal::Wake { slept_ms: 1_000 });
    assert_eq!(raised[0], Raised { event: HookEvent::Wake, away_ms: 1_000 });
    assert_eq!(p.due(&hs, raised[0], 1), vec!["w"]);
    assert_eq!(p.due(&hs, raised[0], 2), vec!["w"], "a raw wake hook fires on every wake");
    p.observe(Signal::Lock);
    let r = p.observe(Signal::Unlock { locked_ms: 60_000 });
    assert!(p.due(&hs, r[0], 3).is_empty(), "locked 1 min < idle_after 5 min");
    p.observe(Signal::Lock);
    let r = p.observe(Signal::Unlock { locked_ms: 600_000 });
    assert_eq!(p.due(&hs, r[0], 4), vec!["u"]);
    assert_eq!(Signal::parse("wake 3600"), Some(Signal::Wake { slept_ms: 3_600_000 }));
    assert_eq!(Signal::parse("unlock"), Some(Signal::Unlock { locked_ms: 0 }));
    assert_eq!(Signal::parse("network"), None);
}

#[test]
fn when_scopes_host_events() {
    let hs = spec(STRIPE);
    let s = AppState::new();
    let h = &hs[2];
    assert!(hooks::when_ok(&s, h, HookEvent::HostConnect, Some("stripe-devbox"), 0));
    assert!(!hooks::when_ok(&s, h, HookEvent::HostConnect, Some("atlas"), 0));
    assert!(hooks::when_ok(&s, &hs[0], HookEvent::Resume, None, 0), "no when = always");
}

#[test]
fn system_reports_parse_and_are_not_recorded() {
    for (t, want) in [("system wake", "wake"), ("system wake 3600", "wake 3600"), ("system unlock 90", "unlock 90"), ("system lock", "lock"), ("system active 7200", "active 7200"), ("system network", "network")] {
        let c = parse(t).unwrap();
        assert_eq!(c, Command::System(want.into()), "{t}");
        assert_eq!(c.to_string(), t, "round trip");
        assert!(!c.recordable(), "{t}: the Mac's reports are not `repeat`-able");
    }
    assert!(parse("system active").is_err());
    assert!(parse("system lunch").is_err());
}

#[test]
fn hooks_commands_parse_and_run_through_effects() {
    assert_eq!(parse("hooks run security-key").unwrap(), Command::Hooks(HooksCmd::Run("security-key".into())));
    assert_eq!(parse("hooks press retry").unwrap().to_string(), "hooks press retry");
    assert!(!parse("hooks press retry").unwrap().recordable());
    assert!(parse("hooks run security-key").unwrap().recordable());
    assert!(parse("hooks").is_err());
    let mut s = AppState::new();
    let fx = reduce(&mut s, Intent::Command { text: "hooks run security-key".into() });
    assert!(fx.contains(&Effect::Hooks { cmd: HooksCmd::Run("security-key".into()) }), "{fx:?}");
}

#[test]
fn sheet_view_element_tree_and_buttons_route() {
    let mut s = AppState::new();
    s.hook_sheet = Some(HookSheetView {
        id: "sheet.hook".into(),
        hook: "security-key".into(),
        title: "Touch your security key".into(),
        message: "Tap the key when it blinks".into(),
        state: "failed".into(),
        status: "Exited with status 1".into(),
        output: vec!["sign_and_send_pubkey: signing failed".into()],
        buttons: vec![SheetButton::new("skip", "Skip", false), SheetButton::new("retry", "Retry", true)],
        queued: 0,
    });
    let vm = s.view();
    assert_eq!(vm.hook.as_ref().unwrap().buttons[1].key(), "retry");
    let tree = s.element_tree(vm.windows[0].id);
    let ids: Vec<String> = tree.flatten().iter().map(|e| e.id.clone()).collect();
    for id in ["sheet.hook", "sheet.hook.output", "sheet.hook.button:skip", "sheet.hook.button:retry"] {
        assert!(ids.iter().any(|x| x == id), "{id} in {ids:?}");
    }
    let cmds = mmux_model::registry::route_click(&s, "sheet.hook.button:retry", 1).unwrap();
    assert_eq!(cmds, vec![Command::Hooks(HooksCmd::Press("retry".into()))]);
}

#[test]
fn output_tail_strips_escapes_and_keeps_the_end() {
    let mut t = OutputTail::default();
    t.push("\u{1b}[1;32mConfirm user presence\u{1b}[0m for key\r\n");
    t.push("progress 10%\rprogress 100%\n");
    t.push("partial");
    assert_eq!(t.tail(8), vec!["Confirm user presence for key", "progress 100%", "partial"]);
    for i in 0..500 {
        t.push(&format!("line {i}\n"));
    }
    assert_eq!(t.lines.len(), hooks::KEEP_LINES);
    assert_eq!(t.tail(2), vec!["line 498", "line 499"], "the empty partial isn't a line");
}
