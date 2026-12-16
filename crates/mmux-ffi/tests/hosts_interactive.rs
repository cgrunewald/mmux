//! GH #4: a connector `before` step with `interactive = true` shows in the app's host listing
//! (the sidebar rows, also `mmux ctl state`) with the `[[hook]]` to use instead — for hosts
//! connected at launch and for `auto_connect = false` ones before any click — and as a config
//! warning, while the config still loads. Live core, no daemon.
//!
//! One test fn: it points HOME / MMUX_SOCKET away from any real daemon.

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;

/// Waits return as soon as the condition holds; the cap only matters on a starved machine.
const LOAD: Duration = Duration::from_secs(60);

const CONFIG: &str = r#"
[hosts.vpnbox]
connect = "corp"

[hosts.vpnlater]
connect = "corp"
auto_connect = false

[hosts.plain]
connect = "denied"
auto_connect = false

[connectors.corp]
kind = "command"
before = [{ run = "corp-vpn up", interactive = true }]
stream = "exit 255"
exec = "exit 255"

[connectors.denied]
kind = "command"
stream = "exit 255"
exec = "exit 255"
"#;

const NOTE: &str = "[connectors.corp] interactive = true requires a terminal. Use a host-connect hook instead: \
                    [[hook]] on = \"host-connect\", blocks = \"connect\", when = \"host in ['vpnbox', 'vpnlater']\", run = \"corp-vpn up\"";

fn label(h: &H, name: &str) -> Option<String> {
    h.core.with_state(|s| {
        s.view()
            .sidebar
            .hosts
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.label.clone())
    })
}

#[test]
fn interactive_connector_shows_in_host_listing() {
    // the notes the listing uses, straight from the config text
    let notes = mmux_ffi::hosts::interactive_notes(CONFIG);
    assert_eq!(notes.keys().collect::<Vec<_>>(), ["vpnbox", "vpnlater"]);
    assert_eq!(notes["vpnbox"], NOTE);

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", dir.path().join("no-daemon.sock"));
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let file = cfg.join("config.toml");
    std::fs::write(&file, CONFIG).unwrap();
    std::env::set_var("MMUX_CONFIG", &file);
    let h = start(
        CoreMode::Live {
            ctl_socket: None,
            ctl: false,
            connect: true,
        },
        dir,
    );

    // launch-connected host: failed with the note, in its row and its host event
    until("vpnbox row shows the note", LOAD, || label(&h, "vpnbox").as_deref() == Some(NOTE));
    assert!(h.core.recent_events().iter().any(|e| e["type"] == "host"
        && e["host"] == "vpnbox"
        && e["state"] == "failed"
        && e["error"] == NOTE));
    // auto_connect = false: the row says it before any click (not "click to connect")
    until("vpnlater row shows the note", LOAD, || label(&h, "vpnlater").as_deref() == Some(NOTE));
    // an ordinary manual host is unchanged
    until("plain row", LOAD, || label(&h, "plain").as_deref() == Some("click to connect"));

    // a click (manual connect) fails with the same note
    h.core.command("host reconnect vpnlater");
    until("click toasts the note", LOAD, || {
        h.core.with_state(|s| s.toasts.iter().any(|t| t.text == NOTE))
    });

    // the config loaded (no error), with the warning carrying file:line:col
    let diags = h.core.with_state(|s| s.config_diagnostics.clone());
    let w: Vec<_> = diags.iter().filter(|d| d.message.contains("interactive = true")).collect();
    assert_eq!(w.len(), 1, "{diags:#?}");
    assert!(!w[0].is_error());
    assert_eq!((w[0].loc.line, w[0].loc.col), (15, 34), "{}", w[0]);
    assert!(w[0].message.contains("when = \"host in ['vpnbox', 'vpnlater']\""), "{}", w[0].message);
}
