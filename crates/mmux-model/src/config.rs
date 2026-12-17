//! Config schema, parsing with file:line:col diagnostics, defaults and last-good
//! reload (§13 "Keybindings & config", "Other config").
//!
//! Pure: callers pass file text in; file watching lives in mmux-core.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use toml_edit::{ImDocument, Item, TableLike};

use crate::keys::{KeyLayout, Notation};
use crate::theme::{Color, ThemeSettings};

pub const DEFAULTS_FILE: &str = "<defaults>";

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Loc {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub loc: Loc,
    pub message: String,
    /// Other locations involved (e.g. the first binding of a conflict).
    pub related: Vec<(Loc, String)>,
}

impl Diagnostic {
    pub fn error(loc: Loc, m: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Error, loc, message: m.into(), related: vec![] }
    }
    pub fn warning(loc: Loc, m: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Warning, loc, message: m.into(), related: vec![] }
    }
    pub fn with_related(mut self, loc: Loc, m: impl Into<String>) -> Self {
        self.related.push((loc, m.into()));
        self
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{}: {s}: {}", self.loc, self.message)?;
        for (l, m) in &self.related {
            write!(f, "\n{l}: note: {m}")?;
        }
        Ok(())
    }
}

/// Byte offset → line/col mapper.
#[derive(Debug, Clone)]
pub struct SourceMap {
    pub file: String,
    line_starts: Vec<usize>,
    text: String,
}

impl SourceMap {
    pub fn new(file: &str, text: &str) -> Self {
        let mut ls = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                ls.push(i + 1);
            }
        }
        SourceMap { file: file.into(), line_starts: ls, text: text.into() }
    }
    pub fn loc(&self, off: usize) -> Loc {
        let off = off.min(self.text.len());
        let line = match self.line_starts.binary_search(&off) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let col = self.text[self.line_starts[line]..off].chars().count() + 1;
        Loc { file: self.file.clone(), line: line + 1, col }
    }
    fn span_loc(&self, span: Option<std::ops::Range<usize>>) -> Loc {
        self.loc(span.map(|s| s.start).unwrap_or(0))
    }
}

/// A string with where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spanned {
    pub value: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingKind {
    #[default]
    Mmux,
    Shell,
    /// f64: `[[keys.command]] type = "js"`: `command` is a JS snippet (CONTRACTS §19.5).
    Js, // f64
}

/// A binding before compilation: one key spec → command strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawBinding {
    pub mode: String,
    pub key: Spanned,
    pub commands: Vec<Spanned>,
    pub kind: BindingKind,
    pub when: Option<Spanned>,
    pub description: Option<String>,
    /// `action:<name>` (herdr form), `mode` (aerospace form), `command` ([[keys.command]]),
    /// `when` ([[keys.when]] binding table), `global`.
    pub origin: String,
    /// `none` – unbind.
    pub unbind: bool,
    /// Value is a herdr action (range key becomes its argument).
    pub action: Option<String>,
    /// Where the action name is written.
    #[serde(default)]
    pub action_loc: Option<Loc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassthroughSpec {
    AllButCmd,
    All,
    Keys(Vec<Spanned>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhenBlock {
    pub when: Spanned,
    pub mode: Option<String>,
    pub passthrough: Option<PassthroughSpec>,
    pub bindings: Vec<RawBinding>,
    pub label: Option<String>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModeConfig {
    pub name: String,
    pub bindings: Vec<RawBinding>,
    pub fallthrough: Option<bool>,
    pub repeat: Option<bool>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct KeysConfig {
    pub prefix: Option<Spanned>,
    pub prefix_timeout_ms: Option<u64>,
    pub which_key_delay_ms: Option<u64>,
    pub key_notation: Option<Notation>,
    pub layout: Option<KeyLayout>,
    /// herdr form: action name → bindings (in file order).
    pub actions: Vec<(Spanned, Vec<RawBinding>)>,
    pub commands: Vec<RawBinding>,
    pub whens: Vec<WhenBlock>,
    pub global: Vec<RawBinding>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HostConfig {
    pub color: Option<Color>,
    pub ssh: Option<String>,
    pub default_session: Option<String>,
    pub env: BTreeMap<String, String>,
    pub shell: Option<String>,
    /// R-AUTOCONNECT: `auto_connect = false` → not connected at launch, not retried
    /// on its own (the sidebar row says "click to connect"). None = `[ui] auto_connect`.
    #[serde(default)]
    pub auto_connect: Option<bool>,
    /// Whole table, for the connection layer (connectors etc).
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RepoConfig {
    pub worktree_root: Option<String>,
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastDelivery {
    #[default]
    App,
    System,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarPosition {
    #[default]
    Left,
    Right,
}

/// Extra file searches on the focused machine. The standard catalog is always available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickerScope {
    #[default]
    Home,
    Cwd,
    Catalog,
}

impl PickerScope {
    pub fn extra_roots(self, cwd: &str) -> Vec<String> {
        let mut roots = Vec::new();
        if self == Self::Home {
            roots.push("~".to_owned());
        }
        if self != Self::Catalog && (cwd.starts_with('/') || cwd.starts_with("~/") || cwd == "~") {
            let cwd = if cwd == "~/" { "~" } else { cwd };
            if !roots.iter().any(|root| root == cwd) {
                roots.push(cwd.to_owned());
            }
        }
        roots
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default)]
    pub picker_scope: PickerScope,
    pub sidebar_position: SidebarPosition,
    pub toast: ToastDelivery,
    pub gaps: f64,
    /// Moving the pointer onto a pane focuses it (keyboard input goes there). Default on.
    pub focus_follows_mouse: bool,
    pub inspector_visible: bool,
    pub sidebar_visible: bool,
    /// R-AUTOCONNECT: connect configured hosts at launch and retry failed ones on
    /// their own (wake, network change, slow timer). `[hosts.X] auto_connect` overrides.
    #[serde(default = "yes")]
    pub auto_connect: bool,
    /// First automatic retry after a host failed, seconds (doubles per attempt).
    #[serde(default = "auto_retry_default")]
    pub auto_connect_retry: u64,
    /// Cap on the automatic retry interval, seconds.
    #[serde(default = "auto_max_default")]
    pub auto_connect_max: u64,
}

fn yes() -> bool { true }
fn auto_retry_default() -> u64 { 60 }
fn auto_max_default() -> u64 { 15 * 60 }

/// `"90"`, `"30s"`, `"1m"`, `"15m"`, `"1h"`, `"1m30s"` → seconds.
pub(crate) fn parse_secs(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    let (mut total, mut num) = (0u64, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().ok()?;
        num.clear();
        let factor = match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(factor)?)?;
    }
    num.is_empty().then_some(total)
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            picker_scope: PickerScope::default(),
            sidebar_position: SidebarPosition::Left,
            toast: ToastDelivery::App,
            gaps: 0.0,
            focus_follows_mouse: true,
            inspector_visible: true,
            sidebar_visible: true,
            auto_connect: true,
            auto_connect_retry: auto_retry_default(),
            auto_connect_max: auto_max_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CtlConfig {
    pub enabled: bool,
    pub require_approval: Vec<String>,
    /// Z10: allow `mmux ctl --os` (real system-wide CGEvents; needs Accessibility). Off by default.
    #[serde(default)]
    pub os_input: bool,
}

impl Default for CtlConfig {
    fn default() -> Self {
        CtlConfig { enabled: true, require_approval: vec![], os_input: false }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    /// Default host for new sessions and the first pane on this workspace.
    pub host: Option<String>,
    pub name: Option<String>,
    pub color: Option<Color>,
}

/// `[ctl] require_approval` groups (§14, F7). `act` = every group except `read`.
pub const APPROVAL_GROUPS: [&str; 10] = ["pointer", "keys", "type", "send-keys", "run", "shot", "notify", "apps", "read", "act"];

pub const HOOK_NAMES: [&str; 3] = ["after-startup", "on-focus-changed", "on-worktree-created"];

/// Parsed config file (not yet merged with defaults).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Config {
    pub keys: KeysConfig,
    pub modes: Vec<ModeConfig>,
    pub theme: ThemeSettings,
    pub theme_loc: Option<Loc>,
    pub status_colors: BTreeMap<String, Color>,
    pub font: serde_json::Value,
    pub ghostty_config: Option<String>,
    pub hosts: BTreeMap<String, HostConfig>,
    /// `[hosts.*]` names in file order (the sidebar lists hosts in this order).
    #[serde(default)]
    pub host_order: Vec<String>,
    pub repos: BTreeMap<String, RepoConfig>,
    pub ui: UiConfig,
    pub ui_set: Vec<String>,
    pub hooks: BTreeMap<String, Vec<Spanned>>,
    /// `[[hook]]`: lifecycle hooks (docs/hooks.md; `crate::hooks`).
    #[serde(default)]
    pub hook: Vec<crate::hooks::HookSpec>,
    pub ctl: CtlConfig,
    pub ctl_set: bool,
    pub restore: serde_json::Value,
    pub connectors: serde_json::Value,
    pub workspaces: BTreeMap<String, WorkspaceConfig>,
    /// `[agents]` (harness/agents/CONTRACTS.md §4): detection table + alert policy.
    #[serde(default)]
    pub agents: crate::agents_config::AgentsConfig,
    /// `[paste]` (harness/agents/CONTRACTS.md §11): images/files pasted onto any machine.
    #[serde(default)]
    pub paste: crate::paste::PasteConfig,
    /// f64: `[js]` (CONTRACTS §19.5).
    #[serde(default)]
    pub js: JsConfig, // f64
}

/// f64: `[js] budget_ms` — CPU time one snippet run may use (waiting on machines / the palette is free).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] // f64
pub struct JsConfig { // f64
    pub budget_ms: u64, // f64
    /// `[js] memory_mb`: heap growth one snippet run may cause (default 256).
    #[serde(default = "default_js_memory_mb")]
    pub memory_mb: u64,
} // f64

fn default_js_memory_mb() -> u64 {
    256
}

impl Default for JsConfig { // f64
    fn default() -> Self { // f64
        JsConfig { budget_ms: 2000, memory_mb: default_js_memory_mb() } // f64
    } // f64
} // f64

// ---------------------------------------------------------------- parsing

struct Cx<'a> {
    sm: &'a SourceMap,
    diags: Vec<Diagnostic>,
}

impl Cx<'_> {
    fn err(&mut self, span: Option<std::ops::Range<usize>>, m: impl Into<String>) {
        let l = self.sm.span_loc(span);
        self.diags.push(Diagnostic::error(l, m));
    }
    fn warn(&mut self, span: Option<std::ops::Range<usize>>, m: impl Into<String>) {
        let l = self.sm.span_loc(span);
        self.diags.push(Diagnostic::warning(l, m));
    }
    fn loc(&self, span: Option<std::ops::Range<usize>>) -> Loc {
        self.sm.span_loc(span)
    }
    /// Location of the string content (after the opening quote).
    fn str_loc(&self, span: Option<std::ops::Range<usize>>) -> Loc {
        self.sm.loc(span.map(|s| s.start + 1).unwrap_or(0))
    }
}

fn entries(t: &dyn TableLike) -> Vec<(String, Option<std::ops::Range<usize>>, &Item)> {
    t.iter()
        .map(|(k, it)| {
            let ks = t.get_key_value(k).and_then(|(key, _)| key.span());
            (k.to_string(), ks, it)
        })
        .collect()
}

fn item_span(it: &Item, key_span: &Option<std::ops::Range<usize>>) -> Option<std::ops::Range<usize>> {
    it.span().or_else(|| key_span.clone())
}

/// TOML item → JSON for pass-through tables.
pub fn item_to_json(it: &Item) -> serde_json::Value {
    use serde_json::Value as J;
    match it {
        Item::None => J::Null,
        Item::Value(v) => value_to_json(v),
        Item::Table(t) => J::Object(t.iter().map(|(k, v)| (k.to_string(), item_to_json(v))).collect()),
        Item::ArrayOfTables(a) => J::Array(a.iter().map(|t| J::Object(t.iter().map(|(k, v)| (k.to_string(), item_to_json(v))).collect())).collect()),
    }
}

fn value_to_json(v: &toml_edit::Value) -> serde_json::Value {
    use serde_json::Value as J;
    use toml_edit::Value as V;
    match v {
        V::String(s) => J::String(s.value().clone()),
        V::Integer(i) => J::from(*i.value()),
        V::Float(f) => serde_json::Number::from_f64(*f.value()).map(J::Number).unwrap_or(J::Null),
        V::Boolean(b) => J::Bool(*b.value()),
        V::Datetime(d) => J::String(d.value().to_string()),
        V::Array(a) => J::Array(a.iter().map(value_to_json).collect()),
        V::InlineTable(t) => J::Object(t.iter().map(|(k, v)| (k.to_string(), value_to_json(v))).collect()),
    }
}

fn get_str(cx: &mut Cx, it: &Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<Spanned> {
    match it.as_str() {
        Some(s) => Some(Spanned { value: s.to_string(), loc: cx.str_loc(item_span(it, ks)) }),
        None => {
            cx.err(item_span(it, ks), format!("{what} must be a string"));
            None
        }
    }
}

/// `key = "x"` or `key = ["x", "y"]` → list.
fn str_or_list(cx: &mut Cx, it: &Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<Vec<Spanned>> {
    if let Some(s) = it.as_str() {
        return Some(vec![Spanned { value: s.into(), loc: cx.str_loc(item_span(it, ks)) }]);
    }
    if let Some(a) = it.as_array() {
        let mut v = Vec::new();
        for x in a.iter() {
            match x.as_str() {
                Some(s) => v.push(Spanned { value: s.into(), loc: cx.str_loc(x.span()) }),
                None => {
                    cx.err(x.span(), format!("{what}: every element must be a string"));
                    return None;
                }
            }
        }
        return Some(v);
    }
    cx.err(item_span(it, ks), format!("{what} must be a string or an array of strings"));
    None
}

fn get_bool(cx: &mut Cx, it: &Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<bool> {
    let b = it.as_bool();
    if b.is_none() {
        cx.err(item_span(it, ks), format!("{what} must be true or false"));
    }
    b
}

fn get_u64(cx: &mut Cx, it: &Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<u64> {
    match it.as_integer() {
        Some(i) if i >= 0 => Some(i as u64),
        _ => {
            cx.err(item_span(it, ks), format!("{what} must be a non-negative integer"));
            None
        }
    }
}

fn get_color(cx: &mut Cx, it: &Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<Color> {
    let s = get_str(cx, it, ks, what)?;
    match s.value.parse::<Color>() {
        Ok(c) => Some(c),
        Err(e) => {
            cx.diags.push(Diagnostic::error(s.loc, format!("{what}: {e}")));
            None
        }
    }
}

fn as_table<'a>(cx: &mut Cx, it: &'a Item, ks: &Option<std::ops::Range<usize>>, what: &str) -> Option<&'a dyn TableLike> {
    match it.as_table_like() {
        Some(t) => Some(t),
        None => {
            cx.err(item_span(it, ks), format!("{what} must be a table"));
            None
        }
    }
}

/// Parse a config file. Returns the config and diagnostics (TOML syntax errors make
/// the config `None`).
pub fn parse_config(file: &str, text: &str) -> (Option<Config>, Vec<Diagnostic>) {
    let sm = SourceMap::new(file, text);
    let doc = match ImDocument::parse(text.to_string()) {
        Ok(d) => d,
        Err(e) => {
            let l = sm.span_loc(e.span());
            let msg = e.message().trim().to_string();
            return (None, vec![Diagnostic::error(l, format!("TOML syntax: {msg}"))]);
        }
    };
    let mut cx = Cx { sm: &sm, diags: vec![] };
    let mut c = Config::default();
    let root: &dyn TableLike = doc.as_table();
    for (k, ks, it) in entries(root) {
        match k.as_str() {
            "keys" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[keys]") {
                    parse_keys(&mut cx, t, &mut c.keys);
                }
            }
            "mode" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[mode]") {
                    for (name, ns, mit) in entries(t) {
                        if let Some(mt) = as_table(&mut cx, mit, &ns, &format!("[mode.{name}]")) {
                            let ml = cx.loc(item_span(mit, &ns));
                            let m = parse_mode(&mut cx, &name, mt, ml);
                            c.modes.push(m);
                        }
                    }
                }
            }
            "theme" => {
                c.theme_loc = Some(cx.loc(item_span(it, &ks)));
                if let Some(t) = as_table(&mut cx, it, &ks, "[theme]") {
                    parse_theme(&mut cx, t, &mut c);
                }
            }
            "font" => c.font = item_to_json(it),
            "ghostty_config" => c.ghostty_config = get_str(&mut cx, it, &ks, "ghostty_config").map(|s| s.value),
            "hosts" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[hosts]") {
                    for (name, ns, hit) in entries(t) {
                        if let Some(ht) = as_table(&mut cx, hit, &ns, &format!("[hosts.{name}]")) {
                            let h = parse_host(&mut cx, &name, ht, hit);
                            if !c.host_order.contains(&name) {
                                c.host_order.push(name.clone());
                            }
                            c.hosts.insert(name, h);
                        }
                    }
                }
            }
            "repos" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[repos]") {
                    for (path, ps, rit) in entries(t) {
                        if let Some(rt) = as_table(&mut cx, rit, &ps, "[repos.\"<path>\"]") {
                            let mut r = RepoConfig { raw: item_to_json(rit), ..Default::default() };
                            for (rk, rks, v) in entries(rt) {
                                if rk.as_str() == "worktree_root" { r.worktree_root = get_str(&mut cx, v, &rks, "worktree_root").map(|s| s.value) }
                            }
                            c.repos.insert(path, r);
                        }
                    }
                }
            }
            "ui" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[ui]") {
                    parse_ui(&mut cx, t, &mut c);
                }
            }
            "hooks" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[hooks]") {
                    for (hk, hks, hit) in entries(t) {
                        if !HOOK_NAMES.contains(&hk.as_str()) {
                            cx.warn(hks.clone(), format!("unknown hook `{hk}` (known: {})", HOOK_NAMES.join(", ")));
                        }
                        if let Some(v) = str_or_list(&mut cx, hit, &hks, &format!("hooks.{hk}")) {
                            c.hooks.insert(hk, v);
                        }
                    }
                }
            }
            "hook" => {
                let (h, d) = crate::hooks::parse(it, &sm);
                c.hook = h;
                cx.diags.extend(d);
            }
            "ctl" => {
                c.ctl_set = true;
                if let Some(t) = as_table(&mut cx, it, &ks, "[ctl]") {
                    for (ck, cks, v) in entries(t) {
                        match ck.as_str() {
                            "enabled" => {
                                if let Some(b) = get_bool(&mut cx, v, &cks, "ctl.enabled") {
                                    c.ctl.enabled = b
                                }
                            }
                            "os_input" => {
                                if let Some(b) = get_bool(&mut cx, v, &cks, "ctl.os_input") {
                                    c.ctl.os_input = b
                                }
                            }
                            "require_approval" => {
                                if let Some(l) = str_or_list(&mut cx, v, &cks, "ctl.require_approval") {
                                    for s in &l {
                                        if !APPROVAL_GROUPS.contains(&s.value.as_str()) {
                                            cx.diags.push(Diagnostic::error(
                                                s.loc.clone(),
                                                format!("unknown approval class `{}` ({})", s.value, APPROVAL_GROUPS.join("|")),
                                            ));
                                        }
                                    }
                                    c.ctl.require_approval = l.into_iter().map(|s| s.value).collect();
                                }
                            }
                            _ => cx.warn(cks, format!("unknown key `ctl.{ck}`")),
                        }
                    }
                }
            }
            "restore" => c.restore = item_to_json(it),
            "connectors" => c.connectors = item_to_json(it),
            "workspaces" => {
                if let Some(t) = as_table(&mut cx, it, &ks, "[workspaces]") {
                    for (wn, wns, wit) in entries(t) {
                        if !valid_ws_index(&wn) {
                            cx.err(wns.clone(), format!("workspace `{wn}`: use 1..9 or a..z"));
                        }
                        if let Some(wt) = as_table(&mut cx, wit, &wns, &format!("[workspaces.{wn}]")) {
                            let mut w = WorkspaceConfig::default();
                            for (k2, s2, v) in entries(wt) {
                                match k2.as_str() {
                                    "host" => w.host = get_str(&mut cx, v, &s2, "workspace host").map(|s| s.value),
                                    "color" => w.color = get_color(&mut cx, v, &s2, "workspace color"),
                                    "name" => w.name = get_str(&mut cx, v, &s2, "workspace name").map(|s| s.value),
                                    _ => cx.warn(s2, format!("unknown key `workspaces.{wn}.{k2}`")),
                                }
                            }
                            c.workspaces.insert(wn, w);
                        }
                    }
                }
            }
            "agents" => {
                let (a, d) = crate::agents_config::parse(it, &sm);
                c.agents = a;
                cx.diags.extend(d);
            }
            "paste" => {
                let (p, d) = crate::paste::parse(it, &sm);
                c.paste = p;
                cx.diags.extend(d);
            }
            "js" => { // f64
                if let Some(t) = as_table(&mut cx, it, &ks, "[js]") { // f64
                    for (k2, s2, v) in entries(t) { // f64
                        match k2.as_str() { // f64
                            "budget_ms" => match get_u64(&mut cx, v, &s2, "js.budget_ms") { // f64
                                Some(ms) if (10..=600_000).contains(&ms) => c.js.budget_ms = ms, // f64
                                Some(_) => cx.err(item_span(v, &s2), "js.budget_ms must be 10..=600000"), // f64
                                None => {} // f64
                            }, // f64
                            "memory_mb" => match get_u64(&mut cx, v, &s2, "js.memory_mb") {
                                Some(mb) if (16..=16_384).contains(&mb) => c.js.memory_mb = mb,
                                Some(_) => cx.err(item_span(v, &s2), "js.memory_mb must be 16..=16384"),
                                None => {}
                            },
                            _ => cx.warn(s2, format!("unknown key `js.{k2}`")), // f64
                        } // f64
                    } // f64
                } // f64
            } // f64
            _ => cx.warn(ks, format!("unknown section `{k}`")),
        }
    }
    // GH #4: loads (the CLI runs these steps), but every host using it fails in the app
    for s in interactive_in(root, &sm) {
        cx.diags.push(Diagnostic::warning(s.loc.clone(), s.message()));
    }
    (Some(c), cx.diags)
}

// ---------------------------------------------------------------- interactive connector steps

/// A `[connectors.X] before` step with `interactive = true` (GH #4). The CLI runs it on the
/// terminal; the app has none, so every host using the connector fails to connect there.
/// The app-side replacement is a pre-connect `[[hook]]` with the same `run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveStep {
    /// The connector's name (`[connectors.<connector>]`).
    pub connector: String,
    /// The step's `run`.
    pub run: String,
    /// Where `interactive` is written.
    pub loc: Loc,
    /// `[hosts.*]` with `connect = "<connector>"`, in file order.
    pub hosts: Vec<String>,
    /// The suggested hook's name (`<connector>-before`, numbered when it has several).
    pub hook_name: String,
}

fn toml_str(s: &str) -> String {
    toml_edit::Value::from(s).to_string().trim().to_string()
}

impl InteractiveStep {
    /// The `when` matching this connector's hosts (`None` when no host uses it).
    pub fn when(&self) -> Option<String> {
        let q = |h: &str| if h.contains('\'') { format!("\"{h}\"") } else { format!("'{h}'") };
        match self.hosts.as_slice() {
            [] => None,
            [h] => Some(format!("host == {}", q(h))),
            hs => Some(format!("host in [{}]", hs.iter().map(|h| q(h)).collect::<Vec<_>>().join(", "))),
        }
    }

    /// The `[[hook]]` to write instead (TOML, ends without a newline).
    pub fn hook_snippet(&self) -> String {
        let when = match self.when() {
            Some(w) => format!("when = {}", toml_str(&w)),
            None => format!(
                "when = \"host == 'HOST'\"   # no [hosts.*] has connect = {} yet",
                toml_str(&self.connector)
            ),
        };
        format!(
            "[[hook]]\nname = {}\non = \"host-connect\"\nblocks = \"connect\"\n{when}\ntitle = {}\nrun = {}",
            toml_str(&self.hook_name),
            toml_str(&format!("{}: {}", self.connector, self.run)),
            toml_str(&self.run),
        )
    }

    /// The config diagnostic's message: what's wrong and the hook to write instead.
    pub fn message(&self) -> String {
        let hosts = if self.hosts.is_empty() { "no host uses it yet".to_string() } else { format!("hosts: {}", self.hosts.join(", ")) };
        format!(
            "[connectors.{}] before step `{}` has interactive = true: the app has no terminal, so every host \
             using this connector fails to connect in the app ({hosts}); only the mmux CLI runs it. \
             For the app, remove the step from `before` and add this hook (runs before each connect, output in a sheet):\n{}",
            self.connector,
            self.run,
            self.hook_snippet()
        )
    }

    /// One line for a host listing (`mmux hosts`, the app's host row).
    pub fn host_note(&self) -> String {
        let when = self.when().map(|w| format!(", when = {}", toml_str(&w))).unwrap_or_default();
        format!(
            "[connectors.{}] interactive = true requires a terminal. Use a host-connect hook instead: \
             [[hook]] on = \"host-connect\", blocks = \"connect\"{when}, run = {}",
            self.connector,
            toml_str(&self.run)
        )
    }
}

/// Every `before` step with `interactive = true` in the config `text` (empty when it doesn't parse).
pub fn interactive_steps(file: &str, text: &str) -> Vec<InteractiveStep> {
    let sm = SourceMap::new(file, text);
    match ImDocument::parse(text.to_string()) {
        Ok(doc) => interactive_in(doc.as_table(), &sm),
        Err(_) => vec![],
    }
}

fn interactive_in(root: &dyn TableLike, sm: &SourceMap) -> Vec<InteractiveStep> {
    let Some(conns) = root.get("connectors").and_then(Item::as_table_like) else { return vec![] };
    let mut host_conn: Vec<(String, String)> = vec![];
    if let Some(hosts) = root.get("hosts").and_then(Item::as_table_like) {
        for (name, _, it) in entries(hosts) {
            let connect = it.as_table_like().and_then(|t| t.get("connect")).and_then(Item::as_str).unwrap_or("ssh");
            host_conn.push((name, connect.to_string()));
        }
    }
    let mut out = vec![];
    for (cname, _, cit) in entries(conns) {
        let Some(ct) = cit.as_table_like() else { continue };
        if ct.get("kind").and_then(Item::as_str).is_some_and(|k| k != "command") {
            continue; // only command connectors have `before`
        }
        let mut steps: Vec<&dyn TableLike> = vec![];
        match ct.get("before") {
            Some(Item::ArrayOfTables(a)) => steps.extend(a.iter().map(|t| t as &dyn TableLike)),
            Some(b) => {
                if let Some(a) = b.as_array() {
                    steps.extend(a.iter().filter_map(|v| v.as_inline_table()).map(|t| t as &dyn TableLike));
                }
            }
            None => {}
        }
        let hits: Vec<(String, Loc)> = steps
            .into_iter()
            .filter_map(|t| {
                let (k, v) = t.get_key_value("interactive")?;
                if v.as_bool() != Some(true) {
                    return None;
                }
                let run = t.get("run").and_then(Item::as_str)?;
                Some((run.to_string(), sm.span_loc(k.span().or_else(|| v.span()))))
            })
            .collect();
        let hosts: Vec<String> = host_conn.iter().filter(|(_, c)| *c == cname).map(|(h, _)| h.clone()).collect();
        let slug: String = cname
            .chars()
            .map(|c| c.to_ascii_lowercase())
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
            .collect();
        let n = hits.len();
        for (i, (run, loc)) in hits.into_iter().enumerate() {
            let hook_name = if n == 1 { format!("{slug}-before") } else { format!("{slug}-before-{}", i + 1) };
            out.push(InteractiveStep { connector: cname.clone(), run, loc, hosts: hosts.clone(), hook_name });
        }
    }
    out
}

pub fn valid_ws_index(s: &str) -> bool {
    let mut it = s.chars();
    matches!((it.next(), it.next()), (Some(c), None) if ('1'..='9').contains(&c) || c.is_ascii_lowercase())
}

fn parse_keys(cx: &mut Cx, t: &dyn TableLike, k: &mut KeysConfig) {
    for (name, ks, it) in entries(t) {
        match name.as_str() {
            "prefix" => k.prefix = get_str(cx, it, &ks, "prefix"),
            "prefix_timeout_ms" => k.prefix_timeout_ms = get_u64(cx, it, &ks, "prefix_timeout_ms"),
            "which_key_delay_ms" => k.which_key_delay_ms = get_u64(cx, it, &ks, "which_key_delay_ms"),
            "key_notation" => {
                if let Some(s) = get_str(cx, it, &ks, "key_notation") {
                    k.key_notation = match s.value.as_str() {
                        "both" => Some(Notation::Both),
                        "herdr" => Some(Notation::Herdr),
                        "aerospace" => Some(Notation::Aerospace),
                        o => {
                            cx.diags.push(Diagnostic::error(s.loc, format!("key_notation `{o}`: use both|herdr|aerospace")));
                            None
                        }
                    }
                }
            }
            "layout" => {
                if let Some(s) = get_str(cx, it, &ks, "layout") {
                    k.layout = match s.value.as_str() {
                        "qwerty" | "keycode" => Some(KeyLayout::Keycode),
                        "char" => Some(KeyLayout::Char),
                        o => {
                            cx.diags.push(Diagnostic::error(s.loc, format!("layout `{o}`: use qwerty|keycode|char")));
                            None
                        }
                    }
                }
            }
            "command" => {
                let Some(aot) = it.as_array_of_tables() else {
                    cx.err(item_span(it, &ks), "keys.command must be an array of tables ([[keys.command]])");
                    continue;
                };
                for tb in aot.iter() {
                    let tl: &dyn TableLike = tb;
                    if let Some(b) = parse_custom_command(cx, tl, tb.span().or(ks.clone()), "command") {
                        k.commands.push(b);
                    }
                }
            }
            "when" => {
                let Some(aot) = it.as_array_of_tables() else {
                    cx.err(item_span(it, &ks), "keys.when must be an array of tables ([[keys.when]])");
                    continue;
                };
                for tb in aot.iter() {
                    if let Some(w) = parse_when_block(cx, tb, tb.span().or(ks.clone())) {
                        k.whens.push(w);
                    }
                }
            }
            "global" => {
                if let Some(gt) = as_table(cx, it, &ks, "[keys.global]") {
                    for (gk, gks, git) in entries(gt) {
                        if let Some(cmds) = str_or_list(cx, git, &gks, &format!("keys.global.{gk}")) {
                            k.global.push(RawBinding {
                                mode: "main".into(),
                                key: Spanned { value: gk.clone(), loc: cx.loc(gks.clone()) },
                                unbind: cmds.len() == 1 && cmds[0].value == "none",
                                commands: cmds,
                                kind: BindingKind::Mmux,
                                when: None,
                                description: None,
                                origin: "global".into(),
                                action: None,
                        action_loc: None,
                            });
                        }
                    }
                }
            }
            "nested_mux" => {
                // reserved toggle, handled via [[keys.when]] overrides
                let _ = get_bool(cx, it, &ks, "nested_mux");
            }
            action => {
                // herdr form: action = key | [keys]
                let Some(keys) = str_or_list(cx, it, &ks, &format!("keys.{action}")) else { continue };
                let name = Spanned { value: action.to_string(), loc: cx.loc(ks.clone()) };
                let mut v = Vec::new();
                for key in keys {
                    let unbind = key.value == "none";
                    v.push(RawBinding {
                        mode: "main".into(),
                        key,
                        commands: vec![],
                        kind: BindingKind::Mmux,
                        when: None,
                        description: None,
                        origin: format!("action:{action}"),
                        unbind,
                        action: Some(action.to_string()),
                        action_loc: Some(name.loc.clone()),
                    });
                }
                k.actions.push((name, v));
            }
        }
    }
}

fn parse_custom_command(cx: &mut Cx, t: &dyn TableLike, span: Option<std::ops::Range<usize>>, origin: &str) -> Option<RawBinding> {
    let mut key = None;
    let mut kind = BindingKind::Mmux;
    let mut cmds = None;
    let mut when = None;
    let mut desc = None;
    let mut mode = "main".to_string();
    for (k, ks, it) in entries(t) {
        match k.as_str() {
            "key" => key = get_str(cx, it, &ks, "key"),
            "type" => {
                if let Some(s) = get_str(cx, it, &ks, "type") {
                    kind = match s.value.as_str() {
                        "shell" => BindingKind::Shell,
                        "mmux" => BindingKind::Mmux,
                        "js" => BindingKind::Js, // f64
                        o => {
                            cx.diags.push(Diagnostic::error(s.loc, format!("type `{o}`: use shell|mmux|js")));
                            BindingKind::Mmux
                        }
                    }
                }
            }
            "command" => cmds = str_or_list(cx, it, &ks, "command"),
            "when" => when = get_str(cx, it, &ks, "when"),
            "description" => desc = get_str(cx, it, &ks, "description").map(|s| s.value),
            "mode" => {
                if let Some(s) = get_str(cx, it, &ks, "mode") {
                    mode = s.value
                }
            }
            _ => cx.warn(ks, format!("unknown key `{k}` in [[keys.command]]")),
        }
    }
    let Some(key) = key else {
        cx.err(span, "[[keys.command]] needs `key`");
        return None;
    };
    let Some(cmds) = cmds else {
        cx.diags.push(Diagnostic::error(key.loc.clone(), "[[keys.command]] needs `command`"));
        return None;
    };
    Some(RawBinding { mode, key, commands: cmds, kind, when, description: desc, origin: origin.into(), unbind: false, action: None, action_loc: None })
}

fn parse_when_block(cx: &mut Cx, t: &toml_edit::Table, span: Option<std::ops::Range<usize>>) -> Option<WhenBlock> {
    let tl: &dyn TableLike = t;
    let mut when = None;
    let mut pass = None;
    let mut binds = Vec::new();
    let mut label = None;
    let mut mode = None;
    let mut binding_item = None;
    for (k, ks, it) in entries(tl) {
        match k.as_str() {
            "when" => when = get_str(cx, it, &ks, "when"),
            "label" => label = get_str(cx, it, &ks, "label").map(|s| s.value),
            "mode" => mode = get_str(cx, it, &ks, "mode").map(|s| s.value),
            "passthrough" => {
                if let Some(s) = it.as_str() {
                    pass = match s {
                        "all-but-cmd" => Some(PassthroughSpec::AllButCmd),
                        "all" => Some(PassthroughSpec::All),
                        _ => Some(PassthroughSpec::Keys(vec![Spanned { value: s.into(), loc: cx.str_loc(item_span(it, &ks)) }])),
                    };
                } else if let Some(v) = str_or_list(cx, it, &ks, "passthrough") {
                    pass = Some(PassthroughSpec::Keys(v));
                }
            }
            "binding" => binding_item = Some((it, ks)),
            _ => cx.warn(ks, format!("unknown key `{k}` in [[keys.when]]")),
        }
    }
    let Some(when) = when else {
        cx.err(span, "[[keys.when]] needs `when`");
        return None;
    };
    if let Some((it, ks)) = binding_item {
        if let Some(bt) = as_table(cx, it, &ks, "binding") {
            for (bk, bks, bit) in entries(bt) {
                if let Some(cmds) = str_or_list(cx, bit, &bks, &format!("binding.{bk}")) {
                    binds.push(RawBinding {
                        mode: mode.clone().unwrap_or_else(|| "main".into()),
                        key: Spanned { value: bk.clone(), loc: cx.loc(bks.clone()) },
                        unbind: cmds.len() == 1 && cmds[0].value == "none",
                        commands: cmds,
                        kind: BindingKind::Mmux,
                        when: Some(when.clone()),
                        description: None,
                        origin: "when".into(),
                        action: None,
                        action_loc: None,
                    });
                }
            }
        }
    }
    Some(WhenBlock { when, mode, passthrough: pass, bindings: binds, label, loc: cx.loc(span) })
}

fn parse_mode(cx: &mut Cx, name: &str, t: &dyn TableLike, loc: Loc) -> ModeConfig {
    let mut m = ModeConfig { name: name.into(), bindings: vec![], fallthrough: None, repeat: None, loc };
    for (k, ks, it) in entries(t) {
        match k.as_str() {
            "binding" => {
                if let Some(bt) = as_table(cx, it, &ks, &format!("[mode.{name}.binding]")) {
                    for (bk, bks, bit) in entries(bt) {
                        if let Some(cmds) = str_or_list(cx, bit, &bks, &format!("mode.{name}.binding.{bk}")) {
                            m.bindings.push(RawBinding {
                                mode: name.into(),
                                key: Spanned { value: bk.clone(), loc: cx.loc(bks.clone()) },
                                unbind: cmds.len() == 1 && cmds[0].value == "none",
                                commands: cmds,
                                kind: BindingKind::Mmux,
                                when: None,
                                description: None,
                                origin: "mode".into(),
                                action: None,
                        action_loc: None,
                            });
                        }
                    }
                }
            }
            "fallthrough" => m.fallthrough = get_bool(cx, it, &ks, "fallthrough"),
            "repeat" => m.repeat = get_bool(cx, it, &ks, "repeat"),
            _ => cx.warn(ks, format!("unknown key `mode.{name}.{k}` (binding, fallthrough, repeat)")),
        }
    }
    m
}

fn parse_theme(cx: &mut Cx, t: &dyn TableLike, c: &mut Config) {
    for (k, ks, it) in entries(t) {
        match k.as_str() {
            "name" => c.theme.name = get_str(cx, it, &ks, "theme.name").map(|s| s.value),
            "ghostty" => c.theme.ghostty = get_str(cx, it, &ks, "theme.ghostty").map(|s| s.value),
            "ghostty_config" => c.ghostty_config = get_str(cx, it, &ks, "theme.ghostty_config").map(|s| s.value),
            "auto" => {
                if let Some(at) = as_table(cx, it, &ks, "theme.auto") {
                    let mut light = None;
                    let mut dark = None;
                    for (ak, aks, ait) in entries(at) {
                        match ak.as_str() {
                            "light" => light = get_str(cx, ait, &aks, "theme.auto.light").map(|s| s.value),
                            "dark" => dark = get_str(cx, ait, &aks, "theme.auto.dark").map(|s| s.value),
                            _ => cx.warn(aks, format!("unknown key `theme.auto.{ak}` (light, dark)")),
                        }
                    }
                    match (light, dark) {
                        (Some(l), Some(d)) => c.theme.auto = Some((l, d)),
                        _ => cx.err(item_span(it, &ks), "theme.auto needs both `light` and `dark`"),
                    }
                }
            }
            "colors" => {
                if let Some(ct) = as_table(cx, it, &ks, "theme.colors") {
                    for (tk, tks, tit) in entries(ct) {
                        if !crate::theme::UI_TOKENS.contains(&tk.as_str()) {
                            cx.err(tks.clone(), format!("unknown color token `{tk}` (one of: {})", crate::theme::UI_TOKENS.join(", ")));
                            continue;
                        }
                        if let Some(col) = get_color(cx, tit, &tks, &format!("theme.colors.{tk}")) {
                            c.theme.colors.insert(tk, col);
                        }
                    }
                }
            }
            "status" => {
                if let Some(st) = as_table(cx, it, &ks, "theme.status") {
                    for (sk, sks, sit) in entries(st) {
                        if !["running", "waiting", "done", "idle"].contains(&sk.as_str()) {
                            cx.warn(sks.clone(), format!("unknown status `{sk}` (running, waiting, done, idle)"));
                        }
                        if let Some(col) = get_color(cx, sit, &sks, &format!("theme.status.{sk}")) {
                            c.status_colors.insert(sk, col);
                        }
                    }
                }
            }
            _ => cx.warn(ks, format!("unknown key `theme.{k}`")),
        }
    }
    if let Some(n) = &c.theme.name {
        if n.trim().is_empty() {
            cx.err(None, "theme.name is empty");
        }
    }
}

fn parse_host(cx: &mut Cx, name: &str, t: &dyn TableLike, whole: &Item) -> HostConfig {
    let mut h = HostConfig { raw: item_to_json(whole), ..Default::default() };
    for (k, ks, it) in entries(t) {
        match k.as_str() {
            "color" => h.color = get_color(cx, it, &ks, &format!("hosts.{name}.color")),
            "ssh" | "ssh_target" => h.ssh = get_str(cx, it, &ks, "ssh").map(|s| s.value),
            "default_session" => h.default_session = get_str(cx, it, &ks, "default_session").map(|s| s.value),
            "shell" => h.shell = get_str(cx, it, &ks, "shell").map(|s| s.value),
            "auto_connect" => h.auto_connect = get_bool(cx, it, &ks, &format!("hosts.{name}.auto_connect")),
            "env" => {
                if let Some(et) = as_table(cx, it, &ks, "env") {
                    for (ek, eks, eit) in entries(et) {
                        if let Some(v) = get_str(cx, eit, &eks, &format!("env.{ek}")) {
                            h.env.insert(ek, v.value);
                        }
                    }
                }
            }
            // everything else (connector, jump hosts, …) is passed through in `raw`
            _ => {}
        }
    }
    h
}

fn parse_ui(cx: &mut Cx, t: &dyn TableLike, c: &mut Config) {
    for (k, ks, it) in entries(t) {
        c.ui_set.push(k.clone());
        match k.as_str() {
            "picker_scope" => {
                if let Some(s) = get_str(cx, it, &ks, "ui.picker_scope") {
                    match s.value.as_str() {
                        "home" => c.ui.picker_scope = PickerScope::Home,
                        "cwd" => c.ui.picker_scope = PickerScope::Cwd,
                        "catalog" => c.ui.picker_scope = PickerScope::Catalog,
                        _ => cx.err(item_span(it, &ks), "ui.picker_scope must be home, cwd or catalog"),
                    }
                }
            }
            "sidebar_position" | "sidebar" => {
                if let Some(s) = get_str(cx, it, &ks, "ui.sidebar_position") {
                    match s.value.as_str() {
                        "left" => c.ui.sidebar_position = SidebarPosition::Left,
                        "right" => c.ui.sidebar_position = SidebarPosition::Right,
                        o => cx.diags.push(Diagnostic::error(s.loc, format!("sidebar_position `{o}`: use left|right"))),
                    }
                }
            }
            "toast" => {
                let s = if let Some(tt) = it.as_table_like() {
                    match tt.get_key_value("delivery") {
                        Some((dk, dv)) => get_str(cx, dv, &dk.span(), "ui.toast.delivery"),
                        None => None,
                    }
                } else {
                    get_str(cx, it, &ks, "ui.toast")
                };
                if let Some(s) = s {
                    match s.value.as_str() {
                        "app" | "herdr" => c.ui.toast = ToastDelivery::App,
                        "system" => c.ui.toast = ToastDelivery::System,
                        "off" => c.ui.toast = ToastDelivery::Off,
                        o => cx.diags.push(Diagnostic::error(s.loc, format!("toast `{o}`: use app|system|off"))),
                    }
                }
            }
            "gaps" => match it.as_float().or(it.as_integer().map(|i| i as f64)) {
                Some(g) if g >= 0.0 => c.ui.gaps = g,
                _ => cx.err(item_span(it, &ks), "ui.gaps must be a non-negative number"),
            },
            "focus_follows_mouse" => {
                if let Some(b) = get_bool(cx, it, &ks, "ui.focus_follows_mouse") {
                    c.ui.focus_follows_mouse = b
                }
            }
            "inspector" | "inspector_visible" => {
                if let Some(b) = get_bool(cx, it, &ks, "ui.inspector") {
                    c.ui.inspector_visible = b
                }
            }
            "sidebar_visible" => {
                if let Some(b) = get_bool(cx, it, &ks, "ui.sidebar_visible") {
                    c.ui.sidebar_visible = b
                }
            }
            "auto_connect" => {
                if let Some(b) = get_bool(cx, it, &ks, "ui.auto_connect") {
                    c.ui.auto_connect = b
                }
            }
            "auto_connect_retry" | "auto_connect_max" => {
                let v = match it.as_integer() {
                    Some(i) if i > 0 => Some(i as u64),
                    _ => it.as_str().and_then(parse_secs).filter(|n| *n > 0),
                };
                // The scheduler adds these values to a monotonic timestamp.
                match v.filter(|&n| std::time::Instant::now().checked_add(std::time::Duration::from_secs(n)).is_some()) {
                    Some(n) if k == "auto_connect_retry" => c.ui.auto_connect_retry = n,
                    Some(n) => c.ui.auto_connect_max = n,
                    None => cx.err(item_span(it, &ks), format!("ui.{k} must be a duration like \"1m\", \"30s\" or seconds")),
                }
            }
            _ => cx.warn(ks, format!("unknown key `ui.{k}`")),
        }
    }
}

/// Built-in defaults (K2): mirror the user's herdr config (ctrl+s prefix, ctrl+alt hjkl,
/// ctrl+alt 1..9, ctrl+alt+t …) + spec defaults (⌘ alternates, modes, nested-mux rule).
pub const DEFAULT_CONFIG: &str = r##"
[keys]
prefix = "ctrl+s"
prefix_timeout_ms = 0
which_key_delay_ms = 400
key_notation = "both"
layout = "qwerty"

focus_pane_left  = ["ctrl+alt+h", "prefix+h", "cmd+alt+h"]
focus_pane_down  = ["ctrl+alt+j", "prefix+j", "cmd+alt+j"]
focus_pane_up    = ["ctrl+alt+k", "prefix+k", "cmd+alt+k"]
focus_pane_right = ["ctrl+alt+l", "prefix+l", "cmd+alt+l"]
focus_last_pane  = "prefix+semicolon"
switch_workspace = ["ctrl+alt+1..9", "cmd+1..9"]
previous_workspace = "prefix+tab"
new_tab          = ["ctrl+alt+t", "prefix+c", "cmd+t"]
next_tab         = ["prefix+n", "cmd+shift+bracketright"]
previous_tab     = ["ctrl+alt+p", "prefix+p", "cmd+shift+bracketleft"]
close_tab        = "prefix+shift+x"
rename_tab       = "prefix+comma"
previous_agent   = "ctrl+alt+m"
next_agent       = "ctrl+alt+,"
# GH #29: the Nth sidebar row of the workspace, any session anywhere (⌘P), the last one, numbered panes
select_session   = "prefix+1..9"
switch_session   = ["cmd+p", "prefix+s"]
last_session     = "prefix+backtick"
focus_pane_hints = "prefix+q"
split_right      = ["prefix+backslash", "cmd+d"]
split_down       = ["prefix+minus", "cmd+shift+d"]
zoom_pane        = ["prefix+z", "cmd+shift+enter"]
close_pane       = ["prefix+x", "cmd+w"]
palette          = ["cmd+k", "prefix+space"]
open_resource    = "prefix+o"
toggle_inspector = "prefix+i"
previous_inspector_tab = "prefix+bracketleft"
next_inspector_tab     = "prefix+bracketright"
toggle_sidebar   = "prefix+b"
repeat_last      = "prefix+period"
talk             = "prefix+a"
reload_config    = "prefix+shift+r"
new_worktree     = "prefix+w n"
detach_pane      = "prefix+d"

[mode.main.binding]
alt-shift-semicolon = "mode service"
prefix-r            = "mode resize"
prefix-equal        = "balance-sizes"

[mode.resize]
repeat = true

[mode.resize.binding]
h = "resize left 2"
j = "resize down 2"
k = "resize up 2"
l = "resize right 2"
left = "resize left 2"
down = "resize down 2"
up = "resize up 2"
right = "resize right 2"
shift-h = "resize left 10"
shift-j = "resize down 10"
shift-k = "resize up 10"
shift-l = "resize right 10"
minus = "resize smart -2"
equal = "balance-sizes"
esc = "mode main"
enter = "mode main"

# f62: the keys of the palette, the resource picker and the sheets (rebindable; CONTRACTS §19)
[mode.palette.binding]
esc = "palette close"
enter = "palette accept"
up = "palette move -1"
down = "palette move +1"

[mode.picker.binding]
esc = "picker close"
enter = "picker accept"
up = "picker move -1"
down = "picker move +1"

[mode.sheet.binding]
esc = "connect cancel"

[mode.consent.binding]
esc = "apps consent cancel"

# f43: the Apps tab (inspector focus on it): move, expand / logs, restart, logs, Esc = close the confirm or back
[mode.apps.binding]
up = "apps select -1"
down = "apps select +1"
enter = "apps enter"
r = "apps restart"
l = "apps logs"
esc = "apps back"
o = "apps panel"
u = "apps ask rollback"
x = "apps ask rm"
tab = "apps select +1"
"shift+tab" = "apps select -1"

# GH #28: the sidebar's Agents list (`focus panel agents`): move, open (focus the pane / attach), Esc = back
[mode.agents.binding]
j = "agents select +1"
k = "agents select -1"
down = "agents select +1"
up = "agents select -1"
enter = "agents enter"
esc = "focus panel pane"

# GH #29: `focus pane hints` numbers the tab's panes; a number focuses one (any other key: no change)
[mode.pane-hints]
repeat = false

[mode.pane-hints.binding]
"1..9" = "focus index"
esc = "mode main"

[mode.service.binding]
esc = ["reload-config", "mode main"]
r   = ["flatten-tab", "mode main"]
w   = ["worktree new --prompt", "mode main"]
z   = ["zoom", "mode main"]
alt-shift-h = ["join-with left", "mode main"]
alt-shift-j = ["join-with down", "mode main"]
alt-shift-k = ["join-with up", "mode main"]
alt-shift-l = ["join-with right", "mode main"]

# f64: Esc stops a running JS snippet (CONTRACTS §19.5)
[[keys.when]]
label = "js-running"
when = "js.running"
binding = { esc = "js-cancel" }

[[keys.when]]
label = "nested-mux"
when = "pane.program in ['herdr','tmux','zellij','screen'] || pane.title =~ /herdr/"
passthrough = "all-but-cmd"

[[keys.when]]
label = "git-panel"
when = "focus == 'git-panel'"
binding = { s = "git stage hunk", u = "git unstage hunk", "shift+s" = "git stage file", o = "nvim open hunk" }

[[keys.when]]
label = "inspector-diff"
when = "focus == 'inspector:diff'"
binding = { s = "git stage hunk", u = "git unstage hunk", o = "nvim open hunk" }
"##;

/// Parsed defaults (panics only if the embedded defaults are broken — a test guards this).
pub fn default_config() -> Config {
    let (c, d) = parse_config(DEFAULTS_FILE, DEFAULT_CONFIG);
    debug_assert!(d.is_empty(), "defaults have diagnostics: {d:?}");
    c.expect("defaults parse")
}

/// Merge user config onto defaults for the non-key sections. Key bindings are merged
/// during keymap compilation (they need sequence-level override semantics).
pub fn merge_settings(defaults: &Config, user: &Config) -> Config {
    let mut m = defaults.clone();
    // keys scalars
    if user.keys.prefix.is_some() {
        m.keys.prefix = user.keys.prefix.clone();
    }
    m.keys.prefix_timeout_ms = user.keys.prefix_timeout_ms.or(m.keys.prefix_timeout_ms);
    m.keys.which_key_delay_ms = user.keys.which_key_delay_ms.or(m.keys.which_key_delay_ms);
    m.keys.key_notation = user.keys.key_notation.or(m.keys.key_notation);
    m.keys.layout = user.keys.layout.or(m.keys.layout);
    // theme: user replaces fields it sets
    if user.theme.name.is_some() {
        m.theme.name = user.theme.name.clone();
    }
    if user.theme.ghostty.is_some() {
        m.theme.ghostty = user.theme.ghostty.clone();
    }
    if user.theme.auto.is_some() {
        m.theme.auto = user.theme.auto.clone();
    }
    m.theme.colors.extend(user.theme.colors.clone());
    m.status_colors.extend(user.status_colors.clone());
    if !user.font.is_null() {
        m.font = user.font.clone();
    }
    if user.ghostty_config.is_some() {
        m.ghostty_config = user.ghostty_config.clone();
    }
    m.hosts.extend(user.hosts.clone());
    for n in &user.host_order {
        if !m.host_order.contains(n) {
            m.host_order.push(n.clone());
        }
    }
    m.repos.extend(user.repos.clone());
    if !user.ui_set.is_empty() {
        m.ui = user.ui.clone();
        m.ui_set = user.ui_set.clone();
    }
    m.hooks.extend(user.hooks.clone());
    m.hook = user.hook.clone();
    if user.ctl_set {
        m.ctl = user.ctl.clone();
    }
    if !user.restore.is_null() {
        m.restore = user.restore.clone();
    }
    if !user.connectors.is_null() {
        m.connectors = user.connectors.clone();
    }
    m.workspaces.extend(user.workspaces.clone());
    m.agents = user.agents.clone();
    m.paste = user.paste.clone();
    m.js = user.js.clone(); // f64
    m
}

/// `mmux config check`: parse + compile keymap + resolve theme. `load` supplies theme
/// files / Ghostty themes (`ghostty:<Name>`) by name. Returns all diagnostics; the config
/// is usable iff none is an error.
pub fn check(file: &str, text: &str, load: &dyn Fn(&str) -> Option<String>) -> Vec<Diagnostic> {
    let (user, mut diags) = parse_config(file, text);
    let Some(user) = user else { return diags };
    let defaults = default_config();
    let (_, kd) = crate::keymap::compile(&defaults, Some(&user));
    diags.extend(kd);
    let merged = merge_settings(&defaults, &user);
    for a in [crate::theme::Appearance::Light, crate::theme::Appearance::Dark] {
        if let Err(e) = crate::theme::resolve_theme(&merged.theme, a, load) {
            let loc = user.theme_loc.clone().unwrap_or(Loc { file: file.into(), line: 1, col: 1 });
            diags.push(Diagnostic::error(loc, e));
            break;
        }
    }
    diags
}
