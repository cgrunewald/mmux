//! Fleet apps on the Mac (harness/apps/CONTRACTS.md §12): the Apps inspector tab, app web
//! panels, status items, palette commands, pane badges and the consent sheet.
//!
//! ```text
//!  ffi apps.rs ─► Intent::AppsStatus{status}      ─► AppsModel::apply_status(status, now)
//!             ─► Intent::AppInstance{node, ev}    ─► apply_instance(node, ev, now)   (newer since_ms wins)
//!             ─► Intent::AppStatusText{app, text} ─► apply_status_text               ([ui] status reply, ≤ 64 chars)
//!             ─► Intent::AppStatus{app, text, attention} ─► apply_status_reply       (`{text, attention: true}` reply)
//!             ─► Intent::AppSignal{node, app, topic, data} ─► apply_signal ─► badges · Effect::AppNotify
//!             ─► Intent::AppLogs{key, result}     ─► apply_logs                      (insp.apps.logs:<key>)
//!             ─► Intent::AppConsent{plan}         ─► consent_prompt ─► Effect::AppConsentPrompt
//!             ─► Intent::AppConsentAnswer{..}     ─► consent_answer ─► Effect::AppAction{action: "consent"}
//!  HostUpdate(disconnected) ─► host_gone(node)    (instances → unknown, app degraded)
//!  Tick ─► tick(now) ─► coalesced notification summaries
//!  store ─► InspectorContentView::Apps(view(now))   (tab kind "apps", uri "apps:")
//!        ─► InspectorContentView::AppPanel{app, panel} (tab kind "app-panel", uri "app:<app>/<panel>")
//!        ─► StatusView.apps (status_items) · PaneHeader.app_badges (pane_badge) · ViewModel.consent
//!  ffi click(insp.apps.* / sheet.consent*) ─► click(id) ─► Effect::AppAction
//!  element.rs ─► insp.apps.* · apppanel:* · status.app:* · sheet.consent* · pane.appbadge:* (§12.3)
//! ```
//!
//! Clocks: instance `since_ms` is the daemon's wall clock (epoch ms); `now` is the store's app
//! clock. `AppsSnapshot.wall_ms` (epoch ms when the snapshot was taken) gives the offset that
//! turns one into the other for age text; without it `now` is taken as wall time.

use std::collections::{BTreeMap, BTreeSet};

use mmux_proto::fleet::{AppLogsResult, InstanceStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::layout::PaneRef;
use crate::store::Effect;

/// Inspector tab kind of the Apps tab.
pub const APPS_KIND: &str = "apps";
/// f43: clock skew between a daemon and this Mac tolerated in instance ages (a later since_ms reads as 0 s).
const SKEW_MS: u64 = 5 * 60_000; // f43
/// Its uri.
pub const APPS_URI: &str = "apps:";
/// Inspector tab kind of an app web panel (uri `app:<app>/<panel>`).
pub const APP_PANEL_KIND: &str = "app-panel";

/// `[ui] status` text limit (chars, single line).
pub const STATUS_TEXT_MAX: usize = 64;
/// Pane badge text limit (chars).
pub const BADGE_TEXT_MAX: usize = 16;
/// fu-ui: how long a confirmed Remove waits (its undo toast) before `apps rm` is sent.
pub const RM_UNDO_MS: u64 = 6_000;
/// A badge not refreshed for this long is gone.
pub const BADGE_TTL_MS: u64 = 10 * 60_000;
/// `[ui] status` poll floor and default.
pub const STATUS_POLL_MIN_MS: u64 = 5_000;
pub const STATUS_POLL_DEFAULT_MS: u64 = 10_000;
/// Notifications: at most this many per app per window; the rest are coalesced into one.
pub const NOTIFY_BURST: u32 = 3;
pub const NOTIFY_WINDOW_MS: u64 = 60_000;
/// Log lines kept per open log view.
pub const LOG_LINES_MAX: usize = 500;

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

/// The web panel bridge's `context` (harness/apps/CONTRACTS.md §12.2): what the user is looking
/// at in the window that shows panel `app/panel` (the focused window if it shows it, else the
/// first window that does, else the focused window):
///
/// ```text
/// {workspace: {id, index, name}, pane: {node, pane} | null,
///  worktree: {node, path, branch?} | null, panel: {app, panel}}
/// ```
///
/// `pane` = the workspace's active tab's focused pane (`focusPane` takes it back), `worktree` =
/// that pane's git worktree. Nothing else (no cwd, command line, env, other apps' data).
pub fn panel_context(s: &crate::store::AppState, app: &str, panel: &str) -> Value {
    let uri = panel_uri(app, panel);
    // its home: an inspector tab, or a web pane (the tile's own record, never the page)
    let tiled = |w: &crate::store::Workspace| w.tabs.iter().flat_map(|t| t.layout.leaves()).any(|p| p.is_web() && s.web_panes.get(&p.pane_id).is_some_and(|u| *u == uri));
    let shows = |ws: &str| s.workspaces.get(ws).is_some_and(|w| tiled(w) || w.inspector.tabs.iter().any(|t| t.resource.kind == APP_PANEL_KIND && t.resource.uri == uri));
    let focused = s.window().workspace.clone();
    let ws_id = if shows(&focused) { focused.clone() } else { s.windows.iter().map(|w| w.workspace.clone()).find(|w| shows(w)).unwrap_or(focused) };
    let ws = s.workspaces.get(&ws_id);
    let workspace = json!({
        "id": ws_id,
        "index": ws.map(|w| w.index.clone()).unwrap_or_else(|| ws_id.clone()),
        "name": ws.map(|w| w.name.clone()).unwrap_or_else(|| ws_id.clone()),
    });
    // a focused web pane isn't a terminal: the tab's last focused terminal is "the pane" (GH #27: the
    // same terminal whose session owns the tab, `AppState::tab_owner`)
    let focus = ws
        .and_then(|w| w.tabs.get(w.active_tab))
        .and_then(|t| t.last_terminal())
        .and_then(|p| s.panes.get(&p).map(|i| (p, i)));
    let (pane, worktree) = match focus {
        Some((p, info)) => {
            let node = s.host_name(p.host_id);
            let wt = info.worktree.as_ref().filter(|w| !w.is_empty()).map(|path| {
                let mut o = json!({"node": node, "path": path});
                if let Some(b) = info.branch.as_ref().filter(|b| !b.is_empty()) {
                    o["branch"] = json!(b);
                }
                o
            });
            (json!({"node": node, "pane": p.pane_id.to_string()}), wt.unwrap_or(Value::Null))
        }
        None => (Value::Null, Value::Null),
    };
    json!({"workspace": workspace, "pane": pane, "worktree": worktree, "panel": {"app": app, "panel": panel}})
}

/// `<app>/<role>@<node>`.
pub fn instance_key(app: &str, role: &str, node: &str) -> String {
    format!("{app}/{role}@{node}")
}

/// `<app>/<role>@<node>` → (app, `<role>@<node>`).
fn split_key(key: &str) -> Option<(&str, &str)> {
    let (app, rest) = key.split_once('/')?;
    (!app.is_empty() && rest.contains('@')).then_some((app, rest))
}

/// fu-ui (Diptych): the agent chip's glyphs (`◆` needs you, `●` working, `✓` done, `○` idle, `~` a guess) are
/// reserved for agents; an app's pane badge can't wear them.
pub const AGENT_GLYPHS: [char; 5] = ['◆', '◇', '●', '✓', '○'];

/// fu-ui: an app badge's text with the agent glyphs removed and, when it claims an agent state (`needs you`), the
/// app's name first (`gh-prs: needs you`), so a badge can never pass for the agent chip next to it.
pub fn unreserved_badge_text(app: &str, text: &str) -> String {
    let t: String = text.chars().filter(|c| !AGENT_GLYPHS.contains(c)).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = t.trim_start_matches('~').trim_start().to_owned(); // a leading `~` marks the chip's guessed state
    let l = t.to_lowercase();
    if ["needs you", "needs input", "waiting for you"].iter().any(|w| l.contains(w)) && !l.starts_with(&app.to_lowercase()) {
        return format!("{app}: {t}");
    }
    t
}

/// One line, control characters as spaces, runs of whitespace collapsed, at most `max`
/// chars (an ellipsis takes the last one when cut).
pub fn clip(text: &str, max: usize) -> String {
    let one: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    let mut s: String = one.chars().take(max.saturating_sub(1)).collect();
    s.truncate(s.trim_end().len());
    s.push('…');
    s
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

/// `[ui]` contributions besides panels (from the manifest, `mmux_fleet::types::UiDecl`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUi {
    /// Palette commands (`app` may be empty here; [`AppsModel::commands`] fills it).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<AppCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusDecl>,
    /// Signal topic carrying pane badges `{pane, text, tone}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badges: Option<String>,
    /// Signal topics (globs) shown as notifications.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notifications: Vec<String>,
}

impl AppUi {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `[ui] status = {command, role?, every?}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusDecl {
    /// Request topic.
    pub command: String,
    pub role: Option<String>,
    /// Poll interval (0 = default); clamped to ≥ [`STATUS_POLL_MIN_MS`].
    pub every_ms: u64,
}

/// One `[ui] status` request the ffi polls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPoll {
    pub app: String,
    pub role: Option<String>,
    pub topic: String,
    pub every_ms: u64,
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
    /// Full installed bundle identity for live panel refresh.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tree: String,
    pub tree8: String,
    pub installed_ms: u64,
    pub instances: Vec<InstanceRow>,
    pub panels: Vec<PanelDecl>,
    /// `[ui] status` reply text (status-bar item label).
    pub status_text: Option<String>,
    pub needs_consent: bool,
    #[serde(skip_serializing_if = "AppUi::is_empty")]
    pub ui: AppUi,
    /// Live settings (`[config]` + its values, `mmux apps config`); `None` = no `[config]` or not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<AppConfig>,
}

/// An app's `[config]` and its live values: fleetctl `settings::ConfigView` (extra fields ignored).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Machines the app runs on.
    pub machines: Vec<String>,
    pub fields: Vec<SettingDecl>,
}

/// One `[config]` key: its schema, the bundle's value and the overrides.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingDecl {
    pub key: String,
    /// `int | float | bool | string`.
    #[serde(rename = "type")]
    pub ty: String,
    /// The bundle's value (manifest default, or install `--set`).
    pub default: Option<Value>,
    pub min: Option<Value>,
    pub max: Option<Value>,
    #[serde(rename = "enum")]
    pub choices: Vec<Value>,
    /// The manifest's hint: usually set per machine (every key can be).
    pub per_machine: bool,
    pub description: Option<String>,
    /// App-wide override.
    pub app: Option<Value>,
    /// Machine → override there.
    pub on: BTreeMap<String, Value>,
}

/// What a click on a setting does ([`AppsModel::setting_edit`]).
#[derive(Debug, Clone, PartialEq)]
pub enum SettingEdit {
    /// A bool flipped, an enum's next value: the change, now.
    Effect(Effect),
    /// Ask for the text: the palette prompt runs `<command> <text>`.
    Prompt { title: String, command: String, placeholder: String },
}

/// `Intent::AppsStatus` payload: the fleet's apps as the control plane sees them
/// (fleetctl status, f29). Instances are `mmux_proto::fleet::InstanceStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsSnapshot {
    pub apps: Vec<AppRow>,
    /// Nodes whose daemon is too old for apps.
    pub old_daemons: Vec<String>,
    /// Wall clock (epoch ms) when the snapshot was taken (0 = unknown).
    #[serde(skip_serializing_if = "is_zero")]
    pub wall_ms: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// Which rows the Apps tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppsFilter {
    #[default]
    All,
    /// Apps that are not `running`.
    Problems,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BadgeEntry {
    text: String,
    tone: String,
    at_ms: u64,
}

/// Per-app notification window (like the agents alert burst).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct NotifyWindow {
    start: u64,
    sent: u32,
    held: Vec<String>,
}

/// The Mac's apps model (kept in `AppState.apps`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsModel {
    /// Sorted by name.
    pub apps: Vec<AppRow>,
    /// The consent plan waiting for an answer (`ConsentPlan` JSON, CONTRACTS §9.4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consent: Option<Value>,
    /// `<node>:<grant>` the user unticked on the open sheet.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub consent_deselected: BTreeSet<String>,
    /// Nodes whose daemon is too old for apps (banner per node).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub old_daemons: Vec<String>,
    /// Open log views by instance key (formatted lines).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub logs: BTreeMap<String, Vec<String>>,
    /// Wall clock − app clock (ms), from the last snapshot with `wall_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_offset_ms: Option<i64>,
    /// f43: the Apps tab's selected row (`insp.apps.row:<app>` | `insp.apps.instance:<key>`), the app rows the
    /// user collapsed, and the Remove / Roll back waiting for its inline confirm (`insp.apps.action:<rm|rollback>:<app>`).
    /// In core (not Swift) so clicks, `ctl click` and the keys (`[mode.apps.binding]`) drive the same state. // f43
    #[serde(skip)] // f43
    pub selected: Option<String>, // f43
    #[serde(skip)] // f43
    pub collapsed: BTreeSet<String>, // f43
    #[serde(skip)] // f43
    pub confirming: Option<String>, // f43
    /// fu-ui: confirmed Removes in their undo window: app → when `apps rm` is sent (None until the first tick after
    /// the confirm puts it on the real clock). In memory only: a quit drops (cancels) them.
    #[serde(skip)]
    pub pending_rm: BTreeMap<String, Option<u64>>,
    /// Apps whose Settings section is open (`apps settings <app>`).
    #[serde(skip)]
    pub settings_open: BTreeSet<String>,
    /// The Settings section's scope per app: a machine; absent = all machines (`apps scope`).
    #[serde(skip)]
    pub settings_scope: BTreeMap<String, String>,
    /// (app, host, pane) → badge.
    #[serde(skip)]
    badges: BTreeMap<(String, String, String), BadgeEntry>,
    #[serde(skip)]
    notify: BTreeMap<String, NotifyWindow>,
    /// GH #3: apps whose last `[ui] status` reply said something needs the user
    /// (`{text, attention: true}`); a plain string reply clears it.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub status_attention: BTreeSet<String>,
}

impl AppsModel {
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty() && self.consent.is_none() && self.old_daemons.is_empty() && self.logs.is_empty()
    }

    fn app_mut(&mut self, name: &str) -> Option<&mut AppRow> {
        self.apps.iter_mut().find(|a| a.name == name)
    }

    pub fn app(&self, name: &str) -> Option<&AppRow> {
        self.apps.iter().find(|a| a.name == name)
    }

    /// Wall clock at app clock `now`.
    fn wall(&self, now: u64) -> u64 {
        match self.clock_offset_ms {
            Some(o) => (i128::from(now) + i128::from(o)).clamp(0, i128::from(u64::MAX)) as u64,
            None => now,
        }
    }

    // ------------------------------------------------------------ feeds

    /// `Intent::AppsStatus`: the control plane's full view. Apps and instances not in it go;
    /// an instance we already hold with a newer `since_ms` (a later `app.instance`) is kept.
    pub fn apply_status(&mut self, status: AppsSnapshot, now: u64) {
        if status.wall_ms > 0 {
            self.clock_offset_ms = Some(i64::try_from(i128::from(status.wall_ms) - i128::from(now)).unwrap_or(0));
        }
        let old: BTreeSet<String> = status.old_daemons.iter().cloned().collect();
        let mut apps: Vec<AppRow> = Vec::with_capacity(status.apps.len());
        for mut a in status.apps {
            let prev = self.apps.iter().find(|p| p.name == a.name);
            let mut seen = BTreeSet::new();
            let mut insts = Vec::with_capacity(a.instances.len());
            for mut i in std::mem::take(&mut a.instances) {
                if i.key.is_empty() {
                    i.key = instance_key(&a.name, &i.role, &i.node);
                }
                if i.state.is_empty() {
                    i.state = "unknown".into();
                }
                i.old_daemon |= old.contains(&i.node);
                if !seen.insert(i.key.clone()) {
                    continue;
                }
                match prev.and_then(|p| p.instances.iter().find(|x| x.key == i.key)) {
                    Some(p) if p.since_ms > i.since_ms => insts.push(p.clone()),
                    _ => insts.push(i),
                }
            }
            insts.sort_by(|x, y| (&x.role, &x.node).cmp(&(&y.role, &y.node)));
            a.instances = insts;
            if a.status_text.is_none() {
                a.status_text = prev.and_then(|p| p.status_text.clone());
            }
            a.status_text = a.status_text.map(|t| clip(&t, STATUS_TEXT_MAX)).filter(|t| !t.is_empty());
            apps.push(a);
        }
        apps.sort_by(|x, y| x.name.cmp(&y.name));
        apps.dedup_by(|x, y| x.name == y.name);
        self.apps = apps;
        let names: BTreeSet<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        self.status_attention.retain(|a| names.contains(a.as_str()));
        self.old_daemons = old.into_iter().collect();
        let keys: BTreeSet<&str> = self.apps.iter().flat_map(|a| a.instances.iter().map(|i| i.key.as_str())).collect();
        self.logs.retain(|k, _| keys.contains(k.as_str()));
        let names: BTreeSet<&str> = self.apps.iter().map(|a| a.name.as_str()).collect();
        self.badges.retain(|(a, _, _), _| names.contains(a.as_str()));
        self.notify.retain(|a, _| names.contains(a.as_str()));
    }

    /// `Intent::AppInstance` (topic `app.instance` from `node`). The newer `since_ms` wins
    /// (equal: the later message). An unknown app gets a row (`needs_consent = false`).
    /// Returns whether the row changed.
    pub fn apply_instance(&mut self, node: &str, ev: InstanceStatus, now: u64) -> bool {
        let _ = now; // ordering is by the daemon's since_ms, not arrival
        let node = if node.is_empty() { ev.node.as_str() } else { node };
        if ev.app.is_empty() || ev.role.is_empty() || node.is_empty() {
            return false;
        }
        let key = instance_key(&ev.app, &ev.role, node);
        let pos = match self.apps.binary_search_by(|a| a.name.as_str().cmp(&ev.app)) {
            Ok(p) => p,
            Err(p) => {
                let tree8: String = ev.version.chars().take(8).collect();
                self.apps.insert(p, AppRow { name: ev.app.clone(), tree8, needs_consent: false, ..Default::default() });
                p
            }
        };
        let app = &mut self.apps[pos];
        let row = InstanceRow {
            key: key.clone(),
            node: node.to_owned(),
            role: ev.role.clone(),
            state: ev.state.as_str().to_owned(),
            health_ms: ev.health_ms,
            restarts: ev.restarts,
            version: ev.version.clone(),
            since_ms: ev.since_ms,
            reason: ev.reason.clone(),
            // it speaks app.instance: not an old daemon
            old_daemon: false,
        };
        match app.instances.iter_mut().find(|i| i.key == key) {
            Some(i) if i.since_ms > ev.since_ms => return false,
            Some(i) => *i = row,
            None => {
                app.instances.push(row);
                app.instances.sort_by(|x, y| (&x.role, &x.node).cmp(&(&y.role, &y.node)));
            }
        }
        true
    }

    /// The host `node` disconnected: its instances are `unknown` until it reports again.
    pub fn host_gone(&mut self, node: &str) {
        for i in self.apps.iter_mut().flat_map(|a| a.instances.iter_mut()).filter(|i| i.node == node) {
            i.state = "unknown".into();
            i.health_ms = None;
        }
    }

    /// `Intent::AppStatusText`: `[ui] status` reply text (one line, ≤ 64 chars; None or empty
    /// hides the item). Unknown apps are ignored.
    pub fn apply_status_text(&mut self, app: &str, text: Option<String>) {
        self.apply_status_reply(app, text, false);
    }

    /// `Intent::AppStatus`: a `[ui] status` reply with its attention flag (GH #3: `{text, attention:
    /// true}` = something needs the user; the status item and the app's sidebar rows are marked).
    /// Unknown apps are ignored.
    pub fn apply_status_reply(&mut self, app: &str, text: Option<String>, attention: bool) {
        let Some(a) = self.app_mut(app) else { return };
        a.status_text = text.map(|t| clip(&t, STATUS_TEXT_MAX)).filter(|t| !t.is_empty());
        if attention {
            self.status_attention.insert(app.to_owned());
        } else {
            self.status_attention.remove(app);
        }
    }

    /// GH #3: the app's last `[ui] status` reply flagged attention.
    pub fn status_needs_user(&self, app: &str) -> bool {
        self.status_attention.contains(app) && self.app(app).is_some()
    }

    /// `Intent::AppLogs`: an instance's log lines (opens its log view).
    pub fn apply_logs(&mut self, key: &str, result: &AppLogsResult) {
        if !self.apps.iter().any(|a| a.instances.iter().any(|i| i.key == key)) {
            return;
        }
        let mut lines = logs_view(key, result).lines;
        if lines.len() > LOG_LINES_MAX {
            lines.drain(..lines.len() - LOG_LINES_MAX);
        }
        self.logs.insert(key.to_owned(), lines);
    }

    /// Close an instance's log view.
    pub fn close_logs(&mut self, key: &str) -> bool {
        self.logs.remove(key).is_some()
    }

    /// `Intent::AppSignal`: a signal of `app` delivered to the Mac. `[ui] badges` topic →
    /// pane badge `{pane, text, tone}`; `[ui] notifications` topics → `Effect::AppNotify`
    /// (≤ 3 per app per minute, the rest coalesced into one at the window's end).
    pub fn apply_signal(&mut self, node: &str, app: &str, topic: &str, data: &Value, now: u64) -> Vec<Effect> {
        let Some(row) = self.app(app) else { return Vec::new() };
        let badge = row.ui.badges.as_deref() == Some(topic);
        let notify = row.ui.notifications.iter().any(|p| crate::element::glob(p, topic));
        self.badges.retain(|_, b| now.saturating_sub(b.at_ms) < BADGE_TTL_MS);
        if badge {
            self.badge(node, app, data, now);
        }
        let mut fx = self.roll(now);
        if notify {
            fx.extend(self.notify(app, topic, data, now));
        }
        fx
    }

    fn badge(&mut self, node: &str, app: &str, data: &Value, now: u64) {
        let pane = match data.get("pane") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return,
        };
        let pane = pane.strip_prefix("pane:").unwrap_or(&pane).to_owned();
        let (host, pane) = match pane.split_once('/') {
            Some((h, p)) => (h.to_owned(), p.to_owned()),
            None => (data.get("node").and_then(Value::as_str).unwrap_or(node).to_owned(), pane),
        };
        if host.is_empty() || pane.is_empty() {
            return;
        }
        let text = clip(&unreserved_badge_text(app, data.get("text").and_then(Value::as_str).unwrap_or_default()), BADGE_TEXT_MAX);
        let k = (app.to_owned(), host, pane);
        if text.is_empty() {
            self.badges.remove(&k);
            return;
        }
        let tone = match data.get("tone").and_then(Value::as_str) {
            Some(t @ ("info" | "ok" | "warn" | "error")) => t.to_owned(),
            _ => "info".to_owned(),
        };
        self.badges.insert(k, BadgeEntry { text, tone, at_ms: now });
    }

    fn notify(&mut self, app: &str, topic: &str, data: &Value, now: u64) -> Vec<Effect> {
        let (title, body) = match data {
            Value::String(s) => (app.to_owned(), s.clone()),
            Value::Object(o) => (
                o.get("title").and_then(Value::as_str).map_or_else(|| app.to_owned(), str::to_owned),
                o.get("body").or_else(|| o.get("text")).and_then(Value::as_str).map_or_else(|| topic.to_owned(), str::to_owned),
            ),
            _ => (app.to_owned(), topic.to_owned()),
        };
        let (title, body) = (clip(&title, 120), clip(&body, 400));
        let w = self.notify.entry(app.to_owned()).or_insert_with(|| NotifyWindow { start: now, ..Default::default() });
        if w.sent >= NOTIFY_BURST {
            w.held.push(title);
            return Vec::new();
        }
        w.sent += 1;
        vec![Effect::AppNotify { app: app.to_owned(), title, body }]
    }

    /// End expired notification windows: one summary per app for what was held back.
    fn roll(&mut self, now: u64) -> Vec<Effect> {
        let done: Vec<String> = self.notify.iter().filter(|(_, w)| now.saturating_sub(w.start) >= NOTIFY_WINDOW_MS).map(|(a, _)| a.clone()).collect();
        let mut fx = Vec::new();
        for app in done {
            let Some(w) = self.notify.remove(&app) else { continue };
            if w.held.is_empty() {
                continue;
            }
            let n = w.held.len();
            let title = format!("{app}: {n} more notification{}", if n == 1 { "" } else { "s" });
            let mut uniq: Vec<&str> = Vec::new();
            for t in &w.held {
                if !uniq.contains(&t.as_str()) {
                    uniq.push(t);
                }
            }
            fx.push(Effect::AppNotify { app, title, body: clip(&uniq.join(", "), 400) });
        }
        fx
    }

    /// `Intent::Tick`: coalesced notification summaries whose window ended; expired badges.
    pub fn tick(&mut self, now: u64) -> Vec<Effect> {
        self.badges.retain(|_, b| now.saturating_sub(b.at_ms) < BADGE_TTL_MS);
        self.roll(now)
    }

    /// When the next [`Self::tick`] has work (a notification window with held messages ends).
    pub fn next_deadline(&self) -> Option<u64> {
        let rm = self.pending_rm.values().map(|d| d.unwrap_or(0)).min(); // fu-ui: unanchored = tick now
        self.notify.values().filter(|w| !w.held.is_empty()).map(|w| w.start + NOTIFY_WINDOW_MS).chain(rm).min()
    }

    /// fu-ui: Removes whose undo window has ended at `now` (taken off the pending list); a window not yet started
    /// starts now (the first tick after the confirm carries the real clock).
    pub fn due_removals(&mut self, now: u64) -> Vec<String> {
        for d in self.pending_rm.values_mut() {
            d.get_or_insert(now + RM_UNDO_MS);
        }
        let due: Vec<String> = self.pending_rm.iter().filter(|(_, d)| d.is_some_and(|d| d <= now)).map(|(a, _)| a.clone()).collect();
        for a in &due {
            self.pending_rm.remove(a);
        }
        due
    }

    // ------------------------------------------------------------ consent

    /// `Intent::AppConsent`: hold the plan for the sheet; Swift shows it.
    pub fn consent_prompt(&mut self, plan: Value) -> Vec<Effect> {
        self.consent = Some(plan.clone());
        self.consent_deselected.clear();
        // f43 (Diptych P0): a powerful grant the plan adds starts unticked; you tick it on purpose
        let start_off: Vec<String> = self.consent_view().map(|v| v.grants.iter().filter(|g| g.powerful && g.added).map(|g| format!("{}:{}", g.node, g.grant)).collect()).unwrap_or_default(); // f43
        self.consent_deselected.extend(start_off); // f43
        vec![Effect::AppConsentPrompt { plan }]
    }

    /// Tick / untick `sheet.consent.grant:<node>:<grant>` (`<node>:<grant>`).
    pub fn toggle_consent_grant(&mut self, node_grant: &str) -> bool {
        let known = self.consent_view().is_some_and(|c| c.grants.iter().any(|g| format!("{}:{}", g.node, g.grant) == node_grant));
        if !known {
            return false;
        }
        if !self.consent_deselected.remove(node_grant) {
            self.consent_deselected.insert(node_grant.to_owned());
        }
        true
    }

    /// `Intent::AppConsentAnswer`: close the sheet and tell the control plane
    /// (`Effect::AppAction{app, action: "consent", target: {"approved", "version", "deselected"}}`).
    /// An answer for an app whose sheet is not open does nothing.
    pub fn consent_answer(&mut self, app: &str, approved: bool, deselected: Vec<String>) -> Vec<Effect> {
        let Some(plan) = &self.consent else { return Vec::new() };
        let plan_app = plan.get("app").and_then(Value::as_str).unwrap_or_default().to_owned();
        if !app.is_empty() && app != plan_app {
            return Vec::new();
        }
        let version = plan.get("version").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut d: BTreeSet<String> = std::mem::take(&mut self.consent_deselected);
        d.extend(deselected);
        if !approved {
            d.clear();
        }
        self.consent = None;
        let target = json!({"approved": approved, "version": version, "deselected": d}).to_string();
        vec![Effect::AppAction { app: plan_app, action: "consent".into(), target: Some(target) }]
    }

    /// The consent sheet for `consent`: per node rows of roles / grants / talk / drivers /
    /// secrets, each marked `added` when the plan's diff lists it.
    pub fn consent_view(&self) -> Option<ConsentView> {
        let plan = self.consent.as_ref()?;
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let strs = |v: Option<&Value>| -> Vec<String> {
            match v {
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
                _ => Vec::new(),
            }
        };
        let app = s(plan, "app");
        let added = strs(plan.get("added"));
        let removed = strs(plan.get("removed"));
        let is_added = |x: &str| added.iter().any(|a| a == x);
        let mut machines = Vec::new();
        let mut grants_flat = Vec::new();
        if let Some(Value::Object(ms)) = plan.get("machines") {
            for (node, m) in ms {
                let grants: Vec<ConsentGrantView> = strs(m.get("grants"))
                    .into_iter()
                    .map(|g| {
                        let ng = format!("{node}:{g}");
                        ConsentGrantView {
                            id: format!("sheet.consent.grant:{ng}"),
                            node: node.clone(),
                            added: is_added(&format!("{node}: {g}")),
                            checked: !self.consent_deselected.contains(&ng),
                            meaning: match g.strip_prefix("ui.commands:") { Some("open-url") => "open https links in your browser (only the mmux command open-url)".into(), Some(v) => format!("run only the mmux command `{v}` in this Mac's app"), None => grant_meaning(&g).into() }, // f52; f43: say which command
                            powerful: grant_powerful(&g), // f52, f63; f43: + pane.write, secrets:*, agents.tools
                            tools: if g == "agents.tools" { consent_tools(m, node, &added) } else { Vec::new() }, // f52: the declared tool names; f43: + added
                            grant: g,
                        }
                    })
                    .collect();
                let talk = strs(m.get("talk")).into_iter().map(|t| ConsentLine { added: is_added(&format!("talk {t}")), text: t }).collect();
                let drivers = match m.get("drivers") {
                    Some(Value::Object(d)) => d
                        .iter()
                        .map(|(name, sha)| {
                            let sha = sha.as_str().unwrap_or_default();
                            let text = if sha.starts_with("sha256:") || sha.is_empty() { format!("{name} {sha}") } else { format!("{name} sha256:{sha}") };
                            ConsentLine { added: added.iter().any(|a| a.starts_with(&format!("driver {name} "))), text: text.trim_end().to_owned() }
                        })
                        .collect(),
                    other => strs(other).into_iter().map(|t| ConsentLine { added: added.iter().any(|a| a.starts_with(&format!("driver {t}"))), text: t }).collect(),
                };
                let secrets = strs(m.get("secrets")).into_iter().map(|x| ConsentLine { added: is_added(&format!("{node}: secrets:{x}")), text: x }).collect();
                grants_flat.extend(grants.iter().cloned());
                machines.push(ConsentMachineView { node: node.clone(), roles: strs(m.get("roles")), grants, talk, drivers, secrets });
            }
        }
        let warnings = match plan.get("warnings") {
            Some(Value::Array(ws)) => ws
                .iter()
                .filter_map(|w| match w {
                    Value::String(t) => Some(t.clone()),
                    Value::Object(_) => {
                        let text = s(w, "text");
                        let node = s(w, "node");
                        let body = if text.is_empty() { s(w, "reason") } else { text };
                        Some(if node.is_empty() || body.starts_with(&format!("{node}:")) { body } else { format!("{node}: {body}") })
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        // f43 (Diptych P0): what to read before approving, pinned above the list: powerful grants, secrets, warnings
        let mut summary = Vec::new(); // f43
        let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new(); // f43: grant → nodes
        for g in grants_flat.iter().filter(|g| g.powerful) { by.entry(g.grant.clone()).or_default().push(g.node.clone()); } // f43
        let mut on: BTreeMap<String, Vec<String>> = BTreeMap::new(); // f43: nodes → grants ("agents.approve, agents.tools on forge")
        for (g, n) in by { on.entry(n.join(", ")).or_default().push(g); } // f43
        if !on.is_empty() { summary.push(ConsentLine { added: false, text: format!("Powerful: {}. New ones start unticked.", on.iter().map(|(n, g)| format!("{} on {n}", g.join(", "))).collect::<Vec<_>>().join("; ")) }); } // f43
        for w in &warnings { summary.push(ConsentLine { added: true, text: w.clone() }); } // f43: added = a warning
        Some(ConsentView {
            summary, // f43
            id: "sheet.consent".into(),
            version: s(plan, "version"),
            app,
            grants: grants_flat,
            warnings,
            approve_id: "sheet.consent.approve".into(),
            cancel_id: "sheet.consent.cancel".into(),
            commands: strs(plan.get("commands")).into_iter().map(|t| ConsentLine { added: false, text: t }).collect(), // f63
            blobs: plan.get("blobs").and_then(|b| b.as_str()).map(|t| ConsentLine { added: false, text: t.to_owned() }), // §16
            schedules: match plan.get("schedules") { // scheduled jobs: `<role>: every day at 03:00 local on machines labelled devbox (3 now)` + its detail
                Some(Value::Array(a)) => a.iter().map(|x| ConsentScheduleView { id: format!("sheet.consent.schedule:{}", s(x, "role")), role: s(x, "role"), text: s(x, "text"), detail: s(x, "detail") }).collect(),
                _ => Vec::new(),
            },
            machines,
            added,
            removed,
        })
    }

    // ------------------------------------------------------------ views

    /// The app's health: `consent` (waiting for approval), `failed` (an instance failed),
    /// `degraded` (an instance not running, or none), else `running`. Old-daemon instances
    /// (never placed) don't count.
    pub fn health(a: &AppRow) -> &'static str {
        if a.needs_consent {
            return "consent";
        }
        let live: Vec<&InstanceRow> = a.instances.iter().filter(|i| !i.old_daemon).collect();
        if live.iter().any(|i| i.state == "failed") {
            "failed"
        } else if live.is_empty() || live.iter().any(|i| i.state != "running" && i.state != "scheduled") { // a job role between runs is up
            "degraded"
        } else {
            "running"
        }
    }

    /// The Apps tab body at app clock `now`.
    pub fn view(&self, now: u64) -> AppsView {
        self.view_with(now, AppsFilter::All)
    }

    /// The Apps tab body, filtered.
    pub fn view_with(&self, now: u64, filter: AppsFilter) -> AppsView {
        let wall = self.wall(now);
        let rows: Vec<AppRowView> = self.apps.iter().filter(|a| filter == AppsFilter::All || Self::health(a) != "running").map(|a| self.row_view(a, wall)).collect();
        let banners = self
            .old_daemons
            .iter()
            .map(|n| AppsBanner { node: n.clone(), text: format!("{n}: daemon too old for apps (update mmuxd there)") })
            .collect();
        let empty = rows.is_empty().then(|| match filter {
            AppsFilter::All => AppsEmpty { title: "No apps installed".into(), detail: "Install one with `mmux apps install <dir|git-url>`.".into() },
            AppsFilter::Problems => AppsEmpty { title: "Every app is running".into(), detail: String::new() },
        });
        let selected = self.selected.clone().filter(|s| self.selectable().contains(s)); // f43
        AppsView { header: "Apps".into(), rows, empty, banners, selected } // f43: + selected
    }

    // ------------------------------------------------------------ f43: selection, collapse, inline confirm

    /// Rows the keyboard walks, in view order: each app, then its instances unless collapsed. // f43
    pub fn selectable(&self) -> Vec<String> { // f43
        let mut out = Vec::new(); // f43
        for a in &self.apps { // f43
            let row = format!("insp.apps.row:{}", a.name); // f43
            let open = !self.collapsed.contains(&row); // f43
            out.push(row); // f43
            if open { out.extend(a.instances.iter().map(|i| format!("insp.apps.instance:{}", i.key))); } // f43
        } // f43
        out // f43
    } // f43

    /// `apps select +n|-n|<app>|<app>/<role>@<node>`: move the selection or select a row; false = no such row. // f43
    pub fn select(&mut self, what: &str) -> bool { // f43
        let ids = self.selectable(); // f43
        if ids.is_empty() { return false; } // f43
        let cur = self.selected.as_ref().and_then(|s| ids.iter().position(|i| i == s)); // f43
        let id = match what.parse::<i64>() { // f43
            Ok(d) if what.starts_with(['+', '-']) => { // f43
                let i = match cur { Some(c) => (c as i64 + d).clamp(0, ids.len() as i64 - 1), None if d < 0 => ids.len() as i64 - 1, None => 0 }; // f43
                ids[i as usize].clone() // f43
            } // f43
            _ => { // f43
                let id = if what.contains('/') { format!("insp.apps.instance:{what}") } else { format!("insp.apps.row:{what}") }; // f43
                if !ids.contains(&id) { return false; } // f43
                id // f43
            } // f43
        }; // f43
        self.selected = Some(id); // f43
        true // f43
    } // f43

    /// Expand / collapse an app's instances (`apps toggle <app>`, a click on its row) and select it. // f43
    pub fn toggle(&mut self, app: &str) -> bool { // f43
        if self.app(app).is_none() { return false; } // f43
        let row = format!("insp.apps.row:{app}"); // f43
        if !self.collapsed.remove(&row) { self.collapsed.insert(row.clone()); } // f43
        self.selected = Some(row); // f43
        true // f43
    } // f43

    /// The selected target: `<app>` for an app row, `<app>/<role>@<node>` for an instance. // f43
    pub fn selected_target(&self) -> Option<String> { // f43
        let s = self.selected.as_deref()?; // f43
        s.strip_prefix("insp.apps.instance:").or_else(|| s.strip_prefix("insp.apps.row:")).map(str::to_owned) // f43
    } // f43

    /// Arm the inline confirm of Remove / Roll back on `app` (the first click; nothing is sent yet). // f43
    pub fn ask(&mut self, kind: &str, app: &str) -> bool { // f43
        if !matches!(kind, "rm" | "rollback") || self.app(app).is_none() { return false; } // f43
        self.confirming = Some(format!("insp.apps.action:{kind}:{app}")); // f43
        self.selected = Some(format!("insp.apps.row:{app}")); // f43
        true // f43
    } // f43

    /// Close the inline confirm; false when none was open. // f43
    pub fn cancel_confirm(&mut self) -> bool { self.confirming.take().is_some() } // f43

    // ------------------------------------------------------------ live settings (`mmux apps config`)

    fn config_of(&self, app: &str) -> Result<&AppConfig, String> {
        let a = self.app(app).ok_or_else(|| format!("apps: {app} is not installed"))?;
        a.config.as_ref().filter(|c| !c.fields.is_empty()).ok_or_else(|| format!("apps: {app} has no settings ([config])"))
    }

    fn field(&self, app: &str, key: &str) -> Result<&SettingDecl, String> {
        let c = self.config_of(app)?;
        c.fields.iter().find(|f| f.key == key).ok_or_else(|| format!("apps: {app} has no setting `{key}` (settings: {})", c.fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>().join(", ")))
    }

    /// `apps settings <app>`: open / close the app's Settings section (and select its row).
    pub fn toggle_settings(&mut self, app: &str) -> Result<(), String> {
        self.config_of(app)?;
        if !self.settings_open.remove(app) {
            self.settings_open.insert(app.to_owned());
            self.collapsed.remove(&format!("insp.apps.row:{app}"));
        }
        self.selected = Some(format!("insp.apps.row:{app}"));
        Ok(())
    }

    /// The Settings scope of `app`: `None` = all machines.
    pub fn scope(&self, app: &str) -> Option<&str> { self.settings_scope.get(app).map(String::as_str) }

    /// `apps scope <app> <*|machine|next>`: the machine the form shows and edits (`*`: all).
    pub fn set_scope(&mut self, app: &str, what: &str) -> Result<(), String> {
        let c = self.config_of(app)?;
        let mut opts: Vec<String> = vec!["*".into()];
        opts.extend(c.machines.iter().cloned());
        let to = match what {
            "next" => {
                let cur = self.scope(app).unwrap_or("*");
                let i = opts.iter().position(|o| o == cur).map_or(0, |i| (i + 1) % opts.len());
                opts[i].clone()
            }
            "*" | "all" => "*".into(),
            n if opts.iter().any(|o| o == n) || c.fields.iter().any(|f| f.on.contains_key(n)) => n.to_owned(),
            n => return Err(format!("apps: {app} does not run on {n} (machines: {})", c.machines.join(", "))),
        };
        self.settings_open.insert(app.to_owned());
        match to.as_str() {
            "*" => self.settings_scope.remove(app),
            _ => self.settings_scope.insert(app.to_owned(), to),
        };
        Ok(())
    }

    /// The value `f` has at `scope` (`None` = all machines) and where it comes from.
    fn value_at<'a>(f: &'a SettingDecl, scope: Option<&str>) -> (Option<&'a Value>, &'static str, bool) {
        if let Some(v) = scope.and_then(|n| f.on.get(n)) {
            return (Some(v), "this machine", true);
        }
        match &f.app {
            Some(v) => (Some(v), "all machines", scope.is_none()),
            None => (f.default.as_ref(), "default", false),
        }
    }

    /// `apps set <app> <*|machine> <key> <value…>`: the change for the controller (it checks the
    /// value against `[config]`; a refusal comes back as an error toast, nothing changed).
    pub fn setting_set(&self, app: &str, scope: &str, key: &str, value: &str) -> Result<Effect, String> {
        self.field(app, key)?;
        Ok(config_effect(app, scope, json!({ key: value }), json!([])))
    }

    /// `apps unset <app> <*|machine> <key>`: back to the app-wide value (a machine) or the default.
    pub fn setting_unset(&self, app: &str, scope: &str, key: &str) -> Result<Effect, String> {
        self.field(app, key)?;
        Ok(config_effect(app, scope, json!({}), json!([key])))
    }

    /// A click on `insp.apps.setting:<app>/<key>` (`apps edit <app>/<key>`) at the app's scope.
    pub fn setting_edit(&self, target: &str) -> Result<SettingEdit, String> {
        let (app, key) = target.split_once('/').ok_or_else(|| format!("apps edit: want <app>/<key>, got `{target}`"))?;
        let f = self.field(app, key)?;
        let scope = self.scope(app);
        let sc = scope.unwrap_or("*");
        let (v, _, _) = Self::value_at(f, scope);
        if f.ty == "bool" {
            let on = v.and_then(Value::as_bool).unwrap_or(false);
            return self.setting_set(app, sc, key, if on { "false" } else { "true" }).map(SettingEdit::Effect);
        }
        if !f.choices.is_empty() {
            let i = v.and_then(|v| f.choices.iter().position(|c| c == v)).map_or(0, |i| (i + 1) % f.choices.len());
            return self.setting_set(app, sc, key, &value_text(&f.choices[i])).map(SettingEdit::Effect);
        }
        let on = scope.map_or_else(|| "all machines".to_owned(), str::to_owned);
        let now = v.map(value_text).filter(|t| !t.is_empty()).map(|t| format!(" · now {t}")).unwrap_or_default();
        Ok(SettingEdit::Prompt {
            title: format!("{app} {key} on {on}"),
            command: format!("apps set {} {} {}", crate::command::quote_arg(app), crate::command::quote_arg(sc), crate::command::quote_arg(key)),
            placeholder: format!("{}{now}", type_text(f)),
        })
    }

    fn settings_view(&self, a: &AppRow) -> Option<SettingsView> {
        let c = a.config.as_ref().filter(|c| !c.fields.is_empty() && self.settings_open.contains(&a.name))?;
        let n = &a.name;
        let scope = self.scope(n);
        let sc = scope.unwrap_or("*");
        let mut options = vec![ScopeOption { value: "*".into(), label: "All machines".into(), command: format!("apps scope {} '*'", crate::command::quote_arg(n)), selected: scope.is_none() }];
        let mut machines = c.machines.clone();
        if let Some(s) = scope.filter(|s| !machines.iter().any(|m| m == s)) {
            machines.push(s.to_owned());
        }
        options.extend(machines.iter().map(|m| ScopeOption { value: m.clone(), label: m.clone(), command: format!("apps scope {} {}", crate::command::quote_arg(n), crate::command::quote_arg(m)), selected: scope == Some(m.as_str()) }));
        let fields = c
            .fields
            .iter()
            .map(|f| {
                let (v, source, overridden) = Self::value_at(f, scope);
                let kind = if f.ty == "bool" { "bool" } else if !f.choices.is_empty() { "enum" } else { f.ty.as_str() };
                let mut detail = vec![type_text(f)];
                if scope.is_none() {
                    let differs: Vec<String> = f.on.iter().map(|(m, x)| format!("{m}: {}", value_text(x))).collect();
                    if !differs.is_empty() {
                        detail.push(format!("set per machine on {}", differs.join(", ")));
                    } else if f.per_machine {
                        detail.push("usually set per machine".into());
                    }
                }
                let id = format!("insp.apps.setting:{n}/{}", f.key);
                let choices: Vec<String> = f.choices.iter().map(value_text).collect();
                SettingView {
                    reset_id: overridden.then(|| format!("insp.apps.setting.reset:{n}/{}", f.key)),
                    choice_commands: choices.iter().map(|x| format!("apps set {} {} {} {}", crate::command::quote_arg(n), crate::command::quote_arg(sc), crate::command::quote_arg(&f.key), crate::command::quote_arg(x))).collect(),
                    choices,
                    id,
                    key: f.key.clone(),
                    kind: kind.into(),
                    value: v.map(value_text).unwrap_or_default(),
                    source: source.into(),
                    overridden,
                    help: f.description.clone().unwrap_or_default(),
                    detail: detail.join(" · "),
                    per_machine: f.per_machine,
                }
            })
            .collect();
        let label = scope.map_or_else(|| "All machines".to_owned(), str::to_owned);
        Some(SettingsView { id: format!("insp.apps.settings:{n}"), scope: ScopeView { id: format!("insp.apps.settings.scope:{n}"), label, value: sc.into(), options }, fields })
    }

    fn row_view(&self, a: &AppRow, wall: u64) -> AppRowView {
        let state = Self::health(a);
        let live = a.instances.iter().filter(|i| !i.old_daemon).count();
        let running = a.instances.iter().filter(|i| !i.old_daemon && (i.state == "running" || i.state == "scheduled")).count();
        let mut detail = Vec::new();
        if !a.version.is_empty() {
            detail.push(a.version.clone());
        }
        if !a.tree8.is_empty() {
            detail.push(a.tree8.clone());
        }
        detail.push(if state == "consent" { "waiting for consent".to_owned() } else { format!("{running}/{live} running") });
        if let Some(t) = &a.status_text {
            detail.push(t.clone());
        }
        let n = &a.name;
        let act = |kind: &str, label: &str, command: String| ActionView { id: format!("insp.apps.action:{kind}:{n}"), label: label.into(), command };
        let mut actions = Vec::new();
        for (i, p) in a.panels.iter().enumerate() {
            let label = if p.title.is_empty() { p.name.clone() } else { p.title.clone() };
            // the first panel is `panel:<app>`, others `panel:<app>/<panel>`
            let id = if i == 0 { format!("insp.apps.action:panel:{n}") } else { format!("insp.apps.action:panel:{n}/{}", p.name) };
            actions.push(ActionView { id, label, command: String::new() });
        }
        if a.config.as_ref().is_some_and(|c| !c.fields.is_empty()) {
            actions.push(act("settings", "Settings", format!("apps settings {n}")));
        }
        actions.push(act("restart", "Restart", format!("apps restart {n}")));
        actions.push(act("rollback", "Roll back", format!("apps rollback {n}")));
        actions.push(act("rm", "Remove", String::new()));
        let instances = a.instances.iter().map(|i| self.instance_view(a, i, wall)).collect();
        let row_id = format!("insp.apps.row:{n}"); // f43
        let confirm = self.confirming.as_deref().and_then(|c| c.strip_prefix("insp.apps.action:")).and_then(|r| r.split_once(':')).filter(|(_, a)| a == n).map(|(kind, _)| ConfirmView { // f43
            label: if kind == "rm" { "Remove".into() } else { "Roll back".into() }, // f43
            question: if kind == "rm" { "Remove from all machines?".into() } else { "Roll back to the last version?".into() }, // f43: the app name is the row header; fits ~400 pt
            confirm_id: format!("insp.apps.confirm:{kind}:{n}"), // f43
            cancel_id: format!("insp.apps.cancel:{kind}:{n}"), // f43
            kind: kind.to_owned(), // f43
        }); // f43
        AppRowView {
            collapsed: self.collapsed.contains(&row_id), // f43
            confirm, // f43
            id: row_id, // f43
            app: n.clone(),
            state: state.into(),
            title: n.clone(),
            detail: detail.join(" · "),
            instances,
            actions,
            version: a.version.clone(),
            tree8: a.tree8.clone(),
            status_text: a.status_text.clone(),
            settings: self.settings_view(a),
        }
    }

    fn instance_view(&self, a: &AppRow, i: &InstanceRow, wall: u64) -> InstanceView {
        let at = i.key.split_once('/').map_or(i.key.as_str(), |(_, r)| r);
        // f43: a since_ms up to 5 min ahead of this clock (daemon clock skew, the fixture script) reads as just now, not blank
        let age = if i.since_ms > 0 && wall + SKEW_MS >= i.since_ms { crate::agents::age(wall.saturating_sub(i.since_ms)) } else { String::new() }; // f43
        let version: String = i.version.chars().take(8).collect();
        let health = i.health_ms.map(|h| format!("{h} ms"));
        let mut label = vec![format!("{}@{}", i.role, i.node)];
        if i.old_daemon {
            label.push("old daemon".into());
        } else {
            label.push(match &i.reason {
                Some(r) if !r.is_empty() && i.state != "running" && i.state != "scheduled" => format!("{} ({r})", i.state),
                _ => i.state.clone(),
            });
            if !age.is_empty() {
                label.push(age.clone());
            }
            if i.restarts > 0 {
                label.push(format!("{} restart{}", i.restarts, if i.restarts == 1 { "" } else { "s" }));
            }
            if let Some(h) = &health {
                label.push(h.clone());
            }
            if !version.is_empty() && version != a.tree8 {
                label.push(version.clone());
            }
        }
        let actions = if i.old_daemon {
            Vec::new()
        } else {
            vec![
                ActionView { id: format!("insp.apps.action:restart:{}", i.key), label: "Restart".into(), command: String::new() },
                ActionView { id: format!("insp.apps.action:logs:{}", i.key), label: "Logs".into(), command: format!("apps logs {}", i.key) },
            ]
        };
        let logs = self.logs.get(&i.key).map(|l| LogsView { id: format!("insp.apps.logs:{}", i.key), lines: l.clone() });
        InstanceView {
            id: format!("insp.apps.instance:{}", i.key),
            key: i.key.clone(),
            state: i.state.clone(),
            label: label.join(" · "),
            old_daemon: i.old_daemon,
            actions,
            logs,
            role: i.role.clone(),
            node: i.node.clone(),
            at: at.to_owned(),
            age,
            restarts: i.restarts,
            version,
            health,
            reason: i.reason.clone(),
        }
    }

    // ------------------------------------------------------------ contributions

    /// Status-bar items (`status.app:<app>`) for apps with `[ui] status` text; click = `apps open`.
    pub fn status_items(&self) -> Vec<StatusItem> {
        self.apps
            .iter()
            .filter_map(|a| {
                let text = a.status_text.clone().filter(|t| !t.is_empty())?;
                let state = Self::health(a);
                Some(StatusItem {
                    id: format!("status.app:{}", a.name),
                    app: a.name.clone(),
                    tooltip: format!("{} · {state}", a.name),
                    label: text,
                    command: Some("apps open".into()),
                    state: state.into(),
                    attention: self.status_attention.contains(&a.name),
                })
            })
            .collect()
    }

    /// GH #3: an installed app's `[ui] status` text, health (`running|degraded|failed|consent`) and
    /// attention flag, the same fields its status item ([`Self::status_items`]) carries. None = not installed.
    pub fn app_status(&self, app: &str) -> Option<(Option<String>, &'static str, bool)> {
        self.app(app).map(|a| (a.status_text.clone().filter(|t| !t.is_empty()), Self::health(a), self.status_attention.contains(app)))
    }

    /// The word the status bar draws next to an app's health dot when it isn't running well
    /// (`AppContrib.healthWord`): this is how a status item says the app needs the user.
    pub fn health_word(state: &str) -> Option<&'static str> {
        match state {
            "failed" => Some("failed"),
            "degraded" => Some("degraded"),
            "consent" => Some("needs consent"),
            _ => None,
        }
    }

    /// The theme token of an app's health dot (`AppContrib.token`).
    pub fn health_token(state: &str) -> &'static str {
        match state {
            "running" => "ok",
            "degraded" | "consent" => "warn",
            "failed" => "err",
            _ => "muted",
        }
    }

    /// `[ui] status` requests the ffi polls (every ≥ 5 s).
    pub fn status_polls(&self) -> Vec<StatusPoll> {
        self.apps
            .iter()
            .filter(|a| !a.needs_consent)
            .filter_map(|a| {
                let s = a.ui.status.as_ref().filter(|s| !s.command.is_empty())?;
                let every = if s.every_ms == 0 { STATUS_POLL_DEFAULT_MS } else { s.every_ms.max(STATUS_POLL_MIN_MS) };
                Some(StatusPoll { app: a.name.clone(), role: s.role.clone(), topic: s.command.clone(), every_ms: every })
            })
            .collect()
    }

    /// Palette commands from `[ui] commands`: `<app>: <title>`, by app then title.
    pub fn commands(&self) -> Vec<AppCommand> {
        let mut v: Vec<AppCommand> = self
            .apps
            .iter()
            .filter(|a| !a.needs_consent)
            .flat_map(|a| {
                a.ui.commands.iter().filter(|c| !c.topic.is_empty() && !c.title.is_empty()).map(|c| AppCommand {
                    app: a.name.clone(),
                    label: format!("{}: {}", a.name, c.title),
                    title: c.title.clone(),
                    role: c.role.clone(),
                    topic: c.topic.clone(),
                    ..c.clone() // f63: name, description, args, when
                })
            })
            .collect();
        v.sort_by(|x, y| (&x.app, &x.title).cmp(&(&y.app, &y.title)));
        v
    }

    /// Run a palette command by its label (`<app>: <title>`).
    pub fn run_command(&self, label: &str) -> Option<Effect> {
        self.commands().into_iter().find(|c| c.label == label).map(|c| Effect::AppAction { app: c.app, action: "command".into(), target: Some(c.topic) })
    }

    /// Pane badges (`pane.appbadge:<app>/<host>/<pane>`) for pane `pane` on host `host`, at
    /// app clock `now` (a badge not refreshed for 10 min is gone). By app.
    pub fn pane_badge(&self, host: &str, pane: PaneRef, now: u64) -> Vec<AppBadge> {
        let id = pane.pane_id.to_string();
        self.badges
            .iter()
            .filter(|((_, h, p), b)| h == host && *p == id && now.saturating_sub(b.at_ms) < BADGE_TTL_MS)
            .map(|((a, h, p), b)| AppBadge { id: format!("pane.appbadge:{a}/{h}/{p}"), app: a.clone(), label: b.text.clone(), tone: b.tone.clone() })
            .collect()
    }

    // ------------------------------------------------------------ clicks

    /// A click on an apps element (`insp.apps.action:*`, `sheet.consent*`). Logs toggles the
    /// instance's log view (closing needs no I/O). Unknown ids do nothing.
    pub fn click(&mut self, id: &str) -> Vec<Effect> {
        if let Some(ng) = id.strip_prefix("sheet.consent.grant:") {
            self.toggle_consent_grant(ng);
            return Vec::new();
        }
        if id == "sheet.consent.approve" || id == "sheet.consent.cancel" {
            return self.consent_answer("", id.ends_with("approve"), Vec::new());
        }
        let Some((kind, target)) = id.strip_prefix("insp.apps.action:").and_then(|r| r.split_once(':')) else { return Vec::new() };
        let fx = |app: &str, action: &str, t: Option<&str>| vec![Effect::AppAction { app: app.to_owned(), action: action.to_owned(), target: t.map(str::to_owned) }];
        match kind {
            "restart" | "logs" => {
                let (app, at) = match split_key(target) {
                    Some((a, r)) => (a, Some(r)),
                    None => (target, None),
                };
                if self.app(app).is_none() || (at.is_some() && !self.apps.iter().any(|a| a.instances.iter().any(|i| i.key == target))) {
                    return Vec::new();
                }
                if kind == "logs" {
                    let Some(at) = at else { return Vec::new() };
                    if self.close_logs(target) {
                        return Vec::new();
                    }
                    return fx(app, "logs", Some(at));
                }
                fx(app, "restart", at)
            }
            "settings" => {
                let _ = self.toggle_settings(target);
                Vec::new()
            }
            "rollback" | "rm" => match self.app(target) {
                Some(_) => fx(target, kind, None),
                None => Vec::new(),
            },
            "panel" => {
                let (app, panel) = match target.split_once('/') {
                    Some((a, p)) => (a, Some(p.to_owned())),
                    None => (target, None),
                };
                let Some(a) = self.app(app) else { return Vec::new() };
                let panel = panel.or_else(|| a.panels.first().map(|p| p.name.clone()));
                match panel.filter(|p| a.panels.iter().any(|d| d.name == *p)) {
                    Some(p) => fx(app, "open_panel", Some(&p)),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }
}

/// `Effect::AppAction{action: "config"}`: `target` = `{"on": machine|null, "set": {key: text}, "unset": [key]}`.
fn config_effect(app: &str, scope: &str, set: Value, unset: Value) -> Effect {
    let on = if scope == "*" { Value::Null } else { json!(scope) };
    Effect::AppAction { app: app.to_owned(), action: "config".into(), target: Some(json!({"on": on, "set": set, "unset": unset}).to_string()) }
}

/// A value as the form shows it: strings bare, whole floats without `.0`.
pub fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 1e15) && !n.is_i64() && !n.is_u64() => format!("{}", n.as_f64().unwrap_or_default() as i64),
        v => v.to_string(),
    }
}

/// `int 1–8`, `float ≥ 0`, `one of fast, safe`, `bool`, `string`.
fn type_text(f: &SettingDecl) -> String {
    if !f.choices.is_empty() {
        return format!("one of {}", f.choices.iter().map(value_text).collect::<Vec<_>>().join(", "));
    }
    match (f.min.as_ref().map(value_text), f.max.as_ref().map(value_text)) {
        (Some(lo), Some(hi)) => format!("{} {lo}–{hi}", f.ty),
        (Some(lo), None) => format!("{} ≥ {lo}", f.ty),
        (None, Some(hi)) => format!("{} ≤ {hi}", f.ty),
        _ => f.ty.clone(),
    }
}

/// A log view from an `app.logs` result: `<stream> <text>` per line (`sup` = supervisor).
pub fn logs_view(key: &str, r: &AppLogsResult) -> LogsView {
    let mut lines: Vec<String> = Vec::with_capacity(r.lines.len() + 1);
    if r.truncated {
        lines.push("… earlier lines dropped".into());
    }
    lines.extend(r.lines.iter().map(|l| {
        let stream = match l.stream {
            mmux_proto::fleet::LogStream::Out => "out",
            mmux_proto::fleet::LogStream::Err => "err",
            mmux_proto::fleet::LogStream::Sup => "sup",
        };
        format!("{stream} {}", l.text.trim_end_matches(['\n', '\r']))
    }));
    LogsView { id: format!("insp.apps.logs:{key}"), lines }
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
    /// One per node whose daemon is too old for apps.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub banners: Vec<AppsBanner>,
    /// f43: the selected row id (keys / clicks; drawn highlighted). // f43
    #[serde(skip_serializing_if = "Option::is_none")] // f43
    pub selected: Option<String>, // f43
}

/// f43: the inline confirm of an armed Remove / Roll back (`insp.apps.confirm:<kind>:<app>` runs it,
/// `insp.apps.cancel:<kind>:<app>` / Esc closes it). // f43
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)] // f43
#[serde(default)] // f43
pub struct ConfirmView { // f43
    pub kind: String, // f43
    /// The confirm button's label (`Remove`, `Roll back`). // f43
    pub label: String, // f43
    pub question: String, // f43
    pub confirm_id: String, // f43
    pub cancel_id: String, // f43
} // f43

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsEmpty {
    pub title: String,
    pub detail: String,
}

/// `old_daemon` banner for one node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsBanner {
    pub node: String,
    pub text: String,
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
    pub version: String,
    pub tree8: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    /// f43: the user collapsed its instances. // f43
    pub collapsed: bool, // f43
    /// f43: the armed Remove / Roll back's inline confirm. // f43
    #[serde(skip_serializing_if = "Option::is_none")] // f43
    pub confirm: Option<ConfirmView>, // f43
    /// The open Settings section (`apps settings <app>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsView>,
}

/// `insp.apps.settings:<app>`: the open Settings section of an app (a form from its `[config]`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsView {
    pub id: String,
    pub scope: ScopeView,
    pub fields: Vec<SettingView>,
}

/// `insp.apps.settings.scope:<app>`: which values the form shows and edits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeView {
    pub id: String,
    /// `All machines` or the machine.
    pub label: String,
    /// `*` (all machines) or the machine.
    pub value: String,
    /// `*` first, then each machine the app runs on; a click on the scope cycles through them.
    pub options: Vec<ScopeOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeOption {
    pub value: String,
    pub label: String,
    /// The command choosing it (`apps scope <app> <value>`).
    pub command: String,
    pub selected: bool,
}

/// `insp.apps.setting:<app>/<key>`: one field. A click edits it (bool flips, enum: next value or
/// Swift's popup of `choices`, else a prompt); `insp.apps.setting.reset:<app>/<key>` drops the
/// override at this scope.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingView {
    pub id: String,
    pub key: String,
    /// `int | float | bool | enum | string`: the control to draw.
    pub kind: String,
    /// The value at this scope as text (`""` = none).
    pub value: String,
    /// Where it comes from: `default` | `all machines` | `this machine`.
    pub source: String,
    /// The value is set at this scope (the reset applies).
    pub overridden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_id: Option<String>,
    /// The description (help text).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub help: String,
    /// Type and range (`int 1–8`), and where it differs per machine (`forge: 6`).
    pub detail: String,
    /// Enum values as text; Swift's popup runs `choice_commands[i]`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choice_commands: Vec<String>,
    pub per_machine: bool,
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
    pub role: String,
    pub node: String,
    /// `<role>@<node>`.
    pub at: String,
    /// Time in state (`2h`), empty when unknown.
    pub age: String,
    pub restarts: u32,
    /// Bundle tree sha8.
    pub version: String,
    /// Last health round trip (`4 ms`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `insp.apps.action:<restart|logs|rollback|rm|panel>:<app>[/<role>@<node>]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionView {
    pub id: String,
    pub label: String,
    /// The palette command a click is equivalent to (empty: only [`AppsModel::click`]).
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
    /// The `[ui] status` reply text.
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub tooltip: String,
    /// The app's health (`running|degraded|failed|consent`).
    pub state: String,
    /// GH #3: the `[ui] status` reply said something needs the user (`{text, attention: true}`).
    /// Omitted when false (older readers see the same JSON as before).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub attention: bool,
}

/// A `[ui] commands` palette entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppCommand {
    pub app: String,
    pub title: String,
    /// Role to ask (None = the role that serves `topic`).
    pub role: Option<String>,
    pub topic: String,
    /// `<app>: <title>` (palette label).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// f63: registered as `<app>.<name>` (`[[commands]]`; `[ui] commands` derive it from the topic).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String, // f63
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String, // f63
    /// f63: typed args (palette / `mmux commands` / check before the request).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<crate::registry::ArgSpec>, // f63
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>, // f63
}

/// `pane.appbadge:<app>/<host>/<pane>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppBadge {
    pub id: String,
    pub app: String,
    pub label: String,
    /// `info|ok|warn|error`.
    pub tone: String,
}

/// The consent sheet (`sheet.consent`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentView {
    pub id: String,
    pub app: String,
    pub version: String,
    /// `sheet.consent.grant:<node>:<grant>` (every machine's, flattened).
    pub grants: Vec<ConsentGrantView>,
    pub warnings: Vec<String>,
    pub approve_id: String,
    pub cancel_id: String,
    /// Per node rows.
    pub machines: Vec<ConsentMachineView>,
    /// The plan's diff vs the installed version.
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// f63: the commands the app registers (`<app>.<name> — <title>`), palette / keys / `mmux commands`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<ConsentLine>, // f63
    /// f43: pinned above the list: the powerful grants (`added` false) and the warnings (`added` true).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub summary: Vec<ConsentLine>, // f43
    /// Scheduled job roles in plain words (`sheet.consent.schedule:<role>`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<ConsentScheduleView>,
    /// The app's blob store in plain words (`blobs: up to 256 MB per machine · …`, docs/apps.md §16).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blobs: Option<ConsentLine>,
}

/// One scheduled job on the consent sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentScheduleView {
    /// `sheet.consent.schedule:<role>`.
    pub id: String,
    pub role: String,
    /// `every day at 03:00 local on machines labelled devbox (3 now)`.
    pub text: String,
    /// `runs ./backup.sh · up to 5m late per machine · …`.
    pub detail: String,
}

/// f43: grants that act for you or reach secrets: agents.approve, agents.tools, pane.write, ui.commands*, secrets:*.
pub fn grant_powerful(g: &str) -> bool {
    matches!(g, "agents.approve" | "agents.tools" | "pane.write" | "ui.commands") || g.starts_with("ui.commands:") || g.starts_with("secrets:")
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentGrantView {
    pub id: String,
    pub node: String,
    pub grant: String,
    pub checked: bool,
    /// New since the installed version.
    pub added: bool,
    /// f52: what the grant lets the app do, in plain words (`""`: the sheet's own wording). // f52
    #[serde(skip_serializing_if = "String::is_empty")] // f52
    pub meaning: String, // f52
    /// f52: flagged on the sheet (`agents.approve`). // f52
    #[serde(skip_serializing_if = "std::ops::Not::not")] // f52
    pub powerful: bool, // f52
    /// f52: `agents.tools`: the tools the machine's roles declare (`name — description`). // f52
    #[serde(skip_serializing_if = "Vec::is_empty")] // f52
    pub tools: Vec<ConsentLine>, // f52
}

/// f52: plain-language line for a grant (`""` = none known here). // f52
pub fn grant_meaning(g: &str) -> &'static str { // f52
    match g { // f52
        "agents.read" => "see coding agents and their sessions", // f52
        "agents.spawn" => "start coding agents (Claude Code, Codex) in new terminals", // f52
        "agents.control" => "send prompts to, interrupt and stop the agents it started or attached", // f52
        "agents.approve" => "answer agents' permission prompts for you (allow or deny tool use)", // f52
        "agents.tag" => "label agent sessions with its own tags", // f52
        "agents.tools" => "give the agents it controls its own tools:", // f52
        "ui.commands" => "run mmux commands in this Mac's app (split, focus, open-url …; never install, exec or consent)", // f63
        g if g.starts_with("ui.commands:") => "only this mmux command (the ui.commands allowlist)", // f63
        _ => "", // f52
    } // f52
} // f52

/// f52: `machines.<node>.tools` of a plan (`[{name, description}]`) as sheet lines. // f52
fn consent_tools(m: &Value, node: &str, added: &[String]) -> Vec<ConsentLine> { // f52; f43: + node, added ("<node>: tool <name>")
    let Some(Value::Array(ts)) = m.get("tools") else { return Vec::new() }; // f52
    ts.iter() // f52
        .filter_map(|t| { // f52
            let name = t.get("name").and_then(Value::as_str).or_else(|| t.as_str())?; // f52
            let d = t.get("description").and_then(Value::as_str).unwrap_or_default(); // f52
            Some(ConsentLine { text: if d.is_empty() { name.to_owned() } else { format!("{name} — {d}") }, added: added.iter().any(|a| *a == format!("{node}: tool {name}")) }) // f52; f43: added
        }) // f52
        .collect() // f52
} // f52

/// One machine on the consent sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentMachineView {
    pub node: String,
    pub roles: Vec<String>,
    pub grants: Vec<ConsentGrantView>,
    pub talk: Vec<ConsentLine>,
    pub drivers: Vec<ConsentLine>,
    pub secrets: Vec<ConsentLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentLine {
    pub text: String,
    pub added: bool,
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
            banners: Vec::new(),
            selected: None, // f43
        });
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["type"], "apps", "{j}");
        assert_eq!(serde_json::from_value::<InspectorContentView>(j).unwrap(), v);
        let p = InspectorContentView::AppPanel { app: "beads-fleet".into(), panel: "board".into(), entry: "index.html".into(), revision: String::new() }; // f36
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
        assert_eq!(parse("apps restart").unwrap(), Command::Apps(AppsCmd::Restart(String::new())), "f43: the selected row"); // f43
        assert!(parse("apps bogus").is_err()); // f43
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
