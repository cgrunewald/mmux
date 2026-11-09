//! f43: the Apps tab's keyboard and inline confirm run in core (were Swift-only, so neither `ctl`
//! nor a test could drive them; f35 gap). Keys go through the same `Core::key_event` path Swift's
//! keyDown uses; clicks through the click router (`ctl click --el` = [`Core::click`]).
//!
//! ```text
//!  apps open; focus panel inspector ─► key ↓ ↓ ⏎ r l esc ─► [mode.apps.binding] ─► apps select/enter/…
//!  click insp.apps.action:rm:<app> ─► armed (row.confirm) ─► esc / cancel closes ─► confirm runs `apps rm`
//! ```

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::{CoreMode, KeyInput, KeyOutcome};
use mmux_model::store::Intent;

const BF: &str = "beads-fleet";

fn key(h: &H, keycode: u16, chars: &str) -> KeyOutcome {
    h.core.key_event(&KeyInput { keycode, chars: chars.into(), ..Default::default() })
}

fn selected(h: &H) -> Option<String> {
    h.core.with_state(|s| s.apps.selected.clone())
}

fn toast_has(h: &H, t: &str) -> bool {
    h.core.with_state(|s| s.toasts.iter().any(|x| x.text.contains(t)))
}

fn confirm(h: &H) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(&h.core.view_json()).unwrap();
    fn find(v: &serde_json::Value) -> Option<(String, String)> {
        match v {
            serde_json::Value::Object(m) => {
                if let Some(c) = m.get("confirm").filter(|c| c.is_object()) {
                    return Some((c["confirm_id"].as_str()?.to_owned(), c["cancel_id"].as_str()?.to_owned()));
                }
                m.values().find_map(find)
            }
            serde_json::Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    find(&v)
}

#[test]
fn apps_tab_keys_and_inline_confirm_run_in_core() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmak").tempdir_in("/tmp").unwrap();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/apps.json");
    let h = start(CoreMode::fixture(fx.display().to_string()), dir);
    until("fixture apps", Duration::from_secs(10), || h.core.with_state(|s| s.apps.apps.len() == 2));
    let cmds = |c: &str| Intent::Commands { commands: mmux_model::command::parse_chain(c).unwrap() };
    h.core.dispatch(cmds("apps open; focus panel inspector"));
    until("apps tab has the keys", Duration::from_secs(5), || h.core.with_state(|s| s.apps_tab_keys()));

    // ↓ selects the first app row, ↓ its first instance, ↑ back
    assert_eq!(key(&h, 125, ""), KeyOutcome::Consumed);
    assert_eq!(selected(&h).as_deref(), Some("insp.apps.row:beads-fleet"));
    key(&h, 125, "");
    assert_eq!(selected(&h).as_deref(), Some("insp.apps.instance:beads-fleet/server@atlas"));
    key(&h, 126, "");
    assert_eq!(selected(&h).as_deref(), Some("insp.apps.row:beads-fleet"));
    // ⏎ on the app collapses it: ↓ now skips its instances to the next app
    key(&h, 36, "\r");
    assert!(h.core.with_state(|s| s.apps.collapsed.contains("insp.apps.row:beads-fleet")));
    key(&h, 125, "");
    assert_eq!(selected(&h).as_deref(), Some("insp.apps.row:fleet-health"));
    // ⏎ on an instance opens its logs; `r` restarts the selected instance; `l` toggles the logs
    key(&h, 126, "");
    key(&h, 36, "\r");
    key(&h, 125, "");
    assert_eq!(selected(&h).as_deref(), Some("insp.apps.instance:beads-fleet/server@atlas"));
    key(&h, 36, "\r");
    until("logs open", Duration::from_secs(5), || h.core.with_state(|s| s.apps.logs.contains_key("beads-fleet/server@atlas")));
    key(&h, 15, "r");
    until("restart toast", Duration::from_secs(5), || toast_has(&h, "beads-fleet restart (fixture)"));
    key(&h, 37, "l");
    assert!(h.core.with_state(|s| !s.apps.logs.contains_key("beads-fleet/server@atlas")), "l toggles the open logs");

    // Remove: the first click arms the inline confirm, nothing is sent; Esc closes it
    h.core.click(&format!("insp.apps.action:rm:{BF}"), 1);
    let (ok, cancel) = confirm(&h).expect("inline confirm drawn by core");
    assert_eq!((ok.as_str(), cancel.as_str()), ("insp.apps.confirm:rm:beads-fleet", "insp.apps.cancel:rm:beads-fleet"));
    assert!(!toast_has(&h, "beads-fleet rm (fixture)"), "the arming click removed the app");
    assert_eq!(key(&h, 53, "\u{1b}"), KeyOutcome::Consumed);
    assert!(confirm(&h).is_none(), "esc closes the confirm");
    assert!(h.core.with_state(|s| s.apps_tab_keys()), "esc with a confirm open stays on the tab");
    // f43 (Diptych P1): x / u arm Remove / Roll back on the selected row's app from the keyboard, too
    assert_eq!(key(&h, 7, "x"), KeyOutcome::Consumed); // f43
    assert_eq!(confirm(&h).map(|c| c.0).as_deref(), Some("insp.apps.confirm:rm:beads-fleet")); // f43
    key(&h, 53, "\u{1b}"); // f43
    assert_eq!(key(&h, 32, "u"), KeyOutcome::Consumed); // f43
    assert_eq!(confirm(&h).map(|c| c.0).as_deref(), Some("insp.apps.confirm:rollback:beads-fleet")); // f43
    key(&h, 53, "\u{1b}"); // f43
    // the Cancel button closes it too
    h.core.click(&format!("insp.apps.action:rollback:{BF}"), 1);
    assert!(confirm(&h).is_some());
    h.core.click("insp.apps.cancel:rollback:beads-fleet", 1);
    assert!(confirm(&h).is_none());
    // armed again, the confirm button runs the real remove — fu-ui: after its 6 s undo window (an undo toast first)
    h.core.click(&format!("insp.apps.action:rm:{BF}"), 1);
    h.core.click("insp.apps.confirm:rm:beads-fleet", 1);
    until("undo toast", Duration::from_secs(5), || toast_has(&h, "Removing beads-fleet from all machines in 6 s")); // fu-ui
    assert!(!toast_has(&h, "beads-fleet rm (fixture)"), "removed inside the undo window"); // fu-ui
    until("rm toast", Duration::from_secs(15), || toast_has(&h, "beads-fleet rm (fixture)")); // fu-ui: 5 → 15 s
    assert!(confirm(&h).is_none());
    // Esc with nothing armed: back to the pane (the tab no longer has the keys)
    key(&h, 53, "\u{1b}");
    assert!(h.core.with_state(|s| !s.apps_tab_keys()), "esc returns focus to the pane");
    // with the pane focused, ↓ is not the Apps tab's
    let before = selected(&h);
    key(&h, 125, "");
    assert_eq!(selected(&h), before);
}
