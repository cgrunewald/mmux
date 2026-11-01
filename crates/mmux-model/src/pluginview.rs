//! X4 core: normalize a plugin's declared view (SDK view JSON, §10) into a flat view
//! model the app renders natively, plus an action table so clicks / form submits
//! become intents.
//!
//! Lenient by design: missing optional fields get defaults, unknown fields are
//! dropped, and a malformed body becomes [`PluginBody::Invalid`] instead of failing.
//! Every actionable thing gets an element id `plugin.act:<n>`; `n` indexes
//! [`PluginViewModel::actions`]. The same JSON always normalizes to the same ids.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Max tree depth / rows rendered (mirrors the SDK's validate limits).
pub const MAX_DEPTH: usize = 16;
pub const MAX_ROWS: usize = 10_000;

/// One action the view can run: `plugin.command{plugin, command, args}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginActionRef {
    /// `plugin.act:<n>`
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub args: Value,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRow {
    /// `plugin.item:<item id>`
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    /// Tree depth (0 for lists).
    pub depth: usize,
    pub expanded: bool,
    pub has_children: bool,
    /// Index into `actions`, run on click / Enter.
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginColumn {
    pub id: String,
    pub title: String,
    /// `left` | `center` | `right`
    pub align: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginTableRow {
    pub id: String,
    /// Exactly `columns.len()` cells (padded / truncated).
    pub cells: Vec<String>,
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginField {
    /// `plugin.field:<field id>`
    pub id: String,
    pub key: String,
    pub label: String,
    /// `text` | `number` | `checkbox` | `select`
    pub input: String,
    /// Initial value (string / number / bool / option value).
    pub value: Value,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub multiline: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// `[{value, label}]` for select.
    #[serde(default)]
    pub options: Vec<Value>,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginBody {
    /// Tree rows are pre-order flattened with `depth`; collapsed subtrees are omitted
    /// (`has_children` + `expanded: false` = draw a disclosure triangle).
    Tree { rows: Vec<PluginRow> },
    List { rows: Vec<PluginRow> },
    Table { columns: Vec<PluginColumn>, rows: Vec<PluginTableRow> },
    Markdown { text: String },
    /// `submit` = action id; send `Intent::PluginAction{action: n, values}`.
    Form { fields: Vec<PluginField>, submit: Option<String> },
    Invalid { message: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginViewModel {
    pub plugin: String,
    pub view: String,
    #[serde(default)]
    pub title: Option<String>,
    /// Toolbar buttons (action ids).
    pub toolbar: Vec<String>,
    pub body: PluginBody,
    pub actions: Vec<PluginActionRef>,
}

struct B {
    actions: Vec<PluginActionRef>,
}

impl B {
    fn action(&mut self, a: Option<&Value>) -> Option<String> {
        let a = a?;
        let command = a.get("command")?.as_str()?.to_string();
        let n = self.actions.len();
        let id = format!("plugin.act:{n}");
        let title = a.get("title").and_then(|t| t.as_str()).map(str::to_string).unwrap_or_else(|| command.clone());
        self.actions.push(PluginActionRef { id: id.clone(), command, args: a.get("args").cloned().unwrap_or(Value::Null), title });
        Some(id)
    }
}

fn st(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(str::to_string)
}

fn row(b: &mut B, it: &Value, depth: usize) -> PluginRow {
    let id = st(it, "id").unwrap_or_default();
    let children = it.get("children").and_then(|c| c.as_array()).map(|c| !c.is_empty()).unwrap_or(false);
    PluginRow {
        id: format!("plugin.item:{id}"),
        label: st(it, "label").unwrap_or_else(|| id.clone()),
        description: st(it, "description"),
        icon: st(it, "icon"),
        badge: st(it, "badge"),
        depth,
        expanded: it.get("expanded").and_then(|e| e.as_bool()).unwrap_or(false),
        has_children: children,
        action: b.action(it.get("action")),
    }
}

fn tree(b: &mut B, items: &[Value], depth: usize, out: &mut Vec<PluginRow>) {
    if depth >= MAX_DEPTH {
        return;
    }
    for it in items {
        if out.len() >= MAX_ROWS {
            return;
        }
        let r = row(b, it, depth);
        let expanded = r.expanded;
        out.push(r);
        if expanded {
            if let Some(c) = it.get("children").and_then(|c| c.as_array()) {
                tree(b, c, depth + 1, out);
            }
        }
    }
}

fn field(f: &Value) -> PluginField {
    let key = st(f, "id").unwrap_or_default();
    let input = st(f, "type").unwrap_or_else(|| "text".into());
    let value = match input.as_str() {
        "checkbox" => json!(f.get("value").and_then(|v| v.as_bool()).unwrap_or(false)),
        "number" => f.get("value").cloned().filter(|v| v.is_number()).unwrap_or(Value::Null),
        "select" => f.get("value").cloned().unwrap_or(Value::Null),
        _ => json!(f.get("value").and_then(|v| v.as_str()).unwrap_or("")),
    };
    let options = f
        .get("options")
        .and_then(|o| o.as_array())
        .map(|o| {
            o.iter()
                .map(|x| match x {
                    Value::String(s) => json!({"value": s, "label": s}),
                    x => json!({"value": st(x, "value").unwrap_or_default(), "label": st(x, "label").or(st(x, "value")).unwrap_or_default()}),
                })
                .collect()
        })
        .unwrap_or_default();
    PluginField {
        id: format!("plugin.field:{key}"),
        label: st(f, "label").unwrap_or_else(|| key.clone()),
        key,
        input: if ["text", "number", "checkbox", "select"].contains(&input.as_str()) { input } else { "text".into() },
        value,
        placeholder: st(f, "placeholder"),
        multiline: f.get("multiline").and_then(|m| m.as_bool()).unwrap_or(false),
        min: f.get("min").and_then(|m| m.as_f64()),
        max: f.get("max").and_then(|m| m.as_f64()),
        options,
        required: f.get("required").and_then(|m| m.as_bool()).unwrap_or(false),
    }
}

/// Normalize `view` (from `plugin.view` / `view.render`) of `plugin`'s `view_id`.
/// `kind_hint` is the declared kind when the JSON has none.
pub fn normalize(plugin: &str, view_id: &str, view: &Value, kind_hint: Option<&str>) -> PluginViewModel {
    let mut b = B { actions: vec![] };
    let toolbar: Vec<String> =
        view.get("actions").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| b.action(Some(x))).collect()).unwrap_or_default();
    let kind = st(view, "kind").or(kind_hint.map(str::to_string)).unwrap_or_default();
    let arr = |k: &str| view.get(k).and_then(|x| x.as_array()).cloned();
    let body = match kind.as_str() {
        "tree" => match arr("items") {
            Some(items) => {
                let mut rows = vec![];
                tree(&mut b, &items, 0, &mut rows);
                PluginBody::Tree { rows }
            }
            None => PluginBody::Invalid { message: "tree view needs `items`".into() },
        },
        "list" => match arr("items") {
            Some(items) => PluginBody::List { rows: items.iter().take(MAX_ROWS).map(|it| row(&mut b, it, 0)).collect() },
            None => PluginBody::Invalid { message: "list view needs `items`".into() },
        },
        "table" => {
            let columns: Vec<PluginColumn> = arr("columns")
                .unwrap_or_default()
                .iter()
                .map(|c| PluginColumn {
                    id: st(c, "id").unwrap_or_default(),
                    title: st(c, "title").or(st(c, "id")).unwrap_or_default(),
                    align: st(c, "align").filter(|a| ["left", "center", "right"].contains(&a.as_str())).unwrap_or_else(|| "left".into()),
                })
                .collect();
            if columns.is_empty() {
                PluginBody::Invalid { message: "table view needs `columns`".into() }
            } else {
                let n = columns.len();
                let rows = arr("rows")
                    .unwrap_or_default()
                    .iter()
                    .take(MAX_ROWS)
                    .map(|r| {
                        let mut cells: Vec<String> = r
                            .get("cells")
                            .and_then(|c| c.as_array())
                            .map(|c| c.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect())
                            .unwrap_or_default();
                        cells.resize(n, String::new());
                        PluginTableRow { id: format!("plugin.row:{}", st(r, "id").unwrap_or_default()), cells, action: b.action(r.get("action")) }
                    })
                    .collect();
                PluginBody::Table { columns, rows }
            }
        }
        "markdown" => PluginBody::Markdown { text: st(view, "text").unwrap_or_default() },
        "form" => {
            let fields = arr("fields").unwrap_or_default().iter().map(field).collect();
            PluginBody::Form { fields, submit: b.action(view.get("submit")) }
        }
        "" => PluginBody::Invalid { message: "view has no `kind`".into() },
        k => PluginBody::Invalid { message: format!("unknown view kind `{k}` (tree|list|table|markdown|form)") },
    };
    PluginViewModel { plugin: plugin.into(), view: view_id.into(), title: st(view, "title"), toolbar, body, actions: b.actions }
}

/// Command args for running action `n` (form submits merge `values` as `args.values`).
pub fn action_args(a: &PluginActionRef, values: Option<&Value>) -> Value {
    match values {
        None => a.args.clone(),
        Some(v) => {
            let mut args = match &a.args {
                Value::Object(o) => Value::Object(o.clone()),
                Value::Null => json!({}),
                other => json!({ "arg": other }),
            };
            args["values"] = v.clone();
            args
        }
    }
}

/// Inspector resource kind for a plugin view: `plugin:<plugin>.<view>` → (plugin, view id).
/// The view id is the declared id (`pr-status.panel`); the plugin name is its prefix.
pub fn split_kind(kind: &str) -> Option<(String, String)> {
    let v = kind.strip_prefix("plugin:")?;
    let (p, _) = v.split_once('.')?;
    Some((p.to_string(), v.to_string()))
}

impl PluginField {
    /// A number field with a small integer range (≤ 6 values), or a `pri…` key with no range (1…3), renders as a
    /// segmented control. Single source of this rule: the element tree (ctl `plugin.field:<k>=<n>`) and Swift agree.
    pub fn segments(&self) -> Option<Vec<i64>> {
        if self.input != "number" {
            return None;
        }
        if self.min.is_none() && self.max.is_none() && !self.key.to_lowercase().starts_with("pri") {
            return None;
        }
        let lo = self.min.unwrap_or(1.0) as i64;
        let hi = self.max.unwrap_or(3.0) as i64;
        (hi >= lo && hi - lo <= 5).then(|| (lo..=hi).collect())
    }
}

#[cfg(test)]
mod segments_tests {
    use super::PluginField;
    fn fld(v: serde_json::Value) -> PluginField {
        let mut base = serde_json::json!({"id":"plugin.field:pri","key":"pri","label":"Priority","input":"number","value":null,"required":false});
        base.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }
    #[test]
    fn segments_rule_matches_swift() {
        assert_eq!(fld(serde_json::json!({})).segments(), Some(vec![1, 2, 3]), "pri… with no range → 1…3");
        assert_eq!(fld(serde_json::json!({"key":"count"})).segments(), None, "no range, not pri → free number");
        assert_eq!(fld(serde_json::json!({"key":"n","min":0.0,"max":5.0})).segments(), Some(vec![0, 1, 2, 3, 4, 5]));
        assert_eq!(fld(serde_json::json!({"key":"n","min":0.0,"max":9.0})).segments(), None, "range too wide");
        assert_eq!(fld(serde_json::json!({"input":"text"})).segments(), None);
    }
}
