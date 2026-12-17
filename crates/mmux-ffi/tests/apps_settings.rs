//! Live settings in the Mac app (docs/apps.md "Settings"): the Apps tab's Settings form is core's
//! (`AppsModel` + `apps settings|scope|edit|set|unset`); a change is `Effect::AppAction config`,
//! which the ffi hands the controller (`Controller::set_app_config`, = `mmux apps config`) or, in
//! fixture mode, applies to the fixture's values. Driven through the click router (`ctl click --el`).
//!
//! ```text
//!  fixtures/apps-settings.json (agent-farm: [config] + app-wide / per-machine values)
//!  click insp.apps.action:settings:<app> ─► form ─► click a bool / enum / reset / scope ─► the values change
//! ```

mod common;

use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;
use serde_json::Value;

const AF: &str = "agent-farm";

/// The open form's field `key` (from the view JSON Swift gets).
fn field(h: &H, key: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(&h.core.view_json()).unwrap();
    fn find(v: &Value) -> Option<&Value> {
        match v {
            Value::Object(m) if m.get("scope").is_some() && m.get("fields").is_some() => Some(v),
            Value::Object(m) => m.values().find_map(find),
            Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    find(&v)?["fields"].as_array()?.iter().find(|f| f["key"] == key).cloned()
}

fn value(h: &H, key: &str) -> String { field(h, key).and_then(|f| f["value"].as_str().map(str::to_owned)).unwrap_or_default() }

#[test]
fn settings_form_edits_go_through_core_to_the_fixture_values() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmas").tempdir_in("/tmp").unwrap();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/apps-settings.json");
    let h = start(CoreMode::fixture(fx.display().to_string()), dir);
    until("fixture app", Duration::from_secs(10), || h.core.with_state(|s| s.apps.app(AF).is_some_and(|a| a.config.is_some())));
    h.core.dispatch(mmux_model::store::Intent::Command { text: "apps open".into() });

    h.core.click(&format!("insp.apps.action:settings:{AF}"), 1);
    until("form", Duration::from_secs(5), || field(&h, "max_agents").is_some());
    let f = field(&h, "max_agents").unwrap();
    assert_eq!((f["value"].as_str(), f["source"].as_str(), f["kind"].as_str(), f["detail"].as_str()), (Some("3"), Some("all machines"), Some("int"), Some("int 1–8 · set per machine on forge: 6")));
    assert_eq!(field(&h, "budget_usd").unwrap()["detail"].as_str(), Some("float ≥ 0"));

    // a bool flips, an enum steps: the fixture's values change, a toast says so
    h.core.click(&format!("insp.apps.setting:{AF}/auto_merge"), 1);
    until("auto_merge on", Duration::from_secs(5), || value(&h, "auto_merge") == "true");
    assert!(h.core.with_state(|s| s.toasts.iter().any(|t| t.text == "agent-farm settings saved (fixture)")));
    h.core.click(&format!("insp.apps.setting:{AF}/model"), 1);
    until("model opus", Duration::from_secs(5), || value(&h, "model") == "opus");

    // forge's own value, its reset back to the app-wide one
    h.core.click(&format!("insp.apps.settings.scope:{AF}"), 1);
    h.core.click(&format!("insp.apps.settings.scope:{AF}"), 1);
    until("forge scope", Duration::from_secs(5), || field(&h, "max_agents").is_some_and(|f| f["source"] == "this machine" && f["value"] == "6"));
    h.core.click(&format!("insp.apps.setting.reset:{AF}/max_agents"), 1);
    until("forge reset", Duration::from_secs(5), || field(&h, "max_agents").is_some_and(|f| f["source"] == "all machines" && f["value"] == "3"));
    assert!(h.core.with_state(|s| s.apps.app(AF).unwrap().config.as_ref().unwrap().fields[0].on.is_empty()));

    // a typed value (what the prompt runs) on forge
    h.core.dispatch(mmux_model::store::Intent::Command { text: "apps set agent-farm forge repo acme/api".into() });
    until("repo on forge", Duration::from_secs(5), || value(&h, "repo") == "acme/api");
    h.core.click(&format!("insp.apps.settings.scope:{AF}"), 1);
    until("all machines", Duration::from_secs(5), || value(&h, "repo") == "acme/web");
}
