//! Live app settings (`mmux apps config`, docs/apps.md "Settings"): `[config]` overrides for
//! every machine or one, kept in the signed placement next to the `apps stop` holds.
//!
//! ```text
//!  set_app_config(app, Edit{on, set, unset}) ─► check keys + values against the installed [config]
//!      (all or nothing: Invalid = exit 2, nothing signed) ─► AppPlacement.config / config_on
//!      ─► sign + push the placement ─► each mmuxd computes its instances' values
//!         (mmux_fleet::config::effective) and restarts only those whose values changed
//!  app_config(app) ─► schema, bundle values, overrides, effective value per machine (table / --json / Apps tab)
//! ```

use std::collections::{BTreeMap, BTreeSet};

use mmux_fleet::config::{self as cfg, Edit, Source};
use mmux_fleet::{AppManifest, AppPlacement, ConfigType};
use mmux_proto::{fleet::reason, handshake::caps};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{Controller, Result};
use crate::install::invalid;

/// One `[config]` key in [`ConfigView`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FieldView {
    pub key: String,
    #[serde(rename = "type")]
    pub ty: ConfigType,
    /// The bundle's value: manifest default, or install `--set`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(rename = "enum", skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Value>,
    /// The manifest's hint: usually set per machine (any key can be).
    pub per_machine: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// App-wide override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<Value>,
    /// Machine → override there.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub on: BTreeMap<String, Value>,
    /// Machine the app runs on → the value its instances get.
    pub effective: BTreeMap<String, Value>,
    /// Machine → where its value comes from.
    pub source: BTreeMap<String, Source>,
}

/// `mmux apps config <app>` (`--json`): the schema and every value.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigView {
    pub app: String,
    /// Machines the app runs on now (any role), by name.
    pub machines: Vec<String>,
    /// In `[config]` order (by key).
    pub fields: Vec<FieldView>,
}

/// What [`Controller::set_app_config`] did.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigChange {
    pub app: String,
    /// `None` = app-wide.
    pub on: Option<String>,
    /// `false` = the values were already so: nothing signed, nothing restarts.
    pub changed: bool,
    /// The placement version signed (0 = unchanged).
    pub version: u64,
    /// Machine → its keys that change (`key old → new`): its services restart, its jobs use them next run.
    pub applies: BTreeMap<String, Vec<String>>,
    pub warnings: Vec<String>,
    pub view: ConfigView,
}

/// Machines `ap` places any role on.
fn machines(ap: &AppPlacement) -> Vec<String> { ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect() }

/// The view of `m`'s `[config]` under `ap`.
pub fn view(app: &str, m: &AppManifest, ap: &AppPlacement) -> ConfigView {
    let nodes = machines(ap);
    let per: BTreeMap<&String, BTreeMap<String, (Value, Source)>> = nodes.iter().map(|n| (n, cfg::resolve(m, Some(ap), n))).collect();
    let fields = m
        .config
        .iter()
        .map(|(k, f)| FieldView {
            key: k.clone(),
            ty: f.ty,
            default: f.default.clone(),
            min: f.min,
            max: f.max,
            choices: f.choices.clone(),
            per_machine: f.per_machine,
            description: f.description.clone(),
            app: ap.config.get(k).cloned(),
            on: ap.config_on.iter().filter_map(|(n, o)| Some((n.clone(), o.get(k)?.clone()))).collect(),
            effective: per.iter().filter_map(|(n, r)| Some(((*n).clone(), r.get(k)?.0.clone()))).collect(),
            source: per.iter().filter_map(|(n, r)| Some(((*n).clone(), r.get(k)?.1))).collect(),
        })
        .collect();
    ConfigView { app: app.to_owned(), machines: nodes, fields }
}

impl Controller {
    /// `mmux apps config <app>`: the installed `[config]` and its values per machine.
    pub fn app_config(&self, app: &str) -> Result<ConfigView> {
        let placement = self.placement().map(|p| p.1).unwrap_or_default();
        let (Some(ap), Some(m)) = (placement.apps.get(app), self.apps().get(app).cloned()) else { return Err(invalid(format!("{app} is not installed ({})", reason::NO_INSTANCE))) };
        Ok(view(app, &m, ap))
    }

    /// `mmux apps config <app> k=v… | --unset k [--on N]`: change live settings in the signed
    /// placement (no re-install, no consent: config is no permission; authorized like `apps
    /// stop`). Keys and values are checked against the installed `[config]` first; any mistake
    /// is `Invalid` (exit 2) and nothing changes. `on` must be enrolled; a machine the app does
    /// not run on now is allowed (a warning): the value applies when it does. Each mmuxd restarts
    /// only the instances whose values change; a daemon without the `app-config` cap keeps the
    /// bundle values (a warning names it).
    pub async fn set_app_config(&self, app: &str, edit: &Edit) -> Result<ConfigChange> {
        let _op = self.install.op.lock().await;
        let mut current = self.placement().map(|p| p.1).unwrap_or_default();
        let manifest = self.apps().get(app).cloned();
        let (Some(ap), Some(m)) = (current.apps.get_mut(app), manifest) else { return Err(invalid(format!("{app} is not installed ({})", reason::NO_INSTANCE))) };
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let mut warnings = Vec::new();
        let placed = machines(ap);
        if let Some(n) = &edit.on {
            if !roster.machines.contains_key(n) {
                return Err(invalid(format!("{n} is not enrolled (machines: {})", roster.machines.keys().cloned().collect::<Vec<_>>().join(", "))));
            }
            if !placed.contains(n) {
                warnings.push(format!("{app} does not run on {n} now: the value applies when it does"));
            }
        }
        let before: BTreeMap<String, serde_json::Map<String, Value>> = placed.iter().map(|n| (n.clone(), cfg::effective(&m, Some(ap), n))).collect();
        let changed = cfg::apply(&m, ap, edit).map_err(|e| crate::api::CtlError::Invalid(e.into_iter().map(mmux_fleet::Diag::whole).collect()))?;
        let ap = ap.clone();
        let mut out = ConfigChange { app: app.to_owned(), on: edit.on.clone(), changed, ..Default::default() };
        if changed {
            tracing::info!(%app, on = edit.on.as_deref().unwrap_or("*"), set = ?edit.set.iter().map(|(k, v)| format!("{k}={}", cfg::show(&serde_json::Value::String(v.clone())).unwrap_or_else(|| "…".into()))).collect::<Vec<_>>(), unset = ?edit.unset, "fleetctl: apps config");
            let (push, _) = self.sign_placement(&current, Vec::new()).await?;
            out.version = self.placement().map_or(0, |p| p.0);
            for (n, np) in &push.nodes {
                if let Some(e) = np.error.as_ref().filter(|_| placed.contains(n)) {
                    warnings.push(format!("{n}: not delivered yet ({e}); it gets the new values when reachable"));
                }
            }
        }
        let facts = self.facts();
        for n in &placed {
            let ch = cfg::changes(&before[n], &cfg::effective(&m, Some(&ap), n));
            if ch.is_empty() {
                continue;
            }
            if facts.get(n).is_some_and(|f| !f.caps.iter().any(|c| c == caps::APP_CONFIG)) {
                warnings.push(format!("{n}: its mmuxd is too old for live settings and keeps the bundle values (update mmuxd there)"));
            }
            out.applies.insert(n.clone(), ch);
        }
        out.warnings = warnings;
        out.view = view(app, &m, &ap);
        Ok(out)
    }
}
