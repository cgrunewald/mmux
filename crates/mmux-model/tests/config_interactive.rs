//! GH #4: a connector `before` step with `interactive = true` is reported when the config
//! loads (a warning with file:line:col: the config still loads, the CLI runs such steps),
//! with the `[[hook]]` to write instead, built from the connector's name, `run` and hosts.

use mmux_model::config::{check, interactive_steps, parse_config, Severity};

const CFG: &str = r#"[hosts.vpnbox]
connect = "corp"

[hosts.other]

[hosts.vpn2]
connect = "corp"

[connectors.corp]
kind = "command"
before = [
  "true",
  { run = "corp-vpn status || corp-vpn up", interactive = true },
]
stream = "exit 255"
exec = "exit 255"
"#;

fn none(_: &str) -> Option<String> {
    None
}

#[test]
fn interactive_step_is_a_warning_with_span_and_snippet() {
    let (cfg, diags) = parse_config("/home/u/.config/mmux/config.toml", CFG);
    assert!(cfg.is_some(), "the config still loads");
    let w: Vec<_> = diags.iter().filter(|d| d.message.contains("interactive = true")).collect();
    assert_eq!(w.len(), 1, "{diags:#?}");
    let d = w[0];
    assert_eq!(d.severity, Severity::Warning, "loads but can't work in the app: a warning, not an error");
    // `interactive` on line 13: `  { run = "corp-vpn status || corp-vpn up", interactive = true },`
    assert_eq!((d.loc.file.as_str(), d.loc.line, d.loc.col), ("/home/u/.config/mmux/config.toml", 13, 45), "{d}");
    assert!(d.to_string().starts_with("/home/u/.config/mmux/config.toml:13:45: warning: [connectors.corp]"), "{d}");
    assert!(d.message.contains("vpnbox, vpn2"), "{}", d.message);
    let snippet = "[[hook]]\nname = \"corp-before\"\non = \"host-connect\"\nblocks = \"connect\"\n\
                   when = \"host in ['vpnbox', 'vpn2']\"\ntitle = \"corp: corp-vpn status || corp-vpn up\"\n\
                   run = \"corp-vpn status || corp-vpn up\"";
    assert!(d.message.ends_with(snippet), "{}", d.message);
    // the whole config check (keymap, theme) has no error either
    assert!(check("c.toml", CFG, &none).iter().all(|d| !d.is_error()));
}

#[test]
fn suggested_hook_is_a_valid_pre_connect_hook() {
    let steps = interactive_steps("c.toml", CFG);
    assert_eq!(steps.len(), 1);
    let s = &steps[0];
    assert_eq!((s.connector.as_str(), s.run.as_str()), ("corp", "corp-vpn status || corp-vpn up"));
    assert_eq!(s.hosts, ["vpnbox", "vpn2"]);
    // the migrated config: the step moved to the hook → no diagnostics at all
    let migrated = CFG.replace("  { run = \"corp-vpn status || corp-vpn up\", interactive = true },\n", "") + "\n" + &s.hook_snippet() + "\n";
    let (cfg, diags) = parse_config("c.toml", &migrated);
    assert!(diags.is_empty(), "{diags:#?}\n{migrated}");
    let cfg = cfg.unwrap();
    assert_eq!(cfg.hook.len(), 1);
    let h = &cfg.hook[0];
    assert!(h.pre_connect(), "{h:?}");
    assert_eq!(h.when.as_ref().unwrap().value, "host in ['vpnbox', 'vpn2']");
    // one-line note for host listings
    let n = s.host_note();
    assert!(!n.contains('\n'));
    assert!(n.starts_with("[connectors.corp] interactive = true requires a terminal."), "{n}");
    assert!(n.contains("when = \"host in ['vpnbox', 'vpn2']\", run = \"corp-vpn status || corp-vpn up\""), "{n}");
}

#[test]
fn array_of_tables_form_single_host_and_unused_connector() {
    let text = r#"[hosts.box]
connect = "vpn"

[connectors.vpn]
stream = "x"
exec = "x"

[[connectors.vpn.before]]
run = "kinit \"me@CORP\""
interactive = true

[[connectors.vpn.before]]
run = "klist -s"
interactive = false

[connectors.lonely]
before = [{ run = "a", interactive = true }, { run = "b", interactive = true }]
stream = "x"
exec = "x"

[connectors.scripted]
kind = "script"
path = "/x"
before = [{ run = "ignored", interactive = true }]
"#;
    let (_, diags) = parse_config("c.toml", text);
    let w: Vec<_> = diags.iter().filter(|d| d.message.contains("interactive = true")).collect();
    assert_eq!(w.len(), 3, "{w:#?}");
    assert_eq!((w[0].loc.line, w[0].loc.col), (10, 1));
    assert!(w[0].message.contains("when = \"host == 'box'\"\n"), "{}", w[0].message);
    assert!(w[0].message.contains("run = 'kinit \"me@CORP\"'") || w[0].message.contains(r#"run = "kinit \"me@CORP\"""#), "{}", w[0].message);
    let names: Vec<_> = interactive_steps("c.toml", text).into_iter().map(|s| s.hook_name).collect();
    assert_eq!(names, ["vpn-before", "lonely-before-1", "lonely-before-2"]);
    assert!(w[1].message.contains("no host uses it yet"), "{}", w[1].message);
    assert!(w[1].message.contains("when = \"host == 'HOST'\""), "{}", w[1].message);
}

#[test]
fn no_interactive_step_no_warning() {
    let text = CFG.replace("interactive = true", "interactive = false");
    let (_, diags) = parse_config("c.toml", &text);
    assert!(diags.is_empty(), "{diags:#?}");
    assert!(interactive_steps("c.toml", &text).is_empty());
}
