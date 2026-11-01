//! Declared-UI view schema (design §10 "Declared UI").
//!
//! A plugin answers `view.render` with a [`View`]. The host validates it with
//! [`View::validate`] before handing it to the app, and the app renderer decodes the
//! same types. The JSON shape is documented in `README.md` ("View schema").
//!
//! ```json
//! {"kind": "tree", "title": "PR", "actions": [], "items": [{"id": "a", "label": "A", "children": []}]}
//! ```

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::protocol::ViewKind;

/// Limits enforced by [`View::validate`].
pub const MAX_TREE_DEPTH: usize = 16;
pub const MAX_NODES: usize = 10_000;
pub const MAX_TEXT: usize = 256 * 1024;
pub const MAX_COLUMNS: usize = 32;

/// A rendered view: shared header fields plus a kind-tagged body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// Overrides the declared view title when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Toolbar actions shown above the body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    #[serde(flatten)]
    pub body: ViewBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewBody {
    Tree { items: Vec<TreeItem> },
    List { items: Vec<ListItem> },
    Table { columns: Vec<Column>, rows: Vec<Row> },
    Markdown { text: String },
    Form { fields: Vec<Field>, submit: Action },
}

/// A button/click target: runs one of the plugin's declared commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// Declared command id (`contributes.commands[].id`).
    pub command: String,
    /// Passed as `command.args`. For a form submit, the host/app merges the field
    /// values in as `args.values` (`{field_id: value}`).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub args: Value,
    /// Button label; defaults to the command's declared title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TreeItem {
    /// Unique across the whole tree.
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Symbolic icon name (SF Symbol-ish: `check`, `x`, `dot`, `branch`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default)]
    pub expanded: bool,
    /// Run on click / Enter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TreeItem>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ListItem {
    /// Unique within the list.
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Column {
    /// Unique within the table.
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub align: Align,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Row {
    /// Unique within the table.
    pub id: String,
    /// One string per column, in column order (`cells.len() == columns.len()`).
    pub cells: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    /// Unique within the form; key in the submitted `values`.
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub input: FieldInput,
    #[serde(default)]
    pub required: bool,
}

/// Input widget, tagged by `type`. `value` is the initial value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldInput {
    Text {
        #[serde(default)]
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        /// Multi-line editor.
        #[serde(default)]
        multiline: bool,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    Checkbox {
        #[serde(default)]
        value: bool,
    },
    Select {
        options: Vec<SelectOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

/// Why a view was rejected. `path` is a JSON-pointer-ish location.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid view at {path}: {reason}")]
pub struct ViewError {
    pub path: String,
    pub reason: String,
}

fn err(path: impl Into<String>, reason: impl Into<String>) -> ViewError {
    ViewError { path: path.into(), reason: reason.into() }
}

/// What a view is checked against: the declared kind and the plugin's commands.
#[derive(Debug, Clone, Copy)]
pub struct ValidateCtx<'a> {
    pub kind: ViewKind,
    pub commands: &'a [String],
}

impl ViewBody {
    pub fn kind(&self) -> ViewKind {
        match self {
            ViewBody::Tree { .. } => ViewKind::Tree,
            ViewBody::List { .. } => ViewKind::List,
            ViewBody::Table { .. } => ViewKind::Table,
            ViewBody::Markdown { .. } => ViewKind::Markdown,
            ViewBody::Form { .. } => ViewKind::Form,
        }
    }
}

struct Checker<'a> {
    commands: &'a [String],
    nodes: usize,
}

impl Checker<'_> {
    fn node(&mut self, path: &str) -> Result<(), ViewError> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(err(path, format!("more than {MAX_NODES} nodes")));
        }
        Ok(())
    }

    fn action(&self, path: &str, a: &Action) -> Result<(), ViewError> {
        if !self.commands.iter().any(|c| c == &a.command) {
            return Err(err(format!("{path}/command"), format!("`{}` is not a declared command", a.command)));
        }
        Ok(())
    }

    fn id(&self, path: &str, id: &str, seen: &mut HashSet<String>) -> Result<(), ViewError> {
        if id.is_empty() {
            return Err(err(format!("{path}/id"), "empty id"));
        }
        if !seen.insert(id.to_owned()) {
            return Err(err(format!("{path}/id"), format!("duplicate id `{id}`")));
        }
        Ok(())
    }

    fn tree(&mut self, path: &str, items: &[TreeItem], depth: usize, seen: &mut HashSet<String>) -> Result<(), ViewError> {
        if depth > MAX_TREE_DEPTH {
            return Err(err(path, format!("tree deeper than {MAX_TREE_DEPTH}")));
        }
        for (i, it) in items.iter().enumerate() {
            let p = format!("{path}/{i}");
            self.node(&p)?;
            self.id(&p, &it.id, seen)?;
            if let Some(a) = &it.action {
                self.action(&format!("{p}/action"), a)?;
            }
            self.tree(&format!("{p}/children"), &it.children, depth + 1, seen)?;
        }
        Ok(())
    }
}

impl View {
    pub fn kind(&self) -> ViewKind { self.body.kind() }

    /// Check structural rules: kind matches the declaration, ids non-empty and
    /// unique, table rows match columns, form selects valid, every action targets
    /// a declared command, size limits.
    pub fn validate(&self, cx: ValidateCtx<'_>) -> Result<(), ViewError> {
        if self.kind() != cx.kind {
            return Err(err("/kind", format!("view declared as {:?} but rendered {:?}", cx.kind, self.kind())));
        }
        let mut c = Checker { commands: cx.commands, nodes: 0 };
        for (i, a) in self.actions.iter().enumerate() {
            c.action(&format!("/actions/{i}"), a)?;
        }
        match &self.body {
            ViewBody::Tree { items } => c.tree("/items", items, 1, &mut HashSet::new())?,
            ViewBody::List { items } => {
                let mut seen = HashSet::new();
                for (i, it) in items.iter().enumerate() {
                    let p = format!("/items/{i}");
                    c.node(&p)?;
                    c.id(&p, &it.id, &mut seen)?;
                    if let Some(a) = &it.action {
                        c.action(&format!("{p}/action"), a)?;
                    }
                }
            }
            ViewBody::Table { columns, rows } => {
                if columns.is_empty() {
                    return Err(err("/columns", "table needs at least one column"));
                }
                if columns.len() > MAX_COLUMNS {
                    return Err(err("/columns", format!("more than {MAX_COLUMNS} columns")));
                }
                let mut seen = HashSet::new();
                for (i, col) in columns.iter().enumerate() {
                    c.id(&format!("/columns/{i}"), &col.id, &mut seen)?;
                }
                let mut seen = HashSet::new();
                for (i, r) in rows.iter().enumerate() {
                    let p = format!("/rows/{i}");
                    c.node(&p)?;
                    c.id(&p, &r.id, &mut seen)?;
                    if r.cells.len() != columns.len() {
                        return Err(err(
                            format!("{p}/cells"),
                            format!("{} cells for {} columns", r.cells.len(), columns.len()),
                        ));
                    }
                    if let Some(a) = &r.action {
                        c.action(&format!("{p}/action"), a)?;
                    }
                }
            }
            ViewBody::Markdown { text } => {
                if text.len() > MAX_TEXT {
                    return Err(err("/text", format!("markdown longer than {MAX_TEXT} bytes")));
                }
            }
            ViewBody::Form { fields, submit } => {
                c.action("/submit", submit)?;
                let mut seen = HashSet::new();
                for (i, f) in fields.iter().enumerate() {
                    let p = format!("/fields/{i}");
                    c.node(&p)?;
                    c.id(&p, &f.id, &mut seen)?;
                    match &f.input {
                        FieldInput::Select { options, value } => {
                            if options.is_empty() {
                                return Err(err(format!("{p}/options"), "select needs options"));
                            }
                            if let Some(v) = value {
                                if !options.iter().any(|o| &o.value == v) {
                                    return Err(err(format!("{p}/value"), format!("`{v}` is not an option")));
                                }
                            }
                        }
                        FieldInput::Number { value, min, max } => {
                            if let (Some(lo), Some(hi)) = (min, max) {
                                if lo > hi {
                                    return Err(err(format!("{p}/min"), "min > max"));
                                }
                            }
                            if let Some(v) = value {
                                if min.is_some_and(|lo| *v < lo) || max.is_some_and(|hi| *v > hi) {
                                    return Err(err(format!("{p}/value"), "value out of range"));
                                }
                            }
                        }
                        FieldInput::Text { value, .. } if value.len() > MAX_TEXT => {
                            return Err(err(format!("{p}/value"), "text value too long"));
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Decode a raw JSON value and validate it in one step.
    pub fn parse_and_validate(v: Value, cx: ValidateCtx<'_>) -> Result<View, ViewError> {
        let view: View = serde_json::from_value(v).map_err(|e| err("/", e.to_string()))?;
        view.validate(cx)?;
        Ok(view)
    }
}

// ------------------------------------------------------------ builders

impl View {
    pub fn markdown(text: impl Into<String>) -> View {
        View { title: None, actions: vec![], body: ViewBody::Markdown { text: text.into() } }
    }
    pub fn tree(items: Vec<TreeItem>) -> View { View { title: None, actions: vec![], body: ViewBody::Tree { items } } }
    pub fn list(items: Vec<ListItem>) -> View { View { title: None, actions: vec![], body: ViewBody::List { items } } }
    pub fn table(columns: Vec<Column>, rows: Vec<Row>) -> View {
        View { title: None, actions: vec![], body: ViewBody::Table { columns, rows } }
    }
    pub fn form(fields: Vec<Field>, submit: Action) -> View {
        View { title: None, actions: vec![], body: ViewBody::Form { fields, submit } }
    }
    pub fn with_title(mut self, t: impl Into<String>) -> View {
        self.title = Some(t.into());
        self
    }
    pub fn with_action(mut self, a: Action) -> View {
        self.actions.push(a);
        self
    }
}

impl Action {
    pub fn new(command: impl Into<String>) -> Action { Action { command: command.into(), args: Value::Null, title: None } }
    pub fn args(mut self, args: Value) -> Action {
        self.args = args;
        self
    }
    pub fn title(mut self, t: impl Into<String>) -> Action {
        self.title = Some(t.into());
        self
    }
}

impl TreeItem {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> TreeItem {
        TreeItem { id: id.into(), label: label.into(), ..Default::default() }
    }
    pub fn children(mut self, c: Vec<TreeItem>) -> TreeItem {
        self.children = c;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cmds() -> Vec<String> { vec!["p.open".into(), "p.save".into()] }
    fn cx(kind: ViewKind, c: &[String]) -> ValidateCtx<'_> { ValidateCtx { kind, commands: c } }

    #[test]
    fn good_views_of_every_kind() {
        let c = cmds();
        let cases = [
            (ViewKind::Markdown, json!({"kind": "markdown", "text": "# hi"})),
            (
                ViewKind::Tree,
                json!({"kind": "tree", "title": "T", "actions": [{"command": "p.open"}],
                    "items": [{"id": "a", "label": "A", "expanded": true, "children": [
                        {"id": "b", "label": "B", "icon": "check", "action": {"command": "p.open", "args": {"x": 1}}}]}]}),
            ),
            (ViewKind::List, json!({"kind": "list", "items": [{"id": "1", "label": "one"}, {"id": "2", "label": "two"}]})),
            (
                ViewKind::Table,
                json!({"kind": "table", "columns": [{"id": "n", "title": "Name"}, {"id": "s", "title": "Size", "align": "right"}],
                    "rows": [{"id": "r1", "cells": ["a", "1"]}]}),
            ),
            (
                ViewKind::Form,
                json!({"kind": "form", "submit": {"command": "p.save", "title": "Save"}, "fields": [
                    {"id": "msg", "label": "Message", "type": "text", "multiline": true},
                    {"id": "n", "label": "N", "type": "number", "value": 2, "min": 0, "max": 5},
                    {"id": "ok", "label": "OK", "type": "checkbox", "value": true},
                    {"id": "pick", "label": "Pick", "type": "select", "value": "b",
                        "options": [{"value": "a", "label": "A"}, {"value": "b", "label": "B"}]}]}),
            ),
        ];
        for (k, v) in cases {
            let view = View::parse_and_validate(v.clone(), cx(k, &c)).unwrap_or_else(|e| panic!("{v}: {e}"));
            // Round-trips through JSON unchanged in meaning.
            let back: View = serde_json::from_value(serde_json::to_value(&view).unwrap()).unwrap();
            assert_eq!(back, view);
        }
    }

    #[track_caller]
    fn bad(kind: ViewKind, v: Value, needle: &str) {
        let c = cmds();
        let e = View::parse_and_validate(v.clone(), cx(kind, &c)).expect_err(&v.to_string());
        assert!(e.to_string().contains(needle), "{e} should mention {needle}");
    }

    #[test]
    fn rejects_invalid_views() {
        bad(ViewKind::Tree, json!({"kind": "markdown", "text": "x"}), "declared as Tree");
        bad(ViewKind::Tree, json!({"kind": "graph"}), "unknown variant");
        bad(ViewKind::Tree, json!({"items": []}), "kind");
        bad(ViewKind::Tree, json!({"kind": "tree", "items": [{"id": "a", "label": "A"}, {"id": "a", "label": "B"}]}), "duplicate");
        bad(
            ViewKind::Tree,
            json!({"kind": "tree", "items": [{"id": "a", "label": "A", "children": [{"id": "a", "label": "dup"}]}]}),
            "duplicate",
        );
        bad(ViewKind::Tree, json!({"kind": "tree", "items": [{"id": "", "label": "A"}]}), "empty id");
        bad(ViewKind::Tree, json!({"kind": "tree", "items": [{"label": "A"}]}), "missing field `id`");
        bad(
            ViewKind::Tree,
            json!({"kind": "tree", "items": [{"id": "a", "label": "A", "action": {"command": "other.cmd"}}]}),
            "not a declared command",
        );
        bad(ViewKind::Markdown, json!({"kind": "markdown", "text": "x", "actions": [{"command": "nope"}]}), "not a declared");
        bad(
            ViewKind::Table,
            json!({"kind": "table", "columns": [{"id": "a", "title": "A"}], "rows": [{"id": "r", "cells": ["1", "2"]}]}),
            "2 cells for 1 columns",
        );
        bad(ViewKind::Table, json!({"kind": "table", "columns": [], "rows": []}), "at least one column");
        bad(
            ViewKind::Form,
            json!({"kind": "form", "submit": {"command": "p.save"}, "fields": [
                {"id": "s", "label": "S", "type": "select", "value": "z", "options": [{"value": "a", "label": "A"}]}]}),
            "not an option",
        );
        bad(
            ViewKind::Form,
            json!({"kind": "form", "submit": {"command": "p.save"}, "fields": [{"id": "s", "label": "S", "type": "color"}]}),
            "unknown variant",
        );
        bad(ViewKind::Form, json!({"kind": "form", "submit": {"command": "x"}, "fields": []}), "not a declared");
        bad(ViewKind::Markdown, json!({"kind": "markdown", "text": "x".repeat(MAX_TEXT + 1)}), "longer than");
    }

    #[test]
    fn depth_and_node_limits() {
        let c = cmds();
        let mut item = TreeItem::new("leaf", "leaf");
        for i in 0..MAX_TREE_DEPTH {
            item = TreeItem::new(format!("n{i}"), "n").children(vec![item]);
        }
        let e = View::tree(vec![item]).validate(cx(ViewKind::Tree, &c)).unwrap_err();
        assert!(e.reason.contains("deeper"), "{e}");

        let items = (0..=MAX_NODES).map(|i| ListItem { id: i.to_string(), label: "x".into(), ..Default::default() }).collect();
        let e = View::list(items).validate(cx(ViewKind::List, &c)).unwrap_err();
        assert!(e.reason.contains("nodes"), "{e}");
    }

    #[test]
    fn builders_produce_valid_views() {
        let c = cmds();
        View::markdown("hi").with_title("T").with_action(Action::new("p.open").title("Open")).validate(cx(ViewKind::Markdown, &c)).unwrap();
        let v = serde_json::to_value(View::markdown("hi")).unwrap();
        assert_eq!(v, json!({"kind": "markdown", "text": "hi"}));
    }
}
