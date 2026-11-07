//! `[agents]` in config.toml (CONTRACTS §4 "Config"): the detection table the
//! app pushes to every daemon (`agent.configure`) and the alert policy the
//! model applies (§7). Diagnostics like the rest of config.toml (line/col;
//! unknown key = warning; a bad value is an error and that key keeps its
//! default). Limits are the wire limits of §3 (`MAX_PROGRAMS`,
//! `MAX_PATTERNS`, `MAX_PATTERN`), so a table that parses clean is never
//! refused by `agent.configure`.
//!
//! ```toml
//! [agents]
//! enabled = true
//! heuristics = true
//! [agents.alerts]
//! on = ["blocked", "done"]
//! [agents.timing]
//! quiet_ms = 4000
//! [agents.programs.my-agent]
//! match = ["my-agent"]
//! ```

use std::collections::BTreeMap;
use std::ops::Range;

use mmux_proto::agents::{AgentState, AgentTable, AgentTiming, ProgramRule, MAX_PATTERN, MAX_PATTERNS, MAX_PROGRAMS};
use serde::{Deserialize, Serialize};
use toml_edit::{Item, TableLike};

use crate::config::{Diagnostic, SourceMap};

/// `[agents]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsConfig {
    pub enabled: bool,
    /// Source (d), screen/activity heuristics; false = only process/OSC/hooks.
    pub heuristics: bool,
    /// `[agents.alerts]` (§7, app side only; never pushed).
    pub alerts: AlertsConfig,
    /// `[agents.timing]`; keys not set keep the §3 defaults.
    pub timing: AgentTiming,
    /// `[agents.programs.<app>]`: overrides / extensions of the built-in table.
    pub programs: BTreeMap<String, ProgramRule>,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self { enabled: true, heuristics: true, alerts: AlertsConfig::default(), timing: AgentTiming::default(), programs: BTreeMap::new() }
    }
}

impl AgentsConfig {
    /// The table pushed by `agent.configure` (the daemon merges it over its
    /// built-ins; a host's daemon.toml `[agents]` wins key by key, §13.1).
    pub fn table(&self) -> AgentTable {
        AgentTable { enabled: self.enabled, heuristics: self.heuristics, programs: self.programs.clone(), timing: self.timing }
    }
}

/// `[agents.alerts]` (§7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub enabled: bool,
    /// Transitions that alert.
    pub on: Vec<AgentState>,
    /// `none` | `blocked` | `all` (validated by [`parse`]; see [`SOUNDS`]).
    pub sound: String,
    /// `needs` | `needs+done` | `off` (validated by [`parse`]; see [`DOCK_BADGES`]).
    pub dock_badge: String,
    /// Flap window: a pane back in the state it last alerted for within this
    /// long of leaving it does not alert again.
    pub per_pane_ms: u64,
    /// Alerts per minute; the rest coalesce into one summary.
    pub burst: u32,
    pub when_focused: bool,
    /// Screen-sourced states alert only after holding this long.
    pub heuristic_confirm_ms: u64,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            on: vec![AgentState::Blocked, AgentState::Done],
            sound: "blocked".into(),
            dock_badge: "needs".into(),
            per_pane_ms: 1_000,
            burst: 3,
            when_focused: false,
            heuristic_confirm_ms: 5_000,
        }
    }
}

/// Values of `alerts.sound`.
pub const SOUNDS: &[&str] = &["none", "blocked", "all"];
/// Values of `alerts.dock_badge`.
pub const DOCK_BADGES: &[&str] = &["needs", "needs+done", "off"];

// ---------------------------------------------------------------- parsing

type Span = Option<Range<usize>>;

/// Diagnostics collector (mirrors `config.rs` `Cx`, which is private there).
struct Cx<'a> {
    sm: &'a SourceMap,
    diags: Vec<Diagnostic>,
}

impl Cx<'_> {
    fn at(&self, span: &Span) -> crate::config::Loc {
        self.sm.loc(span.as_ref().map(|s| s.start).unwrap_or(0))
    }
    fn err(&mut self, span: &Span, m: impl Into<String>) {
        let l = self.at(span);
        self.diags.push(Diagnostic::error(l, m));
    }
    fn warn(&mut self, span: &Span, m: impl Into<String>) {
        let l = self.at(span);
        self.diags.push(Diagnostic::warning(l, m));
    }
}

fn entries(t: &dyn TableLike) -> Vec<(String, Span, &Item)> {
    t.iter()
        .map(|(k, it)| {
            let ks = t.get_key_value(k).and_then(|(key, _)| key.span());
            (k.to_string(), ks, it)
        })
        .collect()
}

/// Where a value is (its own span, else its key's).
fn span_of(it: &Item, ks: &Span) -> Span {
    it.span().or_else(|| ks.clone())
}

fn table<'a>(cx: &mut Cx, it: &'a Item, ks: &Span, what: &str) -> Option<&'a dyn TableLike> {
    let t = it.as_table_like();
    if t.is_none() {
        cx.err(&span_of(it, ks), format!("{what} must be a table"));
    }
    t
}

fn bool_of(cx: &mut Cx, it: &Item, ks: &Span, what: &str) -> Option<bool> {
    let b = it.as_bool();
    if b.is_none() {
        cx.err(&span_of(it, ks), format!("{what} must be true or false"));
    }
    b
}

fn u64_of(cx: &mut Cx, it: &Item, ks: &Span, what: &str) -> Option<u64> {
    match it.as_integer() {
        Some(i) if i >= 0 => Some(i as u64),
        _ => {
            cx.err(&span_of(it, ks), format!("{what} must be a non-negative integer"));
            None
        }
    }
}

fn str_of<'a>(cx: &mut Cx, it: &'a Item, ks: &Span, what: &str) -> Option<&'a str> {
    let s = it.as_str();
    if s.is_none() {
        cx.err(&span_of(it, ks), format!("{what} must be a string"));
    }
    s
}

/// `key = "x"` or `key = ["x", …]`, each element checked against the §3
/// pattern limits. Any problem → error, `None` (the key keeps its default).
fn patterns(cx: &mut Cx, it: &Item, ks: &Span, what: &str) -> Option<Vec<String>> {
    let mut out: Vec<(String, Span)> = Vec::new();
    if let Some(s) = it.as_str() {
        out.push((s.to_string(), span_of(it, ks)));
    } else if let Some(a) = it.as_array() {
        for x in a.iter() {
            match x.as_str() {
                Some(s) => out.push((s.to_string(), x.span().or_else(|| span_of(it, ks)))),
                None => {
                    cx.err(&x.span().or_else(|| span_of(it, ks)), format!("{what}: every element must be a string"));
                    return None;
                }
            }
        }
    } else {
        cx.err(&span_of(it, ks), format!("{what} must be a string or an array of strings"));
        return None;
    }
    if out.len() > MAX_PATTERNS {
        cx.err(&span_of(it, ks), format!("{what}: {} patterns, at most {MAX_PATTERNS}", out.len()));
        return None;
    }
    let mut ok = true;
    for (s, sp) in &out {
        if mmux_proto::agents_match::pattern_text(s).is_empty() {
            cx.err(sp, format!("{what}: empty pattern"));
            ok = false;
        } else if s.len() > MAX_PATTERN {
            cx.err(sp, format!("{what}: pattern is {} bytes, at most {MAX_PATTERN}", s.len()));
            ok = false;
        }
    }
    ok.then(|| out.into_iter().map(|(s, _)| s).collect())
}

/// Parse the `[agents]` item of config.toml (`sm` locates diagnostics).
/// Always returns a usable config: every key that fails keeps its default.
pub fn parse(item: &Item, sm: &SourceMap) -> (AgentsConfig, Vec<Diagnostic>) {
    let mut cx = Cx { sm, diags: vec![] };
    let mut c = AgentsConfig::default();
    if let Some(t) = table(&mut cx, item, &None, "[agents]") {
        for (k, ks, it) in entries(t) {
            match k.as_str() {
                "enabled" => {
                    if let Some(b) = bool_of(&mut cx, it, &ks, "agents.enabled") {
                        c.enabled = b;
                    }
                }
                "heuristics" => {
                    if let Some(b) = bool_of(&mut cx, it, &ks, "agents.heuristics") {
                        c.heuristics = b;
                    }
                }
                "alerts" => {
                    if let Some(at) = table(&mut cx, it, &ks, "[agents.alerts]") {
                        parse_alerts(&mut cx, at, &mut c.alerts);
                    }
                }
                "timing" => {
                    if let Some(tt) = table(&mut cx, it, &ks, "[agents.timing]") {
                        parse_timing(&mut cx, tt, &mut c.timing);
                    }
                }
                "programs" => {
                    if let Some(pt) = table(&mut cx, it, &ks, "[agents.programs]") {
                        parse_programs(&mut cx, pt, &ks, &mut c.programs);
                    }
                }
                _ => cx.warn(&ks, format!("unknown key `agents.{k}`")),
            }
        }
    }
    (c, cx.diags)
}

fn parse_alerts(cx: &mut Cx, t: &dyn TableLike, a: &mut AlertsConfig) {
    for (k, ks, it) in entries(t) {
        let what = format!("agents.alerts.{k}");
        match k.as_str() {
            "enabled" => {
                if let Some(b) = bool_of(cx, it, &ks, &what) {
                    a.enabled = b;
                }
            }
            "when_focused" => {
                if let Some(b) = bool_of(cx, it, &ks, &what) {
                    a.when_focused = b;
                }
            }
            "per_pane_ms" => {
                if let Some(n) = u64_of(cx, it, &ks, &what) {
                    a.per_pane_ms = n;
                }
            }
            "heuristic_confirm_ms" => {
                if let Some(n) = u64_of(cx, it, &ks, &what) {
                    a.heuristic_confirm_ms = n;
                }
            }
            "burst" => {
                if let Some(n) = u64_of(cx, it, &ks, &what) {
                    match u32::try_from(n) {
                        Ok(n) => a.burst = n,
                        Err(_) => cx.err(&span_of(it, &ks), format!("{what}: {n} is too large")),
                    }
                }
            }
            "sound" => {
                if let Some(s) = str_of(cx, it, &ks, &what) {
                    if SOUNDS.contains(&s) {
                        a.sound = s.to_string();
                    } else {
                        cx.err(&span_of(it, &ks), format!("{what} `{s}`: use none|blocked|all"));
                    }
                }
            }
            "dock_badge" => {
                if let Some(s) = str_of(cx, it, &ks, &what) {
                    if DOCK_BADGES.contains(&s) {
                        a.dock_badge = s.to_string();
                    } else {
                        cx.err(&span_of(it, &ks), format!("{what} `{s}`: use needs|needs+done|off"));
                    }
                }
            }
            "on" => {
                let Some(arr) = it.as_array() else {
                    cx.err(&span_of(it, &ks), format!("{what} must be an array of states"));
                    continue;
                };
                let mut on = Vec::new();
                let mut ok = true;
                for x in arr.iter() {
                    let sp = x.span().or_else(|| span_of(it, &ks));
                    match x.as_str().and_then(AgentState::parse) {
                        Some(s) => {
                            if !on.contains(&s) {
                                on.push(s);
                            }
                        }
                        None => {
                            cx.err(&sp, format!("{what}: `{}` is not a state; use working|blocked|idle|done", x.to_string().trim()));
                            ok = false;
                        }
                    }
                }
                if ok {
                    a.on = on;
                }
            }
            _ => cx.warn(&ks, format!("unknown key `{what}`")),
        }
    }
}

fn parse_timing(cx: &mut Cx, t: &dyn TableLike, tm: &mut AgentTiming) {
    for (k, ks, it) in entries(t) {
        let what = format!("agents.timing.{k}");
        let slot = match k.as_str() {
            "appear_ms" => &mut tm.appear_ms,
            "gone_ms" => &mut tm.gone_ms,
            "scan_ms" => &mut tm.scan_ms,
            "active_window_ms" => &mut tm.active_window_ms,
            "quiet_ms" => &mut tm.quiet_ms,
            "min_work_ms" => &mut tm.min_work_ms,
            "coalesce_ms" => &mut tm.coalesce_ms,
            _ => {
                cx.warn(&ks, format!("unknown key `{what}`"));
                continue;
            }
        };
        if let Some(n) = u64_of(cx, it, &ks, &what) {
            *slot = n;
        }
    }
}

fn parse_programs(cx: &mut Cx, t: &dyn TableLike, ks: &Span, out: &mut BTreeMap<String, ProgramRule>) {
    let all = entries(t);
    if all.len() > MAX_PROGRAMS {
        cx.err(ks, format!("[agents.programs]: {} programs, at most {MAX_PROGRAMS}; the rest are ignored", all.len()));
    }
    for (app, aks, it) in all.into_iter().take(MAX_PROGRAMS) {
        let Some(pt) = table(cx, it, &aks, &format!("[agents.programs.{app}]")) else { continue };
        let mut r = ProgramRule::default();
        for (k, ks2, v) in entries(pt) {
            let what = format!("agents.programs.{app}.{k}");
            match k.as_str() {
                "enabled" => {
                    if let Some(b) = bool_of(cx, v, &ks2, &what) {
                        r.enabled = b;
                    }
                }
                "label" => {
                    if let Some(s) = str_of(cx, v, &ks2, &what) {
                        r.label = Some(s.to_string());
                    }
                }
                "screen" => {
                    if let Some(b) = bool_of(cx, v, &ks2, &what) {
                        r.screen = Some(b);
                    }
                }
                "fingerprint" => {
                    if let Some(b) = bool_of(cx, v, &ks2, &what) {
                        r.fingerprint = Some(b);
                    }
                }
                "match" | "argv" | "blocked" | "idle" | "working" => {
                    if let Some(p) = patterns(cx, v, &ks2, &what) {
                        match k.as_str() {
                            "match" => r.r#match = p,
                            "argv" => r.argv = p,
                            "blocked" => r.blocked = p,
                            "idle" => r.idle = p,
                            _ => r.working = p,
                        }
                    }
                }
                _ => cx.warn(&ks2, format!("unknown key `{what}`")),
            }
        }
        out.insert(app, r);
    }
}
