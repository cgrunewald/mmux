//! Paste pure decisions (harness/agents/CONTRACTS.md §11 items 1–4, §8, §13.7).

use mmux_model::config::{parse_config, Diagnostic};
use mmux_model::paste::*;
use mmux_model::store::{reduce, AppState, Intent};

// ---------------------------------------------------------------- quoting

#[test]
fn quoting_table() {
    let table: &[(&str, &str)] = &[
        ("/home/me/.cache/mmux/paste/1a2b3c4d-shot.png", "/home/me/.cache/mmux/paste/1a2b3c4d-shot.png"),
        ("~/a+b-c_d.png", "~/a+b-c_d.png"),
        ("/tmp/Screen Shot 1.png", "'/tmp/Screen Shot 1.png'"),
        ("/tmp/it's.png", r"'/tmp/it'\''s.png'"),
        ("/tmp/''", r"'/tmp/'\'''\'''"),
        ("/tmp/\"q\".png", "'/tmp/\"q\".png'"),
        ("/tmp/$HOME.png", "'/tmp/$HOME.png'"),
        ("/tmp/`id`.png", "'/tmp/`id`.png'"),
        ("/tmp/a;b&c|d.png", "'/tmp/a;b&c|d.png'"),
        ("/tmp/*.png", "'/tmp/*.png'"),
        ("/tmp/日本.png", "'/tmp/日本.png'"),
        ("/tmp/é.png", "'/tmp/é.png'"),
        ("/tmp/a\nb", "'/tmp/a\nb'"),
        ("/tmp/a\\b", r"'/tmp/a'\\'b'"),
        ("", "''"),
    ];
    for (p, want) in table {
        assert_eq!(quote_path(p), *want, "quote_path({p:?})");
    }
}

#[test]
fn quoted_paths_round_trip_through_sh() {
    // the real shell is the judge: each quoted path must come back as one word, unchanged
    let paths: Vec<String> = ["/tmp/a b.png", "/tmp/it's.png", "/tmp/$HOME `x`.png", "/tmp/日本 'q'.png", "/plain/p.png"].map(String::from).to_vec();
    let script = format!("for a in {}; do printf '%s\\0' \"$a\"; done", paste_text(&paths));
    let out = std::process::Command::new("/bin/sh").arg("-c").arg(&script).env_clear().output().expect("sh");
    let got: Vec<String> = String::from_utf8(out.stdout).unwrap().split('\0').filter(|s| !s.is_empty()).map(String::from).collect();
    assert_eq!(got, paths);
}

/// fish reads `\\` and `\'` as escapes even inside single quotes, so a backslash in a path (a HOME or
/// XDG_CACHE_HOME with one) must not sit inside the quotes: every shell a pane runs gets the path back.
#[test]
fn quoted_paths_round_trip_through_bash_zsh_fish() {
    let paths: Vec<String> = ["/h/a\\\\b/x.png", "/h/a\\'b/x.png", "/h/end\\", "/h/n\\nq'x $y `z` ü.png", "/tmp/a b.png", "/plain/p.png"].map(String::from).to_vec();
    let mut ran = 0;
    for (sh, flag) in [("/bin/sh", "-c"), ("/bin/bash", "-c"), ("/opt/homebrew/bin/bash", "-c"), ("/bin/zsh", "-fc"), ("/usr/bin/zsh", "-fc"), ("/opt/homebrew/bin/fish", "-c"), ("/usr/bin/fish", "-c"), ("/usr/local/bin/fish", "-c")] {
        if !std::path::Path::new(sh).exists() {
            continue;
        }
        ran += 1;
        let script = format!("for a in {}; printf '%s\\0' \"$a\"; end", paste_text(&paths));
        let script = if sh.ends_with("fish") { script } else { script.replacen("; printf", "; do printf", 1).replace("; end", "; done") };
        let out = std::process::Command::new(sh).arg(flag).arg(&script).env_clear().output().expect(sh);
        let got: Vec<String> = String::from_utf8_lossy(&out.stdout).split('\0').filter(|s| !s.is_empty()).map(String::from).collect();
        assert_eq!(got, paths, "{sh}: {script}\n{}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(ran >= 1);
}

/// A path paste ends with one space (two pastes in a row stay two words); nothing for no paths.
#[test]
fn path_input_ends_with_one_space() {
    assert_eq!(path_input(&["/a/b.png".into(), "/c d/e.png".into()]), "/a/b.png '/c d/e.png' ");
    assert_eq!(path_input(&["/a.png".into()]), "/a.png ");
    assert_eq!(path_input(&[]), "");
}

#[test]
fn paste_text_joins_with_spaces_no_newline() {
    let t = paste_text(&["/a/b.png".into(), "/c d/e.png".into()]);
    assert_eq!(t, "/a/b.png '/c d/e.png'");
    assert!(!t.ends_with('\n'));
    assert_eq!(paste_text(&[]), "");
}

// ---------------------------------------------------------------- decide

fn tgt(app: Option<&str>, fg: Option<&str>, local: bool, files: bool, os: &str) -> PasteTarget {
    PasteTarget {
        host: "atlas".into(),
        agent_app: app.map(String::from),
        foreground: fg.map(String::from),
        host_is_local: local,
        host_has_files: files,
        host_os: os.into(),
        config: PasteConfig::default(),
    }
}

fn ctrl_v_cfg() -> PasteConfig { PasteConfig { clipboard_bridge: true, agent_ctrl_v: true, ..PasteConfig::default() } }

#[test]
fn decide_table() {
    use PasteMode::*;
    let refuse_old = Refuse("atlas: mmuxd can't receive files · update with `mmux host test atlas`".into());
    let ssh_warn = Some("path is on atlas, the pane runs ssh".to_string());
    let codex_warn = Some(CODEX_PATH_WARN.to_string());
    let cases: Vec<(&str, PasteTarget, PasteMode, Option<String>)> = vec![
        ("claude remote", tgt(Some("claude"), Some("claude"), false, true, "linux"), Path, None),
        ("codex remote warns (§13.7)", tgt(Some("codex"), Some("codex"), false, true, "linux"), Path, codex_warn.clone()),
        ("vim", tgt(None, Some("vim"), false, true, "linux"), Path, None),
        ("shell", tgt(None, Some("zsh"), false, true, "macos"), Path, None),
        ("ssh warns, still pastes", tgt(None, Some("ssh"), false, true, "linux"), Path, ssh_warn.clone()),
        ("ssh by full path", tgt(None, Some("/usr/bin/ssh"), false, true, "linux"), Path, ssh_warn.clone()),
        ("mosh", tgt(None, Some("mosh-client"), false, true, "linux"), Path, Some("path is on atlas, the pane runs mosh-client".into())),
        ("et", tgt(None, Some("et"), true, false, "macos"), Path, Some("path is on atlas, the pane runs et".into())),
        ("no files cap refuses", tgt(Some("claude"), Some("claude"), false, false, "linux"), refuse_old.clone(), None),
        ("no files cap refuses even ssh", tgt(None, Some("ssh"), false, false, "linux"), refuse_old, None),
        ("local without cap", tgt(Some("claude"), None, true, false, "macos"), Path, None),
        ("local codex", tgt(Some("codex"), None, true, false, "macos"), Path, codex_warn),
    ];
    for (name, t, mode, warn) in cases {
        assert_eq!(decide(&t), PasteDecision { mode, warn }, "{name}");
    }
}

#[test]
fn ctrl_v_needs_claude_linux_bridge_and_opt_in() {
    let mut t = tgt(Some("claude"), Some("claude"), false, true, "linux");
    t.config = ctrl_v_cfg();
    assert_eq!(decide(&t).mode, PasteMode::CtrlV);
    for (why, f) in [
        ("macos host", Box::new(|t: &mut PasteTarget| t.host_os = "macos".into()) as Box<dyn Fn(&mut PasteTarget)>),
        ("bridge off", Box::new(|t: &mut PasteTarget| t.config.clipboard_bridge = false)),
        ("agent_ctrl_v off", Box::new(|t: &mut PasteTarget| t.config.agent_ctrl_v = false)),
        ("codex", Box::new(|t: &mut PasteTarget| t.agent_app = Some("codex".into()))),
        ("nested ssh", Box::new(|t: &mut PasteTarget| t.foreground = Some("ssh".into()))),
    ] {
        let mut x = t.clone();
        f(&mut x);
        assert_eq!(decide(&x).mode, PasteMode::Path, "{why}");
    }
    let mut x = t.clone();
    x.host_has_files = false;
    assert!(matches!(decide(&x).mode, PasteMode::Refuse(_)), "old daemon can't stage the image either");
}

#[test]
fn bridge_override_feeds_the_target_config() {
    let cfg = PasteConfig::default();
    let mut st = PasteState::default();
    assert!(!st.bridge_on(&cfg));
    st.bridge = Some(true);
    assert!(st.bridge_on(&cfg));
    st.bridge = Some(false);
    assert!(!st.bridge_on(&PasteConfig { clipboard_bridge: true, ..cfg }));
}

#[test]
fn disabled_refuses() {
    let mut t = tgt(Some("claude"), None, true, true, "macos");
    t.config.enabled = false;
    assert!(matches!(decide(&t).mode, PasteMode::Refuse(m) if m.contains("enabled = false")));
}

// ---------------------------------------------------------------- toasts

fn at(s: &mut AppState, now_ms: u64) { reduce(s, Intent::Tick { now_ms }); }

fn progress(s: &mut AppState, id: u64, pct: Option<u8>, done: bool, error: Option<&str>) {
    let text = if done { "Pasted 2 images to atlas" } else { "Uploading 2 images to atlas" }.to_string();
    reduce(s, Intent::PasteProgress { id, text, pct, done, error: error.map(String::from) });
}

fn paste_toasts(s: &AppState) -> Vec<(String, String)> {
    s.toasts.iter().filter(|t| t.key.as_deref().is_some_and(|k| k.starts_with("paste:"))).map(|t| (t.text.clone(), t.level.clone())).collect()
}

#[test]
fn big_paste_toast_replaced_in_place_then_gone_2s_after_done() {
    let mut s = AppState::new();
    at(&mut s, 10_000);
    begin(&mut s, 7, 3 * 1024 * 1024, 10_000);
    progress(&mut s, 7, Some(10), false, None);
    assert_eq!(paste_toasts(&s), vec![("Uploading 2 images to atlas · 10%".into(), "info".into())], "≥ 512 KiB shows at once");
    s.push_toast("other".into(), "info", None);
    progress(&mut s, 7, Some(63), false, None);
    assert_eq!(paste_toasts(&s), vec![("Uploading 2 images to atlas · 63%".into(), "info".into())], "one toast per id");
    assert_eq!(s.toasts.iter().filter(|t| t.key.as_deref() == Some("paste:7")).count(), 1);
    assert_eq!(toast_element_id(s.toasts.last().unwrap().key.as_deref().unwrap()).as_deref(), Some("toast.paste:7"));
    at(&mut s, 10_300);
    progress(&mut s, 7, Some(100), true, None);
    assert_eq!(paste_toasts(&s), vec![("Pasted 2 images to atlas".into(), "info".into())]);
    assert_eq!(s.paste.next_deadline(), Some(10_300 + LINGER_MS));
    progress(&mut s, 7, Some(90), false, None);
    assert_eq!(paste_toasts(&s), vec![("Pasted 2 images to atlas".into(), "info".into())], "late event after done is ignored");
    at(&mut s, 12_299);
    assert_eq!(paste_toasts(&s).len(), 1, "still lingering at 1.999 s");
    at(&mut s, 12_300);
    assert!(paste_toasts(&s).is_empty(), "gone 2 s after done");
    assert!(s.toasts.iter().any(|t| t.text == "other"), "other toasts untouched");
    assert!(s.paste.uploads.is_empty());
}

#[test]
fn small_fast_paste_never_shows() {
    let mut s = AppState::new();
    at(&mut s, 1_000);
    begin(&mut s, 1, 40 * 1024, 1_000);
    progress(&mut s, 1, Some(50), false, None);
    at(&mut s, 1_400);
    progress(&mut s, 1, Some(100), true, None);
    assert!(paste_toasts(&s).is_empty(), "< 512 KiB and ≤ 400 ms: no toast");
    assert!(s.paste.uploads.is_empty());
    at(&mut s, 5_000);
    assert!(paste_toasts(&s).is_empty());
}

#[test]
fn small_slow_paste_shows_after_400ms_on_tick() {
    let mut s = AppState::new();
    at(&mut s, 1_000);
    begin(&mut s, 2, 1024, 1_000);
    progress(&mut s, 2, Some(5), false, None);
    assert!(paste_toasts(&s).is_empty());
    assert_eq!(s.paste.next_deadline(), Some(1_401));
    at(&mut s, 1_400);
    assert!(paste_toasts(&s).is_empty(), "exactly 400 ms: not yet");
    at(&mut s, 1_401);
    assert_eq!(paste_toasts(&s), vec![("Uploading 2 images to atlas · 5%".into(), "info".into())], "tick shows it with the latest text");
    progress(&mut s, 2, Some(80), false, None);
    assert_eq!(paste_toasts(&s), vec![("Uploading 2 images to atlas · 80%".into(), "info".into())]);
}

#[test]
fn unknown_size_uses_time_rule_from_first_progress() {
    let mut s = AppState::new();
    at(&mut s, 500);
    progress(&mut s, 3, Some(1), false, None);
    assert!(paste_toasts(&s).is_empty());
    at(&mut s, 1_000);
    progress(&mut s, 3, Some(40), false, None);
    assert_eq!(paste_toasts(&s), vec![("Uploading 2 images to atlas · 40%".into(), "info".into())]);
}

#[test]
fn failure_is_an_error_toast_even_when_fast_and_keeps_its_ttl() {
    let mut s = AppState::new();
    at(&mut s, 1_000);
    begin(&mut s, 4, 10, 1_000);
    progress(&mut s, 4, None, false, Some("atlas: sha256 mismatch"));
    assert_eq!(paste_toasts(&s), vec![("atlas: sha256 mismatch".into(), "error".into())]);
    at(&mut s, 4_000);
    assert_eq!(paste_toasts(&s).len(), 1, "error toast is not removed by the 2 s linger (normal error ttl)");
    assert!(s.paste.uploads.is_empty());
}

#[test]
fn failure_replaces_the_progress_toast() {
    let mut s = AppState::new();
    at(&mut s, 0);
    begin(&mut s, 5, 1 << 20, 0);
    progress(&mut s, 5, Some(30), false, None);
    progress(&mut s, 5, Some(31), false, Some("atlas: disconnected"));
    assert_eq!(paste_toasts(&s), vec![("atlas: disconnected".into(), "error".into())]);
}

#[test]
fn two_pastes_two_toasts() {
    let mut s = AppState::new();
    at(&mut s, 0);
    begin(&mut s, 10, 1 << 20, 0);
    begin(&mut s, 11, 1 << 20, 0);
    progress(&mut s, 10, Some(1), false, None);
    progress(&mut s, 11, Some(2), false, None);
    progress(&mut s, 10, Some(3), false, None);
    let keys: Vec<_> = s.toasts.iter().filter_map(|t| t.key.clone()).collect();
    assert_eq!(keys, vec!["paste:11".to_string(), "paste:10".to_string()]);
}

// ---------------------------------------------------------------- config

fn parse(text: &str) -> (PasteConfig, Vec<Diagnostic>) {
    let (c, d) = parse_config("config.toml", text);
    (c.expect("toml parses").paste, d)
}

fn render(d: &[Diagnostic]) -> String { d.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("\n") }

#[test]
fn config_example_parses_clean() {
    let (c, d) = parse("[paste]\nenabled = false\nmax_edge = 2048\nclipboard_bridge = true\nagent_ctrl_v = true\n");
    assert!(d.is_empty(), "{}", render(&d));
    assert_eq!(c, PasteConfig { enabled: false, max_edge: 2048, clipboard_bridge: true, agent_ctrl_v: true, ..PasteConfig::default() }); // f48: + timer fields
    let (c, d) = parse("");
    assert!(d.is_empty());
    assert_eq!(c, PasteConfig::default());
}

#[test]
fn config_diagnostics() {
    let (c, d) = parse("[paste]\nenabled = \"yes\"\nmax_edge = -5\nclipboard_bridge = true\nkeep_days = 3\nbogus = 1\n");
    let r = render(&d);
    assert_eq!(c, PasteConfig { clipboard_bridge: true, ..PasteConfig::default() }, "bad keys keep defaults:\n{r}");
    assert!(r.contains("config.toml:2:11: error: paste.enabled must be true or false"), "{r}");
    assert!(r.contains("config.toml:3:12: error: paste.max_edge must be a non-negative integer"), "{r}");
    assert!(r.contains("config.toml:5:1: warning: paste.keep_days is ignored here: set in daemon.toml"), "{r}");
    assert!(r.contains("config.toml:6:1: warning: unknown key `paste.bogus`"), "{r}");
    assert_eq!(d.len(), 4, "{r}");
    let (_, d) = parse("paste = 3\n");
    assert!(render(&d).contains("error: [paste] must be a table"), "{}", render(&d));
    let (c, _) = parse("[paste]\nmax_edge = 99999999999\n");
    assert_eq!(c.max_edge, 0, "out of u32 range keeps the default");
}
