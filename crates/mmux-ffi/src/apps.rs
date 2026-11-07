//! Fleet apps on the Mac, I/O side (harness/apps/CONTRACTS.md §12): `app.status` /
//! `app.instance` from each host into the model, Apps-tab actions, the consent sheet's
//! callbacks, `ctl apps`, and fixture apps.
//!
//! ```text
//!  hosts.rs on_connect / on_event ─► Intent::AppsStatus · Intent::AppInstance
//!  Effect::AppAction / AppConsentPrompt / AppNotify / AppPanelReply ─► handle_effect
//!        ─► Out::AppConsent · Out::AppNotify · Out::AppPanelReply (C kinds app_consent, app_notify, app_panel_reply)
//!  ctl apps [--json] · ctl apps consent approve|cancel ─► ctl_apps
//! ```
//!
//! Fixture schema (`"apps"` in a fixture; fixtures/apps.json is the reference, base three-hosts.json):
//! ```text
//! "apps": [{ name, version, tree8?, installed_ms?, needs_consent?, status_text?,
//!            panels?: [{name, title, entry}],                       // entry inside the bundle (fixtures/apps/<name>/)
//!            instances: [{role, node, state: "starting|running|unhealthy|backoff|stopped|failed",
//!                         health_ms?, restarts?, since_ms?, reason?, last_exit?, old_daemon?}],
//!            logs?: {"<role>@<node>": ["<line>", ..]},              // `apps logs` / insp.apps.logs:*
//!            replies?: {"<role> <topic>": <json>},                  // panel bridge `request` answers
//!            consent?: <ConsentPlan JSON, CONTRACTS §9.4> }]        // shown by apps-consent
//! ```
//! Nodes are fixture host names (`mbp` is the Mac). f01c: parsed and passed through only.

use std::collections::BTreeMap;
use std::sync::Arc;

use mmux_model::store::Effect;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::core::{HostHandle, Inner, Out};

/// One fixture app (module doc).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FxApp {
    pub name: String,
    pub version: String,
    pub tree8: String,
    pub installed_ms: u64,
    pub needs_consent: bool,
    pub status_text: Option<String>,
    pub panels: Vec<mmux_model::apps::PanelDecl>,
    pub instances: Vec<FxInstance>,
    pub logs: BTreeMap<String, Vec<String>>,
    pub replies: BTreeMap<String, Value>,
    pub consent: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FxInstance {
    pub role: String,
    pub node: String,
    pub state: mmux_proto::fleet::InstanceState,
    pub health_ms: Option<u32>,
    pub restarts: u32,
    pub since_ms: u64,
    pub reason: Option<String>,
    pub last_exit: Option<i32>,
    pub old_daemon: bool,
}

/// Parse a fixture's `apps` value.
pub fn parse_fixture(apps: &Value) -> Result<Vec<FxApp>, String> {
    serde_json::from_value(apps.clone()).map_err(|e| format!("fixture apps: {e}"))
}

/// A host connected: ask its daemon for `app.status` (if it has the `apps` cap).
pub fn on_connect(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    let _ = (i, h); // stub: f34
}

/// An event from a host (topic `app.instance`, `fleet.docs`).
pub fn on_event(i: &Arc<Inner>, h: &HostHandle, d: &mmux_proto::events::EventData) {
    let _ = (i, h, d); // stub: f34
}

/// Fixture mode: feed the fixture's apps through the same intents as live hosts.
pub fn load_fixture(i: &Arc<Inner>, apps: Option<&Value>) {
    let Some(apps) = apps else { return };
    match parse_fixture(apps) {
        Ok(list) => {
            let _ = (i, list); // stub: f34 (Intent::AppsStatus + per-instance Intent::AppInstance)
        }
        Err(e) => tracing::warn!("{e}"),
    }
}

/// The apps effects. Consent / notify / panel replies go to Swift as-is; actions are f34's.
pub fn handle_effect(i: &Arc<Inner>, e: Effect) {
    let mut v = serde_json::to_value(&e).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("effect");
    }
    match e {
        Effect::AppConsentPrompt { .. } => i.send(Out::AppConsent(v.to_string())),
        Effect::AppNotify { .. } => i.send(Out::AppNotify(v.to_string())),
        Effect::AppPanelReply { .. } => i.send(Out::AppPanelReply(v.to_string())),
        Effect::AppAction { .. } => {} // stub: f34 (fleetctl restart/logs/rollback/rm, open_panel)
        _ => {}
    }
}

/// A click on an apps element (`insp.apps.*`, `status.app:*`, `sheet.consent*`).
pub fn click(i: &Arc<Inner>, id: &str) {
    let _ = (i, id); // stub: f34
}

/// `ctl apps [--json]`: `{apps: [rows], consent}`; `ctl apps {"consent": "approve"|"cancel"}`
/// answers the open consent sheet.
pub fn ctl_apps(i: &Arc<Inner>, a: &Value) -> Result<Value, String> {
    if let Some(c) = a.get("consent").and_then(Value::as_str) {
        let approved = match c {
            "approve" => true,
            "cancel" => false,
            other => return Err(format!("apps consent approve|cancel (got `{other}`)")),
        };
        let _ = approved; // stub: f34 (Intent::AppConsentAnswer for the open sheet)
        return Err("apps consent: not implemented (f34)".into());
    }
    let s = i.st.lock().unwrap();
    Ok(json!({"apps": s.app.apps.apps, "consent": s.app.apps.consent})) // stub: f34 (instances, logs, status items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> crate::fixture::Fixture {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
        let v = crate::fixture::read_fixture(&p).unwrap();
        serde_json::from_value(v).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// fixtures/apps.json parses (base three-hosts + two apps), and an old fixture without
    /// `apps` still loads.
    #[test]
    fn apps_fixture() {
        let fx = fixture("apps.json");
        let hosts: Vec<&str> = fx.hosts.iter().map(|h| h.name.as_str()).collect();
        assert!(hosts.contains(&"atlas") && hosts.contains(&"forge") && hosts.contains(&"mbp"), "{hosts:?}");
        let apps = parse_fixture(fx.apps.as_ref().expect("apps")).unwrap();
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["beads-fleet", "fleet-health"]);
        for a in &apps {
            for inst in &a.instances {
                assert!(hosts.contains(&inst.node.as_str()), "{}: node {} is not a fixture host", a.name, inst.node);
                assert_ne!(inst.state, mmux_proto::fleet::InstanceState::Unknown, "{}/{}@{}", a.name, inst.role, inst.node);
            }
        }
        let bf = &apps[0];
        let on = |role: &str| -> Vec<&str> { bf.instances.iter().filter(|x| x.role == role).map(|x| x.node.as_str()).collect() };
        assert_eq!(on("server"), ["atlas"]);
        assert_eq!(on("worker"), ["forge", "mbp"]);
        let fh = &apps[1];
        let mut nodes: Vec<&str> = fh.instances.iter().map(|x| x.node.as_str()).collect();
        nodes.sort();
        let mut all = hosts.clone();
        all.sort();
        assert_eq!(nodes, all, "fleet-health runs on every machine");
        let failed = fh.instances.iter().filter(|x| x.state == mmux_proto::fleet::InstanceState::Failed).count();
        assert_eq!(failed, 1);

        let old = fixture("three-hosts.json");
        assert!(old.apps.is_none());
        let agents = fixture("agents.json");
        assert!(agents.apps.is_none() && agents.agents.is_some());
    }
}
