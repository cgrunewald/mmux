//! Live settings (`mmux apps config`, docs/apps.md "Settings"): an app's `[config]` values
//! per machine, edited without a re-install.
//!
//! ```text
//!  effective value of key K for an instance on machine N (later wins):
//!    manifest default ── install --set (both in the bundle's app.toml)
//!      ── AppPlacement.config[K]          (app-wide override, signed placement doc)
//!        ── AppPlacement.config_on[N][K]  (override for machine N)
//! ```
//!
//! Only keys the bundle's `[config]` declares count, and only values that type-check against
//! it ([`check`]): an override the running version no longer accepts (a key removed, a type or
//! `enum` changed) is ignored there and the bundle value applies. The controller drops such
//! overrides when it places a new version ([`retain_valid`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::manifest::{json_eq, range_error, ty_name, type_ok};
use crate::types::{AppManifest, AppPlacement, ConfigField, ConfigType};

/// Longest value text a log line or change summary shows; longer ones are named, not shown.
pub const LOG_VALUE_MAX: usize = 80;

/// `k=v` text → the value for field `name` (the `--set` rules: `int`, `float`, `bool` =
/// `true`/`false`, `string` as is), checked by [`check`].
pub fn parse_text(name: &str, f: &ConfigField, text: &str) -> Result<Value, String> {
    let bad = |want: &str| format!("{name}={text}: `{name}` is {want}");
    let v = match f.ty {
        ConfigType::String => Value::String(text.to_owned()),
        ConfigType::Int => text.trim().parse::<i64>().map(Value::from).map_err(|_| bad("an int"))?,
        ConfigType::Float => text.trim().parse::<f64>().ok().filter(|x| x.is_finite()).and_then(serde_json::Number::from_f64).map(Value::Number).ok_or_else(|| bad("a float"))?,
        ConfigType::Bool => match text.trim() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => return Err(bad("a bool (true or false)")),
        },
    };
    check(name, f, &v)?;
    Ok(v)
}

/// `v` fits field `name`: its type, `min`/`max`, `enum`.
pub fn check(name: &str, f: &ConfigField, v: &Value) -> Result<(), String> {
    if !type_ok(f, v) {
        return Err(format!("`{name}` is {}, not {v}", ty_name(f.ty)));
    }
    if let Some(e) = range_error(f, v) {
        return Err(format!("`{name}`: {e}"));
    }
    if !f.choices.is_empty() && !f.choices.iter().any(|c| json_eq(c, v)) {
        return Err(format!("`{name}`: {v} is not one of {}", f.choices.iter().map(Value::to_string).collect::<Vec<_>>().join(", ")));
    }
    Ok(())
}

/// Where an effective value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The bundle: the manifest default (or install `--set`).
    #[default]
    Bundle,
    /// [`AppPlacement::config`].
    App,
    /// [`AppPlacement::config_on`] for that machine.
    Machine,
}

/// Every key with a value on `node`, and where it comes from ([`effective`] with sources).
pub fn resolve(m: &AppManifest, ap: Option<&AppPlacement>, node: &str) -> BTreeMap<String, (Value, Source)> {
    let mut out = BTreeMap::new();
    for (k, f) in &m.config {
        let ok = |v: &&Value| check(k, f, v).is_ok();
        let on = ap.and_then(|a| a.config_on.get(node)).and_then(|o| o.get(k)).filter(ok).map(|v| (v.clone(), Source::Machine));
        let app = || ap.and_then(|a| a.config.get(k)).filter(ok).map(|v| (v.clone(), Source::App));
        if let Some(x) = on.or_else(app).or_else(|| f.default.clone().map(|d| (d, Source::Bundle))) {
            out.insert(k.clone(), x);
        }
    }
    out
}

/// The `[config]` values an instance on `node` gets (`MMUX_CONFIG_<NAME>`, `app.hello`'s `config`).
pub fn effective(m: &AppManifest, ap: Option<&AppPlacement>, node: &str) -> Map<String, Value> { resolve(m, ap, node).into_iter().map(|(k, (v, _))| (k, v)).collect() }

/// One `mmux apps config` change: values to set and keys to reset, app-wide or on one machine.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Edit {
    /// `None` = every machine ([`AppPlacement::config`]).
    pub on: Option<String>,
    /// `(key, value text)`, parsed by the field's type.
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

/// Apply `e` to `ap` against `m`'s `[config]`. All or nothing: any unknown key or bad value is an
/// error (one line each) and `ap` is unchanged. `Ok(false)` = nothing changed.
pub fn apply(m: &AppManifest, ap: &mut AppPlacement, e: &Edit) -> Result<bool, Vec<String>> {
    let known = || if m.config.is_empty() { "it has no [config]".to_owned() } else { format!("config: {}", m.config.keys().cloned().collect::<Vec<_>>().join(", ")) };
    let mut errs = Vec::new();
    let mut vals = Vec::new();
    for (k, text) in &e.set {
        match m.config.get(k) {
            None => errs.push(format!("{k}: app {} has no config `{k}` ({})", m.name, known())),
            Some(f) => match parse_text(k, f, text) {
                Ok(v) => vals.push((k.clone(), v)),
                Err(x) => errs.push(x),
            },
        }
    }
    let scope = match &e.on {
        Some(n) => ap.config_on.get(n),
        None => Some(&ap.config),
    };
    for k in &e.unset {
        if !m.config.contains_key(k) && !scope.is_some_and(|s| s.contains_key(k)) {
            errs.push(format!("{k}: app {} has no config `{k}` ({})", m.name, known()));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let before = ap.clone();
    let scope = match &e.on {
        Some(n) => ap.config_on.entry(n.clone()).or_default(),
        None => &mut ap.config,
    };
    for k in &e.unset {
        scope.remove(k);
    }
    for (k, v) in vals {
        scope.insert(k, v);
    }
    ap.config_on.retain(|_, o| !o.is_empty());
    Ok(*ap != before)
}

/// Drop overrides `m` does not accept (a key it does not declare, a value that no longer
/// type-checks): placing a new version. Returns `key` / `key on N` per dropped one.
pub fn retain_valid(m: &AppManifest, ap: &mut AppPlacement) -> Vec<String> {
    let mut dropped = Vec::new();
    let keep = |k: &String, v: &Value| m.config.get(k).is_some_and(|f| check(k, f, v).is_ok());
    ap.config.retain(|k, v| keep(k, v) || {
        dropped.push(k.clone());
        false
    });
    for (n, o) in ap.config_on.iter_mut() {
        o.retain(|k, v| keep(k, v) || {
            dropped.push(format!("{k} on {n}"));
            false
        });
    }
    ap.config_on.retain(|_, o| !o.is_empty());
    dropped
}

/// A value as a log or table shows it: strings bare, the rest as JSON; longer than
/// [`LOG_VALUE_MAX`] chars → `None` (name the key only).
pub fn show(v: &Value) -> Option<String> {
    let s = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    (s.chars().count() <= LOG_VALUE_MAX && !s.contains('\n')).then_some(s)
}

/// Keys whose value differs between `old` and `new`, as `key old → new` (`key` alone when a
/// value is too long to show; `(none)` = no value).
pub fn changes(old: &Map<String, Value>, new: &Map<String, Value>) -> Vec<String> {
    let keys: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter(|k| old.get(*k) != new.get(*k))
        .map(|k| {
            let side = |v: Option<&Value>| v.map_or(Some("(none)".to_owned()), show);
            match (side(old.get(k)), side(new.get(k))) {
                (Some(a), Some(b)) => format!("{k} {a} → {b}"),
                _ => k.clone(),
            }
        })
        .collect()
}
