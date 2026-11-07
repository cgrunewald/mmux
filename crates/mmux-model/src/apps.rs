//! Fleet apps on the Mac (harness/apps/CONTRACTS.md §12): the Apps inspector tab, app web
//! panels, status items, palette commands, pane badges and the consent sheet.
//!
//! ```text
//!  ffi apps.rs ─► Intent::AppsStatus{status} / AppInstance{node, ev} / AppStatusText / AppConsent
//!  store ─► InspectorContentView::Apps(AppsModel::view())       (tab kind "apps", uri "apps:")
//!        ─► InspectorContentView::AppPanel{app, panel}           (tab kind "app-panel", uri "app:<app>/<panel>")
//!        ─► StatusView.apps (status_items) · PaneHeader.app_badges (pane_badge) · ViewModel.consent
//!  element.rs ─► insp.apps.* · apppanel:* · status.app:* · sheet.consent* · pane.appbadge:* (§12.3)
//! ```
//!
//! f01c: types and seams only; every method returns empty (`// stub: f33`).

use serde::{Deserialize, Serialize};

use crate::layout::PaneRef;

/// Inspector tab kind of the Apps tab.
pub const APPS_KIND: &str = "apps";
/// Its uri.
pub const APPS_URI: &str = "apps:";
/// Inspector tab kind of an app web panel (uri `app:<app>/<panel>`).
pub const APP_PANEL_KIND: &str = "app-panel";

/// Tab kinds built from the model (nothing to load from a host).
pub fn is_model_kind(kind: &str) -> bool {
    kind == APPS_KIND || kind == APP_PANEL_KIND
}

/// `app:<app>/<panel>`.
pub fn panel_uri(app: &str, panel: &str) -> String {
    format!("app:{app}/{panel}")
}

/// `app:<app>/<panel>` → (app, panel).
pub fn parse_panel_uri(uri: &str) -> Option<(String, String)> {
    let (app, panel) = uri.strip_prefix("app:")?.split_once('/')?;
    (!app.is_empty() && !panel.is_empty()).then(|| (app.to_owned(), panel.to_owned()))
}

/// `[ui] panels` entry of an app.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelDecl {
    pub name: String,
    pub title: String,
    /// Path inside the bundle (`web/board.html`), loaded as `mmux-app://<app>/<entry>`.
    pub entry: String,
}

/// One instance (`<app>/<role>@<node>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceRow {
    /// `<app>/<role>@<node>`.
    pub key: String,
    pub node: String,
    pub role: String,
    /// `starting|running|unhealthy|backoff|stopped|failed|unknown`.
    pub state: String,
    pub health_ms: Option<u32>,
    pub restarts: u32,
    pub version: String,
    pub since_ms: u64,
    pub reason: Option<String>,
    /// The node's daemon has no `apps` cap (CONTRACTS §14).
    pub old_daemon: bool,
}

/// One installed app.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRow {
    pub name: String,
    pub version: String,
    pub tree8: String,
    pub installed_ms: u64,
    pub instances: Vec<InstanceRow>,
    pub panels: Vec<PanelDecl>,
    /// `[ui] status` reply text (status-bar item label).
    pub status_text: Option<String>,
    pub needs_consent: bool,
}

/// `Intent::AppsStatus` payload: the fleet's apps as the control plane sees them
/// (fleetctl status, f29). Instances are `mmux_proto::fleet::InstanceStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsSnapshot {
    pub apps: Vec<AppRow>,
    /// Nodes whose daemon is too old for apps.
    pub old_daemons: Vec<String>,
}

/// The Mac's apps model (kept in `AppState.apps`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsModel {
    pub apps: Vec<AppRow>,
    /// The consent plan waiting for an answer (`ConsentPlan` JSON, CONTRACTS §9.4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consent: Option<serde_json::Value>,
}

impl AppsModel {
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty() && self.consent.is_none()
    }

    /// `Intent::AppsStatus`.
    pub fn apply_status(&mut self, status: AppsSnapshot) {
        let _ = status; // stub: f33
    }

    /// `Intent::AppInstance` (topic `app.instance` from `node`).
    pub fn apply_instance(&mut self, node: &str, ev: mmux_proto::fleet::InstanceStatus) {
        let _ = (node, ev); // stub: f33
    }

    /// `Intent::AppStatusText`.
    pub fn apply_status_text(&mut self, app: &str, text: Option<String>) {
        let _ = (app, text); // stub: f33
    }

    /// The Apps tab body.
    pub fn view(&self) -> AppsView {
        AppsView { header: "Apps".into(), ..Default::default() } // stub: f33
    }

    /// Status-bar items (`status.app:<app>`).
    pub fn status_items(&self) -> Vec<StatusItem> {
        Vec::new() // stub: f33
    }

    /// Palette commands from `[ui] commands` (`<app> <command title>`).
    pub fn commands(&self) -> Vec<AppCommand> {
        Vec::new() // stub: f33
    }

    /// Pane badges from `[ui] badges` topics.
    pub fn pane_badge(&self, pane: PaneRef) -> Vec<AppBadge> {
        let _ = pane;
        Vec::new() // stub: f33
    }

    /// The consent sheet for `consent`.
    pub fn consent_view(&self) -> Option<ConsentView> {
        None // stub: f33
    }
}

/// `InspectorContentView::Apps` body.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsView {
    pub header: String,
    pub rows: Vec<AppRowView>,
    /// `insp.apps.empty` when no app is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty: Option<AppsEmpty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsEmpty {
    pub title: String,
    pub detail: String,
}

/// `insp.apps.row:<app>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRowView {
    pub id: String,
    pub app: String,
    /// `running|degraded|failed|consent`.
    pub state: String,
    pub title: String,
    pub detail: String,
    pub instances: Vec<InstanceView>,
    pub actions: Vec<ActionView>,
}

/// `insp.apps.instance:<app>/<role>@<node>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceView {
    pub id: String,
    pub key: String,
    pub state: String,
    pub label: String,
    pub old_daemon: bool,
    pub actions: Vec<ActionView>,
    /// `insp.apps.logs:<key>` when the logs are open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logs: Option<LogsView>,
}

/// `insp.apps.action:<restart|logs|rollback|rm|panel>:<app>[/<role>@<node>]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionView {
    pub id: String,
    pub label: String,
    /// The command a click runs.
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LogsView {
    pub id: String,
    pub lines: Vec<String>,
}

/// `StatusView.apps` entry (`status.app:<app>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusItem {
    pub id: String,
    pub app: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// A `[ui] commands` palette entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppCommand {
    pub app: String,
    pub title: String,
    pub role: String,
    pub topic: String,
}

/// `pane.appbadge:<app>/<host>/<pane>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppBadge {
    pub id: String,
    pub app: String,
    pub label: String,
}

/// The consent sheet (`sheet.consent`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentView {
    pub id: String,
    pub app: String,
    pub version: String,
    /// `sheet.consent.grant:<node>:<grant>`.
    pub grants: Vec<ConsentGrantView>,
    pub warnings: Vec<String>,
    pub approve_id: String,
    pub cancel_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentGrantView {
    pub id: String,
    pub node: String,
    pub grant: String,
    pub checked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{parse, AppsCmd, Command};
    use crate::view::InspectorContentView;

    /// The Apps / AppPanel tab bodies keep their wire tags (`apps`, `app_panel`): the Swift
    /// adapter switches on them.
    #[test]
    fn apps_view_round_trip() {
        let v = InspectorContentView::Apps(AppsView {
            header: "Apps".into(),
            rows: vec![AppRowView {
                id: "insp.apps.row:beads-fleet".into(),
                app: "beads-fleet".into(),
                state: "running".into(),
                instances: vec![InstanceView { id: "insp.apps.instance:beads-fleet/server@atlas".into(), key: "beads-fleet/server@atlas".into(), state: "running".into(), ..Default::default() }],
                ..Default::default()
            }],
            empty: None,
        });
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["type"], "apps", "{j}");
        assert_eq!(serde_json::from_value::<InspectorContentView>(j).unwrap(), v);
        let p = InspectorContentView::AppPanel { app: "beads-fleet".into(), panel: "board".into() };
        let j = serde_json::to_value(&p).unwrap();
        assert_eq!(j["type"], "app_panel", "{j}");
        assert_eq!(serde_json::from_value::<InspectorContentView>(j).unwrap(), p);
    }

    #[test]
    fn panel_uris() {
        assert_eq!(parse_panel_uri(&panel_uri("beads-fleet", "board")), Some(("beads-fleet".into(), "board".into())));
        assert_eq!(parse_panel_uri("app:x"), None);
        assert_eq!(parse_panel_uri("apps:"), None);
    }

    #[test]
    fn apps_commands_parse_and_display() {
        for (s, c) in [
            ("apps open", AppsCmd::Open),
            ("apps restart beads-fleet", AppsCmd::Restart("beads-fleet".into())),
            ("apps rollback beads-fleet", AppsCmd::Rollback("beads-fleet".into())),
            ("apps logs beads-fleet/server@atlas", AppsCmd::Logs("beads-fleet/server@atlas".into())),
        ] {
            let p = parse(s).unwrap();
            assert_eq!(p, Command::Apps(c));
            assert_eq!(p.to_string(), s);
            assert_eq!(p.spec_name(), "apps");
            assert!(!p.title().is_empty());
        }
        assert!(parse("apps restart").is_err());
    }

    /// Old AppState / StatusView JSON (no `apps`) still decodes, and an empty model adds nothing.
    #[test]
    fn empty_model_adds_no_wire_fields() {
        let m = AppsModel::default();
        assert!(m.is_empty());
        let s = crate::store::AppState::new();
        let j = serde_json::to_value(&s).unwrap();
        assert!(j.get("apps").is_none(), "empty apps model serialized");
        let vm = s.view();
        let st = serde_json::to_value(&vm.status).unwrap();
        assert!(st.get("apps").is_none());
        let full = serde_json::to_value(&vm).unwrap();
        assert!(full.get("consent").is_none());
    }
}
